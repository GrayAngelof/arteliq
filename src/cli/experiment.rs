use super::evolve::Common;
use super::*;
use arteliq::evolve::{engine, research, store::Store};
#[derive(Args)]
pub struct Experiment {
    #[command(flatten)]
    common: Common,
    #[arg(long, default_value_t = 1)]
    generations: usize,
    #[arg(long)]
    supervise: bool,
    #[arg(long, default_value_t = 2)]
    candidates: usize,
    #[arg(long, default_value_t = 2)]
    parallel_candidates: usize,
    #[arg(long, default_value_t = 1)]
    repeats: usize,
    #[arg(long, value_delimiter = ',')]
    screen_tasks: Vec<String>,
    #[arg(long)]
    finalists: Option<usize>,
    /// Stop admitting calls after this reported USD amount. Requires price reports.
    #[arg(long)]
    budget: Option<f64>,
    #[arg(long)]
    no_stack: bool,
    #[arg(long)]
    roadmap: Option<usize>,
    #[arg(long)]
    wave: Option<u64>,
    #[arg(long, value_delimiter = ',')]
    items: Vec<String>,
    #[arg(long)]
    cycle: Option<usize>,
    #[arg(long, default_value_t = 1)]
    study: usize,
    #[arg(long,conflicts_with_all=["cycle","dry_run","reopen"])]
    resume: bool,
    #[arg(long,requires="reason",conflicts_with_all=["cycle","dry_run"])]
    reopen: Option<u64>,
    #[arg(long)]
    reason: Option<String>,
    #[arg(long)]
    no_wait: bool,
    #[arg(long, value_delimiter = ',')]
    runtimes: Vec<String>,
    #[arg(long, default_value_t = 2)]
    repairs: usize,
    /// Validate inputs and show selected items. No model calls or Git changes.
    #[arg(long)]
    dry_run: bool,
}
impl Common {
    fn options(&self) -> engine::Options {
        engine::Options {
            parallel_bench: self.parallel_bench,
            tasks: self.tasks.clone(),
            tasks_dir: self.tasks_dir.clone(),
            ..Default::default()
        }
    }
}
fn one(
    store: &Store,
    opts: engine::Options,
    mut resume: bool,
    wait: bool,
    stop: &arteliq::process::Stop,
) -> Result<Json> {
    loop {
        stop.check()?;
        match engine::generation(store, opts.clone(), resume, stop) {
            Ok(v) => return Ok(v),
            Err(e) if wait && !stop.cancelled() => {
                let state = store.state()?;
                let Some(until) = state["pending"]["retry_at"].as_f64() else {
                    return Err(e);
                };
                if until <= now() || state["pending"]["phase"] != "paused" {
                    return Err(e);
                }
                eprintln!(
                    "{} · next attempt in {:.0}s",
                    crate::redact(&e.to_string()),
                    until - now()
                );
                while now() < until {
                    stop.sleep(Duration::from_secs_f64((until - now()).clamp(0.05, 30.)))?
                }
                resume = true;
            }
            Err(e) => return Err(e),
        }
    }
}
impl Experiment {
    pub fn execute(self, cfg: Config) -> Result<()> {
        let cfg = self.common.config(cfg);
        let store = Store::open(&cfg, &self.common.repo)?;
        if let Some(n) = self.reopen {
            return print_json(&engine::reopen(
                &store,
                n,
                self.reason.as_deref().unwrap_or(""),
            )?);
        }
        let opts = engine::Options {
            candidates: self.candidates,
            parallel_candidates: self.parallel_candidates,
            screen_tasks: self.screen_tasks,
            finalists: self.finalists,
            budget: self.budget,
            stack: !self.no_stack,
            roadmap: self.roadmap.or(self.cycle.map(|_| 2)),
            wave: self.wave,
            items: self.items,
            runtimes: self.runtimes,
            repairs: self.repairs,
            repeats: self.repeats,
            supervise: self.supervise,
            ..self.common.options()
        };
        opts.validate()?;
        if self.cycle.is_some() && self.study > 0 {
            anyhow::ensure!(
                opts.budget.is_none(),
                "research runs are separate from a generation budget; run absorb separately before a budgeted evolve"
            );
        }
        if self.dry_run {
            return print_json(&engine::dry_run(&store, &opts)?);
        }
        let rounds = self.cycle.unwrap_or(self.generations);
        anyhow::ensure!(
            (1..=1000).contains(&rounds) && self.study <= 100,
            "invalid number of rounds or donors"
        );
        let stop = interrupts()?;
        let mut results = Vec::new();
        for i in 0..rounds {
            let mut studied = vec![];
            if self.cycle.is_some() {
                for h in Roadmap::load(&store.repo)?.study(self.study)? {
                    stop.check()?;
                    let s = string(&h["repo"]);
                    match research::absorb(&store, Some(s), "", 3, &stop) {
                        Ok(v) => studied.push(v),
                        Err(e) => {
                            stop.check()?;
                            studied.push(store.record(
                                "absorb_error",
                                json!({"source":s,"reason":clip(&e.to_string(),400)}),
                            )?);
                        }
                    }
                }
            }
            let mut result = one(
                &store,
                opts.clone(),
                self.resume && i == 0,
                !self.no_wait,
                &stop,
            )?;
            if self.cycle.is_some() {
                result["studied"] = json!(studied)
            }
            let empty = result["generation"].is_null();
            results.push(result);
            if empty && self.cycle.is_none() {
                break;
            }
        }
        print_json(&if results.len() == 1 {
            results.remove(0)
        } else {
            json!(results)
        })
    }
}
use arteliq::roadmap::Roadmap;
pub fn absorb(
    cfg: Config,
    common: Common,
    source: Option<&str>,
    focus: &str,
    top: usize,
    run: bool,
) -> Result<()> {
    let cfg = common.config(cfg);
    let store = Store::open(&cfg, &common.repo)?;
    let stop = interrupts()?;
    let mut out = research::absorb(&store, source, focus, top, &stop)?;
    if run {
        let rm = Roadmap::load(&store.repo)?;
        let ids = strings(&out["roadmap_added"])
            .into_iter()
            .filter(|id| rm.get(id).is_ok_and(|v| v["mode"] == "evolve"))
            .collect::<Vec<_>>();
        if !ids.is_empty() {
            out["generation"] = one(
                &store,
                engine::Options {
                    items: ids,
                    ..common.options()
                },
                false,
                false,
                &stop,
            )?;
        }
    }
    print_json(&out)
}
