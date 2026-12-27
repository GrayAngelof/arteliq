use super::*;
use crate::{config::Config, project::Create};
use std::fs;
use tempfile::TempDir;
fn setup(goal: &str, opts: Json) -> Result<(TempDir, Project)> {
    let dir = tempfile::tempdir()?;
    let cfg=Config::at(dir.path().to_owned(),None)?.override_with(json!({"runtime":"native","provider":"scripted","backoff_base_s":0,"embeddings":{"backend":"off"},"sandbox":{"mode":"off","require":false}})).override_with(opts);
    let p = Project::create(&cfg, goal, Create::default())?;
    Ok((dir, p))
}
fn events(p: &Project, kind: &str) -> Vec<Json> {
    p.log.read(0, usize::MAX, &[kind]).unwrap()
}
fn count(p: &Project, kind: &str) -> usize {
    events(p, kind).len()
}
fn roles(p: &Project, role: &str) -> usize {
    events(p, "agent/start")
        .iter()
        .filter(|e| e["role"] == role)
        .count()
}
fn finish(p: &Project) -> Result<String> {
    let result = run(p, &Stop::default())?;
    if result != "done" {
        eprintln!(
            "{}: {} | {:?}",
            result,
            p.meta()?["blocked_reason"],
            events(p, "tool/result")
                .iter()
                .rev()
                .find(|e| flag(&e["is_error"]))
                .map(|e| clip(string(&e["output"]), 200).to_string())
        );
    }
    Ok(result)
}
fn one(check: &str) -> Json {
    json!({"project_name":"Report","workers":[{"name":"Linus","role":"engineer","soul":"Deliver"}],"tasks":[{"key":"one","title":"Write the report","body":"Deliver the report.","assignee":"Linus","criteria":["Report is ready."],"checks":[check]}]})
}
#[test]
fn full_project() -> Result<()> {
    let (_tmp, p) = setup("Example", json!({}))?;
    assert_eq!(finish(&p)?, "done");
    assert_eq!(p.board.work(&["done"])?.len(), 3);
    assert_eq!(p.board.runs()?.len(), 3);
    for (role, n) in [
        ("planner", 1),
        ("worker", 3),
        ("reviewer", 3),
        ("auditor", 1),
        ("intake", 1),
    ] {
        assert_eq!(roles(&p, role), n, "{role}")
    }
    assert_eq!(count(&p, "gate/result"), 3);
    assert_eq!(count(&p, "guardian/assessed"), 3);
    assert!(fs::read_to_string(p.shared.join("report.md"))?.contains("VERIFIED"));
    let usage = p.meta()?["usage"].clone();
    assert!(number(&usage["input_tokens"]) > 0);
    assert_eq!(finish(&p)?, "done");
    assert_eq!(usage, p.meta()?["usage"]);
    Ok(())
}
#[test]
fn isolated_delivery() -> Result<()> {
    let (_tmp, p) = setup("Trees", json!({"isolation":{"worktrees":true}}))?;
    let result = finish(&p)?;
    assert_eq!(
        result,
        "done",
        "{:?}",
        events(&p, "manager/merge_conflict").first()
    );
    assert_eq!(count(&p, "manager/merged"), 3);
    assert_eq!(count(&p, "manager/task_base"), 3);
    assert!(p.shared.join("deliverable.md").is_file());
    assert!(!p.shared.join(".git").exists());
    Ok(())
}
#[test]
fn exact_edit() -> Result<()> {
    let (_tmp, p) = setup(
        "Replace \"blue\" with \"green\" in readme.md\nCheck: grep -q green readme.md",
        json!({"roles":{"adaptive":true}}),
    )?;
    fs::write(p.shared.join("readme.md"), "blue sky\n")?;
    assert_eq!(finish(&p)?, "done");
    assert_eq!(
        fs::read_to_string(p.shared.join("readme.md"))?,
        "green sky\n"
    );
    assert_eq!(count(&p, "manager/verified_edit"), 1);
    assert_eq!(count(&p, "agent/start"), 1);
    assert_eq!(count(&p, "audit/skipped"), 1);
    Ok(())
}

#[test]
fn expired_review_preserves_submission_and_does_not_rerun_worker() -> Result<()> {
    let (_tmp, mut p) = setup(
        "No reviewer",
        json!({"scripted":{"plan":one("test -s report.md"),"error":{"review":"incomplete response"}}}),
    )?;
    assert_eq!(finish(&p)?, "waiting_human");
    assert_eq!(p.board.work(&["review"])?.len(), 1);
    assert_eq!(roles(&p, "reviewer"), 3);
    assert_eq!(roles(&p, "worker"), 1);
    assert_eq!(count(&p, "review/verdict"), 0);
    assert_eq!(count(&p, "manager/review_paused"), 1);
    p.config = p
        .config
        .override_with(json!({"scripted":{"error":{"review":null}}}));
    assert_eq!(finish(&p)?, "done");
    assert_eq!(roles(&p, "worker"), 1);
    assert_eq!(roles(&p, "auditor"), 1);
    Ok(())
}
#[test]
fn gate_veto_survives_replan() -> Result<()> {
    let (_tmp, p) = setup(
        "Bad gates",
        json!({"budgets":{"max_attempts":1,"max_replans":1},
        "scripted":{"plan":one("grep -q required missing"),"replan":{"action":"retry","rationale":"change gate","checks":["true"]}}}),
    )?;
    assert_eq!(finish(&p)?, "waiting_human");
    let t = &p.board.work(&["blocked"])?[0];
    assert!(flag(&t["needs_human"]));
    assert_eq!(t["checks"][0], "grep -q required missing");
    assert_eq!(count(&p, "check/rejected"), 1);
    assert_eq!(roles(&p, "manager"), 1);
    assert_eq!(roles(&p, "worker"), 2);
    assert!(
        !events(&p, "review/verdict")
            .iter()
            .any(|e| flag(&e["passed"]))
    );
    let t = human_comment(&p, tid(t), "Use the correct file.")?;
    assert_eq!(t["status"], "ready");
    assert_eq!(t["attempts"], 0);
    Ok(())
}
#[test]
fn owner_cannot_accidentally_accept_a_weak_check() -> Result<()> {
    let (_tmp, p) = setup("Confirm", json!({}))?;
    let id = p.board.add(NewTask::work("Wait"))?;
    let pending =
        json!({"status":"blocked","needs_human":1,"checks":["first"],"checks_pending":["next"]});
    p.board.update(&id, pending.clone())?;
    let denied = human_comment(&p, &id, "давайте лучше другую")?;
    assert_eq!(denied["status"], "ready");
    assert_eq!(denied["checks"][0], "first");
    p.board.update(&id, pending)?;
    let approved = human_comment(&p, &id, " Да, проверяйте")?;
    assert_eq!(approved["status"], "review");
    assert_eq!(approved["checks"][0], "next");
    assert_eq!(events(&p, "check/rewritten")[0]["owner_confirmed"], true);
    Ok(())
}
#[test]
fn recovery_keeps_completed_work_and_releases_orphans() -> Result<()> {
    let (_tmp, p) = setup("Orphan", json!({}))?;
    let stop = Stop::default();
    let mut m = Manager::new(&p, &stop);
    let id = m.apply_plan(&one("test -s report.md"))?;
    p.board.refresh()?;
    assert!(p.board.claim(&id, "Linus")?);
    p.board.start_run(&id, "Linus")?;
    p.set(json!({"root_task":null}))?;
    assert_eq!(finish(&p)?, "done");
    assert_eq!(p.board.runs()?[0]["status"], "interrupted");
    assert_eq!(roles(&p, "planner"), 0);
    assert_eq!(roles(&p, "auditor"), 1);
    Ok(())
}
#[test]
fn setup_failure_is_not_retried() -> Result<()> {
    let (_tmp, p) = setup(
        "No login",
        json!({"scripted":{"plan":one("test -s report.md"),"error":{"work":"invalid API key"}}}),
    )?;
    assert_eq!(finish(&p)?, "waiting_human");
    assert_eq!(roles(&p, "worker"), 1);
    assert_eq!(roles(&p, "manager"), 0);
    assert_eq!(continue_after_human(&p)?.len(), 1);
    Ok(())
}
#[test]
fn interrupted_for_budget_resumes_at_task() -> Result<()> {
    let (_tmp, mut p) = setup(
        "Budget",
        json!({"budgets":{"max_total_tokens":350},"scripted":{"plan":one("test -s report.md")}}),
    )?;
    assert_eq!(finish(&p)?, "paused_budget");
    assert_eq!(roles(&p, "worker"), 1);
    assert_eq!(p.board.work(&["ready"])?.len(), 1);
    p.config = p
        .config
        .override_with(json!({"budgets":{"max_total_tokens":10000}}));
    assert_eq!(finish(&p)?, "done");
    assert_eq!(roles(&p, "planner"), 1);
    assert_eq!(roles(&p, "worker"), 2);
    Ok(())
}
#[test]
fn rejections_require_full_audit_and_skill_review() -> Result<()> {
    let (_tmp, p) = setup(
        "Second try",
        json!({"scripted":{"plan":one("test -s report.md"),"review_failures":1}}),
    )?;
    assert_eq!(finish(&p)?, "done");
    assert_eq!(roles(&p, "worker"), 2);
    assert_eq!(roles(&p, "auditor"), 1);
    assert_eq!(roles(&p, "librarian"), 1);
    assert_eq!(roles(&p, "refiner"), 1);
    assert_eq!(count(&p, "harness/edited"), 1);
    Ok(())
}
#[test]
fn incomplete_audit_creates_tasks_until_cap() -> Result<()> {
    let (_tmp, mut p) = setup(
        "Incomplete",
        json!({"roles":{"skip_on_easy":false},"scripted":{"plan":one("test -s report.md"),"audit_missing":1},"budgets":{"max_audit_rounds":1}}),
    )?;
    assert_eq!(finish(&p)?, "needs_review");
    assert_eq!(p.board.work(&["todo"])?.len(), 1);
    assert_eq!(p.meta()?["audit_rounds"], 1);
    p.config = p
        .config
        .override_with(json!({"scripted":{"audit_missing":0}}));
    assert_eq!(finish(&p)?, "done");
    assert_eq!(p.meta()?["audit_rounds"], 2);
    assert!(p.shared.join("CHANGELOG.md").is_file());
    Ok(())
}
#[test]
fn repeated_actions_stop_and_escalate() -> Result<()> {
    let (_tmp, p) = setup(
        "Stuck",
        json!({"scripted":{"plan":one("test -s report.md"),"repeat_task":"Write the report"},"budgets":{"max_attempts":2,"max_replans":0}}),
    )?;
    assert_eq!(finish(&p)?, "waiting_human");
    let attempts = p.board.runs()?;
    assert_eq!(attempts.len(), 2);
    assert!(
        attempts
            .iter()
            .all(|r| r["status"] == "stalled" && number(&r["turns"]) < 15)
    );
    Ok(())
}
#[test]
fn workers_overlap_but_assignee_never_runs_twice() -> Result<()> {
    let mut plan = one("test -s a.md");
    plan["workers"]
        .as_array_mut()
        .unwrap()
        .push(json!({"name":"Ada","role":"writer","soul":"Write"}));
    for (key, assignee) in [("b", "Linus"), ("c", "Ada")] {
        let mut t = plan["tasks"][0].clone();
        t["key"] = json!(key);
        t["assignee"] = json!(assignee);
        t["checks"] = json!([format!("test -s {key}.md")]);
        plan["tasks"].as_array_mut().unwrap().push(t);
    }
    let (_tmp, p) = setup(
        "Parallel",
        json!({"scripted":{"delay_s":0.025,"plan":plan}}),
    )?;
    assert_eq!(finish(&p)?, "done");
    let runs = p.board.runs()?;
    assert_eq!(runs.len(), 3);
    let mut overlap = false;
    for (i, a) in runs.iter().enumerate() {
        for b in &runs[(i + 1)..] {
            if b["started_at"].as_f64() < a["ended_at"].as_f64() {
                assert_ne!(a["worker"], b["worker"]);
                overlap = true;
            }
        }
    }
    assert!(overlap);
    Ok(())
}
#[test]
fn split_redirects_dependencies_or_leaves_no_trace() -> Result<()> {
    let (_tmp, p) = setup("Redirect", json!({}))?;
    let b = &p.board;
    let prev = b.add(NewTask::work("previous"))?;
    let old = b.add(NewTask::work("old"))?;
    let next = b.add(NewTask::work("next"))?;
    b.add_dep(&old, &prev)?;
    b.add_dep(&next, &old)?;
    b.update(&old, json!({"status":"blocked"}))?;
    let bad = NewTask {
        depends_on: vec![next.clone()],
        ..NewTask::work("bad")
    };
    assert!(b.split(&old, vec![bad]).is_err());
    assert_eq!(b.list()?.len(), 3);
    assert_eq!(b.get(&old)?["status"], "blocked");
    assert_eq!(b.deps(&next)?, std::slice::from_ref(&old));
    let mut ids = b.split(&old, vec![NewTask::work("a"), NewTask::work("b")])?;
    ids.sort();
    assert_eq!(b.deps(&next)?, ids);
    for id in ids {
        assert_eq!(b.deps(&id)?, std::slice::from_ref(&prev));
    }
    assert_eq!(b.get(&old)?["status"], "cancelled");
    Ok(())
}

#[test]
fn real_missing_check_is_repaired_without_rerunning_worker() -> Result<()> {
    let (_tmp, p) = setup(
        "Environment",
        json!({"scripted":{"bad_check_tool":"arteliq-nonexistent-command","bad_check_persists":true}}),
    )?;
    let mut status = finish(&p)?;
    assert_eq!(count(&p, "manager/environment_failure"), 1);
    if status == "waiting_human" {
        let t = &p.board.work(&["blocked"])?[0];
        assert_eq!(
            t["checks_pending"][0],
            "test -s deliverable.md",
            "{:?}",
            events(&p, "check/rejected")
        );
        human_comment(&p, tid(t), "подтверждаю")?;
        status = finish(&p)?;
    }
    assert_eq!(status, "done");
    assert_eq!(roles(&p, "worker"), 3);
    assert_eq!(count(&p, "check/rewritten"), 1);
    assert!(p.board.work(&[])?.iter().all(|t| t["attempts"] == 0));
    Ok(())
}
#[test]
fn lost_audit_never_marks_the_goal_done() -> Result<()> {
    let (_tmp, p) = setup(
        "Audit",
        json!({"roles":{"skip_on_easy":false},"scripted":{"plan":one("test -s report.md"),"error":{"audit":"invalid response"}}}),
    )?;
    assert_eq!(finish(&p)?, "waiting_human");
    assert_eq!(roles(&p, "auditor"), 5);
    assert_eq!(p.board.work(&["done"])?.len(), 1);
    assert_ne!(
        p.board.get(string(&p.meta()?["root_task"]))?["status"],
        "done"
    );
    Ok(())
}
#[test]
fn cancellation_stops_active_worker_and_is_resumable() -> Result<()> {
    let (_tmp, mut p) = setup(
        "Stop",
        json!({"scripted":{"delay_s":0.15,"plan":one("test -s report.md")}}),
    )?;
    let stop = Stop::default();
    let res = std::thread::scope(|s| -> Result<String> {
        let runner = s.spawn(|| run(&p, &stop));
        let when = Instant::now();
        while when.elapsed() < Duration::from_secs(5) && roles(&p, "worker") == 0 {
            std::thread::sleep(Duration::from_millis(10));
        }
        let exclusive = p.claim("race").is_err();
        stop.cancel();
        let status = runner.join().unwrap()?;
        assert!(exclusive);
        Ok(status)
    })?;
    assert_eq!(res, "stopped");
    assert_eq!(p.board.work(&["ready"])?.len(), 1);
    p.config = p.config.override_with(json!({"scripted":{"delay_s":0}}));
    assert_eq!(finish(&p)?, "done");
    Ok(())
}

#[test]
fn idle_first_attempt_recovers_once() -> Result<()> {
    let (_tmp, p) = setup(
        "Idle",
        json!({"scripted":{"plan":one("test -s report.md"),"idle_task":"Write the report"}}),
    )?;
    assert_eq!(finish(&p)?, "done");
    let runs = p.board.runs()?;
    assert_eq!(runs.len(), 2);
    assert_eq!(runs[0]["status"], "stalled");
    assert_eq!(runs[1]["status"], "submitted");
    assert_eq!(p.board.work(&["done"])?[0]["attempts"], 1);
    Ok(())
}

#[test]
fn worker_network_probe_uses_the_configured_loopback_endpoint_and_preserves_work() -> Result<()> {
    let listener = std::net::TcpListener::bind("127.0.0.1:0")?;
    let addr = listener.local_addr()?;
    let (_t, p) = setup(
        "Network",
        json!({"providers":{"scripted":{"base_url":format!("http://{addr}/v1")}},"network_probe_s":0.02}),
    )?;
    let id = p.board.add(NewTask::work("Work"))?;
    p.board.refresh()?;
    assert!(p.board.claim(&id, "alice")?);
    fs::write(p.shared.join("work.txt"), "unfinished")?;
    let stop = Stop::default();
    let mut manager = Manager::new(&p, &stop);
    let mut failure = Outcome {
        status: "error".into(),
        runtime: "native".into(),
        error: "failed assertion".into(),
        ..Default::default()
    };
    assert!(!manager.outage(&failure, "worker", Some(&id))?);
    assert_eq!(p.board.get(&id)?["status"], "running");
    failure.error = "connection refused".into();
    assert!(manager.outage(&failure, "worker", Some(&id))?);
    assert_eq!(p.board.get(&id)?["status"], "ready");
    assert!(p.meta()?["network_wait"].is_null());
    assert_eq!(count(&p, "manager/network_wait"), 1);
    assert_eq!(
        events(&p, "manager/network_back")[0]["probe"],
        addr.to_string()
    );
    assert_eq!(fs::read_to_string(p.shared.join("work.txt"))?, "unfinished");
    Ok(())
}
#[test]
fn quota_fallback_and_backoff_do_not_cost_an_extra_attempt() -> Result<()> {
    let (_t, p) = setup("Limits", json!({}))?;
    let id = p.board.add(NewTask::work("Waiting worker"))?;
    let stop = Stop::default();
    let mut manager = Manager::new(&p, &stop);
    let mut limited = Outcome {
        status: "limited".into(),
        runtime: "codex".into(),
        error: "429".into(),
        ..Default::default()
    };
    assert!(manager.outage(&limited, "worker", Some(&id))?);
    assert_eq!(count(&p, "manager/provider_switch"), 1);
    let deadline = now() + 60.;
    routing::mark(&p.config, "native", deadline)?;
    limited.runtime = "native".into();
    assert!(manager.outage(&limited, "worker", Some(&id))?);
    let t = p.board.get(&id)?;
    assert_eq!(t["status"], "ready");
    assert!(t["backoff_until"].as_f64().unwrap() >= deadline);
    assert!(!p.board.claim(&id, "bob")?);
    assert_eq!(count(&p, "manager/provider_limit"), 1);
    assert!(p.board.runs()?.is_empty());
    stop.cancel();
    assert!(manager.outage(&limited, "manager", None)?);
    assert_eq!(count(&p, "manager/provider_limit"), 1);
    Ok(())
}
#[test]
fn retrying_a_review_obeys_the_remaining_time_budget() -> Result<()> {
    let (_t, p) = setup("Limits", json!({"budgets":{"max_hours":0.001}}))?;
    let stop = Stop::default();
    let mut manager = Manager::new(&p, &stop);
    manager.start = Instant::now() - Duration::from_secs(20);
    let limited = Outcome {
        status: "limited".into(),
        runtime: "native".into(),
        error: "429".into(),
        ..Default::default()
    };
    assert!(manager.outage(&limited, "reviewer", None)?);
    assert_eq!(manager.pause.unwrap().0, "paused_budget");
    assert_eq!(count(&p, "manager/budget_exhausted"), 1);
    Ok(())
}
