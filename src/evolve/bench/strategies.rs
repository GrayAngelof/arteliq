//! Rotating, paired comparisons on an immutable task. The token ceiling is
//! scored after the run. It is not a promise to abort an in-flight CLI call.
use super::*;
use crate::{budget::Usage, sandbox};

const ARMS: [&str; 3] = ["codex", "team", "adaptive"];
pub struct Comparison<'a> {
    pub task: &'a Task,
    pub model: &'a str,
    pub effort: &'a str,
    pub repeats: usize,
    pub tokens: u64,
}

fn counts(output: &process::Output) -> Option<Usage> {
    if output.truncated || output.timed_out || output.cancelled {
        return None;
    }
    let mut usage = None;
    for line in output.stdout.lines().filter(|s| !s.trim().is_empty()) {
        let row = serde_json::from_str::<Json>(line).ok()?;
        match string(&row["type"]) {
            "turn.completed" => {
                if usage.is_some() {
                    return None;
                }
                let parsed = Usage::codex(&row["usage"])?;
                parsed
                    .input_tokens
                    .checked_add(parsed.output_tokens)?
                    .checked_add(parsed.cached)?;
                usage = Some(parsed);
            }
            "turn.failed" | "error" | "" => return None,
            _ => {}
        }
    }
    usage
}

fn classify(row: &Json, seconds: u64, limit: u64) -> &'static str {
    if row["exit"] != 0
        || row["pass"] != true
        || row["status"] != "done"
        || row["timeout"] == true
        || num(&row["wall_s"]) > seconds as f64
    {
        "failed"
    } else if row["usage_missing"] != 0
        || !row["tokens"].is_u64()
        || row["settings_match"] != true
        || !row["wall_s"].is_number()
    {
        "unverified"
    } else if number(&row["tokens"]) > limit {
        "over_budget"
    } else {
        "solved"
    }
}
fn rollup(report: &Json) -> Json {
    let mut summary = json!({});
    for name in ARMS {
        let rows = array(&report["rows"])
            .iter()
            .filter(|v| v["strategy"] == name)
            .collect::<Vec<_>>();
        let mut cell = json!({"runs":rows.len(),"solved":rows.iter().filter(|v|v["result"]=="solved").count(),
            "passed":rows.iter().filter(|v|v["pass"]==true).count(),"unverified":rows.iter().filter(|v|v["usage_missing"]!=0||v["settings_match"]!=true).count()});
        for field in ["tokens", "cached", "processed_tokens", "wall_s"] {
            let mut samples = rows
                .iter()
                .filter(|v| v["result"] == "solved")
                .filter_map(|v| v[field].as_f64())
                .collect::<Vec<_>>();
            samples.sort_by(f64::total_cmp);
            let len = samples.len();
            let median =
                (len > 0).then(|| round((samples[(len - 1) / 2] + samples[len / 2]) / 2., 6));
            cell[format!("solved_median_{field}")] = json!(median);
        }
        summary[name] = cell;
    }
    summary
}
impl Comparison<'_> {
    fn seconds(&self) -> u64 {
        self.task.spec["timeout_s"].as_u64().unwrap_or(1800)
    }
    pub fn preview(&self) -> Result<Json> {
        ensure!(
            self.tokens > 0 && (1..=1000).contains(&self.repeats),
            "positive token limit and 1..1000 repeats required"
        );
        ensure!(
            (1..=86400).contains(&self.seconds()),
            "invalid task timeout"
        );
        ensure!(
            self.task.dir.file_name().and_then(|v| v.to_str()) == Some(self.task.id()),
            "task ID and directory must match"
        );
        ensure!(
            !self.model.trim().is_empty()
                && self.model.len() <= 160
                && !self.model.starts_with('-')
                && !self.model.chars().any(char::is_control),
            "invalid model"
        );
        ensure!(
            matches!(
                self.effort,
                "minimal" | "low" | "medium" | "high" | "xhigh" | "max" | "ultra"
            ),
            "invalid reasoning effort"
        );
        self.task.unchanged()?;
        Ok(
            json!({"preview":true,"task":self.task.id(),"task_hash":self.task.hash,"strategies":ARMS,"model":self.model,"effort":self.effort,"repeats":self.repeats,"tokens":self.tokens,"timeout_s":self.seconds(),"rows":[]}),
        )
    }
    fn direct(&self, c: &Config, dir: &Path, stop: &Stop) -> Result<Json> {
        let work = dir.join("shared");
        private_dir(&work)?;
        if let Some(seed) = self.task.seed()? {
            copy_tree(&seed, &work)?
        }
        let mut cmd = routing::cli(c, "codex", &work)?;
        cmd.args([
            "exec",
            "--json",
            "--ephemeral",
            "--skip-git-repo-check",
            "-s",
            "workspace-write",
            "-m",
            self.model,
        ])
        .arg("-c")
        .arg(format!("model_reasoning_effort={}", json!(self.effort)))
        .args(["-c", "sandbox_workspace_write.network_access=false"]);
        for feature in [
            "apps",
            "computer_use",
            "browser_use",
            "browser_use_external",
        ]
        .into_iter()
        .chain(
            array(&c["codex"]["disable_features"])
                .iter()
                .filter_map(Json::as_str),
        ) {
            ensure!(
                !feature.is_empty()
                    && feature
                        .bytes()
                        .all(|b| b.is_ascii_alphanumeric() || b == b'_'),
                "invalid feature"
            );
            cmd.arg("-c").arg(format!("features.{feature}=false"));
        }
        cmd.arg("-");
        let mut cmd = sandbox::mask_fixtures(c, cmd)?;
        let start = Instant::now();
        let output = process::capture(
            &mut cmd,
            Some(string(&self.task.spec["goal"]).as_bytes().to_vec()),
            Duration::from_secs(self.seconds()),
            stop,
            32 * 1024 * 1024,
        )?;
        let wall = start.elapsed().as_secs_f64();
        stop.check()?;
        self.task.unchanged()?;
        let checks = checks::validate(self.task, &work, c, stop)?;
        let passed = checks.iter().filter(|v| v["exit"] == 0).count();
        let usage = counts(&output);
        let ok = output.success();
        Ok(
            json!({"exit":output.code,"wall_s":round(wall,6),"pass":ok&&passed>0&&passed==checks.len(),
            "checks":checks,"timeout":output.timed_out,"status":if ok{"done"}else{"failed"},"usage_missing":u64::from(usage.is_none()),
            "settings_match":true,"settings_source":"cli_arguments",
            "tokens":usage.map(|v|v.counted()),"cached":usage.map(|v|v.cached),"processed_tokens":usage.map(|v|v.counted()+v.cached),
            "input_tokens":usage.map(|v|v.input_tokens),"output_tokens":usage.map(|v|v.output_tokens)}),
        )
    }
    fn via_harness(
        &self,
        c: &Config,
        program: &Program,
        home: &Path,
        adaptive: bool,
        stop: &Stop,
    ) -> Result<Json> {
        let cfg = c.override_with(json!({"roles":{"adaptive":adaptive}}));
        let suite = Suite {
            cfg: &cfg,
            tasks: std::slice::from_ref(self.task),
            repeats: 1,
            parallel: 1,
            stop,
        };
        let pinned = suite.pinned()?;
        let mut row = suite.measure(&pinned, program, self.task, home)?;
        let mut starts = 0;
        let mut matched = true;
        let mut routes = vec![];
        if let Some(dir) = row["project"].as_str() {
            let p = Project::at(&Config::at(home.to_owned(), None)?, Path::new(dir))?;
            for e in p.log.all()? {
                if e["kind"] == "agent/start" {
                    starts += 1;
                    matched &= e["runtime"] == "codex"
                        && string(&e["model"]).trim_start_matches("codex:") == self.model
                        && e["effort"] == self.effort
                } else if e["kind"] == "manager/route" {
                    routes.push(e["route"].clone())
                }
            }
        }
        row["routes"] = json!(routes);
        row["settings_match"] = json!(starts > 0 && matched);
        row["settings_source"] = json!("agent_events");
        Ok(row)
    }
    pub fn execute(&self, cfg: &Config, root: &Path, stop: &Stop) -> Result<Json> {
        let mut report = self.preview()?;
        ensure!(
            cfg.value("provider") != "scripted",
            "Do not score a scripted model as Codex"
        );
        ensure!(
            !array(&cfg["disabled_runtimes"])
                .iter()
                .any(|r| r == "codex"),
            "Codex disabled"
        );
        ensure!(
            routing::limits(cfg).get("codex").is_none(),
            "Codex is currently rate limited"
        );
        let binary = routing::binary(cfg, "codex").context("Codex is not installed")?;
        let mut dirs = strings(&cfg["sandbox"]["hidden"]);
        dirs.push(self.task.dir.to_string_lossy().into_owned());
        let c=cfg.override_with(json!({
            "runtime":"codex","failover":false,"fallbacks":false,"tiers":{"enabled":false},
            "sandbox":{"hidden":dirs,"network":false,"require":true},
            "codex":{"binary":binary,"model":self.model,"reasoning_effort":self.effort,
                "network":false,"sandbox":"workspace-write","sandbox_fallback":false,"extra_args":[]}
        }));
        let backend = sandbox::backend(&c, true)?;
        ensure!(
            backend.exe.is_some(),
            "Hidden comparisons need an active sandbox"
        );
        let path = std::path::absolute(root)?;
        let parent = path.parent().context("invalid output directory")?;
        fs::create_dir_all(parent)?;
        ensure!(
            !parent.canonicalize()?.starts_with(&self.task.dir),
            "Cannot write results into the test fixture"
        );
        fs::create_dir(&path).context("Choose a fresh output directory")?;
        let root = path.canonicalize()?;
        private_dir(&root)?;
        let program = Program::build(&std::env::current_exe()?, &root, stop)?;
        let client = workspace::digest(&binary)?;
        let out = root.join("comparison.json");
        merge(
            &mut report,
            json!({"preview":false,"complete":false,"sandbox":backend.kind,"harness_hash":program.hash,"client_hash":client}),
        );
        write_json(&out, &report)?;
        let mut rows = vec![];
        let mut remaining = true;
        for repeat in 0..self.repeats {
            for order in 0..ARMS.len() {
                self.task.unchanged()?;
                stop.check()?;
                ensure!(
                    remaining && routing::limits(cfg).get("codex").is_none(),
                    "Codex limit reached. Partial report saved."
                );
                ensure!(
                    workspace::digest(&program.binary)? == program.hash
                        && workspace::digest(&binary)? == client,
                    "Executable changed during comparison"
                );
                let name = ARMS[(order + repeat) % ARMS.len()];
                let dir = root.join(format!("{repeat}-{name}"));
                private_dir(&dir)?;
                let row = if name == "codex" {
                    self.direct(&c, &dir, stop)?
                } else {
                    self.via_harness(&c, &program, &dir, name == "adaptive", stop)?
                };
                self.task.unchanged()?;
                let checks = array(&row["checks"]);
                remaining = !flag(&row["limited"]);
                let mut result = json!({"strategy":name,"repeat":repeat,"order":order,
                    "result":classify(&row,self.seconds(),self.tokens),
                    "checks_passed":checks.iter().filter(|v|v["exit"]==0).count(),"checks_total":checks.len()});
                for key in [
                    "pass",
                    "exit",
                    "timeout",
                    "wall_s",
                    "status",
                    "tokens",
                    "cached",
                    "processed_tokens",
                    "input_tokens",
                    "output_tokens",
                    "usage_missing",
                    "settings_match",
                    "settings_source",
                    "routes",
                    "limited",
                ] {
                    result[key] = row[key].clone();
                }
                rows.push(result);
                report["rows"] = json!(&rows);
                report["summary"] = rollup(&report);
                report["complete"] = json!(rows.len() == self.repeats * ARMS.len());
                write_json(&out, &report)?;
            }
        }
        Ok(report)
    }
}
#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn a_single_finished_turn_is_required() {
        let frame = json!({"type":"turn.completed","usage":{"input_tokens":120,"cached_input_tokens":100,"output_tokens":7}});
        let mut out = process::Output {
            code: 0,
            stdout: frame.to_string(),
            stderr: String::new(),
            timed_out: false,
            cancelled: false,
            truncated: false,
            duration_s: 0.1,
        };
        let u = counts(&out).unwrap();
        assert_eq!((u.counted(), u.cached), (27, 100));
        out.truncated = true;
        assert!(counts(&out).is_none());
        out.truncated = false;
        for extra in [
            frame.to_string(),
            "invalid".into(),
            r#"{"type":"turn.failed"}"#.into(),
        ] {
            out.stdout = format!("{frame}\n{extra}");
            assert!(counts(&out).is_none())
        }
    }
    #[test]
    fn quality_precedes_accounting_and_ceiling() {
        let mut row = json!({"timeout":false,"status":"done","pass":true,"exit":0,"tokens":8,"usage_missing":0,"settings_match":true,"wall_s":8});
        assert_eq!(classify(&row, 10, 8), "solved");
        assert_eq!(classify(&row, 10, 7), "over_budget");
        row["settings_match"] = json!(false);
        assert_eq!(classify(&row, 10, 7), "unverified");
        assert_eq!(classify(&row, 7, 7), "failed");
        row["pass"] = json!(false);
        assert_eq!(classify(&row, 10, 10), "failed")
    }
}
