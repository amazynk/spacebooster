//! Linux fastpath: `getdents64(2)` + io_uring batched `statx(2)`.
//!
//! The walker enumerates directories with `getdents64`, accumulates
//! `(dirfd, basename)` pairs across many directories into a single
//! io_uring submission batch, and reaps completions once the batch
//! fills.
//!
//! Module is compiled only on glibc Linux. Musl, uclibc, and other
//! Unixes fall through to the `bsd` module's `fstatat`-anchored
//! walker because the `libc::statx` definitions are glibc-only.

#![cfg(all(target_os = "linux", target_env = "gnu"))]

mod getdents;
mod iouring;
mod ringcache;
mod walker;

pub use walker::{is_supported, walk};
