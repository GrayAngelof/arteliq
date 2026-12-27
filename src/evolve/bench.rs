//! Run the executable built from the measured revision. Hold-out checks are
//! distributed only to a disposable copy of the finished work.
use super::*;
use crate::{events::redact, project::Project, routing, workspace};
use tempfile::{NamedTempFile, TempDir};
mod checks;
pub mod strategies;
#[derive(Clone, Debug)]
pub struct Task {
    pub dir: PathBuf,
    pub spec: Json,
    pub hash: String,
}
impl Task {
    pub fn id(&self) -> &str {
        string(&self.spec["id"])
    }
    fn seed(&self) -> Result<Option<PathBuf>> {
        self.spec["seed"]
            .as_str()
            .map(|s| {
                ensure!(component(s) && s != "hidden", "invalid seed directory");
                let path = beneath(&self.dir, s)?;
                ensure!(path.is_dir(), "invalid seed");
                Ok(path)
            })
            .transpose()
    }
    fn fingerprint(&self) -> Result<String> {
        Ok(integrity::digest(integrity::tree(&self.dir)?))
    }
    fn unchanged(&self) -> Result<()> {
        ensure!(
            self.hash == self.fingerprint()?,
            "benchmark changed during measurement: {}",
            self.id()
        );
        Ok(())
    }
}
pub fn load(dir: &Path, only: &[String]) -> Result<Vec<Task>> {
    let mut tasks = vec![];
    let mut known = BTreeSet::new();
    let filter = only.iter().map(String::as_str).collect::<BTreeSet<_>>();
    ensure!(only.len() == filter.len(), "duplicate task selection");
    for entry in fs::read_dir(dir).with_context(|| format!("open tasks in {}", dir.display()))? {
        let entry = entry?;
        if !entry.file_type()?.is_dir() {
            continue;
        }
        let dir = entry.path().canonicalize()?;
        let path = beneath(&dir, "task.yaml")?;
        if !path.exists() {
            continue;
        }
        let spec: Json = yaml_serde::from_slice(&read_limited(&path, 512 * 1024)?)?;
        let id = string(&spec["id"]);
        ensure!(
            component(id)
                && !id.trim().is_empty()
                && !id.contains('#')
                && known.insert(id.to_string()),
            "invalid or duplicate task {id}"
        );
        if !filter.is_empty() && !filter.contains(id) {
            continue;
        }
        ensure!(
            !string(&spec["goal"]).trim().is_empty() && !array(&spec["hidden"]).is_empty(),
            "missing goal or hold-out checks: {id}"
        );
        let mut task = Task {
            dir,
            spec,
            hash: String::new(),
        };
        task.seed()?;
        task.hash = task.fingerprint()?;
        tasks.push(task);
    }
    ensure!(
        !tasks.is_empty() && (only.is_empty() || only.len() == tasks.len()),
        "empty benchmark or unknown tasks: {:?}",
        filter
            .into_iter()
            .filter(|id| !known.contains(*id))
            .collect::<Vec<_>>()
    );
    tasks.sort_by(|a, b| a.id().cmp(b.id()));
    Ok(tasks)
}

pub struct Program {
    pub binary: PathBuf,
    pub code: PathBuf,
    pub commit: String,
    pub hash: String,
    _stage: Option<TempDir>,
}
impl Program {
    pub fn build(code: &Path, stage: &Path, stop: &Stop) -> Result<Self> {
        let code = code.canonicalize()?;
        if code.is_file() {
            return Ok(Self {
                hash: workspace::digest(&code)?,
                binary: code.clone(),
                code,
                commit: String::new(),
                _stage: None,
            });
        }
        ensure!(
            code.join("Cargo.toml").is_file() && code.join("Cargo.lock").is_file(),
            "expected a locked Rust checkout or an executable"
        );
        private_dir(stage)?;
        let tmp = tempfile::Builder::new()
            .prefix("measured-")
            .tempdir_in(stage)?;
        let exe = format!("arteliq{}", std::env::consts::EXE_SUFFIX);
        let binary = tmp.path().join(&exe);
        let commit = git(&code, &["rev-parse", "HEAD"]).unwrap_or_default();
        // Reuse dependencies across temporary worktrees, with the measured
        // executable copied out under the lock before the next checkout builds.
        let target = stage.canonicalize()?.join("cargo-target");
        fs::create_dir_all(&target)?;
        // A shared target directory must not swap the binary under a concurrent measurement.
        let _lock = lock(&target.join(".arteliq-measure.lock"))?;
        let mut cmd = Command::new("cargo");
        cmd.current_dir(&code)
            .args([
                "build",
                "--release",
                "--locked",
                "--bin",
                "arteliq",
                "--target-dir",
            ])
            .arg(&target);
        process::capture(&mut cmd, None, Duration::from_secs(3600), stop, 16000)?.checked()?;
        fs::copy(target.join("release").join(exe), &binary)?;
        let hash = workspace::digest(&binary)?;
        Ok(Self {
            code,
            commit,
            hash,
            binary,
            _stage: Some(tmp),
        })
    }
}
fn usage_flags(events: &[Json], meta: &Json) -> Result<(u64, bool)> {
    let mut counts: BTreeMap<&str, [u64; 2]> = BTreeMap::new();
    let mut unknown = 0u64;
    let mut usd = true;
    let mut totals = [0u64; 3];
    let mut ends = 0;
    for e in events {
        let end = match string(&e["kind"]) {
            "agent/start" => false,
            "agent/end" => true,
            _ => continue,
        };
        if e["purpose"] == "verify" {
            continue;
        }
        let key = string(&e["invocation_id"]);
        if key.is_empty() {
            unknown += 1;
        }
        counts.entry(key).or_default()[end as usize] += 1;
        if !end {
            continue;
        }
        ends += 1;
        if flag(&e["usage_missing"]) || !e["usage"].is_object() {
            unknown += 1
        }
        usd &= flag(&e["usd_known"]);
        for (i, k) in ["input_tokens", "output_tokens", "cached"]
            .iter()
            .enumerate()
        {
            totals[i] = totals[i]
                .checked_add(number(&e["usage"][*k]))
                .context("usage overflow")?;
        }
    }
    for count in counts.into_values() {
        if count != [1, 1] {
            unknown += count[0].max(count[1]);
        }
    }
    if ends == 0
        || ["input_tokens", "output_tokens", "cached"]
            .iter()
            .enumerate()
            .any(|(i, k)| meta["usage"][*k].as_u64() != Some(totals[i]))
    {
        unknown += 1
    }
    Ok((unknown, usd && unknown == 0))
}
pub fn collect(p: &Project) -> Result<Json> {
    let events = p.log.all()?;
    let tasks = p.board.list()?;
    let runs = p.board.runs()?;
    let meta = p.meta()?;
    let work = tasks
        .iter()
        .filter(|t| t["kind"] == "work")
        .collect::<Vec<_>>();
    let (missing, usd) = usage_flags(&events, &meta)?;
    let elapsed =
        events.last().map_or(0., |v| num(&v["ts"])) - events.first().map_or(0., |v| num(&v["ts"]));
    let u = &meta["usage"];
    let tokens = number(&u["input_tokens"])
        .checked_add(number(&u["output_tokens"]))
        .context("token overflow")?;
    let processed = tokens
        .checked_add(number(&u["cached"]))
        .context("token overflow")?;
    let errors = events
        .iter()
        .rev()
        .filter(|e| e["kind"] == "llm/error" || e["kind"] == "provider/limited")
        .take(3)
        .map(|e| redact(clip(string(&e["error"]), 500)))
        .collect::<Vec<_>>();
    let models = events
        .iter()
        .filter(|e| e["kind"] == "agent/end")
        .map(|e| format!("{}/{}", string(&e["runtime"]), string(&e["model"])))
        .collect::<BTreeSet<_>>();
    Ok(
        json!({"status":meta["status"],"usage_missing":missing,"usd_known":usd,"cost_usd":usd.then(||num(&u["cost_usd"])),"tokens":tokens,"processed_tokens":processed,"cached":number(&u["cached"]),"input_tokens":number(&u["input_tokens"]),"output_tokens":number(&u["output_tokens"]),"requests":u["requests"],"duration_s":round(elapsed.max(0.),6),"audit_rounds":meta["audit_rounds"],
        "tasks":work.len(),"attempts":work.iter().map(|t|number(&t["attempts"])).sum::<u64>(),
        "rejections":events.iter().filter(|e|e["kind"]=="review/verdict"&&e["passed"]==false).count(),
        "stalls":runs.iter().filter(|r|matches!(string(&r["status"]),"stalled"|"turn_limit"|"error"|"refused")).count(),
        "models":models,"provider_errors":errors,"limited":events.iter().any(|e|e["kind"]=="provider/limited")}),
    )
}
fn agent_command(cfg: &Config, exe: &Path, home: &Path) -> Command {
    let rt = cfg.value("runtime");
    let mut cmd = process::command(cfg, rt, exe, home);
    if cfg.value("provider") != "scripted" && rt == "native" {
        let mut keys = vec![
            "ANTHROPIC_API_KEY",
            "ANTHROPIC_AUTH_TOKEN",
            "ANTHROPIC_BASE_URL",
            "OPENAI_API_KEY",
        ];
        if let Some(k) = cfg["openai_compat"]["api_key_env"].as_str() {
            keys.push(k)
        }
        if let Some(providers) = cfg["providers"].as_object() {
            keys.extend(providers.values().filter_map(|v| v["api_key_env"].as_str()))
        }
        for key in keys {
            if !key.contains(['=', '\0'])
                && let Some(value) = std::env::var_os(key)
            {
                cmd.env(key, value);
            }
        }
    }
    cmd.env("ARTEL_HOME", home);
    cmd
}
pub struct Suite<'a> {
    pub cfg: &'a Config,
    pub tasks: &'a [Task],
    pub repeats: usize,
    pub parallel: usize,
    pub stop: &'a Stop,
}
impl Suite<'_> {
    pub fn pinned(&self) -> Result<Config> {
        let runtime = if self.cfg.value("provider") == "scripted" {
            "native"
        } else {
            match self.cfg.value("runtime") {
                "auto" | "" => routing::detect(self.cfg),
                rt => rt,
            }
        };
        ensure!(
            matches!(runtime, "native" | "codex" | "claude_code"),
            "no available runtime"
        );
        let mut c = self
            .cfg
            .override_with(json!({"runtime":runtime,"fallbacks":false,"failover":false}));
        let data = std::sync::Arc::make_mut(&mut c.data);
        for key in ["runtime_by_role", "provider_by_role"] {
            data[key] = json!({})
        }
        if matches!(runtime, "codex" | "claude_code")
            && let Some(exe) = routing::binary(self.cfg, runtime)
        {
            data[runtime]["binary"] = json!(exe)
        }
        Ok(c)
    }
    pub fn run(&self, program: &Program, out: &Path, label: &str) -> Result<Json> {
        self.run_metered(program, out, label, || Ok(None), |_, _| Ok(()))
    }
    pub(super) fn run_metered(
        &self,
        program: &Program,
        out: &Path,
        label: &str,
        before: impl Fn() -> Result<Option<f64>> + Sync,
        after: impl Fn(&str, &Json) -> Result<()> + Sync,
    ) -> Result<Json> {
        ensure!(
            (1..=1000).contains(&self.repeats) && !self.tasks.is_empty(),
            "invalid repetition count or empty suite"
        );
        ensure!(
            !out.try_exists()?,
            "refusing to mix two suites in one directory"
        );
        let cfg = self.pinned()?;
        if cfg.value("provider") != "scripted" {
            ensure!(
                crate::sandbox::backend(&cfg, true)?.exe.is_some()
                    && cfg["sandbox"]["gates"] == true,
                "Live measurements need an active sandbox for agents and checks"
            );
        }
        private_dir(out)?;
        let out = out.canonicalize()?;
        let mut jobs = vec![];
        for n in 0..self.repeats {
            for task in self.tasks {
                jobs.push((task, n))
            }
        }
        ensure!(
            workspace::digest(&program.binary)? == program.hash,
            "executable changed"
        );
        let rows = parallel_map(&jobs, self.parallel, |_, (task, n)| {
            self.stop.check()?;
            let iter = if self.repeats == 1 {
                out.clone()
            } else {
                out.join(format!("r{n}"))
            };
            private_dir(&iter)?;
            let home = beneath(&iter, task.id())?;
            fs::create_dir(&home)?;
            let scoped;
            let trial = if let Some(left) = before()? {
                scoped =
                    cfg.override_with(json!({"budgets":{"max_cost_usd":left,"max_parallel":1}}));
                &scoped
            } else {
                &cfg
            };
            let mut row = self.measure(trial, program, task, &home)?;
            row["task_hash"] = json!(task.hash);
            row["repeat"] = json!(n);
            write_json(&home.join("measurement.json"), &row)?;
            after(&format!("{label}/r{n}/{}", task.id()), &row)?;
            Ok(row)
        })?;
        for task in self.tasks {
            task.unchanged()?
        }
        ensure!(
            workspace::digest(&program.binary)? == program.hash,
            "executable changed during measurement"
        );
        let mut suite = json!({"protocol":"native-1","label":label,"code":program.code,"commit":program.commit,"binary_sha256":program.hash,"ts":now(),"repeats":self.repeats,"runtime":cfg["runtime"],"parallel":self.parallel,
            "synthetic":cfg["provider"]=="scripted","mode_hash":integrity::digest(json!(["native-1",self.parallel,*cfg.data])),"config":{"provider":cfg["provider"],"runtime":cfg["runtime"],"models":cfg["models"]},
            "summary":integrity::summarize(&rows),"results":rows,"report":out.join("suite.json")});
        integrity::check(&suite)?;
        integrity::anchor(&cfg.home.join("evolution"), &mut suite)?;
        write_json(&out.join("suite.json"), &suite)?;
        Ok(suite)
    }
    fn measure(&self, cfg: &Config, program: &Program, task: &Task, home: &Path) -> Result<Json> {
        task.unchanged()?;
        let mut data = (*cfg.data).clone();
        let mut masks = strings(&data["sandbox"]["hidden"]);
        let internal = program.code.join("evals/tasks");
        if internal.is_dir() {
            masks.push(internal.to_string_lossy().into_owned())
        }
        for t in self.tasks {
            if !t.dir.starts_with(&internal) {
                masks.push(t.dir.to_string_lossy().into_owned());
            }
        }
        data["sandbox"]["hidden"] = json!(masks);
        let file = NamedTempFile::new_in(home)?;
        serde_json::to_writer(file.as_file(), &data)?;
        let mut cmd = agent_command(cfg, &program.binary, home);
        cmd.arg("--config")
            .arg(file.path())
            .args(["--json", "run", "--name", "trial"]);
        if let Some(seed) = task.seed()? {
            cmd.arg("--seed").arg(seed);
        }
        cmd.arg("--").arg(string(&task.spec["goal"]));
        let start = Instant::now();
        let output = process::capture(
            &mut cmd,
            None,
            Duration::from_secs(
                task.spec["timeout_s"]
                    .as_u64()
                    .unwrap_or(1800)
                    .clamp(1, 86400),
            ),
            self.stop,
            12000,
        )?;
        let elapsed = start.elapsed().as_secs_f64();
        drop(file);
        self.stop.check()?;
        let mut row = json!({"id":task.id(),"kind":task.spec["kind"],"exit":output.code,"wall_s":round(elapsed,6).max(0.000001),"timeout":output.timed_out,"usage_missing":1,"usd_known":false,"tokens":0,"input_tokens":0,"output_tokens":0,"cached":0,"processed_tokens":0,"checks":[],"pass":false,"partial":0.});
        if !output.success() {
            row["error"] = json!(redact(clip(&output.text(), 3000)))
        }
        let path = beneath(home, "projects/trial")?;
        if path.join("project.json").is_file() {
            let child = Config::at(home.to_owned(), None)?;
            let p = Project::at(&child, &path)?;
            ensure!(
                p.shared == path.join("shared"),
                "benchmark attempted to redirect outputs"
            );
            merge(&mut row, collect(&p)?);
            row["project"] = json!(path);
            if output.timed_out || !matches!(output.code, 0 | 2) {
                row["usage_missing"] = json!(number(&row["usage_missing"]) + 1)
            } else {
                task.unchanged()?;
                let checks = checks::validate(task, &p.shared, cfg, self.stop)?;
                let passed = checks.iter().filter(|r| r["exit"] == 0).count();
                let complete = output.success() && row["status"] == "done";
                row["checks"] = json!(checks);
                row["pass"] = json!(complete && passed == checks.len() && passed > 0);
                row["partial"] = json!(round(passed as f64 / checks.len().max(1) as f64, 6));
            }
        }
        Ok(row)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    fn tasks() -> PathBuf {
        Path::new(env!("CARGO_MANIFEST_DIR")).join("evals/tasks")
    }
    #[test]
    fn strategy_fixtures_exercise_both_routes() -> Result<()> {
        use crate::{adaptive, project::Create};
        let t = tempfile::tempdir()?;
        let dir = Path::new(env!("CARGO_MANIFEST_DIR")).join("bench/strategies");
        let cfg = Config::at(t.path().to_owned(), None)?;
        let tasks = load(&dir, &["rounding".into(), "ticket-import".into()])?;
        assert_eq!(tasks.len(), 2);
        for task in tasks {
            let seed = task.seed()?.unwrap();
            let mut p = Project::create(
                &cfg,
                string(&task.spec["goal"]),
                Create {
                    name: Some(task.id()),
                    seed: Some(&seed),
                    ..Default::default()
                },
            )?;
            assert!(adaptive::select(&p).is_none());
            p.config = p.config.override_with(json!({"roles":{"adaptive":true}}));
            let contract = adaptive::select(&p);
            if task.id() == "rounding" {
                let edit = contract.expect("rounding must exercise the single-worker route");
                assert_eq!(edit["target"], "amounts.rs");
                assert_eq!(edit["check"], "cargo test --locked");
                assert!(!adaptive::exact(&p.shared, &edit));
            } else {
                assert!(contract.is_none(), "multi-file work must use the full team");
            }
        }
        Ok(())
    }
    #[test]
    fn inputs_and_hidden_digests_are_checked() -> Result<()> {
        let t = tempfile::tempdir()?;
        let dir = t.path().join("bug");
        copy_tree(&tasks().join("fix-inventory"), &dir)?;
        let one = load(t.path(), &[])?;
        assert!(load(t.path(), &["no".into()]).is_err());
        assert!(load(t.path(), &["fix-inventory".into(), "fix-inventory".into()]).is_err());
        fs::write(dir.join("hidden/price.rs"), "// tampered")?;
        assert!(one[0].unchanged().is_err());
        let new = load(t.path(), &[])?;
        assert_ne!(new[0].hash, one[0].hash);
        fs::write(dir.join("seed/inventory.rs"), "// changed")?;
        assert!(new[0].unchanged().is_err());
        fs::write(
            dir.join("task.yaml"),
            "id: ../escape\ngoal: X\nhidden: [true]",
        )?;
        assert!(load(t.path(), &[]).is_err());
        Ok(())
    }
    #[test]
    fn usage_requires_paired_events_and_matches_charges() -> Result<()> {
        let start = json!({"kind":"agent/start","invocation_id":"f"});
        let usage = json!({"input_tokens":5,"cached":150,"output_tokens":8});
        let meta = json!({"usage":usage});
        let end = json!({"kind":"agent/end","invocation_id":"f","usage":usage,"usd_known":true});
        assert_eq!(
            usage_flags(&[start.clone(), end.clone()], &meta)?,
            (0, true)
        );
        for rows in [
            vec![],
            vec![start.clone()],
            vec![end.clone()],
            vec![start.clone(), end.clone(), end.clone()],
        ] {
            let (n, known) = usage_flags(&rows, &meta)?;
            assert!(n > 0 && !known)
        }
        assert!(usage_flags(&[start, end], &json!({"usage":{}}))?.0 > 0);
        Ok(())
    }
    #[test]
    fn deliberately_broken_rust_seeds_fail_and_corrections_pass() -> Result<()> {
        let t = tempfile::tempdir()?;
        let cfg = Config::at(t.path().join("home"), None)?
            .override_with(json!({"sandbox":{"mode":"off"}}));
        let all = load(&tasks(), &[])?;
        assert_eq!(all.len(), 7);
        let stop = Stop::default();
        for (id, edits) in [
            (
                "fix-inventory",
                vec![
                    ("inventory.rs", "qty - 1", "qty"),
                    ("inventory.rs", "*qty > 1", "*qty > 0"),
                ],
            ),
            (
                "multi-module-bugs",
                vec![
                    (
                        "billing/money.rs",
                        "((mills as f64 / 1000.) * 100.).round() as i64",
                        "(mills + mills.signum()*5)/10",
                    ),
                    (
                        "billing/money.rs",
                        "(kopecks * percent + 50) / 100",
                        "(kopecks * percent + 50 * kopecks.signum()) / 100",
                    ),
                    (
                        "billing/invoice.rs",
                        "money::tax(self.subtotal(), self.lines.first().map_or(0, |l| l.vat))",
                        "self.lines.iter().map(|l|money::tax(l.qty*l.price_kopecks,l.vat)).sum()",
                    ),
                    (
                        "billing/dates.rs",
                        "issued_utc.div_euclid",
                        "(issued_utc+10800).div_euclid",
                    ),
                ],
            ),
        ] {
            let task = all.iter().find(|it| it.id() == id).unwrap();
            let work = t.path().join(id);
            copy_tree(&task.seed()?.unwrap(), &work)?;
            let initial = checks::validate(task, &work, &cfg, &stop)?;
            assert!(
                !initial.is_empty() && initial.iter().all(|r| r["exit"] == 101),
                "{initial:?}"
            );
            for (file, from, to) in edits {
                let path = work.join(file);
                let source = fs::read_to_string(&path)?;
                ensure!(source.contains(from), "missing test fragment {from}");
                fs::write(&path, source.replace(from, to))?;
            }
            let fixed = checks::validate(task, &work, &cfg, &stop)?;
            assert!(fixed.iter().all(|r| r["exit"] == 0), "{fixed:?}");
            assert!(!work.join(".artel_eval").exists());
            assert!(fs::read_dir(&work)?.all(|e| {
                !e.unwrap()
                    .file_name()
                    .to_string_lossy()
                    .starts_with("checker-")
            }));
            fs::create_dir(work.join(".artel_eval"))?;
            assert!(
                checks::validate(task, &work, &cfg, &stop)?
                    .iter()
                    .all(|r| r["exit"] == -1)
            );
        }
        Ok(())
    }
}
