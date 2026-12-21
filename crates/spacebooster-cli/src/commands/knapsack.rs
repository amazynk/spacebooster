use anyhow::Result;
use owo_colors::OwoColorize;
use spacebooster_core::{config as sb_config, models::ScanTarget};

use super::cleanup::dispatch_cleanup;
use crate::theme;

/// Knapsack-mode flow: solve for the cheapest set that meets the budget,
/// print what we chose, then route through the same cleanup machinery as
/// the interactive flow.
#[allow(clippy::too_many_arguments)] // orchestrator: each arg is meaningful
pub(crate) fn run_knapsack_flow(
    budget: u64,
    targets: &[ScanTarget],
    force: bool,
    dry_run: bool,
    cfg: &sb_config::Config,
    cli_trash_override: Option<bool>,
    history_entry: &spacebooster_core::history::HistoryEntry,
    parallel: bool,
    tag: Option<String>,
) -> Result<()> {
    let refs: Vec<&ScanTarget> = targets.iter().collect();
    let pick = spacebooster_core::opportunity::knapsack(&refs, budget);

    theme::section(&format!(
        "{} — target: at least {} freed",
        spacebooster_core::humor::pick(
            spacebooster_core::humor::KNAPSACK_HEADER,
            "Knapsack: lowest regen cost",
        ),
        theme::human_bytes(budget)
    ));
    if pick.target_indices.is_empty() {
        println!("  {} no eligible items found (or every target was DANGER-risk)", "·".bright_black());
        spacebooster_core::history::append(history_entry);
        theme::print_sponsor_ad();
        return Ok(());
    }
    println!(
        "  {} items chosen · {} reclaimable · cost estimate {:.2}",
        pick.target_indices.len().to_string().bright_white().bold(),
        theme::bytes_coloured(pick.total_bytes),
        pick.total_cost
    );
    if !pick.budget_met {
        println!(
            "  {} only {} available — budget {} not fully met",
            "⚠".bright_yellow(),
            theme::human_bytes(pick.total_bytes),
            theme::human_bytes(budget)
        );
    }
    for &i in &pick.target_indices {
        let t = &targets[i];
        println!(
            "    {} {:>10}  {}  {}",
            "·".bright_black(),
            theme::human_bytes(t.size),
            theme::risk_badge(t.risk),
            t.name.bright_cyan()
        );
    }

    if dry_run {
        println!("\n{}", "Dry-run mode — no further action taken.".bright_yellow());
        spacebooster_core::history::append(history_entry);
        theme::print_sponsor_ad();
        return Ok(());
    }

    let picked: Vec<&ScanTarget> = pick.target_indices.iter().map(|&i| &targets[i]).collect();

    let summary = dispatch_cleanup(&picked, cfg, cli_trash_override, false, force, parallel, tag)?;
    let total_freed = summary.total_bytes;

    let entry = spacebooster_core::history::HistoryEntry {
        bytes_cleaned_this_session: total_freed,
        ..history_entry.clone()
    };
    spacebooster_core::history::append(&entry);
    theme::print_sponsor_ad();
    Ok(())
}
