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

#[test]
fn clean_native_install_keeps_existing_data_and_rollback_refuses_tampering() -> Result<()> {
    use arteliq::{util::*, workspace::digest};
    use std::fs;
    let d = tempfile::tempdir()?;
    let home = d.path().join("profile");
    private_dir(&home)?;
    let dir = d.path().join("local bin");
    fs::create_dir_all(&dir)?;
    let config = "provider: scripted\nruntime: native\n";
    fs::write(home.join("artel.yaml"), config)?;
    let file = dir.join(arteliq::update::file_name());
    fs::write(&file, "unmanaged")?;
    let args = [
        "install",
        "--bin-dir",
        dir.to_str().unwrap(),
        "--port",
        "8790",
    ];
    assert!(!command(&home).args(args).output()?.status.success());
    assert_eq!(fs::read(&file)?, b"unmanaged");
    let dest = file.canonicalize()?;
    write_json(
        &home.join("installation.json"),
        &serde_json::json!({"path":dest,"version":"0.1.0","sha256":digest(&file)?}),
    )?;
    let installed = read(&home, &args, 0)?;
    assert_eq!(installed["sha256"], digest(&file)?);
    let alias = Path::new(string(&installed["alias"]));
    assert_eq!(
        alias.file_name().unwrap().to_string_lossy(),
        format!("artel{}", std::env::consts::EXE_SUFFIX)
    );
    assert_eq!(digest(alias)?, digest(&file)?);
    let backup = Path::new(string(&installed["previous"]["path"]));
    assert_eq!(fs::read(backup)?, b"unmanaged");
    fs::write(backup, b"modified")?;
    let res = Command::new(&file)
        .env("ARTEL_HOME", &home)
        .env("PATH", "")
        .args(["update", "--rollback"])
        .output()?;
    assert!(!res.status.success());
    assert_eq!(installed["sha256"], digest(&file)?);
    let result = Command::new(&file)
        .env("ARTEL_HOME", &home)
        .env_remove("ARTEL_PORT")
        .env("PATH", "")
        .args(["app", "--print"])
        .output()?;
    assert_eq!(
        String::from_utf8(result.stdout)?.trim(),
        "http://127.0.0.1:8790/"
    );
    assert_eq!(fs::read_to_string(home.join("artel.yaml"))?, config);
    Ok(())
}
