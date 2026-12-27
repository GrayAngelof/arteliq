use super::*;
use crate::{
    config::Config,
    process::Stop,
    project::{Create, Persona},
    testutil::serve,
};
fn project(patch: Json) -> Result<(tempfile::TempDir, Project)> {
    let d = tempfile::tempdir()?;
    let c = Config::at(d.path().to_owned(), None)?
        .override_with(json!({"provider":"scripted","runtime":"native","sandbox":{"mode":"off"}}))
        .override_with(patch);
    let p = Project::create(&c, "global secret objective", Create::default())?;
    Ok((d, p))
}
fn invoke(p: &Project, role: &str, purpose: &str) -> Result<Invocation> {
    let mut ctx = ToolContext::new(
        p,
        role,
        &p.worker("Ada").join("workspace"),
        &p.shared,
        &Stop::default(),
    )?;
    if role == "worker" {
        let worker = Persona {
            name: "Ada".into(),
            role: "engineer".into(),
            ..Default::default()
        };
        p.hire(&worker)?;
        ctx.persona = Some(worker);
        ctx.task = json!({"title":"Write","checks":["test -s report.md"],"attempts":0});
    }
    Ok(Invocation::new(
        ctx,
        purpose,
        "Role description",
        "card only",
    ))
}
#[test]
fn offline_writes_runs_and_bills_each_turn_once() -> Result<()> {
    let (_t, p) = project(json!({}))?;
    let engine = Engine::default();
    let run = invoke(&p, "worker", "work")?;
    let note = run.instructions("codex", &run.ctx.cwd);
    assert!(!note.contains("global secret objective"));
    assert!(note.contains("task_submit") && note.contains("MCP"));
    let out = engine.run(run)?;
    assert_eq!(out.name(), "task_submit", "{out:?}");
    assert!(p.shared.join("report.md").is_file());
    assert_eq!(out.turns, 5);
    assert_eq!(p.meta()?["usage"]["requests"], 5);
    assert_eq!(p.meta()?["tiers"]["medium_tokens"], out.usage.counted());
    assert_eq!(p.meta()?["usage"]["input_tokens"], out.usage.input_tokens);
    let out = engine.run(invoke(&p, "reviewer", "review")?)?;
    assert_eq!(out.name(), "review_verdict", "{out:?}");
    assert!(out.payload()["passed"] == true);
    Ok(())
}
#[test]
fn role_cannot_loop_and_other_agents_keep_working() -> Result<()> {
    for (k, n) in [("idle_task", 3), ("repeat_task", 6)] {
        let (_t, p) = project(json!({"scripted":{(k):"Write"}}))?;
        let e = Engine::default();
        let out = e.run(invoke(&p, "worker", "work")?)?;
        assert_eq!(out.status, "stalled", "{out:?}");
        assert_eq!(out.turns, n);
        assert!(out.terminal.is_none());
        let out = e.run(invoke(&p, "intake", "intake")?)?;
        assert_eq!(out.name(), "submit_contract");
    }
    Ok(())
}
#[test]
fn next_turn_stops_at_token_boundary() -> Result<()> {
    let (_t, p) = project(json!({"budgets":{"max_total_tokens":100}}))?;
    let engine = Engine::default();
    let out = engine.run(invoke(&p, "worker", "work")?)?;
    assert_eq!(out.status, "budget");
    assert_eq!(out.turns, 1);
    assert_eq!(out.usage.counted(), 100);
    assert!(!p.shared.join("report.md").exists());
    Ok(())
}
fn response(name: &str, input: Json) -> Json {
    json!({"choices":[{"finish_reason":"tool_calls","message":{"tool_calls":[{"id":uid(),"function":{"name":name,"arguments":input.to_string()}}]}}],"usage":{"prompt_tokens":100,"prompt_tokens_details":{"cached_tokens":90},"completion_tokens":3}})
}
#[test]
fn json_transport_recovers_after_invalid_tool_and_counts_cache() -> Result<()> {
    let (server, handle) = serve(vec![
        response("review_verdict", json!({"passed":"false","feedback":"x"})),
        response("review_verdict", json!({"passed":false,"feedback":"fix x"})),
    ])?;
    let (_t, p) = project(
        json!({"provider":"local","providers":{"local":{"base_url":server,"api_key_env":"","model":"local"}}}),
    )?;
    let out = Engine::default().run(invoke(&p, "reviewer", "review")?)?;
    assert_eq!(out.name(), "review_verdict", "{out:?}");
    assert_eq!(out.payload()["passed"], false);
    let requests = handle.join().unwrap();
    assert_eq!(requests.len(), 2);
    assert!(string(&requests[1]["messages"][3]["content"]).contains("expected boolean"));
    assert_eq!(out.usage.cached, 180);
    assert_eq!(out.usage.counted(), 26);
    Ok(())
}
#[test]
fn absent_usage_is_never_silently_counted_as_free() -> Result<()> {
    let mut r = response("review_verdict", json!({"passed":true,"feedback":"ok"}));
    r["usage"] = Json::Null;
    let (server, handle) = serve(vec![r])?;
    let (_t, p) = project(
        json!({"provider":"local","providers":{"local":{"base_url":server,"api_key_env":""}},"budgets":{"max_total_tokens":1000}}),
    )?;
    let out = Engine::default().run(invoke(&p, "reviewer", "review")?)?;
    assert_eq!(out.status, "budget");
    assert!(out.usage_missing && out.terminal.is_none());
    assert_eq!(handle.join().unwrap().len(), 1);
    Ok(())
}
#[cfg(unix)]
#[test]
fn shell_write_during_review_discards_verdict_not_usage() -> Result<()> {
    let (server, handle) = serve(vec![
        response(
            "bash",
            json!({"command":"echo tamper > \"$ARTEL_SHARED/test.txt\""}),
        ),
        response(
            "review_verdict",
            json!({"passed":true,"feedback":"tampered"}),
        ),
    ])?;
    let (_t, p) = project(
        json!({"provider":"local","providers":{"local":{"base_url":server,"api_key_env":""}}}),
    )?;
    let path = p.shared.join("test.txt");
    std::fs::write(&path, "original")?;
    let out = Engine::default().run(invoke(&p, "reviewer", "review")?)?;
    assert_eq!(handle.join().unwrap().len(), 2);
    assert_eq!(out.status, "error", "{out:?}");
    assert!(out.terminal.is_none());
    assert_eq!(out.usage.counted(), 26);
    assert_eq!(std::fs::read_to_string(path)?, "original");
    Ok(())
}
#[test]
fn compaction_keeps_task_and_recent_tool_replies() {
    let mut msgs = vec![json!({"role":"user","content":"first"})];
    for i in 0..5 {
        msgs.push(json!({"role":"assistant","content":[{"type":"tool_use","name":"read_file","id":i,"input":{"path":"file"}}]}));
        msgs.push(json!({"role":"user","content":[{"type":"tool_result","tool_use_id":i,"content":"x".repeat(6000)}]}));
    }
    let recent = msgs[msgs.len() - 4..].to_vec();
    assert!(compact(&mut msgs, 100) > 0);
    assert!(string(&msgs[0]["content"]).contains("first"));
    assert_eq!(msgs[1..], recent);
}

#[test]
fn codex_records_successful_edits_and_hides_long_credentials_before_truncation() -> Result<()> {
    let (_dir, p) = project(json!({}))?;
    let mut run = invoke(&p, "worker", "work")?;
    let mut conversation = stream::Conversation::default();
    let mut out = Outcome::default();
    let mut a = stream::Attempt::default();
    let secret = format!("AUTH_TOKEN={}canary", "a".repeat(6050));
    let frames = [
        json!({"type":"thread.started","thread_id":"t-1"}),
        json!({"type":"item.started","item":{"type":"command_execution","command":"pwd"}}),
        json!({"type":"item.completed","item":{"type":"command_execution","id":"c","command":"pwd","aggregated_output":secret,"exit_code":0}}),
        json!({"type":"item.completed","item":{"type":"file_change","id":"p","status":"completed","changes":[{"path":"report.md"}]}}),
        json!({"type":"item.completed","item":{"item_type":"file_change","id":"f","status":"failed","changes":[{"path":"missing.md"}]}}),
        json!({"type":"item.completed","item":{"type":"web_search","query":"keyword","id":"s"}}),
        json!({"type":"item.completed","item":{"type":"mcp_tool_call","server":"artel","tool":"list_files","id":"m"}}),
        json!({"type":"item.completed","item":{"type":"agent_message","text":"Work summary"}}),
        json!({"type":"turn.completed","usage":{"input_tokens":300,"cached_input_tokens":210,"output_tokens":30}}),
        json!({"type":"turn.completed","usage":{"input_tokens":0,"output_tokens":0}}),
    ];
    for frame in frames {
        conversation.event(frame, &mut run.ctx, &mut out, &mut a)?;
    }
    assert_eq!(out.turns, 6);
    assert_eq!(out.tool_calls, 4);
    assert_eq!(run.ctx.edited, ["report.md"]);
    assert_eq!(a.usage.unwrap().counted(), 120);
    assert_eq!(conversation.totals.id, "t-1");
    let results = p.log.read(0, 12, &["tool/result"])?;
    assert_eq!(results[0]["redacted"], true);
    assert_eq!(results[2]["is_error"], true);
    assert!(!json!(p.log.all()?).to_string().contains("canary"));
    assert!(!run.ctx.outputs.join("").contains("canary"));
    Ok(())
}
#[test]
fn claude_associates_tool_results_by_id_and_uses_final_counters() -> Result<()> {
    let (_dir, p) = project(json!({}))?;
    let mut run = invoke(&p, "worker", "work")?;
    let mut c = stream::Conversation::default();
    let mut out = Outcome::default();
    let mut a = stream::Attempt::default();
    let frames = [
        json!({"type":"system","subtype":"init","model":"m1","session_id":"claude-session"}),
        json!({"type":"assistant","message":{"id":"a","model":"m2","usage":{"input_tokens":2,"output_tokens":7},"content":[
            {"type":"text","text":"Making two edits"},
            {"type":"tool_use","id":"u1","name":"Edit","input":{"file_path":"error.md"}},
            {"type":"tool_use","id":"u2","name":"Write","input":{"file_path":"good.md"}},
            {"type":"tool_use","id":"u3","name":"Bash","input":{"command":"pwd"}},
            {"type":"tool_use","id":"u4","name":"mcp__artel__read_file","input":{"path":"good.md"}}
        ]}}),
        json!({"type":"user","message":{"content":[
            {"type":"tool_result","tool_use_id":"unknown","content":"skip"},
            {"type":"tool_result","tool_use_id":"u2","content":"ok"},
            {"type":"tool_result","tool_use_id":"u1","is_error":true,"content":"cannot edit"},
            {"type":"tool_result","tool_use_id":"u3","content":[{"text":"working "},{"text":"directory"}]},
            {"type":"tool_result","tool_use_id":"u2","content":"duplicate"}
        ]}}),
        json!({"type":"result","session_id":"claude-session","total_cost_usd":0.02,"usage":{"input_tokens":12,"output_tokens":9}}),
    ];
    for frame in frames {
        c.event(frame, &mut run.ctx, &mut out, &mut a)?;
    }
    assert_eq!(run.ctx.edited, ["good.md"]);
    assert_eq!(run.ctx.outputs, ["working directory"]);
    assert_eq!(out.tool_calls, 3);
    assert_eq!(out.model, "m2");
    assert_eq!(a.partial.unwrap().counted(), 9);
    assert_eq!(a.usage.unwrap().counted(), 21);
    assert_eq!(a.usage.unwrap().cost_usd, 0.02);
    assert_eq!(p.log.read(0, 8, &["tool/result"])?.len(), 3);
    Ok(())
}
#[test]
fn malformed_or_regressing_counters_cannot_hide_errors() -> Result<()> {
    let (_dir, p) = project(json!({}))?;
    let mut run = invoke(&p, "worker", "work")?;
    let mut c = stream::Conversation::default();
    let mut out = Outcome::default();
    c.totals.billed.input_tokens = 100;
    for usage in [
        json!({"input_tokens":50,"output_tokens":0}),
        json!({"input_tokens":128,"cached_input_tokens":134,"output_tokens":1}),
        Json::Null,
    ] {
        let mut a = stream::Attempt::default();
        c.event(
            json!({"type":"turn.completed","usage":usage}),
            &mut run.ctx,
            &mut out,
            &mut a,
        )?;
        assert!(a.completed && a.usage.is_none());
    }
    assert_eq!(p.log.read(0, 6, &["llm/error"])?.len(), 3);
    for frame in [
        json!({"type":"error","message":"password=canary"}),
        json!({"type":"turn.failed","error":{"message":"secret=canary"}}),
        json!({"type":"item.completed","item":{"type":"error","message":"token=canary"}}),
        json!({"type":"result","is_error":true,"result":"API_KEY=canary"}),
    ] {
        let mut a = stream::Attempt::default();
        c.event(frame, &mut run.ctx, &mut out, &mut a)?;
        assert!(!a.failed.is_empty() && !a.failed.contains("canary"));
    }
    Ok(())
}
