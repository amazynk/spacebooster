//! High-performance, cross-platform filesystem walker.
//!
//! See the crate-level `README.md` for an architectural overview. The
//! entry point is [`walk`], which dispatches to the best fastpath for
//! the current target and falls back to a `std::fs`-based generic walker
//! when the fastpath is unavailable.
//!
//! Consumers drive the walker by implementing [`WalkSink`]. The sink
//! receives one callback per directory and one per file; it decides
//! whether to recurse and what to record. The walker never allocates
//! per-file `String` or `PathBuf` — names are passed as `&[u8]` slices
//! borrowed from internal buffers.
//!
//! # Example
//!
//! ```no_run
//! use std::path::Path;
//! use std::sync::atomic::{AtomicU64, Ordering};
//! use fastwalk::{DirAction, FileMeta, WalkError, WalkSink, walk};
//!
//! struct CountingSink {
//!     files: AtomicU64,
//! }
//!
//! impl WalkSink for CountingSink {
//!     fn on_dir_enter(&self, _id: u64, _parent: u64, _name: &[u8]) -> DirAction {
//!         DirAction::Recurse
//!     }
//!     fn on_file(&self, _parent: u64, _name: &[u8], _meta: FileMeta) {
//!         self.files.fetch_add(1, Ordering::Relaxed);
//!     }
//!     fn on_error(&self, _err: WalkError) {}
//!     fn cancelled(&self) -> bool { false }
//! }
//!
//! let sink = CountingSink { files: AtomicU64::new(0) };
//! walk(Path::new("/usr/share"), &sink, &Default::default());
//! println!("{} files", sink.files.load(Ordering::Relaxed));
//! ```

#![warn(missing_debug_implementations)]
#![warn(rust_2018_idioms)]

pub mod dispatch;
pub mod error;
pub mod fallback;
pub mod ignore;
pub mod priority;
pub mod sink;

// The io_uring fastpath needs `libc::statx` and the `STATX_*` /
// `AT_STATX_*` constants, which the libc crate exposes only on
// `target_env = "gnu"`. On musl, uclibc, etc. we compile the bsd
// module instead and use its `fstatat`-anchored walker.
#[cfg(all(target_os = "linux", target_env = "gnu"))]
pub mod linux;

#[cfg(target_os = "macos")]
pub mod macos;

#[cfg(target_os = "windows")]
pub mod windows;

// Every Unix: the dispatcher's walker where there's no batched fastpath,
// and on glibc Linux / macOS a second native walker the tests compare
// against the fallback.
#[cfg(unix)]
pub mod bsd;

pub use dispatch::{WalkOptions, walk};
pub use error::WalkError;
pub use ignore::IgnoreList;
pub use priority::background_priority;
pub use sink::{DirAction, FileMeta, WalkSink};
