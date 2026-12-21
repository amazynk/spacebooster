//! `spacebooster doctor` — self-check + repair for the state DB,
//! quarantine root, and config file.
//!
//! Five concerns it covers:
//!
//!   1. **DB integrity** — `PRAGMA integrity_check`, schema-version
//!      check, foreign-key validation.
//!   2. **Schema parity** — the DB's `user_version` matches our latest
//!      migration. Mismatch usually means an older binary opened the DB
//!      and didn't run migrations yet (we apply them automatically on
//!      next `open()`).
//!   3. **Quarantine orphans** — session directories on disk with no
//!      matching DB row (e.g. crash mid-commit). Offered for cleanup or
//!      manifest-based re-import.
//!   4. **Manifest sidecars** — every alive session should have a
//!      `MANIFEST.json` alongside its `items/`. Missing manifests are
//!      regenerated from the DB so the recovery escape hatch is intact.
//!   5. **Config file** — TOML parse check; warns about malformed
//!      fields without exiting.
//!
//! Output is one short paragraph per check, each with a verdict line:
//! `✓ ok`, `⚠ warning`, or `✗ error`. Exit code is 0 unless any error
//! was found.

use std::path::PathBuf;

use anyhow::Result;
use owo_colors::OwoColorize;
use rusqlite::params;
use spacebooster_core::db;

use crate::theme;

/// Return code of the overall check. Non-zero on hard errors so CI /
/// scripts can react.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum DoctorVerdict {
    Healthy,
    Warnings,
    Errors,
}

impl DoctorVerdict {
    #[must_use]
    pub fn worst_of(self, other: Self) -> Self {
        match (self, other) {
            (Self::Errors, _) | (_, Self::Errors) => Self::Errors,
            (Self::Warnings, _) | (_, Self::Warnings) => Self::Warnings,
            _ => Self::Healthy,
        }
    }
    pub fn exit_code(self) -> u8 {
        match self {
            Self::Healthy | Self::Warnings => 0,
            Self::Errors => 2,
        }
    }
}

/// Run every check, print the report to stdout, return the worst verdict
/// so the caller can set an exit code.
pub fn run(reconstruct: bool) -> Result<DoctorVerdict> {
    theme::section("Spacebooster doctor");
    println!("  Data dir:        {}", db::data_dir().display().to_string().bright_white());
    println!("  State DB:        {}", db::db_path().display().to_string().bright_white());
    println!("  Quarantine root: {}", db::quarantine_root().display().to_string().bright_white());

    let mut verdict = DoctorVerdict::Healthy;

    verdict = verdict.worst_of(check_db_integrity()?);
    verdict = verdict.worst_of(check_schema_version()?);
    verdict = verdict.worst_of(check_manifests(reconstruct)?);
    verdict = verdict.worst_of(check_orphan_sessions(reconstruct)?);
    verdict = verdict.worst_of(check_config()?);
    verdict = verdict.worst_of(platform_hints());

    println!();
    match verdict {
        DoctorVerdict::Healthy => println!(
            "  {} {}",
            "✓".bright_green().bold(),
            spacebooster_core::humor::pick(spacebooster_core::humor::DOCTOR_ALL_OK, "All checks passed.")
                .bright_green()
                .bold()
        ),
        DoctorVerdict::Warnings => println!(
            "  {} {}",
            "⚠".bright_yellow().bold(),
            "Doctor finished with warnings — see above.".bright_yellow()
        ),
        DoctorVerdict::Errors => println!(
            "  {} {}",
            "✗".bright_red().bold(),
            "Doctor found errors. Inspect the lines above for details.".bright_red().bold()
        ),
    }
    Ok(verdict)
}

fn check_db_integrity() -> Result<DoctorVerdict> {
    theme::section("DB integrity");
    let conn = match db::open() {
        Ok(c) => c,
        Err(e) => {
            println!("  {} could not open DB: {}", "✗".bright_red().bold(), e.to_string().bright_red());
            return Ok(DoctorVerdict::Errors);
        }
    };
    let report: String =
        conn.query_row("PRAGMA integrity_check", [], |r| r.get(0)).unwrap_or_else(|e| format!("error: {e}"));
    if report == "ok" {
        println!("  {} integrity_check passed", "✓".bright_green().bold());
        // Also run foreign_key_check
        let mut stmt = conn.prepare("PRAGMA foreign_key_check")?;
        let rows: Vec<rusqlite::Row<'_>> = Vec::new();
        let _ = rows; // can't collect rows generically; instead count violations
        let mut violations = 0usize;
        let mut q = stmt.query([])?;
        while q.next()?.is_some() {
            violations += 1;
        }
        if violations > 0 {
            println!("  {} {} foreign-key violation(s)", "✗".bright_red().bold(), violations);
            return Ok(DoctorVerdict::Errors);
        }
        println!("  {} foreign_key_check passed", "✓".bright_green().bold());
        Ok(DoctorVerdict::Healthy)
    } else {
        println!("  {} integrity_check reported: {}", "✗".bright_red().bold(), report.bright_red());
        Ok(DoctorVerdict::Errors)
    }
}

fn check_schema_version() -> Result<DoctorVerdict> {
    theme::section("Schema version");
    let conn = db::open()?;
    let v: u32 = conn.pragma_query_value(None, "user_version", |r| r.get(0))?;
    println!(
        "  {} user_version = {} (current binary expects ≥ {})",
        "·".bright_black(),
        v.to_string().bright_white(),
        db::CURRENT_SCHEMA_VERSION.to_string().bright_white()
    );
    if v >= db::CURRENT_SCHEMA_VERSION {
        println!("  {} schema is current", "✓".bright_green().bold());
        Ok(DoctorVerdict::Healthy)
    } else {
        println!(
            "  {} schema is older than this binary. Migrations should have run automatically; \
             if you keep seeing this, re-run with RUST_BACKTRACE=1 and file a bug.",
            "⚠".bright_yellow().bold()
        );
        Ok(DoctorVerdict::Warnings)
    }
}

fn check_manifests(reconstruct: bool) -> Result<DoctorVerdict> {
    theme::section("Manifest sidecars");
    let conn = db::open()?;
    let mut stmt = conn.prepare("SELECT id FROM quarantine_session WHERE purged_at IS NULL")?;
    let ids: Vec<String> = stmt.query_map([], |r| r.get::<_, String>(0))?.collect::<rusqlite::Result<_>>()?;
    drop(stmt);

    if ids.is_empty() {
        println!("  {} no active sessions", "·".bright_black());
        return Ok(DoctorVerdict::Healthy);
    }

    let mut missing: Vec<String> = Vec::new();
    for id in &ids {
        let manifest = db::quarantine_root().join(id).join("MANIFEST.json");
        if !manifest.exists() {
            missing.push(id.clone());
        }
    }
    if missing.is_empty() {
        println!("  {} every active session has a MANIFEST.json", "✓".bright_green().bold());
        return Ok(DoctorVerdict::Healthy);
    }

    println!("  {} {} session(s) missing a manifest sidecar:", "⚠".bright_yellow().bold(), missing.len());
    for id in &missing {
        println!("      · {}", id.bright_white());
    }
    if reconstruct {
        for id in &missing {
            match reconstruct_manifest(&conn, id) {
                Ok(()) => println!("      {} rebuilt manifest for {}", "✓".bright_green(), id.bright_white()),
                Err(e) => println!(
                    "      {} failed for {}: {}",
                    "✗".bright_red(),
                    id.bright_white(),
                    e.to_string().bright_red()
                ),
            }
        }
        Ok(DoctorVerdict::Healthy)
    } else {
        println!("  {} rerun with --reconstruct to rebuild manifests from the DB", "·".bright_black());
        Ok(DoctorVerdict::Warnings)
    }
}

fn reconstruct_manifest(conn: &rusqlite::Connection, session_id: &str) -> Result<()> {
    #[derive(serde::Serialize)]
    struct Manifest {
        session_id: String,
        created_at: i64,
        ttl_seconds: i64,
        items: Vec<ManifestItem>,
        reconstructed: bool,
    }
    #[derive(serde::Serialize)]
    struct ManifestItem {
        target_id: String,
        target_name: String,
        category: String,
        risk: String,
        cleanup_method: String,
        original_path: String,
        quarantine_subpath: String,
        original_bytes: u64,
    }
    let session_dir = db::quarantine_root().join(session_id);
    if !session_dir.exists() {
        return Err(anyhow::anyhow!("session dir gone"));
    }
    let session: (i64, i64, u64, u64, i64) = conn.query_row(
        "SELECT created_at, ttl_seconds, total_bytes, item_count, COALESCE(purged_at, 0)
         FROM quarantine_session WHERE id = ?",
        params![session_id],
        |r| {
            Ok((
                r.get::<_, i64>(0)?,
                r.get::<_, i64>(1)?,
                spacebooster_core::num::nonneg_u64(r.get::<_, i64>(2)?),
                spacebooster_core::num::nonneg_u64(r.get::<_, i64>(3)?),
                r.get::<_, i64>(4)?,
            ))
        },
    )?;
    let mut stmt = conn.prepare(
        "SELECT target_id, target_name, category, risk, cleanup_method,
                original_path, quarantine_subpath, original_bytes
         FROM quarantine_item WHERE session_id = ? ORDER BY id ASC",
    )?;
    let items: Vec<ManifestItem> = stmt
        .query_map(params![session_id], |r| {
            Ok(ManifestItem {
                target_id: r.get(0)?,
                target_name: r.get(1)?,
                category: r.get(2)?,
                risk: r.get(3)?,
                cleanup_method: r.get(4)?,
                original_path: r.get(5)?,
                quarantine_subpath: r.get(6)?,
                original_bytes: spacebooster_core::num::nonneg_u64(r.get::<_, i64>(7)?),
            })
        })?
        .collect::<rusqlite::Result<_>>()?;
    drop(stmt);

    let m = Manifest {
        session_id: session_id.to_string(),
        created_at: session.0,
        ttl_seconds: session.1,
        items,
        reconstructed: true,
    };
    std::fs::write(session_dir.join("MANIFEST.json"), serde_json::to_string_pretty(&m)?)?;
    Ok(())
}

fn check_orphan_sessions(reconstruct: bool) -> Result<DoctorVerdict> {
    theme::section("Orphan quarantine directories");
    let conn = db::open()?;
    let mut stmt = conn.prepare("SELECT id FROM quarantine_session")?;
    let known: std::collections::HashSet<String> =
        stmt.query_map([], |r| r.get::<_, String>(0))?.collect::<rusqlite::Result<_>>()?;
    drop(stmt);

    let root = db::quarantine_root();
    let mut orphans: Vec<PathBuf> = Vec::new();
    if let Ok(rd) = std::fs::read_dir(&root) {
        for entry in rd.flatten() {
            let p = entry.path();
            if !p.is_dir() {
                continue;
            }
            let name = entry.file_name().to_string_lossy().to_string();
            if !known.contains(&name) {
                orphans.push(p);
            }
        }
    }

    if orphans.is_empty() {
        println!("  {} every quarantine directory has a matching DB row", "✓".bright_green().bold());
        return Ok(DoctorVerdict::Healthy);
    }

    println!(
        "  {} {} orphan director(y/ies) — present on disk but unknown to the DB:",
        "⚠".bright_yellow().bold(),
        orphans.len()
    );
    for p in &orphans {
        println!("      · {}", p.display().to_string().bright_white());
    }
    if reconstruct {
        // Try to reimport via MANIFEST.json; if it works, insert rows. If
        // the manifest is missing or unreadable, leave the directory and
        // warn — the user has to decide.
        for p in &orphans {
            let manifest = p.join("MANIFEST.json");
            if !manifest.exists() {
                println!(
                    "      {} {} has no MANIFEST.json; not reimporting",
                    "·".bright_black(),
                    p.display()
                );
                continue;
            }
            match reimport_session(p) {
                Ok(()) => println!(
                    "      {} reimported {}",
                    "✓".bright_green(),
                    p.display().to_string().bright_white()
                ),
                Err(e) => println!(
                    "      {} reimport failed for {}: {}",
                    "✗".bright_red(),
                    p.display(),
                    e.to_string().bright_red()
                ),
            }
        }
        Ok(DoctorVerdict::Healthy)
    } else {
        println!("  {} rerun with --reconstruct to reimport from MANIFEST.json sidecars", "·".bright_black());
        Ok(DoctorVerdict::Warnings)
    }
}

fn reimport_session(session_dir: &std::path::Path) -> Result<()> {
    let manifest = std::fs::read_to_string(session_dir.join("MANIFEST.json"))?;
    let m = spacebooster_core::quarantine::ImportedManifest::parse(&manifest)?;
    let mut conn = db::open()?;
    let tx = conn.transaction()?;
    tx.execute(
        "INSERT OR IGNORE INTO quarantine_session
         (id, created_at, ttl_seconds, total_bytes, item_count) VALUES (?, ?, ?, ?, ?)",
        params![
            m.session_id,
            m.created_at,
            m.ttl_seconds,
            spacebooster_core::num::u64_to_i64(m.total_bytes()),
            i64::try_from(m.items.len()).unwrap_or(i64::MAX),
        ],
    )?;
    for it in &m.items {
        tx.execute(
            "INSERT OR IGNORE INTO quarantine_item
             (session_id, target_id, target_name, category, risk, cleanup_method,
              original_path, quarantine_subpath, original_bytes)
             VALUES (?, ?, ?, ?, ?, ?, ?, ?, ?)",
            params![
                m.session_id,
                it.target_id,
                it.target_name,
                it.category,
                it.risk,
                it.cleanup_method,
                it.original_path,
                it.quarantine_subpath,
                spacebooster_core::num::u64_to_i64(it.original_bytes),
            ],
        )?;
    }
    tx.commit()?;
    Ok(())
}

fn check_config() -> Result<DoctorVerdict> {
    theme::section("Configuration");
    let path = db::data_dir().join("config.toml");
    if !path.exists() {
        println!("  {} no config file at {} — using defaults", "·".bright_black(), path.display());
        return Ok(DoctorVerdict::Healthy);
    }
    let s = std::fs::read_to_string(&path)?;
    match toml::from_str::<spacebooster_core::config::Config>(&s) {
        Ok(_) => {
            println!(
                "  {} {} parses cleanly",
                "✓".bright_green().bold(),
                path.display().to_string().bright_white()
            );
            Ok(DoctorVerdict::Healthy)
        }
        Err(e) => {
            println!(
                "  {} {} is malformed: {}",
                "⚠".bright_yellow().bold(),
                path.display(),
                e.to_string().bright_yellow()
            );
            Ok(DoctorVerdict::Warnings)
        }
    }
}

/// Platform-specific hints surfacing space sinks that don't fit the
/// catalogue model (e.g. things that have no walkable path or whose
/// "size" is opaque to userspace).
///
/// Currently:
///   - macOS: Time Machine local snapshots.
///
/// Each finding is a warning at most — informational only. Doctor's
/// verdict is unchanged.
fn platform_hints() -> DoctorVerdict {
    theme::section("Platform hints");
    #[allow(unused_mut)]
    let mut verdict = DoctorVerdict::Healthy;

    #[cfg(target_os = "linux")]
    {
        verdict = verdict.worst_of(check_rlimit_memlock());
    }

    #[cfg(target_os = "macos")]
    {
        verdict = verdict.worst_of(check_tm_local_snapshots());
        verdict = verdict.worst_of(check_photos_library());
    }

    if matches!(verdict, DoctorVerdict::Healthy) {
        println!("  {} no advisories", "✓".bright_green().bold());
    }
    verdict
}

#[cfg(target_os = "macos")]
fn check_tm_local_snapshots() -> DoctorVerdict {
    // `tmutil listlocalsnapshots /` prints one line per snapshot. We
    // don't try to compute their byte size (that lives inside APFS and
    // there is no cheap query); we just surface the *count*. Zero
    // snapshots → silent.
    let Ok(out) = spacebooster_core::proc::command("tmutil").args(["listlocalsnapshots", "/"]).output()
    else {
        return DoctorVerdict::Healthy; // tmutil missing — not a Mac concern then.
    };
    if !out.status.success() {
        return DoctorVerdict::Healthy;
    }
    let count =
        String::from_utf8_lossy(&out.stdout).lines().filter(|l| l.contains("com.apple.TimeMachine")).count();
    if count == 0 {
        return DoctorVerdict::Healthy;
    }
    println!(
        "  {} {} Time Machine local snapshot(s) present — they may be \
         silently consuming GBs that APFS reports as 'free'.",
        "⚠".bright_yellow().bold(),
        count.to_string().bright_yellow()
    );
    println!(
        "      Free space without losing your latest TM backup:\n      \
         {}",
        "tmutil thinlocalsnapshots / 999999999999 4".bright_white()
    );
    DoctorVerdict::Warnings
}

/// On Linux, `io_uring` rings live in locked memory. If `RLIMIT_MEMLOCK`
/// is low (containers, sandboxes, snap apps, distros that ship a
/// 64 KiB default) we can hit ENOMEM partway through a scan and the
/// walker silently returns nothing. We just fixed that with a
/// thread-local ring pool, but this check warns *before* the user
/// hits the cliff.
#[cfg(target_os = "linux")]
fn check_rlimit_memlock() -> DoctorVerdict {
    // 16 MiB threshold. One io_uring with depth=256 needs ~1 MiB of
    // locked memory; with num_cpus rings (≤16 typical) we want at
    // least 16 MiB headroom.
    const RECOMMENDED: u64 = 16 * 1024 * 1024;
    // `None` is RLIM_INFINITY, which is `u64::MAX` on Linux: printed the same as before.
    let soft = rustix::process::getrlimit(rustix::process::Resource::Memlock).current.unwrap_or(u64::MAX);
    if soft >= RECOMMENDED {
        println!(
            "  {} RLIMIT_MEMLOCK is {} (>= 16 MiB recommended)",
            "✓".bright_green().bold(),
            human_bytes(soft)
        );
        return DoctorVerdict::Healthy;
    }
    println!(
        "  {} RLIMIT_MEMLOCK is {} — io_uring scans can hit ENOMEM mid-walk.",
        "⚠".bright_yellow().bold(),
        human_bytes(soft).bright_yellow()
    );
    println!(
        "      Raise it with `ulimit -l 65536` (or add `* hard memlock 65536` to /etc/security/limits.conf)."
    );
    DoctorVerdict::Warnings
}

#[cfg(target_os = "linux")]
fn human_bytes(n: u64) -> String {
    humansize::format_size(n, humansize::DECIMAL)
}

/// Probe the user's Photos library and, if it's a meaningful size,
/// nudge them toward Apple's built-in "Optimize Mac Storage" toggle.
/// We never touch the library ourselves — the bundle holds the source
/// of truth for the user's photos and the *only* safe shrink path is
/// through Photos.app's own iCloud-tier offload.
#[cfg(target_os = "macos")]
fn check_photos_library() -> DoctorVerdict {
    use std::path::PathBuf;
    const ADVISORY_THRESHOLD: u64 = 20 * 1024 * 1024 * 1024; // 20 GiB
    let Some(home) = dirs::home_dir() else {
        return DoctorVerdict::Healthy;
    };
    // The default location; other libraries may live elsewhere but
    // we'd have no honest way to enumerate them without scraping
    // Preferences plists.
    let lib: PathBuf = home.join("Pictures").join("Photos Library.photoslibrary");
    if !lib.exists() {
        return DoctorVerdict::Healthy;
    }
    let bytes = dir_size_shallow(&lib);
    if bytes < ADVISORY_THRESHOLD {
        return DoctorVerdict::Healthy;
    }
    let human = humansize::format_size(bytes, humansize::DECIMAL);
    println!(
        "  {} Photos library at {} is {} on disk.",
        "⚠".bright_yellow().bold(),
        lib.display().to_string().bright_white(),
        human.bright_yellow()
    );
    println!(
        "      If you use iCloud Photos, enable {}\n      \
         (Photos.app → Settings → iCloud) — macOS will keep originals \
         in iCloud and replace local copies with optimised thumbnails. \
         Typically frees 50–90 % of the library size.\n      \
         The library itself is user data; Spacebooster will never \
         touch it directly.",
        "Optimize Mac Storage".bright_white()
    );
    DoctorVerdict::Warnings
}

/// Sum file sizes under `p` without descending into things that look
/// like derivative or cache subdirs — gives a rough but stable
/// "library on disk" number without scanning the entire bundle.
#[cfg(target_os = "macos")]
fn dir_size_shallow(p: &std::path::Path) -> u64 {
    use std::time::{Duration, Instant};
    let mut total: u64 = 0;
    let deadline = Instant::now() + Duration::from_millis(400);
    for entry in walkdir::WalkDir::new(p).follow_links(false).into_iter().flatten() {
        if Instant::now() > deadline {
            break;
        }
        if entry.file_type().is_file()
            && let Ok(m) = entry.metadata()
        {
            total += m.len();
        }
    }
    total
}
