#!/bin/bash
# A made-up home folder for screenshots: a photographer's Lightroom previews, a
# gamer's Steam games, an editor's render files, local AI models, a developer's builds.
#
# Spacebooster measures what files take on disk (allocated blocks), so empty sparse files would
# show 0 B. Instead every big file is an APFS clone of one shared file: each one counts in full,
# but together they use the disk space of that file only. macOS (APFS) only.
#
#   docs/design/sample-home.sh /tmp/sb-home   # make it
#   HOME=/tmp/sb-home spacebooster app       # the app scans it, with its own state in there
#   rm -rf /tmp/sb-home                      # done
#
# The goal screenshots: one goal each, the window on the Mac's own Retina
# screen (SPACEBOOSTER_WINDOW_AT places it on the main display), captured at 2x, then saved
# as NAME-2360.webp, NAME.webp (1180 px) and NAME-640.webp:
#   SPACEBOOSTER_WINDOW_AT=130,50 HOME=/tmp/sb-home spacebooster app --goal builds
#   screencapture -o -l <window id> builds.png     # goals: builds photos video games music models
set -euo pipefail
H=${1:?usage: sample-home.sh DIR}
[ -e "$H" ] && { echo "$H exists; remove it first" >&2; exit 1; }
mkdir -p "$H"
BASE="$H/.base"; mkdir -p "$BASE"
# One file per size; clones of them make up everything else.
mk() { [ -f "$BASE/$1" ] || dd if=/dev/urandom of="$BASE/$1" bs=1m count="$2" status=none; }
mk 1g 1024; mk 256m 256; mk 64m 64; mk 16m 16; mk 4m 4; mk 1m 1
# clone SIZE PATH...: a clone of the SIZE file at each path.
clone() { local s=$1; shift; for p in "$@"; do mkdir -p "$(dirname "$p")"; cp -c "$BASE/$s" "$p"; done; }
# many SIZE N DIR PREFIX EXT: N clones in DIR.
many() { local i; for ((i = 1; i <= $2; i++)); do clone "$1" "$3/$4$i.$5"; done; }
old() { find "$1" -exec touch -h -t "$2" {} + 2>/dev/null || true; }   # last used long ago
now=$(date +%s); days() { echo $((now - $1 * 86400)); }

L="$H/Library"; AS="$L/Application Support"

# ── Photos ──
P="$H/Pictures/Lightroom"
mkdir -p "$P"; printf 'sqlite' > "$P/Lightroom Catalog.lrcat"
many 256m 31 "$P/Lightroom Catalog Previews.lrdata/A" p lrprev
many 256m 11 "$P/Lightroom Catalog Smart Previews.lrdata/B" s dng
T="$H/Pictures/2025 Iceland"
for i in $(seq -w 1 140); do clone 16m "$T/DSC0$i.ARW"; clone 4m "$T/DSC0$i.JPG"; done
T="$H/Pictures/2024 Wedding"
for i in $(seq -w 1 90); do clone 16m "$T/IMG_$i.CR3"; clone 4m "$T/IMG_$i.JPG"; done
mkdir -p "$H/Pictures/Photos Library.photoslibrary/database"; printf 'x' > "$H/Pictures/Photos Library.photoslibrary/database/Photos.sqlite"
many 256m 6 "$AS/Capture One/Cache/Proxies" c cop
old "$H/Pictures" 202501150000; old "$AS/Capture One" 202501150000

# ── Video ──
V="$H/Movies/Iceland Film/Iceland Film.fcpbundle"
many 1g 9 "$V/Day 1/Render Files/High Quality Media" r mov
many 1g 5 "$V/Day 2/Render Files/High Quality Media" r mov
many 1g 6 "$V/Day 1/Transcoded Media/Proxy Media" p mov
many 1g 3 "$V/Day 1/Original Media" clip mov
many 256m 14 "$AS/Adobe/Common/Media Cache Files" m cfa
many 64m 20 "$AS/Adobe/Common/Peak Files" k pek
many 1g 4 "$H/Movies/CacheClip" c dvcc
many 1g 3 "$H/Movies" "2025-03-0" mkv   # OBS-style recordings
old "$H/Movies" 202503010000; old "$AS/Adobe" 202503010000

# ── Games (Steam) ──
S="$AS/Steam"; A="$S/steamapps"
mkdir -p "$A"
printf '"libraryfolders"\n{\n"0" { "path" "%s" }\n}\n' "$S" > "$A/libraryfolders.vdf"
game() { # id name dir GB days-since-played
  printf '"AppState"\n{\n"appid" "%s"\n"name" "%s"\n"installdir" "%s"\n"LastPlayed" "%s"\n}\n' "$1" "$2" "$3" "$(days "$5")" > "$A/appmanifest_$1.acf"
  many 1g "$4" "$A/common/$3" pak pak
}
game 1001 "Starfall Odyssey" "Starfall Odyssey" 38 420
game 1002 "Iron Harbor" "Iron Harbor" 24 260
game 1003 "Pixel Tavern" "Pixel Tavern" 6 190
game 1004 "Northwind Racing" "Northwind Racing" 17 12
many 256m 5 "$S/appcache/httpcache" h bin
many 256m 3 "$S/depotcache" d manifest

# ── Music ──
M="$H/Music"
many 256m 12 "$M/Ableton/Cache/Decoding" a asd
for s in "Night Drive" "Summer EP" "Demo 4"; do
  mkdir -p "$M/Ableton/Projects/$s Project"; clone 1m "$M/Ableton/Projects/$s Project/$s.als"
  many 64m 9 "$M/Ableton/Projects/$s Project/Backup" "$s [2025-0" als
done
many 256m 8 "$M/Logic/Old Session.logicx/Media" a wav
old "$M" 202504010000

# ── AI models ──
O="$H/.ollama/models"
mkdir -p "$O/blobs"
# A model is a manifest naming its layers; give each model 1 GB layers so clones can make it.
model() { # name tag GB
  local i layers=()
  for ((i = 1; i <= $3; i++)); do
    local d; d=$(printf '%s-%s-%03d' "$1" "$2" "$i" | shasum -a 256 | cut -c1-64)
    clone 1g "$O/blobs/sha256-$d"; layers+=("{\"digest\":\"sha256:$d\",\"size\":1}")
  done
  mkdir -p "$O/manifests/registry.ollama.ai/library/$1"
  (IFS=,; printf '{"schemaVersion":2,"layers":[%s]}' "${layers[*]}") > "$O/manifests/registry.ollama.ai/library/$1/$2"
}
model llama3.3 70b 40
model qwen2.5-coder 14b 9
model mistral 7b 4
HF="$H/.cache/huggingface/hub"
many 1g 16 "$HF/models--meta-llama--Llama-3.1-8B/blobs" e bin
many 1g 7 "$HF/models--stabilityai--sdxl-turbo/blobs" f bin
clone 1g "$HF/datasets--wikitext/blobs/g1"
many 1g 5 "$H/.lmstudio/models/lmstudio-community/Qwen2.5-7B-GGUF" q4- gguf
clone 1g "$H/.cache/whisper/large-v3.pt"
old "$H/.ollama" 202504010000; old "$H/.cache" 202504010000; old "$H/.lmstudio" 202504010000

# ── Coding ──
D="$H/Developer"
for p in shop-web admin-panel landing; do
  mkdir -p "$D/$p"; printf '{"name":"%s"}' "$p" > "$D/$p/package.json"; printf '{}' > "$D/$p/package-lock.json"
  many 64m 14 "$D/$p/node_modules/.pnpm" m js
done
mkdir -p "$D/rust-tool"; printf '[package]\nname="price-api"\n' > "$D/rust-tool/Cargo.toml"
mkdir -p "$D/rust-tool/target"
printf 'Signature: 8a477f597d28d172789f06886806bc55\n' > "$D/rust-tool/target/CACHEDIR.TAG"
many 1g 6 "$D/rust-tool/target/debug/deps" d rlib
many 1g 9 "$L/Developer/Xcode/DerivedData/ShopApp-abcdefgh/Build" b o
many 1g 5 "$L/Developer/Xcode/iOS DeviceSupport/17.5 (21F79)/Symbols" s dylib
many 256m 6 "$H/.npm/_cacache/content-v2" n tgz
many 256m 4 "$L/Caches/Homebrew/downloads" h tar.gz
old "$D" 202504010000; old "$L/Developer" 202504010000

mv "$BASE" "$H/.sample-base"   # the shared data: keep it hidden, outside every scan's interest
echo "Made $H. Real disk use is about 1.4 GB (APFS shares the clones); the app counts every clone in full."
