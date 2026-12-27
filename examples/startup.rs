//! Measure process start through the first successful /api/version response.
//! Does not touch the user's home, browser or configured project directory.
use anyhow::{Context, Result, ensure};
use arteliq::{
    Json,
    desktop::{self, Service},
};
use serde_json::json;
use std::{
    env, fs,
    net::TcpListener,
    path::Path,
    process::{Command, Stdio},
    thread,
    time::{Duration, Instant},
};

struct StopOnDrop {
    port: u16,
    pid: u32,
}
impl Drop for StopOnDrop {
    fn drop(&mut self) {
        if self.pid > 1 && desktop::probe(self.port) == Service::Dashboard(self.pid) {
            #[cfg(unix)]
            // SAFETY: the responding server is the child launched on our
            // freshly reserved loopback port. Signal it to finish normally.
            unsafe {
                libc::kill(self.pid as i32, libc::SIGTERM);
            }
            #[cfg(windows)]
            let _ = Command::new("taskkill")
                .args(["/T", "/F", "/PID", &self.pid.to_string()])
                .output();
            for _ in 0..100 {
                if desktop::probe(self.port) == Service::Free {
                    return;
                }
                thread::sleep(Duration::from_millis(12))
            }
        }
    }
}
fn measure(bin: &Path, runs: usize) -> Result<Json> {
    let mut cold = vec![];
    let mut warm = vec![];
    let mut cli = vec![];
    for iteration in 1..=runs {
        let d = tempfile::tempdir()?;
        fs::write(
            d.path().join("artel.yaml"),
            "provider: scripted\nruntime: native\nembeddings: {backend: off}\ntelegram: {enabled: false}\n",
        )?;
        let port = TcpListener::bind(("127.0.0.1", 0))?.local_addr()?.port();
        let run = |args: &[&str]| -> Result<(f64, Vec<u8>)> {
            let mut cmd = Command::new(bin);
            cmd.current_dir(d.path())
                .args(args)
                .env("ARTEL_HOME", d.path())
                .env("ARTEL_PORT", port.to_string())
                .env_remove("ARTEL_TELEGRAM_TOKEN")
                .env("PATH", "")
                .stdin(Stdio::null());
            eprintln!("Startup {iteration}/{runs} on {port}: {}", args.join(" "));
            let start = Instant::now();
            let result = cmd.output()?;
            ensure!(
                result.status.success(),
                "{}",
                String::from_utf8_lossy(&result.stderr)
            );
            Ok((start.elapsed().as_secs_f64() * 1000., result.stdout))
        };
        cli.push(run(&["--version"])?.0);
        let args = ["app", "--no-open", "--json"];
        let (elapsed, out) = run(&args)?;
        ensure!(
            serde_json::from_slice::<Json>(&out)?["started"] == true,
            "Unexpected server reuse"
        );
        let Service::Dashboard(pid) = desktop::probe(port) else {
            anyhow::bail!("Dashboard did not respond")
        };
        let _guard = StopOnDrop { pid, port };
        ensure!(pid > 1, "Unexpected PID");
        cold.push(elapsed);
        let (elapsed, out) = run(&args)?;
        ensure!(
            serde_json::from_slice::<Json>(&out)?["started"] == false,
            "Launch did not reuse server"
        );
        ensure!(
            desktop::probe(port) == Service::Dashboard(pid),
            "Different server"
        );
        warm.push(elapsed);
        eprintln!("Reused server {pid}, stopping it");
    }
    fn metrics(mut ms: Vec<f64>) -> Json {
        ms.sort_by(f64::total_cmp);
        let percentile = |n: usize| (ms[(ms.len() * n).div_ceil(100) - 1] * 100.).round() / 100.;
        json!({"median_ms":percentile(50),"p95_ms":percentile(95),"min_ms":ms[0],"max_ms":ms.last()})
    }
    Ok(
        json!({"n":runs,"os":env::consts::OS,"arch":env::consts::ARCH,"empty_path":true,"browser":false,
        "cli_version":metrics(cli),"new_dashboard":metrics(cold),"existing_dashboard":metrics(warm)}),
    )
}
fn main() -> Result<()> {
    let binary = env::args_os()
        .nth(1)
        .context("Expected path to the release binary")?;
    let runs = env::args()
        .nth(2)
        .map_or(Ok(15), |s| s.parse::<usize>())?
        .clamp(1, 1000);
    let result = measure(&fs::canonicalize(binary)?, runs)?;
    println!("{}", serde_json::to_string_pretty(&result)?);
    Ok(())
}
