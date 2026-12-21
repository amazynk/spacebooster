//! SQLite state store for Spacebooster.
//!
//! One file at `~/.spacebooster/state.db` (overridable via `SPACEBOOSTER_HOME`
//! for testing). WAL mode so concurrent reads don't block, foreign keys on,
//! schema migrations via `PRAGMA user_version`.
//!
//! Tables (current schema is `user_version = 1`):
//!
//!   - `scan_history` + `scan_history_category`: replaces the old
//!     `history.jsonl`. One row per scan; one row per category per scan.
//!     Indexed by `(root, started_at DESC)` so "what did the last scan of
//!     this root look like?" is a single index seek.
//!
//!   - `quarantine_session` + `quarantine_item`: the index of truth for
//!     the quarantine feature. Sessions describe a cleanup invocation;
//!     items are the individual targets that were moved. Both tables are
//!     queried heavily — `quarantine_item.session_id` and
//!     `quarantine_item.target_id` are indexed.
//!
//! Recovery story: every quarantine session also writes a sidecar
//! `MANIFEST.json` next to its moved data. If `state.db` is ever lost or
//! corrupted, `spacebooster doctor --reconstruct` walks the quarantine
//! root and rebuilds the index from those manifests.

use std::path::{Path, PathBuf};

use anyhow::{Context, Result};
use rusqlite::Connection;

/// Process-wide replacement for `SPACEBOOSTER_HOME`, set by tests through
/// [`set_data_dir_override`]. Setting the variable itself from inside the
/// process is `unsafe` since Rust 2024 (other threads may read the
/// environment at the same time), so tests use this instead.
static DATA_DIR_OVERRIDE: std::sync::RwLock<Option<PathBuf>> = std::sync::RwLock::new(None);

/// Point [`data_dir`] at `dir` for the rest of the process (or until the
/// next call); `None` goes back to `SPACEBOOSTER_HOME` / `~/.spacebooster`.
/// Takes precedence over `SPACEBOOSTER_HOME`. Meant for tests and embedders
/// that keep their state somewhere else.
pub fn set_data_dir_override(dir: Option<PathBuf>) {
    let mut slot = DATA_DIR_OVERRIDE.write().unwrap_or_else(std::sync::PoisonError::into_inner);
    *slot = dir;
}

/// Resolves to `~/.spacebooster/` unless `SPACEBOOSTER_HOME` is set (or
/// [`set_data_dir_override`] was called).
///
/// **Not cached** intentionally: tests change the directory between
/// runs to isolate state, and a per-process cache would freeze the first
/// test's directory and break everything after it. The lookup + a
/// no-op `create_dir_all` on an existing dir costs microseconds — well
/// within the noise floor of any operation that consults this.
pub fn data_dir() -> PathBuf {
    let overridden = DATA_DIR_OVERRIDE.read().unwrap_or_else(std::sync::PoisonError::into_inner).clone();
    let dir = if let Some(dir) = overridden {
        dir
    } else if cfg!(test) {
        // Unit tests that forget `isolated_home()` must never reach the
        // real `~/.spacebooster`.
        std::env::temp_dir().join(format!("spacebooster-unit-tests-{}", std::process::id()))
    } else if let Some(env) = std::env::var_os("SPACEBOOSTER_HOME") {
        PathBuf::from(env)
    } else {
        dirs::home_dir().unwrap_or_else(|| PathBuf::from(".")).join(".spacebooster")
    };
    let _ = std::fs::create_dir_all(&dir);
    dir
}

/// `~/.spacebooster/state.db`.
pub fn db_path() -> PathBuf {
    data_dir().join("state.db")
}

/// `~/.spacebooster/quarantine/`.
pub fn quarantine_root() -> PathBuf {
    let p = data_dir().join("quarantine");
    let _ = std::fs::create_dir_all(&p);
    p
}

/// Open the state DB with the right pragmas. Idempotent — safe to call
/// from anywhere. Each call yields its own connection (rusqlite is not
/// `Send` across `&` in the same way `tokio` is, so we don't pool — each
/// caller owns one).
pub fn open() -> Result<Connection> {
    let path = db_path();
    let conn = Connection::open(&path).with_context(|| format!("opening state DB at {}", path.display()))?;
    // ── core durability + performance pragmas ────────────────────
    conn.pragma_update(None, "journal_mode", "WAL")?;
    conn.pragma_update(None, "foreign_keys", "ON")?;
    // Synchronous=NORMAL is the WAL-recommended setting: as durable as
    // FULL on power loss for committed transactions, plus much faster.
    conn.pragma_update(None, "synchronous", "NORMAL")?;
    // Wait up to 5 s on a `BUSY` instead of erroring out. Lets a
    // concurrent invocation (e.g. `spacebooster doctor` while a scan
    // is closing out) coexist without spurious failures. Our advisory
    // RunLock prevents most of this, but it can still happen with the
    // sidecar WAL during checkpoints.
    conn.busy_timeout(std::time::Duration::from_secs(5))?;
    // Use memory for temp tables / sort scratch. The state DB is
    // small and rarely hits these paths, but it's free when it does.
    conn.pragma_update(None, "temp_store", "MEMORY")?;
    // mmap the DB file for read traffic — saves the kernel-page → SQLite
    // page copy on the history-load path. Cap at 64 MiB; the state DB
    // realistically tops out at a few MB.
    conn.pragma_update(None, "mmap_size", 64 * 1024 * 1024_i64)?;
    // Cache 8 MiB of pages in RAM. The default 2000 pages × 4 KiB = 8 MiB
    // already, but stating it makes intent explicit and survives any
    // upstream rusqlite change.
    conn.pragma_update(None, "cache_size", -8192_i64)?;
    migrate(&conn)?;
    // Update query planner stats. Cheap (<1 ms on a healthy DB), and
    // helps the planner pick good indexes for our few queries. Run
    // at the end so freshly-migrated tables get analysed too.
    let _ = conn.execute_batch("PRAGMA optimize");
    Ok(conn)
}

/// The newest `user_version` this binary knows about. Equals
/// `MIGRATIONS.len()`. Exposed for `spacebooster doctor` to surface mismatch.
pub const CURRENT_SCHEMA_VERSION: u32 = 5;

/// Schema migrations are an ordered list of SQL scripts. Each one bumps
/// `user_version` by 1 when applied. To add a new migration, push another
/// entry; never edit existing ones. Bump `CURRENT_SCHEMA_VERSION` to match.
const MIGRATIONS: &[&str] = &[
    // user_version 1 → 2: initial schema
    r#"
    CREATE TABLE scan_history (
        id            INTEGER PRIMARY KEY,
        started_at    INTEGER NOT NULL,
        root          TEXT    NOT NULL,
        total_bytes   INTEGER NOT NULL,
        bytes_cleaned INTEGER NOT NULL DEFAULT 0,
        parallel      INTEGER NOT NULL,
        fastpath      TEXT
    );
    CREATE INDEX scan_history_root_ts ON scan_history(root, started_at DESC);

    CREATE TABLE scan_history_category (
        scan_id  INTEGER NOT NULL REFERENCES scan_history(id) ON DELETE CASCADE,
        category TEXT    NOT NULL,
        bytes    INTEGER NOT NULL,
        PRIMARY KEY (scan_id, category)
    );

    CREATE TABLE quarantine_session (
        id           TEXT    PRIMARY KEY,
        created_at   INTEGER NOT NULL,
        ttl_seconds  INTEGER NOT NULL,
        total_bytes  INTEGER NOT NULL,
        item_count   INTEGER NOT NULL,
        purged_at    INTEGER,
        purge_reason TEXT
    );
    CREATE INDEX qs_expiry ON quarantine_session(created_at);

    CREATE TABLE quarantine_item (
        id                 INTEGER PRIMARY KEY,
        session_id         TEXT    NOT NULL REFERENCES quarantine_session(id) ON DELETE CASCADE,
        target_id          TEXT    NOT NULL,
        target_name        TEXT    NOT NULL,
        category           TEXT    NOT NULL,
        risk               TEXT    NOT NULL,
        -- Either "Delete" (we moved the whole path) or "EmptyDir" (we moved
        -- the contents and left the parent dir behind). Determines how
        -- `restore` puts data back.
        cleanup_method     TEXT    NOT NULL,
        original_path      TEXT    NOT NULL,
        quarantine_subpath TEXT    NOT NULL,
        original_bytes     INTEGER NOT NULL,
        restored_at        INTEGER,
        restored_to        TEXT
    );
    CREATE INDEX qi_target ON quarantine_item(target_id);
    CREATE INDEX qi_session ON quarantine_item(session_id);
    "#,
    // user_version 1 → 2: mtime-cache for incremental rescans.
    //
    // Each row records the most-recent mtime we observed at a given
    // target path, plus its size + file count from that scan. On the
    // next scan, if the path's top-level mtime hasn't changed, we can
    // trust the cached numbers and skip the recursive walk entirely.
    // Massive speedup on dirs that didn't change since last run
    // (most of them, on most systems).
    r"
    CREATE TABLE mtime_cache (
        target_id    TEXT    NOT NULL,
        path         TEXT    NOT NULL,
        top_mtime    INTEGER NOT NULL,
        size_bytes   INTEGER NOT NULL,
        file_count   INTEGER NOT NULL,
        newest_used  INTEGER NOT NULL,
        recorded_at  INTEGER NOT NULL,
        PRIMARY KEY (target_id, path)
    );
    ",
    // user_version 2 → 3: optional user-supplied tag on a quarantine
    // session so it can be referred to by intent ("pre-OS-upgrade")
    // rather than just by its `YYYYMMDD-HHMMSS-XXXX` id.
    //
    // SQLite supports `ALTER TABLE ... ADD COLUMN`, which is what we
    // use here — the new column defaults to NULL, so existing rows
    // are untouched.
    r"
    ALTER TABLE quarantine_session ADD COLUMN tag TEXT;
    ",
    // user_version 3 → 4: big-folders cache. Keyed by scan root and
    // the (max_depth, top_n) shape of the request, plus the root
    // directory's mtime — when the root's mtime is unchanged AND
    // the cache entry is fresh, we return the stored ranked list
    // verbatim instead of re-walking the whole subtree. Cache
    // entries store the JSON-encoded `Vec<BigFolder>` plus the
    // running total at scan time.
    r"
    CREATE TABLE big_folders_cache (
        root        TEXT    NOT NULL,
        max_depth   INTEGER NOT NULL,
        top_n       INTEGER NOT NULL,
        root_mtime  INTEGER NOT NULL,
        total_bytes INTEGER NOT NULL,
        payload     TEXT    NOT NULL,
        recorded_at INTEGER NOT NULL,
        PRIMARY KEY (root, max_depth, top_n)
    );
    ",
    // user_version 4 → 5: per-target snooze table.
    //
    // Lets the user say "I'm not interested in this target right
    // now — don't show it for the next N days." Scoped by scan
    // root so snoozing the Cargo registry under /home/sam
    // doesn't affect a /home/alice scan. `until` is a Unix epoch
    // second; rows past their `until` are stale and get filtered
    // at read time (we keep the row around so the user can run
    // `spacebooster snooze list --history` and see what they've
    // snoozed in the past).
    r"
    CREATE TABLE target_snoozes (
        target_id   TEXT    NOT NULL,
        root        TEXT    NOT NULL,
        until       INTEGER NOT NULL,
        target_name TEXT    NOT NULL,
        recorded_at INTEGER NOT NULL,
        PRIMARY KEY (target_id, root)
    );
    CREATE INDEX target_snoozes_until ON target_snoozes(until);
    ",
];

/// Apply pending migrations. Idempotent.
fn migrate(conn: &Connection) -> Result<()> {
    let current: u32 =
        conn.pragma_query_value(None, "user_version", |row| row.get(0)).context("reading user_version")?;
    for (i, sql) in MIGRATIONS.iter().enumerate() {
        let target = u32::try_from(i).unwrap_or(u32::MAX) + 1;
        if current >= target {
            continue;
        }
        // Each migration runs in its own transaction. If migration N fails
        // we don't bump user_version, so retrying works.
        let tx = conn.unchecked_transaction()?;
        tx.execute_batch(sql).with_context(|| format!("applying migration {target}"))?;
        tx.pragma_update(None, "user_version", target)?;
        tx.commit()?;
    }
    Ok(())
}

/// Process-wide test mutex. The data-dir override is process-global, so
/// every test that touches it must hold this lock for its duration. The
/// lock lives here (not per-module) so all tests serialize against the
/// same mutex regardless of which module they're in.
#[cfg(test)]
pub static TEST_HOME_LOCK: std::sync::Mutex<()> = std::sync::Mutex::new(());

/// Test helper: create a fresh tempdir, point [`data_dir`] at it,
/// and return both the dir and a guard on the global lock so concurrent
/// tests can't race. Drop both at end-of-test scope.
#[cfg(test)]
pub fn isolated_home() -> (tempfile::TempDir, std::sync::MutexGuard<'static, ()>) {
    let guard = TEST_HOME_LOCK.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
    let td = tempfile::tempdir().expect("create tempdir for test home");
    set_data_dir_override(Some(td.path().to_path_buf()));
    (td, guard)
}

/// Open + return a connection for *tests*. Drops any existing tables
/// under an isolated data dir so each test starts clean.
#[cfg(test)]
pub fn open_for_test() -> Result<Connection> {
    // The caller is expected to have pointed the data dir at a tempdir.
    let path = db_path();
    if path.exists() {
        let _ = std::fs::remove_file(&path);
        // Also remove WAL / SHM sidecars left from a prior test.
        let _ = std::fs::remove_file(path.with_extension("db-wal"));
        let _ = std::fs::remove_file(path.with_extension("db-shm"));
    }
    open()
}

/// Returns true iff `a` and `b` resolve to the same filesystem (same
/// device id on Unix, same volume serial on Windows). Used by the
/// quarantine module to decide whether a `rename` will be a cheap inode
/// flip or a slow copy.
pub fn same_filesystem(a: &Path, b: &Path) -> bool {
    #[cfg(unix)]
    {
        use std::os::unix::fs::MetadataExt;
        let dev_a = match std::fs::metadata(a) {
            Ok(m) => m.dev(),
            Err(_) => return false,
        };
        // For `b` we walk up until we find an existing ancestor (the path
        // itself may not exist yet — we're about to create it).
        let mut cur = Some(b);
        while let Some(p) = cur {
            if let Ok(m) = std::fs::metadata(p) {
                return m.dev() == dev_a;
            }
            cur = p.parent();
        }
        false
    }
    #[cfg(windows)]
    {
        // Comparing the first 2 path components ("C:") is good enough for
        // 99 % of installs and avoids GetVolumeInformationByHandle ceremony.
        let drive = |p: &Path| -> Option<String> {
            p.components().next().map(|c| c.as_os_str().to_string_lossy().to_string())
        };
        match (drive(a), drive(b)) {
            (Some(da), Some(db)) => da.eq_ignore_ascii_case(&db),
            _ => false,
        }
    }
    #[cfg(not(any(unix, windows)))]
    {
        let _ = (a, b);
        true
    }
}

// ─── mtime cache helpers ─────────────────────────────────────────
//
// Best-effort speedup: skip re-walking a target's path if its top
// mtime hasn't changed since last scan. Strictly opt-in (the
// `SPACEBOOSTER_MTIME_CACHE` env var) because the heuristic is
// *unsound* on its own — a directory's top mtime only changes when
// children are added/removed/renamed, not when their *contents*
// change. Use only for caches you know are append-only-ish.

#[derive(Debug, Clone)]
pub struct MtimeCacheEntry {
    pub size_bytes: u64,
    pub file_count: u64,
    pub newest_used: u64,
}

pub fn mtime_cache_enabled() -> bool {
    std::env::var_os("SPACEBOOSTER_MTIME_CACHE").is_some_and(|v| v != "0" && !v.is_empty())
}

pub fn mtime_cache_lookup(
    conn: &Connection,
    target_id: &str,
    path: &Path,
    current_top_mtime: i64,
) -> Option<MtimeCacheEntry> {
    let row: Option<(i64, i64, i64, i64)> = conn
        .query_row(
            "SELECT top_mtime, size_bytes, file_count, newest_used
             FROM mtime_cache WHERE target_id = ? AND path = ?",
            rusqlite::params![target_id, path.to_string_lossy()],
            |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?)),
        )
        .ok();
    let (cached_mtime, size, count, newest) = row?;
    if cached_mtime != current_top_mtime {
        return None;
    }
    Some(MtimeCacheEntry {
        size_bytes: crate::num::nonneg_u64(size),
        file_count: crate::num::nonneg_u64(count),
        newest_used: crate::num::nonneg_u64(newest),
    })
}

pub fn mtime_cache_record(
    conn: &Connection,
    target_id: &str,
    path: &Path,
    top_mtime: i64,
    entry: &MtimeCacheEntry,
) -> Result<()> {
    let now = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_or(0, |d| crate::num::u64_to_i64(d.as_secs()));
    conn.execute(
        "INSERT OR REPLACE INTO mtime_cache
         (target_id, path, top_mtime, size_bytes, file_count, newest_used, recorded_at)
         VALUES (?, ?, ?, ?, ?, ?, ?)",
        rusqlite::params![
            target_id,
            path.to_string_lossy(),
            top_mtime,
            crate::num::u64_to_i64(entry.size_bytes),
            crate::num::u64_to_i64(entry.file_count),
            crate::num::u64_to_i64(entry.newest_used),
            now,
        ],
    )?;
    Ok(())
}

/// `mtime` of `path` in epoch seconds, or 0 on error.
pub fn path_mtime_secs(path: &Path) -> i64 {
    std::fs::metadata(path)
        .and_then(|m| m.modified())
        .ok()
        .and_then(|t| t.duration_since(std::time::UNIX_EPOCH).ok())
        .map_or(0, |d| crate::num::u64_to_i64(d.as_secs()))
}

/// Cache entry for `big_dirs::find_biggest`. Stores the JSON-encoded
/// ranked list plus the running total at scan time, keyed by scan
/// root + the shape of the request (`max_depth`, `top_n`) + the
/// root directory's mtime. A cache hit fires only when the mtime
/// matches AND the entry is recent (per `BIG_FOLDERS_CACHE_TTL`).
#[derive(Debug)]
pub struct BigFoldersCacheEntry {
    pub root_mtime: i64,
    pub total_bytes: u64,
    pub payload: String,
    pub recorded_at: i64,
}

/// How long a `big_folders_cache` row stays valid even if the root's
/// mtime hasn't changed. Cap is short because cleanups *inside* a
/// subtree don't move the root's mtime — if the user cleaned a
/// child dir, the root mtime stays the same but the cached totals
/// are now stale. One hour is the balance between "useful for
/// quick re-runs" and "doesn't lie after the user did something".
pub const BIG_FOLDERS_CACHE_TTL_SECS: i64 = 60 * 60;

pub fn big_folders_cache_lookup(
    conn: &Connection,
    root: &Path,
    max_depth: u32,
    top_n: u32,
) -> Option<BigFoldersCacheEntry> {
    let row = conn
        .query_row(
            "SELECT root_mtime, total_bytes, payload, recorded_at
             FROM big_folders_cache
             WHERE root = ? AND max_depth = ? AND top_n = ?",
            rusqlite::params![root.to_string_lossy(), max_depth, top_n],
            |r| {
                Ok(BigFoldersCacheEntry {
                    root_mtime: r.get(0)?,
                    total_bytes: crate::num::nonneg_u64(r.get::<_, i64>(1)?),
                    payload: r.get(2)?,
                    recorded_at: r.get(3)?,
                })
            },
        )
        .ok()?;
    Some(row)
}

pub fn big_folders_cache_store(
    conn: &Connection,
    root: &Path,
    max_depth: u32,
    top_n: u32,
    root_mtime: i64,
    total_bytes: u64,
    payload: &str,
) -> Result<()> {
    let now = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_or(0, |d| crate::num::u64_to_i64(d.as_secs()));
    conn.execute(
        "INSERT OR REPLACE INTO big_folders_cache
         (root, max_depth, top_n, root_mtime, total_bytes, payload, recorded_at)
         VALUES (?, ?, ?, ?, ?, ?, ?)",
        rusqlite::params![
            root.to_string_lossy(),
            max_depth,
            top_n,
            root_mtime,
            crate::num::u64_to_i64(total_bytes),
            payload,
            now,
        ],
    )?;
    Ok(())
}

// ───────────────────────── snooze ─────────────────────────

/// One row in the snooze table the user sees via
/// `spacebooster snooze list`.
#[derive(Debug, Clone)]
pub struct SnoozeRow {
    pub target_id: String,
    pub target_name: String,
    pub root: PathBuf,
    pub until: i64,
    pub recorded_at: i64,
}

fn now_epoch_secs() -> i64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_or(0, |d| crate::num::u64_to_i64(d.as_secs()))
}

/// Insert or refresh a snooze row. `days` is how many days from
/// *now* the target stays hidden. Passing 0 unsnoozes (the row is
/// removed). Re-snoozing the same target replaces the old expiry.
pub fn snooze_target(
    conn: &Connection,
    target_id: &str,
    target_name: &str,
    root: &Path,
    days: i64,
) -> Result<()> {
    if days <= 0 {
        unsnooze_target(conn, target_id, root)?;
        return Ok(());
    }
    let now = now_epoch_secs();
    let until = now + days * 86_400;
    conn.execute(
        "INSERT OR REPLACE INTO target_snoozes \
         (target_id, root, until, target_name, recorded_at) \
         VALUES (?, ?, ?, ?, ?)",
        rusqlite::params![target_id, root.to_string_lossy(), until, target_name, now,],
    )?;
    Ok(())
}

pub fn unsnooze_target(conn: &Connection, target_id: &str, root: &Path) -> Result<()> {
    conn.execute(
        "DELETE FROM target_snoozes WHERE target_id = ? AND root = ?",
        rusqlite::params![target_id, root.to_string_lossy()],
    )?;
    Ok(())
}

/// Active (not-yet-expired) snoozed target IDs at `root`. The
/// picker uses this set to filter targets out of the visible list.
/// O(1) `HashSet::contains` at the call site after a single query.
pub fn active_snoozed_ids(conn: &Connection, root: &Path) -> std::collections::HashSet<String> {
    let now = now_epoch_secs();
    let mut out = std::collections::HashSet::new();
    let Ok(mut stmt) = conn.prepare("SELECT target_id FROM target_snoozes WHERE root = ? AND until > ?")
    else {
        return out;
    };
    if let Ok(rows) =
        stmt.query_map(rusqlite::params![root.to_string_lossy(), now], |r| r.get::<_, String>(0))
    {
        for id in rows.flatten() {
            out.insert(id);
        }
    }
    out
}

/// Convenience entry point that opens the DB and queries — used by
/// places that don't already have a connection handy.
pub fn active_snoozed_ids_for_root(root: &Path) -> std::collections::HashSet<String> {
    let Ok(conn) = open() else {
        return std::collections::HashSet::new();
    };
    active_snoozed_ids(&conn, root)
}

/// All snooze rows (active or expired) at `root`, ordered by
/// `until` ascending. `include_expired = false` filters out rows
/// where `until <= now`.
pub fn list_snoozes(conn: &Connection, root: Option<&Path>, include_expired: bool) -> Vec<SnoozeRow> {
    let now = now_epoch_secs();
    let (sql, params): (&str, Vec<Box<dyn rusqlite::ToSql>>) = match (root, include_expired) {
        (Some(r), true) => (
            "SELECT target_id, target_name, root, until, recorded_at \
             FROM target_snoozes WHERE root = ? ORDER BY until ASC",
            vec![Box::new(r.to_string_lossy().to_string())],
        ),
        (Some(r), false) => (
            "SELECT target_id, target_name, root, until, recorded_at \
             FROM target_snoozes WHERE root = ? AND until > ? ORDER BY until ASC",
            vec![Box::new(r.to_string_lossy().to_string()), Box::new(now)],
        ),
        (None, true) => (
            "SELECT target_id, target_name, root, until, recorded_at \
             FROM target_snoozes ORDER BY until ASC",
            vec![],
        ),
        (None, false) => (
            "SELECT target_id, target_name, root, until, recorded_at \
             FROM target_snoozes WHERE until > ? ORDER BY until ASC",
            vec![Box::new(now)],
        ),
    };
    let Ok(mut stmt) = conn.prepare(sql) else {
        return Vec::new();
    };
    let params_refs: Vec<&dyn rusqlite::ToSql> = params.iter().map(std::convert::AsRef::as_ref).collect();
    let mut out = Vec::new();
    if let Ok(rows) = stmt.query_map(params_refs.as_slice(), |r| {
        Ok(SnoozeRow {
            target_id: r.get(0)?,
            target_name: r.get(1)?,
            root: PathBuf::from(r.get::<_, String>(2)?),
            until: r.get(3)?,
            recorded_at: r.get(4)?,
        })
    }) {
        for row in rows.flatten() {
            out.push(row);
        }
    }
    out
}

/// Wipe all snoozes, optionally scoped to a root. Returns the
/// number of rows deleted.
pub fn clear_snoozes(conn: &Connection, root: Option<&Path>) -> Result<usize> {
    let n = match root {
        Some(r) => {
            conn.execute("DELETE FROM target_snoozes WHERE root = ?", rusqlite::params![r.to_string_lossy()])?
        }
        None => conn.execute("DELETE FROM target_snoozes", [])?,
    };
    Ok(n)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn opens_and_migrates() {
        let (_td, _lock) = isolated_home();
        let conn = open().unwrap();
        let ver: u32 = conn.pragma_query_value(None, "user_version", |r| r.get(0)).unwrap();
        assert_eq!(ver, u32::try_from(MIGRATIONS.len()).unwrap_or(u32::MAX));
        // Tables should exist:
        let count: i64 = conn
            .query_row(
                "SELECT count(*) FROM sqlite_master WHERE name IN \
                 ('scan_history','scan_history_category','quarantine_session','quarantine_item')",
                [],
                |r| r.get(0),
            )
            .unwrap();
        assert_eq!(count, 4);
    }

    #[test]
    fn migrate_is_idempotent() {
        let (_td, _lock) = isolated_home();
        let _c1 = open().unwrap();
        let _c2 = open().unwrap();
        let conn = open().unwrap();
        let ver: u32 = conn.pragma_query_value(None, "user_version", |r| r.get(0)).unwrap();
        assert_eq!(ver, u32::try_from(MIGRATIONS.len()).unwrap_or(u32::MAX));
    }

    #[test]
    fn same_filesystem_detects_self() {
        let td = tempfile::tempdir().unwrap();
        let a = td.path();
        let b = td.path().join("subdir");
        std::fs::create_dir_all(&b).unwrap();
        assert!(same_filesystem(a, &b));
    }
}
