"""Check staging without requiring Rust in the Python-only test matrix."""
import os
import subprocess
import sys
from pathlib import Path

import pytest

from artel import native_install

pytestmark = pytest.mark.skipif(sys.platform != "linux", reason="native Linux bundles")


@pytest.mark.parametrize("stage_error", [False, True])
def test_stage_validates_library_and_program_before_switching(tmp_path, monkeypatch, stage_error):
    link = tmp_path / "arteliq-fast"
    commands = []

    def run(args, *, check, timeout, env=None, cwd=None):
        assert check and timeout and not link.exists()
        commands.append(args)
        if args[0] == "/tools/cargo":
            assert cwd == tmp_path / "native"
            assert env["PYO3_PYTHON"] == str(tmp_path / "python")
            target = Path(env["CARGO_TARGET_DIR"]) / "release"
            target.mkdir(exist_ok=True)
            if args[-1] == "pyo3":
                (target / "libarteliq_core.so").write_bytes(b"library")
            else:
                (target / "arteliq").touch(mode=0o700)
        elif args[-1] == "status":
            assert (Path(args[0]).parent / "arteliq_core.so").read_bytes() == b"library"
            assert not Path(env["ARTEL_HOME"]).exists()
            if stage_error:
                raise subprocess.CalledProcessError(1, args)
        else:
            assert args[:3] == [str(tmp_path / "python"), "-I", "-c"]
            assert Path(args[-1]).read_bytes() == b"library"

    monkeypatch.setattr(native_install.shutil, "which", lambda name: "/tools/cargo")
    monkeypatch.setattr(native_install.subprocess, "run", run)
    if stage_error:
        with pytest.raises(subprocess.CalledProcessError):
            native_install.build(tmp_path, link)
        assert not list(tmp_path.iterdir())
        return
    name = native_install.build(tmp_path, link)
    assert len(commands) == 4
    assert all(c[1:4] == ["build", "--locked", "--release"] for c in commands[:2])
    assert [c[-1] for c in commands[:2]] == ["pyo3", "core-extension"]
    assert not link.exists()
    native_install.activate(link, name)
    assert native_install.active(link) == name and os.access(link, os.X_OK)


def test_foreign_target_is_not_an_installation(tmp_path):
    link = tmp_path / "arteliq-fast"
    link.write_bytes(b"mine")
    with pytest.raises(ValueError, match="managed link"):
        native_install.active(link)
    with pytest.raises(ValueError, match="unexpected native target"):
        native_install.validate(link, "../arteliq")
    assert link.read_bytes() == b"mine"
