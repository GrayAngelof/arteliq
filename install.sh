#!/usr/bin/env bash
# Optional bootstrap. The downloaded Rust executable owns the installation.
set -euo pipefail
version=v0.2.0
case "$(uname -m)" in
    x86_64|amd64) arch=x86_64 ;;
    aarch64|arm64) arch=aarch64 ;;
    *) echo "Unsupported architecture. See the source build instructions." >&2; exit 1 ;;
esac
case "$(uname -s)" in
    Linux) target="$arch-unknown-linux-gnu" ;;
    Darwin) target="$arch-apple-darwin" ;;
    *) echo "Use install.ps1 on Windows." >&2; exit 1 ;;
esac
name="arteliq-$target"
url="https://github.com/MisterReds/arteliq/releases/download/$version/$name"
tmp="$(mktemp -d)"
trap 'rm -- "$tmp/$name" "$tmp/$name.sha256" 2>/dev/null || true; rmdir "$tmp" 2>/dev/null || true' EXIT
(
    cd "$tmp"
    for ext in '' .sha256; do
        curl -fsSL --retry 2 --proto '=https' --proto-redir '=https' "$url$ext" -o "$name$ext"
    done
    read -r hash file < "$name.sha256"
    [[ "$file" == "$name" && "$hash" =~ ^[0-9a-f]{64}$ ]] || { echo "Invalid checksum file" >&2; exit 1; }
    if command -v sha256sum >/dev/null; then check=(sha256sum); else check=(shasum -a 256); fi
    printf '%s  %s\n' "$hash" "$name" | "${check[@]}" -c - >&2
    chmod 700 "$name"
)
"$tmp/$name" install "$@"
