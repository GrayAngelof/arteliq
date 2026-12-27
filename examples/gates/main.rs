//! The same Rust gate runner runs locally and in CI. Requested checks never
//! silently pass if an external tool is missing.
mod architecture;
mod coverage;
use anyhow::{Context, Result, ensure};
use clap::Parser;
use std::{
    env, fs,
    path::{Path, PathBuf},
    process::Command,
};

#[derive(Parser)]
struct Options {
    /// Run the structure checks, formatter and Clippy only.
    #[arg(long,conflicts_with_all=["ci","browser","coverage","mutation"])]
    quick: bool,
    /// Also check both lockfiles against the RustSec database.
    #[arg(long)]
    audit: bool,
    /// Exercise the actual dashboard with Chrome or Chromium.
    #[arg(long)]
    browser: bool,
    /// Measure line coverage and per-function risk using cargo-llvm-cov.
    #[arg(long)]
    coverage: bool,
    /// Run all regular CI gates, including the browser, coverage and audit.
    #[arg(long)]
    ci: bool,
    /// Run cargo-mutants on Rust code changed since the merge base.
    #[arg(long, requires = "base")]
    mutation: bool,
    /// A local Git ref. Used to check the coverage ratchet and select mutants.
    #[arg(long)]
    base: Option<String>,
    /// Inspect an existing llvm-cov export instead of rebuilding.
    #[arg(long,conflicts_with_all=["ci","coverage","quick","browser","mutation","audit"])]
    report: Option<PathBuf>,
    /// Only check dependency boundaries, unsafe sites and duplicate blocks.
    #[arg(long,conflicts_with_all=["ci","coverage","quick","browser","mutation","audit","report"])]
    structure: bool,
}
fn cargo(args: &[&str]) -> Result<()> {
    eprintln!("+ cargo {}", args.join(" "));
    let mut cmd = Command::new(env::var_os("CARGO").unwrap_or_else(|| "cargo".into()));
    // Development commands started via 'cargo run' must not inherit its job server.
    cmd.env_remove("CARGO_MAKEFLAGS")
        .env_remove("MAKEFLAGS")
        .env_remove("MFLAGS");
    let status = cmd.args(args).status().context("cannot start cargo")?;
    ensure!(
        status.success(),
        "cargo {} failed ({status})",
        args.join(" ")
    );
    Ok(())
}
fn target() -> PathBuf {
    let target = env::var_os("CARGO_TARGET_DIR")
        .map(PathBuf::from)
        .unwrap_or_else(|| PathBuf::from("target"));
    target.join("quality")
}
fn base_ref(explicit: Option<&str>) -> Result<Option<String>> {
    let base = if let Some(base) = explicit {
        base.to_owned()
    } else if let Some(path) = env::var_os("GITHUB_EVENT_PATH") {
        let data: serde_json::Value = serde_json::from_slice(&fs::read(path)?)?;
        data["pull_request"]["base"]["sha"]
            .as_str()
            .or_else(|| data["before"].as_str())
            .unwrap_or_default()
            .to_owned()
    } else {
        return Ok(None);
    };
    if base.is_empty() || base.bytes().all(|b| b == b'0') {
        return Ok(None);
    }
    ensure!(!base.starts_with('-'), "invalid Git reference");
    let output = Command::new("git")
        .args(["merge-base", "HEAD", &base])
        .output()?;
    if !output.status.success() && explicit.is_none() {
        // A force-push can retire the old ref before a clean checkout.
        eprintln!("Old branch ref unavailable. Checking committed limits.");
        return Ok(None);
    }
    ensure!(output.status.success(), "invalid merge base {base}");
    Ok(Some(String::from_utf8(output.stdout)?.trim().to_owned()))
}
fn mutations(base: &str, dir: &Path) -> Result<()> {
    let diff = Command::new("git")
        .args(["diff", "--no-color", "--no-ext-diff", base, "--", "src/"])
        .output()?;
    ensure!(diff.status.success(), "git diff failed");
    if diff.stdout.is_empty() {
        eprintln!("No changes in src/ since {base}");
        return Ok(());
    }
    let path = dir.join("changes.diff");
    fs::write(&path, diff.stdout)?;
    cargo(&[
        "mutants",
        "--in-diff",
        path.to_str().context("Invalid path")?,
        "--no-shuffle",
        "--cargo-arg=--locked",
    ])
}
fn lint() -> Result<()> {
    cargo(&["fmt", "--all", "--", "--check"])?;
    cargo(&[
        "fmt",
        "--manifest-path",
        "browser/Cargo.toml",
        "--",
        "--check",
    ])?;
    cargo(&[
        "clippy",
        "--all-targets",
        "--locked",
        "--",
        "-D",
        "warnings",
    ])?;
    cargo(&[
        "clippy",
        "--manifest-path",
        "browser/Cargo.toml",
        "--all-targets",
        "--locked",
        "--",
        "-D",
        "warnings",
    ])?;
    cargo(&[
        "clippy",
        "--manifest-path",
        "browser/Cargo.toml",
        "--target",
        "wasm32-unknown-unknown",
        "--locked",
        "--release",
        "--",
        "-D",
        "warnings",
    ])
}
fn main() -> Result<()> {
    let opt = Options::parse();
    let cwd = env::current_dir()?;
    env::set_current_dir(env!("CARGO_MANIFEST_DIR"))?;
    let dir = target();
    fs::create_dir_all(&dir)?;
    let base = base_ref(opt.base.as_deref())?;
    let functions = architecture::scan(&dir)?;
    if opt.structure {
        return Ok(());
    }
    if let Some(report) = opt.report {
        return coverage::check(&dir, &cwd.join(report), &functions, base.as_deref());
    }
    lint()?;
    if opt.audit || opt.ci {
        cargo(&["audit", "--deny", "warnings", "--file", "Cargo.lock"])?;
        cargo(&[
            "audit",
            "--deny",
            "warnings",
            "--no-fetch",
            "--file",
            "browser/Cargo.lock",
        ])?;
    }
    if opt.quick {
        return Ok(());
    }
    cargo(&["test", "--locked", "--manifest-path", "browser/Cargo.toml"])?;
    if opt.coverage || opt.ci {
        let file = dir.join("coverage.json");
        cargo(&["llvm-cov", "--locked", "--all-targets", "--no-report"])?;
        if opt.browser || opt.ci {
            cargo(&[
                "llvm-cov",
                "--locked",
                "--no-clean",
                "--no-report",
                "--test",
                "dashboard",
                "browser_workflow",
                "--",
                "--ignored",
            ])?;
        }
        cargo(&[
            "llvm-cov",
            "report",
            "--json",
            "--output-path",
            file.to_str().context("Invalid coverage path")?,
        ])?;
        coverage::check(&dir, &file, &functions, base.as_deref())?;
    } else {
        cargo(&["test", "--all-targets", "--locked"])?;
        if opt.browser {
            cargo(&[
                "test",
                "--locked",
                "--test",
                "dashboard",
                "browser_workflow",
                "--",
                "--ignored",
            ])?;
        }
    }
    if opt.mutation {
        mutations(base.as_deref().context("A valid --base is required")?, &dir)?;
    }
    Ok(())
}
