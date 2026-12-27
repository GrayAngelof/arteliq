//! Read only token counters for the exact CLI thread and working directory.
//! Ignore incomplete lines from an active writer and unrelated sessions.
use super::*;
use crate::config::Config;
use std::{
    env,
    fs::File,
    io::{BufReader, Seek, SeekFrom},
    path::{Path, PathBuf},
    time::Instant,
};

#[derive(Default)]
pub(super) struct Totals {
    pub id: String,
    pub billed: Usage,
}
impl Totals {
    pub fn session(&mut self, id: &str) {
        if !id.is_empty() && self.id != id {
            self.id = id.into();
            self.billed = Usage::default();
        }
    }
    pub fn delta(&self, current: Usage, per_turn: bool) -> Option<Usage> {
        if per_turn {
            Some(current)
        } else {
            current.delta(self.billed)
        }
    }
}
pub(super) struct Rollout {
    root: PathBuf,
    cwd: PathBuf,
    selected: String,
    path: Option<PathBuf>,
    offset: u64,
    latest: Option<Usage>,
    probe: Option<Instant>,
}
impl Rollout {
    pub fn new(c: &Config, cwd: &Path) -> Result<Self> {
        let home = match c["codex"]["home"].as_str().filter(|s| !s.is_empty()) {
            Some(h) if h.starts_with("~/") => home_dir()?.join(&h[2..]),
            Some(h) => PathBuf::from(h),
            None => env::var_os("CODEX_HOME")
                .map(PathBuf::from)
                .unwrap_or(home_dir()?.join(".codex")),
        };
        Ok(Self {
            root: home.join("sessions"),
            cwd: cwd.canonicalize()?,
            selected: String::new(),
            path: None,
            offset: 0,
            latest: None,
            probe: None,
        })
    }
    fn matches(&self, path: &Path, id: &str) -> Result<bool> {
        let mut reader = BufReader::new(File::open(path)?);
        let Some(line) = crate::mcp::line(&mut reader, 8_000_000)? else {
            return Ok(false);
        };
        let header: Json = serde_json::from_slice(&line)?;
        let meta = &header["payload"];
        let dir = Path::new(string(&meta["cwd"]));
        Ok(header["type"] == "session_meta"
            && meta["id"] == id
            && dir.is_absolute()
            && dir.canonicalize().is_ok_and(|p| p == self.cwd))
    }
    fn find(&self, id: &str) -> Option<PathBuf> {
        if id.len() != 36 || !id.bytes().all(|b| b.is_ascii_hexdigit() || b == b'-') {
            return None;
        }
        let suffix = format!("-{id}.jsonl");
        for entry in walkdir::WalkDir::new(&self.root)
            .min_depth(4)
            .max_depth(4)
            .into_iter()
            .flatten()
        {
            if !entry.file_type().is_file() {
                continue;
            }
            let filename = entry.file_name().to_string_lossy();
            if !filename.starts_with("rollout-") || !filename.ends_with(&suffix) {
                continue;
            }
            let path = entry.path();
            if self.matches(path, id).unwrap_or(false) {
                return Some(path.to_path_buf());
            }
        }
        None
    }
    pub fn read(&mut self, id: &str, force: bool) -> Option<Usage> {
        if id != self.selected {
            self.path = None;
            self.selected = id.to_owned();
            self.offset = 0;
            self.latest = None;
            self.probe = None;
        }
        if id.is_empty()
            || !force
                && self.probe.is_some_and(|last| {
                    last.elapsed()
                        < Duration::from_millis(if self.path.is_none() { 900 } else { 200 })
                })
        {
            return self.latest;
        }
        self.probe = Some(Instant::now());
        if self.path.is_none() {
            self.path = self.find(id);
        }
        if let Some(path) = self.path.clone() {
            let _ = self.drain(&path);
        }
        self.latest
    }
    fn drain(&mut self, path: &Path) -> Result<()> {
        let rel = path.strip_prefix(&self.root)?;
        let file = File::open(beneath(&self.root, rel)?)?;
        if file.metadata()?.len() < self.offset {
            self.offset = 0;
            self.latest = None;
        }
        let mut reader = BufReader::new(file);
        reader.seek(SeekFrom::Start(self.offset))?;
        while let Some(line) = crate::mcp::line(&mut reader, 32_000_000)? {
            if !line.ends_with(b"\n") {
                break;
            }
            self.offset += line.len() as u64;
            if !line.windows(13).any(|s| s == b"\"token_count\"") {
                continue;
            }
            let Ok(event) = serde_json::from_slice::<Json>(&line) else {
                continue;
            };
            if event["type"] == "event_msg"
                && event["payload"]["type"] == "token_count"
                && let Some(u) = Usage::codex(&event["payload"]["info"]["total_token_usage"])
                && self.latest.is_none_or(|prev| u.delta(prev).is_some())
            {
                self.latest = Some(u);
            }
        }
        Ok(())
    }
}
#[cfg(test)]
mod tests {
    use super::*;
    use std::{fs, io::Write};
    #[test]
    fn resume_subtracts_all_three_cumulative_counters() {
        let mut totals = Totals::default();
        totals.session("same");
        totals.billed = Usage {
            input_tokens: 21,
            output_tokens: 14,
            cached: 150,
            cost_usd: 0.,
        };
        let fresh = Usage {
            input_tokens: 24,
            output_tokens: 18,
            cached: 205,
            cost_usd: 0.,
        };
        let d = totals.delta(fresh, false).unwrap();
        assert_eq!((d.input_tokens, d.output_tokens, d.cached), (3, 4, 55));
        assert_eq!(totals.delta(fresh, true), Some(fresh));
        assert!(totals.delta(d, false).is_none());
        totals.session("different");
        assert_eq!(totals.delta(fresh, false), Some(fresh));
    }
    #[test]
    fn counters_bound_to_thread_cwd_and_complete_lines() -> Result<()> {
        let t = tempfile::tempdir()?;
        let c = Config::at(t.path().join("project"), None)?
            .override_with(json!({"codex":{"home":t.path()}}));
        let mut r = Rollout::new(&c, t.path())?;
        let folder = t.path().join("sessions/2026/12/01");
        fs::create_dir_all(&folder)?;
        let id = "00000001-0002-0003-0004-000000000005";
        let path = folder.join(format!("rollout-t-{id}.jsonl"));
        let head =
            |d: &Path| json!({"type":"session_meta","payload":{"id":id,"cwd":d}}).to_string();
        let row = |n: u64| {
            json!({"type":"event_msg","payload":{"type":"token_count","info":{"total_token_usage":{"input_tokens":n,"cached_input_tokens":2,"output_tokens":1}}}}).to_string()
        };
        fs::write(&path, format!("{}\n{}\n", head(&folder), row(99)))?;
        assert!(r.read(id, true).is_none());
        fs::write(
            &path,
            format!("{}\n{}\n{}", head(t.path()), row(10), row(20)),
        )?;
        assert_eq!(r.read(id, true).unwrap().input_tokens, 8);
        writeln!(
            fs::OpenOptions::new().append(true).open(&path)?,
            "\n{}",
            row(6)
        )?;
        assert_eq!(r.read(id, true).unwrap().input_tokens, 18);
        assert!(r.read("../other", true).is_none());
        Ok(())
    }
}
