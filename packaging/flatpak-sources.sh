#!/usr/bin/env bash
# Writes packaging/linux/cargo-sources.json, the offline crate sources the Flatpak build needs,
# from Cargo.lock. Rerun whenever Cargo.lock changes. Needs flatpak-cargo-generator.py
# (flatpak/flatpak-builder-tools, cargo/) and its Python dependencies (aiohttp, tomlkit);
# set GENERATOR to its path, or it is fetched into target/flatpak-tools.
set -euo pipefail
root=$(cd "$(dirname "$0")/.." && pwd)
tools="$root/target/flatpak-tools"
gen=${GENERATOR:-$tools/flatpak-cargo-generator.py}
python=python3
if [[ -z ${GENERATOR:-} ]]; then
  mkdir -p "$tools"
  if [[ ! -x "$tools/venv/bin/python" ]]; then
    python3 -m venv "$tools/venv"
    "$tools/venv/bin/pip" install --quiet aiohttp tomlkit
  fi
  python="$tools/venv/bin/python"
  [[ -f "$gen" ]] || curl -fsSL -o "$gen" \
    https://raw.githubusercontent.com/flatpak/flatpak-builder-tools/master/cargo/flatpak-cargo-generator.py
fi
"$python" -I "$gen" "$root/Cargo.lock" -o "$root/packaging/linux/cargo-sources.json"
echo "wrote packaging/linux/cargo-sources.json"
