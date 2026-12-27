//! Opt-in fast path for a single, well-specified local edit.
use crate::{
    Json,
    project::Project,
    util::*,
    workspace::{digest, file_mode},
};
use regex::Regex;
use serde_json::json;
use std::{fs, path::Path, sync::LazyLock};
static EDIT: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r"(?i)^(?:fix|change|replace|исправь|измени|замени) [^\n;]{1,220} (?:in|в) ((?:[\w-]+/)*[\w-]+\.(?:py|js|ts|rs|css|txt|md))$").unwrap()
});
static FILE: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"(?i)(?:[\w-]+/)*[\w-]+\.(?:py|js|ts|rs|css|txt|md)").unwrap());
static RISK: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r"(?i)auth|secur|login|permission|password|secret|token|access|grant|admin|schema|migrat|database|concurr|thread|lock|async|parallel|deploy|payment|delete|remove|\b(?:and|or|и|или)\b|доступ|прав[ао]|секрет|авториз|парол|вход|рол[ьи]|схем|миграц|баз[ауые]|поток|паралл|удал").unwrap()
});
static LITERAL: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r#"(?i)^(?:replace|замени) "([^"\n]+)" (?:with|на) "([\w-]+)" (?:in|в) (\S+)$"#)
        .unwrap()
});
static CHECK: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"(?i)^(?:check|проверка): (.+)$").unwrap());
static TEST: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r"^(?:(?:python3? -m )?pytest(?: -q)?(?: (?:[\w-]+/)*test_[\w-]+\.py)?|cargo test(?: --locked)?(?: [a-zA-Z0-9_:]+)?)$").unwrap()
});
fn single(dir: &Path) -> bool {
    fs::read_dir(dir)
        .is_ok_and(|mut it| it.next().is_some_and(|v| v.is_ok()) && it.next().is_none())
}
pub fn select(p: &Project) -> Option<Json> {
    if p.config["roles"]["adaptive"] != true || !p.refs.is_empty() {
        return None;
    }
    let request = p.goal().ok()?;
    let mut lines = request.trim().lines();
    let line = lines.next()?;
    let check = CHECK.captures(lines.next()?)?.get(1)?.as_str();
    if lines.next().is_some() || RISK.is_match(line) || FILE.find_iter(line).count() != 1 {
        return None;
    }
    let target = EDIT.captures(line)?.get(1)?.as_str();
    let path = beneath(&p.shared, target).ok()?;
    if !path.is_file() || path.metadata().ok()?.len() > 256_000 {
        return None;
    }
    let mut contract = json!({"target":target,"check":check});
    if !matches!(
        path.extension()?.to_str()?.to_ascii_lowercase().as_str(),
        "md" | "txt"
    ) {
        return TEST.is_match(check).then_some(contract);
    }
    let m = LITERAL.captures(line)?;
    if m[1] == m[2] || m[2].starts_with('-') || check != format!("grep -q {} {target}", &m[2]) {
        return None;
    }
    if single(&p.shared) && path.parent() == Some(&p.shared) {
        let contents = fs::read_to_string(&path).ok()?;
        if contents.matches(&m[1]).count() != 1 {
            return None;
        }
        contract["expected"] = json!(sha(contents.replace(&m[1], &m[2])));
        contract["mode"] = json!(file_mode(&path).ok()?);
    }
    Some(contract)
}
pub fn exact(root: &Path, c: &Json) -> bool {
    let Some(expected) = c["expected"].as_str() else {
        return false;
    };
    let Ok(path) = beneath(root, string(&c["target"])) else {
        return false;
    };
    if !single(root) || !path.is_file() || path.parent() != Some(root) {
        return false;
    }
    let Ok(info) = path.metadata() else {
        return false;
    };
    #[cfg(unix)]
    {
        use std::os::unix::fs::MetadataExt;
        if info.nlink() != 1 {
            return false;
        }
    }
    info.len() <= 512_000
        && file_mode(&path).is_ok_and(|mode| Some(mode as u64) == c["mode"].as_u64())
        && digest(&path).is_ok_and(|h| h == expected)
}
pub fn plan(goal: &str, contract: &Json) -> Json {
    json!({"workers":[{"name":"Editor","role":"Maintainer","soul":"Make one focused edit."}],
         "tasks":[{"key":"edit","title":goal.lines().next().unwrap_or(goal),"assignee":"Editor","body":goal,
             "criteria":[format!("Change only {}. Preserve all other behavior.",string(&contract["target"]))],"checks":[contract["check"]]}]})
}
#[cfg(test)]
mod tests {
    use super::*;
    use crate::{Result, config::Config, project::Create};
    #[test]
    fn exact_only_with_one_unique_change() -> Result<()> {
        let t = tempfile::tempdir()?;
        let cfg = Config::at(t.path().to_owned(), None)?;
        let mut p = Project::create(
            &cfg,
            "Replace \"blue\" with \"green\" in readme.md\nCheck: grep -q green readme.md",
            Create::default(),
        )?;
        let path = p.shared.join("readme.md");
        fs::write(&path, "blue\n")?;
        assert!(select(&p).is_none());
        p.config = p.config.override_with(json!({"roles":{"adaptive":true}}));
        let c = select(&p).unwrap();
        assert!(!exact(&p.shared, &c));
        fs::write(&path, "green\n")?;
        assert!(exact(&p.shared, &c));
        fs::write(p.shared.join("unexpected"), "x")?;
        assert!(!exact(&p.shared, &c));
        p.set(json!({"goal":"Fix a token in readme.md\nCheck: grep -q green readme.md"}))?;
        assert!(select(&p).is_none());
        Ok(())
    }
}
