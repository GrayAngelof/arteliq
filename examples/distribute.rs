//! Build a wheel of native executables and a checksummed GitHub release asset.
//! Never imports the project into an interpreter or embeds an interpreter.
use anyhow::{Context, Result, ensure};
use arteliq::{
    VERSION, update,
    util::{atomic, read_limited},
    workspace::digest,
};
use base64::{Engine, engine::general_purpose::URL_SAFE_NO_PAD};
use clap::Parser;
use sha2::{Digest, Sha256};
use std::{
    env::consts::{ARCH, EXE_SUFFIX, OS},
    fs,
    io::{Seek, Write},
    path::{Path, PathBuf},
    process::Command,
};
use zip::{CompressionMethod, ZipWriter, write::SimpleFileOptions};

#[derive(Parser)]
struct Options {
    /// A release build for this machine.
    binary: PathBuf,
    #[arg(long, default_value = "dist")]
    out: PathBuf,
    #[arg(long)]
    tag: Option<String>,
    /// Omit a wheel, for example for an extra static binary.
    #[arg(long)]
    binary_only: bool,
}
fn glibc(symbols: &str) -> Result<(u32, u32)> {
    let re = regex::Regex::new(r"\bGLIBC_(\d+)\.(\d+)(?:\.\d+)?\b")?;
    re.captures_iter(symbols)
        .filter_map(|c| Some((c[1].parse().ok()?, c[2].parse().ok()?)))
        .max()
        .context("Cannot determine required glibc version")
}
fn platform(binary: &Path) -> Result<String> {
    Ok(match (OS, ARCH) {
        ("linux", arch @ ("aarch64" | "x86_64")) if cfg!(target_env = "gnu") => {
            let test = Command::new("readelf")
                .env("LC_ALL", "C")
                .args(["--version-info", "--wide", "--dynamic"])
                .arg(binary)
                .output()?;
            ensure!(test.status.success(), "readelf failed");
            let symbols = String::from_utf8(test.stdout)?;
            for name in regex::Regex::new(r"Shared library: \[([^\]]+)\]")?.captures_iter(&symbols)
            {
                ensure!(
                    matches!(
                        &name[1],
                        "libc.so.6"
                            | "libdl.so.2"
                            | "libm.so.6"
                            | "libpthread.so.0"
                            | "librt.so.1"
                            | "libgcc_s.so.1"
                            | "ld-linux-x86-64.so.2"
                            | "ld-linux-aarch64.so.1"
                    ),
                    "Unexpected shared library {}",
                    &name[1]
                )
            }
            let (major, minor) = glibc(&symbols)?;
            ensure!(major == 2 && minor >= 17, "Unsupported Linux ABI");
            format!("manylinux_{major}_{minor}_{arch}")
        }
        ("macos", arch @ ("x86_64" | "aarch64")) => {
            let target = std::env::var("MACOSX_DEPLOYMENT_TARGET")
                .context("Set MACOSX_DEPLOYMENT_TARGET when building Apple binaries")?;
            let major = target
                .strip_suffix(".0")
                .context("Choose a major deployment target")?
                .parse::<u32>()?;
            ensure!(major >= 11, "Expected macOS 11 or later");
            let arch = if arch == "aarch64" { "arm64" } else { "x86_64" };
            format!("macosx_{major}_0_{arch}")
        }
        ("windows", "x86_64") => "win_amd64".into(),
        ("windows", "aarch64") => "win_arm64".into(),
        _ => anyhow::bail!("Unsupported wheel platform {OS} {ARCH}"),
    })
}
fn metadata() -> String {
    format!(
        "Metadata-Version: 2.4\nName: arteliq\nVersion: {VERSION}\nSummary: Local multi-agent project runner with a task board and independent review\nAuthor: MisterReds\nLicense-Expression: Apache-2.0\nLicense-File: LICENSE\nProject-URL: Repository, https://github.com/MisterReds/arteliq\nProject-URL: Issues, https://github.com/MisterReds/arteliq/issues\nProject-URL: Releases, https://github.com/MisterReds/arteliq/releases\nClassifier: Environment :: Console\nClassifier: Programming Language :: Rust\nClassifier: Intended Audience :: Developers\nDescription-Content-Type: text/markdown\n\n{}",
        include_str!("../docs/PYPI.md")
    )
}
fn add<W: Write + Seek>(
    zip: &mut ZipWriter<W>,
    entries: &mut String,
    path: &str,
    bytes: &[u8],
    executable: bool,
) -> Result<()> {
    let opts = SimpleFileOptions::default()
        .compression_method(CompressionMethod::Deflated)
        .unix_permissions(if executable { 0o755 } else { 0o644 });
    zip.start_file(path, opts)?;
    zip.write_all(bytes)?;
    let hash = URL_SAFE_NO_PAD.encode(Sha256::digest(bytes));
    entries.push_str(&format!("{path},sha256={hash},{}\n", bytes.len()));
    Ok(())
}
fn wheel<W: Write + Seek>(out: W, exe: &[u8], tag: &str) -> Result<()> {
    let mut zip = ZipWriter::new(out);
    let base = format!("arteliq-{VERSION}");
    let info = format!("{base}.dist-info");
    let mut entries = String::new();
    for name in ["arteliq", "artel"] {
        add(
            &mut zip,
            &mut entries,
            &format!("{base}.data/scripts/{name}{EXE_SUFFIX}"),
            exe,
            true,
        )?
    }
    let wheel = format!(
        "Wheel-Version: 1.0\nGenerator: arteliq-rust {VERSION}\nRoot-Is-Purelib: false\nTag: {tag}\n"
    );
    for (file, content) in [
        ("METADATA", metadata().as_bytes()),
        ("WHEEL", wheel.as_bytes()),
        ("licenses/LICENSE", include_bytes!("../LICENSE").as_slice()),
        (
            "licenses/OFL-jetbrainsmono.txt",
            include_bytes!("../ui/static/fonts/OFL-jetbrainsmono.txt").as_slice(),
        ),
        (
            "licenses/OFL-onest.txt",
            include_bytes!("../ui/static/fonts/OFL-onest.txt").as_slice(),
        ),
        (
            "licenses/OFL-unbounded.txt",
            include_bytes!("../ui/static/fonts/OFL-unbounded.txt").as_slice(),
        ),
    ] {
        add(
            &mut zip,
            &mut entries,
            &format!("{info}/{file}"),
            content,
            false,
        )?
    }
    let record = format!("{info}/RECORD");
    entries.push_str(&format!("{record},,\n"));
    zip.start_file(record, SimpleFileOptions::default().unix_permissions(0o644))?;
    zip.write_all(entries.as_bytes())?;
    zip.finish()?;
    Ok(())
}

// A hosted runner has the Visual C++ redistributable installed. Simply
// launching the exe there cannot detect this dependency. Reject the DLL
// names (NUL-terminated in PE imports) in the actual file we will publish.
fn check_windows_crt(exe: &[u8]) -> Result<()> {
    let dll =
        regex::bytes::Regex::new(r"(?i-u)(?:vcruntime|msvcp|concrt)[0-9]{2,3}[a-z0-9_]*\.dll\x00")?;
    if let Some(name) = dll.find(exe) {
        anyhow::bail!(
            "External Visual C++ runtime {} found. Build with +crt-static.",
            String::from_utf8_lossy(&name.as_bytes()[..name.len() - 1])
        );
    }
    Ok(())
}

fn validate_version(binary: &Path, tag: Option<&str>) -> Result<()> {
    if let Some(tag) = tag {
        ensure!(
            tag == format!("v{VERSION}"),
            "Tag {tag} does not match v{VERSION}"
        );
    }
    if cfg!(all(windows, target_env = "msvc")) {
        check_windows_crt(&read_limited(binary, 128 * 1024 * 1024)?)?;
    }
    let tmp = tempfile::tempdir()?;
    let output = |args: &[&str]| -> Result<String> {
        let res = Command::new(binary)
            .env("PATH", "")
            .env("ARTEL_HOME", tmp.path())
            .current_dir(tmp.path())
            .args(args)
            .output()?;
        ensure!(
            res.status.success(),
            "Native executable check failed: {}",
            String::from_utf8_lossy(&res.stderr)
        );
        Ok(String::from_utf8(res.stdout)?.trim().to_owned())
    };
    ensure!(
        output(&["--version"])? == format!("arteliq {VERSION}"),
        "Unexpected binary version"
    );
    ensure!(
        output(&["status", "--json"])? == "[]",
        "Unexpected state on a clean profile"
    );
    Ok(())
}
fn main() -> Result<()> {
    let args = Options::parse();
    let src = args.binary.canonicalize()?;
    validate_version(&src, args.tag.as_deref())?;
    let dir = args.out.join("github");
    fs::create_dir_all(&dir)?;
    let name = format!("arteliq-{}{EXE_SUFFIX}", update::target()?);
    let dest = dir.join(&name);
    ensure!(!dest.is_symlink(), "Unexpected symlink");
    fs::copy(&src, &dest)?;
    let hash = digest(&dest)?;
    ensure!(digest(&src)? == hash, "Release copy mismatch");
    atomic(
        &dir.join(format!("{name}.sha256")),
        format!("{hash}  {name}\n"),
    )?;
    println!("{hash}  {name}");
    if !args.binary_only {
        let tag = format!("py3-none-{}", platform(&dest)?);
        let wheels = args.out.join("wheels");
        fs::create_dir_all(&wheels)?;
        let path = wheels.join(format!("arteliq-{VERSION}-{tag}.whl"));
        let mut tmp = tempfile::NamedTempFile::new_in(&wheels)?;
        wheel(
            tmp.as_file_mut(),
            &read_limited(&dest, 128 * 1024 * 1024)?,
            &tag,
        )?;
        tmp.as_file().sync_all()?;
        let size = tmp.as_file().metadata()?.len();
        ensure!(
            size < 100_000_000,
            "Wheel too large for the default PyPI limit"
        );
        tmp.persist(&path)?;
        println!("{}  {}", digest(&path)?, path.display());
    }
    Ok(())
}
#[cfg(test)]
mod tests {
    use super::*;
    use std::io::{Cursor, Read};
    #[test]
    fn windows_runtime_guard_checks_the_payload() {
        for name in [
            "VCRUNTIME140.dll",
            "vcruntime140_1.DLL",
            "MSVCP140.dll",
            "concrt140.dll",
        ] {
            let bytes = format!("\0{name}\0KERNEL32.dll\0");
            let err = check_windows_crt(bytes.as_bytes()).unwrap_err();
            assert!(err.to_string().contains(name));
        }
        check_windows_crt(b"\xffKERNEL32.dll\0ntdll.dll\0ucrtbase.dll\0").unwrap();
    }
    #[test]
    fn symbol_version_order_is_numeric() -> Result<()> {
        assert_eq!(
            glibc("GLIBC_2.9 GLIBC_2.2.5 GLIBC_2.34 GLIBC_2.11")?,
            (2, 34)
        );
        assert!(glibc("GLIBCXX_3.4.8").is_err());
        Ok(())
    }
    #[test]
    fn reject_mismatched_tag_before_running_anything() {
        assert!(
            validate_version(Path::new("missing"), Some("v0.1.0"))
                .unwrap_err()
                .to_string()
                .contains("does not match")
        )
    }
    #[test]
    fn native_wheel_includes_both_names_and_complete_record() -> Result<()> {
        let mut archive = Cursor::new(Vec::new());
        let tag = "py3-none-test";
        let exe = b"\x7fELF\0\0\xff";
        wheel(&mut archive, exe, tag)?;
        let mut zip = zip::ZipArchive::new(archive)?;
        let base = format!("arteliq-{VERSION}");
        let record = format!("{base}.dist-info/RECORD");
        let mut contents = String::new();
        zip.by_name(&record)?.read_to_string(&mut contents)?;
        assert_eq!(contents.lines().count(), zip.len());
        assert!(contents.ends_with(&format!("{record},,\n")));
        let mut scripts = 0;
        for i in 0..zip.len() {
            let mut file = zip.by_index(i)?;
            let mut data = vec![];
            file.read_to_end(&mut data)?;
            let path = file.name()?;
            if path == record {
                continue;
            }
            if path.starts_with(&format!("{base}.data/")) {
                assert!(
                    ["arteliq", "artel"]
                        .iter()
                        .any(|name| path == format!("{base}.data/scripts/{name}{EXE_SUFFIX}"))
                );
                assert_eq!(file.unix_mode().unwrap() & 0o777, 0o755);
                assert_eq!(data, exe);
                scripts += 1;
            } else {
                assert!(path.starts_with(&format!("{base}.dist-info/")));
                if path.ends_with("/METADATA") {
                    let s = std::str::from_utf8(&data)?;
                    assert!(s.contains(&format!("Version: {VERSION}\n")));
                    assert!(!s.contains("Requires-Dist:"));
                }
                if path.ends_with("/WHEEL") {
                    assert!(std::str::from_utf8(&data)?.contains(&format!("Tag: {tag}\n")));
                }
            }
            let hash = URL_SAFE_NO_PAD.encode(Sha256::digest(&data));
            assert!(
                contents
                    .lines()
                    .any(|row| row == format!("{path},sha256={hash},{}", data.len()))
            );
        }
        assert_eq!(scripts, 2);
        Ok(())
    }
}
