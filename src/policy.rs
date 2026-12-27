//! Command policy is a user-facing guardrail. OS isolation is handled separately.
use crate::{Json, Result, config::Config, events::Log, util::*};
use anyhow::{Context, bail, ensure};
use fancy_regex::Regex as Pattern;
use regex::Regex;
use serde::{Deserialize, Serialize};
use serde_json::json;
use std::{
    collections::BTreeMap,
    path::{Path, PathBuf},
    sync::{Arc, LazyLock},
};

#[derive(Debug, Copy, Clone, Serialize, Deserialize, PartialOrd, Ord, Eq, PartialEq, Default)]
#[serde(rename_all = "snake_case")]
pub enum Decision {
    #[default]
    Allow,
    Prompt,
    Forbidden,
}
#[derive(Debug, Clone, Default, Serialize)]
pub struct Verdict {
    pub decision: Decision,
    pub rule: String,
    pub justification: String,
}
#[derive(Debug)]
enum Matcher {
    Regex(Pattern),
    Prefix(Vec<Vec<String>>),
}
#[derive(Debug)]
struct Rule {
    verdict: Verdict,
    matcher: Matcher,
}
static PREFIXES: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"^[a-zA-Z_][a-zA-Z_0-9]*=").unwrap());
fn strip_launcher(words: &[String]) -> &[String] {
    let mut i = 0;
    while let Some(w) = words.get(i) {
        if PREFIXES.is_match(w) {
            i += 1;
            continue;
        }
        let prog = w.rsplit('/').next().unwrap_or(w);
        if !matches!(
            prog,
            "sudo"
                | "doas"
                | "env"
                | "command"
                | "exec"
                | "nohup"
                | "time"
                | "nice"
                | "timeout"
                | "stdbuf"
                | "setsid"
                | "xargs"
                | "watch"
                | "busybox"
                | "chrt"
                | "taskset"
        ) {
            break;
        }
        i += 1;
        while let Some(opt) = words.get(i) {
            if !(opt.starts_with('-') || prog == "env" && PREFIXES.is_match(opt)) {
                break;
            }
            i += 1;
            if matches!(
                opt.as_str(),
                "-u" | "-g" | "-C" | "-k" | "-s" | "-n" | "-p" | "-I" | "-P" | "-t"
            ) && i < words.len()
            {
                i += 1;
            }
        }
        if matches!(prog, "timeout" | "nice" | "chrt" | "taskset")
            && words
                .get(i)
                .is_some_and(|s| s.starts_with(|c: char| c.is_ascii_digit()))
        {
            i += 1;
        }
    }
    &words[i..]
}
fn segments(cmd: &str, depth: usize, out: &mut Vec<Vec<String>>) {
    if depth > 3 || cmd.is_empty() {
        return;
    }
    let mut quote = None;
    let mut escaped = false;
    let mut current = String::new();
    for ch in cmd.chars().chain(std::iter::once('\n')) {
        if escaped {
            current.push(ch);
            escaped = false;
            continue;
        }
        if ch == '\\' && quote != Some('\'') {
            escaped = true;
            current.push(ch);
            continue;
        }
        if ch == '\'' || ch == '"' {
            if quote == Some(ch) {
                quote = None
            } else if quote.is_none() {
                quote = Some(ch)
            }
        }
        if quote.is_none() && ";&|\n(){}`".contains(ch) {
            let raw = std::mem::take(&mut current);
            let words = shell_words::split(&raw)
                .unwrap_or_else(|_| raw.split_whitespace().map(str::to_owned).collect());
            let seg = strip_launcher(&words);
            let Some(first) = seg.first() else {
                continue;
            };
            out.push(seg.to_vec());
            let name = first.rsplit('/').next().unwrap_or(first);
            if name == "eval" {
                segments(&seg[1..].join(" "), depth + 1, out)
            }
            if matches!(name, "sh" | "bash" | "zsh" | "dash" | "ksh")
                && let Some(s) = seg
                    .windows(2)
                    .find(|p| p[0].starts_with('-') && p[0].contains('c'))
            {
                segments(&s[1], depth + 1, out);
            }
        } else {
            current.push(ch);
        }
    }
    static INNER: LazyLock<Regex> =
        LazyLock::new(|| Regex::new(r"\$\(([^()]+)\)|`([^`]+)`").unwrap());
    for c in INNER.captures_iter(cmd) {
        if let Some(v) = c.get(1).or_else(|| c.get(2)) {
            segments(v.as_str(), depth + 1, out);
        }
    }
}
pub fn split(cmd: &str) -> Vec<Vec<String>> {
    let mut all = Vec::new();
    segments(cmd, 0, &mut all);
    all
}
struct Parts {
    variants: Vec<String>,
    commands: Vec<Vec<String>>,
}
impl Parts {
    fn new(command: &str) -> Self {
        static NORMAL: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"/(?:\./|/)+").unwrap());
        let commands = split(command);
        let norm = command.replace(['\'', '"'], "");
        let mut variants = vec![
            command.to_owned(),
            NORMAL.replace_all(&norm, "/").into_owned(),
        ];
        variants.extend(commands.iter().map(|w| w.join(" ")));
        variants.dedup();
        Self { variants, commands }
    }
}
impl Rule {
    fn parse(raw: Json) -> Result<Self> {
        let id = ["id", "prefix", "regex"]
            .iter()
            .filter_map(|k| raw.get(*k))
            .find(|x| x.is_string() || x.is_array())
            .context("Rule needs an id or pattern")?;
        let id = display(id).into_owned();
        ensure!(!id.is_empty(), "Empty rule id");
        let decision = serde_json::from_value(raw["decision"].clone())
            .with_context(|| format!("Invalid policy decision for {id}"))?;
        ensure!(
            raw.get("prefix").is_some() != raw.get("regex").is_some(),
            "{id}: expected one prefix or regex"
        );
        let matcher = if let Some(expr) = raw.get("regex") {
            let rx = expr.as_str().context("Expected a regular expression")?;
            ensure!(!rx.is_empty(), "Missing regex for {id}");
            Matcher::Regex(Pattern::new(rx).with_context(|| format!("Invalid regex for {id}"))?)
        } else {
            let prefix = &raw["prefix"];
            let items = if let Some(s) = prefix.as_str() {
                shell_words::split(s)?
                    .into_iter()
                    .map(|s| vec![s])
                    .collect::<Vec<_>>()
            } else {
                array(prefix)
                    .iter()
                    .map(|x| {
                        if let Some(v) = x.as_str() {
                            vec![v.to_owned()]
                        } else {
                            strings(x)
                        }
                    })
                    .collect()
            };
            ensure!(
                !items.is_empty() && items.iter().all(|v| !v.is_empty()),
                "Empty prefix in {id}"
            );
            Matcher::Prefix(items)
        };
        let rule = Rule {
            verdict: Verdict {
                rule: id,
                decision,
                justification: string(&raw["justification"]).into(),
            },
            matcher,
        };
        for (key, want) in [("match", true), ("not_match", false)] {
            if let Some(examples) = raw.get(key) {
                let examples = examples
                    .as_array()
                    .context("Expected a list of policy examples")?;
                for example in examples {
                    let example = example.as_str().context("Expected a string example")?;
                    ensure!(
                        rule.matches(&Parts::new(example))? == want,
                        "Invalid {key} example in policy {}: {example}",
                        rule.verdict.rule
                    );
                }
            }
        }
        Ok(rule)
    }
    fn matches(&self, p: &Parts) -> Result<bool> {
        match &self.matcher {
            Matcher::Regex(r) => {
                for v in &p.variants {
                    if r.is_match(v)? {
                        return Ok(true);
                    }
                }
            }
            Matcher::Prefix(a) => {
                return Ok(p.commands.iter().any(|seg| {
                    seg.len() >= a.len()
                        && a.iter().zip(seg).all(|(choices, w)| choices.contains(w))
                }));
            }
        }
        Ok(false)
    }
}
type Rules = BTreeMap<String, Arc<Rule>>;
fn add(rules: &mut Rules, raw: Json) -> Result<()> {
    let rule = Rule::parse(raw)?;
    rules.insert(rule.verdict.rule.clone(), Arc::new(rule));
    Ok(())
}
static DEFAULT: LazyLock<Result<Rules>> = LazyLock::new(|| {
    let mut rules = Rules::new();
    for v in serde_json::from_str::<Vec<Json>>(include_str!("../data/policy.json"))? {
        add(&mut rules, v)?;
    }
    Ok(rules)
});
pub fn protected(cfg: &Config, root: Option<&Path>) -> Vec<PathBuf> {
    let mut paths = vec![
        cfg.home.join("skills"),
        cfg.home.join("artel.yaml"),
        cfg.home.join("policy.yaml"),
    ];
    if let Some(d) = root {
        for name in [
            "artel.yaml",
            "policy.yaml",
            "project.json",
            "events.jsonl",
            "board.db",
            "board.db-shm",
            "board.db-wal",
            ".run.lock",
            ".run.gate",
            ".run.json",
        ] {
            paths.push(d.join(name));
        }
    }
    paths
}
#[derive(Debug)]
pub struct Policy {
    rules: Rules,
    paths: Vec<PathBuf>,
}
impl Policy {
    pub fn load(cfg: &Config, root: Option<&Path>) -> Result<Self> {
        let mut rules = DEFAULT
            .as_ref()
            .map_err(|e| anyhow::anyhow!("{e:#}"))?
            .clone();
        for dir in std::iter::once(cfg.home.as_path()).chain(root) {
            let file = beneath(dir, "policy.yaml")?;
            if !file.exists() {
                continue;
            }
            let data: Json = serde_yaml_ng::from_slice(&read_limited(&file, 1024 * 1024)?)
                .context("Invalid policy.yaml")?;
            if data.is_null() {
                continue;
            }
            ensure!(data.is_object(), "Expected a policy mapping");
            if let Some(rows) = data.get("rules") {
                for r in rows.as_array().context("Expected a list of policy rules")? {
                    add(&mut rules, r.clone())?;
                }
            }
        }
        Ok(Self {
            rules,
            paths: protected(cfg, root),
        })
    }
    fn touches_records(&self, p: &Parts) -> bool {
        static CHANGE: LazyLock<Regex> = LazyLock::new(|| {
            Regex::new(r"(?:>|(?:^|[\s;/])(?:rm|mv|chmod|chown|tee|touch|truncate|dd|unlink|rmdir|sed|perl|install|ln|rsync|cp)\s)").unwrap()
        });
        for s in &p.variants {
            if !CHANGE.is_match(s) {
                continue;
            }
            if self.paths.iter().any(|f| s.contains(&*f.to_string_lossy()))
                || [
                    "$ARTEL_HOME/",
                    "~/.artel/",
                    "$HOME/.artel/",
                    "$ARTEL_PROJECT/",
                    "../",
                ]
                .iter()
                .any(|base| {
                    s.contains(base)
                        && [
                            "policy.yaml",
                            "artel.yaml",
                            "skills/",
                            "board.db",
                            "events.jsonl",
                            "project.json",
                        ]
                        .iter()
                        .any(|name| s.contains(name))
                })
            {
                return true;
            }
        }
        false
    }
    pub fn evaluate(&self, command: &str) -> Result<Verdict> {
        ensure!(
            !command.trim().is_empty() && command.len() <= 128 * 1024 && !command.contains('\0'),
            "Invalid shell command"
        );
        let p = Parts::new(command);
        if self.touches_records(&p) {
            return Ok(Verdict {
                decision: Decision::Forbidden,
                rule: "protected-paths".into(),
                justification: "Arteliq records and owner configuration are read-only".into(),
            });
        }
        let mut verdict = Verdict::default();
        for rule in self.rules.values() {
            if rule.verdict.decision > verdict.decision && rule.matches(&p)? {
                verdict = rule.verdict.clone();
            }
        }
        Ok(verdict)
    }
}
pub fn enforce(
    cfg: &Config,
    root: Option<&Path>,
    command: &str,
    source: &str,
    log: Option<&Log>,
) -> Result<()> {
    let result = Policy::load(cfg, root)?.evaluate(command)?;
    if result.decision == Decision::Allow {
        return Ok(());
    }
    if let Some(log) = log {
        let kind = if matches!(
            result.rule.as_str(),
            "privilege-escalation" | "root-wrapper"
        ) {
            "policy/sudo"
        } else {
            "policy/denied"
        };
        log.emit(kind,json!({"where":source,"rule":result.rule,"command":clip(command,500),"decision":result.decision}))?;
    }
    let action = if result.decision == Decision::Prompt {
        "command needs human approval"
    } else {
        "forbidden"
    };
    bail!(
        "{action} ({}) {}: {}",
        result.rule,
        result.justification,
        clip(command, 400)
    )
}
#[cfg(test)]
mod tests {
    use super::*;
    use std::fs;
    fn cfg() -> (tempfile::TempDir, Config) {
        let d = tempfile::tempdir().unwrap();
        let cfg = Config::at(d.path().to_owned(), None).unwrap();
        (d, cfg)
    }
    #[test]
    fn compile_and_apply_examples() -> Result<()> {
        let (_d, c) = cfg();
        let p = Policy::load(&c, None)?;
        assert_eq!(p.rules.len(), 6);
        assert_eq!(p.evaluate("echo ok")?.decision, Decision::Allow);
        for t in [
            "env sudo id",
            "sh -c 'sudo id'",
            "doas ls",
            "echo $(sudo id)",
            "git push -f origin main",
            "rm -fr /",
            "echo x > $ARTEL_HOME/artel.yaml",
        ] {
            assert_eq!(p.evaluate(t)?.decision, Decision::Forbidden, "{t}");
        }
        assert_eq!(p.evaluate("cat .env")?.decision, Decision::Prompt);
        assert_eq!(p.evaluate("echo use sudo here")?.decision, Decision::Allow);
        Ok(())
    }
    #[test]
    fn malformed_policy_fails_closed() {
        let (d, c) = cfg();
        for data in [
            "rules: {}",
            "rules: [wrong]",
            "rules: [{decision: allow, regex: '['}]",
            "rules: [{prefix: pwd, decision: forbidden, match: [ls]}]",
            "rules: [{prefix: pwd, decision: unknown}]",
        ] {
            fs::write(d.path().join("policy.yaml"), data).unwrap();
            assert!(Policy::load(&c, None).is_err());
        }
    }
    #[test]
    fn prefix_and_overrides() -> Result<()> {
        let (d, c) = cfg();
        fs::write(
            d.path().join("policy.yaml"),
            "rules:\n - id: sample\n   prefix: [git, [push, fetch]]\n   decision: prompt\n",
        )?;
        let p = Policy::load(&c, None)?;
        assert_eq!(
            p.evaluate("echo ok && env FOO=a git fetch")?.decision,
            Decision::Prompt
        );
        assert_eq!(
            p.evaluate("git push -f origin main")?.decision,
            Decision::Forbidden
        );
        let sub = d.path().join("project");
        fs::create_dir(&sub)?;
        fs::write(
            sub.join("policy.yaml"),
            "rules:\n - {id: sample, prefix: 'git fetch', decision: forbidden}\n",
        )?;
        assert_eq!(
            Policy::load(&c, Some(&sub))?
                .evaluate("git fetch")?
                .decision,
            Decision::Forbidden
        );
        Ok(())
    }
}
