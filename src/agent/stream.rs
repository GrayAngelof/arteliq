//! Decode Codex JSONL and Claude Code stream-json. Calls handled by the MCP
//! bridge are logged at execution, never a second time from the client stream.
use super::rollout::Totals;
use super::*;
use crate::{mcp, policy};
use std::collections::HashMap;
#[derive(Default)]
pub(super) struct Conversation {
    pub totals: Totals,
    pub detector: Detector,
    pending: HashMap<String, (String, Option<String>)>,
    warned: bool,
}
#[derive(Default)]
pub(super) struct Attempt {
    pub usage: Option<Usage>,
    pub partial: Option<Usage>,
    messages: HashMap<String, Usage>,
    pub completed: bool,
    pub failed: String,
    pub close_reason: String,
}
impl Attempt {
    // A CLI can split an assistant message into several blocks carrying the
    // same message ID and cumulative counters. Charge only newly observed
    // tokens while waiting for the authoritative final result.
    fn observe_partial(&mut self, message: &Json) {
        let Some(mut u) = Usage::anthropic(&message["usage"]) else {
            return;
        };
        if let Some(id) = message["id"].as_str().filter(|s| !s.is_empty()) {
            let high = self.messages.entry(id.to_owned()).or_default();
            for (prior, next) in [
                (&mut high.input_tokens, &mut u.input_tokens),
                (&mut high.output_tokens, &mut u.output_tokens),
                (&mut high.cached, &mut u.cached),
            ] {
                let delta = next.saturating_sub(*prior);
                *prior += delta;
                *next = delta;
            }
        }
        self.partial.get_or_insert_default().add(u);
    }
}
impl Conversation {
    fn observe(&mut self, stage: Option<&str>, ctx: &ToolContext) -> Result<()> {
        match stage {
            Some("warn") => {
                self.warned = true;
                ctx.event("agent/loop_warning", json!({"note":LOOP_NOTE}))?;
            }
            Some("stop") => bail!("Agent loop detected: repeated operation without progress"),
            _ => {}
        }
        Ok(())
    }
    fn tool(&mut self, name: &str, input: &Json, ctx: &ToolContext) -> Result<()> {
        let stage = self
            .detector
            .tool(&format!("{name}:{}", sha(input.to_string())));
        self.observe(stage, ctx)
    }
    fn result(&mut self, name: &str, s: &str, edited: bool, ctx: &ToolContext) -> Result<()> {
        let stage = self
            .detector
            .outcome(fingerprint(&format!("{name}:{s}")), edited, false);
        self.observe(stage, ctx)
    }
    fn text(&mut self, s: &str, ctx: &ToolContext, out: &mut Outcome) -> Result<()> {
        if s.trim().is_empty() {
            return Ok(());
        }
        out.note(s);
        let stage = self.detector.text(s);
        self.observe(stage, ctx)
    }
    pub fn service(
        &mut self,
        req: mcp::Request,
        ctx: &mut ToolContext,
        out: &mut Outcome,
    ) -> Result<()> {
        if req.msg["method"] == "tools/list" {
            return req.send(&json!({"tools":ctx.specs()}));
        }
        let params = &req.msg["params"];
        let name = string(&params["name"]);
        let args = params.get("arguments").cloned().unwrap_or(json!({}));
        self.tool(name, &args, ctx)?;
        let reply = ctx.call(name, args)?;
        if ctx.terminal.is_none() {
            self.result(name, &reply.text, reply.edited, ctx)?;
        }
        let mut text = reply.text;
        if std::mem::take(&mut self.warned) {
            text.push('\n');
            text.push_str(LOOP_NOTE);
        }
        out.note(&format!("{name}: {}", clip(&text, 360)));
        let result = mcp::tool_result(&text, reply.is_error);
        if let Err(e) = req.send(&result)
            && ctx.terminal.is_none()
        {
            return Err(e);
        }
        Ok(())
    }
    pub fn event(
        &mut self,
        frame: Json,
        ctx: &mut ToolContext,
        out: &mut Outcome,
        a: &mut Attempt,
    ) -> Result<()> {
        let key = string(&frame["type"]);
        let item = &frame["item"];
        let kind = item["type"].as_str().unwrap_or(string(&item["item_type"]));
        let session = string(&frame["session_id"]);
        let msg = &frame["message"];
        match key {
            "thread.started" => self.totals.session(string(&frame["thread_id"])),
            "turn.completed" => {
                if a.completed {
                    return Ok(());
                }
                a.completed = true;
                a.usage = Usage::codex(&frame["usage"]).and_then(|u| {
                    self.totals
                        .delta(u, ctx.p.config["codex"]["usage_scope"] == "turn")
                });
                if a.usage.is_none() {
                    ctx.event("llm/error",json!({"error":"Missing, invalid or regressing Codex usage","runtime":"codex"}))?;
                }
            }
            "turn.failed" | "error" => {
                let text = frame["error"]["message"]
                    .as_str()
                    .or_else(|| frame["error"].as_str())
                    .or_else(|| msg.as_str())
                    .unwrap_or("Provider failure");
                a.failed = redact(clip(text, 1000));
            }
            "item.started" if kind == "command_execution" => {
                let cmd = string(&item["command"]);
                check_command(ctx, cmd)?;
            }
            "item.completed" => self.codex_item(item, kind, ctx, out, a)?,
            "system" if frame["subtype"] == "init" => {
                self.totals.session(session);
                if let Some(m) = frame["model"].as_str() {
                    out.model = m.into();
                }
            }
            "assistant" => self.claude_assistant(msg, ctx, out, a)?,
            "user" => self.claude_results(msg, ctx)?,
            "result" if !a.completed => {
                self.totals.session(session);
                a.completed = true;
                a.usage = Usage::anthropic(&frame["usage"]).map(|mut u| {
                    u.cost_usd = frame["total_cost_usd"].as_f64().unwrap_or_default().max(0.);
                    u
                });
                if flag(&frame["is_error"]) {
                    a.failed = redact(clip(string(&frame["result"]), 1000));
                }
            }
            _ => {}
        }
        Ok(())
    }
    fn codex_item(
        &mut self,
        item: &Json,
        kind: &str,
        ctx: &mut ToolContext,
        out: &mut Outcome,
        a: &mut Attempt,
    ) -> Result<()> {
        let id = string(&item["id"]);
        let mut blocks = vec![];
        match kind {
            "agent_message" => {
                let s = string(&item["text"]);
                self.text(s, ctx, out)?;
                blocks.push(text(clip(s, 3000)));
            }
            "command_execution" => {
                let cmd = string(&item["command"]);
                check_command(ctx, cmd)?;
                let args = json!({"command":cmd});
                let output = string(&item["aggregated_output"]);
                let failed = item["exit_code"].as_i64().is_some_and(|n| n != 0);
                ctx.outputs.push(window(&redact(output), 3000, "\n…{n}…\n"));
                self.external(ctx, out, "shell", &args, output, failed)?;
                blocks.push(json!({"type":"tool_use","id":id,"name":"shell","input":{"command":clip(cmd,600)}}));
            }
            "file_change" => {
                let args = json!({"changes":item["changes"]});
                if item["status"] != "failed" {
                    for ch in array(&item["changes"]) {
                        if let Some(s) = ch["path"].as_str() {
                            ctx.edited.push(s.into());
                        }
                    }
                }
                self.external(
                    ctx,
                    out,
                    "apply_patch",
                    &args,
                    string(&item["status"]),
                    item["status"] == "failed",
                )?;
                blocks.push(json!({"type":"tool_use","name":"apply_patch","id":id}));
            }
            "mcp_tool_call" => blocks.push(json!({"type":"tool_use","name":item["tool"],"id":id})),
            "web_search" => {
                let args = json!({"query":item["query"]});
                self.external(ctx, out, "web_search", &args, "", false)?;
                blocks.push(json!({"type":"tool_use","name":"web_search","id":id}));
            }
            "error" => a.failed = redact(clip(string(&item["message"]), 1000)),
            _ => {}
        }
        if !blocks.is_empty() {
            out.turns += 1;
            ctx.event("llm/response",json!({"turn":out.turns,"runtime":"codex","model":out.model,"blocks":blocks,"stop_reason":if kind=="agent_message"{"end_turn"}else{"tool_use"}}))?;
        }
        Ok(())
    }
    fn claude_assistant(
        &mut self,
        msg: &Json,
        ctx: &mut ToolContext,
        out: &mut Outcome,
        a: &mut Attempt,
    ) -> Result<()> {
        if let Some(m) = msg["model"].as_str() {
            out.model = m.into();
        }
        let mut blocks = vec![];
        for b in array(&msg["content"]) {
            match string(&b["type"]) {
                "text" => {
                    let s = string(&b["text"]);
                    self.text(s, ctx, out)?;
                    blocks.push(text(clip(s, 3000)));
                }
                "tool_use" => {
                    let name = string(&b["name"]);
                    let input = &b["input"];
                    blocks.push(json!({"name":name,"id":b["id"],"type":"tool_use"}));
                    if name.starts_with("mcp__artel__") {
                        continue;
                    }
                    self.tool(name, input, ctx)?;
                    out.tool_calls += 1;
                    let edited = matches!(name, "Write" | "Edit" | "MultiEdit");
                    let path = input["file_path"]
                        .as_str()
                        .filter(|_| edited)
                        .map(str::to_owned);
                    if name == "Bash" {
                        check_command(ctx, string(&input["command"]))?;
                    }
                    self.pending
                        .insert(string(&b["id"]).to_owned(), (name.to_owned(), path));
                    ctx.event(
                        "tool/call",
                        json!({"tool":name,"input":short_args(input),"runtime":"claude_code"}),
                    )?;
                }
                _ => {}
            }
        }
        if !blocks.is_empty() {
            out.turns += 1;
            ctx.event("llm/response",json!({"turn":out.turns,"runtime":"claude_code","model":out.model,"blocks":blocks,"stop_reason":msg["stop_reason"],"usage":msg["usage"]}))?;
        }
        a.observe_partial(msg);
        Ok(())
    }
    fn claude_results(&mut self, msg: &Json, ctx: &mut ToolContext) -> Result<()> {
        for b in array(&msg["content"]) {
            if b["type"] != "tool_result" {
                continue;
            }
            let Some((name, path)) = self.pending.remove(string(&b["tool_use_id"])) else {
                continue;
            };
            let s = b["content"].as_str().map(str::to_owned).unwrap_or_else(|| {
                array(&b["content"])
                    .iter()
                    .map(|v| string(&v["text"]))
                    .collect::<String>()
            });
            let safe = redact(&s);
            if name == "Bash" {
                ctx.outputs.push(window(&safe, 3000, "\n…{n}…\n"));
            }
            let failed = flag(&b["is_error"]);
            let changed = path.filter(|_| !failed);
            self.result(&name, &s, changed.is_some(), ctx)?;
            ctx.edited.extend(changed);
            ctx.event("tool/result",json!({"tool":name,"output":window(&safe,1800,"\n…{n}…\n"),"is_error":failed,"redacted":safe!=s}))?;
        }
        Ok(())
    }
    fn external(
        &mut self,
        ctx: &ToolContext,
        out: &mut Outcome,
        name: &str,
        args: &Json,
        s: &str,
        failed: bool,
    ) -> Result<()> {
        out.tool_calls += 1;
        self.tool(name, args, ctx)?;
        let edited = name == "apply_patch" && !failed;
        ctx.event(
            "tool/call",
            json!({"tool":name,"input":short_args(args),"runtime":"codex"}),
        )?;
        let safe = redact(s);
        ctx.event("tool/result",json!({"tool":name,"output":window(&safe,1800,"\n…{n}…\n"),"is_error":failed,"redacted":safe!=s}))?;
        self.result(name, s, edited, ctx)?;
        out.note(&format!("{name}: {}", clip(&safe, 400)));
        Ok(())
    }
}
fn short_args(args: &Json) -> Json {
    let mut out = args.clone();
    if let Some(fields) = out.as_object_mut() {
        for v in fields.values_mut() {
            if let Some(s) = v.as_str() {
                *v = json!(clip(s, 1200));
            }
        }
    }
    out
}
fn check_command(ctx: &ToolContext, cmd: &str) -> Result<()> {
    if ctx.blocking {
        let (score, why) = crate::guardian::command(cmd);
        ensure!(score < crate::guardian::HIGH, "Command denied: {why}");
    }
    policy::enforce(
        &ctx.p.config,
        Some(&ctx.p.root),
        cmd,
        "subscription",
        Some(&ctx.p.log),
    )
}
