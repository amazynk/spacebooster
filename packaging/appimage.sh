#!/usr/bin/env bash
# Builds dist/Spacebooster-<version>-<arch>.AppImage from a release build with appimagetool
# (on PATH). The AppImage sets $APPIMAGE when it runs, and Spacebooster registers that path
# (not the temporary mount) with the scheduler when a reminder is switched on.
#   packaging/appimage.sh             # build, then pack
#   NO_BUILD=1 packaging/appimage.sh  # pack target/release as it is
set -euo pipefail
source "$(dirname "$0")/common.sh"
build_release
app=target/appimage/Spacebooster.AppDir
rm -rf "$app"
install -Dm755 "$bin_dir/spacebooster" "$app/usr/bin/spacebooster"
install -Dm644 packaging/linux/com.amazynk.Spacebooster.desktop "$app/usr/share/applications/com.amazynk.Spacebooster.desktop"
install -Dm644 packaging/linux/com.amazynk.Spacebooster.metainfo.xml "$app/usr/share/metainfo/com.amazynk.Spacebooster.appdata.xml"
install -Dm644 packaging/linux/com.amazynk.Spacebooster.svg "$app/usr/share/icons/hicolor/scalable/apps/com.amazynk.Spacebooster.svg"
ln -s usr/share/applications/com.amazynk.Spacebooster.desktop "$app/com.amazynk.Spacebooster.desktop"
ln -s usr/share/icons/hicolor/scalable/apps/com.amazynk.Spacebooster.svg "$app/com.amazynk.Spacebooster.svg"
ln -s com.amazynk.Spacebooster.svg "$app/.DirIcon"
cat > "$app/AppRun" <<'RUN'
#!/bin/sh
here=$(dirname "$(readlink -f "$0")")
# No arguments from a desktop launcher: open the window.
[ $# -eq 0 ] && set -- app
exec "$here/usr/bin/spacebooster" "$@"
RUN
chmod +x "$app/AppRun"
mkdir -p dist
out="dist/Spacebooster-$version-$arch.AppImage"
ARCH=$arch appimagetool --no-appstream "$app" "$out"
echo "$out"
