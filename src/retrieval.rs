//! File and skill search. Each file is tokenized once per revision, even across
//! agents. Cached chunks are immutable. The file list is refreshed on each query.
use crate::{Json, Result, config::Config, embeddings, skills::Library, util::*};
use anyhow::ensure;
use regex::Regex;
use serde_json::json;
use std::{
    collections::{HashMap, HashSet, VecDeque},
    fs,
    path::{Path, PathBuf},
    sync::{Arc, LazyLock, Mutex},
    time::SystemTime,
};

static TOKEN: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"\w+").unwrap());
pub fn tokens(text: &str) -> Vec<String> {
    let mut words = vec![];
    for m in TOKEN.find_iter(&text.to_lowercase()) {
        let w = m.as_str();
        words.push(w.to_owned());
        if w.contains('_') {
            words.extend(w.split('_').filter(|p| !p.is_empty()).map(str::to_owned));
        }
    }
    words
}
#[derive(Debug)]
struct Document {
    text: String,
    title: String,
    start: usize,
    end: usize,
    len: f64,
    freq: HashMap<String, u32>,
}
impl Document {
    fn new(text: String, title: &str, start: usize, end: usize) -> Self {
        let words = tokens(&text);
        let len = words.len() as f64;
        let mut freq = HashMap::new();
        for w in words {
            *freq.entry(w).or_default() += 1;
        }
        Self {
            text,
            title: title.to_owned(),
            start,
            end,
            len,
            freq,
        }
    }
}
fn scores(q: &HashSet<String>, docs: &[&Document]) -> Vec<f64> {
    let n = docs.len() as f64;
    let avg = (docs.iter().map(|d| d.len).sum::<f64>() / n).max(f64::EPSILON);
    let idfs = q
        .iter()
        .map(|w| {
            let df = docs.iter().filter(|d| d.freq.contains_key(w)).count() as f64;
            (w, (1. + (n - df + 0.5) / (df + 0.5)).ln())
        })
        .collect::<Vec<_>>();
    docs.iter()
        .map(|d| {
            idfs.iter()
                .filter_map(|(w, idf)| {
                    d.freq.get(*w).map(|&tf| {
                        let tf = tf as f64;
                        idf * tf * 2.5 / (tf + 1.5 * (0.25 + 0.75 * d.len / avg))
                    })
                })
                .sum()
        })
        .collect()
}
pub fn rank_text(
    c: &Config,
    query: &str,
    docs: &[&str],
    top: usize,
) -> Vec<(usize, f64, &'static str)> {
    let rows = docs
        .iter()
        .map(|s| Document::new((*s).to_owned(), "", 0, 0))
        .collect::<Vec<_>>();
    rank(c, query, &rows.iter().collect::<Vec<_>>(), "", top)
}
fn rank(
    c: &Config,
    query: &str,
    docs: &[&Document],
    task: &str,
    top: usize,
) -> Vec<(usize, f64, &'static str)> {
    if docs.is_empty() || query.trim().is_empty() {
        return vec![];
    }
    let terms = tokens(clip(query, 2048))
        .into_iter()
        .take(128)
        .collect::<HashSet<_>>();
    let lex = scores(&terms, docs);
    let mut order = (0..docs.len()).collect::<Vec<_>>();
    order.sort_by(|a, b| lex[*b].total_cmp(&lex[*a]));
    let pairs = docs
        .iter()
        .map(|d| (d.title.as_str(), d.text.as_str()))
        .collect::<Vec<_>>();
    let Some(mut semantic) = embeddings::similarity(c, query, task, &pairs, &order) else {
        return order
            .into_iter()
            .filter(|&i| lex[i] > 0.)
            .take(top)
            .map(|i| (i, lex[i], "lexical"))
            .collect();
    };
    semantic.sort_by(|a, b| b.1.total_cmp(&a.1));
    let mut fused = vec![0.; docs.len()];
    for (r, (i, _)) in semantic.into_iter().enumerate() {
        fused[i] = 1. / (61. + r as f64);
    }
    for (r, i) in order.into_iter().enumerate() {
        if lex[i] > 0. {
            let cover = terms
                .iter()
                .filter(|&w| docs[i].freq.contains_key(w))
                .count() as f64
                / terms.len() as f64;
            fused[i] += (2. * cover).min(1.).powi(2) / (61. + r as f64);
        }
    }
    let mut indices = (0..docs.len())
        .filter(|&i| fused[i] > 0.)
        .collect::<Vec<_>>();
    indices.sort_by(|a, b| fused[*b].total_cmp(&fused[*a]));
    indices
        .into_iter()
        .take(top)
        .map(|i| (i, (fused[i] * 1e6).round() / 1e6, "hybrid"))
        .collect()
}
#[derive(Eq, PartialEq, Debug)]
struct Stamp {
    modified: Option<SystemTime>,
    len: u64,
    #[cfg(unix)]
    change: (u64, i64, i64),
}
fn stamp(m: &fs::Metadata) -> Stamp {
    #[cfg(unix)]
    use std::os::unix::fs::MetadataExt;
    Stamp {
        modified: m.modified().ok(),
        len: m.len(),
        #[cfg(unix)]
        change: (m.ino(), m.ctime(), m.ctime_nsec()),
    }
}
struct Cached {
    stamp: Stamp,
    docs: Arc<Vec<Document>>,
    weight: usize,
}
#[derive(Default)]
struct Index {
    map: HashMap<(PathBuf, String), Cached>,
    queue: VecDeque<(PathBuf, String)>,
    size: usize,
}
static INDEX: LazyLock<Mutex<Index>> = LazyLock::new(Default::default);
fn chunks(file: &Path, name: &str, modified: Stamp) -> Option<Arc<Vec<Document>>> {
    let key = (file.to_owned(), name.to_owned());
    if let Ok(index) = INDEX.lock()
        && let Some(hit) = index.map.get(&key)
        && hit.stamp == modified
        && modified.modified.is_some()
    {
        return Some(hit.docs.clone());
    }
    let buf = String::from_utf8(read_limited(file, 400_000).ok()?).ok()?;
    if buf.contains('\0') {
        return None;
    }
    let lines = buf.lines().collect::<Vec<_>>();
    let mut start = 0;
    let mut docs = vec![];
    while start < lines.len() {
        let mut end = start;
        let mut len = 0;
        while end < lines.len() && len < 1600 {
            len += lines[end].chars().count() + 1;
            end += 1;
        }
        docs.push(Document::new(
            lines[start..end].join("\n"),
            name,
            start + 1,
            end,
        ));
        if end == lines.len() {
            break;
        }
        let mut keep = end;
        let mut n = 0;
        while keep > start + 1 {
            n += lines[keep - 1].chars().count() + 1;
            if n > 200 {
                break;
            }
            keep -= 1;
        }
        start = keep;
    }
    let docs = Arc::new(docs);
    if let Ok(mut index) = INDEX.lock() {
        let weight = docs
            .iter()
            .map(|d| d.text.len() * 2 + d.freq.len() * 80 + 320)
            .sum::<usize>()
            + 512;
        if let Some(old) = index.map.remove(&key) {
            index.size -= old.weight;
            index.queue.retain(|k| k != &key);
        }
        while index.size + weight > 64 * 1024 * 1024 || index.map.len() >= 4096 {
            let Some(k) = index.queue.pop_front() else {
                break;
            };
            if let Some(old) = index.map.remove(&k) {
                index.size -= old.weight;
            }
        }
        index.size += weight;
        index.queue.push_back(key.clone());
        index.map.insert(
            key,
            Cached {
                stamp: modified,
                docs: docs.clone(),
                weight,
            },
        );
    }
    Some(docs)
}
pub fn search(c: &Config, root: &Path, query: &str, task: &str, top: usize) -> Result<Vec<Json>> {
    ensure!(root.is_dir(), "Search path must be a directory");
    let root = root.canonicalize()?;
    let mut items = vec![];
    let mut bytes = 0;
    let mut count = 0;
    let mut walk = ignore::WalkBuilder::new(&root);
    walk.hidden(true)
        .git_global(false)
        .require_git(false)
        .follow_links(false)
        .parents(false)
        .sort_by_file_name(|a, b| a.cmp(b))
        .filter_entry(|e| {
            e.depth() == 0
                || !matches!(
                    e.file_name().to_str(),
                    Some(
                        "node_modules"
                            | "__pycache__"
                            | "dist"
                            | "build"
                            | "target"
                            | "venv"
                            | "vendor"
                    )
                )
        });
    for f in walk.build().flatten() {
        if !f.file_type().is_some_and(|t| t.is_file()) {
            continue;
        }
        let path = f.path();
        if path.extension().is_some_and(|s| {
            matches!(
                s.to_str(),
                Some(
                    "lock"
                        | "sqlite"
                        | "pem"
                        | "key"
                        | "der"
                        | "pdf"
                        | "jpg"
                        | "png"
                        | "gz"
                        | "exe"
                        | "bin"
                        | "zip"
                        | "mp4"
                        | "ttf"
                        | "ico"
                )
            )
        }) {
            continue;
        }
        let Ok(meta) = path.symlink_metadata() else {
            continue;
        };
        if !meta.is_file() || meta.len() > 400_000 {
            continue;
        }
        let name = path
            .strip_prefix(&root)?
            .to_string_lossy()
            .replace(std::path::MAIN_SEPARATOR, "/");
        if let Some(d) = chunks(path, &name, stamp(&meta)) {
            count += d.len();
            bytes += meta.len();
            items.push(d);
            if items.len() >= 2000 || bytes > 32_000_000 || count >= 20_000 {
                break;
            }
        }
    }
    let docs = items.iter().flat_map(|d| d.iter()).collect::<Vec<_>>();
    Ok(rank(c,query,&docs,task,top.clamp(1,20)).into_iter().map(|(i,score,how)|{
        let d=docs[i];json!({"path":d.title,"text":d.text,"start":d.start,"end":d.end,"score":score,"how":how})
    }).collect())
}
impl Library {
    pub fn relevant(&self, c: &Config, query: &str, top: usize) -> Result<Vec<Json>> {
        let (pinned, others): (Vec<_>, Vec<_>) = self
            .list("")?
            .into_iter()
            .filter(|s| s["state"] != "archived")
            .partition(|s| flag(&s["pinned"]));
        let docs = others
            .iter()
            .map(|s| {
                Document::new(
                    format!("{} {}", string(&s["name"]), string(&s["description"])),
                    string(&s["name"]),
                    0,
                    0,
                )
            })
            .collect::<Vec<_>>();
        let hits = rank(c, query, &docs.iter().collect::<Vec<_>>(), "search", top);
        Ok(pinned
            .into_iter()
            .chain(hits.into_iter().map(|(i, _, _)| others[i].clone()))
            .take(top)
            .collect())
    }
    pub fn index(&self, c: &Config, query: &str, limit: usize) -> Result<String> {
        let mut rows = self.list("")?;
        if !query.trim().is_empty() && rows.len() > limit / 3 {
            let relevant = self.relevant(c, query, (limit / 3).max(1))?;
            if !relevant.is_empty() {
                rows = relevant;
            }
        }
        Ok(rows
            .iter()
            .filter(|s| s["state"] != "archived")
            .take(limit)
            .map(|s| {
                format!(
                    "- {}: {}",
                    string(&s["name"]),
                    clip(&string(&s["description"]).replace('\n', " "), 160)
                )
            })
            .collect::<Vec<_>>()
            .join("\n"))
    }
}
#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn respects_ignores_reuses_chunks_invalidates_changes() -> Result<()> {
        let t = tempfile::tempdir()?;
        let c = Config::at(t.path().join("home"), None)?;
        let d = t.path().join("src");
        fs::create_dir_all(d.join("node_modules"))?;
        fs::write(d.join(".gitignore"), "skip.txt\n")?;
        for file in ["skip.txt", ".env", "node_modules/a.txt"] {
            fs::write(d.join(file), "secret")?;
        }
        let path = d.join("ветка.rs");
        fs::write(&path, "fn book_trip() {}\nВыплата\n")?;
        let h = search(&c, &d, "trip", "code", 8)?;
        assert_eq!(h.len(), 1);
        assert_eq!(h[0]["start"], 1);
        let one = chunks(&path, "ветка.rs", stamp(&path.metadata()?)).unwrap();
        let two = chunks(&path, "ветка.rs", stamp(&path.metadata()?)).unwrap();
        assert!(Arc::ptr_eq(&one, &two));
        assert!(search(&c, &d, "secret", "code", 8)?.is_empty());
        assert_eq!(search(&c, &d, "выплата", "code", 8)?.len(), 1);
        atomic(&path, "fn book_rate() {}\nВыплата\n")?;
        assert!(search(&c, &d, "trip", "code", 8)?.is_empty());
        assert_eq!(
            search(&c, &d, "book_rate", "code", 8)?[0]["path"],
            "ветка.rs"
        );
        fs::remove_file(&path)?;
        assert!(search(&c, &d, "book", "code", 8)?.is_empty());
        Ok(())
    }
    #[test]
    fn range_overlap_and_boundaries() -> Result<()> {
        let t = tempfile::tempdir()?;
        let c = Config::at(t.path().join("home"), None)?;
        let d = t.path().join("docs");
        fs::create_dir(&d)?;
        let mut s = "x\n".repeat(799);
        s.push_str("split\nsecond\n");
        fs::write(d.join("spec.md"), s)?;
        let h = search(&c, &d, "split", "search", 30)?;
        assert_eq!(h.len(), 2);
        assert!(h.iter().any(|x| x["end"] == 801));
        Ok(())
    }
}
