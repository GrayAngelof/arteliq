use super::*;
fn eligible(row: &Json) -> bool {
    row["tests"]["ok"] == true && store::valid_sha(string(&row["commit"]))
}
fn leaders(rows: &[Json], screen: bool) -> Vec<usize> {
    let mut order = rows
        .iter()
        .enumerate()
        .filter(|(_, r)| eligible(r) && (screen || r["accepted"] == true))
        .map(|(i, _)| i)
        .collect::<Vec<_>>();
    let rank = |n: usize| {
        let data = if screen { &rows[n]["screen"] } else { &rows[n] };
        (
            flag(&data["accepted"]),
            num(&data["score"]),
            num(&data["summary"]["pass_rate"]),
            num(&data["summary"]["partial_mean"]),
            std::cmp::Reverse(number(&data["summary"]["tokens"])),
        )
    };
    order.sort_by(|&a, &b| {
        rank(b)
            .partial_cmp(&rank(a))
            .unwrap_or(std::cmp::Ordering::Equal)
    });
    order
}
impl Session<'_> {
    fn measured(&self, row: &mut Json, id: &str, screen: bool, adopt: bool) -> Result<()> {
        self.stop.check()?;
        let path = self.path(&format!("{id}.json"))?;
        if path.is_file() {
            let cached = read_json(&path)?;
            ensure!(
                cached["commit"] == row["commit"],
                "saved measurement belongs to another revision"
            );
            *row = cached;
        } else {
            self.evaluate(row, screen, adopt)?;
            write_json(&path, &row)?;
        }
        Ok(())
    }
    fn stack(
        &self,
        first: &Json,
        rows: &[Json],
        order: &[usize],
        adopt: bool,
    ) -> Result<(Json, Vec<usize>)> {
        let mut best = first.clone();
        let mut kept = vec![order[0]];
        for &i in order.iter().skip(1) {
            self.stop.check()?;
            let start = string(&best["commit"]);
            let incoming = string(&rows[i]["commit"]);
            let key = format!("stack-{}-{}", &start[..8], &incoming[..8]);
            let path = self.path(&format!("{key}.json"))?;
            let mut trial = if path.exists() {
                read_json(&path)?
            } else {
                let tree = self.store.tree(start)?;
                if let Err(e) = git(&tree.path, &["merge", "--squash", "--no-commit", incoming]) {
                    self.record(
                        "stack_conflict",
                        json!({"commit":incoming,"base":start,"reason":clip(&e.to_string(),800)}),
                    )?;
                    continue;
                }
                if git(&tree.path, &["diff", "--cached", "--name-only"])?.is_empty() {
                    continue;
                }
                let name = self
                    .store
                    .name(&format!("evolve/g{}-{key}", self.generation_id))?;
                let sha = tree.commit(&name, "Integrate measured candidates")?;
                let tests = diagnose::health_in(
                    &tree.path,
                    self.stop,
                    Some(&self.store.dir.join("build/cargo-target")),
                )?;
                let mut row = json!({"commit":sha,"branch":name,"tests":tests,"index":i,"accepted":false,"reason":"combined tests failed"});
                if flag(&tests["ok"]) {
                    self.evaluate(&mut row, false, adopt)?
                }
                write_json(&path, &row)?;
                row
            };
            let use_it =
                trial["accepted"] == true && (adopt || num(&trial["score"]) > num(&best["score"]));
            trial["retained"] = json!(use_it);
            self.record("stack", trial.clone())?;
            if use_it {
                best = trial;
                kept.push(i)
            }
        }
        Ok((best, kept))
    }
    fn adoption(&self, best: &Json, ids: &[String]) -> Result<String> {
        let head = string(&best["commit"]);
        ensure!(
            store::valid_sha(head) && best["accepted"] == true && best["tests"]["ok"] == true,
            "unverified adoption"
        );
        ensure!(
            git(&self.store.repo, &["merge-base", head, &self.base])? == self.base,
            "candidate does not descend from the measured base"
        );
        if ids.is_empty() {
            return Ok(head.to_owned());
        }
        let wt = self.store.tree(head)?;
        let mut rm = Roadmap::load(&wt.path)?;
        for id in ids {
            rm.status(
                id,
                "done",
                &format!(
                    "Generation {} · {} · tested in an isolated worktree",
                    self.generation_id,
                    &head[..10]
                ),
            )?;
        }
        rm.render(false, false)?;
        rm.render(true, false)?;
        let name = self
            .store
            .name(&format!("evolve/g{}-roadmap", self.generation_id))?;
        wt.commit(&name, "Record adopted roadmap tasks")
    }
    pub(super) fn select(&self, mut rows: Vec<Json>) -> Result<Json> {
        let planned = rows
            .first()
            .is_some_and(|r| r["hypothesis"]["item"].is_string());
        let screened = !self.opts.screen_tasks.is_empty();
        if screened {
            self.phase("screen")?;
            for (i, row) in rows.iter_mut().enumerate().filter(|(_, r)| eligible(r)) {
                self.measured(row, &format!("screen-{i}"), true, planned)?;
                self.record(
                    "screen",
                    json!({"index":i,"commit":row["commit"],"screen":row["screen"]}),
                )?;
            }
        }
        let mut order = leaders(&rows, true);
        if screened {
            order.truncate(
                self.opts
                    .finalists
                    .unwrap_or(order.len().div_ceil(2).max(1)),
            )
        }
        self.phase("measurement")?;
        for &i in &order {
            self.measured(&mut rows[i], &format!("full-{i}"), false, planned)?;
        }
        let winners = leaders(&rows, false);
        let mut selected = vec![];
        let mut best = Json::Null;
        if let Some(&first) = winners.first() {
            self.phase("integration")?;
            if self.opts.stack && winners.len() > 1 {
                (best, selected) = self.stack(&rows[first], &rows, &winners, planned)?;
            } else {
                best = rows[first].clone();
                selected.push(first)
            }
        }
        let mut ids = vec![];
        for (i, row) in rows.iter_mut().enumerate() {
            if eligible(row) && !order.contains(&i) {
                row["reason"] = json!("screened out")
            }
            let chosen = selected.contains(&i);
            row["merged"] = json!(chosen);
            if chosen && let Some(id) = row["hypothesis"]["item"].as_str() {
                ids.push(id.to_owned())
            }
            self.record(
                if planned {
                    "absorb_candidate"
                } else {
                    "candidate"
                },
                row.clone(),
            )?;
        }
        self.phase("finalizing")?;
        let merge = !selected.is_empty();
        let next = if merge {
            ensure!(
                self.store.cfg["provider"] != "scripted",
                "scripted results cannot promote a revision"
            );
            self.adoption(&best, &ids)?
        } else {
            self.base.clone()
        };
        let result = json!({"generation":self.generation_id,"attempt":self.attempt,"base":self.base,"champion":next,"winner":best["commit"],"selected":selected,"roadmap":ids,"merged":merge,"candidates":rows,"spent":self.spent()?,"synthetic":self.store.cfg["provider"]=="scripted"});
        if merge {
            ensure!(
                self.main == store::branch(&self.store.repo)?
                    && store::current(&self.store.repo)? == self.base,
                "checkout moved during experiment"
            );
            store::clean(&self.store.repo)?;
            let fresh = get_tasks(self.store, &self.opts)?;
            ensure!(
                inputs(&self.tasks) == inputs(&fresh),
                "benchmark changed before adoption"
            );
            self.stop.check()?;
            write_json(&self.path("adoption.json")?, &result)?;
            git(&self.store.repo, &["merge", "--ff-only", &next])?;
            ensure!(
                store::current(&self.store.repo)? == next,
                "unexpected merge result"
            );
        }
        Ok(result)
    }
}
#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn ranking_excludes_failed_and_unaccepted_candidates() {
        let row = json!({"tests":{"ok":true},"accepted":true,"score":0.5,"commit":"a".repeat(40)});
        let mut high = row.clone();
        high["score"] = json!(3.);
        let mut failed = high.clone();
        failed["tests"]["ok"] = json!(false);
        let mut rejected = high.clone();
        rejected["accepted"] = json!(false);
        assert_eq!(leaders(&[row, failed, rejected, high], false), [3, 0])
    }
}
