//! macOS walker. Drives [`WalkSink`] via `getattrlistbulk(2)`.
//!
//! Work-stealing parallel: each directory is its own `rayon::scope`
//! task. When a task enumerates a directory it fans children out
//! immediately so a lopsided subtree (Downloads, photo libraries)
//! can't trap one worker.

use std::{
    fs::{File, OpenOptions},
    os::{
        fd::AsFd,
        unix::{ffi::OsStrExt, fs::OpenOptionsExt},
    },
    path::{Path, PathBuf},
    sync::atomic::{AtomicU64, Ordering},
};

use super::{
    getattrlistbulk::{self, BULK_BUF_SIZE},
    parser,
};
use crate::{
    dispatch::WalkOptions,
    error::WalkError,
    sink::{DirAction, FileMeta, WalkSink},
};

/// Probe whether `getattrlistbulk` is usable on this macOS build.
/// Cheap one-shot — opens `/` and asks for zero attributes.
#[must_use]
pub fn is_supported() -> bool {
    static PROBED: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *PROBED.get_or_init(|| open_dir(Path::new("/")).is_ok())
}

/// Walk `root`, driving `sink`.
pub fn walk<S: WalkSink>(root: &Path, sink: &S, opts: &WalkOptions<'_>) {
    if sink.cancelled() {
        return;
    }

    let next_id = AtomicU64::new(1);
    let ctx = Ctx { sink, ignore: opts.ignore, next_id: &next_id };

    if sink.on_dir_enter(0, 0, b"") == DirAction::Skip {
        return;
    }

    rayon::scope(|s| {
        spawn(s, &ctx, root.to_path_buf(), 0);
    });
}

struct Ctx<'scope, S: WalkSink> {
    sink: &'scope S,
    ignore: Option<&'scope crate::ignore::IgnoreList>,
    next_id: &'scope AtomicU64,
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

fn process_dir<'scope, S: WalkSink>(
    scope: &rayon::Scope<'scope>,
    ctx: &Ctx<'scope, S>,
    dir: PathBuf,
    dir_id: u64,
) {
    let dir_file = match open_dir(&dir) {
        Ok(file) => file,
        Err(e) => {
            // open failed — report and return.
            let errno = e.raw_os_error().unwrap_or(0);
            ctx.sink.on_error(WalkError::from_errno(errno, dir));
            ctx.sink.on_dir_exit(dir_id);
            return;
        }
    };
    // Closed when `dir_file` drops at the end of this function.
    let fd = dir_file.as_fd();

    let mut attrs = getattrlistbulk::default_attrlist();
    let mut buf = vec![0u8; BULK_BUF_SIZE];

    loop {
        match getattrlistbulk::call(fd, &mut attrs, &mut buf) {
            Ok(Some(n)) => {
                for e in parser::iter(&buf, n) {
                    if e.name == b"." || e.name == b".." {
                        continue;
                    }
                    if e.is_dir {
                        let mut sub = dir.clone();
                        sub.push(std::ffi::OsStr::from_bytes(e.name));
                        if let Some(ig) = ctx.ignore
                            && ig.is_skipped(&sub)
                        {
                            continue;
                        }
                        let id = ctx.next_id.fetch_add(1, Ordering::Relaxed);
                        match ctx.sink.on_dir_enter(id, dir_id, e.name) {
                            DirAction::Recurse => spawn(scope, ctx, sub, id),
                            DirAction::Skip => {}
                        }
                    } else if e.is_file {
                        let meta = FileMeta {
                            size: e.size,
                            len: e.len,
                            mtime: e.mtime,
                            atime: e.atime,
                            is_file: true,
                            nlink: e.nlink,
                            inode: e.inode,
                            dev: e.dev,
                        };
                        ctx.sink.on_file(dir_id, e.name, meta);
                    }
                }
            }
            Ok(None) => break,
            Err(errno) => {
                ctx.sink.on_error(WalkError::from_errno(errno, dir));
                break;
            }
        }
    }
    ctx.sink.on_dir_exit(dir_id);
}

/// Open `dir` read-only as a directory (std adds `O_CLOEXEC`).
fn open_dir(dir: &Path) -> std::io::Result<File> {
    OpenOptions::new().read(true).custom_flags(libc::O_DIRECTORY).open(dir)
}
