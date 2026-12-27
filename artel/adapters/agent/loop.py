"""The agent loop both CLI runtimes share (Claude Code, Codex): written once, driven by a codec module.

A codec (artel/adapters/agent/claude_code.py, codex.py) knows one CLI: its settings, environment, arguments and how to
turn one stdout line into :class:`AgentEvent` objects. This module does the rest: the Arteliq tool bridge (MCP proxy),
process start in its own group with a stderr tail and a timeout kill, the stdout line loop, mirroring of the events
into the project journal, the policy gate, loop detection, the terminal tool and its usage grace, resume attempts and
the :class:`Outcome` the callers use.

Codec interface (module attributes): NAME, LABEL, DEFAULTS, INSTALL_HINT, NO_SESSION, OK_EXIT, TRACK_STOP, LOG_ROLE,
GATE_TOOL, SHELL_TOOL, STRIP_STDERR, [TERMINAL_GRACE_S]; settings(config), prepare(run), note(run), first_prompt(),
start_info(run), model_seen(cc), launch(run), parse(line), loop_msg(name, input), [sandbox_recover(cc, text)].
Data keys of AgentEvent the loop understands: text/tool_call "response" ({"n", "fields"} on the first event of one
model response), tool_call "bridged"/"label"/"turn"/"observe"/"edited"/"phase", tool_result "digest"/"sandbox_broken",
usage "cached"/"cost_usd", end "detail", error "fatal", command "phase".
"""

from __future__ import annotations

import codecs
import hmac
import io
import json
import os
import secrets
import selectors
import subprocess
import sys
import tempfile
import threading
import time
import uuid
from collections.abc import Callable
from contextlib import nullcontext
from http.server import BaseHTTPRequestHandler
from pathlib import Path

from ... import policy
from ...agent import LoopDetector, Outcome, _short, execute_tool, journal_agent_event
from ...budget import Budget
from ...contracts._base import thaw
from ...prompts import continuation_for
from ...tooling import ToolContext, present_output
from ...tools import StderrTail, group_popen_kwargs, terminate_tree
from .codex_usage import Rollout, delta

# The CLIs ship better versions of these; do not expose Arteliq's duplicates.
NATIVE_DUPLICATES = {"bash", "read_file", "write_file", "edit_file", "list_files"}
BROKEN_KEY = "codex_sandbox_broken"  # ctx.state key: the CLI's own sandbox failed to start a command


BRIDGE_DRAIN_S = 2.0  # the longest the bridge waits for the stdout reader to catch up before judging a tool


ERROR_BROKEN_PIPE = 109
_peek = None  # kernel32.PeekNamedPipe with declared types, built on first use (Windows)


def _peek_named_pipe():
    global _peek
    if _peek is None:
        import ctypes
        from ctypes import wintypes

        fn = ctypes.WinDLL("kernel32", use_last_error=True).PeekNamedPipe
        fn.argtypes = [wintypes.HANDLE, wintypes.LPVOID, wintypes.DWORD, wintypes.LPDWORD, wintypes.LPDWORD,
                       wintypes.LPDWORD]
        fn.restype = wintypes.BOOL
        _peek = fn
    return _peek


def _pipe_available(fd: int) -> int:
    """Bytes a read on the pipe would return at once; 0 when none; -1 at end of file (the writer is gone).

    Windows: a failed peek is end of file only for ERROR_BROKEN_PIPE; any other error raises OSError.
    """
    if sys.platform == "win32":
        import ctypes
        import msvcrt
        from ctypes import wintypes

        avail = wintypes.DWORD(0)
        if _peek_named_pipe()(msvcrt.get_osfhandle(fd), None, 0, None, ctypes.byref(avail), None):
            return avail.value
        err = ctypes.get_last_error()
        if err == ERROR_BROKEN_PIPE:
            return -1
        raise ctypes.WinError(err)
    import fcntl
    import struct
    import termios

    return struct.unpack("i", fcntl.ioctl(fd, termios.FIONREAD, struct.pack("i", 0)))[0]


class StdoutReader:
    """Reads the CLI's stdout line by line and tells the tool bridge when it has caught up.

    Ordering guarantee: a CLI prints the events of a command or file change to stdout BEFORE it calls the bridge about
    the next tool. The reader thread turns those lines into ``ctx.outputs`` / ``ctx.edited_files``; the bridge thread
    judges terminal tools ("you edited code but ran nothing") from them. So before judging, the bridge calls
    :meth:`wait_drained`, which sets a watermark: the bytes the reader has taken from the pipe so far plus the bytes
    waiting in the pipe right now. It returns once the reader has PROCESSED that many bytes (every line of them
    handled by the consumer), however much more the CLI has printed since, so continuous output cannot starve it.
    Taking bytes and counting them happen under one lock, as does reading the watermark, so no byte is missed or
    counted twice. Windows has no wait on a pipe, and a synchronous read in flight would block the bridge's peek at
    the same handle: there the reader polls the pipe (``PeekNamedPipe``, 2 ms) and reads only when it cannot block.
    The wait is bounded; on timeout the caller judges with what it has and journals ``bridge/reader_lag``.
    """

    def __init__(self, stream):
        self.fd = stream.fileno()  # the text layer above is never read: no hidden buffer between pipe and reader
        self.cond = threading.Condition()
        self.taken = 0  # bytes read from the pipe
        self.processed = 0  # bytes whose lines the consumer has finished handling
        self.done = False

    def _wait_readable(self, sel) -> None:
        if sel is not None:
            sel.select()  # selectors (poll/epoll), not select(): no fd >= 1024 limit
            return
        idle_since = time.monotonic()  # Windows: no blocking wait on a pipe here (see the class doc), so poll
        while not _pipe_available(self.fd):
            time.sleep(0.002 if time.monotonic() - idle_since < 1.0 else 0.02)  # back off while the CLI is quiet

    def _advance(self, done: bool = False) -> None:
        with self.cond:
            self.processed, self.done = self.taken, self.done or done
            self.cond.notify_all()

    def lines(self):
        # universal newlines like the text layer this replaced: a CRLF split across chunks, a lone CR
        decoder = io.IncrementalNewlineDecoder(codecs.getincrementaldecoder("utf-8")("replace"), translate=True)
        buf = ""
        sel = None
        if sys.platform != "win32":
            sel = selectors.DefaultSelector()
            sel.register(self.fd, selectors.EVENT_READ)
        try:
            while True:
                self._advance()  # everything taken so far was handled
                self._wait_readable(sel)
                with self.cond:
                    chunk = os.read(self.fd, 65536)  # data is waiting (or end of file): does not block
                    self.taken += len(chunk)
                buf += decoder.decode(chunk, final=not chunk)
                *whole, buf = buf.split("\n")
                for line in whole:
                    yield line + "\n"
                if not chunk:
                    if buf:
                        yield buf
                    return
        finally:
            if sel is not None:
                sel.close()
            self._advance(done=True)

    def wait_drained(self, timeout: float) -> bool:
        """Wait until the reader processed every byte that was in the pipe when this was called."""
        with self.cond:
            mark = self.taken + max(_pipe_available(self.fd), 0)
            return self.cond.wait_for(lambda: self.processed >= mark or self.done, timeout)


class ToolBridge:
    """Localhost HTTP endpoint that executes Arteliq tools for one run."""

    def __init__(self, kernel, project, ctx: ToolContext, role: str, tool_names: list | None, actor: str,
                 runtime: str = "claude_code"):
        self.kernel, self.project, self.ctx, self.actor, self.runtime = kernel, project, ctx, actor, runtime
        # external MCP servers are handed to the CLI directly (see the codecs), not proxied through the bridge
        self.specs = [s for s in kernel.tools_for(role, tool_names)
                      if s.name not in NATIVE_DUPLICATES and not s.name.startswith("mcp__")]
        self.token = secrets.token_hex(16)
        # the MCP proxy gets the token from a file only its owner can read, never on its command line (`ps` shows
        # every user the command lines of every process)
        cc_dir = Path(project.root) / ".cc"
        cc_dir.mkdir(parents=True, exist_ok=True)
        fd, path = tempfile.mkstemp(prefix="bridge-", suffix=".token", dir=cc_dir)  # mode 0600
        with os.fdopen(fd, "w", encoding="utf-8") as fh:
            fh.write(self.token)
        self.token_file = Path(path)
        self.token_arg = "@" + path
        self.on_result: Callable | None = None
        self.calls = 0
        self.reader: StdoutReader | None = None  # the current attempt's stdout reader (set by run_agent)
        self.lock = threading.Lock()
        bridge = self

        class Handler(BaseHTTPRequestHandler):
            def log_message(self, *a):
                pass

            def _reply(self, obj, code=200):
                body = json.dumps(obj, ensure_ascii=False).encode()
                self.send_response(code)
                self.send_header("Content-Type", "application/json")
                self.send_header("Content-Length", str(len(body)))
                self.end_headers()
                self.wfile.write(body)

            def do_GET(self):
                if not hmac.compare_digest(self.headers.get("X-Arteliq-Token") or "", bridge.token):
                    return self._reply({"error": "forbidden"}, 403)
                self._reply({"tools": [{"name": s.name, "description": s.description, "inputSchema": s.input_schema}
                                       for s in bridge.specs]})

            def do_POST(self):
                if not hmac.compare_digest(self.headers.get("X-Arteliq-Token") or "", bridge.token):
                    return self._reply({"error": "forbidden"}, 403)
                req = json.loads(self.rfile.read(int(self.headers["Content-Length"])))
                self._reply(bridge.call(req["name"], req.get("args") or {}))

        from ...httpd import LocalHTTPServer

        self.httpd = LocalHTTPServer(("127.0.0.1", 0), Handler)
        self.url = f"http://127.0.0.1:{self.httpd.server_address[1]}"
        threading.Thread(target=self.httpd.serve_forever, daemon=True).start()

    def call(self, name: str, args: dict) -> dict:
        task_id = (self.ctx.task or {}).get("id")
        call_id = "mcp_" + uuid.uuid4().hex[:10]
        # judge the tool only after the reader processed everything the CLI printed before calling (StdoutReader)
        reader = self.reader
        if reader is not None:
            try:
                drained = reader.wait_drained(BRIDGE_DRAIN_S)
                error = None
            except OSError as exc:  # the pipe could not be inspected (Windows): judge with what there is
                drained, error = False, str(exc)
            if not drained:
                self.project.log.append("bridge/reader_lag", actor=self.actor, task_id=task_id, tool=name,
                                        waited_s=BRIDGE_DRAIN_S, runtime=self.runtime, error=error)
        with self.lock:
            if self.ctx.terminal:
                return {"text": "this run is already finished; stop now", "is_error": True}
            self.calls += 1
            journal_agent_event(self.project.log, "tool/call", actor=self.actor, task_id=task_id, tool=name, input=args,
                                    call_id=call_id, runtime=self.runtime)
            text, is_error = execute_tool(self.kernel, self.ctx, name, args)
            if self.on_result and not self.ctx.terminal and self.on_result(name, args, text, is_error) == "warn":
                text += "\nRepeated unchanged results. Check paths and available tools, then change approach."
            journal_agent_event(self.project.log, "tool/result", actor=self.actor, task_id=task_id, tool=name, call_id=call_id,
                                    is_error=is_error, output=text[:4000], runtime=self.runtime)
        return {"text": present_output(self.ctx, name, text), "is_error": is_error}

    def close(self) -> None:
        self.httpd.shutdown()
        self.httpd.server_close()
        self.token_file.unlink(missing_ok=True)


def _policy_gate(project, ctx, actor: str, task_id, tool_input: dict, proc) -> bool:
    """Log forbidden/prompt Bash commands; a prompt verdict ends the run as needs_human. True when not allowed."""
    command = str(tool_input.get("command") or "")
    verdict = policy.evaluate(command, project.root)
    if verdict.decision == "allow":
        return False
    project.log.append("policy/blocked", actor=actor, task_id=task_id, command=command, decision=verdict.decision,
                       rule=verdict.rule.id, justification=verdict.justification)
    policy.note_sudo(project.log, verdict, command, "hook", actor=actor, task_id=task_id)
    if verdict.decision == "prompt" and not ctx.terminal:
        ctx.terminal = policy.prompt_terminal(verdict, command)
        terminate_tree(proc)
    return True


class Run:
    """Everything one run shares between the loop and its codec."""

    def __init__(self, codec, kernel, project, *, role, system, first_user, ctx, max_turns, purpose, persona,
                 stop_event, tool_names, cc, actor):
        self.codec, self.kernel, self.project, self.role, self.system, self.first_user = codec, kernel, project, role, system, first_user
        self.ctx, self.max_turns, self.purpose, self.persona, self.stop_event = ctx, max_turns, purpose, persona, stop_event
        self.tool_names, self.cc, self.actor = tool_names, cc, actor
        self.task_id = (ctx.task or {}).get("id")
        self.out = Outcome(status="stalled")
        self.out.cost_usd = 0.0
        self.bridge: ToolBridge | None = None
        self.detector = LoopDetector()
        self.state: dict = {}          # the codec's own, per run
        guard = kernel.get("budget")
        self.monitor = guard if codec.NAME == "codex" and isinstance(guard, Budget) and guard.limit else None
        self.thread_totals: dict = {}
        self.partial_usage = False
        self.session: str | None = None
        self.prompt = first_user
        self.system_note = system
        self.model = ""
        self.pending: dict = {}        # call id -> (tool name, input, observe late)
        self.proc = None
        self.stopped = False           # the process was ended by Arteliq (loop, limit, policy, terminal tool)
        self.got_usage = False
        self.turn_completed = False
        self.invocation_id = uuid.uuid4().hex
        self.close_reason = ""
        self.failed = False
        self.failure = ""
        self.blocked = ""

    def log(self, kind: str, **fields) -> None:
        journal_agent_event(self.project.log, kind, actor=self.actor, task_id=self.task_id, **fields)

    def kill(self) -> None:
        self.stopped = self.stopped or terminate_tree(self.proc)

    # --- events -> journal -------------------------------------------------------------------------------------
    def consume(self, events) -> None:
        i, step = 0, False
        while i < len(events):
            ev = events[i]
            resp = ev.data.get("response")
            if resp is not None:
                n = int(resp["n"])
                self._response(events[i:i + n], thaw(resp["fields"]))
                i += n
                step = True
                continue
            i += 1
            if self._event(ev):
                step = True
        if step:
            self._heartbeat()
            if (self.monitor and not self.ctx.terminal and not self.stopped
                    and self.monitor.at_limit(self, self._pending_usage())):
                self.close_reason = "budget"
                self.out.status, self.out.error = "budget", f"token budget {self.monitor.limit} exhausted"
                self.kill()

    def _event(self, ev) -> bool:
        """Return whether this event advanced the turn."""
        if ev.kind == "session":
            self.session = ev.data["id"] or self.session
            self.model = ev.data.get("model") or self.model
        elif ev.kind == "usage":
            self._usage(ev.data)
        elif ev.kind == "end":
            self.failed, self.failure = ev.data["is_error"], str(ev.data.get("detail") or "")
        elif ev.kind == "error":
            return self._error(ev.data)
        else:
            return self._activity(ev)
        return False

    def _error(self, data) -> bool:
        if data.get("turn_completed"):
            self.turn_completed = True
        if data.get("fatal"):
            self.failure = data["message"]
            self.failed = bool(self.failure)
            return False
        self.log("llm/error", error=data["message"], runtime=self.codec.NAME)
        return True

    def _activity(self, ev) -> bool:
        if ev.kind == "command":
            self._command(ev.data["command"])
        elif ev.kind == "tool_call":
            self._tool_call(ev)
            return ev.data.get("phase") != "start"
        elif ev.kind == "tool_result":
            self._tool_result(ev)
        return ev.kind == "text"

    def _heartbeat(self) -> None:
        if self.ctx.run_id:
            self.project.board.heartbeat(self.ctx.run_id, turns=self.out.turns,
                                         tool_calls=self.out.tool_calls + self.bridge.calls)
        # A completed terminal call needs only its closing usage, not another turn.
        if self.out.turns >= self.max_turns and not (self.ctx.terminal and self.codec.NAME == "codex"):
            self.close_reason = "turn_limit"
            self.out.status, self.out.error = "turn_limit", f"{self.max_turns} turns"
            self.kill()

    def _response(self, group, fields: dict) -> None:
        out, codec = self.out, self.codec
        blocks = [{"type": "text", "text": e.data["text"]} if e.kind == "text" else
                  {"type": "tool_use", "id": e.data["id"], "name": e.data["name"], "input": thaw(e.data["input"])}
                  for e in group]
        out.turns += 1
        model = fields.pop("model", "") or self.model
        # every llm/response names how the turn ended; a CLI that does not say gets the value the blocks imply
        fields["stop_reason"] = fields.get("stop_reason") or (
            "tool_use" if any(b["type"] == "tool_use" for b in blocks) else "end_turn")
        self.log("llm/response", **({"role": self.role} if codec.LOG_ROLE else {}), turn=out.turns, model=model,
                 **fields, blocks=blocks, runtime=codec.NAME)
        for e in group:
            if e.kind == "text":
                if e.data["text"].strip():
                    out.digest.append(f"ASSISTANT: {_short(e.data['text'], 600)}")
            else:
                self._tool_call(e)

    def _usage(self, d) -> None:
        if self.codec.NAME == "codex":
            if self.got_usage:
                return
            self.turn_completed = True
            if self.cc.get("usage_scope", "thread") != "turn":
                d = delta(d, self.thread_totals.get(self.session, {}))
                if d is None:
                    self.log("llm/error", error="Codex usage regressed within thread", runtime="codex")
                    return
            self._remember(d)
        self._book(d)
        self.got_usage = True

    def _remember(self, usage):
        previous = self.thread_totals.setdefault(self.session, {})
        for key in ("input_tokens", "output_tokens", "cached"):
            previous[key] = previous.get(key, 0) + usage[key]

    def admission(self):
        return self.monitor.admission(self) if self.monitor else nullcontext()

    def _pending_usage(self):
        total = self.rollout.read(self.session)
        return delta(total, self.thread_totals.get(self.session, {})) if total else None

    def recover_usage(self):
        if self.codec.NAME == "codex" and not self.got_usage:
            remaining = self._pending_usage()
            if remaining and any(remaining.values()):
                self._remember(remaining)
                self._book(remaining)
                self.partial_usage = True  # no reliable end marker, even with a checkpoint

    def _book(self, d):
        out = self.out
        tin, tout, cost = int(d["input_tokens"]), int(d["output_tokens"]), float(d.get("cost_usd") or 0.0)
        out.usage["input_tokens"] += tin
        out.usage["output_tokens"] += tout
        cached = int(d.get("cached") or 0)
        out.usage["cached"] = out.usage.get("cached", 0) + cached
        out.cost_usd += cost
        def record():
            self.project.add_usage(tin, tout, cost_usd=cost, cached=cached)

        if self.monitor:
            self.monitor.settle(self, record)
        else:
            record()

    def observe_result(self, name, inp, text, failed):
        stage = self.detector.observe_result(name, inp, text, failed)
        if stage:
            self.log("agent/loop", loop_kind="tool", stage=stage, details={"tool": name, "input": _short(inp)})
            if stage == "stop":
                self.close_reason = "loop"
                self.out.status, self.out.error = "stalled", f"loop: unchanged tool results ({name})"
                self.kill()
        return stage

    def _observe(self, name: str, inp: dict) -> None:
        verdict = self.detector.observe_tool(name, inp)
        if verdict:
            detail, error = self.codec.loop_msg(name, inp)
            self.log("agent/loop", loop_kind="tool", stage=verdict, details={"tool": name, "input": detail})
            if verdict == "stop":
                self.out.status, self.out.error = "stalled", error
                self.kill()

    def _tool_call(self, e) -> None:
        d, out = e.data, self.out
        if d.get("phase") == "start":
            return  # the CLI started something: only the closing-grace check cares
        name, inp = d["name"], thaw(d["input"])
        if d.get("turn"):
            out.turns += 1
        if d.get("bridged"):  # an Arteliq tool: the bridge logged the call and its result
            out.digest.append(f"TOOL {d.get('label') or name}({_short(inp)})")
            return
        observe = d.get("observe")
        if observe == "first":
            self._observe(name, inp)
        if name == self.codec.GATE_TOOL and _policy_gate(self.project, self.ctx, self.actor, self.task_id, inp, self.proc):
            out.digest.append(f"POLICY blocked: {_short(inp)}")
        out.tool_calls += 1
        self.pending[d["id"]] = (name, inp, observe == "late")
        self.log("tool/call", tool=name, input=inp, call_id=d["id"], runtime=self.codec.NAME)
        self.ctx.edited_files.extend(d.get("edited") or ())

    def _tool_result(self, e) -> None:
        d = e.data
        ent = self.pending.pop(d["id"], None)
        if ent is None:
            return
        name, inp, late = ent
        text = d["output"]
        self.log("tool/result", tool=name, call_id=d["id"], is_error=d["is_error"], output=text[:4000],
                 runtime=self.codec.NAME)
        if d.get("digest", True):
            self.out.digest.append(f"TOOL {name}({_short(inp)}) -> {_short(text, 300)}")
        if name == self.codec.SHELL_TOOL:
            self.ctx.outputs.append(f"$ {inp.get('command', '')}\n{text[:3000]}")
        if d.get("sandbox_broken"):
            # the command never ran: the CLI's sandbox itself failed. Stop now, before the worker gives up on its tools.
            self.ctx.state[BROKEN_KEY] = d["sandbox_broken"]
            self.kill()
        elif late or name == "apply_patch":
            self.observe_result(name, inp, text, d["is_error"])

    def _command(self, cmd: str) -> None:
        # a CLI without a pre-exec hook: stop the process as soon as a disallowed command starts
        verdict = policy.evaluate(cmd, self.project.root)
        if verdict.decision == "allow":
            return
        self.log("policy/blocked", command=cmd, decision=verdict.decision, rule=verdict.rule.id,
                 justification=verdict.justification, runtime=self.codec.NAME)
        policy.note_sudo(self.project.log, verdict, cmd, "gateway", runtime=self.codec.NAME)
        if verdict.decision == "prompt":
            self.ctx.terminal = policy.prompt_terminal(verdict, cmd)
        else:
            self.blocked = (f"The command `{cmd}` was blocked by policy ({verdict.rule.id}): "
                            f"{verdict.justification or 'forbidden'}. It was not run; choose another way.")
        self.kill()


def _expire(run: Run, proc, reason: str) -> None:
    # The reader may see EOF while terminate_tree is still waiting for the child.
    if proc.poll() is None:
        run.close_reason = reason
        terminate_tree(proc, reason == "timeout")


def _attempt_reason(run, returncode):
    if run.close_reason:
        return run.close_reason
    if run.failed or returncode not in run.codec.OK_EXIT:
        return "error"
    return "terminal" if run.ctx.terminal else "eof"


def _record_attempt(run: Run, attempt: int, before: dict, started: float, returncode: int) -> None:
    """Delta only: agent/end remains the single billable aggregate for consumers."""
    if run.codec.NAME != "codex":
        return
    reason = _attempt_reason(run, returncode)
    usage = {k: v - before.get(k, 0) for k, v in run.out.usage.items()}
    run.log("agent/attempt", runtime=run.codec.NAME, role=run.role, invocation_id=run.invocation_id,
            attempt=attempt + 1, resumed=bool(attempt and run.session), duration_s=round(time.monotonic() - started, 3),
            returncode=returncode, reason=reason, usage=usage, usage_missing=not run.got_usage,
            usage_source="rollout_partial" if run.partial_usage else ("cli" if run.got_usage else "missing"),
            turn_completed=run.turn_completed or run.got_usage)


def _read(run: Run, reader: StdoutReader, proc, grace_s: float | None) -> threading.Timer | None:
    """The stdout line loop. Returns the grace timer when one was started (the caller cancels it)."""
    grace: threading.Timer | None = None
    ctx, codec = run.ctx, run.codec
    for line in reader.lines():
        if run.stop_event is not None and run.stop_event.is_set():
            run.close_reason = "stopped"
            run.kill()
        try:
            events = codec.parse(line)
        except Exception as exc:
            run.log("llm/error", error=f"unparsable {codec.NAME} line: {exc}"[:300])
            events = []
        run.consume(events)
        if grace_s is not None and ctx.terminal and not run.stopped:
            grace = _closing(run, events, proc, grace, grace_s)
    return grace


def _closing(run, events, proc, grace, grace_s):
    """Drain only the closing usage. Stop immediately on a fresh action."""
    closing = run.turn_completed or any(e.kind == "usage" for e in events)
    action = any(e.data.get("phase") == "start" for e in events)
    if closing or action:
        if not closing:
            run.close_reason = "new_action"
        run.stopped = terminate_tree(proc)
    elif grace is None:
        grace = threading.Timer(grace_s, _expire, (run, proc, "grace"))
        grace.start()
    return grace


def _prepare(run, system, first_user):
    codec, cc = run.codec, run.cc
    actor, role, purpose, task_id, project = run.actor, run.role, run.purpose, run.task_id, run.project
    plan = codec.prepare(run)
    for d in plan.get("mkdirs", ()):
        d.mkdir(parents=True, exist_ok=True)
    for path, text in plan.get("files", {}).items():  # may hold secrets: readable by the owner only
        with os.fdopen(os.open(path, os.O_WRONLY | os.O_CREAT | os.O_TRUNC, 0o600), "w", encoding="utf-8") as fh:
            fh.write(text)
    note = codec.note(run)
    run.system_note = system + note
    run.prompt = codec.first_prompt(system, note, first_user)
    run.model = codec.model_seen(cc)
    info = codec.start_info(run)
    journal_agent_event(project.log, "agent/start", actor=actor, role=role, purpose=purpose, task_id=task_id, model=info["model"],
                       invocation_id=run.invocation_id, effort=info["effort"],
                       system=system + note, user=first_user, tools=info["tools"],
                       runtime=codec.NAME)
    return plan


def _execute(run, attempt):
    out, codec, cc, bridge = run.out, run.codec, run.cc, run.bridge
    started = time.monotonic()
    before = dict(out.usage)
    run.close_reason = ""
    run.turn_completed = False
    launch = codec.launch(run)
    if codec.NAME == "codex":
        run.partial_usage = False
        run.rollout = Rollout(launch["env"].get("CODEX_HOME") or Path.home() / ".codex", launch["cwd"])
    for kind, fields in launch.get("journal", ()):
        run.log(kind, **fields)
    stdin = launch.get("stdin")
    proc = run.proc = subprocess.Popen(
        launch["args"], cwd=launch["cwd"], **({"stdin": subprocess.PIPE} if stdin is not None else {}),
        stdout=subprocess.PIPE, stderr=subprocess.PIPE, text=True, env=launch["env"], bufsize=1,
        encoding="utf-8", errors="replace", **group_popen_kwargs())
    err_tail = StderrTail(proc)
    if stdin is not None:
        proc.stdin.write(stdin)
        proc.stdin.close()
    killer = threading.Timer(float(cc["timeout_s"]), _expire, (run, proc, "timeout"))
    killer.start()
    run.pending, run.got_usage, run.failed, run.failure, run.blocked, run.stopped = {}, False, False, "", "", False
    grace: threading.Timer | None = None
    try:
        bridge.reader = reader = StdoutReader(proc.stdout)
        grace = _read(run, reader, proc, getattr(codec, "TERMINAL_GRACE_S", None))
    finally:
        killer.cancel()
        if grace is not None:
            grace.cancel()
            run.stopped = True
        if proc.poll() is None and sys.exc_info()[0] is not None:
            terminate_tree(proc, True)  # leaving on an exception: never wait for a CLI that keeps running
        proc.wait()
        run.recover_usage()
        _record_attempt(run, attempt, before, started, proc.returncode)
    return err_tail.text()


def _failed(run, stderr):
    codec, proc, out = run.codec, run.proc, run.out
    if run.failed or (proc.returncode not in codec.OK_EXIT and not (codec.TRACK_STOP and run.stopped)):
        detail = run.failure or (stderr.strip() if codec.STRIP_STDERR else stderr)[-800:] or f"exit {proc.returncode}"
        out.status, out.error = "error", f"{codec.LABEL} failed: {detail}"
        run.log("llm/error", error=out.error, runtime=codec.NAME)
        return True
    return False


def _resume(run, attempt, stderr):
    codec, ctx, out, cc = run.codec, run.ctx, run.out, run.cc
    if out.status == "budget":
        return False
    broken = ctx.state.pop(BROKEN_KEY, None)
    if broken and not ctx.terminal:
        fix = codec.sandbox_recover(cc, broken)
        if fix.get("error"):
            out.status, out.error = "error", fix["error"]
            run.log("llm/error", error=out.error, runtime=codec.NAME)
            return False
        run.log(fix["journal"][0], **fix["journal"][1])
        run.prompt = fix["prompt"]
        return True
    if ctx.terminal:
        out.status, out.terminal = "terminal", ctx.terminal
        return False
    if out.status in ("turn_limit", "stopped") or out.error.startswith("loop"):
        return False
    if _failed(run, stderr):
        return False
    return _continue_session(run, attempt)


def _continue_session(run, attempt):
    codec, out = run.codec, run.out
    if not run.session:
        out.status, out.error = "error", codec.NO_SESSION
        return False
    run.log("agent/continuation", idle_turns=attempt + 1, runtime=codec.NAME)
    run.prompt = (run.blocked + "\n\n" if run.blocked else "") + continuation_for(run.bridge.specs)
    return True


def _attempts(run):
    stop_event, out, cc, project = run.stop_event, run.out, run.cc, run.project
    budget = run.kernel.get("budget")
    usage_missing = False
    for attempt in range(1 + int(cc["max_resumes"])):
        with run.admission():
            if stop_event is not None and stop_event.is_set():
                out.status = "stopped"
                break
            reason = budget(project) if budget else None
            if reason:
                out.status, out.error = "budget", reason
                break
            stderr = _execute(run, attempt)
        usage_missing = usage_missing or not run.got_usage
        if not _resume(run, attempt, stderr):
            break
    else:
        out.status, out.error = "stalled", f"no terminal tool after {cc['max_resumes']} resumes"
    return usage_missing


def run_agent(codec, kernel, project, *, role: str, system: str, first_user: str, ctx: ToolContext, max_turns: int,
              purpose: str, persona=None, stop_event: threading.Event | None = None,
              tool_names: list | None = None) -> Outcome:
    from ...routing import model_for
    from ...tools import resolve

    cc = codec.settings(kernel.config)
    tiered = None if (persona and getattr(persona, "model", None)) else model_for(kernel.config, codec.NAME, role, project)
    if tiered:  # the role's tier: the strongest model only for the manager's decisions (artel/routing.py)
        cc = {**cc, "model": tiered}
    actor = persona.name if persona else role
    task_id = (ctx.task or {}).get("id")
    if not resolve(cc["binary"]):
        out = Outcome(status="error", error=codec.INSTALL_HINT)
        out.cost_usd = 0.0
        journal_agent_event(project.log, "llm/error", actor=actor, task_id=task_id, error=out.error, runtime=codec.NAME)
        return out
    run = Run(codec, kernel, project, role=role, system=system, first_user=first_user, ctx=ctx, max_turns=max_turns,
              purpose=purpose, persona=persona, stop_event=stop_event, tool_names=tool_names, cc=cc, actor=actor)
    out = run.out
    run.bridge = bridge = ToolBridge(kernel, project, ctx, role, tool_names, actor, runtime=codec.NAME)
    bridge.on_result = run.observe_result
    plan = _prepare(run, system, first_user)
    try:
        usage_missing = _attempts(run)
    finally:
        bridge.close()
        for p in plan.get("cleanup", ()):
            p.unlink(missing_ok=True)
    out.tool_calls += bridge.calls
    journal_agent_event(project.log, "agent/end", actor=actor, role=role, purpose=purpose, task_id=task_id, status=out.status,
                       invocation_id=run.invocation_id, terminal=out.name, usd_known=codec.NAME != "codex",
                       turns=out.turns, tool_calls=out.tool_calls, usage=out.usage,
                       cost_usd=round(out.cost_usd, 4), error=out.error, runtime=codec.NAME, model=run.model,
                       **({"usage_missing": True} if usage_missing else {}))
    return out
