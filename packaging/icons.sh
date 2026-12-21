#!/usr/bin/env bash
# Regenerates packaging/macos/Spacebooster.icns, packaging/windows/spacebooster.ico and the
# hicolor PNGs from the Linux SVG; crates/spacebooster-ui-markup/ui/icon.png is its 256 px
# render. Needs inkscape and Python with Pillow. The outputs are
# committed; rerun after changing the SVG.
set -euo pipefail
root=$(cd "$(dirname "$0")/.." && pwd)
svg="$root/packaging/linux/com.amazynk.Spacebooster.svg"
work=$(mktemp -d)
trap 'rm -rf "$work"' EXIT

# macOS icons sit on Apple's grid: an 824 px body centred in 1024 px.
# The SVG's tile fills its 440-unit viewBox, so widening the viewBox by a quarter gives the margin.
sed -e 's|viewBox="36 36 440 440"|viewBox="-19 -19 550 550"|' "$svg" > "$work/mac.svg"
inkscape "$work/mac.svg" --export-type=png --export-width=1024 --export-filename="$work/mac.png" 2>/dev/null
inkscape "$svg" --export-type=png --export-width=256 --export-filename="$work/win.png" 2>/dev/null

python3 -I - "$work" "$root/packaging" <<'PY'
import sys
from PIL import Image
work, out = sys.argv[1], sys.argv[2]
mac = Image.open(f"{work}/mac.png").convert("RGBA")
mac.save(f"{out}/macos/Spacebooster.icns", sizes=[(16, 16), (32, 32), (64, 64), (128, 128), (256, 256), (512, 512), (1024, 1024)])
win = Image.open(f"{work}/win.png").convert("RGBA")
win.save(f"{out}/windows/spacebooster.ico", sizes=[(16, 16), (24, 24), (32, 32), (48, 48), (64, 64), (128, 128), (256, 256)])
PY
echo "wrote packaging/macos/Spacebooster.icns and packaging/windows/spacebooster.ico"
