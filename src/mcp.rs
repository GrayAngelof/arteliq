//! Stdio MCP transport for subscription CLIs. The CLI starts this same binary.
//! One private capability per invocation is passed by filename. An authenticated
//! loopback socket allows the host to remain the sole owner of the agent state.
use crate::{Json, Result, VERSION, util::*};
use anyhow::{Context, bail, ensure};
use serde_json::json;
use std::{
    io::{self, BufRead, BufReader, Read, Write},
    net::{SocketAddr, TcpListener, TcpStream},
    path::{Path, PathBuf},
    time::Duration,
};
use subtle::ConstantTimeEq;

pub const PROTOCOL: &str = "2025-06-18";
const MAX_LINE: u64 = 8_000_000;
pub fn line(input: &mut impl BufRead, max: u64) -> Result<Option<Vec<u8>>> {
    let mut data = vec![];
    if input.take(max + 1).read_until(b'\n', &mut data)? == 0 {
        return Ok(None);
    }
    ensure!((data.len() as u64) <= max, "MCP input too long");
    Ok(Some(data))
}
fn receive(sock: &TcpStream) -> Result<Json> {
    let mut r = BufReader::new(sock);
    let raw = line(&mut r, MAX_LINE)?.context("Missing bridge message")?;
    Ok(serde_json::from_slice(&raw)?)
}
fn reply(id: &Json, result: Json) -> Json {
    json!({"jsonrpc":"2.0","id":id,"result":result})
}
fn error(id: &Json, code: i64, message: &str) -> Json {
    json!({"jsonrpc":"2.0","id":id,"error":{"code":code,"message":message}})
}
fn rpc(msg: &Json, mut host: impl FnMut(&Json) -> Result<Json>) -> Option<Json> {
    let id = &msg["id"];
    if id.is_null() {
        return None;
    }
    let method = string(&msg["method"]);
    let result = match method {
        "initialize" => {
            json!({"protocolVersion":msg["params"]["protocolVersion"].as_str().unwrap_or(PROTOCOL),"capabilities":{"tools":{}},"serverInfo":{"name":"artel","version":VERSION}})
        }
        "ping" => json!({}),
        "tools/list" | "tools/call" => match host(msg) {
            Ok(v) => v,
            Err(_) => return Some(error(id, -32603, "Arteliq bridge unavailable")),
        },
        _ => return Some(error(id, -32601, "Method not found")),
    };
    Some(reply(id, result))
}
pub fn proxy(path: &Path) -> Result<()> {
    let cfg: Json = serde_json::from_slice(&read_limited(path, 4096)?)?;
    let port = u16::try_from(number(&cfg["port"]))?;
    let token = string(&cfg["capability"]);
    ensure!(token.len() == 64 && port != 0, "Invalid bridge credentials");
    let addr = SocketAddr::from(([127, 0, 0, 1], port));
    let mut input = io::stdin().lock();
    let mut output = io::stdout().lock();
    while let Some(raw) = line(&mut input, MAX_LINE)? {
        let Ok(msg) = serde_json::from_slice::<Json>(&raw) else {
            continue;
        };
        let response = rpc(&msg, |request| {
            let mut stream = TcpStream::connect_timeout(&addr, Duration::from_secs(5))?;
            stream.set_read_timeout(Some(Duration::from_secs(3600)))?;
            stream.set_write_timeout(Some(Duration::from_secs(30)))?;
            writeln!(stream, "{}", json!({"key":token,"request":request}))?;
            receive(&stream)
        });
        if let Some(v) = response {
            writeln!(output, "{v}")?;
            output.flush()?;
        }
    }
    Ok(())
}
pub struct Bridge {
    socket: TcpListener,
    key: String,
    pub path: PathBuf,
}
pub struct Request {
    sock: TcpStream,
    pub msg: Json,
}
impl Request {
    pub fn send(mut self, result: &Json) -> Result<()> {
        writeln!(self.sock, "{result}")?;
        Ok(())
    }
}
impl Bridge {
    pub fn open(dir: &Path) -> Result<Self> {
        let socket = TcpListener::bind(("127.0.0.1", 0))?;
        socket.set_nonblocking(true)?;
        let key = format!("{}{}", uid(), uid());
        let path = dir.join("connection.json");
        write_json(
            &path,
            &json!({"capability":key,"port":socket.local_addr()?.port()}),
        )?;
        Ok(Self { socket, key, path })
    }
    pub fn next_request(&self) -> Result<Option<Request>> {
        let (sock, addr) = match self.socket.accept() {
            Ok(p) => p,
            Err(e) if e.kind() == io::ErrorKind::WouldBlock => return Ok(None),
            Err(e) => return Err(e.into()),
        };
        if !addr.ip().is_loopback() {
            return Ok(None);
        }
        sock.set_nonblocking(false)?;
        sock.set_read_timeout(Some(Duration::from_secs(2)))?;
        sock.set_write_timeout(Some(Duration::from_secs(15)))?;
        let Ok(mut data) = receive(&sock) else {
            return Ok(None);
        };
        if !bool::from(self.key.as_bytes().ct_eq(string(&data["key"]).as_bytes())) {
            return Ok(None);
        }
        let msg = data["request"].take();
        if !matches!(string(&msg["method"]), "tools/list" | "tools/call") {
            return Ok(None);
        }
        Ok(Some(Request { sock, msg }))
    }
}
pub fn tool_result(text: &str, failed: bool) -> Json {
    json!({"content":[{"type":"text","text":text}],"isError":failed})
}
pub fn unpack(result: &Json) -> Result<String> {
    let parts = array(&result["content"])
        .iter()
        .map(|b| {
            if b["type"] == "text" {
                string(&b["text"]).to_owned()
            } else {
                format!("[{}]", string(&b["type"]))
            }
        })
        .collect::<Vec<_>>();
    let text = if parts.is_empty() && !result["structuredContent"].is_null() {
        result["structuredContent"].to_string()
    } else {
        parts.join("\n")
    };
    if flag(&result["isError"]) {
        bail!("{text}");
    }
    Ok(text)
}
#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn negotiation_notifications_and_rpc_errors() {
        let msg = json!({"id":0,"method":"initialize","params":{"protocolVersion":"2025-03-26"}});
        assert_eq!(
            rpc(&msg, |_| panic!()).unwrap()["result"]["protocolVersion"],
            "2025-03-26"
        );
        assert!(rpc(&json!({"method":"notifications/initialized"}), |_| panic!()).is_none());
        let msg = json!({"method":"run","id":3});
        assert_eq!(rpc(&msg, |_| panic!()).unwrap()["error"]["code"], -32601);
        assert_eq!(
            rpc(&json!({"id":"xyz","method":"tools/list"}), |_| Ok(
                json!({"tools":[]})
            ))
            .unwrap()["id"],
            "xyz"
        );
    }
    #[test]
    fn independent_capabilities_and_invalid_frames() -> Result<()> {
        let tmp = tempfile::tempdir()?;
        let b = Bridge::open(tmp.path())?;
        let send = |key: &str| -> Result<TcpStream> {
            let mut stream = TcpStream::connect(b.socket.local_addr()?)?;
            writeln!(
                stream,
                "{}",
                json!({"key":key,"request":{"method":"tools/list","id":1}})
            )?;
            Ok(stream)
        };
        let _bad = send("untrusted")?;
        assert!(b.next_request()?.is_none());
        let stream = send(&b.key)?;
        let req = b.next_request()?.unwrap();
        req.send(&json!({"tools":[]}))?;
        assert_eq!(receive(&stream)?, json!({"tools":[]}));
        assert!(line(&mut &b"1234\n"[..], 3).is_err());
        Ok(())
    }
}
