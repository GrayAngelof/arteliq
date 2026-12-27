//! Optional, explicit per-user login service. No system-wide files or sudo.
//! Service managers receive absolute executable and profile paths.
use super::{Service, probe, probe_server, shortcut};
use crate::{Result, config::Config, process, util::*, web::auth::Auth};
use anyhow::{Context, bail, ensure};
use std::{
    env, fs,
    path::{Path, PathBuf},
    process::Command,
    time::{Duration, Instant},
};
fn systemd_string(value: &str) -> Result<String> {
    ensure!(!value.contains(['\r', '\n', '\0']), "Invalid unit argument");
    Ok(format!(
        "\"{}\"",
        value
            .replace('\\', "\\\\")
            .replace('"', "\\\"")
            .replace('%', "%%")
            .replace('$', "$$")
    ))
}
fn unit(exe: &str, home: &str, port: u16) -> Result<String> {
    let exe = systemd_string(exe)?;
    let home = systemd_string(home)?;
    Ok(format!(
        "[Unit]\nDescription=Arteliq dashboard\nAfter=network.target\n\n[Service]\nExecStart={exe} --home {home} web --port {port}\nRestart=on-failure\nRestartSec=5\nUMask=0077\n\n[Install]\nWantedBy=default.target\n"
    ))
}
fn plist(exe: &str, home: &str, port: u16) -> String {
    let exe = shortcut::xml(exe);
    let home = shortcut::xml(home);
    format!(
        r#"<?xml version="1.0" encoding="UTF-8"?>
<plist version="1.0"><dict>
<key>Label</key><string>io.github.misterreds.arteliq.dashboard</string>
<key>ProgramArguments</key><array><string>{exe}</string><string>--home</string><string>{home}</string><string>web</string><string>--port</string><string>{port}</string></array>
<key>RunAtLoad</key><true/><key>KeepAlive</key><dict><key>SuccessfulExit</key><false/></dict>
</dict></plist>
"#
    )
}
fn put(file: &Path, data: impl AsRef<[u8]>) -> Result<()> {
    fs::create_dir_all(file.parent().context("Missing directory")?)?;
    ensure!(!file.is_symlink(), "Refusing to replace symbolic link");
    // A login entry is persistent. Do not silently redirect a registered profile.
    if file.try_exists()? {
        ensure!(
            read_limited(file, 128 * 1024)? == data.as_ref(),
            "Different service already exists at {}",
            file.display()
        );
        return Ok(());
    }
    let mut temp = tempfile::NamedTempFile::new_in(file.parent().unwrap())?;
    std::io::Write::write_all(&mut temp, data.as_ref())?;
    temp.persist_noclobber(file)?;
    Ok(())
}
fn run(cmd: &mut Command) -> Result<()> {
    process::run(cmd, 20)?.checked()?;
    Ok(())
}
pub fn register(cfg: &Config, exe: &Path, port: u16, start: bool) -> Result<PathBuf> {
    ensure!(
        port > 0 && exe.is_absolute() && exe.is_file(),
        "Invalid dashboard service"
    );
    ensure!(
        !flag(&cfg["web"]["remote"]) || Auth::new(cfg).has_token(),
        "Initialize remote access interactively before enabling a service"
    );
    if start {
        ensure!(
            probe(port) == Service::Free,
            "Port {port} is occupied. Stop your old dashboard or use --no-start to register for the next login."
        );
    }
    let path = exe.to_str().context("Invalid executable name")?;
    let profile = cfg.home.to_str().context("Invalid profile")?;
    let home = home_dir()?;
    let file = match env::consts::OS {
        "linux" => {
            let base = env::var_os("XDG_CONFIG_HOME")
                .map(PathBuf::from)
                .filter(|p| p.is_absolute())
                .unwrap_or_else(|| home.join(".config"));
            let file = base.join("systemd/user/arteliq.service");
            put(&file, unit(path, profile, port)?)?;
            run(Command::new("systemctl").args(["--user", "daemon-reload"]))?;
            let mut cmd = Command::new("systemctl");
            cmd.args(["--user", "enable"]);
            if start {
                cmd.arg("--now");
            }
            run(cmd.arg("arteliq.service"))?;
            file
        }
        "macos" => {
            let file =
                home.join("Library/LaunchAgents/io.github.misterreds.arteliq.dashboard.plist");
            put(&file, plist(path, profile, port))?;
            if start {
                let uid = process::run(Command::new("id").arg("-u"), 5)?
                    .checked()?
                    .trim()
                    .parse::<u32>()?;
                run(Command::new("launchctl")
                    .arg("bootstrap")
                    .arg(format!("gui/{uid}"))
                    .arg(&file))?;
            }
            file
        }
        "windows" => {
            let dir = PathBuf::from(env::var_os("APPDATA").context("APPDATA is missing")?);
            let link = dir.join("Microsoft/Windows/Start Menu/Programs/Startup/Arteliq.lnk");
            put(
                &link,
                shortcut::lnk(exe, exe, shortcut::windows_args(&cfg.home, port, true)?)?,
            )?;
            if start {
                run(Command::new(exe).arg("--home").arg(&cfg.home).args([
                    "app",
                    "--no-open",
                    "--port",
                    &port.to_string(),
                ]))?;
            }
            link
        }
        _ => bail!("Dashboard login services are unavailable on this OS"),
    };
    if start {
        let deadline = Instant::now() + Duration::from_secs(12);
        while !matches!(probe_server(Some(cfg), port), Service::Dashboard(_)) {
            ensure!(
                Instant::now() < deadline,
                "Service did not become ready. Inspect {}",
                file.display()
            );
            std::thread::sleep(Duration::from_millis(100));
        }
    }
    Ok(file)
}
#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn unit_arguments_use_no_shell_and_no_new_lines() -> Result<()> {
        let data = unit("/my app/100%", "/user/$VAR", 8790)?;
        assert!(data.contains(r#"ExecStart="/my app/100%%" --home "/user/$$VAR" web --port 8790"#));
        assert!(unit("/usr/bin/app\nX=x", "/user", 8790).is_err());
        let p = plist("/app/a&b", "/x<y", 8790);
        assert!(p.contains("a&amp;b") && p.contains("x&lt;y"));
        let args = shortcut::windows_args(Path::new("C:/my account"), 8790, true)?;
        assert!(args.contains("--no-open --home \"C:/my account\""));
        Ok(())
    }
    #[test]
    fn service_entries_are_idempotent_without_clobbering() -> Result<()> {
        let t = tempfile::tempdir()?;
        let p = t.path().join("test/entry");
        put(&p, "A")?;
        put(&p, "A")?;
        assert!(put(&p, "B").is_err());
        assert_eq!(fs::read(&p)?, b"A");
        Ok(())
    }
}
