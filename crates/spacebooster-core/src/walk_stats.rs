//! Per-scan walker error counters.
//!
//! The walkers silently swallow `open()`/`fstatat()`/`readdir()`
//! failures because in normal operation they happen for harmless
//! reasons (`ENOENT` from a file that vanished mid-walk, `EACCES`
//! from a system-owned subdir) and aborting the scan for any of
//! them would be hostile.
//!
//! But "silently swallow" doesn't mean we should leave the user in
//! the dark. The most important case is **macOS TCC**: when the OS
//! denies access to `~/Desktop`, `~/Documents`, `~/Downloads`, Mail,
//! Photos, etc., `open()` returns `EPERM` and the whole subtree gets
//! skipped. Without this counter the user can't tell their 1 TiB
//! scan that says "200 GiB found" is missing the bulk of their data.
//!
//! Walkers `bump_perm()` for EPERM/EACCES and `bump_other()` for
//! everything else. At end-of-scan the caller calls `snapshot()` and
//! the report shows a single advisory line.
//!
//! Process-wide `AtomicU64s` are fine here because the advisory run-lock
//! guarantees at most one scan is in flight at a time. `reset()` is
//! called at start-of-scan so previous-run state doesn't bleed in.

use std::sync::atomic::{AtomicU64, Ordering};

static PERM_DENIED: AtomicU64 = AtomicU64::new(0);
static OTHER_ERR: AtomicU64 = AtomicU64::new(0);

/// Zero the counters. Call once at the start of every scan.
pub fn reset() {
    PERM_DENIED.store(0, Ordering::Relaxed);
    OTHER_ERR.store(0, Ordering::Relaxed);
}

/// Bump the permission-denied counter (EPERM / EACCES).
pub fn bump_perm() {
    PERM_DENIED.fetch_add(1, Ordering::Relaxed);
}

/// Bump the catch-all counter (ENOENT mid-scan, EIO, etc.).
pub fn bump_other() {
    OTHER_ERR.fetch_add(1, Ordering::Relaxed);
}

#[derive(Debug, Clone, Copy)]
pub struct Snapshot {
    pub perm_denied: u64,
    pub other: u64,
}

impl Snapshot {
    pub fn is_empty(&self) -> bool {
        self.perm_denied == 0 && self.other == 0
    }
}

pub fn snapshot() -> Snapshot {
    Snapshot { perm_denied: PERM_DENIED.load(Ordering::Relaxed), other: OTHER_ERR.load(Ordering::Relaxed) }
}

// ─── user-configured skip paths ──────────────────────────────────
//
// The actual prefix matching now lives in `fastwalk::IgnoreList`; we
// keep the raw, already-canonicalised list here so the existing
// `set_skip_paths` API (called once at scan-start) stays in place.
// Each scan grabs a fresh `IgnoreList` via `current_ignore_list()`.
//
// Held in a `RwLock<Vec<PathBuf>>` because:
//   * It's written exactly once at scan-start.
//   * Reads happen at the start of each walk.
//   * `OnceCell` would prevent re-setting between scans in the same
//     process (matters for the GUI and the integration tests).
use std::{path::PathBuf, sync::RwLock};

static SKIP_PATHS: RwLock<Vec<PathBuf>> = RwLock::new(Vec::new());

/// Replace the entire skip-paths list. Call once at scan-start with
/// `config.skip_paths` extended by any `--skip-path` CLI flags.
pub fn set_skip_paths(paths: Vec<PathBuf>) {
    // Canonicalise where we can so that prefix-matching works for
    // both `~/foo` and the resolved `/home/user/foo`. Falls back to
    // the original path when canonicalize fails (path doesn't exist
    // yet, etc.).
    let canon: Vec<PathBuf> = paths.into_iter().map(|p| std::fs::canonicalize(&p).unwrap_or(p)).collect();
    if let Ok(mut w) = SKIP_PATHS.write() {
        *w = canon;
    }
}

/// Build a fresh `fastwalk::IgnoreList` from the configured skip
/// paths. Callers hand the result to `fastwalk::WalkOptions::ignore`.
pub fn current_ignore_list() -> fastwalk::IgnoreList {
    let snapshot: Vec<PathBuf> = SKIP_PATHS.read().map_or_default(|g| g.clone());
    fastwalk::IgnoreList::from_paths(snapshot)
}
