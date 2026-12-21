//! Generic Unix walker for BSD and other Unixes without a batched
//! metadata syscall.
//!
//! Uses standard `opendir`/`readdir` for enumeration and `fstatat(2)`
//! anchored at the parent dirfd for metadata. Slower than the Linux
//! io_uring and macOS `getattrlistbulk` paths but portable to every
//! POSIX Unix.
//!
//! Compiled on every Unix. [`crate::walk`] uses it where there is no
//! batched fastpath (BSDs, musl Linux, …); on glibc Linux and macOS it is
//! still built, and tested against the fallback walker, but only used
//! when called directly.

#![cfg(unix)]

use std::{
    ffi::{CStr, CString},
    fs::{File, OpenOptions},
    os::{
        fd::{AsRawFd, BorrowedFd, FromRawFd, IntoRawFd, OwnedFd},
        unix::{ffi::OsStrExt, fs::OpenOptionsExt},
    },
    path::{Path, PathBuf},
    ptr::NonNull,
    sync::atomic::{AtomicU64, Ordering},
};

use crate::{
    dispatch::WalkOptions,
    error::WalkError,
    sink::{DirAction, FileMeta, WalkSink},
};

/// Walk `root`, driving `sink`. Parallel work-stealing across dirs
/// via `rayon::scope`.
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
    if CString::new(dir.as_os_str().as_bytes()).is_err() {
        ctx.sink.on_dir_exit(dir_id);
        return;
    }
    let file = match OpenOptions::new().read(true).custom_flags(libc::O_DIRECTORY).open(&dir) {
        Ok(file) => file,
        Err(e) => {
            let errno = e.raw_os_error().unwrap_or(0);
            ctx.sink.on_error(WalkError::from_errno(errno, dir));
            ctx.sink.on_dir_exit(dir_id);
            return;
        }
    };
    let Some(mut stream) = DirStream::open(file) else {
        ctx.sink.on_dir_exit(dir_id);
        return;
    };

    // Reused for every entry: the name, NUL included.
    let mut name = Vec::new();
    loop {
        if ctx.sink.cancelled() {
            break;
        }
        if !stream.next_name(&mut name) {
            break;
        }
        let Ok(name_cstr) = CStr::from_bytes_with_nul(&name) else {
            continue;
        };
        let name_bytes = name_cstr.to_bytes();
        if name_bytes == b"." || name_bytes == b".." {
            continue;
        }

        // fstatat anchored at dirfd — kernel walks zero path comps.
        let Some(st) = lstat_at(stream.fd(), name_cstr) else {
            continue;
        };
        let mode = st.st_mode;
        let is_file = (mode & libc::S_IFMT) == libc::S_IFREG;
        let is_dir = (mode & libc::S_IFMT) == libc::S_IFDIR;

        if is_file {
            #[allow(
                clippy::unnecessary_cast,
                clippy::useless_conversion,
                reason = "`stat` field types differ between Unixes"
            )]
            let meta = FileMeta {
                size: (st.st_blocks as u64) * 512,
                len: st.st_size.max(0) as u64,
                mtime: st.st_mtime.max(0) as u64,
                atime: st.st_atime.max(0) as u64,
                is_file: true,
                nlink: u64::from(st.st_nlink),
                inode: st.st_ino,
                dev: st.st_dev as u64,
            };
            ctx.sink.on_file(dir_id, name_bytes, meta);
        } else if is_dir {
            let mut sub = dir.clone();
            sub.push(std::ffi::OsStr::from_bytes(name_bytes));
            if let Some(ig) = ctx.ignore
                && ig.is_skipped(&sub)
            {
                continue;
            }
            let id = ctx.next_id.fetch_add(1, Ordering::Relaxed);
            match ctx.sink.on_dir_enter(id, dir_id, name_bytes) {
                DirAction::Recurse => spawn(scope, ctx, sub, id),
                DirAction::Skip => {}
            }
        }
    }

    drop(stream);
    ctx.sink.on_dir_exit(dir_id);
}

/// An open `DIR*` stream, closed on drop. Not `Send`: it is only ever used
/// by the thread that opened it.
struct DirStream {
    dirp: NonNull<libc::DIR>,
}

impl DirStream {
    /// `fdopendir` on `file`'s descriptor. `None` if that fails (the
    /// descriptor is closed either way).
    #[allow(unsafe_code)]
    fn open(file: File) -> Option<Self> {
        let fd = file.into_raw_fd();
        // SAFETY: `fd` is an open directory descriptor we own (just
        // released from `file`). On success `fdopendir` takes ownership of
        // it and `closedir` in `Drop` closes it; nothing else does.
        let dirp = unsafe { libc::fdopendir(fd) };
        if let Some(dirp) = NonNull::new(dirp) {
            return Some(Self { dirp });
        }
        // SAFETY: `fdopendir` failed, so `fd` is still open and still ours
        // alone; `OwnedFd` closes it once.
        drop(unsafe { OwnedFd::from_raw_fd(fd) });
        None
    }

    /// The stream's descriptor, for `fstatat`.
    #[allow(unsafe_code)]
    fn fd(&self) -> BorrowedFd<'_> {
        // SAFETY: `self.dirp` is an open stream (closed only in `Drop`).
        let fd = unsafe { libc::dirfd(self.dirp.as_ptr()) };
        // SAFETY: `fd` is the stream's descriptor, which stays open until
        // `closedir` in `Drop`, so for as long as `self`: the lifetime the
        // `BorrowedFd` is tied to.
        unsafe { BorrowedFd::borrow_raw(fd) }
    }

    /// Copy the next entry's name (with its NUL) into `name`. `false` at
    /// the end of the directory or on a read error.
    #[allow(unsafe_code)]
    fn next_name(&mut self, name: &mut Vec<u8>) -> bool {
        // SAFETY: `self.dirp` is an open stream used only from this thread
        // (`DirStream` is not `Send`).
        let entry = unsafe { libc::readdir(self.dirp.as_ptr()) };
        if entry.is_null() {
            return false;
        }
        // SAFETY: a non-null `readdir` result points to a `dirent` that
        // stays valid until the next `readdir`/`closedir` on this stream,
        // neither of which can happen while `&mut self` is held here.
        let d_name = unsafe { &(*entry).d_name };
        // SAFETY: `d_name` holds a NUL-terminated name within the array.
        let cstr = unsafe { CStr::from_ptr(d_name.as_ptr()) };
        name.clear();
        name.extend_from_slice(cstr.to_bytes_with_nul());
        true
    }
}

impl Drop for DirStream {
    #[allow(unsafe_code)]
    fn drop(&mut self) {
        // SAFETY: `self.dirp` came from `fdopendir` and is closed exactly
        // once, here; this also closes its descriptor.
        unsafe {
            libc::closedir(self.dirp.as_ptr());
        }
    }
}

/// `fstatat(dir, name, AT_SYMLINK_NOFOLLOW)`. `None` on any error.
#[allow(unsafe_code)]
fn lstat_at(dir: BorrowedFd<'_>, name: &CStr) -> Option<libc::stat> {
    let mut st = std::mem::MaybeUninit::<libc::stat>::uninit();
    // SAFETY: `name` is NUL-terminated, `st` is valid for writes of one
    // `stat`, and `dir` is borrowed, so open for the whole call.
    let rc =
        unsafe { libc::fstatat(dir.as_raw_fd(), name.as_ptr(), st.as_mut_ptr(), libc::AT_SYMLINK_NOFOLLOW) };
    if rc != 0 {
        return None;
    }
    // SAFETY: `fstatat` returned 0, so it filled in the whole `stat`.
    Some(unsafe { st.assume_init() })
}
