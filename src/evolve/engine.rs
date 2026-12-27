//! Recoverable experiments. A checkpoint contains references to immutable
//! commits, protocol inputs and paths to local evidence, never model secrets.
use super::*;
use crate::{
    events, manager,
    project::{Create, Project},
    roadmap::Roadmap,
    routing,
};
use bench::{Suite, Task};
use serde::{Deserialize, Serialize};
use std::sync::Mutex;
use store::Store;
mod candidates;
mod measure;
mod select;
mod supervise;
pub use supervise::background;

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(default)]
pub struct Options {
    pub candidates: usize,
    pub parallel_candidates: usize,
    pub parallel_bench: usize,
    pub repeats: usize,
    pub screen_tasks: Vec<String>,
    pub finalists: Option<usize>,
    pub budget: Option<f64>,
    pub stack: bool,
    pub roadmap: Option<usize>,
    pub wave: Option<u64>,
    pub items: Vec<String>,
    pub tasks: Vec<String>,
    pub tasks_dir: Option<PathBuf>,
    pub runtimes: Vec<String>,
    pub repairs: usize,
    pub supervise: bool,
}
impl Default for Options {
    fn default() -> Self {
        Self {
            candidates: 2,
            parallel_candidates: 2,
            parallel_bench: 2,
            repeats: 1,
            screen_tasks: vec![],
            finalists: None,
            budget: None,
            stack: true,
            roadmap: None,
            wave: None,
            items: vec![],
            tasks: vec![],
            tasks_dir: None,
            runtimes: vec![],
            repairs: 2,
            supervise: false,
        }
    }
}
impl Options {
    pub fn validate(&self) -> Result<()> {
        ensure!(
            (1..=100).contains(&self.candidates)
                && self.roadmap.is_none_or(|n| (1..=100).contains(&n))
                && self.items.len() <= 100
                && self.repairs <= 5,
            "expected 1..100 candidates and at most 5 repairs"
        );
        ensure!(
            (1..=64).contains(&self.parallel_candidates)
                && (1..=64).contains(&self.parallel_bench)
                && (1..=1000).contains(&self.repeats),
            "invalid parallelism or repetitions"
        );
        ensure!(
            self.budget.is_none_or(|v| v.is_finite() && v > 0.),
            "USD budget must be finite and positive"
        );
        ensure!(self.finalists != Some(0), "finalists must be positive");
        for xs in [&self.screen_tasks, &self.items, &self.runtimes, &self.tasks] {
            ensure!(
                xs.len() == xs.iter().collect::<BTreeSet<_>>().len(),
                "duplicate selection"
            );
        }
        ensure!(
            self.runtimes
                .iter()
                .all(|s| matches!(s.as_str(), "codex" | "native" | "claude_code")),
            "invalid runtime"
        );
        Ok(())
    }
    fn choose(&self, store: &Store, stop: &Stop) -> Result<Option<Vec<Json>>> {
        if self.roadmap.is_none() && self.items.is_empty() {
            return Ok(None);
        }
        let rm = Roadmap::load(&store.repo)?;
        let rows = if self.items.is_empty() {
            rm.next(self.roadmap.unwrap_or(2), self.wave, "evolve", &[])
        } else {
            let mut rows = vec![];
            for id in &self.items {
                let it = rm.get(id)?;
                ensure!(
                    it["mode"] == "evolve"
                        && matches!(string(&it["status"]), "planned" | "partial")
                        && rm.ready(it),
                    "item {id} is not ready for automatic work"
                );
                rows.push(it.clone())
            }
            rows
        };
        let mut selected = vec![];
        for it in rows {
            stop.check()?;
            if store.cfg["provider"] == "scripted" {
                selected.push(json!({"item":it["id"],"title":it["title"],"plan":it["plan"],"files":it["target"],"expected":it["acceptance"]}))
            } else {
                selected.push(research::item(store, &it, stop)?);
            }
        }
        Ok(Some(selected))
    }
}
struct Session<'a> {
    store: &'a Store,
    stop: &'a Stop,
    opts: Options,
    dir: PathBuf,
    generation_id: u64,
    attempt: u64,
    base: String,
    main: String,
    policy: policy::Policy,
    tasks: Vec<Task>,
    mode: String,
    state: Mutex<Json>,
    baseline: Mutex<()>,
}
fn config_hash(cfg: &Config) -> String {
    let mut data = (*cfg.data).clone();
    if let Some(e) = data["evolve"].as_object_mut() {
        e.shift_remove("auto_resume");
    }
    integrity::digest(data)
}
fn generation_dir(store: &Store, n: u64) -> Result<PathBuf> {
    beneath(&store.dir, format!("generations/{n:06}"))
}
fn get_tasks(store: &Store, opts: &Options) -> Result<Vec<Task>> {
    let tasks = bench::load(
        &opts
            .tasks_dir
            .clone()
            .unwrap_or_else(|| store.repo.join("evals/tasks")),
        &opts.tasks,
    )?;
    ensure!(
        opts.screen_tasks
            .iter()
            .all(|id| tasks.iter().any(|t| t.id() == id)),
        "screen tasks must be part of the full suite"
    );
    Ok(tasks)
}
fn inputs(tasks: &[Task]) -> Json {
    json!(
        tasks
            .iter()
            .map(|t| (t.id(), &t.hash))
            .collect::<BTreeMap<_, _>>()
    )
}
fn normalize(cfg: &Config, mut opts: Options) -> Result<Options> {
    if let Some(path) = opts.tasks_dir.as_mut() {
        *path = path.canonicalize()?
    }
    if opts.runtimes.is_empty() {
        opts.runtimes = strings(&cfg["evolve"]["runtimes"])
    }
    if cfg["provider"] == "scripted" {
        opts.runtimes = vec!["native".into()]
    }
    if opts.runtimes.is_empty() {
        let rt = match cfg.value("runtime") {
            "auto" | "" => routing::detect(cfg),
            s => s,
        };
        opts.runtimes.push(rt.into());
    }
    opts.validate()?;
    if opts.budget.is_some() {
        ensure!(
            opts.runtimes.iter().all(|rt| rt == "claude_code"),
            "selected runtime does not report USD reliably; set a token budget in config"
        );
        opts.parallel_candidates = 1;
        opts.parallel_bench = 1;
    }
    Ok(opts)
}
pub fn dry_run(store: &Store, opts: &Options) -> Result<Json> {
    opts.validate()?;
    let tasks = get_tasks(store, opts)?;
    let mut rows = vec![];
    if opts.roadmap.is_some() || !opts.items.is_empty() {
        let rm = Roadmap::load(&store.repo)?;
        if opts.items.is_empty() {
            rows = rm.next(opts.roadmap.unwrap_or_default(), opts.wave, "evolve", &[])
        } else {
            for id in &opts.items {
                rows.push(rm.get(id)?.clone());
            }
        }
    }
    Ok(
        json!({"dry_run":true,"base":store::current(&store.repo)?,"main":store::branch(&store.repo)?,"inputs":inputs(&tasks),"options":opts,"roadmap":rows,"mode_hash":config_hash(&store.cfg)}),
    )
}
pub fn reopen(store: &Store, generation: u64, reason: &str) -> Result<Json> {
    ensure!(
        !reason.trim().is_empty(),
        "--reason is required for reopening measurements"
    );
    let _lease = store.claim()?;
    let mut state = store.state()?;
    ensure!(
        state["pending"].is_null() && state["running"].is_null(),
        "another experiment is pending"
    );
    let dir = generation_dir(store, generation)?;
    let plan = read_json(&beneath(&dir, "plan.json")?)?;
    let result = read_json(&beneath(&dir, "result.json")?)?;
    ensure!(
        result["merged"] == false && !array(&result["candidates"]).is_empty(),
        "cannot reopen merged or empty generation"
    );
    ensure!(
        plan["champ"] == store::current(&store.repo)?
            && plan["main"] == store::branch(&store.repo)?,
        "base checkout changed"
    );
    let attempt = number(&result["attempt"]) + 1;
    state["pending"] =
        json!({"generation":generation,"attempt":attempt,"phase":"reopened","auto":false});
    store.save(&state)?;
    store.record(
        "voided",
        json!({"generation":generation,"reason":clip(reason,500),"attempt":attempt}),
    )
}
impl Session<'_> {
    fn path(&self, s: &str) -> Result<PathBuf> {
        beneath(&self.dir, s)
    }
    fn phase(&self, name: &str) -> Result<()> {
        self.stop.check()?;
        let mut state = self
            .state
            .lock()
            .map_err(|_| anyhow::anyhow!("experiment lock"))?;
        state["phase"] = json!(name);
        state["pending"]["phase"] = json!(name);
        state["pending"]["updated"] = json!(now());
        self.store.save(&state)
    }
    fn record(&self, kind: &str, mut r: Json) -> Result<Json> {
        r["generation"] = json!(self.generation_id);
        r["attempt"] = json!(self.attempt);
        self.store.record(kind, r)
    }
    fn pause(&self, err: &anyhow::Error) -> Result<()> {
        let mut state = self
            .state
            .lock()
            .map_err(|_| anyhow::anyhow!("experiment lock"))?;
        let msg = events::redact(clip(&format!("{err:#}"), 800));
        let step = if self.stop.cancelled() {
            "stopped"
        } else {
            "paused"
        };
        let until = self.retry_at();
        state["phase"] = json!(step);
        state["pending"]["phase"] = json!(step);
        state["pending"]["reason"] = json!(msg);
        state["pending"]["retry_at"] = json!(until);
        state["pending"]["auto"] =
            json!(self.opts.supervise && until.is_some() && !self.stop.cancelled());
        self.store.save(&state)?;
        self.record(step, json!({"reason":msg,"retry_at":until}))?;
        Ok(())
    }
}

fn finish(store: &Store, mut state: Json, result: Json) -> Result<Json> {
    let g = number(&result["generation"]);
    let a = number(&result["attempt"]);
    let dir = generation_dir(store, g)?;
    write_json(&beneath(&dir, "result.json")?, &result)?;
    write_json(&beneath(&dir, format!("attempt-{a}/result.json"))?, &result)?;
    if !store
        .ledger()?
        .iter()
        .any(|row| row["kind"] == "generation" && row["generation"] == g && row["attempt"] == a)
    {
        store.record("generation", result.clone())?;
    }
    state
        .as_object_mut()
        .context("invalid state")?
        .shift_remove("pending");
    state["phase"] = json!("done");
    state["champion"] = result["champion"].clone();
    state["updated"] = json!(now());
    store.save(&state)?;
    Ok(result)
}
pub fn generation(store: &Store, provided: Options, resume: bool, stop: &Stop) -> Result<Json> {
    let _lease = store.claim()?;
    let mut state = store.state()?;
    ensure!(
        state["running"].is_null(),
        "cannot continue an incomplete legacy experiment with a different protocol"
    );
    store::clean(&store.repo)?;
    let base = store::current(&store.repo)?;
    let main = store::branch(&store.repo)?;
    let mode = config_hash(&store.cfg);
    let generation_id = if resume {
        ensure!(
            state["pending"]["generation"].is_u64(),
            "no pending native generation"
        );
        number(&state["pending"]["generation"])
    } else {
        ensure!(
            state["pending"].is_null(),
            "another experiment is pending; resume it first"
        );
        number(&state["generation"])
            .checked_add(1)
            .context("generation overflow")?
    };
    let attempt = if resume {
        number(&state["pending"]["attempt"])
    } else {
        0
    };
    let root = generation_dir(store, generation_id)?;
    let plan_path = beneath(&root, "plan.json")?;
    let dir = beneath(&root, format!("attempt-{attempt}"))?;
    let mut plan = if resume {
        read_json(&plan_path)?
    } else {
        json!({})
    };
    if resume {
        ensure!(plan["main"] == main, "checkout branch changed while paused");
        let pending = beneath(&dir, "adoption.json")?;
        if pending.is_file() {
            let result = read_json(&pending)?;
            if result["champion"] == base {
                return finish(store, state, result);
            }
        }
        ensure!(plan["champ"] == base, "checkout advanced while paused");
        ensure!(
            plan["mode_hash"] == mode,
            "configuration changed; restore the original configuration before resuming"
        );
    }
    let opts: Options = if resume {
        serde_json::from_value(plan["options"].clone())?
    } else {
        normalize(&store.cfg, provided)?
    };
    opts.validate()?;
    let tasks = get_tasks(store, &opts)?;
    let settings = &store.cfg["evolve"];
    let policy: policy::Policy = serde_json::from_value(if settings["policy"].is_object() {
        settings["policy"].clone()
    } else {
        settings.clone()
    })?;
    policy.validate()?;
    if resume {
        ensure!(
            inputs(&tasks) == plan["inputs"],
            "evaluation fixtures changed during pause"
        );
        store.record(
            "resume",
            json!({"generation":generation_id,"attempt":attempt}),
        )?;
    } else {
        let items = opts.choose(store, stop)?;
        if items.as_ref().is_some_and(Vec::is_empty) {
            return Ok(json!({"roadmap":[],"reason":"no open evolve items","merged":false}));
        }
        plan = json!({"version":"native-1","generation":generation_id,"main":main,"champ":base,"options":opts,"mode_hash":mode,"inputs":inputs(&tasks),"hypotheses":items,"provider":store.cfg["provider"],"runtime":store.cfg["runtime"]});
        private_dir(&root)?;
        write_json(&plan_path, &plan)?;
        state["generation"] = json!(generation_id);
        state["main"] = json!(main);
        state["protocol"] = json!("native-1");
        if let Some(rows) = items {
            store.record("roadmap_pick",json!({"generation":generation_id,"items":rows.iter().map(|v|&v["item"]).collect::<Vec<_>>()}))?;
        }
    }
    private_dir(&dir)?;
    state["pending"] = json!({"generation":generation_id,"attempt":attempt,"phase":"preparing","since":now(),"auto":store.cfg["evolve"]["auto_resume"]!=false});
    store.save(&state)?;
    let session = Session {
        store,
        opts,
        stop,
        dir,
        generation_id,
        attempt,
        base,
        main,
        policy,
        tasks,
        mode,
        state: Mutex::new(state),
        baseline: Mutex::new(()),
    };
    let run = session.run(&mut plan, &plan_path);
    match run {
        Ok(result) => finish(
            store,
            session
                .state
                .into_inner()
                .map_err(|_| anyhow::anyhow!("experiment lock"))?,
            result,
        ),
        Err(e) => {
            session.pause(&e)?;
            Err(e)
        }
    }
}
impl Session<'_> {
    fn run(&self, plan: &mut Json, plan_path: &Path) -> Result<Json> {
        self.phase("baseline")?;
        let baseline = self.with_runtime(|cfg| self.base_suite(cfg))?;
        if !plan["hypotheses"].is_array() {
            self.phase("diagnosis")?;
            let prof = diagnose::profile(&self.store.cfg.home.join("projects"))?;
            let report = diagnose::report(None, prof, Some(&baseline));
            let md = diagnose::markdown(&report)?;
            atomic(
                &self
                    .store
                    .dir
                    .join(format!("gen{:06}-diagnosis.md", self.generation_id)),
                md.as_bytes(),
            )?;
            self.phase("hypotheses")?;
            let (rows, charge) = self.with_runtime(|cfg| {
                research::propose(self.store, cfg, &report, self.opts.candidates, self.stop)
            })?;
            self.bill("proposals", &charge)?;
            plan["hypotheses"] = json!(rows);
            write_json(plan_path, plan)?;
        }
        self.phase("implementation")?;
        let jobs = array(&plan["hypotheses"]);
        let candidates = parallel_map(jobs, self.opts.parallel_candidates, |i, h| {
            self.candidate(i, h)
        })?;
        self.select(candidates)
    }
}
