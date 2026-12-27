//! Exercise owner CLI commands without access to real accounts, model APIs,
//! package managers, desktop sessions or global configuration.
use arteliq::{
    Json, Result,
    config::Config,
    reports, routing,
    util::{now, string},
};
use serde_json::json;
use std::{
    fs,
    path::Path,
    process::{Command, Stdio},
};
struct Profile(tempfile::TempDir);
impl Profile {
    fn new() -> Result<Self> {
        let dir = tempfile::tempdir()?;
        fs::create_dir(dir.path().join("owner"))?;
        fs::write(
            dir.path().join("artel.yaml"),
            "provider: scripted\nruntime: native\nsandbox: {mode: 'off', require: false}\nembeddings: {backend: 'off'}\n",
        )?;
        Ok(Self(dir))
    }
    fn root(&self) -> &Path {
        self.0.path()
    }
    fn config(&self) -> Result<Config> {
        Config::at(self.root().to_owned(), None)
    }
    fn cmd(&self) -> Command {
        let mut c = Command::new(env!("CARGO_BIN_EXE_arteliq"));
        c.env_clear()
            .stdin(Stdio::null())
            .current_dir(self.root())
            .env("ARTEL_HOME", self.root())
            .env("HOME", self.root().join("owner"))
            .env("USERPROFILE", self.root().join("owner"))
            .env("XDG_DATA_HOME", self.root().join("data"))
            .env("APPDATA", self.root().join("appdata"))
            .env("PATH", "");
        for key in ["SystemRoot", "TMP", "TEMP", "WINDIR", "LLVM_PROFILE_FILE"] {
            if let Some(v) = std::env::var_os(key) {
                c.env(key, v);
            }
        }
        c
    }
    fn text(&self, args: &[&str], ok: bool) -> Result<String> {
        let res = self.cmd().args(args).output()?;
        let stdout = String::from_utf8(res.stdout)?;
        let stderr = String::from_utf8(res.stderr)?;
        assert_eq!(res.status.success(), ok, "{args:?} {stdout} {stderr}");
        Ok(if ok { stdout } else { stderr })
    }
    fn read(&self, args: &[&str]) -> Result<Json> {
        Ok(serde_json::from_str(
            &self.text(&[&["--json"][..], args].concat(), true)?,
        )?)
    }
}
#[test]
fn configure_roles_and_reset_without_running_a_model() -> Result<()> {
    let p = Profile::new()?;
    assert_eq!(p.read(&["providers", "use", "auto"])?["runtime"], "auto");
    assert_eq!(
        p.read(&["providers", "use", "codex", "--role", "worker"])?["runtime_by_role"]["worker"],
        "codex"
    );
    assert_eq!(
        p.read(&["providers", "use", "default", "--role", "worker"])?["runtime_by_role"],
        json!({})
    );
    let v = p.read(&[
        "providers",
        "model",
        "codex",
        "gpt-6.3-astra",
        "--effort",
        "medium",
    ])?;
    assert_eq!(v["models"]["codex"], "gpt-6.3-astra");
    assert_eq!(p.config()?["codex"]["reasoning_effort"], "medium");
    assert!(
        p.read(&["providers", "disable", "claude"])?["disabled_runtimes"]
            .as_array()
            .unwrap()
            .contains(&json!("claude_code"))
    );
    assert_eq!(
        p.read(&["providers", "enable", "claude"])?["disabled_runtimes"],
        json!([])
    );
    let saved = fs::read(p.root().join("artel.yaml"))?;
    p.text(&["providers", "model", "codex", "bad\nname"], false)?;
    p.text(&["providers", "use", "codex", "--role", "invented"], false)?;
    p.text(&["providers", "disable", "unknown"], false)?;
    assert_eq!(saved, fs::read(p.root().join("artel.yaml"))?);
    routing::mark(&p.config()?, "codex", now() + 3600.)?;
    let status = p.text(&["providers"], true)?;
    assert!(status.contains("Codex") && status.contains("Arteliq"));
    assert_eq!(
        p.read(&["providers", "unlimit", "codex"])?["limited"],
        json!({})
    );
    assert!(p.read(&["providers", "models", "claude"])?.is_array());
    assert!(!p.text(&["providers", "models", "claude"], true)?.is_empty());
    Ok(())
}
#[test]
fn isolated_profile_and_token_rotation_do_not_publish_credentials() -> Result<()> {
    let p = Profile::new()?;
    assert_eq!(p.read(&["web", "token"])?["has_token"], false);
    let a = p.read(&["web", "token", "--new"])?;
    let b = p.read(&["web", "token", "--new"])?;
    assert_ne!(a["token"], b["token"]);
    for v in [&a, &b] {
        let token = string(&v["token"]);
        assert!(token.len() >= 24);
        assert!(!p.text(&["web", "token"], true)?.contains(token));
    }
    assert_eq!(p.read(&["web", "token"])?, json!({"has_token":true}));
    assert_eq!(
        p.read(&["--home", "another home", "web", "token"])?["has_token"],
        false
    );
    let pair = p.read(&["telegram", "pair"])?;
    assert_eq!(pair["expires_in"], 900);
    let code = string(&pair["code"]);
    assert!(code.len() == 6 && code.bytes().all(|v| v.is_ascii_digit()));
    assert!(p.text(&["telegram", "run"], false)?.len() > 5);
    let info = p.read(&["app", "--port", "8790", "--print"])?;
    assert_eq!(
        info,
        json!({"url":"http://127.0.0.1:8790/","started":false})
    );
    assert_eq!(
        p.read(&["app", "--no-start", "--no-open", "--port", "8790"])?,
        info
    );
    assert!(p.text(&["reinstall"], false)?.contains("Arteliq"));
    Ok(())
}
#[cfg(target_os = "linux")]
#[test]
fn desktop_entry_uses_explicit_profile_and_can_be_removed() -> Result<()> {
    let p = Profile::new()?;
    let entry = p.read(&["app", "--port", "8790", "--install-shortcut"])?;
    let path = Path::new(string(&entry["path"]));
    assert!(path.starts_with(p.root()));
    let desktop = fs::read_to_string(path)?;
    assert!(desktop.contains("app --port 8790 --home"));
    assert!(desktop.contains(&p.root().display().to_string()));
    assert_eq!(p.read(&["app", "--remove-shortcut"])?["removed"], true);
    assert!(!path.exists());
    Ok(())
}
#[test]
fn local_reports_doctor_and_empty_catalogues() -> Result<()> {
    let p = Profile::new()?;
    assert_eq!(p.read(&["report", "list"])?, json!([]));
    let report = reports::record(
        &p.config()?,
        "run",
        "local-check",
        "sk-demo1234567890123456",
        None,
    )?;
    let id = string(&report["id"]);
    assert!(p.text(&["report", "list"], true)?.contains(id));
    let md = p.text(&["report", "show", id], true)?;
    assert!(md.contains("local-check") && !md.contains("demo1234567890123456"));
    assert!(p.read(&["report", "show", id])?["markdown"].is_string());
    assert!(p.read(&["why", "429 rate limit", "--no-model"])?["cause"].is_string());
    assert!(
        !p.text(&["why", "connection refused", "--no-model"], true)?
            .is_empty()
    );
    p.text(&["report", "show", "missing"], false)?;
    p.read(&["tools", "list"])?;
    p.text(&["tools", "install", "../../unknown"], false)?;
    p.text(&["tools", "remove", "/unknown"], false)?;
    p.read(&["plugins", "list"])?;
    p.text(&["plugins", "show", "not-installed"], false)?;
    p.text(&["providers", "uninstall", "codex"], false)?;
    Ok(())
}
#[test]
fn scripted_acceptance_and_read_only_views() -> Result<()> {
    let p = Profile::new()?;
    let run = p
        .cmd()
        .env("PATH", std::env::var_os("PATH").unwrap_or_default())
        .args([
            "acceptance",
            "run",
            "S",
            "--name",
            "demo",
            "--provider",
            "scripted",
            "--runtime",
            "native",
            "--json",
        ])
        .output()?;
    assert!(
        run.status.success(),
        "{} {}",
        String::from_utf8_lossy(&run.stderr),
        String::from_utf8_lossy(&run.stdout)
    );
    let metrics: Json = serde_json::from_slice(&run.stdout)?;
    assert_eq!(metrics["metrics"]["tasks_done"], 3);
    assert!(metrics["check"]["expensive_call_share_max"].is_object());
    let board = p.read(&["status", "demo"])?;
    let first = string(&board["board"]["tasks"][0]["id"]);
    for args in [
        &["status"][..],
        &["status", "demo"],
        &["metrics", "demo", "--scenario", "L"],
        &["log", "demo", "--kinds", "audit/verdict,agent/start"],
        &["comment", "demo", first, "проверено"],
    ] {
        let text = p.text(args, true)?;
        assert!(!text.trim().is_empty(), "{args:?}");
    }
    assert!(p.read(&["status"])?.is_array());
    assert!(p.read(&["refine", "history", "demo"])?.is_array());
    p.text(&["refine", "rollback", "demo", "missing"], false)?;
    p.read(&["result", "status", "demo"])?;
    p.read(&["result", "stop", "demo"])?;
    let report = p.read(&[
        "why",
        "missing output",
        "--project",
        "demo",
        "--task",
        first,
        "--no-model",
    ])?;
    assert!(report.is_object());
    Ok(())
}
#[test]
fn skill_import_and_local_history() -> Result<()> {
    let p = Profile::new()?;
    let dir = p.root().join("inbox/example");
    fs::create_dir_all(&dir)?;
    fs::write(
        dir.join("SKILL.md"),
        "---\nname: example\ndescription: keep source files readable\n---\n# Example\nReview the report before delivery.\n",
    )?;
    p.read(&[
        "skills",
        "import",
        p.root().join("inbox").to_str().unwrap(),
        "--trust",
        "trusted",
    ])?;
    assert!(p.text(&["skills", "list"], true)?.contains("example"));
    assert!(
        p.text(&["skills", "view", "example"], true)?
            .contains("Review the report")
    );
    assert_eq!(p.read(&["skills", "pin", "example"])?["pinned"], true);
    assert_eq!(p.read(&["skills", "unpin", "example"])?["pinned"], false);
    assert!(p.read(&["skills", "ledger", "example"])?.is_array());
    p.read(&["skills", "curate"])?;
    p.text(&["skills", "view", "../../other"], false)?;
    p.text(&["skills", "rollback", "unknown"], false)?;
    p.text(&["skills", "restore", "missing"], false)?;
    Ok(())
}
