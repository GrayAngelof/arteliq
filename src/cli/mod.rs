use super::{Config, Json, Result, interrupts, print_json};
use anyhow::Context;
use arteliq::{
    acceptance, analytics, manager,
    project::{self, Create, Project},
    refine,
    skills::Library,
    util::*,
};
use clap::{Args, Subcommand};
use serde_json::json;
use std::{path::PathBuf, time::Duration};
#[derive(Args, Default)]
pub struct Options {
    /// Provider name from config. "scripted" is local and needs no login.
    #[arg(long)]
    provider: Option<String>,
    #[arg(long,value_parser=["auto","native","codex","claude_code"])]
    runtime: Option<String>,
    #[arg(long)]
    model: Option<String>,
    #[arg(long,value_parser=clap::value_parser!(u64).range(1..=128))]
    parallel: Option<u64>,
    #[arg(long)]
    max_tokens_total: Option<u64>,
    #[arg(long)]
    worktrees: bool,
    #[arg(long)]
    adaptive: bool,
}
impl Options {
    fn apply(self, cfg: Config) -> Config {
        let mut m = json!({});
        if let Some(v) = self.provider {
            m["provider"] = json!(v)
        }
        if let Some(v) = self.runtime {
            m["runtime"] = json!(v)
        }
        if let Some(v) = self.model {
            m["models"]["default"] = json!(v)
        }
        if let Some(v) = self.parallel {
            m["budgets"]["max_parallel"] = json!(v)
        }
        if let Some(v) = self.max_tokens_total {
            m["budgets"]["max_total_tokens"] = json!(v)
        }
        if self.worktrees {
            m["isolation"]["worktrees"] = json!(true)
        }
        if self.adaptive {
            m["roles"]["adaptive"] = json!(true)
        }
        cfg.override_with(m)
    }
}
#[derive(Subcommand)]
pub enum Core {
    /// Serve the embedded dashboard, or manage its remote access token.
    Web {
        #[arg(value_parser=["token"])]
        action: Option<String>,
        #[arg(long, requires = "action")]
        new: bool,
        #[arg(long)]
        port: Option<u16>,
        #[arg(long)]
        host: Option<String>,
        #[arg(long)]
        remote: bool,
        #[arg(long)]
        provider: Option<String>,
    },
    /// Create a project, run its tasks and review the deliverables.
    Run {
        goal: String,
        #[arg(long)]
        name: Option<String>,
        /// Existing deliverables directory. Changes apply in place.
        #[arg(long, conflicts_with = "seed")]
        workdir: Option<PathBuf>,
        /// Copy starting files into a new, private work directory.
        #[arg(long)]
        seed: Option<PathBuf>,
        /// Read-only reference directory. May be repeated.
        #[arg(long = "ref")]
        refs: Vec<PathBuf>,
        #[arg(long)]
        web: bool,
        #[arg(long)]
        port: Option<u16>,
        #[command(flatten)]
        opts: Options,
    },
    /// Continue an existing project after a pause or interruption.
    Resume {
        project: String,
        #[command(flatten)]
        opts: Options,
    },
    /// List projects or print a project's board.
    Status { project: Option<String> },
    /// Show selected events in sequence order.
    Log {
        project: String,
        #[arg(long, short)]
        follow: bool,
        #[arg(long, value_delimiter = ',')]
        kinds: Vec<String>,
    },
    /// Answer a task or add guidance to the history.
    Comment {
        project: String,
        task: String,
        text: String,
    },
    /// Calculate metrics from the complete event journal.
    Metrics {
        project: String,
        #[arg(long,value_parser=["S","L"])]
        scenario: Option<String>,
    },
    /// Run a scenario or verify completed work independently.
    Acceptance {
        #[command(subcommand)]
        action: Acceptance,
    },
    /// Manage skill documents and inspect their revision history.
    Skills {
        #[arg(value_parser=["list","view","import","curate","pin","unpin","ledger","rollback","restore"])]
        action: String,
        arg: Option<String>,
        #[arg(long,value_parser=["builtin","trusted","community"])]
        trust: Option<String>,
        #[arg(long, default_value = "*")]
        include: String,
        #[arg(long)]
        force: bool,
    },
    /// Inspect or roll back local prompt changes.
    Refine {
        #[arg(value_parser=["history","rollback"])]
        action: String,
        project: String,
        edit: Option<String>,
    },
}
#[derive(Subcommand)]
pub enum Acceptance {
    Run {
        #[arg(value_parser=["S","L"])]
        target: String,
        #[arg(long)]
        name: Option<String>,
        #[command(flatten)]
        opts: Options,
    },
    Verify {
        target: String,
        #[command(flatten)]
        opts: Options,
    },
}
fn board(p: &Project, as_json: bool) -> Result<()> {
    let m = p.meta()?;
    if as_json {
        return print_json(
            &json!({"slug":p.slug,"status":m["status"],"meta":m,"board":p.board.snapshot()?,"deliverables":p.shared,"project":p.root}),
        );
    }
    let usage = &m["usage"];
    println!(
        "Arteliq {}  {}  [{}]  {}",
        arteliq::VERSION,
        string(&m["name"]),
        string(&m["status"]),
        p.slug
    );
    println!(
        "  tokens in/out/cached {}/{}/{}  requests {}  audits {}",
        number(&usage["input_tokens"]),
        number(&usage["output_tokens"]),
        number(&usage["cached"]),
        number(&usage["requests"]),
        number(&m["audit_rounds"])
    );
    for w in p.personas()? {
        println!("  @{} — {}", w.name, w.role);
    }
    for t in p.board.list()? {
        let badge = if flag(&t["needs_human"]) {
            " [needs human]"
        } else {
            ""
        };
        println!(
            "  {:<10} {}  {:<12} {}{badge}  (attempts {})",
            string(&t["status"]),
            string(&t["id"]),
            t["assignee"].as_str().unwrap_or("-"),
            string(&t["title"]),
            number(&t["attempts"])
        );
    }
    if let Some(s) = m["blocked_reason"].as_str() {
        println!("{s}");
    }
    Ok(())
}
fn run(p: &Project, resume: bool, as_json: bool) -> Result<u8> {
    let stop = interrupts()?;
    let status = if resume {
        manager::resume(p, &stop, "cli")?
    } else {
        manager::run(p, &stop)?
    };
    if stop.cancelled() {
        p.log.emit("owner/stop", json!({"via":"cli"}))?;
    }
    board(p, as_json)?;
    if !as_json {
        println!(
            "\nproject: {}\ndeliverables: {}\nstatus: {status}",
            p.root.display(),
            p.shared.display()
        );
    }
    Ok(if status == "done" { 0 } else { 2 })
}

fn metrics(p: &Project, target: Option<&str>, as_json: bool) -> Result<()> {
    let meta = p.meta()?;
    let r = acceptance::report(p, target.or_else(|| meta["acceptance"].as_str()))?;
    if as_json {
        return print_json(&r);
    }
    let m = &r["metrics"];
    for (k, label, threshold) in [
        ("duration_h", "Длительность, ч", "hours_min"),
        ("ended", "Итоговый статус", ""),
        ("stopped_by_limit", "Остановка по лимиту", "no_limit_stop"),
        ("limit_waits", "Ожидания лимита", ""),
        (
            "expensive_token_share",
            "Доля дорогих токенов",
            "expensive_token_share_max",
        ),
        (
            "expensive_call_share",
            "Доля дорогих вызовов",
            "expensive_call_share_max",
        ),
        ("tokens_total", "Токенов всего", ""),
        ("cached_tokens", "Прочитано из кэша", ""),
        ("usage_missing_runs", "Запусков без отчёта о расходе", ""),
        ("tasks_done", "Принято задач", ""),
        ("tokens_per_accepted", "Токенов на принятую задачу", ""),
        ("success_rate", "Доля принятых задач", ""),
        ("steps", "Вызовов агентов", ""),
        ("owner_asks", "Запросов человеку", ""),
        (
            "owner_interventions",
            "Вмешательств",
            "owner_interventions_max",
        ),
        ("autonomy_share", "Автономность", "autonomy_min"),
        ("cost_usd", "Зарегистрированные расходы, USD", ""),
    ] {
        let value = match &m[k] {
            Json::Null => "нет данных".to_string(),
            Json::Bool(v) => if *v { "да" } else { "нет" }.to_string(),
            n if k.ends_with("_share") || k == "success_rate" => {
                format!("{:.1}%", 100. * n.as_f64().unwrap_or_default())
            }
            v => display(v).into_owned(),
        };
        let c = &r["check"][threshold];
        let mark = if c.is_object() {
            format!(
                "  {} (порог {})",
                match c["ok"].as_bool() {
                    Some(true) => "✓",
                    Some(false) => "✗",
                    None => "·",
                },
                c["limit"]
            )
        } else {
            String::new()
        };
        println!("{label:<36} {value}{mark}");
    }
    if flag(&m["tokens_incomplete"]) {
        println!("Часть запусков не сообщила расход. Итог по токенам неполный.");
    }
    if let Some(runtimes) = m["tokens_by_runtime"].as_object() {
        for (rt, n) in runtimes {
            println!("Токенов, {rt:<27} {n}");
        }
    }
    if let Some(v) = m["verdict"].as_object() {
        println!(
            "Независимая проверка ({})  {}",
            string(&v["runtime"]),
            string(&v["summary"])
        );
    }
    Ok(())
}
impl Core {
    pub fn execute(self, cfg: Config, as_json: bool) -> Result<u8> {
        match self {
            Self::Web {
                action,
                new,
                port,
                host,
                remote,
                provider,
            } => {
                if action.is_some() {
                    let auth = arteliq::web::auth::Auth::new(&cfg);
                    if new {
                        let token = auth.initialize(true)?.context("Token not created")?;
                        if as_json {
                            print_json(&json!({"token":token}))?
                        } else {
                            println!(
                                "Новый токен доступа показывается один раз. Прежние сеансы закрыты.\n{token}"
                            );
                        }
                    } else if as_json {
                        print_json(&json!({"has_token":auth.has_token()}))?
                    } else {
                        println!(
                            "{}  Выпустить новый и закрыть сеансы — arteliq web token --new",
                            if auth.has_token() {
                                "Токен выпущен, сохранён только хеш."
                            } else {
                                "Токена ещё нет."
                            }
                        );
                    }
                } else {
                    let cfg = if let Some(provider) = provider {
                        cfg.override_with(json!({"provider":provider}))
                    } else {
                        cfg
                    };
                    arteliq::web::serve(cfg, host.as_deref(), port, remote, interrupts()?)?;
                }
            }
            Self::Run {
                goal,
                name,
                workdir,
                refs,
                web,
                port,
                seed,
                opts,
            } => {
                let p = Project::create(
                    &opts.apply(cfg),
                    &goal,
                    Create {
                        name: name.as_deref(),
                        workdir: workdir.as_deref(),
                        seed: seed.as_deref(),
                        refs: &refs,
                    },
                )?;
                if !web {
                    return run(&p, false, as_json);
                }
                let shutdown = arteliq::process::Stop::default();
                let server = arteliq::web::Server::bind(
                    p.config.clone(),
                    None,
                    port.unwrap_or_else(|| p.config.port()),
                    false,
                    shutdown.clone(),
                )?;
                eprintln!("Arteliq http://{}/", server.address());
                let handle = std::thread::spawn(move || server.serve());
                let result = run(&p, false, as_json);
                shutdown.cancel();
                handle
                    .join()
                    .map_err(|_| anyhow::anyhow!("Server exited unexpectedly"))??;
                return result;
            }
            Self::Resume { project, opts } => {
                return run(&Project::open(&opts.apply(cfg), &project)?, true, as_json);
            }
            Self::Status { project: Some(s) } => board(&Project::open(&cfg, &s)?, as_json)?,
            Self::Status { project: None } => {
                let rows = project::list(&cfg)?;
                if as_json {
                    print_json(&json!(rows))?
                } else {
                    for m in rows {
                        println!(
                            "{:<42} {:<15} {}",
                            string(&m["slug"]),
                            string(&m["status"]),
                            clip(string(&m["name"]), 60)
                        );
                    }
                }
            }
            Self::Log {
                project,
                follow,
                kinds,
            } => {
                let p = Project::open(&cfg, &project)?;
                let stop = interrupts()?;
                let wanted = kinds.iter().map(String::as_str).collect::<Vec<_>>();
                let mut after = 0;
                loop {
                    let seq = p.log.seq()?;
                    if seq > after {
                        let events = p.log.read(after, usize::MAX, &wanted)?;
                        for ev in events {
                            after = after.max(number(&ev["seq"]));
                            if as_json {
                                println!("{ev}");
                            } else {
                                println!(
                                    "#{}  {:<23} {}",
                                    after,
                                    string(&ev["kind"]),
                                    analytics::summary(&ev)
                                );
                            }
                        }
                        after = after.max(seq);
                    }
                    if !follow || stop.sleep(Duration::from_millis(350)).is_err() {
                        break;
                    }
                }
            }
            Self::Comment {
                project,
                task,
                text,
            } => {
                let t = manager::human_comment(&Project::open(&cfg, &project)?, &task, &text)?;
                if as_json {
                    print_json(&t)?
                } else {
                    println!("{task} is now {}", string(&t["status"]));
                }
            }
            Self::Metrics { project, scenario } => metrics(
                &Project::open(&cfg, &project)?,
                scenario.as_deref(),
                as_json,
            )?,
            Self::Acceptance { action } => match action {
                Acceptance::Verify { target, opts } => {
                    let v = acceptance::verify(
                        &Project::open(&opts.apply(cfg), &target)?,
                        &interrupts()?,
                    )?;
                    print_json(&v)?;
                    if v.get("error").is_some() {
                        return Ok(2);
                    }
                }
                Acceptance::Run { target, name, opts } => {
                    let goal = acceptance::scenario(&target)?;
                    let p = Project::create(
                        &opts.apply(cfg),
                        string(&goal["idea"]),
                        Create {
                            name: name.as_deref(),
                            ..Default::default()
                        },
                    )?;
                    p.set(json!({"acceptance":target}))?;
                    let status = manager::run(&p, &interrupts()?)?;
                    if !as_json {
                        println!("Проект {}   {status}\n", p.slug);
                    }
                    metrics(&p, Some(&target), as_json)?;
                    if status != "done" {
                        return Ok(2);
                    }
                }
            },
            Self::Skills {
                action,
                arg,
                trust,
                include,
                force,
            } => {
                let library = Library::open(&cfg)?;
                let required = || {
                    arg.as_deref()
                        .context("Specify a skill name, source or revision ID")
                };
                let value = match action.as_str() {
                    "list" => {
                        let items = library.list(arg.as_deref().unwrap_or_default())?;
                        if !as_json {
                            for s in items {
                                println!(
                                    "{:<36} {:<18} {:<10} {:<10} {}",
                                    string(&s["name"]),
                                    string(&s["category"]),
                                    string(&s["origin"]),
                                    string(&s["state"]),
                                    clip(string(&s["description"]), 72)
                                );
                            }
                            return Ok(0);
                        }
                        json!(items)
                    }
                    "view" => json!(library.view(required()?, "")?),
                    "import" => library.import(
                        &cfg,
                        required()?,
                        trust.as_deref(),
                        &include,
                        force,
                        None,
                    )?,
                    "curate" => json!(library.curate(&cfg, now())?),
                    "pin" | "unpin" => {
                        library.pin(required()?, action == "pin")?;
                        json!({"skill":arg,"pinned":action=="pin"})
                    }
                    "ledger" => json!(library.ledger(arg.as_deref())?),
                    "rollback" => json!(library.rollback(required()?)?),
                    "restore" => {
                        library.change("user", &json!({"action":"restore","name":required()?}))?
                    }
                    _ => unreachable!(),
                };
                if !as_json && value.is_string() {
                    println!("{}", string(&value));
                } else {
                    print_json(&value)?;
                }
            }
            Self::Refine {
                action,
                project,
                edit,
            } => {
                let p = Project::open(&cfg, &project)?;
                if action == "history" {
                    print_json(&json!(refine::history(&p)?))?
                } else {
                    print_json(&refine::rollback(
                        &p,
                        edit.as_deref().context("Missing edit ID")?,
                    )?)?;
                }
            }
        }
        Ok(0)
    }
}
