use super::private;
use serde_json::Value;
use std::{
    env,
    ffi::OsString,
    fs,
    io::{self, Read, Write},
    net::{Ipv4Addr, SocketAddr, TcpStream},
    os::unix::{fs::PermissionsExt, process::CommandExt},
    path::{Path, PathBuf},
    process::{Command, Stdio},
    thread::sleep,
    time::{Duration, Instant},
};

#[derive(Debug, Default)]
pub struct Options {
    port: u16,
    print: bool,
    no_start: bool,
}
pub fn parse(args: &[OsString]) -> Option<Options> {
    let mut options = Options {
        port: super::default_port(),
        ..Default::default()
    };
    let mut iter = args.iter();
    while let Some(a) = iter.next() {
        match a.to_str()? {
            "--print" => options.print = true,
            "--no-start" => options.no_start = true,
            arg => {
                let port = if arg == "--port" {
                    iter.next()?.to_str()?
                } else {
                    arg.strip_prefix("--port=")?
                };
                options.port = port.parse().ok()?;
            }
        }
    }
    Some(options)
}

#[derive(Debug, PartialEq)]
enum State {
    Free,
    Dashboard,
    Occupied,
}

fn identify(mut socket: TcpStream, port: u16) -> io::Result<bool> {
    let timeout = Duration::from_secs(2);
    let end = Instant::now() + timeout;
    socket.set_write_timeout(Some(timeout))?;
    write!(
        socket,
        "GET /manifest.webmanifest HTTP/1.0\r\nHost: 127.0.0.1:{port}\r\nConnection: close\r\n\r\n"
    )?;
    let mut bytes = Vec::new();
    let mut chunk = [0; 4096];
    while bytes.len() < 32768 && Instant::now() < end {
        socket.set_read_timeout(Some(end.saturating_duration_since(Instant::now())))?;
        let count = socket.read(&mut chunk)?;
        if count == 0 {
            break;
        }
        bytes.extend_from_slice(&chunk[..count]);
    }
    let Ok(text) = std::str::from_utf8(&bytes) else {
        return Ok(false);
    };
    let Some((headers, body)) = text.split_once("\r\n\r\n") else {
        return Ok(false);
    };
    Ok(headers
        .lines()
        .next()
        .and_then(|s| s.split_whitespace().nth(1))
        == Some("200")
        && serde_json::from_str::<Value>(body).is_ok_and(|m| m["name"] == "Arteliq"))
}
fn probe(port: u16) -> State {
    let addr = SocketAddr::from((Ipv4Addr::LOCALHOST, port));
    match TcpStream::connect_timeout(&addr, Duration::from_millis(250)) {
        Ok(s) => {
            if identify(s, port).unwrap_or(false) {
                State::Dashboard
            } else {
                State::Occupied
            }
        }
        Err(e) if e.kind() == io::ErrorKind::ConnectionRefused => State::Free,
        _ => State::Occupied,
    }
}

fn detached(program: &Path) -> Command {
    let mut cmd = Command::new(program);
    cmd.stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null());
    // SAFETY: setsid is async-signal-safe; no heap access in the child.
    unsafe {
        cmd.pre_exec(|| {
            if libc::setsid() < 0 {
                Err(io::Error::last_os_error())
            } else {
                Ok(())
            }
        });
    }
    cmd
}

struct Lock(PathBuf);
impl Drop for Lock {
    fn drop(&mut self) {
        let _ = fs::remove_file(&self.0);
    }
}
fn acquire(home: &Path) -> io::Result<Option<Lock>> {
    // Same hard-link protocol as artel.desktop. Delegate stale PID handling to it.
    let lock = home.join("web.start.lock");
    let pid = std::process::id();
    let mine = home.join(format!("web.start.lock.{pid}.rust"));
    let mut f = fs::File::create_new(&mine)?;
    let _tmp = Lock(mine.clone());
    write!(f, "{pid}")?;
    match fs::hard_link(mine, &lock) {
        Ok(()) => Ok(Some(Lock(lock))),
        Err(e) if e.kind() == io::ErrorKind::AlreadyExists => Ok(None),
        Err(e) => Err(e),
    }
}
fn ensure(home: &Path, py: &Path, port: u16) -> io::Result<bool> {
    match probe(port) {
        State::Dashboard => return Ok(true),
        State::Occupied => {
            return Err(io::Error::other(format!(
                "порт {port} занят другой программой"
            )))
        }
        State::Free => {}
    }
    let Some(_lock) = acquire(home)? else {
        return Ok(false);
    };
    if probe(port) != State::Free {
        return Ok(false);
    }
    let mut child = detached(&env::current_exe()?)
        .env("ARTELIQ_PYTHON", py)
        .args(["__desktop-web", "--port"])
        .arg(port.to_string())
        .spawn()?;
    let end = Instant::now() + Duration::from_secs(30);
    let log = home.join("logs/web.log");
    while Instant::now() < end {
        if let Some(status) = child.try_wait()? {
            if status.code() == Some(72) {
                return Ok(false);
            }
            return Err(io::Error::other(format!(
                "панель завершилась ({status}), журнал: {}",
                log.display()
            )));
        }
        if probe(port) == State::Dashboard {
            println!("Панель запущена в фоне, журнал: {}", log.display());
            return Ok(true);
        }
        sleep(Duration::from_millis(10));
    }
    Err(io::Error::other(format!(
        "панель не ответила за 30 с, журнал: {}",
        log.display()
    )))
}
fn browser() -> Option<PathBuf> {
    let path = env::var_os("PATH")?;
    for name in [
        "google-chrome",
        "google-chrome-stable",
        "chromium",
        "chromium-browser",
        "microsoft-edge",
        "microsoft-edge-stable",
        "yandex-browser",
        "yandex-browser-beta",
        "brave-browser",
        "brave",
    ] {
        for dir in env::split_paths(&path) {
            let exe = dir.join(name);
            if exe
                .metadata()
                .is_ok_and(|m| m.is_file() && m.permissions().mode() & 0o111 != 0)
            {
                return Some(exe);
            }
        }
    }
    None
}

pub fn activate(home: &Path, py: &Path, opts: Options) -> io::Result<Option<i32>> {
    let url = format!("http://127.0.0.1:{}/", opts.port);
    if opts.print {
        println!("{url}");
        return Ok(Some(0));
    }
    let Some(exe) = browser() else {
        return Ok(None);
    };
    if opts.port == 0 || home.as_os_str().is_empty() {
        return Ok(None);
    }
    private(home)?;
    if !opts.no_start && !ensure(home, py, opts.port)? {
        return Ok(None);
    }
    let profile = home.join("app-profile");
    private(&profile)?;
    let mut arg = OsString::from("--user-data-dir=");
    arg.push(profile);
    detached(&exe)
        .arg(format!("--app={url}"))
        .arg(arg)
        .spawn()?;
    Ok(Some(0))
}
