"""Comparable benchmark inputs. Persist digests, never credentials or hidden check contents."""

from __future__ import annotations

import hashlib
import json
from pathlib import Path


def digest(value: object) -> str:
    return hashlib.sha256(json.dumps(value, sort_keys=True, default=str).encode()).hexdigest()


def task_digest(task: dict) -> str:
    root = Path(task["dir"])
    files = {}
    for name in ("hidden", task.get("seed")):
        if not name:
            continue
        for path in (root / name).rglob("*"):
            if path.is_file() and "__pycache__" not in path.parts:
                files[path.relative_to(root).as_posix()] = hashlib.sha256(path.read_bytes()).hexdigest()
    return digest([{k: v for k, v in task.items() if k != "dir"}, files])


def mode_digest(config: dict) -> str:
    return digest(config)


def validate_ids(ids: list, expected: list | None = None) -> None:
    if not ids or any(not isinstance(i, str) or not i.strip() for i in ids):
        raise ValueError("empty benchmark or invalid task id")
    if len(set(ids)) != len(ids):
        raise ValueError("duplicate benchmark task id")
    if expected is not None and (len(ids) != len(expected) or set(ids) != set(expected)):
        raise ValueError(f"benchmark task mismatch: {sorted(set(ids) ^ set(expected))}")


def indexed(suite: dict) -> dict:
    """One row per task and explicit repetition, even if the returned order changed."""
    repeats = suite.get("repeats", 1)
    rows = suite["results"]
    _validate_size(suite, rows, repeats)
    result = {}
    for row in rows:
        key = (row["id"], row.get("repeat", 0))
        if key in result or key[1] not in range(repeats):
            raise ValueError(f"duplicate or invalid benchmark task/repeat: {key}")
        result[key] = row
    ids = {key[0] for key in result}
    validate_ids(list(ids))
    if len(ids) * repeats != len(rows):
        raise ValueError("missing benchmark repetitions")
    return result


def _validate_size(suite, rows, repeats):
    if suite.get("summary", {}).get("tasks", len(rows)) != len(rows):
        raise ValueError("benchmark summary does not match recorded tasks")
    if not rows or repeats < 1 or len(rows) % repeats:
        raise ValueError("empty or incomplete benchmark")


def validate_pair(base: dict, candidate: dict) -> None:
    a, b = indexed(base), indexed(candidate)
    if a.keys() != b.keys():
        raise ValueError(f"benchmark task mismatch: {sorted(a.keys() ^ b.keys())}")
    for key in ("runtime", "mode_hash", "config"):
        if base.get(key) != candidate.get(key):
            raise ValueError(f"benchmark {key} mismatch")
    for key, row in a.items():
        if row.get("task_hash") != b[key].get("task_hash"):
            raise ValueError(f"benchmark inputs changed: {key}")


def anchored(home: Path, suite: dict) -> dict:
    """Pin the first complete measurement per task and mode, independently of champion revisions."""
    if not suite.get("mode_hash") or suite["summary"].get("usage_missing"):
        return suite
    directory = home / "references"
    directory.mkdir(parents=True, exist_ok=True)
    rows = []
    for row in suite["results"]:
        key = digest([suite["mode_hash"], suite.get("runtime"), row["id"], row["task_hash"], row.get("repeat", 0)])
        path = directory / (key + ".json")
        if not path.exists():
            ref = {k: row[k] for k in ("tokens", "wall_s", "duration_s", "cost_usd", "usd_known") if k in row}
            ref["commit"] = suite.get("commit")
            _publish_reference(path, ref)
        rows.append(dict(row, reference=json.loads(path.read_text(encoding="utf-8"))))
    return dict(suite, results=rows)


def _publish_reference(path, ref):
    from tempfile import NamedTemporaryFile

    with NamedTemporaryFile(dir=path.parent, delete=False) as temp:
        temp.write(json.dumps(ref).encode())
    try:
        path.hardlink_to(temp.name)
    except FileExistsError:
        pass  # another benchmark finished first
    finally:
        Path(temp.name).unlink()
