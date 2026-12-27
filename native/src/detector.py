"""Adapt Python's canonical tool keys to the Rust state machine."""
import importlib.util
import json
import sys


def detector_type(path):
    spec = importlib.util.spec_from_file_location("arteliq_core", path)
    extension = importlib.util.module_from_spec(spec)
    spec.loader.exec_module(extension)

    class NativeDetector:
        def __init__(self):
            self.state = extension.Detector()

        def observe_tool(self, name, args):
            key = f"{name}:{json.dumps(args, sort_keys=True, default=str)}"
            return self.state.observe_tool(key)

        def observe_result(self, name, args, text, failed, *, single=True):
            key = hash((name, json.dumps(args, sort_keys=True, default=str), text, failed))
            edit = not failed and name in ("apply_patch", "edit_file", "write_file")
            return self.state.observe_result(key, edit, single)

        def observe_text(self, text):
            return self.state.observe_text(text)

    return NativeDetector


def install_detector():
    from artel import agent
    from artel.adapters.agent import loop

    path = sys.argv.pop(1)
    cls = detector_type(path)
    agent.LoopDetector = loop.LoopDetector = cls
