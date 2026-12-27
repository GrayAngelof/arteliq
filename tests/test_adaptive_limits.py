from copy import deepcopy

from artel.evolve import bench
from artel.evolve.engine import Evolution, Policy


def report(*values):
    rows = [{"id": str(i), "task_hash": "test", "wall_s": n, "tokens": n, "usd_known": False,
             "pass": True, "partial": 1.0} for i, n in enumerate(values)]
    return {"mode_hash": "mode", "results": rows, "summary": bench.summarize(rows)}


def test_mismatched_usage():
    events = [{"kind": "agent/start", "invocation_id": "x"}, {"kind": "agent/end", "invocation_id": "y"}]
    assert bench._usage_flags(events)["usage_missing"]
    events[1]["invocation_id"] = "x"
    assert not bench._usage_flags(events)["usage_missing"]
    assert bench._usage_flags(events + events)["usage_missing"]
    assert bench._usage_flags([{"kind": "agent/start"}, {"kind": "agent/end"}])["usage_missing"] == 0


def test_partial_recovery(tmp_path, monkeypatch):
    ev = Evolution.__new__(Evolution)
    base = report(100)
    base["results"][0].update({"pass": False, "partial": 0.5})
    base["summary"] = bench.summarize(base["results"])
    bad = deepcopy(base)
    bad["results"][0]["partial"] = 0.25
    bad["summary"] = bench.summarize(bad["results"])
    for again, expected in [(base, []), (bad, ["0"])]:
        monkeypatch.setattr(ev, "_bench_call", lambda *a, again=again, **kw: again)
        assert ev._confirm(tmp_path, base, bench.compare(base, bad), "try", None) == expected


def test_each_task_has_its_own_budget():
    cmp = bench.compare(report(10, 990), report(100, 700))
    p = Policy()
    assert not p.decide(cmp, {"ok": True}).accepted
    assert not p.adopt(cmp, {"ok": True}, []).accepted


def test_reference_survives_restart_and_prevents_drift(tmp_path):
    from artel.evolve.integrity import anchored

    first = anchored(tmp_path, report(1600))
    second = anchored(tmp_path, report(2400))
    assert Policy().adopt(bench.compare(first, second), {"ok": True}, []).accepted
    assert not Policy().adopt(bench.compare(second, report(3600)), {"ok": True}, []).accepted
    changed = report(3000)
    changed["mode_hash"] = "other"
    assert anchored(tmp_path, changed)["results"][0]["reference"]["tokens"] == 3000


def test_incomplete_reference_is_not_persisted(tmp_path):
    from artel.evolve.integrity import anchored

    bad = report(10)
    bad["summary"]["usage_missing"] = 1
    anchored(tmp_path, bad)
    assert anchored(tmp_path, report(200))["results"][0]["reference"]["tokens"] == 200
