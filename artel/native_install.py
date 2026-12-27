"""Stage Linux binaries beside the venv interpreter and switch both files together."""

from __future__ import annotations

import os
import shutil
import subprocess
import sys
import tempfile
from pathlib import Path


def active(link: Path) -> str | None:
    if not link.is_symlink():
        if link.exists():
            raise ValueError(f"not a managed link: {link}")
        return None
    target = os.readlink(link)
    validate(link, target)
    return target


def validate(link: Path, target: str) -> None:
    path = Path(target)
    if len(path.parts) != 2 or not path.parts[0].startswith(".arteliq-") or path.name != "arteliq":
        raise ValueError(f"unexpected native target: {target}")
    exe = link.parent / path
    if not os.access(exe, os.X_OK) or not exe.with_name("arteliq_core.so").is_file():
        raise ValueError(f"incomplete native build: {target}")


def activate(link: Path, target: str) -> None:
    validate(link, target)
    active(link)
    with tempfile.TemporaryDirectory(dir=link.parent) as tmp:
        new = Path(tmp) / "new"
        new.symlink_to(target)
        new.replace(link)


def build(root: Path, link: Path) -> str:
    native = root / "native"
    python = link.parent / "python"
    env = dict(os.environ, PYO3_PYTHON=str(python))
    cargo = shutil.which("cargo")
    if not cargo:
        env["PATH"] = str(Path.home() / ".cargo/bin") + os.pathsep + os.environ.get("PATH", "")
        cargo = shutil.which("cargo", path=env["PATH"])
    if not cargo:
        raise FileNotFoundError("Cargo required for a native Arteliq update")
    with tempfile.TemporaryDirectory(prefix="arteliq-build-") as tmp:
        dest = Path(tmp) / "release"
        env["CARGO_TARGET_DIR"] = tmp
        for manifest, feature in (("core/Cargo.toml", "pyo3"), ("Cargo.toml", "core-extension")):
            cmd = [cargo, "build", "--locked", "--release", "--manifest-path", manifest, "--features", feature]
            subprocess.run(cmd, cwd=native, env=env, check=True, timeout=1800)  # noqa: S603 - fixed Cargo arguments
        subprocess.run([str(python),  # noqa: S603 - venv interpreter, fixed probe
                        "-I", "-c", "import importlib.util as u,sys;"
                        "s=u.spec_from_file_location('arteliq_core',sys.argv[1]);"
                        "m=u.module_from_spec(s);s.loader.exec_module(m);m.Detector()",
                        str(dest / "libarteliq_core.so")], check=True, timeout=30)
        stage = Path(tempfile.mkdtemp(prefix=".arteliq-", dir=link.parent))
        try:
            shutil.copy2(dest / "libarteliq_core.so", stage / "arteliq_core.so")
            shutil.copy2(dest / "arteliq", stage / "arteliq")
            subprocess.run([str(stage / "arteliq"), "status"], check=True, timeout=30,  # noqa: S603 - built here
                           env=dict(env, ARTEL_HOME=str(Path(tmp) / "home")))
        except BaseException:
            shutil.rmtree(stage)
            raise
        return f"{stage.name}/arteliq"


if __name__ == "__main__":
    entry = Path(sys.executable).parent / "arteliq-fast"
    activate(entry, build(Path(__file__).resolve().parents[1], entry))
