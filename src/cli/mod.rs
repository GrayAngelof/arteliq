mod evolve;
mod experiment;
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
    #[command(flatten)]
    Research(Box<evolve::Research>),
    /// Install and manage native tool plugins. Installation alone does not run code.
    Plugins {
        #[arg(default_value="list",value_parser=["list","install","show","enable","disable","remove","update"])]
        action: String,
        target: Option<String>,
        #[arg(short = 'y', long)]
        yes: bool,
        #[arg(long)]
        enable: bool,
    },
    /// Install this executable for the current user. Projects stay in ARTEL_HOME.
    Install {
        #[arg(long, alias = "dir")]
        bin_dir: Option<PathBuf>,
        /// Enable a per-user dashboard service on login.
        #[arg(long)]
        service: bool,
        /// Register the service for the next login only.
        #[arg(long, conflicts_with = "open")]
        no_start: bool,
        /// Launch the installed dashboard in a browser.
        #[arg(long)]
        open: bool,
        /// Also install the external Codex CLI.
        #[arg(long)]
        with_codex: bool,
        /// Also install the external Claude Code CLI.
        #[arg(long)]
        with_claude: bool,
        #[arg(long)]
        port: Option<u16>,
        #[arg(long)]
        shortcut: bool,
        #[arg(long)]
        force: bool,
    },
    /// Check for a verified GitHub release, update, or restore the previous binary.
    Update {
        #[arg(long, conflicts_with = "rollback")]
        check: bool,
        #[arg(long)]
        rollback: bool,
    },
    /// Reinstall this version from a verified GitHub binary, keeping all data.
    Reinstall {
        #[arg(short = 'y', long)]
        yes: bool,
        #[arg(long)]
        force: bool,
    },
    /// Open the native dashboard in its own browser window.
    App {
        #[arg(long)]
        port: Option<u16>,
        #[arg(long)]
        print: bool,
        #[arg(long)]
        no_start: bool,
        #[arg(long)]
        no_open: bool,
        #[arg(long, conflicts_with = "remove_shortcut")]
        install_shortcut: bool,
        #[arg(long)]
        remove_shortcut: bool,
    },
    /// Pair the owner's Telegram account or run a standalone bot.
    Telegram {
        #[arg(default_value="run",value_parser=["run","pair"])]
        action: String,
    },
    /// Start a project result, check its status, stop it or open its folder.
    Result {
        #[arg(value_parser=["run","open","status","stop"])]
        action: String,
        project: String,
    },
    /// List failure reports, inspect the redacted Markdown or send one to GitHub.
    Report {
        #[arg(default_value="list",value_parser=["list","show","send"])]
        action: String,
        id: Option<String>,
        #[arg(short = 'n', default_value_t = 20)]
        limit: usize,
    },
    /// Explain a failure using local rules or a connected diagnostic model.
    Why {
        problem: Option<String>,
        #[arg(long)]
        project: Option<String>,
        #[arg(long)]
        task: Option<String>,
        #[arg(long)]
        no_model: bool,
    },
    /// Manage executables used in task checks.
    Tools {
        #[arg(default_value="list",value_parser=["list","install","remove"])]
        action: String,
        name: Option<String>,
    },
    /// Connect agent clients, select models or route specific roles.
    Providers {
        #[arg(default_value="status",value_parser=["status","use","model","models","install","uninstall","test-search","login","logout","disable","enable","unlimit"])]
        action: String,
        #[arg(default_value = "codex")]
        name: String,
        value: Option<String>,
        #[arg(long)]
        role: Option<String>,
        #[arg(long)]
        effort: Option<String>,
    },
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
    pub fn execute(
        self,
        cfg: Config,
        as_json: bool,
        config: Option<&std::path::Path>,
    ) -> Result<u8> {
        match self {
            Self::Research(cmd) => return cmd.execute(cfg, as_json),
            Self::Plugins {
                action,
                target,
                yes,
                enable,
            } => {
                use arteliq::extensions::packages;
                let name = target.as_deref().unwrap_or("");
                let mut info = packages::action(
                    &cfg,
                    name,
                    if action == "enable" { "show" } else { &action },
                )?;
                if action == "enable" || action == "install" && enable {
                    eprintln!("{}", serde_json::to_string_pretty(&info)?);
                    if !yes {
                        eprint!(
                            "Включить доверенный плагин с правами текущего пользователя? [y/N] "
                        );
                        let mut line = String::new();
                        std::io::stdin().read_line(&mut line)?;
                        if !matches!(
                            line.trim().to_lowercase().as_str(),
                            "yes" | "y" | "д" | "да"
                        ) {
                            return Ok(1);
                        }
                    }
                    let id = if action == "install" {
                        string(&info["name"])
                    } else {
                        name
                    };
                    info = packages::action(&cfg, id, "enable")?;
                }
                print_json(&info)?;
            }
            Self::Install {
                service,
                no_start,
                open,
                with_codex,
                with_claude,
                bin_dir,
                port,
                shortcut,
                force,
            } => {
                let mut info =
                    arteliq::update::install(&cfg, bin_dir.as_deref(), port, shortcut, force)?;
                let exe = std::path::Path::new(string(&info["path"])).to_owned();
                let port = port.unwrap_or_else(|| cfg.port());
                for (request, name) in [(with_codex, "codex"), (with_claude, "claude")] {
                    if request {
                        info[name] =
                            arteliq::providers::install(&cfg, name, &|msg| eprintln!("{msg}"))?;
                    }
                }
                if service {
                    info["service"] = json!(arteliq::desktop::service::register(
                        &cfg, &exe, port, !no_start
                    )?);
                }
                if open {
                    let mut cmd = std::process::Command::new(&exe);
                    cmd.env("ARTEL_HOME", &cfg.home)
                        .args(["app", "--port", &port.to_string()]);
                    if let Some(path) = config {
                        cmd.arg("--config").arg(path);
                    }
                    if service {
                        cmd.arg("--no-start");
                    }
                    arteliq::process::run(&mut cmd, 30)?.checked()?;
                }
                print_json(&info)?;
            }
            Self::Update { check, rollback } => {
                use arteliq::update::{self, Action};
                if check {
                    let r = update::check(&cfg);
                    print_json(&r)?;
                    return Ok(u8::from(r["fetch_error"].is_string()));
                }
                print_json(&update::apply(
                    &cfg,
                    if rollback {
                        Action::Rollback
                    } else {
                        Action::Update
                    },
                )?)?;
            }
            Self::Reinstall { yes, force } => {
                use arteliq::update::{self, Action};
                if !yes {
                    eprint!(
                        "Переустановить Arteliq {} с сохранением данных? [y/N] ",
                        arteliq::VERSION
                    );
                    let mut line = String::new();
                    std::io::stdin().read_line(&mut line)?;
                    if !matches!(
                        line.trim().to_lowercase().as_str(),
                        "yes" | "y" | "да" | "д"
                    ) {
                        return Ok(1);
                    }
                }
                if force {
                    print_json(&update::install(&cfg, None, None, false, true)?)?
                } else {
                    print_json(&update::apply(&cfg, Action::Reinstall)?)?
                }
            }
            Self::App {
                port,
                print,
                no_start,
                no_open,
                install_shortcut,
                remove_shortcut,
            } => {
                use arteliq::desktop;
                let port = port.unwrap_or_else(|| cfg.port());
                if install_shortcut || remove_shortcut {
                    let path = desktop::shortcut::install(
                        &std::env::current_exe()?,
                        port,
                        remove_shortcut,
                        &cfg.home,
                    )?;
                    if as_json {
                        print_json(&json!({"path":path,"removed":remove_shortcut}))?
                    } else {
                        println!("{}", path.display())
                    }
                    return Ok(0);
                }
                let url = format!("http://127.0.0.1:{port}/");
                let started = !print && !no_start && desktop::ensure_server(&cfg, port, config)?;
                if !print && !no_open {
                    desktop::open(&cfg, port)?
                }
                if as_json {
                    print_json(&json!({"url":url,"started":started}))?
                } else {
                    println!("{url}")
                }
            }
            Self::Telegram { action } => {
                if action == "pair" {
                    let code = arteliq::telegram::new_code(&cfg)?;
                    if as_json {
                        print_json(&json!({"code":code,"expires_in":900}))?
                    } else {
                        println!(
                            "В личном чате с ботом отправьте /pair {code}. Код действует 15 минут."
                        )
                    }
                } else {
                    let r = arteliq::runner::Runner::new(cfg, interrupts()?);
                    let result = arteliq::telegram::run(r.clone());
                    r.close();
                    result?;
                }
            }
            Self::Result { action, project } => {
                use arteliq::result_run as preview;
                let p = Project::open(&cfg, &project)?;
                let results = preview::Results::default();
                match action.as_str() {
                    "status" => print_json(&preview::status(&p)?)?,
                    "open" => print_json(
                        &json!({"path":p.shared,"opened":preview::open_folder(&p.shared)?}),
                    )?,
                    "stop" => print_json(&json!({"stopped":results.stop(&p)?}))?,
                    _ => {
                        let stop = interrupts()?;
                        let command = preview::display_spec(&preview::spec(&p)?);
                        let info = results.start(&p, Some(&command))?;
                        if as_json {
                            print_json(&info)?
                        } else {
                            println!(
                                "Открыть {}  ({})",
                                string(&info["url"]),
                                string(&info["state"])
                            );
                            if !flag(&info["running"]) {
                                eprintln!("{}", string(&info["log"]))
                            } else {
                                println!("Ctrl+C для остановки");
                            }
                        }
                        if !flag(&info["running"]) {
                            return Ok(1);
                        }
                        let res = (|| -> Result<()> {
                            while !stop.cancelled() && flag(&preview::status(&p)?["running"]) {
                                std::thread::sleep(Duration::from_millis(250));
                            }
                            Ok(())
                        })();
                        results.close();
                        res?;
                    }
                }
            }
            Self::Report { action, id, limit } => {
                use arteliq::reports;
                let id = id.as_deref().unwrap_or("");
                match action.as_str() {
                    "show" => {
                        let r = reports::get(&cfg, id)?;
                        if as_json {
                            print_json(&r)?
                        } else {
                            println!("{}", string(&r["markdown"]));
                        }
                    }
                    "send" => print_json(&reports::send(&cfg, id)?)?,
                    _ => {
                        let rows = reports::load(&cfg, limit)?;
                        if as_json {
                            print_json(&json!(rows))?
                        } else {
                            for r in rows {
                                println!(
                                    "{}  {}  {}",
                                    string(&r["id"]),
                                    string(&r["kind"]),
                                    string(&r["title"])
                                )
                            }
                        }
                    }
                }
            }
            Self::Why {
                problem,
                project,
                task,
                no_model,
            } => {
                use arteliq::doctor;
                let p = project
                    .as_deref()
                    .map(|s| Project::open(&cfg, s))
                    .transpose()?;
                let m = p
                    .as_ref()
                    .map(Project::meta)
                    .transpose()?
                    .unwrap_or_default();
                let r = doctor::diagnose(
                    &cfg,
                    doctor::Request {
                        problem: problem
                            .as_deref()
                            .unwrap_or_else(|| string(&m["blocked_reason"])),
                        project: p.as_ref(),
                        task: task.as_deref().unwrap_or(""),
                        exclude: "",
                        model: !no_model,
                    },
                    &interrupts()?,
                )?;
                if as_json {
                    print_json(&r)?
                } else {
                    println!("{}", doctor::format_report(&r));
                }
            }
            Self::Tools { action, name } => {
                use arteliq::provision;
                let name = name.as_deref().unwrap_or("");
                let result = match action.as_str() {
                    "install" => {
                        json!({"ok":true,"path":provision::ensure_tool(&cfg,name,"Requested by owner",None,&interrupts()?)?})
                    }
                    "remove" => provision::remove(&cfg, name, &interrupts()?)?,
                    _ => provision::installed(&cfg)?,
                };
                print_json(&result)?;
            }
            Self::Providers {
                action,
                name,
                value,
                role,
                effort,
            } => {
                return providers(
                    &cfg,
                    &action,
                    &name,
                    value.as_deref(),
                    role.as_deref(),
                    effort.as_deref(),
                    as_json,
                );
            }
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

fn providers(
    cfg: &Config,
    action: &str,
    name: &str,
    value: Option<&str>,
    role: Option<&str>,
    effort: Option<&str>,
    as_json: bool,
) -> Result<u8> {
    use anyhow::ensure;
    use arteliq::{providers as prov, routing, timezone};
    let rt = if name == "claude" {
        "claude_code"
    } else {
        name
    };
    let mut out = match action {
        "install" => prov::install(cfg, if rt == "claude_code" { "claude" } else { rt }, &|s| {
            eprintln!("{s}")
        })?,
        "uninstall" => prov::uninstall(cfg, if rt == "claude_code" { "claude" } else { rt })?,
        "test-search" => prov::test_search(cfg),
        "login" => {
            let status = prov::login_command(cfg, rt)?.status()?;
            return Ok(if status.success() { 0 } else { 1 });
        }
        "logout" => prov::logout(cfg, rt)?,
        "unlimit" => {
            routing::clear(cfg, Some(rt))?;
            json!({"ok":true,"limited":routing::limits(cfg)})
        }
        "models" => {
            let models = routing::catalog(cfg, rt);
            if as_json {
                print_json(&models)?
            } else {
                for m in array(&models) {
                    println!(
                        "{} {:<27} {:<32} {}",
                        if m["id"] == cfg[rt]["model"] {
                            "*"
                        } else {
                            " "
                        },
                        string(&m["id"]),
                        string(&m["name"]),
                        strings(&m["efforts"]).join(", ")
                    );
                }
                if array(&models).is_empty() {
                    println!("Каталог моделей недоступен.");
                }
            }
            return Ok(u8::from(array(&models).is_empty()));
        }
        "status" => prov::overview(cfg),
        _ => {
            let mut data = json!({});
            match action {
                "model" => {
                    ensure!(matches!(rt, "claude_code" | "codex"), "Unknown client");
                    if value.is_some() || effort.is_none() {
                        data["models"][rt] = json!(value.unwrap_or_default());
                    }
                    if let Some(s) = effort {
                        data["efforts"][rt] = json!(s);
                    }
                }
                "use" => {
                    if let Some(role) = role {
                        ensure!(routing::ROLES.contains(&role), "Unknown role");
                        let mut map = cfg["runtime_by_role"].clone();
                        if rt == "default" {
                            map.as_object_mut()
                                .context("Invalid runtime overrides")?
                                .remove(role);
                        } else {
                            map[role] = json!(rt);
                        }
                        data["runtime_by_role"] = map;
                    } else {
                        data["runtime"] = json!(rt);
                    }
                }
                "enable" | "disable" => {
                    ensure!(routing::ORDER.contains(&rt), "Unknown runtime");
                    let mut disabled = strings(&cfg["disabled_runtimes"]);
                    disabled.retain(|s| s != rt);
                    if action == "disable" {
                        disabled.push(rt.into());
                    }
                    data["disabled_runtimes"] = json!(disabled);
                }
                _ => unreachable!(),
            }
            let c = cfg.save(prov::route_patch(cfg, &data)?)?;
            prov::routing(&c)
        }
    };
    if !as_json && action == "status" {
        println!(
            "Arteliq {}   ·   {}",
            arteliq::VERSION,
            string(&out["timezone"]["effective"])
        );
        for (key, label) in [("codex", "Codex"), ("claude_code", "Claude Code")] {
            let s = &out[key];
            println!(
                "{label:<17} {:<35} {}",
                string(&s["detail"]),
                string(&s["version"])
            );
        }
        for key in array(&out["keys"]) {
            println!(
                "{:<17} {:<35} {}",
                string(&key["label"]),
                if flag(&key["set"]) {
                    "задан"
                } else {
                    "не задан"
                },
                string(&key["env"])
            );
        }
        println!("Изоляция         {}", string(&out["sandbox"]["message"]));
        println!("Эмбеддинги       {}", string(&out["embeddings"]["active"]));
        out = out["routing"].clone();
    }
    let code = u8::from(out["ok"] == false);
    if as_json || !out["runtime"].is_string() {
        print_json(&out)?
    } else {
        println!(
            "Исполнитель      {}   (auto → {})",
            string(&out["runtime"]),
            string(&out["auto_resolves_to"])
        );
        for rt in ["claude_code", "codex"] {
            println!(
                "{rt:<17} {}  {}",
                string(&out["models"][rt]),
                string(&out["efforts"][rt])
            );
        }
        if let Some(map) = out["runtime_by_role"].as_object() {
            for (role, rt) in map {
                println!("{role:<17} {}", string(rt));
            }
        }
        if let Some(map) = out["limited"].as_object() {
            for (rt, time) in map {
                println!(
                    "Лимит {rt} до {}",
                    timezone::fmt(cfg, time.as_f64().unwrap_or_default(), "%Y-%m-%d %H:%M %Z")
                );
            }
        }
        if !array(&out["disabled_runtimes"]).is_empty() {
            println!(
                "Отключены        {}",
                strings(&out["disabled_runtimes"]).join(", ")
            );
        }
    }
    Ok(code)
}
