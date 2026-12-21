//! Windows walker. Drives [`WalkSink`] via [`super::findfile`].

use std::{
    os::windows::ffi::OsStringExt,
    path::{Path, PathBuf},
    sync::atomic::{AtomicU64, Ordering},
};

use windows_sys::Win32::Storage::FileSystem::{FILE_ATTRIBUTE_DIRECTORY, FILE_ATTRIBUTE_REPARSE_POINT};

use super::findfile::{FindHandle, filetime_to_epoch};
use crate::{
    dispatch::WalkOptions,
    error::WalkError,
    sink::{DirAction, FileMeta, WalkSink},
};

/// Probe whether `FindFirstFileExW` is usable here. Always true on
/// modern Windows; the probe just confirms we can read `C:\\*` (or
/// the system drive) without an immediate failure.
#[must_use]
pub fn is_supported() -> bool {
    static PROBED: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *PROBED.get_or_init(|| {
        let drive = std::env::var_os("SystemDrive").map_or_else(|| PathBuf::from("C:\\"), PathBuf::from);
        FindHandle::open(&drive).is_ok()
    })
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
    let mut find = match FindHandle::open(&dir) {
        Ok(h) => h,
        Err(code) => {
            ctx.sink.on_error(WalkError::from_win32(code, dir));
            ctx.sink.on_dir_exit(dir_id);
            return;
        }
    };

    loop {
        match find.next() {
            Ok(true) => {}
            Ok(false) => break,
            Err(code) => {
                ctx.sink.on_error(WalkError::from_win32(code, dir));
                break;
            }
        }
        let data = find.current();
        let attrs = data.dwFileAttributes;
        let is_dir_attr = (attrs & FILE_ATTRIBUTE_DIRECTORY) != 0;
        let is_reparse = (attrs & FILE_ATTRIBUTE_REPARSE_POINT) != 0;
        // Reparse points (junctions, symlinks, mount points,
        // OneDrive/Dropbox stubs, …) are *not* recursed into.
        // Junctions are particularly nasty on Windows: the legacy
        // user-profile aliases (`Application Data` →
        // `AppData\Roaming`, `Local Settings` → `AppData\Local`,
        // and friends) would cause every home-dir walk to enumerate
        // the same trees twice — or, worse, hit access-denied loops
        // on the per-user `Local Settings\Application Data` self-
        // junction. Treat any reparse entry as a leaf and move on.
        let is_dir = is_dir_attr && !is_reparse;
        let is_file = !is_dir_attr && !is_reparse;

        // Decode the UTF-16 name into a byte slice for the sink. We
        // accept the cost of UTF-8 conversion at this seam because
        // sinks are byte-oriented.
        let name_len = data.cFileName.iter().position(|&c| c == 0).unwrap_or(data.cFileName.len());
        let name_wide = &data.cFileName[..name_len];

        // Skip "." and ".." cheaply by direct UTF-16 compare.
        let is_dot = name_wide == [u16::from(b'.')];
        let is_dotdot = name_wide == [u16::from(b'.'), u16::from(b'.')];
        if is_dot || is_dotdot {
            continue;
        }

        if is_file {
            let size = (u64::from(data.nFileSizeHigh) << 32) | u64::from(data.nFileSizeLow);
            let mtime = filetime_to_epoch(data.ftLastWriteTime);
            let atime = filetime_to_epoch(data.ftLastAccessTime);
            // FindFirstFileExW doesn't expose hardlink count or a
            // file-id pair the way Unix `stat` does — discovering
            // them requires a separate CreateFile + GetFileInformation
            // call per entry. Leave the dedupe fields zero so consumers
            // skip dedupe on Windows.
            let meta = FileMeta { size, mtime, atime, is_file: true, ..FileMeta::default() };
            let name_os = std::ffi::OsString::from_wide(name_wide);
            let name_bytes = name_os.to_string_lossy().into_owned();
            ctx.sink.on_file(dir_id, name_bytes.as_bytes(), meta);
        } else if is_dir {
            let name_os = std::ffi::OsString::from_wide(name_wide);
            let mut sub = dir.clone();
            sub.push(&name_os);
            if let Some(ig) = ctx.ignore
                && ig.is_skipped(&sub)
            {
                continue;
            }
            let id = ctx.next_id.fetch_add(1, Ordering::Relaxed);
            let name_bytes = name_os.to_string_lossy().into_owned();
            match ctx.sink.on_dir_enter(id, dir_id, name_bytes.as_bytes()) {
                DirAction::Recurse => spawn(scope, ctx, sub, id),
                DirAction::Skip => {}
            }
        }
    }
    ctx.sink.on_dir_exit(dir_id);
}
