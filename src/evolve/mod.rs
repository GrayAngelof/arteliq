//! Measured changes in disposable worktrees. The running binary owns the
//! protocol, reference measurements, hidden checks and selection policy.
pub mod bench;
pub mod engine;
pub mod integrity;
use crate::{
    config::Config,
    process::{self, Stop},
};
use std::{
    process::Command,
    time::{Duration, Instant},
};
pub mod policy;
use crate::{Json, Result, util::*};
use anyhow::{Context, bail, ensure};
use serde_json::json;
use std::{
    collections::{BTreeMap, BTreeSet},
    fs,
    path::{Path, PathBuf},
};
fn num(value: &Json) -> f64 {
    value.as_f64().unwrap_or_default()
}
fn round(v: f64, n: i32) -> f64 {
    let r = 10_f64.powi(n);
    (v * r).round_ties_even() / r
}

fn parallel_map<T: Sync, U: Send>(
    jobs: &[T],
    limit: usize,
    op: impl Fn(usize, &T) -> Result<U> + Sync,
) -> Result<Vec<U>> {
    use std::sync::atomic::{AtomicUsize, Ordering};
    ensure!((1..=64).contains(&limit), "parallelism must be 1..64");
    let next = AtomicUsize::new(0);
    std::thread::scope(|scope| {
        let mut handles = Vec::new();
        for _ in 0..limit.min(jobs.len()) {
            handles.push(scope.spawn(|| {
                let mut rows = Vec::new();
                loop {
                    let i = next.fetch_add(1, Ordering::Relaxed);
                    let Some(job) = jobs.get(i) else { break };
                    rows.push((i, op(i, job)));
                }
                rows
            }));
        }
        let mut all = vec![];
        for handle in handles {
            all.extend(
                handle
                    .join()
                    .map_err(|_| anyhow::anyhow!("experiment worker panicked"))?,
            );
        }
        all.sort_by_key(|(i, _)| *i);
        all.into_iter().map(|(_, v)| v).collect()
    })
}
pub fn git(repo: &Path, args: &[&str]) -> Result<String> {
    let mut cmd = Command::new("git");
    cmd.current_dir(repo)
        .args([
            "-c",
            "core.hooksPath=/dev/null",
            "-c",
            "commit.gpgsign=false",
            "-c",
            "core.fsmonitor=false",
            "-c",
            "protocol.ext.allow=never",
            "--no-pager",
        ])
        .env("GIT_TERMINAL_PROMPT", "0")
        .args(args);
    for k in [
        "GIT_DIR",
        "GIT_WORK_TREE",
        "GIT_INDEX_FILE",
        "GIT_COMMON_DIR",
        "GIT_OBJECT_DIRECTORY",
    ] {
        cmd.env_remove(k);
    }
    Ok(process::run(&mut cmd, 180)?.checked()?.trim().to_string())
}
pub fn repository(dir: &Path) -> Result<PathBuf> {
    Ok(PathBuf::from(git(dir, &["rev-parse", "--show-toplevel"])?).canonicalize()?)
}
pub mod diagnose;
pub mod research;
mod stage;
pub mod store;
