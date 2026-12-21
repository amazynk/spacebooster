use std::{fmt::Write as _, path::PathBuf};

use anyhow::Result;
use chrono::Utc;
use indicatif::ProgressDrawTarget;
use owo_colors::OwoColorize;
use spacebooster_core::{
    big_dirs, config as sb_config,
    models::{RiskLevel, ScanReport, ScanTarget},
    ssd::{self, detect},
};

use super::{
    big_folders::run_big_folders_flow,
    browse::run_browse_quarantine,
    cleanup::{dispatch_cleanup, free_bytes_for_root, print_freed_diagnostic},
    guided::run_guided_cleanup,
    knapsack::run_knapsack_flow,
    post_scan::{PostScanAction, count_guided_candidates, post_scan_menu},
};
use crate::{
    cli::{ScanArgs, SsdOverride},
    report::{pick_cleanups, print_summary},
    theme,
};

/// Print the "since last scan" section: diff vs previous + lifetime stats.
pub(crate) fn print_history_section(
    prev: Option<&spacebooster_core::history::HistoryEntry>,
    curr: &spacebooster_core::history::HistoryEntry,
    lifetime_reclaimed: u64,
    scan_count: usize,
) {
    theme::section("History");
    if let Some(prev) = prev {
        let d = spacebooster_core::history::diff(prev, curr);
        let days = spacebooster_core::num::u64_to_f64(d.elapsed_secs) / 86_400.0;
        let when = if days < 1.0 {
            format!("{:.1} h ago", days * 24.0)
        } else if days < 30.0 {
            format!("{days:.1} d ago")
        } else {
            format!("{:.0} mo ago", days / 30.0)
        };
        let arrow = match d.total_delta.cmp(&0) {
            std::cmp::Ordering::Greater => "↑",
            std::cmp::Ordering::Less => "↓",
            std::cmp::Ordering::Equal => "=",
        };
        let delta_str = theme::human_bytes(d.total_delta.unsigned_abs());
        theme::info(
            "Previous scan",
            &format!(
                "{} · was {} reclaimable · now {} ({} {})",
                when,
                theme::human_bytes(d.prev_total),
                theme::human_bytes(d.curr_total),
                arrow,
                delta_str
            ),
        );
        if !d.category_changes.is_empty() {
            for (cat, delta) in d.category_changes.iter().take(5) {
                let arrow = if *delta > 0 { "↑" } else { "↓" };
                let abs = theme::human_bytes(delta.unsigned_abs());
                println!("  {:<26} {} {}", cat.as_str().bright_white(), arrow, abs.bright_white());
            }
        }
    } else {
        theme::info("Previous scan", "(none — this is your first run, future scans will compare to this)");
    }
    if lifetime_reclaimed > 0 || scan_count > 0 {
        theme::info(
            "Lifetime",
            &format!(
                "{} reclaimed across {} scan{}",
                theme::bytes_coloured(lifetime_reclaimed),
                scan_count,
                if scan_count == 1 { "" } else { "s" }
            ),
        );
    }
}

/// What `cmd_scan` does with the report.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum ScanMode {
    /// `spacebooster scan`: print the summary, then the post-scan menu.
    Interactive,
    /// `spacebooster report`: print the report as JSON and stop.
    Json,
}

#[expect(
    clippy::too_many_lines,
    reason = "interactive flow moved unchanged out of main.rs in milestone 0; to be split when the Slint app shares it"
)]
pub(crate) fn cmd_scan(
    args: &ScanArgs,
    mode: ScanMode,
    show_banner: bool,
    cli_trash_override: Option<bool>,
    show_small: bool,
) -> Result<()> {
    let t_total = std::time::Instant::now();
    // Profile checkpoint: time the boot sequence (run lock, config
    // load, safety pass, root resolution) so the "ssd detect"
    // bucket doesn't absorb everything that happens before the
    // probe.
    let t_p = std::time::Instant::now();

    // Run-lock + safety pass. If another spacebooster is already running
    // against this state DB we exit gracefully rather than racing.
    let _run_lock = match spacebooster_core::safety::RunLock::acquire()? {
        spacebooster_core::safety::LockAttempt::Acquired(lock) => lock,
        spacebooster_core::safety::LockAttempt::Blocked { lock_holder_pid, all_pids } => {
            let me = std::process::id();
            let others: Vec<u32> = all_pids.into_iter().filter(|p| *p != me).collect();
            let mut msg = String::from("spacebooster: another instance appears to be running — exiting.\n");
            if lock_holder_pid != 0 {
                let _ = writeln!(msg, "  lock held by PID {lock_holder_pid} (~/.spacebooster/run.lock)");
            }
            // Only mention "matching processes" when there's more than
            // one — otherwise the single PID is the same one named on
            // the lock-holder line right above, and printing it twice
            // is just noise.
            if others.len() > 1 {
                let list = others.iter().map(u32::to_string).collect::<Vec<_>>().join(", ");
                let _ = writeln!(msg, "  matching processes: {list}");
            }
            msg.push_str(
                "  If you believe that's incorrect, delete `~/.spacebooster/run.lock` \
                 and try again.",
            );
            eprintln!("{}", msg.bright_yellow());
            return Ok(());
        }
    };
    let cfg_early = spacebooster_core::config::Config::load();
    let safety_report = spacebooster_core::safety::safety_pass(&cfg_early)?;
    if !args.quiet {
        crate::safety::print_safety_summary(&safety_report);
    }

    let root: PathBuf = args.root.clone().or_else(dirs::home_dir).unwrap_or_else(|| PathBuf::from("."));

    spacebooster_core::profile::global().record("boot (lock + config + safety)", t_p.elapsed());
    let t_p = std::time::Instant::now();

    // ─── drive detection + runtime probe ───
    //
    // Decision order, highest to lowest priority:
    //   1. `--parallel` / `--no-probe` flags — explicit user choice.
    //   2. `--ssd yes/no` — explicit user choice.
    //   3. The runtime probe — measures actual random-stat latency and is
    //      what we trust by default.
    //   4. Topology hint from `/sys/block`, `diskutil`, PowerShell.
    //   5. Fallback: assume SSD (parallel) — modern default.
    let detected = detect(&root);
    let explicit = match args.ssd {
        Some(SsdOverride::Yes) => Some(true),
        Some(SsdOverride::No) => Some(false),
        Some(SsdOverride::Auto) | None => None,
    };
    let (parallel, probe_summary, mode_reason): (bool, Option<ssd::ProbeResult>, &str) = match explicit {
        Some(true) => (true, None, "parallel (forced)"),
        Some(false) => (false, None, "serial (forced)"),
        None if args.no_probe => {
            let p = detected.is_ssd() || detected == ssd::DriveKind::Unknown;
            (
                p,
                None,
                if p {
                    "parallel (probe disabled — topology hint says SSD/unknown)"
                } else {
                    "serial (probe disabled — topology hint says HDD)"
                },
            )
        }
        None => {
            let p = ssd::probe(&root);
            (
                p.fast,
                Some(p),
                if p.fast {
                    "parallel (probe found fast random reads)"
                } else {
                    "serial (probe found slow random reads — falling back)"
                },
            )
        }
    };
    // We want scanning to start *now*, in parallel with the banner animation.
    // Strategy: hand the scan thread a MultiProgress whose draw target is
    // initially `hidden`, so internal state updates fire but no terminal
    // output appears until we reveal it after the banner.
    let t_detect = t_total.elapsed();
    // Split the "everything before scan starts" interval into its
    // two real contributors: the topology probe is usually cheap,
    // but the random-stat latency probe (when enabled) walks the
    // scan root briefly. Now reported separately so a slow
    // disk-probe doesn't masquerade as "ssd detect overhead."
    spacebooster_core::profile::global().record("ssd detect + probe", t_p.elapsed());
    let bench_start = std::time::Instant::now();
    let ds_before = if args.bench { Some(spacebooster_core::diskstats::snapshot()) } else { None };

    // The app's search, in the background while the banner plays: the same detectors, rows
    // and numbers as the desktop app, `find` and `goals`. `--root` is where large files and
    // duplicates are looked for.
    let t_p = std::time::Instant::now();
    let live = crate::engine_scan::LiveScan::start(args.root.clone().into_iter().collect());

    if show_banner {
        theme::banner();
    }

    if !args.quiet {
        theme::info("Scan root", &root.display().to_string());
        // Probe / Drive / Mode lines are diagnostic. They're useful
        // when investigating a slow scan but visually noisy on the
        // happy path. Gate them behind --verbose.
        if spacebooster_core::humor::verbose() {
            theme::info("Drive detection", detected.label());
            if let Some(p) = &probe_summary {
                theme::info("Probe", &p.summary());
            }
            theme::info("Mode", mode_reason);
        }
        theme::section("Scanning");
    }

    // The scan is done once every search but large files and duplicates is through (those
    // keep looking and join the picker when ready). Reports, benchmarks and the one-shot
    // cleanups need everything, so they wait for those too.
    let wants_all = mode == ScanMode::Json
        || args.html.is_some()
        || args.bench
        || args.dry_run
        || args.free.is_some()
        || args.auto_clean_safe;
    let spinner = if args.quiet {
        indicatif::ProgressBar::hidden()
    } else {
        let pb = indicatif::ProgressBar::with_draw_target(None, ProgressDrawTarget::stderr());
        pb.set_style(
            indicatif::ProgressStyle::with_template("  {spinner} {msg}")
                .unwrap_or_else(|_| indicatif::ProgressStyle::default_spinner()),
        );
        pb.enable_steady_tick(std::time::Duration::from_millis(100));
        pb
    };
    let cancelled = || spacebooster_core::cancel::requested();
    live.wait_scan(|running| {
        spinner.set_message(crate::engine_scan::running_line(running));
        !cancelled()
    });
    if wants_all && !cancelled() {
        live.wait_all(|_| {
            spinner.set_message(crate::engine_scan::STILL_LOOKING);
            !cancelled()
        });
    }
    spinner.finish_and_clear();
    spacebooster_core::profile::global().record("scan (app engine)", t_p.elapsed());

    // Ctrl-C handler latches `cancel::requested()`. Honor it at
    // every phase boundary so a user pressing Ctrl-C during the
    // scan actually drops them back to the shell instead of
    // sliding into the post-scan menu with a half-finished report.
    if cancelled() {
        eprintln!();
        eprintln!(
            "  {} {}",
            "·".bright_yellow(),
            "Scan cancelled — exiting without producing a report.".bright_white()
        );
        crate::profile::print();
        return Ok(());
    }

    let exclude: std::collections::HashSet<&str> = args.exclude.iter().map(String::as_str).collect();
    let engine_rows = |live: &crate::engine_scan::LiveScan| {
        let mut rows = crate::engine_scan::rows(&live.groups());
        rows.retain(|t| !exclude.contains(t.id.as_str()));
        rows
    };
    // Whether large files and duplicates are already in these rows (checked first: once
    // through, they're in every list made after).
    let complete = live.all_done();
    let scanned = engine_rows(&live);
    let discover_ms = std::time::Duration::ZERO;
    // Biggest folders are swept when asked for (Big folders in the menu), so the scan ends
    // where the app's does.
    let big_folders: Vec<spacebooster_core::models::BigFolder> = Vec::new();

    // ─── benchmark short-circuit ───
    // `ds_before` is taken exactly when `--bench` is set.
    if let Some(ds_before) = ds_before {
        let elapsed = bench_start.elapsed();
        let total_elapsed = t_total.elapsed();
        let ds_after = spacebooster_core::diskstats::snapshot();
        let delta_bytes = ds_after.bytes_read().saturating_sub(ds_before.bytes_read());
        let delta_ops = ds_after.read_ops.saturating_sub(ds_before.read_ops);
        let total_files: u64 = scanned.iter().map(|t| t.file_count).sum();
        let total_size: u64 = scanned.iter().map(|t| t.size).sum();
        let secs = elapsed.as_secs_f64();
        println!();
        println!("{}", "── BENCHMARK ─────────────────────────────".bright_magenta());
        // `secs` covers spawn-to-join of the scan thread, which itself does
        // discover + scan back-to-back. So the actual scan-only time is
        // `secs - discover_ms`.
        let scan_ms = (secs * 1000.0) - discover_ms.as_secs_f64() * 1000.0;
        println!(
            "  {:<18} total {:.3} s · scan-only {:.3} s",
            "elapsed".bright_white().bold(),
            total_elapsed.as_secs_f64(),
            scan_ms / 1000.0
        );
        println!(
            "  {:<18} ssd-detect {:.1} ms · discover {:.1} ms · scan {:.1} ms",
            "phase split".bright_white().bold(),
            t_detect.as_secs_f64() * 1000.0,
            discover_ms.as_secs_f64() * 1000.0,
            scan_ms.max(0.0),
        );
        println!(
            "  {:<18} {} targets · {} files · {} reclaimable",
            "scan".bright_white().bold(),
            scanned.len(),
            total_files,
            theme::human_bytes(total_size)
        );
        println!(
            "  {:<18} {:.0} files/s  ({} stat-equiv ops)",
            "stat throughput".bright_white().bold(),
            spacebooster_core::num::u64_to_f64(total_files) / secs.max(0.001),
            total_files
        );
        println!(
            "  {:<18} {:.1} MB/s  ({} read)",
            "disk read".bright_white().bold(),
            (spacebooster_core::num::u64_to_f64(delta_bytes) / 1_000_000.0) / secs.max(0.001),
            theme::human_bytes(delta_bytes)
        );
        println!(
            "  {:<18} {:.0} IOPS  ({} read ops)",
            "disk IOPS".bright_white().bold(),
            spacebooster_core::num::u64_to_f64(delta_ops) / secs.max(0.001),
            delta_ops
        );
        // One-liner commentary, gated on humor toggle. Categorise by
        // stat throughput: fast >= 50k files/s, slow <= 5k, mid in between.
        if spacebooster_core::humor::enabled() {
            let throughput = spacebooster_core::num::u64_to_f64(total_files) / secs.max(0.001);
            let pool: &[&str] = if throughput >= 50_000.0 {
                spacebooster_core::humor::BENCH_FAST
            } else if throughput <= 5_000.0 {
                spacebooster_core::humor::BENCH_SLOW
            } else {
                spacebooster_core::humor::BENCH_MID
            };
            println!(
                "  {} {}",
                "·".bright_black(),
                spacebooster_core::humor::pick(pool, "").bright_black().italic()
            );
        }
        println!("{}", "──────────────────────────────────────────".bright_magenta());
        return Ok(());
    }

    let mut scanned = scanned;
    spacebooster_core::opportunity::sort_in_place(&mut scanned, args.sort);

    // `ssd_detected` is informational (drives display in the
    // summary, gates the slow-scan-reason copy). Derive it from the
    // best signal we have: explicit topology when known, runtime
    // probe's `fast` flag otherwise. On Windows topology is always
    // `Unknown` now (we no longer shell out to PowerShell), so the
    // probe takes over as the source of truth.
    let ssd_detected = if detected.is_ssd() {
        true
    } else if detected == ssd::DriveKind::Hdd {
        false
    } else {
        probe_summary.is_none_or(|p| p.fast)
    };
    let mut report = ScanReport {
        started_at: Utc::now().timestamp(),
        elapsed_ms: u64::try_from(t_total.elapsed().as_millis()).unwrap_or(u64::MAX),
        root: root.clone(),
        ssd_detected,
        parallel,
        targets: scanned,
        big_folders,
    };

    if let Some(html_path) = &args.html {
        spacebooster_core::html_report::write(&report, html_path)?;
        if !args.quiet {
            theme::info("HTML report written to", &html_path.display().to_string());
        }
        let entry = spacebooster_core::history::summarise(&report, 0);
        spacebooster_core::history::append(&entry);
        theme::print_sponsor_ad();
        return Ok(());
    }
    if mode == ScanMode::Json {
        let txt = serde_json::to_string_pretty(&report)?;
        println!("{txt}");
        return Ok(());
    }

    print_summary(&report, args.show_all);

    // History diff: compare this scan against the most recent scan for the
    // same root. Useful for spotting which caches keep growing. We read the
    // previous entry *before* appending the current one — otherwise the
    // diff would always be against ourselves.
    let prev_entry = spacebooster_core::history::last_for_root(&root);
    let lifetime = spacebooster_core::history::lifetime_reclaimed();
    let scan_count = spacebooster_core::history::scan_count_for_root(&root);
    let curr_entry = spacebooster_core::history::summarise(&report, 0);
    if !args.quiet {
        print_history_section(prev_entry.as_ref(), &curr_entry, lifetime, scan_count);
    }

    if mode != ScanMode::Interactive {
        // Non-interactive (JSON / report): still record this scan so future
        // runs can diff against it. No cleanup happened, so 0 bytes freed.
        spacebooster_core::history::append(&curr_entry);
        theme::print_sponsor_ad();
        return Ok(());
    }
    if args.dry_run {
        // Dry-run still gets a history entry — it's a real measurement of
        // current disk state. Lifetime tally stays unchanged (no cleanup).
        spacebooster_core::history::append(&curr_entry);
        println!("\n{}", "Dry-run mode — no further action taken.".bright_yellow());
        theme::print_sponsor_ad();
        return Ok(());
    }

    // ─── post-scan action menu ───
    // Ask what the user wants to do next rather than diving straight into
    // the cleanup picker. Default depends on whether quarantine is enabled
    // in config (recommended), but the user always gets the choice.
    let cfg = sb_config::Config::load();

    // Knapsack short-circuit: `--free 50G` skips the menu and the picker.
    // We solve for the cheapest set that meets the budget, then proceed
    // straight to the cleanup phase using the configured quarantine
    // default. `--no-quarantine` flips that to direct delete.
    if let Some(budget) = args.free {
        return run_knapsack_flow(
            budget,
            &report.targets,
            args.force,
            args.dry_run,
            &cfg,
            cli_trash_override,
            &curr_entry,
            report.parallel,
            args.tag.clone(),
        );
    }

    // Post-scan loop: re-prompt until the user explicitly chooses Quit.
    // Browse / Quarantine / Delete actions all return to the menu so
    // the user can chain operations in a single session (browse first,
    // then clean, then browse again). Only Quit breaks out.
    let mut total_freed_this_session: u64 = 0;
    // usize::MAX is the sentinel for "first visit" — post_scan_menu
    // then picks the policy default (quarantine vs. delete) instead of
    // a stale persisted index.
    let mut menu_idx: usize = usize::MAX;
    let mut browse_cursor: usize = 0;
    // IDs the user has already acted on (quarantined or deleted) in
    // this scan session. Filtered out of the picker on the next pass
    // so the same items don't reappear after being dispatched.
    // dry-run picks are intentionally NOT recorded — nothing actually
    // happened, so the items are still legitimately cleanable.
    let mut done_ids: Vec<String> = Vec::new();
    // Big-folder paths the user has already quarantined this session,
    // so the explorer can hide them on a second pass through the
    // same ranking. Tracked separately from `done_ids` because big
    // folders don't have stable `ScanTarget` ids.
    let mut done_big_folder_paths: Vec<PathBuf> = Vec::new();

    // `--auto-clean-safe`: one-shot non-interactive cleanup of every
    // SAFE-risk target. Skip the menu entirely and proceed to the
    // history write. Useful in cron / systemd / CI. Hidden small
    // items still get hidden (same `--show-all` rule the picker
    // uses) so a stray 1 MiB Safe target doesn't trigger churn.
    if args.auto_clean_safe && !report.targets.is_empty() {
        let cfg_small = sb_config::Config::load().small_item_threshold_bytes;
        let snoozed = spacebooster_core::db::active_snoozed_ids_for_root(&report.root);
        let picked: Vec<&ScanTarget> = report
            .targets
            .iter()
            .filter(|t| {
                t.risk == RiskLevel::Safe
                    && (args.show_all || t.size >= cfg_small)
                    && !snoozed.contains(&t.id)
            })
            .collect();
        if picked.is_empty() {
            println!(
                "  {} {}",
                "·".bright_black(),
                "auto-clean-safe: nothing to do (no SAFE-risk targets above threshold).".bright_white()
            );
        } else {
            let total_pre: u64 = picked.iter().map(|t| t.size).sum();
            theme::section("Auto-clean (SAFE only)");
            println!(
                "  {} {} target(s) totalling {}",
                "·".bright_black(),
                picked.len().to_string().bright_white(),
                theme::bytes_coloured(total_pre)
            );
            let free_before = free_bytes_for_root(&report.root);
            let summary = dispatch_cleanup(
                &picked,
                &cfg,
                cli_trash_override,
                args.dry_run,
                args.force,
                report.parallel,
                args.tag.clone(),
            )?;
            print_freed_diagnostic(
                &report.root,
                summary.total_bytes,
                cfg.quarantine,
                args.dry_run,
                free_before,
            );
            if !summary.direct_outcomes.is_empty() {
                crate::report::print_outcomes(
                    &summary.direct_outcomes,
                    cfg.small_item_threshold_bytes,
                    show_small,
                );
            }
            total_freed_this_session += summary.total_bytes;
            println!(
                "  {} freed {} in {} target(s).",
                "✓".bright_green(),
                theme::bytes_coloured(summary.total_bytes),
                picked.len().to_string().bright_white()
            );
        }
        // Skip the interactive loop — write history below and exit.
        let entry = spacebooster_core::history::summarise(&report, total_freed_this_session);
        spacebooster_core::history::append(&entry);
        crate::profile::print();
        return Ok(());
    }

    // Snapshot the growers up front so the menu can offer the bulk
    // "Clean top growers" action only when there *are* growers, and
    // the GuidedGrowers branch can hand them to the guided walker.
    let grower_ids = crate::report::grower_target_ids(&report);

    // `--flat` / `--by-goal` choose the picker's view for this run (else the one last used).
    let view_override = if args.flat {
        Some(true)
    } else if args.by_goal {
        Some(false)
    } else {
        None
    };
    // Large files and duplicates join the picker once their walk is through.
    let mut all_in = complete;
    loop {
        if !all_in {
            if live.all_done() {
                all_in = true;
                let before = report.targets.len();
                let mut rows = engine_rows(&live);
                spacebooster_core::opportunity::sort_in_place(&mut rows, args.sort);
                report.targets = rows;
                let added = report.targets.len().saturating_sub(before);
                println!();
                println!(
                    "  {} {}",
                    "✓".bright_green(),
                    format!("Large files and duplicates are in: {added} more item(s) to pick from.")
                        .bright_white()
                );
            } else {
                println!();
                println!("  {}", crate::engine_scan::STILL_LOOKING.bright_black());
            }
        }
        // Recompute the guided-candidate count and quarantine-session
        // count on every loop iteration so the menu reflects fresh
        // state: after one cleanup pass `done_ids` grows and a
        // previously-non-empty Guided list may now be empty, etc.
        let n_guided = count_guided_candidates(&report, &done_ids);
        let n_quarantine = spacebooster_core::db::open()
            .ok()
            .and_then(|conn| spacebooster_core::quarantine::list_sessions(&conn, false).ok())
            .map_or(0, |s| s.len());
        let (action, new_idx) =
            post_scan_menu(cfg.quarantine, menu_idx, n_guided, grower_ids.len(), n_quarantine)?;
        menu_idx = new_idx;
        match action {
            PostScanAction::Quit => break,
            PostScanAction::Browse => {
                let _ = run_browse_quarantine(&mut browse_cursor)?;
                // Fall through to the next loop iteration → menu re-displayed.
            }
            PostScanAction::BigFolders => {
                // Swept the first time it's asked for.
                if report.big_folders.is_empty() {
                    theme::section("Sweeping disk for biggest folders");
                    let (bf, notes) =
                        big_dirs::find_biggest_with_notes(&root, args.bigdir_depth, args.top_n, parallel);
                    crate::report::print_sweep_notes(&notes);
                    report.big_folders = bf;
                }
                let freed = run_big_folders_flow(
                    &report,
                    &cfg,
                    cli_trash_override,
                    args.dry_run,
                    args.force,
                    args.tag.clone(),
                    show_small,
                    &mut done_big_folder_paths,
                )?;
                total_freed_this_session += freed;
            }
            PostScanAction::Guided => {
                let freed = run_guided_cleanup(
                    &report,
                    &cfg,
                    cli_trash_override,
                    args.dry_run,
                    args.force,
                    args.tag.as_deref(),
                    show_small,
                    &mut done_ids,
                    None,
                )?;
                total_freed_this_session += freed;
            }
            PostScanAction::GuidedGrowers => {
                let freed = run_guided_cleanup(
                    &report,
                    &cfg,
                    cli_trash_override,
                    args.dry_run,
                    args.force,
                    args.tag.as_deref(),
                    show_small,
                    &mut done_ids,
                    Some(&grower_ids),
                )?;
                total_freed_this_session += freed;
            }
            PostScanAction::Quarantine | PostScanAction::Delete => {
                let pick_result = pick_cleanups(
                    &report,
                    args.auto_safe,
                    args.show_all,
                    &done_ids,
                    args.group,
                    view_override,
                )?;
                if pick_result.picked_ids.is_empty() && pick_result.picked_extras.is_empty() {
                    // Nothing picked → just go back to the menu.
                    continue;
                }
                let mut picked: Vec<&ScanTarget> = report
                    .targets
                    .iter()
                    .filter(|t| pick_result.picked_ids.iter().any(|id| id == &t.id))
                    .collect();

                // Synthesise a `ScanTarget` per sub-path the user
                // marked inside the detail dialog. Risk = High so
                // the cleaner's `Danger` gate doesn't reject them
                // (the picker confirmation prompt is the consent
                // — see the big-folders flow for the same reasoning).
                let synthetic_extras: Vec<ScanTarget> = pick_result
                    .picked_extras
                    .iter()
                    .map(|(p, _size)| {
                        let display = p
                            .file_name()
                            .map_or_else(|| p.display().to_string(), |n| n.to_string_lossy().to_string());
                        // Stable, filesystem-safe id from the absolute path (the quarantine
                        // subsystem uses it in its on-disk layout).
                        let id_input = format!("detailpick-{}", spacebooster_core::models::path_hash(p));
                        ScanTarget::new(
                            id_input,
                            format!("[detail pick] {display}"),
                            spacebooster_core::models::Category::Other,
                            RiskLevel::High,
                            "Sub-path picked from a target's detail dialog. \
                             Bypasses the catalogue's whole-target classification \
                             and acts on this single path."
                                .to_string(),
                            spacebooster_core::models::CleanupMethod::Delete,
                            vec![p.clone()],
                        )
                    })
                    .collect();
                for t in &synthetic_extras {
                    picked.push(t);
                }

                // Force the direct-delete path when the user explicitly
                // chose "Delete" even though quarantine is enabled in
                // config — by handing the dispatcher a temporary config
                // override.
                let mut effective_cfg = cfg.clone();
                if action == PostScanAction::Delete {
                    effective_cfg.quarantine = false;
                }
                // Sub-path picks are Danger-by-nature (user data),
                // but the user gave explicit consent twice (picking
                // in the detail dialog, then confirming the
                // cleanup). Force the cleanup so they don't have
                // to also pass `--force` on the command line.
                let force_effective = args.force || !synthetic_extras.is_empty();
                let free_before = free_bytes_for_root(&report.root);
                let summary = dispatch_cleanup(
                    &picked,
                    &effective_cfg,
                    cli_trash_override,
                    args.dry_run,
                    force_effective,
                    report.parallel,
                    args.tag.clone(),
                )?;
                print_freed_diagnostic(
                    &report.root,
                    summary.total_bytes,
                    effective_cfg.quarantine,
                    args.dry_run,
                    free_before,
                );
                if !summary.direct_outcomes.is_empty() {
                    let okc = summary.direct_outcomes.iter().filter(|o| o.success).count();
                    let errc = summary.direct_outcomes.len() - okc;
                    theme::section("Results");
                    println!(
                        "  {} {}     {}: {} ok · {} errors",
                        "Freed:".bright_white().bold(),
                        theme::bytes_coloured(summary.total_bytes),
                        "Items".bright_white(),
                        okc.to_string().bright_green(),
                        errc.to_string().bright_red(),
                    );
                    crate::report::print_outcomes(
                        &summary.direct_outcomes,
                        cfg.small_item_threshold_bytes,
                        show_small,
                    );
                }
                total_freed_this_session += summary.total_bytes;
                // Mark these items as done so the next picker pass
                // doesn't show them again. Skip when dry-run — nothing
                // was actually touched, so the items are still valid.
                if !args.dry_run {
                    done_ids.extend(pick_result.picked_ids);
                    // Sub-path picks don't have catalogue ids; we
                    // skip recording them in `done_ids`. If the
                    // user re-enters the picker and opens the same
                    // target, the path will simply be gone (the
                    // cleanup just removed it), so `biggest_children`
                    // won't surface it again anyway.
                }
                // Loop back to menu.
            }
        }
    }

    // Record this run in the history log once (on Quit). bytes freed
    // is the cumulative total across the cleanups the user ran this
    // session, since the loop allows multiple cleanups in one run.
    let entry = spacebooster_core::history::summarise(&report, total_freed_this_session);
    spacebooster_core::history::append(&entry);
    // Print the profile breakdown (no-op unless SPACEBOOSTER_PROFILE=1).
    // Sits *above* the sponsor ad so the user's eye lands on it before
    // the trailing line.
    crate::profile::print();
    theme::print_sponsor_ad();
    Ok(())
}
