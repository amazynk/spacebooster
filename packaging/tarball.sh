#!/usr/bin/env bash
# Builds dist/spacebooster-<version>-linux-<arch>.tar.gz: the binary plus its desktop file,
# AppStream metadata and icon in the usual share/ layout, so it can be unpacked into ~/.local
# or /usr/local.
#   packaging/tarball.sh             # release build, then pack
#   NO_BUILD=1 packaging/tarball.sh  # pack target/release as it is
# Optional: VERSION, TARGET (a target triple), ARCH.
set -euo pipefail
source "$(dirname "$0")/common.sh"
build_release
name="spacebooster-$version-linux-$arch"
stage="target/package/$name"
rm -rf "$stage"
install -Dm755 "$bin_dir/spacebooster" "$stage/bin/spacebooster"
install -Dm644 packaging/linux/com.amazynk.Spacebooster.desktop "$stage/share/applications/com.amazynk.Spacebooster.desktop"
install -Dm644 packaging/linux/com.amazynk.Spacebooster.metainfo.xml "$stage/share/metainfo/com.amazynk.Spacebooster.metainfo.xml"
install -Dm644 packaging/linux/com.amazynk.Spacebooster.svg "$stage/share/icons/hicolor/scalable/apps/com.amazynk.Spacebooster.svg"
install -Dm644 LICENSE "$stage/share/doc/spacebooster/LICENSE" 2>/dev/null || true
install -Dm644 README.md "$stage/share/doc/spacebooster/README.md"
mkdir -p dist
out="dist/$name.tar.gz"
# Reproducible: fixed owner, order and times.
tar --sort=name --owner=0 --group=0 --numeric-owner --mtime="@${SOURCE_DATE_EPOCH:-0}" \
  -C target/package -czf "$out" "$name"
( cd dist && sha256sum "$name.tar.gz" > "$name.tar.gz.sha256" )
echo "$out"
