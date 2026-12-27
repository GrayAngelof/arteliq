//! Core shared by the CLI, local dashboard and agent runtimes.
pub mod config;
pub mod detector;
pub mod events;
pub mod util;
pub const VERSION: &str = env!("CARGO_PKG_VERSION");
pub type Json = serde_json::Value;
pub type Result<T, E = anyhow::Error> = std::result::Result<T, E>;
pub mod adaptive;
pub mod board;
pub mod budget;
pub mod policy;
pub mod process;
pub mod project;
pub mod routing;
pub mod sandbox;
pub mod workspace;
pub mod worktree;
