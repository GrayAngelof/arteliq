use crate::{Json, Result};
use anyhow::{Context, bail, ensure};
use fs2::FileExt;
use serde::Serialize;
use sha2::{Digest, Sha256};
use std::{
    borrow::Cow,
    env,
    fs::{self, File, OpenOptions},
    io::{self, Read, Write},
    path::{Component, Path, PathBuf},
    time::{SystemTime, UNIX_EPOCH},
};
use tempfile::NamedTempFile;

pub fn now() -> f64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .as_secs_f64()
}
pub fn uid() -> String {
    format!("{:032x}", rand::random::<u128>())
}
pub fn sha(bytes: impl AsRef<[u8]>) -> String {
    format!("{:x}", Sha256::digest(bytes.as_ref()))
}
pub fn clip(text: &str, len: usize) -> &str {
    if len >= text.len() {
        return text;
    }
    &text[..text.char_indices().nth(len).map_or(text.len(), |(i, _)| i)]
}
pub fn tail(text: &str, len: usize) -> &str {
    if len >= text.len() {
        return text;
    }
    &text[text
        .char_indices()
        .rev()
        .nth(len)
        .map_or(0, |(i, c)| i + c.len_utf8())..]
}
pub fn clip_bytes(text: &str, len: usize) -> &str {
    let mut i = text.len().min(len);
    while !text.is_char_boundary(i) {
        i -= 1;
    }
    &text[..i]
}
pub fn slug(text: &str, limit: usize) -> String {
    let mut s = String::new();
    let mut dash = false;
    for c in text.to_lowercase().chars() {
        if c.is_alphanumeric() || c == '_' {
            if dash && !s.is_empty() {
                s.push('-');
            }
            dash = false;
            s.push(c);
        } else {
            dash = true;
        }
    }
    let s = clip(&s, limit).trim_matches('-');
    if s.is_empty() {
        "project".into()
    } else {
        s.to_owned()
    }
}
pub fn string(v: &Json) -> &str {
    v.as_str().unwrap_or_default()
}
pub fn number(v: &Json) -> u64 {
    v.as_u64().unwrap_or(0)
}
pub fn flag(v: &Json) -> bool {
    v.as_bool().unwrap_or_else(|| number(v) > 0)
}
pub fn array(v: &Json) -> &[Json] {
    v.as_array().map(Vec::as_slice).unwrap_or(&[])
}
pub fn strings(v: &Json) -> Vec<String> {
    array(v)
        .iter()
        .filter_map(Json::as_str)
        .map(str::to_owned)
        .collect()
}
pub fn display(v: &Json) -> Cow<'_, str> {
    match v {
        Json::String(s) => Cow::Borrowed(s),
        Json::Null => Cow::Borrowed(""),
        _ => Cow::Owned(v.to_string()),
    }
}
pub fn merge(base: &mut Json, over: Json) {
    match (base, over) {
        (Json::Object(b), Json::Object(o)) => {
            for (k, v) in o {
                merge(b.entry(k).or_insert(Json::Null), v)
            }
        }
        (b, o) => *b = o,
    }
}
pub fn home_dir() -> Result<PathBuf> {
    env::home_dir()
        .filter(|p| p.is_absolute())
        .context("Cannot determine the current user's home directory")
}
pub fn private_dir(path: &Path) -> Result<()> {
    ensure!(!path.as_os_str().is_empty(), "Empty directory");
    let mut builder = fs::DirBuilder::new();
    builder.recursive(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::DirBuilderExt;
        builder.mode(0o700);
    }
    builder
        .create(path)
        .with_context(|| format!("Create {}", path.display()))?;
    let meta = path.symlink_metadata()?;
    ensure!(
        meta.is_dir(),
        "Expected a private directory: {}",
        path.display()
    );
    #[cfg(unix)]
    {
        use std::os::unix::fs::{MetadataExt, PermissionsExt};
        // SAFETY: geteuid does not take arguments or access an application pointer.
        ensure!(
            meta.uid() == unsafe { libc::geteuid() },
            "Directory belongs to another user: {}",
            path.display()
        );
        if meta.mode() & 0o077 != 0 {
            let real = path.canonicalize()?;
            ensure!(
                real.parent().is_some()
                    && real != home_dir()?
                    && real != env::temp_dir().canonicalize()?,
                "Select a dedicated Arteliq directory"
            );
            fs::set_permissions(path, fs::Permissions::from_mode(0o700))?;
        }
    }
    Ok(())
}
pub fn read_json(path: &Path) -> Result<Json> {
    let data = fs::read(path).with_context(|| format!("Read {}", path.display()))?;
    serde_json::from_slice(&data).with_context(|| format!("Invalid JSON: {}", path.display()))
}
pub fn atomic(path: &Path, bytes: impl AsRef<[u8]>) -> Result<()> {
    let dir = path
        .parent()
        .filter(|p| !p.as_os_str().is_empty())
        .unwrap_or(Path::new("."));
    fs::create_dir_all(dir)?;
    let mut f = NamedTempFile::new_in(dir)?;
    f.write_all(bytes.as_ref())?;
    if let Ok(m) = path.symlink_metadata()
        && m.is_file()
    {
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            f.as_file()
                .set_permissions(std::fs::Permissions::from_mode(
                    m.permissions().mode() & 0o777,
                ))?;
        }
    }
    f.as_file().sync_data()?;
    // Replacement of an open file can transiently fail on Windows.
    for _ in 0..40 {
        match f.persist(path) {
            Ok(_) => return Ok(()),
            Err(e) if cfg!(windows) && e.error.kind() == io::ErrorKind::PermissionDenied => {
                f = e.file;
                std::thread::sleep(std::time::Duration::from_millis(50));
            }
            Err(e) => return Err(e.error.into()),
        }
    }
    bail!("Cannot replace {}", path.display())
}
pub fn write_json(path: &Path, v: &impl Serialize) -> Result<()> {
    atomic(path, serde_json::to_vec_pretty(v)?)
}
pub fn lockfile(path: &Path) -> Result<File> {
    let mut opt = OpenOptions::new();
    opt.read(true).write(true).create(true).truncate(false);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        opt.mode(0o600).custom_flags(libc::O_NOFOLLOW);
    }
    Ok(opt.open(path)?)
}
/// A child forked by another thread can briefly hold a copy of the open
/// file description. Explicitly unlock on drop so the next owner does not
/// have to wait for that unrelated child to reach exec or exit.
#[derive(Debug)]
#[must_use]
pub struct FileLock(File);
impl Drop for FileLock {
    fn drop(&mut self) {
        let _ = FileExt::unlock(&self.0);
    }
}

pub fn lock(path: &Path) -> Result<FileLock> {
    let f = lockfile(path)?;
    FileExt::lock_exclusive(&f)?;
    Ok(FileLock(f))
}
pub fn try_lock(path: &Path) -> Result<Option<FileLock>> {
    let f = lockfile(path)?;
    match FileExt::try_lock_exclusive(&f) {
        Ok(()) => Ok(Some(FileLock(f))),
        Err(e)
            if e.kind() == io::ErrorKind::WouldBlock
                || e.raw_os_error() == fs2::lock_contended_error().raw_os_error() =>
        {
            Ok(None)
        }
        Err(e) => Err(e.into()),
    }
}
pub fn component(s: &str) -> bool {
    !s.is_empty()
        && !s.contains(['/', '\\', '\0', ':'])
        && matches!(Path::new(s).components().next(), Some(Component::Normal(_)))
        && !matches!(s, "." | "..")
}
/// Resolve a relative path underneath a trusted root, including a not-yet-created leaf.
/// Reject symlinks at each step so checks cannot be redirected by project content.
pub fn beneath(root: &Path, rel: impl AsRef<Path>) -> Result<PathBuf> {
    let mut out = root.to_path_buf();
    for c in rel.as_ref().components() {
        match c {
            Component::Normal(n) => {
                ensure!(
                    !n.to_string_lossy().contains(['\\', ':', '\0']),
                    "Invalid path component"
                );
                out.push(n);
                match fs::symlink_metadata(&out) {
                    Ok(m) => ensure!(
                        !m.is_symlink(),
                        "Symbolic link is outside the allowed file interface"
                    ),
                    Err(e) if e.kind() == io::ErrorKind::NotFound => {}
                    Err(e) => return Err(e.into()),
                }
            }
            Component::CurDir => {}
            _ => bail!("Path outside the workspace"),
        }
    }
    Ok(out)
}
pub fn read_limited(path: &Path, max: usize) -> Result<Vec<u8>> {
    ensure!(path.is_file(), "Expected a regular file");
    let mut data = Vec::new();
    File::open(path)?
        .take(max as u64 + 1)
        .read_to_end(&mut data)?;
    ensure!(data.len() <= max, "File exceeds the limit of {max} bytes");
    Ok(data)
}
pub fn copy_tree(from: &Path, to: &Path) -> Result<()> {
    ensure!(from.is_dir(), "Source must be a directory");
    fs::create_dir_all(to)?;
    ensure!(
        !to.canonicalize()?.starts_with(from.canonicalize()?),
        "Destination is inside its source"
    );
    for entry in walkdir::WalkDir::new(from).follow_links(false).min_depth(1) {
        let item = entry?;
        let rel = item.path().strip_prefix(from)?;
        let dest = beneath(to, rel)?;
        if item.file_type().is_dir() {
            fs::create_dir_all(dest)?;
        } else if item.file_type().is_file() {
            fs::copy(item.path(), dest)?;
        } else {
            bail!("Unsupported special file {}", rel.display())
        }
    }
    Ok(())
}
pub fn which(name: &str) -> Option<PathBuf> {
    let path = Path::new(name);
    let mut dirs: Vec<PathBuf> = if path.is_absolute() || path.components().count() > 1 {
        vec![PathBuf::new()]
    } else {
        env::split_paths(&env::var_os("PATH")?).collect()
    };
    dirs.retain(|d| !d.as_os_str().is_empty() || path.components().count() > 1);
    for d in dirs {
        let file = d.join(path);
        #[cfg(windows)]
        for ext in ["exe", "cmd", "bat"] {
            let f = file.with_extension(ext);
            if f.is_file() {
                return Some(f);
            }
        }
        if file.is_file() {
            #[cfg(unix)]
            {
                use std::os::unix::fs::PermissionsExt;
                if file.metadata().ok()?.permissions().mode() & 0o111 == 0 {
                    continue;
                }
            }
            return Some(file);
        }
    }
    None
}
#[cfg(test)]
mod tests {
    use super::*;
    #[cfg(unix)]
    #[test]
    fn other_threads_inherited_descriptor_cannot_extend_lease() -> Result<()> {
        let dir = tempfile::tempdir()?;
        let path = dir.path().join("test.lock");
        {
            let guard = lock(&path)?;
            let inherited = guard.0.try_clone()?;
            assert!(try_lock(&path)?.is_none());
            drop(guard);
            let other = try_lock(&path)?.expect("lease released even with a duplicate fd");
            let duplicate = other.0.try_clone()?;
            drop(other);
            let _new_owner = try_lock(&path)?.expect("same for a nonblocking lease");
            drop((duplicate, inherited));
            assert!(try_lock(&path)?.is_none());
        }
        Ok(())
    }
    #[test]
    fn unicode_limits() {
        assert_eq!(slug("  мОя / а-б, 1", 6), "моя-а");
        assert_eq!(slug("—", 40), "project");
        assert_eq!(clip("Яа", 1), "Я");
        assert_eq!(clip_bytes("Яа", 1), "");
        assert_eq!(tail("aЯа", 2), "Яа");
    }
    #[test]
    fn no_escape() {
        let t = tempfile::tempdir().unwrap();
        for path in ["/etc", "a/../../etc", "c:\\bad", "..\\a"] {
            assert!(beneath(t.path(), path).is_err());
        }
        assert!(beneath(t.path(), "a/b").is_ok());
    }
    #[cfg(unix)]
    #[test]
    fn no_symlink() {
        let t = tempfile::tempdir().unwrap();
        std::os::unix::fs::symlink("/", t.path().join("alt")).unwrap();
        assert!(beneath(t.path(), "alt/etc").is_err());
    }
}
