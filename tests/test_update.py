import subprocess
import sys

import pytest

from artel.updater import UP_TO_DATE, UpdateError, Updater

ROADMAP = """items:
  - id: W1-x
    status: STATUS
    title: Feature X
    source: {harness: Donor}
"""


def g(cwd, *args):
    return subprocess.run(["git", "-c", "user.name=t", "-c", "user.email=t@t", *args], cwd=cwd, check=True,
                          capture_output=True, text=True, encoding="utf-8", errors="replace").stdout.strip()


@pytest.fixture
def repos(tmp_path):
    up = tmp_path / "upstream.git"
    subprocess.run(["git", "init", "-q", "--bare", "-b", "master", str(up)], check=True)
    dev = tmp_path / "dev"
    subprocess.run(["git", "clone", "-q", str(up), str(dev)], check=True)
    (dev / "tests").mkdir()
    (dev / "tests" / "test_invariants.py").write_text("def test_pillar():\n    assert True\n", encoding="utf-8")
    (dev / "roadmap.yaml").write_text(ROADMAP.replace("STATUS", "planned"), encoding="utf-8")
    g(dev, "checkout", "-q", "-b", "master")
    g(dev, "add", "-A")
    g(dev, "commit", "-q", "-m", "v1")
    g(dev, "push", "-q", "origin", "master")
    inst = tmp_path / "install"
    subprocess.run(["git", "clone", "-q", str(up), str(inst)], check=True)
    return dev, inst, Updater(root=inst, home=tmp_path / "home")


def publish(dev, msg, files):
    for rel, text in files.items():
        (dev / rel).write_text(text, encoding="utf-8")
    g(dev, "add", "-A")
    g(dev, "commit", "-q", "-m", msg)
    g(dev, "push", "-q", "origin", "master")
    return g(dev, "rev-parse", "HEAD")


def test_update_shows_news_verifies_applies_and_rolls_back(repos):
    dev, inst, up = repos
    assert up.status()["reason"] == UP_TO_DATE
    v1 = g(inst, "rev-parse", "HEAD")
    v2 = publish(dev, "evolve gen 3: adopt W1-x", {"roadmap.yaml": ROADMAP.replace("STATUS", "done"), "x.py": "X = 1\n"})
    st = up.status()
    assert st["available"] and st["can_update"] and st["behind"] == 1
    assert st["commits"][0]["subject"] == "evolve gen 3: adopt W1-x"
    assert st["roadmap_done"] == [{"id": "W1-x", "title": "Feature X", "from": "Donor"}]
    out = up.apply()
    assert out["updated"] and g(inst, "rev-parse", "HEAD") == v2 and (inst / "x.py").exists()
    assert out["roadmap_done"] == ["W1-x"]
    back = up.rollback()
    assert back["rolled_back"] and g(inst, "rev-parse", "HEAD") == v1 and not (inst / "x.py").exists()
    assert [h["action"] for h in up.history()] == ["update", "rollback"]


def test_broken_version_is_never_installed(repos):
    dev, inst, up = repos
    v1 = g(inst, "rev-parse", "HEAD")
    publish(dev, "breaks a pillar", {"tests/test_invariants.py": "def test_pillar():\n    assert False\n"})
    with pytest.raises(UpdateError, match="fails its invariants checks"):
        up.apply()
    assert g(inst, "rev-parse", "HEAD") == v1
    assert up.history()[-1]["action"] == "refused"
    assert not g(inst, "worktree", "list").count("\n")  # the temporary worktree is gone


def test_local_edits_and_divergence_block_updates(repos):
    dev, inst, up = repos
    publish(dev, "v2", {"y.py": "Y = 1\n"})
    (inst / "roadmap.yaml").write_text("local edit\n", encoding="utf-8")
    st = up.status()
    assert st["available"] and not st["can_update"] and "локальные изменения" in st["reason"]
    with pytest.raises(UpdateError, match="локальные изменения"):
        up.apply()


def test_dashboard_update_endpoints(repos, tmp_path, monkeypatch):
    from artel.project import DEFAULT_CONFIG, deep_merge
    from artel.web.server import Runner

    monkeypatch.setenv("ARTEL_HOME", str(tmp_path / "h"))
    dev, inst, up = repos
    runner = Runner(deep_merge(DEFAULT_CONFIG, {"provider": "scripted"}))
    runner.updater = up
    v2 = publish(dev, "new feature", {"z.py": "Z = 1\n"})
    st = runner.update_status(fetch=True)
    assert st["available"] and st["state"]["phase"] == "idle"
    out = runner.update_apply()
    assert out["ok"] and runner.restart_pending and runner.update_state["phase"] == "restart_pending"
    assert g(inst, "rev-parse", "HEAD") == v2


def test_without_pytest_the_update_is_smoke_checked_not_refused(repos, monkeypatch):
    """Installations made by the installer had no pytest, so every update was refused. pytest is installed on
    first use; when even that is impossible (offline), the new version must at least import and start its CLI."""
    dev, inst, up = repos
    monkeypatch.setattr(Updater, "_ensure_pytest", staticmethod(lambda: False))
    cli = "def main(argv=None):\n    raise SystemExit(0)\n"
    v2 = publish(dev, "v2", {"artel/__init__.py": "", "artel/cli.py": cli}) if (dev / "artel").mkdir() is None else None
    up.status(fetch=True)
    assert up.verify(v2)["mode"].startswith("smoke") and up.apply()["updated"]
    publish(dev, "v3 breaks the import", {"artel/cli.py": "import no_such_module\n" + cli})
    with pytest.raises(UpdateError, match="smoke"):
        up.apply()
    assert g(inst, "rev-parse", "HEAD") == v2


def test_ctrl_c_stops_the_dashboard_and_commands_without_a_traceback(tmp_path, monkeypatch, capsys):
    """A person stops `arteliq web` with Ctrl+C; a KeyboardInterrupt traceback looked like a crash."""
    import socketserver

    from artel import cli
    from artel.project import DEFAULT_CONFIG, deep_merge
    from artel.web import server

    monkeypatch.setenv("ARTEL_HOME", str(tmp_path / "home"))

    def interrupted(self, *a, **kw):
        raise KeyboardInterrupt

    monkeypatch.setattr(socketserver.BaseServer, "serve_forever", interrupted)
    cfg = deep_merge(DEFAULT_CONFIG, {"provider": "scripted", "evolve": {"auto_resume": False},
                                      "update": {"check_interval_min": 0}})
    server.serve(port=0, config=cfg)
    out = capsys.readouterr()
    assert "Arteliq остановлен." in out.out and "Traceback" not in out.out + out.err
    monkeypatch.setattr(cli, "cmd_web", interrupted)
    assert cli.main(["web"]) == 130 and "Остановлено." in capsys.readouterr().err


def bundle(link, name):
    folder = link.parent / (".arteliq-" + name)
    folder.mkdir()
    binary = folder / "arteliq"
    binary.touch(mode=0o700)
    (folder / "arteliq_core.so").touch()
    return str(binary.relative_to(link.parent))


@pytest.mark.skipif(sys.platform != "linux", reason="Linux native install")
@pytest.mark.parametrize("failure", ["build", "switch", "missing", None])
def test_native_update_and_rollback(repos, tmp_path, monkeypatch, failure):
    from artel import native_install

    dev, inst, up = repos
    link = up.native_link = tmp_path / "arteliq-fast"
    old = bundle(link, "old")
    link.symlink_to(old)
    v1 = g(inst, "rev-parse", "HEAD")
    (dev / "native").mkdir()
    v2 = publish(dev, "native change", {"native/file": "candidate"})

    def build(root, entry):
        assert (root / "native/file").read_text() == "candidate"
        assert g(inst, "rev-parse", "HEAD") == v1
        if failure == "build":
            raise OSError("cargo failed")
        return bundle(entry, "new")

    def fail(*args):
        raise OSError("cannot switch")

    monkeypatch.setattr(native_install, "build", build)
    if failure in ("build", "switch"):
        if failure == "switch":
            monkeypatch.setattr(native_install, "activate", fail)
        with pytest.raises(UpdateError):
            up.apply(verify=False)
    else:
        up.apply(verify=False)
        assert link.readlink().parent.name == ".arteliq-new"
        if failure == "missing":
            (link.parent / old).unlink()
            with pytest.raises(UpdateError, match="incomplete"):
                up.rollback()
            assert g(inst, "rev-parse", "HEAD") == v2
            return
        up.rollback()
    assert g(inst, "rev-parse", "HEAD") == v1
    assert str(link.readlink()) == old
    assert len(g(inst, "worktree", "list").splitlines()) == 1


def test_missing_cargo_aborts_before_staging(tmp_path, monkeypatch):
    from artel import native_install

    monkeypatch.setattr(native_install.shutil, "which", lambda *args, **kwargs: None)
    with pytest.raises(FileNotFoundError, match="Cargo required"):
        native_install.build(tmp_path, tmp_path / "arteliq-fast")
    assert not list(tmp_path.iterdir())


def test_update_checks_can_find_venv_programs_without_activation(repos):
    dev, _, up = repos
    check = """import os, sys
from pathlib import Path

def test_venv_first():
    assert Path(os.environ["PATH"].split(os.pathsep)[0]) == Path(sys.executable).parent
"""
    target = publish(dev, "check interpreter", {"tests/test_invariants.py": check})
    up.status(fetch=True)
    assert up.verify(target)["ok"]


def test_failed_dependency_change_restores_the_previous_source_and_installed_deps(repos, monkeypatch):
    dev, inst, up = repos
    before = g(inst, "rev-parse", "HEAD")
    after = publish(dev, "dep change", {"pyproject.toml": "[project]\n"})
    attempts = []

    def reinstall():
        attempts.append(g(inst, "rev-parse", "HEAD"))
        return {"ok": attempts[-1] == before, "output": "failed install"}

    monkeypatch.setattr(up, "_reinstall_deps", reinstall)
    with pytest.raises(UpdateError, match="source restored"):
        up.apply(verify=False)
    assert attempts == [after, before]
    assert not up.history() and g(inst, "rev-parse", "HEAD") == before


def test_update_does_not_use_a_stale_tracking_ref_after_fetch_failure(repos):
    dev, inst, up = repos
    publish(dev, "new", {"new.txt": "not installed"})
    assert up.status()["can_update"]
    g(inst, "remote", "set-url", "origin", str(inst / "missing"))
    with pytest.raises(UpdateError, match="fetch"):
        up.apply(verify=False)
    assert not (inst / "new.txt").exists()


def test_public_cli_check_update_rollback_and_fetch_error(repos, monkeypatch, capsys):
    from artel import cli, updater

    dev, inst, up = repos
    monkeypatch.setattr(updater, "Updater", lambda config: up)
    monkeypatch.setattr(cli, "_cfg", lambda args: {})
    assert cli.main(["update", "--check"]) == 0
    assert UP_TO_DATE in capsys.readouterr().out
    before = g(inst, "rev-parse", "HEAD")
    target = publish(dev, "new feature", {"roadmap.yaml": ROADMAP.replace("STATUS", "done")})
    assert cli.main(["update", "--check"]) == 0
    text = capsys.readouterr().out
    assert "new feature" in text and "W1-x" in text and g(inst, "rev-parse", "HEAD") == before
    assert cli.main(["update"]) == 0 and g(inst, "rev-parse", "HEAD") == target
    assert cli.main(["update", "--rollback"]) == 0 and g(inst, "rev-parse", "HEAD") == before
    (inst / "roadmap.yaml").write_text("owner edit", encoding="utf-8")
    assert cli.main(["update"]) == 1 and "cannot update" in capsys.readouterr().out
    g(inst, "remote", "set-url", "origin", str(inst / "missing"))
    assert cli.main(["update", "--check"]) == 1
    assert "fetch failed" in capsys.readouterr().out
