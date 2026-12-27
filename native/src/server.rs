//! Local HTTP transport. Only the child owns the agent kernel and project state.
use axum::{
    body::{to_bytes, Body},
    extract::{Request, State},
    http::{header, HeaderMap, Method, StatusCode},
    response::{IntoResponse, Response},
    Router,
};
use std::{
    ffi::OsString,
    io,
    net::IpAddr,
    path::{Path, PathBuf},
    process::Stdio,
    sync::Arc,
    time::Duration,
};
use tokio::{
    io::{AsyncBufReadExt, AsyncReadExt, AsyncWriteExt, BufReader},
    net::{TcpListener, UnixStream},
    process::Command,
    signal::unix::{signal, SignalKind},
    sync::Semaphore,
    time::timeout,
};
use tokio_util::io::ReaderStream;

const MAX_BODY: usize = 1_000_000;
struct App {
    socket: PathBuf,
    web: PathBuf,
    slots: Semaphore,
}

fn local(headers: &HeaderMap) -> bool {
    let mut hosts = headers.get_all(header::HOST).iter();
    let Some(host) = hosts.next().and_then(|v| v.to_str().ok()) else {
        return false;
    };
    if hosts.next().is_some() {
        return false;
    }
    let Ok(authority) = host.parse::<axum::http::uri::Authority>() else {
        return false;
    };
    if host.contains('@') {
        return false;
    }
    let name = authority.host().trim_matches(['[', ']']);
    name.eq_ignore_ascii_case("localhost") || name.parse::<IpAddr>().is_ok_and(|a| a.is_loopback())
}

fn error(code: StatusCode, msg: &str) -> Response {
    (
        code,
        [
            (header::CONTENT_TYPE, "application/json; charset=utf-8"),
            (header::CACHE_CONTROL, "no-store"),
        ],
        serde_json::json!({"error":msg}).to_string(),
    )
        .into_response()
}

async fn asset(root: &Path, path: &str) -> Option<Response> {
    let rel = match path {
        "/" => "index.html",
        "/favicon.ico" | "/favicon.svg" => "static/favicon.svg",
        "/manifest.webmanifest" => "static/manifest.webmanifest",
        "/sw.js" => "static/sw.js",
        p if p.starts_with("/static/") => &p[1..],
        _ => return None,
    };
    if rel
        .split('/')
        .any(|s| s.is_empty() || s.starts_with('.') || s.contains('%') || s.contains('\\'))
    {
        return None;
    }
    let actual = tokio::fs::canonicalize(root.join(rel)).await.ok()?;
    if !actual.starts_with(root)
        || (rel.starts_with("static/") && !actual.starts_with(root.join("static")))
    {
        return None;
    }
    let mime = match actual.extension()?.to_str()? {
        "html" => "text/html; charset=utf-8",
        "css" => "text/css; charset=utf-8",
        "js" => "text/javascript; charset=utf-8",
        "webmanifest" => "application/manifest+json",
        "svg" => "image/svg+xml",
        "png" => "image/png",
        "woff2" => "font/woff2",
        _ => return None,
    };
    let data = tokio::fs::read(actual).await.ok()?;
    let cache = if path.starts_with("/static/") || path.starts_with("/favicon.") {
        "public, max-age=86400"
    } else {
        "no-cache"
    };
    let mut res = Response::builder()
        .header(header::CONTENT_TYPE, mime)
        .header(header::CACHE_CONTROL, cache)
        .header("x-content-type-options", "nosniff");
    if path == "/" {
        res = res
            .header("x-frame-options", "DENY")
            .header("referrer-policy", "no-referrer")
    }
    if path == "/sw.js" {
        res = res.header("service-worker-allowed", "/")
    }
    res.body(Body::from(data)).ok()
}

async fn forward(socket: &Path, req: Request) -> io::Result<Response> {
    let (parts, body) = req.into_parts();
    let data = match timeout(Duration::from_secs(30), to_bytes(body, MAX_BODY)).await {
        Ok(Ok(data)) => data,
        Ok(Err(_)) => {
            return Ok(error(
                StatusCode::PAYLOAD_TOO_LARGE,
                "bad or oversized request body",
            ))
        }
        Err(_) => return Ok(error(StatusCode::REQUEST_TIMEOUT, "request timeout")),
    };
    let fields: Vec<_> = parts
        .headers
        .iter()
        .filter(|(key, _)| {
            !matches!(
                key.as_str(),
                "content-length" | "connection" | "transfer-encoding"
            )
        })
        .map(|(k, v)| (k.as_str(), String::from_utf8_lossy(v.as_bytes())))
        .collect();
    let target = parts.uri.path_and_query().map_or("/", |v| v.as_str());
    let mut meta = serde_json::to_vec(&(parts.method.as_str(), target, fields, data.len()))?;
    meta.push(b'\n');
    let mut stream = UnixStream::connect(socket).await?;
    stream.write_all(&meta).await?;
    stream.write_all(&data).await?;
    let mut reader = BufReader::new(stream);
    let mut line = Vec::new();
    (&mut reader)
        .take(131072)
        .read_until(b'\n', &mut line)
        .await?;
    if line.last() != Some(&b'\n') {
        return Err(io::Error::other("missing worker response"));
    }
    let (status, headers): (u16, Vec<(String, String)>) = serde_json::from_slice(&line)?;
    let mut res = Response::builder().status(status);
    for (k, v) in headers {
        if !matches!(
            k.to_ascii_lowercase().as_str(),
            "connection" | "transfer-encoding"
        ) {
            res = res.header(k, v);
        }
    }
    res.body(Body::from_stream(ReaderStream::new(reader)))
        .map_err(io::Error::other)
}

async fn dispatch(State(app): State<Arc<App>>, req: Request) -> Response {
    if !local(req.headers()) {
        return error(StatusCode::MISDIRECTED_REQUEST, "unknown host");
    }
    if req.method() != Method::GET && req.method() != Method::POST {
        return error(StatusCode::METHOD_NOT_ALLOWED, "unsupported method");
    }
    if req.method() == Method::GET {
        if let Some(response) = asset(&app.web, req.uri().path()).await {
            return response;
        }
    }
    let Ok(_slot) = app.slots.try_acquire() else {
        return error(StatusCode::SERVICE_UNAVAILABLE, "busy");
    };
    forward(&app.socket, req)
        .await
        .unwrap_or_else(|_| error(StatusCode::BAD_GATEWAY, "worker unavailable"))
}

pub fn cli(args: &[OsString]) -> Option<(u16, bool)> {
    let background = args.first()?.to_str()? == "__desktop-web";
    if !background && args[0] != "web" {
        return None;
    }
    let port = match &args[1..] {
        [] => super::default_port(),
        [flag, value] if flag == "--port" => value.to_str()?.parse().ok()?,
        [opt] => opt.to_str()?.strip_prefix("--port=")?.parse().ok()?,
        _ => return None,
    };
    Some((port, background))
}

#[tokio::main(flavor = "multi_thread", worker_threads = 2)]
pub async fn serve(py: &Path, port: u16, background: bool) -> io::Result<i32> {
    let dir = tempfile::Builder::new()
        .prefix("arteliq-")
        .permissions(std::os::unix::fs::PermissionsExt::from_mode(0o700))
        .tempdir_in("/tmp")?;
    let socket = dir.path().join("api");
    let listener = TcpListener::bind(("127.0.0.1", port)).await?;
    let mut child = Command::from(super::python(py, include_str!("worker.py"))?)
        .arg(&socket)
        .arg(if background {
            "background"
        } else {
            "foreground"
        })
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .kill_on_drop(true)
        .spawn()?;
    let parent_pipe = child.stdin.take();
    let mut channel = BufReader::new(child.stdout.take().unwrap());
    let mut line = String::new();
    if timeout(Duration::from_secs(25), channel.read_line(&mut line)).await?? == 0 {
        let status = child.wait().await?;
        return Ok(status.code().unwrap_or(1));
    }
    let web: PathBuf = serde_json::from_str(&line)?;
    let app = Arc::new(App {
        socket,
        web: web.canonicalize()?,
        slots: Semaphore::new(64),
    });
    let router = Router::new().fallback(dispatch).with_state(app);
    let mut term = signal(SignalKind::terminate())?;
    let mut interrupt = signal(SignalKind::interrupt())?;
    println!("Arteliq · http://{}/", listener.local_addr()?);
    let result = tokio::select! {
        result=axum::serve(listener,router)=>result,
        status=child.wait()=>return Ok(status?.code().unwrap_or(1)),
        _=term.recv()=>Ok(()),
        _=interrupt.recv()=>Ok(()),
    };
    drop(parent_pipe);
    if timeout(Duration::from_secs(5), child.wait()).await.is_err() {
        child.kill().await?
    }
    result.map(|_| 0)
}
