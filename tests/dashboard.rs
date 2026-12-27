//! Real loopback connections and ephemeral ports, including a cross-process style
//! session rotation while an event stream is live. No external provider access.
use arteliq::{
    Json, Result,
    config::Config,
    net,
    process::Stop,
    project::Project,
    web::{Server, auth::Auth},
};
use reqwest::{blocking::Client, header::*};
use serde_json::json;
use std::{
    fs,
    io::{BufRead, BufReader, Read},
    thread,
    time::{Duration, Instant},
};
struct Dashboard {
    url: String,
    token: Option<String>,
    cfg: Config,
    client: Client,
    stop: Stop,
    worker: Option<thread::JoinHandle<Result<()>>>,
    _dir: tempfile::TempDir,
}
impl Dashboard {
    fn new(remote: bool) -> Result<Self> {
        Self::with_options(remote, json!({}))
    }
    fn with_options(remote: bool, options: Json) -> Result<Self> {
        let d = tempfile::tempdir()?;
        let cfg=Config::at(d.path().to_owned(),None)?.override_with(json!({"provider":"scripted","runtime":"native","sandbox":{"mode":"off","require":false},"backoff_base_s":0,"embeddings":{"backend":"off"},"codex":{"binary":d.path().join("missing-codex"),"home":d.path().join("fixture-home")},"claude_code":{"binary":d.path().join("missing-claude")}}));
        let cfg = cfg.override_with(options);
        let stop = Stop::default();
        let server = Server::bind(cfg.clone(), Some("127.0.0.1"), 0, remote, stop.clone())?;
        let url = format!("http://{}", server.address());
        let client = net::client(&url, 20)?;
        let token = server.token.clone();
        Ok(Self {
            url,
            token,
            cfg,
            client,
            stop,
            worker: Some(thread::spawn(move || server.serve())),
            _dir: d,
        })
    }
    fn get(&self, path: &str) -> reqwest::blocking::RequestBuilder {
        self.client.get(format!("{}{path}", self.url))
    }
    fn post(&self, path: &str, data: Json) -> reqwest::blocking::RequestBuilder {
        self.client.post(format!("{}{path}", self.url)).json(&data)
    }
}
impl Drop for Dashboard {
    fn drop(&mut self) {
        self.stop.cancel();
        if let Some(w) = self.worker.take() {
            let _ = w.join();
        }
    }
}
#[test]
fn local_gates_and_public_assets() -> Result<()> {
    let d = Dashboard::new(false)?;
    assert_eq!(
        d.get("/api/version").send()?.json::<Json>()?["version"],
        arteliq::VERSION
    );
    assert!(d.get("/").send()?.text()?.contains("Arteliq"));
    assert!(d.get("/sw.js").send()?.status().is_success());
    assert_eq!(
        d.get("/api/projects")
            .header(HOST, "some.site.invalid")
            .send()?
            .status(),
        421
    );
    assert_eq!(
        d.client
            .post(format!("{}/api/projects", d.url))
            .body("{}")
            .send()?
            .status(),
        403
    );
    for origin in ["null", "https://other.invalid"] {
        assert_eq!(
            d.post("/api/projects", json!({"goal":"wrong"}))
                .header(ORIGIN, origin)
                .send()?
                .status(),
            403
        );
    }
    assert!(
        d.get("/api/projects")
            .send()?
            .json::<Vec<Json>>()?
            .is_empty()
    );
    assert!(Server::bind(d.cfg.clone(), Some("0.0.0.0"), 0, false, Stop::default()).is_err());
    Ok(())
}
#[test]
fn live_project_files_snapshots_and_byte_ranges() -> Result<()> {
    let d = Dashboard::new(false)?;
    let data = d
        .post(
            "/api/projects",
            json!({"goal":"Web workflow","name":"case"}),
        )
        .header(ORIGIN, &d.url)
        .send()?
        .error_for_status()?
        .json::<Json>()?;
    assert_eq!(data["slug"], "case");
    let now = Instant::now();
    let project = "/api/projects/case";
    let view = loop {
        let v = d.get(project).send()?.error_for_status()?.json::<Json>()?;
        if v["live"] == false {
            break v;
        }
        assert!(now.elapsed() < Duration::from_secs(15));
        thread::sleep(Duration::from_millis(40));
    };
    assert_eq!(view["meta"]["status"], "done");
    assert_eq!(view["stats"]["tasks_done"], 3);
    assert!(
        view["board"]["tasks"][0]["timeline"]
            .as_array()
            .unwrap()
            .len()
            > 1
    );
    let card = view["board"]["tasks"][1]["id"].as_str().unwrap();
    d.post(
        &format!("{project}/tasks/{card}/comment"),
        json!({"body":"Точный ответ"}),
    )
    .send()?
    .error_for_status()?;
    assert_eq!(
        d.get("/api/portfolio").send()?.json::<Json>()?[0]["progress"],
        1.0
    );
    assert_eq!(
        d.get("/api/analytics").send()?.json::<Json>()?["workers"]
            .as_array()
            .unwrap()
            .len(),
        2
    );
    let raw = "/api/projects/case/raw?path=report.md";
    let content = d.get(raw).header(RANGE, "bytes=0-3").send()?;
    assert_eq!(content.status(), 206);
    assert_eq!(content.bytes()?.len(), 4);
    assert_eq!(
        d.get(raw).header(RANGE, "bytes=999999-").send()?.status(),
        416
    );
    let preview = d
        .get("/api/projects/case/file?path=report.md")
        .send()?
        .json::<Json>()?;
    assert!(preview["text"].as_str().unwrap().contains("VERIFIED"));
    assert_eq!(
        d.get("/api/projects/case/raw?path=..%2Fproject.json")
            .send()?
            .status(),
        404
    );
    let archive = d
        .get("/api/projects/case/archive")
        .send()?
        .error_for_status()?
        .bytes()?;
    let mut zip = zip::ZipArchive::new(std::io::Cursor::new(archive))?;
    assert!(zip.by_name("report.md").is_ok());
    Ok(())
}
#[test]
fn remote_sessions_gate_previews_and_disconnect_on_rotation() -> Result<()> {
    let d = Dashboard::new(true)?;
    let p = Project::create(&d.cfg, "Remote", Default::default())?;
    fs::create_dir(p.shared.join("site"))?;
    fs::write(
        p.shared.join("site/index.html"),
        "<!doctype html><p>hello</p>",
    )?;
    fs::write(p.shared.join("site/image.svg"), "<svg/>")?;
    fs::write(p.shared.join("other"), "secret")?;
    let path = "/api/projects/remote";
    assert_eq!(d.get(path).send()?.status(), 401);
    let login = d
        .post("/api/auth/login", json!({"token":d.token}))
        .send()?
        .error_for_status()?;
    let cookie = login.headers()[SET_COOKIE].to_str()?;
    assert!(cookie.contains("SameSite=Strict") && cookie.contains("HttpOnly"));
    let sid = cookie.split(';').next().unwrap();
    let page = d
        .get(&format!("{path}/file?path=site%2Findex.html"))
        .header(COOKIE, sid)
        .send()?
        .error_for_status()?
        .json::<Json>()?;
    let key = page["preview_token"].as_str().unwrap();
    let preview = format!("{path}/preview/@{key}");
    let response = d.get(&format!("{preview}/site/image.svg")).send()?;
    assert_eq!(response.status(), 200);
    assert!(
        response.headers()[CONTENT_SECURITY_POLICY]
            .to_str()?
            .starts_with("sandbox allow-scripts")
    );
    assert_eq!(d.get(&format!("{preview}/other")).send()?.status(), 401);
    let stream = d
        .get(&format!("{path}/events"))
        .header(COOKIE, sid)
        .send()?
        .error_for_status()?;
    let mut reader = BufReader::new(stream);
    let mut first = String::new();
    reader.read_line(&mut first)?;
    assert!(first.starts_with("id: 1"));
    Auth::new(&d.cfg).initialize(true)?;
    p.log.emit("test/revoked", json!({}))?;
    let mut rest = String::new();
    reader.read_to_string(&mut rest)?;
    assert!(!rest.contains("test/revoked"));
    assert_eq!(d.get(path).header(COOKIE, sid).send()?.status(), 401);
    assert_eq!(
        d.get(&format!("{preview}/site/image.svg")).send()?.status(),
        401
    );
    Ok(())
}

#[test]
fn preview_requires_exact_confirmation_and_stops_with_dashboard() -> Result<()> {
    use arteliq::project::Create;
    let d = Dashboard::new(false)?;
    let p = Project::create(&d.cfg, "viewer", Create::default())?;
    let file = format!("server{}", std::env::consts::EXE_SUFFIX);
    let exec = std::process::Command::new("rustc")
        .arg(concat!(
            env!("CARGO_MANIFEST_DIR"),
            "/tests/helpers/result.rs"
        ))
        .arg("-o")
        .arg(p.shared.join(&file))
        .status()?;
    assert!(exec.success());
    let command = format!("./{file}");
    p.set(json!({"run":{"command":command,"url_path":"/page"}}))?;
    let path = "/api/projects/viewer/run";
    for data in [
        json!({"action":"start"}),
        json!({"action":"start","confirmed":true,"command":"./different"}),
    ] {
        assert_eq!(d.post(path, data).send()?.status(), 428);
    }
    let data = json!({"action":"start","confirmed":true,"command":command});
    let info = d
        .post(path, data)
        .send()?
        .error_for_status()?
        .json::<Json>()?;
    assert_eq!(info["state"], "running", "{info}");
    let url = info["url"].as_str().unwrap().to_owned();
    assert!(url.ends_with("/page"));
    assert_eq!(d.client.get(&url).send()?.text()?, "Arteliq");
    let client = d.client.clone();
    drop(d);
    assert!(client.get(url).send().is_err());
    Ok(())
}
#[cfg(unix)]
#[path = "dashboard/browser.rs"]
mod browser;

#[test]
fn provider_settings_are_persistent_but_invalid_updates_are_atomic() -> Result<()> {
    let d = Dashboard::new(false)?;
    for path in [
        "/api/ready",
        "/api/analytics",
        "/api/registry",
        "/api/evolution",
        "/api/portfolio",
        "/api/skills",
        "/api/plugins",
        "/api/telegram",
        "/api/update",
        "/api/providers",
        "/api/providers/models?runtime=claude_code",
        "/api/providers/codex/login",
        "/api/providers/claude/login",
    ] {
        let reply = d.get(path).send()?;
        assert!(reply.status().is_success(), "{path} {}", reply.status());
        let v = reply.json::<Json>()?;
        assert!(!v.is_null(), "{path}");
    }
    let post = |path: &str, data: Json| -> Result<Json> {
        Ok(d.post(&format!("/api/providers/{path}"), data)
            .send()?
            .error_for_status()?
            .json()?)
    };
    let routing = json!({"runtime":"native","runtime_by_role":{"worker":"codex"},"models":{"codex":"fixture-only"},"efforts":{"codex":"medium"}});
    assert_eq!(
        post("routing", routing)?["runtime_by_role"]["worker"],
        "codex"
    );
    assert_eq!(
        post("timezone", json!({"timezone":"Asia/Sakhalin"}))?["effective"],
        "Asia/Sakhalin"
    );
    post("embeddings", json!({"backend":"off","dim":512}))?;
    arteliq::routing::mark(&d.cfg, "codex", arteliq::util::now() + 1800.)?;
    assert_eq!(post("unlimit/codex", json!({}))?["ok"], true);
    assert!(arteliq::routing::limits(&d.cfg).get("codex").is_none());
    let file = d.cfg.home.join("artel.yaml");
    let original = fs::read(&file)?;
    for (path, data) in [
        ("routing", json!({"runtime":"does-not-exist"})),
        ("timezone", json!({"timezone":"../Bogus"})),
        ("embeddings", json!({"dim":"-2"})),
        ("claude/code", json!({"code":"not-a-challenge"})),
        ("install/unknown", json!({})),
        ("uninstall/unknown", json!({})),
    ] {
        let response = d.post(&format!("/api/providers/{path}"), data).send()?;
        assert!(!response.status().is_success(), "{path}");
        assert_eq!(fs::read(&file)?, original);
    }
    assert_eq!(post("codex/cancel", json!({}))?["phase"], "idle");
    assert_eq!(post("claude/cancel", json!({}))?["phase"], "idle");
    let saved = Config::at(d.cfg.home.clone(), None)?;
    assert_eq!(saved["runtime_by_role"]["worker"], "codex");
    assert_eq!(saved["codex"]["model"], "fixture-only");
    assert_eq!(saved["ui"]["timezone"], "Asia/Sakhalin");
    assert_eq!(saved["embeddings"]["dim"], 512);
    Ok(())
}
#[test]
fn local_diagnosis_and_reports_require_no_external_calls() -> Result<()> {
    let d = Dashboard::new(false)?;
    let settings = json!({"github":"off","telegram":false});
    let saved: Json = d
        .post("/api/reports/settings", settings.clone())
        .send()?
        .error_for_status()?
        .json()?;
    assert_eq!(saved, settings);
    assert_eq!(d.get("/api/reports/no-such-report").send()?.status(), 404);
    let cfg = Config::at(d.cfg.home.clone(), None)?;
    let r = arteliq::reports::record(
        &cfg,
        "test",
        "local-only",
        "sk-example1234567890123456789",
        None,
    )?;
    let path = format!("/api/reports/{}", r["id"].as_str().unwrap());
    let report: Json = d.get(&path).send()?.error_for_status()?.json()?;
    assert!(report["markdown"].as_str().unwrap().contains("local-only"));
    assert!(!report.to_string().contains("example1234567890"));
    let job = d
        .post(
            "/api/doctor",
            json!({"problem":"network is unreachable","model":false}),
        )
        .send()?
        .error_for_status()?
        .json::<Json>()?;
    let addr = format!("/api/doctor/{}", job["id"].as_str().unwrap());
    let start = Instant::now();
    loop {
        let reply = d.get(&addr).send()?.error_for_status()?.json::<Json>()?;
        if reply["phase"] == "done" {
            assert!(reply["report"]["cause"].is_string());
            break;
        }
        assert!(
            reply["phase"] == "running" && start.elapsed() < Duration::from_secs(10),
            "{reply}"
        );
        thread::sleep(Duration::from_millis(20));
    }
    Ok(())
}
#[test]
fn browser_chat_proposals_cannot_be_confirmed_twice() -> Result<()> {
    let d = Dashboard::with_options(
        false,
        json!({"scripted":{"chat_actions":[{"type":"stop_result","project":"demo"},{"type":"start_result","project":"demo"}]}}),
    )?;
    let p = Project::create(&d.cfg, "demo", Default::default())?;
    fs::write(p.shared.join("index.html"), "<h1>sample</h1>")?;
    let answer = d
        .post("/api/chat", json!({"message":"Что с demo?"}))
        .send()?
        .error_for_status()?
        .json::<Json>()?;
    assert_eq!(
        answer["proposed"].as_array().map(Vec::len),
        Some(2),
        "{answer}"
    );
    let proposal = json!({"id":answer["proposed"][1]["id"]});
    assert_eq!(arteliq::result_run::status(&p)?["running"], false);
    let reply = d
        .post("/api/chat/confirm", proposal.clone())
        .send()?
        .error_for_status()?
        .json::<Json>()?;
    assert_eq!(reply["ok"], true, "{reply}");
    assert_eq!(d.post("/api/chat/confirm", proposal).send()?.status(), 404);
    let history = d
        .get("/api/chat/history")
        .send()?
        .error_for_status()?
        .json::<Json>()?;
    assert!(history["turns"].as_array().unwrap().len() >= 2);
    Ok(())
}

#[test]
fn launcher_reuses_only_the_requested_profile_even_before_remote_login() -> Result<()> {
    for remote in [false, true] {
        let d = Dashboard::new(remote)?;
        let port = url::Url::parse(&d.url)?.port().unwrap();
        let unexpected = tempfile::tempdir()?;
        let other = Config::at(unexpected.path().to_path_buf(), None)?;
        assert!(!arteliq::desktop::ensure_server(&d.cfg, port, None)?);
        assert!(
            arteliq::desktop::ensure_server(&other, port, None).is_err(),
            "wrong profile was opened"
        );
        let response = d.get("/api/version").send()?;
        assert_eq!(response.status().as_u16(), if remote { 401 } else { 200 });
        let headers = format!("{:?}", response.headers());
        assert!(!headers.contains(&*d.cfg.home.to_string_lossy()));
        assert!(!response.text()?.contains(&*d.cfg.home.to_string_lossy()));
    }
    Ok(())
}
