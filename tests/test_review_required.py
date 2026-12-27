"""Missing reviewer output cannot approve work or turn into worker retries."""
from types import SimpleNamespace

import pytest

from artel.agent import Outcome
from artel.manager import Manager, new_kernel, resume, run_goal
from artel.plugins.board_tools import review_verdict
from artel.project import DEFAULT_CONFIG, Project, deep_merge
from artel.tooling import ToolError


@pytest.fixture
def cfg(tmp_path, monkeypatch):
    monkeypatch.setenv("ARTEL_HOME", str(tmp_path / "home"))
    return deep_merge(DEFAULT_CONFIG, {"provider": "scripted", "backoff_base_s": 0.01})


@pytest.mark.parametrize("failure", ["crash", "empty", "malformed"])
def test_missing_verdict_pauses_then_resumes_same_submission(cfg, monkeypatch, failure):
    calls = []

    def fail(self, task):
        calls.append(task["id"])
        if len(calls) > 3:
            self.stop.set()  # bound the test even if the scheduler regresses
        if failure == "crash":
            raise RuntimeError("review plugin crashed")
        gates = [{"command": "check", "exit": 0, "output": ""}]
        if failure == "malformed":
            return gates, Outcome("terminal", ("review_verdict", {"passed": "false", "feedback": "bad"}))
        return gates, Outcome("stalled")

    with monkeypatch.context() as patch:
        patch.setattr(Manager, "job_review", fail)
        project, status = run_goal("Write a short guide to SQLite WAL mode", cfg)
    assert status == "waiting_human"
    tid = calls[0]
    assert calls == [tid] * 3
    assert tid in project.meta["blocked_reason"]
    task = project.board.get(tid)
    assert task["status"] == "review" and task["attempts"] == 0
    assert not project.log.read(kinds={"review/verdict", "manager/merged"})
    assert len(project.log.read(kinds={"manager/review_paused"})) == 1
    project, status = resume(project.slug, cfg)
    assert status == "done" and not project.meta["blocked_reason"]
    assert project.board.get(tid)["result"] == task["result"]
    assert len([r for r in project.board.runs() if r["task_id"] == tid]) == 1
    assert any(e["task_id"] == tid and e["passed"] for e in project.log.read(kinds={"review/verdict"}))


@pytest.mark.parametrize("code", [0, 1])
def test_only_missing_verdicts_consume_retries(cfg, code):
    project = Project.create("review", cfg, name="review")
    kernel = new_kernel(cfg)
    m = Manager(kernel, project)
    try:
        tid = m.board.add_task("inventory", assignee="Ada")
        m.board.update(tid, status="review")
        gates = [{"command": "check", "exit": code, "output": ""}]
        for status in ("error", "stopped", "budget", "turn_limit"):
            m.on_review(tid, (gates, Outcome(status)))
        assert m.review_retries[tid] == 2
        m.on_review(tid, (gates, Outcome("terminal", ("review_verdict", {"passed": True, "feedback": "ok"}))))
        assert tid not in m.review_retries
        assert m.board.get(tid)["status"] == ("ready" if code else "done")
    finally:
        m.pool.shutdown()
        kernel.shutdown(reason="test")
        project.board.close()


@pytest.mark.parametrize("fields", [{"passed": "false"}, {"checks_cover_criteria": "false"}, {"feedback": None}])
def test_invalid_verdict_never_sets_terminal(fields):
    ctx = SimpleNamespace(terminal=None)
    with pytest.raises(ToolError):
        review_verdict(ctx, **{"passed": True, "feedback": "ok", **fields})
    assert ctx.terminal is None
