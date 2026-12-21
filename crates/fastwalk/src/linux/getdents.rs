//! Raw `getdents64(2)` wrapper.
//!
//! `getdents64` returns N directory entries packed into a caller-
//! supplied buffer in one syscall. Compared to libc's
//! `opendir/readdir/closedir`, it avoids the per-entry trip through
//! libc and gives us direct access to the `d_type` byte so we can
//! distinguish files from directories without an extra `stat`.
//!
//! The kernel emits `struct linux_dirent64` records with no padding
//! between fields:
//!
//! ```text
//! offset 0:  d_ino    (u64)
//! offset 8:  d_off    (i64)
//! offset 16: d_reclen (u16)   total record size including d_name
//! offset 18: d_type   (u8)
//! offset 19: d_name   (NUL-terminated, then 0-pad to d_reclen)
//! ```
//!
//! We never define a Rust struct for this — Rust would pad the
//! trailing `u8` out to 8-byte alignment, breaking the layout — so
//! everything goes through field offsets and explicit `from_ne_bytes`
//! decoding.

use std::os::fd::{AsRawFd, BorrowedFd};

/// Recommended `getdents64` buffer size. 64 KiB is large enough that
/// most directories fit in a single syscall on real filesystems.
pub(super) const GETDENTS_BUF_SIZE: usize = 64 * 1024;

const DIRENT_OFF_RECLEN: usize = 16;
const DIRENT_OFF_TYPE: usize = 18;
const DIRENT_OFF_NAME: usize = 19;

/// `d_type` constants we care about. Symlinks, sockets, fifos, and
/// device files are intentionally not enumerated — the walker only
/// reports regular files and directories.
pub(super) mod dt {
    pub(crate) const DIR: u8 = 4;
    pub(crate) const REG: u8 = 8;
    /// Some filesystems (notably XFS in certain configurations) leave
    /// `d_type` unset and rely on the caller to `stat` for the type.
    /// Such entries are treated as candidate files.
    pub(crate) const UNKNOWN: u8 = 0;
}

/// One entry decoded out of the `getdents64` buffer.
#[derive(Debug, Clone, Copy)]
pub(super) struct Entry<'a> {
    /// Leaf name as bytes, no trailing NUL.
    pub name: &'a [u8],
    /// `d_type`, see the [`dt`] module.
    pub d_type: u8,
}

/// Issue one `getdents64` syscall against `dirfd`, filling `buf`.
///
/// Returns:
/// * `Ok(Some(n))` when `n` bytes of records were written into the
///   buffer (caller decodes via [`iter`]).
/// * `Ok(None)` when the directory has no more entries.
/// * `Err(errno)` on a syscall failure (the caller decides how to
///   classify; `ENOTDIR` if `dirfd` isn't a directory).
#[allow(unsafe_code)]
pub(super) fn read(dirfd: BorrowedFd<'_>, buf: &mut [u8]) -> Result<Option<usize>, i32> {
    // SAFETY: `getdents64(fd, dirp, count)` writes at most `count` bytes
    // to `dirp` and nothing else. `buf` is an exclusively borrowed,
    // initialised byte slice of exactly `buf.len()` bytes, so the kernel
    // stays inside it; any byte pattern is a valid `u8`. `dirfd` is a
    // `BorrowedFd`, so it is open for the whole call (I/O safety); if it
    // isn't a directory the kernel returns `ENOTDIR` without touching
    // `buf`.
    let n = unsafe {
        libc::syscall(
            libc::SYS_getdents64,
            dirfd.as_raw_fd(),
            buf.as_mut_ptr().cast::<libc::c_void>(),
            buf.len(),
        )
    };
    if n < 0 {
        return Err(std::io::Error::last_os_error().raw_os_error().unwrap_or(0));
    }
    if n == 0 {
        return Ok(None);
    }
    Ok(Some(n as usize))
}

/// Decode the records inside `buf[..n]`. Each yielded [`Entry`]
/// borrows from `buf`; the iterator owns nothing and runs in time
/// proportional to the number of records.
///
/// `.` and `..` entries are filtered out — callers never want them.
pub(super) fn iter(buf: &[u8], n: usize) -> Iter<'_> {
    Iter { buf: &buf[..n.min(buf.len())], cursor: 0 }
}

/// Iterator yielded by [`iter`].
#[derive(Debug)]
pub(super) struct Iter<'a> {
    buf: &'a [u8],
    cursor: usize,
}

impl<'a> Iterator for Iter<'a> {
    type Item = Entry<'a>;

    fn next(&mut self) -> Option<Self::Item> {
        loop {
            if self.cursor + DIRENT_OFF_NAME > self.buf.len() {
                return None;
            }
            let reclen = read_u16(&self.buf[self.cursor + DIRENT_OFF_RECLEN..])? as usize;
            if reclen == 0 || self.cursor + reclen > self.buf.len() {
                return None;
            }
            let d_type = self.buf[self.cursor + DIRENT_OFF_TYPE];
            let name_off = self.cursor + DIRENT_OFF_NAME;
            let name_max_end = self.cursor + reclen;
            let name_end = self.buf[name_off..name_max_end]
                .iter()
                .position(|&b| b == 0)
                .map_or(name_max_end, |p| name_off + p);
            let name = &self.buf[name_off..name_end];
            self.cursor += reclen;

            if name == b"." || name == b".." {
                continue;
            }
            return Some(Entry { name, d_type });
        }
    }
}

/// Read a little/native u16 from the head of `bytes`, returning
/// `None` if the slice is too short. Avoids the `unwrap()`-on-
/// `try_into` pattern from the original spacebooster parser.
fn read_u16(bytes: &[u8]) -> Option<u16> {
    let arr: [u8; 2] = bytes.get(..2)?.try_into().ok()?;
    Some(u16::from_ne_bytes(arr))
}
