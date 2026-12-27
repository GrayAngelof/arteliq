//! Construct provider processes without putting prompts or capabilities in argv.
use super::*;
use crate::{config::Config, mcp::Bridge};
use std::{
    env, fs,
    path::{Path, PathBuf},
    process::Command,
};
pub(super) struct Launch {
    pub tmp: tempfile::TempDir,
    pub cwd: PathBuf,
    pub bridge: Bridge,
    pub codex: bool,
    exe: PathBuf,
}
impl Launch {
    pub fn new(run: &Invocation, r: &Route) -> Result<Self> {
        let root = beneath(&run.ctx.p.config.home, "run")?;
        private_dir(&root)?;
        let tmp = tempfile::Builder::new().prefix("agent-").tempdir_in(root)?;
        private_dir(tmp.path())?;
        let cwd = if readonly(&run.ctx.role) || run.ctx.grants.write.is_empty() {
            tmp.path().join("scratch")
        } else {
            run.ctx.cwd.clone()
        };
        fs::create_dir_all(&cwd)?;
        let bridge = Bridge::open(tmp.path())?;
        let exe = env::current_exe()?;
        let codex = r.runtime == "codex";
        if !codex {
            let config =
                json!({"mcpServers":{"artel":{"command":exe,"args":["__mcp",bridge.path]}}});
            write_json(&tmp.path().join("mcp.json"), &config)?;
        }
        Ok(Self {
            tmp,
            cwd,
            bridge,
            codex,
            exe,
        })
    }
    pub fn command(&self, run: &Invocation, r: &Route, session: &str) -> Result<Command> {
        let ctx = &run.ctx;
        let cfg = &ctx.p.config;
        let mut cmd = routing::cli(cfg, &r.runtime, &self.cwd)?;
        let settings = &cfg[&r.runtime];
        cmd.env("ARTEL_CHILD", "1")
            .env("ARTEL_SHARED", &ctx.shared)
            .env("ARTEL_WORKSPACE", &self.cwd);
        if self.codex {
            self.codex_args(&mut cmd, run, r, session)?;
        } else {
            self.claude_args(&mut cmd, run, r, session)?;
        }
        let extra = strings(&settings["extra_args"]);
        cmd.args(extra);
        if self.codex {
            if !session.is_empty() {
                cmd.args(["resume", session]);
            }
            cmd.arg("-");
        } else if !session.is_empty() {
            cmd.args(["--resume", session]);
        }
        crate::sandbox::mask_fixtures(cfg, cmd)
    }
    /// Check the worker's actual sandbox using only a fixed local command.
    /// Probe errors never imply that a capability exists or that a test passed.
    pub(super) fn network_note(&self, run: &Invocation) -> Result<&'static str> {
        static HTTP: std::sync::LazyLock<regex::Regex> = std::sync::LazyLock::new(|| {
            regex::Regex::new(
            r"(?i)\b(?:https?|localhost|server|socket|loopback|listen|wsgi|asgi)\b|127\.0\.0\.1|сервер|сокет"
        ).unwrap()
        });
        if !self.codex || run.ctx.role != "worker" || !HTTP.is_match(&run.user) {
            return Ok("");
        }
        let status = self.constrained_loopback(run).unwrap_or("unknown");
        run.ctx.stop.check()?;
        run.ctx
            .event("codex/loopback", json!({"runtime":"codex","status":status}))?;
        Ok(if status == "denied" {
            "\nLocal loopback sockets are denied in this sandbox. Test handlers in-process where possible. Keep required HTTP checks intact for a separate permitted runner. Report unexecuted HTTP checks as unverified, never passed. Do not change permissions or bypass the sandbox."
        } else {
            ""
        })
    }
    fn constrained_loopback(&self, run: &Invocation) -> Result<&'static str> {
        let cfg = &run.ctx.p.config;
        let cc = &cfg["codex"];
        if cc["sandbox"].as_str().unwrap_or("workspace-write") != "workspace-write"
            || !strings(&cc["extra_args"]).is_empty()
        {
            return Ok("unknown");
        }
        let tmp = tempfile::tempdir()?;
        let mut cmd = routing::cli(cfg, "codex", tmp.path())?;
        cmd.args(["sandbox", "-c", r#"sandbox_mode="workspace-write""#, "-c"])
            .arg(format!(
                "sandbox_workspace_write.network_access={}",
                cc["network"] != false
            ))
            .arg("--")
            .arg(&self.exe)
            .arg("__loopback");
        let mut cmd = crate::sandbox::mask_fixtures(cfg, cmd)?;
        let result =
            crate::process::capture(&mut cmd, None, Duration::from_secs(5), &run.ctx.stop, 4096)?;
        Ok(match (result.success(), result.stdout.trim()) {
            (true, "loopback-ok") => "available",
            (true, "loopback-denied") => "denied",
            _ => "unknown",
        })
    }
    fn codex_args(
        &self,
        cmd: &mut Command,
        run: &Invocation,
        r: &Route,
        _session: &str,
    ) -> Result<()> {
        let ctx = &run.ctx;
        let cc = &ctx.p.config["codex"];
        cmd.args([
            "exec",
            "--json",
            "--skip-git-repo-check",
            "--color",
            "never",
            "-C",
        ])
        .arg(&self.cwd)
        .arg("-o")
        .arg(self.tmp.path().join("last.txt"));
        let mut config = |name: &str, v: Json| {
            cmd.arg("-c").arg(format!("{name}={v}"));
        };
        config("mcp_servers.artel.command", json!(self.exe));
        config("mcp_servers.artel.args", json!(["__mcp", self.bridge.path]));
        config("mcp_servers.artel.tool_timeout_sec", json!(900));
        config(
            "mcp_servers.artel.default_tools_approval_mode",
            json!("approve"),
        );
        config("approval_policy", json!("never"));
        for name in [
            "apps",
            "computer_use",
            "browser_use",
            "browser_use_external",
        ]
        .into_iter()
        .chain(
            array(&cc["disable_features"])
                .iter()
                .filter_map(Json::as_str),
        ) {
            ensure!(
                !name.is_empty() && name.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'_'),
                "Invalid feature name"
            );
            config(&format!("features.{name}"), json!(false));
        }
        if !ctx.names.iter().any(|n| n == "bash") || cc["mcp_only"] == true {
            config("features.shell_tool", json!(false));
            config("features.unified_exec", json!(false));
        }
        if !r.effort.is_empty() {
            config("model_reasoning_effort", json!(r.effort));
        }
        let judge = readonly(&ctx.role) || ctx.grants.write.is_empty();
        let sandbox = if judge {
            "workspace-write"
        } else {
            cc["sandbox"].as_str().unwrap_or("workspace-write")
        };
        ensure!(
            matches!(
                sandbox,
                "workspace-write" | "read-only" | "danger-full-access"
            ),
            "Invalid Codex sandbox"
        );
        if sandbox == "workspace-write" {
            config(
                "sandbox_workspace_write.network_access",
                json!(cc["network"] != false),
            );
        }
        cmd.args(["-s", sandbox]);
        if !judge && sandbox == "workspace-write" {
            for dir in &ctx.grants.write {
                if dir != &self.cwd {
                    cmd.arg("--add-dir").arg(dir);
                }
            }
        }
        if !r.model.is_empty() {
            cmd.args(["-m", &r.model]);
        }
        Ok(())
    }
    fn claude_args(
        &self,
        cmd: &mut Command,
        run: &Invocation,
        r: &Route,
        _session: &str,
    ) -> Result<()> {
        let ctx = &run.ctx;
        let cc = &ctx.p.config["claude_code"];
        let judge = readonly(&ctx.role) || ctx.grants.write.is_empty();
        let mut builtin = vec![];
        if !matches!(ctx.role.as_str(), "intake" | "concierge") {
            builtin.extend([
                "Read",
                "Glob",
                "Grep",
                "LS",
                "TodoWrite",
                "WebFetch",
                "WebSearch",
            ]);
            if ctx.names.iter().any(|n| n == "bash") {
                builtin.push("Bash");
            }
            if !judge {
                builtin.extend(["Write", "Edit", "MultiEdit"]);
            }
        }
        let hook = hook_cmd(&self.exe, &ctx.p.root)?;
        let hooks = json!({"hooks":{"PreToolUse":[{"matcher":"Bash","hooks":[{"type":"command","command":hook}]}]}});
        cmd.args([
            "-p",
            "--output-format",
            "stream-json",
            "--verbose",
            "--mcp-config",
        ])
        .arg(self.tmp.path().join("mcp.json"))
        .args([
            "--strict-mcp-config",
            "--settings",
            &hooks.to_string(),
            "--permission-mode",
            cc["permission_mode"]
                .as_str()
                .unwrap_or("bypassPermissions"),
        ]);
        if !r.model.is_empty() {
            cmd.args(["--model", &r.model]);
        }
        for dir in &ctx.grants.read {
            if dir != &self.cwd {
                cmd.arg("--add-dir").arg(dir);
            }
        }
        cmd.arg("--allowedTools").args(builtin).arg("mcp__artel");
        if judge {
            cmd.args(["--disallowedTools", "Write", "Edit", "MultiEdit"]);
        }
        if !r.effort.is_empty() {
            cmd.args(["--effort", &r.effort]);
        }
        Ok(())
    }
}
fn hook_cmd(exe: &Path, root: &Path) -> Result<String> {
    let exe = exe.to_str().context("Invalid executable name")?;
    let root = root.to_str().context("Invalid project path")?;
    #[cfg(windows)]
    {
        ensure!(
            !exe.contains(['"', '%', '!']) && !root.contains(['"', '%', '!']),
            "Unsafe policy hook path"
        );
        Ok(format!("\"{exe}\" __policy \"{root}\""))
    }
    #[cfg(not(windows))]
    {
        Ok(shell_words::join([exe, "__policy", root]))
    }
}
pub fn hook(c: &Config, root: &Path, input: Json) -> Result<()> {
    let command = input["tool_input"]["command"]
        .as_str()
        .context("No command in policy input")?;
    crate::policy::enforce(c, Some(root), command, "claude_code", None)
}
pub fn loopback() -> std::io::Result<()> {
    use std::net::{TcpListener, TcpStream};
    let listener = TcpListener::bind(("127.0.0.1", 0))?;
    let _client = TcpStream::connect_timeout(&listener.local_addr()?, Duration::from_secs(1))?;
    listener.set_nonblocking(true)?;
    listener.accept()?;
    Ok(())
}
