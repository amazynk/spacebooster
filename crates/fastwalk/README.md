# fastwalk

[![Crates.io](https://img.shields.io/crates/v/fastwalk.svg)](https://crates.io/crates/fastwalk)
[![Docs.rs](https://docs.rs/fastwalk/badge.svg)](https://docs.rs/fastwalk)
[![License](https://img.shields.io/badge/license-MIT%20OR%20Apache--2.0-blue.svg)](#license)

A cross-platform filesystem walker for Rust that uses the fastest
metadata-batching syscall each operating system provides — not just
`readdir + stat` in a loop.

- **Linux (glibc)**: raw `getdents64(2)` for directory enumeration +
  `io_uring`-batched `statx(2)` for file metadata. Submissions span
  the whole tree, not one directory at a time, so the queue stays
  saturated even on shallow trees.
- **macOS**: `getattrlistbulk(2)` — one syscall returns names, sizes,
  timestamps, and types for many entries packed in a single buffer.
- **Windows**: `FindFirstFileExW` with `FindExInfoBasic` +
  `FIND_FIRST_EX_LARGE_FETCH`, which returns size and timestamps with
  the readdir, skipping the per-file `CreateFile` +
  `GetFileInformationByHandle` round-trip that `std::fs::metadata`
  performs.
- **Musl Linux / FreeBSD / NetBSD / other Unixes**: `opendir` /
  `readdir` + `fstatat(2)` anchored at the parent dirfd. Faster than
  `walkdir + std::fs::metadata` because no per-file `open` syscall.
- **Fallback**: a `std::fs`-based generic walker (no `unsafe`) for any target where
  the platform fastpath isn't available, or has been probed at
  runtime and refused (e.g. an old kernel without io_uring support).

## Quickstart

```rust
use std::path::Path;
use std::sync::atomic::{AtomicU64, Ordering};
use fastwalk::{DirAction, FileMeta, WalkError, WalkSink, walk};

struct CountingSink {
    files: AtomicU64,
    bytes: AtomicU64,
}

impl WalkSink for CountingSink {
    fn on_dir_enter(&self, _id: u64, _parent: u64, _name: &[u8]) -> DirAction {
        DirAction::Recurse
    }
    fn on_file(&self, _parent: u64, _name: &[u8], meta: FileMeta) {
        self.files.fetch_add(1, Ordering::Relaxed);
        self.bytes.fetch_add(meta.size, Ordering::Relaxed);
    }
    fn on_error(&self, _err: WalkError) {}
    fn cancelled(&self) -> bool { false }
}

let sink = CountingSink {
    files: AtomicU64::new(0),
    bytes: AtomicU64::new(0),
};
walk(Path::new("/usr/share"), &sink, &Default::default());
println!(
    "{} files, {} bytes",
    sink.files.load(Ordering::Relaxed),
    sink.bytes.load(Ordering::Relaxed),
);
```

## Design

The crate exposes a single `WalkSink` trait. Consumers implement it
to collect whatever shape of data they need — total size aggregation,
per-file records into a database, age histograms, etc. The walker
drives the trait without allocating per-file `String` or `PathBuf`:
names arrive as `&[u8]` slices borrowed from kernel buffers or
walker-controlled arenas.

```rust
pub trait WalkSink: Send + Sync {
    fn on_dir_enter(&self, dir_id: u64, parent_id: u64, name: &[u8]) -> DirAction;
    fn on_file(&self, parent_id: u64, name: &[u8], meta: FileMeta);
    fn on_dir_exit(&self, dir_id: u64) {}
    fn on_error(&self, err: WalkError);
    fn cancelled(&self) -> bool;
}
```

Directory IDs are assigned monotonically by the walker. The root has
id `0`. The same sink is shared across all rayon worker threads, so
implementations must be `Send + Sync` and internally synchronise their
state (typically via atomics, per-thread sharding, or a `Mutex`).

### Why bytes, not `&Path` / `&OsStr`?

Unix paths are byte streams; Windows paths are UTF-16 wide strings.
`&[u8]` is the lowest common denominator that round-trips through
Unix syscalls without paying a UTF-8 validation cost in the hot
loop. On Windows the platform adapter performs UTF-16 → UTF-8
conversion once at the syscall boundary, so sinks see consistent
bytes regardless of OS.

### Ignore lists

```rust
use fastwalk::{IgnoreList, WalkOptions};

// Skip a specific subtree by absolute path, plus every directory
// named `node_modules`, `.git`, or `target` anywhere in the tree.
let ignore = IgnoreList::from_paths(["/var/cache"])
    .with_names(["node_modules", ".git", "target"]);

let opts = WalkOptions {
    ignore: Some(&ignore),
    ..Default::default()
};
```

The walker consults `IgnoreList` once per directory (never per file).

## Errors

Walks do not abort on syscall errors. Each failure is dispatched to
`WalkSink::on_error`, classified into a handful of variants
(`PermissionDenied`, `NotFound`, `Io`, `Os`). Sinks that need
fail-fast behaviour latch their own flag and consult it from
`WalkSink::cancelled`.

## Cancellation

The walker calls `cancelled` at least once per directory and stops
promptly when it returns `true`. Already in-flight stat batches may
complete before the walk actually returns.

## When to use fastwalk

- You walk *large* trees (millions of files, or many GiB) and the
  syscall overhead from `walkdir + std::fs::metadata` matters.
- You need `(size, mtime, atime, nlink, inode, dev)` for every file,
  not just paths. Most "fast walker" crates skip metadata.
- You want hardlink-aware totals: `FileMeta::nlink` and
  `(dev, inode)` let consumers dedupe overlapfs / pnpm / rsnapshot
  hardlinks.

## When not to

- You only need paths, not metadata. `walkdir`, `ignore::Walk`, or
  `jwalk` are simpler.
- You need `.gitignore` semantics out of the box. Use the
  [`ignore`](https://crates.io/crates/ignore) crate.

## Platform support

| Target                            | Fastpath                          | Status |
|-----------------------------------|-----------------------------------|--------|
| Linux glibc (x86_64, aarch64)     | io_uring + getdents64             | tested |
| Linux musl                        | fstatat (via `bsd` module)        | tested |
| macOS (x86_64, aarch64)           | getattrlistbulk                   | tested |
| Windows (x86_64)                  | FindFirstFileExW LARGE_FETCH      | tested |
| FreeBSD / NetBSD / OpenBSD        | fstatat (via `bsd` module)        | best-effort |
| anything else                     | std::fs fallback                  | best-effort |

## MSRV

Rust **1.88** or later (let-chains). The MSRV will only be bumped in a minor
version (`0.x → 0.x+1`), never in a patch release.

## Safety

The syscall wrappers are `unsafe`; everything else is safe Rust.
[UNSAFE.md](UNSAFE.md) lists every `unsafe` block and why it is sound,
and `tests/walkers_agree.rs` property-tests each native walker against
the safe fallback walker on random trees.

## Status

Pre-1.0. The `WalkSink` trait shape is stable in spirit but may gain
default methods or fields on `FileMeta` in minor versions; we'll
treat any breaking change as a minor version bump and document it in
the changelog.

## License

Licensed under either of

- Apache License, Version 2.0 ([LICENSE-APACHE](LICENSE-APACHE) or
  <https://www.apache.org/licenses/LICENSE-2.0>)
- MIT license ([LICENSE-MIT](LICENSE-MIT) or
  <https://opensource.org/licenses/MIT>)

at your option.

### Contribution

Unless you explicitly state otherwise, any contribution intentionally
submitted for inclusion in the work by you, as defined in the
Apache-2.0 license, shall be dual-licensed as above, without any
additional terms or conditions.
