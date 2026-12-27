//! Evidence-based edits are limited to project notes and existing worker rules.
//! The base prompts are compiled into the binary and never edited.
use crate::{Json, Result, project::Project, util::*};
use anyhow::{Context, bail, ensure};
use serde_json::json;
use std::{
    fs::{self, OpenOptions},
    io::Write,
    path::PathBuf,
};
fn target(p: &Project, kind: &str, worker: &str) -> Result<PathBuf> {
    let path = match kind {
        "prompt_notes" => p.notes_path(),
        "worker_rules" => {
            ensure!(
                !worker.is_empty() && p.persona(worker)?.is_some_and(|w| w.name == worker),
                "Unknown worker"
            );
            p.worker(worker).join("RULES.md")
        }
        _ => bail!("Only prompt_notes or worker_rules may be edited"),
    };
    beneath(&p.root, path.strip_prefix(&p.root)?)
}
pub fn edit(p: &Project, args: &Json, actor: &str) -> Result<Json> {
    let _lock = lock(&p.root.join("harness/.edit.lock"))?;
    let kind = string(&args["target"]);
    let worker = string(&args["worker"]);
    let content = string(&args["content"]);
    let evidence = string(&args["evidence"]);
    ensure!(
        !evidence.trim().is_empty(),
        "Every edit needs evidence from the trajectory"
    );
    ensure!(
        !content.trim().is_empty() && content.chars().count() <= 2000,
        "Edits must contain 1–2000 characters"
    );
    let path = target(p, kind, worker)?;
    let id = uid()[..10].to_owned();
    let snap = format!("harness/snapshots/{id}.bak");
    let before = if path.exists() {
        Some(fs::read_to_string(&path)?)
    } else {
        None
    };
    if let Some(text) = before.as_ref() {
        atomic(&beneath(&p.root, &snap)?, text)?;
    }
    let op = args["op"].as_str().unwrap_or("append");
    let rules = kind == "worker_rules";
    let text = match op {
        "replace" => format!(
            "{}{}\n",
            if rules && !content.starts_with("# RULES") {
                "# RULES\n\n"
            } else {
                ""
            },
            content.trim_end()
        ),
        "append" => {
            let mut text = before.clone().unwrap_or_default();
            if !text.is_empty() && !text.ends_with('\n') {
                text.push('\n');
            }
            if rules && !content.trim().starts_with("- ") {
                text.push_str("- ");
            }
            text.push_str(content.trim());
            text.push('\n');
            text
        }
        _ => bail!("Unknown edit operation"),
    };
    let rel = path
        .strip_prefix(&p.root)?
        .to_string_lossy()
        .replace(std::path::MAIN_SEPARATOR, "/");
    let entry = json!({"id":id,"ts":now(),"target":kind,"actor":actor,"op":op,"content":content,"evidence":evidence,"worker":worker,"path":rel,"snapshot":before.as_ref().map(|_|&snap)});
    let mut f = OpenOptions::new()
        .create(true)
        .append(true)
        .open(beneath(&p.root, "harness/refinements.jsonl")?)?;
    atomic(&path, &text)?;
    if let Err(err) = writeln!(f, "{entry}").and_then(|_| f.sync_data()) {
        if let Some(t) = before {
            atomic(&path, t)?
        } else {
            fs::remove_file(path)?
        }
        return Err(err.into());
    }
    p.log.emit("harness/edited", entry)?;
    Ok(json!({"id":id,"path":rel}))
}
pub fn history(p: &Project) -> Result<Vec<Json>> {
    let path = beneath(&p.root, "harness/refinements.jsonl")?;
    if !path.exists() {
        return Ok(vec![]);
    }
    fs::read_to_string(path)?
        .lines()
        .filter(|s| !s.trim().is_empty())
        .map(|s| Ok(serde_json::from_str(s)?))
        .collect()
}
pub fn rollback(p: &Project, id: &str) -> Result<Json> {
    ensure!(component(id), "Invalid edit ID");
    let _lock = lock(&p.root.join("harness/.edit.lock"))?;
    let e = history(p)?
        .into_iter()
        .find(|e| e["id"] == id)
        .context("No such edit")?;
    let path = target(p, string(&e["target"]), string(&e["worker"]))?;
    ensure!(
        beneath(&p.root, string(&e["path"]))? == path,
        "Mismatched edit target"
    );
    if e["snapshot"].is_string() {
        let rel = format!("harness/snapshots/{id}.bak");
        ensure!(e["snapshot"] == rel, "Invalid edit snapshot");
        atomic(&path, fs::read(beneath(&p.root, rel)?)?)?;
    } else if path.exists() {
        fs::remove_file(path)?;
    }
    p.log
        .emit("harness/rolled_back", json!({"id":id,"path":e["path"]}))?;
    Ok(json!({"rolled_back":id,"path":e["path"]}))
}
pub fn digest(p: &Project, limit: usize) -> Result<String> {
    let events = p.log.read(
        0,
        usize::MAX,
        &[
            "run/finished",
            "board/comment",
            "agent/continuation",
            "manager/decision",
            "review/verdict",
            "audit/verdict",
            "llm/error",
            "gate/result",
            "agent/end",
        ],
    )?;
    let mut lines = vec![];
    for e in &events[events.len().saturating_sub(limit)..] {
        if e["kind"] == "agent/end" && e["status"] == "terminal" {
            continue;
        }
        let mut e = e.clone();
        let kind = e["kind"].take();
        if let Some(obj) = e.as_object_mut() {
            obj.retain(|k, _| !matches!(k.as_str(), "ts" | "seq" | "kind"));
        }
        lines.push(format!("{}: {}", string(&kind), clip(&e.to_string(), 600)));
    }
    Ok(lines.join("\n"))
}
#[cfg(test)]
mod tests {
    use super::*;
    use crate::{
        config::Config,
        project::{Create, Persona},
    };
    #[test]
    fn changes_require_evidence_and_have_undo() -> Result<()> {
        let d = tempfile::tempdir()?;
        let c = Config::at(d.path().to_owned(), None)?;
        let p = Project::create(&c, "refine", Create::default())?;
        let mut a = json!({"target":"prompt_notes","content":"Check output"});
        assert!(edit(&p, &a, "refiner").is_err());
        a["evidence"] = json!("gate failed");
        let v = edit(&p, &a, "refiner")?;
        assert!(p.notes().contains("Check output"));
        rollback(&p, string(&v["id"]))?;
        assert!(p.notes().is_empty());
        a["target"] = json!("worker_rules");
        a["worker"] = json!("Ada");
        assert!(edit(&p, &a, "refiner").is_err());
        p.hire(&Persona {
            name: "Ada".into(),
            ..Default::default()
        })?;
        let path = p.worker("Ada").join("RULES.md");
        let before = fs::read(&path)?;
        let v = edit(&p, &a, "refiner")?;
        assert!(fs::read_to_string(&path)?.contains("- Check output"));
        rollback(&p, string(&v["id"]))?;
        assert_eq!(fs::read(&path)?, before);
        a["target"] = json!("../project.json");
        assert!(edit(&p, &a, "agent").is_err());
        Ok(())
    }
}
