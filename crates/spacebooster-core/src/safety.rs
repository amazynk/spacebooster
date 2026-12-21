//! Process-wide safety helpers.
//!
//! Three concerns covered here:
//!
//!   1. **Advisory lock** — `~/.spacebooster/run.lock` exists for the
//!      duration of a scan/clean. Another spacebooster process trying to
//!      run at the same time will detect it and exit gracefully rather
//!      than racing against the same SQLite DB and quarantine root.
//!
//!   2. **Crash recovery on startup** — every quarantine session writes
//!      a `MANIFEST.json` *before* the SQL commit. If the process died
//!      between the on-disk move and the SQL commit, we have a quarantine
//!      directory with content but no DB row. Doctor finds those — this
//!      module surfaces a single warning on startup so the user knows.
//!
//!   3. **Quarantine cap enforcement** — at startup, if the active
//!      quarantine size is over `quarantine_cap_gb`, purge the oldest
//!      sessions until we're back under. At 80% we just warn.
//!
//! All three run as part of the same `safety_pass()` call from `main.rs`.

use std::path::PathBuf;

use anyhow::Result;

use crate::{config::Config, db, quarantine};

/// Aggregate startup report. Printed as one or two lines if anything
/// non-trivial happened; silent otherwise.
#[derive(Debug, Default, Clone)]
pub struct SafetyReport {
    pub orphan_sessions: Vec<String>,
    pub quarantine_bytes: u64,
    pub quarantine_cap_bytes: u64,
    pub cap_warning: bool,
    pub cap_purged: u64,
    pub stale_lock_dropped: bool,
}

/// Lock file managed via RAII. Drop releases the lock.
#[derive(Debug)]
pub struct RunLock {
    path: PathBuf,
}

/// Returned by `RunLock::acquire`. `Blocked` carries the PIDs of any
/// other spacebooster processes the caller can show to the user, so
/// the error message points at the *specific* instance to kill.
#[derive(Debug)]
pub enum LockAttempt {
    Acquired(RunLock),
    Blocked {
        /// PID stored in `run.lock` (the canonical holder).
        lock_holder_pid: u32,
        /// Every spacebooster-named process visible right now (may
        /// include `lock_holder_pid`; may include zombies; may include
        /// the current process during edge cases — caller should
        /// filter out its own PID before printing).
        all_pids: Vec<u32>,
    },
}

impl RunLock {
    /// Try to acquire. Returns `Acquired` on success or `Blocked` with
    /// the holder's PID + any other spacebooster processes visible on
    /// the system. Stale locks (PID dead) are dropped automatically.
    pub fn acquire() -> Result<LockAttempt> {
        let path = db::data_dir().join("run.lock");
        if path.exists() {
            if is_lock_alive(&path) {
                let lock_holder_pid =
                    std::fs::read_to_string(&path).ok().and_then(|s| s.trim().parse().ok()).unwrap_or(0);
                return Ok(LockAttempt::Blocked { lock_holder_pid, all_pids: spacebooster_pids() });
            }
            let _ = std::fs::remove_file(&path);
        }
        std::fs::write(&path, std::process::id().to_string())?;
        Ok(LockAttempt::Acquired(Self { path }))
    }
}

/// Enumerate every process whose executable name looks like a
/// spacebooster invocation. Used solely to enrich the "another instance
/// is running" error so users know which PIDs to kill.
fn spacebooster_pids() -> Vec<u32> {
    use sysinfo::{ProcessRefreshKind, RefreshKind, System};
    let sys =
        System::new_with_specifics(RefreshKind::nothing().with_processes(ProcessRefreshKind::nothing()));
    let mut out: Vec<u32> = sys
        .processes()
        .iter()
        .filter_map(|(pid, proc_)| {
            // Skip userland threads — on Linux sysinfo surfaces every
            // /proc/<pid>/task entry, so a Rayon-using spacebooster
            // process would otherwise spam its own worker TIDs.
            if proc_.thread_kind().is_some() {
                return None;
            }
            // sysinfo 0.39+ returns `&OsStr` from `name()`; go through
            // a lossy UTF-8 view since we only care about ASCII names.
            let name = proc_.name().to_string_lossy().to_lowercase();
            if name == "spacebooster" || name == "spacebooster.exe" { Some(pid.as_u32()) } else { None }
        })
        .collect();
    out.sort_unstable();
    out.dedup();
    out
}

impl Drop for RunLock {
    fn drop(&mut self) {
        let _ = std::fs::remove_file(&self.path);
    }
}

#[cfg(unix)]
fn is_lock_alive(path: &std::path::Path) -> bool {
    use rustix::process::{Pid, test_kill_current_process_group, test_kill_process, test_kill_process_group};
    let Ok(s) = std::fs::read_to_string(path) else {
        return false;
    };
    let Ok(pid) = s.trim().parse::<i32>() else {
        return false;
    };
    // `kill -0` semantics: returns true if the process exists & we have
    // signal perms (which we always do for our own PIDs). The lock only
    // ever holds our own (positive) PID; the other arms keep what
    // `kill(pid, 0)` answered for a damaged lock file: 0 is our own
    // process group, -1 "every process we may signal" (so: alive), and
    // other negative values the process group `-pid`.
    match pid {
        0 => test_kill_current_process_group().is_ok(),
        -1 => true,
        p if p > 0 => Pid::from_raw(p).is_some_and(|p| test_kill_process(p).is_ok()),
        p => p.checked_neg().and_then(Pid::from_raw).is_some_and(|p| test_kill_process_group(p).is_ok()),
    }
}
#[cfg(not(unix))]
fn is_lock_alive(_path: &std::path::Path) -> bool {
    // No portable way to check process liveness from stable Rust on
    // Windows without windows-sys. Until we add that, treat the lock as
    // always live — concurrent invocations refuse to start. Better safe
    // than crashy.
    true
}

/// Run all three safety checks. Returns a report the caller can decide
/// to print (the command line does, in `spacebooster-cli`'s `safety` module). The function itself emits a one-line warning if the cap
/// is over 80 % so the user notices.
pub fn safety_pass(cfg: &Config) -> Result<SafetyReport> {
    let orphan_sessions = find_orphans()?;
    let (q_bytes, _q_count) = quarantine_totals()?;
    let quarantine_cap_bytes = cfg.quarantine_cap_gb.saturating_mul(1024 * 1024 * 1024);

    let (cap_purged, cap_warning) = if quarantine_cap_bytes > 0 {
        let pct = (crate::num::u64_to_f64(q_bytes) / crate::num::u64_to_f64(quarantine_cap_bytes)) * 100.0;
        if pct >= 100.0 {
            (purge_to_cap(quarantine_cap_bytes)?, false)
        } else if pct >= 80.0 {
            (0, true)
        } else {
            (0, false)
        }
    } else {
        (0, false)
    };

    Ok(SafetyReport {
        orphan_sessions,
        quarantine_bytes: q_bytes,
        quarantine_cap_bytes,
        cap_warning,
        cap_purged,
        ..SafetyReport::default()
    })
}

// ─── internals ────────────────────────────────────────────────────────

fn find_orphans() -> Result<Vec<String>> {
    let mut out = Vec::new();
    let conn = db::open()?;
    let mut stmt = conn.prepare("SELECT id FROM quarantine_session")?;
    let known: std::collections::HashSet<String> =
        stmt.query_map([], |r| r.get::<_, String>(0))?.collect::<rusqlite::Result<_>>()?;
    drop(stmt);

    if let Ok(rd) = std::fs::read_dir(db::quarantine_root()) {
        for e in rd.flatten() {
            let name = e.file_name().to_string_lossy().to_string();
            if e.path().is_dir() && !known.contains(&name) {
                out.push(name);
            }
        }
    }
    Ok(out)
}

fn quarantine_totals() -> Result<(u64, usize)> {
    let conn = db::open()?;
    let row: (i64, i64) = conn.query_row(
        "SELECT COALESCE(SUM(total_bytes), 0), COUNT(*) FROM quarantine_session \
         WHERE purged_at IS NULL",
        [],
        |r| Ok((r.get(0)?, r.get(1)?)),
    )?;
    Ok((crate::num::nonneg_u64(row.0), usize::try_from(row.1).unwrap_or(0)))
}

/// Purge oldest sessions one-by-one until total ≤ cap. Returns total
/// bytes purged this pass.
fn purge_to_cap(cap_bytes: u64) -> Result<u64> {
    let mut conn = db::open()?;
    let mut purged_total: u64 = 0;
    loop {
        let (cur, _) = quarantine_totals()?;
        if cur <= cap_bytes {
            break;
        }
        // Pick the oldest active session.
        let oldest: Option<String> = conn
            .query_row(
                "SELECT id FROM quarantine_session WHERE purged_at IS NULL \
                 ORDER BY created_at ASC LIMIT 1",
                [],
                |r| r.get::<_, String>(0),
            )
            .ok();
        let Some(id) = oldest else { break };
        match quarantine::purge_session(&mut conn, &id, "cap_exceeded") {
            Ok(b) => purged_total += b,
            Err(e) => {
                eprintln!("spacebooster: cap purge failed for {id}: {e}");
                break;
            }
        }
    }
    Ok(purged_total)
}

/// Convenience used by the doctor: invoke `quarantine::purge_session`
/// for an arbitrary id (re-exported here so callers don't have to
/// depend on the full quarantine module just to free a session).
pub fn drop_session(id: &str) -> Result<u64> {
    let mut conn = db::open()?;
    quarantine::purge_session(&mut conn, id, "doctor")
}
