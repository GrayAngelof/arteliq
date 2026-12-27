"""Offline regression tests for evolution under subscriptions and changing benchmark inputs."""
from copy import deepcopy

import pytest

from artel.evolve import bench
from artel.evolve.engine import Evolution, Policy
from artel.evolve.integrity import mode_digest, task_digest


def suite(ok=True, **metrics):
    row = {"id": "a", "pass": ok, "partial": float(ok), "tokens": 100, "duration_s": 10,
           "cost_usd": 0, "usd_known": False, **metrics}
    return {"results": [row], "summary": bench.summarize([row])}


@pytest.mark.parametrize("metric,value", [("tokens", 1000), ("duration_s", 100), ("wall_s", 100),
                                          ("tokens", 0), ("usage_missing", 1)])
def test_subscription_limits_apply_to_competition_and_adoption(metric, value):
    cmp = bench.compare(suite(False), suite(**{metric: value}))
    policy = Policy()
    assert not policy.decide(cmp, {"ok": True}).accepted
    assert not policy.adopt(cmp, {"ok": True}, []).accepted


def test_independent_limits_keep_boundary_and_ignore_unreported_price():
    policy = Policy(max_time_increase=0.25, max_token_increase=0.75)
    cmp = bench.compare(suite(False), suite(tokens=175, duration_s=12.5))
    assert policy.decide(cmp, {"ok": True}).accepted
    assert policy.adopt(cmp, {"ok": True}, []).accepted
    assert not policy.decide(bench.compare(suite(False), suite(duration_s=13)), {"ok": True}).accepted
    assert not policy.decide(bench.compare(suite(False), suite(tokens=176)), {"ok": True}).accepted


def test_savings_need_complete_measurements_and_no_regression():
    p = Policy()
    assert p.decide(bench.compare(suite(), suite(tokens=70)), {"ok": True}).accepted
    for before, after in [(suite(usage_missing=1), suite(tokens=70)), (suite(), suite(False, tokens=70)),
                          (suite(), suite(tokens=70, duration_s=40))]:
        assert not p.decide(bench.compare(before, after), {"ok": True}).accepted


@pytest.mark.parametrize("ids", [[], ["a", "a"], ["b"], ["a", "b"]])
def test_no_intersection_scoring(ids):
    bad = suite()
    bad["results"] = [dict(bad["results"][0], id=i) for i in ids]
    with pytest.raises(ValueError):
        bench.compare(bad, suite())
    with pytest.raises(ValueError):
        bench.compare(suite(), bad)


def test_unavailable_screen_is_not_replaced_by_full_suite(tmp_path):
    with pytest.raises(ValueError):
        Evolution._subset(suite(), ["a", "b"])
    with pytest.raises(ValueError):
        bench.load_tasks(tmp_path, only=["not-here"])
    with pytest.raises(ValueError):
        bench.run_suite(tmp_path, {}, tmp_path, tasks=[])


@pytest.mark.parametrize("field", ["runtime", "config", "mode_hash"])
def test_mode_mismatch(field):
    with pytest.raises(ValueError, match=field):
        bench.compare(suite(), {**suite(), field: "other"})


def test_hash_locks_tests_seed_goal_and_mode(tmp_path):
    task = {"id": "a", "dir": str(tmp_path), "goal": "x", "seed": "seed", "hidden": ["test"]}
    for name in ("hidden", "seed"):
        folder = tmp_path / name
        folder.mkdir()
        before = task_digest(task)
        (folder / "code").write_text("change")
        assert task_digest(task) != before
    assert task_digest(task) != task_digest(dict(task, goal="y"))
    assert mode_digest({"effort": "low"}) != mode_digest({"effort": "high"})
    with pytest.raises(ValueError, match="inputs"):
        bench.compare(suite(task_hash="old"), suite(task_hash="new"))


def test_repeats_match_by_id_and_round_not_order(tmp_path, monkeypatch):
    monkeypatch.setattr(bench, "run_task", lambda *args: suite()["results"][0])
    a = bench.run_suite(tmp_path, {}, tmp_path, tasks=[{"id": "a", "dir": str(tmp_path)}], repeats=2)
    b = deepcopy(a)
    b["results"].reverse()
    b["results"][1].update({"pass": False, "partial": 0})
    b["summary"] = bench.summarize(b["results"])
    assert bench.compare(a, b)["regressed"] == ["a#1"]
    b["results"][0]["repeat"] = 0
    with pytest.raises(ValueError, match="duplicate"):
        bench.compare(a, b)


def test_unknown_usage_invalidates_cached_baseline(tmp_path, monkeypatch):
    import json

    ev = Evolution.__new__(Evolution)
    ev.tasks, ev.bench_config, ev.bench_fn = None, {}, ev._bench
    task = {"id": "a", "dir": str(tmp_path), "goal": "old"}
    monkeypatch.setattr(bench, "load_tasks", lambda only: [task])
    data = {**suite(task_hash=task_digest(task)), "mode_hash": mode_digest({})}
    path = tmp_path / "baseline.json"
    path.write_text(json.dumps(data))
    assert ev._valid_cache(path, None)
    ev.bench_config = {"effort": "high"}
    assert not ev._valid_cache(path, None)
    ev.bench_config = {}
    task["goal"] = "new"
    assert not ev._valid_cache(path, None)
    task["goal"] = "old"
    data["summary"]["usage_missing"] = 1
    path.write_text(json.dumps(data))
    assert not ev._valid_cache(path, None)


@pytest.mark.parametrize("invalid", [float("nan"), -0.1, float("inf")])
def test_invalid_resource_limits_rejected(invalid):
    with pytest.raises(ValueError, match="finite"):
        Policy(max_token_increase=invalid)


def test_confirm_requires_same_hidden_checks(tmp_path, monkeypatch):
    ev = Evolution.__new__(Evolution)
    base = suite(task_hash="real")
    cmp = bench.compare(base, suite(False, task_hash="real"))
    monkeypatch.setattr(ev, "_bench_call", lambda *a, **kw: suite(task_hash="changed"))
    with pytest.raises(ValueError, match="inputs"):
        ev._confirm(tmp_path, base, cmp, "round", None)


@pytest.mark.parametrize("created", [False, True])
def test_timeout_cannot_win_even_with_passing_hidden_checks(tmp_path, monkeypatch, created):
    import subprocess

    def timed_out(*args, **kwargs):
        raise subprocess.TimeoutExpired("bench", 1)

    monkeypatch.setattr(subprocess, "run", timed_out)
    if created:
        (tmp_path / "project.json").write_text("{}")
        monkeypatch.setattr(bench, "_project_dir", lambda home: tmp_path)
        monkeypatch.setattr(bench, "collect_metrics", lambda path: {"tokens": 5})
        monkeypatch.setattr(bench, "run_hidden", lambda *a: {"pass": True, "partial": 1})
    row = bench.run_task({"id": "a", "goal": "test", "timeout_s": 1}, tmp_path, {}, tmp_path)
    assert row["timeout"] and not row["pass"] and row["partial"] == 0
    assert bench.summarize([row])["usage_missing"]


def test_final_combination_must_be_measured_within_budget(tmp_path, monkeypatch):
    ev = Evolution.__new__(Evolution)
    ev.policy = Policy()
    calls = []

    def measure(*args):
        calls.append(args)
        return suite(), suite(tokens=600), None

    monkeypatch.setattr(ev, "_versus", measure)
    previous = {"accepted": True, "included": ["a", "b"]}
    assert ev._check_final(1, "sha", tmp_path, ["a", "b"], previous, lambda: 0).accepted
    assert not ev._check_final(1, "sha", tmp_path, ["a"], previous, lambda: 0).accepted
    assert not calls
    decision = ev._check_final(1, "sha", tmp_path, ["a"], previous, lambda: 1)
    assert len(calls) == 1 and not decision.accepted and "tokens" in decision.reason


def test_excluded_items_do_not_reenter_the_final_combination():
    pending = [{"branch": "a"}, {"branch": "b"}]
    adopted = [{"branch": "c"}]
    excluded = {"a": "conflict", "c": "test failed"}
    included = Evolution._included(["b"], excluded, pending, adopted)
    assert not adopted
    assert included == pending == [{"branch": "b"}]


def test_failed_repair_records_evidence_and_stops_at_the_round_limit(monkeypatch):
    from artel.evolve.engine import Decision

    ev = Evolution.__new__(Evolution)
    monkeypatch.setattr(ev, "_phase", lambda msg: None)
    requests = []

    def repair(item, prompt):
        requests.append(prompt)
        item["repairs"] = [{"error": "cannot repair"}]
        return False

    monkeypatch.setattr(ev, "_repair", repair)
    item = {}
    checks = [{"command": "verify", "output": "bad result", "exit": 1}]
    assert ev._failed_checks(item, suite(False, checks=checks), ["a"])
    decision = Decision(False, "regression")
    assert ev._retry_stack([item], decision, 0, 1) == []
    assert "bad result" in requests[0] and "cannot repair" in item["reason"]
    assert ev._retry_stack([item], decision, 1, 1) == []
    assert len(requests) == 1 and item["stage"] == "blocked"


@pytest.mark.parametrize("bad", [None, -1, float("nan"), float("inf")])
def test_invalid_readings_do_not_create_savings(bad):
    base = suite()["summary"]
    ratio, problem = Policy().resources(base, dict(base, tokens=bad))
    assert ratio == 0 and "invalid tokens" in problem


def test_known_zero_and_unknown_price_have_distinct_policies():
    p = Policy()
    zero = suite(False, usd_known=True)["summary"]
    paid = suite(cost_usd=1, usd_known=True)["summary"]
    assert p.resources(zero, paid)[1]
    assert not p.resources(dict(zero, usd_known=False), paid)[1]
    assert p.resources(paid, zero) == (-1, "")
    assert p.resources({}, {})[1]


def test_uneven_repeats_and_missing_ids_are_rejected():
    for value in ("", " ", None):
        with pytest.raises(ValueError, match="invalid task id"):
            bench.compare(suite(id=value), suite())
    invalid = suite()
    invalid["repeats"] = 2
    with pytest.raises(ValueError, match="incomplete"):
        bench.compare(invalid, suite())
    invalid["results"].append(dict(invalid["results"][0], id="b"))
    invalid["summary"] = bench.summarize(invalid["results"])
    with pytest.raises(ValueError, match="missing benchmark repetitions"):
        bench.compare(invalid, suite())


def test_saved_benchmark_rejects_stale_totals_and_missing_fingerprints():
    report = dict(suite(task_hash="task"), mode_hash="mode")
    altered = deepcopy(report)
    altered["results"][0]["usage_missing"] = 1
    with pytest.raises(ValueError, match="summary"):
        bench.compare(report, altered)
    del report["results"][0]["task_hash"]
    with pytest.raises(ValueError, match="hash"):
        bench.compare(report, report)
