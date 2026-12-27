"""Offline by default. Run with python -m scripts.compare_strategies from the checkout."""
from __future__ import annotations

import argparse
import json
import shutil
import subprocess
import time
from pathlib import Path

from artel.adapters.agent import codex
from artel.evolve import bench
from artel.evolve.integrity import task_digest

ROOT = Path(__file__).resolve().parents[1]
STRATEGIES = ("codex", "team", "adaptive")


def _counters(stdout):
    turns = []
    for line in stdout.splitlines():
        try:
            events = codex.parse(line)
        except (TypeError, AttributeError, ValueError):
            return None
        turns.extend(e.data for e in events if e.kind == "usage")
    if len(turns) != 1:
        return None  # cannot disambiguate duplicate or partial accounting
    return turns[0]


def _usage(stdout):
    counts = _counters(stdout)
    return None if counts is None else counts["input_tokens"] + counts["output_tokens"]


def direct(task, directory, model, effort):
    workspace = directory / "shared"
    workspace.mkdir(parents=True)
    if task.get("seed"):
        shutil.copytree(Path(task["dir"]) / task["seed"], workspace, dirs_exist_ok=True)
    args = ["codex", "exec", "--json", "--ephemeral", "--skip-git-repo-check", "-s", "workspace-write",
            "-m", model, "-c", f'model_reasoning_effort="{effort}"',
            "-c", "sandbox_workspace_write.network_access=false"]
    for feature in codex.DEFAULTS["disable_features"]:
        args.extend(["-c", f"features.{feature}=false"])
    started = time.monotonic()
    try:
        proc = subprocess.run([*args, "-"], input=task["goal"], cwd=workspace, capture_output=True,
                              text=True, timeout=task["timeout_s"], encoding="utf-8", errors="replace")
    except subprocess.TimeoutExpired:
        return {"pass": False, "timeout": True, "usage_missing": 1, "wall_s": time.monotonic() - started}
    duration = time.monotonic() - started
    counts = _counters(proc.stdout)
    tokens = None if counts is None else counts["input_tokens"] + counts["output_tokens"]
    checks = bench.run_hidden(task, workspace)
    return {**checks, "pass": checks["pass"] and proc.returncode == 0, "exit": proc.returncode,
            "tokens": tokens, "cached_tokens": counts["cached"] if counts else None,
            "usage_missing": int(tokens is None), "wall_s": duration}


def measure(strategy, task, directory, model, effort):
    if strategy == "codex":
        return direct(task, directory, model, effort)
    cfg = {"effort": dict.fromkeys(("worker", "reviewer", "manager", "planner", "auditor", "intake",
                                     "librarian", "refiner", "concierge"), effort),
           "runtime": "codex", "failover": False, "roles": {"adaptive": strategy == "adaptive"},
           "sandbox": {"network": False}, "codex": {"model": model, "reasoning_effort": effort,
           "network": False, "sandbox_fallback": False,
           "extra_args": ["-c", "sandbox_workspace_write.network_access=false"]}}
    row = bench.run_task(task, ROOT, cfg, directory)
    if row.get("project"):
        project = Path(row["project"])
        meta = json.loads((project / "project.json").read_text(encoding="utf-8"))
        row["cached_tokens"] = meta["usage"].get("cached")
        path = project / "events.jsonl"
        events = [json.loads(line) for line in path.read_text(encoding="utf-8").splitlines() if line.strip()]
        starts = [e for e in events if e["kind"] == "agent/start"]
        row["settings_match"] = bool(starts) and all(
            e.get("model") == f"codex:{model}" and e.get("effort") == effort for e in starts)
        row["routes"] = [e["route"] for e in events if e["kind"] == "manager/route"]
        row["usage_missing"] = row["usage_missing"] or int(not any(e["kind"] == "agent/end" for e in events))
    return row


def outcome(row, seconds, limit):
    if row.get("exit") != 0 or not row["pass"] or row["wall_s"] > seconds or row.get("status", "done") != "done":
        return "failed"
    if row.get("usage_missing") or row.get("tokens") is None or row.get("settings_match") is False:
        return "unverified"
    return "solved" if row["tokens"] <= limit else "over_budget"


def experiment(task, root, model, effort, tokens, repeats):
    if min(tokens, repeats, task["timeout_s"]) <= 0 or not task.get("hidden"):
        raise ValueError("positive budgets, repetitions and hidden checks required")
    root.mkdir(parents=True, exist_ok=False, mode=0o700)
    fingerprint = task_digest(task)
    version = subprocess.check_output(["codex", "--version"], text=True).strip()
    revision = subprocess.check_output(["git", "rev-parse", "HEAD"], cwd=ROOT, text=True).strip()
    report = {"task": task["id"], "hash": fingerprint, "revision": revision, "codex": version,
              "model": model, "effort": effort, "tokens": tokens, "timeout_s": task["timeout_s"], "rows": []}
    path = root / "comparison.json"
    report["repeats"] = repeats
    path.write_text(json.dumps(report, indent=2), encoding="utf-8")
    for i in range(repeats):
        offset = i % len(STRATEGIES)
        for name in STRATEGIES[offset:] + STRATEGIES[:offset]:
            if task_digest(task) != fingerprint:
                raise ValueError("task inputs changed")
            row = measure(name, task, root / f"{i}-{name}", model, effort)
            result = outcome(row, task["timeout_s"], tokens)
            if task_digest(task) != fingerprint:
                raise ValueError("task inputs changed during measurement")
            fields = ("pass", "tokens", "cached_tokens", "wall_s", "usage_missing", "exit", "timeout",
                      "routes", "settings_match", "status")
            public = {k: row.get(k) for k in fields}
            report["rows"].append(dict(public, strategy=name, repeat=i, result=result))
            pending = root / "comparison.tmp"
            pending.write_text(json.dumps(report, indent=2), encoding="utf-8")
            pending.replace(path)
    return report


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("task")
    parser.add_argument("--tasks", type=Path, default=bench.DEFAULT_TASKS)
    parser.add_argument("--out", type=Path, required=True)
    parser.add_argument("--model", required=True)
    parser.add_argument("--effort", choices=("low", "medium", "high"), default="high")
    parser.add_argument("--tokens", type=int, required=True)
    parser.add_argument("--repeats", type=int, default=1)
    parser.add_argument("--run", action="store_true", help="execute trusted tasks using the model subscription")
    args = parser.parse_args()
    task, = bench.load_tasks(args.tasks.resolve(), only=[args.task])
    if Path(task["dir"]).name != task["id"] or task["id"] in (".", ".."):
        parser.error("use a task ID matching its directory")
    task.setdefault("timeout_s", 1800)
    if not args.run:
        print("Preview only", task["id"], task_digest(task), STRATEGIES, args.repeats)
        return
    result = experiment(task, args.out.resolve(), args.model, args.effort, args.tokens, args.repeats)
    print(json.dumps(result, indent=2))


if __name__ == "__main__":
    main()
