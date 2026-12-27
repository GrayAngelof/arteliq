//! Stable local project layout, process ownership and worker memory.
use crate::{Json, Result, board::Board, config::Config, events::Log, util::*};
use anyhow::{Context, ensure};
use serde::{Deserialize, Serialize};
use serde_json::json;
use std::{
    env,
    fs::{self, File},
    io,
    path::{Path, PathBuf},
};

#[derive(Clone, Debug, Serialize, Deserialize, Default)]
#[serde(default)]
pub struct Persona {
    pub name: String,
    pub role: String,
    pub soul: String,
    pub rules: Vec<String>,
    pub skills: Vec<String>,
    pub model: Option<String>,
    pub effort: Option<String>,
}

#[derive(Clone, Debug)]
pub struct Project {
    pub config: Config,
    pub slug: String,
    pub root: PathBuf,
    pub shared: PathBuf,
    pub refs: Vec<PathBuf>,
    pub board: Board,
    pub log: Log,
}
#[derive(Default)]
pub struct Create<'a> {
    pub name: Option<&'a str>,
    pub workdir: Option<&'a Path>,
    pub seed: Option<&'a Path>,
    pub refs: &'a [PathBuf],
}
fn owner_data(root: &Path) -> Json {
    read_json(&root.join(".run.json"))
        .ok()
        .filter(|v| v.is_object())
        .unwrap_or_else(|| json!({"pid":null}))
}
pub fn owner(root: &Path) -> Result<Option<Json>> {
    if !root.join("project.json").is_file() {
        return Ok(None);
    }
    let _gate = lock(&root.join(".run.gate"))?;
    let guard = try_lock(&root.join(".run.lock"))?;
    Ok(guard.is_none().then(|| owner_data(root)))
}
/// Kernel ownership is determined by the OS lock, never by an untrusted PID.
#[derive(Debug)]
pub struct Ownership {
    root: PathBuf,
    handle: Option<FileLock>,
}
impl Drop for Ownership {
    fn drop(&mut self) {
        if let Ok(_gate) = lock(&self.root.join(".run.gate")) {
            let _ = fs::remove_file(self.root.join(".run.json"));
            drop(self.handle.take());
        }
    }
}
pub fn list(cfg: &Config) -> Result<Vec<Json>> {
    let dir = cfg.projects();
    if !dir.exists() {
        return Ok(vec![]);
    }
    let mut out = Vec::new();
    for d in fs::read_dir(&dir)? {
        let d = d?;
        if !d.file_type()?.is_dir() {
            continue;
        }
        let p = d.path().join("project.json");
        if !p.is_file() || p.is_symlink() {
            continue;
        }
        let mut row = json!({"slug":d.file_name().to_string_lossy()});
        match read_json(&p) {
            Ok(data) => {
                for k in ["name", "goal", "usage", "created_at", "status"] {
                    row[k] = data[k].clone();
                }
            }
            Err(_) => {
                row["name"] = row["slug"].clone();
                row["status"] = json!("invalid");
            }
        }
        out.push((d.metadata()?.modified().ok(), row));
    }
    out.sort_by_key(|(mtime, _)| std::cmp::Reverse(*mtime));
    Ok(out.into_iter().map(|(_, v)| v).collect())
}
impl Project {
    pub fn create(cfg: &Config, goal: &str, options: Create<'_>) -> Result<Self> {
        Self::create_at(cfg, cfg.projects(), goal, options)
    }
    /// Keep auxiliary agent jobs out of the owner's project portfolio.
    pub fn auxiliary(cfg: &Config, service: &str, goal: &str, options: Create<'_>) -> Result<Self> {
        ensure!(
            component(service) && service != "projects",
            "Invalid service name"
        );
        let base = beneath(&cfg.home, format!("{service}/projects"))?;
        Self::create_at(cfg, base, goal, options)
    }
    fn create_at(cfg: &Config, base: PathBuf, goal: &str, options: Create<'_>) -> Result<Self> {
        ensure!(!goal.trim().is_empty(), "The goal is empty");
        ensure!(
            options.workdir.is_none() || options.seed.is_none(),
            "Supply a workdir or a seed"
        );
        let mut m = json!({"goal":goal,"name":options.name.unwrap_or_else(||clip(goal,80)),"status":"planning",
            "created_at":now(),"usage":{"input_tokens":0,"output_tokens":0,"cached":0,"requests":0},"audit_rounds":0,"root_task":null});
        if let Some(w) = options.workdir {
            fs::create_dir_all(w)?;
            m["workdir"] = json!(w.canonicalize()?);
        }
        if !options.refs.is_empty() {
            let refs = options
                .refs
                .iter()
                .map(|p| p.canonicalize())
                .collect::<io::Result<Vec<_>>>()?;
            ensure!(
                refs.iter().all(|p| p.is_dir()),
                "Each reference must be a directory"
            );
            m["refs"] = json!(refs);
        }
        private_dir(&base)?;
        let stem = slug(options.name.unwrap_or(goal), 40);
        let mut root = base.join(&stem);
        let mut i = 1;
        loop {
            match fs::create_dir(&root) {
                Ok(()) => break,
                Err(e) if e.kind() == io::ErrorKind::AlreadyExists => {
                    i += 1;
                    root = base.join(format!("{stem}-{i}"));
                }
                Err(e) => return Err(e.into()),
            }
        }
        let start = || -> Result<Project> {
            if let Some(seed) = options.seed {
                copy_tree(seed, &root.join("shared"))?;
            }
            write_json(&root.join("project.json"), &m)?;
            let p = Self::at(cfg, &root)?;
            p.log.emit("project/created",json!({"slug":p.slug,"goal":goal,"refs":p.refs,"workdir":m["workdir"],"seeded":options.seed.is_some()}))?;
            Ok(p)
        };
        let res = start();
        if res.is_err() {
            let _ = fs::remove_dir_all(root);
        }
        res
    }
    pub fn open(cfg: &Config, slug: &str) -> Result<Self> {
        ensure!(component(slug), "Expected a project name");
        Self::at(cfg, &beneath(&cfg.projects(), slug)?)
    }
    pub fn at(cfg: &Config, dir: &Path) -> Result<Self> {
        ensure!(
            dir.is_dir() && !dir.is_symlink(),
            "No such project: {}",
            dir.display()
        );
        let root = dir.canonicalize()?;
        let slug = root
            .file_name()
            .context("Missing project slug")?
            .to_string_lossy()
            .into_owned();
        let meta = read_json(&beneath(&root, "project.json")?)?;
        ensure!(meta["goal"].is_string(), "Invalid project metadata");
        let shared = match meta["workdir"].as_str() {
            Some(s) if !s.is_empty() => {
                let path = PathBuf::from(s);
                ensure!(
                    path.is_absolute() && path.is_dir(),
                    "External workdir unavailable: {s}"
                );
                path.canonicalize()?
            }
            _ => beneath(&root, "shared")?,
        };
        for dir in [
            &shared,
            &beneath(&root, "workers")?,
            &beneath(&root, "harness/snapshots")?,
        ] {
            fs::create_dir_all(dir)?;
        }
        let refs = strings(&meta["refs"])
            .into_iter()
            .map(PathBuf::from)
            .collect();
        let log = Log::new(beneath(&root, "events.jsonl")?);
        let board = Board::open(&beneath(&root, "board.db")?, log.clone())?;
        Ok(Self {
            config: cfg.clone(),
            slug,
            root,
            shared,
            refs,
            log,
            board,
        })
    }
    pub fn claim(&self, kind: &str) -> Result<Ownership> {
        let _gate = lock(&self.root.join(".run.gate"))?;
        let handle = try_lock(&self.root.join(".run.lock"))?.with_context(|| {
            format!(
                "Проект уже выполняется в другом процессе (pid {})",
                owner_data(&self.root)["pid"]
            )
        })?;
        let host = env::var("HOSTNAME")
            .or_else(|_| env::var("COMPUTERNAME"))
            .unwrap_or_default();
        let data = json!({"pid":std::process::id(),"kind":kind,"host":host,"started_at":now(),"argv":format!("arteliq {kind}")});
        write_json(&self.root.join(".run.json"), &data)?;
        Ok(Ownership {
            root: self.root.clone(),
            handle: Some(handle),
        })
    }
    pub fn meta(&self) -> Result<Json> {
        read_json(&self.root.join("project.json"))
    }
    pub fn goal(&self) -> Result<String> {
        Ok(string(&self.meta()?["goal"]).to_owned())
    }
    pub fn modify<T>(&self, edit: impl FnOnce(&mut Json) -> Result<T>) -> Result<T> {
        let _guard = lock(&self.root.join(".project.lock"))?;
        let mut data = self.meta()?;
        let out = edit(&mut data)?;
        write_json(&self.root.join("project.json"), &data)?;
        Ok(out)
    }
    pub fn set(&self, fields: Json) -> Result<Json> {
        let patch = fields.as_object().context("Invalid metadata patch")?;
        let meta = self.modify(|m| {
            let obj = m.as_object_mut().context("Invalid project metadata")?;
            obj.extend(patch.clone());
            Ok(m.clone())
        })?;
        if let Some(s) = fields.get("status") {
            self.log.emit("project/status", json!({"status":s}))?;
        }
        Ok(meta)
    }
    pub fn charge(&self, usage: &Json) -> Result<Json> {
        self.modify(|m| {
            let u = &mut m["usage"];
            for k in ["input_tokens", "output_tokens", "cached", "requests"] {
                let add = if k == "requests" {
                    usage[k].as_u64().unwrap_or(1)
                } else {
                    number(&usage[k])
                };
                u[k] = json!(number(&u[k]).checked_add(add).context("Usage overflow")?);
            }
            let cost = u["cost_usd"].as_f64().unwrap_or_default()
                + usage["cost_usd"].as_f64().unwrap_or_default();
            ensure!(cost.is_finite() && cost >= 0.0, "Invalid cost");
            u["cost_usd"] = json!((cost * 1e6).round() / 1e6);
            Ok(u.clone())
        })
    }
    pub fn worker(&self, name: &str) -> PathBuf {
        self.root.join("workers").join(slug(name, 32))
    }
    pub fn hire(&self, p: &Persona) -> Result<()> {
        ensure!(!p.name.trim().is_empty(), "Worker needs a name");
        let dir = beneath(&self.root.join("workers"), slug(&p.name, 32))?;
        fs::create_dir_all(beneath(&dir, "workspace")?)?;
        let identity = json!({"name":p.name,"role":p.role,"model":p.model,"effort":p.effort,"skills":p.skills});
        let old = dir.join("IDENTITY.md");
        if old.is_file() {
            let prev: Json = serde_yaml_ng::from_slice(&fs::read(&old)?)?;
            ensure!(prev["name"] == p.name, "Duplicate worker slug");
        }
        atomic(&old, serde_yaml_ng::to_string(&identity)?)?;
        let soul = if p.soul.trim().is_empty() {
            "A careful, relentless professional."
        } else {
            p.soul.trim()
        };
        atomic(
            &dir.join("SOUL.md"),
            format!(
                "# SOUL — {}\n\n{soul}\n\n## Core truths\n- Finish the work and show evidence.\n- Read, search, try and measure before declaring a blocker.\n- Report only verified results.\n- Keep MEMORY.md current.\n",
                p.name
            ),
        )?;
        let rules = p
            .rules
            .iter()
            .map(|r| format!("- {r}\n"))
            .collect::<String>();
        atomic(&dir.join("RULES.md"), format!("# RULES\n\n{rules}"))?;
        if !dir.join("MEMORY.md").exists() {
            atomic(&dir.join("MEMORY.md"), "# MEMORY\n\n")?;
        }
        self.log.emit("worker/hired",json!({"worker":p.name,"role":p.role,"soul":p.soul,"rules":p.rules,"skills":p.skills,"model":p.model}))?;
        Ok(())
    }
    pub fn worker_files(&self, name: &str) -> Result<Json> {
        let mut data = json!({});
        let dir = beneath(&self.root.join("workers"), slug(name, 32))?;
        for k in ["SOUL.md", "IDENTITY.md", "RULES.md", "MEMORY.md"] {
            let p = beneath(&dir, k)?;
            if p.is_file() {
                data[k] = json!(fs::read_to_string(p)?);
            }
        }
        Ok(data)
    }
    pub fn persona(&self, name: &str) -> Result<Option<Persona>> {
        let files = self.worker_files(name)?;
        let Some(id) = files["IDENTITY.md"].as_str() else {
            return Ok(None);
        };
        let mut p: Persona = serde_yaml_ng::from_str(id)?;
        p.soul = string(&files["SOUL.md"]).to_owned();
        p.rules = string(&files["RULES.md"])
            .lines()
            .filter_map(|l| l.strip_prefix("- ").map(str::to_owned))
            .collect();
        Ok(Some(p))
    }
    pub fn personas(&self) -> Result<Vec<Persona>> {
        let mut out = Vec::new();
        for e in fs::read_dir(self.root.join("workers"))? {
            let e = e?;
            if e.file_type()?.is_dir()
                && let Some(p) = self.persona(&e.file_name().to_string_lossy())?
            {
                out.push(p);
            }
        }
        out.sort_by_key(|p| slug(&p.name, 32));
        Ok(out)
    }
    pub fn notes_path(&self) -> PathBuf {
        self.root.join("harness/prompt_notes.md")
    }
    pub fn notes(&self) -> String {
        fs::read_to_string(self.notes_path()).unwrap_or_default()
    }
}

pub fn instructions(dir: &Path, max_bytes: usize) -> Option<(PathBuf, String)> {
    let d = dir.canonicalize().ok()?;
    let root = d
        .ancestors()
        .find(|p| p.join(".git").exists())
        .unwrap_or(&d);
    for parent in d.ancestors() {
        for name in ["AGENTS.md", "CLAUDE.md", "GEMINI.md", ".clinerules"] {
            let path = beneath(parent, name).ok()?;
            let mut text = String::new();
            let read = |p: &Path| -> Option<String> {
                use std::io::Read;
                let mut buf = Vec::new();
                File::open(p)
                    .ok()?
                    .take(max_bytes as u64 + 4)
                    .read_to_end(&mut buf)
                    .ok()?;
                Some(String::from_utf8_lossy(&buf).into_owned())
            };
            if path.is_file() {
                text = read(&path)?;
            } else if name == ".clinerules" && path.is_dir() {
                let mut entries = fs::read_dir(&path).ok()?.flatten().collect::<Vec<_>>();
                entries.sort_by_key(|e| e.file_name());
                for e in entries {
                    let file = e.file_name().to_string_lossy().into_owned();
                    if !file.starts_with('.') && e.file_type().ok()?.is_file() {
                        if !text.is_empty() {
                            text.push_str("\n\n");
                        }
                        text.push_str(&format!("## {file}\n{}", read(&e.path())?));
                        if text.len() > max_bytes {
                            break;
                        }
                    }
                }
            }
            if !text.trim().is_empty() {
                if text.len() > max_bytes {
                    text = format!(
                        "{}\n[... instructions truncated at the size cap ...]",
                        clip_bytes(&text, max_bytes)
                    );
                }
                return Some((path, text));
            }
        }
        if parent == root {
            break;
        }
    }
    None
}
#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn durable_project() -> Result<()> {
        let t = tempfile::tempdir()?;
        let cfg = Config::at(t.path().to_owned(), None)?;
        let p = Project::create(&cfg, "Тест / №1", Create::default())?;
        let p2 = Project::create(&cfg, "Тест / №1", Create::default())?;
        assert_eq!(p.slug, "тест-1");
        assert_eq!(p2.slug, "тест-1-2");
        let q = Project::open(&cfg, &p.slug)?;
        let g = p.claim("test")?;
        assert!(q.claim("cli").is_err());
        assert_eq!(owner(&q.root)?.unwrap()["kind"], "test");
        drop(g);
        assert!(owner(&q.root)?.is_none());
        let _g = q.claim("cli")?;
        p.set(json!({"custom":{"a":1}}))?;
        let persona = Persona {
            name: "Автор".into(),
            role: "analyst".into(),
            rules: vec!["rule".into()],
            ..Default::default()
        };
        p.hire(&persona)?;
        atomic(&p.worker("Автор").join("MEMORY.md"), "saved")?;
        p.hire(&persona)?;
        assert_eq!(q.worker_files("Автор")?["MEMORY.md"], "saved");
        assert_eq!(q.personas()?[0].rules, vec!["rule"]);
        std::thread::scope(|s| {
            for i in 0..4 {
                let p = if i % 2 == 1 { &p } else { &q };
                s.spawn(move || {
                    for _ in 0..20 {
                        p.charge(&json!({"input_tokens":7,"cached":2,"cost_usd":0.001}))
                            .unwrap();
                    }
                });
            }
        });
        let m = q.meta()?;
        assert_eq!(m["usage"]["input_tokens"], 560);
        assert_eq!(m["usage"]["requests"], 80);
        assert_eq!(m["usage"]["cost_usd"], 0.08);
        assert_eq!(m["custom"]["a"], 1);
        assert_eq!(list(&cfg)?.len(), 2);
        assert!(Project::open(&cfg, "../bad").is_err());
        Ok(())
    }
    #[test]
    fn nearest_instructions() -> Result<()> {
        let t = tempfile::tempdir()?;
        let d = t.path();
        fs::create_dir(d.join("sub"))?;
        fs::write(d.join("AGENTS.md"), "Правила")?;
        assert!(instructions(&d.join("sub"), 16).is_none());
        fs::create_dir(d.join(".git"))?;
        assert_eq!(
            instructions(&d.join("sub"), 3).unwrap().1,
            "П\n[... instructions truncated at the size cap ...]"
        );
        fs::write(d.join("sub/CLAUDE.md"), "x")?;
        assert_eq!(instructions(&d.join("sub"), 100).unwrap().1, "x");
        Ok(())
    }
}
