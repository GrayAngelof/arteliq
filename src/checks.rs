//! Lint check commands and require evidence when an environment problem
//! prompts a replacement. Never classify a failure from text printed by a test.
use crate::{Json, Result, config::Config, process, util::*};
use anyhow::{Context, ensure};
use regex::Regex;
use serde_json::json;
use std::{collections::HashSet, env, sync::LazyLock};

static SEG: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"&&|\|\||[;|\n]").unwrap());
static REDIRECT: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"\d*[<>]&\d*|\d*>>?\s*\S+").unwrap());
fn words(cmd: &str) -> Vec<String> {
    let cmd = cmd
        .trim()
        .trim_start_matches(['(', '{', '!'])
        .trim_end_matches([')', '}']);
    shell_words::split(cmd).unwrap_or_else(|_| cmd.split_whitespace().map(str::to_owned).collect())
}
fn assignment(s: &str) -> bool {
    s.split_once('=').is_some_and(|(k, _)| {
        !k.is_empty() && k.chars().all(|c| c.is_ascii_alphanumeric() || c == '_')
    })
}
fn program(cmd: &str) -> String {
    words(cmd)
        .into_iter()
        .find(|w| !assignment(w))
        .unwrap_or_default()
}
fn builtin(p: &str) -> bool {
    matches!(
        p,
        "" | "!"
            | "["
            | "[["
            | ":"
            | "."
            | "alias"
            | "bg"
            | "break"
            | "builtin"
            | "case"
            | "cd"
            | "command"
            | "continue"
            | "declare"
            | "do"
            | "done"
            | "echo"
            | "elif"
            | "else"
            | "esac"
            | "eval"
            | "exec"
            | "exit"
            | "export"
            | "false"
            | "fi"
            | "for"
            | "function"
            | "getopts"
            | "hash"
            | "if"
            | "in"
            | "kill"
            | "local"
            | "printf"
            | "pwd"
            | "read"
            | "return"
            | "set"
            | "shift"
            | "source"
            | "test"
            | "then"
            | "time"
            | "trap"
            | "true"
            | "type"
            | "ulimit"
            | "umask"
            | "unset"
            | "until"
            | "wait"
            | "while"
            | "write"
            | "{"
            | "}"
    )
}
fn segments(cmd: &str) -> Vec<String> {
    let mut out = vec![];
    let mut buf = String::new();
    let mut quote = None;
    let mut slash = false;
    for ch in cmd.chars() {
        if slash {
            buf.push(ch);
            slash = false;
            continue;
        }
        if ch == '\\' && quote != Some('\'') {
            slash = true;
            buf.push(ch);
            continue;
        }
        if quote == Some(ch) {
            quote = None
        } else if quote.is_none() {
            if matches!(ch, '\'' | '"') {
                quote = Some(ch)
            } else if matches!(ch, ';' | '|' | '&' | '\n') {
                if !buf.trim().is_empty() {
                    out.push(std::mem::take(&mut buf));
                }
                continue;
            }
        }
        buf.push(ch);
    }
    if !buf.trim().is_empty() {
        out.push(buf);
    }
    out
}
pub fn leading_absent(c: &Config, cmd: &str) -> bool {
    let Some(s) = segments(cmd).into_iter().next() else {
        return false;
    };
    !missing(c, &[s]).is_empty()
}
pub fn missing(c: &Config, checks: &[String]) -> Vec<String> {
    let vars = process::agent_env(c, "native");
    let dirs = vars
        .iter()
        .find(|(k, _)| k.to_string_lossy().eq_ignore_ascii_case("PATH"))
        .into_iter()
        .flat_map(|(_, v)| env::split_paths(v))
        .filter(|p| p.is_absolute())
        .collect::<Vec<_>>();
    let mut out = vec![];
    for cmd in checks {
        for seg in segments(cmd) {
            let p = program(&seg);
            if builtin(&p)
                || !p
                    .chars()
                    .all(|c| c.is_ascii_alphanumeric() || "-_+.".contains(c))
                || out.contains(&p)
            {
                continue;
            }
            if !dirs
                .iter()
                .any(|d| d.join(&p).to_str().and_then(which).is_some())
            {
                out.push(p);
            }
        }
    }
    out
}
fn noncheck(seg: &str, bare: bool) -> bool {
    let w = words(&REDIRECT.replace_all(seg, " "));
    let Some(lead) = w.first() else {
        return true;
    };
    let p = lead.as_str();
    let args = w
        .iter()
        .skip(1)
        .map(String::as_str)
        .filter(|s| !matches!(*s, "]" | "]]"))
        .collect::<Vec<_>>();
    if bare {
        return matches!(p, "ls" | "cat" | "stat" | "wc")
            || matches!(p, "test" | "[" | "[[")
                && matches!(args.first(), Some(&("-e" | "-f" | "-s" | "-d" | "-r")));
    }
    match p {
        "true" | ":" | "echo" | "printf" | "sleep" | "pwd" | "ls" | "date" | "whoami" | "id"
        | "uname" => true,
        "exit" => args.is_empty() || args[0] == "0",
        "test" | "[" | "[[" => {
            args.len() == 1 && (args[0] == "true" || args[0].parse::<u64>().is_ok_and(|x| x > 0))
        }
        _ => false,
    }
}
pub fn trivial(cmd: &str) -> bool {
    let parts = SEG.split(cmd).collect::<Vec<_>>();
    parts.iter().all(|s| noncheck(s, false))
        || SEG.find_iter(cmd).last().is_some_and(|m| {
            matches!(m.as_str(), ";" | "||" | "\n") && noncheck(parts.last().unwrap(), false)
        })
}
pub fn rewrite(c: &Config, old: &[String], new: &[String]) -> Result<Vec<String>> {
    ensure!(
        !new.is_empty() && new.len() >= old.len(),
        "Replacement drops checks"
    );
    let absent = missing(c, new);
    ensure!(
        absent.is_empty(),
        "Programs unavailable: {}",
        absent.join(", ")
    );
    let old_missing = missing(c, old);
    let mut reasons = vec![];
    let artifacts = |cmd: &str| -> HashSet<String> {
        segments(cmd)
            .iter()
            .flat_map(|s| words(s).into_iter().skip_while(|w| assignment(w)).skip(1))
            .filter(|s| !s.starts_with('-') && !matches!(s.as_str(), "." | ".." | "&"))
            .map(|s| s.trim_start_matches("./").to_owned())
            .collect()
    };
    for (i, cmd) in new.iter().enumerate() {
        ensure!(!trivial(cmd), "Check verifies nothing: {cmd}");
        if SEG.split(cmd).all(|s| noncheck(s, true)) {
            reasons.push(format!("Only checks existence: {cmd}"));
        }
        if let Some(prev) = old.get(i) {
            let a = program(prev);
            let b = program(cmd);
            let equiv = [
                &["rg", "grep", "egrep", "fgrep", "ag", "ack"][..],
                &["python", "python3"],
                &["pytest", "py.test"],
            ]
            .iter()
            .any(|g| g.contains(&a.as_str()) && g.contains(&b.as_str()));
            if a != b && !equiv && !old_missing.contains(&a) {
                reasons.push(format!("Check program changed from {a} to {b}"));
            }
            let files = artifacts(prev);
            if !files.is_empty() && files.is_disjoint(&artifacts(cmd)) {
                reasons.push(format!("No common artifact with {prev}"));
            }
        }
    }
    Ok(reasons)
}
pub fn discriminate(checks: &[String], base: &[Json], result: &[Json]) -> Result<Vec<String>> {
    ensure!(
        checks.len() == base.len() && checks.len() == result.len(),
        "Incomplete gate comparison"
    );
    let mut guards = vec![];
    for (i, cmd) in checks.iter().enumerate() {
        ensure!(
            base[i]["env"].is_null() && base[i]["exit"].is_i64(),
            "Cannot measure {cmd} on baseline"
        );
        if base[i]["exit"] == 0 {
            guards.push(format!("Already passed before the task: {cmd}"));
            continue;
        }
        ensure!(
            result[i]["env"].is_null() && result[i]["exit"] == 0,
            "Replacement fails on submission: {cmd}"
        );
    }
    Ok(guards)
}
pub fn lint(c: &Config, plan: &Json) -> Result<Vec<Json>> {
    let tasks = array(&plan["tasks"]);
    let workers = array(&plan["workers"]);
    ensure!(
        (1..=128).contains(&workers.len()) && (1..=512).contains(&tasks.len()),
        "Plan needs 1–128 workers and 1–512 tasks"
    );
    let mut names = HashSet::new();
    let mut slugs = HashSet::new();
    for w in workers {
        let name = string(&w["name"]);
        ensure!(
            !name.trim().is_empty() && names.insert(name) && slugs.insert(slug(name, 32)),
            "Empty or duplicate worker {name}"
        );
    }
    let mut keys = HashSet::new();
    let mut findings = vec![];
    for t in tasks {
        let key = string(&t["key"]);
        ensure!(
            !key.trim().is_empty() && keys.insert(key),
            "Missing or duplicate task key"
        );
        ensure!(
            !string(&t["title"]).trim().is_empty()
                && strings(&t["criteria"]).iter().any(|s| !s.trim().is_empty()),
            "Task {key} needs title and acceptance criteria"
        );
        let assignee = string(&t["assignee"]);
        ensure!(
            names.contains(assignee),
            "Task {key}: unknown assignee {assignee}"
        );
        let mut add = |rule: &str, detail: &str| {
            if findings.len() < 20 {
                findings.push(json!({"rule":rule,"task":key,"detail":clip(detail,150)}))
            }
        };
        let checks = strings(&t["checks"]);
        if checks.is_empty() {
            add(
                "no_checks",
                "Add a command that fails if the work is missing",
            );
        }
        for check in &checks {
            if trivial(check) {
                add("trivial_check", check);
            }
        }
        for prog in missing(c, &checks) {
            add("missing_program", &prog);
        }
    }
    let mut open = tasks
        .iter()
        .map(|t| {
            let deps = strings(&t["depends_on"]);
            ensure!(
                deps.iter().all(|k| keys.contains(k.as_str())),
                "Unknown dependency for {}",
                string(&t["key"])
            );
            Ok((string(&t["key"]), deps))
        })
        .collect::<Result<Vec<_>>>()?;
    let mut resolved = HashSet::new();
    while !open.is_empty() {
        let idx = open
            .iter()
            .position(|(_, deps)| deps.iter().all(|d| resolved.contains(d.as_str())))
            .context("Dependency cycle")?;
        resolved.insert(open.swap_remove(idx).0);
    }
    Ok(findings)
}
#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn requires_real_checks_and_confirmation() -> Result<()> {
        for s in [
            "true",
            "command1 || true",
            "echo ok",
            "run; exit 0",
            "test 1",
            "pwd && sleep 2",
        ] {
            assert!(trivial(s), "{s}")
        }
        for s in [
            "test -s report.md",
            "grep -q Ready out",
            "cargo test && echo OK",
        ] {
            assert!(!trivial(s), "{s}")
        }
        let d = tempfile::tempdir()?;
        let c = Config::at(d.path().to_owned(), None)?;
        assert_eq!(
            missing(&c, &["echo 'a | b' && arteliq-no-such-program x".into()]),
            ["arteliq-no-such-program"]
        );
        assert!(rewrite(&c, &["test -s f".into()], &["true".into()]).is_err());
        assert!(!rewrite(&c, &["test -s f".into()], &["test -f g".into()])?.is_empty());
        let cmds = vec!["test -s f".into()];
        let ok = json!({"exit":0});
        let fail = json!({"exit":1});
        assert!(
            discriminate(
                &cmds,
                &[json!({"env":"tool","exit":127})],
                std::slice::from_ref(&ok)
            )
            .is_err()
        );
        assert!(
            discriminate(
                &cmds,
                std::slice::from_ref(&fail),
                std::slice::from_ref(&ok)
            )?
            .is_empty()
        );
        assert_eq!(
            discriminate(&cmds, std::slice::from_ref(&ok), std::slice::from_ref(&ok))?.len(),
            1
        );
        Ok(())
    }
    #[test]
    fn plan_rejects_cycles_slug_collisions_and_impossible_checks() -> Result<()> {
        let d = tempfile::tempdir()?;
        let c = Config::at(d.path().to_owned(), None)?;
        let mut p = json!({"workers":[{"name":"A"}],"tasks":[{"key":"a","assignee":"A","title":"do","criteria":["ok"],"checks":["echo OK","not-an-arteliq-program"],"depends_on":["a"]}]});
        assert!(lint(&c, &p).is_err());
        p["tasks"][0]["depends_on"] = json!([]);
        assert_eq!(lint(&c, &p)?.len(), 2);
        p["workers"][0]["name"] = json!("B");
        assert!(lint(&c, &p).is_err());
        p["workers"] = json!([{"name":"A"},{"name":"a!"}]);
        assert!(lint(&c, &p).is_err());
        Ok(())
    }
}
