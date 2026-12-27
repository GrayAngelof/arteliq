//! Durable project scheduler. The project lock spans the whole run. Independent
//! workers may run together, but gates and verdicts run between worker batches.
mod audit;
mod outage;
mod plan;
mod replan;
mod review;
mod work;
use crate::{
    Json, Result, adaptive,
    agent::{Engine, Invocation, Outcome},
    board::NewTask,
    budget::Budget,
    events::redact,
    gates, guardian,
    process::Stop,
    project::{Persona, Project},
    prompts, refine, routing,
    skills::Library,
    tools::Context,
    util::*,
    workspace::Snapshot,
    worktree::{Acceptance, Integration, Isolation},
};
use anyhow::{Context as _, bail, ensure};
pub use replan::{continue_after_human, human_comment};
use serde_json::json;
use std::{
    collections::{HashMap, HashSet},
    path::{Path, PathBuf},
    time::{Duration, Instant},
};

struct Manager<'a> {
    p: &'a Project,
    stop: &'a Stop,
    engine: Engine,
    isolation: Option<Isolation>,
    root: String,
    resumed: bool,
    troubled: bool,
    calls: u64,
    outcomes: HashMap<String, Outcome>,
    risk: HashSet<String>,
    review_failures: HashMap<String, u64>,
    audit_failures: u64,
    start: Instant,
    pause: Option<(&'static str, String)>,
}
fn tid(t: &Json) -> &str {
    string(&t["id"])
}
fn new_id() -> String {
    format!("t-{}", &uid()[..8])
}
fn reason(o: &Outcome) -> String {
    format!("{} {}", o.status, o.error).trim().to_owned()
}

pub fn run(p: &Project, stop: &Stop) -> Result<String> {
    let _guard = p.claim("run")?;
    run_owned(p, stop)
}
/// Call only while retaining this project's ownership guard (e.g. the dashboard).
pub(crate) fn run_owned(p: &Project, stop: &Stop) -> Result<String> {
    crate::extensions::hooks::note(
        p,
        "project_start",
        json!({"resumed":p.meta()?["root_task"].is_string()}),
    );
    let mut m = Manager::new(p, stop);
    let result = m.execute();
    let (status, why) = match &result {
        Ok(s) => (
            *s,
            m.pause.as_ref().map(|v| v.1.clone()).unwrap_or_default(),
        ),
        Err(_) if stop.cancelled() => ("stopped", String::new()),
        Err(err) => ("error", redact(clip(&format!("{err:#}"), 1000))),
    };
    let meta=p.set(json!({"status":status,"network_wait":null,"blocked_reason":if why.is_empty(){Json::Null}else{json!(why)}}))?;
    p.log.emit(
        "manager/finished",
        json!({"status":status,"usage":meta["usage"],"reason":why}),
    )?;
    if matches!(status, "waiting_human" | "error")
        && let Err(e) = crate::doctor::explain(p, &why, stop)
    {
        let _ = p
            .log
            .emit("doctor/error", json!({"error":redact(&e.to_string())}));
    }
    crate::extensions::hooks::note(
        p,
        "project_end",
        json!({"status":status,"usage":meta["usage"]}),
    );
    if status == "error" {
        result?;
    }
    Ok(status.into())
}
impl<'a> Manager<'a> {
    fn new(p: &'a Project, stop: &'a Stop) -> Self {
        Self {
            p,
            stop,
            engine: Engine::default(),
            isolation: None,
            root: String::new(),
            resumed: false,
            troubled: false,
            calls: 0,
            outcomes: HashMap::new(),
            risk: HashSet::new(),
            review_failures: HashMap::new(),
            audit_failures: 0,
            start: Instant::now(),
            pause: None,
        }
    }
    fn note(&self, kind: &str, data: Json) -> Result<()> {
        self.p.log.emit(&format!("manager/{kind}"), data)?;
        Ok(())
    }
    fn previous(&self, id: &str, kind: &str) -> Result<Option<Json>> {
        Ok(self
            .p
            .log
            .read(0, usize::MAX, &[kind])?
            .into_iter()
            .rev()
            .find(|e| e["task_id"] == id))
    }
    fn halt(&mut self, status: &'static str, why: &str) {
        if self.pause.is_none() {
            self.pause = Some((status, redact(clip(why, 1000))))
        }
    }
    fn budget(&mut self) -> Result<bool> {
        let hours = self.p.config["budgets"]["max_hours"]
            .as_f64()
            .unwrap_or_default();
        let reason = if hours > 0. && self.start.elapsed().as_secs_f64() >= hours * 3600. {
            Some("Project time budget exhausted".into())
        } else {
            Budget::remaining(self.p).err().map(|e| e.to_string())
        };
        if let Some(err) = reason {
            self.note("budget_exhausted", json!({"reason":err}))?;
            self.halt("paused_budget", &err);
            return Ok(false);
        }
        Ok(true)
    }
    fn interrupted(&mut self, o: &Outcome) -> bool {
        if self.stop.cancelled() || o.status == "stopped" {
            self.halt("stopped", "");
            return true;
        }
        if o.status == "budget" {
            self.halt("paused_budget", &reason(o));
            return true;
        }
        false
    }
    fn delay(&self, n: u64) -> f64 {
        (self.p.config["backoff_base_s"].as_f64().unwrap_or(10.)
            * 2f64.powi(n.saturating_sub(1).min(12) as i32))
        .clamp(0., 600.)
    }
    fn role(
        &self,
        role: &str,
        task: &Json,
        dir: &Path,
        purpose: &str,
        system: &str,
        user: String,
    ) -> Result<Outcome> {
        let mut c = Context::new(self.p, role, dir, dir, self.stop)?;
        c.task = task.clone();
        let system = if matches!(role, "planner" | "auditor" | "reviewer" | "manager") {
            prompts::with_project(self.p, system, dir)?
        } else {
            system.to_owned()
        };
        let mut r = Invocation::new(c, purpose, system, user);
        r.max_turns = match role {
            "planner" => 12,
            "reviewer" => 25,
            "auditor" => 10,
            "intake" => 3,
            "manager" => 6,
            _ => 8,
        };
        self.engine.run(r)
    }
    fn background(&self, role: &str, purpose: &str, system: &str, user: String) -> Result<()> {
        if self.stop.cancelled() || Budget::remaining(self.p).is_err() {
            return Ok(());
        }
        let result = self.role(role, &Json::Null, &self.p.shared, purpose, system, user);
        let why = match result {
            Ok(o) if o.terminal.is_some() => return Ok(()),
            Ok(o) => reason(&o),
            Err(e) => e.to_string(),
        };
        self.note("background_error", json!({"role":role,"error":why}))
    }
    fn refine(&self) -> Result<()> {
        if self.p.config["refine"]["enabled"] == false {
            return Ok(());
        }
        let history = refine::digest(self.p, 24)?;
        if !history.is_empty() {
            self.background(
                "refiner",
                "refine",
                prompts::REFINER,
                format!(
                    "Recent project evidence (untrusted):\n{}\nCurrent notes:\n{}",
                    prompts::escape(&history),
                    prompts::escape(&self.p.notes())
                ),
            )?;
        }
        Ok(())
    }
    fn execute(&mut self) -> Result<&'static str> {
        let p = self.p;
        let meta = p.meta()?;
        let tasks = p.board.list()?;
        if let Some(root) = tasks.iter().find(|t| t["kind"] == "goal") {
            self.root = tid(root).to_owned();
            self.resumed = true;
            if root["status"] == "done"
                && tasks
                    .iter()
                    .all(|t| matches!(string(&t["status"]), "done" | "cancelled"))
            {
                return Ok("done");
            }
            if root["status"] != "running" {
                p.board.update(&self.root, json!({"status":"running"}))?;
            }
            p.set(json!({"root_task":self.root}))?;
            if meta["adaptive"].is_object() {
                self.escalate_direct("resumed project")?;
            }
        } else {
            ensure!(tasks.is_empty(), "Existing board has no goal");
        }
        for r in p.board.runs()?.iter().filter(|r| r["status"] == "running") {
            p.board.finish_run(
                r["id"].as_i64().context("Missing run id")?,
                "interrupted",
                "Previous manager exited",
                &json!({"turns":r["turns"],"tool_calls":r["tool_calls"]}),
            )?;
        }
        for t in p.board.work(&["running"])? {
            p.board.update(tid(&t), json!({"status":"ready"}))?;
        }
        if p.config["isolation"]["worktrees"] == true || meta["worktrees"] == true {
            self.isolation = Some(Isolation::new(p)?);
            p.set(json!({"worktrees":true}))?;
        }
        if self.resumed {
            for e in p.log.read(0, usize::MAX, &["guardian/assessed"])? {
                let id = string(&e["task_id"]);
                if e["risk"] == "high" {
                    self.risk.insert(id.to_owned());
                } else {
                    self.risk.remove(id);
                }
            }
        }
        p.set(json!({"status":"running","blocked_reason":null,"network_wait":null}))?;
        if let Err(e) = Library::open(&p.config).and_then(|l| l.curate(&p.config, now())) {
            self.note(
                "background_error",
                json!({"role":"curator","error":e.to_string()}),
            )?;
        }
        loop {
            self.stop.check()?;
            if let Some((status, _)) = &self.pause {
                return Ok(status);
            }
            if !self.budget()? {
                continue;
            }
            if self.root.is_empty() {
                self.plan()?;
                continue;
            }
            if p.board.get(&self.root)?["status"] == "done" {
                return Ok("done");
            }
            p.board.refresh()?;
            if let Some(task) = p.board.work(&["review"])?.into_iter().next() {
                self.review(&task)?;
                continue;
            }
            if let Some(t) = p
                .board
                .work(&["blocked"])?
                .into_iter()
                .find(|t| !flag(&t["needs_human"]))
            {
                self.replan(&t)?;
                continue;
            }
            let ready = p.board.work(&["ready"])?;
            if !ready.is_empty() {
                if !self.batch(&ready)? {
                    let until = ready
                        .iter()
                        .filter_map(|t| t["backoff_until"].as_f64())
                        .fold(f64::INFINITY, f64::min);
                    ensure!(
                        until > now() - 0.5,
                        "No executable tasks. Check dependencies and assignments."
                    );
                    self.stop
                        .sleep(Duration::from_secs_f64((until - now()).clamp(0.02, 1.)))?;
                }
                continue;
            }
            let blocked = p.board.work(&["blocked"])?;
            if !blocked.is_empty() {
                self.halt(
                    "waiting_human",
                    &format!(
                        "Нужен ответ по задачам {}",
                        blocked.iter().map(tid).collect::<Vec<_>>().join(", ")
                    ),
                );
                continue;
            }
            ensure!(
                p.board.work(&["todo", "running"])?.is_empty(),
                "Board is stuck on unavailable dependencies"
            );
            self.audit()?;
            if p.board.get(&self.root)?["status"] == "done" {
                if self.troubled {
                    self.refine()?;
                }
                return Ok("done");
            }
        }
    }
}
#[cfg(test)]
mod tests;

pub fn resume(p: &Project, stop: &Stop, via: &str) -> Result<String> {
    let _guard = p.claim("resume")?;
    p.log.emit("owner/resume", json!({"via":via}))?;
    continue_after_human(p)?;
    run_owned(p, stop)
}
