"""Compare every decision against the installed Python reference, before activation."""

import random
import runpy
import sys
from pathlib import Path

from artel.agent import LoopDetector

port = runpy.run_path(str(Path(__file__).resolve().parents[1] / "src/detector.py"))
new = port["detector_type"](str(Path(sys.argv[1]).resolve()))
rng = random.Random(20261226)  # noqa: S311 - deterministic test data
counts = {"warn": 0, "stop": 0, None: 0}
for case in range(128):
    original, candidate = LoopDetector(), new()
    for i in range(128):
        k = rng.choice([i % (1 + case % 3), 0, 1, 0]) if case % 4 else i % (case % 3 + 1)
        name = "read" if k == 0 else "shell"
        params = {"id": k, "word": "слово🦀"}
        calls = [
            ("observe_tool", (name, params), {}),
            ("observe_result", (name, params, str(k), bool(k)), {"single": case % 2 == 0}),
        ]
        if i % 23 == 0:
            calls.append(("observe_result", ("write_file", {}, "ok", False), {}))
        if i % 13 == 0:
            part = rng.choice(["", "абвгд" * 60, "one and two " * 14, "🚀🦀xyz " * 105, "-" * 61])
            calls.append(("observe_text", (part,), {}))
        if i == 90 and case % 8 == 0:
            calls.append(("observe_text", ("." * 20001 + "abc" * 250,), {}))
        for method, args, kw in calls:
            a = getattr(original, method)(*args, **kw)
            b = getattr(candidate, method)(*args, **kw)
            if a != b:
                raise AssertionError((case, i, method, a, b))
            counts[a] += 1
print(sum(counts.values()), "matched decisions", counts)
