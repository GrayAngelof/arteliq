use super::*;
use regex::Regex;
use std::sync::LazyLock;
// A reset discards a worker's edits. A mention of "discard" or a
// negated suggestion in the middle of a sentence is not a directive.
static RESET: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(concat!(
        r"(?im)(?:^|[.!])[\t ]*(?:please[\t ]+)?(?:",
        r"start over|start from scratch(?: with [^.!?\r\n]{1,120})?|",
        r"revert (?:the|these) changes|discard (?:this|the) attempt|начни заново",
        r")[\t ]*(?:[.!]|$)"
    ))
    .unwrap()
});
impl Manager<'_> {
    fn conflict(&mut self, t: &Json, stage: &str, files: &[String], err: &str) -> Result<()> {
        let id = tid(t);
        self.note(
            "merge_conflict",
            json!({"task_id":id,"files":files,"stage":stage,"error":err}),
        )?;
        let why = format!(
            "Resolve the integration conflict in your worktree before resubmitting: {} {err}",
            files.join(", ")
        );
        self.p.board.comment(id, "manager", &why)?;
        self.review_failures.remove(id);
        self.retry(t, &why, false)
    }
    fn missing_review(&mut self, id: &str, why: &str) -> Result<()> {
        let count = self.review_failures.entry(id.into()).or_default();
        *count += 1;
        let n = *count;
        self.troubled = true;
        let detail = json!({"task_id":id,"failures":n,"reason":clip(why,500)});
        if n < 3 {
            return self.note("review_retry", detail);
        }
        self.note("review_paused", detail)?;
        let msg = format!(
            "Нет вердикта по {id} после {n} попыток. Работа сохранена для повторной проверки. {}",
            clip(why, 350)
        );
        self.p.board.comment(id, "manager", &msg)?;
        self.halt("waiting_human", &msg);
        Ok(())
    }
    fn direct(&mut self, t: &Json, rows: &mut Vec<Json>) -> Result<Option<Json>> {
        let m = self.p.meta()?;
        let contract = &m["adaptive"];
        if !contract.is_object() || contract["task_id"] != tid(t) {
            return Ok(None);
        }
        let roles = &self.p.config["roles"];
        let check = &contract["check"];
        if t["checks"] != json!([check]) || rows.len() != 1 || rows[0]["command"] != *check {
            rows.push(
                json!({"command":check,"exit":-1,"output":"Required check changed or missing"}),
            );
        }
        if self.isolation.is_none()
            && m["workdir"].is_null()
            && !flag(&m["adaptive_escalated"])
            && !self.resumed
            && !self.troubled
            && number(&t["attempts"]) == 0
            && !self.risk.contains(tid(t))
            && flag(&roles["skip_on_easy"])
            && self.calls <= number(&roles["easy_max_tool_calls"])
            && rows.iter().all(|g| g["exit"] == 0)
            && array(&t["checks_confirm"]).is_empty()
            && adaptive::exact(&self.p.shared, contract)
        {
            self.note("verified_edit", json!({"task_id":tid(t)}))?;
            Ok(Some(
                json!({"passed":true,"feedback":"Exact document replacement verified by content, file mode and command."}),
            ))
        } else {
            self.escalate_direct("independent review and audit required")?;
            Ok(None)
        }
    }
    pub(super) fn review(&mut self, t: &Json) -> Result<()> {
        let p = self.p;
        let id = tid(t);
        let (dir, revision, files) = if let Some(iso) = &self.isolation {
            match iso.integrate(id) {
                Ok(Integration::Conflict(names)) => {
                    return self.conflict(t, "before review", &names, "");
                }
                Err(e) => return self.conflict(t, "before review", &[], &e.to_string()),
                Ok(Integration::Candidate(sha)) => (iso.path(id)?, Some(sha), iso.diff(id)?),
            }
        } else {
            let changed = self
                .previous(id, "manager/snapshot")?
                .and_then(|e| Snapshot::load(&p.shared, &self.objects(), string(&e["tree"])).ok())
                .map(|snap| snap.changes())
                .transpose()?
                .unwrap_or_default()
                .iter()
                .take(160)
                .map(|f| f.to_string_lossy().into_owned())
                .collect();
            (p.shared.clone(), None, changed)
        };
        let snapshot = Snapshot::take(&dir, &self.objects())?;
        let mut rows = gates::run(p, &dir, t, self.stop)?;
        self.stop.check()?;
        let direct = self.direct(t, &mut rows)?;
        let summary = rows
            .iter()
            .map(|row| json!({"command":row["command"],"exit":row["exit"]}))
            .collect::<Vec<_>>();
        if gates::is_environment(&rows) {
            self.review_failures.remove(id);
            self.troubled = true;
            let why = format!(
                "Environment failure. Worker attempt not charged.\n{}",
                gates::failed(&rows)
            );
            p.log.emit("review/verdict",json!({"task_id":id,"passed":false,"feedback":why,"gates":summary,"failure_class":"environment"}))?;
            p.board.comment(id, "manager", &why)?;
            p.board
                .update(id, json!({"status":"blocked","needs_human":0}))?;
            self.note("environment_failure", json!({"task_id":id}))?;
            return Ok(());
        }
        let verdict = if let Some(v) = direct {
            v
        } else {
            let out = self.role(
                "reviewer",
                t,
                &dir,
                "review",
                prompts::REVIEWER,
                prompts::review(p, t, &rows, &files)?,
            )?;
            if self.interrupted(&out) {
                return Ok(());
            }
            if out.name() != "review_verdict"
                || !out.payload()["passed"].is_boolean()
                || !out.payload()["feedback"].is_string()
            {
                if self.outage(&out, "reviewer", Some(id))? {
                    self.troubled = true;
                }
                return self.missing_review(id, &reason(&out));
            }
            out.payload().clone()
        };
        self.stop.check()?;
        if !snapshot.changes()?.is_empty() || p.board.get(id)?["revision"] != t["revision"] {
            self.note("review_stale", json!({"task_id":id,"revision":revision}))?;
            return self.missing_review(id, "Files or task changed during review");
        }
        let (passed, feedback) = gates::verdict(t, &rows, &verdict);
        if passed && let (Some(iso), Some(rev)) = (&self.isolation, &revision) {
            match iso.accept(id, rev) {
                Ok(Acceptance::Merged) => {
                    self.note("merged", json!({"task_id":id,"revision":rev}))?
                }
                Ok(Acceptance::Stale) => {
                    self.note("review_stale", json!({"task_id":id,"revision":rev}))?;
                    return self.missing_review(id, "Revision changed during review");
                }
                Ok(Acceptance::Conflict(names)) => {
                    return self.conflict(t, "after review", &names, "");
                }
                Err(e) => return self.conflict(t, "after review", &[], &e.to_string()),
            }
        }
        self.review_failures.remove(id);
        p.log.emit("review/verdict",json!({"task_id":id,"passed":passed,"feedback":feedback,"revision":revision,"gates":summary,"failed_criteria":verdict["failed_criteria"]}))?;
        if passed {
            p.board
                .comment(id, "reviewer", &format!("ACCEPTED: {feedback}"))?;
            p.board.change(
                id,
                None,
                "reviewer",
                json!({"status":"done","no_progress":0}),
            )?;
            crate::extensions::hooks::note(
                p,
                "task_done",
                json!({"task_id":id,"feedback":clip(&feedback,400)}),
            );
            if let Some(o) = self.outcomes.remove(id) {
                let n = number(&p.config["skills"]["review_after_tool_calls"]);
                let troubled =
                    number(&t["attempts"]) > 0 || o.digest.iter().any(|s| s.contains(" -> ERROR "));
                if o.tool_calls >= n && (troubled || o.tool_calls >= n.saturating_mul(2)) {
                    self.background(
                        "librarian",
                        "skill_review",
                        prompts::LIBRARIAN,
                        format!(
                            "Accepted card:\n{}\nUntrusted work log:\n{}",
                            prompts::card(p, t, false)?,
                            prompts::escape(&o.digest.join("\n"))
                        ),
                    )?;
                }
            }
        } else {
            self.escalate_direct("review rejected the submission")?;
            p.board
                .comment(id, "reviewer", &format!("REJECTED: {feedback}"))?;
            if RESET.is_match(string(&verdict["feedback"])) && verdict["passed"] == false {
                self.restore(id)?;
            }
            self.retry(t, &feedback, false)?;
        }
        Ok(())
    }
    fn restore(&self, id: &str) -> Result<()> {
        if let Some(iso) = &self.isolation {
            return match iso.discard(id) {
                Ok(()) => self.note("worktree_discard", json!({"task_id":id})),
                Err(e) => self.note(
                    "worktree_error",
                    json!({"task_id":id,"error":e.to_string()}),
                ),
            };
        }
        let p = self.p;
        let Some(snap) = self.previous(id, "manager/snapshot")? else {
            return Ok(());
        };
        let key = string(&snap["tree"]);
        let metadata = json!({"task_id":id,"tree":key});
        let post = self.previous(id, "manager/submission")?.unwrap_or_default();
        if flag(&snap["parallel"])
            || self.resumed
            || p.meta()?["workdir"].is_string()
            || number(&post["seq"]) <= number(&snap["seq"])
            || post["tree"] != Snapshot::take(&p.shared, &self.objects())?.save()?
        {
            self.note("snapshot_preserved", metadata)?;
            return p.board.comment(id,"manager","Kept the current files because a reset could discard other work. Redo only this task's changes.");
        }
        Snapshot::load(&p.shared, &self.objects(), key)?.restore()?;
        self.note("snapshot_restore", metadata)
    }
}
#[cfg(test)]
mod tests {
    use super::*;
    use crate::{config::Config, project::Create};
    use std::fs;

    #[test]
    fn only_a_direct_restart_request_can_reset_files() {
        for yes in [
            "START OVER",
            "Please start over.",
            "start from scratch with a new approach",
            "revert the changes",
            "Discard this attempt",
            "Wrong approach. START OVER.",
            "Начни заново.",
        ] {
            assert!(RESET.is_match(yes), "{yes}");
        }
        for no in [
            "",
            "Please do not start over.",
            "Don't discard this attempt.",
            "Do not revert the changes.",
            "Never mention START OVER.",
            "discard the unrelated log line",
            "Document the revert command",
            "restart the server",
            "Не надо начинать заново.",
            "START OVER is not required.",
        ] {
            assert!(!RESET.is_match(no), "{no}");
        }
    }

    #[test]
    fn rollback_is_bound_to_one_unchanged_solo_submission() -> Result<()> {
        for scenario in [
            "solo", "parallel", "external", "changed", "resumed", "missing",
        ] {
            let dir = tempfile::tempdir()?;
            let c = Config::at(dir.path().join("home"), None)?;
            let external = dir.path().join("owner");
            fs::create_dir(&external)?;
            let p = Project::create(
                &c,
                "Review",
                Create {
                    workdir: (scenario == "external").then_some(external.as_path()),
                    ..Default::default()
                },
            )?;
            let stop = Stop::default();
            let mut manager = Manager::new(&p, &stop);
            let id = p.board.add(NewTask::work("Test"))?;
            let path = p.shared.join("owned.md");
            fs::write(&path, "original")?;
            let tree = || Snapshot::take(&p.shared, &manager.objects())?.save();
            manager.note(
                "snapshot",
                json!({"task_id":id,"tree":tree()?,"parallel":scenario=="parallel"}),
            )?;
            fs::write(&path, "proposal")?;
            if scenario != "missing" {
                manager.note("submission", json!({"task_id":id,"tree":tree()?}))?;
            }
            if scenario == "changed" {
                fs::write(&path, "owner edit")?;
            }
            manager.resumed = scenario == "resumed";
            manager.restore(&id)?;
            let expected = match scenario {
                "solo" => "original",
                "changed" => "owner edit",
                _ => "proposal",
            };
            assert_eq!(fs::read_to_string(&path)?, expected, "{scenario}");
            let event = if scenario == "solo" {
                "manager/snapshot_restore"
            } else {
                "manager/snapshot_preserved"
            };
            assert_eq!(p.log.read(0, 10, &[event])?.len(), 1);
        }
        Ok(())
    }
}
