//! The network is not a trust boundary. Never publish partial files, follow
//! HTTP redirects to plaintext or expand arbitrary paths from an archive.
use crate::{Json, Result, util::*};
use anyhow::{Context, bail, ensure};
use reqwest::blocking::{Client, Response};
use sha2::{Digest, Sha256};
use std::{
    fs::{self, File},
    io::{self, Read, Write},
    path::{Path, PathBuf},
    time::Duration,
};
use tempfile::NamedTempFile;
const MB: u64 = 1_000_000;
const MAX_FILE: u64 = 1500 * MB;
const MAX_EXPANDED: u64 = 3000 * MB;
fn get(url: &str, secs: u64) -> Result<Response> {
    let c = Client::builder()
        .user_agent(concat!("Arteliq/", env!("CARGO_PKG_VERSION")))
        .connect_timeout(Duration::from_secs(12))
        .timeout(Duration::from_secs(secs))
        .https_only(true)
        .redirect(reqwest::redirect::Policy::limited(7))
        .build()?;
    for i in 0..3 {
        let res = c
            .get(url)
            .send()
            .and_then(|r| r.error_for_status())
            .map_err(|e| e.without_url());
        match res {
            Ok(r) => {
                ensure!(r.status().is_success(), "Redirect not followed");
                return Ok(r);
            }
            Err(e)
                if i == 2 || e.status().is_some_and(|s| s.is_client_error()) || e.is_builder() =>
            {
                return Err(e.into());
            }
            _ => std::thread::sleep(Duration::from_secs(1 << i)),
        }
    }
    bail!("Download failed")
}
pub fn text(url: &str) -> Result<String> {
    let mut buf = String::new();
    get(url, 40)?.take(12 * MB + 1).read_to_string(&mut buf)?;
    ensure!(buf.len() as u64 <= 12 * MB, "Metadata too large");
    Ok(buf)
}
pub fn json(url: &str) -> Result<Json> {
    Ok(serde_json::from_str(&text(url)?)?)
}
pub fn release(repo: &str, tag: &str) -> Result<Json> {
    let target = if tag == "latest" {
        "latest".to_owned()
    } else {
        ensure!(component(tag), "Invalid tag");
        format!("tags/{tag}")
    };
    json(&format!(
        "https://api.github.com/repos/{repo}/releases/{target}"
    ))
}
pub fn asset<'a>(r: &'a Json, name: &str) -> Result<&'a str> {
    let a = array(&r["assets"])
        .iter()
        .find(|v| v["name"] == name)
        .with_context(|| format!("No published build for {name}"))?;
    string(&a["digest"])
        .strip_prefix("sha256:")
        .context("Asset SHA-256 missing")
}
pub fn binary(url: &str, expected: &str, dir: &Path) -> Result<NamedTempFile> {
    let response = get(url, 900)?;
    ensure!(
        response.content_length().unwrap_or(0) <= MAX_FILE,
        "File too large"
    );
    verify(response, expected, dir)
}
fn verify(mut r: impl Read, expected: &str, dir: &Path) -> Result<NamedTempFile> {
    ensure!(
        expected.len() == 64 && expected.bytes().all(|b| b.is_ascii_hexdigit()),
        "Invalid SHA-256"
    );
    let mut h = Sha256::new();
    let mut tmp = NamedTempFile::new_in(dir)?;
    let mut buf = vec![0; 128 * 1024];
    let mut size = 0;
    loop {
        let n = r.read(&mut buf)?;
        if n == 0 {
            break;
        }
        size += n as u64;
        ensure!(size <= MAX_FILE, "File too large");
        h.update(&buf[..n]);
        tmp.write_all(&buf[..n])?;
    }
    ensure!(
        size > 0 && hex::encode(h.finalize()).eq_ignore_ascii_case(expected),
        "SHA-256 mismatch"
    );
    tmp.as_file().sync_all()?;
    Ok(tmp)
}
pub fn executable(path: &Path) -> Result<()> {
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        fs::set_permissions(path, fs::Permissions::from_mode(0o755))?;
    }
    #[cfg(not(unix))]
    let _ = path;
    Ok(())
}
pub fn place(path: &Path, dest: &Path) -> Result<()> {
    let mut tmp = NamedTempFile::new_in(dest.parent().context("Invalid path")?)?;
    ensure!(
        io::copy(&mut File::open(path)?, tmp.as_file_mut())? > 0,
        "Binary is empty"
    );
    executable(tmp.path())?;
    tmp.as_file().sync_all()?;
    tmp.persist(dest)?;
    Ok(())
}
/// Only selected regular files are copied to a fresh directory, by basename.
/// Shared libraries often use versioned links. Recreate them as regular copies
/// from verified members only, never as links to a user-supplied path.
pub fn extract(path: &Path, out: &Path, filter: impl Fn(&str) -> bool) -> Result<Vec<PathBuf>> {
    let mut files = Vec::new();
    let mut remaining = MAX_EXPANDED;
    let mut aliases = vec![];
    let mut add = |name: &Path, r: &mut dyn Read, link: Option<PathBuf>| -> Result<()> {
        let Some(base) = name.file_name().and_then(|s| s.to_str()) else {
            return Ok(());
        };
        if !filter(base) {
            return Ok(());
        }
        ensure!(
            component(base) && !base.contains(':') && files.len() + aliases.len() < 1024,
            "Invalid archive"
        );
        let dest = out.join(base);
        if let Some(source) = link {
            let target = source
                .file_name()
                .and_then(|s| s.to_str())
                .filter(|s| component(s) && !s.contains(':'))
                .context("Invalid library alias")?;
            aliases.push((dest, out.join(target)));
            return Ok(());
        }
        let mut f = File::create_new(&dest)?;
        let n = io::copy(&mut r.take(remaining + 1), &mut f)?;
        ensure!(
            n > 0 && n <= remaining && n <= MAX_FILE,
            "Invalid member size"
        );
        remaining -= n;
        files.push(dest);
        Ok(())
    };
    let mut magic = [0u8; 2];
    File::open(path)?.read_exact(&mut magic)?;
    if &magic == b"PK" {
        let mut z = zip::ZipArchive::new(File::open(path)?)?;
        ensure!(z.len() < 50000, "Too many archive members");
        for i in 0..z.len() {
            let mut entry = z.by_index(i)?;
            if !entry.is_file() || entry.is_symlink() {
                continue;
            }
            let name = entry.enclosed_name().context("Unsafe archive member")?;
            add(&name, &mut entry, None)?;
        }
    } else {
        ensure!(magic == [0x1f, 0x8b], "Unsupported archive format");
        let mut tar = tar::Archive::new(
            flate2::read::GzDecoder::new(File::open(path)?).take(MAX_EXPANDED + 1),
        );
        for (i, entry) in tar.entries()?.enumerate() {
            ensure!(i < 50000, "Too many archive members");
            let mut entry = entry?;
            let kind = entry.header().entry_type();
            let link = if kind.is_symlink() || kind.is_hard_link() {
                Some(entry.link_name()?.context("Invalid link")?.into_owned())
            } else if kind.is_file() {
                None
            } else {
                continue;
            };
            let name = entry.path()?.into_owned();
            ensure!(
                !name.is_absolute()
                    && !name.components().any(|c| matches!(
                        c,
                        std::path::Component::ParentDir | std::path::Component::Prefix(_)
                    )),
                "Unsafe archive member"
            );
            add(&name, &mut entry, link)?;
        }
    }
    for _ in 0..aliases.len() {
        let mut progress = false;
        for (dest, source) in std::mem::take(&mut aliases) {
            if files.contains(&source) {
                ensure!(!dest.exists(), "Duplicate member");
                let n = source.metadata()?.len();
                ensure!(n <= remaining, "Archive too large");
                fs::copy(&source, &dest)?;
                remaining -= n;
                files.push(dest);
                progress = true;
            } else {
                aliases.push((dest, source))
            }
        }
        if !progress || aliases.is_empty() {
            break;
        }
    }
    ensure!(aliases.is_empty(), "Unresolved library alias");
    Ok(files)
}
pub fn unpack_one(path: &Path, name: &str) -> Result<NamedTempFile> {
    let dir = path.parent().context("Invalid archive")?;
    let staging = tempfile::tempdir_in(dir)?;
    let members = extract(path, staging.path(), |s| s == name)?;
    ensure!(members.len() == 1, "Expected exactly one {name}");
    let mut out = NamedTempFile::new_in(dir)?;
    io::copy(&mut File::open(&members[0])?, out.as_file_mut())?;
    Ok(out)
}
#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn failed_integrity_never_replaces_or_leaves_temporary_files() -> Result<()> {
        let d = tempfile::tempdir()?;
        let dir = d.path();
        assert!(verify(&b"broken"[..], &sha(b"expected"), dir).is_err());
        assert!(verify(&b"valid"[..], "", dir).is_err());
        assert_eq!(dir.read_dir()?.count(), 0);
        let a = verify(&b"valid"[..], &sha("valid"), dir)?;
        let dest = dir.join("program");
        place(a.path(), &dest)?;
        assert_eq!(fs::read(dest)?, b"valid");
        Ok(())
    }
    #[test]
    fn pinned_archives_extract_only_one_member() -> Result<()> {
        let d = tempfile::tempdir()?;
        let dir = d.path();
        let a = dir.join("file");
        {
            let mut z = zip::ZipWriter::new(File::create(&a)?);
            for name in ["release/bin/tool", "other"] {
                z.start_file(name, zip::write::SimpleFileOptions::default())?;
                z.write_all(b"ok")?;
            }
            z.finish()?;
        }
        let f = unpack_one(&a, "tool")?;
        assert_eq!(fs::read(f.path())?, b"ok");
        assert!(unpack_one(&a, "none").is_err());
        assert!(!dir.join("other").exists());
        {
            let mut z = zip::ZipWriter::new(File::create(&a)?);
            z.start_file("../tool", zip::write::SimpleFileOptions::default())?;
            z.write_all(b"x")?;
            z.finish()?;
        }
        assert!(unpack_one(&a, "tool").is_err());
        Ok(())
    }
    #[test]
    fn tar_rejects_link_to_external_file() -> Result<()> {
        let d = tempfile::tempdir()?;
        let a = d.path().join("archive");
        let mut t = tar::Builder::new(flate2::write::GzEncoder::new(
            File::create(&a)?,
            flate2::Compression::fast(),
        ));
        let mut h = tar::Header::new_gnu();
        h.set_size(0);
        h.set_entry_type(tar::EntryType::Symlink);
        t.append_link(&mut h, "tool", "/bin/sh")?;
        t.into_inner()?.finish()?;
        assert!(unpack_one(&a, "tool").is_err());
        Ok(())
    }
}
