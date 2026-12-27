"""Assemble a self-contained Rust build plus the matching PyPI wheel (dependencies installed at setup)."""
from __future__ import annotations

import argparse
import gzip
import io
import json
import platform
import subprocess
import tarfile
from pathlib import Path

ROOT = Path(__file__).resolve().parents[1]


def licenses():
    packages = {}
    for directory, feature in (("native", "core-extension"), ("native/core", "pyo3")):
        args = ["cargo", "metadata", "--locked", "--offline", "--format-version", "1",
                "--filter-platform", "x86_64-unknown-linux-gnu", "--features", feature]
        data = json.loads(subprocess.check_output(args, cwd=ROOT / directory))
        for package in data["packages"]:
            if package["source"]:
                packages[package["id"]] = package
    for key in sorted(packages):
        item = packages[key]
        directory = Path(item["manifest_path"]).parent
        tag = f"{item['name']}-{item['version']}"
        notices = [f for f in sorted(directory.iterdir())
                   if f.is_file() and f.name.upper().startswith(("LICENSE", "NOTICE", "COPYING", "UNLICENSE"))]
        if not notices:
            raise ValueError(f"Review the license for {tag}")
        for path in notices:
            yield f"licenses/{tag}/{path.name}", path
    sysroot = Path(subprocess.check_output(["rustc", "--print", "sysroot"], text=True).strip())
    doc = sysroot / "share/doc/rust"
    yield "licenses/rust/COPYRIGHT-library.html", doc / "COPYRIGHT-library.html"
    for file in sorted((doc / "licenses").glob("*.txt")):
        yield "licenses/rust/licenses/" + file.name, file


def bundle(release: Path, wheel: Path, out: Path) -> Path:
    version = subprocess.check_output([release / "arteliq", "--version"], text=True).strip().split()[1]
    if wheel.name != f"arteliq-{version}-py3-none-any.whl":
        raise ValueError("wrong wheel for this executable")
    name = f"arteliq-{version}-linux-x86_64"
    files = {"LICENSE": ROOT / "LICENSE", wheel.name: wheel, "bin/arteliq": release / "arteliq",
             "bin/arteliq_core.so": release / "arteliq_core.so"}
    files.update({f: ROOT / "scripts/linux" / f for f in ("install.sh", "arteliq", "README.md")})
    files.update(licenses())
    archive = out / (name + ".tar.gz")
    with gzip.GzipFile(filename=archive, mode="wb", mtime=0) as stream, tarfile.open(fileobj=stream, mode="w") as tar:
        for dest, path in sorted(files.items()):
            data = path.read_bytes()
            info = tarfile.TarInfo(f"{name}/{dest}")
            info.size = len(data)
            info.mode = 0o755 if dest in {"arteliq", "bin/arteliq", "install.sh"} else 0o644
            tar.addfile(info, io.BytesIO(data))
    return archive


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("release", type=Path, help="directory with arteliq and arteliq_core.so")
    parser.add_argument("wheel", type=Path)
    parser.add_argument("out", type=Path)
    args = parser.parse_args()
    if platform.system() != "Linux" or platform.machine() != "x86_64":
        parser.error("Build on Linux x86_64")
    args.out.mkdir(parents=True, exist_ok=True)
    print(bundle(args.release.resolve(), args.wheel, args.out))


if __name__ == "__main__":
    main()
