//! Public [`walk`] entry point and runtime fastpath selection.
//!
//! `walk` examines the current target and the user's [`WalkOptions`],
//! probes the platform fastpath if relevant, and dispatches to the
//! best available walker. Falls back to a generic `std::fs`-based
//! walker when the platform fastpath is unavailable.
//!
//! The probes are cached for the process lifetime: a kernel that
//! claims to support io_uring but rejects the first submission gets
//! recorded once and never tried again.

use std::path::Path;

use crate::{ignore::IgnoreList, sink::WalkSink};

/// Options that govern a single [`walk`] invocation.
///
/// `IgnoreList` is borrowed rather than owned so callers can share
/// one across many walks without cloning the path vector.
#[derive(Debug, Default)]
pub struct WalkOptions<'a> {
    /// Directories to skip (consulted before recursion).
    pub ignore: Option<&'a IgnoreList>,
    /// io_uring queue depth on Linux. Ignored on other targets.
    /// Default `256` if `None`. Clamped to `[8, 1024]` and rounded
    /// up to the next power of two by the underlying batcher.
    pub iouring_queue_depth: Option<u32>,
    /// Force the generic fallback walker even if the platform
    /// fastpath is available. Primarily useful for tests.
    pub force_fallback: bool,
}

/// Walk the tree rooted at `root`, driving `sink` for every directory
/// entered and every regular file discovered.
///
/// Errors do not abort the walk: each syscall failure is reported via
/// [`WalkSink::on_error`] and the walker continues. A walk stops
/// promptly once [`WalkSink::cancelled`] returns `true`.
pub fn walk<S: WalkSink>(root: &Path, sink: &S, opts: &WalkOptions<'_>) {
    if opts.force_fallback {
        crate::fallback::walk(root, sink, opts);
        return;
    }

    // glibc Linux: io_uring + getdents64 fastpath. (libc::statx + the
    // STATX_* constants are gated to target_env = "gnu" by the libc
    // crate, so musl/uclibc fall through to the bsd module below.)
    #[cfg(all(target_os = "linux", target_env = "gnu"))]
    {
        if crate::linux::is_supported() {
            crate::linux::walk(root, sink, opts);
            return;
        }
    }

    #[cfg(target_os = "macos")]
    {
        if crate::macos::is_supported() {
            crate::macos::walk(root, sink, opts);
            return;
        }
    }

    #[cfg(target_os = "windows")]
    {
        if crate::windows::is_supported() {
            crate::windows::walk(root, sink, opts);
            return;
        }
    }

    // Everything else Unix-shaped: musl Linux, FreeBSD, NetBSD, etc.
    #[cfg(all(unix, not(any(target_os = "macos", all(target_os = "linux", target_env = "gnu"))),))]
    {
        crate::bsd::walk(root, sink, opts);
        return;
    }

    #[allow(unreachable_code)]
    crate::fallback::walk(root, sink, opts);
}
