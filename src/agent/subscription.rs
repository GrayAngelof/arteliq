use super::*;
use super::{
    launch::Launch,
    rollout::Rollout,
    stream::{Attempt, Conversation},
};
use crate::{budget::Permit, mcp, process};
use std::{
    io::{BufReader, Write},
    process::{Child, Stdio},
    sync::mpsc::{self, TryRecvError},
    thread,
};
struct Guard(Child);
impl Drop for Guard {
    fn drop(&mut self) {
        process::kill_group(&mut self.0)
    }
}

struct Session<'a> {
    launch: Launch,
    log: Option<Rollout>,
    state: Conversation,
    route: &'a Route,
}
impl Session<'_> {
    fn pending(&mut self, a: &Attempt, force: bool) -> Option<Usage> {
        if let Some(final_usage) = a.usage {
            return Some(final_usage);
        }
        match &mut self.log {
            Some(log) => log
                .read(&self.state.totals.id, force)?
                .delta(self.state.totals.billed),
            None => a.partial,
        }
    }
    fn attempt(
        &mut self,
        run: &mut Invocation,
        out: &mut Outcome,
        prompt: String,
        number: u64,
        slot: Permit<'_>,
    ) -> Result<()> {
        let started = Instant::now();
        let mut attempt = Attempt::default();
        let mut cmd = self
            .launch
            .command(run, self.route, &self.state.totals.id)?;
        cmd.stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped());
        process::group(&mut cmd);
        let rt = self.route.runtime.as_str();
        let cfg = run.ctx.p.config.clone();
        let timeout = Duration::from_secs(
            cfg[rt]["timeout_s"]
                .as_u64()
                .unwrap_or(2400)
                .clamp(1, 86400),
        );
        let grace = Duration::from_secs(
            cfg[rt]["terminal_grace_s"]
                .as_u64()
                .unwrap_or(10)
                .clamp(1, 120),
        );
        let mut child = Guard(cmd.spawn().with_context(|| format!("Cannot start {rt}"))?);
        let mut stdin = child.0.stdin.take().unwrap();
        thread::spawn(move || {
            let _ = stdin.write_all(prompt.as_bytes());
        });
        let err = process::drain(child.0.stderr.take().unwrap(), 16_384);
        let mut stdout = BufReader::new(child.0.stdout.take().unwrap());
        let (tx, rx) = mpsc::sync_channel::<Result<Json>>(64);
        thread::spawn(move || {
            loop {
                match mcp::line(&mut stdout, 16_000_000) {
                    Ok(Some(line)) => {
                        if let Ok(v) = serde_json::from_slice(&line)
                            && tx.send(Ok(v)).is_err()
                        {
                            break;
                        }
                    }
                    Ok(None) => break,
                    Err(e) => {
                        let _ = tx.send(Err(e));
                        break;
                    }
                }
            }
        });
        let mut heartbeat = Instant::now();
        let mut terminal = None;
        let mut exited = None;
        let mut code = None;
        let mut checked = Instant::now();
        let outcome = (|| -> Result<()> {
            loop {
                run.ctx.stop.check()?;
                ensure!(
                    started.elapsed() < timeout,
                    "{rt} timed out after {}s",
                    timeout.as_secs()
                );
                let mut closed = false;
                for _ in 0..64 {
                    match rx.try_recv() {
                        Ok(frame) => self.state.event(frame?, &mut run.ctx, out, &mut attempt)?,
                        Err(TryRecvError::Disconnected) => {
                            closed = true;
                            break;
                        }
                        Err(TryRecvError::Empty) => break,
                    }
                }
                if run.ctx.terminal.is_none() {
                    ensure!(out.turns <= run.max_turns, "Agent turn limit reached");
                    if !attempt.failed.is_empty() {
                        bail!("{}", attempt.failed);
                    }
                }
                if let Some(request) = self.launch.bridge.next_request()? {
                    self.state.service(request, &mut run.ctx, out)?;
                }
                if run.ctx.terminal.is_some() {
                    let when = terminal.get_or_insert_with(Instant::now);
                    if when.elapsed() >= grace {
                        attempt.close_reason = "terminal_grace".into();
                        break;
                    }
                }
                if checked.elapsed() >= Duration::from_millis(160) {
                    checked = Instant::now();
                    if !attempt.completed
                        && run.ctx.terminal.is_none()
                        && slot.checkpoint(self.pending(&attempt, false).unwrap_or_default())?
                    {
                        attempt.close_reason = "budget".into();
                        bail!("Project budget exhausted in {rt}");
                    }
                }
                if heartbeat.elapsed() >= Duration::from_secs(5) {
                    if let Some(run_id) = run.ctx.run_id {
                        run.ctx.p.board.heartbeat(
                            run_id,
                            out.turns,
                            run.ctx.calls + out.tool_calls,
                        )?;
                    }
                    heartbeat = Instant::now();
                }
                if let Some(status) = child.0.try_wait()? {
                    code = status.code();
                    if closed
                        || exited.get_or_insert_with(Instant::now).elapsed()
                            >= Duration::from_millis(800)
                    {
                        break;
                    }
                }
                thread::sleep(Duration::from_millis(10));
            }
            Ok(())
        })();
        process::kill_group(&mut child.0);
        let stderr = err
            .recv_timeout(Duration::from_millis(500))
            .ok()
            .map_or_else(String::new, |(b, _)| {
                String::from_utf8_lossy(&b).into_owned()
            });
        let partial = self.pending(&attempt, true);
        let recovered =
            attempt.usage.is_none() && partial.is_some_and(|u| u.counted() > 0 || u.cached > 0);
        let usage = partial.unwrap_or_default();
        if attempt.usage.is_some() || recovered {
            self.state.totals.billed.add(usage);
            out.usage.add(usage);
            slot.settle(usage)?;
        } else {
            drop(slot);
        }
        let missing = attempt.usage.is_none();
        out.usage_missing |= missing;
        let reason = if !attempt.close_reason.is_empty() {
            attempt.close_reason.as_str()
        } else if run.ctx.stop.cancelled() {
            "stopped"
        } else if outcome.is_err() || !attempt.failed.is_empty() {
            "error"
        } else if run.ctx.terminal.is_some() {
            "terminal"
        } else if code != Some(0) {
            "exit"
        } else {
            "continuation"
        };
        run.ctx.event("agent/attempt",json!({"runtime":rt,"attempt":number,"resumed":number>1,"duration_s":started.elapsed().as_secs_f64(),"returncode":code,"reason":reason,"usage":usage,"usage_missing":missing,
           "usage_source":if recovered && rt == "claude_code" {"stream_partial"}else if recovered{"rollout_partial"}else if missing{"missing"}else{"cli"},"turn_completed":attempt.completed}))?;
        outcome?;
        ensure!(attempt.failed.is_empty(), "{rt} failed: {}", attempt.failed);
        if run.ctx.terminal.is_none() && code != Some(0) {
            bail!(
                "{rt} failed (exit {code:?}): {}",
                redact(tail(stderr.trim(), 800))
            );
        }
        ensure!(
            !missing || cfg.budget("max_total_tokens") == 0,
            "Token budget cannot be verified: missing {rt} counters"
        );
        Ok(())
    }
}
pub(super) fn execute(
    engine: &Engine,
    run: &mut Invocation,
    route: &Route,
    out: &mut Outcome,
) -> Result<()> {
    let p = run.ctx.p.clone();
    let launch = Launch::new(run, route)?;
    let max = p.config[&route.runtime]["max_resumes"]
        .as_u64()
        .unwrap_or(3)
        .min(20);
    let log = if launch.codex {
        Some(Rollout::new(&p.config, &launch.cwd)?)
    } else {
        None
    };
    let mut note = run.instructions(&route.runtime, &launch.cwd);
    note.push_str(launch.network_note(run)?);
    let mut prompt = format!(
        "<role_instructions>\n{}\n{}\n</role_instructions>\n\n{}",
        run.system, note, run.user
    );
    let mut session = Session {
        launch,
        log,
        state: Conversation::default(),
        route,
    };
    for i in 0..=max {
        let slot = engine.budget.admit(&p, &run.ctx.stop)?;
        session.attempt(run, out, prompt, i + 1, slot)?;
        if run.ctx.terminal.is_some() {
            return Ok(());
        }
        ensure!(
            !session.state.totals.id.is_empty(),
            "{} returned no session ID",
            route.runtime
        );
        if i == max {
            break;
        }
        run.ctx.event(
            "agent/continuation",
            json!({"runtime":route.runtime,"idle_turns":i+1,"reason":"no_terminal"}),
        )?;
        prompt = format!(
            "The task is unfinished. Continue from the last result. Call {} using the Arteliq MCP tools. Do not repeat unsuccessful actions.",
            run.finish_note(if session.launch.codex {
                ""
            } else {
                "mcp__artel__"
            })
        );
    }
    out.failure("stalled", format!("No terminal tool after {max} resumes"));
    Ok(())
}
