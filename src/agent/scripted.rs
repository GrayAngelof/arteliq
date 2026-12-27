//! Deterministic offline adapter. It exercises the same tool permissions,
//! scheduler, gates and auditing paths as provider calls. Counts are synthetic.
use super::*;
use std::sync::atomic::{AtomicU64, Ordering};
#[derive(Default)]
pub(super) struct Scripted {
    review: AtomicU64,
    audit: AtomicU64,
}
fn call(name: &str, args: Json) -> Json {
    json!({"type":"tool_use","name":name,"input":args,"id":uid()})
}
fn plan(goal: &str, bad: &str) -> Json {
    let build = if bad.is_empty() {
        "test -s deliverable.md".into()
    } else {
        format!("{bad} deliverable.md && test -s deliverable.md")
    };
    json!({"project_name":clip(goal,60),"workers":[
    {"name":"Ada","role":"researcher","soul":"Check evidence and document the results.","rules":["Write findings in shared/notes.md"],"skills":[]},
    {"name":"Linus","role":"engineer","soul":"Build and test the requested result.","rules":["Verify every deliverable by command"],"skills":[]}],
    "tasks":[
        {"key":"research","title":"Research and outline","assignee":"Ada","body":"Write an outline to shared/notes.md.","criteria":["notes.md contains an outline"],"checks":["test -s notes.md"]},
        {"key":"build","title":"Build the deliverable","assignee":"Linus","depends_on":["research"],"body":"Produce shared/deliverable.md from the outline.","criteria":["shared/deliverable.md exists"],"checks":[build]},
        {"key":"verify","title":"Integrate and verify","assignee":"Ada","depends_on":["build"],"body":"Write shared/report.md and include VERIFIED.","criteria":["report.md states VERIFIED"],"checks":["grep -q VERIFIED report.md"]}
    ]})
}
fn work(ctx: &ToolContext, turn: u64, op: &Json) -> Vec<Json> {
    let title = string(&ctx.task["title"]);
    if op["idle_task"] == title && number(&ctx.task["attempts"]) == 0 {
        return vec![text("Thinking without taking action.")];
    }
    if op["repeat_task"] == title {
        return vec![call("list_files", json!({"path":"shared"}))];
    }
    match turn {
        1 => vec![
            call("list_files", json!({"path":"shared/"})),
            call("skills_list", json!({})),
        ],
        2 => {
            if ctx.task["assignee"] == "Editor" {
                let parts = title.split('"').collect::<Vec<_>>();
                if parts.len() == 5
                    && let Some(target) = title.split_whitespace().last()
                {
                    return vec![call(
                        "edit_file",
                        json!({"path":format!("shared/{target}"),"old":parts[1],"new":parts[3]}),
                    )];
                }
            }
            let mut calls = vec![];
            for check in strings(&ctx.task["checks"]) {
                let parts = check.split_whitespace().collect::<Vec<_>>();
                let (file, body) = match parts.as_slice() {
                    [.., "grep", "-q", word, file] => (*file, format!("Status: {word}")),
                    [.., "test", "-s", file] => (*file, "Done.".to_owned()),
                    _ => continue,
                };
                if component(file) && file.ends_with(".md") {
                    calls.push(call("write_file",json!({"path":format!("shared/{file}"),"content":format!("# {title}\n\n{body}\n")})));
                }
            }
            if calls.is_empty() {
                calls.push(call(
                    "write_file",
                    json!({"path":"shared/output.md","content":format!("# {title}\n")}),
                ));
            }
            calls
        }
        3 => vec![call("bash", json!({"command":"ls -la \"$ARTEL_SHARED\""}))],
        4 => vec![call(
            "memory_write",
            json!({"content":"- Deliverables live in shared/. Run checks there."}),
        )],
        _ => vec![call(
            "task_submit",
            json!({"summary":"Deliverables written and listed.","evidence":ctx.outputs.last().map(String::as_str).unwrap_or("See the directory listing.")}),
        )],
    }
}
fn skill(turn: u64, prev: &str) -> Json {
    let name = "shared-deliverable-workflow";
    match turn {
        1 => call("skills_list", json!({"query":"deliverable"})),
        2 if prev.contains(name) => call("skill_view", json!({"name":name})),
        2 => call(
            "skill_manage",
            json!({"action":"create","name":name,"category":"workflow","reason":"accepted task","content":
            "---\nname: shared-deliverable-workflow\ndescription: Produce gated deliverables in shared/ with command evidence.\n---\n# Shared Deliverable Workflow\n## When to use\nA task has checks.\n## Procedure\nRead the checks. Write the files and list them.\n## Pitfalls\nUse paths relative to shared/.\n## Verification\nCheck exit status.\n"}),
        ),
        3 if prev.contains("Shared Deliverable Workflow") && !prev.contains("Re-run") => call(
            "skill_manage",
            json!({"action":"patch","name":name,"old":"## Verification","new":"Re-run the checks before submission.\n## Verification","reason":"verify before submitting"}),
        ),
        _ => call("review_done", json!({"summary":"Skill library updated."})),
    }
}
impl Scripted {
    pub(super) fn chat(&self, run: &Invocation, turn: u64, messages: &[Json]) -> Result<Response> {
        let ctx = &run.ctx;
        let op = &ctx.p.config["scripted"];
        if let Some(why) = op["error"][&run.purpose].as_str() {
            bail!("{why}");
        }
        let delay = op["delay_s"].as_f64().unwrap_or_default().clamp(0., 120.);
        ctx.stop.sleep(Duration::from_secs_f64(delay))?;
        let prev = messages
            .last()
            .map_or("", |m| string(&m["content"][0]["content"]));
        let one = |n: &str, v: Json| vec![call(n, v)];
        let blocks = match run.purpose.as_str() {
            "intake" => one(
                "submit_contract",
                json!({"objective":clip(&ctx.p.goal()?,200),"deliverables":["shared/deliverable.md"],"success_criteria":["deliverable exists and is verified"],"assumptions":["scripted run"],"complexity":"medium"}),
            ),
            "plan" => {
                let bad = if turn == 1 || flag(&op["bad_check_persists"]) {
                    string(&op["bad_check_tool"])
                } else {
                    ""
                };
                let v = if op["plan"].is_object() {
                    op["plan"].clone()
                } else {
                    plan(&ctx.p.goal()?, bad)
                };
                one("submit_plan", v)
            }
            "work" => work(ctx, turn, op),
            "review" if turn == 1 => one("list_files", json!({"path":"shared/"})),
            "review" => {
                let fail =
                    self.review.fetch_add(1, Ordering::Relaxed) < number(&op["review_failures"]);
                one(
                    "review_verdict",
                    if fail {
                        json!({"passed":false,"feedback":"Add more detail to the deliverable.","failed_criteria":["detail"]})
                    } else {
                        json!({"passed":true,"feedback":"Criteria verified against the files.","checks_cover_criteria":run.user.contains("checks_cover_criteria")})
                    },
                )
            }
            "audit" | "verify" => {
                let n = self.audit.fetch_add(1, Ordering::Relaxed) + 1;
                if run.purpose == "audit" && n <= number(&op["audit_missing"]) {
                    one(
                        "audit_verdict",
                        json!({"complete":false,"summary":"A changelog is missing.","missing":[{"key":format!("changelog{n}"),"title":"Write a changelog","assignee":"Linus","body":"Write shared/CHANGELOG.md.","criteria":["CHANGELOG.md exists"],"checks":["test -s CHANGELOG.md"]}]}),
                    )
                } else {
                    one(
                        "audit_verdict",
                        json!({"complete":true,"summary":"Every requirement of the scripted scenario is met."}),
                    )
                }
            }
            "skill_review" => vec![skill(turn, prev)],
            "refine" if turn == 1 => one(
                "harness_edit",
                json!({"target":"prompt_notes","op":"append","content":"- Run every gate before task_submit.","evidence":"review/verdict and gate/result events"}),
            ),
            "refine" => one("refine_done", json!({"summary":"Added one project note."})),
            "evolver" => one(
                "propose_hypotheses",
                json!({"hypotheses":[{"title":"Add an evolution marker file","rationale":"scripted evidence","plan":"write EVOLVED.md","expected":"no metric change","files":["EVOLVED.md"]}]}),
            ),
            "absorber" => one(
                "absorb_report",
                json!({"summary":"scripted analysis","features":[{"name":"marker","description":"a marker feature","source_files":["README.md"],"value":"demonstrates absorb","fit":0.9,"target":"src/","port_plan":"write ABSORBED.md"}]}),
            ),
            "diagnose" => one(
                "diagnosis_report",
                json!({"cause":"Причина не найдена в фактах.","who":"unknown","steps":["Сопоставьте журнал и состояние проекта."],"evidence":"scripted","confidence":0.5}),
            ),
            "chat" => one(
                "chat_reply",
                json!({"reply":"Сценарный режим Arteliq.","actions":array(&op["chat_actions"])}),
            ),
            "replan" if op["replan"].is_object() => one("replan_decision", op["replan"].clone()),
            "replan" if run.user.contains("failure_class=\"environment\"") => {
                let checks = strings(&ctx.task["checks"])
                    .iter()
                    .map(|cmd| cmd.split_once(" && ").map_or("true", |(_, s)| s).to_owned())
                    .collect::<Vec<_>>();
                one(
                    "replan_decision",
                    json!({"action":"retry","rationale":"The original check needs a missing tool.","checks":checks,"guidance":"Verify the remaining checks."}),
                )
            }
            "replan" => one(
                "replan_decision",
                json!({"action":"retry","rationale":"Transient failure","guidance":"Read the criteria and verify each one with a command."}),
            ),
            other => bail!("Unknown offline scenario {other}"),
        };
        let tools = blocks.iter().any(|b| b["type"] == "tool_use");
        Ok(Response {
            blocks,
            model: "scripted".into(),
            usage: Some(Usage {
                input_tokens: 50 + 10 * messages.len() as u64,
                output_tokens: 40,
                ..Default::default()
            }),
            stop: if tools { "tool_use" } else { "end_turn" }.into(),
            reasoning: None,
        })
    }
}
