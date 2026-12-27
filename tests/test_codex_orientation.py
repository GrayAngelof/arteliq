"""Check role-specific path and tool instructions without starting a model."""
from types import SimpleNamespace

import pytest

from artel.adapters.agent import codex, loop
from artel.manager import new_kernel
from artel.plugins.board_tools import task_submit
from artel.project import DEFAULT_CONFIG
from artel.tooling import READONLY_ROLES, ToolContext, ToolError


@pytest.fixture
def context(tmp_path, monkeypatch):
    monkeypatch.setenv("ARTEL_HOME", str(tmp_path / "home"))
    project = SimpleNamespace(root=tmp_path, shared=tmp_path / "shared", refs=[], config={}, meta={})
    kernel = new_kernel(DEFAULT_CONFIG)
    return ToolContext(kernel, project, role="worker", workspace=tmp_path / "desk",
                       deliverables=tmp_path / "worktrees" / "one")


@pytest.mark.parametrize("role", sorted(READONLY_ROLES | {"worker", "librarian"}))
def test_runtime_matches_actual_paths_and_tools(context, role):
    context.role = role
    specs = [s for s in context.kernel.tools_for(role)
             if s.name not in loop.NATIVE_DUPLICATES and not s.name.startswith("mcp__")]
    run = SimpleNamespace(role=role, project=context.project, ctx=context, state={}, prompt="edit",
                          bridge=SimpleNamespace(specs=specs))
    codex.prepare(run)
    note = codex.note(run)
    assert str(run.state["run_dir"]) in note and str(context.shared_dir) in note
    assert "Do not append shared/" in note
    if role in {"worker", "reviewer"}:
        assert "verify mount points" in note and "Never ignore real files" in note
    assert all(s.name in note for s in specs)
    assert any(s.terminal for s in specs)
    assert ("apply_patch" in note) == (role not in READONLY_ROLES)
    assert ("shared/path/to/file" in note) == any(s.name == "task_submit" for s in specs)


def test_bad_submit_explains_how_to_resolve_the_worktree(context):
    context.shared_dir.mkdir(parents=True)
    (context.shared_dir / "a.py").touch()
    with pytest.raises(ToolError, match="shared/path/to/file"):
        task_submit(context, "done", "tested", ["a.py"])
    assert not context.terminal
    task_submit(context, "done", "tested", ["shared/a.py"])
    assert context.terminal[0] == "task_submit"


@pytest.mark.parametrize("role", sorted(READONLY_ROLES | {"worker", "librarian"}))
def test_resume_only_mentions_available_terminal_tools(context, role):
    from artel.prompts import continuation_for

    specs = context.kernel.tools_for(role)
    available = {s.name for s in specs if s.terminal}
    message = continuation_for(specs)
    assert available and all(name in message for name in available)
    if role != "worker":
        assert "task_submit" not in message and "task_block" not in message


def test_filtered_resume(context):
    from artel.prompts import continuation_for

    specs = context.kernel.tools_for("worker", ["task_block"])
    message = continuation_for(specs)
    assert "task_block" in message and "task_submit" not in message
    assert "task_submit" not in continuation_for([])


def test_codex_reviewer_resume_after_eof(context):
    specs = context.kernel.tools_for("reviewer")
    run = SimpleNamespace(codec=codex, out=None, session="resume-1", blocked="prior notice",
                          log=lambda *args, **kwargs: None, bridge=SimpleNamespace(specs=specs))
    assert loop._continue_session(run, 0)
    assert run.prompt.startswith("prior notice")
    assert "review_verdict" in run.prompt and "task_submit" not in run.prompt
    assert "task_block" not in run.prompt


def test_intake_goes_straight_to_the_contract_without_workspace_commands(context):
    context.role = "intake"
    specs = [s for s in context.kernel.tools_for("intake") if s.name == "submit_contract"]
    run = SimpleNamespace(role="intake", project=context.project, ctx=context, state={}, prompt="Fix rounding",
                          bridge=SimpleNamespace(specs=specs))
    codex.prepare(run)
    note = codex.note(run)
    assert "submit_contract as your first action" in note
    assert "Do not inspect files" in note and "for shell commands" not in note
    assert "ONLY way to finish is calling submit_contract" in note
