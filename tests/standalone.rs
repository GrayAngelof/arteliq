//! Exercise the binary without a host root, package environment or network.
//! The shell and utilities serve only the scripted project's acceptance checks.
#![cfg(all(target_os = "linux", target_env = "gnu"))]

use arteliq::{
    Json, Result,
    process::{self, Stop},
};
use std::{collections::BTreeSet, fs, process::Command, time::Duration};

#[test]
#[ignore = "requires Bubblewrap, user namespaces and ldd, exercised by the Linux CI gate"]
fn installation_and_audited_delivery_without_language_runtimes() -> Result<()> {
    let home = tempfile::tempdir()?;
    let bin = env!("CARGO_BIN_EXE_arteliq");
    let tools = ["/bin/sh", "/usr/bin/true", "/usr/bin/ls", "/usr/bin/grep"];
    let mut libraries = BTreeSet::new();
    for file in std::iter::once(bin).chain(tools) {
        let result = Command::new("ldd").env("LC_ALL", "C").arg(file).output()?;
        assert!(result.status.success(), "ldd failed for {file}");
        for path in String::from_utf8(result.stdout)?
            .split_whitespace()
            .filter(|p| p.starts_with('/'))
        {
            assert!(
                path.contains(".so") && !path.contains("libpython") && !path.contains("libnode"),
                "unexpected library {path}"
            );
            libraries.insert(path.to_owned());
        }
    }

    let run = |exe: &str, args: &[&str]| -> Result<Json> {
        let mut cmd = Command::new("bwrap");
        cmd.args([
            "--unshare-all",
            "--die-with-parent",
            "--new-session",
            "--clearenv",
            "--setenv",
            "HOME",
            "/home/check",
            "--setenv",
            "PATH",
            "/bin:/usr/bin",
            "--dev",
            "/dev",
            "--proc",
            "/proc",
            "--tmpfs",
            "/tmp",
            "--ro-bind",
            bin,
            "/bin/arteliq",
            "--bind",
        ])
        .arg(home.path())
        .args(["/home/check", "--chdir", "/home/check"]);
        for item in tools
            .into_iter()
            .chain(libraries.iter().map(String::as_str))
        {
            cmd.args(["--ro-bind", item, item]);
        }
        cmd.arg("--").arg(exe).args(args).arg("--json");
        let out = process::capture(
            &mut cmd,
            None,
            Duration::from_secs(45),
            &Stop::default(),
            512_000,
        )?;
        assert!(out.success(), "{args:?}: {}", out.text());
        Ok(serde_json::from_str(&out.stdout)?)
    };
    let data = home.path().join(".artel");
    fs::create_dir(&data)?;
    fs::write(
        data.join("artel.yaml"),
        "provider: scripted\nruntime: native\nbackoff_base_s: 0\nembeddings: {backend: off}\nsandbox: {mode: off}\n",
    )?;
    let installed = run(
        "/bin/arteliq",
        &["install", "--shortcut", "--port", "18790"],
    )?;
    assert_eq!(installed["ok"], true);
    let cli = "/home/check/.local/bin/arteliq";
    let result = run(
        "/home/check/.local/bin/artel",
        &["run", "Offline report", "--name", "clean"],
    )?;
    assert_eq!(result["status"], "done");
    assert!(fs::read_to_string(data.join("projects/clean/shared/report.md"))?.contains("VERIFIED"));
    let events = run(cli, &["log", "clean", "--kinds", "audit/verdict"])?;
    assert_eq!(events["kind"], "audit/verdict");
    assert_eq!(events["complete"], true);
    assert_eq!(run(cli, &["metrics", "clean"])?["metrics"]["tasks_done"], 3);
    // The PID namespace goes away with the launcher, including its temporary server.
    let app = run(cli, &["app", "--no-open"])?;
    assert_eq!(app["url"], "http://127.0.0.1:18790/");
    assert_eq!(app["started"], true);
    Ok(())
}
