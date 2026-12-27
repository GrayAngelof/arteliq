//! Read files under one directory capability, and keep that same descriptor
//! for preview, range requests and downloads. Never reopen by absolute path.
use super::auth::safe_relative;
use crate::{Json, Result, util::*};
use anyhow::{Context, ensure};
use cap_std::{
    ambient_authority,
    fs::{Dir, OpenOptions},
};
use percent_encoding::{NON_ALPHANUMERIC, utf8_percent_encode};
use serde_json::json;
use std::{
    fs::File,
    io::{Read, Seek},
    path::Path,
};
use zip::{ZipWriter, write::SimpleFileOptions};
const MAX_PREVIEW: usize = 2 * 1024 * 1024;
const COLLAPSE: &[&str] = &[
    ".git",
    "node_modules",
    "__pycache__",
    ".venv",
    "venv",
    ".pytest_cache",
    ".mypy_cache",
    ".ruff_cache",
    "target",
];
pub struct Files {
    base: Dir,
}
impl Files {
    pub fn new(path: &Path) -> Result<Self> {
        ensure!(!path.is_symlink(), "Invalid project directory");
        Ok(Self {
            base: Dir::open_ambient_dir(path, ambient_authority())?,
        })
    }
    pub fn open(&self, rel: &str) -> Result<File> {
        ensure!(safe_relative(rel), "Invalid file name");
        let m = self.base.symlink_metadata(rel)?;
        ensure!(m.is_file(), "Not a regular file");
        ensure!(
            self.base.canonicalize(rel)? == Path::new(rel),
            "Aliased path"
        );
        let mut opts = OpenOptions::new();
        opts.read(true);
        #[cfg(unix)]
        {
            use cap_std::fs::OpenOptionsExt;
            opts.custom_flags(libc::O_NONBLOCK | libc::O_NOFOLLOW);
        }
        let f = self.base.open_with(rel, &opts)?.into_std();
        ensure!(f.metadata()?.is_file(), "Not a regular file");
        Ok(f)
    }
    pub fn tree(&self, since: f64) -> Result<Json> {
        let mut items = Vec::new();
        let mut stack = vec![String::new()];
        while let Some(prefix) = stack.pop() {
            let Ok(entries) = self
                .base
                .read_dir(if prefix.is_empty() { "." } else { &prefix })
            else {
                continue;
            };
            let mut rows = entries
                .flatten()
                .filter_map(|e| {
                    let name = e.file_name().into_string().ok()?;
                    let rel = if prefix.is_empty() {
                        name.clone()
                    } else {
                        format!("{prefix}/{name}")
                    };
                    if !safe_relative(&rel) {
                        return None;
                    }
                    let m = self.base.symlink_metadata(&rel).ok()?;
                    if !m.is_file() && !m.is_dir() {
                        return None;
                    }
                    Some((!m.is_dir(), name, rel, m))
                })
                .take(5001)
                .collect::<Vec<_>>();
            rows.sort_by(|a, b| (a.0, &a.1).cmp(&(b.0, &b.1)));
            let mut children = vec![];
            for (is_file, name, rel, m) in rows {
                if items.len() == 5000 {
                    return Ok(json!({"items":items,"truncated":true}));
                }
                if is_file {
                    let modified = m
                        .modified()?
                        .duration_since(cap_std::time::SystemClock::UNIX_EPOCH)
                        .unwrap_or_default()
                        .as_secs_f64();
                    let ext = extension(&rel);
                    let mut head = vec![];
                    if lang(&ext).is_none()
                        && !matches!(kind(&ext, &[]), "image" | "pdf" | "video")
                        && let Ok(f) = self.open(&rel)
                    {
                        f.take(512).read_to_end(&mut head)?;
                    }
                    items.push(json!({"path":rel,"dir":false,"size":m.len(),"mtime":modified,"kind":kind(&ext,&head),"changed":since>0.&&modified>=since}));
                } else if COLLAPSE.contains(&name.as_str()) {
                    items.push(json!({"path":rel,"dir":true,"size":0,"collapsed":true}));
                } else {
                    items.push(json!({"path":rel,"dir":true,"size":0}));
                    children.push(rel);
                }
            }
            stack.extend(children.into_iter().rev());
        }
        Ok(json!({"items":items,"truncated":false}))
    }
    pub fn preview(&self, rel: &str) -> Result<Json> {
        let mut f = self.open(rel)?;
        let len = f.metadata()?.len();
        let ext = extension(rel);
        let mut bytes = vec![];
        f.by_ref().take(4096).read_to_end(&mut bytes)?;
        let k = kind(&ext, &bytes);
        let mut result =
            json!({"path":rel,"name":rel.rsplit('/').next(),"size":len,"kind":k,"lang":lang(&ext)});
        if matches!(k, "image" | "pdf" | "video" | "binary") {
            return Ok(result);
        }
        f.take((MAX_PREVIEW + 1 - bytes.len()) as u64)
            .read_to_end(&mut bytes)?;
        if bytes.len() > MAX_PREVIEW {
            result["kind"] = json!("toolarge");
            return Ok(result);
        }
        let text = String::from_utf8_lossy(&bytes);
        if k == "csv" {
            match csv_rows(&text, &ext) {
                Ok(rows) => {
                    merge(&mut result, rows);
                    return Ok(result);
                }
                Err(_) => {
                    result["kind"] = json!("text");
                    result["note"] = json!("Не удалось разобрать таблицу. Показан исходный текст.");
                }
            }
        }
        result["text"] = json!(text);
        Ok(result)
    }
    pub fn listing(&self, rel: &str) -> Result<Json> {
        ensure!(safe_relative(rel), "Invalid project path");
        if self.base.symlink_metadata(rel)?.is_dir() {
            let mut items = vec![];
            for e in self.base.read_dir(rel)?.take(5000) {
                let e = e?;
                let name = e.file_name().to_string_lossy().into_owned();
                if name.starts_with('.') || !component(&name) {
                    continue;
                }
                let path = format!("{rel}/{name}");
                let m = self.base.symlink_metadata(&path)?;
                if m.is_file() || m.is_dir() {
                    items.push(json!({"path":path,"dir":m.is_dir(),"size":m.len()}));
                }
            }
            items.sort_by(|a, b| string(&a["path"]).cmp(string(&b["path"])));
            Ok(json!({"dir":rel,"items":items}))
        } else {
            let mut buf = vec![];
            self.open(rel)?.take(400000).read_to_end(&mut buf)?;
            Ok(json!({"file":rel,"text":String::from_utf8_lossy(&buf)}))
        }
    }
    pub fn archive(&self) -> Result<File> {
        let mut zip = ZipWriter::new(tempfile::tempfile()?);
        let mut stack = vec![String::new()];
        let mut count = 0;
        while let Some(prefix) = stack.pop() {
            for entry in self
                .base
                .read_dir(if prefix.is_empty() { "." } else { &prefix })?
            {
                let name = entry?
                    .file_name()
                    .into_string()
                    .ok()
                    .context("Non-Unicode filename in archive")?;
                if name == ".git" {
                    continue;
                }
                let rel = if prefix.is_empty() {
                    name
                } else {
                    format!("{prefix}/{name}")
                };
                if !safe_relative(&rel) {
                    continue;
                }
                let meta = self.base.symlink_metadata(&rel)?;
                if meta.is_dir() {
                    stack.push(rel)
                } else if meta.is_file() {
                    let file = self.open(&rel)?;
                    let size = file.metadata()?.len();
                    count += 1;
                    ensure!(count <= 200_000, "Archive contains too many files");
                    let opts = SimpleFileOptions::default().large_file(size >= u32::MAX as u64);
                    #[cfg(unix)]
                    let opts = {
                        use std::os::unix::fs::PermissionsExt;
                        opts.unix_permissions(file.metadata()?.permissions().mode() & 0o777)
                    };
                    zip.start_file(rel, opts)?;
                    std::io::copy(&mut file.take(size), &mut zip)?;
                }
            }
        }
        let mut file = zip.finish()?;
        file.rewind()?;
        Ok(file)
    }
}
pub fn extension(path: &str) -> String {
    Path::new(path)
        .extension()
        .and_then(|e| e.to_str())
        .unwrap_or("")
        .to_ascii_lowercase()
}
fn lang(ext: &str) -> Option<&str> {
    Some(match ext {
        "js" | "mjs" | "cjs" | "jsx" => "js",
        "ts" | "tsx" => "ts",
        "htm" => "html",
        "bash" => "sh",
        "markdown" => "md",
        "yml" => "yaml",
        "svg" => "xml",
        "h" => "c",
        "cfg" => "ini",
        "py" | "json" | "css" | "html" | "sh" | "md" | "yaml" | "toml" | "sql" | "xml" | "go"
        | "rs" | "java" | "c" | "cpp" | "rb" | "php" | "ini" => ext,
        _ => return None,
    })
}
fn kind(ext: &str, head: &[u8]) -> &'static str {
    match ext {
        "md" | "markdown" => "markdown",
        "html" | "htm" => "html",
        "json" => "json",
        "csv" | "tsv" => "csv",
        "png" | "jpg" | "jpeg" | "gif" | "webp" | "bmp" | "ico" | "svg" | "avif" => "image",
        "pdf" => "pdf",
        "mp4" | "webm" | "mov" | "ogv" | "m4v" => "video",
        e if lang(e).is_some() => "code",
        _ if head.contains(&0)
            || std::str::from_utf8(head).is_err_and(|e| e.error_len().is_some()) =>
        {
            "binary"
        }
        _ => "text",
    }
}
pub fn attachment(name: &str) -> String {
    let name = name.rsplit('/').next().unwrap_or("download");
    let safe = name
        .chars()
        .map(|c| {
            if c.is_ascii_alphanumeric() || "._-".contains(c) {
                c
            } else {
                '_'
            }
        })
        .collect::<String>();
    format!(
        "attachment; filename=\"{safe}\"; filename*=UTF-8''{}",
        utf8_percent_encode(name, NON_ALPHANUMERIC)
    )
}

fn csv_rows(text: &str, ext: &str) -> Result<Json> {
    let delim = if ext == "tsv" {
        b'\t'
    } else {
        let header = text.lines().next().unwrap_or("");
        let mut quoted = false;
        let mut hits = [0; 4];
        let choices = *b",;\t|";
        for c in header.bytes() {
            if c == b'"' {
                quoted = !quoted
            } else if !quoted && let Some(i) = choices.iter().position(|&x| x == c) {
                hits[i] += 1
            }
        }
        let max = hits.iter().max().unwrap();
        choices[hits.iter().position(|v| v == max).unwrap()]
    };
    let mut rd = csv::ReaderBuilder::new()
        .flexible(true)
        .delimiter(delim)
        .from_reader(text.as_bytes());
    let header = rd.headers()?.iter().map(str::to_owned).collect::<Vec<_>>();
    let mut rows = vec![];
    let mut total = 0;
    for row in rd.records() {
        let record = row?;
        if total < 1000 {
            rows.push(record.iter().map(str::to_owned).collect::<Vec<_>>());
        }
        total += 1;
    }
    Ok(json!({"header":header,"rows":rows,"total_rows":total}))
}
pub fn range(header: &str, size: u64) -> Option<(u64, u64)> {
    let (a, b) = header.strip_prefix("bytes=")?.split_once('-')?;
    if size == 0 {
        return None;
    }
    let (start, end) = if a.is_empty() {
        let suffix = b.parse::<u64>().ok()?;
        if suffix == 0 {
            return None;
        }
        (size.saturating_sub(suffix), size - 1)
    } else {
        (
            a.parse().ok()?,
            if b.is_empty() {
                size - 1
            } else {
                b.parse::<u64>().ok()?.min(size - 1)
            },
        )
    };
    (start <= end).then_some((start, end))
}
#[cfg(test)]
mod tests {
    use super::*;
    use std::fs;
    #[test]
    fn bounded_preview_archive_and_encoding() -> Result<()> {
        let d = tempfile::tempdir()?;
        fs::write(
            d.path().join("март.csv"),
            "\"город, код\";рубли\n\"Южный; 1\";123\n",
        )?;
        fs::write(d.path().join("blob"), [0, 12, 3])?;
        let f = File::create(d.path().join("too.md"))?;
        f.set_len(MAX_PREVIEW as u64 + 1)?;
        fs::create_dir(d.path().join(".git"))?;
        fs::write(d.path().join(".git/config"), "private")?;
        let dir = Files::new(d.path())?;
        let csv = dir.preview("март.csv")?;
        assert_eq!(csv["header"][0], "город, код");
        assert_eq!(csv["rows"][0][0], "Южный; 1");
        assert_eq!(dir.preview("too.md")?["kind"], "toolarge");
        assert_eq!(dir.preview("blob")?["kind"], "binary");
        assert!(dir.open("../secret").is_err());
        assert!(dir.open("C:\\outside").is_err());
        let mut zip = zip::ZipArchive::new(dir.archive()?)?;
        assert_eq!(zip.len(), 3);
        assert!(zip.by_name("март.csv").is_ok());
        let headers = attachment("март\r\n.csv");
        assert!(headers.is_ascii() && !headers.contains('\n'));
        Ok(())
    }
    #[cfg(unix)]
    #[test]
    fn symlink_file_and_parent_are_excluded() -> Result<()> {
        use std::os::unix::fs::symlink;
        let d = tempfile::tempdir()?;
        fs::write(d.path().join("outside"), "untouchable")?;
        let base = d.path().join("public");
        fs::create_dir(&base)?;
        symlink("../outside", base.join("file"))?;
        symlink("..", base.join("dir"))?;
        fs::write(base.join("good"), b"ok")?;
        let dir = Files::new(&base)?;
        assert!(dir.open("dir/outside").is_err());
        assert!(dir.preview("file").is_err());
        assert_eq!(array(&dir.tree(0.)?["items"]).len(), 1);
        assert_eq!(zip::ZipArchive::new(dir.archive()?)?.len(), 1);
        Ok(())
    }
    #[test]
    fn suffix_and_partial_ranges() {
        assert_eq!(range("bytes=-3", 10), Some((7, 9)));
        assert_eq!(range("bytes=2-", 10), Some((2, 9)));
        assert_eq!(range("bytes=1-4", 10), Some((1, 4)));
        assert_eq!(range("bytes=1-12", 10), Some((1, 9)));
        assert_eq!(range("bytes=1-0", 10), None);
        assert_eq!(range("bytes=0-", 0), None);
    }
}
