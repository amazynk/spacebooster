#!/usr/bin/env bash
# Assembles Spacebooster.app from a release binary.
#   packaging/macos/bundle.sh <bin-dir> <version> <out-dir>
# <bin-dir> holds spacebooster (e.g. target/aarch64-apple-darwin/release, or a folder with a
# universal binary made with `lipo -create`). Opened from Finder, the binary has no terminal and
# opens the window by itself.
set -euo pipefail
here=$(cd "$(dirname "$0")" && pwd)
bin=${1:?usage: bundle.sh <bin-dir> <version> <out-dir>}
version=${2:?usage: bundle.sh <bin-dir> <version> <out-dir>}
out=${3:?usage: bundle.sh <bin-dir> <version> <out-dir>}
app="$out/Spacebooster.app"
rm -rf "$app"
mkdir -p "$app/Contents/MacOS" "$app/Contents/Resources"
install -m755 "$bin/spacebooster" "$app/Contents/MacOS/spacebooster"
install -m644 "$here/Spacebooster.icns" "$app/Contents/Resources/Spacebooster.icns"
sed "s|{{VERSION}}|$version|g" "$here/Info.plist" > "$app/Contents/Info.plist"
printf 'APPL????' > "$app/Contents/PkgInfo"
if command -v plutil >/dev/null; then
  plutil -lint "$app/Contents/Info.plist"
fi
echo "$app"
