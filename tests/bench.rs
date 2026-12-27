//! Real subprocess, isolated homes, trusted checks and a pinned executable.
use arteliq::{Json, Result, util::*};
use std::fs;
use std::process::Command;
#[test]
fn bench_cli_runs_its_target_and_comparison_detects_changes() -> Result<()> {
    let t = tempfile::tempdir()?;
    let home = t.path().join("home");
    let tasks = t.path().join("tasks");
    let test = tasks.join("probe/hidden");
    fs::create_dir_all(&test)?;
    fs::create_dir(&home)?;
    fs::write(home.join("artel.yaml"), "sandbox:\n  mode: off\n")?;
    fs::write(
        tasks.join("probe/task.yaml"),
        "id: probe\nkind: writing\ngoal: Verify report\nhidden:\n  - rust_test: check.rs\n",
    )?;
    fs::write(
        test.join("check.rs"),
        r#"#[test]fn observed(){assert!(std::fs::read_to_string("report.md").unwrap().contains("VERIFIED"));assert!(std::env::var_os("BENCH_PRIVATE_TOKEN").is_none());}"#,
    )?;
    let exe = env!("CARGO_BIN_EXE_arteliq");
    let run = Command::new(exe)
        .env("ARTEL_HOME", &home)
        .env("BENCH_PRIVATE_TOKEN", "private")
        .args([
            "--json",
            "bench",
            "--provider",
            "scripted",
            "--code",
            exe,
            "--tasks-dir",
        ])
        .arg(&tasks)
        .args(["--repeats", "2"])
        .output()?;
    assert!(
        run.status.success(),
        "{} {}",
        String::from_utf8_lossy(&run.stderr),
        String::from_utf8_lossy(&run.stdout)
    );
    let v: Json = serde_json::from_slice(&run.stdout)?;
    assert_eq!(v["synthetic"], true);
    assert_eq!(v["summary"]["tasks"], 2);
    assert_eq!(v["summary"]["pass_rate"], 1.0, "{v}");
    assert_eq!(v["summary"]["usage_missing"], 0);
    assert!(v["summary"]["cost_usd"].is_null());
    assert_ne!(v["results"][0]["project"], v["results"][1]["project"]);
    assert!(!home.join("projects").exists());
    assert!(!v.to_string().contains("BENCH_PRIVATE_TOKEN"));
    let path = string(&v["report"]);
    let compare = |p: &str| {
        Command::new(exe)
            .env("ARTEL_HOME", &home)
            .args(["compare", path, p])
            .output()
    };
    assert!(compare(path)?.status.success());
    let mut bad = v.clone();
    bad["summary"]["tokens"] = 0.into();
    let file = t.path().join("bad.json");
    write_json(&file, &bad)?;
    assert!(!compare(file.to_str().unwrap())?.status.success());
    Ok(())
}
#[test]
fn comparison_previews_are_offline_and_require_explicit_opt_in() -> Result<()> {
    let dir = tempfile::tempdir()?;
    let home = dir.path().join("home");
    let out = dir.path().join("out");
    let mut cmd = Command::new(env!("CARGO_BIN_EXE_arteliq"));
    cmd.env("ARTEL_HOME", &home)
        .env("PATH", "")
        .args([
            "compare-strategies",
            "ticket-import",
            "--model",
            "demo",
            "--tokens",
            "2100",
            "--repeats",
            "2",
            "--out",
        ])
        .arg(&out);
    let response = cmd.output()?;
    assert!(
        response.status.success(),
        "{}",
        String::from_utf8_lossy(&response.stderr)
    );
    let report: Json = serde_json::from_slice(&response.stdout)?;
    assert_eq!(report["preview"], true);
    assert_eq!(
        report["strategies"],
        serde_json::json!(["codex", "team", "adaptive"])
    );
    assert_eq!(report["repeats"], 2);
    assert_eq!(report["timeout_s"], 900);
    assert!(!out.exists());
    // The explicit mode cannot fall back to anything else when Codex is missing.
    write_json(
        &home.join("artel.yaml"),
        &serde_json::json!({"codex":{"binary":"no-such-client"}}),
    )?;
    assert!(!cmd.arg("--run").output()?.status.success());
    assert!(!out.exists());
    Ok(())
}
