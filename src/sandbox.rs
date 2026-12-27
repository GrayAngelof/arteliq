//! Shared command preparation for workers, checks and owner-launched previews.
//! A failed launch is never retried outside the selected sandbox.
use crate::{
    Json, Result,
    config::Config,
    events::Log,
    policy,
    process::{self, Output, Stop},
    util::*,
};
use anyhow::{Context, bail, ensure};
use serde_json::json;
use std::{
    collections::HashMap,
    ffi::OsString,
    fs,
    path::{Path, PathBuf},
    process::{Command, Stdio},
    sync::{LazyLock, Mutex},
    time::Duration,
};

#[derive(Clone, Debug)]
pub struct Backend {
    pub kind: &'static str,
    pub exe: Option<PathBuf>,
    pub note: String,
}
type Cache = Mutex<HashMap<(PathBuf, bool), Result<(), String>>>;
static PROBE: LazyLock<Cache> = LazyLock::new(|| Mutex::new(HashMap::new()));
fn base_bwrap(file: &Path, network: bool) -> Command {
    let mut cmd = Command::new(file);
    cmd.args([
        "--die-with-parent",
        "--new-session",
        "--ro-bind",
        "/",
        "/",
        "--dev",
        "/dev",
        "--proc",
        "/proc",
        "--unshare-pid",
        "--unshare-ipc",
        if network {
            "--share-net"
        } else {
            "--unshare-net"
        },
    ]);
    cmd
}
fn available(kind: &'static str, file: &Path, network: bool) -> Result<(), String> {
    let mut cache = PROBE
        .lock()
        .map_err(|_| String::from("Backend probe lock poisoned"))?;
    cache
        .entry((file.to_owned(), network))
        .or_insert_with(|| {
            let mut cmd = if kind == "bwrap" {
                let mut c = base_bwrap(file, network);
                c.arg("--");
                c
            } else {
                let mut c = Command::new(file);
                c.args(["-p", "(version 1)(allow default)"]);
                c
            };
            cmd.arg("/usr/bin/true").stdin(Stdio::null());
            process::run(&mut cmd, 5)
                .and_then(Output::checked)
                .map(|_| ())
                .map_err(|e| format!("{kind}: {e}"))
        })
        .clone()
}
pub fn backend(cfg: &Config, enabled: bool) -> Result<Backend> {
    let s = &cfg["sandbox"];
    let mode = string(&s["mode"]);
    ensure!(
        matches!(mode, "auto" | "off" | "seatbelt" | "bwrap"),
        "Unknown sandbox backend {mode}"
    );
    if !enabled || mode == "off" {
        return Ok(Backend {
            kind: "none",
            exe: None,
            note: String::new(),
        });
    }
    let net = flag(&s["network"]);
    let file = if cfg!(target_os = "linux") && mode != "seatbelt" {
        which("bwrap").map(|path| ("bwrap", path))
    } else if cfg!(target_os = "macos") && mode != "bwrap" {
        which("/usr/bin/sandbox-exec").map(|p| ("seatbelt", p))
    } else {
        None
    };
    let why = if let Some((kind, path)) = file {
        match available(kind, &path, net) {
            Ok(()) => {
                return Ok(Backend {
                    kind,
                    exe: Some(path),
                    note: String::new(),
                });
            }
            Err(e) => e,
        }
    } else {
        format!("No {mode} sandbox on this machine")
    };
    if mode != "auto" && flag(&s["require"]) {
        bail!("Sandbox unavailable: {why}");
    }
    Ok(Backend {
        kind: "none",
        exe: None,
        note: format!("без изоляции: {why}"),
    })
}
pub fn status(cfg: &Config) -> Json {
    match backend(cfg, true) {
        Ok(b) => {
            json!({"backend":b.kind,"active":b.exe.is_some(),"mode":cfg["sandbox"]["mode"],"note":b.note,"network":cfg["sandbox"]["network"],"require":cfg["sandbox"]["require"]})
        }
        Err(e) => {
            json!({"backend":"none","active":false,"mode":cfg["sandbox"]["mode"],"error":e.to_string()})
        }
    }
}
#[derive(Debug)]
struct Mounts {
    write: Vec<PathBuf>,
    hide: Vec<PathBuf>,
    visible: Vec<PathBuf>,
    protected: Vec<PathBuf>,
    network: bool,
}
impl Mounts {
    fn new(cfg: &Config, root: Option<&Path>, write: &[&Path]) -> Result<Self> {
        let home = home_dir()?;
        let mut hide = vec![cfg.home.clone()];
        // Hide the controller's private fixtures from shell, gate and
        // subscription processes during a benchmark.
        for p in strings(&cfg["sandbox"]["hidden"]) {
            let real = PathBuf::from(p).canonicalize()?;
            ensure!(
                real.is_dir() && real.parent().is_some() && !cfg.home.starts_with(&real),
                "Invalid hidden fixture directory"
            );
            if !real.starts_with(&cfg.home) && !hide.contains(&real) {
                hide.push(real);
            }
        }
        for name in [
            ".ssh",
            ".aws",
            ".gnupg",
            ".config/gh",
            ".netrc",
            ".docker/config.json",
            ".kube",
            ".codex/auth.json",
            ".claude/.credentials.json",
        ] {
            if let Ok(real) = home.join(name).canonicalize()
                && real.starts_with(&home)
                && real != home
            {
                hide.push(real);
            }
        }
        let mut visible = Vec::new();
        for path in [
            root.map(Path::to_owned),
            Some(cfg.home.join("tools")),
            Some(cfg.home.join("shims")),
        ]
        .into_iter()
        .flatten()
        {
            if let Ok(real) = path.canonicalize()
                && real.starts_with(&cfg.home)
                && real != cfg.home
            {
                visible.push(real);
            }
        }
        let s = &cfg["sandbox"];
        let mut writable = Vec::new();
        let mut dirs: Vec<_> = write.iter().map(|d| d.to_path_buf()).collect();
        dirs.extend(strings(&s["writable"]).iter().map(PathBuf::from));
        if flag(&s["temp"]) {
            dirs.push(std::env::temp_dir());
        }
        for dir in dirs {
            let real = dir
                .canonicalize()
                .with_context(|| format!("Cannot mount {}", dir.display()))?;
            ensure!(
                real.is_dir() && real.parent().is_some() && real != home && real != cfg.home,
                "Expected a dedicated writable directory"
            );
            if !writable.contains(&real) {
                writable.push(real);
            }
        }
        Ok(Self {
            write: writable,
            hide,
            visible,
            protected: policy::protected(cfg, root),
            network: flag(&s["network"]),
        })
    }
    fn bwrap(&self, file: &Path, cwd: &Path) -> Command {
        let mut c = base_bwrap(file, self.network);
        for w in &self.write {
            c.arg("--bind").arg(w).arg(w);
        }
        for d in &self.hide {
            if d.is_dir() {
                c.arg("--tmpfs").arg(d);
            } else {
                c.args(["--ro-bind", "/dev/null"]).arg(d);
            }
        }
        for e in &self.visible {
            c.arg("--ro-bind").arg(e).arg(e);
        }
        for w in &self.write {
            if self.visible.iter().any(|p| w.starts_with(p) && w != p) {
                c.arg("--bind").arg(w).arg(w);
            }
        }
        for p in &self.protected {
            if p.exists()
                && self.write.iter().any(|d| p.starts_with(d))
                && (!self.hide.iter().any(|d| p.starts_with(d))
                    || self.visible.iter().any(|d| p.starts_with(d)))
            {
                c.arg("--ro-bind").arg(p).arg(p);
            }
        }
        // Seal temporary masks once the project mounts are in place.
        for d in self.hide.iter().filter(|d| d.is_dir()) {
            c.arg("--remount-ro").arg(d);
        }
        c.arg("--chdir").arg(cwd).arg("--");
        c
    }
    fn seatbelt(&self, file: &Path) -> Command {
        let mut profile = String::from(
            "(version 1)(allow default)(deny file-write*)(allow file-write* (literal \"/dev/null\")(literal \"/dev/zero\")(literal \"/dev/dtracehelper\")(regex #\"^/dev/(tty|fd/)\"))",
        );
        for (prefix, paths) in [
            ("allow file-write*", &self.write),
            ("deny file-read*", &self.hide),
            ("deny file-write*", &self.hide),
            ("allow file-read*", &self.visible),
        ] {
            for path in paths {
                profile.push_str(&format!("({prefix} (subpath {}))", json!(path)));
            }
        }
        for w in &self.write {
            if self.visible.iter().any(|p| w.starts_with(p) && w != p) {
                profile.push_str(&format!("(allow file-write* (subpath {}))", json!(w)));
            }
        }
        for p in &self.protected {
            profile.push_str(&format!("(deny file-write* (subpath {}))", json!(p)));
        }
        if !self.network {
            profile.push_str("(deny network-outbound)(deny network-inbound)(allow network-outbound (remote unix-socket))");
        }
        let mut c = Command::new(file);
        c.args(["-p", &profile]);
        c
    }
}
/// A provider CLI enforces its own write permissions, but may have built-in
/// file readers outside MCP. Mask hold-out data for that whole process tree.
/// The wrapper preserves the exact environment allowlist of routing::cli.
pub(crate) fn mask_fixtures(cfg: &Config, cmd: Command) -> Result<Command> {
    let paths = strings(&cfg["sandbox"]["hidden"]);
    if paths.is_empty() {
        return Ok(cmd);
    }
    let b = backend(cfg, true)?;
    let exe = b
        .exe
        .context("Hidden fixtures require an active sandbox for the provider client")?;
    let mut dirs = vec![];
    for raw in paths {
        let d = PathBuf::from(raw).canonicalize()?;
        ensure!(
            d.is_dir() && d.parent().is_some() && !cfg.home.starts_with(&d),
            "invalid mask"
        );
        if !dirs.iter().any(|p: &PathBuf| d.starts_with(p)) {
            dirs.retain(|p| !p.starts_with(&d));
            dirs.push(d);
        }
    }
    let mut wrapped = Command::new(exe);
    if b.kind == "bwrap" {
        wrapped.args([
            "--die-with-parent",
            "--unshare-pid",
            "--bind",
            "/",
            "/",
            "--proc",
            "/proc",
        ]);
        for p in dirs {
            wrapped.arg("--tmpfs").arg(&p).arg("--remount-ro").arg(&p);
        }
        wrapped.arg("--");
    } else {
        let mut profile = String::from("(version 1)(allow default)");
        for p in dirs {
            profile.push_str(&format!(
                "(deny file-read* file-write* (subpath {}))",
                json!(p)
            ))
        }
        wrapped.arg("-p").arg(profile);
    }
    wrapped
        .arg(cmd.get_program())
        .args(cmd.get_args())
        .env_clear();
    if let Some(path) = cmd.get_current_dir() {
        wrapped.current_dir(path);
    }
    for (key, val) in cmd.get_envs() {
        if let Some(s) = val {
            wrapped.env(key, s);
        }
    }
    Ok(wrapped)
}
pub fn prepare(
    cfg: &Config,
    root: Option<&Path>,
    cwd: &Path,
    write: &[&Path],
    argv: &[OsString],
    enabled: bool,
) -> Result<(Command, Backend)> {
    let backend = backend(cfg, enabled)?;
    if cfg.value("provider") != "scripted" && !strings(&cfg["sandbox"]["hidden"]).is_empty() {
        ensure!(
            backend.exe.is_some(),
            "Hidden fixtures require an active sandbox for shell commands"
        );
    }
    ensure!(!argv.is_empty(), "Command required");
    let cwd = cwd.canonicalize()?;
    let mut cmd = if let Some(exe) = backend.exe.as_deref() {
        let mounts = Mounts::new(cfg, root, write)?;
        let mut c = if backend.kind == "bwrap" {
            mounts.bwrap(exe, &cwd)
        } else {
            mounts.seatbelt(exe)
        };
        c.args(argv);
        c
    } else {
        let mut c = Command::new(&argv[0]);
        c.args(&argv[1..]);
        c
    };
    cmd.current_dir(&cwd)
        .env_clear()
        .envs(process::agent_env(cfg, "native"));
    Ok((cmd, backend))
}
pub struct Shell<'a> {
    pub cfg: &'a Config,
    pub root: Option<&'a Path>,
    pub cwd: &'a Path,
    pub shared: &'a Path,
    pub workspace: Option<&'a Path>,
    pub log: Option<&'a Log>,
    pub stop: &'a Stop,
}
impl Shell<'_> {
    pub fn execute(&self, command: &str, gate: bool) -> Result<Output> {
        let c = self.cfg;
        let source = if gate { "gate" } else { "bash" };
        if !gate || c["gates"]["policy"] != "off" {
            policy::enforce(c, self.root, command, source, self.log)?;
        }
        let cmd = process::shell(command);
        let argv = std::iter::once(cmd.get_program())
            .chain(cmd.get_args())
            .map(OsString::from)
            .collect::<Vec<_>>();
        let mut write = vec![self.shared];
        if let Some(p) = self.workspace {
            fs::create_dir_all(p)?;
            write.push(p);
        }
        let (mut cmd, b) = prepare(
            c,
            self.root,
            self.cwd,
            &write,
            &argv,
            !gate || flag(&c["sandbox"]["gates"]),
        )?;
        cmd.env("ARTEL_SHARED", self.shared)
            .env("ARTEL_WORKSPACE", self.workspace.unwrap_or(self.shared));
        if let Some(root) = self.root {
            cmd.env("ARTEL_PROJECT", root);
        }
        if !b.note.is_empty()
            && let Some(log) = self.log
        {
            log.emit(
                "sandbox/unisolated",
                json!({"where":source,"reason":b.note}),
            )?;
        }
        let secs = number(
            &c[if gate {
                "gate_timeout_s"
            } else {
                "tool_timeout_s"
            }],
        )
        .max(1);
        let mut out = process::capture(
            &mut cmd,
            None,
            Duration::from_secs(secs),
            self.stop,
            256 * 1024,
        )?;
        if !b.note.is_empty() {
            out.stderr.push_str(&format!("\n{}", b.note));
        }
        Ok(out)
    }
}
#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn hidden_fixtures_are_never_exposed_on_fallback() -> Result<()> {
        let d = tempfile::tempdir()?;
        let cfg = Config::at(d.path().join("data"), None)?
            .override_with(json!({"provider":"test","sandbox":{"mode":"off","hidden":[d.path()]}}));
        assert!(mask_fixtures(&cfg, Command::new("fake-client")).is_err());
        for gates in [true, false] {
            assert!(prepare(&cfg, None, d.path(), &[], &["test".into()], gates).is_err());
        }
        let c = cfg.override_with(json!({"sandbox":{"hidden":[]}}));
        assert!(mask_fixtures(&c, Command::new("fake-client")).is_ok());
        Ok(())
    }
    #[test]
    fn explicit_missing_refuses() -> Result<()> {
        let t = tempfile::tempdir()?;
        let c = Config::at(t.path().to_owned(), None)?.override_with(
            json!({"sandbox":{"mode":if cfg!(target_os="linux"){"seatbelt"}else{"bwrap"}}}),
        );
        assert!(backend(&c, true).is_err());
        assert!(backend(&c, false)?.exe.is_none());
        assert!(
            backend(&c.override_with(json!({"sandbox":{"mode":"off"}})), true)?
                .note
                .is_empty()
        );
        Ok(())
    }
    #[test]
    fn even_without_isolation_policy_applies() -> Result<()> {
        let t = tempfile::tempdir()?;
        let c =
            Config::at(t.path().to_owned(), None)?.override_with(json!({"sandbox":{"mode":"off"}}));
        let stop = Stop::default();
        let root = t.path();
        let shell = Shell {
            cfg: &c,
            root: None,
            cwd: root,
            shared: root,
            workspace: None,
            log: None,
            stop: &stop,
        };
        for gate in [false, true] {
            assert!(shell.execute("sudo echo nope", gate).is_err());
        }
        Ok(())
    }
    #[cfg(target_os = "linux")]
    #[test]
    fn linux_isolation() -> Result<()> {
        let d = tempfile::tempdir()?;
        let cfg = Config::at(d.path().join("data"), None)?
            .override_with(json!({"sandbox":{"temp":false}}));
        let b = backend(&cfg, true)?;
        if b.exe.is_none() {
            assert!(!b.note.is_empty());
            return Ok(());
        }
        let root = cfg.home.join("projects/one");
        let shared = root.join("shared");
        fs::create_dir_all(&shared)?;
        fs::write(cfg.home.join("other"), "private")?;
        fs::write(root.join("project.json"), "original")?;
        let stop = Stop::default();
        let shell = Shell {
            cfg: &cfg,
            root: Some(&root),
            cwd: &shared,
            shared: &shared,
            workspace: None,
            log: None,
            stop: &stop,
        };
        let out = shell.execute("echo yes > local && test ! -e \"$ARTEL_HOME/other\"", false)?;
        assert!(out.success(), "{}", out.text());
        assert_eq!(fs::read_to_string(shared.join("local"))?, "yes\n");
        let out = shell.execute("echo no > ../../../outside", true)?;
        assert!(!out.success());
        assert!(!cfg.home.join("outside").exists());
        assert!(
            !shell
                .execute("echo no > ../../../../host-test", true)?
                .success()
        );
        assert!(!d.path().join("host-test").exists());
        Ok(())
    }
}
