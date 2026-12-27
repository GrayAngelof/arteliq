"""Project token admission and concurrent CLI checkpoints, scoped to one kernel."""
from __future__ import annotations

import threading
import time
from contextlib import contextmanager


class Budget:
    def __init__(self, config: dict):
        b = config.get("budgets", {})
        self.limit = int(b.get("max_total_tokens") or 0)
        self.hours = b.get("max_hours") or 0
        self.reserve = min(max(0, int(b.get("min_call_tokens", 4096))), self.limit // 10)
        self._slots: dict = {}
        self._changed = threading.Condition()

    def _remaining(self, meta):
        usage = meta["usage"]
        return self.limit - usage["input_tokens"] - usage["output_tokens"]

    def __call__(self, project) -> str | None:
        meta = project.meta
        remaining = self._remaining(meta)
        if self.limit and remaining <= 0:
            return f"token budget {self.limit} exhausted"
        if self.limit and remaining < self.reserve:
            return f"token budget {self.limit}: {remaining} left, need {self.reserve} to start a call"
        if self.hours and time.time() - meta["created_at"] >= self.hours * 3600:
            return f"time budget {self.hours}h exhausted"
        return None

    def _busy(self, slots, project):
        claimed = sum(max(self.reserve, n) for n in slots.values())
        return self._remaining(project.meta) - claimed < self.reserve

    @contextmanager
    def admission(self, run):
        """Wait for outstanding reservations to settle. The caller rechecks the actual balance."""
        key = run.project.root
        with self._changed:
            slots = self._slots.setdefault(key, {})
            while slots and self._busy(slots, run.project):
                if run.stop_event is not None and run.stop_event.is_set():
                    break
                self._changed.wait(0.25)
                slots = self._slots.setdefault(key, {})
            slots[run.invocation_id] = 0
        try:
            yield
        finally:
            with self._changed:
                del slots[run.invocation_id]
                if not slots:
                    self._slots.pop(key, None)
                self._changed.notify_all()

    def at_limit(self, run, pending):
        if not pending:
            return False
        with self._changed:
            slots = self._slots[run.project.root]
            slots[run.invocation_id] = pending["input_tokens"] + pending["output_tokens"]
            return sum(slots.values()) >= self._remaining(run.project.meta)

    def settle(self, run, record):
        """Move the estimate into project.json without counting both during a concurrent check."""
        with self._changed:
            record()
            self._slots[run.project.root][run.invocation_id] = 0
