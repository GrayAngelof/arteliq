"""Opt-in, bounded single-worker plans. Ambiguous goals keep the normal planning pipeline."""
from __future__ import annotations

import hashlib
import re
from pathlib import Path

_PATH = r"(?:[\w-]+/)*[\w-]+\.(?:py|js|ts|css|txt|md)"
_EDIT = re.compile(rf'(?:fix|change|replace|исправь|измени|замени) [^\n;]{{1,220}} (?:in|в) ({_PATH})', re.I)
_RISK = re.compile(r"auth|secur|login|permission|password|secret|token|access|grant|admin|schema|migrat|database|"
                   r"concurr|thread|lock|async|parallel|deploy|payment|delete|remove|\band\b|\bor\b|\bи\b|\bили\b|"
                   r"доступ|прав[ао]|секрет|авториз|парол|вход|рол[ьи]|схем|миграц|баз[ауые]|поток|паралл|удал", re.I)
_LITERAL = re.compile(r'(?:replace|замени) "([^"\n]+)" (?:with|на) "([^"\n]+)" (?:in|в) (\S+)', re.I)
_TEST = re.compile(r"(?:python3? -m )?pytest(?: -q)?(?: (?:[\w-]+/)*test_[\w-]+\.py)?")
_CHECK = re.compile(r"(?:check|проверка): (.+)", re.I)


def _target(shared, edit):
    match = _EDIT.fullmatch(edit)
    if not match or _RISK.search(edit) or len(re.findall(_PATH, edit, re.I)) != 1:
        return None
    name = match[1]
    path = shared / name
    if path.resolve() != path.absolute() or not path.is_file() or path.stat().st_size > 256_000:
        return None
    return name


def _contract(shared, edit, name, command):
    if not name.lower().endswith((".md", ".txt")):
        if _TEST.fullmatch(command):
            return {"target": name, "check": command}
        return None
    match = _LITERAL.fullmatch(edit)
    if not match or match[1] == match[2] or not re.fullmatch(r"[\w-]+", match[2]):
        return None
    if command != f"grep -q {match[2]} {name}" or match[2].startswith("-"):
        return None
    return _document(shared, name, command, match)


def _document(shared, name, command, match):
    path = shared / name
    if list(shared.iterdir()) != [path]:
        return {"target": name, "check": command}
    source = path.read_bytes()
    old = match[1].encode()
    if source.count(old) != 1:
        return None
    expected = source.replace(old, match[2].encode())
    return {"target": name, "check": command, "expected": hashlib.sha256(expected).hexdigest(),
            "mode": path.stat().st_mode}


def select(project, config):
    if (config.get("roles") or {}).get("adaptive") is not True:
        return None
    lines = project.goal.strip().splitlines()
    if len(lines) != 2 or project.meta.get("refs"):
        return None
    check = _CHECK.fullmatch(lines[1])
    if not check:
        return None
    try:
        name = _target(project.shared, lines[0])
        return _contract(project.shared, lines[0], name, check[1]) if name else None
    except (OSError, RuntimeError):
        return None


def plan(goal, contract):
    return {"workers": [{"name": "Editor", "role": "Maintainer", "soul": "Make one focused edit."}],
            "tasks": [{"key": "edit", "title": goal.splitlines()[0], "assignee": "Editor",
                       "body": goal,
                       "criteria": ["Change only " + contract["target"] + ". Preserve all other behavior."],
                       "checks": [contract["check"]]}]}


def exact_document(root: Path, contract: dict) -> bool:
    """Automatic acceptance only for a byte-exact edit in a single-document workspace."""
    path = root / contract["target"]
    try:
        if "expected" not in contract or list(root.iterdir()) != [path] or path.is_symlink():
            return False
        info = path.stat()
        if info.st_mode != contract["mode"] or info.st_nlink != 1 or info.st_size > 512_000:
            return False
        return hashlib.sha256(path.read_bytes()).hexdigest() == contract["expected"]
    except OSError:
        return False
