"""Account a Codex thread once, including an interrupted exec without turn.completed."""
from __future__ import annotations

import json
import re
from pathlib import Path

KEYS = ("input_tokens", "output_tokens", "cached")


def counts(raw):
    if not isinstance(raw, dict):
        return None
    total, output, cached = raw.get("input_tokens"), raw.get("output_tokens"), raw.get("cached_input_tokens", 0)
    if any(type(n) is not int or n < 0 for n in (total, output, cached)) or cached > total:
        return None
    return dict(input_tokens=total - cached, output_tokens=output, cached=cached)


def _payload(line):
    try:
        row = json.loads(line)
    except (ValueError, RecursionError):
        return {}
    return row if isinstance(row, dict) and isinstance(row.get("payload"), dict) else {}


def _snapshot(line):
    if b'"token_count"' not in line:
        return None
    row = _payload(line)
    p = row.get("payload", {})
    info = p.get("info")
    if row.get("type") == "event_msg" and p.get("type") == "token_count" and isinstance(info, dict):
        return counts(info.get("total_token_usage"))
    return None


class Rollout:
    """Read only counters for the CLI's exact thread and cwd. Never log session content."""

    def __init__(self, home, cwd):
        self.root = Path(home) / "sessions"
        self.cwd = Path(cwd).resolve()
        self.path = None
        self.offset = 0
        self.latest = None

    def _matches(self, path, thread):
        with path.open("rb") as stream:
            row = _payload(stream.readline())
        meta = row.get("payload", {})
        return row.get("type") == "session_meta" and meta.get("id") == thread and meta.get("cwd") == str(self.cwd)

    def _locate(self, thread):
        if not thread or not re.fullmatch(r"[0-9a-fA-F-]{36}", thread):
            return None
        for path in self.root.glob(f"????/??/??/rollout-*-{thread}.jsonl"):
            if path.is_symlink() or not path.is_file() or not path.resolve().is_relative_to(self.root.resolve()):
                continue
            if self._matches(path, thread):
                return path
        return None

    def read(self, thread):
        try:
            self.path = self.path or self._locate(thread)
            if self.path:
                with self.path.open("rb") as stream:
                    stream.seek(self.offset)
                    self._drain(stream)
        except OSError:
            pass  # Session persistence is optional.
        return self.latest

    def _drain(self, stream):
        for line in stream:
            if not line.endswith(b"\n"):
                break  # a live writer may still be appending this record
            self.offset += len(line)
            value = _snapshot(line)
            if value and all(value[k] >= (self.latest or {}).get(k, 0) for k in KEYS):
                self.latest = value


def delta(total, previous):
    """All three counters are cumulative within one thread."""
    values = {key: total[key] - previous.get(key, 0) for key in KEYS}
    return values if min(values.values()) >= 0 else None
