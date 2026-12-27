//! JSON-RPC client for an owner-configured stdio or Streamable HTTP server.
//! Each invocation has its own protocol session and bounded message queue.
use crate::{
    Json, Result,
    config::Config,
    events::redact,
    net,
    process::{self, Stop},
    util::*,
};
use anyhow::{Context, bail, ensure};
use serde_json::json;
use std::{
    io::{BufRead, BufReader, Read, Write},
    path::Path,
    process::{Child, Stdio},
    sync::mpsc::{self, Receiver, SyncSender},
    thread,
    time::{Duration, Instant},
};
const MAX: u64 = 4 * 1024 * 1024;
const PROTOCOL: &str = "2025-06-18";
pub(super) struct Client {
    pipe: Pipe,
    seq: u64,
    stop: Stop,
}
enum Pipe {
    Stdio(Child, SyncSender<Vec<u8>>, Receiver<Json>),
    Http(Box<Http>),
}
struct Http {
    client: reqwest::blocking::Client,
    url: String,
    headers: reqwest::header::HeaderMap,
    session: Option<String>,
}
fn line(r: &mut impl BufRead) -> Result<Option<String>> {
    let mut v = String::new();
    let n = r.take(MAX + 1).read_line(&mut v)?;
    ensure!((n as u64) <= MAX, "MCP message too long");
    Ok((n > 0).then_some(v))
}
fn stdio(c: &Config, cwd: &Path, s: &Json) -> Result<Pipe> {
    let exe =
        crate::routing::resolve(c, string(&s["command"])).context("Missing MCP executable")?;
    let mut cmd = process::command(c, "native", exe, cwd);
    for (k, v) in s["env"].as_object().into_iter().flatten() {
        ensure!(!k.is_empty() && !k.contains(['=', '\0']), "Invalid MCP env");
        cmd.env(k, string(v));
    }
    cmd.args(strings(&s["args"]))
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::null());
    process::group(&mut cmd);
    let mut child = cmd.spawn().context("Starting MCP server")?;
    let mut output = BufReader::new(child.stdout.take().unwrap());
    let mut input = child.stdin.take().unwrap();
    let (tx, responses) = mpsc::sync_channel(8);
    let (send, rx) = mpsc::sync_channel::<Vec<u8>>(4);
    thread::spawn(move || {
        while let Ok(Some(line)) = line(&mut output) {
            if let Ok(msg) = serde_json::from_str::<Json>(&line)
                && msg["id"].is_number()
                && !msg["method"].is_string()
                && tx.send(msg).is_err()
            {
                break;
            }
        }
    });
    thread::spawn(move || {
        while let Ok(data) = rx.recv() {
            if input.write_all(&data).and_then(|_| input.flush()).is_err() {
                break;
            }
        }
    });
    Ok(Pipe::Stdio(child, send, responses))
}
impl Drop for Pipe {
    fn drop(&mut self) {
        match self {
            Self::Stdio(child, ..) => process::kill_group(child),
            Self::Http(http) => {
                if let Some(sid) = http.session.as_ref() {
                    let _ = http
                        .client
                        .delete(&http.url)
                        .headers(http.headers.clone())
                        .header("mcp-session-id", sid)
                        .timeout(Duration::from_millis(500))
                        .send();
                }
            }
        }
    }
}
impl Http {
    fn connect(s: &Json) -> Result<Self> {
        let url = string(&s["url"]);
        let client = net::client(url, 60)?;
        use reqwest::header::{ACCEPT, CONTENT_TYPE, HeaderMap, HeaderName, HeaderValue};
        let mut headers = HeaderMap::new();
        for (k, v) in s["headers"].as_object().into_iter().flatten() {
            let key = HeaderName::from_bytes(k.as_bytes())?;
            ensure!(
                !matches!(
                    key.as_str(),
                    "host"
                        | "content-length"
                        | "transfer-encoding"
                        | "connection"
                        | "mcp-session-id"
                ),
                "Invalid MCP header"
            );
            let mut value = HeaderValue::from_str(string(v))?;
            value.set_sensitive(true);
            headers.insert(key, value);
        }
        headers.insert(
            ACCEPT,
            HeaderValue::from_static("application/json, text/event-stream"),
        );
        headers.insert(CONTENT_TYPE, HeaderValue::from_static("application/json"));
        headers.insert("mcp-protocol-version", HeaderValue::from_static(PROTOCOL));
        Ok(Self {
            client,
            url: url.into(),
            headers,
            session: None,
        })
    }
    fn send(&mut self, msg: &Json, timeout: Duration) -> Result<Json> {
        let mut req = self
            .client
            .post(&self.url)
            .headers(self.headers.clone())
            .timeout(timeout)
            .json(msg);
        if let Some(id) = &self.session {
            req = req.header("MCP-Session-Id", id);
        }
        let mut response = req.send().map_err(|e| e.without_url())?;
        ensure!(
            response.status().is_success(),
            "MCP HTTP {}",
            response.status()
        );
        if msg["method"] == "initialize"
            && let Some(id) = response.headers().get("mcp-session-id")
        {
            ensure!(id.len() <= 1024, "Invalid session");
            self.session = Some(id.to_str()?.to_owned())
        }
        if msg["id"].is_null() {
            return Ok(Json::Null);
        }
        if response
            .headers()
            .get("content-type")
            .is_some_and(|v| v.as_bytes().starts_with(b"text/event-stream"))
        {
            return sse(BufReader::new(response), &msg["id"]);
        }
        let mut buf = vec![];
        (&mut response).take(MAX + 1).read_to_end(&mut buf)?;
        ensure!(buf.len() as u64 <= MAX, "MCP response too large");
        Ok(serde_json::from_slice(&buf)?)
    }
}
fn sse(mut input: impl BufRead, id: &Json) -> Result<Json> {
    let mut payload = String::new();
    let mut size = 0;
    while let Some(line) = line(&mut input)? {
        size += line.len();
        ensure!(size as u64 <= MAX, "MCP event too large");
        if let Some(s) = line.strip_prefix("data:") {
            payload.push_str(s.trim_start())
        } else if line.trim().is_empty() {
            if let Ok(v) = serde_json::from_str::<Json>(&payload)
                && v["id"] == *id
            {
                return Ok(v);
            }
            payload.clear();
        }
    }
    if let Ok(v) = serde_json::from_str::<Json>(&payload)
        && v["id"] == *id
    {
        return Ok(v);
    }
    bail!("MCP response missing")
}
impl Client {
    pub fn connect(c: &Config, cwd: &Path, s: &Json, stop: &Stop) -> Result<Self> {
        stop.check()?;
        let pipe = if s["type"] == "http" {
            Pipe::Http(Box::new(Http::connect(s)?))
        } else {
            stdio(c, cwd, s)?
        };
        let mut client = Self {
            pipe,
            seq: 0,
            stop: stop.clone(),
        };
        client.request("initialize",json!({"protocolVersion":PROTOCOL,"capabilities":{},"clientInfo":{"name":"arteliq","version":crate::VERSION}}),15)?;
        client.request("notifications/initialized", json!({}), 5)?;
        Ok(client)
    }
    pub fn request(&mut self, method: &str, params: Json, secs: u64) -> Result<Json> {
        self.stop.check()?;
        let notice = method.starts_with("notifications/");
        let mut msg = json!({"jsonrpc":"2.0","method":method,"params":params});
        if !notice {
            self.seq += 1;
            msg["id"] = json!(self.seq);
        }
        let timeout = Duration::from_secs(secs.clamp(1, 900));
        let reply = match &mut self.pipe {
            Pipe::Http(client) => client.send(&msg, timeout)?,
            Pipe::Stdio(_, tx, rx) => {
                let mut bytes = serde_json::to_vec(&msg)?;
                ensure!(bytes.len() as u64 <= MAX, "MCP request too large");
                bytes.push(b'\n');
                tx.try_send(bytes)
                    .map_err(|_| anyhow::anyhow!("MCP input unavailable"))?;
                if notice {
                    return Ok(Json::Null);
                }
                let start = Instant::now();
                loop {
                    self.stop.check()?;
                    ensure!(start.elapsed() < timeout, "MCP request timed out");
                    match rx.recv_timeout(Duration::from_millis(80)) {
                        Ok(v) if v["id"] == self.seq => break v,
                        Err(mpsc::RecvTimeoutError::Disconnected) => bail!("MCP server exited"),
                        _ => {}
                    }
                }
            }
        };
        if notice {
            return Ok(Json::Null);
        }
        ensure!(reply["id"] == self.seq, "Mismatched MCP response");
        if let Some(err) = reply.get("error") {
            bail!("MCP: {}", redact(clip(string(&err["message"]), 350)))
        }
        reply.get("result").cloned().context("Missing MCP result")
    }
    pub fn list(&mut self) -> Result<Vec<Json>> {
        let mut tools = vec![];
        let mut p = json!({});
        let mut seen = std::collections::HashSet::new();
        for _ in 0..16 {
            let value = self.request("tools/list", p.clone(), 15)?;
            for spec in array(&value["tools"]) {
                ensure!(tools.len() < 256, "Too many MCP tools");
                if spec.to_string().len() <= 65536 {
                    tools.push(spec.clone());
                }
            }
            let cursor = string(&value["nextCursor"]);
            if cursor.is_empty() {
                return Ok(tools);
            }
            ensure!(
                cursor.len() < 4096 && seen.insert(cursor.to_owned()),
                "MCP pagination cycle"
            );
            p["cursor"] = json!(cursor)
        }
        bail!("MCP tool list exceeded page limit")
    }
}
#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn stream_skips_notifications_and_joins_fragments() -> Result<()> {
        let input=b"event: message\ndata: {\"method\":\"notification\"}\n\ndata: {\"id\":3,\ndata: \"result\":{\"ok\":true}}\n\n";
        assert_eq!(sse(&input[..], &json!(3))?["result"]["ok"], true);
        assert!(sse(&input[..], &json!(4)).is_err());
        Ok(())
    }
}
