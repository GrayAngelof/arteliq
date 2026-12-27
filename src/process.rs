//! Spawned programs get an allowlisted environment. Readers drain both output
//! pipes even past the capture limit so verbose children cannot stall their parent.
use crate::{Json, Result, config::Config, util::*};
use anyhow::{Context, ensure};
use serde::Serialize;
use std::{
    collections::{BTreeMap, HashSet},
    env,
    ffi::OsString,
    io::{Read, Write},
    path::{Path, PathBuf},
    process::{Child, Command, Stdio},
    sync::{
        Arc, LazyLock,
        atomic::{AtomicBool, Ordering},
        mpsc,
    },
    time::{Duration, Instant},
};
#[derive(Clone, Debug, Default)]
pub struct Stop(Arc<AtomicBool>);
impl Stop {
    pub fn cancel(&self) {
        self.0.store(true, Ordering::Release);
    }
    pub fn cancelled(&self) -> bool {
        self.0.load(Ordering::Acquire)
    }
    pub fn check(&self) -> Result<()> {
        ensure!(!self.cancelled(), "Stopped");
        Ok(())
    }
    pub fn sleep(&self, duration: Duration) -> Result<()> {
        let t = Instant::now();
        while let Some(left) = duration.checked_sub(t.elapsed()) {
            self.check()?;
            std::thread::sleep(left.min(Duration::from_millis(100)));
        }
        self.check()
    }
}
static ENV: LazyLock<Json> = LazyLock::new(|| {
    serde_json::from_str(include_str!("../data/environment.json"))
        .expect("bundled environment rules")
});
pub type Env = BTreeMap<OsString, OsString>;
pub fn agent_env(cfg: &Config, runtime: &str) -> Env {
    collect_env(cfg, runtime, env::vars_os())
}
fn collect_env(
    cfg: &Config,
    runtime: &str,
    items: impl IntoIterator<Item = (OsString, OsString)>,
) -> Env {
    let src: Env = items.into_iter().collect();
    let mut out = Env::new();
    let norm = |s: &str| {
        if cfg!(windows) {
            s.to_ascii_uppercase()
        } else {
            s.to_string()
        }
    };
    let allowed: HashSet<_> = [&ENV["common"], &ENV[runtime], &cfg["agent_env"]["pass"]]
        .into_iter()
        .flat_map(strings)
        .map(|v| norm(&v))
        .collect();
    let enabled = |k: &str| {
        src.get(std::ffi::OsStr::new(k)).is_some_and(|x| {
            matches!(
                x.to_string_lossy().to_ascii_lowercase().as_str(),
                "true" | "1" | "yes" | "on"
            )
        })
    };
    for (k, v) in &src {
        let name = norm(&k.to_string_lossy());
        let common = name.starts_with("LC_")
            || name.starts_with("XDG_")
            || matches!(
                name.to_ascii_lowercase().as_str(),
                "npm_config_registry"
                    | "npm_config_proxy"
                    | "npm_config_https_proxy"
                    | "npm_config_cafile"
                    | "npm_config_strict_ssl"
                    | "npm_config_cache"
                    | "npm_config_prefix"
                    | "npm_config_userconfig"
            )
            || matches!(
                name.as_str(),
                "UV_INDEX_URL"
                    | "UV_EXTRA_INDEX_URL"
                    | "UV_CACHE_DIR"
                    | "UV_PYTHON"
                    | "PLAYWRIGHT_BROWSERS_PATH"
            );
        let cloud = runtime == "claude_code"
            && ((name.starts_with("ANTHROPIC_DEFAULT_") && name.ends_with("_MODEL"))
                || (enabled("CLAUDE_CODE_USE_FOUNDRY") && name.starts_with("ANTHROPIC_FOUNDRY_"))
                || (enabled("CLAUDE_CODE_USE_BEDROCK") && name.starts_with("AWS_"))
                || (enabled("CLAUDE_CODE_USE_VERTEX")
                    && (name.starts_with("GOOGLE_") || name.starts_with("CLOUD_ML_"))));
        if allowed.contains(&name) || common || cloud {
            out.insert(k.clone(), v.clone());
        }
    }
    out.insert("ARTEL_HOME".into(), cfg.home.clone().into_os_string());
    for key in ["NO_PROXY", "no_proxy"] {
        let other = if key == "NO_PROXY" {
            "no_proxy"
        } else {
            "NO_PROXY"
        };
        let mut val = out
            .get(std::ffi::OsStr::new(key))
            .or_else(|| out.get(std::ffi::OsStr::new(other)))
            .map_or(String::new(), |s| s.to_string_lossy().into_owned());
        for ip in ["localhost", "127.0.0.1", "::1"] {
            if !val.split(',').any(|x| x.trim() == ip) {
                if !val.is_empty() {
                    val.push(',');
                }
                val.push_str(ip);
            }
        }
        out.insert(key.into(), val.into());
    }
    let path_key = out
        .keys()
        .find(|k| k.to_string_lossy().eq_ignore_ascii_case("PATH"))
        .cloned()
        .unwrap_or_else(|| "PATH".into());
    let dirs = [cfg.home.join("tools/bin")]
        .into_iter()
        .filter(|d| d.is_dir())
        .chain(out.get(&path_key).into_iter().flat_map(env::split_paths))
        .chain(
            crate::provision::conda_dirs(cfg)
                .into_iter()
                .filter(|d| d.is_dir()),
        );
    let mut present = HashSet::new();
    if let Ok(path) = env::join_paths(dirs.filter(|p| present.insert(p.clone()))) {
        out.insert(path_key, path);
    }
    out
}
pub fn command(
    cfg: &Config,
    runtime: &str,
    exe: impl AsRef<std::ffi::OsStr>,
    cwd: &Path,
) -> Command {
    let mut cmd = Command::new(exe);
    cmd.env_clear()
        .envs(agent_env(cfg, runtime))
        .current_dir(cwd);
    cmd
}
pub fn group(cmd: &mut Command) {
    #[cfg(unix)]
    {
        use std::os::unix::process::CommandExt;
        cmd.process_group(0);
    }
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        cmd.creation_flags(0x0800_0200);
    }
}
pub fn kill_group(child: &mut Child) {
    if child.try_wait().ok().flatten().is_none() {
        #[cfg(unix)]
        {
            // SAFETY: group() makes this child the leader of a dedicated process group.
            let id = child.id() as i32;
            if id > 1 {
                unsafe {
                    libc::kill(-id, libc::SIGKILL);
                }
            }
        }
        #[cfg(windows)]
        {
            let _ = Command::new("taskkill")
                .args(["/PID", &child.id().to_string(), "/T", "/F"])
                .output();
        }
        let _ = child.kill();
    }
    let _ = child.wait();
}
#[derive(Debug, Clone, Default, Serialize)]
pub struct Output {
    pub code: i32,
    pub stdout: String,
    pub stderr: String,
    pub timed_out: bool,
    pub cancelled: bool,
    pub truncated: bool,
    pub duration_s: f64,
}
impl Output {
    pub fn success(&self) -> bool {
        self.code == 0 && !self.cancelled && !self.timed_out
    }
    pub fn text(&self) -> String {
        format!(
            "{}{}{}",
            self.stdout,
            if self.stderr.is_empty() || self.stdout.ends_with('\n') {
                ""
            } else {
                "\n"
            },
            self.stderr
        )
    }
    pub fn checked(self) -> Result<String> {
        ensure!(
            self.success(),
            "Process failed (exit {}): {}",
            self.code,
            tail(&self.text(), 1500).trim()
        );
        Ok(self.stdout)
    }
}
pub(crate) fn drain(
    mut r: impl Read + Send + 'static,
    cap: usize,
) -> mpsc::Receiver<(Vec<u8>, bool)> {
    let (tx, rx) = mpsc::sync_channel(1);
    std::thread::spawn(move || {
        let mut buf = [0_u8; 8192];
        let mut head = Vec::new();
        let mut tail = Vec::new();
        let mut count = 0;
        loop {
            match r.read(&mut buf) {
                Ok(0) => break,
                Ok(n) => {
                    count += n;
                    let part = (cap / 2).saturating_sub(head.len()).min(n);
                    head.extend_from_slice(&buf[..part]);
                    tail.extend_from_slice(&buf[part..n]);
                    let extra = tail.len().saturating_sub(cap - cap / 2);
                    if extra > 0 {
                        tail.drain(..extra);
                    }
                }
                Err(e) if e.kind() == std::io::ErrorKind::Interrupted => continue,
                Err(_) => break,
            }
        }
        if count > cap {
            head.extend_from_slice(b"\n[output truncated]\n");
        }
        head.extend(tail);
        let _ = tx.send((head, count > cap));
    });
    rx
}
pub fn capture(
    cmd: &mut Command,
    input: Option<Vec<u8>>,
    timeout: Duration,
    stop: &Stop,
    cap: usize,
) -> Result<Output> {
    stop.check()?;
    cmd.stdin(if input.is_some() {
        Stdio::piped()
    } else {
        Stdio::null()
    })
    .stdout(Stdio::piped())
    .stderr(Stdio::piped());
    group(cmd);
    let start = Instant::now();
    let mut child = cmd
        .spawn()
        .with_context(|| format!("Cannot start {}", cmd.get_program().to_string_lossy()))?;
    let out = drain(child.stdout.take().expect("stdout piped"), cap);
    let err = drain(child.stderr.take().expect("stderr piped"), cap);
    if let (Some(data), Some(mut stdin)) = (input, child.stdin.take()) {
        std::thread::spawn(move || {
            let _ = stdin.write_all(&data);
        });
    }
    let mut result = Output::default();
    loop {
        match child.try_wait() {
            Ok(Some(status)) => {
                result.code = status.code().unwrap_or(-1);
                break;
            }
            Err(e) => {
                kill_group(&mut child);
                return Err(e.into());
            }
            _ => {}
        }
        if stop.cancelled() || start.elapsed() >= timeout {
            result.cancelled = stop.cancelled();
            result.timed_out = !result.cancelled;
            result.code = if result.cancelled { 130 } else { 124 };
            kill_group(&mut child);
            break;
        }
        std::thread::sleep(Duration::from_millis(8));
    }
    let read = |rx: mpsc::Receiver<(Vec<u8>, bool)>| {
        rx.recv_timeout(Duration::from_millis(500))
            .unwrap_or_else(|_| (b"[process left a pipe open]".to_vec(), true))
    };
    let (a, x) = read(out);
    let (b, y) = read(err);
    result.stdout = String::from_utf8_lossy(&a).into_owned();
    result.stderr = String::from_utf8_lossy(&b).into_owned();
    if result.timed_out {
        result.stderr.push_str("\nTimed out");
    }
    if result.cancelled {
        result.stderr.push_str("\nStopped");
    }
    result.truncated = x || y;
    result.duration_s = start.elapsed().as_secs_f64();
    Ok(result)
}
pub fn run(cmd: &mut Command, secs: u64) -> Result<Output> {
    capture(
        cmd,
        None,
        Duration::from_secs(secs),
        &Stop::default(),
        4 * 1024 * 1024,
    )
}
pub fn sh() -> PathBuf {
    #[cfg(windows)]
    {
        for k in ["ProgramFiles", "ProgramFiles(x86)", "LocalAppData"] {
            if let Some(f) = env::var_os(k) {
                let exe = PathBuf::from(f).join("Git/bin/bash.exe");
                if exe.is_file() {
                    return exe;
                }
            }
        }
        which("bash")
            .or_else(|| which("sh"))
            .unwrap_or_else(|| PathBuf::from("cmd.exe"))
    }
    #[cfg(not(windows))]
    {
        PathBuf::from("/bin/sh")
    }
}
pub fn shell(cmd: &str) -> Command {
    let file = sh();
    let mut c = Command::new(&file);
    if file.ends_with("cmd.exe") {
        c.args(["/D", "/S", "/C", cmd]);
    } else {
        c.args(["-c", cmd]);
    }
    c
}
#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn env_filtering() -> Result<()> {
        let d = tempfile::tempdir()?;
        let cfg = Config::at(d.path().to_owned(), None)?;
        let items = [
            ("PATH", "/usr/bin"),
            ("SSH_AUTH_SOCK", "private"),
            ("HTTP_PROXY", "proxy"),
            ("NO_PROXY", "domain"),
            ("ANOTHER_SECRET", "secret"),
            ("OPENAI_API_KEY", "key"),
        ]
        .map(|(k, v)| (k.into(), v.into()));
        let native = collect_env(&cfg, "native", items.clone());
        for k in ["SSH_AUTH_SOCK", "ANOTHER_SECRET", "OPENAI_API_KEY"] {
            assert!(!native.contains_key(std::ffi::OsStr::new(k)));
        }
        for k in ["no_proxy", "NO_PROXY"] {
            assert!(
                native[std::ffi::OsStr::new(k)]
                    .to_string_lossy()
                    .contains("127.0.0.1")
            );
        }
        assert_eq!(
            collect_env(&cfg, "codex", items)[std::ffi::OsStr::new("OPENAI_API_KEY")],
            "key"
        );
        Ok(())
    }
    #[cfg(unix)]
    #[test]
    fn time_and_cancel() -> Result<()> {
        let stop = Stop::default();
        let out = capture(
            &mut shell("sleep 15"),
            None,
            Duration::from_millis(60),
            &stop,
            3000,
        )?;
        assert!(out.timed_out && !out.success() && out.duration_s < 3.0);
        stop.cancel();
        assert!(
            capture(
                &mut shell("exit 0"),
                None,
                Duration::from_secs(1),
                &stop,
                10
            )
            .is_err()
        );
        Ok(())
    }
    #[cfg(unix)]
    #[test]
    fn capped_streams() -> Result<()> {
        let output = capture(
            &mut shell("cat; printf ' stderr' >&2"),
            Some(vec![b'a'; 300000]),
            Duration::from_secs(5),
            &Stop::default(),
            512,
        )?;
        assert!(output.success() && output.truncated);
        assert!(output.stdout.len() < 600);
        assert_eq!(output.stderr, " stderr");
        Ok(())
    }
}
