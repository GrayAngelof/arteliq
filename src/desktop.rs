//! Desktop entry and fast server discovery. Never start a second server on
//! an occupied port, and never put a token in a browser URL or launch log.
use crate::{Json, Result, config::Config, util::*, web::auth::Auth};
use anyhow::{Context, bail, ensure};
use std::{
    env, fs,
    io::{Read, Write},
    net::{SocketAddr, TcpStream},
    path::{Path, PathBuf},
    process::{Command, Stdio},
    thread,
    time::{Duration, Instant},
};
pub mod service;
pub mod shortcut;
#[cfg(windows)]
mod windows;

#[derive(Debug, PartialEq, Eq)]
pub enum Service {
    Free,
    Dashboard(u32),
    Other,
}
pub fn probe(port: u16) -> Service {
    probe_server(None, port)
}
fn probe_server(profile: Option<&Config>, port: u16) -> Service {
    let addr = SocketAddr::from(([127, 0, 0, 1], port));
    // Windows retries a refused TCP handshake. Only wait for the local
    // kernel handshake here, not for the HTTP response. Never take the port
    // ourselves while the child may be about to bind it.
    let handshake = if cfg!(windows) { 12 } else { 180 };
    let Ok(s) = TcpStream::connect_timeout(&addr, Duration::from_millis(handshake)) else {
        return Service::Free;
    };
    let read = || -> Result<u32> {
        let timeout = Some(Duration::from_millis(400));
        s.set_read_timeout(timeout)?;
        s.set_write_timeout(timeout)?;
        let mut socket = &s;
        write!(
            socket,
            "GET /api/version HTTP/1.1\r\nHost: 127.0.0.1:{port}\r\nConnection: close\r\n\r\n"
        )?;
        let mut buf = String::new();
        socket.take(32_768).read_to_string(&mut buf)?;
        let (head, body) = buf.split_once("\r\n\r\n").context("Invalid response")?;
        if let Some(cfg) = profile {
            let id = read_limited(&crate::web::instance_file(cfg, port)?, 64)?;
            ensure!(
                id.len() == 32
                    && head
                        .lines()
                        .filter_map(|l| l.split_once(':'))
                        .any(|(k, v)| k.eq_ignore_ascii_case("x-arteliq-instance")
                            && v.trim().as_bytes() == id),
                "Different Arteliq profile"
            );
        }
        let product = head
            .lines()
            .any(|s| s.to_ascii_lowercase().starts_with("x-arteliq-version:"));
        if product && head.split_whitespace().nth(1) == Some("401") {
            return Ok(0);
        }
        let data: Json = serde_json::from_str(body)?;
        ensure!(
            data["name"] == "arteliq" && data["version"].is_string(),
            "Not Arteliq"
        );
        Ok(number(&data["pid"]) as u32)
    };
    read().map(Service::Dashboard).unwrap_or(Service::Other)
}
fn detach(cmd: &mut Command) -> Result<()> {
    cmd.stdin(Stdio::null());
    #[cfg(unix)]
    {
        use std::os::unix::process::CommandExt;
        // SAFETY: setsid is async-signal-safe. This function runs only between fork and exec.
        unsafe {
            cmd.pre_exec(|| {
                if libc::setsid() < 0 {
                    Err(std::io::Error::last_os_error())
                } else {
                    Ok(())
                }
            });
        }
    }
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        windows::isolate_stdio()?;
        cmd.creation_flags(0x08000000 | 0x00000200);
    }
    Ok(())
}
pub fn ensure_server(c: &Config, port: u16, config: Option<&Path>) -> Result<bool> {
    ensure!(port != 0, "Specify a TCP port");
    let lock = lock(&c.home.join(format!(".web-{port}.start.lock")))?;
    match probe_server(Some(c), port) {
        Service::Dashboard(_) => return Ok(false),
        Service::Other => bail!(
            "Порт {port} занят другим профилем Arteliq или другой программой. Укажите другой порт."
        ),
        Service::Free => {}
    }
    ensure!(
        !flag(&c["web"]["remote"]) || Auth::new(c).has_token(),
        "Сначала запустите arteliq web в терминале и сохраните одноразовый токен"
    );
    let dir = beneath(&c.home, "logs")?;
    private_dir(&dir)?;
    let path = beneath(&dir, "web.log")?;
    if path.metadata().is_ok_and(|m| m.len() > 4 * 1024 * 1024) {
        let _ = fs::rename(&path, dir.join("web.log.1"));
    }
    let log = fs::OpenOptions::new()
        .create(true)
        .append(true)
        .open(&path)?;
    let mut cmd = Command::new(env::current_exe()?);
    cmd.env("ARTEL_HOME", &c.home);
    if let Some(path) = config {
        cmd.arg("--config").arg(path.canonicalize()?);
    }
    cmd.args(["web", "--port", &port.to_string()])
        .stdout(Stdio::null())
        .stderr(log);
    detach(&mut cmd)?;
    let mut child = cmd.spawn()?;
    let start = Instant::now();
    loop {
        if let Some(code) = child.try_wait()? {
            bail!("Панель завершилась ({code}). Журнал — {}", path.display())
        }
        if let Service::Dashboard(pid) = probe_server(Some(c), port)
            && (pid == child.id() || pid == 0)
        {
            drop(lock);
            thread::spawn(move || {
                let _ = child.wait();
            });
            return Ok(true);
        }
        if start.elapsed() > Duration::from_secs(15) {
            let _ = child.kill();
            let _ = child.wait();
            bail!("Панель не ответила. Журнал — {}", path.display())
        }
        thread::sleep(Duration::from_millis(if start.elapsed().as_millis() < 40 {
            1
        } else {
            12
        }));
    }
}
fn browser() -> Option<PathBuf> {
    if let Some(bin) = env::var_os("ARTEL_BROWSER").and_then(|p| which(p.to_str()?)) {
        return Some(bin);
    }
    match env::consts::OS {
        "windows" => {
            for folder in ["LOCALAPPDATA", "ProgramFiles", "ProgramFiles(x86)"] {
                if let Some(home) = env::var_os(folder) {
                    for path in [
                        "Google/Chrome/Application/chrome.exe",
                        "Microsoft/Edge/Application/msedge.exe",
                        "BraveSoftware/Brave-Browser/Application/brave.exe",
                        "Yandex/YandexBrowser/Application/browser.exe",
                    ] {
                        let exe = PathBuf::from(&home).join(path);
                        if exe.is_file() {
                            return Some(exe);
                        }
                    }
                }
            }
        }
        "macos" => {
            for base in [
                PathBuf::from("/Applications"),
                home_dir().ok()?.join("Applications"),
            ] {
                for name in [
                    "Google Chrome",
                    "Chromium",
                    "Microsoft Edge",
                    "Brave Browser",
                    "Yandex",
                ] {
                    let bin = base.join(format!("{name}.app/Contents/MacOS/{name}"));
                    if bin.is_file() {
                        return Some(bin);
                    }
                }
            }
        }
        _ => {
            for bin in [
                "google-chrome",
                "google-chrome-stable",
                "chromium",
                "chromium-browser",
                "microsoft-edge",
                "brave-browser",
                "yandex-browser",
                "yandex-browser-stable",
                "/opt/google/chrome/chrome",
                "/snap/bin/chromium",
            ] {
                if let Some(path) = which(bin) {
                    return Some(path);
                }
            }
        }
    }
    None
}
pub fn open(c: &Config, port: u16) -> Result<()> {
    let link = format!("http://127.0.0.1:{port}/");
    let mut cmd = if let Some(b) = browser() {
        let profile = beneath(&c.home, "app-profile")?;
        private_dir(&profile)?;
        let mut cmd = Command::new(b);
        cmd.arg(format!("--app={link}"))
            .arg(format!("--user-data-dir={}", profile.display()))
            .args([
                "--no-first-run",
                "--no-default-browser-check",
                "--class=Arteliq",
            ]);
        cmd
    } else {
        let mut cmd = Command::new(if cfg!(windows) {
            "explorer.exe"
        } else if cfg!(target_os = "macos") {
            "open"
        } else {
            "xdg-open"
        });
        cmd.arg(&link);
        cmd
    };
    detach(&mut cmd)?;
    let mut browser = cmd
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn()
        .with_context(|| format!("Откройте {link} в браузере"))?;
    thread::spawn(move || {
        let _ = browser.wait();
    });
    Ok(())
}
#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn unavailable_port_never_opens_another_service() -> Result<()> {
        let listener = std::net::TcpListener::bind(("127.0.0.1", 0))?;
        let port = listener.local_addr()?.port();
        let t = thread::spawn(move || {
            let (mut socket, _) = listener.accept().unwrap();
            let mut b = [0; 1024];
            let _ = socket.read(&mut b);
            socket
                .write_all(b"HTTP/1.1 200 OK\r\nContent-Length: 4\r\n\r\nnull")
                .unwrap();
        });
        let dir = tempfile::tempdir()?;
        let cfg = Config::at(dir.path().to_owned(), None)?;
        assert!(ensure_server(&cfg, port, None).is_err());
        t.join().unwrap();
        Ok(())
    }
    #[test]
    fn first_remote_token_is_never_logged() -> Result<()> {
        let listener = std::net::TcpListener::bind(("127.0.0.1", 0))?;
        let port = listener.local_addr()?.port();
        drop(listener);
        let d = tempfile::tempdir()?;
        let c = Config::at(d.path().to_owned(), None)?
            .override_with(serde_json::json!({"web":{"remote":true}}));
        assert!(ensure_server(&c, port, None).is_err());
        assert!(!c.home.join("logs/web.log").exists());
        Ok(())
    }
}
