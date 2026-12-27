use super::*;
use regex::Regex;
use std::sync::LazyLock;
static YES: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r"(?i)^\s*(да|ок|окей|подтвержда\w*|согласен|согласна|yes|y|ok|okay|confirm\w*)\b")
        .unwrap()
});
fn reopen(status: &str) -> Json {
    json!({"status":status,"attempts":0,"no_progress":0,"backoff_until":0,"needs_human":0,"checks_pending":[]})
}
pub fn human_comment(p: &Project, id: &str, body: &str) -> Result<Json> {
    ensure!(!body.trim().is_empty(), "Comment is empty");
    let task = p.board.get(id)?;
    p.board.comment(id, "human", body)?;
    if task["status"] != "blocked" || !flag(&task["needs_human"]) {
        return p.board.get(id);
    }
    let proposed = &task["checks_pending"];
    let has = !array(proposed).is_empty();
    let yes = has && YES.is_match(body);
    let mut patch = reopen(if yes { "review" } else { "ready" });
    if yes {
        patch["checks"] = proposed.clone();
        patch["checks_confirm"] = json!([]);
    }
    let t = p
        .board
        .change(id, task["revision"].as_u64(), "human", patch)?;
    if has {
        let info = json!({"task_id":id,"old":task["checks"],"new":proposed,"confirm":[],"evidence":[],"owner_confirmed":yes,
                    "reason":if yes{"owner confirmed"}else{"the owner did not confirm"}});
        p.log.emit(
            if yes {
                "check/rewritten"
            } else {
                "check/rejected"
            },
            info,
        )?;
    }
    Ok(t)
}
pub fn continue_after_human(p: &Project) -> Result<Vec<String>> {
    let mut ids = vec![];
    for t in p.board.work(&["blocked"])? {
        if flag(&t["needs_human"]) {
            human_comment(p, tid(&t), "Продолжено человеком.")?;
            ids.push(tid(&t).to_owned());
        }
    }
    p.set(json!({"blocked_reason":null}))?;
    Ok(ids)
}
impl Manager<'_> {
    fn baseline(&self, id: &str, dir: &Path) -> Result<()> {
        if let Some(iso) = &self.isolation {
            let base = self
                .previous(id, "manager/task_base")?
                .context("Missing base revision")?;
            iso.export_base(id, string(&base["sha"]), dir)
        } else {
            let before = self
                .p
                .log
                .read(0, usize::MAX, &["manager/snapshot"])?
                .into_iter()
                .find(|e| e["task_id"] == id)
                .context("Missing baseline")?;
            Snapshot::load(&self.p.shared, &self.objects(), string(&before["tree"]))?.export(dir)
        }
    }
    fn rewrite(&self, t: &Json, new: &[String]) -> Result<bool> {
        let id = tid(t);
        let p = self.p;
        let dir = if let Some(iso) = &self.isolation {
            iso.path(id)?
        } else {
            p.shared.clone()
        };
        let mut info = json!({"task_id":id,"old":t["checks"],"new":new});
        match gates::vet(p, t, &dir, new, self.stop, |dir| self.baseline(id, dir)) {
            Ok(v) => {
                merge(
                    &mut info,
                    json!({"confirm":v.confirm,"evidence":v.evidence}),
                );
                if v.owner {
                    p.board.update(
                        id,
                        json!({"checks_pending":new,"status":"blocked","needs_human":1}),
                    )?;
                    p.log.emit("check/pending", info)?;
                    p.board.comment(id,"manager",&format!("Подтвердите замену проверки ответом «да».\nБыло: {}\nПредлагается: {}\n{}",t["checks"],json!(new),v.confirm.join("\n")))?;
                    return Ok(true);
                }
                p.board.update(
                    id,
                    json!({"checks":new,"checks_confirm":v.confirm,"checks_pending":[]}),
                )?;
                p.log.emit("check/rewritten", info)?;
            }
            Err(e) => {
                self.stop.check()?;
                info["reason"] = json!(e.to_string());
                p.log.emit("check/rejected", info)?;
                p.board
                    .comment(id, "manager", &format!("Proposed check rejected: {e}"))?;
            }
        }
        Ok(false)
    }
    pub(super) fn replan(&mut self, t: &Json) -> Result<()> {
        self.troubled = true;
        self.escalate_direct("replanning")?;
        let p = self.p;
        let id = tid(t);
        let env = self
            .previous(id, "review/verdict")?
            .is_some_and(|e| e["failure_class"] == "environment");
        let limit = p.config["budgets"][if env {
            "max_env_replans"
        } else {
            "max_replans"
        }]
        .as_u64()
        .unwrap_or(3);
        let count = p
            .log
            .read(0, usize::MAX, &["manager/decision"])?
            .iter()
            .filter(|e| e["task_id"] == id && flag(&e["env"]) == env)
            .count() as u64;
        if count >= limit {
            return self.escalate(id,&format!("После {limit} перепланирований задача всё ещё заблокирована. Нужна помощь человека."));
        }
        let out = self.role(
            "manager",
            t,
            &p.shared,
            "replan",
            prompts::MANAGER,
            prompts::replan(p, t, env)?,
        )?;
        if self.interrupted(&out) {
            return Ok(());
        }
        let mut d = if out.name() == "replan_decision" {
            out.payload().clone()
        } else {
            if self.outage(&out, "manager", Some(id))? {
                return Ok(());
            }
            json!({"action":"retry","rationale":format!("No decision: {}",reason(&out))})
        };
        d["task_id"] = json!(id);
        d["env"] = json!(env);
        self.note("decision", d.clone())?;
        if let Some(s) = d["guidance"].as_str() {
            p.board.comment(id, "manager", &format!("Guidance: {s}"))?;
        }
        let new = strings(&d["checks"]);
        if !new.is_empty() {
            if env {
                if self.rewrite(t, &new)? {
                    return Ok(());
                }
            } else {
                p.log.emit("check/rejected",json!({"task_id":id,"old":t["checks"],"new":new,"reason":"not an environment failure"}))?;
                p.board.comment(
                    id,
                    "manager",
                    "Original checks kept. The failure was not caused by the environment.",
                )?;
            }
        }
        match string(&d["action"]) {
            "retry" => {
                p.board
                    .update(id, reopen(if env { "review" } else { "ready" }))?;
            }
            "reassign" => {
                let mut name = string(&d["assignee"]).to_string();
                if d["new_worker"].is_object() {
                    let person: Persona = serde_json::from_value(d["new_worker"].clone())?;
                    p.hire(&person)?;
                    name = person.name;
                }
                if p.persona(&name)?.is_none() {
                    return self.escalate(id, "Исполнитель не найден");
                }
                let mut update = reopen("ready");
                update["assignee"] = json!(name);
                p.board.update(id, update)?;
            }
            "split" => {
                let tasks = self.new_tasks(array(&d["subtasks"]), "manager")?;
                let ids = p.board.split(id, tasks)?;
                p.board
                    .comment(id, "manager", &format!("Split into {}", ids.join(", ")))?;
            }
            "cancel" => {
                p.board.update(id, json!({"status":"cancelled"}))?;
            }
            _ => self.escalate(id, string(&d["rationale"]))?,
        }
        Ok(())
    }
}
