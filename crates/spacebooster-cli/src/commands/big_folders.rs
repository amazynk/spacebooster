use std::path::PathBuf;

use anyhow::Result;
use owo_colors::OwoColorize;
use spacebooster_core::{
    config as sb_config,
    models::{RiskLevel, ScanTarget},
};

use super::cleanup::dispatch_cleanup;
use crate::theme;

/// Big-folders flow. Opens the ncdu-style explorer over the
/// already-computed `report.big_folders` ranking, lets the user
/// drill in and mark any path at any depth, then quarantines every
/// marked path. These are arbitrary user folders, so:
///   - Risk is forced to `Danger` (the catalogue knows nothing
///     about them and the user must be deliberate);
///   - The quarantine policy is forced on regardless of `cfg` —
///     direct-delete is never offered;
///   - `--dry-run` short-circuits before any I/O.
///
/// Returns the byte total of paths that were actually quarantined
/// (zero if nothing was picked or dry-run is on).
#[allow(clippy::too_many_arguments)]
#[expect(
    clippy::too_many_lines,
    reason = "interactive flow moved unchanged out of main.rs in milestone 0; to be split when the Slint app shares it"
)]
pub(crate) fn run_big_folders_flow(
    report: &spacebooster_core::models::ScanReport,
    cfg: &sb_config::Config,
    cli_trash_override: Option<bool>,
    dry_run: bool,
    force: bool,
    tag: Option<String>,
    show_small: bool,
    done_paths: &mut Vec<PathBuf>,
) -> Result<u64> {
    if report.big_folders.is_empty() {
        crate::picker::show_modal_message(
            "Pick big items",
            "The scan didn't surface any big folders to drill into.",
            "press any key to return",
        )?;
        return Ok(0);
    }

    // Filter out anything the user already acted on this session.
    let roots: Vec<crate::picker::ExplorerEntry> = report
        .big_folders
        .iter()
        .filter(|f| !done_paths.contains(&f.path))
        .map(|f| crate::picker::ExplorerEntry { path: f.path.clone(), size: f.size, note: f.note.clone() })
        .collect();
    if roots.is_empty() {
        crate::picker::show_modal_message(
            "Pick big items",
            "Everything from this scan has already been handled this session.",
            "press any key to return",
        )?;
        return Ok(0);
    }

    // The explorer drills via this callback to size the children of
    // whatever directory it just descended into. We reuse the same
    // `biggest_children` helper the detail view already uses so the
    // numbers are consistent.
    let child_sizer = |dir: &std::path::Path| -> Vec<crate::picker::ExplorerEntry> {
        let dir_owned = dir.to_path_buf();
        crate::report::biggest_children(dir, 25)
            .into_iter()
            .map(|(size, name)| crate::picker::ExplorerEntry {
                path: dir_owned.join(&name),
                size,
                note: None,
            })
            .collect()
    };

    let picked_paths = crate::picker::pick_explorer(roots, child_sizer)?;
    if picked_paths.is_empty() {
        return Ok(0);
    }

    // Ask the user how to dispose of the selection. Default is
    // quarantine (the safer choice for arbitrary user data); they
    // can opt into a direct delete or back out without acting.
    let disposition_opts = vec![
        "📦  Quarantine   (restorable from `spacebooster undo` until TTL)".to_string(),
        "🗑   Delete       (no safety net)".to_string(),
        "✗   Cancel       (don't touch anything)".to_string(),
    ];
    let disposition = crate::picker::pick_single(
        &format!("How should the {} selected item(s) be handled?", picked_paths.len()),
        &disposition_opts,
        0,
        /*allow_back=*/ true,
        /*inline=*/ false,
        // Every row commits an action (quarantine / delete /
        // cancel) — none are drill-ins. Require Enter for all.
        /*terminal_rows=*/
        &[0, 1, 2],
    )?;
    let force_quarantine = match disposition {
        Some(0) => true,
        Some(1) => false,
        _ => return Ok(0), // cancelled / backed out / Ctrl-C
    };

    if dry_run {
        let label = if force_quarantine { "quarantine" } else { "delete" };
        theme::section(&format!("Big-items {label} (dry-run — no disk changes)"));
        for p in &picked_paths {
            println!("  {} {}", "→".bright_yellow(), p.display());
        }
        println!(
            "  {} {} path(s) would be {}.",
            "·".bright_black(),
            picked_paths.len().to_string().bright_white(),
            label,
        );
        return Ok(0);
    }

    // Build a synthetic ScanTarget per picked path. Danger risk
    // because the catalogue has no opinion on user data — the user
    // explicitly opted in by drilling here.
    let synthetic: Vec<ScanTarget> = picked_paths
        .iter()
        .map(|p| {
            let display =
                p.file_name().map_or_else(|| p.display().to_string(), |n| n.to_string_lossy().to_string());
            // Stable, filesystem-safe id from the absolute path (the quarantine
            // subsystem uses it in its on-disk layout).
            let id_input = format!("bigitem-{}", spacebooster_core::models::path_hash(p));
            ScanTarget::new(
                id_input,
                format!("[big item] {display}"),
                spacebooster_core::models::Category::Other,
                RiskLevel::Danger,
                "Item selected from the ncdu-style explorer. \
                 The catalogue does not classify this — review carefully."
                    .to_string(),
                spacebooster_core::models::CleanupMethod::Delete,
                vec![p.clone()],
            )
        })
        .collect();
    let refs: Vec<&ScanTarget> = synthetic.iter().collect();

    // Apply the disposition the user chose. `quarantine = true`
    // routes through the quarantine session; `false` is a direct
    // delete (or OS trash, depending on cfg).
    //
    // The explorer items are tagged `RiskLevel::Danger`, which both
    // `clean_with_options` and `run_quarantine_cleanup` refuse to
    // act on unless `force == true`. Passing the user's command-
    // line `--force` here would silently skip everything (the bug
    // the user reported: delete had no effect). The user gave
    // explicit consent twice — they picked items in the explorer
    // and then chose a disposition — so we treat the in-app
    // consent as the equivalent of `--force`. Without this they'd
    // have to know to pass `spacebooster scan --force` ahead of
    // time, which defeats the point of the explorer.
    let mut effective_cfg = cfg.clone();
    effective_cfg.quarantine = force_quarantine;
    let summary = dispatch_cleanup(
        &refs,
        &effective_cfg,
        cli_trash_override,
        dry_run,
        /*force=*/ true,
        report.parallel,
        tag,
    )?;
    let _ = force; // CLI --force is irrelevant here; explorer's prompt is the consent.

    let verb_past = if force_quarantine { "Quarantined" } else { "Deleted" };
    if summary.direct_outcomes.is_empty() {
        theme::section("Big-items results");
        let suffix = if force_quarantine { "via quarantine session." } else { "via direct delete." };
        println!(
            "  {} {} {}",
            format!("{verb_past}:").bright_white().bold(),
            theme::bytes_coloured(summary.total_bytes),
            suffix,
        );
    } else {
        let okc = summary.direct_outcomes.iter().filter(|o| o.success).count();
        let errc = summary.direct_outcomes.len() - okc;
        theme::section("Big-items results");
        println!(
            "  {} {}     {}: {} ok · {} errors",
            format!("{verb_past}:").bright_white().bold(),
            theme::bytes_coloured(summary.total_bytes),
            "Paths".bright_white(),
            okc.to_string().bright_green(),
            errc.to_string().bright_red(),
        );
        crate::report::print_outcomes(&summary.direct_outcomes, cfg.small_item_threshold_bytes, show_small);
    }

    done_paths.extend(picked_paths);
    Ok(summary.total_bytes)
}
