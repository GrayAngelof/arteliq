//! The installed provider client owns credentials. We retain only the
//! short-lived challenge in process memory until success, cancellation or expiry.
use super::*;
use crate::process::Stop;
use regex::Regex;
use std::{
    io::{Read, Write},
    process::Stdio,
    sync::{Arc, Condvar, LazyLock, Mutex, mpsc},
    thread,
    time::Duration,
};
static ANSI: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"\x1b\[[0-9;?]*[a-zA-Z]").unwrap());
static URL: LazyLock<Regex> = LazyLock::new(|| Regex::new(r#"https://[^\s<>"']+"#).unwrap());
static CODE: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"\b[A-Z0-9]{4}-[A-Z0-9]{4,6}\b").unwrap());
static MINUTES: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"expires in (\d+) minutes").unwrap());
fn challenge(rt: &str, text: &str) -> Option<Json> {
    let plain = ANSI.replace_all(text, "");
    let codex = rt == "codex";
    let link = URL
        .find_iter(&plain)
        .map(|s| s.as_str())
        .find(|s| s.contains(if codex { "/device" } else { "/oauth/authorize" }))?;
    let url = url::Url::parse(link).ok()?;
    if !url.username().is_empty() || url.password().is_some() {
        return None;
    }
    if codex {
        let code = CODE.find(&plain)?.as_str();
        let minutes = MINUTES
            .captures(&plain)
            .and_then(|m| m[1].parse::<u64>().ok())
            .unwrap_or(15)
            .min(60);
        Some(
            json!({"phase":"waiting","url":link,"code":code,"expires_at":now()+60.*minutes as f64}),
        )
    } else {
        Some(json!({"phase":"waiting","url":link,"since":now()}))
    }
}
#[derive(Default)]
struct Data {
    state: Json,
    active: Option<(Stop, mpsc::Sender<String>)>,
}
#[derive(Clone, Default)]
pub struct Login(Arc<(Mutex<Data>, Condvar)>);
fn read(mut f: impl Read + Send + 'static, tx: mpsc::SyncSender<Vec<u8>>) {
    thread::spawn(move || {
        let mut buf = [0; 4096];
        while let Ok(n) = f.read(&mut buf) {
            if n == 0 || tx.send(buf[..n].to_vec()).is_err() {
                break;
            }
        }
    });
}
impl Login {
    fn set(&self, data: Json, finish: bool) {
        let mut v = self.0.0.lock().unwrap_or_else(|e| e.into_inner());
        if v.state["phase"] != "cancelled" {
            v.state = data;
        }
        if finish {
            v.active = None
        }
        self.0.1.notify_all();
    }
    fn wait(&self, phase: &str, seconds: u64) -> Json {
        let v = self.0.0.lock().unwrap_or_else(|e| e.into_inner());
        let (v, _) = self
            .0
            .1
            .wait_timeout_while(v, Duration::from_secs(seconds), |x| {
                x.state["phase"] == phase
            })
            .unwrap_or_else(|e| e.into_inner());
        if v.state.is_null() {
            json!({"phase":"idle"})
        } else {
            v.state.clone()
        }
    }
    pub fn state(&self) -> Json {
        self.wait("", 0)
    }
    pub fn cancel(&self) -> Json {
        let mut v = self.0.0.lock().unwrap_or_else(|e| e.into_inner());
        if let Some((stop, _)) = &v.active {
            stop.cancel();
            v.state = json!({"phase":"cancelled"});
            self.0.1.notify_all();
        }
        if v.state.is_null() {
            json!({"phase":"idle"})
        } else {
            v.state.clone()
        }
    }
    pub fn submit(&self, code: &str) -> Result<Json> {
        let code = code.trim();
        ensure!(
            !code.is_empty()
                && code.len() <= 4096
                && !code.chars().any(|c| c.is_whitespace() || c.is_control()),
            "Вставьте код целиком, одной строкой"
        );
        {
            let mut d = self.0.0.lock().ok().context("Login unavailable")?;
            ensure!(d.state["phase"] == "waiting", "Вход не начат");
            d.active
                .as_ref()
                .context("Вход не начат")?
                .1
                .send(code.to_owned())
                .map_err(|_| anyhow::anyhow!("Вход завершён"))?;
            d.state = json!({"phase":"checking"});
        }
        Ok(self.wait("checking", 30))
    }
    pub fn start(&self, c: &Config, rt: &str) -> Result<Json> {
        let mut cmd = login_command(c, rt)?;
        let (send, rx) = mpsc::channel();
        let stop = Stop::default();
        let mut v = self.0.0.lock().ok().context("Login unavailable")?;
        if v.active.is_some() {
            return Ok(v.state.clone());
        }
        let claude = rt == "claude_code";
        if claude {
            cmd.env("BROWSER", "true");
        }
        process::group(&mut cmd);
        let mut child = cmd
            .stdin(if claude {
                Stdio::piped()
            } else {
                Stdio::null()
            })
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()?;
        v.active = Some((stop.clone(), send));
        v.state = json!({"phase":"starting","since":now()});
        drop(v);
        let worker = self.clone();
        let rt = rt.to_owned();
        thread::spawn(move || {
            let (tx, output) = mpsc::sync_channel(16);
            read(child.stdout.take().unwrap(), tx.clone());
            read(child.stderr.take().unwrap(), tx);
            let since = Instant::now();
            let mut text = String::new();
            let mut found = false;
            let state = loop {
                if stop.cancelled() || since.elapsed() > Duration::from_secs(1800) {
                    process::kill_group(&mut child);
                    break json!({"phase":"cancelled"});
                }
                if let Ok(code) = rx.try_recv()
                    && let Some(input) = child.stdin.as_mut()
                    && writeln!(input, "{code}")
                        .and_then(|_| input.flush())
                        .is_err()
                {
                    process::kill_group(&mut child);
                    break json!({"phase":"error","error":"Не удалось передать код клиенту"});
                }
                let frame = output.recv_timeout(Duration::from_millis(80));
                if let Ok(bytes) = frame {
                    if !found {
                        text.push_str(&String::from_utf8_lossy(&bytes));
                        if text.len() > 64 * 1024 {
                            text = tail(&text, 8000).into();
                        }
                        if let Some(challenge) = challenge(&rt, &text) {
                            worker.set(challenge, false);
                            found = true;
                            text.clear();
                        }
                    }
                } else if matches!(frame, Err(mpsc::RecvTimeoutError::Disconnected)) {
                    thread::sleep(Duration::from_millis(40));
                }
                match child.try_wait() {
                    Ok(Some(s)) if s.success() => {
                        routing::invalidate();
                        break json!({"phase":"done","at":now()});
                    }
                    Ok(Some(s)) => {
                        break json!({"phase":"error","error":format!("Вход не выполнен ({s})")});
                    }
                    Ok(None) => {}
                    Err(_) => {
                        process::kill_group(&mut child);
                        break json!({"phase":"error","error":"Клиент перестал отвечать"});
                    }
                }
            };
            worker.set(state, true);
        });
        Ok(self.wait("starting", 20))
    }
}
#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn parse_challenges_without_retaining_process_output() {
        let data=challenge("codex","Open https://example.invalid/device\n\u{1b}[32mEXAM-PLE1\u{1b}[0m\nexpires in 12 minutes\nprivate details").unwrap();
        assert_eq!(data["code"], "EXAM-PLE1");
        assert!(!data.to_string().contains("private details"));
        assert!(challenge("codex", "no link EXAM-PLE1").is_none());
        assert!(
            challenge(
                "claude_code",
                "https://example.invalid/oauth/authorize?code=abc"
            )
            .is_some()
        );
        assert!(Login::default().submit("code").is_err());
    }
}
