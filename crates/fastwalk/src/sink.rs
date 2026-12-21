//! The [`WalkSink`] trait and its associated types.
//!
//! A sink is the consumer of a walk. It receives one callback per
//! directory entered and one per regular file discovered, plus error
//! and cancellation hooks. The walker never allocates per-entry
//! `String` or `PathBuf`: names arrive as `&[u8]` borrowed from
//! kernel buffers or owned arena slices that the walker controls.
//!
//! ## Why `&[u8]` rather than `&Path` or `&OsStr`
//!
//! Filesystems are byte streams on Unix (paths are not required to be
//! UTF-8) and wide-character on Windows. `&[u8]` is the lowest common
//! denominator that round-trips through Unix syscalls without paying a
//! UTF-8 validation cost in the hot loop. On Windows the platform
//! adapter performs UTF-16 → UTF-8 conversion once at the syscall
//! boundary so sinks see consistent bytes regardless of OS.
//!
//! ## Why `&self`, not `&mut self`
//!
//! The walker runs across many rayon worker threads. A single sink is
//! shared by all of them. Methods take `&self` so the trait stays
//! ergonomic — implementations use interior mutability (atomics,
//! per-thread sharding, or a `Mutex` if necessary) to manage state.

use crate::error::WalkError;

/// What the walker should do after the sink has observed a directory.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum DirAction {
    /// Descend into the directory's children.
    Recurse,
    /// Skip the directory entirely — do not list or stat its children.
    Skip,
}

/// Per-file metadata captured by the walker at no extra syscall cost.
///
/// Sizes and times reflect what the platform's batched syscall
/// returned. On Linux this is `statx` with `STATX_BLOCKS | STATX_MTIME
/// | STATX_ATIME`; on macOS the corresponding `getattrlistbulk`
/// attributes; on Windows the fields of `WIN32_FIND_DATAW`.
#[derive(Debug, Clone, Copy, Default)]
pub struct FileMeta {
    /// On-disk allocated size in bytes. Honest for sparse files on
    /// platforms that report block counts.
    pub size: u64,
    /// Logical length in bytes, where the platform's call returned it (`0` otherwise).
    pub len: u64,
    /// Last modification time as a Unix epoch in seconds. `0` if the
    /// platform did not return it.
    pub mtime: u64,
    /// Last access time as a Unix epoch in seconds. `0` if the
    /// platform did not return it.
    pub atime: u64,
    /// `true` if the entry is a regular file (not symlink, socket,
    /// fifo, device, or directory).
    pub is_file: bool,
    /// Hardlink count. `1` means a unique inode; `> 1` means
    /// consumers should dedupe by `(dev, inode)` before summing
    /// `size` — hardlinked files (Docker overlay layers, rsnapshot
    /// backups, pnpm stores) otherwise inflate totals N-fold.
    pub nlink: u64,
    /// Inode number. Pairs with `dev` to identify a unique file.
    /// `0` when the platform didn't return it (treat as "skip
    /// dedupe" — we'd rather slightly overcount than collide on
    /// zero).
    pub inode: u64,
    /// Device id, as `stat` reports it (`st_dev`), so `(dev, inode)` uniquely
    /// names a file across mounts. `0` when unavailable.
    pub dev: u64,
}

/// Receiver of walker events.
///
/// All methods take `&self` so a single sink instance can be shared
/// across rayon worker threads without external locking. The walker
/// guarantees that:
///
/// * `on_dir_enter` is called exactly once per visited directory,
///   *before* any of its files are reported and before any of its
///   children are entered.
/// * `on_file` is called exactly once per regular file discovered.
/// * `on_error` may be called from any worker at any time when a
///   syscall fails. The walker continues past errors — sinks that
///   need to abort on error should set their own flag and have
///   [`cancelled`](Self::cancelled) consult it.
/// * The walker calls [`cancelled`](Self::cancelled) frequently (at
///   least once per directory) and stops promptly when it returns
///   `true`. Already in-flight work may complete before the walk
///   actually returns.
pub trait WalkSink: Send + Sync {
    /// Called when the walker enters a directory.
    ///
    /// `dir_id` is a unique monotonically-assigned identifier for this
    /// directory; the root passed to [`walk`](crate::walk) has id `0`.
    /// `parent_id` is the id of the directory above; for the root
    /// `parent_id == dir_id == 0`. `name` is the leaf component of
    /// the path; for the root it is an empty slice.
    ///
    /// Return [`DirAction::Skip`] to tell the walker not to descend.
    fn on_dir_enter(&self, dir_id: u64, parent_id: u64, name: &[u8]) -> DirAction;

    /// Called for every regular file in a visited directory.
    ///
    /// `parent_id` matches the `dir_id` passed to a prior call to
    /// [`on_dir_enter`](Self::on_dir_enter). `name` is the leaf
    /// filename.
    fn on_file(&self, parent_id: u64, name: &[u8], meta: FileMeta);

    /// Called once per visited directory, *after* all of its direct
    /// files have been reported via [`on_file`](Self::on_file). Child
    /// directories may still be in flight on other workers when this
    /// fires — `on_dir_exit` signals only the completion of this
    /// directory's own enumeration and stat batch, not the whole
    /// subtree.
    ///
    /// **Cancellation note:** if the walk is cancelled before a
    /// directory's processing has started, [`on_dir_enter`](Self::on_dir_enter)
    /// may have fired without a matching `on_dir_exit`. Sinks that
    /// need strict pairing should check
    /// [`cancelled`](Self::cancelled) when consuming the results.
    ///
    /// Default impl does nothing. Override if you need to flush
    /// per-directory accumulators into shared state at end-of-dir
    /// (saves per-file lock contention).
    fn on_dir_exit(&self, _dir_id: u64) {}

    /// Called when the walker encounters a syscall error. The walker
    /// continues past errors; sinks that need fail-fast behaviour
    /// should latch a flag and consult it from
    /// [`cancelled`](Self::cancelled).
    fn on_error(&self, err: WalkError);

    /// Polled frequently by the walker. Returning `true` causes the
    /// walk to wind down.
    fn cancelled(&self) -> bool;
}
