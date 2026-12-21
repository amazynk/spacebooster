//! Witty status messages that scale with what the scan actually found.
//!
//! Inputs:
//!   - `reclaimable`: total bytes the scan thinks it could free.
//!   - `disk_total`, `disk_free`: snapshot of the volume hosting the scan root.
//!
//! Output: a short, colourful one-liner intended to be printed right after
//! the summary table. The tone scales by *percentage of total disk*, not by
//! raw bytes, because "10 GB" means very different things on a 256 GB
//! laptop and a 4 TB workstation.

use std::path::Path;

use owo_colors::OwoColorize;
use sysinfo::{Disks, System};

/// Snapshot of the volume hosting `root`. Returns `(total, free)` in bytes.
/// Both zero means we couldn't tell (and the caller should silently degrade).
pub(crate) fn disk_snapshot(root: &Path) -> (u64, u64) {
    let _ = System::new();
    let disks = Disks::new_with_refreshed_list();
    let canon = std::fs::canonicalize(root).unwrap_or_else(|_| root.to_path_buf());
    let mut best: Option<(u64, u64, usize)> = None;
    for d in disks.list() {
        let mp = d.mount_point();
        if canon.starts_with(mp) {
            let depth = mp.components().count();
            if best.is_none_or(|(_, _, b)| depth > b) {
                best = Some((d.total_space(), d.available_space(), depth));
            }
        }
    }
    best.map_or((0, 0), |(t, f, _)| (t, f))
}

/// Produce a coloured one-line quip about the haul.
pub(crate) fn quip(reclaimable: u64, disk_total: u64, disk_free: u64) -> String {
    if reclaimable == 0 {
        return "Nothing actionable found. Either you're already a minimalist or you've \
                hidden the bodies somewhere clever."
            .bright_cyan()
            .to_string();
    }

    // No disk data → fall back to byte tiers.
    if disk_total == 0 {
        if reclaimable < 100 * MIB {
            return "A crumb. Snack-sized cleanup.".bright_black().to_string();
        } else if reclaimable < 5 * GIB {
            return "Modest haul. The fridge could use a wipe too.".bright_yellow().to_string();
        } else if reclaimable < 50 * GIB {
            return "Now we're talking. Pour a coffee before you press CLEAN.".bright_green().to_string();
        }
        return "Sit down. You may want to film this.".bright_magenta().bold().to_string();
    }

    let pct_total = (spacebooster_core::num::u64_to_f64(reclaimable)
        / spacebooster_core::num::u64_to_f64(disk_total))
        * 100.0;

    // The "more reclaimable than currently free" gag — picked from a
    // pool so two runs don't read identically. {PCT} → percentage with
    // one decimal, {FREE} → human-readable free bytes.
    if reclaimable > disk_free && disk_free > 0 {
        const POOL: &[&str] = &[
            "We found {PCT}% of your entire disk in regenerable junk — more than the {FREE} you \
             currently have free. Mathematics is offended.",
            "Reclaimable: {PCT}% of the disk. Free: {FREE}. You can double your headroom \
             without buying anything.",
            "{PCT}% of your disk could be regenerated on demand. That's more than the {FREE} \
             you have left — a parallel universe of free space, hiding in caches.",
            "There's more recoverable junk ({PCT}% of disk) than actual free space ({FREE}). \
             We need to talk about your workflow.",
            "Your reclaimable cache ({PCT}%) exceeds your free space ({FREE}). A reverse \
             entropy gradient. Impressive, in a worrying way.",
            "Free space: {FREE}. Reclaimable: {PCT}% of the whole disk. \
             You've been hoarding regenerable bytes like they're vintage wine.",
            "{PCT}% recoverable — more than the {FREE} currently free. \
             Somewhere a sysadmin is shedding a single proud tear.",
            "Reclaimable junk: {PCT}% of disk. Free space: {FREE}. The junk wins.",
        ];
        let serious = "Reclaimable space ({PCT}% of disk) exceeds the available free \
                       space ({FREE}).";
        let tmpl = spacebooster_core::humor::pick(POOL, serious);
        return tmpl
            .replace("{PCT}", &format!("{pct_total:.1}"))
            .replace("{FREE}", &humansize::format_size(disk_free, humansize::DECIMAL))
            .bright_magenta()
            .bold()
            .to_string();
    }

    if pct_total < 0.2 {
        format!(
            "Found {pct_total:.2}% of your disk in junk. Your disk is suspiciously tidy — \
             either you're a wizard or your IDE doesn't trust you with state."
        )
        .bright_cyan()
        .to_string()
    } else if pct_total < 1.0 {
        format!("{pct_total:.2}% of your disk. A few crumbs. Worth a click, not worth a parade.")
            .bright_black()
            .to_string()
    } else if pct_total < 5.0 {
        format!("{pct_total:.1}% of your disk reclaimable. A respectable warm-up.")
            .bright_yellow()
            .to_string()
    } else if pct_total < 15.0 {
        format!("{pct_total:.1}% of your entire disk is cache and build junk. Now we're talking.")
            .bright_green()
            .to_string()
    } else if pct_total < 35.0 {
        format!("{pct_total:.0}% of your disk is regenerable. You've been a busy little dev.")
            .bright_green()
            .bold()
            .to_string()
    } else if pct_total < 60.0 {
        format!(
            "{pct_total:.0}% of your disk is cache. Your laptop is technically a warehouse with \
             a keyboard glued on."
        )
        .bright_magenta()
        .bold()
        .to_string()
    } else {
        format!("{pct_total:.0}% of your disk is cache. We're not cleaning — we're performing an exorcism.")
            .on_red()
            .white()
            .bold()
            .to_string()
    }
}

const MIB: u64 = 1024 * 1024;
const GIB: u64 = 1024 * 1024 * 1024;

/// Decide which targets to *show* in the report. We hide HIGH/DANGER risk
/// entries whose size is negligible compared to the total haul — there's no
/// point alarming the user about a 200 MB Trash entry when the visible
/// cleanup is in the tens of gigabytes. The user can pass `--show-all` to
/// see every entry regardless.
///
/// Returns a vector of indices of the original list, preserving order.
pub(crate) fn visible_indices(
    sizes: impl IntoIterator<Item = (spacebooster_core::models::RiskLevel, u64)>,
    show_all: bool,
) -> Vec<usize> {
    let pairs: Vec<_> = sizes.into_iter().collect();
    if show_all {
        return (0..pairs.len()).collect();
    }
    let total: u64 = pairs.iter().map(|(_, s)| *s).sum();
    // Threshold: 2% of the total or 200 MiB, whichever is larger; floor at 200 MiB.
    let cap = spacebooster_core::num::f64_to_u64(spacebooster_core::num::u64_to_f64(total) * 0.02);
    let threshold = cap.max(200 * MIB);

    pairs
        .iter()
        .enumerate()
        .filter_map(|(i, (risk, size))| {
            use spacebooster_core::models::RiskLevel::{Danger, High};
            let small_and_scary = matches!(risk, High | Danger) && *size < threshold;
            if small_and_scary { None } else { Some(i) }
        })
        .collect()
}
