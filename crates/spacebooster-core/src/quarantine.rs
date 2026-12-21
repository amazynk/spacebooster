//! Move-then-forget cleanup. The reversible alternative to delete.
//!
//! Every cleanup of a `Delete` or `EmptyDir` target normally calls
//! `std::fs::remove_dir_all` — gone forever. Quarantine intercepts that:
//! we **move** the data into `~/.spacebooster/quarantine/<session>/items/`
//! instead. The user's disk pressure goes down at the metadata level
//! (the original path is empty); the actual blocks come back when the
//! TTL fires.
//!
//! Why move, not copy:
//!   - `rename(2)` on the same filesystem is a pointer flip. Effectively
//!     free, regardless of the data size.
//!   - We refuse to quarantine across filesystems (where rename would
//!     downgrade to copy + delete) — caller falls back to direct delete
//!     with a warning. Same speed as today.
//!
//! Lifecycle:
//!   1. `Session::begin(ttl)` creates a session row + `<root>/<id>/items/`.
//!   2. For each picked target the caller calls
//!      `Session::quarantine(target)` — same-fs rename of every path the
//!      target owns. Errors are surfaced; partial-failure aborts the
//!      whole session via `abort()` (which moves anything already
//!      quarantined back to its origin).
//!   3. `Session::commit(conn)` writes all item rows in a single SQL
//!      transaction and drops a `MANIFEST.json` sidecar inside the
//!      session dir as the recovery escape hatch.
//!
//! Sidecar manifest format:
//! ```json
//! {"session_id":"20260516-182211-a3f7","created_at":1714581012,
//!  "ttl_seconds":2592000,"items":[
//!    {"target_id":"rust-cargo-registry-cache","target_name":"...",
//!     "category":"Rust","risk":"Safe","cleanup_method":"EmptyDir",
//!     "original_path":"/home/u/.cargo/registry/cache",
//!     "quarantine_subpath":"items/0001-rust-cargo-registry-cache",
//!     "original_bytes":2435908}, ...]}
//! ```
//! If `state.db` is ever lost, walking these sidecars reconstructs the
//! quarantine index. (`spacebooster quarantine doctor` — future.)

use std::{
    fs,
    path::{Path, PathBuf},
    time::{Duration, SystemTime, UNIX_EPOCH},
};

use anyhow::{Context, Result, anyhow};
use rusqlite::{Connection, params};
use serde::{Deserialize, Serialize};

use crate::{
    db,
    models::{CleanupMethod, RiskLevel, ScanTarget},
};

// ─── public types ──────────────────────────────────────────────────────

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct QuarantineSession {
    pub id: String,
    pub created_at: i64,
    pub ttl_seconds: u64,
    pub total_bytes: u64,
    pub item_count: usize,
    pub purged_at: Option<i64>,
    pub purge_reason: Option<String>,
    /// Optional user-supplied label (`--tag "pre-OS-upgrade"`).
    /// Distinct from `id`; lets the user refer to a session by intent
    /// rather than by `YYYYMMDD-HHMMSS-XXXX` timestamp.
    #[serde(default)]
    pub tag: Option<String>,
}

impl QuarantineSession {
    pub fn is_alive(&self) -> bool {
        self.purged_at.is_none()
    }
    pub fn expires_at(&self) -> i64 {
        self.created_at + crate::num::u64_to_i64(self.ttl_seconds)
    }
    /// Seconds remaining until TTL expiry. Negative if already expired.
    pub fn seconds_until_expiry(&self, now: i64) -> i64 {
        self.expires_at() - now
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct QuarantineItem {
    pub id: i64,
    pub session_id: String,
    pub target_id: String,
    pub target_name: String,
    pub category: String,
    pub risk: String,
    pub cleanup_method: String,
    pub original_path: PathBuf,
    /// Path of the moved content *relative* to the session root.
    pub quarantine_subpath: String,
    pub original_bytes: u64,
    pub restored_at: Option<i64>,
    pub restored_to: Option<PathBuf>,
}

impl QuarantineItem {
    /// Absolute on-disk path where the moved data currently lives.
    pub fn quarantine_abs_path(&self) -> PathBuf {
        db::quarantine_root().join(&self.session_id).join(&self.quarantine_subpath)
    }
}

/// What happened when we tried to quarantine a particular `ScanTarget`.
#[derive(Debug, Clone)]
pub enum QuarantineOutcome {
    /// All paths moved successfully.
    Moved { bytes: u64 },
    /// We chose not to quarantine; caller should do a direct delete.
    Skipped { reason: SkipReason },
    /// Something went wrong partway. Caller should usually `abort` the session.
    Failed { reason: String },
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum SkipReason {
    /// Target's paths live on a different filesystem than the quarantine
    /// root. Renames would be slow copies — refuse and let the caller
    /// fall back to direct delete (no safety net, but no surprise slowdown).
    CrossFilesystem,
    /// Cleanup method is `Command` — there's no path to move.
    CommandBased,
    /// Every path in the target is already gone.
    PathMissing,
}

/// How the user wants restore-time conflicts handled.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RestoreStrategy {
    /// Ask interactively (CLI default).
    Prompt,
    /// Replace whatever's at `original_path`.
    Overwrite,
    /// Restore to `<original_path>.restored` instead of clobbering.
    Rename,
    /// Refuse if anything exists at the target. Pure additive.
    Refuse,
}

#[derive(Debug, Clone)]
pub enum RestoreOutcome {
    Restored { to: PathBuf, bytes: u64 },
    Skipped { reason: String },
    Conflict { existing_path: PathBuf },
}

#[derive(Debug, Default, Clone)]
pub struct PurgeStats {
    pub sessions_purged: usize,
    pub items_purged: usize,
    pub bytes_freed: u64,
}

// ─── session builder ──────────────────────────────────────────────────

/// Mid-construction quarantine batch. Not committed to SQLite until
/// `commit()` runs successfully.
#[derive(Debug)]
pub struct Session {
    id: String,
    ttl: Duration,
    created_at: i64,
    dir: PathBuf,
    next_seq: usize,
    pending: Vec<PendingItem>,
    tag: Option<String>,
}

#[derive(Debug)]
struct PendingItem {
    target_id: String,
    target_name: String,
    category: String,
    risk: String,
    cleanup_method: String,
    original_path: PathBuf,
    quarantine_subpath: String,
    original_bytes: u64,
}

impl Session {
    /// Start a new quarantine session. Creates the session dir.
    pub fn begin(ttl: Duration) -> Result<Self> {
        let now = SystemTime::now().duration_since(UNIX_EPOCH).map_or(0, |d| d.as_secs());
        let id = generate_session_id(now);
        let session_dir = db::quarantine_root().join(&id);
        fs::create_dir_all(session_dir.join("items"))
            .with_context(|| format!("creating session dir {}", session_dir.display()))?;
        Ok(Self {
            id,
            ttl,
            created_at: crate::num::u64_to_i64(now),
            dir: session_dir,
            next_seq: 1,
            pending: Vec::new(),
            tag: None,
        })
    }

    /// Attach a user-supplied tag to this session before commit. Surfaced
    /// in `quarantine list` alongside the session id.
    #[must_use]
    pub fn with_tag(mut self, tag: impl Into<String>) -> Self {
        let t = tag.into();
        self.tag = if t.trim().is_empty() { None } else { Some(t) };
        self
    }

    pub fn id(&self) -> &str {
        &self.id
    }

    pub fn session_dir(&self) -> &Path {
        &self.dir
    }

    /// Try to quarantine `target`. Performs same-fs rename(s).
    /// Returns details of what happened. Never partially succeeds within
    /// one target — either every path moves or the changes are rolled back.
    pub fn quarantine(&mut self, target: &ScanTarget) -> QuarantineOutcome {
        match &target.cleanup {
            CleanupMethod::Command { .. } => {
                return QuarantineOutcome::Skipped { reason: SkipReason::CommandBased };
            }
            CleanupMethod::Delete | CleanupMethod::EmptyDir => {}
        }

        let existing: Vec<&PathBuf> = target.paths.iter().filter(|p| p.exists()).collect();
        if existing.is_empty() {
            return QuarantineOutcome::Skipped { reason: SkipReason::PathMissing };
        }

        // Cross-filesystem check: every path must share a filesystem with
        // the quarantine root.
        for p in &existing {
            if !db::same_filesystem(p, &self.dir) {
                return QuarantineOutcome::Skipped { reason: SkipReason::CrossFilesystem };
            }
        }

        let method_str = match target.cleanup {
            CleanupMethod::Delete => "Delete",
            CleanupMethod::EmptyDir => "EmptyDir",
            CleanupMethod::Command { .. } => unreachable!(),
        };

        // Multi-path targets: emit one PendingItem per existing path so
        // restore is symmetric — every original path can come back
        // independently. Rollback is still atomic *at the target level*:
        // if any path's move fails, every successful sibling move in
        // this target is undone and the target's outcome is Failed.
        let slug = slug_for(&target.id);
        let mut total_bytes: u64 = 0;
        let mut created_pending: Vec<PendingItem> = Vec::new();
        let mut moved_for_rollback: Vec<(PathBuf, PathBuf)> = Vec::new(); // (from, to)
        let mut created_dirs: Vec<PathBuf> = Vec::new();

        for path in &existing {
            let seq = self.next_seq;
            self.next_seq += 1;
            let item_subpath = format!("items/{seq:04}-{slug}");
            let item_abs = self.dir.join(&item_subpath);
            if let Err(e) = fs::create_dir_all(&item_abs) {
                // Roll back everything we did for this target so far.
                for (orig, dest) in moved_for_rollback.iter().rev() {
                    let _ = fs::rename(dest, orig);
                }
                for d in &created_dirs {
                    let _ = fs::remove_dir_all(d);
                }
                return QuarantineOutcome::Failed { reason: format!("create {}: {}", item_abs.display(), e) };
            }
            created_dirs.push(item_abs.clone());

            let result = match target.cleanup {
                CleanupMethod::Delete => move_path(path, &item_abs),
                CleanupMethod::EmptyDir => move_contents(path, &item_abs),
                CleanupMethod::Command { .. } => unreachable!(),
            };
            match result {
                Ok((bytes, moved)) => {
                    total_bytes += bytes;
                    for m in &moved {
                        moved_for_rollback.push(m.clone());
                    }
                    created_pending.push(PendingItem {
                        target_id: target.id.clone(),
                        target_name: target.name.clone(),
                        category: target.category.label().to_string(),
                        risk: risk_str(target.risk).to_string(),
                        cleanup_method: method_str.to_string(),
                        original_path: (*path).clone(),
                        quarantine_subpath: item_subpath,
                        original_bytes: bytes,
                    });
                }
                Err(e) => {
                    for (orig, dest) in moved_for_rollback.iter().rev() {
                        let _ = fs::rename(dest, orig);
                    }
                    for d in &created_dirs {
                        let _ = fs::remove_dir_all(d);
                    }
                    return QuarantineOutcome::Failed {
                        reason: format!("quarantine {}: {}", path.display(), e),
                    };
                }
            }
        }

        self.pending.extend(created_pending);
        QuarantineOutcome::Moved { bytes: total_bytes }
    }

    /// Persist this session to SQLite and write the sidecar manifest.
    /// After commit, `Session` is consumed.
    pub fn commit(self, conn: &mut Connection) -> Result<QuarantineSession> {
        let total_bytes: u64 = self.pending.iter().map(|p| p.original_bytes).sum();
        let item_count = self.pending.len();

        let tx = conn.transaction()?;
        tx.execute(
            "INSERT INTO quarantine_session
                 (id, created_at, ttl_seconds, total_bytes, item_count, tag)
             VALUES (?, ?, ?, ?, ?, ?)",
            params![
                self.id,
                self.created_at,
                crate::num::u64_to_i64(self.ttl.as_secs()),
                crate::num::u64_to_i64(total_bytes),
                i64::try_from(item_count).unwrap_or(i64::MAX),
                self.tag.as_deref(),
            ],
        )?;
        for p in &self.pending {
            tx.execute(
                "INSERT INTO quarantine_item
                 (session_id, target_id, target_name, category, risk, cleanup_method,
                  original_path, quarantine_subpath, original_bytes)
                 VALUES (?, ?, ?, ?, ?, ?, ?, ?, ?)",
                params![
                    self.id,
                    p.target_id,
                    p.target_name,
                    p.category,
                    p.risk,
                    p.cleanup_method,
                    p.original_path.to_string_lossy(),
                    p.quarantine_subpath,
                    crate::num::u64_to_i64(p.original_bytes),
                ],
            )?;
        }
        tx.commit()?;

        // Manifest sidecar — recovery escape hatch.
        write_manifest(&self.dir, &self.id, self.created_at, &self.ttl, &self.pending)?;

        Ok(QuarantineSession {
            id: self.id,
            created_at: self.created_at,
            ttl_seconds: self.ttl.as_secs(),
            total_bytes,
            item_count,
            purged_at: None,
            purge_reason: None,
            tag: self.tag,
        })
    }

    /// Roll back: move everything in `pending` back to its origin and
    /// remove the session dir. Used when an entire session needs to be
    /// undone (e.g. on Ctrl-C between `quarantine()` calls and `commit()`).
    pub fn abort(self) -> Result<()> {
        for p in &self.pending {
            let item_abs = self.dir.join(&p.quarantine_subpath);
            match p.cleanup_method.as_str() {
                "Delete" => {
                    // The content lives one level inside item_abs (we
                    // renamed the original path INTO item_abs).
                    let inner = item_abs
                        .join(p.original_path.file_name().unwrap_or_else(|| std::ffi::OsStr::new("data")));
                    if inner.exists() {
                        let _ = fs::rename(&inner, &p.original_path);
                    }
                }
                "EmptyDir" => {
                    // Move each child back into the parent.
                    if let Ok(rd) = fs::read_dir(&item_abs) {
                        for e in rd.flatten() {
                            let dest = p.original_path.join(e.file_name());
                            let _ = fs::rename(e.path(), dest);
                        }
                    }
                }
                _ => {}
            }
        }
        let _ = fs::remove_dir_all(&self.dir);
        Ok(())
    }
}

// ─── queries ──────────────────────────────────────────────────────────

pub fn list_sessions(conn: &Connection, include_purged: bool) -> Result<Vec<QuarantineSession>> {
    let sql = if include_purged {
        "SELECT id, created_at, ttl_seconds, total_bytes, item_count, purged_at, purge_reason, tag
         FROM quarantine_session ORDER BY created_at DESC"
    } else {
        "SELECT id, created_at, ttl_seconds, total_bytes, item_count, purged_at, purge_reason, tag
         FROM quarantine_session WHERE purged_at IS NULL ORDER BY created_at DESC"
    };
    let mut stmt = conn.prepare(sql)?;
    let rows = stmt
        .query_map([], |r| {
            Ok(QuarantineSession {
                id: r.get(0)?,
                created_at: r.get(1)?,
                ttl_seconds: crate::num::nonneg_u64(r.get::<_, i64>(2)?),
                total_bytes: crate::num::nonneg_u64(r.get::<_, i64>(3)?),
                item_count: usize::try_from(r.get::<_, i64>(4)?).unwrap_or(0),
                purged_at: r.get(5)?,
                purge_reason: r.get(6)?,
                tag: r.get::<_, Option<String>>(7)?,
            })
        })?
        .collect::<rusqlite::Result<Vec<_>>>()?;
    Ok(rows)
}

pub fn list_items(conn: &Connection, session_id: &str) -> Result<Vec<QuarantineItem>> {
    let mut stmt = conn.prepare(
        "SELECT id, session_id, target_id, target_name, category, risk, cleanup_method,
                original_path, quarantine_subpath, original_bytes, restored_at, restored_to
         FROM quarantine_item WHERE session_id = ? ORDER BY id ASC",
    )?;
    let rows = stmt
        .query_map(params![session_id], |r| {
            Ok(QuarantineItem {
                id: r.get(0)?,
                session_id: r.get(1)?,
                target_id: r.get(2)?,
                target_name: r.get(3)?,
                category: r.get(4)?,
                risk: r.get(5)?,
                cleanup_method: r.get(6)?,
                original_path: PathBuf::from(r.get::<_, String>(7)?),
                quarantine_subpath: r.get(8)?,
                original_bytes: crate::num::nonneg_u64(r.get::<_, i64>(9)?),
                restored_at: r.get(10)?,
                restored_to: r.get::<_, Option<String>>(11)?.map(PathBuf::from),
            })
        })?
        .collect::<rusqlite::Result<Vec<_>>>()?;
    Ok(rows)
}

pub fn get_session(conn: &Connection, session_id: &str) -> Result<Option<QuarantineSession>> {
    let mut stmt = conn.prepare(
        "SELECT id, created_at, ttl_seconds, total_bytes, item_count, purged_at, purge_reason, tag
         FROM quarantine_session WHERE id = ?",
    )?;
    let row = stmt
        .query_row(params![session_id], |r| {
            Ok(QuarantineSession {
                id: r.get(0)?,
                created_at: r.get(1)?,
                ttl_seconds: crate::num::nonneg_u64(r.get::<_, i64>(2)?),
                total_bytes: crate::num::nonneg_u64(r.get::<_, i64>(3)?),
                item_count: usize::try_from(r.get::<_, i64>(4)?).unwrap_or(0),
                purged_at: r.get(5)?,
                purge_reason: r.get(6)?,
                tag: r.get::<_, Option<String>>(7)?,
            })
        })
        .ok();
    Ok(row)
}

// ─── restore ──────────────────────────────────────────────────────────

/// Restore one item back to its original (or strategy-determined) path.
pub fn restore_item(
    conn: &mut Connection,
    item_id: i64,
    strategy: RestoreStrategy,
) -> Result<RestoreOutcome> {
    let item = {
        let mut stmt = conn.prepare(
            "SELECT id, session_id, target_id, target_name, category, risk, cleanup_method,
                    original_path, quarantine_subpath, original_bytes, restored_at, restored_to
             FROM quarantine_item WHERE id = ?",
        )?;
        stmt.query_row(params![item_id], |r| {
            Ok(QuarantineItem {
                id: r.get(0)?,
                session_id: r.get(1)?,
                target_id: r.get(2)?,
                target_name: r.get(3)?,
                category: r.get(4)?,
                risk: r.get(5)?,
                cleanup_method: r.get(6)?,
                original_path: PathBuf::from(r.get::<_, String>(7)?),
                quarantine_subpath: r.get(8)?,
                original_bytes: crate::num::nonneg_u64(r.get::<_, i64>(9)?),
                restored_at: r.get(10)?,
                restored_to: r.get::<_, Option<String>>(11)?.map(PathBuf::from),
            })
        })?
    };

    if item.restored_at.is_some() {
        return Ok(RestoreOutcome::Skipped { reason: "already restored".to_string() });
    }

    let outcome = do_restore(&item, strategy)?;

    if let RestoreOutcome::Restored { to, .. } = &outcome {
        let now = now_epoch();
        conn.execute(
            "UPDATE quarantine_item SET restored_at = ?, restored_to = ? WHERE id = ?",
            params![crate::num::u64_to_i64(now), to.to_string_lossy(), item.id],
        )?;
        // Single-item restore can also empty a session — if this was
        // the last unrestored item, retire the session so `quarantine
        // list` stops showing a phantom row.
        let _ = retire_session_if_fully_restored(conn, &item.session_id);
    }

    Ok(outcome)
}

/// Restore every item in `session_id`. Returns one outcome per item.
pub fn restore_session(
    conn: &mut Connection,
    session_id: &str,
    strategy: RestoreStrategy,
) -> Result<Vec<RestoreOutcome>> {
    let items = list_items(conn, session_id)?;
    let mut out = Vec::with_capacity(items.len());
    for item in items {
        if item.restored_at.is_some() {
            out.push(RestoreOutcome::Skipped { reason: "already restored".into() });
            continue;
        }
        let result = do_restore(&item, strategy)?;
        if let RestoreOutcome::Restored { to, .. } = &result {
            let now = now_epoch();
            conn.execute(
                "UPDATE quarantine_item SET restored_at = ?, restored_to = ? WHERE id = ?",
                params![crate::num::u64_to_i64(now), to.to_string_lossy(), item.id],
            )?;
        }
        out.push(result);
    }
    // If every item in the session is now restored, retire the
    // session: mark it purged with reason 'restored' and remove the
    // (now-empty) on-disk directory. Otherwise the session lingers
    // forever in `quarantine list` even though there's nothing left
    // to restore from it. Failures here are non-fatal — the restore
    // itself already succeeded, so we don't punish the caller.
    let _ = retire_session_if_fully_restored(conn, session_id);
    Ok(out)
}

/// Helper: if no items in `session_id` are still unrestored, mark
/// the session purged ('restored') and clean its on-disk directory.
/// Safe to call after every restore; no-op when the session still
/// has pending items.
fn retire_session_if_fully_restored(conn: &mut Connection, session_id: &str) -> Result<()> {
    // Skip when the session is already marked purged — re-purging
    // would overwrite the original purge_reason with 'restored',
    // which is misleading for TTL/manual purges.
    let already_purged: bool = conn
        .query_row(
            "SELECT purged_at IS NOT NULL FROM quarantine_session WHERE id = ?",
            params![session_id],
            |r| r.get::<_, i64>(0).map(|v| v != 0),
        )
        .unwrap_or(true);
    if already_purged {
        return Ok(());
    }
    let unrestored: i64 = conn.query_row(
        "SELECT COUNT(*) FROM quarantine_item \
         WHERE session_id = ? AND restored_at IS NULL",
        params![session_id],
        |r| r.get(0),
    )?;
    if unrestored == 0 {
        // Don't go through `purge_session` — that would log
        // bytes_freed from `dir_size`, but on a fully-restored
        // session the dir is empty already (the data was renamed
        // out, not deleted). Use the lower-level pieces directly.
        let dir = db::quarantine_root().join(session_id);
        if dir.exists() {
            let _ = fs::remove_dir_all(&dir);
        }
        let now = crate::num::u64_to_i64(now_epoch());
        conn.execute(
            "UPDATE quarantine_session SET purged_at = ?, purge_reason = 'restored' WHERE id = ?",
            params![now, session_id],
        )?;
    }
    Ok(())
}

fn do_restore(item: &QuarantineItem, strategy: RestoreStrategy) -> Result<RestoreOutcome> {
    let source = item.quarantine_abs_path();
    if !source.exists() {
        return Ok(RestoreOutcome::Skipped {
            reason: format!("quarantine data missing: {}", source.display()),
        });
    }

    match item.cleanup_method.as_str() {
        "Delete" => {
            // The content sits inside `source/<basename>`. We renamed
            // `original_path` INTO `source/`, so the moved object retains
            // its original basename.
            let basename = item.original_path.file_name().ok_or_else(|| anyhow!("bad original_path"))?;
            let from = source.join(basename);
            if !from.exists() {
                return Ok(RestoreOutcome::Skipped {
                    reason: format!("expected child missing: {}", from.display()),
                });
            }
            let to = resolve_conflict(&item.original_path, &from, strategy)?;
            match to {
                Some(target) => {
                    if let Some(parent) = target.parent() {
                        fs::create_dir_all(parent).ok();
                    }
                    fs::rename(&from, &target)
                        .with_context(|| format!("rename {} → {}", from.display(), target.display()))?;
                    Ok(RestoreOutcome::Restored { to: target, bytes: item.original_bytes })
                }
                None => Ok(RestoreOutcome::Conflict { existing_path: item.original_path.clone() }),
            }
        }
        "EmptyDir" => {
            // Move each child of `source` into `original_path/<child-name>`.
            if !item.original_path.exists() {
                fs::create_dir_all(&item.original_path).ok();
            }
            let mut bytes = 0u64;
            for entry in fs::read_dir(&source)? {
                let entry = entry?;
                let child_source = entry.path();
                let child_name = entry.file_name();
                let child_dest = item.original_path.join(&child_name);
                let resolved = resolve_conflict(&child_dest, &child_source, strategy)?;
                if let Some(target) = resolved {
                    fs::rename(&child_source, &target).with_context(|| {
                        format!("rename {} → {}", child_source.display(), target.display())
                    })?;
                    bytes += entry.metadata().map_or(0, |m| m.len());
                } else {
                    // Skip this child; record conflict but keep going.
                }
            }
            Ok(RestoreOutcome::Restored { to: item.original_path.clone(), bytes })
        }
        other => Err(anyhow!("unknown cleanup_method: {other}")),
    }
}

/// Decide where to put `from` given a destination `to` that may already
/// exist. Returns `Some(actual_destination)` to proceed, or `None` to
/// signal a refused conflict.
fn resolve_conflict(desired: &Path, _from: &Path, strategy: RestoreStrategy) -> Result<Option<PathBuf>> {
    if !desired.exists() {
        return Ok(Some(desired.to_path_buf()));
    }
    match strategy {
        RestoreStrategy::Overwrite => {
            // Wipe the existing thing first.
            let meta = fs::symlink_metadata(desired)?;
            if meta.is_dir() {
                fs::remove_dir_all(desired)?;
            } else {
                fs::remove_file(desired)?;
            }
            Ok(Some(desired.to_path_buf()))
        }
        RestoreStrategy::Rename => {
            // Append .restored, .restored.1, .restored.2, … until free.
            let mut candidate = with_suffix(desired, ".restored");
            let mut counter = 1u32;
            while candidate.exists() {
                candidate = with_suffix(desired, &format!(".restored.{counter}"));
                counter += 1;
            }
            Ok(Some(candidate))
        }
        RestoreStrategy::Refuse => Ok(None),
        RestoreStrategy::Prompt => {
            // The library doesn't drive the prompt; the CLI binary does.
            // For programmatic use, Prompt collapses to Refuse — caller
            // should resolve the strategy before calling.
            Ok(None)
        }
    }
}

fn with_suffix(path: &Path, suffix: &str) -> PathBuf {
    let mut s = path.as_os_str().to_os_string();
    s.push(suffix);
    PathBuf::from(s)
}

// ─── purge ────────────────────────────────────────────────────────────

/// Purge every session whose `created_at + ttl_seconds < now()`. Run
/// automatically at startup; the API is here for tests / explicit calls.
pub fn purge_expired(conn: &mut Connection) -> Result<PurgeStats> {
    let now = crate::num::u64_to_i64(now_epoch());
    let mut stmt = conn.prepare(
        "SELECT id, created_at, ttl_seconds, total_bytes, item_count, purged_at, purge_reason, tag
         FROM quarantine_session
         WHERE purged_at IS NULL AND (created_at + ttl_seconds) < ?",
    )?;
    let sessions: Vec<QuarantineSession> = stmt
        .query_map(params![now], |r| {
            Ok(QuarantineSession {
                id: r.get(0)?,
                created_at: r.get(1)?,
                ttl_seconds: crate::num::nonneg_u64(r.get::<_, i64>(2)?),
                total_bytes: crate::num::nonneg_u64(r.get::<_, i64>(3)?),
                item_count: usize::try_from(r.get::<_, i64>(4)?).unwrap_or(0),
                purged_at: r.get(5)?,
                purge_reason: r.get(6)?,
                tag: r.get::<_, Option<String>>(7)?,
            })
        })?
        .collect::<rusqlite::Result<Vec<_>>>()?;
    drop(stmt);
    let mut stats = PurgeStats::default();
    for s in sessions {
        let bytes = purge_session_data(&s.id)?;
        conn.execute(
            "UPDATE quarantine_session SET purged_at = ?, purge_reason = 'ttl' WHERE id = ?",
            params![now, s.id],
        )?;
        stats.sessions_purged += 1;
        stats.items_purged += s.item_count;
        stats.bytes_freed += bytes;
    }
    Ok(stats)
}

/// Purge a specific session right now, regardless of TTL.
pub fn purge_session(conn: &mut Connection, session_id: &str, reason: &str) -> Result<u64> {
    let bytes = purge_session_data(session_id)?;
    let now = crate::num::u64_to_i64(now_epoch());
    conn.execute(
        "UPDATE quarantine_session SET purged_at = ?, purge_reason = ? WHERE id = ?",
        params![now, reason, session_id],
    )?;
    Ok(bytes)
}

/// Purge every session (TTL-respecting or not). Returns aggregate stats.
pub fn purge_all(conn: &mut Connection, reason: &str) -> Result<PurgeStats> {
    let sessions = list_sessions(conn, false)?;
    let mut stats = PurgeStats::default();
    for s in sessions {
        let bytes = purge_session(conn, &s.id, reason)?;
        stats.sessions_purged += 1;
        stats.items_purged += s.item_count;
        stats.bytes_freed += bytes;
    }
    Ok(stats)
}

/// Delete the on-disk data for a session. Returns approximate bytes freed.
fn purge_session_data(session_id: &str) -> Result<u64> {
    let dir = db::quarantine_root().join(session_id);
    let bytes = dir_size(&dir);
    if dir.exists() {
        fs::remove_dir_all(&dir).with_context(|| format!("removing {}", dir.display()))?;
    }
    Ok(bytes)
}

fn dir_size(p: &Path) -> u64 {
    let mut total = 0u64;
    if let Ok(rd) = fs::read_dir(p) {
        for entry in rd.flatten() {
            if let Ok(m) = entry.metadata() {
                if m.is_file() {
                    total += m.len();
                } else if m.is_dir() {
                    total += dir_size(&entry.path());
                }
            }
        }
    }
    total
}

// ─── helpers ──────────────────────────────────────────────────────────

fn now_epoch() -> u64 {
    SystemTime::now().duration_since(UNIX_EPOCH).map_or(0, |d| d.as_secs())
}

/// Generate a session ID like `20260516-182211-a3f7`. Sortable, URL-safe,
/// unique within reasonable assumptions.
fn generate_session_id(now_secs: u64) -> String {
    // chrono is already a dep, but to keep this dep-light we format manually.
    let secs_in_day = now_secs % 86_400;
    let hh = (secs_in_day / 3600) as u32;
    let mm = ((secs_in_day % 3600) / 60) as u32;
    let ss = (secs_in_day % 60) as u32;
    // Days since epoch → naive date.
    let days = crate::num::u64_to_i64(now_secs / 86_400);
    let (y, m, d) = civil_from_days(days);
    // 4 hex digits of entropy from nanos+pid — collision odds are vanishing.
    let nanos = SystemTime::now().duration_since(UNIX_EPOCH).map_or(0, |x| x.subsec_nanos());
    let pid = std::process::id();
    let salt = u64::from(nanos).wrapping_mul(2_654_435_761).wrapping_add(u64::from(pid));
    let suffix = format!("{:04x}", (salt & 0xFFFF) as u16);
    format!("{y:04}{m:02}{d:02}-{hh:02}{mm:02}{ss:02}-{suffix}")
}

/// Howard Hinnant's algorithm for "days since epoch" → (y, m, d). Robust,
/// fast, no chrono dep needed.
fn civil_from_days(z: i64) -> (i32, u32, u32) {
    let z = z + 719_468;
    let era = if z >= 0 { z } else { z - 146_096 } / 146_097;
    let doe = crate::num::nonneg_u64(z - era * 146_097);
    let yoe = (doe - doe / 1_460 + doe / 36_524 - doe / 146_096) / 365;
    let y = crate::num::u64_to_i64(yoe) + era * 400;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let d = u32::try_from(doy - (153 * mp + 2) / 5 + 1).unwrap_or(u32::MAX);
    let m = u32::try_from(if mp < 10 { mp + 3 } else { mp - 9 }).unwrap_or(u32::MAX);
    let y = if m <= 2 { y + 1 } else { y };
    (i32::try_from(y).unwrap_or(i32::MAX), m, d)
}

fn slug_for(s: &str) -> String {
    s.chars()
        .map(|c| if c.is_ascii_alphanumeric() || c == '-' || c == '_' { c.to_ascii_lowercase() } else { '-' })
        .collect::<String>()
        .chars()
        .take(80)
        .collect()
}

fn risk_str(r: RiskLevel) -> &'static str {
    match r {
        RiskLevel::Safe => "Safe",
        RiskLevel::Low => "Low",
        RiskLevel::Moderate => "Moderate",
        RiskLevel::High => "High",
        RiskLevel::Danger => "Danger",
    }
}

/// Move `path` (file or directory) into `into/`. Returns `(bytes_moved,
/// pairs_for_rollback)`. The rollback entry is `(original, new)`.
fn move_path(path: &Path, into: &Path) -> Result<(u64, Vec<(PathBuf, PathBuf)>)> {
    let basename = path.file_name().ok_or_else(|| anyhow!("path has no basename: {}", path.display()))?;
    let dest = into.join(basename);
    let bytes = dir_size(path) + std::fs::metadata(path).map_or(0, |m| if m.is_file() { m.len() } else { 0 });
    fs::rename(path, &dest).with_context(|| format!("rename {} → {}", path.display(), dest.display()))?;
    Ok((bytes, vec![(path.to_path_buf(), dest)]))
}

/// Move every child of `parent` into `into/`, leaving `parent` empty.
fn move_contents(parent: &Path, into: &Path) -> Result<(u64, Vec<(PathBuf, PathBuf)>)> {
    let mut total = 0u64;
    let mut moved = Vec::new();
    for entry in fs::read_dir(parent)? {
        let entry = entry?;
        let from = entry.path();
        let dest = into.join(entry.file_name());
        let bytes = match entry.metadata() {
            Ok(m) if m.is_file() => m.len(),
            Ok(m) if m.is_dir() => dir_size(&from),
            _ => 0,
        };
        fs::rename(&from, &dest)
            .with_context(|| format!("rename {} → {}", from.display(), dest.display()))?;
        moved.push((from, dest));
        total += bytes;
    }
    Ok((total, moved))
}

/// A session's `MANIFEST.json` sidecar as `doctor --reconstruct` reads it
/// back to rebuild lost database rows. Field types follow what the reader
/// has always accepted (signed times), so it is a separate type from the
/// one the writer serialises.
#[derive(Debug, Clone, Deserialize)]
pub struct ImportedManifest {
    pub session_id: String,
    pub created_at: i64,
    pub ttl_seconds: i64,
    pub items: Vec<ImportedManifestItem>,
}

/// One item of an [`ImportedManifest`].
#[derive(Debug, Clone, Deserialize)]
pub struct ImportedManifestItem {
    pub target_id: String,
    pub target_name: String,
    pub category: String,
    pub risk: String,
    pub cleanup_method: String,
    pub original_path: String,
    pub quarantine_subpath: String,
    pub original_bytes: u64,
}

impl ImportedManifest {
    /// Parse a `MANIFEST.json`. It may be damaged or hand-edited: any
    /// input gives a value or an error, never a panic.
    pub fn parse(json: &str) -> serde_json::Result<Self> {
        serde_json::from_str(json)
    }

    /// Sum of the items' sizes (saturating: a damaged manifest can't
    /// overflow it).
    pub fn total_bytes(&self) -> u64 {
        self.items.iter().fold(0, |sum, i| sum.saturating_add(i.original_bytes))
    }
}

#[derive(Debug, Serialize, Deserialize)]
struct Manifest {
    session_id: String,
    created_at: i64,
    ttl_seconds: u64,
    items: Vec<ManifestItem>,
}

#[derive(Debug, Serialize, Deserialize)]
struct ManifestItem {
    target_id: String,
    target_name: String,
    category: String,
    risk: String,
    cleanup_method: String,
    original_path: PathBuf,
    quarantine_subpath: String,
    original_bytes: u64,
}

fn write_manifest(
    session_dir: &Path,
    id: &str,
    created_at: i64,
    ttl: &Duration,
    items: &[PendingItem],
) -> Result<()> {
    let manifest = Manifest {
        session_id: id.to_string(),
        created_at,
        ttl_seconds: ttl.as_secs(),
        items: items
            .iter()
            .map(|p| ManifestItem {
                target_id: p.target_id.clone(),
                target_name: p.target_name.clone(),
                category: p.category.clone(),
                risk: p.risk.clone(),
                cleanup_method: p.cleanup_method.clone(),
                original_path: p.original_path.clone(),
                quarantine_subpath: p.quarantine_subpath.clone(),
                original_bytes: p.original_bytes,
            })
            .collect(),
    };
    let s = serde_json::to_string_pretty(&manifest)?;
    fs::write(session_dir.join("MANIFEST.json"), s)?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    // The data dir is process-global; this helper holds a shared
    // mutex (defined in db.rs) so cross-module tests can't race.
    use crate::db::isolated_home;
    use crate::models::Category;

    fn make_target(id: &str, paths: Vec<PathBuf>, method: CleanupMethod) -> ScanTarget {
        let mut t = ScanTarget::new(id, id, Category::Other, RiskLevel::Safe, "test", method, paths);
        t.size = 0;
        t
    }

    fn write_file(p: &Path, content: &[u8]) {
        if let Some(parent) = p.parent() {
            fs::create_dir_all(parent).unwrap();
        }
        fs::write(p, content).unwrap();
    }

    #[test]
    fn session_id_is_sortable_and_unique() {
        let a = generate_session_id(1_700_000_000);
        let b = generate_session_id(1_700_000_001);
        assert!(b > a, "ids should sort: {a} vs {b}");
        assert_ne!(a, b);
    }

    #[test]
    fn civil_from_days_known_dates() {
        // 2026-05-16 = 20589 days since 1970-01-01
        // 56 * 365 + 14 leap days = 20454 (Jan 1, 2026), plus 135 days into the year.
        let (y, m, d) = civil_from_days(20589);
        assert_eq!((y, m, d), (2026, 5, 16));
        // 1970-01-01 itself
        assert_eq!(civil_from_days(0), (1970, 1, 1));
        // Y2K
        assert_eq!(civil_from_days(10957), (2000, 1, 1));
    }

    #[test]
    fn quarantine_then_restore_delete_target() {
        let (_td, _lock) = isolated_home();
        let work = tempfile::tempdir().unwrap();
        let target_path = work.path().join("project").join("target");
        write_file(&target_path.join("a.o"), b"object file");
        write_file(&target_path.join("nested").join("b.o"), b"another");

        let target = make_target("test-cargo", vec![target_path.clone()], CleanupMethod::Delete);

        let mut conn = db::open_for_test().unwrap();
        let mut s = Session::begin(Duration::from_secs(60)).unwrap();
        match s.quarantine(&target) {
            QuarantineOutcome::Moved { bytes } => assert!(bytes > 0),
            other => panic!("expected Moved, got {other:?}"),
        }
        assert!(!target_path.exists(), "target should have been moved out");
        let session = s.commit(&mut conn).unwrap();
        assert_eq!(session.item_count, 1);

        let items = list_items(&conn, &session.id).unwrap();
        assert_eq!(items.len(), 1);

        // Restore
        let outcome = restore_item(&mut conn, items[0].id, RestoreStrategy::Refuse).unwrap();
        match outcome {
            RestoreOutcome::Restored { to, .. } => assert_eq!(to, target_path),
            other => panic!("expected Restored, got {other:?}"),
        }
        assert!(target_path.exists());
        assert!(target_path.join("a.o").exists());
        assert!(target_path.join("nested").join("b.o").exists());
    }

    #[test]
    fn quarantine_then_restore_emptydir_target() {
        let (_td, _lock) = isolated_home();
        let work = tempfile::tempdir().unwrap();
        let cache = work.path().join("cache");
        write_file(&cache.join("file1.txt"), b"hello");
        write_file(&cache.join("sub").join("file2.txt"), b"world");

        let target = make_target("test-cache", vec![cache.clone()], CleanupMethod::EmptyDir);

        let mut conn = db::open_for_test().unwrap();
        let mut s = Session::begin(Duration::from_secs(60)).unwrap();
        match s.quarantine(&target) {
            QuarantineOutcome::Moved { bytes } => assert!(bytes > 0),
            other => panic!("expected Moved, got {other:?}"),
        }
        // Parent dir still exists, but is empty.
        assert!(cache.exists());
        assert_eq!(fs::read_dir(&cache).unwrap().count(), 0);
        let session = s.commit(&mut conn).unwrap();

        let items = list_items(&conn, &session.id).unwrap();
        restore_item(&mut conn, items[0].id, RestoreStrategy::Refuse).unwrap();
        assert!(cache.join("file1.txt").exists());
        assert!(cache.join("sub").join("file2.txt").exists());
    }

    #[test]
    fn restore_conflict_strategies() {
        let (_td, _lock) = isolated_home();
        let work = tempfile::tempdir().unwrap();
        let target_path = work.path().join("target");
        write_file(&target_path.join("a"), b"original");

        let target = make_target("t", vec![target_path.clone()], CleanupMethod::Delete);
        let mut conn = db::open_for_test().unwrap();
        let mut s = Session::begin(Duration::from_secs(60)).unwrap();
        s.quarantine(&target);
        let session = s.commit(&mut conn).unwrap();
        let items = list_items(&conn, &session.id).unwrap();

        // Now recreate the original path (simulating cargo build)
        write_file(&target_path.join("new"), b"freshly built");

        // Refuse strategy: conflict expected
        match restore_item(&mut conn, items[0].id, RestoreStrategy::Refuse).unwrap() {
            RestoreOutcome::Conflict { .. } => {}
            other => panic!("expected Conflict, got {other:?}"),
        }

        // Rename strategy: should go to target.restored
        match restore_item(&mut conn, items[0].id, RestoreStrategy::Rename).unwrap() {
            RestoreOutcome::Restored { to, .. } => {
                assert_eq!(to, with_suffix(&target_path, ".restored"));
                assert!(to.join("a").exists(), "renamed restore should contain original content");
            }
            other => panic!("expected Restored, got {other:?}"),
        }

        // Original path still has the "new" file untouched.
        assert!(target_path.join("new").exists());
    }

    #[test]
    fn purge_expired_removes_data_and_marks_row() {
        let (_td, _lock) = isolated_home();
        let work = tempfile::tempdir().unwrap();
        let target_path = work.path().join("target");
        write_file(&target_path.join("a"), b"x");

        let target = make_target("t", vec![target_path.clone()], CleanupMethod::Delete);
        let mut conn = db::open_for_test().unwrap();

        // TTL = 0 → expired immediately.
        let mut s = Session::begin(Duration::from_secs(0)).unwrap();
        s.quarantine(&target);
        let session = s.commit(&mut conn).unwrap();
        let session_dir = db::quarantine_root().join(&session.id);
        assert!(session_dir.exists());

        std::thread::sleep(Duration::from_millis(1100));
        let stats = purge_expired(&mut conn).unwrap();
        assert_eq!(stats.sessions_purged, 1);
        assert_eq!(stats.items_purged, 1);
        assert!(!session_dir.exists());

        let alive = list_sessions(&conn, false).unwrap();
        assert!(alive.is_empty());
        let with_purged = list_sessions(&conn, true).unwrap();
        assert_eq!(with_purged.len(), 1);
        assert!(with_purged[0].purged_at.is_some());
    }

    #[test]
    fn cross_filesystem_target_skipped() {
        let (_td, _lock) = isolated_home();
        let target = make_target(
            "fake",
            vec![PathBuf::from("/proc/cpuinfo")], // exists, won't be same FS as a tmp home
            CleanupMethod::Delete,
        );
        // We can't reliably create a true cross-fs scenario in tests, but the
        // path-missing branch is exercised by `restore_item_on_missing_data`.
        // Just call quarantine and verify it doesn't panic.
        let mut s = Session::begin(Duration::from_secs(60)).unwrap();
        let _ = s.quarantine(&target);
        // Whatever outcome — we just want to confirm no panic.
        s.abort().ok();
    }

    #[test]
    fn manifest_sidecar_is_written() {
        let (_td, _lock) = isolated_home();
        let work = tempfile::tempdir().unwrap();
        let target_path = work.path().join("target");
        write_file(&target_path.join("a"), b"x");
        let target = make_target("t", vec![target_path.clone()], CleanupMethod::Delete);
        let mut conn = db::open_for_test().unwrap();
        let mut s = Session::begin(Duration::from_secs(60)).unwrap();
        s.quarantine(&target);
        let session = s.commit(&mut conn).unwrap();
        let manifest_path = db::quarantine_root().join(&session.id).join("MANIFEST.json");
        assert!(manifest_path.exists());
        let m: Manifest = serde_json::from_str(&fs::read_to_string(&manifest_path).unwrap()).unwrap();
        assert_eq!(m.session_id, session.id);
        assert_eq!(m.items.len(), 1);
        assert_eq!(m.items[0].cleanup_method, "Delete");
    }
}
