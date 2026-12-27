use arteliq::{
    Result,
    agent::{Engine, Invocation, Outcome},
    config::Config,
    process::Stop,
    project::{Create, Project},
    routing,
    tools::Context,
};
use serde_json::json;
use std::{path::PathBuf, process::Command, sync::OnceLock};
fn provider() -> PathBuf {
    static BIN: OnceLock<PathBuf> = OnceLock::new();
    BIN.get_or_init(|| {
        let dir = PathBuf::from(env!("CARGO_BIN_EXE_arteliq"))
            .parent()
            .unwrap()
            .join("fixtures");
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join(format!(
            "fixture-client-{}{}",
            std::process::id(),
            std::env::consts::EXE_SUFFIX
        ));
        let status = Command::new("rustc")
            .args(["--edition=2021", "tests/helpers/client.rs", "-o"])
            .arg(&path)
            .status()
            .unwrap();
        assert!(status.success());
        path
    })
    .clone()
}
fn invoke(rt: &str, case: &str, limit: u64) -> Result<(tempfile::TempDir, Project, Outcome)> {
    let tmp = tempfile::tempdir()?;
    let cfg=Config::at(tmp.path().join("test home"),None)?.override_with(json!({"runtime":rt,"budgets":{"max_total_tokens":limit},
        "codex":{"model":"gpt-6.3-astra","reasoning_effort":"medium","home":tmp.path().join("codex")}}))
        .override_with(json!({(rt):{"binary":provider(),"timeout_s":6,"max_resumes":1,"extra_args":["--fixture",case,"--bridge-exe",env!("CARGO_BIN_EXE_arteliq")]}}));
    let cfg = if case == "masked" {
        let path = tmp.path().join("sealed tests");
        std::fs::create_dir(&path)?;
        std::fs::write(path.join("hidden.rs"), "unreadable")?;
        cfg.override_with(json!({"sandbox":{"mode":"bwrap","hidden":[path]},(rt):{"extra_args":["--fixture",case,"--bridge-exe",env!("CARGO_BIN_EXE_arteliq"),"--hidden",path]}}))
    } else {
        cfg
    };
    let p = Project::create(&cfg, "test", Create::default())?;
    let ctx = Context::new(&p, "reviewer", &p.shared, &p.shared, &Stop::default())?;
    let out = Engine::default().run(Invocation::new(
        ctx,
        "review",
        "review",
        "prompt >user-secret<",
    ))?;
    assert_eq!(std::fs::read_dir(cfg.home.join("run"))?.count(), 0);
    Ok((tmp, p, out))
}
#[test]
fn codex_continuation_one_tool_and_cumulative_counters() -> Result<()> {
    let (_t, p, out) = invoke("codex", "continuation", 0)?;
    assert_eq!(out.name(), "review_verdict", "{out:?}");
    assert_eq!(
        (out.tool_calls, out.usage.cached, out.usage.counted()),
        (1, 94, 96)
    );
    assert!(!out.usage_missing);
    assert_eq!(p.meta()?["usage"]["requests"], 2);
    let attempts = p.log.read(0, 10, &["agent/attempt"])?;
    assert_eq!(attempts.len(), 2);
    assert_eq!(attempts[1]["usage"]["input_tokens"], 14);
    assert_eq!(p.log.read(0, 10, &["tool/call"])?.len(), 1);
    Ok(())
}
#[test]
fn subscription_stream_settles_partial_usage_at_budget() -> Result<()> {
    let (_t, p, out) = invoke("codex", "checkpoint", 100)?;
    assert_eq!(out.status, "budget", "{out:?}");
    assert!(out.usage_missing);
    assert_eq!(out.usage.counted(), 102);
    assert_eq!(p.meta()?["usage"]["cached"], 40);
    Ok(())
}
#[test]
fn absent_cli_usage_pauses_budgeted_run() -> Result<()> {
    let (_t, _p, out) = invoke("codex", "missing", 1000)?;
    assert_eq!(out.status, "budget", "{out:?}");
    assert!(out.terminal.is_none() && out.usage_missing);
    Ok(())
}
#[test]
fn codex_limits_and_loop_are_distinct() -> Result<()> {
    let (_t, p, out) = invoke("codex", "limit", 0)?;
    assert_eq!(out.status, "error");
    assert!(routing::limits(&p.config)["codex"].is_number(), "{out:?}");
    let (_t, p, out) = invoke("codex", "loop", 0)?;
    assert_eq!(out.status, "stalled", "{out:?}");
    assert_eq!(p.log.read(0, 10, &["agent/loop_warning"])?.len(), 1);
    Ok(())
}
#[test]
fn claude_charges_cache_writes_and_uses_private_mcp_config() -> Result<()> {
    let (_t, p, out) = invoke("claude_code", "ok", 0)?;
    assert_eq!(out.name(), "review_verdict", "{out:?}");
    assert_eq!(out.tool_calls, 1);
    assert_eq!(out.usage.counted(), 47);
    assert_eq!(p.meta()?["usage"]["cost_usd"], 0.03);
    Ok(())
}

#[cfg(target_os = "linux")]
#[test]
fn provider_builtins_cannot_read_the_hidden_tests() -> Result<()> {
    let probe = tempfile::tempdir()?;
    let c = Config::at(probe.path().join("home"), None)?;
    if arteliq::sandbox::backend(&c, true).is_err() {
        return Ok(());
    }
    for rt in ["codex", "claude_code"] {
        let (t, _, out) = invoke(rt, "masked", 0)?;
        assert_eq!(out.name(), "review_verdict", "{out:?}");
        assert_eq!(
            std::fs::read_to_string(t.path().join("sealed tests/hidden.rs"))?,
            "unreadable"
        );
        assert!(!t.path().join("sealed tests/attempt").exists());
    }
    Ok(())
}
