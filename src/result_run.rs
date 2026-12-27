//! Serve an owner's static deliverables or supervise an explicitly confirmed
//! project command. Only the original process owner can signal a child. A
//! second CLI asks it to stop using a per-launch ID, never a PID from disk.
use crate::{
    Json, Result, contracts,
    events::redact,
    process::{self, Stop},
    project::Project,
    sandbox,
    util::*,
    web::files::Files,
};
use anyhow::{Context, ensure};
use axum::{
    Router,
    body::Body,
    extract::State,
    http::{HeaderMap, StatusCode, Uri, header},
    response::{IntoResponse, Response},
};
use serde_json::json;
use std::{
    collections::HashMap,
    ffi::OsString,
    fs,
    io::{Read, Seek, SeekFrom, Write},
    net::{SocketAddr, TcpListener, TcpStream},
    path::{Path, PathBuf},
    process::{Command, Stdio},
    sync::{Arc, Mutex},
    thread,
    time::{Duration, Instant},
};

pub fn display_spec(spec: &Json) -> String {
    let mut line = shell_words::join(strings(&spec["command"]));
    let cwd = string(&spec["cwd"]);
    if !line.is_empty() && cwd != "." {
        line.push_str(&format!("  (в {cwd})"));
    }
    line
}
fn heuristic(cwd: &str, argv: &[&str], kind: &str) -> Json {
    json!({"command":argv,"cwd":cwd,"kind":kind,"source":"heuristic"})
}
fn readme(text: &str) -> Option<Vec<String>> {
    for line in text.lines() {
        let line = line.trim().trim_start_matches("$ ").trim_matches('`');
        if line.len() > 300 || line.contains(['|', ';', '>', '<', '&']) {
            continue;
        }
        let Ok(args) = shell_words::split(line) else {
            continue;
        };
        let Some((head, rest)) = args.split_first() else {
            continue;
        };
        let a = rest.first().map(String::as_str).unwrap_or("");
        let b = rest
            .get(1)
            .map(String::as_str)
            .unwrap_or("")
            .split(':')
            .next()
            .unwrap_or("");
        let start = match head.as_str() {
            "npm" | "npx" => {
                (head == "npm" && a == "start")
                    || (a == "run" && matches!(b, "start" | "dev" | "serve" | "server"))
            }
            "cargo" => a == "run",
            "uvicorn" => !a.is_empty(),
            "flask" => rest.iter().any(|s| s == "run"),
            "python" | "python3" if a == "-m" => matches!(
                b.split('.').next(),
                Some("http" | "flask" | "streamlit" | "uvicorn" | "gunicorn" | "hypercorn")
            ),
            "python" | "python3" | "node" => {
                !a.starts_with('-')
                    && !a.is_empty()
                    && !["build", "test", "lint", "setup", "install"]
                        .iter()
                        .any(|s| a.rsplit('/').next().unwrap_or("").starts_with(s))
            }
            _ => false,
        };
        if start && contracts::run_spec(&json!({"command":line})).is_ok() {
            return Some(args);
        }
    }
    None
}
pub fn spec(p: &Project) -> Result<Json> {
    let m = p.meta()?;
    let v = match &m["run"] {
        Json::String(s) => json!({"command":s}),
        Json::Array(_) => json!({"command":shell_words::join(strings(&m["run"]))}),
        other => other.clone(),
    };
    if let Ok(Some(v)) = contracts::run_spec(&v) {
        return Ok(
            json!({"command":shell_words::split(string(&v["command"]))?,"cwd":".","kind":"web","source":"meta","url_path":v["url_path"]}),
        );
    }
    let mut dirs = vec![(".".to_string(), p.shared.clone())];
    let mut sub = fs::read_dir(&p.shared)?
        .flatten()
        .filter(|f| f.file_type().is_ok_and(|t| t.is_dir()))
        .filter_map(|f| {
            let s = f.file_name().into_string().ok()?;
            (component(&s) && !s.starts_with('.') && s != "node_modules").then_some((s, f.path()))
        })
        .collect::<Vec<_>>();
    sub.sort();
    dirs.extend(sub.into_iter().take(5));
    for (rel, dir) in &dirs {
        if let Ok(path) = beneath(dir, "package.json")
            && let Ok(code) = read_limited(&path, 512_000)
            && let Ok(data) = serde_json::from_slice::<Json>(&code)
            && data["scripts"]["start"].is_string()
        {
            return Ok(heuristic(rel, &["npm", "start"], "web"));
        }
    }
    // Interpreters here are optional executables of a user-created project.
    // Detection never executes them or imports anything from the project.
    for (rel, dir) in &dirs {
        for file in ["server.py", "app.py", "main.py", "manage.py"] {
            if beneath(dir, file).is_ok_and(|p| p.is_file()) {
                let exe = if cfg!(windows) { "python" } else { "python3" };
                let mut argv = vec![exe, file];
                if file == "manage.py" {
                    argv.extend(["runserver", "127.0.0.1:{port}"])
                }
                return Ok(heuristic(rel, &argv, "web"));
            }
        }
    }
    for (rel, dir) in &dirs {
        if beneath(dir, "index.html").is_ok_and(|p| p.is_file()) {
            return Ok(heuristic(rel, &[], "static"));
        }
    }
    for (rel, dir) in &dirs {
        for name in ["README.md", "README", "README.txt"] {
            if let Ok(path) = beneath(dir, name)
                && let Ok(code) = read_limited(&path, 250_000)
                && let Some(args) = readme(&String::from_utf8_lossy(&code))
            {
                let view = args.join(" ").to_lowercase();
                let kind = if [
                    "server", "serve", "start", "app", "http", "{port}", "dev", "uvicorn", "flask",
                ]
                .iter()
                .any(|w| view.contains(w))
                {
                    "web"
                } else {
                    "cli"
                };
                return Ok(json!({"command":args,"cwd":rel,"kind":kind,"source":"heuristic"}));
            }
        }
    }
    Ok(Json::Null)
}
fn port_up(port: u16) -> bool {
    port != 0
        && TcpStream::connect_timeout(
            &SocketAddr::from(([127, 0, 0, 1], port)),
            Duration::from_millis(90),
        )
        .is_ok()
}
fn output(p: &Project) -> String {
    let Ok(mut f) = fs::File::open(p.root.join("run.log")) else {
        return String::new();
    };
    let len = f.metadata().map(|m| m.len()).unwrap_or(0);
    if f.seek(SeekFrom::Start(len.saturating_sub(24_000))).is_err() {
        return String::new();
    }
    let mut data = vec![];
    let _ = f.take(24_000).read_to_end(&mut data);
    let view = String::from_utf8_lossy(&data);
    let lines = view.lines().collect::<Vec<_>>();
    redact(tail(
        &lines[lines.len().saturating_sub(36)..].join("\n"),
        8000,
    ))
}
fn base(p: &Project, v: &Json) -> Result<Json> {
    let command = display_spec(v);
    let sandbox = sandbox::backend(&p.config, true).is_ok_and(|b| b.exe.is_some());
    Ok(
        json!({"runnable":!v.is_null(),"kind":v["kind"],"source":v["source"],"command":command,"sandbox":sandbox,
        "needs_confirm":!command.is_empty()&&p.meta()?["run_confirmed"]!=command}),
    )
}
fn current(p: &Project) -> Result<Option<Json>> {
    if try_lock(&p.root.join(".result.lock"))?.is_some() {
        return Ok(None);
    }
    Ok(read_json(&p.root.join("run.pid"))
        .ok()
        .filter(|r| r["launch"].is_string()))
}
pub fn status(p: &Project) -> Result<Json> {
    let mut st = base(p, &spec(p)?)?;
    let rec = current(p)?;
    let mut row = rec.unwrap_or_default();
    let port = u16::try_from(number(&row["port"])).unwrap_or(0);
    let live = row.is_object() && port > 0;
    let state = if live {
        if port_up(port) {
            "running"
        } else {
            "not_answering"
        }
    } else if read_json(&p.root.join("run.exit")).is_ok_and(|v| v["exited"] == true) {
        "exited"
    } else {
        "stopped"
    };
    let url = if live {
        format!(
            "http://127.0.0.1:{port}{}",
            string(&row["url_path"]).trim_start_matches("//")
        )
    } else {
        String::new()
    };
    merge(
        &mut st,
        json!({"state":state,"running":live,"url":url,"pid":row["pid"].take(),"port":port,"external":live&&row["owner"]!=std::process::id(),"log":output(p)}),
    );
    Ok(st)
}
fn request_stop(p: &Project) -> Result<bool> {
    let Some(rec) = current(p)? else {
        return Ok(false);
    };
    write_json(&p.root.join("run.stop"), &json!({"launch":rec["launch"]}))?;
    let start = Instant::now();
    while start.elapsed() < Duration::from_secs(5) {
        if current(p)?.is_none_or(|new| new["launch"] != rec["launch"]) {
            return Ok(true);
        }
        thread::sleep(Duration::from_millis(35))
    }
    anyhow::bail!("Result process did not stop")
}
struct Owner {
    _file: FileLock,
    root: PathBuf,
    id: String,
    stop: Stop,
    exited: bool,
}
impl Owner {
    fn mark_exited(&mut self) {
        self.exited = true
    }
    fn stopping(&self) -> bool {
        self.stop.cancelled()
            || read_json(&self.root.join("run.stop")).is_ok_and(|v| v["launch"] == self.id)
    }
}
impl Drop for Owner {
    fn drop(&mut self) {
        let _ = write_json(&self.root.join("run.exit"), &json!({"exited":self.exited}));
        for name in ["run.pid", "run.stop"] {
            let _ = fs::remove_file(self.root.join(name));
        }
    }
}
type FileState = (Arc<Files>, u16);
async fn static_get(
    State((files, port)): State<FileState>,
    uri: Uri,
    headers: HeaderMap,
) -> Response {
    if !headers
        .get(header::HOST)
        .and_then(|s| s.to_str().ok())
        .is_some_and(|v| v == format!("127.0.0.1:{port}") || v == format!("localhost:{port}"))
    {
        return StatusCode::FORBIDDEN.into_response();
    }
    let Ok(raw) =
        percent_encoding::percent_decode_str(uri.path().trim_start_matches('/')).decode_utf8()
    else {
        return StatusCode::BAD_REQUEST.into_response();
    };
    let path = if raw.is_empty() || raw.ends_with('/') {
        format!("{raw}index.html")
    } else {
        raw.into_owned()
    };
    if path.split('/').any(|s| s.starts_with('.')) {
        return StatusCode::NOT_FOUND.into_response();
    }
    let mime = mime_guess::from_path(&path).first_or_octet_stream();
    let Ok(Ok(f)) = tokio::task::spawn_blocking(move || files.open(&path)).await else {
        return StatusCode::NOT_FOUND.into_response();
    };
    let body = Body::from_stream(tokio_util::io::ReaderStream::new(
        tokio::fs::File::from_std(f),
    ));
    Response::builder()
        .header(header::CONTENT_TYPE, mime.as_ref())
        .header("x-content-type-options", "nosniff")
        .header("referrer-policy", "no-referrer")
        .header("cache-control", "no-store")
        .body(body)
        .unwrap()
}
fn serve_static(listener: TcpListener, dir: &Path, owner: Owner) -> Result<()> {
    let port = listener.local_addr()?.port();
    listener.set_nonblocking(true)?;
    let state = (Arc::new(Files::new(dir)?), port);
    let server = Router::new().fallback_service(axum::routing::get(static_get).with_state(state));
    let runtime = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()?;
    thread::Builder::new().name("preview".into()).spawn(move||{
        let mut owner=owner;
        runtime.block_on(async{
            let Ok(listener)=tokio::net::TcpListener::from_std(listener)else{owner.mark_exited();return};
            tokio::select!{
                _=axum::serve(listener,server).into_future()=>owner.mark_exited(),
                _=async{while !owner.stopping(){tokio::time::sleep(Duration::from_millis(75)).await}}=>{}
            }
        });
    })?;
    Ok(())
}
fn pump(mut reader: impl Read + Send + 'static, log: Arc<Mutex<fs::File>>) {
    thread::spawn(move || {
        let mut data = [0; 8192];
        while let Ok(n) = reader.read(&mut data) {
            if n == 0 {
                break;
            }
            let Ok(mut f) = log.lock() else { break };
            if f.stream_position().unwrap_or(0) > 1024 * 1024 {
                let _ = f.set_len(0);
                let _ = f.rewind();
            }
            let _ = f.write_all(&data[..n]);
        }
    });
}
#[derive(Default, Clone)]
pub struct Results(Arc<Mutex<HashMap<PathBuf, Stop>>>);
impl Results {
    pub fn start(&self, p: &Project, confirmed: Option<&str>) -> Result<Json> {
        let Some(_start) = try_lock(&p.root.join(".result-start.lock"))? else {
            return Ok(json!({"busy":true}));
        };
        let s = spec(p)?;
        ensure!(s.is_object(), "Нет команды запуска или index.html");
        let mut state = base(p, &s)?;
        let shown = string(&state["command"]);
        if flag(&state["needs_confirm"]) {
            if confirmed != Some(shown) {
                state["confirm"] = json!(true);
                return Ok(state);
            }
            p.set(json!({"run_confirmed":shown}))?;
        }
        request_stop(p)?;
        let file = try_lock(&p.root.join(".result.lock"))?.context("Result already launching")?;
        let id = uid();
        let stop = Stop::default();
        let mut owner = Owner {
            _file: file,
            root: p.root.clone(),
            id: id.clone(),
            stop: stop.clone(),
            exited: false,
        };
        let cwd = beneath(&p.shared, string(&s["cwd"]))?;
        let listener = TcpListener::bind(("127.0.0.1", 0))?;
        let port = listener.local_addr()?.port();
        let pidfile = p.root.join("run.pid");
        let part = string(&s["url_path"]);
        let path = if part.starts_with('/') && !part.starts_with("//") {
            part
        } else {
            ""
        };
        let mut record = json!({"launch":id,"pid":std::process::id(),"owner":std::process::id(),"port":port,"url_path":path});
        let logpath = beneath(&p.root, "run.log")?;
        atomic(&logpath, b"")?;
        if s["kind"] == "static" {
            write_json(&pidfile, &record)?;
            serve_static(listener, &cwd, owner)?;
        } else {
            let args: Vec<OsString> = strings(&s["command"])
                .iter()
                .map(|s| OsString::from(s.replace("{port}", &port.to_string())))
                .collect();
            let (mut cmd, _) =
                sandbox::prepare(&p.config, Some(&p.root), &cwd, &[&p.shared], &args, true)?;
            process::group(&mut cmd);
            cmd.env("PORT", port.to_string())
                .env("HOST", "127.0.0.1")
                .stdin(Stdio::null())
                .stdout(Stdio::piped())
                .stderr(Stdio::piped());
            let log = Arc::new(Mutex::new(
                fs::OpenOptions::new().write(true).open(&logpath)?,
            ));
            drop(listener);
            let mut child = cmd.spawn()?;
            record["pid"] = json!(child.id());
            if let Err(e) = write_json(&pidfile, &record) {
                process::kill_group(&mut child);
                return Err(e);
            }
            pump(child.stdout.take().unwrap(), log.clone());
            pump(child.stderr.take().unwrap(), log);
            thread::spawn(move || {
                loop {
                    if owner.stopping() {
                        process::kill_group(&mut child);
                        break;
                    }
                    if !matches!(child.try_wait(), Ok(None)) {
                        owner.mark_exited();
                        break;
                    }
                    thread::sleep(Duration::from_millis(50));
                }
            });
        }
        self.0.lock().unwrap().insert(p.root.clone(), stop);
        let start = Instant::now();
        while start.elapsed() < Duration::from_secs(4) {
            if current(p)?.is_none() || port_up(port) {
                break;
            }
            thread::sleep(Duration::from_millis(75));
        }
        status(p)
    }
    pub fn stop(&self, p: &Project) -> Result<bool> {
        let _gate = lock(&p.root.join(".result-start.lock"))?;
        let res = request_stop(p)?;
        self.0.lock().unwrap().remove(&p.root);
        Ok(res)
    }
    pub fn close(&self) {
        let mut active = self.0.lock().unwrap();
        for stop in active.values() {
            stop.cancel()
        }
        let start = Instant::now();
        for root in active.keys() {
            while start.elapsed() < Duration::from_secs(3)
                && try_lock(&root.join(".result.lock")).is_ok_and(|o| o.is_none())
            {
                thread::sleep(Duration::from_millis(30))
            }
        }
        active.clear()
    }
}
pub fn open_folder(dir: &Path) -> Result<bool> {
    let dir = dir.canonicalize()?;
    ensure!(dir.is_dir(), "Directory not found");
    let bin = if cfg!(windows) {
        "explorer.exe"
    } else if cfg!(target_os = "macos") {
        "open"
    } else {
        "xdg-open"
    };
    Ok(Command::new(bin)
        .arg(dir)
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn()
        .is_ok_and(|mut child| {
            thread::spawn(move || {
                let _ = child.wait();
            });
            true
        }))
}
#[cfg(test)]
mod tests {
    use super::*;
    use crate::{config::Config, project::Create};
    #[test]
    fn static_result_cli_and_dashboard_share_lifecycle() -> Result<()> {
        let d = tempfile::tempdir()?;
        let c = Config::at(d.path().to_owned(), None)?;
        let p = Project::create(&c, "demo", Create::default())?;
        fs::create_dir(p.shared.join("site"))?;
        fs::write(p.shared.join("site/index.html"), "Arteliq")?;
        fs::write(p.shared.join("site/.env"), "secret")?;
        let server = Results::default();
        let v = server.start(&p, None)?;
        assert_eq!(v["state"], "running", "{v}");
        let url = string(&v["url"]);
        let client = crate::net::client(url, 3)?;
        assert_eq!(client.get(url).send()?.text()?, "Arteliq");
        assert_eq!(client.get(format!("{url}/.env")).send()?.status(), 404);
        assert_eq!(
            client
                .get(url)
                .header("Host", "malicious.test")
                .send()?
                .status(),
            403
        );
        assert!(Results::default().stop(&p)?);
        assert_eq!(status(&p)?["running"], false);
        assert!(!server.stop(&p)?);
        Ok(())
    }
    #[test]
    fn confirmation_binds_exact_command_and_no_pid_from_disk_is_killed() -> Result<()> {
        let d = tempfile::tempdir()?;
        let c = Config::at(d.path().to_owned(), None)?;
        let p = Project::create(&c, "demo", Create::default())?;
        p.set(json!({"run":{"command":"node server.js"}}))?;
        let server = Results::default();
        assert_eq!(server.start(&p, Some("node other.js"))?["confirm"], true);
        write_json(&p.root.join("run.pid"), &json!({"pid":std::process::id()}))?;
        assert!(!server.stop(&p)?);
        assert!(!flag(&status(&p)?["running"]));
        assert!(readme("$ npm install\nnpm run test\ncargo build").is_none());
        assert_eq!(readme("npm run dev").unwrap(), ["npm", "run", "dev"]);
        Ok(())
    }
}
