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
fn partial_claude_frames_use_per_message_high_water_marks() -> Result<()> {
    let (_dir, p, out) = invoke("claude_code", "partial", 0)?;
    assert_eq!(out.name(), "review_verdict", "{out:?}");
    assert!(out.usage_missing);
    assert_eq!(out.usage.input_tokens, 64);
    assert_eq!(out.usage.output_tokens, 15);
    assert_eq!(out.usage.cached, 80);
    let attempts = p.log.read(0, 5, &["agent/attempt"])?;
    assert_eq!(attempts.len(), 1);
    assert_eq!(attempts[0]["usage_source"], "stream_partial");
    assert_eq!(attempts[0]["usage_missing"], true);
    let (_dir, _p, limited) = invoke("claude_code", "partial", 9000)?;
    assert_eq!(limited.status, "budget");
    assert!(limited.terminal.is_none());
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
    let c = Config::at(probe.path().join("home"), None)?
        .override_with(json!({"sandbox":{"mode":"bwrap","require":true}}));
    let available = arteliq::sandbox::backend(&c, true).is_ok();
    for rt in ["codex", "claude_code"] {
        let (t, _, out) = invoke(rt, "masked", 0)?;
        if available {
            assert_eq!(out.name(), "review_verdict", "{out:?}");
        } else {
            assert_eq!(out.status, "error", "{out:?}");
            assert!(out.error.contains("Sandbox unavailable"), "{out:?}");
            assert_eq!(out.tool_calls, 0);
        }
        assert_eq!(
            std::fs::read_to_string(t.path().join("sealed tests/hidden.rs"))?,
            "unreadable"
        );
        assert!(!t.path().join("sealed tests/attempt").exists());
    }
    Ok(())
}

fn fake_accounts() -> Result<(tempfile::TempDir, Config)> {
    let d = tempfile::tempdir()?;
    let c = Config::at(d.path().join("profile"), None)?.override_with(json!({
        "codex":{"binary":provider(),"home":d.path().join("cli-home")},
        "claude_code":{"binary":provider()},
        "runtime":"auto","provider":"offline-fixture"
    }));
    Ok((d, c))
}
#[test]
fn provider_state_uses_only_the_client_status_and_exposes_no_profile_details() -> Result<()> {
    let (_d, c) = fake_accounts()?;
    for (rt, method) in [("codex", "ChatGPT"), ("claude_code", "подписка Claude")] {
        let status = routing::cli_status(&c, rt, true);
        assert_eq!(status["logged_in"], true, "{status}");
        assert_eq!(status["method"], method);
        assert_eq!(status["version"], "fixture 1.0");
        assert!(!status.to_string().contains("private@example.invalid"));
        assert_eq!(arteliq::providers::logout(&c, rt)?["ok"], true);
    }
    assert!(arteliq::providers::login_command(&c, "native").is_err());
    assert!(arteliq::providers::logout(&c, "native").is_err());
    Ok(())
}
#[test]
fn cancel_device_flow_and_clear_the_challenge() -> Result<()> {
    let (_d, c) = fake_accounts()?;
    let login = arteliq::providers::Login::default();
    assert_eq!(login.state()["phase"], "idle");
    let waiting = login.start(&c, "codex")?;
    assert_eq!(waiting["phase"], "waiting", "{waiting}");
    assert_eq!(waiting["code"], "DEMO-1234");
    assert_eq!(login.state(), waiting);
    assert_eq!(login.start(&c, "codex")?, waiting);
    assert_eq!(login.cancel(), json!({"phase":"cancelled"}));
    assert!(login.submit("synthetic").is_err());
    assert!(login.state().get("code").is_none());
    Ok(())
}
#[test]
fn subscription_client_receives_exactly_one_line_and_diagnostics_remain_private() -> Result<()> {
    let (_d, c) = fake_accounts()?;
    let login = arteliq::providers::Login::default();
    for (line, phase) in [("not-valid", "error"), ("synthetic", "done")] {
        let v = login.start(&c, "claude_code")?;
        assert_eq!(v["phase"], "waiting", "{v}");
        assert!(!v.to_string().contains("unused-diagnostic"));
        assert!(login.submit("line\nbreak").is_err());
        assert!(login.submit("").is_err());
        assert_eq!(login.state()["phase"], "waiting");
        let result = login.submit(line)?;
        assert_eq!(result["phase"], phase, "{result}");
        assert!(result.get("url").is_none());
        assert!(!result.to_string().contains("unused-diagnostic"));
        assert!(login.submit(line).is_err());
    }
    Ok(())
}

#[test]
fn app_opens_the_selected_browser_with_a_private_profile_and_no_token() -> Result<()> {
    let tmp = tempfile::tempdir()?;
    let home = tmp.path().join("dashboard test");
    let port = std::net::TcpListener::bind(("127.0.0.1", 0))?
        .local_addr()?
        .port();
    let url = format!("http://127.0.0.1:{port}/");
    let output = Command::new(env!("CARGO_BIN_EXE_arteliq"))
        .args(["app", "--no-start", "--json", "--port", &port.to_string()])
        .env("ARTEL_HOME", &home)
        .env("ARTEL_BROWSER", provider())
        .env("PATH", "")
        .output()?;
    assert!(output.status.success(), "{:?}", output.stderr);
    let json: serde_json::Value = serde_json::from_slice(&output.stdout)?;
    assert_eq!(json, json!({"url":url,"started":false}));
    let file = home.join("launch-args");
    for _ in 0..100 {
        if file.is_file() {
            break;
        }
        std::thread::sleep(std::time::Duration::from_millis(25));
    }
    let params = std::fs::read_to_string(file)?;
    let args = params.lines().collect::<Vec<_>>();
    assert_eq!(args[0], format!("--app={url}"));
    assert_eq!(
        args[1],
        format!(
            "--user-data-dir={}",
            home.canonicalize()?.join("app-profile").display()
        )
    );
    assert!(!params.contains("token"));
    Ok(())
}

#[test]
fn http_worker_probes_only_its_configured_sandbox_and_never_weakens_checks() -> Result<()> {
    for (role, request, marker, extra, expected) in [
        (
            "worker",
            "Проверь HTTP сервер",
            "loopback-denied",
            false,
            "denied",
        ),
        (
            "worker",
            "test localhost",
            "loopback-ok",
            false,
            "available",
        ),
        ("worker", "test socket", "unrelated", false, "unknown"),
        ("worker", "test 127.0.0.1", "fail", false, "unknown"),
        ("worker", "test loopback", "loopback-ok", true, "unknown"),
        ("worker", "check the README", "loopback-denied", false, ""),
        ("reviewer", "test HTTP", "loopback-denied", false, ""),
    ] {
        let dir = tempfile::tempdir()?;
        let home = dir.path().join("codex");
        std::fs::create_dir(&home)?;
        std::fs::write(home.join("probe-response"), marker)?;
        let cfg=Config::at(dir.path().join("profile"),None)?.override_with(json!({
           "runtime":"codex","codex":{"binary":provider(),"network":false,"timeout_s":6,"home":home,
           "extra_args":if extra{vec!["--local-option"]}else{Vec::<&str>::new()}}
       }));
        let p = Project::create(&cfg, "private goal", Create::default())?;
        let mut ctx = Context::new(&p, role, &p.shared, &p.shared, &Stop::default())?;
        ctx.task = json!({"id":"t","checks":["cargo test required"]});
        let out = Engine::default().run(Invocation::new(ctx, "work", "exercise", request))?;
        let prompt =
            std::fs::read_to_string(home.join("prompt")).unwrap_or_else(|_| panic!("{out:?}"));
        assert!(prompt.contains(request));
        let rows = p.log.read(0, 8, &["codex/loopback"])?;
        assert_eq!(
            rows.len(),
            usize::from(!expected.is_empty()),
            "{request}: {out:?}"
        );
        if !expected.is_empty() {
            assert_eq!(rows[0]["status"], expected);
        }
        assert_eq!(
            prompt.contains("unverified, never passed"),
            expected == "denied"
        );
        let args = home.join("probe-args");
        assert_eq!(args.exists(), !extra && !expected.is_empty());
        if args.exists() {
            let data = std::fs::read_to_string(args)?;
            assert!(data.contains("sandbox_workspace_write.network_access=false"));
            assert!(data.ends_with("\n__loopback") && !data.contains(request));
        }
    }
    Ok(())
}
