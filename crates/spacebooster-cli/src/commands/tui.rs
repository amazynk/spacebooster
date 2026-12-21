use std::path::PathBuf;

use anyhow::Result;
use chrono::Utc;
use owo_colors::OwoColorize;
use spacebooster_core::{
    config as sb_config,
    models::{ScanReport, ScanTarget},
};

use super::cleanup::dispatch_cleanup;
use crate::{cli::ScanArgs, theme};

/// `spacebooster tui` — scan, then enter the ratatui front-end. On exit
/// with a cleanup selection, route through the standard quarantine /
/// direct-delete pipeline based on config.
pub(crate) fn cmd_tui(args: &ScanArgs, cli_trash_override: Option<bool>) -> Result<()> {
    let root: PathBuf = args.root.clone().or_else(dirs::home_dir).unwrap_or_else(|| PathBuf::from("."));

    // The app's search (the same rows and numbers as the desktop app). The full-screen list
    // can't take rows in while it's open, so it waits for large files and duplicates too.
    let live = crate::engine_scan::LiveScan::start(args.root.clone().into_iter().collect());
    let spinner = indicatif::ProgressBar::with_draw_target(None, indicatif::ProgressDrawTarget::stderr());
    spinner.set_style(
        indicatif::ProgressStyle::with_template("  {spinner} {msg}")
            .unwrap_or_else(|_| indicatif::ProgressStyle::default_spinner()),
    );
    spinner.enable_steady_tick(std::time::Duration::from_millis(100));
    let go_on = || !spacebooster_core::cancel::requested();
    live.wait_scan(|running| {
        spinner.set_message(crate::engine_scan::running_line(running));
        go_on()
    });
    live.wait_all(|_| {
        spinner.set_message(crate::engine_scan::STILL_LOOKING);
        go_on()
    });
    spinner.finish_and_clear();
    if !go_on() {
        return Ok(());
    }
    let mut scanned = crate::engine_scan::rows(&live.groups());
    spacebooster_core::opportunity::sort_in_place(&mut scanned, args.sort);
    let report = ScanReport {
        started_at: Utc::now().timestamp(),
        elapsed_ms: 0, // tui flow doesn't measure separately yet
        root: root.clone(),
        ssd_detected: true,
        parallel: true,
        targets: scanned,
        big_folders: Vec::new(),
    };

    // Launch TUI
    let outcome = crate::tui::run(&report)?;
    let picks = match outcome {
        crate::tui::TuiOutcome::Quit => {
            theme::print_sponsor_ad();
            return Ok(());
        }
        crate::tui::TuiOutcome::Clean { picks } => picks,
    };
    if picks.is_empty() {
        println!(
            "{}",
            spacebooster_core::humor::pick(spacebooster_core::humor::EMPTY_PICKS, "(no items selected)",)
        );
        theme::print_sponsor_ad();
        return Ok(());
    }
    let picked_refs: Vec<&ScanTarget> =
        report.targets.iter().filter(|t| picks.iter().any(|id| id == &t.id)).collect();

    let cfg = sb_config::Config::load();
    let ok = crate::report::dispatch_recap_and_confirm(
        &picked_refs,
        &cfg,
        cli_trash_override,
        args.dry_run,
        args.force,
    )?;
    if !ok {
        println!("  {}", "Cancelled — nothing was touched.".bright_black());
        theme::print_sponsor_ad();
        return Ok(());
    }
    let _ = dispatch_cleanup(
        &picked_refs,
        &cfg,
        cli_trash_override,
        args.dry_run,
        args.force,
        report.parallel,
        args.tag.clone(),
    )?;
    theme::print_sponsor_ad();
    Ok(())
}
