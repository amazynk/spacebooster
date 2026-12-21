//! Generic fallback walker built on `std::fs`, with no `unsafe`.
//!
//! Used when the platform fastpath is unavailable (older kernels
//! without io_uring; macOS without `getattrlistbulk`; exotic Unixes;
//! or `WalkOptions::force_fallback`). It enumerates with
//! `fs::read_dir` and uses each entry's metadata to populate
//! [`FileMeta`]. It is also the reference the native walkers are
//! property-tested against (`tests/walkers_agree.rs`).
//!
//! This is the slow path. The platform fastpaths typically beat it by
//! 2–5× on real directory trees because they batch syscalls and skip
//! the per-file metadata round-trip. The fallback exists to guarantee
//! correctness on every target the crate compiles for.

use std::{
    path::Path,
    sync::atomic::{AtomicU64, Ordering},
};

use crate::{
    dispatch::WalkOptions,
    error::WalkError,
    sink::{DirAction, FileMeta, WalkSink},
};

/// Walk `root` driving `sink`, using `std::fs::read_dir` for
/// enumeration and the entries' metadata for stats.
pub fn walk<S: WalkSink>(root: &Path, sink: &S, opts: &WalkOptions<'_>) {
    let next_id = AtomicU64::new(1);
    let ignore = opts.ignore;

    if sink.cancelled() {
        return;
    }

    // Emit the root directory enter before descending.
    if sink.on_dir_enter(0, 0, b"") == DirAction::Skip {
        return;
    }

    // Depth-first and single-threaded: the fallback's
    // primary goal is correctness on platforms without a fastpath,
    // not maximum speed.
    let mut stack: Vec<(u64, std::path::PathBuf)> = vec![(0, root.to_path_buf())];

    while let Some((dir_id, dir)) = stack.pop() {
        if sink.cancelled() {
            return;
        }

        let read = match std::fs::read_dir(&dir) {
            Ok(rd) => rd,
            Err(e) => {
                let path = dir;
                sink.on_error(match e.raw_os_error() {
                    #[cfg(unix)]
                    Some(errno) => WalkError::from_errno(errno, path),
                    #[cfg(windows)]
                    Some(code) => WalkError::from_win32(code as u32, path),
                    #[cfg(not(any(unix, windows)))]
                    Some(_) => WalkError::Io { path, source: e },
                    None => WalkError::Io { path, source: e },
                });
                sink.on_dir_exit(dir_id);
                continue;
            }
        };

        for entry in read.flatten() {
            let name = entry.file_name();
            let name_bytes = os_str_bytes(&name);
            let path = entry.path();

            let Ok(meta) = entry.metadata() else {
                sink.on_error(WalkError::Io { path, source: std::io::Error::other("stat failed") });
                continue;
            };

            if meta.is_dir() {
                if let Some(ig) = ignore
                    && ig.is_skipped(&path)
                {
                    continue;
                }
                let id = next_id.fetch_add(1, Ordering::Relaxed);
                match sink.on_dir_enter(id, dir_id, &name_bytes) {
                    DirAction::Recurse => stack.push((id, path)),
                    DirAction::Skip => {}
                }
            } else if meta.is_file() {
                let (nlink, inode, dev) = file_id_fields(&meta);
                let fm = FileMeta {
                    size: allocated_size(&meta),
                    len: meta.len(),
                    mtime: epoch_secs(meta.modified().ok()),
                    atime: epoch_secs(meta.accessed().ok()),
                    is_file: true,
                    nlink,
                    inode,
                    dev,
                };
                sink.on_file(dir_id, &name_bytes, fm);
            }
        }
        sink.on_dir_exit(dir_id);
    }
}

/// [`FileMeta::size`] is the on-disk allocated size where the platform
/// reports block counts, as the native walkers do (`st_blocks * 512`).
#[cfg(unix)]
fn allocated_size(meta: &std::fs::Metadata) -> u64 {
    use std::os::unix::fs::MetadataExt;
    meta.blocks() * 512
}

/// Windows reports no block count here; the native walker uses the
/// logical size too.
#[cfg(not(unix))]
fn allocated_size(meta: &std::fs::Metadata) -> u64 {
    meta.len()
}

fn epoch_secs(t: Option<std::time::SystemTime>) -> u64 {
    t.and_then(|st| st.duration_since(std::time::UNIX_EPOCH).ok()).map_or(0, |d| d.as_secs())
}

/// Extract `(nlink, inode, dev)` from `Metadata`. On Unix we get them
/// straight from the stat result; on Windows the std lib doesn't
/// surface an equivalent without an extra syscall, so we return
/// zeros (consumers should fall back to "skip dedupe").
#[cfg(unix)]
fn file_id_fields(meta: &std::fs::Metadata) -> (u64, u64, u64) {
    use std::os::unix::fs::MetadataExt;
    (meta.nlink(), meta.ino(), meta.dev())
}

#[cfg(not(unix))]
const fn file_id_fields(_meta: &std::fs::Metadata) -> (u64, u64, u64) {
    (0, 0, 0)
}

#[cfg(unix)]
fn os_str_bytes(s: &std::ffi::OsStr) -> Vec<u8> {
    use std::os::unix::ffi::OsStrExt;
    s.as_bytes().to_vec()
}

#[cfg(windows)]
fn os_str_bytes(s: &std::ffi::OsStr) -> Vec<u8> {
    s.to_string_lossy().into_owned().into_bytes()
}

#[cfg(not(any(unix, windows)))]
fn os_str_bytes(s: &std::ffi::OsStr) -> Vec<u8> {
    s.to_string_lossy().into_owned().into_bytes()
}
