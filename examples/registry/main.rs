//! Curated harness index maintenance. Reading external repositories is opt-in.
//! Fetches use a shallow Git object store, with no checkout or execution.
use anyhow::ensure;
use arteliq::{Json, Result, process, util::*};
use clap::{Parser, Subcommand};
use regex::Regex;
use serde::Deserialize;
use serde_json::json;
use std::{
    collections::{BTreeMap, BTreeSet},
    fs,
    path::{Path, PathBuf},
    process::Command,
    sync::LazyLock,
};
mod remote;

#[derive(Parser)]
struct Opt {
    #[arg(long, global = true, default_value = "data/harnesses.json")]
    index: PathBuf,
    #[command(subcommand)]
    operation: Operation,
}
#[derive(Subcommand)]
enum Operation {
    /// Parse directories named owner_repo containing a README.md.
    Build {
        lists: PathBuf,
        #[arg(long, default_value = "registry/manual.json")]
        extra: PathBuf,
    },
    /// Check names and uniqueness locally.
    Check,
    /// Check the listed public GitHub repositories.
    Verify {
        #[arg(long, default_value_t = 6)]
        jobs: usize,
    },
    /// Cache selected public READMEs for offline processing.
    Fetch {
        cache: PathBuf,
        #[arg(long, value_delimiter = ',', required = true)]
        categories: Vec<String>,
        #[arg(long, default_value_t = 4)]
        jobs: usize,
    },
    /// Score declared features from cached READMEs.
    Features { cache: PathBuf },
    /// Print concise extracts from the local cache.
    Digest {
        cache: PathBuf,
        #[arg(required = true)]
        repos: Vec<String>,
    },
}
#[derive(Deserialize)]
struct Rules {
    rules: Vec<(String, String)>,
    skip_owners: BTreeSet<String>,
    features: serde_json::Map<String, Json>,
    relevant: BTreeMap<String, u64>,
}
static RULES: LazyLock<Rules> =
    LazyLock::new(|| serde_json::from_str(include_str!("../../registry/rules.json")).unwrap());
fn valid(repo: &str) -> bool {
    let piece = |s: &str| {
        !matches!(s, "" | "." | "..")
            && s.bytes()
                .all(|b| b.is_ascii_alphanumeric() || b"._-".contains(&b))
    };
    repo.strip_prefix("closed:").is_some_and(piece)
        || repo
            .split_once('/')
            .is_some_and(|(o, n)| piece(o) && piece(n))
}
fn verify(rows: &[Json]) -> Result<()> {
    let mut seen = BTreeSet::new();
    ensure!(!rows.is_empty(), "empty registry");
    for row in rows {
        let id = string(&row["repo"]);
        ensure!(
            valid(id) && seen.insert(id.to_ascii_lowercase()),
            "invalid or duplicate repository {id}"
        );
        ensure!(
            row["sources"].is_array() && row["category"].is_string(),
            "missing metadata: {id}"
        )
    }
    Ok(())
}
fn clean(text: &str) -> String {
    static IMG: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"!\[[^\]]*\]\([^)]*\)").unwrap());
    static LINK: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"\[([^\]]*)\]\([^)]*\)").unwrap());
    static HTML: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"<[^>]+>|[*_`|]").unwrap());
    let s = IMG.replace_all(text, "");
    let s = LINK.replace_all(&s, "$1");
    HTML.replace_all(&s, " ")
        .split_whitespace()
        .collect::<Vec<_>>()
        .join(" ")
        .trim_matches([' ', '-', ':', '—'])
        .into()
}
#[derive(Default)]
struct Entry {
    name: String,
    desc: String,
    category: String,
    sources: Vec<String>,
    sections: Vec<String>,
}
fn push_unique(list: &mut Vec<String>, value: &str) {
    if !value.is_empty() && !list.iter().any(|s| s == value) {
        list.push(value.into())
    }
}
fn build(lists: &Path, extra: &Path) -> Result<Vec<Json>> {
    let link = Regex::new(r"github\.com/([A-Za-z0-9_.-]+)/([A-Za-z0-9_.-]+)")?;
    let heading = Regex::new(r"^#{2,4}\s+(.*)")?;
    let mut entries = BTreeMap::<String, Entry>::new();
    let mut paths = fs::read_dir(lists)?.collect::<std::io::Result<Vec<_>>>()?;
    paths.sort_by_key(|p| p.path());
    for path in paths {
        let readme = path.path().join("README.md");
        if !path.file_type()?.is_dir() || !readme.is_file() {
            continue;
        }
        let source = path.file_name().to_string_lossy().replacen('_', "/", 1);
        let mut section = String::new();
        for line in String::from_utf8_lossy(&read_limited(&readme, 16_000_000)?).lines() {
            if let Some(v) = heading.captures(line) {
                section = clean(&v[1]);
                continue;
            }
            for cap in link.captures_iter(line) {
                let owner = &cap[1];
                let name = format!(
                    "{owner}/{}",
                    cap[2].trim_end_matches('.').trim_end_matches(".git")
                );
                if !valid(&name)
                    || RULES.skip_owners.contains(&owner.to_ascii_lowercase())
                    || name.eq_ignore_ascii_case(&source)
                {
                    continue;
                }
                let row = entries.entry(name.to_lowercase()).or_insert_with(|| Entry {
                    name,
                    ..Default::default()
                });
                push_unique(&mut row.sources, &source);
                push_unique(&mut row.sections, &section);
                if row.desc.is_empty() {
                    row.desc = clip(&clean(line), 300).into()
                }
            }
        }
    }
    for item in array(&read_json(extra)?) {
        let name = string(&item["repo"]);
        let v = entries.entry(name.to_lowercase()).or_default();
        if v.name.is_empty() {
            v.name = name.into()
        }
        push_unique(&mut v.sources, "manual");
        if let Some(s) = item["description"].as_str() {
            v.desc = s.into()
        }
        if let Some(s) = item["category"].as_str() {
            v.category = s.into()
        }
    }
    let patterns = RULES
        .rules
        .iter()
        .map(|(name, pattern)| (name, Regex::new(pattern).unwrap()))
        .collect::<Vec<_>>();
    let mut rows = Vec::new();
    for mut item in entries.into_values() {
        if item.category.is_empty() {
            let text = format!(
                "{} {}",
                item.sections
                    .iter()
                    .take(2)
                    .cloned()
                    .collect::<Vec<_>>()
                    .join(" "),
                item.desc
            )
            .to_lowercase();
            item.category = patterns
                .iter()
                .find(|(_, re)| re.is_match(&text))
                .map_or("other", |(k, _)| k.as_str())
                .into()
        }
        rows.push(json!({"repo":item.name,"sources":item.sources,"sections":item.sections,"category":item.category,"description":item.desc}))
    }
    rows.sort_by_key(|row| std::cmp::Reverse(array(&row["sources"]).len()));
    Ok(rows)
}
fn local(cache: &Path, repo: &str, ext: &str) -> Result<PathBuf> {
    ensure!(
        valid(repo) && !repo.starts_with("closed:"),
        "invalid public repository"
    );
    let name = format!("{}.{}", repo.replace('/', "__"), ext);
    beneath(cache, &name)
}
fn score(cache: &Path, rows: &mut [Json]) -> Result<()> {
    let patterns = RULES
        .features
        .iter()
        .map(|(name, v)| (name, Regex::new(string(v)).unwrap()))
        .collect::<Vec<_>>();
    let claims = Regex::new(
        r"(swe-?bench[\w -]{0,20}|terminal-?bench[\w .-]{0,12}|arc-?agi[\w -]{0,6}|gaia)[^.\n]{0,40}?\d{1,3}(\.\d)?\s?%",
    )?;
    for row in rows {
        let id = string(&row["repo"]);
        if id.starts_with("closed:") {
            continue;
        }
        let p = local(cache, id, "md")?;
        if !p.exists() {
            continue;
        }
        let data = String::from_utf8_lossy(&read_limited(&p, 8_000_000)?).to_lowercase();
        let features = patterns
            .iter()
            .filter_map(|(name, re)| re.is_match(&data).then_some(name.as_str()))
            .collect::<Vec<_>>();
        let relevance = features
            .iter()
            .filter_map(|f| RULES.relevant.get(*f))
            .sum::<u64>()
            + 2 * array(&row["sources"]).len() as u64;
        let matches = claims
            .find_iter(&data)
            .map(|m| m.as_str())
            .collect::<BTreeSet<_>>();
        if matches.is_empty() {
            row.as_object_mut().unwrap().remove("benchmark_claims");
        } else {
            row["benchmark_claims"] = json!(matches.into_iter().take(3).collect::<Vec<_>>())
        }
        row["features"] = json!(features);
        row["relevance"] = json!(relevance);
    }
    Ok(())
}
fn digest(cache: &Path, repos: &[String]) -> Result<()> {
    let key = Regex::new(
        r"(?i)kanban|board|dag|verif|review|audit|judge|loop|until|self[- ]improv|evolv|learn|skill|soul|persona|role|project|dashboard|best[- ]of|parallel|mailbox|message|budget|resume|checkpoint|worktree|manager|orchestr|supervis|heartbeat|retry|fail|bench|%",
    )?;
    for repo in repos {
        let file = local(cache, repo, "md")?;
        println!("## {repo}");
        if !file.is_file() {
            println!("(no readme)");
            continue;
        }
        let mut used = 0;
        for (i, line) in String::from_utf8_lossy(&read_limited(&file, 8_000_000)?)
            .lines()
            .map(clean)
            .filter(|s| s.chars().count() > 3)
            .enumerate()
        {
            if i >= 12 && (!key.is_match(&line) || line.len() > 400) {
                continue;
            }
            let text = clip(&line, 2600 - used);
            println!("{text}");
            used += text.chars().count();
            if used >= 2600 {
                break;
            }
        }
    }
    Ok(())
}
fn main() -> Result<()> {
    let opt = Opt::parse();
    let path = &opt.index;
    let mut rows: Vec<Json> = match &opt.operation {
        Operation::Build { lists, extra } => build(lists, extra)?,
        Operation::Digest { cache, repos } => return digest(cache, repos),
        _ => serde_json::from_slice(&read_limited(path, 64_000_000)?)?,
    };
    verify(&rows)?;
    match &opt.operation {
        Operation::Check => {
            println!("{} valid entries", rows.len());
            return Ok(());
        }
        Operation::Features { cache } => score(cache, &mut rows)?,
        Operation::Verify { jobs } => remote::run(&mut rows, *jobs, None)?,
        Operation::Fetch {
            cache,
            categories,
            jobs,
        } => {
            fs::create_dir_all(cache)?;
            remote::run(&mut rows, *jobs, Some((cache, categories)))?
        }
        _ => {}
    }
    write_json(path, &rows)?;
    println!("{} entries saved", rows.len());
    Ok(())
}
#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn bundled_snapshot_is_unique() -> Result<()> {
        let rows: Vec<Json> = serde_json::from_str(include_str!("../../data/harnesses.json"))?;
        verify(&rows)?;
        assert!(!valid("../demo") && !valid("owner/../../x") && !valid("example.com/user/name"));
        Ok(())
    }
    #[test]
    fn curated_manual_and_cached_sources() -> Result<()> {
        let t = tempfile::tempdir()?;
        let d = t.path();
        fs::create_dir(d.join("a_b"))?;
        fs::write(
            d.join("a_b/README.md"),
            "## Orchestrators\n- [One](https://github.com/user/One.git)\n[Self](https://github.com/a/b)\n[Topic](https://github.com/topics/ai)",
        )?;
        let manual = d.join("extra.json");
        write_json(
            &manual,
            &json!([{"repo":"user/one","description":"multi-agent","category":"harness"}]),
        )?;
        let mut rows = build(d, &manual)?;
        assert_eq!(rows.len(), 1);
        assert_eq!(rows[0]["sources"], json!(["a/b", "manual"]));
        assert_eq!(rows[0]["category"], "harness");
        fs::write(
            d.join("user__One.md"),
            "Kanban board with task DAG and budget. SWE-bench 84.5%",
        )?;
        score(d, &mut rows)?;
        assert!(number(&rows[0]["relevance"]) >= 10);
        assert_eq!(array(&rows[0]["benchmark_claims"]).len(), 1);
        fs::write(d.join("user__One.md"), "New readme")?;
        score(d, &mut rows)?;
        assert!(rows[0].get("benchmark_claims").is_none());
        Ok(())
    }
}
