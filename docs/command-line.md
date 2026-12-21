# Command line and internals

The reference for the `spacebooster` command: what it looks for, every mode and
flag, how quarantine works, where history is kept and how the code is laid out.
For a short introduction, start with the [README](../README.md).

## What's in the box

A single Rust binary that does substantially more than `du`. Highlights:

### Knows the modern dev landscape
~70 built-in cache locations across **Rust, Flutter/Dart, Node/npm/yarn/pnpm/Bun/Deno,
Python (pip/uv/poetry/pdm/conda/pyenv), Go, Java/Gradle/Maven/Coursier/sbt, .NET,
Ruby, C/C++ (ccache/Conan/vcpkg), Mobile (Xcode DerivedData/Archives/Simulator,
Android), Docker/Podman, JetBrains/VS Code/Neovim, Chrome/Firefox/Safari/Edge,
Playwright/Cypress/Puppeteer/Electron**, Windows-specific (`%TEMP%`,
`SoftwareDistribution`, Prefetch, CBS logs, Edge/Chrome/Firefox/Teams/Discord/Slack/Spotify/VS), 
and more.

### Cleans the *right* way
For each target the catalogue records the *proper* removal command — `cargo clean`,
`flutter clean`, `dotnet clean`, `mvn clean`, `uv cache clean`, `pip cache purge`,
`docker system prune -f`, `ollama rm <model>`, `pyenv uninstall`, `rustup toolchain
uninstall`. We only fall back to raw file deletion when no native command exists.

### Honest risk grading + small-and-scary filter
Every entry carries a risk badge:

| Badge      | Meaning                                                                                  |
| ---------- | ---------------------------------------------------------------------------------------- |
| `SAFE`     | Pure cache. Rebuilt automatically. Always fine to wipe.                                  |
| `LOW`      | Regenerable build output. Costs CPU time on next build.                                  |
| `MODERATE` | Network + CPU cost to regenerate, or contains semi-project state.                        |
| `HIGH`     | Adjacent to user data (Trash, AVDs, Xcode Archives). The tool asks twice.                |
| `DANGER`   | Could destroy real data. Refuses to touch these without `--force`.                       |

Plus: small `HIGH`/`DANGER` items that are negligible vs. total reclaimable are
**hidden by default** so the list stays useful. Pass `--show-all` to see them.

### Per-project artefact discovery
Walks your project tree looking for `Cargo.toml`, `package.json`, `pubspec.yaml`,
`build.gradle`, `pom.xml`, `pyproject.toml`, `go.mod`, `*.sln` etc. Each project's
build dir becomes its own pickable line — and the cleanup runs the *project's*
clean command in the project's directory (so `cargo clean` clears that specific
target, not all of them).

### Toolchain version reaper
Enumerates every installed version of:

- `rustup` toolchains (`~/.rustup/toolchains/`)
- `nvm` Node versions (`~/.nvm/versions/node/`)
- `n` Node versions (`/usr/local/n/versions/node/`, `~/.n/`)
- `pyenv` Python versions (`~/.pyenv/versions/`)
- `fvm` Flutter versions (`~/fvm/versions/`, `~/.fvm/versions/`)
- `sdkman` JVM installs (`~/.sdkman/candidates/java/`)
- Xcode CoreSimulator runtimes (macOS)
- Xcode iOS DeviceSupport per iOS version (macOS — each version is 2–6 GB)
- Android SDK build-tools / platforms / NDK / cmdline-tools

Each version becomes its own pickable target with the *right* uninstall command
(`rustup toolchain uninstall <ver>`, etc.). Forgotten old toolchains add up
faster than you'd think.

### Per-model AI/ML cache explorer
Instead of "Hugging Face hub cache: 47 GiB" as one giant blob, you get a row
per model:

- HuggingFace: `models--<org>--<name>/` unmangled back to `org/name` per model.
- Ollama: walks the manifests so each `<model>:<tag>` shows separately; uses
  `ollama rm` to evict so blob refcounts stay correct.
- PyTorch Hub: one entry per `.pth` checkpoint.

A 70 GB Llama-3 you forgot about and a 6 GB stable-diffusion-xl get their own
checkboxes. The coarse catalogue entries are suppressed when the per-model
explorer finds anything.

### Git repack opportunity detector
Walks your home for bloated `.git/` directories and flags ones where a
`git gc --aggressive` would meaningfully shrink the repo. Heuristic: total
`.git` ≥ 1 GiB, **or** more than 5 pack files totalling ≥ 100 MiB, **or**
≥ 4 GiB of loose objects waiting to be packed. The cleanup *command* is
`git gc --aggressive --prune=now` run in the repo dir — no path deletion,
so quarantine doesn't apply and the user keeps the reflog escape hatch.
Skip the sweep entirely with `--no-git-repack`.

### Big-folder sweep + ncdu-style explorer
Beyond the catalogue, Spacebooster walks your home (depth-bounded, with all the
known cache dirs pruned — `node_modules`, `.git`, `.cargo`, browser profiles,
`.var/app`, `snap`, …) and surfaces the **top-N largest directories** it finds.
A lightweight classifier tags well-known shapes — `Photos` / `Videos` / `Games` /
`Backups` — with a *"probably user content, review carefully"* hint, and a
cheekier `Personal media archive — strongly recommends leaving exactly where
it is. Whatever you do, this tool will not touch it.` annotation for folders
matching adult-content keywords.

A more content-aware classifier for `Camera/` / `DCIM/` / "Photos & Videos"
folders peeks at the first few hundred file extensions and labels the dir
**"Personal videos (phone)"**, **"Personal photos (phone)"**, or
**"Personal photos & videos (phone)"** based on the actual mix — phone
exports are usually >70 % video.

The big-folder list isn't just informational any more. The post-scan menu has a
third option, **`📊  Pick big items → ⋯`**, that opens a full **ncdu-style
drill-down explorer**:

- Top frame is the big-folders ranking.
- **Space** marks any item; **Enter / →** drills into a directory; **←/Esc**
  pops back up; **x** confirms; **q** cancels.
- Marks persist across drill-downs (tracked by absolute path + size, so the
  footer can show a running `marked here / marked total` byte total).
- On confirm you choose **Quarantine** (default — safe net via TTL) or
  **Delete** (no safety net). Parent/child overlaps are deduped automatically
  (marking `~/Videos` and `~/Videos/raw` quarantines the parent once).
- A short grace period + centered "Sizing X…" spinner covers any drill into
  a directory that takes more than 120 ms to size, so the screen never freezes
  on a deep subtree.

The slow-dir reporter watches the walk live: any directory that's been the
active worker for more than 500 ms surfaces in the progress bar as
`Slow dir: <path> (Ns)`. After the walk, the summary also lists the **5
slowest directories by wall time** for that scan, so you can see whether a
particular tree is dragging your home-dir scan down.

### Cross-platform native fastpaths
The walker lives in a sibling crate (`fastwalk/`) that uses each OS's
*fastest available* rather than generic `stat()`:

| Platform | Fastpath                              | Notes |
| -------- | ------------------------------------- | ----- |
| Linux    | `io_uring` batched `IORING_OP_STATX`  | Reads `STATX_BLOCKS \| STATX_NLINK \| STATX_INO`; **wide directories are sharded across rayon workers** (`>2 × queue_depth` files trigger an inner `par_chunks` over the same dir) so a single 100k-file dir doesn't bottleneck the walk. |
| macOS    | `getattrlistbulk(2)` bulk metadata    | Prefers `ATTR_FILE_ALLOCSIZE` over `ATTR_FILE_TOTALSIZE` for honest sparse-file size. |
| BSD      | `fstatat(2)`                          | Reports `st_blocks × 512` for sparse-file honesty. |
| Windows  | `FindFirstFileExW` (`FindExInfoBasic + FIND_FIRST_EX_LARGE_FETCH`) | **NTFS junctions / reparse points are not followed.** This is the big one on home dirs — without it, the legacy `Application Data → AppData\Roaming` and friends caused every walk to enumerate the same trees twice. |
| All      | `std::fs::read_dir` fallback          | Used only when the platform fastpath probe fails (very old kernel, sandboxed container). |

Each fastpath is probed at startup; on probe failure we fall back to the
portable walker. The scanner reports which path is active in the progress
prefix: `◆ SCANNING (io_uring statx · ≤8 threads)`.

### Adaptive concurrency
At startup, a sub-300 ms probe stat()s ~80 random files under the scan root to
measure actual random-read latency. If average is `< 1.5 ms/stat`, parallel
scanning is enabled; if slower, we fall back to serial (rotational disk, NFS,
heavy contention, etc.). Override at any time with `--ssd yes/no`, `--parallel`,
or `--no-probe`.

### Concurrent banner + scan
The animated ASCII banner doesn't block the scan. As soon as the program
starts, the scan thread spawns with a hidden `MultiProgress`; the banner plays
on the main thread; then the progress UI reveals itself when the banner ends.
By the time the banner finishes, work has already been happening for a
second or two.

### Real-disk-blocks sizing + hardlink dedupe
On Unix we use `st_blocks × 512` instead of `st_size`, so:
- Sparse files don't lie (an extracted package full of zero-fill might claim
  11 TiB by `len()` but actually use 228 GiB on disk — we report the latter).
- APFS clones are honest.

For **hardlinked trees** (Docker overlay layers, rsnapshot/borg backups, pnpm
stores) the walker also pulls `nlink + (dev, inode)` from `statx`/`stat` and
counts each inode's bytes **exactly once** per scan, no matter how many paths
point at it. Before this fix a single "Old Downloads" target with 6× hardlinks
would report ~120 GiB reclaimable when only 18 GiB would actually free up on
delete; now Spacebooster's totals agree with `df` after the cleanup runs.
The dedupe is keyed per-scan and per-target, so file-count statistics stay
honest while the bytes column reflects what you'd actually recover.

### Delta scans + per-target growth alerts
History lives in **SQLite** now (`~/.spacebooster/state.db`), indexed by
`(root, started_at DESC)` so queries are O(log n) instead of the O(n)
JSONL scan we used to do. The legacy `history.jsonl` is auto-imported on
first run if present.

Every scan compares against the most recent prior scan of the same root and
surfaces a **"Since your last scan"** section above the Top 10 table:

```
▌ Since your last scan (5.2 d ago)
  ↑      +12.4 GiB    +180%   Old Downloads (>180 days)
  ↑       +3.1 GiB     +44%   Cargo registry sources
  ↓       -8.7 GiB     -72%   Gradle caches
  ✦       +6.0 GiB    (new)   [Rust] nightly-2026-05-12
```

The same growth heuristic adds an **inline badge to each row in the Top 10
table** when a target has grown noticeably:

```
SIZE        RISK     LAST USED   FILES   NAME
227.59 GiB  HIGH     today       1.3M    Old Downloads (>180 days) ⚠ +12.4 GiB (+180% in 5d)
 14.32 GiB  LOW      today        93k    Gradle caches ↓ -8.7 GiB (-72% in 5d)
```

Tunable thresholds: changes < 100 MiB or < 25 % are filtered as noise so the
section stays signal-only. Brand-new ≥ 1 GiB targets show as `✦ (new)`.

### Lifetime recap
`spacebooster recap` reads the SQLite history and prints a card with total
scans, lifetime bytes freed, biggest single clean, longest cleanup streak,
and a per-month bar chart. No filesystem scan — purely a local DB query.

```
▌ Recap
  Total scans recorded: 42
  Lifetime bytes freed: 384.7 GiB
  Biggest single clean: 47.2 GiB on 2026-02-14
  Most-scanned root:    /home/sam (38 scans)
  Longest cleanup streak: 12 consecutive days

▌ Monthly trend
  2025-12  ████████████████████░░░░░░░░░░░░░░░░  18.4 GiB
  2026-01  ██████████████████████████████░░░░░░  27.1 GiB
  2026-02  ████████████████████████████████████  31.0 GiB
```

### Opportunity scoring (`--sort opportunity`)
Bytes alone is the wrong metric. The default `--sort size` puts the biggest item
on top — even if it's actively used. `--sort opportunity` scores each target as
`bytes × age ÷ regen-cost` and surfaces the items where cleanup *actually pays
off*: old, big, cheap-to-rebuild caches you've already forgotten about. A
fresh Dart pub cache (116 GiB, touched yesterday) falls below a stale Rust
`target/` (8 GiB, untouched 10 months) — which is usually what you want.

Other sort modes: `--sort age` (oldest first), `--sort size` (default).

### Project-local cleanup recipes (`.spacebooster.toml`)
Teams can check in a `.spacebooster.toml` at the root of a repo (or any
directory). Spacebooster picks it up on every scan and merges its declared
skips + custom targets into the catalogue:

```toml
[meta]
name = "myapp"

[[skip]]
path = "secrets"
reason = "production keys"

[[target]]
id = "vite-cache"
name = "Vite build cache"
description = "Frontend dev server cache — clears safely between runs"
risk = "safe"                                  # safe | low | moderate | high | danger
category = "build"
paths = ["node_modules/.vite", ".vite"]
cleanup = "delete"                             # delete | empty
```

All paths resolve **relative to the recipe's directory**, so the same file
works whether the user scans `~/projects` or `~/projects/myapp` directly.
Recipes can only **add** to the catalogue — never override built-ins — and
target IDs are namespaced with an FNV-1a hash of the anchor path so two
recipes can both declare `myapp-build` without colliding. Malformed recipes
print a yellow `⚠` line and are skipped; they never silently disable
themselves. 256 KiB hard cap on file size.

### Stale-application detection
After the scan, Spacebooster prints up to 8 applications you haven't
touched in `SPACEBOOSTER_STALE_APP_DAYS` (default 180):

- **macOS** — enumerates `/Applications` and `~/Applications` for `.app`
  bundles, uses bundle mtime as last-touched proxy.
- **Linux** — walks XDG `applications/` + Flatpak's `exports/share/applications`
  for `.desktop` entries; prefers atime when newer than mtime (handles
  `relatime`/`noatime` mounts).
- **Windows** — scans `%ProgramFiles%`, `%ProgramFiles(x86)%`,
  `%LOCALAPPDATA%\Programs` top-level install dirs.

Output is **informational only** — Spacebooster never uninstalls anything.
Each platform's uninstaller (App Store / `apt` / Add-or-Remove Programs / …)
is the right tool; we just nudge.

### Performance diagnostics (`SPACEBOOSTER_PROFILE=1`)
Set the env var and every scan ends with a per-phase wall-time breakdown:

```
▌ Profile (SPACEBOOSTER_PROFILE)
    0.01s    0.1%   boot (lock + config + safety)
    0.02s    0.2%   ssd detect + probe
    0.57s    5.6%   discover · projects
    1.54s   15.2%   discover · git_repack
    4.16s   40.9%   catalogue scan
    1.35s   13.3%   big folders (walk + rank)

  Slowest targets (top 10 by wall time)
        4.11s   User cache dir misc
        3.45s   Gradle caches
        1.82s   Windows user TEMP (%TEMP%)
        …
```

Off by default — the `record_*` calls are no-op atomics when disabled, so
there's no cost to leaving the hooks scattered through the hot paths.

### Witty status quips
After every scan, a status line scales with what was found and what percentage
of the volume it represents:

> *"26% of your entire disk is regenerable junk — more than the 14 GiB you
> currently have free. Mathematics is offended."*

Tone scales from *"a few crumbs"* through *"now we're talking, pour a coffee
before you press CLEAN"* all the way to *"We're not cleaning — we're performing
an exorcism."*

### Interactive picker (custom crossterm-based)
A fully custom multi-select picker built on `crossterm` in raw mode. **Full-row
highlight** on the cursor, smooth (non-paginated) scroll that keeps the top of
the list visible, alt-screen buffer so the picker doesn't wipe the scan summary
above it, light/dark palette adaptation, and a footer that lives-tracks
*visible total* and *selected total* bytes as you mark items.

After the scan you land on the **post-scan menu** (rendered inline below the
summary — the scan output stays visible above; arrow-Up/Down move; Right/Enter
picks; Left is a no-op at the root; q/Esc/Ctrl-C act as Quit):

```
📦  Pick items → Quarantine    (chosen items move to ~/.spacebooster/quarantine, restorable until TTL)
🗑   Pick items → Delete        (no safety net)
📊  Pick big items → ⋯         (ncdu-style drill-down — files & folders; pick quarantine or delete at the end)
🔍  Browse quarantine          (manage held sessions)
✗   Quit                       (close — make no changes)
```

The detail panel (Enter on any item) **lets you Space-toggle individual
sub-paths** from the "Top 10 inside …" list, not just the whole target. Sub-
path picks accumulate across detail re-opens and flow through `dispatch_cleanup`
as synthetic `ScanTarget`s with `RiskLevel::High` (so the user's two-step
consent — picking in the detail + confirming the cleanup — counts as the
gate; no separate `--force` needed).

### Fancy progress UX
Live `indicatif` multi-progress during both scanning **and** cleaning. One bar
per *category* (not per-target — no wall of confetti when you have 20 Rust
projects), a global "X discovered in Y" header that's updated at most every
50 ms / 1024 files (lock contention is real), and a `(w=N)` indicator showing
how many concurrent workers the autotuner settled on.

### The desktop app (Slint)
`spacebooster app` (or `spacebooster gui`, or just `spacebooster` started from a desktop
icon or menu rather than a terminal) opens the window:

- **Home:** each drive's used and free space, one big **Find space** button, then the
  summary ("You can safely free 23.4 GB") with groups appearing as the engine finds them.
- **Clean up:** every group with its icon, size, a plain-language reason and a risk badge;
  expand for the items. Recommended items start ticked; personal files never do. Anything that
  can't be undone or needs administrator rights asks for an explicit confirmation. **Clean**
  moves everything to quarantine, then an **Undo** bar brings the whole session back.
- **Duplicates:** each set side by side with photo previews; choose which copy to keep
  (in Pictures or Documents, the oldest, the newest, the one in a cloud folder). Nothing is
  ticked for you. Photos that only look alike, and bursts of shots, are Specular's job (the
  family's image viewer): **Open in Specular** opens a photos folder there (then choose
  Similar shots in the View menu), or **Get Specular** opens its website.
- **Large files:** by type, with sizes and last-opened dates; show in the file manager, or
  open (pictures in Specular when it is installed, else the system's handler).
- **Space map:** a squarified treemap of any folder or drive, two levels deep: drill in,
  breadcrumb back, hover for sizes, add to the cleanup. Kinds differ by colour *and* pattern;
  arrow keys move between tiles, Enter opens a folder, Backspace goes up, and the list beside
  the map gives screen readers the same items.
- **Apps:** apps you don't use, with size and last use; **Uninstall** opens the system's own
  uninstaller. Leftovers of removed apps can be ticked.
- **Quarantine and history:** what is held and for how long, restore or delete for good,
  and the lifetime recap.
- **Settings:** what to look for, developer mode (on by itself when developer tools are
  found), how long quarantine keeps things and how big it may get, language, theme, and
  **Reminders**: a warning when a drive is almost full and a monthly "you could free X"
  reminder, both off by default. Switched on, the system's scheduler (a systemd user timer,
  an autostart entry, a LaunchAgent or Task Scheduler) runs `spacebooster watch --once` every
  hour; nothing of Spacebooster's keeps running. The notification's button opens the app on
  its summary (`spacebooster app --summary`).

Light and dark themes, keyboard and screen-reader access throughout, and English, German,
Spanish, French and Dutch. The window draws nothing while idle. It renders with femtovg on
the GPU (Vulkan, Metal, Direct3D 12) and falls back to Slint's software renderer;
`SPACEBOOSTER_RENDERER=software` forces the latter. `SPACEBOOSTER_TIMING=1` reports the time
to the first frame.

Translations are gettext catalogs in `crates/spacebooster-ui-markup/translations/`: the
markup's strings, the app's own and the engine's messages (keyed by their Fluent id as
`msgctxt`) in one file per language. `python3 crates/spacebooster-ui-markup/tools/extract.py`
refreshes them; `tools/contrast.py` checks the theme's contrast.

Slint is used under its Royalty-free Desktop licence; the attribution is in Settings → About.

### Static, single binary, three platforms
Linux, macOS, Windows. No async runtime, no external interpreter, no required
system services. Just a binary.

---

## Performance

Measured on a Linux box with an NVMe SSD, scanning a 487 GiB home directory
with 1.1 M files (Downloads excluded for the metadata-bound case). Numbers are
warm-cache 3-run averages.

| Engine                                 | Time      | files/s     | Speedup vs walkdir |
| -------------------------------------- | --------: | ----------: | -----------------: |
| Original (walkdir + outer adaptive)    | 8.66 s    | 283 k       | 1.0×              |
| + jwalk in scanner                     | 6.92 s    | 380 k       | 1.3×              |
| + jwalk in discover                    | 2.29 s    | 614 k       | 3.8×              |
| **+ io_uring statx batcher**           | **1.64 s** | **~970 k**  | **5.3×**          |

End-to-end the optimisation work took the scan from "noticeable wait" to
"blink and you'd miss it." Saturates the SSD on metadata-IOPS (37 k IOPS at
177 MB/s observed on cold cache).

The macOS `getattrlistbulk` and Windows `FindFirstFileExW` paths are wired up
the same way and should yield 1.5–2.5× and 2–3× respectively on those
platforms vs. plain `jwalk` — pending real-hardware verification.

Benchmark it yourself:

```bash
spacebooster scan --bench --no-banner --root ~ --no-big-folders
```

This prints time, phase split (ssd-detect / discover / scan), files/s,
disk MB/s, and disk IOPS (read from `/proc/diskstats` on Linux).

---

## Quick start

```bash
# Build (release, optimised binary)
cargo build --release

# Default scan: home dir, interactive picker
./target/release/spacebooster

# Scan a specific root
spacebooster scan --root ~/projects

# Skip the picker and auto-clean every SAFE item
spacebooster scan --auto-safe

# Just print the report — touch nothing
spacebooster scan --dry-run

# Rank by "what's worth cleaning" instead of raw size
spacebooster scan --sort opportunity

# Benchmark mode (no picker, prints metrics)
spacebooster scan --bench

# List the full catalogue and exit
spacebooster list

# Everyday "find space": plain-language groups, nothing changed
spacebooster find
spacebooster find --all            # every item, with ids for --select
spacebooster find --json           # the stable Group/Finding model (what the app uses)
spacebooster find --developer      # add the developer catalogue
spacebooster find --clean          # quarantine the ticked (SAFE) items; `spacebooster undo` reverts
spacebooster find --select <id> --confirm-irreversible   # e.g. empty a Trash, trim the journal

# Open the desktop app
cargo run --release -- app
# Try it on a fake home (never the real system), saving window-only snapshots:
SPACEBOOSTER_DEMO_SNAPSHOT=/tmp/shots cargo run -p spacebooster-ui --example demo

# Shell completions (bash / zsh / fish / powershell / elvish)
spacebooster completions zsh > ~/.zsh/completions/_spacebooster
spacebooster completions fish > ~/.config/fish/completions/spacebooster.fish
```

### `spacebooster find`: space for everyone

The desktop engine (`spacebooster_core::find`) groups what it finds in plain words: Downloads
(installers of apps already installed, disk images, archives already unpacked, unfinished
downloads, old files), the Trash on each drive, browser / messaging / game-launcher caches
(never chats), system junk per OS, apps you don't use and leftovers of removed apps, large and
old files, exact duplicates (size, partial hash, full BLAKE3; hard links once) and "keep online
only" for big synced files (OneDrive, iCloud Drive, Dropbox, Google Drive; online-only
placeholders count as 0 bytes and synced files are never offered as junk).

- Only SAFE, undoable, non-personal items are ticked. Documents, photos, videos, music,
  duplicates and device backups are listed, never ticked.
- Removal goes to quarantine (or the system Trash with `--no-quarantine`), never a direct delete.
- What only the OS can do (package caches, `journalctl --vacuum-size`, DISM, `cleanmgr`,
  `snap remove`, `flatpak uninstall --unused`, emptying the Trash) can't be undone: it is never
  ticked and runs only with `--confirm-irreversible`, and with administrator rights where needed.
- `--stream` prints JSON Lines events as groups are found; `--print-ftl` prints the English
  message catalogue for translators.

---

## CLI reference (most useful flags)

| Flag                       | What it does                                                          |
| -------------------------- | --------------------------------------------------------------------- |
| `--root <path>`            | Scan this directory instead of `$HOME`.                               |
| `--dry-run`                | Build the report and print it — never delete anything.                |
| `--auto-safe`              | Pre-tick every `SAFE` item in the picker.                             |
| `--force`                  | Allow cleanup of `DANGER`-rated items. Refused otherwise.             |
| `--sort {size,opportunity,age}` | Rank the top-25 list. Default `size`.                            |
| `--show-all`               | Show small high-risk items that are filtered out by default.          |
| `--ssd {yes,no,auto}`      | Override the SSD detector explicitly. `yes` forces parallel scanning, `no` forces serial, `auto` (default) runs the runtime probe. Replaces the old `--parallel` flag, which was a redundant alias for `--ssd yes` and has been removed. |
| `--no-probe`               | Skip the runtime random-read latency probe.                           |
| `--no-big-folders`         | Skip the "biggest folders under root" sweep.                          |
| `--no-banner`              | Skip the splash banner animation.                                     |
| `--quiet`                  | Suppress info lines (scan still runs and reports).                    |
| `--bench`                  | Benchmark mode: skip picker, print time/IOPS/MB/s and exit.           |
| `--exclude <id,id,...>`    | Skip listed target IDs. Pair with `--bench` for apples-to-apples timing. |
| `--max-depth <N>`          | Project-discovery walk depth (default 6).                             |
| `--bigdir-depth <N>`       | Big-folder sweep depth (default 4).                                   |
| `--top-n <N>`              | How many big folders to surface (default 30).                         |
| `--skip-path <path>`       | Skip this directory and its descendants entirely. Repeatable. Use for NFS mounts, slow remote filesystems, or anything you don't want in the report. Merged with `skip_paths` from config. |
| `--tag <label>`            | Tag the resulting quarantine session, e.g. `--tag "pre-OS-upgrade"`. Shown by `quarantine list` so you can identify sessions by intent rather than timestamp. |
| `--serious`                | Turn humor off for this run. Same code paths, no wisecracks. Equivalent to `humor = false` in config. |
| `--verbose` / `-v`         | Show diagnostic lines (drive probe summary, chosen scan mode, etc.). Default is quieter — just the bars. |
| `spacebooster list`        | Subcommand: print the built-in catalogue and exit.                    |
| `spacebooster report`      | Subcommand: print the report as JSON. Good for piping into tools.     |
| `spacebooster app` / `gui` | Open the desktop app (also `spacebooster` alone, started from a desktop). |
| `spacebooster undo [--strategy …]` | Restore the most recent quarantine session in one command. With no `--strategy`, prompts interactively on conflicts (configurable via `default_restore_strategy`). |
| `spacebooster growth`      | Show which scan targets are growing fastest based on history. Reads SQLite, no filesystem scan. |
| `spacebooster recap`       | Lifetime stats card: total scans, lifetime bytes freed, biggest single clean, longest streak, monthly bar chart. SQLite-only, no filesystem scan. |
| `spacebooster doctor [--reconstruct]` | Self-check the state DB, manifests, orphan quarantine dirs, config — and on Linux, warn if `RLIMIT_MEMLOCK` is too low for io_uring scans. `--reconstruct` repairs missing manifests / re-imports orphan sessions. |
| `spacebooster completions <shell>` | Emit a clap-generated shell completion script (bash/zsh/fish/powershell/elvish). |
| `spacebooster watch`       | Live disk-pressure monitor. Re-renders every `--interval` seconds. Ctrl-C exits cleanly. |
| `spacebooster watch --once` | The scheduled check behind Settings → Reminders: notify if a drive is almost full (or the monthly reminder is due), then exit. |
| `spacebooster predict`     | Extrapolate disk-out time from scan history. |
| `spacebooster status`      | One-line shell-prompt-friendly summary. Reads cached numbers — no filesystem scan. |

Environment variables:
- `SPACEBOOSTER_NO_ANIMATE=1` — disable the banner animation only (rest of the
  output stays styled).
- `SPACEBOOSTER_NO_AD=1` — suppress the trailing Zynk tagline.
- `SPACEBOOSTER_MTIME_CACHE=1` — force-enable the mtime cache for *every* target.
  By default it's auto-on for SAFE-risk content-addressed caches (Cargo registry,
  HF hub, Ollama blobs) and a handful of audit-only Windows targets (WSL2 / Docker
  VHDX) where the soundness invariant holds.
- `SPACEBOOSTER_PROFILE=1` — print a per-phase wall-time breakdown at the end of
  every scan (boot / ssd-detect / discover / catalogue scan / big folders), plus
  the top-10 slowest targets. Zero overhead when unset.
- `SPACEBOOSTER_THEME={light,dark}` — override the auto-detected terminal
  background. The auto-detect reads `COLORFGBG` (rxvt / Konsole / Terminator
  set it) and defaults to dark. Light mode swaps `bright_white` → `black`,
  `bright_yellow` → `yellow`, etc. so the summary is readable on a white
  terminal.
- `SPACEBOOSTER_STALE_APP_DAYS=N` — staleness threshold for the
  "apps you haven't used in a while" footer (default 180).
- `SPACEBOOSTER_BIGFOLDERS_CACHE=1` — opt in to a mtime-keyed cache for the
  big-folders walk. Subsequent scans of an unchanged root return cached results
  in milliseconds. Off by default because the root's mtime doesn't move when
  cleanups happen *inside* a subtree, so hits can be slightly stale; TTL is
  one hour.
- `NO_COLOR=1` — standard convention; disables all ANSI styling.

### Picker keybindings

Inside the "Select what to clean" multi-select picker:

| Key | Action |
| --- | --- |
| `↑ ↓` / `j k`        | Move cursor |
| `PgUp` `PgDn`        | Page up / down |
| `g` `G`              | First / last item |
| `Space`              | Toggle current item |
| `Enter` / `→`        | Open detail panel (lets you tick individual sub-paths inside the target's top-10 children) |
| `a`                  | Toggle select-all-visible / deselect-all-visible |
| `n`                  | Deselect all (explicit) |
| `f`                  | Cycle the risk filter: ALL → ≤ High → ≤ Moderate → ≤ Low → SAFE only |
| `/`                  | Substring filter on item lines. Esc clears, Enter commits (filter stays applied), Backspace edits |
| `H`                  | Toggle humor for this session |
| `x`                  | Confirm and proceed with the current selection |
| `q` / `Esc` / `←`    | Back out without acting |
| `h` / `?`            | Show full keybinding help |

Inside the **detail panel**:

| Key | Action |
| --- | --- |
| `↑ ↓`                | Move between *selectable* rows (snaps past static metadata) |
| `Space`              | Toggle the current sub-path for cleanup |
| `Enter` / `Esc` / `←`/ `q` | Close detail and return to the picker |

Inside the **ncdu-style explorer** (Pick big items menu):

| Key | Action |
| --- | --- |
| `↑ ↓`                | Move cursor |
| `Space`              | Mark current item (size flows into the "marked total" footer) |
| `Enter` / `→`        | Drill into the highlighted directory |
| `Esc` / `←` / `Backspace` / `u` | Climb one level (cancels at top frame) |
| `x`                  | Confirm picks (you're then asked: quarantine or delete) |
| `q` / `Ctrl-C`       | Cancel without acting |

### Interrupting a scan or cleanup

`Ctrl-C` is handled cooperatively now — the walker finishes its current
directory, then unwinds. No half-open file descriptors or half-committed
quarantine sessions. Quarantine session commits themselves intentionally
don't check the cancellation flag (short critical sections); a second
Ctrl-C still kills the process via the default libc disposition.

### When the OS denies access

If the scan summary shows `Access denied: N directories the OS refused us`,
that means TCC (macOS), permission-denied (Linux), or non-elevated (Windows)
stopped the walker from descending. The line includes a platform-specific
remediation — for macOS: System Settings → Privacy & Security → Full Disk
Access, add the spacebooster binary, re-run.

For directories you'd rather have skipped silently, set `skip_paths` in
config or pass `--skip-path` one-off.

### Scan-time honesty

The summary's `Scan time` line annotates *why* a scan was slow when it took
longer than 10s on SSD (or 30s on HDD): rotational disk, one dominant
target, many small files, large file count, or cold page cache. Off-mode
explanations are technical (`metadata-bound: 28k files/sec on small-file
tree`); humor-on adds dryness (`lots of tiny files, hard to be brisk`).

---

## What gets scanned

| Category                | Examples                                                                 |
| ----------------------- | ------------------------------------------------------------------------ |
| Rust                    | `~/.cargo/registry`, sccache, rustup tmp, per-project `target/`          |
| Node.js / JS            | npm/yarn/pnpm/bun caches, Playwright, Puppeteer, Cypress, `node_modules`, `.next`, `.turbo`, `.parcel-cache` |
| Python                  | pip, uv, poetry, pdm, conda, pyenv, `.venv`, mypy / pytest / ruff caches |
| Flutter / Dart          | pub-cache, engine artifacts, `.dart_tool`, per-project `build/`, iOS Pods, fvm versions |
| Java / JVM              | Gradle caches/daemon, Maven `.m2`, Coursier, sbt boot, sdkman JDKs       |
| Mobile                  | Xcode DerivedData / Archives / iOS Simulator / DeviceSupport, Android `build-cache` / `avd` |
| .NET                    | NuGet packages, dotnet CLI caches, per-project `bin/obj`                 |
| Ruby                    | RubyGems, Bundler cache                                                  |
| C / C++                 | ccache, Conan, vcpkg buildtrees                                          |
| Containers              | Docker `system prune`, buildx, Podman                                    |
| AI / ML (per model)     | Hugging Face hub, Ollama (per `model:tag`), PyTorch Hub checkpoints      |
| Editors / IDEs          | VS Code caches, JetBrains caches, Neovim                                 |
| Browsers                | Chrome / Firefox / Safari / Edge HTTP caches                             |
| Toolchain versions      | rustup, nvm, n, pyenv, fvm, sdkman, Xcode simulator runtimes             |
| Windows-specific        | `%TEMP%`, `SoftwareDistribution`, Prefetch, CBS logs, Teams/Discord/Slack/Spotify caches, Visual Studio component cache |
| System / Trash          | XDG/macOS `.Trash`, generic `~/.cache`, old `Downloads`                  |
| Big folders             | Top-N largest directories under your scan root, with smart classification |

---

## Quarantine — move, not delete

The single feature that makes Spacebooster *safe to run on a Friday at
11 PM*. Quarantine intercepts the cleanup step: instead of `unlink`ing
your `target/` directory, it **moves** the directory into
`~/.spacebooster/quarantine/<session>/` and writes a row to the state
database describing exactly what was moved, from where, and when.

After a configurable TTL (default **30 days**) the held data is purged
automatically. Until then, every byte is recoverable with one command.

```
┌─ scan ──────────────────────────────────────────────────────────────────┐
│   1. find candidates    ── targets, sizes, last-used, risk              │
│   2. user picks         ── interactively or knapsack-mode               │
│   3. quarantine ━━━━━━━ ── rename(2) into ~/.spacebooster/quarantine/   │
│                            disk pressure drops immediately              │
│   4. (auto) purge       ── after TTL fires, the bytes are truly freed   │
└─────────────────────────────────────────────────────────────────────────┘
```

### Why move, not copy

`rename(2)` on the same filesystem is a pointer-flip — effectively free,
regardless of how many bytes you're "moving." We get the safety of "I
can put it back" without paying any copy time.

The catch: a real cross-filesystem `rename` downgrades to copy + delete.
Spacebooster **refuses to quarantine across filesystems** and falls back
to a direct delete (loudly, with a warning), so cross-fs cleanups stay
as fast as they ever were. If you've put `~/.spacebooster/` on a
separate volume from the things you typically scan, quarantine is
effectively off for those scans.

### What's quarantined and what isn't

| Cleanup method        | Quarantine?                                                  |
| --------------------- | ------------------------------------------------------------ |
| `Delete` (path-based) | ✅ moved into quarantine                                     |
| `EmptyDir` (clear contents but keep dir) | ✅ contents moved, parent left empty       |
| `Command` (`cargo clean`, `flutter clean`, `docker prune`, …) | ❌ tool runs as before |

The reason for the last one: tools like `cargo clean` know things about
their own state we don't. We'd rather let them do their job correctly
than try to mimic it. Anything they touch via this path **is not
reversible**, so check the picker carefully if you care about it.

### How to use it

You don't have to do anything special — quarantine is **on by default**.
Run a normal scan, pick what to clean, and at the post-scan menu choose
*"Quarantine cleanup."* That's it. To opt out for a single run:

```bash
spacebooster scan --no-quarantine        # direct delete on this run
SPACEBOOSTER_QUARANTINE=0 spacebooster   # same, via env var
```

Or set `quarantine = false` in `~/.spacebooster/config.toml` for the
permanent default. Per-target overrides live in the same file:

```toml
[targets."rust-cargo-registry-cache"]
quarantine = false              # this one I really don't care about

[targets."ios-xcode-archives"]
quarantine = true               # always quarantine, even with --no-quarantine
```

### Managing quarantine — the subcommands

```bash
# List active sessions (most recent first). --all to include purged ones.
spacebooster quarantine list

# Drill into the items inside a specific session.
spacebooster quarantine show 20260516-182211-a3f7

# Restore everything in a session …
spacebooster quarantine restore 20260516-182211-a3f7

# … or a single item from it.
spacebooster quarantine restore 20260516-182211-a3f7/42

# Strategies for "what if the original path already exists?":
#   prompt    ask interactively (default in a TTY)
#   refuse    leave the destination alone (default in a script)
#   overwrite blow away whatever's there
#   rename    restore to <orig>.restored, .restored.1, …
spacebooster quarantine restore <session> --strategy rename

# Purge expired sessions (also runs automatically on every spacebooster invocation):
spacebooster quarantine purge

# Purge a specific session right now, regardless of TTL:
spacebooster quarantine purge 20260516-182211-a3f7

# Wipe everything quarantined:
spacebooster quarantine purge --all

# Quick-undo the very last session (no need to look up an ID):
spacebooster undo
spacebooster undo --strategy rename   # if files were recreated since

# Tag a session at creation so you can find it by intent later:
spacebooster scan --tag "pre-OS-upgrade"
# Tags appear next to the session id in `quarantine list`.
```

When `undo` (or `quarantine restore`) hits conflicts under the default
`Refuse` strategy and you're attached to a TTY, you get an interactive
follow-up: `Rename / Overwrite / Refuse`. Pick a strategy and the restore
replays for just the conflicting items. To skip the prompt entirely, set
`default_restore_strategy = "rename"` (or `"overwrite"`, `"refuse"`) in
`~/.spacebooster/config.toml`, or pass `--strategy <…>` explicitly.

### Recovery story

Each session writes a `MANIFEST.json` sidecar **before** the SQL commit
that records it. So three independent things describe the same state:

1. The actual moved data on disk.
2. The sidecar manifest right next to it.
3. The row in `~/.spacebooster/state.db`.

If the SQLite DB is ever lost or corrupted, run `spacebooster doctor
--reconstruct` — it walks every quarantine subdir, finds the manifests,
and rebuilds the DB rows. Conversely, if a session crashed *between*
the on-disk move and the SQL commit, the doctor surfaces the orphan
and (with `--reconstruct`) re-imports it.

### Storage cap

`quarantine_cap_gb` in the config (default **50 GiB**) caps how much
disk quarantine can hold. At 80% you get a one-line warning. At 100%,
the oldest sessions are auto-purged regardless of TTL — the safety
net stays a safety net, not a slow leak. Set to `0` to disable.

### Design decisions

Captured here so future-you (or a fork) understands the trade-offs:

- **Quarantine on by default.** The whole feature exists because
  *psychologically*, "delete" is what stops people running cleaners.
  Default-on flips that, and the disk-not-actually-shrinking-for-30-days
  pain is small (and visible: every scan tells you how much is held).
- **Tool-aware cleanups (`cargo clean` etc.) bypass quarantine.** Tools
  manage state we can't fully see. Trying to wrap them produced more
  bugs than safety in practice. They're called out clearly in the
  picker as "uses tool, no quarantine."
- **Same-filesystem only.** Cross-fs quarantine would defeat the speed
  promise. Direct delete fallback with a warning matches today's
  behaviour exactly — no surprises.
- **Auto-purge runs on every invocation.** Tiny cost (one indexed SQL
  query), keeps disk pressure bounded without the user remembering.
- **Restore conflict default = prompt in a TTY, refuse in scripts.**
  Pick the safer option whenever there's ambiguity. `--strategy
  overwrite` is available when the user knows what they're doing.

---

## History & lifetime tracking

History lives in `~/.spacebooster/state.db` (SQLite), one row per scan, plus
per-category byte breakdowns and a JSON-encoded top-20 target list per scan
(used by the delta view). The legacy `history.jsonl` is auto-imported on
first SQLite-aware launch and renamed to `history.jsonl.imported`; you
don't have to do anything.

Three places this data shows up:

1. **"Since your last scan"** section above the Top 10 targets on every
   subsequent scan (delta scans + new-target detection — described above
   under [Delta scans + per-target growth alerts](#delta-scans--per-target-growth-alerts)).
2. **Inline growth badges** in the Top 10 table for targets that crossed
   the change threshold.
3. **`spacebooster recap`** for the lifetime stats card.

Two related subcommands read from the same table without touching the
filesystem:

```bash
spacebooster growth          # which targets are growing fastest (last ~60 d)
spacebooster predict         # extrapolate disk-out time
spacebooster recap           # lifetime card + monthly bar chart
```

To reset the log entirely: close any running Spacebooster and delete
`~/.spacebooster/state.db` — the next scan starts a fresh DB. To inspect:
`sqlite3 ~/.spacebooster/state.db '.schema'`.

---

## Architecture (the short version)

A Cargo workspace (`crates/*`), toolchain pinned in `rust-toolchain.toml`:

```
crates/fastwalk/             The parallel walker — the only crate allowed `unsafe` (see its UNSAFE.md)
├── src/sink.rs              WalkSink trait + FileMeta (size/mtime/atime/nlink/inode/dev)
├── src/linux/iouring.rs     io_uring batched statx (STATX_BLOCKS|STATX_NLINK|STATX_INO)
├── src/linux/walker.rs      Linux walker, intra-dir parallel via par_chunks
├── src/macos/walker.rs      macOS getattrlistbulk walker
├── src/bsd/mod.rs           BSD fstatat walker
├── src/windows/walker.rs    Windows FindFirstFileExW; skips reparse-points
├── src/fallback.rs          Portable std::fs::read_dir fallback
└── tests/walkers_agree.rs   Property test: every native walker == the fallback

crates/spacebooster-core/src/   The engine — no argument parsing, no pickers
├── models.rs          ScanTarget, RiskLevel, Category, ScanReport
├── targets.rs         Hard-coded catalogue + Windows-specific
├── discover.rs        Project marker walker
├── project_config.rs  .spacebooster.toml recipe parser + merger
├── toolchains.rs      Enumerate rustup/nvm/pyenv/fvm/sdkman/xcode-sims/android-sdk
├── aiml.rs            Per-model HuggingFace/Ollama/PyTorch-hub explorer
├── stale_apps.rs      Apps you haven't opened in a long time
├── scanner.rs         The scan loop. Uses fastwalk + AggSink/PerDirSink
├── scan_sink.rs       AggSink (flat totals) + PerDirSink (per-directory rollup)
├── sizing.rs          Real disk-blocks sizing (st_blocks × 512)
├── ssd.rs             Topology detection + random-stat speed probe
├── big_dirs.rs        Biggest-folder sweep + classifier + drill-down child sizer
├── opportunity.rs     Score = bytes × age ÷ regen-cost
├── history.rs         SQLite-backed scan log + diff + lifetime tally
├── growth.rs          Per-target growth rates from history
├── diskstats.rs       /proc/diskstats reader for benchmarks
├── profile.rs         SPACEBOOSTER_PROFILE phase recorder
├── cleaner.rs         Tool-aware cleanup (cargo clean / docker prune / rm)
├── quarantine.rs      Move-not-delete subsystem (SQLite sessions + manifests + TTL purge)
├── safety.rs          Run lock, orphan detection, quarantine cap
├── tmp_status.rs      Live /tmp (tmpfs) probe
├── config.rs, db.rs   ~/.spacebooster/config.toml and state.db
├── cancel.rs          Cooperative Ctrl-C (SIGINT → AtomicBool)
├── walk_stats.rs      Per-scan stats + skip-path list
└── humor.rs           The wisecracks (off with --serious)

crates/spacebooster-cli/src/    The terminal front end and the `spacebooster` binary
├── main.rs            Calls `spacebooster_cli::run()`
├── commands/          One module per subcommand / post-scan step (scan, quarantine, …)
├── cli.rs             clap definitions
├── theme.rs           Banner, risk badges, byte-size colouring, palette adapter
├── report.rs          Print summary, delta scans, big-folder sweep wiring
├── picker.rs          Crossterm-based pickers — multi-select, single-select, ncdu explorer, modal
├── tui.rs             Full-screen ratatui view
├── quips.rs           Witty status-line generator
├── shell_integration.rs  status / watch / predict / schedule
├── doctor.rs          `spacebooster doctor`

crates/spacebooster-testkit/    Isolated state homes and fixture helpers for tests
crates/spacebooster-ui/          The Slint app: view model, space-map layout, thumbnails, window logic
crates/spacebooster-ui-markup/   The .slint markup, theme and translation catalogs (tools/: extract, contrast)
fuzz/                           cargo-fuzz targets: config TOML, recipes, quarantine manifests
```

---

## Build matrix

| Platform   | Default scanner backend                | Extra build deps                   |
| ---------- | -------------------------------------- | ---------------------------------- |
| Linux      | `io_uring` statx (5.6+) → jwalk fallback | None — `io-uring` crate ships pure-Rust |
| macOS      | `getattrlistbulk` (10.10+) → jwalk fallback | None                              |
| Windows    | `FindFirstFileExW` → jwalk fallback    | None — `windows-sys` is pure-Rust  |
| Desktop app (`app` feature, default) | Slint: femtovg on wgpu, software fallback | None at build time; runs on X11 or Wayland |

Build matrix in one line (at the workspace root, which builds `spacebooster-cli`):

```bash
cargo build --release                            # CLI and desktop app, all platforms
cargo build --release --no-default-features --features cli  # terminal only, no GUI dependencies
```

Checks, as CI runs them:

```bash
cargo fmt --all --check
cargo clippy --workspace --all-targets --all-features -- -D warnings
cargo test --workspace
cargo deny check
cd fuzz && cargo fuzz run recipe_toml    # or config_toml, quarantine_manifest
```

If `/tmp` is mounted `noexec`, run tests with `TMPDIR=$PWD/target/tmp`.

---

## Built with

Rust nightly (pinned in `rust-toolchain.toml`), edition 2024, **`fastwalk`** (workspace crate — the parallel walker; io_uring on
Linux, getattrlistbulk on macOS, fstatat on BSD, FindFirstFileExW on Windows),
`rayon` 1.10 (worker pool), `crossterm` 0.27 (the custom picker, explorer,
modal — full-row highlight, alt-screen, raw mode), `indicatif` 0.17
(multi-progress bars), `dialoguer` 0.11 (the one remaining `Confirm`/`Select`
prompt — restore-conflict resolution), `console` 0.15 (ANSI-aware text width
+ truncation), `owo-colors` 4.1 (colours), `humansize` 2.1, `rusqlite`
(state DB), `serde` / `serde_json` / `toml` 0.8 (recipe parser),
`sysinfo` 0.30, `chrono` 0.4, `anyhow` / `thiserror`, `ctrlc` 3
(cooperative cancellation), `dirs` 5.0, `clap` 4.5 + `clap_complete`.
The desktop app: `slint` 1.18 (winit, femtovg on wgpu, software renderer, AccessKit),
`image` (photo thumbnails), `sys-locale`.

Platform-specific: `io-uring` + `libc` (fastwalk, Unix), `rustix` (safe
`statvfs` / `getrlimit` / `kill(pid, 0)` in the app), `windows-sys` (Windows). All pure-Rust at the crate level — no system C deps to install.
