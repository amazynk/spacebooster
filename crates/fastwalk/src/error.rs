//! Error type emitted by walker syscalls.
//!
//! Walker syscalls fail for harmless reasons in normal operation:
//! permission denied (`EACCES`/`EPERM`/`ERROR_ACCESS_DENIED`), a file
//! vanishing between `readdir` and `statx` (`ENOENT`), and so on.
//! Aborting a whole-tree walk for any of these would be hostile, so
//! the walker silently continues and surfaces each failure to the
//! [`WalkSink`](crate::WalkSink) via [`WalkSink::on_error`](crate::WalkSink::on_error).
//!
//! Sinks may choose to count, log, or aggregate these as they see fit
//! — the classic shape is a counter for "access denied" (actionable
//! on macOS TCC and multi-user systems) and a catch-all for the rest.

use std::path::PathBuf;

/// Categorised walker error.
///
/// The walker emits one of these for each syscall failure. The
/// `path` is best-effort — for some syscall failures we have only
/// the parent directory; for others we have the full leaf path.
#[derive(Debug, thiserror::Error)]
pub enum WalkError {
    /// Operating-system denied access. Maps to `EACCES`/`EPERM` on
    /// Unix and `ERROR_ACCESS_DENIED` on Windows.
    #[error("access denied: {path}")]
    PermissionDenied {
        /// The path that triggered the failure.
        path: PathBuf,
    },

    /// Path did not exist when the walker tried to read it.
    /// Typically a file vanishing between `readdir` and `statx`.
    #[error("not found: {path}")]
    NotFound {
        /// The path that triggered the failure.
        path: PathBuf,
    },

    /// Some other I/O error from the OS.
    #[error("io error on {path}: {source}")]
    Io {
        /// The path that triggered the failure.
        path: PathBuf,
        /// The underlying I/O error.
        #[source]
        source: std::io::Error,
    },

    /// A platform syscall failed with a raw OS error code we did not
    /// translate to a higher-level variant.
    #[error("os error {code} on {path}")]
    Os {
        /// Raw OS error code (`errno` on Unix, Win32 error on Windows).
        code: i32,
        /// The path that triggered the failure.
        path: PathBuf,
    },
}

impl WalkError {
    /// Classify a raw Unix `errno` into a [`WalkError`].
    #[cfg(unix)]
    #[must_use]
    pub const fn from_errno(errno: i32, path: PathBuf) -> Self {
        match errno {
            libc::EACCES | libc::EPERM => Self::PermissionDenied { path },
            libc::ENOENT => Self::NotFound { path },
            _ => Self::Os { code: errno, path },
        }
    }

    /// Classify a raw Win32 error code into a [`WalkError`].
    #[cfg(windows)]
    #[must_use]
    pub const fn from_win32(code: u32, path: PathBuf) -> Self {
        // 5  = ERROR_ACCESS_DENIED
        // 2  = ERROR_FILE_NOT_FOUND
        // 3  = ERROR_PATH_NOT_FOUND
        match code {
            5 => Self::PermissionDenied { path },
            2 | 3 => Self::NotFound { path },
            _ => Self::Os { code: code as i32, path },
        }
    }

    /// Whether this error represents a permission denial.
    #[must_use]
    pub const fn is_permission_denied(&self) -> bool {
        matches!(self, Self::PermissionDenied { .. })
    }

    /// Whether this error represents a missing path.
    #[must_use]
    pub const fn is_not_found(&self) -> bool {
        matches!(self, Self::NotFound { .. })
    }

    /// The path that triggered the error.
    #[must_use]
    pub fn path(&self) -> &std::path::Path {
        match self {
            Self::PermissionDenied { path }
            | Self::NotFound { path }
            | Self::Io { path, .. }
            | Self::Os { path, .. } => path,
        }
    }
}
