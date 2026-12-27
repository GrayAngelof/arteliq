import json
import subprocess

import pytest

from scripts import compare_strategies as race


def test_default_cli_uses_same_seed_settings_and_hidden_checks(tmp_path, monkeypatch):
    seed = tmp_path / "seed"
    seed.mkdir()
    (seed / "hello.py").write_text("old")
    task = {"goal": "Fix", "dir": str(tmp_path), "seed": "seed", "timeout_s": 60}
    turn = json.dumps({"type": "turn.completed", "usage": {
        "input_tokens": 100, "cached_input_tokens": 75, "output_tokens": 10}})

    def cli(args, **kw):
        assert args[:2] == ["codex", "exec"] and "multi_agent" not in str(args)
        assert 'model_reasoning_effort="high"' in args and args[args.index("-m") + 1] == "fake"
        assert kw["timeout"] == 60 and kw["input"] == task["goal"]
        target = kw["cwd"] / "hello.py"
        assert target.read_text() == "old"
        target.write_text("new")
        return subprocess.CompletedProcess(args, 0, turn)

    monkeypatch.setattr(subprocess, "run", cli)
    monkeypatch.setattr(race.bench, "run_hidden", lambda t, d: {"pass": (d / "hello.py").read_text() == "new"})
    result = race.direct(task, tmp_path / "direct", "fake", "high")
    assert result["pass"] and result["tokens"] == 35 and (seed / "hello.py").read_text() == "old"
    assert result["cached_tokens"] == 75
    assert race._usage("") is None
    assert race._usage(turn + "\n" + turn) is None


def test_three_clean_arms_and_rotating_order(tmp_path, monkeypatch):
    task = {"id": "x", "dir": str(tmp_path), "goal": "x", "timeout_s": 10, "hidden": ["check"]}
    monkeypatch.setattr(subprocess, "check_output", lambda *a, **kw: "fixed")

    def measure(name, t, directory, model, effort):
        directory.mkdir()
        return {"exit": 0, "pass": True, "wall_s": 5, "tokens": 99, "secret": "omit me"}

    monkeypatch.setattr(race, "measure", measure)
    root = tmp_path / "output"
    report = race.experiment(task, root, "m", "high", 100, 2)
    assert [r["strategy"] for r in report["rows"]] == ["codex", "team", "adaptive", "team", "adaptive", "codex"]
    assert all(r["result"] == "solved" for r in report["rows"])
    assert "omit me" not in (root / "comparison.json").read_text()
    with pytest.raises(FileExistsError):
        race.experiment(task, root, "m", "high", 100, 2)


@pytest.mark.parametrize("change,expected", [
    ({"usage_missing": 1}, "unverified"), ({"settings_match": False}, "unverified"),
    ({"status": "paused_budget"}, "failed"), ({"exit": 1}, "failed"), ({"tokens": 101}, "over_budget"),
    ({"wall_s": 11}, "failed"),
    ({"pass": False}, "failed"), ({"tokens": 100}, "solved"),
])
def test_budget_is_per_solution(change, expected):
    row = {"pass": True, "tokens": 90, "wall_s": 10, "exit": 0}
    assert race.outcome({**row, **change}, 10, 100) == expected


def test_adaptive_and_team_differ_only_in_route(tmp_path, monkeypatch):
    configs = []

    def run(task, root, config, directory):
        configs.append(config)
        return {}

    monkeypatch.setattr(race.bench, "run_task", run)
    for name in ("team", "adaptive"):
        race.measure(name, {}, tmp_path, "m", "medium")
    assert [c.pop("roles")["adaptive"] for c in configs] == [False, True]
    assert configs[0] == configs[1]
    assert not configs[0]["failover"] and not configs[0]["codex"]["sandbox_fallback"]


def test_pilot_is_eligible_and_checks_distinguish_real_fix(tmp_path):
    import shutil

    from artel import adaptive
    from artel.project import DEFAULT_CONFIG, Project, deep_merge

    root = race.ROOT / "bench" / "strategies"
    task, = race.bench.load_tasks(root, only=["rounding"])
    seed = root / "rounding" / "seed"
    cfg = deep_merge(DEFAULT_CONFIG, {"roles": {"adaptive": True}})
    p = Project.create(task["goal"], cfg, home=tmp_path / "project", seed=seed)
    assert adaptive.select(p, cfg)["target"] == "amounts.py"
    assert not race.bench.run_hidden(task, p.shared)["pass"]
    good = tmp_path / "fixed"
    shutil.copytree(seed, good)
    (good / "amounts.py").write_text(
        "from decimal import Decimal, ROUND_HALF_UP\n"
        "def cents(amount): return int((Decimal(amount)*100).to_integral_value(rounding=ROUND_HALF_UP))\n")
    assert race.bench.run_hidden(task, good)["pass"]


def test_ticket_import_benchmark_detects_partial_solutions(tmp_path):
    import shutil

    root = race.ROOT / "bench" / "strategies"
    task, = race.bench.load_tasks(root, only=["ticket-import"])
    app = tmp_path / "app"
    shutil.copytree(root / task["id"] / "seed", app)

    def passes():
        return race.bench.run_hidden(task, app)["pass"]

    assert not passes()
    module = app / "tickets.py"
    module.write_text(module.read_text() + '''
import csv
import io


def import_csv(text):
    rows = (row for row in csv.reader(io.StringIO(text)) if row)
    if next(rows, None) != ["id", "title"]:
        raise ValueError("invalid header")
    result = {}
    for row in rows:
        key, title = (field.strip() for field in row)
        if not key or not title or result.setdefault(key, title) != title:
            raise ValueError("invalid record")
    return [create(key, title) for key, title in result.items()]
''')
    assert not passes()  # API only
    cli = app / "cli.py"
    cli.write_text(cli.read_text().replace("def main(args):", '''def main(args):
    if args == ["import"]:
        from tickets import import_csv
        try:
            print(json.dumps(import_csv(sys.stdin.read())))
        except ValueError as exc:
            print(exc, file=sys.stderr)
            return 2
        return 0'''))
    assert passes()
    module.write_text(module.read_text().replace('"title": title', '"title": title.strip()'))
    assert not passes()  # regression in legacy create
