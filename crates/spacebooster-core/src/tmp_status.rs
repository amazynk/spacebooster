//! Runtime status probe for `/tmp`.
//!
//! Why this isn't a static catalogue entry: whether `/tmp` is a tmpfs
//! mount, how big it is, and how close to full it sits are all
//! *runtime* facts. A tmpfs-mounted /tmp eats RAM, not disk — so when
//! it's nearly full it's an operational emergency (allocations begin
//! to fail, the OOM killer can trip, hung distributed jobs ensue) even
//! though no traditional "disk full" alarm fires.
//!
//! `discover()` returns one `ScanTarget` for /tmp, with the description
//! tuned to live state:
//!   - tmpfs + ≥ 85 % full → loud "**TMPFS NEARLY FULL**" prefix and
//!     the current usage in human form.
//!   - tmpfs + comfortable → "currently using N MiB of RAM (tmpfs)" note.
//!   - not tmpfs → plain description, since the bytes are real disk.
//!   - probe failed → conservative fallback description.
//!
//! Probe details:
//!   - We use `statvfs` (Unix-portable) for total / free.
//!   - tmpfs detection is best-effort: on Linux we parse `/proc/mounts`
//!     for the line matching `/tmp`; elsewhere we don't claim tmpfs.
//!   - On non-Unix this module returns an empty Vec — Windows has no /tmp.

#[cfg(unix)]
use std::path::PathBuf;

use crate::models::ScanTarget;
#[cfg(unix)]
use crate::models::{Category, CleanupMethod, RiskLevel};

#[derive(Debug, Clone, Copy)]
#[cfg(unix)]
struct TmpStatus {
    is_tmpfs: bool,
    total_bytes: u64,
    used_bytes: u64,
}

#[cfg(unix)]
impl TmpStatus {
    fn used_pct(&self) -> f64 {
        if self.total_bytes == 0 {
            return 0.0;
        }
        (crate::num::u64_to_f64(self.used_bytes) / crate::num::u64_to_f64(self.total_bytes)) * 100.0
    }
}

#[cfg(unix)]
pub fn discover() -> Vec<ScanTarget> {
    let path = PathBuf::from("/tmp");
    if !path.exists() {
        return Vec::new();
    }

    let status = probe(&path);
    let desc = build_description(status);
    let risk = if status.is_some_and(|s| s.is_tmpfs && s.used_pct() >= 85.0) {
        // Promote to High when tmpfs is nearly full — the user almost
        // certainly *wants* this near the top of the list.
        RiskLevel::High
    } else {
        RiskLevel::Moderate
    };

    vec![ScanTarget::new(
        "unix-tmp",
        "/tmp (system temp, Unix)",
        Category::Trash,
        risk,
        desc,
        CleanupMethod::EmptyDir,
        vec![path],
    )]
}

#[cfg(not(unix))]
pub fn discover() -> Vec<ScanTarget> {
    Vec::new()
}

#[cfg(unix)]
fn probe(path: &std::path::Path) -> Option<TmpStatus> {
    let total_used = statvfs_total_used(path)?;
    let is_tmpfs = detect_tmpfs(path);
    Some(TmpStatus { is_tmpfs, total_bytes: total_used.0, used_bytes: total_used.1 })
}

/// Returns `(total_bytes, used_bytes)` via `statvfs`. `None` when the
/// call fails (including a path with an interior NUL).
#[cfg(unix)]
fn statvfs_total_used(path: &std::path::Path) -> Option<(u64, u64)> {
    let buf = rustix::fs::statvfs(path).ok()?;
    let frsize = buf.f_frsize;
    let total = buf.f_blocks * frsize;
    let free = buf.f_bavail * frsize;
    let used = total.saturating_sub(free);
    Some((total, used))
}

#[cfg(target_os = "linux")]
fn detect_tmpfs(_path: &std::path::Path) -> bool {
    // Parse /proc/mounts. Format: "<src> <mountpoint> <fstype> <opts> <fs_freq> <fs_passno>"
    let Ok(s) = std::fs::read_to_string("/proc/mounts") else {
        return false;
    };
    for line in s.lines() {
        let mut it = line.split_whitespace();
        let Some(_src) = it.next() else {
            continue;
        };
        let Some(mp) = it.next() else {
            continue;
        };
        if mp != "/tmp" {
            continue;
        }
        let Some(fstype) = it.next() else {
            continue;
        };
        return fstype == "tmpfs";
    }
    false
}

#[cfg(all(unix, not(target_os = "linux")))]
fn detect_tmpfs(_path: &std::path::Path) -> bool {
    // No portable check on macOS/BSD without parsing platform-specific
    // mount tables. macOS doesn't tmpfs-mount /tmp by default, so the
    // false-here-as-default is correct in practice.
    false
}

#[cfg(unix)]
fn build_description(status: Option<TmpStatus>) -> String {
    let Some(s) = status else {
        return BASE_DESC.to_string();
    };
    let used = humansize::format_size(s.used_bytes, humansize::DECIMAL);
    let total = humansize::format_size(s.total_bytes, humansize::DECIMAL);
    let pct = s.used_pct();

    if s.is_tmpfs && pct >= 85.0 {
        format!(
            "**TMPFS NEARLY FULL** — /tmp is a tmpfs mount currently \
             at {pct:.1}% ({used} of {total}). Because tmpfs lives in RAM, fills \
             that high cause allocation failures and OOM-kills before \
             any disk-full alarm fires. Clearing it now frees that RAM. \
             Files owned by other users or held open will be skipped."
        )
    } else if s.is_tmpfs {
        format!(
            "/tmp is a tmpfs mount currently using {used} of {total} RAM ({pct:.1}%). \
             Clearing it frees RAM (not disk). Shared across users — \
             files we don't own or that are open will be skipped."
        )
    } else {
        format!(
            "System-wide /tmp on persistent storage ({used} used of {total}, {pct:.1}%). \
             Shared across users — files we don't own or that are \
             currently open will be silently skipped."
        )
    }
}

#[cfg(unix)]
const BASE_DESC: &str = "System-wide /tmp. Often a tmpfs mount — clearing it frees RAM rather \
     than disk, which matters when a runaway job has filled tmpfs and \
     the kernel is about to OOM-kill things. Shared across users: files \
     we don't own or that are currently open will be silently skipped. \
     Review before cleaning on multi-user hosts.";
