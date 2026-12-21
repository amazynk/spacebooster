<div align="center">

<img src="packaging/linux/com.amazynk.Spacebooster.svg" alt="" width="112" height="112">

<h1>Spacebooster</h1>

<p>
  A free, open-source disk cleaner for macOS and Linux.
  <br>
  It finds what fills your drive, says in plain words what each thing is,
  <br>
  and keeps what you clean for 30 days so one Undo brings it back.
</p>

<p>
  <a href="https://github.com/amazynk/spacebooster/releases/latest">Download</a> ·
  <a href="#build-from-source">Build from source</a> ·
  <a href="#command-line">Command line</a> ·
  <a href="docs/command-line.md">Full reference</a> ·
  <a href="https://amazynk.com/spacebooster/">Website</a> ·
  <a href="https://amazynk.com/discord/?source=spacebooster">Discord</a>
</p>

</div>

![Spacebooster's start screen: "Clear the junk, keep your stuff", a Start scan button, and the free space on the drive.](docs/screenshots/home.webp)

## Install

Get the [latest release](https://github.com/amazynk/spacebooster/releases/latest):

- **macOS 11 or newer:** the `.dmg`, for Apple silicon and Intel Macs. Open it
  and drag Spacebooster to Applications.

- **Linux (x86-64, glibc 2.35 or newer):** the `.AppImage`, the `.deb` for
  Debian and Ubuntu, or the `.tar.gz` to unpack into `~/.local`.

`SHA256SUMS` in the release lists the checksum of each file.

## What it does

A full drive is mostly things your computer and apps made by themselves and can
make again: caches, logs, old installers, build folders, downloaded models.
Spacebooster finds those and picks only what is safe to remove.

- **Your own files are never picked for you.** Photos, videos, documents,
  music, duplicates and phone backups are listed so you can see where the
  space went. Nothing there is ticked until you tick it.
- **Every item explains itself.** What it is, whether it is safe to remove and
  what happens when it goes.
- **Cleaning moves, it doesn't delete.** Cleaned items go to a quarantine
  folder (the app calls it the Safety net) and stay there for 30 days by
  default. Undo puts a whole cleanup back where it was.
- **It knows where your apps hide space.** Tell it what you use the computer
  for (photos, video, games, music, AI models, coding) and it also looks in
  the places those apps keep previews, caches and builds.
- **It works offline.** No account and no usage tracking, and the program has
  no code that sends anything over the network.

![The Photos goal: Lightroom previews and RAW+JPEG pairs, with sizes and when each was last changed.](docs/screenshots/photos.webp)

The desktop app also has a duplicate finder with previews, a list of your
largest files, a Space map (a treemap of any folder or drive that you can
steer with the keyboard) and optional reminders when a drive is almost full.
It works with a screen reader. The app is in English, German, Spanish, French
and Dutch; the translations are machine-assisted and waiting for review by
native speakers.

## Build from source

You need [rustup](https://rustup.rs/). The repository pins its own nightly
toolchain in `rust-toolchain.toml`, and rustup installs it on the first build.
On Debian or Ubuntu, install `libasound2-dev` first.

```bash
git clone https://github.com/amazynk/spacebooster
cd spacebooster
cargo build --locked
./target/debug/spacebooster app
```

That is a debug build, which compiles quickly and is fine for trying the app.
Add `--release` for an optimised binary in `target/release/`. For the terminal
tool alone, without the desktop app's dependencies:

```bash
cargo build --locked -p spacebooster-cli --no-default-features --features cli
```

The app and the command line are one program. Started from a desktop icon it
opens the window; started in a terminal it runs the command you give it.

### Try it without touching your files

The demo draws the real interface on a made-up computer. It reads nothing from
your home folder and can save a picture of every screen:

```bash
SPACEBOOSTER_DEMO_SNAPSHOT=/tmp/shots cargo run --locked -p spacebooster-ui --example demo
```

## Command line

Every command lists what it would do before it changes anything.

```bash
spacebooster goals                 # what you could clean, by area, biggest win first
spacebooster clean                 # the names of the goals
spacebooster clean builds          # one goal as a list; nothing changes
spacebooster clean builds --yes    # move the ticked items to quarantine
spacebooster undo                  # bring the last cleanup back
```

`spacebooster find` is the everyday search in plain-language groups
(Downloads, Trash, app caches, system leftovers, apps you don't use, large
files, duplicates). Add `--developer` for the developer catalogue, `--json`
for machine-readable output and `--clean` to quarantine the ticked items.

The goals:

| Area | Goals |
| --- | --- |
| Files | `downloads` `trash` `large` `duplicates` `screenshots` `backups` `cloud` |
| Apps | `apps` `leftovers` |
| System | `caches` `system` |
| Developer | `simulators` `emulators` `builds` `packages` `toolchains` `developer` |
| Games, media and AI | `games` `video` `photos` `music` `models` |
| Virtual machines | `containers` `vms` |

Other commands:

| Command | What it does |
| --- | --- |
| `spacebooster scan` | The full developer scan with an interactive picker |
| `spacebooster tui` | A full-screen text interface for the same scan |
| `spacebooster move` | Move files to another drive, check every copy, and keep the original in quarantine |
| `spacebooster quarantine` | List what is held, restore items or delete them for good |
| `spacebooster status` | One line for a shell prompt, with no scan |
| `spacebooster predict` | When the drive will fill at the current rate |
| `spacebooster doctor` | Check the state database, the quarantine folder and the configuration |
| `spacebooster completions` | Shell completions for bash, zsh, fish, PowerShell and elvish |

`spacebooster --help` lists the rest. The
[full reference](docs/command-line.md) covers every flag, the scan catalogue,
project recipes (`.spacebooster.toml`) and how quarantine works.

![The Coding goal: project build folders that haven't been used for months, with the size of each.](docs/screenshots/builds.webp)

## How cleaning stays safe

- Only items that are safe, undoable and not personal start ticked.
- Cleaning moves each item into `~/.spacebooster/quarantine/` and records where
  it came from. The item is out of your folders at once. The disk space comes
  back when quarantine lets it go: after 30 days, when quarantine grows past
  50 GB, or when you delete it there yourself. Both limits can be changed in
  Settings or in `~/.spacebooster/config.toml`.
- An item on a different drive from quarantine can't be moved there without
  copying it. The app sends it to the system Trash instead. The command line
  says so and deletes it directly.
- Cleanups that run a tool, such as `cargo clean`, skip quarantine and can't
  be undone.
- Some things only the operating system can remove, such as package caches or
  the system Trash. Those can't be undone, so they are never ticked and need
  an explicit confirmation.
- Clearing duplicates never removes the last copy.

## Privacy and support

Spacebooster runs on your computer and keeps its history in a local database
under `~/.spacebooster/`. It has no accounts and no telemetry.

For help, email [help@amazynk.com](mailto:help@amazynk.com) or join the
[Discord](https://amazynk.com/discord/?source=spacebooster). Leave personal
file names and paths out of public posts.

## Project layout

| Path | What is in it |
| --- | --- |
| `crates/spacebooster-core` | The engine: catalogue, scanning, sizing, quarantine, history |
| `crates/spacebooster-cli` | The `spacebooster` command and its terminal interfaces |
| `crates/spacebooster-ui`, `crates/spacebooster-ui-markup` | The desktop app, written with [Slint](https://slint.dev/), and its translations |
| `crates/fastwalk` | The parallel directory walker |
| `crates/spacebooster-testkit` | Made-up home folders for tests and the demo |
| `packaging/` | Scripts for the macOS, Linux and Windows packages |
| `patches/` | A vendored renderer with local fixes, described in `patches/README.md` |

Checks, as CI runs them on Linux, macOS and Windows:

```bash
cargo fmt --all --check
cargo clippy --workspace --all-targets --all-features -- -D warnings
cargo test --workspace
```

## Project links

[Changelog](CHANGELOG.md) · [Contributing](CONTRIBUTING.md) ·
[Reporting a security issue](SECURITY.md) · [Code of conduct](CODE_OF_CONDUCT.md)

## Licence

Made by [amazynk](https://amazynk.com/), the team behind
[Zynk](https://zynk.it/), and released under the [MIT License](LICENSE).
Slint is used under its Royalty-free Desktop licence; the attribution is in
Settings → About.
