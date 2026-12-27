//! Platform launchers. The desktop points directly at the installed executable.
use crate::{Result, util::*};
use anyhow::{Context, ensure};
use std::{
    env, fs,
    path::{Path, PathBuf},
};
const LARGE: &[u8] = include_bytes!("../../ui/static/icons/icon-512.png");
const SMALL: &[u8] = include_bytes!("../../ui/static/icons/icon-192.png");
fn quote(s: &str) -> Result<String> {
    ensure!(!s.contains(['\0', '\n', '\r']), "Invalid executable path");
    let mut out = String::from("\"");
    for ch in s.chars() {
        match ch {
            '%' => out.push('%'),
            '"' | '$' | '`' | '\\' => out.push('\\'),
            _ => {}
        }
        out.push(ch)
    }
    out.push('"');
    Ok(out.replace('\\', "\\\\"))
}
pub fn linux(exe: &Path, icon: &Path, port: u16, profile: &Path) -> Result<String> {
    let home = quote(profile.to_str().context("Invalid profile name")?)?;
    let exe = quote(exe.to_str().context("Invalid executable name")?)?;
    let icon = icon.to_str().context("Invalid icon name")?;
    ensure!(!icon.contains(['\r', '\n']), "Invalid icon name");
    Ok(format!(
        "[Desktop Entry]\nType=Application\nName=Arteliq\nComment=Панель управления проектами и агентами\nExec={exe} app --port {port} --home {home}\nIcon={icon}\nTerminal=false\nCategories=Development;\nStartupWMClass=Arteliq\nStartupNotify=false\n"
    ))
}
fn icon_win() -> Vec<u8> {
    let mut data = vec![0, 0, 1, 0, 1, 0, 192, 192, 0, 0, 1, 0, 32, 0];
    data.extend((SMALL.len() as u32).to_le_bytes());
    data.extend(22u32.to_le_bytes());
    data.extend(SMALL);
    data
}
fn icon_mac() -> Vec<u8> {
    let mut data = b"icns".to_vec();
    data.extend(((LARGE.len() + 16) as u32).to_be_bytes());
    data.extend(b"ic09");
    data.extend(((LARGE.len() + 8) as u32).to_be_bytes());
    data.extend(LARGE);
    data
}
pub(super) fn lnk(exe: &Path, icon: &Path, args: String) -> Result<Vec<u8>> {
    // LinkFlags: HasRelativePath, HasWorkingDir, HasArguments, HasIconLocation, IsUnicode.
    let mut data = vec![
        0x4c, 0, 0, 0, 1, 0x14, 2, 0, 0, 0, 0, 0, 0xc0, 0, 0, 0, 0, 0, 0, 0x46,
    ];
    data.extend(0xf8u32.to_le_bytes());
    data.resize(60, 0);
    data.extend(7u32.to_le_bytes());
    data.resize(76, 0);
    for field in [
        exe.to_string_lossy().into_owned(),
        exe.parent()
            .context("Invalid directory")?
            .to_string_lossy()
            .into_owned(),
        args,
        icon.to_string_lossy().into_owned(),
    ] {
        let v = field.encode_utf16().collect::<Vec<_>>();
        data.extend(u16::try_from(v.len())?.to_le_bytes());
        for ch in v {
            data.extend(ch.to_le_bytes())
        }
    }
    data.extend(0u32.to_le_bytes());
    Ok(data)
}
fn delete(path: &Path) -> Result<()> {
    if path.is_file() || path.is_symlink() {
        fs::remove_file(path)?
    }
    Ok(())
}
fn put(path: &Path, data: impl AsRef<[u8]>) -> Result<()> {
    fs::create_dir_all(path.parent().context("Missing parent")?)?;
    ensure!(!path.is_symlink(), "Refusing to replace symbolic link");
    atomic(path, data)
}
pub(super) fn windows_args(profile: &Path, port: u16, background: bool) -> Result<String> {
    let data = profile.to_str().context("Invalid profile")?;
    ensure!(
        !data.contains(['"', '\r', '\n']) && !data.ends_with('\\'),
        "Invalid profile path"
    );
    let open = if background { " --no-open" } else { "" };
    Ok(format!("app --port {port}{open} --home \"{data}\""))
}
pub(super) fn xml(text: &str) -> String {
    text.replace('&', "&amp;")
        .replace('<', "&lt;")
        .replace('>', "&gt;")
        .replace('"', "&quot;")
        .replace('\'', "&apos;")
}
pub fn install(exe: &Path, port: u16, remove: bool, profile: &Path) -> Result<PathBuf> {
    let home = home_dir()?;
    let dest = match env::consts::OS {
        "macos" => {
            let dir = home.join("Applications/Arteliq.app");
            let contents = dir.join("Contents");
            let icon = contents.join("Resources/arteliq.icns");
            let info = contents.join("Info.plist");
            let command = contents.join("MacOS/arteliq-app");
            if remove {
                for p in [&command, &icon, &info] {
                    delete(p)?
                }
                for d in [
                    command.parent().unwrap(),
                    icon.parent().unwrap(),
                    &contents,
                    &dir,
                ] {
                    let _ = fs::remove_dir(d);
                }
            } else {
                put(&icon, icon_mac())?;
                put(
                    &info,
                    format!(
                        r#"<?xml version="1.0" encoding="UTF-8"?><plist version="1.0"><dict>
<key>CFBundleName</key><string>Arteliq</string>
<key>CFBundleExecutable</key><string>arteliq-app</string>
<key>CFBundleIconFile</key><string>arteliq.icns</string>
<key>CFBundlePackageType</key><string>APPL</string>
<key>CFBundleIdentifier</key><string>io.github.misterreds.arteliq</string>
<key>LSEnvironment</key><dict><key>ARTEL_HOME</key><string>{}</string><key>ARTEL_PORT</key><string>{port}</string></dict>
</dict></plist>"#,
                        xml(profile.to_str().context("Invalid profile")?)
                    ),
                )?;
                fs::create_dir_all(command.parent().unwrap())?;
                delete(&command)?;
                #[cfg(unix)]
                std::os::unix::fs::symlink(exe, &command)?;
            }
            dir
        }
        "windows" => {
            let base = PathBuf::from(env::var_os("APPDATA").context("APPDATA not set")?);
            let link = base.join("Microsoft/Windows/Start Menu/Programs/Arteliq.lnk");
            let ico = base.join("Arteliq/Arteliq.ico");
            if remove {
                delete(&link)?;
                delete(&ico)?
            } else {
                put(&ico, icon_win())?;
                put(&link, lnk(exe, &ico, windows_args(profile, port, false)?)?)?
            }
            link
        }
        _ => {
            let base = env::var_os("XDG_DATA_HOME")
                .map(PathBuf::from)
                .filter(|p| p.is_absolute())
                .unwrap_or_else(|| home.join(".local/share"));
            let icon = base.join("icons/hicolor/512x512/apps/arteliq.png");
            let entry = base.join("applications/arteliq.desktop");
            if remove {
                delete(&entry)?;
                delete(&icon)?
            } else {
                put(&icon, LARGE)?;
                put(&entry, linux(exe, &icon, port, profile)?)?
            }
            entry
        }
    };
    Ok(dest)
}
#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn native_entries_keep_paths_and_ports() -> Result<()> {
        let entry = linux(
            Path::new("/my app/100%/arteliq"),
            Path::new("/icon.png"),
            8790,
            Path::new("/user profile"),
        )?;
        assert!(
            entry.contains(
                "Exec=\"/my app/100%%/arteliq\" app --port 8790 --home \"/user profile\"\n"
            )
        );
        let categories = entry.lines().find_map(|l| l.strip_prefix("Categories="));
        assert_eq!(
            categories,
            Some("Development;"),
            "only one main menu category"
        );
        assert!(quote("/my/\npath").is_err());
        assert_eq!(&icon_win()[22..], SMALL);
        assert_eq!(&icon_mac()[16..], LARGE);
        let link = lnk(
            Path::new("/app/arteliq.exe"),
            Path::new("/ico"),
            windows_args(Path::new("/profile"), 8790, false)?,
        )?;
        assert_eq!(&link[..4], &76u32.to_le_bytes());
        Ok(())
    }
}
