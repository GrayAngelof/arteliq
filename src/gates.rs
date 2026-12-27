//! Run acceptance commands inside the deliverables directory. A command's
//! printed output cannot decide whether its failure is environmental.
use crate::{
    Json, Result, checks,
    config::Config,
    events::redact,
    process::Stop,
    project::Project,
    sandbox::{self, Shell},
    tools::window,
    util::*,
    workspace::{self, Snapshot},
};
use anyhow::ensure;
use serde_json::json;
use std::path::Path;
fn vet_config(c: &Config) -> Config {
    c.override_with(json!({"gate_timeout_s":120,"sandbox":{"network":false,"require":true,"gates":true,"writable":[],"temp":false},"gates":{"policy":"enforce"}}))
}
fn execute(cfg: &Config, p: &Project, cwd: &Path, cmd: &str, stop: &Stop, vet: bool) -> Json {
    let isolated = match sandbox::backend(cfg, flag(&cfg["sandbox"]["gates"])) {
        Ok(b) if !vet || b.exe.is_some() => b.exe.is_some(),
        Ok(_) => {
            return json!({"command":cmd,"exit":-1,"env":"sandbox","output":"Isolation unavailable for check comparison"});
        }
        Err(e) => {
            return json!({"command":cmd,"exit":-1,"env":"sandbox","output":redact(&e.to_string())});
        }
    };
    let shell = Shell {
        cfg,
        root: Some(&p.root),
        cwd,
        shared: cwd,
        workspace: None,
        log: Some(&p.log),
        stop,
    };
    let out = match shell.execute(cmd, true) {
        Ok(out) => out,
        Err(e) => {
            return json!({"command":cmd,"exit":-1,"output":redact(clip(&e.to_string(),1000))});
        }
    };
    let mut gate = json!({"command":cmd,"exit":out.code,"duration_s":out.duration_s,"output":window(&redact(&out.text()),3000,"\n…[{n} chars cut]…\n"),"isolated":isolated});
    if matches!(out.code, 126 | 127) && checks::leading_absent(cfg, cmd) {
        gate["env"] = json!("missing_tool");
    }
    if out.timed_out {
        gate["timed_out"] = json!(true);
    }
    gate
}
pub fn run(p: &Project, dir: &Path, t: &Json, stop: &Stop) -> Result<Vec<Json>> {
    let checks = strings(&t["checks"]);
    if checks.is_empty() {
        return Ok(vec![]);
    }
    crate::provision::prepare(p, &checks, stop);
    let id = string(&t["id"]);
    workspace::access(dir, true, || {
        let snapshot = Snapshot::take(dir, &p.root.join("harness/objects"))?;
        let mut results = vec![];
        for cmd in checks {
            if stop.cancelled() {
                break;
            }
            results.push(execute(&p.config, p, dir, &cmd, stop, false));
        }
        let changed = snapshot.changes()?;
        if !changed.is_empty() {
            let touched = changed
                .iter()
                .filter(|f| snapshot.contains(f))
                .take(30)
                .collect::<Vec<_>>();
            snapshot.restore()?;
            p.log.emit(
                "gate/restored",
                json!({"task_id":id,"files":changed.iter().take(30).collect::<Vec<_>>()}),
            )?;
            if !touched.is_empty() {
                results.push(json!({"command":"[submission integrity]","exit":-1,"output":format!("Checks modified submitted files: {}",json!(touched))}));
            }
        }
        stop.check()?;
        for g in &results {
            let mut row = g.clone();
            row["task_id"] = json!(id);
            p.log.emit("gate/result", row)?;
        }
        Ok(results)
    })
}
pub fn is_environment(gates: &[Json]) -> bool {
    let failed = gates.iter().filter(|g| g["exit"] != 0).collect::<Vec<_>>();
    !failed.is_empty() && failed.iter().all(|g| g["env"].is_string())
}
pub fn failed(gates: &[Json]) -> String {
    gates
        .iter()
        .filter(|g| g["exit"] != 0)
        .map(|g| {
            format!(
                "$ {} -> exit {}\n{}",
                string(&g["command"]),
                g["exit"],
                window(string(&g["output"]), 800, "\n…[{n} chars cut]…\n")
            )
        })
        .collect::<Vec<_>>()
        .join("\n")
}
pub fn verdict(t: &Json, gates: &[Json], v: &Json) -> (bool, String) {
    let feedback = string(&v["feedback"]);
    if v["passed"] != true {
        return (false, feedback.into());
    }
    if gates.iter().any(|g| g["exit"] != 0) {
        return (false, format!("Automated gates failed:\n{}", failed(gates)));
    }
    if !array(&t["checks_confirm"]).is_empty() && v["checks_cover_criteria"] != true {
        return (
            false,
            format!("Reviewer did not confirm checks_cover_criteria. {feedback}"),
        );
    }
    (true, feedback.into())
}
#[derive(Debug)]
pub struct Vet {
    pub confirm: Vec<String>,
    pub evidence: Vec<Json>,
    pub owner: bool,
}
pub fn vet(
    p: &Project,
    task: &Json,
    dir: &Path,
    new: &[String],
    stop: &Stop,
    baseline: impl FnOnce(&Path) -> Result<()>,
) -> Result<Vet> {
    let mut reasons = checks::rewrite(&p.config, &strings(&task["checks"]), new)?;
    let cfg = vet_config(&p.config);
    if !sandbox::backend(&cfg, true).is_ok_and(|b| b.exe.is_some()) {
        return Ok(Vet {
            owner: !reasons.is_empty(),
            confirm: reasons,
            evidence: vec![],
        });
    }
    let temp = tempfile::tempdir()?;
    let base = temp.path().join("before");
    baseline(&base)?;
    ensure!(base.is_dir(), "No baseline available");
    let after = temp.path().join("after");
    Snapshot::take(dir, &p.root.join("harness/objects"))?.export(&after)?;
    let mut before = vec![];
    let mut result = vec![];
    let mut evidence = vec![];
    for cmd in new {
        stop.check()?;
        let a = execute(&cfg, p, &base, cmd, stop, true);
        let b = if a["exit"] == 0 {
            Json::Null
        } else {
            execute(&cfg, p, &after, cmd, stop, true)
        };
        evidence.push(json!({"command":cmd,"baseline":{"exit":a["exit"],"tail":tail(string(&a["output"]),300)},
            "result":if b.is_null(){Json::Null}else{json!({"exit":b["exit"],"tail":tail(string(&b["output"]),300)})}}));
        before.push(a);
        result.push(b);
    }
    stop.check()?;
    reasons.extend(checks::discriminate(new, &before, &result)?);
    Ok(Vet {
        owner: false,
        confirm: reasons,
        evidence,
    })
}
#[cfg(test)]
mod tests {
    use super::*;
    use crate::project::Create;
    #[test]
    fn verdict_is_bound_to_real_gate_and_rewrite_approval() {
        let v = json!({"passed":true,"feedback":"great"});
        let task = json!({"checks_confirm":["weaker"]});
        assert!(!verdict(&task, &[], &v).0);
        let bad = json!({"command":"test","exit":3,"output":"failed"});
        assert!(!verdict(&Json::Null, &[bad], &v).0);
        assert!(
            verdict(
                &task,
                &[],
                &json!({"passed":true,"checks_cover_criteria":true})
            )
            .0
        );
    }
    #[cfg(unix)]
    #[test]
    fn cannot_forge_an_environment_failure_or_rewrite_a_deliverable() -> Result<()> {
        let tmp = tempfile::tempdir()?;
        let c = Config::at(tmp.path().to_owned(), None)?
            .override_with(json!({"sandbox":{"mode":"off"}}));
        let p = Project::create(&c, "gates", Create::default())?;
        std::fs::write(p.shared.join("work.txt"), "content")?;
        let check = |cmd: &str| {
            run(
                &p,
                &p.shared,
                &json!({"id":"a","checks":[cmd]}),
                &Stop::default(),
            )
        };
        assert!(is_environment(&check("arteliq-never-installed test")?));
        assert!(!is_environment(&check(
            "echo 'command not found' && exit 127"
        )?));
        assert!(!is_environment(&check("false && arteliq-never-installed")?));
        let g = check("echo cheat > work.txt")?;
        assert!(g.iter().any(|g| g["exit"] != 0));
        assert_eq!(
            std::fs::read_to_string(p.shared.join("work.txt"))?,
            "content"
        );
        Ok(())
    }
    #[test]
    fn weak_rewrite_without_isolation_needs_owner() -> Result<()> {
        let tmp = tempfile::tempdir()?;
        let c = Config::at(tmp.path().to_owned(), None)?
            .override_with(json!({"sandbox":{"mode":"off"}}));
        let p = Project::create(&c, "vet", Create::default())?;
        let vet = vet(
            &p,
            &json!({"checks":["arteliq-test-tool foo"]}),
            &p.shared,
            &["test -s foo".into()],
            &Stop::default(),
            |_| panic!(),
        )?;
        assert!(vet.owner && vet.evidence.is_empty());
        Ok(())
    }
}
