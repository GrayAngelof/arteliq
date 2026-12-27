//! Linux desktop entry. Unsupported commands replace this process with the installed CLI.
mod desktop;
mod server;
use serde_json::Value;
use std::{
    env, fs, io,
    os::unix::{
        fs::{DirBuilderExt, MetadataExt, PermissionsExt},
        process::CommandExt,
    },
    path::{Path, PathBuf},
    process::Command,
};

fn private(path: &Path) -> io::Result<()> {
    fs::DirBuilder::new()
        .recursive(true)
        .mode(0o700)
        .create(path)?;
    let meta = path.symlink_metadata()?;
    // SAFETY: geteuid takes no arguments and has no preconditions.
    if !meta.is_dir() || meta.uid() != unsafe { libc::geteuid() } {
        return Err(io::Error::other("ожидался личный каталог Arteliq"));
    }
    if meta.mode() & 0o077 != 0 {
        fs::set_permissions(path, fs::Permissions::from_mode(0o700))?;
    }
    Ok(())
}

fn projects(home: &Path) -> Option<String> {
    let dir = home.join("projects");
    if !dir.try_exists().ok()? {
        return Some(String::new());
    }
    let mut rows = Vec::new();
    for entry in fs::read_dir(dir).ok()? {
        let entry = entry.ok()?;
        let path = entry.path().join("project.json");
        if !path.try_exists().ok()? {
            continue;
        }
        let p: Value = serde_json::from_slice(&fs::read(path).ok()?).ok()?;
        let slug = entry.file_name().into_string().ok()?;
        let status = p.get("status")?.as_str()?;
        let name: String = p.get("name")?.as_str()?.chars().take(60).collect();
        rows.push((
            entry.path().metadata().ok()?.modified().ok()?,
            format!("{slug:<42} {status:<14} {name}\n"),
        ));
    }
    rows.sort_by_key(|row| std::cmp::Reverse(row.0));
    Some(rows.into_iter().map(|(_, line)| line).collect())
}

fn python(py: &Path, script: &str) -> io::Result<Command> {
    let mut cmd = Command::new(py);
    cmd.args(["-I", "-c"]);
    if cfg!(feature = "core-extension") && env::var_os("ARTELIQ_PYTHON_DETECTOR").is_none() {
        let lib = env::current_exe()?.with_file_name("arteliq_core.so");
        cmd.arg(format!(
            "{}\ninstall_detector()\n{}",
            include_str!("detector.py"),
            script
        ))
        .arg(lib);
    } else {
        cmd.arg(script);
    }
    Ok(cmd)
}

// The installer keeps versioned bundles in venv/bin/.arteliq-*/.
// Resolve the stable entry again after an update, including on dashboard restart.
fn installed_bin(exe: &Path) -> Option<&Path> {
    let dir = exe.parent()?;
    if !dir.file_name()?.to_str()?.starts_with(".arteliq-") {
        return None;
    }
    dir.parent()
}

fn default_port() -> u16 {
    env::var("ARTEL_PORT")
        .ok()
        .or_else(|| {
            let exe = env::current_exe().ok()?;
            fs::read_to_string(installed_bin(&exe)?.join("arteliq.port")).ok()
        })
        .and_then(|s| s.trim().parse().ok())
        .unwrap_or(8765)
}

fn run() -> io::Result<i32> {
    let args: Vec<_> = env::args_os().skip(1).collect();
    if args == ["--version"] {
        println!("arteliq {}", env!("CARGO_PKG_VERSION"));
        return Ok(0);
    }
    let exe = env::current_exe()?;
    let bin = installed_bin(&exe);
    let base = PathBuf::from(env::var_os("HOME").ok_or_else(|| io::Error::other("HOME missing"))?)
        .join(".artel");
    let home = env::var_os("ARTEL_HOME")
        .map(PathBuf::from)
        .unwrap_or_else(|| base.clone());
    let py = env::var_os("ARTELIQ_PYTHON")
        .map(PathBuf::from)
        .or_else(|| bin.map(|b| b.join("python")))
        .unwrap_or_else(|| base.join("venv/bin/python"));
    if env::var_os("ARTELIQ_PYTHON_ONLY").is_none() {
        if let Some((port, background)) = server::cli(&args) {
            let code = server::serve(&py, port, background)?;
            if code == 73 {
                let entry = bin.map(|b| b.join("arteliq-fast")).unwrap_or(exe);
                return Err(Command::new(entry).args(&args).exec());
            }
            if code != 72 || background {
                return Ok(code);
            }
        }
        if cfg!(feature = "core-extension")
            && args.first().is_some_and(|s| s == "run" || s == "resume")
        {
            let mut cmd = python(&py, "from artel.cli import main; raise SystemExit(main())")?;
            return Err(cmd.args(args).exec());
        }
        if args == ["status"] && !home.as_os_str().is_empty() {
            private(&home)?;
            if let Some(table) = projects(&home) {
                print!("{table}");
                return Ok(0);
            }
        }
        if args.first().is_some_and(|a| a == "app") {
            if let Some(options) = desktop::parse(&args[1..]) {
                if let Some(code) = desktop::activate(&home, &py, options)? {
                    return Ok(code);
                }
            }
        }
    }
    Err(Command::new(py)
        .args(["-I", "-m", "artel.cli"])
        .args(args)
        .exec())
}

fn main() {
    std::process::exit(run().unwrap_or_else(|e| {
        eprintln!("Arteliq: {e}");
        1
    }));
}
