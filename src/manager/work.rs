use super::*;
use std::thread;
impl Manager<'_> {
    pub(super) fn objects(&self) -> PathBuf {
        self.p.root.join("harness/objects")
    }
    pub(super) fn batch(&mut self, ready: &[Json]) -> Result<bool> {
        let p = self.p;
        let max = p.config.budget("max_parallel").clamp(1, 128) as usize;
        let mut assigned = HashSet::new();
        let mut todo = vec![];
        for task in ready {
            let name = string(&task["assignee"]);
            let id = tid(task);
            if assigned.contains(name) || task["backoff_until"].as_f64().unwrap_or_default() > now()
            {
                continue;
            }
            if p.board.claim(id, name)? {
                assigned.insert(name);
                todo.push(p.board.get(id)?);
                if todo.len() >= max {
                    break;
                }
            }
        }
        if todo.is_empty() {
            return Ok(false);
        }
        let parallel = todo.len() > 1;
        let before = if self.isolation.is_none() {
            Some(Snapshot::take(&p.shared, &self.objects())?.save()?)
        } else {
            None
        };
        for t in &todo {
            let id = tid(t);
            if let Some(key) = &before {
                self.note(
                    "snapshot",
                    json!({"task_id":id,"tree":key,"parallel":parallel}),
                )?;
            }
            self.note("job_started", json!({"job":format!("work:{id}")}))?;
        }
        let mgr = &*self;
        let outcomes = thread::scope(|s| {
            let jobs = todo
                .iter()
                .map(|task| s.spawn(move || mgr.work(task)))
                .collect::<Vec<_>>();
            jobs.into_iter()
                .map(|job| {
                    job.join()
                        .map_err(|_| anyhow::anyhow!("Worker thread panicked"))?
                })
                .collect::<Vec<Result<(Outcome, Json)>>>()
        });
        if !parallel && before.is_some() {
            let current = Snapshot::take(&p.shared, &self.objects())?.save()?;
            self.note(
                "submission",
                json!({"task_id":tid(&todo[0]),"tree":current}),
            )?;
        }
        // Commit the entire batch before waiting on a provider. Never lose a
        // sibling's submission to a rate limit, budget pause or cancellation.
        let mut failures = vec![];
        for (task, res) in todo.iter().zip(outcomes) {
            let id = tid(task);
            self.note("job_finished", json!({"job":format!("work:{id}")}))?;
            match res {
                Ok((o, risk)) => {
                    if risk["risk"] == "high" {
                        self.risk.insert(id.into());
                        self.troubled = true;
                    } else {
                        self.risk.remove(id);
                    }
                    self.calls = self.calls.saturating_add(o.tool_calls);
                    self.troubled |= o.digest.iter().any(|s| s.contains(" -> ERROR "));
                    if self.submission(task, &o)? {
                        if o.name() == "task_submit" {
                            self.outcomes.insert(id.to_owned(), o);
                        }
                    } else {
                        failures.push((task, o));
                    }
                }
                Err(e) => {
                    self.note(
                        "job_crashed",
                        json!({"job":format!("work:{id}"),"error":e.to_string()}),
                    )?;
                    let mut out = Outcome::default();
                    out.failure("error", e.to_string());
                    failures.push((task, out));
                }
            }
        }
        for (t, o) in failures {
            let id = tid(t);
            self.troubled = true;
            self.escalate_direct("worker did not submit")?;
            let why = reason(&o);
            if self.interrupted(&o) {
                p.board.update(id, json!({"status":"ready"}))?;
            } else if routing::classify(&why) == "setup" {
                self.escalate(id, &format!("Требуется настройка. {why}"))?;
            } else if !self.outage(&o, "worker", Some(id))? {
                self.retry(t, &why, true)?;
            }
        }
        Ok(true)
    }
    fn work(&self, t: &Json) -> Result<(Outcome, Json)> {
        let p = self.p;
        let id = tid(t);
        let name = string(&t["assignee"]);
        let persona = p.persona(name)?.context("Unknown worker")?;
        let seq = p.log.seq()?;
        let run_id = p.board.start_run(id, name)?;
        let cwd = p.worker(name).join("workspace");
        let exec = || -> Result<Outcome> {
            let dir = if let Some(iso) = &self.isolation {
                let (dir, base) = iso.ensure(id)?;
                if self.previous(id, "manager/task_base")?.is_none() {
                    self.note("task_base", json!({"task_id":id,"sha":base}))?;
                }
                self.note("worktree", json!({"task_id":id,"path":dir}))?;
                dir
            } else {
                p.shared.clone()
            };
            let mut ctx = Context::new(p, "worker", &cwd, &dir, self.stop)?;
            ctx.persona = Some(persona.clone());
            ctx.task = t.clone();
            ctx.run_id = Some(run_id);
            ctx.blocking = self.risk.contains(id);
            self.engine.run(Invocation::new(
                ctx,
                "work",
                prompts::worker(p, &persona, t, &dir)?,
                prompts::card(p, t, true)?,
            ))
        };
        let out = exec().unwrap_or_else(|e| {
            let mut o = Outcome::default();
            o.failure(
                if self.stop.cancelled() {
                    "stopped"
                } else {
                    "error"
                },
                format!("{e:#}"),
            );
            o
        });
        let (status, summary) = match out.name() {
            "task_submit" => ("submitted", string(&out.payload()["summary"])),
            "task_block" => ("blocked", string(&out.payload()["reason"])),
            _ => (out.status.as_str(), out.error.as_str()),
        };
        p.board
            .finish_run(run_id, status, summary, &out.counters())?;
        let events = p
            .log
            .read(seq, usize::MAX, &["tool/call", "tool/result"])?
            .into_iter()
            .filter(|e| e["invocation_id"] == out.invocation_id)
            .collect::<Vec<_>>();
        let mut risk = guardian::assess(&events, Some(&cwd));
        merge(
            &mut risk,
            json!({"task_id":id,"worker":name,"run_id":run_id,"invocation_id":out.invocation_id}),
        );
        p.log.emit("guardian/assessed", risk.clone())?;
        Ok((out, risk))
    }
    fn submission(&mut self, t: &Json, out: &Outcome) -> Result<bool> {
        let a = out.payload();
        let b = &self.p.board;
        let id = tid(t);
        let worker = string(&t["assignee"]);
        match out.name() {
            "task_submit" => {
                let mut summary = string(&a["summary"]).to_owned();
                let files = strings(&a["artifacts"]);
                if !files.is_empty() {
                    summary.push_str(&format!("\nArtifacts:\n{}", files.join("\n")))
                }
                b.change(
                    id,
                    None,
                    worker,
                    json!({"status":"review","result":summary,"evidence":a["evidence"]}),
                )?;
            }
            "task_block" => {
                b.comment(
                    id,
                    worker,
                    &format!(
                        "BLOCKED: {}\nEvidence:\n{}",
                        string(&a["reason"]),
                        string(&a["evidence"])
                    ),
                )?;
                b.change(
                    id,
                    None,
                    worker,
                    json!({"status":"blocked","needs_human":flag(&a["needs_human"])}),
                )?;
                self.troubled = true;
            }
            _ => return Ok(false),
        }
        Ok(true)
    }
    pub(super) fn retry(&mut self, t: &Json, why: &str, backoff: bool) -> Result<()> {
        self.troubled = true;
        let id = tid(t);
        let n = number(&t["attempts"]) + 1;
        let blocked = n >= self.p.config.budget("max_attempts").max(1);
        let missed = if backoff {
            number(&t["no_progress"]) + 1
        } else {
            0
        };
        let delay = if blocked || !backoff {
            0.
        } else {
            self.delay(missed)
        };
        self.p.board.update(
            id,
            json!({"status":if blocked{"blocked"}else{"ready"},"attempts":n,"no_progress":missed,
            "backoff_until":if delay>0.{now()+delay}else{0.},"needs_human":0}),
        )?;
        if blocked || backoff {
            let next = if blocked {
                format!("Replanning after {n} attempts.")
            } else {
                format!("Work is preserved. Continue after {delay}s.")
            };
            self.p
                .board
                .comment(id, "manager", &format!("{why}\n{next}"))?;
        }
        Ok(())
    }
    pub(super) fn escalate(&self, id: &str, why: &str) -> Result<()> {
        self.p.board.comment(id, "manager", why)?;
        self.p
            .board
            .update(id, json!({"status":"blocked","needs_human":1}))?;
        self.note("escalated", json!({"task_id":id,"rationale":why}))
    }
}
