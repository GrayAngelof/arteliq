//! Real subprocess, isolated homes, trusted checks and a pinned executable.
use arteliq::{Json, Result, util::*};
use std::fs;
use std::path::Path;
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

#[test]
fn real_measurements_require_isolation_before_launching_the_provider() -> Result<()> {
    let d = tempfile::tempdir()?;
    let cfg = arteliq::config::Config::at(d.path().join("home"), None)?.override_with(
        serde_json::json!({
            "provider":"fixture","runtime":"native","sandbox":{"mode":"off"}
        }),
    );
    let tasks = arteliq::evolve::bench::load(Path::new("bench/strategies"), &["rounding".into()])?;
    let stop = arteliq::process::Stop::default();
    let suite = arteliq::evolve::bench::Suite {
        cfg: &cfg,
        tasks: &tasks,
        repeats: 1,
        parallel: 1,
        stop: &stop,
    };
    let program = arteliq::evolve::bench::Program::build(
        Path::new(env!("CARGO_BIN_EXE_arteliq")),
        d.path(),
        &stop,
    )?;
    let out = d.path().join("output");
    assert!(
        suite
            .run(&program, &out, "blocked")
            .unwrap_err()
            .to_string()
            .contains("active sandbox")
    );
    assert!(!out.exists());
    Ok(())
}
#[cfg(target_os = "linux")]
#[test]
fn comparison_checks_every_arm_without_an_account_or_model_calls() -> Result<()> {
    use serde_json::json;
    let d = tempfile::tempdir()?;
    let home = d.path().join("home");
    let cfg = arteliq::config::Config::at(home.clone(), None)?;
    let client = d.path().join("local-fixture");
    let task = d.path().join("tasks/probe");
    let hidden = task.join("hidden");
    fs::create_dir_all(&hidden)?;
    fs::write(hidden.join("expected"), "DONE")?;
    fs::write(
        task.join("task.yaml"),
        "id: probe\nkind: writing\ntimeout_s: 45\ngoal: Write DONE to proof.txt\nhidden:\n  - cmp proof.txt .artel_eval/expected\n",
    )?;
    let compiled = Command::new("rustc")
        .args(["--edition=2021", "tests/helpers/comparison.rs", "-o"])
        .arg(&client)
        .status()?;
    assert!(compiled.success());
    let file = home.join("artel.yaml");
    let out = d.path().join("output");
    let mut cmd = Command::new(env!("CARGO_BIN_EXE_arteliq"));
    cmd.env_clear()
        .env("PATH", "/usr/bin:/bin")
        .env("ARTEL_HOME", &home)
        .env("HOME", d.path())
        .args([
            "compare-strategies",
            "probe",
            "--model",
            "fixture-only",
            "--tokens",
            "30",
            "--out",
        ])
        .arg(&out)
        .arg("--tasks-dir")
        .arg(d.path().join("tasks"))
        .arg("--run");
    if let Some(path) = std::env::var_os("LLVM_PROFILE_FILE") {
        cmd.env("LLVM_PROFILE_FILE", path);
    }
    let config = json!({"runtime":"codex","provider":"fixture","codex":{"binary":client,"home":task,"max_resumes":0},
        "sandbox":{"mode":"bwrap","network":false,"require":true},"backoff_base_s":0,"embeddings":{"backend":"off"}});
    write_json(&file, &config)?;
    arteliq::routing::mark(&cfg, "codex", now() + 3600.)?;
    let limited = cmd.output()?;
    assert!(
        !limited.status.success()
            && String::from_utf8_lossy(&limited.stderr).contains("rate limited")
    );
    assert!(!out.exists());
    arteliq::routing::clear(&cfg, None)?;
    let response = cmd.output()?;
    if arteliq::sandbox::backend(&cfg.override_with(config), true).is_err() {
        assert!(!response.status.success());
        assert!(!out.exists());
        return Ok(());
    }
    assert!(
        response.status.success(),
        "{}",
        String::from_utf8_lossy(&response.stderr)
    );
    let v = read_json(&out.join("comparison.json"))?;
    assert_eq!(serde_json::from_slice::<Json>(&response.stdout)?, v);
    assert_eq!(v["complete"], true);
    assert_eq!(v["rows"].as_array().unwrap().len(), 3);
    let row = &v["rows"][0];
    assert_eq!(row["result"], "solved", "{v}");
    assert_eq!(row["cached"], 100);
    assert_eq!(row["tokens"], 27);
    assert_eq!(row["processed_tokens"], 127);
    assert_eq!(v["summary"]["codex"]["solved"], 1);
    for arm in ["team", "adaptive"] {
        assert_eq!(v["summary"][arm]["runs"], 1);
        assert_eq!(v["summary"][arm]["solved"], 0);
        assert!(v["summary"][arm]["solved_median_tokens"].is_null());
    }
    assert!(!task.join("changed").exists());
    assert_eq!(fs::read_to_string(hidden.join("expected"))?, "DONE");
    assert!(!cmd.output()?.status.success());
    Ok(())
}
