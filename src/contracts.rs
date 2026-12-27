//! Role permissions, tool schemas and terminal payload validation are identical
//! for direct providers, CLI adapters and the MCP bridge.
use crate::{Json, Result, checks, project::Project, util::*};
use anyhow::{Context, bail, ensure};
use serde_json::json;
use std::{path::Path, sync::LazyLock};
pub static TOOLS: LazyLock<Json> = LazyLock::new(|| {
    serde_json::from_str(include_str!("../data/tools.json")).expect("bundled tool schemas")
});
pub fn names(role: &str) -> Vec<String> {
    TOOLS
        .as_object()
        .unwrap()
        .iter()
        .filter(|(_, v)| array(&v["roles"]).iter().any(|r| r == role))
        .map(|(name, _)| name.clone())
        .collect()
}
pub fn schema(name: &str) -> Json {
    let t = &TOOLS[name];
    json!({"name":name,"description":t["description"],"inputSchema":t["input_schema"]})
}
pub fn validate(value: &Json, spec: &Json, path: &str) -> Result<()> {
    let kind = string(&spec["type"]);
    let ok = match kind {
        "array" => value.is_array(),
        "object" => value.is_object(),
        "boolean" => value.is_boolean(),
        "integer" => value.as_i64().is_some(),
        "number" => value.is_number(),
        "string" => value.is_string(),
        "null" => value.is_null(),
        "" => true,
        _ => false,
    };
    ensure!(ok, "{path}: expected {kind}");
    if let Some(opts) = spec["enum"].as_array() {
        ensure!(
            opts.contains(value),
            "{path}: value must be one of {}",
            spec["enum"]
        );
    }
    if let Some(map) = value.as_object() {
        for key in strings(&spec["required"]) {
            ensure!(map.contains_key(&key), "{path}.{key} is required");
        }
        for (key, v) in map {
            if let Some(child) = spec["properties"].get(key) {
                validate(v, child, &format!("{path}.{key}"))?;
            } else {
                ensure!(
                    spec["additionalProperties"] != false,
                    "Unexpected field {path}.{key}"
                );
            }
        }
    }
    if let Some(list) = value.as_array()
        && let Some(child) = spec.get("items")
    {
        ensure!(list.len() <= 2048, "{path}: input list too large");
        for (i, v) in list.iter().enumerate() {
            validate(v, child, &format!("{path}[{i}]"))?;
        }
    }
    Ok(())
}
pub fn run_spec(v: &Json) -> Result<Option<Json>> {
    if v.is_null() || v == "" || v.as_object().is_some_and(|m| m.is_empty()) {
        return Ok(None);
    }
    let cmd = string(&v["command"]).trim();
    ensure!(
        !cmd.is_empty() && cmd.chars().count() <= 300 && !cmd.contains(['\0', '\r', '\n']),
        "Invalid result command"
    );
    let argv = shell_words::split(cmd)?;
    let first = argv.first().context("Empty command")?.replace('\\', "/");
    ensure!(
        !first.starts_with(['/', '~', '-']) && !first.contains(':') && !first.is_empty(),
        "Expected a relative program path"
    );
    let base = Path::new(&first)
        .file_name()
        .unwrap_or_default()
        .to_string_lossy()
        .to_lowercase();
    ensure!(
        !matches!(
            base.trim_end_matches(".exe"),
            "sh" | "bash"
                | "zsh"
                | "dash"
                | "fish"
                | "cmd"
                | "powershell"
                | "pwsh"
                | "ksh"
                | "csh"
                | "tcsh"
        ),
        "Result command cannot start a shell"
    );
    ensure!(
        argv.iter()
            .all(|a| !a.split(['/', '\\']).any(|s| s == "..")),
        "Invalid relative path"
    );
    let mut out = json!({"command":cmd});
    if let Some(p) = v.get("url_path") {
        let path = p.as_str().context("Invalid result URL path")?;
        ensure!(
            path.chars().count() <= 300
                && !path.starts_with("//")
                && !path.contains(['\\', '\0', '\n', '\r'])
                && !path.contains("://"),
            "Invalid result URL path"
        );
        if !path.is_empty() {
            out["url_path"] = json!(path);
        }
    }
    Ok(Some(out))
}
pub fn terminal(p: &Project, name: &str, mut a: Json, rejections: &mut u32) -> Result<Json> {
    let present = |k: &str| !string(&a[k]).trim().is_empty();
    match name {
        "submit_contract" => {
            let objective = clip(string(&a["objective"]).trim(), 600);
            ensure!(!objective.is_empty(), "Empty objective");
            let mut c = json!({"objective":objective,"complexity":a["complexity"].as_str().unwrap_or("medium")});
            for k in [
                "deliverables",
                "success_criteria",
                "constraints",
                "out_of_scope",
                "assumptions",
                "open_questions",
            ] {
                let list = strings(&a[k])
                    .iter()
                    .map(|s| s.trim())
                    .filter(|s| !s.is_empty())
                    .take(12)
                    .map(|s| clip(s, 400).to_owned())
                    .collect::<Vec<_>>();
                ensure!(
                    !list.is_empty() || !matches!(k, "deliverables" | "success_criteria"),
                    "Provide {k}"
                );
                c[k] = json!(list);
            }
            a = c;
        }
        "submit_plan" => {
            let issues = checks::lint(&p.config, &a)?;
            if !issues.is_empty() {
                let reject = *rejections < 2;
                p.log.emit(
                    "manager/plan_lint",
                    json!({"findings":issues,"rejected":reject}),
                )?;
                if reject {
                    *rejections += 1;
                    bail!(
                        "Plan lint: {}. Fix the checks and call submit_plan again.",
                        json!(issues)
                    );
                }
                a["lint"] = json!(issues);
            }
        }
        "task_submit" => ensure!(
            present("summary") && present("evidence"),
            "Supply summary and test output or equivalent evidence"
        ),
        "task_block" => ensure!(
            present("reason") && string(&a["evidence"]).trim().chars().count() >= 20,
            "A blocker requires host-observable evidence"
        ),
        "review_verdict" => ensure!(
            a["passed"] == true || present("feedback"),
            "Failed verdict requires actionable feedback"
        ),
        "audit_verdict" => {
            let missing = array(&a["missing"]);
            ensure!(
                present("summary") && ((a["complete"] == true) == missing.is_empty()),
                "An incomplete audit needs missing tasks, a complete one cannot have open work"
            );
            for t in missing {
                ensure!(
                    !string(&t["title"]).trim().is_empty()
                        && strings(&t["criteria"]).iter().any(|s| !s.trim().is_empty()),
                    "Missing work needs a title and criteria"
                );
            }
            if let Some(run) = run_spec(&a["run"])? {
                a["run"] = run;
            } else {
                a.as_object_mut().unwrap().remove("run");
            }
        }
        "diagnosis_report" => ensure!(
            present("cause")
                && !array(&a["steps"]).is_empty()
                && matches!(
                    string(&a["who"]),
                    "owner" | "artel" | "unknown" | "provider"
                ),
            "Invalid diagnosis"
        ),
        "replan_decision" => {
            ensure!(present("rationale"), "Provide a rationale");
            match string(&a["action"]) {
                "split" => ensure!(!array(&a["subtasks"]).is_empty(), "Split requires subtasks"),
                "reassign" => ensure!(
                    present("assignee") || a["new_worker"].is_object(),
                    "Reassign needs a worker"
                ),
                "cancel" | "escalate" | "retry" => {}
                _ => bail!("Unknown replan action"),
            }
        }
        "chat_reply" => ensure!(present("reply"), "Missing reply"),
        "refine_done" | "review_done" | "absorb_report" => {
            ensure!(present("summary"), "Missing summary")
        }
        "propose_hypotheses" => ensure!(!array(&a["hypotheses"]).is_empty(), "No hypotheses"),
        _ => bail!("Unsupported terminal tool: {name}"),
    }
    Ok(a)
}
#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn schemas_are_typed_and_role_specific() {
        assert_eq!(TOOLS.as_object().unwrap().len(), 32);
        for role in [
            "worker",
            "reviewer",
            "auditor",
            "intake",
            "planner",
            "concierge",
            "doctor",
            "librarian",
            "manager",
            "refiner",
            "evolver",
            "absorber",
        ] {
            assert!(
                names(role).iter().any(|n| flag(&TOOLS[n]["terminal"])),
                "{role}"
            );
        }
        let spec = &TOOLS["review_verdict"]["input_schema"];
        assert!(validate(&json!({"passed":true,"feedback":"ok"}), spec, "verdict").is_ok());
        for v in [
            json!({"passed":"yes","feedback":"ok"}),
            json!({"passed":true,"feedback":"ok","extra":1}),
            json!({"passed":false}),
            json!({"passed":true,"feedback":"ok","checks_cover_criteria":1}),
        ] {
            assert!(validate(&v, spec, "verdict").is_err());
        }
    }
    #[test]
    fn local_run_metadata_has_no_shell_or_escape() {
        for cmd in [
            "sh -c cmd",
            "cmd.exe /c cmd",
            "/bin/echo",
            "node ../app.js",
            "C:/Windows/app",
            "'open",
        ] {
            assert!(run_spec(&json!({"command":cmd})).is_err(), "{cmd}");
        }
        assert!(
            run_spec(&json!({"command":"node index.js --port {port}","url_path":"/home"})).is_ok()
        );
    }
}
