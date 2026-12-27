use anyhow::{Context, Result, bail, ensure};
use globset::{Glob, GlobSet, GlobSetBuilder};
use std::{
    collections::BTreeSet,
    fs::{File, OpenOptions},
    io::{Read, Write},
    os::unix::fs::{MetadataExt, OpenOptionsExt, PermissionsExt},
    path::Path,
    process::Command,
};

struct Policy {
    allowed: BTreeSet<String>,
    denied: GlobSet,
    max: usize,
}
fn valid(name: &str) -> bool {
    (2..=100).contains(&name.len())
        && name.as_bytes()[0].is_ascii_alphanumeric()
        && name
            .bytes()
            .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b"+.-".contains(&b))
        && !name.ends_with('-')
        && !name.ends_with(".deb")
}
impl Policy {
    fn parse(text: &str) -> Result<Self> {
        let mut allowed = BTreeSet::new();
        let mut denied = GlobSetBuilder::new();
        for rule in include_str!("../../data/apt-denied.txt").lines() {
            denied.add(Glob::new(rule)?);
        }
        let mut max: Option<usize> = None;
        for line in text
            .lines()
            .map(str::trim)
            .filter(|s| !s.is_empty() && !s.starts_with('#'))
        {
            match line.split_once('=') {
                Some(("allow", name)) if valid(name) => {
                    allowed.insert(name.into());
                }
                Some(("deny", pattern))
                    if !pattern.is_empty()
                        && pattern.bytes().all(|b| {
                            b.is_ascii_lowercase() || b.is_ascii_digit() || b"+.-*?".contains(&b)
                        }) =>
                {
                    denied.add(Glob::new(pattern)?);
                }
                Some(("maxdeps", number))
                    if number.len() <= 4 && number.bytes().all(|b| b.is_ascii_digit()) =>
                {
                    let v = number.parse::<usize>()?;
                    max = Some(max.map_or(v, |x| v.min(x)))
                }
                _ => bail!("Invalid package policy"),
            }
        }
        Ok(Self {
            allowed,
            denied: denied.build()?,
            max: max.unwrap_or(25),
        })
    }
    fn validate(&self, names: &[String]) -> Result<()> {
        ensure!(
            (1..=20).contains(&names.len()),
            "Expected 1 to 20 package names"
        );
        for name in names {
            ensure!(
                valid(name) && self.allowed.contains(name) && !self.denied.is_match(name),
                "Package not permitted"
            );
        }
        Ok(())
    }
    fn validate_plan(&self, plan: &str) -> Result<()> {
        let mut count = 0;
        for line in plan.lines() {
            ensure!(!line.starts_with("Remv "), "Removal is not permitted");
            if let Some(rest) = line.strip_prefix("Inst ") {
                let name = rest
                    .split_whitespace()
                    .next()
                    .context("Bad simulation")?
                    .split(':')
                    .next()
                    .unwrap_or("");
                ensure!(
                    valid(name) && !self.denied.is_match(name),
                    "Disallowed dependency: {name}"
                );
                count += 1;
                ensure!(count <= self.max, "Dependency limit exceeded")
            }
        }
        Ok(())
    }
}
fn owned(file: &File) -> Result<()> {
    let m = file.metadata()?;
    ensure!(
        m.is_file() && m.uid() == 0 && m.gid() == 0 && matches!(m.mode() & 0o7777, 0o600 | 0o644),
        "Expected root:root with mode 0644 or 0600"
    );
    Ok(())
}
fn policy() -> Result<Policy> {
    let conf = OpenOptions::new()
        .read(true)
        .custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK)
        .open("/etc/artel-root.conf")?;
    owned(&conf)?;
    let mut buf = String::new();
    conf.take(65537).read_to_string(&mut buf)?;
    ensure!(buf.len() <= 65536, "Oversized policy");
    Policy::parse(&buf)
}
fn command(bin: &str) -> Command {
    let mut cmd = Command::new(bin);
    cmd.current_dir("/")
        .env_clear()
        .env("PATH", "/usr/sbin:/usr/bin:/sbin:/bin")
        .env("HOME", "/root")
        .env("LC_ALL", "C")
        .env("DEBIAN_FRONTEND", "noninteractive");
    cmd
}
fn simulate(names: &[String]) -> Result<String> {
    for name in names {
        let output = command("/usr/bin/apt-cache")
            .args(["show", "--no-all-versions", "--", name])
            .output()?;
        ensure!(
            output.status.success()
                && String::from_utf8(output.stdout)?
                    .lines()
                    .any(|s| s.strip_prefix("Package: ") == Some(name.as_str())),
            "No exact package"
        );
    }
    let res = command("/usr/bin/apt-get")
        .args([
            "-s",
            "install",
            "--no-install-recommends",
            "--no-remove",
            "--",
        ])
        .args(names)
        .output()?;
    ensure!(res.status.success(), "Cannot resolve packages");
    Ok(String::from_utf8(res.stdout)?)
}
fn apt(names: &[String]) -> Result<()> {
    for turn in 0..2 {
        let rules = policy()?;
        rules.validate(names)?;
        if turn > 0 {
            ensure!(
                command("/usr/bin/apt-get")
                    .args(["update", "-qq"])
                    .status()?
                    .success(),
                "Package index refresh failed"
            )
        }
        let plan = match simulate(names) {
            Ok(v) => v,
            Err(_) if turn == 0 => continue,
            Err(e) => return Err(e),
        };
        rules.validate_plan(&plan)?;
        if command("/usr/bin/apt-get")
            .args([
                "install",
                "-y",
                "--no-install-recommends",
                "--no-remove",
                "--",
            ])
            .args(names)
            .status()?
            .success()
        {
            return Ok(());
        }
    }
    bail!("Package installation failed")
}
fn apparmor() -> Result<()> {
    let parser = "/usr/sbin/apparmor_parser";
    if !Path::new("/etc/apparmor.d/abi/4.0").is_file() || !Path::new(parser).is_file() {
        return Ok(());
    }
    let bin = std::fs::symlink_metadata("/usr/bin/bwrap")?;
    ensure!(
        bin.is_file() && bin.uid() == 0 && bin.mode() & 0o022 == 0 && bin.mode() & 0o111 != 0,
        "Expected system bubblewrap"
    );
    let dst = Path::new("/etc/apparmor.d/artel-bwrap");
    let content = include_bytes!("../../data/artel-bwrap.apparmor");
    if dst.try_exists()? {
        let mut f = OpenOptions::new()
            .read(true)
            .custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK)
            .open(dst)?;
        owned(&f)?;
        let mut previous = Vec::new();
        (&mut f).take(64 * 1024).read_to_end(&mut previous)?;
        ensure!(
            previous == content,
            "An administrator installed a different profile"
        )
    } else {
        let mut file = tempfile::NamedTempFile::new_in("/etc/apparmor.d")?;
        file.write_all(content)?;
        file.as_file()
            .set_permissions(std::fs::Permissions::from_mode(0o644))?;
        file.as_file().sync_all()?;
        file.persist_noclobber(dst)?;
    }
    ensure!(
        command(parser).arg("-r").arg(dst).status()?.success(),
        "Profile load failed"
    );
    Ok(())
}
pub fn run() -> Result<()> {
    // SAFETY: geteuid takes no arguments or pointers and reads the process UID.
    ensure!(
        unsafe { libc::geteuid() } == 0,
        "Administrator privileges required"
    );
    let args = std::env::args().skip(1).collect::<Vec<_>>();
    match args.as_slice() {
        [action, names @ ..] if action == "apt-install" => apt(names),
        [action] if action == "apparmor-bwrap" => apparmor(),
        _ => bail!("Expected apt-install PACKAGES or apparmor-bwrap"),
    }
}
#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn strict_allowlist_even_with_bad_administrator_input() -> Result<()> {
        let policy = Policy::parse("allow=git\nallow=apt\nallow=web-agent\nallow=foo\ndeny=f?o\n")?;
        policy.validate(&["git".into()])?;
        for invalid in [
            "--help",
            "g?t",
            "git-*",
            "git:amd64",
            "git-",
            "app.deb",
            "web-agent",
            "foo",
            "apt",
            "curl",
            "$(cmd)",
            "a",
        ] {
            assert!(policy.validate(&[invalid.into()]).is_err(), "{invalid}")
        }
        assert!(Policy::parse("allow=git\nmaxdeps=no").is_err());
        assert!(Policy::parse("allow=git\ndeny=[abc]").is_err());
        Ok(())
    }
    #[test]
    fn examine_every_dependency_and_refuse_removals() -> Result<()> {
        let p = Policy::parse("allow=git\nmaxdeps=3\nmaxdeps=1\ndeny=bad*")?;
        p.validate_plan("Inst git:amd64 (1.0)\nConf git")?;
        for s in [
            "Inst git\nInst foo",
            "Inst bad1",
            "Inst nginx:amd64",
            "Remv package",
            "Inst openssh-server",
        ] {
            assert!(p.validate_plan(s).is_err(), "{s}")
        }
        Ok(())
    }
}
