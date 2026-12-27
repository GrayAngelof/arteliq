//! A complete offline generation against a tiny, independently compiled
//! Rust target. The target delegates its simulated model calls to this CLI.
use arteliq::{Json, Result, evolve::git, util::*};
use serde_json::json;
use std::{fs, path::Path, process::Command};
fn repo(root: &Path) -> Result<()> {
    fs::create_dir_all(root.join("src"))?;
    fs::create_dir_all(root.join("evals/tasks/probe/hidden"))?;
    fs::write(root.join("README.md"), "initial\n")?;
    fs::write(root.join(".gitignore"), "/target/\n")?;
    fs::write(
        root.join("Cargo.toml"),
        "[package]\nname=\"arteliq\"\nversion=\"0.0.1\"\nedition=\"2024\"\n",
    )?;
    fs::write(
        root.join("Cargo.lock"),
        "version = 4\n[[package]]\nname = \"arteliq\"\nversion = \"0.0.1\"\n",
    )?;
    fs::write(
        root.join("src/main.rs"),
        format!(
            r#"
    fn main(){{
        let status=std::process::Command::new({:?}).args(std::env::args_os().skip(1)).status().unwrap();
        std::process::exit(status.code().unwrap_or(1));
    }}
    #[test] fn public_test(){{assert!(!include_str!("../README.md").is_empty())}}
    "#,
            env!("CARGO_BIN_EXE_arteliq")
        ),
    )?;
    fs::write(
        root.join("evals/tasks/probe/task.yaml"),
        "id: probe\ngoal: Check the README\nhidden:\n  - rust_test: hidden.rs\n",
    )?;
    fs::write(
        root.join("evals/tasks/probe/hidden/hidden.rs"),
        r#"#[test] fn output(){assert!(std::fs::read_to_string("README.md").unwrap().contains("Done."));}"#,
    )?;
    fs::write(
        root.join("roadmap.yaml"),
        "items:\n  - id: trial\n    title: Change the README\n    mode: evolve\n    wave: 1\n    status: planned\n",
    )?;
    git(root, &["init", "-q", "-b", "main"])?;
    git(root, &["config", "user.email", "test@example.invalid"])?;
    git(root, &["config", "user.name", "Native evolution test"])?;
    git(root, &["add", "--", "."])?;
    git(root, &["commit", "-q", "-m", "fixture"])?;
    Ok(())
}
fn cli(home: &Path, repo: &Path, args: &[&str]) -> Command {
    let mut c = Command::new(env!("CARGO_BIN_EXE_arteliq"));
    c.current_dir(repo)
        .env_remove("CARGO_TARGET_DIR")
        .env_remove("CARGO_BUILD_TARGET_DIR")
        .env("ARTEL_HOME", home)
        .args(args);
    c
}
fn run(home: &Path, repo: &Path, args: &[&str]) -> Result<Json> {
    let out = cli(home, repo, args).output()?;
    assert!(
        out.status.success(),
        "{args:?} failed: {} {}",
        String::from_utf8_lossy(&out.stderr),
        String::from_utf8_lossy(&out.stdout)
    );
    Ok(serde_json::from_slice(&out.stdout)?)
}
#[test]
fn generation_recovery_and_remeasurement_do_not_merge_synthetic_results() -> Result<()> {
    let t = tempfile::tempdir()?;
    let checkout = t.path().join("demo");
    let home = t.path().join("home");
    repo(&checkout)?;
    private_dir(&home)?;
    let cfg = json!({"runtime":"native","provider":"scripted","sandbox":{"mode":"off"},"scripted":{"plan":{"project_name":"trial","workers":[{"name":"Ada","role":"writer","soul":"Write verified documentation.","rules":["Write Markdown"],"skills":[]}],"tasks":[{"key":"docs","title":"Write README","body":"Write the document in shared/README.md.","assignee":"Ada","criteria":["README exists"],"checks":["test -s README.md"]}]}}});
    write_json(&home.join("artel.yaml"), &cfg)?;
    let original = git(&checkout, &["rev-parse", "HEAD"])?;
    let dry = run(
        &home,
        &checkout,
        &["evolve", "--dry-run", "--items", "trial"],
    )?;
    assert_eq!(dry["roadmap"][0]["id"], "trial");
    assert!(!home.join("evolution/demo/state.json").exists());
    // Pause without consuming a provider call, then resume the same plan.
    write_json(&home.join("limits.json"), &json!({"native":now()+900.}))?;
    let paused = cli(
        &home,
        &checkout,
        &[
            "evolve",
            "--no-wait",
            "--items",
            "trial",
            "--repairs",
            "0",
            "--screen-tasks",
            "probe",
            "--finalists",
            "1",
        ],
    )
    .output()?;
    assert!(!paused.status.success());
    let state = home.join("evolution/demo/state.json");
    assert_eq!(read_json(&state)?["pending"]["phase"], "paused");
    write_json(&home.join("limits.json"), &json!({}))?;
    let result = run(&home, &checkout, &["evolve", "--resume", "--no-wait"])?;
    assert_eq!(result["generation"], 1);
    let entry = &result["candidates"][0];
    assert_eq!(entry["tests"]["ok"], true, "{entry}");
    assert_eq!(entry["screen"]["summary"]["pass_rate"], 1., "{entry}");
    assert_eq!(entry["summary"]["pass_rate"], 1.);
    assert_eq!(entry["accepted"], false);
    assert!(string(&entry["reason"]).contains("scripted"));
    assert_eq!(result["merged"], false);
    assert_eq!(git(&checkout, &["rev-parse", "HEAD"])?, original);
    assert!(read_json(&state)?["pending"].is_null());
    run(
        &home,
        &checkout,
        &["evolve", "--reopen", "1", "--reason", "test repeat"],
    )?;
    let second = run(&home, &checkout, &["evolve", "--resume", "--no-wait"])?;
    assert_eq!(second["attempt"], 1);
    assert_eq!(second["candidates"][0]["commit"], entry["commit"]);
    assert_eq!(second["candidates"][0]["reused"], true);
    let events = run(&home, &checkout, &["evolution", "--json"])?;
    assert!(
        array(&events["ledger"])
            .iter()
            .any(|e| e["kind"] == "voided")
    );
    assert_eq!(git(&checkout, &["status", "--porcelain"])?, "");
    Ok(())
}
