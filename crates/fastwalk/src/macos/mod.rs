//! macOS fastpath: `getattrlistbulk(2)`.
//!
//! Apple shipped this syscall in macOS 10.10 (2014). It's the macOS
//! equivalent of Linux's batched-statx: a single syscall returns a
//! packed buffer containing names + sizes + timestamps + types for
//! many directory entries at once, skipping the per-file `stat()`
//! round-trip that `walkdir`/`jwalk` pay for on POSIX.
//!
//! Compiled only on `cfg(target_os = "macos")`.

#![cfg(target_os = "macos")]

mod ffi;
mod getattrlistbulk;
mod parser;
mod walker;

pub use walker::{is_supported, walk};
