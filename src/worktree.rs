//! An independent Git repository per project. Never ask Git to discover the
//! repository via a worker-controlled .git file. Only a reviewed head can land.
use crate::{
    Result,
    process::{self, Output},
    project::Project,
    util::*,
};
use anyhow::{Context, bail, ensure};
use std::{
    fs,
    path::{Path, PathBuf},
    process::Command,
};
#[derive(Clone, Debug)]
pub struct Isolation {
    git: PathBuf,
    base: PathBuf,
    shared: PathBuf,
    mutex: PathBuf,
}
#[derive(Debug, PartialEq, Eq)]
pub enum Integration {
    Candidate(String),
    Conflict(Vec<String>),
}
#[derive(Debug, PartialEq, Eq)]
pub enum Acceptance {
    Merged,
    Stale,
    Conflict(Vec<String>),
}
fn git(cwd: &Path) -> Command {
    let mut cmd = Command::new("git");
    cmd.current_dir(cwd)
        .env("GIT_TERMINAL_PROMPT", "0")
        .env("GIT_CONFIG_NOSYSTEM", "1")
        .env(
            "GIT_CONFIG_GLOBAL",
            if cfg!(windows) { "NUL" } else { "/dev/null" },
        );
    for (k, _) in std::env::vars_os() {
        if k.to_string_lossy().starts_with("GIT_")
            && !matches!(
                k.to_str(),
                Some("GIT_TERMINAL_PROMPT" | "GIT_CONFIG_NOSYSTEM" | "GIT_CONFIG_GLOBAL")
            )
        {
            cmd.env_remove(k);
        }
    }
    for opt in [
        "user.name=artel",
        "user.email=artel@localhost",
        "core.autocrlf=false",
        "core.quotepath=false",
        "gc.auto=0",
        "commit.gpgsign=false",
        "core.fsmonitor=false",
        "advice.detachedHead=false",
        "core.hooksPath=/dev/null",
        "protocol.file.allow=never",
    ] {
        cmd.args(["-c", opt]);
    }
    cmd
}
fn checked(mut command: Command) -> Result<String> {
    Ok(process::run(&mut command, 300)?
        .checked()?
        .trim()
        .to_owned())
}
fn object_id(s: &str) -> bool {
    matches!(s.len(), 40 | 64) && s.bytes().all(|c| c.is_ascii_hexdigit())
}
fn branch(id: &str) -> Result<String> {
    ensure!(
        component(id)
            && !id.starts_with(['.', '-'])
            && !id.ends_with(['.', '/'])
            && !id.ends_with(".lock")
            && !id.contains("..")
            && id.chars().all(|c| c.is_alphanumeric() || "-_.".contains(c)),
        "Invalid task branch"
    );
    Ok(format!("task/{id}"))
}
impl Isolation {
    pub fn new(p: &Project) -> Result<Self> {
        ensure!(which("git").is_some(), "Git is required for task isolation");
        let ctx = Self {
            git: beneath(&p.root, "isolation.git")?,
            base: beneath(&p.root, "worktrees")?,
            mutex: p.root.join(".isolation.lock"),
            shared: p.shared.canonicalize()?,
        };
        let _g = lock(&ctx.mutex)?;
        ensure!(
            !ctx.git.starts_with(&ctx.shared),
            "Isolation data must be outside the work directory"
        );
        fs::create_dir_all(&ctx.git)?;
        fs::create_dir_all(&ctx.base)?;
        if !ctx.git.join("HEAD").exists() {
            let mut init = git(&ctx.git);
            init.args(["init", "-q", "--bare", "--initial-branch=main"])
                .arg(&ctx.git);
            checked(init)?;
        }
        atomic(
            &ctx.git.join("info/exclude"),
            ".git\n__pycache__\n.pytest_cache\n.ruff_cache\n.mypy_cache\n",
        )?;
        Ok(ctx)
    }
    fn repo(&self, args: &[&str]) -> Command {
        let mut c = git(&self.git);
        c.arg("--git-dir").arg(&self.git).args(args);
        c
    }
    fn main(&self, args: &[&str]) -> Command {
        let mut c = git(&self.shared);
        c.arg("--git-dir")
            .arg(&self.git)
            .arg("--work-tree")
            .arg(&self.shared)
            .args(args);
        c
    }
    pub fn path(&self, id: &str) -> Result<PathBuf> {
        branch(id)?;
        beneath(&self.base, id)
    }
    fn admin(&self, id: &str) -> Result<PathBuf> {
        let path = self.path(id)?.canonicalize()?;
        ensure!(
            path.starts_with(self.base.canonicalize()?),
            "Worktree outside project"
        );
        for d in fs::read_dir(self.git.join("worktrees"))? {
            let d = d?;
            if !d.file_type()?.is_dir() {
                continue;
            }
            let Ok(data) = fs::read_to_string(d.path().join("gitdir")) else {
                continue;
            };
            if Path::new(data.trim())
                .parent()
                .and_then(|p| p.canonicalize().ok())
                .as_ref()
                == Some(&path)
            {
                return Ok(d.path());
            }
        }
        bail!("Worktree {id} is not registered")
    }
    fn wt(&self, id: &str, args: &[&str]) -> Result<Command> {
        let path = self.path(id)?;
        let mut c = git(&path);
        c.arg("--git-dir")
            .arg(self.admin(id)?)
            .arg("--work-tree")
            .arg(path)
            .args(args);
        Ok(c)
    }
    fn rev(&self, reference: &str) -> Result<Option<String>> {
        let mut cmd = self.repo(&[
            "rev-parse",
            "--verify",
            "-q",
            &format!("{reference}^{{commit}}"),
        ]);
        let out = process::run(&mut cmd, 60)?;
        if out.code == 1 {
            return Ok(None);
        }
        let hash = out.checked()?.trim().to_string();
        ensure!(object_id(&hash), "Invalid Git revision");
        Ok(Some(hash))
    }
    pub fn revision(&self, id: &str) -> Result<String> {
        self.rev(&branch(id)?)?.context("Task revision unavailable")
    }
    fn status(mut c: Command) -> Result<Output> {
        process::run(&mut c, 120)
    }
    fn dirty(c: Command) -> Result<bool> {
        let out = Self::status(c)?;
        match out.code {
            0 => Ok(false),
            1 => Ok(true),
            _ => bail!("Index check: {}", out.stderr),
        }
    }
    fn sync(&self) -> Result<String> {
        checked(self.main(&["add", "-A"]))?;
        if self.rev("main")?.is_none()
            || Self::dirty(self.main(&["diff", "--cached", "--quiet", "HEAD"]))?
        {
            checked(self.main(&[
                "commit",
                "-q",
                "--allow-empty",
                "--no-verify",
                "-m",
                "artel: shared deliverables",
            ]))?;
        }
        self.rev("main")?.context("No shared branch")
    }
    fn ensure_inner(&self, id: &str) -> Result<PathBuf> {
        self.sync()?;
        let path = self.path(id)?;
        let branch = branch(id)?;
        if path.exists() {
            self.admin(id)?;
            return Ok(path);
        }
        checked(self.repo(&["worktree", "prune"]))?;
        let mut cmd = self.repo(&["worktree", "add", "-q"]);
        if self.rev(&branch)?.is_none() {
            cmd.args(["-b", &branch]).arg(&path).arg("main");
        } else {
            cmd.arg(&path).arg(&branch);
        }
        checked(cmd)?;
        self.admin(id)?;
        Ok(path)
    }
    pub fn ensure(&self, id: &str) -> Result<(PathBuf, String)> {
        let _g = lock(&self.mutex)?;
        let path = self.ensure_inner(id)?;
        let base = checked(self.repo(&["merge-base", "main", &branch(id)?]))?;
        Ok((path, base))
    }
    fn conflicts(&self, id: &str) -> Result<Vec<String>> {
        let candidates = checked(self.wt(id, &["diff", "--name-only", "--diff-filter=U", "-z"])?)?;
        let mut found = Vec::new();
        for name in candidates.split('\0').filter(|s| !s.is_empty()) {
            let p = beneath(&self.path(id)?, name)?;
            if p.is_file()
                && String::from_utf8_lossy(&fs::read(p)?)
                    .lines()
                    .any(|s| s.starts_with("<<<<<<< ") || s.starts_with(">>>>>>> "))
            {
                found.push(name.to_string());
            }
        }
        Ok(found)
    }
    fn prepare(&self, id: &str) -> Result<Integration> {
        self.ensure_inner(id)?;
        let conflicts = self.conflicts(id)?;
        if !conflicts.is_empty() {
            return Ok(Integration::Conflict(conflicts));
        }
        let expected = branch(id)?;
        let pointed = checked(self.wt(id, &["symbolic-ref", "--short", "HEAD"])?)?;
        ensure!(pointed == expected, "Task changed its branch");
        checked(self.wt(id, &["add", "-A"])?)?;
        if Self::dirty(self.wt(id, &["diff", "--cached", "--quiet", "HEAD"])?)?
            || self.admin(id)?.join("MERGE_HEAD").is_file()
        {
            checked(self.wt(
                id,
                &[
                    "commit",
                    "-q",
                    "--no-verify",
                    "-m",
                    &format!("artel: task {id}"),
                ],
            )?)?;
        }
        self.sync()?;
        let integration = Self::status(self.wt(id, &["merge", "--no-edit", "-q", "main"])?)?;
        if !integration.success() {
            let left = checked(self.wt(id, &["diff", "--name-only", "--diff-filter=U", "-z"])?)?;
            if left.is_empty() {
                let _ = Self::status(self.wt(id, &["merge", "--abort"])?);
                bail!("Failed to update worktree: {}", integration.stderr.trim());
            }
            return Ok(Integration::Conflict(
                left.split('\0')
                    .filter(|s| !s.is_empty())
                    .map(str::to_owned)
                    .collect(),
            ));
        }
        Ok(Integration::Candidate(self.revision(id)?))
    }
    pub fn integrate(&self, id: &str) -> Result<Integration> {
        let _g = lock(&self.mutex)?;
        self.prepare(id)
    }
    pub fn diff(&self, id: &str) -> Result<Vec<String>> {
        let data = checked(self.wt(id, &["diff", "--name-only", "-z", "main"])?)?;
        Ok(data
            .split('\0')
            .filter(|s| !s.is_empty())
            .map(str::to_owned)
            .collect())
    }
    pub fn base_intact(&self, id: &str, base: &str) -> Result<bool> {
        if !object_id(base) {
            return Ok(false);
        }
        Ok(
            Self::status(self.repo(&["merge-base", "--is-ancestor", base, &branch(id)?]))?
                .success(),
        )
    }
    pub fn export_base(&self, id: &str, base: &str, dest: &Path) -> Result<()> {
        let _g = lock(&self.mutex)?;
        ensure!(self.base_intact(id, base)?, "Untrusted base");
        fs::create_dir_all(dest)?;
        ensure!(
            !dest.is_symlink() && fs::read_dir(dest)?.next().is_none(),
            "Destination must be empty"
        );
        let index = tempfile::tempdir_in(&self.git)?;
        let mut read = self.repo(&["read-tree", base]);
        read.env("GIT_INDEX_FILE", index.path().join("index"));
        checked(read)?;
        let mut checkout = git(dest);
        checkout
            .arg("--git-dir")
            .arg(&self.git)
            .arg("--work-tree")
            .arg(dest.canonicalize()?)
            .args(["checkout-index", "--all"]);
        checkout.env("GIT_INDEX_FILE", index.path().join("index"));
        checked(checkout)?;
        Ok(())
    }
    pub fn accept(&self, id: &str, reviewed: &str) -> Result<Acceptance> {
        let _g = lock(&self.mutex)?;
        let head = match self.prepare(id)? {
            Integration::Conflict(paths) => return Ok(Acceptance::Conflict(paths)),
            Integration::Candidate(rev) => rev,
        };
        let old = self.sync()?;
        if head != reviewed || !self.base_intact(id, &old)? {
            return Ok(Acceptance::Stale);
        }
        if old != head {
            checked(self.main(&["read-tree", "-m", "-u", &old, &head]))?;
            if let Err(e) = checked(self.repo(&["update-ref", "refs/heads/main", &head, &old])) {
                let _ = checked(self.main(&["read-tree", "-m", "-u", &head, &old]));
                return Err(e);
            }
        }
        // Cleanup only if Git still owns this registered worktree. Preserve unexpected local files.
        if self.admin(id).is_ok() {
            let mut drop = self.repo(&["worktree", "remove"]);
            drop.arg(self.path(id)?);
            if checked(drop).is_ok() {
                let _ = checked(self.repo(&["branch", "-d", &branch(id)?]));
            }
        }
        Ok(Acceptance::Merged)
    }
    pub fn discard(&self, id: &str) -> Result<()> {
        let _g = lock(&self.mutex)?;
        self.admin(id)?;
        self.sync()?;
        if self.admin(id)?.join("MERGE_HEAD").exists() {
            checked(self.wt(id, &["merge", "--abort"])?)?;
        }
        checked(self.wt(id, &["reset", "--hard", "main"])?)?;
        checked(self.wt(id, &["clean", "-q", "-fd"])?)?;
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{config::Config, project::Create};
    fn setup() -> Result<(tempfile::TempDir, Project, Isolation)> {
        let d = tempfile::tempdir()?;
        let c = Config::at(d.path().to_owned(), None)?;
        let p = Project::create(&c, "Merge test", Create::default())?;
        fs::write(p.shared.join("base"), "v1\n")?;
        let iso = Isolation::new(&p)?;
        Ok((d, p, iso))
    }
    fn head(i: &Isolation, id: &str) -> Result<String> {
        match i.integrate(id)? {
            Integration::Candidate(x) => Ok(x),
            _ => bail!("Conflict"),
        }
    }
    #[test]
    fn only_reviewed_revision_lands() -> Result<()> {
        let (_d, p, i) = setup()?;
        assert!(i.ensure("../x").is_err());
        assert!(i.ensure("-x").is_err());
        let (dir, base) = i.ensure("a")?;
        fs::write(dir.join("made"), "candidate")?;
        let saved = head(&i, "a")?;
        assert!(!p.shared.join("made").exists());
        assert!(i.base_intact("a", &base)?);
        let dest = tempfile::tempdir()?;
        i.export_base("a", &base, dest.path())?;
        assert!(dest.path().join("base").is_file() && !dest.path().join("made").exists());
        fs::write(dir.join("made"), "new")?;
        assert_eq!(i.accept("a", &saved)?, Acceptance::Stale);
        assert!(!p.shared.join("made").exists());
        let current = head(&i, "a")?;
        assert_eq!(i.accept("a", &current)?, Acceptance::Merged);
        assert_eq!(fs::read_to_string(p.shared.join("made"))?, "new");
        Ok(())
    }
    #[test]
    fn parallel_conflicts_stay_off_shared() -> Result<()> {
        let (_d, p, i) = setup()?;
        let (a, _) = i.ensure("a")?;
        let (b, _) = i.ensure("b")?;
        fs::write(a.join("base"), "first\n")?;
        fs::write(b.join("base"), "second\n")?;
        let first = head(&i, "a")?;
        let second = head(&i, "b")?;
        assert_eq!(i.accept("a", &first)?, Acceptance::Merged);
        assert_eq!(
            i.accept("b", &second)?,
            Acceptance::Conflict(vec!["base".into()])
        );
        assert_eq!(fs::read_to_string(p.shared.join("base"))?, "first\n");
        assert!(matches!(i.integrate("b")?, Integration::Conflict(_)));
        fs::write(b.join("base"), "both\n")?;
        let fixed = head(&i, "b")?;
        assert_eq!(i.accept("b", &fixed)?, Acceptance::Merged);
        assert_eq!(fs::read_to_string(p.shared.join("base"))?, "both\n");
        Ok(())
    }
}
