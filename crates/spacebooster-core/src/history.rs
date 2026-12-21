//! Persistent scan history — now in SQLite (`state.db`).
//!
//! Previously stored as `~/.spacebooster/history.jsonl`. The JSONL
//! format was fine for write-mostly workloads but the moment we wanted
//! to query "last scan for root X" or "lifetime total cleaned" we were
//! O(n)-scanning every line on every call. The SQLite tables let us
//! index by `(root, started_at DESC)` and answer those in O(log n).
//!
//! Tables this module reads/writes (defined in `db.rs`):
//!   - `scan_history` — one row per scan event.
//!   - `scan_history_category` — one row per (`scan_id`, category)
//!     for the per-category byte breakdown.
//!
//! A *transparent migration* runs on first SQLite-aware launch: if the
//! old `history.jsonl` exists, we parse it, insert every row into the
//! new tables, and rename the JSONL to `history.jsonl.imported` so the
//! migration never re-runs. The user doesn't have to do anything.

use std::{
    collections::BTreeMap,
    path::{Path, PathBuf},
};

use anyhow::Result;
use rusqlite::params;
use serde::{Deserialize, Serialize};

use crate::{db, models::ScanReport};

/// In-memory representation of one history row. Kept as a struct (not
/// directly mapped from a row) so callers don't have to touch rusqlite,
/// and so the surface is identical to the pre-SQLite version of this
/// module — the rest of the codebase didn't need to change.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct HistoryEntry {
    /// Unix epoch seconds.
    pub timestamp: i64,
    pub root: PathBuf,
    pub total_reclaimable: u64,
    /// Per-category total size, keyed by category label (stable string).
    pub by_category: BTreeMap<String, u64>,
    /// Up to 20 of the heaviest targets — kept for the diff view.
    /// Stored as JSON in the DB (small; not query-relevant).
    pub top_targets: Vec<(String, u64)>,
    /// Bytes the user actually freed in this session.
    pub bytes_cleaned_this_session: u64,
}

/// One-shot importer from the legacy `history.jsonl`. Idempotent —
/// renames the file to `.imported` after a successful import. Called
/// automatically the first time anything in this module touches the DB.
pub fn migrate_from_jsonl_if_needed() {
    let jsonl = db::data_dir().join("history.jsonl");
    if !jsonl.exists() {
        return;
    }
    let Ok(content) = std::fs::read_to_string(&jsonl) else {
        return;
    };
    let entries: Vec<HistoryEntry> = content.lines().filter_map(|l| serde_json::from_str(l).ok()).collect();
    if entries.is_empty() {
        let _ = std::fs::rename(&jsonl, jsonl.with_extension("jsonl.imported"));
        return;
    }
    let mut conn = match db::open() {
        Ok(c) => c,
        Err(e) => {
            eprintln!("spacebooster: could not open state DB to import legacy history: {e}");
            return;
        }
    };
    let tx = match conn.transaction() {
        Ok(t) => t,
        Err(e) => {
            eprintln!("spacebooster: import begin txn: {e}");
            return;
        }
    };
    for entry in &entries {
        if let Err(e) = insert_within_tx(&tx, entry) {
            eprintln!("spacebooster: import row skipped: {e}");
        }
    }
    if let Err(e) = tx.commit() {
        eprintln!("spacebooster: import commit failed: {e}");
        return;
    }
    let _ = std::fs::rename(&jsonl, jsonl.with_extension("jsonl.imported"));
}

fn insert_within_tx(tx: &rusqlite::Transaction, entry: &HistoryEntry) -> Result<()> {
    tx.execute(
        "INSERT INTO scan_history (started_at, root, total_bytes, bytes_cleaned, parallel, fastpath)
         VALUES (?, ?, ?, ?, ?, ?)",
        params![
            entry.timestamp,
            entry.root.to_string_lossy(),
            crate::num::u64_to_i64(entry.total_reclaimable),
            crate::num::u64_to_i64(entry.bytes_cleaned_this_session),
            1, // unknown for legacy rows; assume parallel
            // Stash the top targets in `fastpath` as JSON — schema didn't
            // have a dedicated column for them and migrating just for this
            // would be heavy. The diff view still works because it only
            // reads the canonical per-category breakdown.
            serde_json::to_string(&entry.top_targets).unwrap_or_default(),
        ],
    )?;
    let scan_id = tx.last_insert_rowid();
    for (cat, bytes) in &entry.by_category {
        tx.execute(
            "INSERT OR REPLACE INTO scan_history_category (scan_id, category, bytes)
             VALUES (?, ?, ?)",
            params![scan_id, cat, crate::num::u64_to_i64(*bytes)],
        )?;
    }
    Ok(())
}

/// Append one entry to the SQLite history. Best-effort — failures are
/// surfaced on stderr but never propagated, matching the old JSONL
/// behaviour where a stray IO error never aborted the user's scan.
/// Drop history rows older than `HISTORY_KEEP_DAYS`. Cheap one-shot
/// `DELETE` — runs once per `append()` call, which is once per scan,
/// so it amortises trivially. Idempotent: nothing happens if there's
/// nothing old.
///
/// `scan_history_category` is purged via `ON DELETE CASCADE` (set up
/// in the schema migration).
pub const HISTORY_KEEP_DAYS: i64 = 365;
fn prune_old_history() {
    let cutoff = match std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH) {
        Ok(d) => crate::num::u64_to_i64(d.as_secs()) - HISTORY_KEEP_DAYS * 86_400,
        Err(_) => return,
    };
    let Ok(conn) = db::open() else { return };
    let _ = conn.execute("DELETE FROM scan_history WHERE started_at < ?", rusqlite::params![cutoff]);
}

pub fn append(entry: &HistoryEntry) {
    migrate_from_jsonl_if_needed();
    prune_old_history();
    let mut conn = match db::open() {
        Ok(c) => c,
        Err(e) => {
            eprintln!("spacebooster: history append (open): {e}");
            return;
        }
    };
    let tx = match conn.transaction() {
        Ok(t) => t,
        Err(e) => {
            eprintln!("spacebooster: history append (txn): {e}");
            return;
        }
    };
    if let Err(e) = insert_within_tx(&tx, entry) {
        eprintln!("spacebooster: history insert: {e}");
        return;
    }
    if let Err(e) = tx.commit() {
        eprintln!("spacebooster: history commit: {e}");
    }
}

/// Read every entry. Bad rows are skipped. Used for the lifetime tally
/// and as a fallback for any caller that needs the full history.
pub fn load_all() -> Vec<HistoryEntry> {
    migrate_from_jsonl_if_needed();
    let Ok(conn) = db::open() else {
        return Vec::new();
    };
    let mut entries: Vec<HistoryEntry> = Vec::new();
    let Ok(mut stmt) = conn.prepare(
        "SELECT id, started_at, root, total_bytes, bytes_cleaned, fastpath
         FROM scan_history ORDER BY started_at ASC",
    ) else {
        return Vec::new();
    };
    let raw: Vec<(i64, i64, String, i64, i64, Option<String>)> = match stmt
        .query_map([], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?, r.get(4)?, r.get(5)?)))
        .and_then(|m| m.collect::<rusqlite::Result<Vec<_>>>())
    {
        Ok(r) => r,
        Err(_) => return Vec::new(),
    };
    drop(stmt);

    for (id, started_at, root, total, cleaned, fastpath) in raw {
        let mut by_category: BTreeMap<String, u64> = BTreeMap::new();
        if let Ok(mut cs) =
            conn.prepare("SELECT category, bytes FROM scan_history_category WHERE scan_id = ?")
            && let Ok(rows) = cs.query_map(params![id], |r| Ok((r.get::<_, String>(0)?, r.get::<_, i64>(1)?)))
        {
            for row in rows.flatten() {
                by_category.insert(row.0, crate::num::nonneg_u64(row.1));
            }
        }
        let top_targets: Vec<(String, u64)> =
            fastpath.as_deref().and_then(|s| serde_json::from_str(s).ok()).unwrap_or_default();
        entries.push(HistoryEntry {
            timestamp: started_at,
            root: PathBuf::from(root),
            total_reclaimable: crate::num::nonneg_u64(total),
            by_category,
            top_targets,
            bytes_cleaned_this_session: crate::num::nonneg_u64(cleaned),
        });
    }
    entries
}

/// Most-recent entry for a given scan root. SQL-indexed — fast even
/// with thousands of historical rows.
pub fn last_for_root(root: &Path) -> Option<HistoryEntry> {
    migrate_from_jsonl_if_needed();
    let conn = db::open().ok()?;
    let row: rusqlite::Result<(i64, i64, i64, Option<String>)> = conn.query_row(
        "SELECT id, started_at, bytes_cleaned, fastpath FROM scan_history
         WHERE root = ? ORDER BY started_at DESC LIMIT 1",
        params![root.to_string_lossy().to_string()],
        |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?)),
    );
    let (id, started_at, cleaned, fastpath) = row.ok()?;
    let total: i64 = conn
        .query_row("SELECT total_bytes FROM scan_history WHERE id = ?", params![id], |r| r.get(0))
        .ok()?;
    let mut by_category: BTreeMap<String, u64> = BTreeMap::new();
    if let Ok(mut cs) = conn.prepare("SELECT category, bytes FROM scan_history_category WHERE scan_id = ?")
        && let Ok(rows) = cs.query_map(params![id], |r| Ok((r.get::<_, String>(0)?, r.get::<_, i64>(1)?)))
    {
        for row in rows.flatten() {
            by_category.insert(row.0, crate::num::nonneg_u64(row.1));
        }
    }
    let top_targets: Vec<(String, u64)> =
        fastpath.as_deref().and_then(|s| serde_json::from_str(s).ok()).unwrap_or_default();
    Some(HistoryEntry {
        timestamp: started_at,
        root: root.to_path_buf(),
        total_reclaimable: crate::num::nonneg_u64(total),
        by_category,
        top_targets,
        bytes_cleaned_this_session: crate::num::nonneg_u64(cleaned),
    })
}

/// Sum of `bytes_cleaned` across every recorded scan. One SQL row.
pub fn lifetime_reclaimed() -> u64 {
    migrate_from_jsonl_if_needed();
    let Ok(conn) = db::open() else { return 0 };
    conn.query_row("SELECT COALESCE(SUM(bytes_cleaned), 0) FROM scan_history", [], |r| r.get::<_, i64>(0))
        .ok()
        .map_or(0, crate::num::nonneg_u64)
}

/// Number of scans recorded for this root.
pub fn scan_count_for_root(root: &Path) -> usize {
    migrate_from_jsonl_if_needed();
    let Ok(conn) = db::open() else { return 0 };
    conn.query_row(
        "SELECT COUNT(*) FROM scan_history WHERE root = ?",
        params![root.to_string_lossy().to_string()],
        |r| r.get::<_, i64>(0),
    )
    .ok()
    .map_or(0, |v| usize::try_from(v).unwrap_or(0))
}

/// Build a `HistoryEntry` from a fresh `ScanReport`. `bytes_cleaned` is
/// set after the cleaner runs; if no cleanup happened, pass 0.
pub fn summarise(report: &ScanReport, bytes_cleaned: u64) -> HistoryEntry {
    let total: u64 = report.targets.iter().map(|t| t.size).sum();
    let mut by_category: BTreeMap<String, u64> = BTreeMap::new();
    for t in &report.targets {
        *by_category.entry(t.category.label().to_string()).or_insert(0) += t.size;
    }
    let mut top: Vec<(String, u64)> = report.targets.iter().map(|t| (t.name.clone(), t.size)).collect();
    top.sort_by_key(|t| std::cmp::Reverse(t.1));
    top.truncate(20);
    HistoryEntry {
        timestamp: report.started_at,
        root: report.root.clone(),
        total_reclaimable: total,
        by_category,
        top_targets: top,
        bytes_cleaned_this_session: bytes_cleaned,
    }
}

/// Diff one record against an older one.
pub fn diff(prev: &HistoryEntry, curr: &HistoryEntry) -> DiffSummary {
    let mut cats: BTreeMap<String, (u64, u64)> = BTreeMap::new();
    for (k, &v) in &prev.by_category {
        cats.entry(k.clone()).or_default().0 = v;
    }
    for (k, &v) in &curr.by_category {
        cats.entry(k.clone()).or_default().1 = v;
    }
    let mut cat_deltas: Vec<(String, i64)> = cats
        .into_iter()
        .map(|(k, (p, c))| (k, crate::num::u64_to_i64(c) - crate::num::u64_to_i64(p)))
        .filter(|(_, d)| d.abs() >= 100 * 1024 * 1024) // only show ≥100 MB shifts
        .collect();
    cat_deltas.sort_by_key(|d| std::cmp::Reverse(d.1.abs()));

    DiffSummary {
        elapsed_secs: crate::num::nonneg_u64((curr.timestamp - prev.timestamp).max(0)),
        total_delta: crate::num::u64_to_i64(curr.total_reclaimable)
            - crate::num::u64_to_i64(prev.total_reclaimable),
        category_changes: cat_deltas,
        prev_total: prev.total_reclaimable,
        curr_total: curr.total_reclaimable,
    }
}

#[derive(Debug, Clone)]
pub struct DiffSummary {
    pub elapsed_secs: u64,
    pub total_delta: i64,
    pub category_changes: Vec<(String, i64)>,
    pub prev_total: u64,
    pub curr_total: u64,
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{
        db::isolated_home,
        models::{BigFolder, ScanReport},
    };

    fn empty_report(root: &str, _total: u64) -> ScanReport {
        ScanReport {
            started_at: 1000,
            elapsed_ms: 0,
            root: PathBuf::from(root),
            ssd_detected: true,
            parallel: true,
            targets: Vec::new(),
            big_folders: Vec::<BigFolder>::new(),
        }
    }

    #[test]
    fn append_and_read_back() {
        let (_td, _lock) = isolated_home();
        let mut entry = summarise(&empty_report("/home/u", 0), 1_000_000);
        entry.total_reclaimable = 5_000_000;
        entry.by_category.insert("Rust".into(), 3_000_000);
        entry.by_category.insert("Node.js / JS".into(), 2_000_000);
        append(&entry);

        let all = load_all();
        assert_eq!(all.len(), 1);
        assert_eq!(all[0].total_reclaimable, 5_000_000);
        assert_eq!(all[0].bytes_cleaned_this_session, 1_000_000);
        assert_eq!(all[0].by_category.get("Rust"), Some(&3_000_000));

        let last = last_for_root(Path::new("/home/u")).unwrap();
        assert_eq!(last.total_reclaimable, 5_000_000);

        assert_eq!(lifetime_reclaimed(), 1_000_000);
        assert_eq!(scan_count_for_root(Path::new("/home/u")), 1);
    }

    #[test]
    fn migrate_legacy_jsonl() {
        let (_td, _lock) = isolated_home();
        let path = db::data_dir().join("history.jsonl");
        // Write a single legacy row.
        let entry = HistoryEntry {
            timestamp: 1_700_000_000,
            root: PathBuf::from("/home/legacy"),
            total_reclaimable: 42_000_000,
            by_category: {
                let mut m = BTreeMap::new();
                m.insert("Rust".to_string(), 42_000_000);
                m
            },
            top_targets: vec![("legacy-target".into(), 42_000_000)],
            bytes_cleaned_this_session: 7_000_000,
        };
        let line = serde_json::to_string(&entry).unwrap();
        std::fs::write(&path, format!("{line}\n")).unwrap();

        migrate_from_jsonl_if_needed();

        // The file should be renamed to .imported and rows should exist.
        assert!(!path.exists());
        assert!(path.with_extension("jsonl.imported").exists());
        let all = load_all();
        assert_eq!(all.len(), 1);
        assert_eq!(all[0].total_reclaimable, 42_000_000);
        assert_eq!(all[0].bytes_cleaned_this_session, 7_000_000);
    }
}
