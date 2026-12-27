use arteliq::{Result, agent, config::Config, mcp};
use clap::{Parser, Subcommand};
use std::{io::Read, path::PathBuf, process::ExitCode};
#[derive(Parser)]
#[command(name = "arteliq", version, about = "Local multi-agent project runner")]
struct Cli {
    #[arg(long, global = true)]
    config: Option<PathBuf>,
    #[command(subcommand)]
    command: Command,
}
#[derive(Subcommand)]
enum Command {
    #[command(name = "__mcp", hide = true)]
    Mcp { connection: PathBuf },
    #[command(name = "__policy", hide = true)]
    Policy { root: PathBuf },
    #[command(name = "__loopback", hide = true)]
    Loopback,
}
fn start(cli: Cli) -> Result<()> {
    match cli.command {
        Command::Mcp { connection } => mcp::proxy(&connection),
        Command::Policy { root } => {
            let c = Config::load(cli.config.as_deref())?;
            let input = serde_json::from_reader(std::io::stdin().lock().take(2_000_000))?;
            agent::hook(&c, &root, input)
        }
        Command::Loopback => {
            agent::loopback()?;
            println!("loopback-ok");
            Ok(())
        }
    }
}
fn main() -> ExitCode {
    match start(Cli::parse()) {
        Ok(()) => ExitCode::SUCCESS,
        Err(e) => {
            eprintln!("{}", arteliq::events::redact(&format!("{e:#}")));
            ExitCode::from(2)
        }
    }
}
