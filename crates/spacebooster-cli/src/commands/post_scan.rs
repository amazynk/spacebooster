use anyhow::Result;
use owo_colors::OwoColorize;
use spacebooster_core::config as sb_config;

use crate::theme;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum PostScanAction {
    /// Pick items, then move them to quarantine (default when quarantine
    /// is enabled in config).
    Quarantine,
    /// Pick items, then delete them directly — no quarantine.
    Delete,
    /// Walk recommended items one-by-one with full context and a
    /// per-item decision (quarantine / delete / skip / quit). For
    /// users who'd rather think one decision at a time than face a
    /// 50-item multi-select.
    Guided,
    /// Like Guided, but pre-filters the visible set to targets flagged
    /// as growers since the last scan. Only offered when at least one
    /// such target exists.
    GuidedGrowers,
    /// Open the ncdu-style explorer over the raw big-folders ranking.
    /// Selections always go through quarantine (these are arbitrary
    /// user paths — direct-delete is too sharp).
    BigFolders,
    /// Skip cleanup; list and manage already-quarantined sessions.
    Browse,
    /// Exit without doing anything.
    Quit,
}

/// Post-scan menu. Returns the action plus the index the user landed
/// on so the caller can pass it back as `start_idx` next iteration —
/// that's how the cursor stays where the user left it instead of
/// snapping to the top on every re-display.
///
/// q / Esc / Ctrl-C all act as a fast-quit (equivalent to selecting
/// the "Quit" option) — keyboard shortcuts for users who don't want
/// to navigate to the Quit row.
/// How many items would `run_guided_cleanup` walk *right now*? The
/// menu uses this to hide the Guided option when there's nothing
/// left to triage — same gating approach as `n_growers` for the
/// bulk "Clean top growers" entry.
///
/// The filter set is intentionally a copy of the one inside
/// `run_guided_cleanup` (size threshold, `done_ids`, snoozes). If they
/// drift apart, the menu will lie — so any change to the guided
/// candidate set needs to be mirrored here.
pub(crate) fn count_guided_candidates(
    report: &spacebooster_core::models::ScanReport,
    done_ids: &[String],
) -> usize {
    let cfg_small = sb_config::Config::load().small_item_threshold_bytes;
    let risk_size_pairs: Vec<_> = report.targets.iter().map(|t| (t.risk, t.size)).collect();
    let mut visible_idx: Vec<usize> =
        crate::quips::visible_indices(risk_size_pairs.iter().copied(), /*show_all=*/ false);
    visible_idx.retain(|&i| report.targets[i].size >= cfg_small);
    visible_idx.retain(|&i| !done_ids.iter().any(|d| d == &report.targets[i].id));
    let snoozed_ids = spacebooster_core::db::active_snoozed_ids_for_root(&report.root);
    if !snoozed_ids.is_empty() {
        visible_idx.retain(|&i| !snoozed_ids.contains(&report.targets[i].id));
    }
    visible_idx.len()
}

pub(crate) fn post_scan_menu(
    quarantine_default: bool,
    start_idx: usize,
    n_guided: usize,
    n_growers: usize,
    n_quarantine_sessions: usize,
) -> Result<(PostScanAction, usize)> {
    // Make it explicit that "Quarantine cleanup" and "Direct delete"
    // both open the picker first — you ALWAYS choose what to clean.
    // Earlier wording read as if they acted on the full scan list
    // immediately, which is not the case.
    // All option labels render to the same visible width so the
    // dim "(…)" suffix lines up no matter how long each label is.
    // Previously we hand-tuned trailing spaces per row, which was
    // fragile — adding "Pick big folders → ⋯" put one row off by
    // a column.
    const LABEL_W: usize = 25;
    use std::io::IsTerminal;
    if !std::io::stdin().is_terminal() {
        return Ok((PostScanAction::Quit, 0));
    }
    theme::section("What would you like to do?");
    let opt = |emoji: &str, label: &str, hint: &str| -> String {
        let padded = console::pad_str(label, LABEL_W, console::Alignment::Left, None);
        format!("{}  {}  {}", emoji, padded, hint.bright_black())
    };
    // Build the option list dynamically so empty actions stay out
    // of the menu entirely (an "x items to walk through: zero" entry
    // would be cruel UI). Each push pairs the display row with the
    // action it dispatches to, so the index→action mapping below
    // doesn't need a parallel hardcoded switch.
    let mut options: Vec<String> = Vec::new();
    let mut actions: Vec<PostScanAction> = Vec::new();

    options.push(opt(
        "📦",
        "Pick items → Quarantine",
        "(opens picker; chosen items move to ~/.spacebooster/quarantine, restorable until TTL)",
    ));
    actions.push(PostScanAction::Quarantine);

    options.push(opt(
        "🗑 ",
        "Pick items → Delete",
        "(opens picker; chosen items go to the system Trash, not the Safety net)",
    ));
    actions.push(PostScanAction::Delete);

    if n_guided > 0 {
        let hint =
            format!("(walks {n_guided} item(s) one at a time with full context — you decide each one)");
        options.push(opt("🧭", "Guided cleanup", &hint));
        actions.push(PostScanAction::Guided);
    }

    if n_growers > 0 {
        let hint =
            format!("(guided cleanup over the {n_growers} target(s) that ballooned since your last scan)");
        options.push(opt("📈", "Clean top growers", &hint));
        actions.push(PostScanAction::GuidedGrowers);
    }

    options.push(opt(
        "📊",
        "Pick big items → ⋯",
        "(ncdu-style drill-down — files & folders; choose quarantine or delete at the end)",
    ));
    actions.push(PostScanAction::BigFolders);

    if n_quarantine_sessions > 0 {
        let hint =
            format!("(see what's already held — {n_quarantine_sessions} session(s) — restore or purge)");
        options.push(opt("🔍", "Browse quarantine", &hint));
        actions.push(PostScanAction::Browse);
    }

    options.push(opt("✗ ", "Quit", "(close — make no changes)"));
    actions.push(PostScanAction::Quit);
    // First visit: highlight the safest option configured in the user's
    // policy. Subsequent visits override this via `start_idx` so the
    // cursor lands on whatever they last picked.
    let initial = if start_idx == usize::MAX {
        usize::from(!quarantine_default)
    } else {
        // The option list size changes between visits as Guided /
        // Growers / Browse fade in or out. Clamp so a stale index
        // never lands past Quit.
        start_idx.min(options.len().saturating_sub(1))
    };
    // The Quit row is always last and isn't a "step into" — exclude
    // it from Right-arrow triggering so an accidental Right doesn't
    // exit the session.
    let quit_idx = actions.len() - 1;
    let pick = crate::picker::pick_single(
        "Choose an action",
        &options,
        initial,
        /*allow_back=*/ true,
        /*inline=*/ true,
        /*terminal_rows=*/ &[quit_idx],
    )?;
    // None = q / Esc / Ctrl-C → treat as the Quit option (last row).
    // Action comes from the parallel `actions` vec built above, so
    // hidden options simply don't have a slot — no index arithmetic
    // needed.
    let idx = pick.unwrap_or(quit_idx);
    let action = actions.get(idx).copied().unwrap_or(PostScanAction::Quit);
    Ok((action, idx))
}
