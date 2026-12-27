//! End-to-end Rust dashboard test. Chrome's pipe is private to this child,
//! without a listening debug port, an extension, or a separate test driver.
use super::*;
use anyhow::{Context, ensure};
use std::{
    io::{self, Write},
    os::{
        fd::AsRawFd,
        unix::{net::UnixStream, process::CommandExt},
    },
    process::{Child, Command, Stdio},
};

struct Browser {
    child: Child,
    _profile: tempfile::TempDir,
    io: BufReader<UnixStream>,
    session: Option<String>,
    seq: u64,
    loaded: std::collections::HashSet<(String, String)>,
}
impl Drop for Browser {
    fn drop(&mut self) {
        let _ = self
            .io
            .get_mut()
            .write_all(b"{\"id\":0,\"method\":\"Browser.close\"}\0");
        let limit = Instant::now() + Duration::from_secs(3);
        while Instant::now() < limit {
            if matches!(self.child.try_wait(), Ok(Some(_))) {
                return;
            }
            thread::sleep(Duration::from_millis(25))
        }
        let _ = self.child.kill();
        let _ = self.child.wait();
    }
}
impl Browser {
    fn start() -> Result<Self> {
        let profile = tempfile::tempdir()?;
        let (host, pipe) = UnixStream::pair()?;
        host.set_read_timeout(Some(Duration::from_secs(20)))?;
        host.set_write_timeout(Some(Duration::from_secs(10)))?;
        let mut cmd =
            Command::new(std::env::var_os("ARTEL_TEST_CHROME").unwrap_or("google-chrome".into()));
        cmd.args([
            "--headless",
            "--no-first-run",
            "--remote-debugging-pipe",
            "--disable-background-networking",
            "--disable-sync",
            "--disable-default-apps",
            "--disable-extensions",
            "--no-default-browser-check",
            "--window-size=1240,850",
        ])
        .arg(format!("--user-data-dir={}", profile.path().display()))
        .arg("about:blank")
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null());
        let fd = pipe.as_raw_fd();
        // SAFETY: pipe is open through spawn(). After fork use only async-signal-safe
        // descriptor operations. Allocate above 4 to cope with fd == 3 or 4.
        unsafe {
            cmd.pre_exec(move || {
                let copy = libc::fcntl(fd, libc::F_DUPFD_CLOEXEC, 5);
                if copy < 0 || libc::dup2(copy, 3) < 0 || libc::dup2(copy, 4) < 0 {
                    return Err(io::Error::last_os_error());
                }
                Ok(())
            });
        }
        let child = cmd
            .spawn()
            .context("Set ARTEL_TEST_CHROME to Chrome or Chromium")?;
        drop(pipe);
        let mut s = Self {
            child,
            _profile: profile,
            io: BufReader::new(host),
            session: None,
            seq: 0,
            loaded: Default::default(),
        };
        let target = s.rpc("Target.createTarget", json!({"url":"about:blank"}))?;
        let session = s.rpc(
            "Target.attachToTarget",
            json!({"targetId":target["targetId"],"flatten":true}),
        )?;
        s.session = Some(session["sessionId"].as_str().context("No session")?.into());
        s.rpc("Runtime.enable", json!({}))?;
        s.rpc("Page.enable", json!({}))?;
        s.rpc("Page.setLifecycleEventsEnabled", json!({"enabled":true}))?;
        Ok(s)
    }
    fn receive(&mut self, name: &str) -> Result<Json> {
        let mut buf = Vec::new();
        ensure!(
            self.io.read_until(0, &mut buf)? > 0,
            "Chrome exited during {name}"
        );
        buf.pop();
        let row: Json = serde_json::from_slice(&buf)?;
        ensure!(
            row["method"] != "Runtime.exceptionThrown",
            "Browser exception: {}",
            row["params"]["exceptionDetails"]["text"]
        );
        // An event can even precede the reply to Page.navigate. A subframe
        // or the initial about:blank page must never satisfy this navigation.
        let p = &row["params"];
        if row["method"] == "Page.lifecycleEvent"
            && row["sessionId"].as_str() == self.session.as_deref()
            && p["name"] == "DOMContentLoaded"
            && let (Some(frame), Some(loader)) = (p["frameId"].as_str(), p["loaderId"].as_str())
        {
            self.loaded.insert((frame.to_owned(), loader.to_owned()));
        }
        Ok(row)
    }
    fn rpc(&mut self, name: &str, params: Json) -> Result<Json> {
        self.seq += 1;
        let mut req = json!({"id":self.seq,"method":name,"params":params});
        if let Some(sid) = &self.session {
            req["sessionId"] = json!(sid)
        }
        let mut wire = serde_json::to_vec(&req)?;
        wire.push(0);
        self.io.get_mut().write_all(&wire)?;
        loop {
            let row = self.receive(name)?;
            if row["id"] == self.seq {
                ensure!(row["error"].is_null(), "{name}: {}", row["error"]);
                return Ok(row["result"].clone());
            }
        }
    }
    fn goto(&mut self, url: &str) -> Result<()> {
        self.loaded.clear();
        let nav = self.rpc("Page.navigate", json!({"url":url}))?;
        ensure!(nav["errorText"].is_null(), "Failed to navigate");
        let document = (
            nav["frameId"].as_str().context("Missing frame")?.to_owned(),
            nav["loaderId"]
                .as_str()
                .context("Expected a new document")?
                .to_owned(),
        );
        let deadline = Instant::now() + Duration::from_secs(24);
        while !self.loaded.contains(&document) {
            ensure!(Instant::now() < deadline, "Timeout loading {url}");
            self.receive("DOMContentLoaded")?;
        }
        Ok(())
    }
    fn wait(&mut self, selector: &str) -> Result<u64> {
        let deadline = Instant::now() + Duration::from_secs(24);
        loop {
            let doc = self.rpc("DOM.getDocument", json!({"depth":0}))?;
            let node = self.rpc(
                "DOM.querySelector",
                json!({"nodeId":doc["root"]["nodeId"],"selector":selector}),
            )?;
            if let Some(id) = node["nodeId"].as_u64().filter(|v| *v > 0) {
                return Ok(id);
            }
            ensure!(Instant::now() < deadline, "Timeout waiting for {selector}");
            thread::sleep(Duration::from_millis(80))
        }
    }
    // A successful page load alone cannot detect a broken service worker.
    fn check_offline_assets(&mut self, origin: &str) -> Result<()> {
        let deadline = Instant::now() + Duration::from_secs(12);
        loop {
            let list = self.rpc(
                "CacheStorage.requestCacheNames",
                json!({"securityOrigin":origin}),
            )?;
            if let Some(found) = list["caches"].as_array().and_then(|a| {
                a.iter().find(|c| {
                    c["cacheName"]
                        .as_str()
                        .is_some_and(|s| s.starts_with("arteliq-browser-"))
                })
            }) {
                let entries = self.rpc(
                    "CacheStorage.requestEntries",
                    json!({"cacheId":found["cacheId"],"skipCount":0,"pageSize":256}),
                )?;
                let urls = entries["cacheDataEntries"]
                    .as_array()
                    .context("Missing cache entries")?
                    .iter()
                    .filter_map(|e| e["requestURL"].as_str())
                    .collect::<Vec<_>>();
                ensure!(
                    urls.iter()
                        .all(|url| url.starts_with(&format!("{origin}/static/"))
                            || *url == format!("{origin}/manifest.webmanifest")),
                    "Private response written to the asset cache"
                );
                if [
                    "static/dashboard.js",
                    "static/dashboard_bg.wasm",
                    "manifest.webmanifest",
                ]
                .iter()
                .all(|name| urls.contains(&format!("{origin}/{name}").as_str()))
                {
                    return Ok(());
                }
            }
            ensure!(
                Instant::now() < deadline,
                "The service worker did not cache the dashboard"
            );
            thread::sleep(Duration::from_millis(85));
        }
    }
    fn fill(&mut self, selector: &str, text: &str) -> Result<()> {
        let id = self.wait(selector)?;
        self.rpc("DOM.focus", json!({"nodeId":id}))?;
        self.rpc("Input.insertText", json!({"text":text}))?;
        Ok(())
    }
    fn click(&mut self, selector: &str) -> Result<()> {
        let id = self.wait(selector)?;
        self.rpc("DOM.scrollIntoViewIfNeeded", json!({"nodeId":id}))?;
        let model = self.rpc("DOM.getBoxModel", json!({"nodeId":id}))?;
        let p = &model["model"]["border"];
        let (x, y) = (
            (p[0].as_f64().unwrap() + p[4].as_f64().unwrap()) / 2.,
            (p[1].as_f64().unwrap() + p[5].as_f64().unwrap()) / 2.,
        );
        for event in ["mousePressed", "mouseReleased"] {
            self.rpc(
                "Input.dispatchMouseEvent",
                json!({"type":event,"x":x,"y":y,"button":"left","clickCount":1}),
            )?;
        }
        Ok(())
    }
}
#[test]
#[ignore = "run with --ignored on a machine with Chrome or Chromium"]
fn browser_workflow() -> Result<()> {
    let d = Dashboard::new(false)?;
    let mut b = Browser::start()?;
    b.goto(&d.url)?;
    b.wait("button[data-act=new]")?;
    b.check_offline_assets(&d.url)?;
    b.click("button[data-act=new]")?;
    b.fill(
        "#goal",
        "Собрать статическую страницу и проверить результат",
    )?;
    b.fill("#pname", "sample")?;
    b.click("#go")?;
    b.wait(".project-heading .state-pill.done")?;
    let p = Project::open(&d.cfg, "sample")?;
    assert_eq!(p.meta()?["status"], "done");
    b.click("[data-act=p-tab][data-id=board]")?;
    b.wait(".kan-card")?;
    b.click(".kan-card")?;
    b.fill("#reply-text", "Комментарий через браузер")?;
    b.click("#reply-send")?;
    b.wait(".notice-pop")?;
    let data = d.get("/api/projects/sample").send()?.json::<Json>()?;
    assert!(
        data["board"]["tasks"]
            .to_string()
            .contains("Комментарий через браузер")
    );
    fs::write(p.shared.join("index.html"), "<h1>preview</h1>")?;
    b.click("[data-act=p-tab][data-id=files]")?;
    b.wait("#file-preview iframe[sandbox=allow-scripts]")?;
    b.click("[data-act=file-toggle]")?;
    b.wait("#file-preview pre.source-code")?;
    b.click("[data-v=settings]")?;
    b.click("#devmode")?;
    b.click("[data-v=registry]")?;
    b.fill("#registry-query", "arteliq-no-match-8efb")?;
    b.wait("#registry-list tbody:empty")?;
    b.click("#chatbtn")?;
    b.wait("#chat-question")?;
    b.check_offline_assets(&d.url)
}

// Page.navigate can reply while Chrome is still showing the previous document.
// Use one immediate lookup on each page so a stale node id cannot pass by polling.
#[test]
#[ignore = "run with --ignored on a machine with Chrome or Chromium"]
fn navigation_waits_for_each_document() -> Result<()> {
    let mut b = Browser::start()?;
    for i in 0..5 {
        b.goto(&format!("data:text/html,<main id=page{i}>ready</main>"))?;
        let doc = b.rpc("DOM.getDocument", json!({"depth":0}))?;
        let node = b.rpc(
            "DOM.querySelector",
            json!({"nodeId":doc["root"]["nodeId"],"selector":format!("#page{i}")}),
        )?;
        ensure!(
            node["nodeId"].as_u64().is_some_and(|id| id > 0),
            "Chrome has not switched to page {i}"
        );
    }
    Ok(())
}
