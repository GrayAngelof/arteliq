//! Native plugin packages are data plus one executable. Never run a build,
//! installer or module import from an untrusted source during installation.
//! Every changed package requires a fresh enable after manifest review.
use super::rpc;
use crate::{
    Json, Result, VERSION,
    config::Config,
    download,
    process::{self, Stop},
    routing,
    util::*,
    workspace::digest,
};
use anyhow::{Context, ensure};
use serde_json::json;
use std::{
    collections::HashSet,
    env::consts::EXE_SUFFIX,
    fs,
    io::Read,
    path::{Path, PathBuf},
};
const BUILTINS: &[(&str, bool, &[&str])] = &[
    ("llm_providers", true, &[]),
    ("runtimes", true, &[]),
    (
        "builtin_tools",
        true,
        &[
            "bash",
            "list_files",
            "read_file",
            "write_file",
            "search",
            "edit_file",
        ],
    ),
    ("board_tools", true, &["board_view", "task_comment"]),
    (
        "skill_tools",
        false,
        &["skill_manage", "skill_view", "skills_list"],
    ),
    (
        "evolve_tools",
        false,
        &["propose_hypotheses", "absorb_report"],
    ),
    ("provision_tools", false, &["tool_install"]),
    (
        "chat_tools",
        false,
        &[
            "portfolio",
            "project_brief",
            "task_lookup",
            "result_status",
            "spend",
        ],
    ),
];
const EVENT_NAMES: &[&str] = &[
    "project_start",
    "before_agent_start",
    "agent_end",
    "task_done",
    "project_end",
    "session_shutdown",
    "before_tool",
];
const ABI: &str = "arteliq-mcp-1";
fn registry(c: &Config) -> PathBuf {
    c.home.join("plugins.json")
}
fn load(c: &Config) -> Result<Json> {
    if !registry(c).exists() {
        return Ok(json!({"packages":{},"builtin_disabled":[]}));
    }
    let mut base = json!({"packages":{},"builtin_disabled":[]});
    merge(&mut base, read_json(&registry(c))?);
    ensure!(
        base["packages"].is_object() && base["builtin_disabled"].is_array(),
        "Invalid plugins registry"
    );
    Ok(base)
}
fn disabled(c: &Config, reg: &Json) -> HashSet<String> {
    strings(&c["disable_plugins"])
        .into_iter()
        .chain(strings(&reg["builtin_disabled"]))
        .collect()
}
pub fn filter(c: &Config, names: &mut Vec<String>) -> Result<()> {
    if !registry(c).exists() && array(&c["disable_plugins"]).is_empty() {
        return Ok(());
    }
    let off = disabled(c, &load(c)?);
    for (name, core, tools) in BUILTINS {
        if !core && off.contains(&format!("artel.plugins.{name}")) {
            names.retain(|s| !tools.contains(&s.as_str()))
        }
    }
    Ok(())
}
pub fn overview(c: &Config) -> Result<Json> {
    let reg = load(c)?;
    let off = disabled(c, &reg);
    let mut rows = vec![];
    for (name, core, tools) in BUILTINS {
        let id = format!("artel.plugins.{name}");
        let enabled = *core || !off.contains(&id);
        rows.push(json!({"id":id,"name":name,"kind":"builtin","enabled":enabled,"core":core,"loaded":enabled,"source":"Rust","version":VERSION,"provides":tools,"permissions":["tools"]}))
    }
    for (id, entry) in reg["packages"].as_object().unwrap() {
        let mut row = entry.clone();
        if !row.is_object() {
            continue;
        }
        row["id"] = json!(id);
        row["kind"] = json!("package");
        row["core"] = json!(false);
        if row["abi"] != ABI {
            row["enabled"] = json!(false);
            row["error"] = json!(
                "Устаревший формат. Подготовьте исполняемый модуль MCP и манифест arteliq-plugin.json."
            );
        }
        row["loaded"] = row["enabled"].clone();
        rows.push(row)
    }
    Ok(
        json!({"plugins":rows,"permissions":{"tools":"Инструменты MCP","events":"События проекта","system_prompt":"Дополнение инструкций","intercept":"Запрет вызова инструмента","network":"Сеть","files":"Локальные файлы","shell":"Запуск программ"},"events":EVENT_NAMES}),
    )
}
fn name_ok(id: &str) -> bool {
    (1..=32).contains(&id.len())
        && id
            .bytes()
            .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'-')
        && !id.starts_with('-')
        && !id.ends_with('-')
        && !matches!(id, "artel" | "arteliq")
}
fn parse(dir: &Path) -> Result<(Json, PathBuf)> {
    let path = beneath(dir, "arteliq-plugin.json")?;
    let m: Json = serde_json::from_slice(
        &read_limited(&path, 32_768)
            .context("Expected arteliq-plugin.json, not an in-process module")?,
    )?;
    let name = string(&m["name"]);
    let version = string(&m["version"]);
    ensure!(
        m["abi"] == ABI && name_ok(name) && component(version) && version.len() <= 64,
        "Invalid plugin ABI, name or version"
    );
    let allow = strings(&m["allow"]);
    ensure!(
        !allow.is_empty() && allow.iter().all(|s| routing::ROLES.contains(&s.as_str())),
        "Declare a non-empty role allowlist"
    );
    let events = strings(&m["events"]);
    ensure!(
        events.iter().all(|s| EVENT_NAMES.contains(&s.as_str())),
        "Unknown plugin event"
    );
    let perms = strings(&m["permissions"]);
    ensure!(
        perms.iter().all(|s| matches!(
            s.as_str(),
            "tools" | "events" | "system_prompt" | "intercept" | "network" | "files" | "shell"
        )),
        "Unknown plugin permission"
    );
    ensure!(
        events.is_empty() || perms.iter().any(|s| s == "events"),
        "Declare events permission"
    );
    let raw = string(&m["binary"]);
    ensure!(component(raw), "Invalid plugin binary");
    let file = if cfg!(windows) && !raw.ends_with(".exe") {
        format!("{raw}.exe")
    } else {
        raw.to_owned()
    };
    let bin = beneath(dir, file)?;
    let meta = bin.metadata()?;
    ensure!(
        meta.is_file() && meta.len() <= 256 * 1024 * 1024,
        "Expected a regular executable"
    );
    let mut buf = [0u8; 4];
    fs::File::open(&bin)?.read_exact(&mut buf)?;
    ensure!(
        &buf == b"\x7fELF"
            || &buf[..2] == b"MZ"
            || matches!(
                u32::from_be_bytes(buf),
                0xcafebabe | 0xfeedfacf | 0xcffaedfe | 0xcafebabf
            ),
        "Expected a native executable"
    );
    let hash = digest(&bin)?;
    ensure!(
        m["sha256"].as_str().is_none_or(|x| x == hash),
        "Plugin digest mismatch"
    );
    let description = clip(string(&m["description"]), 800);
    let args = strings(&m["args"]);
    ensure!(
        args.iter().all(|v| !v.contains('\0')),
        "Invalid plugin arguments"
    );
    let mut item = json!({"abi":ABI,"name":name,"version":version,"description":description,"sha256":hash,"args":args,
        "enabled":false,"permissions":perms,"events":events,"allow":allow,"read_only":m["read_only"]==true,"at":now()});
    if m["tools"].is_array() {
        item["tools"] = json!(strings(&m["tools"]));
    }
    Ok((item, bin))
}
fn path(c: &Config, entry: &Json) -> Result<PathBuf> {
    let name = string(&entry["name"]);
    let sha = string(&entry["sha256"]);
    ensure!(
        entry["abi"] == ABI
            && name_ok(name)
            && sha.len() == 64
            && sha.bytes().all(|b| b.is_ascii_hexdigit()),
        "Invalid plugin registry entry"
    );
    beneath(&c.home, format!("plugins/native/{name}/{sha}{EXE_SUFFIX}"))
}
pub(super) fn connection(c: &Config, item: &Json) -> Result<Json> {
    let bin = path(c, item)?;
    ensure!(
        digest(&bin)? == string(&item["sha256"]),
        "Installed plugin was modified"
    );
    let mut spec = json!({"type":"stdio","command":bin,"args":item["args"],"allow":item["allow"],"read_only":item["read_only"]});
    if item["tools"].is_array() {
        spec["tools"] = item["tools"].clone();
    }
    Ok(spec)
}
fn source_dir(c: &Config, source: &str, stage: &Path) -> Result<(PathBuf, String)> {
    ensure!(
        !source.trim().is_empty() && !source.contains(['\r', '\n', '\0']),
        "Specify a local directory or HTTPS Git repository"
    );
    if source.starts_with("https://") {
        let url = url::Url::parse(source)?;
        ensure!(
            url.username().is_empty()
                && url.password().is_none()
                && url.query().is_none()
                && url.fragment().is_none(),
            "Use an HTTPS URL without credentials or parameters"
        );
        let git = routing::resolve(c, "git").context("Git is not installed")?;
        let mut cmd = process::command(c, "native", git, stage);
        cmd.env("GIT_TERMINAL_PROMPT", "0")
            .env("GIT_ALLOW_PROTOCOL", "https")
            .args([
                "-c",
                "credential.helper=",
                "-c",
                "core.hooksPath=",
                "clone",
                "--depth=1",
                "--no-tags",
                "--",
                source,
                "src",
            ]);
        process::run(&mut cmd, 120)?.checked()?;
        Ok((stage.join("src"), source.into()))
    } else {
        let dir = Path::new(source)
            .canonicalize()
            .context("Expected local directory or HTTPS Git URL")?;
        ensure!(dir.is_dir(), "Expected a directory");
        Ok((dir.clone(), dir.display().to_string()))
    }
}
pub fn install(c: &Config, source: &str, replace: Option<&str>) -> Result<Json> {
    let stage = tempfile::tempdir()?;
    let (dir, source) = source_dir(c, source, stage.path())?;
    let (mut item, bin) = parse(&dir)?;
    let name = string(&item["name"]).to_owned();
    let _guard = lock(&c.home.join(".plugin.lock"))?;
    let mut reg = load(c)?;
    let prior = &reg["packages"][&name];
    if let Some(target) = replace {
        ensure!(
            target == name && prior["abi"] == ABI && prior["source"] == source,
            "Unexpected plugin update target"
        )
    } else {
        ensure!(prior.is_null(), "Plugin already installed")
    }
    item["source"] = json!(source);
    let dest = path(c, &item)?;
    private_dir(dest.parent().unwrap())?;
    download::place(&bin, &dest)?;
    ensure!(
        digest(&dest)? == string(&item["sha256"]),
        "Plugin changed during installation"
    );
    let old = if prior.is_object() {
        Some(path(c, prior)?)
    } else {
        None
    };
    reg["packages"][&name] = item.clone();
    write_json(&registry(c), &reg)?;
    if let Some(old) = old
        && old != dest
    {
        let _ = fs::remove_file(old);
    }
    Ok(item)
}
pub fn action(c: &Config, name: &str, action: &str) -> Result<Json> {
    if action == "install" {
        return install(c, name, None);
    }
    if action == "list" {
        return overview(c);
    }
    if action == "show" {
        return array(&overview(c)?["plugins"])
            .iter()
            .find(|v| v["id"] == name)
            .cloned()
            .context("Unknown plugin");
    }
    if action == "update" {
        let data = load(c)?;
        if name == "all" {
            let mut changed = vec![];
            for (id, v) in data["packages"].as_object().unwrap() {
                if v["abi"] == ABI {
                    changed.push(install(c, string(&v["source"]), Some(id))?);
                }
            }
            return Ok(json!(changed));
        }
        let v = &data["packages"][name];
        ensure!(v["abi"] == ABI, "Unknown native plugin");
        return install(c, string(&v["source"]), Some(name));
    }
    ensure!(
        matches!(action, "remove" | "enable" | "disable"),
        "Unknown plugin action"
    );
    let _guard = lock(&c.home.join(".plugin.lock"))?;
    let mut reg = load(c)?;
    let enable = action == "enable";
    let out = if let Some(id) = name.strip_prefix("artel.plugins.") {
        ensure!(
            action != "remove" && BUILTINS.iter().any(|(k, core, _)| *k == id && !*core),
            "Required component cannot be disabled or removed"
        );
        let mut disabled = strings(&reg["builtin_disabled"]);
        disabled.retain(|s| s != name);
        if !enable {
            disabled.push(name.into())
        }
        reg["builtin_disabled"] = json!(disabled);
        json!({"name":name,"enabled":enable})
    } else {
        ensure!(name_ok(name), "Unknown plugin");
        let item = &mut reg["packages"][name];
        ensure!(
            item["abi"] == ABI && item["name"] == name,
            "Not a native plugin"
        );
        if action == "remove" {
            let dest = path(c, item)?;
            reg["packages"].as_object_mut().unwrap().remove(name);
            write_json(&registry(c), &reg)?;
            if dest.exists() {
                fs::remove_file(dest)?
            }
            return Ok(json!({"name":name,"removed":true}));
        }
        if enable {
            let spec = connection(c, item)?;
            let cwd = tempfile::tempdir()?;
            let mut rpc = rpc::Client::connect(c, cwd.path(), &spec, &Stop::default())?;
            let tools = rpc.list()?;
            item["provides"] = json!(
                tools
                    .iter()
                    .filter_map(|t| t["name"].as_str())
                    .collect::<Vec<_>>()
            );
        }
        item["enabled"] = json!(enable);
        item.clone()
    };
    write_json(&registry(c), &reg)?;
    Ok(out)
}
pub(super) fn enabled(c: &Config) -> Result<Vec<Json>> {
    if !registry(c).is_file() {
        return Ok(vec![]);
    }
    Ok(load(c)?["packages"]
        .as_object()
        .unwrap()
        .values()
        .filter(|p| p["abi"] == ABI && p["enabled"] == true)
        .cloned()
        .collect())
}
pub(super) fn managed(c: &Config, role: &str) -> Result<Vec<(String, Json)>> {
    let mut rows = vec![];
    for item in enabled(c)? {
        if !array(&item["permissions"]).iter().any(|v| v == "tools")
            || !array(&item["allow"]).iter().any(|v| v == role)
        {
            continue;
        }
        if crate::tools::readonly(role) && item["read_only"] != true {
            continue;
        }
        let spec = connection(c, &item)?;
        rows.push((format!("pkg-{}", string(&item["name"])), spec))
    }
    Ok(rows)
}
#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn native_permissions_and_legacy_migration() -> Result<()> {
        let dir = tempfile::tempdir()?;
        let c = Config::at(dir.path().to_owned(), None)?;
        assert!(action(&c, "artel.plugins.board_tools", "disable").is_err());
        action(&c, "artel.plugins.provision_tools", "disable")?;
        let mut names = contracts_names();
        filter(&c, &mut names)?;
        assert!(!names.contains(&"tool_install".to_owned()));
        write_json(&registry(&c), &json!({"packages":{"old":{"enabled":true}}}))?;
        let shown = action(&c, "old", "show")?;
        assert_eq!(shown["enabled"], false);
        assert!(shown["error"].is_string());
        assert!(enabled(&c)?.is_empty());
        Ok(())
    }
    fn contracts_names() -> Vec<String> {
        crate::contracts::names("worker")
    }
}
