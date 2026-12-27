use super::*;
impl Manager<'_> {
    pub(super) fn escalate_direct(&self, why: &str) -> Result<()> {
        let m = self.p.meta()?;
        if m["adaptive"].is_object() && !flag(&m["adaptive_escalated"]) {
            self.p.set(json!({"adaptive_escalated":true}))?;
            self.note("route", json!({"route":"independent","reason":why}))?;
        }
        Ok(())
    }
    pub(super) fn plan(&mut self) -> Result<()> {
        let p = self.p;
        if let Some(mut contract) = adaptive::select(p) {
            let plan = adaptive::plan(&p.goal()?, &contract);
            let id = self.apply_plan(&plan)?;
            contract["task_id"] = json!(id);
            p.set(json!({"adaptive":contract}))?;
            self.note(
                "route",
                json!({"route":"single","target":contract["target"]}),
            )?;
            return Ok(());
        }
        if flag(&p.config["roles"]["adaptive"]) {
            self.note("route", json!({"route":"team"}))?;
        }
        if p.config["intake"]["enabled"] != false && !p.meta()?["contract"].is_object() {
            let request = format!("<request>\n{}\n</request>", prompts::escape(&p.goal()?));
            match self.role(
                "intake",
                &Json::Null,
                &p.shared,
                "intake",
                prompts::INTAKE,
                request,
            ) {
                Ok(r) => {
                    if self.interrupted(&r) {
                        return Ok(());
                    } else if r.name() == "submit_contract" {
                        p.set(json!({"contract":r.payload()}))?;
                        p.log.emit("intake/contract", r.payload().clone())?;
                    } else {
                        self.note("intake_skipped", json!({"reason":reason(&r)}))?;
                    }
                }
                Err(e) => self.note("intake_skipped", json!({"reason":e.to_string()}))?,
            }
        }
        self.stop.check()?;
        if !self.budget()? {
            return Ok(());
        }
        self.note("planning", json!({"runtime":p.config["runtime"]}))?;
        let mut attempt = 0;
        loop {
            let out = self.role(
                "planner",
                &Json::Null,
                &p.shared,
                "plan",
                prompts::PLANNER,
                prompts::planning(p)?,
            )?;
            if self.interrupted(&out) {
                return Ok(());
            }
            if out.name() == "submit_plan" {
                if out.payload()["lint"].is_array() {
                    self.note(
                        "plan_lint_unresolved",
                        json!({"findings":out.payload()["lint"]}),
                    )?;
                }
                self.apply_plan(out.payload())?;
                break;
            }
            attempt += 1;
            if attempt <= 3 && self.outage(&out, "planner", None)? {
                continue;
            }
            self.note("escalated", json!({"rationale":reason(&out),"job":"plan"}))?;
            self.halt(
                "waiting_human",
                &format!("Не удалось построить план. {}", reason(&out)),
            );
            break;
        }
        Ok(())
    }
    pub(super) fn apply_plan(&mut self, plan: &Json) -> Result<String> {
        let p = self.p;
        let goal = p.goal()?;
        let mut roster = HashSet::new();
        for entry in array(&plan["workers"]) {
            let w: Persona = serde_json::from_value(entry.clone())?;
            ensure!(roster.insert(w.name.clone()), "Duplicate worker {}", w.name);
            p.hire(&w)?;
        }
        ensure!(!roster.is_empty(), "No workers in the plan");
        let mut tasks = self.new_tasks(array(&plan["tasks"]), "planner")?;
        let id = tasks[0].id.clone();
        let root = NewTask {
            id: new_id(),
            kind: "goal".into(),
            title: clip(&goal, 200).into(),
            body: goal,
            criteria: vec!["The goal is met and verified by the completion audit".into()],
            created_by: "planner".into(),
            ..Default::default()
        };
        let key = root.id.clone();
        tasks.insert(0, root);
        let count = tasks.len() - 1;
        p.board.plan(tasks)?;
        p.board.update(&key, json!({"status":"running"}))?;
        let meta = p.meta()?;
        let name = plan["project_name"]
            .as_str()
            .filter(|n| !n.is_empty())
            .unwrap_or(string(&meta["name"]));
        p.set(json!({"root_task":key,"name":name}))?;
        self.root = key;
        self.note("planned", json!({"workers":roster,"tasks":count}))?;
        Ok(id)
    }
    pub(super) fn new_tasks(&self, items: &[Json], creator: &str) -> Result<Vec<NewTask>> {
        ensure!(!items.is_empty(), "No tasks");
        let workers = self.p.personas()?;
        let default = &workers.first().context("No workers")?.name;
        let keys = items
            .iter()
            .enumerate()
            .map(|(i, t)| {
                t["key"]
                    .as_str()
                    .filter(|s| !s.is_empty())
                    .map(str::to_string)
                    .unwrap_or_else(|| format!("task{i}"))
            })
            .collect::<Vec<_>>();
        let ids = keys
            .iter()
            .map(|s| (s.as_str(), new_id()))
            .collect::<HashMap<_, _>>();
        ensure!(ids.len() == items.len(), "Duplicate task key");
        items
            .iter()
            .zip(keys.iter())
            .map(|(item, key)| {
                let requested = string(&item["assignee"]);
                let assigned = workers
                    .iter()
                    .find(|w| w.name == requested)
                    .map(|w| &w.name)
                    .unwrap_or(default);
                let mut deps = vec![];
                for dep in strings(&item["depends_on"]) {
                    if let Some(id) = ids.get(dep.as_str()) {
                        deps.push(id.clone())
                    } else if creator != "planner"
                        && self.p.board.get(&dep).is_ok_and(|t| t["kind"] == "work")
                    {
                        deps.push(dep)
                    } else {
                        bail!("Unknown dependency {dep}")
                    }
                }
                Ok(NewTask {
                    id: ids[key.as_str()].clone(),
                    title: string(&item["title"]).into(),
                    body: string(&item["body"]).into(),
                    assignee: Some(assigned.clone()),
                    priority: item["priority"].as_i64().unwrap_or_default(),
                    checks: strings(&item["checks"]),
                    criteria: strings(&item["criteria"]),
                    depends_on: deps,
                    created_by: creator.into(),
                    ..Default::default()
                })
            })
            .collect()
    }
}
