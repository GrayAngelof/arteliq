//! One executable owns the CLI, local server, desktop launcher and private
//! protocol entry points used by Codex and Claude Code.
mod cli;
use arteliq::{
    Json, Result, agent, config::Config, embeddings, events::redact, mcp, process::Stop,
};
use clap::{Parser, Subcommand};
use std::{
    io::{Read, Write},
    path::PathBuf,
    process::ExitCode,
};
#[derive(Parser)]
#[command(name = "arteliq", version, about = "Local multi-agent project runner")]
struct Cli {
    /// Use this data directory instead of ARTEL_HOME or ~/.artel.
    #[arg(long, global = true)]
    home: Option<PathBuf>,
    /// Additional YAML configuration layered over ~/.artel/artel.yaml.
    #[arg(long, global = true)]
    config: Option<PathBuf>,
    /// Print machine-readable output.
    #[arg(long, global = true)]
    json: bool,
    #[command(subcommand)]
    command: Command,
}
#[derive(Subcommand)]
enum Command {
    #[command(flatten)]
    Core(Box<cli::Core>),
    #[command(name = "__mcp", hide = true)]
    Mcp { connection: PathBuf },
    #[command(name = "__policy", hide = true)]
    Policy { root: PathBuf },
    #[command(name = "__loopback", hide = true)]
    Loopback,
}
fn print_json(value: &Json) -> Result<()> {
    let mut out = std::io::stdout().lock();
    serde_json::to_writer_pretty(&mut out, value)?;
    writeln!(out)?;
    Ok(())
}
fn interrupts() -> Result<Stop> {
    let signal = Stop::default();
    let flag = signal.clone();
    ctrlc::set_handler(move || {
        if flag.cancelled() {
            std::process::exit(130)
        }
        flag.cancel()
    })?;
    Ok(signal)
}
fn start(cli: Cli) -> Result<u8> {
    let config = || match cli.home.as_ref() {
        None => Config::load(cli.config.as_deref()),
        Some(path) => {
            arteliq::util::private_dir(path)?;
            Config::at(path.canonicalize()?, cli.config.as_deref())
        }
    };
    match cli.command {
        Command::Mcp { connection } => mcp::proxy(&connection)?,
        Command::Policy { root } => {
            let input = serde_json::from_reader(std::io::stdin().lock().take(2_000_000))?;
            agent::hook(&config()?, &root, input)?;
        }
        Command::Loopback => match agent::loopback() {
            Ok(()) => println!("loopback-ok"),
            Err(e) if e.kind() == std::io::ErrorKind::PermissionDenied => {
                println!("loopback-denied")
            }
            Err(e) => return Err(e.into()),
        },
        Command::Core(cmd) => return cmd.execute(config()?, cli.json, cli.config.as_deref()),
    }
    Ok(0)
}
fn main() -> ExitCode {
    let mut args = std::env::args_os().skip(1);
    if args.next().is_some_and(|a| a == "--version" || a == "-V") && args.next().is_none() {
        let _ = writeln!(std::io::stdout().lock(), "arteliq {}", arteliq::VERSION);
        return ExitCode::SUCCESS;
    }
    let app = std::env::args_os().next().is_some_and(|v| {
        std::path::Path::new(&v).file_stem() == Some(std::ffi::OsStr::new("arteliq-app"))
    });
    let r = start(if app {
        Cli::parse_from(["arteliq", "app"])
    } else {
        Cli::parse()
    });
    embeddings::reset();
    match r {
        Ok(code) => ExitCode::from(code),
        Err(e) => {
            if e.downcast_ref::<std::io::Error>()
                .is_some_and(|e| e.kind() == std::io::ErrorKind::BrokenPipe)
            {
                return ExitCode::SUCCESS;
            }
            let detail = redact(&format!("{e:#}"));
            eprintln!("{detail}");
            ExitCode::from(if detail.contains("Проект уже выполняется") {
                3
            } else {
                2
            })
        }
    }
}
#[cfg(test)]
mod tests {
    #[test]
    fn command_definitions_are_unambiguous() {
        use clap::CommandFactory;
        super::Cli::command().debug_assert();
    }
}
