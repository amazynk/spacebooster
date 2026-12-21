use anyhow::Result;
use owo_colors::OwoColorize;
use spacebooster_core::{
    cleaner::{CleanOptions, clean_with_options},
    config as sb_config, db,
    models::{RiskLevel, ScanTarget},
    quarantine::{QuarantineOutcome, Session, SkipReason},
};

use super::browse::format_expiry;
use crate::theme;

/// What `dispatch_cleanup` produced. The direct-delete outcomes list
/// is empty in the quarantine path (the audit trail there is the
/// quarantine session row, not per-target outcomes).
pub(crate) struct DispatchSummary {
    pub(crate) total_bytes: u64,
    pub(crate) direct_outcomes: Vec<spacebooster_core::cleaner::CleanOutcome>,
}

/// Read free bytes on the filesystem hosting `root`. Returns `None`
/// when the platform layer can't tell us. Used before/after a cleanup
/// dispatch to compute the *actual* disk-space delta, which is then
/// compared against the bytes we claim to have freed.
pub(crate) fn free_bytes_for_root(root: &std::path::Path) -> Option<u64> {
    let (_, free) = crate::quips::disk_snapshot(root);
    if free == 0 { None } else { Some(free) }
}

/// "Freed less than expected" diagnostic. After a cleanup, compare the
/// bytes we *claim* to have freed against the actual delta reported
/// by the OS. When they disagree by a meaningful margin, surface a
/// one-line advisory explaining the most common cause.
///
/// Quiet by design — skipped for dry-runs, for tiny operations (<100
/// MiB), and when we couldn't read the free space at one or both
/// endpoints.
pub(crate) fn print_freed_diagnostic(
    root: &std::path::Path,
    reported_bytes: u64,
    was_quarantine: bool,
    dry_run: bool,
    free_before: Option<u64>,
) {
    if dry_run || reported_bytes < 100 * 1024 * 1024 {
        return;
    }
    let Some(before) = free_before else { return };
    let Some(after) = free_bytes_for_root(root) else {
        return;
    };
    // `after` should normally be ≥ `before` (files were removed).
    // If it's smaller, something else on disk grew during the
    // window — be lenient and treat as "couldn't measure".
    let actual_freed = after.saturating_sub(before);
    // Tolerate ±10% drift OR 200 MiB, whichever is larger. Any
    // running app writes a few MiB per second of normal use.
    let tolerance = std::cmp::max(reported_bytes / 10, 200 * 1024 * 1024);
    if actual_freed + tolerance >= reported_bytes {
        return;
    }
    let shortfall = reported_bytes - actual_freed;
    let advice = if was_quarantine {
        "items moved to quarantine on the same filesystem — they still occupy disk space \
         until the session expires or you purge it (`spacebooster purge`)."
    } else {
        "some files may still be held open by a running process — restart it or reboot \
         to reclaim the rest. macOS Time Machine and Windows VSS can also briefly \
         retain freed bytes."
    };
    println!();
    println!(
        "  {} freed {} on disk (reported {}, short by {}).",
        "ⓘ".bright_yellow(),
        theme::bytes_coloured(actual_freed),
        theme::bytes_coloured(reported_bytes),
        theme::bytes_coloured(shortfall).bright_yellow()
    );
    for line in crate::report::textwrap_lines(advice, 76) {
        println!("    {}", line.bright_black());
    }
}

/// Single entry point for "user picked these targets, go act on them."
/// Reads the quarantine policy from `cfg` and dispatches to either the
/// quarantine path or the direct-delete path. Every caller that owns a
/// list of picked targets should funnel through here so the policy
/// resolution lives in exactly one place.
#[allow(clippy::too_many_arguments)]
pub(crate) fn dispatch_cleanup(
    picked: &[&ScanTarget],
    cfg: &sb_config::Config,
    cli_trash_override: Option<bool>,
    dry_run: bool,
    force: bool,
    parallel: bool,
    tag: Option<String>,
) -> Result<DispatchSummary> {
    // Rows from the app's engine are cleaned the way the app cleans them; the rest (big
    // folders, sub-paths picked in a row's details) go the classic way below.
    let (engine, picked): (Vec<&ScanTarget>, Vec<&ScanTarget>) =
        picked.iter().partition(|t| crate::engine_scan::is_engine_row(&t.id));
    let mut engine_bytes = 0;
    if !engine.is_empty() {
        engine_bytes = crate::engine_scan::clean(
            &engine,
            cfg.quarantine,
            force,
            dry_run,
            cfg.quarantine_ttl,
            tag.clone(),
        )?;
    }
    if picked.is_empty() {
        return Ok(DispatchSummary { total_bytes: engine_bytes, direct_outcomes: Vec::new() });
    }
    let mut summary = dispatch_classic(&picked, cfg, cli_trash_override, dry_run, force, parallel, tag)?;
    summary.total_bytes += engine_bytes;
    Ok(summary)
}

#[allow(clippy::too_many_arguments)]
fn dispatch_classic(
    picked: &[&ScanTarget],
    cfg: &sb_config::Config,
    cli_trash_override: Option<bool>,
    dry_run: bool,
    force: bool,
    parallel: bool,
    tag: Option<String>,
) -> Result<DispatchSummary> {
    if cfg.quarantine && !dry_run {
        let total = run_quarantine_cleanup(picked, force, cfg.quarantine_ttl, parallel, tag)?;
        Ok(DispatchSummary { total_bytes: total, direct_outcomes: Vec::new() })
    } else {
        let use_trash = cfg.use_os_trash(cli_trash_override);
        theme::section(if dry_run {
            "Cleaning (dry-run — no disk changes)"
        } else if use_trash {
            "Cleaning (no quarantine — moving to OS trash)"
        } else if parallel {
            "Cleaning (no quarantine — direct delete, parallel · SSD)"
        } else {
            "Cleaning (no quarantine — direct delete)"
        });
        let opts = CleanOptions::default().with_os_trash(use_trash).with_parallel(parallel);
        let outcomes = clean_with_options(picked, dry_run, force, opts);
        let total = outcomes.iter().map(|o| o.bytes_freed).sum::<u64>();
        Ok(DispatchSummary { total_bytes: total, direct_outcomes: outcomes })
    }
}

/// Quarantine-mode cleanup: move each picked target into a single
/// quarantine session, falling back to direct delete for items the
/// quarantine layer can't accept (Command-method targets, cross-fs).
/// Returns the total bytes "freed" (quarantined + direct-deleted).
pub(crate) fn run_quarantine_cleanup(
    picked: &[&ScanTarget],
    force: bool,
    ttl: std::time::Duration,
    parallel: bool,
    tag: Option<String>,
) -> Result<u64> {
    let mut conn = db::open()?;
    let mut session = Session::begin(ttl)?;
    if let Some(t) = tag {
        session = session.with_tag(t);
    }

    theme::section(&format!("Quarantining selection ({})", session.id()));
    let mut quarantined_bytes: u64 = 0;
    let mut fallback: Vec<&ScanTarget> = Vec::new();
    let mut errs: usize = 0;

    for t in picked {
        if t.risk == RiskLevel::Danger && !force {
            println!(
                "  {} {} {}",
                "⚠".bright_yellow(),
                t.name.bright_cyan(),
                "(DANGER — skipped; rerun with --force)".bright_black()
            );
            continue;
        }
        match session.quarantine(t) {
            QuarantineOutcome::Moved { bytes } => {
                println!("  📦 {:>10}  {}", theme::human_bytes(bytes), t.name.bright_cyan());
                quarantined_bytes += bytes;
            }
            QuarantineOutcome::Skipped { reason } => match reason {
                SkipReason::CommandBased => {
                    // The tool will handle cleanup itself (cargo clean, etc.).
                    fallback.push(*t);
                }
                SkipReason::CrossFilesystem => {
                    // Renames would be slow copies — fall back to direct delete
                    // so the user's picked items don't silently survive.
                    println!(
                        "  {} {} {}",
                        "↘".bright_yellow(),
                        t.name.bright_cyan(),
                        "(different filesystem — falling back to direct delete)".bright_black()
                    );
                    fallback.push(*t);
                }
                SkipReason::PathMissing => {
                    println!(
                        "  {} {} {}",
                        "·".bright_black(),
                        t.name.bright_cyan(),
                        "(nothing on disk; skipped)".bright_black()
                    );
                }
            },
            QuarantineOutcome::Failed { reason } => {
                println!(
                    "  {} {} {}",
                    "✗".bright_red(),
                    t.name.bright_cyan(),
                    format!("({reason})").bright_red()
                );
                errs += 1;
            }
        }
    }

    // Commit the session even if some items fell back — they're tracked
    // separately. If the session ends up empty (everything fell back), we
    // still write an empty session row so the user has the audit trail.
    let info = session.commit(&mut conn)?;
    println!();
    println!(
        "  {} session {} held until {}",
        "✓".bright_green(),
        info.id.bright_cyan(),
        format_expiry(info.expires_at()).bright_white()
    );
    println!(
        "  {} {} across {} item(s); {} errors",
        "Quarantined:".bright_white().bold(),
        theme::bytes_coloured(info.total_bytes),
        info.item_count.to_string().bright_white(),
        errs.to_string().bright_red(),
    );

    // Run the fallback targets through the regular cleaner (handles tool
    // commands and cross-fs direct deletes).
    let mut fallback_bytes: u64 = 0;
    if !fallback.is_empty() {
        theme::section("Fallback (tool commands and cross-fs targets)");
        let opts = CleanOptions::default().with_parallel(parallel);
        let outcomes = clean_with_options(&fallback, false, force, opts);
        let cfg = sb_config::Config::load();
        crate::report::print_outcomes(&outcomes, cfg.small_item_threshold_bytes, false);
        fallback_bytes = outcomes.iter().map(|o| o.bytes_freed).sum();
    }

    println!();
    println!(
        "  {} {} (quarantined + direct cleanup)",
        "Total freed:".bright_white().bold(),
        theme::bytes_coloured(quarantined_bytes + fallback_bytes)
    );
    Ok(quarantined_bytes + fallback_bytes)
}
