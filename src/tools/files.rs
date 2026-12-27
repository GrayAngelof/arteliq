use super::*;
use std::path::Component;

const FILE_LIMIT: usize = 16 * 1024 * 1024;
#[derive(Clone, Debug)]
pub struct Grants {
    pub read: Vec<PathBuf>,
    pub write: Vec<PathBuf>,
    protected: Vec<PathBuf>,
    refs: Vec<PathBuf>,
}
pub fn readonly(role: &str) -> bool {
    matches!(
        role,
        "planner"
            | "reviewer"
            | "auditor"
            | "manager"
            | "evolver"
            | "absorber"
            | "doctor"
            | "intake"
            | "concierge"
            | "librarian"
            | "refiner"
    )
}
fn add(list: &mut Vec<PathBuf>, p: PathBuf) {
    if !list.contains(&p) {
        list.push(p);
    }
}
impl Grants {
    pub fn new(p: &Project, role: &str, cwd: &Path, shared: &Path) -> Result<Self> {
        let mut write = vec![];
        let mut read = vec![];
        let mut protected = crate::policy::protected(&p.config, Some(&p.root));
        protected.extend(["harness", "worktrees", ".cc"].map(|d| p.root.join(d)));
        for dir in [cwd, shared] {
            add(&mut read, dir.to_owned());
            if !readonly(role) {
                add(&mut write, dir.to_owned());
            }
        }
        if !matches!(role, "worker" | "reviewer") {
            add(&mut read, p.root.clone());
        }
        for path in &p.refs {
            add(&mut read, path.clone());
        }
        for grants in [&p.config["grants"], &p.meta()?["grants"]] {
            for layer in [grants, &grants["roles"][role]] {
                for key in ["read", "write"] {
                    for path in strings(&layer[key]) {
                        let base = if let Some(rest) = path.strip_prefix("~/") {
                            home_dir()?.join(rest)
                        } else {
                            p.root.join(path)
                        };
                        if let Ok(real) = base.canonicalize() {
                            add(&mut read, real.clone());
                            if key == "write" && !readonly(role) {
                                add(&mut write, real);
                            }
                        }
                    }
                }
            }
        }
        protected.retain(|d| d != &p.root.join("worktrees") || !shared.starts_with(d));
        write.retain(|w| !protected.iter().chain(&p.refs).any(|x| w.starts_with(x)));
        Ok(Self {
            read,
            write,
            protected,
            refs: p.refs.clone(),
        })
    }
    pub fn json(&self) -> Json {
        json!({"read":self.read,"write":self.write})
    }
}
impl Context {
    pub fn resolve(&self, name: &str, write: bool) -> Result<PathBuf> {
        let path = Path::new(name);
        if !write && path.starts_with(".spill") {
            return beneath(&self.spill_root()?, path);
        }
        ensure!(
            !path.components().any(|p| matches!(p, Component::ParentDir)) && !name.contains('\0'),
            "Path escapes workspace"
        );
        let p = if path.is_absolute() {
            path.to_owned()
        } else if let Ok(rest) = path.strip_prefix("shared") {
            self.shared.join(rest)
        } else {
            self.cwd.join(path)
        };
        let dirs = if write {
            &self.grants.write
        } else {
            &self.grants.read
        };
        let root = dirs
            .iter()
            .filter(|d| p.starts_with(d))
            .max_by_key(|d| d.as_os_str().len())
            .context("Path outside allowed directories")?;
        ensure!(
            !root.is_symlink() && root.canonicalize()? == *root,
            "Workspace root changed"
        );
        let file = beneath(root, p.strip_prefix(root)?)?;
        if write {
            ensure!(
                !self
                    .grants
                    .protected
                    .iter()
                    .chain(&self.grants.refs)
                    .any(|d| file.starts_with(d)),
                "Protected or reference file"
            );
            ensure!(
                !file
                    .strip_prefix(root)?
                    .components()
                    .any(|c| c.as_os_str() == ".git"),
                "Git metadata is read-only"
            );
            if self.shared != self.p.shared && !file.starts_with(&self.shared) {
                ensure!(
                    !file.starts_with(&self.p.shared)
                        && !file.starts_with(self.p.root.join("worktrees")),
                    "Use shared/ inside this task's worktree"
                );
            }
        }
        Ok(file)
    }
    pub fn display(&self, path: &Path) -> String {
        let name = if let Ok(rel) = path.strip_prefix(&self.shared) {
            Path::new("shared").join(rel)
        } else {
            path.strip_prefix(&self.cwd).unwrap_or(path).to_path_buf()
        };
        name.to_string_lossy()
            .replace(std::path::MAIN_SEPARATOR, "/")
    }
    pub(super) fn read(&mut self, a: &Json) -> Result<String> {
        let file = self.resolve(string(&a["path"]), false)?;
        let buf = read_limited(&file, FILE_LIMIT)?;
        self.stamps.insert(file, sha(&buf));
        let text = String::from_utf8_lossy(&buf);
        let offset = number(&a["offset"]) as usize;
        let limit = match number(&a["limit"]) {
            0 => usize::MAX,
            n => n as usize,
        };
        let mut rows = text
            .lines()
            .enumerate()
            .skip(offset)
            .take(limit)
            .map(|(i, s)| format!("{:>5}\t{s}", i + 1))
            .collect::<Vec<_>>()
            .join("\n");
        if rows.is_empty() {
            rows = "(empty file)".into();
        }
        Ok(rows)
    }
    pub(super) fn write(&mut self, a: &Json, edit: bool) -> Result<String> {
        let path = self.resolve(string(&a["path"]), true)?;
        let _guard = lock(
            &self
                .p
                .config
                .home
                .join("locks")
                .join(format!("{}.lock", sha(path.as_os_str().as_encoded_bytes()))),
        )?;
        let old = if path.exists() {
            Some(read_limited(&path, FILE_LIMIT)?)
        } else {
            None
        };
        if let Some(before) = self.stamps.get(&path) {
            ensure!(
                old.as_ref().is_some_and(|v| sha(v) == *before),
                "File changed on disk, read_file again before changing it"
            );
        }
        let new = if edit {
            replace(
                std::str::from_utf8(old.as_ref().context("No such file")?)?,
                string(&a["old"]),
                string(&a["new"]),
            )?
        } else {
            string(&a["content"]).to_owned()
        };
        ensure!(new.len() <= FILE_LIMIT, "File too large");
        atomic(&path, &new)?;
        self.stamps.insert(path.clone(), sha(&new));
        let display = self.display(&path);
        self.edited.push(display.clone());
        self.p.log.emit(if edit{"file/edited"}else{"file/written"},json!({"actor":self.actor(),"path":display,"bytes":new.len(),"task_id":self.task["id"]}))?;
        let error = match path.extension().and_then(|s| s.to_str()) {
            Some("json") => serde_json::from_str::<Json>(&new)
                .err()
                .map(|e| e.to_string()),
            Some("yaml" | "yml") => serde_yaml_ng::from_str::<Json>(&new)
                .err()
                .map(|e| e.to_string()),
            _ => None,
        };
        Ok(format!(
            "wrote {} bytes to {display}{}",
            new.len(),
            error.map_or_else(String::new, |e| format!("\nDiagnostics: {e}"))
        ))
    }
    pub(super) fn list(&self, a: &Json) -> Result<String> {
        let root = self.resolve(a["path"].as_str().unwrap_or("."), false)?;
        ensure!(root.is_dir(), "Not a directory");
        let depth = a["depth"].as_u64().unwrap_or(3).clamp(1, 24) as usize;
        let mut rows = vec![];
        for entry in walkdir::WalkDir::new(&root)
            .min_depth(1)
            .max_depth(depth)
            .sort_by_file_name()
            .into_iter()
            .filter_entry(|e| e.depth() == 0 || !e.file_name().to_string_lossy().starts_with('.'))
        {
            let file = entry?;
            if file.file_type().is_symlink() {
                continue;
            }
            let rel = file
                .path()
                .strip_prefix(&root)?
                .to_string_lossy()
                .replace(std::path::MAIN_SEPARATOR, "/");
            rows.push(if file.file_type().is_dir() {
                format!("{rel}/")
            } else {
                format!("{rel}  ({} B)", file.metadata()?.len())
            });
            if rows.len() == 500 {
                rows.push("…truncated".into());
                break;
            }
        }
        Ok(if rows.is_empty() {
            "(empty)".into()
        } else {
            rows.join("\n")
        })
    }
    pub(super) fn search(&self, a: &Json) -> Result<String> {
        let path = a["path"].as_str().unwrap_or(".");
        let root = self.resolve(path, false)?;
        let query = string(&a["query"]);
        let hits = crate::retrieval::search(
            &self.p.config,
            &root,
            query,
            a["kind"].as_str().unwrap_or("code"),
            a["top"].as_u64().unwrap_or(8) as usize,
        )?;
        let how = hits.first().map_or("", |h| string(&h["how"]));
        self.p.log.emit("search/query",json!({"query":clip(query,300),"actor":self.actor(),"hits":hits.len(),"path":path,"how":how,"task_id":self.task["id"]}))?;
        if hits.is_empty() {
            return Ok("nothing found".into());
        }
        let rows = hits
            .iter()
            .map(|h| {
                format!(
                    "{}:{}-{}\n{}",
                    self.display(&root.join(string(&h["path"]))),
                    h["start"],
                    h["end"],
                    clip(string(&h["text"]), 700)
                )
            })
            .collect::<Vec<_>>();
        Ok(format!(
            "{} matches, {how}:\n\n{}",
            hits.len(),
            rows.join("\n\n---\n")
        ))
    }
}
fn similarity(a: &str, b: &str) -> f64 {
    if a == b {
        return 1.0;
    }
    if a.len().max(b.len()) > 1024 {
        return 0.;
    }
    let b = b.chars().collect::<Vec<_>>();
    let mut row = (0..=b.len()).collect::<Vec<_>>();
    for (i, ca) in a.chars().enumerate() {
        let mut prev = row[0];
        row[0] = i + 1;
        for (j, &cb) in b.iter().enumerate() {
            let v = (prev + usize::from(ca != cb))
                .min(row[j] + 1)
                .min(row[j + 1] + 1);
            prev = row[j + 1];
            row[j + 1] = v;
        }
    }
    1. - row[b.len()] as f64 / a.chars().count().max(b.len()) as f64
}
fn replace(text: &str, old: &str, new: &str) -> Result<String> {
    ensure!(!old.is_empty(), "Old text cannot be empty");
    let n = text.matches(old).count();
    ensure!(n < 2, "Old text matches {n} times, provide more context");
    if n == 1 {
        return Ok(text.replacen(old, new, 1));
    }
    let lines = text.split_inclusive('\n').collect::<Vec<_>>();
    let query = old.lines().map(str::trim).collect::<Vec<_>>();
    ensure!(
        !old.trim().is_empty() && query.len() <= 2048 && lines.len() <= 200_000,
        "No exact match"
    );
    let bare = lines.iter().map(|s| s.trim()).collect::<Vec<_>>();
    let mut matches = bare
        .windows(query.len())
        .enumerate()
        .filter_map(|(i, w)| (w == query).then_some((i, i + query.len() - 1)))
        .take(2)
        .collect::<Vec<_>>();
    if matches.is_empty() && query.len() >= 3 {
        for (i, &first) in bare
            .iter()
            .enumerate()
            .filter(|(_, s)| **s == query[0])
            .take(128)
        {
            if first != query[0] || i + 2 >= bare.len() {
                continue;
            }
            let Some(j) = (i + 2..bare.len().min(i + 2 * query.len() + 1))
                .find(|&j| bare[j] == *query.last().unwrap())
            else {
                continue;
            };
            let mid = &query[1..query.len() - 1];
            let got = &bare[i + 1..j];
            let score = mid
                .iter()
                .zip(got)
                .map(|(a, b)| similarity(a, b))
                .sum::<f64>()
                / mid.len().max(got.len()) as f64;
            if score >= 0.65 {
                matches.push((i, j));
            }
            if matches.len() > 1 {
                break;
            }
        }
    }
    ensure!(
        matches.len() == 1,
        "No unique match for old text, read_file and include surrounding lines"
    );
    let (i, j) = matches[0];
    let start: usize = lines[..i].iter().map(|s| s.len()).sum();
    let mut end = lines[..=j].iter().map(|s| s.len()).sum::<usize>();
    if !old.ends_with('\n') {
        end -= lines[j].len() - lines[j].trim_end_matches(['\n', '\r']).len();
    }
    Ok(format!("{}{new}{}", &text[..start], &text[end..]))
}
#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn exact_trimmed_and_anchored_edits() {
        assert_eq!(replace("abc xyz", "abc", "ю").unwrap(), "ю xyz");
        assert_eq!(
            replace("abc\n  xyz \n", " xyz", "123").unwrap(),
            "abc\n 123 \n"
        );
        assert_eq!(
            replace("abc\n  xyz \n", "xyz\t", "123").unwrap(),
            "abc\n123\n"
        );
        assert_eq!(
            replace("abc\r\n  xyz \r\n", "xyz", "123").unwrap(),
            "abc\r\n  123 \r\n"
        );
        assert_eq!(
            replace("abc\n  example!\nend", "abc\nexample\nend", "changed").unwrap(),
            "changed"
        );
        for (s, o) in [("  a\n a", "a "), ("aa aa", "aa"), ("b", "c"), ("", "")] {
            assert!(replace(s, o, "x").is_err());
        }
    }
}
