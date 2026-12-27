//! Installation of project tools. Gate preparation and the agent tool use
//! only the embedded catalogue. System packages require an explicit opt-in.
use crate::{
    Json, Result, checks,
    config::Config,
    download,
    events::{Log, redact},
    process::{self, Stop},
    project::Project,
    routing,
    util::*,
};
use anyhow::{Context, bail, ensure};
use serde_json::json;
use std::{
    collections::HashMap,
    env::consts::{ARCH, EXE_SUFFIX, OS},
    fs,
    path::{Path, PathBuf},
    sync::{LazyLock, Mutex},
    time::{Duration, Instant},
};

static CATALOGUE: LazyLock<Json> = LazyLock::new(|| {
    serde_yaml_ng::from_str(include_str!("../data/tools.yaml")).expect("bundled catalogue")
});
fn platform() -> String {
    let arch = if OS == "macos" && ARCH == "aarch64" {
        "arm64"
    } else {
        ARCH
    };
    format!("{OS}-{arch}")
}
fn valid(name: &str) -> bool {
    name.len() <= 80
        && name
            .as_bytes()
            .first()
            .is_some_and(u8::is_ascii_alphanumeric)
        && name
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b"._+-".contains(&b))
        && !name.contains("..")
}
fn entry(name: &str) -> Option<&'static Json> {
    CATALOGUE["tools"]
        .as_object()?
        .iter()
        .find(|(k, v)| k.as_str() == name || v["bin"] == name)
        .map(|(_, v)| v)
}
fn program(name: &str) -> &str {
    entry(name).map_or(name, |v| string(&v["bin"]))
}
pub fn known(name: &str) -> bool {
    valid(name) && (entry(name).is_some() || CATALOGUE["packages"][name].is_object())
}
fn package<'a>(name: &'a str, method: &str) -> &'a str {
    CATALOGUE["packages"][name][method].as_str().unwrap_or(name)
}
fn folder(c: &Config) -> PathBuf {
    c.home.join("tools")
}
pub fn conda_dirs(c: &Config) -> Vec<PathBuf> {
    let mut dirs = vec![
        folder(c).join("conda/envs/artel/bin"),
        folder(c).join("conda/bin"),
    ];
    if cfg!(windows) {
        let root = folder(c).join("conda/envs/artel");
        dirs.extend([root.join("Library/bin"), root.join("Scripts"), root]);
    }
    dirs
}
fn registry(c: &Config) -> PathBuf {
    folder(c).join("installed.json")
}
pub fn installed(c: &Config) -> Result<Json> {
    if !registry(c).exists() {
        return Ok(json!({}));
    }
    let data = read_json(&registry(c))?;
    ensure!(data.is_object(), "Invalid tools registry");
    Ok(data)
}
fn record(c: &Config, name: &str, mut rec: Json, log: Option<&Log>) -> Result<()> {
    rec["ts"] = json!(now());
    let mut records = installed(c)?;
    records[name] = rec.clone();
    write_json(&registry(c), &records)?;
    if let Some(log) = log {
        rec["tool"] = json!(name);
        log.emit("provision/install", rec)?;
    }
    Ok(())
}
fn pinned(c: &Config, prog: &str, why: &str, log: Option<&Log>) -> Result<PathBuf> {
    let spec = entry(prog).context("No pinned build")?;
    let meta = &spec["platforms"][platform()];
    let url = meta["url"].as_str().context("No build for this platform")?;
    let dir = beneath(&c.home, "tools/bin")?;
    private_dir(&dir)?;
    let dest = beneath(&dir, format!("{prog}{EXE_SUFFIX}"))?;
    ensure!(!dest.exists(), "Refusing to overwrite local file");
    let file = download::binary(url, string(&meta["sha256"]), &dir)?;
    let file = match meta["member"].as_str() {
        Some(name) => download::unpack_one(file.path(), name)?,
        None => file,
    };
    download::place(file.path(), &dest)?;
    let digest = sha(fs::read(&dest)?);
    record(
        c,
        prog,
        json!({"path":dest,"method":"download","version":spec["version"],"sha256":digest,"why":why,"packages":[]}),
        log,
    )?;
    Ok(dest)
}
fn mamba(c: &Config, prog: &str, remove: bool, stop: &Stop, log: Option<&Log>) -> Result<PathBuf> {
    ensure!(
        prog != "micromamba" && (remove || c["provision"]["conda"] != false),
        "Conda unavailable or disabled"
    );
    let pkg = package(prog, "conda");
    ensure!(valid(pkg), "Invalid package");
    let binary = match routing::resolve(c, "micromamba") {
        Some(b) => b,
        None if !remove => pinned(
            c,
            "micromamba",
            "Install packages into the private environment",
            log,
        )?,
        _ => bail!("Micromamba not available"),
    };
    let root = beneath(&c.home, "tools/conda")?;
    private_dir(&root)?;
    let env = root.join("envs/artel");
    let verb = if remove {
        "remove"
    } else if env.exists() {
        "install"
    } else {
        "create"
    };
    let mut cmd = process::command(c, "native", binary, &root);
    cmd.env("MAMBA_ROOT_PREFIX", &root)
        .args([verb, "-y", "-p"])
        .arg(&env);
    if !remove {
        cmd.args(["-c", "conda-forge", "--override-channels"]);
    }
    process::capture(cmd.arg(pkg), None, Duration::from_secs(1800), stop, 20000)?.checked()?;
    if remove {
        return Ok(env);
    }
    conda_dirs(c)
        .into_iter()
        .find_map(|d| which(d.join(prog).to_str()?))
        .context("Conda package does not provide this program")
}
fn system(c: &Config, prog: &str, stop: &Stop) -> Result<(PathBuf, &'static str)> {
    ensure!(
        flag(&c["provision"]["system"]) && known(prog),
        "System installation not enabled for {prog}"
    );
    let (method, exe) = match OS {
        "linux" => ("apt", "/usr/bin/sudo"),
        "macos" => ("brew", "brew"),
        "windows" => ("winget", "winget"),
        _ => bail!("No package manager"),
    };
    let pkg = CATALOGUE["packages"][prog][method]
        .as_str()
        .context("No approved system package")?;
    ensure!(valid(pkg), "Invalid package");
    let mut cmd = process::command(c, "native", exe, &c.home);
    match method {
        "apt" => {
            let wrapper = "/usr/local/sbin/artel-root";
            ensure!(
                Path::new(wrapper).is_file(),
                "Owner-managed package helper not installed"
            );
            cmd.args(["-n", wrapper, "apt-install", pkg]);
        }
        "brew" => {
            cmd.args(["install", pkg]);
        }
        _ => {
            cmd.args(["install", "--scope", "user", "-e", "--id", pkg, "--silent"]);
        }
    }
    process::capture(&mut cmd, None, Duration::from_secs(1800), stop, 20000)?.checked()?;
    let mut path = routing::resolve(c, prog);
    #[cfg(unix)]
    if path.is_none()
        && let Some(alias) = CATALOGUE["packages"][prog]["alias"]
            .as_str()
            .and_then(which)
    {
        let dir = beneath(&c.home, "tools/bin")?;
        private_dir(&dir)?;
        let dest = dir.join(prog);
        std::os::unix::fs::symlink(alias, &dest)?;
        path = Some(dest)
    }
    Ok((
        path.context("Installed package did not provide this program")?,
        method,
    ))
}
fn install(c: &Config, name: &str, why: &str, log: Option<&Log>, stop: &Stop) -> Result<PathBuf> {
    let prog = program(name);
    if let Some(path) = routing::resolve(c, prog) {
        return Ok(path);
    }
    stop.check()?;
    private_dir(&beneath(&c.home, "tools")?)?;
    let _guard = lock(&folder(c).join("provision.lock"))?;
    if let Some(path) = routing::resolve(c, prog) {
        return Ok(path);
    }
    installed(c)?;
    if entry(prog).is_some_and(|spec| spec["platforms"][platform()].is_object()) {
        return pinned(c, prog, why, log);
    }
    let (path, method) = match mamba(c, prog, false, stop, log) {
        Ok(p) => (p, "conda"),
        Err(e) => {
            stop.check()?;
            system(c, prog, stop).with_context(|| {
                format!(
                    "{}; system route unavailable",
                    redact(tail(&e.to_string(), 300))
                )
            })?
        }
    };
    record(
        c,
        prog,
        json!({"method":method,"version":if method=="conda"{"conda-forge"}else{""},"path":path,"why":why,"packages":[package(prog,method)]}),
        log,
    )?;
    Ok(path)
}
pub fn ensure_tool(
    c: &Config,
    name: &str,
    why: &str,
    log: Option<&Log>,
    stop: &Stop,
) -> Result<PathBuf> {
    ensure!(valid(name), "Invalid tool name");
    if log.is_some() {
        ensure!(known(name), "Program is not in the approved catalogue");
        ensure!(
            c["provision"]["auto"] != false,
            "Automatic installation disabled"
        );
    }
    let res = install(c, name, clip(why, 400), log, stop);
    if let Err(e) = &res
        && let Some(log) = log
    {
        log.emit(
            "provision/failed",
            json!({"tool":name,"why":clip(why,400),"reason":redact(clip(&format!("{e:#}"),500))}),
        )?;
    }
    res
}
pub fn remove(c: &Config, name: &str, stop: &Stop) -> Result<Json> {
    ensure!(valid(name), "Invalid name");
    let name = program(name);
    let _guard = lock(&folder(c).join("provision.lock"))?;
    let mut records = installed(c)?;
    let rec = &records[name];
    ensure!(rec.is_object(), "Program not installed by Arteliq");
    match string(&rec["method"]) {
        "download" => {
            let dest = beneath(&c.home, format!("tools/bin/{name}{EXE_SUFFIX}"))?;
            ensure!(
                entry(name).is_some() && rec["path"] == json!(dest),
                "Program is not managed here"
            );
            if dest.exists() {
                if let Some(hash) = rec["sha256"].as_str() {
                    ensure!(
                        sha(fs::read(&dest)?) == hash,
                        "Program changed since installation"
                    );
                }
                fs::remove_file(&dest)?;
            }
        }
        "conda" => {
            mamba(c, name, true, stop, None)?;
        }
        _ => bail!("System packages must be removed with their own manager"),
    }
    records.as_object_mut().unwrap().remove(name);
    write_json(&registry(c), &records)?;
    Ok(json!({"ok":true,"removed":name}))
}
pub fn prepare(p: &Project, cmds: &[String], stop: &Stop) {
    type Failures = Mutex<HashMap<(PathBuf, String), Instant>>;
    static FAILED: LazyLock<Failures> = LazyLock::new(Default::default);
    if p.config["provision"]["auto"] == false {
        return;
    }
    for name in checks::missing(&p.config, cmds) {
        if !known(&name) || stop.cancelled() {
            continue;
        }
        let key = (p.config.home.clone(), name.clone());
        if FAILED
            .lock()
            .unwrap()
            .get(&key)
            .is_some_and(|t| t.elapsed().as_secs() < 600)
        {
            continue;
        }
        if ensure_tool(
            &p.config,
            &name,
            "Required for a task check",
            Some(&p.log),
            stop,
        )
        .is_err()
        {
            let mut failed = FAILED.lock().unwrap();
            failed.retain(|_, t| t.elapsed().as_secs() < 600);
            failed.insert(key, Instant::now());
        }
    }
}
#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn all_pins_are_complete_and_packages_restricted() {
        for (_, v) in CATALOGUE["tools"].as_object().unwrap() {
            assert!(known(string(&v["bin"])));
            for (_, spec) in v["platforms"].as_object().unwrap() {
                assert!(string(&spec["url"]).starts_with("https://"));
                assert_eq!(hex::decode(string(&spec["sha256"])).unwrap().len(), 32)
            }
        }
        assert_eq!(program("ripgrep"), "rg");
        for bad in [
            "nginx",
            "openssh-server",
            "--help",
            "x/y",
            "x;echo",
            "../../jq",
            "",
        ] {
            assert!(!known(bad))
        }
    }
    #[test]
    fn automatic_installs_require_approval_and_catalogue() -> Result<()> {
        let d = tempfile::tempdir()?;
        let c = Config::at(d.path().join("home"), None)?;
        let log = Log::new(c.home.join("test.jsonl"));
        assert!(ensure_tool(&c, "openssh-server", "test", Some(&log), &Stop::default()).is_err());
        let c = c.override_with(json!({"provision":{"auto":false}}));
        assert!(ensure_tool(&c, "jq", "test", Some(&log), &Stop::default()).is_err());
        assert!(!registry(&c).exists());
        Ok(())
    }
    #[test]
    fn removal_never_trusts_paths_in_registry() -> Result<()> {
        let d = tempfile::tempdir()?;
        let c = Config::at(d.path().join("home"), None)?;
        let path = d.path().join("important");
        fs::write(&path, "test")?;
        private_dir(&folder(&c))?;
        record(&c, "jq", json!({"method":"download","path":path}), None)?;
        assert!(remove(&c, "jq", &Stop::default()).is_err());
        assert!(path.is_file());
        let exe = folder(&c).join(format!("bin/jq{EXE_SUFFIX}"));
        fs::create_dir_all(exe.parent().unwrap())?;
        fs::write(&exe, "changed")?;
        record(
            &c,
            "jq",
            json!({"path":exe,"method":"download","sha256":sha("real")}),
            None,
        )?;
        assert!(remove(&c, "jq", &Stop::default()).is_err());
        assert!(exe.exists());
        fs::write(&exe, "real")?;
        remove(&c, "jq", &Stop::default())?;
        assert!(!exe.exists());
        Ok(())
    }
}
