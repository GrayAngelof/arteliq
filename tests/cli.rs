//! Exercise the actual binary in a new, empty installation.
use arteliq::{Json, Result, config::Config, project::Project};
use std::{path::Path, process::Command};
fn command(root: &Path) -> Command {
    let mut c = Command::new(env!("CARGO_BIN_EXE_arteliq"));
    c.env("ARTEL_HOME", root);
    c
}
fn read(root: &Path, args: &[&str], code: i32) -> Result<Json> {
    let res = command(root).args(args).arg("--json").output()?;
    assert_eq!(
        res.status.code(),
        Some(code),
        "{}",
        String::from_utf8_lossy(&res.stderr)
    );
    Ok(serde_json::from_slice(&res.stdout)?)
}
#[test]
fn startup_requires_only_executable() -> Result<()> {
    let t = tempfile::tempdir()?;
    let home = t.path().join("new");
    let r = command(&home).env("PATH", "").arg("--version").output()?;
    assert_eq!(
        String::from_utf8(r.stdout)?.trim(),
        format!("arteliq {}", arteliq::VERSION)
    );
    assert!(!home.exists());
    let r = command(&home).env("PATH", "").arg("status").output()?;
    assert!(r.status.success());
    assert!(r.stdout.is_empty());
    Ok(())
}
#[test]
fn offline_cli_roundtrip() -> Result<()> {
    let t = tempfile::tempdir()?;
    let d = t.path();
    std::fs::write(
        d.join("artel.yaml"),
        "sandbox: {mode: 'off', require: false}\nembeddings: {backend: 'off'}\n",
    )?;
    let r = read(
        d,
        &[
            "run",
            "Тест",
            "--name",
            "offline",
            "--provider",
            "scripted",
            "--parallel",
            "2",
        ],
        0,
    )?;
    assert_eq!(r["status"], "done");
    assert_eq!(read(d, &["status"], 0)?[0]["slug"], "offline");
    assert_eq!(
        read(d, &["status", "offline"], 0)?["board"]["tasks"]
            .as_array()
            .unwrap()
            .len(),
        4
    );
    let m = read(d, &["metrics", "offline", "--scenario", "S"], 0)?;
    assert_eq!(m["metrics"]["tasks_done"], 3);
    assert!(m["check"]["expensive_call_share_max"].is_object());
    let id = r["board"]["tasks"][0]["id"].as_str().unwrap();
    assert_eq!(
        read(d, &["comment", "offline", id, "Спасибо"], 0)?["id"],
        id
    );
    let journal = read(d, &["log", "offline", "--kinds", "audit/verdict"], 0)?;
    assert_eq!(journal["complete"], true);
    let c = Config::at(d.to_path_buf(), None)?;
    let p = Project::open(&c, "offline")?;
    let _guard = p.claim("test")?;
    let res = command(d)
        .args(["resume", "offline", "--provider", "scripted"])
        .output()?;
    assert_eq!(res.status.code(), Some(3));
    Ok(())
}
#[test]
fn argument_errors_do_not_start_projects() -> Result<()> {
    let t = tempfile::tempdir()?;
    for args in [
        vec!["run", "x", "--seed", ".", "--workdir", "."],
        vec!["run", "x", "--parallel", "0"],
        vec!["run", "x", "--runtime", "unknown"],
    ] {
        let res = command(t.path()).args(args).output()?;
        assert!(!res.status.success());
    }
    assert!(!t.path().join("projects").exists());
    Ok(())
}
