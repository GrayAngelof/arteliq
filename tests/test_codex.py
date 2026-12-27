import json
import os
import subprocess
import sys
import time
from pathlib import Path

import pytest

from artel.manager import new_kernel, run_goal
from artel.project import DEFAULT_CONFIG, deep_merge
from artel.tooling import ToolContext

FAKE = str(Path(__file__).parent / "fakes" / "codex")


def fake_codex(tmp_path) -> str:
    """The fake CLI is a Python script; Windows cannot run a shebang script, so it gets a .cmd shim (the same shape
    as an npm-installed codex.cmd)."""
    if sys.platform != "win32":
        return FAKE
    shim = tmp_path / "codex.cmd"
    shim.write_text(f'@"{sys.executable}" "{FAKE}" %*\r\n', encoding="utf-8", newline="")
    return str(shim)


FAKE_CODEX_VARS = ["FAKE_CODEX_CMD", "FAKE_CODEX_LAZY", "FAKE_CODEX_LIMIT", "FAKE_CODEX_LOG", "FAKE_CODEX_NO_USAGE", "FAKE_CODEX_NO_RESUBMIT",
                   "FAKE_CODEX_SANDBOX", "FAKE_CODEX_BADLINES", "FAKE_CODEX_STDERR_KB", "FAKE_CODEX_USAGE_DELAY", "FAKE_CODEX_WRITE", "FAKE_CODEX_FLOOD"]


@pytest.fixture
def env(tmp_path, monkeypatch):
    monkeypatch.setenv("ARTEL_HOME", str(tmp_path / "home"))
    monkeypatch.setenv("CODEX_HOME", str(tmp_path / "codex"))
    monkeypatch.setenv("FAKE_CODEX_LOG", str(tmp_path / "calls.jsonl"))
    cfg = deep_merge(DEFAULT_CONFIG, {"provider": "scripted", "backoff_base_s": 0.05, "codex": {"binary": fake_codex(tmp_path)},
                                      # the fake CLI is steered by FAKE_* variables: name them, as a person would
                                      "agent_env": {"pass": FAKE_CODEX_VARS}})
    project, _ = run_goal("codex", cfg)
    return cfg, project, tmp_path


def _run(cfg, project, role="worker"):
    from artel.runtimes import run_agent

    cfg = deep_merge(cfg, {"runtime_by_role": {role: "codex"}})
    k = new_kernel(cfg)
    ws = project.shared
    ctx = ToolContext(k, project, role=role, workspace=ws, task={"id": "t-1"})
    out = run_agent(k, project, role=role, system="You are a worker.", first_user="Write hello.py", ctx=ctx,
                    max_turns=40, purpose="test")
    return out, ctx


def test_codex_runtime_does_work_and_finishes_through_artel_tools(env):
    cfg, project, tmp = env
    t0 = time.time()
    out, ctx = _run(cfg, project)
    assert out.status == "terminal" and ctx.terminal[0] == "task_submit" and time.time() - t0 < 4
    assert (project.shared / "hello.py").exists() and "hello.py" in ctx.edited_files
    ev = project.log.read()
    kinds = [e["kind"] for e in ev if e.get("runtime") == "codex"]
    assert {"agent/start", "llm/response", "tool/call", "tool/result", "agent/end"} <= set(kinds)
    shell = [e for e in ev if e["kind"] == "tool/call" and e.get("tool") == "shell"]
    assert shell and shell[0]["input"]["command"] == "python hello.py"
    assert any(e["kind"] == "tool/call" and e.get("tool") == "task_submit" for e in ev)  # via the bridge
    start = next(e for e in ev if e["kind"] == "agent/start" and e.get("runtime") == "codex")
    assert start["model"] == "codex:default"
    args = json.loads((tmp / "calls.jsonl").read_text(encoding="utf-8").splitlines()[0])
    assert args[:2] == ["exec", "--json"] and "workspace-write" in args and "--add-dir" in args
    assert 'approval_policy="never"' in args and args[-1] == "-"
    assert out.usage["input_tokens"] == 600 and out.usage["output_tokens"] == 200  # 1000 reported, 400 of them cached


def test_codex_without_terminal_tool_is_resumed_and_readonly_roles_get_readonly_sandbox(env, monkeypatch):
    cfg, project, tmp = env
    monkeypatch.setenv("FAKE_CODEX_LAZY", "1")
    out, ctx = _run(cfg, project)
    calls = [json.loads(x) for x in (tmp / "calls.jsonl").read_text(encoding="utf-8").splitlines()]
    assert out.status == "terminal" and len(calls) == 2 and calls[1][-3:] == ["resume", "th-1", "-"]
    assert any(e["kind"] == "agent/continuation" and e.get("runtime") == "codex" for e in project.log.read())
    from artel.adapters.agent.codex import build_args, codex_settings

    scratch = tmp / "scratch"
    a = build_args(codex_settings(cfg), workspace=scratch, shared=tmp, role="reviewer", bridge_url="u",
                   bridge_token="t", effort="high", thread_id=None, last_message=tmp / "m")
    # judges: workspace-write rooted at a scratch dir, deliverables never a writable root, network on
    assert a[a.index("-s") + 1] == "workspace-write" and a[a.index("-C") + 1] == str(scratch)
    assert "--add-dir" not in a and "sandbox_workspace_write.network_access=true" in a
    assert 'model_reasoning_effort="high"' in a


def test_codex_usage_limit_is_a_provider_failure(env, monkeypatch):
    from artel.evolve.engine import infra_problem

    cfg, project, tmp = env
    monkeypatch.setenv("FAKE_CODEX_LIMIT", "1")
    out, _ = _run(cfg, project)
    assert out.status == "error" and "usage limit" in out.error and infra_problem(out.error)


def test_device_code_login_status_and_logout(env, tmp_path):
    from artel.providers import CodexLogin, codex_status, logout_codex, overview, save_routing

    cfg, project, tmp = env
    assert codex_status(cfg)["logged_in"] is False
    login = CodexLogin(cfg)
    st = login.start(wait_s=5)
    assert st["phase"] == "waiting" and st["code"] == "ABCD-EFG12" and st["url"] == "https://auth.openai.com/codex/device"
    (Path(os.environ["CODEX_HOME"])).mkdir(parents=True, exist_ok=True)
    (Path(os.environ["CODEX_HOME"]) / "confirm").write_text("1", encoding="utf-8")  # the user confirms in the browser
    for _ in range(100):
        if login.state["phase"] == "done":
            break
        time.sleep(0.05)
    assert login.state["phase"] == "done"
    s = codex_status(cfg)
    assert s["logged_in"] and s["method"] == "ChatGPT"
    assert logout_codex(cfg)["ok"] and not codex_status(cfg)["logged_in"]
    # routing is saved to ARTEL_HOME/artel.yaml and applied live; key values are never exposed
    live = dict(cfg)
    r = save_routing(live, {"runtime_by_role": {"worker": "codex", "reviewer": "claude_code", "bogus": "codex"},
                            "models": {"codex": "gpt-fake-sol"}}, path=tmp_path / "artel.yaml")
    assert r["runtime_by_role"] == {"worker": "codex", "reviewer": "claude_code"} and live["codex"]["model"] == "gpt-fake-sol"
    o = overview(live)
    assert all(set(k) == {"env", "label", "set"} for k in o["keys"])


def test_codex_runtime_is_a_plugin(env):
    cfg, _, _ = env
    assert new_kernel(cfg).get("runtime:codex")


def test_codex_policy_stops_disallowed_commands(env, monkeypatch):
    cfg, project, tmp = env
    monkeypatch.setenv("FAKE_CODEX_CMD", "cat .env")
    t0 = time.time()
    out, ctx = _run(cfg, project)
    assert time.time() - t0 < 4 and ctx.terminal[0] == "task_block" and ctx.terminal[1]["needs_human"]
    assert "cat .env" in ctx.terminal[1]["reason"]
    assert any(e["kind"] == "policy/blocked" and e["runtime"] == "codex" for e in project.log.read())
    monkeypatch.setenv("FAKE_CODEX_CMD", "rm -rf /")
    monkeypatch.setenv("FAKE_CODEX_LAZY", "1")
    out, ctx = _run(cfg, project)
    calls = [json.loads(x) for x in (tmp / "calls.jsonl").read_text(encoding="utf-8").splitlines()]
    assert ctx.terminal is None and calls[-1][-3:] == ["resume", "th-1", "-"]


def _reset_sandbox():
    from artel.adapters.agent import codex

    codex._sandbox_mode.clear()


def test_sandbox_probe_picks_the_mode_that_runs_commands(env, monkeypatch):
    from artel.adapters.agent.codex import codex_settings, sandbox_mode

    cfg, _, _ = env
    cc = codex_settings(cfg)
    for fake, network, want in (("", True, "sandbox+network"), ("nonet", False, "sandbox+network"),
                                ("broken", True, "none")):
        _reset_sandbox()
        monkeypatch.setenv("FAKE_CODEX_SANDBOX", fake)
        assert sandbox_mode({**cc, "network": network}, config=cfg) == want, fake
    _reset_sandbox()
    assert sandbox_mode({**cc, "sandbox_fallback": False}, config=cfg) == "sandbox"  # no fallback: keep it, fail loudly later


def test_bots_never_get_the_owners_apps_or_screen_and_have_network(env, tmp_path):
    from artel.adapters.agent import codex

    cc = {**codex.DEFAULTS, "binary": fake_codex(tmp_path)}
    args = codex.build_args(cc, workspace=tmp_path, shared=tmp_path, role="worker", bridge_url="u", bridge_token="t",
                            effort=None, thread_id=None, last_message=tmp_path / "m", mode="sandbox+network")
    for f in ("apps", "computer_use", "browser_use", "browser_use_external"):
        assert f"features.{f}=false" in args
    assert "sandbox_workspace_write.network_access=true" in args and args[args.index("-s") + 1] == "workspace-write"
    none = codex.build_args(cc, workspace=tmp_path, shared=tmp_path, role="worker", bridge_url="u", bridge_token="t",
                            effort=None, thread_id=None, last_message=tmp_path / "m", mode="none")
    assert "--dangerously-bypass-approvals-and-sandbox" in none
    ro = codex.build_args(cc, workspace=tmp_path, shared=tmp_path, role="reviewer", bridge_url="u", bridge_token="t",
                          effort=None, thread_id=None, last_message=tmp_path / "m", mode="none")
    assert "--dangerously-bypass-approvals-and-sandbox" in ro  # judges are then guarded by a snapshot instead


def test_a_sandbox_that_fails_mid_run_is_dropped_and_the_bot_continues(env, monkeypatch):
    """The bot must not end up 'BLOCKED: commands are blocked by the sandbox' — Arteliq notices the failed command,
    switches the sandbox off for this machine and resumes the same thread."""
    cfg, project, tmp = env
    _reset_sandbox()
    monkeypatch.setenv("FAKE_CODEX_SANDBOX", "exec-broken")
    out, ctx = _run(cfg, project)
    assert out.status == "terminal" and out.name == "task_submit", out.error
    kinds = [e["kind"] for e in project.log.read()]
    assert "codex/sandbox" in kinds
    calls = [json.loads(ln) for ln in (tmp / "calls.jsonl").read_text(encoding="utf-8").splitlines()]
    assert "--dangerously-bypass-approvals-and-sandbox" in calls[-1] and "resume" in calls[-1]
    _reset_sandbox()


def test_a_judge_cannot_change_the_deliverables_even_without_a_sandbox(env, monkeypatch):
    """A reviewer runs from a scratch directory; if the sandbox is unusable and it writes into the deliverables
    anyway, Arteliq restores them after the run and records the violation."""
    from artel.adapters.agent import codex

    cfg, project, tmp = env
    (project.shared / "spec.md").write_text("original\n", encoding="utf-8")
    codex._sandbox_mode.clear()
    monkeypatch.setenv("FAKE_CODEX_SANDBOX", "broken")
    monkeypatch.setenv("FAKE_CODEX_WRITE", str(project.shared / "spec.md"))
    monkeypatch.setenv("FAKE_CODEX_LAZY", "1")  # one short run, no terminal tool needed
    out, _ = _run(deep_merge(cfg, {"codex": {"max_resumes": 0}}), project, role="reviewer")
    assert (project.shared / "spec.md").read_text(encoding="utf-8") == "original\n"
    ev = [e for e in project.log.read() if e["kind"] == "agent/readonly_violation"]
    assert ev and ev[0]["files"] == ["spec.md"]
    calls = [json.loads(x) for x in (tmp / "calls.jsonl").read_text(encoding="utf-8").splitlines()]
    assert calls[-1][calls[-1].index("-C") + 1].endswith("reviewer-scratch")
    codex._sandbox_mode.clear()


def test_artel_tools_reach_the_bridge_even_with_a_system_http_proxy(env, monkeypatch):
    """With http_proxy set (offices, schools) the MCP proxy must still reach Arteliq's bridge on 127.0.0.1,
    otherwise a CLI bot cannot even submit its work."""
    cfg, project, _ = env
    monkeypatch.setenv("http_proxy", "http://127.0.0.1:9")
    monkeypatch.setenv("HTTP_PROXY", "http://127.0.0.1:9")
    monkeypatch.delenv("no_proxy", raising=False)
    monkeypatch.delenv("NO_PROXY", raising=False)
    from artel.runtimes import mcp_proxy

    assert mcp_proxy._DIRECT.handlers and all(not getattr(h, "proxies", None) for h in mcp_proxy._DIRECT.handlers)
    out, _ = _run(cfg, project)
    assert out.status == "terminal" and out.name == "task_submit", out.error


def test_codex_with_a_megabyte_of_stderr_does_not_deadlock(env, monkeypatch):
    cfg, project, _ = env
    monkeypatch.setenv("FAKE_CODEX_STDERR_KB", "1024")
    cfg = deep_merge(cfg, {"codex": {"timeout_s": 120}})  # generous: a loaded CI runner once needed >30 s for the whole fake run
    out, ctx = _run(cfg, project)
    # a blocked stderr pipe would hang the CLI until the 30 s kill: the run would end killed, not through the tool
    assert out.status == "terminal" and out.name == "task_submit", out.error


def test_codex_usage_arriving_after_the_terminal_tool_is_recorded(env, monkeypatch):
    cfg, project, _ = env
    monkeypatch.setenv("FAKE_CODEX_USAGE_DELAY", "1")
    out, ctx = _run(cfg, project)
    assert out.status == "terminal"
    assert out.usage["input_tokens"] == 600 and out.usage["output_tokens"] == 200 and out.usage["cached"] == 400
    end = [e for e in project.log.read() if e["kind"] == "agent/end" and e.get("runtime") == "codex"][-1]
    assert not end.get("usage_missing")


def test_codex_submit_judged_before_artel_read_the_output_lines_still_counts_usage_once(env, monkeypatch):
    """The CLI prints its command result and calls the terminal tool back to back; Arteliq's guard ("you ran nothing")
    reads state fed by the stdout lines, so on a loaded machine the first submit can be judged before they are read.
    Arteliq must wait until it has read everything the CLI already printed before judging the submit: it is accepted on
    the FIRST call (the fake does not repeat a rejected one), the run is one attempt, its usage counted once."""
    from artel.adapters.agent import loop

    real = loop.Run._tool_result

    def slow(self, e):
        time.sleep(0.4)  # the reader lags behind the CLI's output (its events together stay under the bridge's drain cap)
        real(self, e)

    monkeypatch.setattr(loop.Run, "_tool_result", slow)
    monkeypatch.setenv("FAKE_CODEX_USAGE_DELAY", "1")
    monkeypatch.setenv("FAKE_CODEX_NO_RESUBMIT", "1")
    cfg, project, _ = env
    out, ctx = _run(cfg, project)
    assert out.status == "terminal" and out.name == "task_submit", out.error
    submits = [e for e in project.log.read() if e["kind"] == "tool/result" and e.get("tool") == "task_submit"
              and e.get("runtime") == "codex"]
    assert [e["is_error"] for e in submits] == [False], submits
    assert not [e for e in project.log.read() if e["kind"] == "bridge/reader_lag"]
    assert out.usage["input_tokens"] == 600 and out.usage["output_tokens"] == 200
    assert not [e for e in project.log.read() if e["kind"] == "agent/continuation"]


def test_codex_killed_without_usage_is_flagged_not_silently_zero(env, monkeypatch):
    from artel.adapters.agent import codex

    cfg, project, _ = env
    monkeypatch.setattr(codex, "TERMINAL_GRACE_S", 0.5)
    monkeypatch.setenv("FAKE_CODEX_NO_USAGE", "1")
    out, ctx = _run(cfg, project)
    assert out.status == "terminal" and out.usage["input_tokens"] == 0
    end = [e for e in project.log.read() if e["kind"] == "agent/end" and e.get("runtime") == "codex"][-1]
    assert end["usage_missing"] is True and end["usage"]["input_tokens"] == 0
    row = [e for e in project.log.read() if e["kind"] == "agent/attempt"][-1]
    assert row["reason"] == "grace" and not row["turn_completed"]


def test_malformed_cli_lines_are_dropped_and_the_run_finishes(env, monkeypatch):
    cfg, project, _ = env
    monkeypatch.setenv("FAKE_CODEX_BADLINES", "1")
    out, _ = _run(cfg, project)
    assert out.status == "terminal" and out.name == "task_submit", out.error


def test_codex_agent_satisfies_the_agent_port_and_runs(env):
    from artel.adapters.agent import CliAgent, codex_agent
    from artel.contracts import TaskContract
    from artel.ports import AgentPort

    cfg, project, _ = env
    agent = codex_agent(new_kernel(cfg), project)
    assert isinstance(agent, CliAgent) and isinstance(agent, AgentPort)
    contract = TaskContract.from_dict({"id": "t-9", "intent_ref": "i-1", "title": "hello", "input": "Write hello.py",
                                       "refs": [], "criteria": ["hello.py exists"], "checks": [],
                                       "output_schema": "ExecutorResult.v1", "max_tokens": 0,
                                       "capability": "executor", "reversible": True, "depends_on": []})
    res = agent.run(contract, str(project.shared), ["task_submit"])
    assert res.status == "done" and res.usage.in_ > 0


def test_stdout_reader_yields_whole_lines_and_is_drained_only_when_the_pipe_is_empty():
    from artel.adapters.agent.loop import StdoutReader

    r_fd, w_fd = os.pipe()
    r, w = os.fdopen(r_fd, "r"), os.fdopen(w_fd, "wb", buffering=0)
    reader = StdoutReader(r)
    got = []
    t = __import__("threading").Thread(target=lambda: got.extend(reader.lines()), daemon=True)
    t.start()
    assert reader.wait_drained(5)  # nothing written: caught up
    w.write("héllo\r\nwor".encode()[:3])  # a multi-byte character split across writes, no newline yet
    assert reader.wait_drained(5) and got == []
    w.write("héllo\r\nwor".encode()[3:])
    assert reader.wait_drained(5) and got == ["héllo\n"]
    w.close()
    t.join(5)
    assert got == ["héllo\n", "wor"] and reader.wait_drained(0.1)
    r.close()


def _read_chunks(chunks):
    """Feed the chunks to a StdoutReader one by one (each fully processed before the next) and return its lines."""
    import threading

    from artel.adapters.agent.loop import StdoutReader

    r_fd, w_fd = os.pipe()
    r, w = os.fdopen(r_fd, "r"), os.fdopen(w_fd, "wb", buffering=0)
    reader, got = StdoutReader(r), []
    t = threading.Thread(target=lambda: got.extend(reader.lines()), daemon=True)
    t.start()
    for c in chunks:
        w.write(c)
        assert reader.wait_drained(5)
    w.close()
    t.join(5)
    r.close()
    return got


def test_stdout_reader_crlf_split_across_chunks_is_one_line_break():
    assert _read_chunks([b"a\r", b"\nb\n"]) == ["a\n", "b\n"]


def test_stdout_reader_lone_cr_is_a_line_break_like_universal_newlines():
    assert _read_chunks([b"x\ry\n"]) == ["x\n", "y\n"]
    assert _read_chunks([b"x\r", b"y\n"]) == ["x\n", "y\n"]


def test_tool_call_is_judged_after_its_preceding_lines_even_under_continuous_output(env, monkeypatch):
    monkeypatch.setenv("FAKE_CODEX_FLOOD", "1")  # a backlog before the edit, then output that never stops
    monkeypatch.setenv("FAKE_CODEX_NO_RESUBMIT", "1")  # a rejected submit would not be retried: the first judgement counts
    from artel.adapters.agent import codex

    real_parse = codex.parse

    def slow_parse(line):  # a reader that cannot keep up with the CLI's output
        if '"noise"' in line:
            end = time.perf_counter() + 0.0001  # a busy wait: time.sleep is too coarse on Windows
            while time.perf_counter() < end:
                pass
        return real_parse(line)

    monkeypatch.setattr(codex, "parse", slow_parse)
    from artel.adapters.agent.loop import StdoutReader

    real_wait, waited = StdoutReader.wait_drained, []

    def timed_wait(self, timeout):
        t = time.monotonic()
        try:
            return real_wait(self, timeout)
        finally:
            waited.append(time.monotonic() - t)

    monkeypatch.setattr(StdoutReader, "wait_drained", timed_wait)
    cfg, project, _ = env
    out, ctx = _run(cfg, project)
    assert out.status == "terminal" and out.name == "task_submit", out.error
    assert "hello.py" in ctx.edited_files
    ev = project.log.read()
    submits = [e for e in ev if e["kind"] == "tool/result" and e.get("tool") == "task_submit" and e.get("runtime") == "codex"]
    assert [e["is_error"] for e in submits] == [False], submits
    assert not [e for e in ev if e["kind"] == "bridge/reader_lag"]
    assert waited and max(waited) < 1.5, waited  # the watermark, not the 2 s cap


@pytest.mark.skipif(sys.platform == "win32", reason="POSIX fd numbers")
def test_stdout_reader_works_on_a_pipe_whose_fd_is_above_1024():
    import resource

    soft, hard = resource.getrlimit(resource.RLIMIT_NOFILE)
    if soft < 1300:
        resource.setrlimit(resource.RLIMIT_NOFILE, (min(1300, hard), hard))
    pad = [os.open(os.devnull, os.O_RDONLY) for _ in range(1100)]
    try:
        r_fd, w_fd = os.pipe()
        assert r_fd >= 1024
        os.close(r_fd), os.close(w_fd)
        assert _read_chunks([b"a\n", b"b\n"]) == ["a\n", "b\n"]
    finally:
        for fd in pad:
            os.close(fd)


def test_resume_preserves_first_missing_usage_and_deduplicates_completion(env, monkeypatch):
    from artel.adapters.agent import codex

    cfg, project, _ = env
    monkeypatch.setenv("FAKE_CODEX_LAZY", "1")
    parse = codex.parse

    def stream(line):
        events = parse(line)
        if events and events[0].kind == "usage":
            if events[0].data["input_tokens"] == 90:
                return []  # first process ended without a usage line
            return events + events
        return events

    monkeypatch.setattr(codex, "parse", stream)
    out, _ = _run(cfg, project)
    events = project.log.read()
    end = [e for e in events if e["kind"] == "agent/end"][-1]
    rows = [e for e in events if e["kind"] == "agent/attempt" and e["invocation_id"] == end["invocation_id"]]
    assert [(e["attempt"], e["usage_missing"], e["resumed"]) for e in rows] == [(1, True, False), (2, False, True)]
    assert rows[1]["turn_completed"] and rows[1]["duration_s"] > 0 and end["usage_missing"]
    assert out.usage == rows[1]["usage"] == {"input_tokens": 600, "output_tokens": 200, "cached": 400}
    assert project.meta["usage"]["cached"] == 400
    from artel.evolve.bench import collect_metrics

    report = collect_metrics(project.root)
    assert report["usage_missing"] >= 1 and not report["usd_known"]


def test_two_codex_attempts_have_separate_deltas(env, monkeypatch):
    cfg, project, _ = env
    cfg["codex"]["usage_scope"] = "turn"  # compatibility with per-turn emitters
    monkeypatch.setenv("FAKE_CODEX_LAZY", "1")
    out, _ = _run(cfg, project)
    rows = [e for e in project.log.read() if e["kind"] == "agent/attempt"]
    assert [e["usage"]["input_tokens"] for e in rows] == [90, 600]
    assert out.usage == {"input_tokens": 690, "output_tokens": 220, "cached": 410}
    assert all(e["turn_completed"] and not e["usage_missing"] for e in rows)


@pytest.mark.parametrize("usage", [None, {}, {"input_tokens": 1}, {"input_tokens": -1, "output_tokens": 2},
                                   {"input_tokens": 5, "cached_input_tokens": 10, "output_tokens": 1}])
def test_missing_or_invalid_usage_is_not_reported_as_zero(usage):
    from artel.adapters.agent import codex

    event, = codex.parse(json.dumps({"type": "turn.completed", "usage": usage}))
    assert event.kind == "error" and event.data["turn_completed"]


def test_loopback_probe_inside_fake_sandbox(env):
    from artel.adapters.agent import codex

    cfg, _, _ = env
    cc = {**codex.settings(cfg), "network": False}
    assert codex.loopback_capability(cc, cfg) == "available"


@pytest.mark.parametrize("network", [False, True])
def test_loopback_command_fits_a_windows_shim_and_cleans_up(monkeypatch, network):
    from artel.adapters.agent import codex_support

    directories = []

    def run(args, **kwargs):
        directory = Path(kwargs["cwd"])
        directories.append(directory)
        flags = ["-c", 'sandbox_mode="workspace-write"']
        if network:
            flags += ["-c", "sandbox_workspace_write.network_access=true"]
        assert args[:args.index("--")] == ["codex.cmd", "sandbox", *flags]
        assert args[args.index("--") + 1:] == [sys.executable, "-I", "-S", "probe.py"]
        assert not any("\n" in arg or "\r" in arg for arg in args)
        assert kwargs["env"] == {"PROBE": "worker"} and kwargs["timeout"] == 5
        assert kwargs["capture_output"] and kwargs["text"]
        assert (kwargs["encoding"], kwargs["errors"]) == ("utf-8", "replace")
        assert (directory / "probe.py").read_bytes() == codex_support._LOOPBACK.encode("utf-8")
        raise subprocess.TimeoutExpired("sandbox", 5)

    monkeypatch.setattr(codex_support.subprocess, "run", run)
    with pytest.raises(subprocess.TimeoutExpired):
        codex_support._sandbox_command("codex.cmd", [sys.executable, "-I", "-S"], network, {"PROBE": "worker"}, 5,
                                       script=codex_support._LOOPBACK)
    assert len(directories) == 1 and not directories[0].exists()


def test_loopback_probe_uses_worker_environment_and_network_default(env, monkeypatch):
    from artel.adapters.agent import codex, codex_support

    cfg, _, tmp = env
    worker_home = tmp / "probe-home"
    cc = {**codex.settings(cfg), "home": str(worker_home)}
    cc.pop("network", None)
    monkeypatch.setenv("ARTEL_TEST_PARENT_ONLY", "private")
    calls = []

    def probe(binary, command, network, env, timeout, *, script):
        assert network is True and timeout == 5
        assert env["CODEX_HOME"] == str(worker_home)
        assert env["FAKE_CODEX_LOG"] == str(tmp / "calls.jsonl")
        assert "ARTEL_TEST_PARENT_ONLY" not in env
        calls.append(binary)
        return subprocess.CompletedProcess([], 1, "loopback-ok")

    monkeypatch.setattr(codex_support, "_sandbox_command", probe)
    for overrides in ({"sandbox": "read-only"}, {"extra_args": ["-c", "x=1"]}):
        assert codex.loopback_capability({**cc, **overrides}, cfg) == "unknown"
    assert not calls
    assert codex.loopback_capability(cc, cfg) == "unknown"
    assert len(calls) == 1


@pytest.mark.parametrize("marker,want", [("loopback-denied", "denied"), ("unrelated", "unknown"),
                                          ("loopback-ok", "available")])
def test_probe_never_enables_network_or_rewrites_checks(env, monkeypatch, marker, want):
    from artel.adapters.agent import codex, codex_support

    cfg, project, _ = env
    cfg["codex"]["network"] = False
    calls = []

    def probe(binary, command, network, env, timeout, *, script):
        assert command == [sys.executable, "-I", "-S"] and script == codex_support._LOOPBACK
        calls.append((command, network, timeout))
        return subprocess.CompletedProcess([], 0, marker)

    monkeypatch.setattr(codex_support, "_sandbox_command", probe)
    monkeypatch.setattr(codex, "sandbox_mode", lambda *a, **kw: "sandbox")
    task = {"id": "http-1", "checks": ["python test_http.py"]}
    ctx = ToolContext(new_kernel(cfg), project, role="worker", workspace=project.shared, task=task)
    from artel.runtimes import run_agent

    cfg = deep_merge(cfg, {"runtime_by_role": {"worker": "codex"}})
    run_agent(new_kernel(cfg), project, role="worker", system="Test", first_user="Проверь HTTP сервер",
              ctx=ctx, max_turns=40, purpose="test")
    assert len(calls) == 1 and calls[0][1:] == (False, 5)
    events = project.log.read()
    assert [x["status"] for x in events if x["kind"] == "codex/loopback"] == [want]
    prompt = [x["system"] for x in events if x["kind"] == "agent/start"][-1]
    assert ("unverified, never passed" in prompt) == (want == "denied")
    assert task["checks"] == ["python test_http.py"]


def test_probe_timeout_is_inconclusive(env, monkeypatch):
    from artel.adapters.agent import codex, codex_support

    cfg, _, _ = env

    def timeout(*args, **kwargs):
        raise subprocess.TimeoutExpired("probe", 5)

    monkeypatch.setattr(codex_support, "_sandbox_command", timeout)
    assert codex.loopback_capability(codex.settings(cfg), cfg) == "unknown"


def test_resume_uses_thread_total_once(env, monkeypatch):
    cfg, project, _ = env
    monkeypatch.setenv("FAKE_CODEX_LAZY", "1")
    out, _ = _run(cfg, project)
    rows = [e for e in project.log.read() if e["kind"] == "agent/attempt"]
    assert [r["usage"] for r in rows] == [
        {"input_tokens": 90, "output_tokens": 20, "cached": 10},
        {"input_tokens": 510, "output_tokens": 180, "cached": 390},
    ]
    assert out.usage == dict(input_tokens=600, output_tokens=200, cached=400)
    assert project.meta["usage"]["cached"] == 400


def _checkpoint(monkeypatch, project):
    from artel.adapters.agent import codex

    thread = "01a29b7c-49f2-7461-ad4a-d3c3495fb428"
    root = Path(os.environ["CODEX_HOME"]) / "sessions/2026/12/22"
    root.mkdir(parents=True)
    path = root / f"rollout-2026-12-22T12-00-00-{thread}.jsonl"
    total = {"input_tokens": 323602, "cached_input_tokens": 295178, "output_tokens": 1949}
    rows = [{"type": "session_meta", "payload": {"cwd": str(project.shared), "id": thread}},
            {"type": "event_msg", "payload": {"type": "token_count", "info": {"total_token_usage": total}}}]
    path.write_text("".join(json.dumps(row) + "\n" for row in rows))
    parse = codex.parse
    monkeypatch.setattr(codex, "parse", lambda line: parse(line.replace('"th-1"', json.dumps(thread))))
    monkeypatch.setattr(codex, "TERMINAL_GRACE_S", 0.3)
    monkeypatch.setenv("FAKE_CODEX_NO_USAGE", "1")


def test_interrupted_codex_recovers_partial_without_claiming_completion(env, monkeypatch):
    cfg, project, _ = env
    _checkpoint(monkeypatch, project)
    out, _ = _run(cfg, project)
    row = [e for e in project.log.read() if e["kind"] == "agent/attempt"][-1]
    assert out.status == "terminal"
    assert row["usage_source"] == "rollout_partial" and row["usage_missing"] and not row["turn_completed"]
    assert row["usage"] == out.usage == dict(input_tokens=28424, output_tokens=1949, cached=295178)
    assert project.meta["usage"]["cached"] == 295178


def test_active_codex_stops_on_budget_checkpoint(env, monkeypatch):
    cfg, project, _ = env
    _checkpoint(monkeypatch, project)
    cfg["budgets"]["max_total_tokens"] = 30000
    out, _ = _run(cfg, project)
    assert out.status == "budget" and out.usage["output_tokens"] == 1949
    rows = [e for e in project.log.read() if e["kind"] == "agent/attempt"]
    assert len(rows) == 1 and rows[0]["reason"] == "budget"


def test_budget_prevents_resume_with_insufficient_headroom(env, monkeypatch):
    cfg, project, _ = env
    monkeypatch.setenv("FAKE_CODEX_LAZY", "1")
    u = project.meta["usage"]
    cfg["budgets"].update(max_total_tokens=180000, min_call_tokens=4096)
    project.add_usage(175850 - u["input_tokens"] - u["output_tokens"], 0)
    out, _ = _run(cfg, project)
    assert out.status == "budget" and "4096" in out.error
    assert len([e for e in project.log.read() if e["kind"] == "agent/attempt"]) == 1


def test_codex_bridge_stops_repeating_failed_submissions(env, monkeypatch):
    from artel.adapters.agent import loop

    cfg, project, _ = env
    monkeypatch.setattr(loop, "execute_tool", lambda *args: ("unknown artifact", True))
    out, _ = _run(cfg, project)
    stages = [e["stage"] for e in project.log.read() if e["kind"] == "agent/loop"]
    assert stages == ["warn", "stop"]
    assert out.status == "stalled" and out.error.startswith("loop")
