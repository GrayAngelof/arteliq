use super::*;
use arteliq::{
    evolve::{bench, integrity},
    roadmap::Roadmap,
};
#[derive(Args)]
pub struct Common {
    #[arg(long, default_value = ".")]
    repo: PathBuf,
    #[arg(long, value_delimiter = ',')]
    tasks: Vec<String>,
    #[arg(long)]
    tasks_dir: Option<PathBuf>,
    #[arg(long, default_value_t = 2)]
    parallel_bench: usize,
    #[arg(long,value_parser=["native","auto","claude_code","codex"])]
    runtime: Option<String>,
    #[arg(long)]
    provider: Option<String>,
}
impl Common {
    fn config(&self, cfg: Config) -> Config {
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
