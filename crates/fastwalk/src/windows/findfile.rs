//! Thin wrapper around `FindFirstFileExW` / `FindNextFileW`.
//!
//! Opens a "*" search pattern under a directory and yields each
//! `WIN32_FIND_DATAW` via the [`FindHandle`] iterator.

use std::{os::windows::ffi::OsStrExt, path::Path};

use windows_sys::Win32::{
    Foundation::{ERROR_INVALID_NAME, ERROR_NO_MORE_FILES, GetLastError, HANDLE, INVALID_HANDLE_VALUE},
    Storage::FileSystem::{
        FIND_FIRST_EX_LARGE_FETCH, FindClose, FindExInfoBasic, FindExSearchNameMatch, FindFirstFileExW,
        FindNextFileW, WIN32_FIND_DATAW,
    },
};

/// 100-ns ticks between 1601-01-01 (Windows epoch) and 1970-01-01
/// (Unix epoch).
pub(super) const EPOCH_DIFF_100NS: u64 = 116_444_736_000_000_000;

/// RAII wrapper around a `HANDLE` returned by `FindFirstFileExW`.
/// Iterating yields each entry; the handle is closed on drop.
pub(super) struct FindHandle {
    handle: HANDLE,
    data: WIN32_FIND_DATAW,
    /// `true` after `FindFirstFileExW` succeeded; the first `next()`
    /// should return the already-populated `data` rather than calling
    /// `FindNextFileW` again.
    primed: bool,
}

impl std::fmt::Debug for FindHandle {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("FindHandle").field("primed", &self.primed).finish_non_exhaustive()
    }
}

impl FindHandle {
    /// Open a `dir\*` search. Returns `Err(win32_code)` on failure.
    #[allow(unsafe_code)]
    pub(super) fn open(dir: &Path) -> Result<Self, u32> {
        let pattern = dir.join("*");
        let mut wide: Vec<u16> = pattern.as_os_str().encode_wide().collect();
        if wide.contains(&0) {
            // The API would stop at the NUL and search a different path.
            return Err(ERROR_INVALID_NAME);
        }
        wide.push(0);
        // SAFETY: `WIN32_FIND_DATAW` is a `#[repr(C)]` struct of integers,
        // `FILETIME`s and `u16` arrays; all-zero bits is a valid value.
        let mut data: WIN32_FIND_DATAW = unsafe { std::mem::zeroed() };
        // SAFETY: `wide` is a NUL-terminated UTF-16 string (no interior
        // NUL, checked above) that outlives the call. `FindExInfoBasic`
        // makes the API write one `WIN32_FIND_DATAW` to `lpFindFileData`,
        // which points at `data`. `lpSearchFilter` must be null for
        // `FindExSearchNameMatch`.
        let handle = unsafe {
            FindFirstFileExW(
                wide.as_ptr(),
                FindExInfoBasic,
                std::ptr::from_mut::<WIN32_FIND_DATAW>(&mut data).cast(),
                FindExSearchNameMatch,
                std::ptr::null(),
                FIND_FIRST_EX_LARGE_FETCH,
            )
        };
        if handle == INVALID_HANDLE_VALUE {
            // SAFETY: `GetLastError` reads this thread's last-error value;
            // it has no preconditions.
            return Err(unsafe { GetLastError() });
        }
        Ok(Self { handle, data, primed: true })
    }

    /// Advance the iterator. Returns `Ok(true)` if `data` was
    /// refilled; `Ok(false)` once the directory is exhausted.
    #[allow(unsafe_code)]
    pub(super) fn next(&mut self) -> Result<bool, u32> {
        if self.primed {
            self.primed = false;
            return Ok(true);
        }
        // SAFETY: `self.handle` is the open search handle from `open`
        // (closed only in `Drop`), and `self.data` is an exclusively
        // borrowed `WIN32_FIND_DATAW` for the API to fill in.
        let rc = unsafe { FindNextFileW(self.handle, std::ptr::from_mut(&mut self.data)) };
        if rc != 0 {
            return Ok(true);
        }
        // SAFETY: `GetLastError` reads this thread's last-error value;
        // it has no preconditions.
        let code = unsafe { GetLastError() };
        if code == ERROR_NO_MORE_FILES {
            return Ok(false);
        }
        Err(code)
    }

    /// Borrow the current entry. Valid until the next [`next`](Self::next).
    #[must_use]
    pub(super) const fn current(&self) -> &WIN32_FIND_DATAW {
        &self.data
    }
}

impl Drop for FindHandle {
    #[allow(unsafe_code)]
    fn drop(&mut self) {
        if self.handle != INVALID_HANDLE_VALUE {
            // SAFETY: `self.handle` is a search handle from
            // `FindFirstFileExW` that this `FindHandle` owns; `Drop` runs
            // once, so it is closed exactly once.
            unsafe {
                FindClose(self.handle);
            }
        }
    }
}

/// Convert a Windows `FILETIME` (100-ns ticks since 1601) to a Unix
/// epoch second count.
#[must_use]
pub(super) fn filetime_to_epoch(ft: windows_sys::Win32::Foundation::FILETIME) -> u64 {
    let combined = (u64::from(ft.dwHighDateTime) << 32) | u64::from(ft.dwLowDateTime);
    combined.saturating_sub(EPOCH_DIFF_100NS) / 10_000_000
}
