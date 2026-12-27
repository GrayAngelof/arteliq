"""The agent loop shared by every role.

A loop ends only through a terminal tool (``task_submit``, ``review_verdict`` …).
A turn that ends without one gets the continuation prompt (Prime Agent goal
continuation); ``NO_PROGRESS_CAP`` consecutive turns without any tool call end the
run as ``stalled`` so the manager can back off and retry with a fresh context.
Every request and response is written to the event log.

``LoopDetector`` watches for unchanged one-, two- and three-call cycles or
the same 50-character chunk of text over and over. The first detection injects a
corrective note; a recurrence ends the run as ``stalled`` with error ``loop``.
"""

from __future__ import annotations

import json
import threading
from dataclasses import dataclass, field
from typing import Any

from .contracts import REQUIRED_FIELDS, Event
from .contracts._base import ContractError
from .plugins.llm_providers import LLMError
from .prompts import continuation_for
from .tooling import ToolContext, ToolError, present_output

NO_PROGRESS_CAP = 3
TOOL_LOOP_THRESHOLD = 5      # identical consecutive tool calls that count as a loop
TEXT_CHUNK_SIZE = 50         # characters per hashed chunk of assistant text
TEXT_LOOP_THRESHOLD = 10     # repeats of one chunk that count as a loop
TEXT_HISTORY_CAP = 20_000    # characters of assistant text kept for chunk analysis
LOOP_NOTE = ("System note: you are repeating yourself ({what}). Stop and change your approach: use a different "
             "tool or different arguments, or finish with the terminal tool. If you repeat this again the run "
             "will be ended.")
_llm_lock = threading.Lock()

# Context compaction: adapted from OpenCode's session/compaction.ts (https://github.com/anomalyco/opencode),
# MIT License, Copyright (c) opencode contributors. Stage 1 prunes old tool outputs (cf. prune/PRUNE_PROTECT),
# stage 2 summarizes the head of the conversation and keeps the most recent turns.
COMPACT_PRUNE_TOKENS = 60_000       # estimated tokens above which old tool results are cleared
COMPACT_SUMMARIZE_TOKENS = 120_000  # estimated tokens above which the conversation head is summarized
COMPACT_KEEP_TURNS = 2              # most recent assistant turns kept verbatim
PRUNED_PLACEHOLDER = "[old tool result cleared to save context]"
_SUMMARY_PROMPT = ("Summarize the conversation so far for an agent that will continue the work: the goal, what was "
                   "done, key findings, files touched, and what remains. Be concise and factual.")


def _blocks(content: Any) -> list:
    return content if isinstance(content, list) else []


def estimate_tokens(messages: list) -> int:
    """Rough token estimate (about 4 characters per token) of a message list."""
    return len(json.dumps(messages, default=str)) // 4


def _recent_start(messages: list, keep_turns: int) -> int:
    """Index of the assistant message that starts the last ``keep_turns`` turns, or 0 if there are fewer."""
    idx = [i for i, m in enumerate(messages) if m.get("role") == "assistant"]
    return idx[-keep_turns] if len(idx) > keep_turns else 0


def prune_tool_results(messages: list, keep_turns: int = COMPACT_KEEP_TURNS) -> tuple[list, int]:
    """Replace tool_result contents older than the last ``keep_turns`` turns with a placeholder.

    Returns (new messages, number of results cleared). tool_use_id, is_error and message structure are kept.
    """
    cut = _recent_start(messages, keep_turns)
    cleared = 0
    out = []
    for i, m in enumerate(messages):
        if i >= cut or not any(isinstance(b, dict) and b.get("type") == "tool_result" for b in _blocks(m["content"])):
            out.append(m)
            continue
        blocks = []
        for b in m["content"]:
            if isinstance(b, dict) and b.get("type") == "tool_result" and b.get("content") != PRUNED_PLACEHOLDER:
                b = {**b, "content": PRUNED_PLACEHOLDER}
                cleared += 1
            blocks.append(b)
        out.append({**m, "content": blocks})
    return out, cleared


def _render(messages: list, limit: int = 400) -> str:
    lines = []
    for m in messages:
        c = m["content"]
        if isinstance(c, str):
            lines.append(f"{m['role'].upper()}: {_short(c, limit)}")
            continue
        for b in _blocks(c):
            if not isinstance(b, dict):
                b = {"type": getattr(b, "type", ""), "text": getattr(b, "text", ""), "name": getattr(b, "name", ""),
                     "input": getattr(b, "input", "")}
            if b.get("type") == "text" and b.get("text"):
                lines.append(f"{m['role'].upper()}: {_short(b['text'], limit)}")
            elif b.get("type") == "tool_use":
                lines.append(f"TOOL_CALL {b.get('name')}({_short(b.get('input'), 200)})")
            elif b.get("type") == "tool_result":
                lines.append(f"TOOL_RESULT: {_short(b.get('content'), 200)}")
    return "\n".join(lines)


def compact_messages(messages: list, summarize=None, keep_turns: int = COMPACT_KEEP_TURNS) -> list | None:
    """Summarize everything before the last ``keep_turns`` turns into the first user message.

    ``summarize(transcript) -> str`` may call an LLM; on failure or empty output a deterministic transcript
    digest is used. The kept tail starts at an assistant message, so tool_use/tool_result pairs stay valid.
    Returns None when there is nothing to compact.
    """
    cut = _recent_start(messages, keep_turns)
    if cut < 2:
        return None
    transcript = _render(messages[1:cut])
    summary = ""
    if summarize is not None:
        try:
            summary = (summarize(transcript) or "").strip()
        except Exception:
            summary = ""
    if not summary:
        summary = _short(transcript, 6000)
    first = messages[0]["content"]
    goal = [{"type": "text", "text": first}] if isinstance(first, str) else list(first)
    goal.append({"type": "text", "text": "Summary of earlier work (older context was compacted):\n" + summary})
    return [{"role": "user", "content": goal}] + messages[cut:]


class LoopDetector:
    """Spot repeated tool calls and repeated text; each ``observe_*`` returns None, "warn" or "stop".

    Derived from Qwen Code's loopDetectionService.ts (https://github.com/QwenLM/qwen-code),
    Copyright Qwen Team, licensed under the Apache License, Version 2.0: the consecutive
    identical tool-call counter (threshold 5) and the 50-char chunk repetition check
    (threshold 10, chunks clustered within 1.5 chunk lengths on average).
    The first detection of a kind warns; a recurrence after the warning stops the run.
    """

    def __init__(self) -> None:
        self._tool_key: str | None = None
        self._tool_count = 0
        self._results: list[int] = []
        self._result_lock = threading.Lock()
        self._tool_warned = False
        self._text_warned = False
        self._reset_text()

    def _reset_text(self) -> None:
        self._text = ""
        self._chunks: dict[str, list[int]] = {}

    def observe_tool(self, name: str, args: Any) -> str | None:
        key = f"{name}:{json.dumps(args, sort_keys=True, default=str)}"
        if key != self._tool_key:
            self._tool_key, self._tool_count, self._tool_warned = key, 1, False
            return None
        self._tool_count += 1
        if self._tool_warned:
            return "stop"
        if self._tool_count >= TOOL_LOOP_THRESHOLD:
            self._tool_warned = True
            return "warn"
        return None

    def observe_result(self, name: str, args: Any, text: str, failed: bool, *, single=True) -> str | None:
        """Bounded history of calls AND outcomes. A changing poll or an edit breaks a cycle."""
        key = hash((name, json.dumps(args, sort_keys=True, default=str), text, failed))
        with self._result_lock:
            if not failed and name in ("apply_patch", "edit_file", "write_file"):
                self._results.clear()
                return None
            if not single and self._results and self._results[-1] != key:
                self._tool_count, self._tool_warned = 1, False
            self._results = [*self._results[-11:], key]
            for period in range(1 if single else 2, 4):
                stage = self._cycle(period)
                if stage:
                    return stage
        return None

    def _cycle(self, period: int) -> str | None:
        block = self._results[-period:]
        if period > 1 and len(set(block)) == 1:
            return None
        repeats = TOOL_LOOP_THRESHOLD if period == 1 else 3
        if self._results[-period * (repeats + 1):] == block * (repeats + 1):
            return "stop"
        if self._results[-period * repeats:] == block * repeats:
            return "warn"
        return None

    def observe_text(self, text: str) -> str | None:
        start = len(self._text)
        self._text += text
        if len(self._text) > TEXT_HISTORY_CAP:
            self._text = self._text[-TEXT_HISTORY_CAP // 2:]
            self._chunks, start = {}, 0
        looped = False
        for i in range(max(0, start - TEXT_CHUNK_SIZE + 1), len(self._text) - TEXT_CHUNK_SIZE + 1):
            chunk = self._text[i:i + TEXT_CHUNK_SIZE]
            if len(set(chunk)) <= 2:     # separators such as "-----" are not a loop
                continue
            seen = self._chunks.setdefault(chunk, [])
            if seen and seen[-1] >= i:
                continue
            seen.append(i)
            if len(seen) >= TEXT_LOOP_THRESHOLD:
                recent = seen[-TEXT_LOOP_THRESHOLD:]
                if (recent[-1] - recent[0]) / (TEXT_LOOP_THRESHOLD - 1) <= TEXT_CHUNK_SIZE * 1.5:
                    looped = True
                    break
        if not looped:
            return None
        self._reset_text()
        if self._text_warned:
            return "stop"
        self._text_warned = True
        return "warn"


def journal_agent_event(log, kind: str, **payload: Any) -> dict | None:
    """Append an agent event to the journal only if it satisfies the Event contract (artel/contracts/events.py).
    An invalid event is never written: a ``contract/violation`` (event_kind, missing fields, problem, actor) takes its
    place and the run goes on. Returns the written event, or None when it was rejected."""
    try:
        Event.from_dict({"seq": 0, "ts": 0.0, "kind": kind, **payload})
    except ContractError as exc:
        missing = [f for f in REQUIRED_FIELDS.get(kind, ()) if f not in payload]
        log.append("contract/violation", actor=payload.get("actor"), event_kind=kind, missing=missing,
                   problem=str(exc)[:300])
        return None
    return log.append(kind, **payload)


@dataclass
class Outcome:
    status: str                      # terminal | stalled | turn_limit | refused | error | budget | stopped
    terminal: tuple | None = None
    turns: int = 0
    tool_calls: int = 0
    usage: dict = field(default_factory=lambda: {"input_tokens": 0, "output_tokens": 0, "cached": 0})
    digest: list = field(default_factory=list)
    error: str = ""
    cost_usd: float = 0.0
    review_revision: str = ""  # set by the manager, never taken from a tool payload

    @property
    def name(self) -> str | None:
        return self.terminal[0] if self.terminal else None

    @property
    def payload(self) -> dict:
        return self.terminal[1] if self.terminal else {}

    def digest_text(self, limit: int = 30_000) -> str:
        text = "\n".join(self.digest)
        return text if len(text) <= limit else text[: limit // 3] + "\n…\n" + text[-2 * limit // 3:]


def get_llm(kernel, role: str | None = None) -> tuple[Any, str | None]:
    """The provider for a role and an optional model override.

    ``provider_by_role`` routes a role to another provider; names in ``providers`` are
    OpenAI-compatible endpoints (e.g. a local llama.cpp server with Gemma or Qwen).
    """
    cfg = kernel.config
    name = (cfg.get("provider_by_role") or {}).get(role or "", cfg.get("provider", "anthropic"))
    spec = (cfg.get("providers") or {}).get(name)
    with _llm_lock:
        key = f"llm:{name}"
        llm = kernel.get(key)
        if llm is None:
            if spec:
                from .plugins.llm_providers import OpenAICompatProvider

                llm = OpenAICompatProvider({"openai_compat": spec})
            elif name == cfg.get("provider", "anthropic"):
                llm = kernel.get("llm") or kernel.get("llm_factory")()
            else:
                from .plugins.llm_providers import PROVIDERS

                llm = PROVIDERS[name](cfg)
            kernel.provide(key, llm)
        return llm, (spec or {}).get("model")


def _short(obj: Any, n: int = 240) -> str:
    s = obj if isinstance(obj, str) else json.dumps(obj, ensure_ascii=False)
    return s if len(s) <= n else s[:n] + "…"


def execute_tool(kernel, ctx: ToolContext, name: str, args: dict) -> tuple[str, bool]:
    spec = kernel.tools.get(name)
    if spec is None or ctx.role not in spec.roles:
        return f"unknown tool {name!r} for role {ctx.role}", True
    if "_invalid_json" in args:   # the provider could not parse the model's arguments: the tool never sees them
        return (f"tool-call arguments were not valid JSON ({_short(str(args['_invalid_json']), 200)}); "
                f"the call was NOT run. Send it again with valid JSON arguments."), True
    missing = [k for k in spec.input_schema.get("required", []) if k not in args]
    if missing:
        return f"missing required arguments: {missing}", True

    def final(c: dict) -> tuple[str, bool]:
        try:
            return str(spec.fn(ctx, **c["args"])), False
        except ToolError as exc:
            return str(exc), True
        except TypeError as exc:
            return f"bad arguments: {exc}", True
        except Exception as exc:
            return f"tool crashed: {exc!r}", True

    return kernel.waterfall("tool/execute", {"name": name, "args": args, "ctx": ctx}, final)


def run_loop(
    kernel,
    project,
    *,
    role: str,
    system: str,
    first_user: str,
    ctx: ToolContext,
    max_turns: int,
    purpose: str,
    persona=None,
    stop_event: threading.Event | None = None,
    tool_names: list | None = None,
) -> Outcome:
    run = _NativeRun(kernel, project, role, system, first_user, ctx, purpose, persona, tool_names)
    return run.drive(max_turns, stop_event)


class _NativeRun:
    """One native model conversation. Its usage includes context summarization."""

    def __init__(self, kernel, project, role, system, first_user, ctx, purpose, persona, tool_names):
        self.kernel, self.project, self.role, self.ctx = kernel, project, role, ctx
        self.system, self.purpose = system, purpose
        self.llm, model_override = get_llm(kernel, role)
        self.specs = kernel.tools_for(role, tool_names)
        self.tools = [s.schema() for s in self.specs]
        self.model = model_override or project.model_for(role, persona)
        self.effort = ctx.state.get("effort") or project.effort_for(role, persona)
        self.max_tokens = int(kernel.config.get("max_tokens", 16000))
        self.actor = persona.name if persona else role
        self.task_id = (ctx.task or {}).get("id")
        self.out = Outcome(status="turn_limit")
        self.messages: list[dict] = [{"role": "user", "content": first_user}]
        journal_agent_event(
            project.log,
            "agent/start",
            actor=self.actor,
            role=role,
            purpose=purpose,
            task_id=self.task_id,
            model=self.model,
            effort=self.effort,
            system=system,
            user=first_user,
            tools=[t["name"] for t in self.tools],
        )
        self.seen_comments = len(project.board.comments(self.task_id)) if self.task_id else 0
        self.idle_turns = 0
        self.usage_missing = False
        self.detector = LoopDetector()

    def account(self, resp):
        for k in ("input_tokens", "output_tokens", "cached"):
            self.out.usage[k] = self.out.usage.get(k, 0) + resp.usage.get(k, 0)
        if not resp.usage:  # the provider reported nothing for this response: the totals are incomplete
            self.usage_missing = True
        from .analytics import cost_usd as _price

        cost = _price(resp.model, resp.usage.get("input_tokens", 0), resp.usage.get("output_tokens", 0)) or 0.0
        self.out.cost_usd += cost
        self.project.add_usage(
            resp.usage.get("input_tokens", 0),
            resp.usage.get("output_tokens", 0),
            cost_usd=cost,
            cached=resp.usage.get("cached", 0),
        )

    def loop_event(self, loop_kind: str, stage: str, **details: Any) -> None:
        self.project.log.append(
            "agent/loop", actor=self.actor, task_id=self.task_id, loop_kind=loop_kind, stage=stage, details=details
        )

    def compact(self):
        threshold = int(self.kernel.config.get("compact_prune_tokens", COMPACT_PRUNE_TOKENS))
        if estimate_tokens(self.messages) > threshold:
            self.messages, cleared = prune_tool_results(self.messages)
            if cleared:
                self.project.log.append(
                    "agent/compaction",
                    actor=self.actor,
                    task_id=self.task_id,
                    stage="prune",
                    cleared=cleared,
                    tokens=estimate_tokens(self.messages),
                )
            if estimate_tokens(self.messages) > int(
                self.kernel.config.get("compact_summarize_tokens", COMPACT_SUMMARIZE_TOKENS)
            ):

                def _summarize(transcript: str) -> str:
                    r = self.llm.chat(
                        system=_SUMMARY_PROMPT,
                        messages=[{"role": "user", "content": transcript}],
                        tools=[],
                        model=self.model,
                        effort=self.effort,
                        max_tokens=2000,
                        purpose="compaction",
                    )
                    self.account(r)
                    self.project.log.append(
                        "agent/summary_usage", actor=self.actor, task_id=self.task_id, usage=r.usage
                    )
                    return "\n".join(b["text"] for b in r.blocks if b["type"] == "text")

                before = len(self.messages)
                compacted = compact_messages(self.messages, _summarize)
                if compacted:
                    self.messages = compacted
                    self.project.log.append(
                        "agent/compaction",
                        actor=self.actor,
                        task_id=self.task_id,
                        stage="summarize",
                        messages_before=before,
                        messages_after=len(self.messages),
                        tokens=estimate_tokens(self.messages),
                    )
                    return True
        return False

    def request(self, turn):
        req = {
            "system": self.system,
            "messages": self.messages,
            "tools": self.tools,
            "model": self.model,
            "effort": self.effort,
            "max_tokens": self.max_tokens,
            "purpose": self.purpose,
        }
        try:
            resp = self.kernel.waterfall("llm/request", req, lambda c: self.llm.chat(**c))
        except LLMError as exc:
            self.out.status, self.out.error = "error", str(exc)
            journal_agent_event(self.project.log, "llm/error", actor=self.actor, task_id=self.task_id, error=str(exc))
            return None
        self.out.turns = turn
        self.account(resp)
        journal_agent_event(
            self.project.log,
            "llm/response",
            actor=self.actor,
            role=self.role,
            task_id=self.task_id,
            turn=turn,
            model=resp.model,
            stop_reason=resp.stop_reason,
            usage=resp.usage,
            blocks=resp.blocks,
        )
        if self.ctx.run_id:
            self.project.board.heartbeat(
                self.ctx.run_id,
                turns=turn,
                tool_calls=self.out.tool_calls,
                tokens_in=self.out.usage["input_tokens"],
                tokens_out=self.out.usage["output_tokens"],
            )
        self.messages.append({"role": "assistant", "content": resp.raw_content})
        for b in resp.blocks:
            if b["type"] == "text" and b["text"].strip():
                self.out.digest.append(f"ASSISTANT: {_short(b['text'], 600)}")

        if resp.stop_reason == "refusal":
            self.out.status, self.out.error = "refused", "model declined the request"
            return None

        return resp

    def check_text(self, resp, notes):
        for b in resp.blocks:
            if b["type"] == "text" and (verdict := self.detector.observe_text(b["text"])):
                self.loop_event("text", verdict, chunk_size=TEXT_CHUNK_SIZE, repeats=TEXT_LOOP_THRESHOLD)
                if verdict == "stop":
                    self.out.status, self.out.error = "stalled", "loop: repeated text"
                    break
                notes.append(LOOP_NOTE.format(what="the same text keeps recurring"))

    def truncated(self, uses, turn, notes):
        # cut mid-response: the call's arguments may be incomplete, so none of them runs. Each tool_use still
        # gets its tool_result (the API rejects an unanswered one), then the model is asked to finish.
        self.project.log.append(
            "agent/truncated_tools", actor=self.actor, task_id=self.task_id, turn=turn, tools=[b["name"] for b in uses]
        )
        self.messages.append(
            {
                "role": "user",
                "content": [
                    {
                        "type": "tool_result",
                        "tool_use_id": b["id"],
                        "is_error": True,
                        "content": "NOT run: your response was truncated at the token limit, so this call may be "
                        "incomplete.",
                    }
                    for b in uses
                ]
                + [
                    {
                        "type": "text",
                        "text": "\n\n".join(
                            [
                                "Your output was cut off at the token limit and the tool calls in it were not run. Continue "
                                "and repeat the call(s); put large content into files in smaller pieces."
                            ]
                            + notes
                        ),
                    }
                ],
            }
        )

    def invoke(self, b):
        self.out.tool_calls += 1
        journal_agent_event(
            self.project.log,
            "tool/call",
            actor=self.actor,
            task_id=self.task_id,
            tool=b["name"],
            input=b["input"],
            call_id=b["id"],
        )
        text, is_error = execute_tool(self.kernel, self.ctx, b["name"], b["input"])
        journal_agent_event(
            self.project.log,
            "tool/result",
            actor=self.actor,
            task_id=self.task_id,
            tool=b["name"],
            call_id=b["id"],
            is_error=is_error,
            output=text[:4000],
        )
        self.out.digest.append(
            f"TOOL {b['name']}({_short(b['input'])}) -> {'ERROR ' if is_error else ''}{_short(text, 300)}"
        )
        return text, is_error

    def repeated_result(self, b, text, is_error, notes):
        stage = self.detector.observe_result(b["name"], b["input"], text, is_error, single=False)
        if stage and not self.ctx.terminal:
            self.loop_event("tool", stage, tool=b["name"], input=_short(b["input"]))
            if stage == "stop":
                self.out.status, self.out.error = "stalled", "loop: repeated tool cycle"
                return True
            notes.append(LOOP_NOTE.format(what="unchanged tool cycle"))
        return False

    def respond(self, results, notes):
        content: list[dict] = results
        if self.task_id:
            comments = self.project.board.comments(self.task_id)
            fresh = [c for c in comments[self.seen_comments :] if c["author"] == "human"]
            self.seen_comments = len(comments)
            if fresh:
                content = results + [
                    {"type": "text", "text": "Message from the human operator:\n" + "\n".join(c["body"] for c in fresh)}
                ]
        content = content + [{"type": "text", "text": n} for n in notes]
        self.messages.append({"role": "user", "content": content})

    def tools_step(self, uses, notes):
        self.idle_turns = 0
        results = []
        for b in uses:
            if verdict := self.detector.observe_tool(b["name"], b["input"]):
                self.loop_event("tool", verdict, tool=b["name"], input=_short(b["input"]), count=TOOL_LOOP_THRESHOLD)
                if verdict == "stop":
                    self.out.status, self.out.error = "stalled", f"loop: repeated tool call {b['name']}"
                    return
                notes.append(LOOP_NOTE.format(what=f"identical {b['name']} calls"))
            text, is_error = self.invoke(b)
            if self.repeated_result(b, text, is_error, notes):
                return
            results.append(
                {
                    "type": "tool_result",
                    "tool_use_id": b["id"],
                    "content": present_output(self.ctx, b["name"], text),
                    "is_error": is_error,
                }
            )
        self.respond(results, notes)
        if self.ctx.terminal:
            self.out.status, self.out.terminal = "terminal", self.ctx.terminal

    def idle(self, resp, notes):
        if resp.stop_reason == "max_tokens":
            self.messages.append(
                {
                    "role": "user",
                    "content": "\n\n".join(
                        [
                            "Your output was cut off at the token limit. Continue, and put large content into files with "
                            "tools."
                        ]
                        + notes
                    ),
                }
            )
            return
        self.idle_turns += 1
        if self.idle_turns >= NO_PROGRESS_CAP:
            self.out.status, self.out.error = "stalled", f"{self.idle_turns} consecutive turns without tool use"
            return
        self.project.log.append(
            "agent/continuation", actor=self.actor, task_id=self.task_id, idle_turns=self.idle_turns
        )
        self.messages.append({"role": "user", "content": "\n\n".join([continuation_for(self.specs)] + notes)})

    def advance(self, resp, turn):
        notes: list[str] = []
        self.check_text(resp, notes)
        if self.out.error:
            return
        uses = [b for b in resp.blocks if b["type"] == "tool_use"]
        if uses and resp.stop_reason == "max_tokens":
            self.truncated(uses, turn, notes)
        elif uses:
            self.tools_step(uses, notes)
        else:
            self.idle(resp, notes)

    def exhausted(self):
        budget = self.kernel.get("budget")
        reason = budget(self.project) if budget else None
        if reason:
            self.out.status, self.out.error = "budget", reason
        return bool(reason)

    def ready(self):
        if self.exhausted():
            return False
        return not self.compact() or not self.exhausted()

    def drive(self, max_turns, stop_event):
        for turn in range(1, max_turns + 1):
            if stop_event and stop_event.is_set():
                self.out.status = "stopped"
                break
            if not self.ready():
                break
            resp = self.request(turn)
            if resp is None:
                break
            self.advance(resp, turn)
            if self.out.error or self.out.terminal:
                break

        self.finish()
        return self.out

    def finish(self):
        journal_agent_event(
            self.project.log,
            "agent/end",
            actor=self.actor,
            role=self.role,
            purpose=self.purpose,
            task_id=self.task_id,
            status=self.out.status,
            terminal=self.out.name,
            turns=self.out.turns,
            tool_calls=self.out.tool_calls,
            usage=self.out.usage,
            error=self.out.error,
            **({"usage_missing": True} if self.usage_missing else {}),
        )


def budget_guard(config: dict):
    from .budget import Budget

    return Budget(config)
