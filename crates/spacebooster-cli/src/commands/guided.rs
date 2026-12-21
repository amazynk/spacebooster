use anyhow::Result;
use owo_colors::OwoColorize;
use spacebooster_core::{config as sb_config, models::ScanTarget};

use super::cleanup::dispatch_cleanup;
use crate::theme;

/// Guided cleanup — walk the recommended-to-clean items one at a
/// time, showing a card per item (size, risk, category, last-used,
/// cleanup method, description, "why this is suggested") and a
/// per-item decision: Quarantine / Delete / Skip / Quit.
///
/// Items are presented in opportunity order so the highest-payoff
/// candidates come first; the user can quit at any point with what
/// they've already approved already applied. Each per-item choice
/// dispatches immediately — there's no "go back" — but the user
/// can re-enter guided mode from the menu and the items they
/// already acted on (or chose to skip) are tracked in `done_ids`
/// so they don't reappear.
#[allow(clippy::too_many_arguments)]
#[expect(
    clippy::too_many_lines,
    reason = "interactive flow moved unchanged out of main.rs in milestone 0; to be split when the Slint app shares it"
)]
pub(crate) fn run_guided_cleanup(
    report: &spacebooster_core::models::ScanReport,
    cfg: &sb_config::Config,
    cli_trash_override: Option<bool>,
    dry_run: bool,
    force: bool,
    tag: Option<&str>,
    show_small: bool,
    done_ids: &mut Vec<String>,
    // When `Some`, restrict the walked set to exactly those target
    // IDs — used by the "Clean top growers" bulk action so the user
    // only walks through the items that ballooned. When `None`,
    // every visible candidate is walked.
    only_ids: Option<&[String]>,
) -> Result<u64> {
    // Filter the candidate set the same way the regular picker
    // does: drop hidden-small-high-risk, drop items already done.
    let cfg_small = sb_config::Config::load().small_item_threshold_bytes;
    let risk_size_pairs: Vec<_> = report.targets.iter().map(|t| (t.risk, t.size)).collect();
    let mut visible_idx: Vec<usize> =
        crate::quips::visible_indices(risk_size_pairs.iter().copied(), /*show_all=*/ false);
    visible_idx.retain(|&i| report.targets[i].size >= cfg_small);
    visible_idx.retain(|&i| !done_ids.iter().any(|d| d == &report.targets[i].id));
    // Honour the per-target snooze set the same way `pick_cleanups`
    // does — items the user snoozed shouldn't be re-asked-about
    // even from inside guided mode.
    let snoozed_ids = spacebooster_core::db::active_snoozed_ids_for_root(&report.root);
    if !snoozed_ids.is_empty() {
        visible_idx.retain(|&i| !snoozed_ids.contains(&report.targets[i].id));
    }
    if let Some(allow) = only_ids {
        visible_idx.retain(|&i| allow.iter().any(|id| id == &report.targets[i].id));
    }

    if visible_idx.is_empty() {
        crate::picker::show_modal_message(
            "Guided cleanup",
            "Nothing left to walk through — every notable target has been handled this session.",
            "press any key to return",
        )?;
        return Ok(0);
    }

    // Opportunity-sort: biggest payoff first. The score combines
    // size, age, and regen-cost so the items where cleaning
    // *actually pays off* surface ahead of an actively-used 100 GB
    // pub-cache.
    let mut subset: Vec<spacebooster_core::models::ScanTarget> =
        visible_idx.iter().map(|&i| report.targets[i].clone()).collect();
    spacebooster_core::opportunity::sort_in_place(
        &mut subset,
        spacebooster_core::opportunity::SortMode::Opportunity,
    );

    let total = subset.len();
    let mut freed_total: u64 = 0;
    let mut decisions: Vec<(String, &'static str)> = Vec::with_capacity(total);

    for (i, t) in subset.iter().enumerate() {
        // Skip if already handled (in case the user re-ran guided
        // and we already dispatched an item earlier this loop).
        if done_ids.iter().any(|d| d == &t.id) {
            continue;
        }

        // Card header + body for this item.
        println!();
        theme::section(&format!("Guided cleanup · item {} of {}", i + 1, total));
        println!("   {}  {}", theme::risk_badge(t.risk), t.name.bright_cyan().bold());
        println!();
        println!("       {}     {}", "Size:".bright_black(), theme::bytes_coloured(t.size));
        println!("       {}    {}", "Files:".bright_black(), t.file_count.to_string().bright_white());
        println!("       {} {}", "Category:".bright_black(), t.category.label().bright_white());
        let age_label = if t.last_used > 0 {
            let now =
                std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map_or(0, |d| d.as_secs());
            let days = now.saturating_sub(t.last_used) / 86_400;
            if days == 0 {
                "today".to_string()
            } else if days == 1 {
                "yesterday".to_string()
            } else {
                format!("{days} days ago")
            }
        } else {
            "unknown".to_string()
        };
        println!("       {} {}", "Last used:".bright_black(), age_label.bright_white());
        let cleanup_str = match &t.cleanup {
            spacebooster_core::models::CleanupMethod::Delete => "delete files".to_string(),
            spacebooster_core::models::CleanupMethod::EmptyDir => "empty directory contents".to_string(),
            spacebooster_core::models::CleanupMethod::Command { program, args, .. } => {
                format!("run `{} {}`", program, args.join(" "))
            }
        };
        println!("       {}  {}", "Cleanup:".bright_black(), cleanup_str.bright_white());
        if !t.paths.is_empty() {
            println!("       {}", "Paths:".bright_black());
            for p in &t.paths {
                println!("         {}", p.display().to_string().bright_cyan());
            }
        }
        println!();
        // Wrapped description.
        for line in crate::report::textwrap_lines(&t.description, 76) {
            println!("       {line}");
        }
        println!();
        // "Why this was surfaced" — explain the opportunity score.
        let reasons = build_why_lines(t);
        if !reasons.is_empty() {
            println!("       {}", "Spacebooster surfaced this because:".bright_white().italic());
            for r in &reasons {
                println!("         {} {}", "·".bright_yellow(), r);
            }
            println!();
        }

        // Per-item decision — Quarantine / Delete / Skip / Quit.
        // The labels match the post-scan menu's vocabulary so the
        // UX feels consistent.
        let q_default = usize::from(!cfg.quarantine);
        let options = vec![
            "📦  Quarantine   (move to ~/.spacebooster/quarantine; restorable until TTL)".to_string(),
            "🗑   Delete       (no safety net)".to_string(),
            "⏭   Skip          (leave this item alone, move to the next)".to_string(),
            "💤  Snooze 30d   (don't ask me about this target again for 30 days)".to_string(),
            "✗   Quit guided  (stop the walk; what's already done stays done)".to_string(),
        ];
        let pick = crate::picker::pick_single(
            "What do you want to do with this item?",
            &options,
            q_default,
            /*allow_back=*/ true,
            /*inline=*/ false,
            // Every row in the per-item guided menu commits a
            // decision (quarantine / delete / skip / snooze /
            // quit) — none of them open a sub-flow. Right would
            // be a "fast-forward through the entire walk by
            // accidentally quarantining each item" foot-gun.
            // Require Enter for every commit.
            /*terminal_rows=*/
            &[0, 1, 2, 3, 4],
        )?;
        let choice = pick.unwrap_or(4); // q/Esc/Ctrl-C = quit guided
        let (verb, do_quarantine) = match choice {
            0 => ("quarantine", true),
            1 => ("delete", false),
            2 => {
                decisions.push((t.name.clone(), "skipped"));
                // Mark as done so a future guided-mode re-entry
                // doesn't re-prompt the same item.
                done_ids.push(t.id.clone());
                continue;
            }
            3 => {
                // Snooze — write a DB row so the picker + future
                // guided runs hide this target for 30 days.
                if let Ok(conn) = spacebooster_core::db::open() {
                    let _ = spacebooster_core::db::snooze_target(&conn, &t.id, &t.name, &report.root, 30);
                }
                decisions.push((t.name.clone(), "snoozed 30d"));
                done_ids.push(t.id.clone());
                continue;
            }
            _ => {
                println!("  {} guided walk stopped at item {} of {}.", "·".bright_black(), i + 1, total);
                break;
            }
        };

        // Dispatch this single item through the same cleanup
        // pipeline the picker uses. Sharing the path keeps the
        // audit / quarantine / restore behaviour identical.
        let mut effective_cfg = cfg.clone();
        effective_cfg.quarantine = do_quarantine;
        let summary = dispatch_cleanup(
            &[t],
            &effective_cfg,
            cli_trash_override,
            dry_run,
            force,
            report.parallel,
            tag.map(str::to_owned),
        )?;
        if !summary.direct_outcomes.is_empty() {
            crate::report::print_outcomes(
                &summary.direct_outcomes,
                cfg.small_item_threshold_bytes,
                show_small,
            );
        }
        let bytes = summary.total_bytes;
        freed_total += bytes;
        if !dry_run {
            done_ids.push(t.id.clone());
        }
        decisions.push((t.name.clone(), verb));
        println!(
            "  {} {} · freed {}",
            "✓".bright_green(),
            verb.bright_white().bold(),
            theme::bytes_coloured(bytes)
        );
    }

    if !decisions.is_empty() {
        theme::section("Guided cleanup summary");
        for (name, verb) in &decisions {
            let coloured_verb = match *verb {
                "quarantine" => "quarantined".bright_yellow().to_string(),
                "delete" => "deleted".bright_red().to_string(),
                "skipped" => "skipped".bright_black().to_string(),
                "snoozed 30d" => "snoozed 30d".bright_cyan().to_string(),
                _ => (*verb).to_string(),
            };
            println!("  {}  {}", coloured_verb, name.bright_cyan());
        }
        println!(
            "  {} {}",
            "Total freed this walk:".bright_white().bold(),
            theme::bytes_coloured(freed_total)
        );
    }
    Ok(freed_total)
}

/// Build the bullet-list explanation of why an item was surfaced
/// for guided cleanup. Reads target metadata only — no extra
/// filesystem work. Empty list means "nothing notable beyond the
/// fact that it's above the attention threshold."
pub(crate) fn build_why_lines(t: &ScanTarget) -> Vec<String> {
    let mut out: Vec<String> = Vec::new();
    if t.size >= 5 * 1024 * 1024 * 1024 {
        out.push(format!("Large ({}) — reclaiming it frees real disk space.", theme::bytes_coloured(t.size)));
    } else if t.size >= 1024 * 1024 * 1024 {
        out.push(format!("Above 1 GiB ({}) — worth a look.", theme::bytes_coloured(t.size)));
    }
    if t.last_used > 0 {
        let now =
            std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map_or(0, |d| d.as_secs());
        let days = now.saturating_sub(t.last_used) / 86_400;
        if days >= 90 {
            out.push(format!("Untouched for {days} days — likely safe to clean."));
        } else if days >= 30 {
            out.push(format!("Not touched in {days} days."));
        }
    }
    match t.risk {
        spacebooster_core::models::RiskLevel::Safe => {
            out.push("Risk: SAFE — pure cache, regenerates automatically.".to_string());
        }
        spacebooster_core::models::RiskLevel::Low => {
            out.push("Risk: LOW — regenerable build output, costs CPU time only.".to_string());
        }
        spacebooster_core::models::RiskLevel::Moderate => {
            out.push("Risk: MODERATE — costs network or CPU to rebuild.".to_string());
        }
        spacebooster_core::models::RiskLevel::High => {
            out.push("Risk: HIGH — adjacent to user data; review carefully.".to_string());
        }
        spacebooster_core::models::RiskLevel::Danger => {
            out.push("Risk: DANGER — could destroy real data.".to_string());
        }
    }
    out
}
