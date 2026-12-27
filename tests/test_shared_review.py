"""A guard must never roll back a sibling's changes or validate the tree it changed."""
import shutil
import threading
from concurrent.futures import Future, ThreadPoolExecutor
from types import SimpleNamespace

import pytest

from artel.agent import Outcome
from artel.manager import Manager, new_kernel
from artel.project import DEFAULT_CONFIG, Project, deep_merge
from artel.runtimes import judge_guard, run_agent
from artel.snapshot import _WorkspaceAccess, workspace_access
from artel.tooling import ToolContext

pytestmark = pytest.mark.skipif(shutil.which("git") is None, reason="snapshots require git")


@pytest.fixture
def manager(tmp_path, monkeypatch):
    monkeypatch.setenv("ARTEL_HOME", str(tmp_path / "home"))
    cfg = deep_merge(DEFAULT_CONFIG, {"provider": "scripted", "runtime": "probe"})
    project = Project.create("test", cfg, name="shared", workdir=str(tmp_path / "wd"))
    kernel = new_kernel(cfg)
    m = Manager(kernel, project)
    try:
        yield m
    finally:
        m.pool.shutdown()
        kernel.shutdown(reason="test")
        project.board.close()


def _task(m, name, status="ready", **fields):
    tid = m.board.add_task(name, assignee=name)
    m.board.update(tid, status=status, **fields)
    return tid


def _record_jobs(m, monkeypatch):
    def record(key, fn, *args):
        assert key not in m.jobs
        kind, tid = key.split(":", 1)
        assert fn == {"work": m.job_work, "review": m.job_review, "replan": m.job_replan}[kind]
        assert args == (m.board.get(tid),)
        m.jobs[key] = Future()
    monkeypatch.setattr(m, "_submit", record)


def test_workers_form_one_batch_before_review(manager, monkeypatch):
    m = manager
    _record_jobs(m, monkeypatch)
    a, b = _task(m, "A"), _task(m, "B")
    m.schedule()
    assert set(m.jobs) == {"work:" + a, "work:" + b}
    assert m.snapshots[a] == m.snapshots[b] == m.snapper.track()
    baselines = m.project.log.read(kinds={"manager/snapshot"})
    assert len(baselines) == 2
    assert {e["task_id"]: e["tree"] for e in baselines} == m.snapshots
    m.jobs.pop("work:" + a)
    m.board.update(a, status="review")
    m.schedule()
    assert set(m.jobs) == {"work:" + b}
    m.jobs.clear()
    m.board.update(b, status="review")
    c = _task(m, "C")
    m.schedule()
    assert len(m.jobs) == 1
    first, = m.jobs
    assert first in {"review:" + a, "review:" + b}
    m.schedule()
    assert list(m.jobs) == [first]
    m.board.update(first.split(":")[1], status="done")
    m.jobs.clear()
    m.schedule()
    assert set(m.jobs) == {"review:" + a, "review:" + b} - {first}
    assert m.board.get(c)["status"] == "ready"


@pytest.mark.parametrize("overlap", [True, False])
def test_start_over_keeps_other_workers_files(manager, monkeypatch, overlap):
    m = manager
    _record_jobs(m, monkeypatch)
    a = _task(m, "A")
    if overlap:
        _task(m, "B")
    m.schedule()
    if not overlap:  # a pending first attempt may span another batch
        m.jobs.clear()
        m.board.update(a, status="blocked", needs_human=1)
        _task(m, "B")
        m.schedule()
    m.jobs.clear()
    other = m.project.shared / "other.py"
    other.write_text("completed")
    m.board.update(a, status="review")
    out = Outcome("terminal", ("review_verdict", {"passed": False, "feedback": "START OVER"}))
    tree = m.snapshots[a]
    m.on_review(a, ([], out))
    assert other.read_text() == "completed"
    assert m.board.get(a)["status"] == "ready"
    event, = m.project.log.read(kinds={"manager/snapshot_preserved"})
    assert event["task_id"] == a and event["tree"] == tree
    notice, = [c for c in m.board.comments(a) if c["author"] == "manager"]
    assert notice["body"] == ("Other tasks also worked in shared/. Kept their changes. "
                              "Redo only this task's part without resetting the directory.")


def test_new_solo_attempt_can_reset_after_an_earlier_batch(manager, monkeypatch):
    m = manager
    _record_jobs(m, monkeypatch)
    a, b = _task(m, "A"), _task(m, "B")
    m.schedule()
    m.jobs.clear()
    for tid in (a, b):
        m.snapshots.pop(tid)
    other = m.project.shared / "other.py"
    other.write_text("keep")
    m.board.update(b, status="done")
    m.board.update(a, status="ready")
    m.schedule()
    other.write_text("incorrect")
    m._reset_submission(a, m.snapshots[a])
    assert other.read_text() == "keep"


def test_worktrees_can_review_in_parallel_but_not_merge_during_a_replan(manager, monkeypatch):
    m = manager
    _record_jobs(m, monkeypatch)
    m.iso = object()  # all jobs recorded above, no actual git operations
    a, b = _task(m, "A", "review"), _task(m, "B", "review")
    c, d = _task(m, "C"), _task(m, "D", "blocked")
    m.schedule()
    assert set(m.jobs) == {"review:" + a, "review:" + b, "work:" + c}
    assert not m.snapshots
    m.schedule()
    m.jobs.clear()
    for tid in [a, b]:
        m.board.update(tid, status="done")
    m.schedule()
    assert set(m.jobs) == {"replan:" + d}
    m.board.update(c, status="review")
    m.schedule()
    assert set(m.jobs) == {"replan:" + d}
    m.jobs.clear()
    m.jobs["audit"] = Future()
    m.schedule()
    assert set(m.jobs) == {"audit"}


def test_replan_and_review_wait_for_each_other(manager, monkeypatch):
    m = manager
    _record_jobs(m, monkeypatch)
    a = _task(m, "A", "blocked")
    b = _task(m, "B", "ready")
    m.schedule()
    assert set(m.jobs) == {"replan:" + a}
    m.board.update(b, status="review")
    m.schedule()
    assert set(m.jobs) == {"replan:" + a}


@pytest.mark.parametrize("first", ["worker", "reviewer"])
def test_guard_waits_for_the_other_agent_and_preserves_sibling(manager, first):
    project = manager.project
    peer = Project(project.root, project.config)
    entered = threading.Event()
    started = threading.Event()
    other = project.shared / "other.py"

    def run(role):
        started.set()
        with judge_guard(peer, role, None, "native"):
            entered.set()
            if role == "worker":
                other.write_text("keep")

    second = "reviewer" if first == "worker" else "worker"
    try:
        with ThreadPoolExecutor(1) as pool:
            with judge_guard(project, first, None, "native"):
                future = pool.submit(run, second)
                assert started.wait(5)
                assert not entered.wait(0.25)
                if first == "worker":
                    other.write_text("keep")
            future.result(timeout=10)
        assert entered.is_set() and other.read_text() == "keep"
        assert not project.log.read(kinds={"agent/readonly_violation"})
    finally:
        peer.board.close()


def test_concurrent_writers_and_independent_worktrees_are_not_serialized(manager, tmp_path):
    shared = manager.project.shared
    other = tmp_path / "separate"
    other.mkdir()
    release = threading.Event()
    active = threading.Event()

    def run():
        with workspace_access.hold(shared, False):
            active.set()
            assert release.wait(10)

    with ThreadPoolExecutor(2) as pool:
        try:
            with workspace_access.hold(shared, False):
                worker = pool.submit(run)
                assert active.wait(5)
                with workspace_access.hold(other, True):
                    release.set()
                worker.result(timeout=5)
        finally:
            release.set()
    assert shared.resolve() not in workspace_access.users


@pytest.mark.parametrize("variant", ["direct", "hook", "variant"])
def test_discard_changed_verdict_and_keep_usage(manager, variant):
    m = manager
    tid = _task(m, "A", "review")
    shared = m.project.shared
    (shared / "product.py").write_text("before")
    policy = m.project.root / "policy.yaml"
    policy.write_text("original")
    observed = []

    def judge(kernel, project, **kw):
        assert kernel is m.kernel and project is m.project
        assert kw["role"] == "reviewer" and kw["ctx"].task["id"] == tid
        if variant == "variant":
            assert kw["variant"] == "a"
        (shared / "product.py").write_text("changed")
        policy.write_text("changed")
        return Outcome("terminal", ("review_verdict", {"passed": True, "feedback": "ok"}),
                       usage={"input_tokens": 32, "output_tokens": 4, "cached": 2})

    m.kernel.register_runtime("probe", judge)
    if variant == "hook":
        m.kernel.on("agent_end", lambda outcome, **kw: observed.append((outcome.status, kw)))
    if variant == "variant":
        m.kernel.config["runtime"] = "probe:a"
    ctx = ToolContext(m.kernel, m.project, role="reviewer", workspace=shared, task=m.board.get(tid))
    out = run_agent(m.kernel, m.project, role="reviewer", ctx=ctx)
    assert out.name is None and out.status == "error"
    assert out.error == "Files changed during read-only verification. Discarded the decision."
    assert out.usage == {"input_tokens": 32, "output_tokens": 4, "cached": 2}
    assert (shared / "product.py").read_text() == "before" and policy.read_text() == "original"
    m.on_review(tid, ([], out))
    assert m.review_retries[tid] == 1 and m.board.get(tid)["status"] == "review"
    assert not m.project.log.read(kinds={"review/verdict"})
    event, = m.project.log.read(kinds={"agent/readonly_violation"})
    assert event["restored"] and event["task_id"] == tid
    assert event["role"] == event["actor"] == "reviewer"
    assert event["runtime"] == m.kernel.config["runtime"]
    if variant == "hook":
        (status, info), = observed
        assert status == "error" and info["project"] is m.project
        assert info["role"] == "reviewer" and info["task"]["id"] == tid


def test_runtime_exception_releases_guard_and_restores(manager):
    p = manager.project
    with pytest.raises(RuntimeError, match="interrupt"), judge_guard(p, "reviewer", None, "native"):
        (p.shared / "bad").write_text("not part of the submission")
        raise RuntimeError("interrupt")
    assert not (p.shared / "bad").exists()
    assert p.shared.resolve() not in workspace_access.users
    with judge_guard(SimpleNamespace(), "reviewer", None, "native") as result:
        assert result is None


def test_real_pool_holds_review_until_slow_sibling_finishes(manager, monkeypatch):
    """A fast submission previously let its review undo a still running worker's next edit."""
    m = manager
    a, b = _task(m, "A"), _task(m, "B")
    peer_active = threading.Event()
    release_peer = threading.Event()
    sibling = m.project.shared / "other.py"

    def work(task):
        if task["id"] == b:
            peer_active.set()
            assert release_peer.wait(15)
            sibling.write_text("completed")
        else:
            assert peer_active.wait(10)
        return task["id"]

    def review(task):
        with judge_guard(m.project, "reviewer", None, "probe"):
            assert sibling.read_text() == "completed"

    def submitted(tid, result):
        assert result == tid
        m.board.update(tid, status="review")

    monkeypatch.setattr(m, "job_work", work)
    monkeypatch.setattr(m, "on_work", submitted)
    monkeypatch.setattr(m, "job_review", review)
    try:
        m.schedule()
        assert m.jobs["work:" + a].result(timeout=10) == a
        m.collect()
        m.schedule()
        assert set(m.jobs) == {"work:" + b}
    finally:
        release_peer.set()
    assert m.jobs["work:" + b].result(timeout=10) == b
    m.collect()
    m.schedule()
    first, = m.jobs.values()
    first.result(timeout=10)
    assert sibling.read_text() == "completed"
    assert not m.project.log.read(kinds={"agent/readonly_violation"})


def test_clean_observed_runtime_and_missing_plugin(manager):
    m = manager
    m.kernel.register_runtime("probe", lambda kernel, project, **kw: Outcome("terminal", ("verdict", kw)))
    m.kernel.on("before_agent_start", lambda agent, **kw: agent.update(system="changed", tool_names=["read"]))
    out = run_agent(m.kernel, m.project, role="reviewer")
    assert out.name == "verdict" and out.payload["system"] == "changed" and out.payload["tool_names"] == ["read"]
    m.kernel.config["runtime"] = "missing:variant"
    with pytest.raises(RuntimeError, match=r"no runtime plugin registered as 'missing:variant'.*probe"):
        run_agent(m.kernel, m.project, role="reviewer")


def test_new_workspace_coordinator_does_not_inherit_inflight_directories(tmp_path):
    first = _WorkspaceAccess()
    second = _WorkspaceAccess()
    with first.hold(tmp_path, True):
        assert not second.users
        with second.hold(tmp_path, False):
            assert second.users == {tmp_path.resolve(): 1}
            assert first.users == {tmp_path.resolve(): -1}
    assert not first.users and not second.users


def test_claim_limits_active_assignees_and_expired_backoff(manager, monkeypatch):
    m = manager
    m.b["max_parallel"] = 2
    active = _task(m, "Ada", "running")
    m.jobs["work:" + active] = Future()
    busy = _task(m, "Ada")
    due = _task(m, "Bo", backoff_until=45.0)
    waiting = _task(m, "Cy", backoff_until=46.0)
    queued = _task(m, "Di")
    claims = []
    original = m.board.claim

    def claim(tid, worker):
        claims.append((tid, worker))
        return original(tid, worker)

    monkeypatch.setattr(m.board, "claim", claim)
    assert m._claim_workers(45.0) == [due]
    assert claims == [(due, "Bo")]
    assert all(m.board.get(tid)["status"] == "ready" for tid in [busy, waiting, queued])


def test_claim_batch_never_exceeds_slots_or_reuses_worker(manager):
    m = manager
    m.b["max_parallel"] = 2
    first = _task(m, "Ada")
    _task(m, "Ada")
    second = _task(m, "Bo")
    _task(m, "Cy")
    assert m._claim_workers(1) == [first, second]
    assert len(m.board.list(status=["running"])) == 2


def test_running_jobs_preserve_the_entire_task_id(manager):
    manager.jobs.update({"work:part:1": Future(), "work:part:2": Future(), "review:part:3": Future()})
    assert manager._running("work") == {"part:1", "part:2"}


def test_paused_review_does_not_prevent_another_review(manager, monkeypatch):
    from artel.manager import MAX_REVIEW_FAILURES
    m = manager
    _record_jobs(m, monkeypatch)
    a, b = _task(m, "A", "review"), _task(m, "B", "review")
    m.review_retries[a] = MAX_REVIEW_FAILURES
    m.schedule()
    assert set(m.jobs) == {"review:" + b}


def test_disappearing_unapproved_policy_file_does_not_mask_violation(manager, monkeypatch):
    from pathlib import Path
    p = manager.project
    policy = p.root / "policy.yaml"
    original = Path.unlink

    def race(path, **kw):
        if path == policy and path.exists():
            original(path)
        return original(path, **kw)

    with monkeypatch.context() as patch:
        patch.setattr(Path, "unlink", race)
        with judge_guard(p, "reviewer", None, "native") as changed:
            policy.write_text("unauthorized")
    assert not policy.exists()
    assert changed == ["../policy.yaml"]


def test_transport_error_without_a_verdict_survives_guard_cleanup(manager):
    def fail(kernel, project, **kw):
        (project.shared / "temporary").write_text("temporary")
        return SimpleNamespace(status="error", error="transport interrupted", usage={})

    manager.kernel.register_runtime("probe", fail)
    out = run_agent(manager.kernel, manager.project, role="reviewer")
    assert out.error == "transport interrupted" and out.status == "error"
    assert not (manager.project.shared / "temporary").exists()


def test_unavailable_runtime_identifies_the_failed_task(manager):
    from artel.runtimes import NO_EXECUTOR
    m = manager
    m.kernel.config["runtime"] = "none"
    tid = _task(m, "A", "review")
    ctx = ToolContext(m.kernel, m.project, role="reviewer", workspace=m.project.shared, task=m.board.get(tid))
    out = run_agent(m.kernel, m.project, role="reviewer", ctx=ctx)
    assert out.status == "error" and out.cost_usd == 0 and out.error == NO_EXECUTOR
    event, = m.project.log.read(kinds={"llm/error"})
    assert event["actor"] == "reviewer" and event["task_id"] == tid and event["error"] == NO_EXECUTOR
    assert run_agent(m.kernel, m.project, role="auditor").error == NO_EXECUTOR
    assert m.project.log.read(kinds={"llm/error"})[-1]["task_id"] is None
