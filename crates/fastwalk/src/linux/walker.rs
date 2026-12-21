//! Linux walker. Drives [`WalkSink`] using `getdents64` enumeration
//! and io_uring batched `statx`.
//!
//! Two shapes here:
//!
//! * [`walk`] does a parallel, work-stealing depth-first walk via
//!   `rayon::scope`. Each directory becomes its own task; subdirs
//!   discovered during enumeration are immediately spawned so a
//!   lopsided subtree can't trap one worker. This is the primary
//!   entry point.
//!
//! * Inner: each task enumerates one directory's children with
//!   `getdents64`, classifies them into files vs. subdirs, fans the
//!   subdirs out to the scope, and stat's its own files via the
//!   thread-local io_uring ring in `queue_depth`-sized chunks.

use std::{
    fs::{File, OpenOptions},
    os::{
        fd::{AsFd, BorrowedFd},
        unix::{ffi::OsStrExt, fs::OpenOptionsExt},
    },
    path::{Path, PathBuf},
    sync::atomic::{AtomicU64, Ordering},
};

use super::{
    getdents::{self, GETDENTS_BUF_SIZE, dt},
    iouring,
    ringcache::with_thread_batcher,
};
use crate::{
    dispatch::WalkOptions,
    error::WalkError,
    sink::{DirAction, FileMeta, WalkSink},
};

/// Probe whether io_uring + statx work on this kernel. Cached
/// process-wide.
#[must_use]
pub fn is_supported() -> bool {
    static PROBED: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *PROBED.get_or_init(iouring::supported)
}

/// Walk `root`, driving `sink` for every directory and regular file.
pub fn walk<S: WalkSink>(root: &Path, sink: &S, opts: &WalkOptions<'_>) {
    if sink.cancelled() {
        return;
    }

    let queue_depth = opts.iouring_queue_depth.unwrap_or(256);
    let next_id = AtomicU64::new(1);
    // Shared error sink for paths we couldn't open. A Mutex<Vec> would
    // serialise workers; instead each task records its own errors
    // directly on the sink, which is `Send + Sync`.
    let ctx = Ctx { sink, ignore: opts.ignore, next_id: &next_id, queue_depth };

    if sink.on_dir_enter(0, 0, b"") == DirAction::Skip {
        return;
    }

    rayon::scope(|s| {
        spawn(s, &ctx, root.to_path_buf(), 0);
    });
}

/// Per-walk shared context handed to every rayon task. Holding it in
/// a single struct cuts the `spawn`/`process_dir` parameter list
/// down to something readable.
struct Ctx<'scope, S: WalkSink> {
    sink: &'scope S,
    ignore: Option<&'scope crate::ignore::IgnoreList>,
    next_id: &'scope AtomicU64,
    queue_depth: u32,
}

impl<S: WalkSink> Copy for Ctx<'_, S> {}
impl<S: WalkSink> Clone for Ctx<'_, S> {
    fn clone(&self) -> Self {
        *self
    }
}

fn spawn<'scope, S: WalkSink>(scope: &rayon::Scope<'scope>, ctx: &Ctx<'scope, S>, dir: PathBuf, dir_id: u64) {
    let ctx = *ctx;
    scope.spawn(move |sc| {
        if ctx.sink.cancelled() {
            return;
        }
        process_dir(sc, &ctx, dir, dir_id);
    });
}

/// Process exactly one directory: open, enumerate, fan subdirs out
/// to the scope, stat our own files via the thread-local ring,
/// then fire [`on_dir_exit`](WalkSink::on_dir_exit).
//
// Kept as a single function so the three phases (enumerate / fan-out /
// stat-batch) share `dirfd`, `files`, and `subdirs` directly. Splitting
// would require passing them around or hoisting into a struct, both of
// which obscure the hot loop without saving anything.
#[allow(clippy::too_many_lines)]
fn process_dir<'scope, S: WalkSink>(
    scope: &rayon::Scope<'scope>,
    ctx: &Ctx<'scope, S>,
    dir: PathBuf,
    dir_id: u64,
) {
    let Some(dir_file) = open_dir(&dir, ctx.sink) else {
        // Every entered folder is left again, even one that can't be read: sinks that add a
        // folder up once all of its parts are done would otherwise wait on it for ever.
        ctx.sink.on_dir_exit(dir_id);
        return;
    };
    // `dir_file` owns the fd and closes it on every exit path from this
    // function, after the stat batches below (which borrow it) are done.
    let dirfd = dir_file.as_fd();

    // Enumerate children into local Vecs first. Reading a directory
    // is inherently serial (kernel returns one ordered stream), so
    // we do that on the current worker before fanning out.
    let mut files: Vec<Vec<u8>> = Vec::new();
    let mut subdirs: Vec<(Vec<u8>, PathBuf)> = Vec::new();
    let mut buf = vec![0u8; GETDENTS_BUF_SIZE];

    loop {
        match getdents::read(dirfd, &mut buf) {
            Ok(Some(n)) => {
                for e in getdents::iter(&buf, n) {
                    match e.d_type {
                        dt::REG | dt::UNKNOWN => files.push(e.name.to_vec()),
                        dt::DIR => {
                            let mut sub = dir.clone();
                            sub.push(std::ffi::OsStr::from_bytes(e.name));
                            subdirs.push((e.name.to_vec(), sub));
                        }
                        _ => {
                            // Symlinks, sockets, fifos, devices —
                            // intentionally ignored.
                        }
                    }
                }
            }
            Ok(None) => break,
            Err(errno) => {
                ctx.sink.on_error(WalkError::from_errno(errno, dir.clone()));
                break;
            }
        }
    }

    // Fan subdirs out before stat'ing our files so other workers
    // start saturating their cores immediately.
    for (name, sub_path) in subdirs {
        if let Some(ig) = ctx.ignore
            && ig.is_skipped(&sub_path)
        {
            continue;
        }
        let id = ctx.next_id.fetch_add(1, Ordering::Relaxed);
        match ctx.sink.on_dir_enter(id, dir_id, &name) {
            DirAction::Recurse => spawn(scope, ctx, sub_path, id),
            DirAction::Skip => {}
        }
    }

    if !files.is_empty() {
        // Stat files in chunks of `queue_depth` so a million-file
        // directory doesn't try to hold an unbounded in-flight set.
        let qd = ctx.queue_depth as usize;
        // Wide-directory threshold. Below this, the cost of fanning
        // out to other workers (rayon scheduling + per-worker
        // thread-local ring touch) outweighs the parallelism win,
        // so we keep the proven sequential path. Above this — think
        // browser-profile mail folders, photo libraries, the BIG
        // `~/.thunderbird/INBOX.sbd` and `~/.cache/google-chrome`
        // dirs the slow-dir reporter surfaces — we split the file
        // list across rayon workers so one stuck thread can't hold
        // up the whole walk.
        let wide_threshold = qd * 2;
        if files.len() > wide_threshold {
            // Wide directory: shard the file list across rayon
            // workers via `par_chunks`. Each worker stats its slice
            // with its own thread-local ring. on_file is called
            // from multiple threads concurrently — sinks must be
            // Send + Sync (already required by the trait) and any
            // per-parent_id state must tolerate concurrent
            // contributions (`AggSink` uses atomics; `PerDirSink`
            // uses per-thread `LocalAgg` that flushes on dir_id
            // change, so multi-worker contributions cleanly
            // accumulate as separate aggregates that get summed at
            // `into_id_view` time).
            use rayon::prelude::*;
            let n_workers = rayon::current_num_threads().max(2);
            let chunk_size = files.len().div_ceil(n_workers).max(qd);
            files.par_chunks(chunk_size).for_each(|big_slice| {
                let _ = with_thread_batcher(ctx.queue_depth, |batcher| {
                    for slice in big_slice.chunks(qd) {
                        let refs: Vec<(BorrowedFd<'_>, &[u8])> =
                            slice.iter().map(|f| (dirfd, f.as_slice())).collect();
                        let results = batcher.statx_at_mixed(&refs);
                        for (i, r) in results.into_iter().enumerate() {
                            let Some(r) = r else { continue };
                            if !r.is_file {
                                continue;
                            }
                            let meta = FileMeta {
                                size: r.size,
                                len: r.len,
                                mtime: r.mtime,
                                atime: r.atime,
                                is_file: true,
                                nlink: r.nlink,
                                inode: r.inode,
                                dev: r.dev,
                            };
                            ctx.sink.on_file(dir_id, &slice[i], meta);
                        }
                    }
                });
            });
        } else {
            let ran = with_thread_batcher(ctx.queue_depth, |batcher| {
                for slice in files.chunks(qd) {
                    let refs: Vec<(BorrowedFd<'_>, &[u8])> =
                        slice.iter().map(|f| (dirfd, f.as_slice())).collect();
                    let results = batcher.statx_at_mixed(&refs);
                    for (i, r) in results.into_iter().enumerate() {
                        let Some(r) = r else { continue };
                        if !r.is_file {
                            continue;
                        }
                        let meta = FileMeta {
                            size: r.size,
                            len: r.len,
                            mtime: r.mtime,
                            atime: r.atime,
                            is_file: true,
                            nlink: r.nlink,
                            inode: r.inode,
                            dev: r.dev,
                        };
                        ctx.sink.on_file(dir_id, &slice[i], meta);
                    }
                }
            });

            if ran.is_none() {
                ctx.sink.on_error(WalkError::Io {
                    path: dir,
                    source: std::io::Error::other("io_uring unavailable on this thread"),
                });
            }
        }
    }

    ctx.sink.on_dir_exit(dir_id);
}

/// Open `dir` as `O_RDONLY | O_DIRECTORY | O_CLOEXEC` (std adds
/// `O_CLOEXEC`). Returns the open directory or `None` on any error (after
/// reporting through the sink).
fn open_dir<S: WalkSink>(dir: &Path, sink: &S) -> Option<File> {
    match OpenOptions::new().read(true).custom_flags(libc::O_DIRECTORY).open(dir) {
        Ok(file) => Some(file),
        Err(source) => {
            let path = dir.to_path_buf();
            sink.on_error(source.raw_os_error().map_or_else(
                || WalkError::Io { path: path.clone(), source },
                |errno| WalkError::from_errno(errno, path.clone()),
            ));
            None
        }
    }
}
