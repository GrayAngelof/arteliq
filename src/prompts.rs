//! Each role gets a purpose-specific brief. Untrusted content never becomes
//! another template substitution or a second closing tag.
use crate::{
    Json, Result,
    project::{self, Persona, Project},
    routing,
    skills::Library,
    tools::window,
    util::*,
};
use regex::{Captures, Regex};
use serde_json::json;
use std::{
    collections::{BTreeSet, HashMap},
    path::Path,
    sync::LazyLock,
};
pub const INTAKE: &str = include_str!("../data/prompts/intake.md");
pub const PLANNER: &str = include_str!("../data/prompts/planner.md");
pub const REVIEWER: &str = include_str!("../data/prompts/reviewer.md");
pub const MANAGER: &str = include_str!("../data/prompts/manager.md");
pub const AUDITOR: &str = include_str!("../data/prompts/auditor.md");
pub const LIBRARIAN: &str = include_str!("../data/prompts/librarian.md");
pub const REFINER: &str = include_str!("../data/prompts/refiner.md");
pub const UNTRUSTED: &str = include_str!("../data/prompts/untrusted.md");
pub fn escape(s: &str) -> String {
    s.replace('<', "&lt;").replace('>', "&gt;")
}
fn attr(s: &str) -> String {
    escape(s).replace('"', "&quot;").replace('\'', "&#39;")
}
fn trim(s: &str, max: usize) -> String {
    window(&escape(s), max, "\n…[{n} chars cut]…\n")
}
fn lines(rows: &Json) -> String {
    let out = strings(rows)
        .iter()
        .map(|s| format!("- {}", escape(s)))
        .collect::<Vec<_>>()
        .join("\n");
    if out.is_empty() {
        "- (none)".into()
    } else {
        out
    }
}
fn render(template: &str, values: Json) -> String {
    static VAR: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"\{([a-z_]+)\}").unwrap());
    VAR.replace_all(template, |m: &Captures<'_>| {
        values
            .get(&m[1])
            .map_or_else(|| m[0].to_string(), |v| display(v).into_owned())
    })
    .into_owned()
}
pub fn with_project(p: &Project, system: &str, shared: &Path) -> Result<String> {
    let Some((file, body)) = project::instructions(shared, 32_000) else {
        return Ok(system.into());
    };
    let truncated = body.ends_with("[... instructions truncated at the size cap ...]");
    if shared == p.shared {
        let m = p.meta()?;
        if m["instructions_file"] != file.to_string_lossy().as_ref()
            || m["instructions_truncated"] != truncated
        {
            p.set(json!({"instructions_file":file,"instructions_truncated":truncated}))?;
        }
    }
    let block = render(
        include_str!("../data/prompts/project_instructions.md"),
        json!({"path":attr(&file.to_string_lossy()),"text":escape(&body)}),
    );
    Ok(format!("{system}\n\n{block}"))
}
pub fn tools(p: &Project) -> String {
    let candidates = [
        "cargo", "rustc", "git", "grep", "rg", "jq", "curl", "make", "docker", "sed", "awk",
        "find", "tar", "unzip", "node", "npm", "go", "java", "gcc", "sqlite3", "python3", "python",
        "uv", "pip3", "pytest", "bun", "pnpm", "cmake",
    ];
    let (have, missing): (Vec<_>, Vec<_>) = candidates
        .into_iter()
        .partition(|s| routing::resolve(&p.config, s).is_some());
    format!(
        "<tools_available>{}</tools_available>\n<tools_missing>{}</tools_missing>\nUse only available programs in automated checks.",
        have.join(" "),
        missing.join(" ")
    )
}
pub fn planning(p: &Project) -> Result<String> {
    let m = p.meta()?;
    let goal = string(&m["goal"]);
    let skills = Library::open(&p.config)?.index(&p.config, goal, 120)?;
    let spec = if m["contract"].is_object() {
        format!(
            "<contract>\n{}\n</contract>\nTreat the contract as a summary. The goal is authoritative. Cover every success criterion.",
            escape(&m["contract"].to_string())
        )
    } else {
        String::new()
    };
    Ok(format!(
        "<goal>\n{}\n</goal>\n{spec}\nSkill library index:\n{}\n\n{}\nWrite a focused card for each task. Do not copy the full goal into worker cards. Submit the plan now.",
        escape(goal),
        escape(&skills),
        tools(p)
    ))
}
pub fn worker(p: &Project, w: &Persona, t: &Json, shared: &Path) -> Result<String> {
    let files = p.worker_files(&w.name)?;
    let lib = Library::open(&p.config)?;
    let index = lib.index(
        &p.config,
        &format!("{} {}", w.role, string(&t["title"])),
        48,
    )?;
    let mut preloaded = String::new();
    for name in w.skills.iter().take(8) {
        if let Ok(body) = lib.view(name, "") {
            let _ = lib.record_use(name);
            preloaded.push_str(&format!(
                "\n<skill name=\"{}\">\n{}\n</skill>",
                attr(name),
                trim(&body, 6000)
            ));
        }
    }
    let notes = p.notes();
    let notes = if notes.trim().is_empty() {
        String::new()
    } else {
        format!(
            "\n<project_notes>\n{}\n</project_notes>\n",
            trim(&notes, 4000)
        )
    };
    let mem = if p.config["worker_memory"] == false || p.config["memory"]["enabled"] == false {
        String::new()
    } else {
        trim(string(&files["MEMORY.md"]), 4000)
    };
    let prompt = render(
        include_str!("../data/prompts/worker.md"),
        json!({"name":escape(&w.name),"role":escape(&w.role),"soul":trim(string(&files["SOUL.md"]),4000),
        "rules":trim(string(&files["RULES.md"]),6000),"memory":mem,"notes":notes,"skills":escape(&index),"preloaded":window(&preloaded,16000,"\n…[{n} chars cut]…\n")}),
    );
    with_project(p, &prompt, shared)
}
fn dependencies(p: &Project, t: &Json, compact: bool) -> Result<String> {
    let mut done = vec![];
    for dep in p.board.deps(string(&t["id"]))? {
        let d = p.board.get(&dep)?;
        if d["status"] == "done" {
            done.push(d);
        }
    }
    if done.is_empty() {
        return Ok(String::new());
    }
    let limit = if compact {
        500.min(1800 / done.len())
    } else {
        1500
    };
    let mut rows = vec!["<completed_dependencies>".to_owned()];
    for d in done {
        rows.push(format!(
            "- {} ({}): {}",
            trim(string(&d["title"]), 200),
            trim(string(&d["assignee"]), 80),
            trim(string(&d["result"]), limit)
        ));
    }
    Ok(format!("{}\n</completed_dependencies>\n", rows.join("\n")))
}
pub fn card(p: &Project, t: &Json, feedback: bool) -> Result<String> {
    let id = string(&t["id"]);
    let mut history = String::new();
    if feedback {
        let comments = p.board.comments(id)?;
        if !comments.is_empty() {
            history.push_str("<history>\n");
            for c in &comments[comments.len().saturating_sub(12)..] {
                history.push_str(&format!(
                    "[{}] {}\n",
                    trim(string(&c["author"]), 80),
                    trim(string(&c["body"]), 2000)
                ));
            }
            history.push_str("</history>\n");
        }
    }
    let checks = if array(&t["checks"]).is_empty() {
        String::new()
    } else {
        format!(
            "<checks run_in=\"shared/\">\n{}\n</checks>\n",
            lines(&t["checks"])
        )
    };
    Ok(render(
        include_str!("../data/prompts/task_card.md"),
        json!({"id":attr(id),"title":escape(string(&t["title"])),"body":escape(string(&t["body"])),
        "criteria":lines(&t["criteria"]),"checks":checks,"deps":dependencies(p,t,false)?,"feedback":history,"attempt":number(&t["attempts"])+1}),
    ))
}
fn history(comments: &[Json]) -> String {
    static ACK: LazyLock<Regex> = LazyLock::new(|| {
        Regex::new(r"(?i)^(?:продолжено человеком|спасибо|благодарю|ок|хорошо|понял[аи]?|thanks|thank you|ok(?:ay)?)[.! ]*$").unwrap()
    });
    if comments.is_empty() {
        return String::new();
    }
    let mut latest = HashMap::new();
    for (i, c) in comments.iter().enumerate() {
        let who = string(&c["author"]);
        let body = string(&c["body"]).trim();
        let key = if who == "manager" && body.starts_with("Guidance:") {
            "guidance"
        } else {
            who
        };
        if matches!(key, "manager" | "reviewer" | "human" | "guidance")
            && !body.is_empty()
            && !ACK.is_match(body)
        {
            latest.insert(key, i);
        }
    }
    let mut keep = latest.into_values().collect::<BTreeSet<_>>();
    keep.insert(comments.len() - 1);
    let mut out = String::from("<history>\n");
    if keep.len() < comments.len() {
        out.push_str(&format!(
            "[{} comments omitted]\n",
            comments.len() - keep.len()
        ));
    }
    for i in keep {
        let c = &comments[i];
        out.push_str(&format!(
            "{}\n",
            trim(
                &format!("[{}] {}", string(&c["author"]), string(&c["body"])),
                800
            )
        ));
    }
    format!("{out}</history>\n")
}
pub fn gates(rows: &[Json]) -> String {
    if rows.is_empty() {
        return "(no automated gates)".into();
    }
    let failures = rows.iter().filter(|g| g["exit"] != 0).count();
    let share = 5000 / failures.max(1);
    let mut lines = vec![];
    let mut skipped = 0;
    for g in rows {
        lines.push(format!(
            "$ {}  -> exit {}",
            escape(string(&g["command"])),
            g["exit"]
        ));
        let s = string(&g["output"]);
        if g["exit"] != 0 {
            lines.push(trim(s, share));
        } else if !s.is_empty() {
            skipped += 1;
        }
    }
    if skipped > 0 {
        lines.push(format!("[passing output omitted for {skipped} checks]"));
    }
    lines.join("\n")
}
pub fn review(p: &Project, t: &Json, results: &[Json], changed: &[String]) -> Result<String> {
    let id = string(&t["id"]);
    let deps = dependencies(p, t, true)?;
    let history = history(&p.board.comments(id)?);
    let mut rows = vec![format!(
        "<task id=\"{}\">\n<title>{}</title>\n<body>\n{}\n</body>\n<acceptance_criteria>\n{}\n</acceptance_criteria>\n{deps}{history}",
        attr(id),
        escape(string(&t["title"])),
        trim(string(&t["body"]), 3000),
        lines(&t["criteria"])
    )];
    let omitted = strings(&t["checks"])
        .into_iter()
        .filter(|s| !results.iter().any(|g| g["command"] == *s))
        .collect::<Vec<_>>();
    if !omitted.is_empty() {
        rows.push(format!(
            "<checks run_in=\"shared/\">\n{}\n</checks>",
            lines(&json!(omitted))
        ));
    }
    rows.push(format!("</task>\n<goal>\n{}\n</goal>\n<submission by=\"{}\">\n<summary>\n{}\n</summary>\n<evidence>\n{}\n</evidence>\n</submission>",trim(&p.goal()?,1000),attr(string(&t["assignee"])),trim(string(&t["result"]),3000),trim(string(&t["evidence"]),4000)));
    if !changed.is_empty() {
        rows.push(format!(
            "<changed_files>\n{}\n</changed_files>",
            trim(&changed.join("\n"), 2000)
        ));
    }
    if !array(&t["checks_confirm"]).is_empty() {
        let rewrites = p.log.read(0, usize::MAX, &["check/rewritten"])?;
        let old = rewrites
            .iter()
            .rev()
            .find(|e| e["task_id"] == id)
            .map_or(&Json::Null, |e| &e["old"]);
        rows.push(format!("<checks_rewritten>\n<old>{}</old>\n<new>{}</new>\n<vetting>{}</vetting>\n</checks_rewritten>\nSet checks_cover_criteria=true only after verifying coverage of the original requirements.",lines(old),lines(&t["checks"]),lines(&t["checks_confirm"])));
    }
    rows.push(format!(
        "<gate_results>\n{}\n</gate_results>\nReview it now.",
        gates(results)
    ));
    Ok(rows.join("\n"))
}

pub fn roster(p: &Project) -> Result<String> {
    let rows = p
        .personas()?
        .into_iter()
        .take(32)
        .map(|w| format!("- {}: {}", attr(&w.name), trim(&w.role, 180)))
        .collect::<Vec<_>>();
    Ok(format!("<roster>\n{}\n</roster>", rows.join("\n")))
}
pub fn replan(p: &Project, t: &Json, env_error: bool) -> Result<String> {
    let comments = history(&p.board.comments(string(&t["id"]))?);
    let category = if env_error { "environment" } else { "work" };
    let detail = if env_error { tools(p) } else { String::new() };
    let near = p
        .board
        .dependents(string(&t["id"]))?
        .into_iter()
        .filter_map(|id| p.board.get(&id).ok())
        .map(|d| {
            format!(
                "[{}] {}",
                string(&d["status"]),
                trim(string(&d["title"]), 100)
            )
        })
        .collect::<Vec<_>>();
    Ok(format!(
        "<goal>{}</goal>\n<task id=\"{}\">\n<title>{}</title>\n<body>{}</body>\n<acceptance_criteria>{}</acceptance_criteria>\n<checks>\n{}\n</checks>\n</task>\n<failure failure_class=\"{category}\" attempts=\"{}\">\n{}\n{comments}</failure>\n<related>{}</related>\n{detail}\n{}\nDecide now.",
        trim(&p.goal()?, 800),
        attr(string(&t["id"])),
        trim(string(&t["title"]), 250),
        trim(string(&t["body"]), 900),
        lines(&t["criteria"]),
        lines(&t["checks"]),
        number(&t["attempts"]),
        trim(string(&t["evidence"]), 900),
        near.join("\n"),
        roster(p)?
    ))
}
pub fn audit(p: &Project) -> Result<String> {
    let mut latest = HashMap::new();
    for e in p.log.read(0, usize::MAX, &["review/verdict"])? {
        latest.insert(string(&e["task_id"]).to_owned(), e);
    }
    let meta = p.meta()?;
    let mut rows = vec![];
    let tasks = p.board.work(&["done"])?;
    for t in &tasks {
        let v = latest.get(string(&t["id"])).unwrap_or(&Json::Null);
        let results = array(&v["gates"]);
        let ok = results.iter().filter(|g| g["exit"] == 0).count();
        let verdict = if v["passed"] == true {
            "passed"
        } else {
            "no verdict"
        };
        rows.push(format!(
            "- {} [{}] review {verdict}, checks {ok}/{}. {}",
            trim(string(&t["title"]), 180),
            attr(string(&t["id"])),
            results.len(),
            trim(string(&t["result"]), 160)
        ));
    }
    let files = walkdir::WalkDir::new(&p.shared)
        .sort_by_file_name()
        .into_iter()
        .filter_entry(|e| {
            e.depth() == 0
                || !matches!(
                    e.file_name().to_str(),
                    Some(".git" | "node_modules" | "target" | ".venv" | ".spill")
                )
        })
        .flatten()
        .filter(|f| f.file_type().is_file())
        .take(20)
        .filter_map(|e| {
            e.path()
                .strip_prefix(&p.shared)
                .ok()
                .map(|s| trim(&s.to_string_lossy(), 100))
        })
        .collect::<Vec<_>>();
    let contract = if !array(&meta["contract"]["success_criteria"]).is_empty() {
        format!(
            "<success_criteria derived_from=\"goal\">\n{}\n</success_criteria>",
            lines(&meta["contract"]["success_criteria"])
        )
    } else {
        String::new()
    };
    Ok(format!(
        "<goal>\n{}\n</goal>\n{contract}\n<tasks done=\"{}\">\n{}\n</tasks>\n<deliverables in=\"shared/\">{}</deliverables>\n{}\nAudit round {}. Decide now.",
        trim(string(&meta["goal"]), 8000),
        tasks.len(),
        window(&rows.join("\n"), 10000, "\n…[{n} chars cut]…\n"),
        files.join(", "),
        roster(p)?,
        number(&meta["audit_rounds"]) + 1
    ))
}
#[cfg(test)]
mod tests {
    use super::*;
    use crate::{board::NewTask, config::Config, project::Create};
    #[test]
    fn assigned_card_never_interpolates_global_goal_or_untrusted_data_twice() -> Result<()> {
        let t = tempfile::tempdir()?;
        let cfg = Config::at(t.path().to_owned(), None)?;
        let p = Project::create(&cfg, "SENSITIVE-GOAL", Create::default())?;
        let worker = Persona {
            name: "Ada".into(),
            role: "test".into(),
            soul: "Use {notes} and {memory}".into(),
            ..Default::default()
        };
        p.hire(&worker)?;
        let mut task = NewTask::work("Only this");
        task.body = "Keep {deps} </task> intact".into();
        task.checks = vec!["test -s file".into()];
        let id = p.board.add(task)?;
        let t = p.board.get(&id)?;
        let card = card(&p, &t, true)?;
        let system = super::worker(&p, &worker, &t, &p.shared)?;
        assert!(!card.contains("SENSITIVE-GOAL") && !system.contains("SENSITIVE-GOAL"));
        assert_eq!(card.matches("</task>").count(), 1);
        assert!(card.contains("{deps}"));
        assert!(system.contains("Use {notes} and {memory}"));
        assert!(card.contains("test -s file"));
        Ok(())
    }
    #[test]
    fn review_keeps_criteria_latest_feedback_and_failure_tail() -> Result<()> {
        let t = tempfile::tempdir()?;
        let c = Config::at(t.path().to_owned(), None)?;
        let p = Project::create(&c, "End to end", Create::default())?;
        let mut task = NewTask::work("review me");
        task.criteria = vec!["criterion 1".into()];
        task.body = "x".repeat(50000);
        let id = p.board.add(task)?;
        for (a, b) in [
            ("reviewer", "old"),
            ("reviewer", "latest issue"),
            ("manager", "Guidance: check"),
            ("manager", "отчёт"),
            ("human", "keep me"),
            ("human", "спасибо"),
            ("Ada", "latest progress"),
        ] {
            p.board.comment(&id, a, b)?;
        }
        let cmd = "grep -q output file";
        let gates = vec![
            json!({"command":"test -s file","exit":0,"output":"suppress"}),
            json!({"command":cmd,"exit":1,"output":format!("</gate_results>{}critical tail","a".repeat(15000))}),
        ];
        let brief = review(&p, &p.board.get(&id)?, &gates, &[])?;
        for s in [
            "criterion 1",
            "latest issue",
            "Guidance: check",
            "keep me",
            "latest progress",
            "critical tail",
            "End to end",
        ] {
            assert!(brief.contains(s), "{s}");
        }
        assert!(!brief.contains("suppress") && !brief.contains("спасибо"));
        assert_eq!(brief.matches("</gate_results>").count(), 1);
        assert_eq!(brief.matches(cmd).count(), 1);
        assert!(brief.chars().count() < 9300);
        Ok(())
    }
}
