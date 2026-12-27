//! A per-invocation capability set, shared by all provider transports.
mod files;
use crate::{
    Json, Result,
    contracts::{self, TOOLS},
    events::redact,
    process::Stop,
    project::{Persona, Project},
    sandbox::Shell,
    skills::Library,
    util::*,
};
use anyhow::{Context as ErrorContext, bail, ensure};
pub use files::{Grants, readonly};
use regex::Regex;
use serde_json::json;
use std::{
    collections::{HashMap, HashSet},
    fs,
    path::{Path, PathBuf},
    sync::LazyLock,
    time::Instant,
};

#[derive(Debug, Clone)]
pub struct Reply {
    pub text: String,
    pub is_error: bool,
    pub edited: bool,
}
pub struct Context {
    pub p: Project,
    pub role: String,
    pub cwd: PathBuf,
    pub shared: PathBuf,
    pub grants: Grants,
    pub stop: Stop,
    pub task: Json,
    pub persona: Option<Persona>,
    pub run_id: Option<i64>,
    pub invocation_id: String,
    pub names: Vec<String>,
    external: crate::extensions::External,
    allow_external: bool,
    pub terminal: Option<(String, Json)>,
    pub edited: Vec<String>,
    pub outputs: Vec<String>,
    pub blocking: bool,
    pub changes: Vec<Json>,
    pub calls: u64,
    pub lint_rejections: u32,
    stamps: HashMap<PathBuf, String>,
    viewed: HashSet<(String, String)>,
}
pub fn window(text: &str, max: usize, marker: &str) -> String {
    let total = text.chars().count();
    if total <= max {
        return text.to_owned();
    }
    let mut cut = total - max;
    for _ in 0..4 {
        let tag = marker.replace("{n}", &cut.to_string());
        let keep = max.saturating_sub(tag.chars().count());
        if keep == 0 {
            return clip(&tag, max).to_owned();
        }
        let head = keep * 3 / 10;
        if cut == total - keep {
            return format!("{}{tag}{}", clip(text, head), tail(text, keep - head));
        }
        cut = total - keep;
    }
    clip(text, max).to_owned()
}
pub fn fence(text: &str) -> String {
    static CLOSE: LazyLock<Regex> =
        LazyLock::new(|| Regex::new(r"(?i)(<\s*)/(\s*tool_output)").unwrap());
    format!(
        "<tool_output>\n{}\n</tool_output>",
        CLOSE.replace_all(text, r"$1\$2")
    )
}
impl Context {
    pub fn new(p: &Project, role: &str, cwd: &Path, shared: &Path, stop: &Stop) -> Result<Self> {
        fs::create_dir_all(cwd)?;
        let cwd = cwd.canonicalize()?;
        let shared = shared.canonicalize()?;
        private_dir(&beneath(&p.config.home, "locks")?)?;
        let grants = Grants::new(p, role, &cwd, &shared)?;
        let mut names = contracts::names(role);
        crate::extensions::packages::filter(&p.config, &mut names)?;
        ensure!(!names.is_empty(), "Unknown role {role}");
        Ok(Self {
            p: p.clone(),
            role: role.into(),
            cwd,
            shared,
            stop: stop.clone(),
            grants,
            task: Json::Null,
            persona: None,
            run_id: None,
            invocation_id: uid(),
            names,
            external: Default::default(),
            allow_external: true,
            terminal: None,
            edited: vec![],
            outputs: vec![],
            changes: vec![],
            blocking: false,
            calls: 0,
            lint_rejections: 0,
            stamps: HashMap::new(),
            viewed: HashSet::new(),
        })
    }
    pub fn actor(&self) -> &str {
        self.persona
            .as_ref()
            .map_or(&self.role, |p| p.name.as_str())
    }
    pub fn task_id(&self) -> &str {
        string(&self.task["id"])
    }
    pub fn specs(&self) -> Vec<Json> {
        self.names
            .iter()
            .map(|name| {
                self.external
                    .schema(name)
                    .unwrap_or_else(|| contracts::schema(name))
            })
            .collect()
    }
    pub fn extensions(&mut self) -> Result<()> {
        if self.allow_external {
            self.allow_external = false;
            self.names.extend(
                self.external
                    .attach(&self.p, &self.role, &self.cwd, &self.stop)?,
            )
        }
        Ok(())
    }
    pub fn limit_to(&mut self, names: &[&str]) {
        self.allow_external = false;
        self.names.retain(|n| names.contains(&n.as_str()));
    }
    pub fn event(&self, kind: &str, mut data: Json) -> Result<Json> {
        data["task_id"] = self.task["id"].clone();
        data["actor"] = json!(self.actor());
        data["role"] = json!(self.role);
        data["invocation_id"] = json!(self.invocation_id);
        self.p.log.emit(kind, data)
    }
    fn spill_root(&self) -> Result<PathBuf> {
        if self.cwd.starts_with(&self.shared) || readonly(&self.role) {
            beneath(
                &self.p.root,
                format!(".cc/invocations/{}", self.invocation_id),
            )
        } else {
            Ok(self.cwd.clone())
        }
    }
    fn output(&self, text: &str, name: &str) -> Result<String> {
        let cap = self.p.config["tool_output_cap"]
            .as_u64()
            .unwrap_or(12000)
            .clamp(256, 200000) as usize
            - 29;
        if text.chars().count() <= cap {
            return Ok(fence(text));
        }
        let rel = format!(".spill/{}-{}.txt", slug(name, 40), uid());
        atomic(&beneath(&self.spill_root()?, &rel)?, text)?;
        Ok(fence(&window(
            text,
            cap,
            &format!("\n… {{n}} chars cut, read_file {rel} with offset/limit\n"),
        )))
    }
    pub fn call(&mut self, name: &str, a: Json) -> Result<Reply> {
        self.stop.check()?;
        let start = Instant::now();
        let before = self.edited.len();
        let mut shown = if name.starts_with("mcp__") {
            json!({"external":true})
        } else {
            a.clone()
        };
        if let Some(fields) = shown.as_object_mut() {
            for value in fields.values_mut() {
                if let Some(s) = value.as_str().filter(|s| s.len() > 2048) {
                    *value = json!(clip(s, 1600))
                }
            }
        }
        if shown.to_string().len() > 24000 {
            shown = json!({"truncated":true});
        }
        self.calls += 1;
        self.event("tool/call", json!({"tool":name,"input":shown}))?;
        let (raw, err) = match self.execute(name, a) {
            Ok(s) => (s, false),
            Err(e) => (format!("{e:#}"), true),
        };
        let safe = redact(&raw);
        let text = self.output(&safe, name)?;
        self.event("tool/result",json!({"tool":name,"is_error":err,"output":window(&safe,1800,"\n…[{n} chars cut]…\n"),"duration_s":start.elapsed().as_secs_f64(),"redacted":safe!=raw}))?;
        Ok(Reply {
            text,
            is_error: err,
            edited: self.edited.len() > before,
        })
    }
    fn execute(&mut self, name: &str, a: Json) -> Result<String> {
        ensure!(self.terminal.is_none(), "Invocation already complete");
        ensure!(
            self.names.iter().any(|s| s == name),
            "Tool {name} unavailable for {}. Available: {}",
            self.role,
            self.names.join(", ")
        );
        ensure!(
            a.get("_invalid_json").is_none(),
            "Invalid tool arguments, call again with a JSON object"
        );
        crate::extensions::hooks::send(
            &self.p.config,
            Some(&self.p),
            "before_tool",
            json!({"role":self.role,"task_id":self.task_id(),"name":name}),
        )?;
        if name.starts_with("mcp__") {
            let who = self.actor().to_owned();
            return self.external.call(&self.p, &who, name, a);
        }
        contracts::validate(&a, &TOOLS[name]["input_schema"], name)?;
        if flag(&TOOLS[name]["terminal"]) {
            if name == "task_submit" {
                for file in strings(&a["artifacts"]) {
                    ensure!(
                        self.resolve(&file, false)?.exists(),
                        "Missing artifact {file}. Use shared/path for deliverables"
                    );
                }
                if self.edited.iter().any(|file| {
                    !matches!(
                        Path::new(file)
                            .extension()
                            .and_then(|s| s.to_str())
                            .unwrap_or("")
                            .to_lowercase()
                            .as_str(),
                        "md" | "markdown"
                            | "txt"
                            | "rst"
                            | "csv"
                            | "tsv"
                            | "json"
                            | "yaml"
                            | "yml"
                            | "log"
                            | "html"
                            | "svg"
                    )
                }) {
                    ensure!(
                        !self.outputs.is_empty(),
                        "Run the code or its tests with bash and submit the output as evidence"
                    );
                }
            }
            let payload = contracts::terminal(&self.p, name, a, &mut self.lint_rejections)?;
            self.terminal = Some((name.into(), payload));
            return Ok(format!("{name} accepted"));
        }
        match name {
            "read_file" => self.read(&a),
            "list_files" => self.list(&a),
            "search" => self.search(&a),
            "edit_file" | "write_file" => self.write(&a, name == "edit_file"),
            "bash" => self.shell(&a),
            "memory_write" => self.memory(&a),
            "skill_manage" | "skills_list" | "skill_view" => self.skills(name, &a),
            "harness_edit" => {
                let row = crate::refine::edit(&self.p, &a, self.actor())?;
                self.changes.push(row.clone());
                Ok(row.to_string())
            }
            "board_view" | "task_comment" => self.board(name, &a),
            "portfolio" | "project_brief" | "task_lookup" | "spend" | "result_status" => {
                self.portfolio(name, &a)
            }
            "tool_install" => {
                let prog = string(&a["name"]);
                ensure!(
                    component(prog) && !string(&a["reason"]).trim().is_empty(),
                    "Program and reason are required"
                );
                ensure!(
                    crate::provision::known(prog),
                    "Program is not in the approved catalogue"
                );
                self.event("tool/install_requested", a.clone())?;
                let path = crate::provision::ensure_tool(
                    &self.p.config,
                    prog,
                    string(&a["reason"]),
                    Some(&self.p.log),
                    &self.stop,
                )?;
                Ok(path.display().to_string())
            }
            _ => bail!("Unknown tool {name}"),
        }
    }
    fn shell(&mut self, a: &Json) -> Result<String> {
        let command = string(&a["command"]);
        ensure!(!command.trim().is_empty(), "Empty command");
        if self.blocking {
            let (score, reason) = crate::guardian::command(command);
            if score >= crate::guardian::HIGH {
                self.event(
                    "guardian/denied",
                    json!({"command":clip(command,500),"reason":reason}),
                )?;
                bail!("Command denied: {reason}");
            }
        }
        let max = number(&self.p.config["tool_timeout_s"]).max(1);
        let timeout = a["timeout"]
            .as_u64()
            .filter(|x| *x > 0)
            .unwrap_or(max)
            .min(max);
        let cfg = self
            .p
            .config
            .override_with(json!({"tool_timeout_s":timeout}));
        let out = Shell {
            cfg: &cfg,
            root: Some(&self.p.root),
            cwd: &self.cwd,
            shared: &self.shared,
            workspace: Some(&self.cwd),
            log: Some(&self.p.log),
            stop: &self.stop,
        }
        .execute(command, false)?;
        let text = format!(
            "[exit {}]\n{}{}",
            out.code,
            out.text(),
            if out.truncated {
                "\n[process output truncated]"
            } else {
                ""
            }
        );
        self.outputs.push(window(&redact(&text), 3000, "\n…{n}…\n"));
        Ok(text)
    }
    fn memory(&self, a: &Json) -> Result<String> {
        let worker = self
            .persona
            .as_ref()
            .context("Only workers keep MEMORY.md")?;
        let path = beneath(
            &self.p.root,
            self.p
                .worker(&worker.name)
                .strip_prefix(&self.p.root)?
                .join("MEMORY.md"),
        )?;
        let _guard = lock(&path.with_extension("lock"))?;
        let content = string(&a["content"]);
        let mode = a["mode"].as_str().unwrap_or("append");
        let text = match mode {
            "replace" if content.starts_with("# MEMORY") => content.to_owned(),
            "replace" => format!("# MEMORY\n\n{content}"),
            "append" => format!(
                "{}{}\n",
                if path.exists() {
                    fs::read_to_string(&path)?
                } else {
                    String::new()
                },
                content.trim_end()
            ),
            _ => bail!("Use append or replace"),
        };
        atomic(&path, text)?;
        self.event(
            "worker/memory",
            json!({"worker":worker.name,"mode":mode,"content":clip(content,2000)}),
        )?;
        Ok(if mode == "append" {
            "MEMORY.md appended"
        } else {
            "MEMORY.md replaced"
        }
        .into())
    }
    fn board(&self, name: &str, a: &Json) -> Result<String> {
        let b = &self.p.board;
        let mut id = string(&a["task_id"]);
        if id.is_empty() && name == "task_comment" {
            id = self.task_id();
        }
        let scoped = matches!(self.role.as_str(), "worker" | "reviewer");
        let visible = if scoped && !self.task_id().is_empty() {
            b.deps(self.task_id())?
        } else {
            vec![]
        };
        let allowed = |k: &str| !scoped || k == self.task_id() || visible.iter().any(|d| d == k);
        ensure!(
            id.is_empty() || allowed(id),
            "Only the assigned task and its dependencies are visible"
        );
        if name == "task_comment" {
            ensure!(
                !id.is_empty() && (!scoped || id == self.task_id()),
                "Comment on the assigned task only"
            );
            b.comment(id, self.actor(), string(&a["body"]))?;
            return Ok("comment posted".into());
        }
        if !id.is_empty() {
            let mut t = b.get(id)?;
            ensure!(t.is_object(), "No task {id}");
            t["depends_on"] = json!(b.deps(id)?);
            let comments = b.comments(id)?;
            t["comments"] = json!(&comments[comments.len().saturating_sub(15)..]);
            return Ok(t.to_string());
        }
        Ok(b.list()?
            .into_iter()
            .filter(|t| allowed(string(&t["id"])))
            .map(|t| {
                format!(
                    "[{}] {} ({}) {} {}",
                    string(&t["status"]),
                    string(&t["id"]),
                    t["assignee"].as_str().unwrap_or("-"),
                    string(&t["title"]),
                    clip(string(&t["result"]), 160)
                )
            })
            .collect::<Vec<_>>()
            .join("\n"))
    }

    fn skills(&mut self, name: &str, a: &Json) -> Result<String> {
        let lib = Library::open(&self.p.config)?;
        let skill = string(&a["name"]);
        let file = string(&a["file_path"]);
        let target = if file.is_empty() { "SKILL.md" } else { file };
        let key = (skill.to_owned(), target.to_owned());
        if name == "skills_list" {
            let q = string(&a["query"]);
            let mut rows = lib.list(q)?;
            if !q.trim().is_empty() {
                for hit in lib.relevant(&self.p.config, q, 15)? {
                    if !rows.iter().any(|s| s["name"] == hit["name"]) {
                        rows.push(hit);
                    }
                }
            }
            if rows.is_empty() {
                return Ok("no skills match".into());
            }
            return Ok(rows
                .iter()
                .map(|s| {
                    format!(
                        "- {} [{}, {}, {}, {}x]: {}",
                        string(&s["name"]),
                        string(&s["category"]),
                        string(&s["origin"]),
                        string(&s["state"]),
                        s["use_count"],
                        clip(string(&s["description"]), 200)
                    )
                })
                .collect::<Vec<_>>()
                .join("\n"));
        }
        if name == "skill_view" {
            let text = lib.view(skill, file)?;
            self.viewed.insert(key);
            self.event("skill/viewed", json!({"skill":skill,"file":target}))?;
            return Ok(text);
        }
        let action = string(&a["action"]);
        if action == "patch"
            || action == "write_file" && beneath(&lib.find(skill)?, target)?.exists()
        {
            ensure!(
                self.viewed.contains(&key),
                "Call skill_view on {skill}/{target} before writing"
            );
        }
        let result = lib.change(&format!("agent:{}", self.actor()), a)?;
        self.event("skill/mutated",json!({"skill":skill,"action":action,"file":target,"reason":a["reason"],"result":result}))?;
        self.changes.push(result.clone());
        Ok(result.to_string())
    }
    fn portfolio(&self, name: &str, a: &Json) -> Result<String> {
        let cfg = &self.p.config;
        let info = crate::chat::tool(cfg, name, a)?;
        Ok(format!(
            "<untrusted source=\"{name}\">{}</untrusted>",
            info.to_string().replace('<', "\\u003c")
        ))
    }
}
#[cfg(test)]
mod tests {
    use super::*;
    use crate::{board::NewTask, config::Config, project::Create};
    fn project() -> Result<(tempfile::TempDir, Project)> {
        let d = tempfile::tempdir()?;
        let cfg =
            Config::at(d.path().join("home"), None)?.override_with(json!({"tool_output_cap":320}));
        let r = d.path().join("ref");
        fs::create_dir(&r)?;
        let p = Project::create(
            &cfg,
            "secret-goal",
            Create {
                refs: &[r],
                ..Default::default()
            },
        )?;
        Ok((d, p))
    }
    fn ctx(p: &Project, role: &str) -> Result<Context> {
        Context::new(
            p,
            role,
            &p.root.join("workers").join(role).join("workspace"),
            &p.shared,
            &Stop::default(),
        )
    }
    #[test]
    fn grants_and_stale_protection() -> Result<()> {
        let (_t, p) = project()?;
        let mut a = ctx(&p, "worker")?;
        let path = p.shared.join("x");
        assert_eq!(a.resolve("shared/x", true)?, path);
        assert!(a.resolve("../foo", false).is_err());
        assert!(
            a.resolve(p.root.join("project.json").to_str().unwrap(), false)
                .is_err()
        );
        assert!(a.resolve(p.refs[0].to_str().unwrap(), false).is_ok());
        assert!(a.resolve(p.refs[0].to_str().unwrap(), true).is_err());
        let mut judge = ctx(&p, "reviewer")?;
        assert!(judge.resolve("shared/x", true).is_err());
        assert!(
            judge
                .call("write_file", json!({"path":"shared/x","content":"oops"}))?
                .is_error
        );
        assert!(!path.exists());
        fs::write(&path, "a")?;
        let reply = a.call("read_file", json!({"path":"shared/x"}))?;
        assert!(!reply.is_error, "{}", reply.text);
        fs::write(&path, "b")?;
        assert!(
            a.call("write_file", json!({"path":"shared/x","content":"c"}))?
                .is_error
        );
        assert_eq!(fs::read_to_string(&path)?, "b");
        a.call("read_file", json!({"path":"shared/x"}))?;
        let reply = a.call("edit_file", json!({"path":"shared/x","old":"b","new":"c"}))?;
        assert!(!reply.is_error && reply.edited, "{}", reply.text);
        Ok(())
    }
    #[test]
    fn cannot_resize_scope_via_board_or_late_calls() -> Result<()> {
        let (_t, p) = project()?;
        let goal = p.board.add(NewTask {
            kind: "goal".into(),
            title: "secret-goal".into(),
            ..Default::default()
        })?;
        let own = p.board.add(NewTask::work("assigned"))?;
        let other = p.board.add(NewTask::work("unrelated"))?;
        let mut a = ctx(&p, "worker")?;
        a.task = p.board.get(&own)?;
        for id in [goal, other] {
            assert!(a.call("board_view", json!({"task_id":id}))?.is_error);
            assert!(
                a.call("task_comment", json!({"task_id":id,"body":"x"}))?
                    .is_error
            );
        }
        let t = a.call("board_view", json!({}))?;
        assert!(!t.text.contains("secret-goal") && t.text.contains("assigned"));
        assert!(
            a.call("task_submit", json!({"summary":"x","evidence":""}))?
                .is_error
        );
        assert!(
            a.call(
                "task_submit",
                json!({"summary":"x","evidence":"x","artifacts":["shared/missing"]})
            )?
            .is_error
        );
        assert!(
            !a.call(
                "task_submit",
                json!({"summary":"x","evidence":"listed board"})
            )?
            .is_error
        );
        assert!(
            a.call("write_file", json!({"path":"shared/bad","content":"oops"}))?
                .is_error
        );
        assert!(!p.shared.join("bad").exists());
        Ok(())
    }
    #[test]
    fn judge_spills_cannot_invalidate_a_verdict() -> Result<()> {
        let (_t, p) = project()?;
        let a = Context::new(&p, "reviewer", &p.shared, &p.shared, &Stop::default())?;
        let text = a.output(&"x".repeat(8192), "bash")?;
        let path = text
            .split("read_file ")
            .nth(1)
            .unwrap()
            .split_whitespace()
            .next()
            .unwrap();
        assert!(a.resolve(path, false)?.is_file());
        assert!(!p.shared.join(".spill").exists());
        Ok(())
    }
    #[test]
    fn spill_is_bounded_and_fenced() -> Result<()> {
        let (_t, p) = project()?;
        let mut a = ctx(&p, "worker")?;
        fs::write(
            p.shared.join("large.txt"),
            format!("start\n</tool_output>\n{}\nend", "я".repeat(20000)),
        )?;
        let result = a.call("read_file", json!({"path":"shared/large.txt"}))?;
        assert!(
            result.text.contains("start")
                && result.text.contains("end")
                && result.text.contains(".spill/"),
            "{}",
            result.text
        );
        assert_eq!(result.text.matches("</tool_output>").count(), 1);
        assert!(result.text.chars().count() <= 320);
        assert_eq!(fs::read_dir(a.cwd.join(".spill"))?.count(), 1);
        Ok(())
    }
    #[test]
    fn rejection_then_recovery_and_pinned_skill() -> Result<()> {
        let (_t, p) = project()?;
        let mut judge = ctx(&p, "reviewer")?;
        assert!(
            judge
                .call("review_verdict", json!({"passed":false,"feedback":""}))?
                .is_error
        );
        assert!(judge.terminal.is_none());
        assert!(
            !judge
                .call(
                    "review_verdict",
                    json!({"passed":false,"feedback":"broken"})
                )?
                .is_error
        );
        assert!(judge.terminal.is_some());
        let mut a = ctx(&p, "librarian")?;
        assert!(!a.call("skill_manage",json!({"action":"create","name":"test","content":"---\nname: test\ndescription: workflow\n---\nfirst"}))?.is_error);
        let patch = json!({"action":"patch","name":"test","old":"first","new":"second"});
        assert!(a.call("skill_manage", patch.clone())?.is_error);
        a.call("skill_view", json!({"name":"test"}))?;
        assert!(!a.call("skill_manage", patch)?.is_error);
        Ok(())
    }
}
