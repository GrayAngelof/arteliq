//! Optional vector retrieval. A local installation is used only when both
//! model and inference executable exist. The HTTP backend is opt-in.
use crate::{Json, Result, config::Config, events::redact, net, process, util::*};
use anyhow::{Context, bail, ensure};
use rusqlite::{Connection, OptionalExtension, params};
use serde_json::json;
use std::{
    collections::{HashMap, HashSet},
    env, fs,
    net::TcpListener,
    path::PathBuf,
    process::{Child, Stdio},
    sync::{LazyLock, Mutex},
    time::{Duration, Instant},
};
pub const MODEL: &str = "embeddinggemma-2";
pub const REPO: &str = "unsloth/embeddinggemma-2-GGUF";
pub const DIMS: &[u64] = &[768, 512, 256, 128];
pub fn quant(c: &Config) -> &str {
    c["embeddings"]["quant"]
        .as_str()
        .filter(|q| component(q))
        .unwrap_or("Q8_0")
}
pub fn model_path(c: &Config) -> PathBuf {
    c.home
        .join("tools/models")
        .join(format!("{MODEL}-{}.gguf", quant(c)))
}
pub fn binary(c: &Config) -> Option<PathBuf> {
    let dir = c.home.join("tools/llama");
    let name = format!("llama-server{}", env::consts::EXE_SUFFIX);
    walkdir::WalkDir::new(dir)
        .sort_by_file_name()
        .into_iter()
        .flatten()
        .find(|f| f.file_name() == name.as_str() && f.file_type().is_file())
        .map(|f| f.into_path())
}
pub fn installed(c: &Config) -> bool {
    model_path(c).is_file() && binary(c).is_some()
}
pub fn backend(c: &Config) -> &str {
    match string(&c["embeddings"]["backend"]) {
        "auto" if installed(c) => "local",
        "http" => "http",
        "local" => "local",
        _ => "off",
    }
}
struct Server {
    proc: Child,
    model: PathBuf,
    base: String,
}
impl Drop for Server {
    fn drop(&mut self) {
        process::kill_group(&mut self.proc);
    }
}
static SERVER: Mutex<Option<Server>> = Mutex::new(None);
static FAILURES: LazyLock<Mutex<HashMap<String, (Instant, String)>>> =
    LazyLock::new(Default::default);
fn id(c: &Config) -> String {
    format!("{}:{}", c.home.display(), sha(c["embeddings"].to_string()))
}
pub fn reset() {
    if let Ok(mut f) = FAILURES.lock() {
        f.clear();
    }
    if let Ok(mut s) = SERVER.lock() {
        s.take();
    }
}
fn server(c: &Config) -> Result<String> {
    let model = model_path(c);
    let mut guard = SERVER
        .lock()
        .map_err(|_| anyhow::anyhow!("Server lock failed"))?;
    if let Some(s) = guard.as_mut()
        && s.model == model
        && s.proc.try_wait()?.is_none()
    {
        return Ok(s.base.clone());
    }
    guard.take();
    let exe = binary(c).context("llama-server not installed")?;
    ensure!(model.is_file(), "Embedding model not installed");
    let port = TcpListener::bind(("127.0.0.1", 0))?.local_addr()?.port();
    let base = format!("http://127.0.0.1:{port}");
    let cwd = exe.parent().unwrap();
    let log = fs::OpenOptions::new()
        .append(true)
        .create(true)
        .open(model.with_file_name("llama-server.log"))?;
    let mut cmd = process::command(c, "native", &exe, cwd);
    cmd.arg("-m")
        .arg(&model)
        .args([
            "--embedding",
            "--pooling",
            "mean",
            "--host",
            "127.0.0.1",
            "--port",
            &port.to_string(),
            "-c",
            "8192",
            "-ub",
            "8192",
            "-b",
            "8192",
            "--no-webui",
        ])
        .env("LD_LIBRARY_PATH", cwd)
        .stdin(Stdio::null())
        .stderr(log.try_clone()?)
        .stdout(log);
    process::group(&mut cmd);
    let mut s = Server {
        model,
        proc: cmd.spawn()?,
        base: base.clone(),
    };
    let start = Instant::now();
    let cli = net::client(&base, 2)?;
    while start.elapsed() < Duration::from_secs(90) {
        ensure!(s.proc.try_wait()?.is_none(), "Embedding server exited");
        if cli
            .get(format!("{base}/health"))
            .send()
            .is_ok_and(|v| v.status().is_success())
        {
            *guard = Some(s);
            return Ok(base);
        }
        std::thread::sleep(Duration::from_millis(200));
    }
    bail!("Embedding server timed out")
}
pub fn status(c: &Config) -> Json {
    let cfg = &c["embeddings"];
    let running = SERVER.try_lock().is_ok_and(|mut g| {
        g.as_mut()
            .is_some_and(|s| s.model == model_path(c) && matches!(s.proc.try_wait(), Ok(None)))
    });
    let error = FAILURES
        .lock()
        .ok()
        .and_then(|m| m.get(&id(c)).map(|e| e.1.clone()))
        .unwrap_or_default();
    json!({"backend":cfg["backend"],"active":backend(c),"installed":installed(c),"model":MODEL,"http_model":string(&cfg["model"]),"quant":quant(c),"dim":cfg["dim"],"url":string(&cfg["url"]),
        "running":running,"server":binary(c).unwrap_or_default(),"model_file":model_path(c),"error":error})
}
fn normalize(mut v: Vec<f32>, dim: usize) -> Result<Vec<f32>> {
    if dim > 0 {
        v.truncate(dim);
    }
    let n = v.iter().map(|x| (*x as f64).powi(2)).sum::<f64>().sqrt();
    ensure!(n.is_finite() && n > 0., "Invalid embedding vector");
    for x in &mut v {
        *x = (*x as f64 / n) as f32;
    }
    Ok(v)
}
struct Model<'a> {
    cfg: &'a Config,
    local: bool,
    key: String,
    gemma: bool,
}
impl<'a> Model<'a> {
    fn new(c: &'a Config) -> Result<Self> {
        let e = &c["embeddings"];
        let kind = backend(c);
        ensure!(kind != "off", "Embeddings disabled");
        let local = kind == "local";
        let key = if local {
            format!("{MODEL}-{}", quant(c))
        } else {
            let url = string(&e["url"]);
            ensure!(!url.is_empty(), "No embeddings.url configured");
            e["model"]
                .as_str()
                .filter(|v| !v.is_empty())
                .unwrap_or(url)
                .to_owned()
        };
        let gemma = match string(&e["prefixes"]) {
            "gemma" => true,
            "auto" | "" => local || key.to_lowercase().contains("embeddinggemma"),
            _ => false,
        };
        Ok(Self {
            cfg: c,
            local,
            key,
            gemma,
        })
    }
    fn prepare(&self, text: &str, title: &str, query: Option<&str>) -> String {
        let text = if text.trim().is_empty() {
            " "
        } else {
            text.trim()
        };
        if !self.gemma {
            return text.into();
        }
        match query {
            Some(task) => {
                let instr = match task {
                    "code" => "code retrieval",
                    "qa" => "question answering",
                    "similarity" => "sentence similarity",
                    _ => "search result",
                };
                format!("task: {instr} | query: {text}")
            }
            None => format!(
                "title: {} | text: {text}",
                if title.trim().is_empty() {
                    "none"
                } else {
                    title.trim()
                }
            ),
        }
    }
    fn key(&self, text: &str) -> String {
        sha(format!("{}\0{text}", self.key))
    }
    fn call(&self, texts: &[&str]) -> Result<Vec<Vec<f32>>> {
        let e = &self.cfg["embeddings"];
        let base = if self.local {
            server(self.cfg)?
        } else {
            string(&e["url"]).trim_end_matches('/').to_owned()
        };
        let url = if base.ends_with("/embeddings") {
            base
        } else if base.ends_with("/v1") {
            format!("{base}/embeddings")
        } else {
            format!("{base}/v1/embeddings")
        };
        let mut body = json!({"input":texts});
        if !self.local && !string(&e["model"]).is_empty() {
            body["model"] = e["model"].clone();
        }
        let mut req = net::client(&url, e["timeout_s"].as_u64().unwrap_or(120))?
            .post(&url)
            .json(&body);
        if !self.local
            && let Some(var) = e["api_key_env"].as_str()
            && crate::routing::present(var)
        {
            req = req.bearer_auth(env::var(var)?);
        }
        let result = net::send(req)?;
        let mut rows = array(&result["data"]).iter().collect::<Vec<_>>();
        ensure!(
            rows.len() == texts.len(),
            "Wrong number of embedding vectors"
        );
        rows.sort_by_key(|r| number(&r["index"]));
        rows.into_iter()
            .enumerate()
            .map(|(i, r)| {
                ensure!(
                    r["index"].is_null() || r["index"] == i,
                    "Mismatched embedding index"
                );
                let v: Vec<f32> = serde_json::from_value(r["embedding"].clone())?;
                ensure!(
                    !v.is_empty() && v.iter().all(|x| x.is_finite()),
                    "Invalid embedding"
                );
                Ok(v)
            })
            .collect()
    }
}

fn db(c: &Config) -> Result<Connection> {
    let db = Connection::open(beneath(&c.home, "embeddings.sqlite")?)?;
    db.busy_timeout(Duration::from_secs(30))?;
    db.execute_batch("CREATE TABLE IF NOT EXISTS v (k TEXT PRIMARY KEY, vec BLOB)")?;
    Ok(db)
}
fn load(m: &Model, inputs: &[String], max: usize) -> Result<Vec<Option<Vec<f32>>>> {
    let mut db = db(m.cfg)?;
    let keys = inputs.iter().map(|s| m.key(s)).collect::<Vec<_>>();
    let mut known = HashMap::<String, Vec<f32>>::new();
    let mut missing = vec![];
    {
        let mut seen = HashSet::new();
        let mut stmt = db.prepare("SELECT vec FROM v WHERE k=?")?;
        for (i, k) in keys.iter().enumerate() {
            if !seen.insert(k) {
                continue;
            }
            if let Some(blob) = stmt
                .query_row([k], |r| r.get::<_, Vec<u8>>(0))
                .optional()?
                .filter(|b| !b.is_empty() && b.len() % 4 == 0)
            {
                known.insert(
                    k.clone(),
                    blob.as_chunks::<4>()
                        .0
                        .iter()
                        .map(|s| f32::from_ne_bytes(*s))
                        .collect(),
                );
            } else if missing.len() < max {
                missing.push(i);
            }
        }
    }
    let e = &m.cfg["embeddings"];
    for part in missing.chunks(e["batch"].as_u64().unwrap_or(32).clamp(1, 128) as usize) {
        let batch = part.iter().map(|&i| inputs[i].as_str()).collect::<Vec<_>>();
        let rows = m.call(&batch)?;
        let tx = db.transaction()?;
        for (&i, v) in part.iter().zip(rows) {
            let bytes = v.iter().flat_map(|f| f.to_ne_bytes()).collect::<Vec<_>>();
            tx.execute(
                "INSERT OR REPLACE INTO v(k,vec) VALUES (?,?)",
                params![keys[i], bytes],
            )?;
            known.insert(keys[i].clone(), v);
        }
        tx.commit()?;
    }
    keys.iter()
        .map(|k| {
            known
                .get(k)
                .cloned()
                .map(|v| normalize(v, number(&e["dim"]) as usize))
                .transpose()
        })
        .collect()
}
pub fn embed(c: &Config, inputs: &[String]) -> Result<Vec<Vec<f32>>> {
    let m = Model::new(c)?;
    let texts = inputs
        .iter()
        .map(|s| m.prepare(s, "", None))
        .collect::<Vec<_>>();
    load(&m, &texts, usize::MAX)?
        .into_iter()
        .map(|v| v.context("Missing embedding"))
        .collect()
}
fn failed(c: &Config, e: anyhow::Error) {
    if let Ok(mut f) = FAILURES.lock() {
        f.insert(id(c), (Instant::now(), redact(clip(&e.to_string(), 300))));
    }
}
static WARMING: LazyLock<Mutex<HashSet<String>>> = LazyLock::new(Default::default);
fn warm(c: &Config, items: Vec<String>) {
    if items.is_empty() || !WARMING.lock().is_ok_and(|mut f| f.insert(id(c))) {
        return;
    }
    let c = c.clone();
    std::thread::spawn(move || {
        if let Err(e) = Model::new(&c).and_then(|m| load(&m, &items, usize::MAX)) {
            failed(&c, e);
        }
        if let Ok(mut w) = WARMING.lock() {
            w.remove(&id(&c));
        }
    });
}
pub fn similarity(
    c: &Config,
    q: &str,
    task: &str,
    docs: &[(&str, &str)],
    order: &[usize],
) -> Option<Vec<(usize, f64)>> {
    if backend(c) == "off"
        || FAILURES
            .lock()
            .is_ok_and(|f| f.get(&id(c)).is_some_and(|e| e.0.elapsed().as_secs() < 60))
    {
        return None;
    }
    let work = || -> Result<Vec<(usize, f64)>> {
        let m = Model::new(c)?;
        let mut items = vec![m.prepare(q, "", Some(task))];
        for &i in order {
            let (name, text) = docs[i];
            items.push(m.prepare(text, name, None));
        }
        let rows = load(&m, &items, 49)?;
        let query = rows[0].as_ref().context("Missing query embedding")?;
        let mut out = vec![];
        let mut waiting = vec![];
        for (j, &i) in order.iter().enumerate() {
            if let Some(v) = &rows[j + 1] {
                ensure!(v.len() == query.len(), "Different vector dimensions");
                out.push((
                    i,
                    v.iter()
                        .zip(query)
                        .map(|(x, y)| f64::from(*x) * f64::from(*y))
                        .sum(),
                ));
            } else if waiting.len() < 2048 {
                waiting.push(std::mem::take(&mut items[j + 1]));
            }
        }
        warm(c, waiting);
        Ok(out)
    };
    match work() {
        Ok(out) => Some(out),
        Err(e) => {
            failed(c, e);
            None
        }
    }
}
#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn vectors_deduplicate_persist_and_normalize() -> Result<()> {
        use std::io::{BufRead, BufReader, Read, Write};
        let t = tempfile::tempdir()?;
        let sock = TcpListener::bind(("127.0.0.1", 0))?;
        let endpoint = format!("http://{}", sock.local_addr()?);
        let c=Config::at(t.path().to_owned(),None)?.override_with(json!({"embeddings":{"backend":"http","dim":2,"model":"example","url":endpoint,"timeout_s":2}}));
        let t = std::thread::spawn(move || {
            let (mut stream, _) = sock.accept().unwrap();
            let mut input = BufReader::new(&stream);
            let mut length = 0;
            loop {
                let mut line = String::new();
                assert_ne!(input.read_line(&mut line).unwrap(), 0);
                if line == "\r\n" {
                    break;
                }
                if let Some(n) = line.to_lowercase().strip_prefix("content-length: ") {
                    length = n.trim().parse().unwrap();
                }
            }
            let mut body = vec![0; length];
            input.read_exact(&mut body).unwrap();
            let args: Json = serde_json::from_slice(&body).unwrap();
            assert_eq!(args["input"], json!(["one", "two"]));
            let reply =
                r#"{"data":[{"index":1,"embedding":[0,1,4]},{"index":0,"embedding":[3,4,6]}]}"#;
            write!(
                stream,
                "HTTP/1.1 200 OK\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}",
                reply.len(),
                reply
            )
            .unwrap();
        });
        let texts = vec!["one".into(), "two".into(), "one".into()];
        let out = embed(&c, &texts)?;
        t.join().unwrap();
        assert_eq!(out, vec![vec![0.6, 0.8], vec![0., 1.], vec![0.6, 0.8]]);
        assert_eq!(embed(&c, &texts)?, out);
        Ok(())
    }
    #[test]
    fn no_unconfigured_remote_service() -> Result<()> {
        let d = tempfile::tempdir()?;
        let c = Config::at(d.path().to_owned(), None)?;
        assert_eq!(backend(&c), "off");
        assert!(similarity(&c, "query", "code", &[], &[]).is_none());
        assert!(normalize(vec![0., 0.], 768).is_err());
        let c = c.override_with(json!({"embeddings":{"backend":"local"}}));
        assert!(similarity(&c, "query", "code", &[], &[]).is_none());
        assert!(string(&status(&c)["error"]).contains("not installed"));
        Ok(())
    }
}
