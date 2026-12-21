use std::{path::PathBuf, process::ExitCode};

use anyhow::Result;
use clap::Parser;
use spacebooster_core::config as sb_config;

use super::{
    catalogue::{cmd_catalogue, list_catalogue},
    find::cmd_find,
    goals::{cmd_clean, cmd_goals},
    growth::{cmd_growth, cmd_growth_json},
    quarantine::{cmd_quarantine, cmd_undo, resolve_restore_strategy},
    recap::{cmd_recap, cmd_recap_json},
    scan::{ScanMode, cmd_scan},
    snooze::cmd_snooze,
    tui::cmd_tui,
};
use crate::{
    cli::{Cli, Cmd, ScanArgs},
    theme,
};

#[expect(
    clippy::too_many_lines,
    reason = "interactive flow moved unchanged out of main.rs in milestone 0; to be split when the Slint app shares it"
)]
pub(crate) fn run() -> Result<ExitCode> {
    let cli = Cli::parse();

    // `spacebooster` alone, started from a desktop (a display, no terminal): the window.
    if cli.command.is_none() && std::env::args_os().len() == 1 && started_from_desktop() {
        return cmd_app(false, None);
    }

    // Install the Ctrl-C / SIGTERM handler immediately so it covers
    // *every* code path including config-load and probe. Idempotent;
    // safe to call once at the very top.
    spacebooster_core::cancel::install_handler();

    // `--no-color`: disable all ANSI styling globally.
    //
    // Three things have to happen for `text.bright_cyan().to_string()` and
    // friends to actually produce plain text:
    //   1. Tell the libraries that consult `NO_COLOR` (crossterm, the
    //      supports-color crates) and our child processes. This used to set
    //      `NO_COLOR=1` in our own environment; `theme::force_no_color`
    //      now tells each of them directly.
    //   2. Call `owo_colors::set_override(false)` — plain `.bright_cyan()`
    //      always emits ANSI; only `.if_supports_color()` consults the env.
    //      The global override forces the conditional path everywhere.
    //   3. Skip the banner animation — without colour the wave-front
    //      renders as confusing ASCII (`theme::banner` checks the same flag).
    if cli.no_color || std::env::var_os("NO_COLOR").is_some() {
        theme::force_no_color();
    }

    // Humor toggle resolution:
    //   1. Config-file value (default true).
    //   2. CLI `--serious` flag overrides off.
    // The picker may flip the runtime atomic later (the `H` key).
    let _humor_init = {
        let cfg_now = sb_config::Config::load();
        let on = cfg_now.humor && !cli.serious;
        spacebooster_core::humor::set_enabled(on);
        on
    };

    // On first launch, drop a commented-out starter config into
    // `~/.spacebooster/config.toml`. Best-effort: failure here just means
    // the user doesn't see the example switches, not that anything breaks.
    if let Err(e) = sb_config::write_default_if_missing() {
        eprintln!("spacebooster: note — could not write starter config: {e} (using defaults)");
    }

    // Capture CLI-level overrides BEFORE we consume `cli.command`.
    let trash_override = cli.trash_override();
    let quarantine_override = cli.quarantine_override();
    let no_banner = cli.no_banner;
    let show_small = cli.show_small;
    spacebooster_core::humor::set_verbose(cli.verbose);

    // Merge config + CLI skip-paths into the walker registry. Walkers
    // consult this before descending into any directory; matches drop
    // silently (no permission-denied surfacing).
    {
        let cfg_now = sb_config::Config::load();
        let mut paths = cfg_now.skip_paths.clone();
        paths.extend(cli.skip_path.iter().cloned());
        spacebooster_core::walk_stats::set_skip_paths(paths);
    }

    let cmd = cli.command.unwrap_or(Cmd::Scan(ScanArgs {
        root: None,
        max_depth: 6,
        bigdir_depth: 4,
        top_n: 30,
        no_big_folders: false,
        no_git_repack: false,
        ssd: None,
        no_probe: false,
        dry_run: false,
        auto_safe: false,
        auto_clean_safe: false,
        group: false,
        flat: false,
        by_goal: false,
        force: false,
        quiet: cli.no_banner,
        show_all: false,
        bench: false,
        exclude: Vec::new(),
        sort: spacebooster_core::opportunity::SortMode::Size,
        free: None,
        html: None,
        tag: None,
    }));

    let done: Result<()> = match cmd {
        Cmd::Find(args) => cmd_find(&args, quarantine_override),
        Cmd::Goals(args) => return cmd_goals(&args),
        Cmd::Clean(args) => return cmd_clean(&args, quarantine_override),
        Cmd::Move(args) => return Ok(super::handoff::cmd_move(&args)),
        Cmd::List => {
            list_catalogue();
            Ok(())
        }
        Cmd::Scan(args) => {
            let show_banner = !no_banner && !args.quiet;
            cmd_scan(&args, ScanMode::Interactive, show_banner, trash_override, show_small)
        }
        Cmd::Report(args) => {
            let show_banner = !no_banner && !args.quiet;
            cmd_scan(&args, ScanMode::Json, show_banner, trash_override, show_small)
        }
        Cmd::App { gallery: true, .. } => return cmd_gallery(),
        Cmd::App { summary, link, goal, .. } => {
            let summary = summary || link.is_some_and(|l| l.trim_end_matches('/').ends_with("summary"));
            return cmd_app(summary, goal.as_deref());
        }
        Cmd::Doctor { reconstruct } => {
            let verdict = crate::doctor::run(reconstruct)?;
            theme::print_sponsor_ad();
            return Ok(ExitCode::from(verdict.exit_code()));
        }
        Cmd::Tui(args) => cmd_tui(&args, trash_override),
        Cmd::Status { root, json } => {
            let root = root.or_else(dirs::home_dir).unwrap_or_else(|| PathBuf::from("."));
            if json {
                println!("{}", crate::shell_integration::status_json(&root));
            } else {
                println!("{}", crate::shell_integration::status_line(&root));
            }
            Ok(())
        }
        Cmd::Watch { once: true, .. } => return Ok(super::watch::cmd_watch_once()),
        Cmd::Watch { root, interval, daemon, pressure, cooldown, once: false } => {
            let root = root.or_else(dirs::home_dir).unwrap_or_else(|| PathBuf::from("."));
            if daemon {
                // Default interval in daemon mode is 60s — the
                // user can still override via `--interval`, but
                // 2s polling is wasteful for a long-lived bg loop.
                let bg_interval = if interval == 2 { 60 } else { interval };
                crate::shell_integration::watch_daemon(&root, bg_interval, pressure, cooldown)
            } else {
                crate::shell_integration::watch(&root, interval)
            }
        }
        Cmd::Predict { root, json } => {
            let root = root.or_else(dirs::home_dir).unwrap_or_else(|| PathBuf::from("."));
            if json {
                let out = crate::shell_integration::prediction_json(&root)?;
                println!("{out}");
            } else {
                crate::shell_integration::print_prediction(&root)?;
                theme::print_sponsor_ad();
            }
            Ok(())
        }
        Cmd::Schedule { frequency, install } => {
            let freq = crate::shell_integration::ScheduleFrequency::parse(&frequency).ok_or_else(|| {
                anyhow::anyhow!("unknown frequency '{frequency}' — use daily | weekly | monthly")
            })?;
            if install {
                crate::shell_integration::install_schedule(freq)?;
            } else {
                crate::shell_integration::print_schedule_template(freq);
            }
            theme::print_sponsor_ad();
            Ok(())
        }
        Cmd::Quarantine(sub) => cmd_quarantine(sub),
        Cmd::Undo { strategy } => cmd_undo(resolve_restore_strategy(strategy)),
        Cmd::Completions { shell } => {
            cmd_completions(shell);
            Ok(())
        }
        Cmd::Growth { root, top_n, json } => {
            let root = root.or_else(dirs::home_dir).unwrap_or_else(|| PathBuf::from("."));
            if json {
                cmd_growth_json(&root, top_n);
            } else {
                cmd_growth(&root, top_n);
            }
            Ok(())
        }
        Cmd::Recap { json } => {
            if json {
                cmd_recap_json();
            } else {
                cmd_recap();
            }
            Ok(())
        }
        Cmd::Snooze(sub) => cmd_snooze(sub),
        Cmd::Catalogue(sub) => cmd_catalogue(sub),
    };
    done.map(|()| ExitCode::SUCCESS)
}

/// `spacebooster completions <shell>` — emit a clap-generated completion
/// script. Useful for piping straight into the shell's rc-file location.
pub(crate) fn cmd_completions(shell: clap_complete::Shell) {
    use clap::CommandFactory;
    let mut cmd = Cli::command();
    clap_complete::generate(shell, &mut cmd, "spacebooster", &mut std::io::stdout());
}

/// A display to draw on, and no terminal on stdin or stdout: launched from a desktop icon,
/// a file manager or a menu, where the command line's output would go nowhere.
fn started_from_desktop() -> bool {
    use std::io::IsTerminal;
    has_display() && !std::io::stdin().is_terminal() && !std::io::stdout().is_terminal()
}

#[cfg(feature = "app")]
fn has_display() -> bool {
    spacebooster_ui::has_display()
}

#[cfg(not(feature = "app"))]
fn has_display() -> bool {
    false
}

/// `spacebooster app` (and `gui`): the desktop app.
#[cfg(feature = "app")]
pub(crate) fn cmd_app(summary: bool, goal: Option<&str>) -> Result<ExitCode> {
    if let Some(id) = goal
        && spacebooster_core::find::goals::goal(id).is_none()
    {
        anyhow::bail!("no goal `{id}` (`spacebooster clean` lists them)");
    }
    // GPU setup first, so the driver's work overlaps the rest of startup.
    let gpu = spacebooster_ui::gpu::GpuSetup::start();
    let home = dirs::home_dir().unwrap_or_else(|| PathBuf::from("."));
    let developer: spacebooster_core::find::engine::DeveloperSource =
        std::sync::Arc::new(move |_cancel, wanted, so_far| {
            super::find::developer_targets(&home, wanted, so_far)
        });
    spacebooster_ui::run(gpu, Some(developer), summary, goal)?;
    Ok(ExitCode::SUCCESS)
}

/// The component gallery (`app --gallery`): the design system's parts, for review.
#[cfg(feature = "app")]
pub(crate) fn cmd_gallery() -> Result<ExitCode> {
    spacebooster_ui::run_gallery(spacebooster_ui::gpu::GpuSetup::start())?;
    Ok(ExitCode::SUCCESS)
}

#[cfg(not(feature = "app"))]
pub(crate) fn cmd_gallery() -> Result<ExitCode> {
    cmd_app(false, None)
}

#[cfg(not(feature = "app"))]
#[expect(clippy::unnecessary_wraps, reason = "same signature as the `app` build, which can fail")]
pub(crate) fn cmd_app(_summary: bool, _goal: Option<&str>) -> Result<ExitCode> {
    use owo_colors::OwoColorize;
    eprintln!(
        "{}",
        "The desktop app is not compiled in. Rebuild with the default features: cargo build --release"
            .bright_red()
            .bold()
    );
    Ok(ExitCode::from(2))
}
