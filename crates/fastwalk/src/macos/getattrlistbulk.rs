//! Thin wrapper around `getattrlistbulk(2)`.
//!
//! Calls the syscall against an open directory fd with a caller-
//! supplied buffer and `AttrList`. Returns the number of entries
//! written into the buffer (`0` when the directory is exhausted) or
//! a raw errno.
//!
//! Buffer parsing lives in [`super::parser`]; opening the directory
//! and iterating until exhaustion lives in [`super::walker`].

use std::os::{
    fd::{AsRawFd, BorrowedFd},
    raw::c_void,
};

use super::ffi::AttrList;

/// One call to `getattrlistbulk` against `fd`. Returns:
///
/// * `Ok(Some(n))` — `n` entries were written into the buffer
///   (caller advances using the per-entry `length` field).
/// * `Ok(None)` — directory exhausted; no more entries.
/// * `Err(errno)` — syscall failed (`ENOTDIR` if `fd` isn't a directory).
#[allow(unsafe_code)]
pub(super) fn call(fd: BorrowedFd<'_>, attrs: &mut AttrList, buf: &mut [u8]) -> Result<Option<usize>, i32> {
    // SAFETY: `getattrlistbulk(fd, alist, buf, bufsize, options)` reads
    // the `attrlist` at `alist` and writes at most `bufsize` bytes to
    // `buf`. `attrs` is an exclusively borrowed, `#[repr(C)]` `struct
    // attrlist`; `buf` is an exclusively borrowed, initialised byte slice
    // of exactly `buf.len()` bytes (any byte pattern is a valid `u8`).
    // `fd` is a `BorrowedFd`, so it is open for the whole call.
    let n = unsafe {
        libc::getattrlistbulk(
            fd.as_raw_fd(),
            std::ptr::from_mut::<AttrList>(attrs).cast::<c_void>(),
            buf.as_mut_ptr().cast::<c_void>(),
            buf.len(),
            0,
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

/// Default attribute set: name, device, type, mtime, atime, file id, errors,
/// and (for files) link count, total + allocated size. The device and file id
/// let consumers count a hard-linked file once and see where a mount starts.
#[must_use]
pub(super) const fn default_attrlist() -> AttrList {
    use super::ffi::{
        ATTR_BIT_MAP_COUNT, ATTR_CMN_ACCTIME, ATTR_CMN_DEVID, ATTR_CMN_ERROR, ATTR_CMN_FILEID,
        ATTR_CMN_MODTIME, ATTR_CMN_NAME, ATTR_CMN_OBJTYPE, ATTR_CMN_RETURNED_ATTRS, ATTR_FILE_ALLOCSIZE,
        ATTR_FILE_LINKCOUNT, ATTR_FILE_TOTALSIZE,
    };
    AttrList {
        bitmapcount: ATTR_BIT_MAP_COUNT,
        reserved: 0,
        commonattr: ATTR_CMN_RETURNED_ATTRS
            | ATTR_CMN_NAME
            | ATTR_CMN_DEVID
            | ATTR_CMN_OBJTYPE
            | ATTR_CMN_MODTIME
            | ATTR_CMN_ACCTIME
            | ATTR_CMN_FILEID
            | ATTR_CMN_ERROR,
        volattr: 0,
        dirattr: 0,
        fileattr: ATTR_FILE_LINKCOUNT | ATTR_FILE_TOTALSIZE | ATTR_FILE_ALLOCSIZE,
        forkattr: 0,
    }
}

/// Recommended buffer size for the bulk fetch. 256 KiB lets the
/// average directory fit in a single syscall.
pub(super) const BULK_BUF_SIZE: usize = 256 * 1024;
