//! Core shared by the CLI, local dashboard and agent runtimes.
pub mod config;
pub mod detector;
pub mod events;
pub mod util;
pub const VERSION: &str = env!("CARGO_PKG_VERSION");
pub type Json = serde_json::Value;
pub type Result<T> = anyhow::Result<T>;
pub mod board;
pub mod project;
