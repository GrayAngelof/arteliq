//! Standalone installs replace a verified executable, never the user's
//! config, project files or a source checkout. One prior binary is retained.
use crate::{
    Json, Result, VERSION, config::Config, desktop, download, events::redact, journal, process,
    util::*, workspace::digest,
};
use anyhow::{Context, bail, ensure};
use serde_json::json;
use std::{
    env::{
        self,
        consts::{ARCH, EXE_SUFFIX, OS},
    },
    fs,
    path::{Path, PathBuf},
    process::Command,
    sync::{Arc, Mutex},
};
pub const REPO: &str = "MisterReds/arteliq";
pub fn target() -> Result<String> {
    let platform = match OS {
        "linux" if cfg!(target_env = "musl") => "unknown-linux-musl",
        "linux" => "unknown-linux-gnu",
        "macos" => "apple-darwin",
        "windows" => "pc-windows-msvc",
        _ => bail!("No binary releases for this OS"),
    };
    Ok(format!("{ARCH}-{platform}"))
}
fn version(s: &str) -> Result<[u32; 3]> {
    let mut v = [0; 3];
    let mut parts = s.strip_prefix('v').unwrap_or(s).split('.');
    for x in &mut v {
        let n = parts.next().context("Incomplete version")?;
        *x = n.parse()?;
        ensure!(n == x.to_string(), "Invalid version")
    }
    ensure!(parts.next().is_none(), "Invalid version");
    Ok(v)
}
pub fn file_name() -> String {
    format!("arteliq{EXE_SUFFIX}")
}
pub fn default_dir(c: &Config) -> Result<PathBuf> {
    if cfg!(windows) {
        Ok(c.home.join("bin"))
    } else {
        Ok(home_dir()?.join(".local/bin"))
    }
}
fn manifest(c: &Config) -> PathBuf {
    c.home.join("installation.json")
}
fn journal_file(c: &Config) -> PathBuf {
    c.home.join("updates/history.jsonl")
}
fn managed(c: &Config) -> Result<(PathBuf, Json)> {
    let info =
        read_json(&manifest(c)).context("Команда доступна для установки через arteliq install")?;
    let file = PathBuf::from(string(&info["path"]));
    ensure!(
        file.is_absolute()
            && !file.is_symlink()
            && file.file_name() == Some(file_name().as_ref())
            && file == env::current_exe()?.canonicalize()?,
        "Используйте программу установки этой копии Arteliq"
    );
    Ok((file, info))
}
fn verify(binary: &Path, expected: &str) -> Result<()> {
    let d = tempfile::tempdir()?;
    let run = |args: &[&str]| -> Result<String> {
        let mut cmd = Command::new(binary);
        cmd.env_clear()
            .args(args)
            .current_dir(d.path())
            .env("ARTEL_HOME", d.path())
            .env("PATH", "");
        for key in ["SystemRoot", "WINDIR", "TEMP", "TMP", "HOME", "USERPROFILE"] {
            if let Some(v) = env::var_os(key) {
                cmd.env(key, v);
            }
        }
        process::run(&mut cmd, 15)?.checked()
    };
    ensure!(
        run(&["--version"])?.trim() == format!("arteliq {expected}"),
        "Unexpected Arteliq version"
    );
    let projects: Json = serde_json::from_str(&run(&["status", "--json"])?)?;
    ensure!(projects == json!([]), "Clean profile check failed");
    ensure!(run(&["--help"])?.contains("providers"), "CLI check failed");
    Ok(())
}
fn replace(source: &Path, dest: &Path) -> Result<()> {
    // Windows forbids replacement of a running executable, but allows
    // renaming it in its directory. Retain the old name until commit.
    #[cfg(windows)]
    if dest.exists() {
        let old = dest.with_file_name(format!(".arteliq-{}.old", uid()));
        fs::rename(dest, &old)?;
        if let Err(e) = download::place(source, dest) {
            fs::rename(old, dest)?;
            return Err(e);
        }
        let _ = fs::remove_file(old);
        return Ok(());
    }
    download::place(source, dest)
}
/// Keep the short command across upgrades without taking over another program.
#[cfg(unix)]
fn alias(dest: &Path, _old: &Json) -> Result<PathBuf> {
    let link = dest.with_file_name("artel");
    if !link.try_exists()? && !link.is_symlink() {
        std::os::unix::fs::symlink(file_name(), &link)?;
    }
    ensure!(
        link.is_symlink() && fs::read_link(&link)? == Path::new(&file_name()),
        "The artel command is owned by another installation"
    );
    Ok(link)
}
#[cfg(windows)]
fn alias(dest: &Path, old: &Json) -> Result<PathBuf> {
    let link = dest.with_file_name("artel.exe");
    ensure!(!link.is_symlink(), "Existing artel link left unchanged");
    if link.try_exists()? {
        ensure!(
            old["path"] == json!(dest)
                && old["alias"] == json!(link)
                && old["sha256"] == digest(&link)?,
            "The artel command is owned by another installation"
        );
        replace(dest, &link)?;
    } else {
        // Hard links need no extra privileges and follow the initial install.
        fs::hard_link(dest, &link)?;
    }
    Ok(link)
}
fn publish(c: &Config, src: &Path, dest: &Path, v: &str, previous: Json) -> Result<Json> {
    let hash = digest(src)?;
    let old = read_json(&manifest(c)).unwrap_or_default();
    let mut installed = json!({"path":dest,"version":v,"target":target()?,"sha256":hash,"at":now(),"previous":previous});
    if src != dest {
        replace(src, dest)?;
    }
    let result = (|| -> Result<()> {
        ensure!(
            digest(dest)? == hash,
            "Installed binary failed verification"
        );
        match alias(dest, &old) {
            Ok(path) => installed["alias"] = json!(path),
            Err(e) => installed["alias_warning"] = json!(e.to_string()),
        }
        write_json(&manifest(c), &installed)
    })();
    if let Err(error) = result {
        if let Some(file) = previous["path"].as_str() {
            replace(Path::new(file), dest)?;
        }
        return Err(error);
    }
    Ok(installed)
}
pub fn install(
    c: &Config,
    bin: Option<&Path>,
    port: Option<u16>,
    shortcut: bool,
    force: bool,
) -> Result<Json> {
    let _lock = lock(&c.home.join(".update.lock"))?;
    let dir = bin.map(PathBuf::from).unwrap_or(default_dir(c)?);
    fs::create_dir_all(&dir)?;
    let dest = dir.canonicalize()?.join(file_name());
    let src = env::current_exe()?.canonicalize()?;
    ensure!(
        !dest.is_symlink(),
        "Move the existing link {} before installing",
        dest.display()
    );
    if let Some(port) = port {
        ensure!(port > 0, "Port must not be zero")
    }
    let mut old = Json::Null;
    if dest != src && dest.exists() {
        ensure!(dest.is_file(), "Invalid destination");
        let info = read_json(&manifest(c)).unwrap_or_default();
        let hash = digest(&dest)?;
        if info["path"] == json!(dest) && info["sha256"] == hash {
            if info["version"] != VERSION {
                old = backup(c, &dest, &info)?
            } else {
                old = info["previous"].clone();
            }
        } else {
            ensure!(
                force,
                "Existing installation belongs to a different package manager"
            );
        }
    }
    verify(&src, VERSION)?;
    let mut info = publish(c, &src, &dest, VERSION, old)?;
    if let Some(port) = port {
        atomic(&c.home.join("arteliq.port"), format!("{port}\n"))?;
    }
    if shortcut {
        info["shortcut"] = json!(desktop::shortcut::install(
            &dest,
            port.unwrap_or_else(|| c.port()),
            false,
            &c.home
        )?);
    }
    info["ok"] = json!(true);
    Ok(info)
}
fn backup(c: &Config, exe: &Path, info: &Json) -> Result<Json> {
    let hash = digest(exe)?;
    ensure!(info["sha256"] == hash, "Installed binary has changed");
    let dir = beneath(&c.home, "updates/rollback")?;
    private_dir(&dir)?;
    let file = dir.join(format!("{hash}{EXE_SUFFIX}"));
    download::place(exe, &file)?;
    ensure!(digest(&file)? == hash, "Backup verification failed");
    Ok(json!({"path":file,"version":info["version"],"sha256":hash}))
}
fn release_info(meta: &Json) -> Result<(String, String, String)> {
    let tag = string(&meta["tag_name"]);
    let v = tag.strip_prefix('v').context("Expected vX.Y.Z")?;
    ensure!(!v.starts_with('v'), "Invalid release tag");
    version(v)?;
    ensure!(
        !flag(&meta["prerelease"]) && !flag(&meta["draft"]),
        "Stable releases only"
    );
    let asset = format!("arteliq-{}{EXE_SUFFIX}", target()?);
    let sha = download::asset(meta, &asset)?;
    ensure!(
        sha.len() == 64 && sha.bytes().all(|x| x.is_ascii_hexdigit()),
        "Invalid release digest"
    );
    Ok((
        v.into(),
        format!("https://github.com/{REPO}/releases/download/{tag}/{asset}"),
        sha.into(),
    ))
}
pub fn check(c: &Config) -> Json {
    let mut status = json!({"channel":"GitHub Releases","current":VERSION,"checked_at":now(),"available":false,"can_update":false,"behind":0});
    let res = (|| -> Result<()> {
        let release = download::release(REPO, "latest")?;
        let remote = string(&release["tag_name"]);
        status["remote"] = json!(remote);
        if version(remote)? <= version(VERSION)? {
            status["reason"] = json!("Установлена актуальная версия");
            return Ok(());
        }
        status["available"] = json!(true);
        status["behind"] = json!(1);
        status["notes"] = json!(clip(string(&release["body"]), 5000));
        release_info(&release)?;
        if let Err(e) = managed(c) {
            status["reason"] = json!(e.to_string())
        } else {
            status["can_update"] = json!(true)
        }
        Ok(())
    })();
    if let Err(e) = res {
        status["fetch_error"] = json!(redact(clip(&e.to_string(), 500)));
        status["reason"] = status["fetch_error"].clone()
    }
    status
}
#[derive(Clone, Copy, PartialEq, Eq)]
pub enum Action {
    Update,
    Rollback,
    Reinstall,
}
pub fn apply(c: &Config, action: Action) -> Result<Json> {
    apply_version(c, action, None)
}
fn apply_version(c: &Config, action: Action, expected: Option<&str>) -> Result<Json> {
    let _guard = lock(&c.home.join(".update.lock"))?;
    let (dest, info) = managed(c)?;
    ensure!(
        info["sha256"] == digest(&dest)? && info["version"] == VERSION,
        "Installation changed; restart Arteliq first"
    );
    let dir = beneath(&c.home, "updates")?;
    private_dir(&dir)?;
    let stage = tempfile::tempdir_in(&dir)?;
    let file = stage.path().join(file_name());
    let v = if action == Action::Rollback {
        let p = &info["previous"];
        let version_str = p["version"].as_str().context("Нет предыдущей версии")?;
        version(version_str)?;
        let expected = string(&p["sha256"]);
        ensure!(
            expected.len() == 64 && expected.bytes().all(|c| c.is_ascii_hexdigit()),
            "Invalid backup info"
        );
        let fallback = beneath(&dir, format!("rollback/{expected}{EXE_SUFFIX}"))?;
        ensure!(
            digest(&fallback)? == expected,
            "Нарушена целостность резервной копии"
        );
        download::place(&fallback, &file)?;
        version_str.to_owned()
    } else {
        let tag = if action == Action::Reinstall {
            format!("v{VERSION}")
        } else {
            "latest".into()
        };
        let meta = download::release(REPO, &tag)?;
        let (v, url, hash) = release_info(&meta)?;
        ensure!(
            expected.is_none_or(|tag| tag == string(&meta["tag_name"])),
            "Вышло другое обновление. Проверьте версию повторно."
        );
        if action == Action::Reinstall {
            ensure!(v == VERSION, "Unexpected reinstall version")
        } else {
            ensure!(
                version(&v)? > version(VERSION)?,
                "Установлена актуальная версия"
            )
        }
        let asset = download::binary(&url, &hash, stage.path())?;
        download::place(asset.path(), &file)?;
        v
    };
    verify(&file, &v)?;
    let prev = if action == Action::Reinstall {
        info["previous"].clone()
    } else {
        backup(c, &dest, &info)?
    };
    let next = publish(c, &file, &dest, &v, prev)?;
    let mut result = json!({"ok":true,"from":VERSION,"to":v,"sha256":next["sha256"],"rollback":action==Action::Rollback,"ts":now(),"path":dest});
    if journal::append(&journal_file(c), &result).is_err() {
        result["warning"] = json!("Не удалось записать историю обновлений");
    }
    if let Some(old) = info["previous"]["sha256"]
        .as_str()
        .filter(|s| s.len() == 64 && s.bytes().all(|b| b.is_ascii_hexdigit()))
        && next["sha256"] != old
        && next["previous"]["sha256"] != old
    {
        let _ = fs::remove_file(dir.join("rollback").join(format!("{old}{EXE_SUFFIX}")));
    }
    Ok(result)
}
#[derive(Default, Clone)]
pub struct Updater(Arc<Mutex<Json>>);
impl Updater {
    pub fn status(&self, c: &Config, fetch: bool) -> Result<Json> {
        let mut state = self.0.lock().unwrap();
        if state.is_null() {
            *state = json!({"current":VERSION,"channel":"GitHub Releases","available":false,"state":{"phase":"idle"}})
        }
        if fetch {
            let mut info = check(c);
            info["state"] = state["state"].clone();
            *state = info;
        }
        let mut info = state.clone();
        info["history"] = json!(journal::tail_rows(&journal_file(c), 5)?);
        info["can_rollback"] = json!(managed(c).is_ok_and(|(_, m)| m["previous"].is_object()));
        Ok(info)
    }
    pub fn apply(&self, c: &Config, action: Action) -> Result<Json> {
        self.apply_version(c, action, None)
    }
    pub fn apply_version(
        &self,
        c: &Config,
        action: Action,
        expected: Option<&str>,
    ) -> Result<Json> {
        {
            let mut state = self.0.lock().unwrap();
            if state.is_null() {
                *state = json!({})
            }
            ensure!(
                !matches!(
                    string(&state["state"]["phase"]),
                    "verifying" | "restart_pending"
                ),
                "Обновление уже выполняется"
            );
            state["state"] = json!({"phase":"verifying","since":now()});
        }
        let res = apply_version(c, action, expected);
        let mut state = self.0.lock().unwrap();
        state["state"] = match &res {
            Ok(info) => json!({"phase":"restart_pending","to":info["to"],"path":info["path"]}),
            Err(e) => json!({"phase":"error","error":redact(&e.to_string())}),
        };
        res
    }
    pub fn restart(&self) -> Option<PathBuf> {
        let state = self.0.try_lock().ok()?;
        state["state"]["path"].as_str().map(PathBuf::from)
    }
}
#[cfg(test)]
mod tests {
    #[test]
    fn short_command_never_replaces_an_unknown_file() -> Result<()> {
        let d = tempfile::tempdir()?;
        let exe = d.path().join(file_name());
        fs::write(&exe, b"native")?;
        let short = d.path().join(format!("artel{EXE_SUFFIX}"));
        fs::write(&short, b"unrelated")?;
        assert!(alias(&exe, &Json::Null).is_err());
        assert_eq!(fs::read(&short)?, b"unrelated");
        Ok(())
    }
    use super::*;
    #[test]
    fn versions_and_asset_names_are_strict() -> Result<()> {
        assert!(version("v0.10.0")? > version("0.9.12")?);
        for bad in [
            "v1", "v2.0.0/a", "v1.02.3", "vv1.2.3", "v100.0.x", "3.4.5.6",
        ] {
            assert!(version(bad).is_err());
        }
        let digest = sha("data");
        let m = json!({"tag_name":"v0.3.0","assets":[{"name":format!("arteliq-{}{}",target()?,EXE_SUFFIX),"digest":format!("sha256:{digest}"),"browser_download_url":"file:///tmp/x"}]});
        let (v, url, hash) = release_info(&m)?;
        assert_eq!(v, "0.3.0");
        assert_eq!(hash, digest);
        assert!(url.starts_with("https://github.com/MisterReds/arteliq/"));
        Ok(())
    }
    #[test]
    fn managed_install_never_replaces_modified_binary() -> Result<()> {
        let d = tempfile::tempdir()?;
        let c = Config::at(d.path().to_owned(), None)?;
        let path = d.path().join(file_name());
        fs::write(&path, b"local")?;
        let bad = json!({"version":"1.0.0","sha256":sha("fake")});
        assert!(backup(&c, &path, &bad).is_err());
        assert_eq!(fs::read(&path)?, b"local");
        let ok = json!({"version":"1.0.0","sha256":sha("local")});
        let copy = backup(&c, &path, &ok)?;
        assert_eq!(digest(Path::new(string(&copy["path"])))?, sha("local"));
        assert!(managed(&c).is_err());
        Ok(())
    }
}
