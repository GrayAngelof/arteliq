use crate::{
    Json, Result, config::Config, download, embeddings, events::redact, routing, util::*,
    workspace::digest,
};
use anyhow::{Context, bail, ensure};
use serde_json::json;
use std::{
    env::consts::{ARCH, EXE_SUFFIX, OS},
    fs,
    path::{Path, PathBuf},
    sync::{Arc, Mutex},
};
fn check(name: &str) -> Result<()> {
    ensure!(
        matches!(name, "codex" | "claude" | "embeddings"),
        "Unknown provider"
    );
    Ok(())
}
fn arch() -> Result<&'static str> {
    match ARCH {
        "aarch64" => Ok("arm64"),
        "x86_64" => Ok("x64"),
        _ => bail!("Unsupported architecture"),
    }
}
fn codex(dir: &Path, log: &dyn Fn(&str)) -> Result<tempfile::NamedTempFile> {
    let target = match OS {
        "linux" => "unknown-linux-musl",
        "macos" => "apple-darwin",
        "windows" => "pc-windows-msvc.exe",
        _ => bail!("Unsupported Codex platform"),
    };
    let member = format!("codex-{ARCH}-{target}");
    let asset = format!("{member}.{}", if cfg!(windows) { "zip" } else { "tar.gz" });
    let r = download::release("openai/codex", "latest")?;
    let tag = string(&r["tag_name"]);
    ensure!(
        component(tag) && tag.starts_with("rust-v"),
        "Invalid Codex release"
    );
    log(&format!("Codex {tag} · {asset}"));
    let archive = download::binary(
        &format!("https://github.com/openai/codex/releases/download/{tag}/{asset}"),
        download::asset(&r, &asset)?,
        dir,
    )?;
    download::unpack_one(archive.path(), &member)
}
fn claude(dir: &Path, log: &dyn Fn(&str)) -> Result<tempfile::NamedTempFile> {
    let base = "https://downloads.claude.ai/claude-code-releases";
    let system = match OS {
        "linux" => "linux",
        "macos" => "darwin",
        "windows" => "win32",
        _ => bail!("Unsupported Claude Code platform"),
    };
    let musl = cfg!(all(target_os = "linux", target_env = "musl"))
        && !Path::new("/etc/ld.so.cache").is_file();
    let key = format!("{system}-{}{}", arch()?, if musl { "-musl" } else { "" });
    let v = download::text(&format!("{base}/latest"))?;
    let v = v.trim();
    ensure!(
        component(v)
            && v.len() < 48
            && v.bytes()
                .all(|b| b.is_ascii_alphanumeric() || b".-".contains(&b)),
        "Invalid release"
    );
    let m = download::json(&format!("{base}/{v}/manifest.json"))?;
    let hash = m["platforms"][&key]["checksum"]
        .as_str()
        .context("No Claude Code build for this platform")?;
    log(&format!("Claude Code {v} · {key}"));
    download::binary(&format!("{base}/{v}/{key}/claude{EXE_SUFFIX}"), hash, dir)
}
fn llama(dir: &Path, log: &dyn Fn(&str)) -> Result<()> {
    let platform = match OS {
        "windows" => "win-cpu",
        "linux" => "ubuntu",
        "macos" => "macos",
        _ => bail!("Platform not supported"),
    };
    let asset = format!(
        "llama-b11459-bin-{platform}-{}.{}",
        arch()?,
        if cfg!(windows) { "zip" } else { "tar.gz" }
    );
    let manifest: Json = serde_json::from_str(include_str!("../../data/llama-b11459.json"))?;
    let hash = manifest[&asset].as_str().context("No matching server")?;
    log(&format!("llama.cpp · {asset}"));
    let archive = download::binary(
        &format!("https://github.com/ggml-org/llama.cpp/releases/download/b11459/{asset}"),
        hash,
        dir,
    )?;
    let stage = tempfile::tempdir_in(dir)?;
    let server = format!("llama-server{EXE_SUFFIX}");
    let files = download::extract(archive.path(), stage.path(), |s| {
        s == server
            || s.ends_with(".dll")
            || s.ends_with(".dylib")
            || s.ends_with(".so")
            || s.contains(".so.")
    })?;
    let binary = stage.path().join(&server);
    ensure!(files.contains(&binary), "Server missing from archive");
    download::executable(&binary)?;
    let dest = beneath(dir, "llama/arteliq-b11459")?;
    fs::create_dir_all(dest.parent().unwrap())?;
    ensure!(!dest.exists(), "Server directory already exists");
    fs::rename(stage.path(), &dest)?;
    Ok(())
}
fn local(c: &Config, dir: &Path, log: &dyn Fn(&str)) -> Result<PathBuf> {
    use embeddings::{MODEL, REPO};
    let model = embeddings::model_path(c);
    let q = embeddings::quant(c);
    ensure!(
        q.len() <= 26
            && q.bytes()
                .all(|b| b.is_ascii_alphanumeric() || b"_-".contains(&b)),
        "Invalid quantization"
    );
    let name = format!("{MODEL}-{q}.gguf");
    let models = beneath(dir, "models")?;
    private_dir(&models)?;
    ensure!(beneath(&models, &name)? == model, "Invalid path");
    if embeddings::binary(c).is_none() {
        llama(dir, log)?;
    }
    if !model.exists() {
        let listing = download::json(&format!(
            "https://huggingface.co/api/models/{REPO}/tree/main"
        ))?;
        let entry = array(&listing)
            .iter()
            .find(|m| m["path"] == name)
            .context("Unknown model variant")?;
        let hash = entry["lfs"]["oid"]
            .as_str()
            .context("No published model hash")?;
        log(&format!(
            "{name} · {} МБ",
            number(&entry["size"]) / 1_000_000
        ));
        let file = download::binary(
            &format!("https://huggingface.co/{REPO}/resolve/main/{name}"),
            hash,
            &models,
        )?;
        file.persist_noclobber(&model)?;
        write_json(
            &model.with_extension("arteliq.json"),
            &json!({"sha256":hash}),
        )?;
    }
    embeddings::reset();
    Ok(model)
}
pub fn install(c: &Config, name: &str, log: &dyn Fn(&str)) -> Result<Json> {
    check(name)?;
    let dir = beneath(&c.home, "tools")?;
    private_dir(&dir)?;
    let _guard = lock(&dir.join(format!("install-{name}.lock")))?;
    let path = if name == "embeddings" {
        local(c, &dir, log)?
    } else {
        let bins = beneath(&dir, "bin")?;
        private_dir(&bins)?;
        let dest = beneath(&bins, format!("{name}{EXE_SUFFIX}"))?;
        if let Some(existing) = routing::resolve(c, name)
            && existing != dest
        {
            return Ok(json!({"ok":true,"path":existing,"already":true}));
        }
        let marker = dir.join(format!("{name}.arteliq.json"));
        if dest.exists() {
            ensure!(
                read_json(&marker)
                    .ok()
                    .is_some_and(|r| digest(&dest).is_ok_and(|h| r["sha256"] == h)),
                "Local binary is not managed by this installer"
            );
        }
        let binary = if name == "codex" {
            codex(&dir, log)?
        } else {
            claude(&dir, log)?
        };
        download::place(binary.path(), &dest)?;
        write_json(&marker, &json!({"sha256":digest(&dest)?}))?;
        routing::invalidate();
        dest
    };
    log("Готово");
    Ok(json!({"ok":true,"path":path}))
}
fn remove_owned(path: &Path, marker: &Path) -> Result<()> {
    let res = read_json(marker).context("Not installed by Arteliq. No files removed")?;
    ensure!(
        path.is_file() && !path.is_symlink() && res["sha256"] == digest(path)?,
        "File has changed since installation"
    );
    fs::remove_file(path)?;
    fs::remove_file(marker)?;
    Ok(())
}
pub fn uninstall(c: &Config, name: &str) -> Result<Json> {
    check(name)?;
    let dir = beneath(&c.home, "tools")?;
    let _guard = lock(&dir.join(format!("install-{name}.lock")))?;
    if name == "embeddings" {
        embeddings::reset();
        let path = embeddings::model_path(c);
        let model = beneath(&c.home, path.strip_prefix(&c.home)?)?;
        remove_owned(&model, &model.with_extension("arteliq.json"))?;
        let engine = beneath(&dir, "llama/arteliq-b11459")?;
        if engine.is_dir()
            && !model
                .parent()
                .unwrap()
                .read_dir()?
                .flatten()
                .any(|f| f.path().extension().is_some_and(|s| s == "gguf"))
        {
            fs::remove_dir_all(engine)?;
        }
    } else {
        let path = beneath(&dir, format!("bin/{name}{EXE_SUFFIX}"))?;
        remove_owned(&path, &dir.join(format!("{name}.arteliq.json")))?;
        routing::invalidate();
    }
    Ok(json!({"ok":true}))
}
#[derive(Clone)]
pub struct Installer(Arc<Mutex<Json>>);
impl Default for Installer {
    fn default() -> Self {
        Self(Arc::new(Mutex::new(json!({}))))
    }
}
impl Installer {
    pub fn state(&self) -> Json {
        self.0.lock().unwrap().clone()
    }
    pub fn start(&self, c: Config, name: &str) -> Result<Json> {
        check(name)?;
        let mut state = self.0.lock().unwrap();
        if state[name]["phase"] == "running" {
            return Ok(state[name].clone());
        }
        let init = json!({"phase":"running","log":[]});
        state[name] = init.clone();
        let key = name.to_owned();
        let inner = self.0.clone();
        let t = std::thread::Builder::new()
            .name(format!("install-{name}"))
            .spawn(move || {
                let name = key.as_str();
                let result = install(&c, name, &|s| {
                    inner.lock().unwrap()[name]["log"]
                        .as_array_mut()
                        .unwrap()
                        .push(json!(s))
                });
                let mut state = inner.lock().unwrap();
                match result {
                    Ok(v) => {
                        state[name]["phase"] = json!("done");
                        state[name]["path"] = v["path"].clone()
                    }
                    Err(e) => {
                        state[name]["phase"] = json!("error");
                        state[name]["error"] = json!(redact(clip(&e.to_string(), 450)));
                    }
                }
            });
        if let Err(e) = t {
            state[name]["phase"] = json!("error");
            return Err(e.into());
        }
        Ok(init)
    }
}
#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn no_unmanaged_files_removed() -> Result<()> {
        let d = tempfile::tempdir()?;
        let c = Config::at(d.path().to_path_buf(), None)?;
        let dir = c.home.join("tools");
        fs::create_dir_all(dir.join("bin"))?;
        let tool = dir.join(format!("bin/codex{EXE_SUFFIX}"));
        fs::write(&tool, "example")?;
        assert!(uninstall(&c, "codex").is_err());
        assert!(tool.exists());
        write_json(
            &dir.join("codex.arteliq.json"),
            &json!({"sha256":sha("example")}),
        )?;
        uninstall(&c, "codex")?;
        assert!(!tool.exists());
        assert!(Installer::default().start(c, "../codex").is_err());
        Ok(())
    }
    #[test]
    fn keep_unrelated_models() -> Result<()> {
        let d = tempfile::tempdir()?;
        let c = Config::at(d.path().to_path_buf(), None)?;
        let model = embeddings::model_path(&c);
        let other = model.with_file_name("mine.gguf");
        fs::create_dir_all(model.parent().unwrap())?;
        fs::write(&other, "user")?;
        fs::write(&model, "managed")?;
        write_json(
            &model.with_extension("arteliq.json"),
            &json!({"sha256":sha("managed")}),
        )?;
        uninstall(&c, "embeddings")?;
        assert!(!model.exists());
        assert!(other.is_file());
        Ok(())
    }
}
