use super::*;
use arteliq::{
    evolve::{bench, integrity},
    roadmap::Roadmap,
};
#[derive(Args)]
pub struct Common {
    #[arg(long, default_value = ".")]
    pub(super) repo: PathBuf,
    #[arg(long, value_delimiter = ',')]
    pub(super) tasks: Vec<String>,
    #[arg(long)]
    pub(super) tasks_dir: Option<PathBuf>,
    #[arg(long, default_value_t = 2)]
    pub(super) parallel_bench: usize,
    #[arg(long,value_parser=["native","auto","claude_code","codex"])]
    runtime: Option<String>,
    #[arg(long)]
    provider: Option<String>,
}
impl Common {
    pub(super) fn config(&self, cfg: Config) -> Config {
        Options {
            runtime: self.runtime.clone(),
            provider: self.provider.clone(),
            ..Default::default()
        }
        .apply(cfg)
    }
    fn tasks(&self) -> Result<Vec<bench::Task>> {
        bench::load(
            &self
                .tasks_dir
                .clone()
                .unwrap_or_else(|| self.repo.join("evals/tasks")),
            &self.tasks,
        )
    }
}
use clap::ValueEnum;
#[derive(Clone, Copy, ValueEnum)]
pub enum RoadmapView {
    Status,
    Next,
    Study,
    Render,
    Html,
}
#[derive(Subcommand)]
pub enum Research {
    /// Compare changes in isolated branches. Only measured improvements may advance HEAD.
    Evolve(Box<super::experiment::Experiment>),
    /// Inspect another harness as a read-only reference and extend the roadmap.
    Absorb {
        #[command(flatten)]
        common: Common,
        source: Option<String>,
        #[arg(long, default_value = "")]
        focus: String,
        #[arg(long, default_value_t = 3)]
        top: usize,
        #[arg(long)]
        run: bool,
    },
    /// Show the local experiment ledger and current generation.
    Evolution {
        #[command(flatten)]
        common: Common,
    },
    /// Diagnose Rust build health, project events and an optional benchmark.
    Doctor {
        #[arg(long, default_value = ".")]
        repo: PathBuf,
        #[arg(long)]
        code: Option<PathBuf>,
        #[arg(long)]
        home: Option<PathBuf>,
        #[arg(long)]
        bench: Option<PathBuf>,
        #[arg(long)]
        no_tests: bool,
        /// Save the machine-readable report to a file.
        #[arg(long)]
        out: Option<PathBuf>,
        #[arg(hide = true)]
        json_path: Option<PathBuf>,
    },
    /// Measure a Rust checkout or executable with post-run hidden checks.
    Bench {
        #[command(flatten)]
        common: Common,
        #[arg(long)]
        code: Option<PathBuf>,
        #[arg(long, default_value = "manual")]
        label: String,
        #[arg(long, default_value_t = 1)]
        repeats: usize,
    },
    /// Preview a rotation of Codex, team and adaptive strategies. --run uses a subscription.
    CompareStrategies {
        task: String,
        #[arg(long, default_value = "bench/strategies")]
        tasks_dir: PathBuf,
        #[arg(long)]
        model: String,
        #[arg(long, default_value = "medium")]
        effort: String,
        /// Scoring ceiling for input (excluding cache reads) plus output.
        #[arg(long)]
        tokens: u64,
        #[arg(long, default_value_t = 1)]
        repeats: usize,
        #[arg(long)]
        out: Option<PathBuf>,
        #[arg(long, requires = "out")]
        run: bool,
    },
    /// Validate and compare two saved suite.json reports without invoking models.
    Compare {
        baseline: PathBuf,
        candidate: PathBuf,
    },
    /// Inspect the plan, select eligible items or render its documentation.
    Roadmap {
        #[arg(value_enum, default_value = "status")]
        action: RoadmapView,
        #[arg(long, default_value = ".")]
        repo: PathBuf,
        #[arg(short, default_value_t = 5)]
        n: usize,
        #[arg(long)]
        wave: Option<u64>,
        #[arg(long,value_parser=["evolve","design"],default_value="evolve")]
        mode: String,
        #[arg(long)]
        check: bool,
    },
}
impl Research {
    pub fn execute(self, cfg: Config, as_json: bool) -> Result<u8> {
        match self {
            Self::Evolve(opts) => opts.execute(cfg)?,
            Self::Absorb {
                common,
                source,
                focus,
                top,
                run,
            } => super::experiment::absorb(cfg, common, source.as_deref(), &focus, top, run)?,
            Self::Evolution { common } => {
                let store = arteliq::evolve::store::Store::open(&cfg, &common.repo)?;
                if as_json {
                    print_json(&json!({"state":store.state()?,"ledger":store.ledger()?}))?
                } else {
                    let state = store.state()?;
                    println!(
                        "{}   generation {}",
                        string(&state["main"]),
                        state["generation"]
                    );
                    for row in store.ledger()? {
                        println!(
                            "{}   {}   {}   {}",
                            string(&row["kind"]),
                            string(&row["branch"]),
                            string(&row["status"]),
                            string(&row["reason"])
                        )
                    }
                }
            }
            Self::Doctor {
                repo,
                code,
                home,
                bench,
                no_tests,
                out,
                json_path,
            } => {
                use arteliq::evolve::diagnose;
                anyhow::ensure!(json_path.is_none() || as_json, "use --out to save a report");
                let home = home.unwrap_or(cfg.home);
                anyhow::ensure!(home.is_dir(), "home is not a directory");
                let suite = bench.as_deref().map(read_json).transpose()?;
                if let Some(v) = &suite {
                    integrity::check(v)?
                }
                let health = if no_tests {
                    None
                } else {
                    Some(diagnose::health(
                        code.as_deref().unwrap_or(&repo),
                        &interrupts()?,
                    )?)
                };
                let report =
                    diagnose::report(health.as_ref(), diagnose::profile(&home)?, suite.as_ref());
                if let Some(path) = out.or(json_path) {
                    write_json(&path, &report)?
                }
                if as_json {
                    print_json(&report)?
                } else {
                    print!("{}", diagnose::markdown(&report)?)
                }
                if health.is_some_and(|h| h["ok"] != true) {
                    return Ok(1);
                }
            }
            Self::CompareStrategies {
                task,
                tasks_dir,
                model,
                effort,
                tokens,
                repeats,
                out,
                run,
            } => {
                let tasks = bench::load(&tasks_dir, &[task])?;
                let cmp = bench::strategies::Comparison {
                    task: &tasks[0],
                    model: &model,
                    effort: &effort,
                    tokens,
                    repeats,
                };
                let report = if run {
                    cmp.execute(
                        &cfg,
                        out.as_deref().context("--out required")?,
                        &interrupts()?,
                    )?
                } else {
                    cmp.preview()?
                };
                print_json(&report)?
            }
            Self::Compare {
                baseline,
                candidate,
            } => print_json(&integrity::compare(
                &read_json(&baseline)?,
                &read_json(&candidate)?,
            )?)?,
            Self::Bench {
                common,
                code,
                label,
                repeats,
            } => {
                let cfg = common.config(cfg);
                let tasks = common.tasks()?;
                let stop = interrupts()?;
                let stage = cfg.home.join("bench");
                let program =
                    bench::Program::build(code.as_deref().unwrap_or(&common.repo), &stage, &stop)?;
                let dir = stage.join(format!(
                    "{}-{}-{}",
                    slug(&label, 40),
                    now() as u64,
                    &uid()[..8]
                ));
                let suite = bench::Suite {
                    cfg: &cfg,
                    tasks: &tasks,
                    repeats,
                    parallel: common.parallel_bench,
                    stop: &stop,
                }
                .run(&program, &dir, &label)?;
                if as_json {
                    print_json(&suite)?
                } else {
                    for row in array(&suite["results"]) {
                        let status = if flag(&row["pass"]) { "PASS" } else { "FAIL" };
                        println!(
                            "{status} {:<20} {:.2}s  {} tokens  {} cached",
                            string(&row["id"]),
                            row["wall_s"].as_f64().unwrap_or_default(),
                            row["tokens"],
                            row["cached"]
                        );
                    }
                    print_json(&suite["summary"])?;
                    println!("{}", string(&suite["report"]));
                }
                if number(&suite["summary"]["usage_missing"]) > 0 {
                    return Ok(2);
                }
            }
            Self::Roadmap {
                action,
                repo,
                n,
                wave,
                mode,
                check,
            } => {
                let rm = Roadmap::load(&repo)?;
                let v = match action {
                    RoadmapView::Render | RoadmapView::Html => {
                        json!({"path":rm.render(matches!(action,RoadmapView::Html),check)?,"checked":check})
                    }
                    RoadmapView::Study => json!(rm.study(n)?),
                    RoadmapView::Next => json!(rm.next(n, wave, &mode, &[])),
                    RoadmapView::Status => rm.summary(),
                };
                if as_json || !v.is_array() {
                    print_json(&v)?
                } else {
                    for row in array(&v) {
                        let name = row["id"].as_str().unwrap_or_else(|| string(&row["repo"]));
                        let title = row["title"]
                            .as_str()
                            .unwrap_or_else(|| string(&row["description"]));
                        println!("{name}   {title}");
                    }
                }
            }
        }
        Ok(0)
    }
}
