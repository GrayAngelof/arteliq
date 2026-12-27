use super::*;
use arteliq::roadmap::Roadmap;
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
    pub fn execute(self, _cfg: Config, as_json: bool) -> Result<u8> {
        match self {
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
