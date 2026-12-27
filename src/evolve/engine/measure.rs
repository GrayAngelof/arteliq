use super::*;
impl Session<'_> {
    pub(super) fn spent(&self) -> Result<Json> {
        let mut last = BTreeMap::new();
        for row in crate::journal::tail_rows(&self.dir.join("usage.jsonl"), usize::MAX)? {
            last.insert(string(&row["key"]).to_owned(), row);
        }
        let known = last
            .values()
            .all(|r| r["usd_known"] == true && r["cost_usd"].is_number());
        let usd = last.values().map(|v| num(&v["cost_usd"])).sum::<f64>();
        let total = |k: &str| {
            last.values()
                .fold(0u64, |a, r| a.saturating_add(number(&r[k])))
        };
        Ok(
            json!({"tokens":total("tokens"),"cached":total("cached"),"usage_missing":total("usage_missing"),"usd_known":known,"cost_usd":known.then(||round(usd,6))}),
        )
    }
    pub(super) fn remaining(&self) -> Result<Option<f64>> {
        self.stop.check()?;
        let Some(cap) = self.opts.budget else {
            return Ok(None);
        };
        let usage = self.spent()?;
        ensure!(
            usage["usd_known"] == true && usage["usage_missing"] == 0,
            "USD budget cannot be verified after incomplete usage"
        );
        let left = cap - num(&usage["cost_usd"]);
        ensure!(left > 0., "generation budget exhausted");
        Ok(Some(left))
    }
    pub(super) fn bill(&self, key: &str, row: &Json) -> Result<()> {
        let usage = json!({"key":key,"ts":now(),"tokens":row["tokens"],"cached":row["cached"],"cost_usd":row["cost_usd"],"usd_known":row["usd_known"],"usage_missing":row["usage_missing"]});
        crate::journal::append(&self.path("usage.jsonl")?, &usage)?;
        if self.opts.budget.is_some() {
            self.remaining()?;
        }
        Ok(())
    }
    pub(super) fn retry_at(&self) -> Option<f64> {
        let limits = routing::limits(&self.store.cfg);
        self.opts
            .runtimes
            .iter()
            .map(|k| limits[k].as_f64())
            .collect::<Option<Vec<_>>>()?
            .into_iter()
            .min_by(f64::total_cmp)
    }
    pub(super) fn with_runtime<T>(&self, op: impl Fn(&Config) -> Result<T>) -> Result<T> {
        for rt in &self.opts.runtimes {
            self.stop.check()?;
            if routing::limits(&self.store.cfg)[rt].is_number() {
                continue;
            }
            let mut cfg = self
                .store
                .cfg
                .override_with(json!({"runtime":rt,"failover":false,"fallbacks":false}));
            let data = std::sync::Arc::make_mut(&mut cfg.data);
            data["runtime_by_role"] = json!({});
            data["provider_by_role"] = json!({});
            if let Some(cap) = self.opts.budget {
                data["budgets"]["max_cost_usd"] = json!(cap);
                data["budgets"]["max_parallel"] = json!(1)
            }
            self.remaining()?;
            match op(&cfg) {
                Ok(out) => return Ok(out),
                Err(e) => {
                    self.stop.check()?;
                    let reason = format!("{e:#}");
                    if routing::classify(&reason) != "limit"
                        && !reason.starts_with("provider limit:")
                    {
                        return Err(e);
                    }
                    let until = routing::mark(
                        &cfg,
                        rt,
                        routing::retry_at(&reason).unwrap_or_else(|| now() + 900.),
                    )?;
                    self.record(
                        "limited",
                        json!({"runtime":rt,"reason":clip(&reason,500),"retry_at":until}),
                    )?;
                }
            }
        }
        bail!("all selected runtimes are limited; resume after reset")
    }
    fn validate_rows(&self, value: &Json) -> Result<()> {
        integrity::check(value)?;
        for row in array(&value["results"]) {
            let mut detail = strings(&row["provider_errors"]).join(" ");
            if row["status"].is_null() {
                detail.push_str(string(&row["error"]))
            }
            if flag(&row["limited"]) || routing::classify(&detail) == "limit" {
                bail!("provider limit: {}", clip(&detail, 500))
            }
            ensure!(
                !matches!(routing::classify(&detail), "setup" | "network"),
                "provider infrastructure problem: {}",
                clip(&detail, 500)
            );
            ensure!(
                !flag(&row["timeout"])
                    && row["usage_missing"] == 0
                    && matches!(row["exit"].as_i64(), Some(0 | 2)),
                "incomplete benchmark for {}: {}",
                string(&row["id"]),
                clip(&detail, 400)
            );
        }
        Ok(())
    }
    fn measure(&self, cfg: &Config, sha: &str, tasks: &[Task], tag: &str) -> Result<Json> {
        let label = format!("{tag}-{}-{}", cfg.value("runtime"), &uid()[..8]);
        let tree = self.store.tree(sha)?;
        let binary = bench::Program::build(&tree.path, &self.store.dir.join("build"), self.stop)?;
        ensure!(binary.commit == sha, "built a different revision");
        let suite = Suite {
            cfg,
            tasks,
            parallel: self.opts.parallel_bench,
            repeats: self.opts.repeats,
            stop: self.stop,
        };
        let data = suite.run_metered(
            &binary,
            &self.dir.join("bench").join(&label),
            &label,
            || self.remaining(),
            |key, row| self.bill(key, row),
        )?;
        self.validate_rows(&data)?;
        Ok(data)
    }
    pub(super) fn base_suite(&self, cfg: &Config) -> Result<Json> {
        let _lock = self
            .baseline
            .lock()
            .map_err(|_| anyhow::anyhow!("baseline lock"))?;
        let key = integrity::digest(json!([
            self.mode,
            self.base,
            cfg["runtime"],
            self.opts.repeats,
            self.opts.parallel_bench,
            inputs(&self.tasks)
        ]));
        let path = self.path(&format!("baseline-{key}.json"))?;
        if path.is_file() {
            let data = read_json(&path)?;
            self.validate_rows(&data)?;
            ensure!(
                data["commit"] == self.base && data["runtime"] == cfg["runtime"],
                "baseline mismatch"
            );
            return Ok(data);
        }
        let data = self.measure(cfg, &self.base, &self.tasks, "base")?;
        write_json(&path, &data)?;
        self.record("baseline",json!({"runtime":cfg["runtime"],"commit":self.base,"summary":data["summary"],"path":path}))?;
        Ok(data)
    }
    pub(super) fn evaluate(&self, row: &mut Json, screen: bool, adopt: bool) -> Result<()> {
        let sha = string(&row["commit"]).to_owned();
        let subset = &self.opts.screen_tasks;
        let tasks = if screen {
            self.tasks
                .iter()
                .filter(|t| subset.iter().any(|id| id == t.id()))
                .cloned()
                .collect::<Vec<_>>()
        } else {
            self.tasks.clone()
        };
        let tag = format!("{}-{}", if screen { "screen" } else { "full" }, &sha[..8]);
        let result=self.with_runtime(|cfg|{
            let all=self.base_suite(cfg)?;
            let base=if screen{integrity::subset(&all,subset)?}else{all};
            let test=self.measure(cfg,&sha,&tasks,&tag)?;
            let cmp=integrity::compare(&base,&test)?;
            let mut decision=self.policy.decide(&cmp,&row["tests"],adopt);
            let mut confirm=Json::Null;
            if adopt&&!screen&&!array(&cmp["regressed"]).is_empty()&&test["synthetic"]!=true{
                // Never discard a first regression silently: keep both reports.
                let repeat=self.measure(cfg,&sha,&tasks,"confirmation")?;
                let second=integrity::compare(&base,&repeat)?;
                if array(&second["regressed"]).is_empty()&&self.policy.compare_resources(&cmp,true).is_ok(){
                    decision=self.policy.decide(&second,&row["tests"],true);
                }
                confirm=json!({"report":repeat["report"],"delta":second["delta"],"regressed":second["regressed"]});
            }
            Ok(json!({"runtime":cfg["runtime"],"report":test["report"],"summary":test["summary"],"regressed":cmp["regressed"],"improved":cmp["improved"],"delta":cmp["delta"],"score":decision["score"],"reason":decision["reason"],"accepted":decision["accepted"],"confirmation":confirm}))
        })?;
        if screen {
            row["screen"] = result
        } else {
            merge(row, result);
        }
        Ok(())
    }
}
