use super::{
    State,
    auth::{self, Login},
    files, loopback, routes,
};
use crate::{
    Json, Result, VERSION,
    events::{Log, redact},
    util::*,
};
use anyhow::ensure;
use axum::{
    body::{Body, to_bytes},
    extract::{ConnectInfo, Request, State as Data},
    http::{HeaderMap, Method, StatusCode, header, uri::Authority},
    response::{
        IntoResponse, Response,
        sse::{Event, KeepAlive, Sse},
    },
};
use percent_encoding::percent_decode_str;
use serde_json::json;
use std::{
    collections::HashMap,
    convert::Infallible,
    fs::File,
    io::{Seek, SeekFrom},
    net::{IpAddr, SocketAddr},
    time::Duration,
};
use tokio::io::AsyncReadExt;
use tokio_stream::wrappers::ReceiverStream;
use tokio_util::io::ReaderStream;

pub(super) struct Http {
    pub headers: HeaderMap,
    pub path: Vec<String>,
    pub query: HashMap<String, String>,
    pub body: Json,
    pub post: bool,
    pub peer: SocketAddr,
}
impl Http {
    pub fn header(&self, k: &str) -> &str {
        self.headers
            .get(k)
            .and_then(|h| h.to_str().ok())
            .unwrap_or("")
    }
    pub fn q(&self, k: &str) -> &str {
        self.query.get(k).map_or("", String::as_str)
    }
    pub fn sid(&self) -> &str {
        auth::session(self.header("cookie"))
    }
    pub fn client(&self) -> IpAddr {
        let peer = self.peer.ip();
        if peer.is_loopback()
            && let Some(ip) = self
                .header("x-forwarded-for")
                .rsplit(',')
                .next()
                .and_then(|v| v.trim().parse().ok())
        {
            return ip;
        }
        peer
    }
    fn secure(&self) -> bool {
        self.peer.ip().is_loopback()
            && self
                .header("x-forwarded-proto")
                .split(',')
                .next()
                .is_some_and(|v| v.trim().eq_ignore_ascii_case("https"))
    }
    fn same_origin(&self, remote: bool) -> bool {
        if !self
            .header("content-type")
            .split(';')
            .next()
            .is_some_and(|v| v.trim().eq_ignore_ascii_case("application/json"))
        {
            return false;
        }
        let origin = self.header("origin");
        if !self.headers.contains_key("origin") {
            return true;
        }
        let Some((scheme, host)) = origin.split_once("://") else {
            return false;
        };
        if !matches!(scheme, "http" | "https")
            || host.is_empty()
            || host.contains(['@', '/', '?', '#'])
        {
            return false;
        }
        host.eq_ignore_ascii_case(self.header("host"))
            || (remote
                && self.peer.ip().is_loopback()
                && host.eq_ignore_ascii_case(
                    self.header("x-forwarded-host")
                        .split(',')
                        .next()
                        .unwrap_or("")
                        .trim(),
                ))
    }
    fn cookie(&self, sid: &str, age: u64) -> String {
        format!(
            "artel_session={sid}; Path=/; HttpOnly; SameSite=Strict; Max-Age={age}{}",
            if self.secure() { "; Secure" } else { "" }
        )
    }
}
pub(super) fn reply(status: u16, v: Json) -> Response {
    (StatusCode::from_u16(status).unwrap(), axum::Json(v)).into_response()
}
pub(super) fn ok(v: Json) -> Response {
    reply(200, v)
}
pub(super) fn fail(status: u16, msg: &str) -> Response {
    reply(status, json!({"error":msg}))
}
fn redirect(loc: &'static str) -> Response {
    (StatusCode::FOUND, [(header::LOCATION, loc)]).into_response()
}
pub(super) async fn serve(
    Data(app): Data<State>,
    ConnectInfo(peer): ConnectInfo<SocketAddr>,
    req: Request,
) -> Response {
    let instance = (peer.ip().is_loopback() && req.uri().path() == "/api/version")
        .then(|| app.instance.clone());
    let mut result = match dispatch(app, peer, req).await {
        Ok(r) => r,
        Err(e) => fail(400, &redact(clip(&format!("{e:#}"), 1400))),
    };
    let headers = result.headers_mut();
    headers
        .entry(header::CACHE_CONTROL)
        .or_insert("no-store".parse().unwrap());
    headers.insert("x-content-type-options", "nosniff".parse().unwrap());
    headers.insert("referrer-policy", "no-referrer".parse().unwrap());
    headers.insert("x-arteliq-version", VERSION.parse().unwrap());
    if let Some(instance) = instance {
        headers.insert("x-arteliq-instance", instance.parse().unwrap());
    }
    result
}
async fn dispatch(app: State, peer: SocketAddr, req: Request) -> Result<Response> {
    let (parts, body) = req.into_parts();
    let post = parts.method == Method::POST;
    if !post && parts.method != Method::GET && parts.method != Method::HEAD {
        return Ok(fail(405, "Unsupported method"));
    }
    let mut path = vec![];
    for v in parts
        .uri
        .path()
        .trim_matches('/')
        .split('/')
        .filter(|v| !v.is_empty())
    {
        let decoded = percent_decode_str(v).decode_utf8()?.into_owned();
        ensure!(
            component(&decoded) && !decoded.chars().any(char::is_control),
            "Invalid path"
        );
        path.push(decoded);
    }
    let query = url::form_urlencoded::parse(parts.uri.query().unwrap_or("").as_bytes())
        .into_owned()
        .collect();
    let mut r = Http {
        headers: parts.headers,
        path,
        query,
        body: json!({}),
        post,
        peer,
    };
    if app.auth.is_none()
        && !r
            .header("host")
            .parse::<Authority>()
            .is_ok_and(|v| loopback(v.host()) && !v.as_str().contains('@'))
    {
        return Ok(fail(421, "Unknown host"));
    }
    if post {
        if !r.same_origin(app.auth.is_some()) {
            return Ok(fail(403, "Same-origin JSON required"));
        }
        let bytes =
            match tokio::time::timeout(Duration::from_secs(12), to_bytes(body, 1_000_000)).await {
                Ok(Ok(data)) => data,
                Ok(Err(_)) => return Ok(fail(413, "Request body too large")),
                Err(_) => return Ok(fail(408, "Body timeout")),
            };
        if !bytes.is_empty() {
            r.body = serde_json::from_slice(&bytes)?;
            ensure!(r.body.is_object(), "Expected a JSON object");
        }
    }
    let mut response = tokio::task::spawn_blocking(move || authorize(&app, &r)).await??;
    if parts.method == Method::HEAD {
        *response.body_mut() = Body::empty();
    }
    Ok(response)
}

fn authorize(app: &State, req: &Http) -> Result<Response> {
    let path = req.path.iter().map(String::as_str).collect::<Vec<_>>();
    let auth = app.auth.as_ref();
    let remote = auth.is_some();
    let signed = auth.is_none_or(|a| a.valid(req.sid()));
    match (req.post, path.as_slice()) {
        (false, ["api", "auth", "status"]) => {
            return Ok(ok(
                json!({"remote":remote,"authed":signed,"secure":req.secure(),
              "insecure":remote&&!req.secure()&&!req.client().is_loopback(),"session_days":auth.map(|a|a.ttl as f64/86400.)}),
            ));
        }
        (true, ["api", "auth", "login"]) => {
            let Some(a) = auth else {
                return Ok(ok(json!({"ok":true,"remote":false})));
            };
            match a.login(string(&req.body["token"]).trim(), req.client())? {
                Login::Wrong => return Ok(fail(401, "Wrong token")),
                Login::Wait(n) => {
                    let mut out = reply(429, json!({"error":"Too many attempts","retry_after":n}));
                    out.headers_mut().insert(header::RETRY_AFTER, n.into());
                    return Ok(out);
                }
                Login::Success(sid) => {
                    let mut out = ok(json!({"ok":true}));
                    out.headers_mut()
                        .insert(header::SET_COOKIE, req.cookie(&sid, a.ttl).parse()?);
                    return Ok(out);
                }
            }
        }
        (true, ["api", "auth", "logout"]) => {
            if let Some(a) = auth {
                a.logout(req.sid())?;
            }
            let mut out = ok(json!({"ok":true}));
            out.headers_mut()
                .insert(header::SET_COOKIE, req.cookie("", 0).parse()?);
            return Ok(out);
        }
        (false, ["login"]) if signed => return Ok(redirect("/")),
        (
            false,
            ["login" | "manifest.webmanifest" | "sw.js" | "favicon.ico" | "favicon.svg"]
            | ["static", ..],
        ) => {}
        (false, ["api", "projects", id, "preview", key, tail @ ..]) if key.starts_with('@') => {
            if !auth.is_some_and(|a| a.preview_ok(&key[1..], id, &tail.join("/"))) {
                return Ok(fail(401, "Invalid preview link"));
            }
        }
        _ if !signed => {
            return Ok(if path.first() == Some(&"api") {
                fail(401, "Login required")
            } else {
                redirect("/login")
            });
        }
        _ => {}
    }
    if req.post {
        routes::post(app, req, &path)
    } else {
        routes::get(app, req, &path)
    }
}
pub(super) fn sse(app: &State, req: &Http, log: Log) -> Result<Response> {
    let header = req.header("last-event-id").parse::<u64>().unwrap_or(0);
    let mut after = header.max(req.q("after").parse().unwrap_or_default());
    let sid = req.sid().to_owned();
    let app = app.clone();
    let (tx, rx) = tokio::sync::mpsc::channel::<std::result::Result<Event, Infallible>>(128);
    tokio::spawn(async move {
        while !app.runner.shutdown.cancelled() && !tx.is_closed() {
            let (app2, sid2, log2) = (app.clone(), sid.clone(), log.clone());
            let batch = tokio::task::spawn_blocking(move || -> Result<Vec<Json>> {
                if let Some(auth) = &app2.auth {
                    ensure!(auth.valid(&sid2), "Session expired")
                }
                if log2.seq()? > after {
                    log2.read(after, 500, &[])
                } else {
                    Ok(vec![])
                }
            })
            .await;
            let Ok(Ok(batch)) = batch else { break };
            let full = batch.len() >= 500;
            for row in batch {
                after = number(&row["seq"]);
                let event = Event::default().id(after.to_string()).data(row.to_string());
                if !matches!(
                    tokio::time::timeout(Duration::from_secs(5), tx.send(Ok(event))).await,
                    Ok(Ok(_))
                ) {
                    return;
                }
            }
            if !full {
                tokio::time::sleep(Duration::from_millis(500)).await;
            }
        }
    });
    Ok(Sse::new(ReceiverStream::new(rx))
        .keep_alive(
            KeepAlive::new()
                .interval(Duration::from_secs(15))
                .text("ping"),
        )
        .into_response())
}
pub(super) fn stream(
    req: &Http,
    mut f: File,
    name: &str,
    preview: bool,
    download: bool,
) -> Result<Response> {
    let size = f.metadata()?.len();
    let mut partial = false;
    let (start, length) = if let Some(range) = req.headers.get(header::RANGE) {
        let Some((start, end)) = files::range(range.to_str()?, size) else {
            return Ok(Response::builder()
                .status(416)
                .header(header::CONTENT_RANGE, format!("bytes */{size}"))
                .body(Body::empty())?);
        };
        partial = true;
        (start, end - start + 1)
    } else {
        (0, size)
    };
    let ext = files::extension(name);
    let kind = if !preview && matches!(ext.as_str(), "htm" | "html" | "xhtml" | "xml") {
        "text/plain; charset=utf-8"
    } else if ext == "mjs" || ext == "js" {
        "text/javascript; charset=utf-8"
    } else if ext == "md" {
        "text/plain; charset=utf-8"
    } else {
        mime_guess::from_path(name)
            .first_raw()
            .unwrap_or("application/octet-stream")
    };
    let mut b = Response::builder()
        .status(if partial { 206 } else { 200 })
        .header(header::CONTENT_TYPE, kind)
        .header(header::ACCEPT_RANGES, "bytes")
        .header(header::CONTENT_LENGTH, length);
    if partial {
        b = b.header(
            header::CONTENT_RANGE,
            format!("bytes {start}-{}/{size}", start + length - 1),
        );
    }
    if download {
        b = b.header(header::CONTENT_DISPOSITION, files::attachment(name));
    }
    if preview || ext != "pdf" || download {
        b = b.header(
            header::CONTENT_SECURITY_POLICY,
            if preview {
                "sandbox allow-scripts; frame-ancestors 'self'"
            } else {
                "sandbox"
            },
        );
    }
    f.seek(SeekFrom::Start(start))?;
    let stream = ReaderStream::new(tokio::fs::File::from_std(f).take(length));
    Ok(b.body(Body::from_stream(stream))?)
}
