"""Public entry points must agree with the version used to publish the package."""
import re
from pathlib import Path

import pytest

import artel
from artel import cli

ROOT = Path(__file__).resolve().parents[1]


def test_cli_package_and_rust_versions_match(capsys):
    with pytest.raises(SystemExit) as stop:
        cli.main(["--version"])
    assert stop.value.code == 0
    assert capsys.readouterr().out.strip() == f"arteliq {artel.__version__}"
    for manifest in ("pyproject.toml", "native/Cargo.toml", "native/core/Cargo.toml"):
        version = re.search(r'^version = "([^"]+)"', (ROOT / manifest).read_text("utf-8"), re.MULTILINE)
        assert version and version[1] == artel.__version__
