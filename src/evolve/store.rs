//! Durable local experiment ledger and exclusive, restartable controller.
use super::*;
use crate::{events, journal};
use std::{sync::mpsc, thread};
#[derive(Clone)]
pub struct Store {
    pub repo: PathBuf,
    pub dir: PathBuf,
    pub cfg: Config,
}
pub struct Lease {
    _file: fs::File,
    beat: PathBuf,
    stop: mpsc::Sender<()>,
    handle: Option<thread::JoinHandle<()>>,
}
impl Drop for Lease {
    fn drop(&mut self) {
        let _ = self.stop.send(());
        if let Some(h) = self.handle.take() {
            let _ = h.join();
        }
        let _ = fs::remove_file(&self.beat);
    }
}
pub fn valid_sha(s: &str) -> bool {
    matches!(s.len(), 40 | 64) && s.bytes().all(|v| v.is_ascii_hexdigit())
}
pub fn current(repo: &Path) -> Result<String> {
    let v = git(repo, &["rev-parse", "--verify", "HEAD"])?;
    ensure!(valid_sha(&v), "invalid HEAD");
    Ok(v)
}
pub fn branch(repo: &Path) -> Result<String> {
    let v = git(repo, &["symbolic-ref", "--short", "HEAD"])
        .context("a checked-out branch is required")?;
    ensure!(!v.starts_with('-') && !v.is_empty(), "invalid branch");
    Ok(v)
}
pub fn clean(repo: &Path) -> Result<()> {
    ensure!(
        git(
            repo,
            &["status", "--porcelain=v1", "--untracked-files=normal"]
        )?
        .is_empty(),
        "commit or stash current changes before evolving the checkout"
    );
    Ok(())
}
fn directory(home: &Path, repo: &Path) -> Result<PathBuf> {
    let name = repo
        .file_name()
        .and_then(|s| s.to_str())
        .context("missing repository name")?;
    ensure!(
        component(name) && name != "references",
        "invalid repository name"
    );
    let path = beneath(home, Path::new("evolution").join(name))?;
    let state = beneath(&path, "state.json")?;
    if state.is_file()
        && let Some(old) = read_json(&state)?["repo"].as_str()
        && Path::new(old) != repo
    {
        return beneath(
            home,
            Path::new("evolution").join(format!(
                "{name}-{}",
                &sha(repo.to_string_lossy().as_bytes())[..10]
            )),
        );
    }
    Ok(path)
}
impl Store {
    pub fn open(cfg: &Config, repo: &Path) -> Result<Self> {
        let repo = repository(repo)?;
        let dir = directory(&cfg.home, &repo)?;
        ensure!(
            !dir.starts_with(&repo),
            "ARTEL_HOME must be outside the source checkout"
        );
        private_dir(&dir)?;
        Ok(Self {
            cfg: cfg.clone(),
            dir,
            repo,
        })
    }
    pub fn claim(&self) -> Result<Lease> {
        let f = try_lock(&beneath(&self.dir, "controller.lock")?)?
            .context("an evolution controller already owns this repository")?;
        let beat = beneath(&self.dir, "heartbeat.json")?;
        let tick = beat.clone();
        let (stop, recv) = mpsc::channel();
        write_json(&beat, &json!({"pid":std::process::id(),"at":now()}))?;
        let handle = thread::Builder::new()
            .name("evolution-heartbeat".into())
            .spawn(move || {
                while recv.recv_timeout(Duration::from_secs(10))
                    == Err(mpsc::RecvTimeoutError::Timeout)
                {
                    let _ = write_json(&tick, &json!({"pid":std::process::id(),"at":now()}));
                }
            })?;
        Ok(Lease {
            _file: f,
            beat,
            stop,
            handle: Some(handle),
        })
    }
    pub fn state(&self) -> Result<Json> {
        let path = beneath(&self.dir, "state.json")?;
        if path.exists() {
            let data = read_json(&path)?;
            ensure!(
                data["repo"] == json!(self.repo),
                "experiment belongs to another checkout"
            );
            Ok(data)
        } else {
            Ok(
                json!({"repo":self.repo,"main":branch(&self.repo)?,"generation":0,"protocol":"native-1"}),
            )
        }
    }
    pub fn save(&self, state: &Json) -> Result<()> {
        ensure!(state["repo"] == json!(self.repo), "mismatched work tree");
        write_json(&beneath(&self.dir, "state.json")?, state)
    }
    pub fn record(&self, kind: &str, mut data: Json) -> Result<Json> {
        ensure!(data.is_object(), "ledger row must be an object");
        data["kind"] = json!(kind);
        data["id"] = json!(&uid()[..12]);
        data["ts"] = json!(now());
        events::clean(&mut data);
        journal::append(&beneath(&self.dir, "ledger.jsonl")?, &data)?;
        Ok(data)
    }
    pub fn ledger(&self) -> Result<Vec<Json>> {
        journal::tail_rows(&beneath(&self.dir, "ledger.jsonl")?, usize::MAX)
    }
    pub fn name(&self, prefix: &str) -> Result<String> {
        ensure!(
            prefix.starts_with("evolve/")
                && prefix
                    .chars()
                    .all(|c| c.is_ascii_alphanumeric() || "/_-".contains(c)),
            "invalid experiment branch"
        );
        for n in 0..1000 {
            let candidate = if n == 0 {
                prefix.to_owned()
            } else {
                format!("{prefix}-{n}")
            };
            let full = format!("refs/heads/{candidate}");
            if git(&self.repo, &["for-each-ref", "--format=%(refname)", &full])?.is_empty() {
                return Ok(candidate);
            }
        }
        bail!("too many branches for {prefix}")
    }
    pub fn tree(&self, revision: &str) -> Result<Tree> {
        ensure!(valid_sha(revision), "invalid revision");
        let path = beneath(&self.dir, Path::new("worktrees").join(uid()))?;
        private_dir(path.parent().unwrap())?;
        let pathstr = path.to_str().context("invalid path")?;
        git(
            &self.repo,
            &["worktree", "add", "-q", "--detach", pathstr, revision],
        )?;
        Ok(Tree {
            repo: self.repo.clone(),
            path,
        })
    }
}
pub struct Tree {
    repo: PathBuf,
    pub path: PathBuf,
}
impl Drop for Tree {
    fn drop(&mut self) {
        if let Some(s) = self.path.to_str() {
            let _ = git(&self.repo, &["worktree", "remove", "--force", s]);
        }
    }
}
impl Tree {
    pub fn commit(&self, name: &str, subject: &str) -> Result<String> {
        ensure!(
            name.starts_with("evolve/")
                && name
                    .chars()
                    .all(|c| c.is_ascii_alphanumeric() || "/_-".contains(c)),
            "invalid branch"
        );
        git(&self.path, &["add", "--all", "--", "."])?;
        ensure!(
            !git(&self.path, &["diff", "--cached", "--name-only"])?.is_empty(),
            "no changes to commit"
        );
        git(
            &self.path,
            &[
                "commit",
                "--no-verify",
                "-q",
                "-m",
                clip(&subject.replace(['\r', '\n'], " "), 140),
            ],
        )?;
        let sha = current(&self.path)?;
        git(&self.path, &["branch", name, &sha])?;
        Ok(sha)
    }
    pub fn pick(&self, sha: &str) -> Result<()> {
        ensure!(valid_sha(sha), "invalid revision");
        git(&self.path, &["cherry-pick", "--no-commit", sha])?;
        Ok(())
    }
}
fn files<T>(dir: &Path, op: impl Fn(&Path) -> Result<Option<T>>) -> Result<Vec<T>> {
    if !dir.is_dir() || dir.is_symlink() {
        return Ok(vec![]);
    }
    let mut paths = fs::read_dir(dir)?.collect::<std::io::Result<Vec<_>>>()?;
    paths.sort_by_key(|p| p.file_name());
    let mut out = vec![];
    for p in paths {
        if !p.file_type()?.is_symlink()
            && let Some(v) = op(&p.path())?
        {
            out.push(v)
        }
    }
    Ok(out)
}
pub fn stores(cfg: &Config) -> Result<Vec<PathBuf>> {
    files(&beneath(&cfg.home, "evolution")?, |p| {
        Ok((p.is_dir() && beneath(p, "state.json")?.is_file()).then(|| p.to_owned()))
    })
}
fn public_row(v: &Json) -> Json {
    let mut out = json!({});
    for k in [
        "id",
        "kind",
        "ts",
        "generation",
        "branch",
        "sha",
        "commit",
        "champion",
        "decision",
        "accepted",
        "score",
        "reason",
        "delta",
        "summary",
        "phase",
        "runtime",
        "spent",
        "source",
        "roadmap_added",
        "winner",
        "title",
        "status",
        "test_summary",
        "cost_usd",
        "tokens",
        "retry_at",
    ] {
        if let Some(value) = v.get(k) {
            out[k] = value.clone()
        }
    }
    if v["hypothesis"]["title"].is_string() {
        out["hypothesis"] = json!({"title":v["hypothesis"]["title"]})
    }
    events::clean(&mut out);
    out
}
fn view(d: &Path, remote: bool) -> Result<Json> {
    let raw = read_json(&beneath(d, "state.json")?)?;
    let mut state = public_row(&raw);
    state["main"] = raw["main"].clone();
    let name = d.file_name().unwrap_or_default().to_string_lossy();
    let mut branches = vec![];
    let repo = Path::new(string(&raw["repo"]));
    if repo.is_absolute() && repo.join(".git").exists() {
        if !remote {
            state["repo"] = raw["repo"].clone();
        }
        let main = string(&raw["main"]);
        if !main.is_empty() && !main.contains(['\n', ' ']) {
            state["champion"] = json!(
                git(
                    repo,
                    &[
                        "rev-parse",
                        "--short",
                        "--verify",
                        "--end-of-options",
                        &format!("refs/heads/{main}")
                    ]
                )
                .unwrap_or_default()
            );
        }
        for ln in git(
            repo,
            &[
                "for-each-ref",
                "--format=%(refname:short)|%(objectname:short)|%(subject)",
                "refs/heads/evolve/",
            ],
        )
        .unwrap_or_default()
        .lines()
        {
            let mut f = ln.splitn(3, '|');
            branches.push(json!({"name":f.next(),"sha":f.next(),"subject":f.next()}))
        }
    }
    let hb = read_json(&beneath(d, "heartbeat.json")?).unwrap_or_default();
    let alive = hb["at"]
        .as_f64()
        .is_some_and(|t| (0.0..60.).contains(&(now() - t)));
    state["process"] = json!({"alive":alive,"pid":hb["pid"],"beat":hb["at"]});
    let ledger = journal::tail_rows(&beneath(d, "ledger.jsonl")?, 500)?
        .iter()
        .map(public_row)
        .collect::<Vec<_>>();
    let absorb = files(&beneath(d, "absorb")?, |p| {
        if p.extension().is_some_and(|s| s == "json") && p.is_file() {
            return Ok(Some(public_row(&read_json(p)?)));
        }
        Ok(None)
    })?;
    let diagnosis = if remote {
        String::new()
    } else {
        files(d, |p| {
            Ok((p.is_file()
                && p.file_name()
                    .unwrap_or_default()
                    .to_string_lossy()
                    .ends_with("-diagnosis.md"))
            .then(|| p.to_owned()))
        })?
        .last()
        .and_then(|p| read_limited(p, 512 * 1024).ok())
        .map(|s| String::from_utf8_lossy(&s).into_owned())
        .unwrap_or_default()
    };
    let mut result = json!({"name":name,"state":state,"ledger":ledger,"absorb":absorb,"branches":branches,"diagnosis":diagnosis});
    events::clean(&mut result);
    Ok(result)
}
pub fn views(cfg: &Config, remote: bool) -> Result<Json> {
    let mut out = vec![];
    for d in stores(cfg)? {
        match view(&d,remote){
            Ok(row)=>out.push(row),
            Err(_)=>out.push(json!({"name":d.file_name().unwrap_or_default().to_string_lossy(),"error":"Cannot read experiment journal"}))
        }
    }
    Ok(json!(out))
}

#[cfg(test)]
pub fn fixture(base: &Path) -> Result<Store> {
    let repo = base.join("sample");
    fs::create_dir_all(&repo)?;
    git(&repo, &["init", "-q", "-b", "main"])?;
    git(&repo, &["config", "user.name", "Local verification"])?;
    git(
        &repo,
        &["config", "user.email", "verification@example.invalid"],
    )?;
    fs::write(repo.join("README.md"), "Project\n")?;
    fs::write(repo.join("roadmap.yaml"), "pillars: []\nitems: []\n")?;
    git(&repo, &["add", "--", "."])?;
    git(&repo, &["commit", "-q", "-m", "initial"])?;
    Store::open(
        &Config::at(base.join("home"), None)?.override_with(
            json!({"provider":"scripted","runtime":"native","sandbox":{"mode":"off"}}),
        ),
        &repo,
    )
}
#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn isolated_worktree_and_controller_retain_only_committed_experiment() -> Result<()> {
        let t = tempfile::tempdir()?;
        let store = fixture(t.path())?;
        let base = current(&store.repo)?;
        let lease = store.claim()?;
        assert!(store.claim().is_err());
        store.save(&store.state()?)?;
        let tree = store.tree(&base)?;
        fs::write(tree.path.join("candidate.md"), "example")?;
        let name = store.name("evolve/g1-1")?;
        let commit = tree.commit(&name, "candidate")?;
        let path = tree.path.clone();
        drop(tree);
        assert!(!path.exists());
        assert_ne!(store.name("evolve/g1-1")?, name);
        assert_eq!(current(&store.repo)?, base);
        assert!(!store.repo.join("candidate.md").exists());
        store.record(
            "candidate",
            json!({"branch":name,"commit":commit,"token":"private-marker"}),
        )?;
        let records = views(&store.cfg, true)?;
        assert_eq!(records[0]["state"]["process"]["alive"], true);
        assert!(records[0]["state"]["repo"].is_null());
        assert_eq!(records[0]["branches"][0]["name"], name);
        assert!(!store.ledger()?[0].to_string().contains("private-marker"));
        drop(lease);
        assert_eq!(
            views(&store.cfg, false)?[0]["state"]["process"]["alive"],
            false
        );
        assert!(store.claim().is_ok());
        Ok(())
    }
}
