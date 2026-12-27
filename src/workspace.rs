//! Workspace synchronization and immutable, content-addressed snapshots.
//! The project repository and its index are never used for backups.
use crate::{Result, events::Log, util::*};
use anyhow::{Context, bail, ensure};
use serde::{Deserialize, Serialize};
use serde_json::json;
use sha2::{Digest, Sha256};
use std::{
    collections::{BTreeMap, BTreeSet, HashMap},
    fs::{self, File},
    io::Write,
    path::{Path, PathBuf},
    sync::{Arc, LazyLock, Mutex, RwLock, Weak},
};
use tempfile::NamedTempFile;
use walkdir::WalkDir;
type Registry = Mutex<HashMap<PathBuf, Weak<RwLock<()>>>>;
static ACCESS: LazyLock<Registry> = LazyLock::new(Mutex::default);
pub fn access<T>(root: &Path, exclusive: bool, f: impl FnOnce() -> Result<T>) -> Result<T> {
    let path = root.canonicalize()?;
    let gate = {
        let mut map = ACCESS
            .lock()
            .map_err(|_| anyhow::anyhow!("Workspace registry poisoned"))?;
        map.retain(|_, ref_| ref_.strong_count() > 0);
        let gate = map.get(&path).and_then(Weak::upgrade).unwrap_or_default();
        map.insert(path, Arc::downgrade(&gate));
        gate
    };
    if exclusive {
        let _lock = gate
            .write()
            .map_err(|_| anyhow::anyhow!("Workspace guard poisoned"))?;
        f()
    } else {
        let _lock = gate
            .read()
            .map_err(|_| anyhow::anyhow!("Workspace guard poisoned"))?;
        f()
    }
}

#[derive(Serialize, Deserialize, Clone, Debug, Eq, PartialEq)]
struct Entry {
    hash: String,
    mode: u32,
    link: Option<PathBuf>,
}
pub fn file_mode(p: &Path) -> Result<u32> {
    let m = fs::symlink_metadata(p)?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::MetadataExt;
        Ok(m.mode())
    }
    #[cfg(not(unix))]
    {
        Ok(m.permissions().readonly() as u32)
    }
}
fn restore_mode(path: &Path, mode: u32) -> Result<()> {
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        fs::set_permissions(path, fs::Permissions::from_mode(mode & 0o777))?;
    }
    #[cfg(not(unix))]
    if mode > 0 {
        let mut p = path.metadata()?.permissions();
        p.set_readonly(true);
        fs::set_permissions(path, p)?;
    }
    Ok(())
}
pub fn digest(path: &Path) -> Result<String> {
    let mut h = Sha256::new();
    let mut input = File::open(path)?;
    std::io::copy(&mut input, &mut h)?;
    Ok(format!("{:x}", h.finalize()))
}
fn ignored(name: &std::ffi::OsStr) -> bool {
    matches!(
        name.to_str(),
        Some(".git" | "__pycache__" | ".pytest_cache" | ".mypy_cache" | ".ruff_cache")
    )
}
type Entries = BTreeMap<PathBuf, Entry>;
#[derive(Debug, Clone)]
pub struct Snapshot {
    root: PathBuf,
    store: PathBuf,
    files: Entries,
}
impl Snapshot {
    pub fn take(root: &Path, store: &Path) -> Result<Self> {
        let root = root.canonicalize()?;
        fs::create_dir_all(store)?;
        let store = store.canonicalize()?;
        ensure!(
            !store.starts_with(&root),
            "Cannot store a snapshot inside its workspace"
        );
        let files = Self::scan(&root, Some(&store))?;
        Ok(Self { root, store, files })
    }
    fn scan(root: &Path, store: Option<&Path>) -> Result<Entries> {
        ensure!(
            root.is_dir() && !root.is_symlink(),
            "Workspace directory is gone or replaced"
        );
        let mut map = Entries::new();
        for e in WalkDir::new(root)
            .min_depth(1)
            .follow_links(false)
            .into_iter()
            .filter_entry(|e| !ignored(e.file_name()))
        {
            let e = e?;
            if e.file_type().is_dir() {
                continue;
            }
            let src = e.path();
            let rel = src.strip_prefix(root)?.to_owned();
            let mode = file_mode(src)?;
            if e.file_type().is_symlink() {
                map.insert(
                    rel,
                    Entry {
                        hash: String::new(),
                        mode,
                        link: Some(fs::read_link(src)?),
                    },
                );
                continue;
            }
            ensure!(
                e.file_type().is_file(),
                "Unsupported workspace entry {}",
                rel.display()
            );
            let hash = digest(src)?;
            if let Some(dir) = store {
                let target = dir.join(&hash);
                if !target.is_file() {
                    let mut temp = NamedTempFile::new_in(dir)?;
                    let mut file = File::open(src)?;
                    std::io::copy(&mut file, &mut temp)?;
                    temp.flush()?;
                    ensure!(
                        digest(temp.path())? == hash,
                        "File changed while taking the snapshot: {}",
                        rel.display()
                    );
                    if let Err(e) = temp.persist_noclobber(&target)
                        && e.error.kind() != std::io::ErrorKind::AlreadyExists
                    {
                        return Err(e.error.into());
                    }
                }
            }
            map.insert(
                rel,
                Entry {
                    hash,
                    mode,
                    link: None,
                },
            );
        }
        Ok(map)
    }
    pub fn save(&self) -> Result<String> {
        let body = serde_json::to_vec(&self.files)?;
        let key = sha(&body);
        atomic(&self.store.join(format!("{key}.json")), body)?;
        Ok(key)
    }
    pub fn load(root: &Path, store: &Path, key: &str) -> Result<Self> {
        ensure!(
            key.len() == 64 && key.chars().all(|c| c.is_ascii_hexdigit()),
            "Invalid snapshot id"
        );
        let data = fs::read(beneath(store, format!("{key}.json"))?)?;
        ensure!(sha(&data) == key, "Invalid snapshot digest");
        let files: Entries = serde_json::from_slice(&data)?;
        for (path, e) in &files {
            ensure!(
                path.is_relative()
                    && path
                        .components()
                        .all(|x| matches!(x,std::path::Component::Normal(n) if !ignored(n))),
                "Invalid snapshot path"
            );
            ensure!(
                e.link.is_some()
                    || e.hash.len() == 64 && e.hash.bytes().all(|v| v.is_ascii_hexdigit()),
                "Invalid snapshot object"
            );
        }
        Ok(Self {
            root: root.canonicalize()?,
            store: store.canonicalize()?,
            files,
        })
    }
    pub fn diff(&self, dir: &Path) -> Result<Vec<PathBuf>> {
        let other = Self::scan(dir, None)?;
        Ok(self
            .files
            .keys()
            .chain(other.keys())
            .filter(|k| self.files.get(*k) != other.get(*k))
            .cloned()
            .collect::<BTreeSet<_>>()
            .into_iter()
            .collect())
    }
    pub fn contains(&self, path: &Path) -> bool {
        self.files.contains_key(path)
    }
    pub fn changes(&self) -> Result<Vec<PathBuf>> {
        self.diff(&self.root)
    }
    fn write(&self, to: &Path, rel: &Path, entry: &Entry) -> Result<()> {
        let parent = beneath(to, rel.parent().context("Invalid relative path")?)?;
        fs::create_dir_all(&parent)?;
        let path = parent.join(rel.file_name().context("Invalid snapshot file")?);
        if path.is_symlink() {
            fs::remove_file(&path)?;
        }
        if path.is_dir() {
            fs::remove_dir(&path)?;
        }
        if let Some(target) = &entry.link {
            if path.exists() {
                fs::remove_file(&path)?;
            }
            #[cfg(unix)]
            std::os::unix::fs::symlink(target, &path)?;
            #[cfg(windows)]
            std::os::windows::fs::symlink_file(target, &path)?;
        } else {
            let src = beneath(&self.store, &entry.hash)?;
            ensure!(digest(&src)? == entry.hash, "Corrupt snapshot object");
            let mut f = NamedTempFile::new_in(&parent)?;
            std::io::copy(&mut File::open(&src)?, &mut f)?;
            f.persist(&path)?;
            restore_mode(&path, entry.mode)?;
        }
        Ok(())
    }
    pub fn export(&self, dest: &Path) -> Result<()> {
        fs::create_dir_all(dest)?;
        ensure!(
            !dest.is_symlink() && fs::read_dir(dest)?.next().is_none(),
            "Destination must be empty"
        );
        for (rel, e) in &self.files {
            self.write(dest, rel, e)?;
        }
        Ok(())
    }
    /// Only remove paths that are absent from this exact baseline, never follow an agent-created link.
    pub fn restore(&self) -> Result<()> {
        let changes = self.changes()?;
        for rel in changes.iter().rev() {
            let p = self.root.join(rel);
            if !self.files.contains_key(rel) && p.symlink_metadata().is_ok() {
                let parent = rel.parent().context("Invalid path")?;
                beneath(&self.root, parent)?;
                fs::remove_file(&p)?;
                for dir in p.ancestors().skip(1).take_while(|d| *d != self.root) {
                    if fs::remove_dir(dir).is_err() {
                        break;
                    }
                }
            }
        }
        for rel in changes {
            if let Some(e) = self.files.get(&rel) {
                self.write(&self.root, &rel, e)?;
            }
        }
        ensure!(self.changes()?.is_empty(), "Incomplete workspace restore");
        Ok(())
    }
}
pub struct Inspection<T> {
    pub value: T,
    pub changes: Vec<PathBuf>,
    pub restored: bool,
}
/// Keep the model response for usage accounting. Only use its verdict when the workspace stayed read-only.
pub fn inspect<T>(
    dir: &Path,
    store: &Path,
    log: &Log,
    role: &str,
    task: &str,
    f: impl FnOnce() -> Result<T>,
) -> Result<Inspection<T>> {
    access(dir, true, || {
        let snapshot = Snapshot::take(dir, store)?;
        let value = f();
        let changes = snapshot.changes()?;
        let restored = changes.is_empty() || snapshot.restore().is_ok();
        if !changes.is_empty() {
            log.emit(
                "agent/readonly_violation",
                json!({"role":role,"task_id":task,"files":changes,"restored":restored}),
            )?;
        }
        if !restored {
            bail!("Review modified files and restoration failed. Human intervention required");
        }
        Ok(Inspection {
            value: value?,
            changes,
            restored,
        })
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn recover_ignored_deleted_added_and_modes() -> Result<()> {
        let t = tempfile::tempdir()?;
        let root = t.path().join("project");
        let store = t.path().join("snap");
        fs::create_dir_all(root.join("a"))?;
        fs::write(root.join(".gitignore"), "ignored\n")?;
        fs::write(root.join("ignored"), "x")?;
        fs::write(root.join("a/file"), "data")?;
        let s = Snapshot::take(&root, &store)?;
        let saved = s.save()?;
        fs::write(root.join("ignored"), "edited")?;
        fs::remove_file(root.join("a/file"))?;
        fs::write(root.join("new"), "new")?;
        assert_eq!(s.changes()?.len(), 3);
        let s = Snapshot::load(&root, &store, &saved)?;
        s.restore()?;
        assert_eq!(fs::read_to_string(root.join("ignored"))?, "x");
        assert!(!root.join("new").exists());
        let dest = t.path().join("extracted");
        s.export(&dest)?;
        assert!(s.diff(&dest)?.is_empty());
        Ok(())
    }
    #[cfg(unix)]
    #[test]
    fn preserve_symlink_target() -> Result<()> {
        let t = tempfile::tempdir()?;
        let root = t.path().join("project");
        fs::create_dir(&root)?;
        fs::write(root.join("original"), "safe")?;
        let external = t.path().join("outside");
        fs::write(&external, "outside")?;
        let snap = Snapshot::take(&root, &t.path().join("objects"))?;
        fs::remove_file(root.join("original"))?;
        std::os::unix::fs::symlink(&external, root.join("original"))?;
        snap.restore()?;
        assert_eq!(fs::read_to_string(external)?, "outside");
        assert_eq!(fs::read_to_string(root.join("original"))?, "safe");
        Ok(())
    }
    #[test]
    fn reviewer_waits_and_never_loses_a_worker_file() -> Result<()> {
        let t = tempfile::tempdir()?;
        let root = t.path().join("workspace");
        fs::create_dir(&root)?;
        let log = Log::new(t.path().join("ev"));
        let (tx, rx) = std::sync::mpsc::channel();
        std::thread::scope(|s| -> Result<()> {
            let d = root.clone();
            let writing = s.spawn(move || {
                access(&d, false, || {
                    tx.send(())?;
                    std::thread::sleep(std::time::Duration::from_millis(40));
                    fs::write(d.join("kept"), "worker")?;
                    Ok(())
                })
            });
            rx.recv()?;
            let check = inspect(
                &root,
                &t.path().join("objects"),
                &log,
                "reviewer",
                "id",
                || {
                    assert!(root.join("kept").exists());
                    fs::write(root.join("kept"), "edit")?;
                    fs::write(root.join("rogue"), "rogue")?;
                    Ok(100)
                },
            )?;
            assert_eq!(check.changes.len(), 2);
            assert_eq!(check.value, 100);
            assert!(check.restored);
            writing.join().unwrap()?;
            Ok(())
        })?;
        assert_eq!(fs::read_to_string(root.join("kept"))?, "worker");
        assert!(!root.join("rogue").exists());
        assert_eq!(log.seq()?, 1);
        Ok(())
    }
}
