"""Offline regressions for the reviewer-context experiment."""
import json
import threading
from types import SimpleNamespace

import pytest

from artel.adapters.agent.codex_usage import Rollout, delta
from artel.agent import LoopDetector
from artel.budget import Budget


@pytest.mark.parametrize("cycle", [("pwd",), ("pwd", "ls"), ("pwd", "ls", "cat missing")])
def test_repeated_results_warn_then_stop(cycle):
    detector = LoopDetector()
    stages = []
    for cmd in cycle * 8:
        result = detector.observe_result("shell", {"command": cmd}, cmd, cmd == "cat missing")
        if result and result not in stages:
            stages.append(result)
        if result == "stop":
            break
    assert stages == ["warn", "stop"]


def test_progress_and_edits_break_cycles():
    detector = LoopDetector()
    for i in range(20):
        assert not detector.observe_result("shell", {"command": "tail log"}, str(i), False)
        assert not detector.observe_result("shell", {"command": "pwd"}, "same", False)
    for _ in range(4):
        assert not detector.observe_result("apply_patch", {}, "completed", False)
        for _ in range(4):
            assert not detector.observe_result("task_submit", {}, "wrong path", True)


def test_rollout_ignores_other_threads_cwds_and_partial_lines(tmp_path):
    thread = "01a29b7c-49f2-7461-ad4a-d3c3495fb428"
    folder = tmp_path / "sessions/2026/12/22"
    folder.mkdir(parents=True)
    p = folder / f"rollout-date-{thread}.jsonl"
    header = {"type": "session_meta", "payload": {"cwd": str(tmp_path), "id": thread}}
    total = dict(input_tokens=100, output_tokens=20, cached_input_tokens=90)
    info = {"total_token_usage": total}
    row = json.dumps({"type": "event_msg", "payload": {"type": "token_count", "info": info}}) + "\n"
    p.write_text(json.dumps(header) + "\nbroken\n" + row[:-2])
    ledger = Rollout(tmp_path, tmp_path)
    assert ledger.read(thread) is None
    with p.open("a") as f:
        f.write(row[-2:])
    assert ledger.read(thread) == dict(input_tokens=10, output_tokens=20, cached=90)
    assert Rollout(tmp_path, folder).read(thread) is None
    assert Rollout(tmp_path, tmp_path).read("../*") is None
    assert delta(ledger.read(thread), {"input_tokens": 11}) is None


def test_admission_releases_reservation_on_failure(tmp_path):
    budget = Budget({"budgets": {"max_total_tokens": 180000}})
    usage = dict(input_tokens=175000, output_tokens=0, cached=5000000)
    project = SimpleNamespace(root=tmp_path, meta={"usage": usage})
    one, two = [SimpleNamespace(project=project, stop_event=None, invocation_id=i) for i in range(2)]
    started, admitted = threading.Event(), threading.Event()

    def enter():
        started.set()
        with budget.admission(two):
            admitted.set()

    with pytest.raises(RuntimeError), budget.admission(one):
        thread = threading.Thread(target=enter)
        thread.start()
        assert started.wait(2) and not admitted.wait(0.05)
        assert not budget.at_limit(one, dict(input_tokens=10, output_tokens=5))
        raise RuntimeError
    thread.join(3)
    assert admitted.is_set()
    usage["input_tokens"] = 178070
    assert "1930" in budget(project)


def test_concurrent_pending_usage_and_settlement(tmp_path):
    budget = Budget({"budgets": {"max_total_tokens": 10000}})
    usage = dict(input_tokens=0, output_tokens=0, cached=10000000)
    project = SimpleNamespace(root=tmp_path, meta={"usage": usage})
    one, two = [SimpleNamespace(project=project, stop_event=None, invocation_id=i) for i in range(2)]
    with budget.admission(one), budget.admission(two):
        assert not budget.at_limit(one, dict(input_tokens=6000, output_tokens=0))
        assert budget.at_limit(two, dict(input_tokens=3000, output_tokens=1000))
        budget.settle(one, lambda: usage.update(input_tokens=6000))
        assert not budget.at_limit(two, dict(input_tokens=3000, output_tokens=999))
        assert budget.at_limit(two, dict(input_tokens=3000, output_tokens=1000))
