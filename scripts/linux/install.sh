#!/bin/sh
# Set up the wheel beside the Linux binaries. Do not replace the owner's global commands or ARTEL_HOME.
set -eu
cd "$(dirname "$0")"
[ "$(uname -s)-$(uname -m)" = Linux-x86_64 ] || { echo 'This bundle requires Linux x86_64.' >&2; exit 1; }
"${PYTHON:-python3}" -I -c 'import sys; sys.exit(0 if sys.version_info >= (3,10) else "Python 3.10+ required")'
version="$(./bin/arteliq --version)"
wheel="./${version% *}-${version#* }-py3-none-any.whl"
[ -f "$wheel" ] || { echo "Missing wheel $wheel" >&2; exit 1; }
if [ -L .venv ] || { [ -e .venv ] && [ ! -f .venv/.arteliq-bundle ]; }; then
  echo 'Refusing to change an unrelated .venv. Extract this archive into an empty directory.' >&2
  exit 1
fi
if [ ! -e .venv ]; then
  mkdir .venv
  : > .venv/.arteliq-bundle
fi
"${PYTHON:-python3}" -I -m venv .venv
.venv/bin/python -I -m pip install --disable-pip-version-check "$wheel"
.venv/bin/python -I -m pip check
[ "$(.venv/bin/artel --version)" = "$version" ] || { echo 'Package version mismatch.' >&2; exit 1; }
.venv/bin/python -I -c 'import importlib.util as u
s = u.spec_from_file_location("arteliq_core", "bin/arteliq_core.so")
m = u.module_from_spec(s)
s.loader.exec_module(m)
m.Detector()'
printf '%s\n' "$version installed. Start with ./arteliq app"
