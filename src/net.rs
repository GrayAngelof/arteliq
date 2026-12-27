//! HTTP helpers for synchronous worker threads, never the async request reactor.
use crate::{Json, Result, events::redact, routing, util::*};
use anyhow::{Context, ensure};
use reqwest::blocking::{Client, RequestBuilder};
use std::{io::Read, time::Duration};

pub fn client(base: &str, secs: u64) -> Result<Client> {
    let url = url::Url::parse(base)?;
    ensure!(
        matches!(url.scheme(), "http" | "https")
            && url.username().is_empty()
            && url.password().is_none(),
        "Invalid service URL"
    );
    let mut builder = Client::builder()
        .user_agent(concat!("Arteliq/", env!("CARGO_PKG_VERSION")))
        .timeout(Duration::from_secs(secs.clamp(1, 7200)))
        .connect_timeout(Duration::from_secs(12))
        .redirect(reqwest::redirect::Policy::none());
    if routing::local(base) {
        builder = builder.no_proxy();
    }
    Ok(builder.build()?)
}
pub fn send(req: RequestBuilder) -> Result<Json> {
    let mut resp = req.send().map_err(|e| e.without_url())?;
    let status = resp.status();
    let mut buf = vec![];
    (&mut resp).take(32_000_001).read_to_end(&mut buf)?;
    ensure!(buf.len() <= 32_000_000, "Response exceeds 32 MB");
    if !status.is_success() {
        let mut v: Json = serde_json::from_slice(&buf).unwrap_or_default();
        crate::events::clean(&mut v);
        let text = v["error"]["message"]
            .as_str()
            .or_else(|| v["error"].as_str())
            .or_else(|| v["description"].as_str())
            .unwrap_or("");
        anyhow::bail!("HTTP {status} {}", redact(clip(text, 480)));
    }
    serde_json::from_slice(&buf).context("Service returned invalid JSON")
}
