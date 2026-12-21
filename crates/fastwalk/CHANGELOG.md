# Changelog

All notable changes to fastwalk will be documented in this file.

The format is based on [Keep a Changelog](https://keepachangelog.com/en/1.1.0/)
and this project adheres to [Semantic Versioning](https://semver.org/spec/v2.0.0.html).

## [Unreleased]

### Fixed
- Linux: `FileMeta::len` is the file's logical length (`stx_size`); it was always `0`, so a
  consumer could not tell a sparse file from an empty one.
- Linux: `FileMeta::dev` is the device number `stat` reports (`st_dev`); it used its own
  encoding, so it never matched `std`'s `MetadataExt::dev` and a consumer comparing the two
  took every file for another drive's.
- io_uring: an `io_uring_enter` error no longer leaves `statx` ops in flight against
  buffers the next batch reuses. `EINTR` (and, bounded, `EAGAIN`/`EBUSY`) are retried;
  on any other error the buffers are kept alive and the ring is replaced.
- The fallback walker reports allocated size (`st_blocks × 512`) on Unix, as
  `FileMeta::size` documents and the native walkers do; it reported the logical size.
- MSRV is 1.88 (the code uses let-chains); it said 1.87.

### Changed
- `unsafe_code` is denied crate-wide and allowed per function; every `unsafe` block
  has a `// SAFETY:` comment and is listed in UNSAFE.md. Directory descriptors are
  `File`/`OwnedFd`/`BorrowedFd`, opened through `std::fs`.
- The `bsd` (fstatat) walker is built on every Unix, so it can be tested on Linux and
  macOS too; `walk()` still only picks it where there is no batched fastpath.
- Removed the unused `jwalk` dependency; the fallback walker uses `std::fs`.

### Added
- Property test comparing every native walker with the fallback walker on random trees.

## [0.1.0] - 2026-05-23

Initial public release.

### Added
- Cross-platform `walk()` entry point with platform fastpaths:
  - Linux (glibc) via io_uring + `getdents64(2)`
  - macOS via `getattrlistbulk(2)`
  - Windows via `FindFirstFileExW` with `LARGE_FETCH`
- Generic Unix fastpath via `opendir + fstatat` for musl / *BSD.
- Fallback walker built on `jwalk` for unsupported targets.
- `WalkSink` trait (object-safe, `Send + Sync`) for event-driven
  consumption: per-directory enter/exit, per-file metadata,
  per-error reporting, cooperative cancellation.
- `IgnoreList` with prefix-path and basename-name skip modes.
- `WalkError` taxonomy: `PermissionDenied`, `NotFound`, `Io`, `Os`.
- `FileMeta` with size, mtime, atime, nlink, inode, dev — enough
  to compute hardlink-aware totals downstream.

[Unreleased]: https://github.com/amazynk/spacebooster/commits/main/crates/fastwalk
[0.1.0]: https://github.com/amazynk/spacebooster/tree/v0.1.0/crates/fastwalk
