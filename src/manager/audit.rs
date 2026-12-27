use super::*;
impl Manager<'_> {
    fn easy(&self, m: &Json) -> Result<bool> {
        let roles = &self.p.config["roles"];
        if self.resumed
            || self.troubled
            || flag(&m["adaptive_escalated"])
            || number(&m["audit_rounds"]) > 0
            || !flag(&roles["skip_on_easy"])
            || self.calls > number(&roles["easy_max_tool_calls"])
        {
            return Ok(false);
        }
        let tasks = self.p.board.work(&[])?;
        Ok(!tasks.is_empty()
            && tasks.len() as u64 <= number(&roles["easy_max_tasks"])
            && tasks.iter().all(|t| {
                t["status"] == "done" && number(&t["attempts"]) == 0 && !self.risk.contains(tid(t))
            }))
    }
    pub(super) fn audit(&mut self) -> Result<()> {
        let p = self.p;
        let m = p.meta()?;
        if self.easy(&m)? {
            p.log.emit(
                "audit/skipped",
                json!({"reason":"small clean board","tool_calls":self.calls}),
            )?;
            p.board.update(&self.root,json!({"status":"done","result":"All tasks reviewed. Separate audit skipped under roles.skip_on_easy."}))?;
            return Ok(());
        }
        let out = self.role(
            "auditor",
            &Json::Null,
            &p.shared,
            "audit",
            prompts::AUDITOR,
            prompts::audit(p)?,
        )?;
        if self.interrupted(&out) {
            return Ok(());
        }
        if out.name() != "audit_verdict" {
            self.audit_failures += 1;
            let why = reason(&out);
            let kind = routing::classify(&why);
            if kind == "setup" || self.audit_failures >= 5 {
                self.note("escalated", json!({"rationale":why,"job":"audit"}))?;
                self.halt(
                    "waiting_human",
                    &format!("Итоговый аудит не завершён. {why}"),
                );
            } else if !self.outage(&out, "auditor", None)? {
                let delay = self.delay(self.audit_failures);
                self.note(
                    "audit_retry",
                    json!({"failure":kind,"reason":why,"until":now()+delay}),
                )?;
                self.stop.sleep(Duration::from_secs_f64(delay))?;
            }
            return Ok(());
        }
        self.audit_failures = 0;
        let round = number(&m["audit_rounds"]) + 1;
        let mut v = out.payload().clone();
        v["round"] = json!(round);
        p.set(json!({"audit_rounds":round}))?;
        p.log.emit("audit/verdict", v.clone())?;
        let summary = string(&v["summary"]);
        if v["complete"] == true {
            p.set(json!({"run":v["run"]}))?;
            p.board.change(
                &self.root,
                None,
                "auditor",
                json!({"status":"done","result":summary}),
            )?;
            p.board
                .comment(&self.root, "auditor", &format!("GOAL MET: {summary}"))?;
        } else {
            let ids = p
                .board
                .plan(self.new_tasks(array(&v["missing"]), "auditor")?)?;
            p.board.comment(
                &self.root,
                "auditor",
                &format!("Round {round}: {summary}\nAdded tasks: {}", ids.join(", ")),
            )?;
            let limit = p.config.budget("max_audit_rounds");
            if limit != 0 && round >= limit {
                self.halt("needs_review", summary);
            }
        }
        Ok(())
    }
}
