//! Real JSON-RPC exchanges. The executable doubles as a small external
//! tool server in a separate process and does not need Node or a shell.
use arteliq::{
    Json, Result,
    config::Config,
    process::Stop,
    project::{Create, Project},
    tools::Context,
};
use serde_json::json;
use std::{
    io::{BufRead, BufReader, Read, Write},
    net::TcpListener,
    thread,
};
fn rpc(msg: &Json) -> Json {
    let res = match msg["method"].as_str().unwrap_or_default() {
        "initialize" => json!({"protocolVersion":"2025-06-18","capabilities":{"tools":{}}}),
        "tools/list" if msg["params"]["cursor"].is_null() => {
            json!({"tools":[{"name":"say.hi","inputSchema":{"properties":{"msg":{"type":"string"}},"required":["msg"]}},{"name":"say_hi"}],"nextCursor":"more"})
        }
        "tools/list" if std::env::var_os("LOOP_CURSOR").is_some() => {
            json!({"nextCursor":"more","tools":[]})
        }
        "tools/list" => {
            json!({"tools":[{"name":"change","annotations":{"destructiveHint":true}},{"name":"fail"},{"name":"info"}]})
        }
        "tools/call" => match msg["params"]["name"].as_str().unwrap_or_default() {
            "say.hi" => {
                json!({"content":[{"type":"text","text":msg["params"]["arguments"]["msg"]}]})
            }
            "info" => {
                json!({"structuredContent":{"label":std::env::var("DEMO").unwrap_or_default(),"home_leaked":std::env::var_os("EXT_PRIVATE_SENTINEL").is_some()}})
            }
            _ => json!({"isError":true,"content":[{"type":"text","text":"failed by design"}]}),
        },
        _ => return Json::Null,
    };
    json!({"jsonrpc":"2.0","id":msg["id"],"result":res})
}
#[test]
fn stdio_helper() {
    if std::env::var("ARTEL_TEST_RPC").is_err() {
        return;
    }
    println!();
    for line in std::io::stdin()
        .lock()
        .lines()
        .map_while(std::result::Result::ok)
    {
        let msg: Json = serde_json::from_str(&line).unwrap();
        let v = rpc(&msg);
        if !v.is_null() {
            println!("{v}");
            std::io::stdout().flush().unwrap();
        }
    }
}
fn connect(root: &std::path::Path, servers: Json, role: &str) -> Result<Context> {
    let cfg = Config::at(root.to_owned(), None)?
        .override_with(json!({"mcp_servers":servers,"provider":"scripted"}));
    let p = Project::create(&cfg, "rpc", Create::default())?;
    let mut ctx = Context::new(&p, role, &p.shared, &p.shared, &Stop::default())?;
    ctx.extensions()?;
    Ok(ctx)
}
fn spec() -> Json {
    json!({"command":std::env::current_exe().unwrap(),"args":["--exact","stdio_helper","--nocapture"],"env":{"ARTEL_TEST_RPC":"1","DEMO":"configured"},"allow":["reviewer","worker"],"read_only":true})
}
#[test]
fn stdio_schema_pagination_roles_and_cli_bridge() -> Result<()> {
    let d = tempfile::tempdir()?;
    let mut ctx = connect(d.path(), json!({"local":spec()}), "reviewer")?;
    assert!(
        ctx.names.contains(&"mcp__local__say_hi".to_owned()),
        "{:?}",
        ctx.names
    );
    assert!(!ctx.names.contains(&"mcp__local__change".to_owned()));
    assert!(
        ctx.specs()
            .iter()
            .any(|s| s["name"] == "mcp__local__say_hi" && s["inputSchema"]["required"][0] == "msg")
    );
    assert!(ctx.call("mcp__local__say_hi", json!({}))?.is_error);
    let v = ctx.call("mcp__local__say_hi", json!({"msg":"проверка"}))?;
    assert!(!v.is_error && v.text.contains("проверка"), "{}", v.text);
    let v = ctx.call("mcp__local__info", json!({}))?;
    assert!(v.text.contains("configured"));
    let v = ctx.call("mcp__local__fail", json!({}))?;
    assert!(v.is_error && v.text.contains("failed by design"));
    assert!(
        ctx.p
            .log
            .all()?
            .iter()
            .any(|e| e["kind"] == "mcp/call" && e["tool"] == "say.hi")
    );
    Ok(())
}
#[test]
fn loops_cannot_publish_partial_tools() -> Result<()> {
    let d = tempfile::tempdir()?;
    let mut s = spec();
    s["env"]["LOOP_CURSOR"] = json!("1");
    let ctx = connect(d.path(), json!({"bad":s}), "worker")?;
    assert!(!ctx.names.iter().any(|v| v.starts_with("mcp__")));
    assert!(
        ctx.p
            .log
            .all()?
            .iter()
            .any(|e| e["kind"] == "mcp/unavailable"
                && e["error"].as_str().is_some_and(|s| s.contains("cycle")))
    );
    Ok(())
}
#[test]
fn streamable_http_keeps_session_and_never_logs_headers() -> Result<()> {
    let listener = TcpListener::bind(("127.0.0.1", 0))?;
    let addr = listener.local_addr()?;
    let t = thread::spawn(move || -> Result<()> {
        for i in 0..6 {
            let (mut socket, _) = listener.accept()?;
            let mut r = BufReader::new(&mut socket);
            let mut line = String::new();
            let mut headers = String::new();
            while r.read_line(&mut line)? > 0 {
                if line.trim().is_empty() {
                    break;
                }
                headers.push_str(&line.to_ascii_lowercase());
                line.clear();
            }
            assert!(headers.contains("x-service: local-demo"));
            if i > 0 {
                assert!(headers.contains("mcp-session-id: session-123"))
            }
            if i == 5 {
                assert!(headers.starts_with("delete "));
                socket.write_all(b"HTTP/1.1 204 No Content\r\nConnection: close\r\n\r\n")?;
                break;
            }
            let len = headers
                .lines()
                .find_map(|s| s.strip_prefix("content-length: "))
                .unwrap()
                .parse::<usize>()?;
            let mut buf = vec![0; len];
            r.read_exact(&mut buf)?;
            let out = rpc(&serde_json::from_slice(&buf)?);
            let (ty, body) = if i == 4 {
                (
                    "text/event-stream",
                    format!("event: message\ndata: {out}\n\n"),
                )
            } else {
                ("application/json", out.to_string())
            };
            write!(
                socket,
                "HTTP/1.1 200 OK\r\nConnection: close\r\nContent-Type: {ty}\r\nMcp-Session-Id: session-123\r\nContent-Length: {}\r\n\r\n{body}",
                body.len()
            )?;
        }
        Ok(())
    });
    let d = tempfile::tempdir()?;
    let mut ctx = connect(
        d.path(),
        json!({"web":{"url":format!("http://{addr}/mcp"),"allow":"worker","headers":{"X-Service":"local-demo"}}}),
        "worker",
    )?;
    let v = ctx.call("mcp__web__say_hi", json!({"msg":"done"}))?;
    assert!(!v.is_error && v.text.contains("done"), "{}", v.text);
    assert!(!json!(ctx.p.log.all()?).to_string().contains("local-demo"));
    drop(ctx);
    t.join().unwrap()?;
    Ok(())
}
