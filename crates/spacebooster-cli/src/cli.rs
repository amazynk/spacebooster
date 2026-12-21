//! Clap definitions.

use std::path::PathBuf;

use clap::{Parser, Subcommand, ValueEnum};

#[expect(clippy::struct_excessive_bools, reason = "command-line flags")]
#[derive(Debug, Parser)]
#[command(
    name = "spacebooster",
    version,
    about = "Spacebooster — cleaner on steroids. Reclaim your disk safely.",
    long_about = None,
    arg_required_else_help = false,
)]
pub(crate) struct Cli {
    #[command(subcommand)]
    pub command: Option<Cmd>,

    /// Skip the splash banner.
    #[arg(long, global = true)]
    pub no_banner: bool,

    /// Disable all ANSI colour and styling. Equivalent to setting the
    /// `NO_COLOR` environment variable (https://no-color.org). Useful for
    /// CI logs, plain-text pipes, and accessibility tools.
    #[expect(clippy::doc_markdown, reason = "this doc comment is the --help text, shown verbatim")]
    #[arg(long, global = true)]
    pub no_color: bool,

    /// On the *direct* cleanup path (i.e. `--no-quarantine`), route through
    /// the OS trash (Recycle Bin / .Trash / XDG Trash) instead of `unlink`.
    /// Default comes from `use_os_trash` in `~/.spacebooster/config.toml`
    /// (built-in default: enabled).
    #[arg(long, global = true, conflicts_with = "no_trash")]
    pub trash: bool,

    /// On the *direct* cleanup path, skip OS trash and call `unlink`
    /// directly. Faster on huge trees, but loses OS-level recovery.
    #[arg(long, global = true, conflicts_with = "trash")]
    pub no_trash: bool,

    /// Quarantine instead of delete (default if config / built-in says
    /// so). Mutually exclusive with `--no-quarantine`.
    #[arg(long, global = true, conflicts_with = "no_quarantine")]
    pub quarantine: bool,

    /// Skip quarantine: direct delete on every cleanup. Mutually
    /// exclusive with `--quarantine`.
    #[arg(long, global = true, conflicts_with = "quarantine")]
    pub no_quarantine: bool,

    /// Show every cleanup result line, including items that freed less
    /// than `small_item_threshold_bytes` (default 1 MiB). Without this,
    /// tiny results are collapsed into a single summary line so the
    /// list stays scannable.
    #[arg(long, global = true)]
    pub show_small: bool,

    /// Turn humor off for this run. The output becomes strictly
    /// laconic — same code paths, no wisecracks. Useful in CI,
    /// scripted runs, or when you just want the numbers. Equivalent
    /// to setting `humor = false` in `~/.spacebooster/config.toml`.
    #[arg(long, global = true)]
    pub serious: bool,

    /// Show extra diagnostic lines: drive-type probe summary, chosen
    /// scan mode and its reason, etc. Default is quieter — just the
    /// scan root + the bars.
    #[arg(short = 'v', long, global = true)]
    pub verbose: bool,

    /// Extra paths to skip during scanning. Repeatable. These are
    /// merged with the `skip_paths` list from config. Walkers drop
    /// matching directories silently. Useful for ad-hoc exclusion of
    /// a network mount or a slow remote-backed directory.
    #[arg(long, global = true, value_name = "PATH")]
    pub skip_path: Vec<std::path::PathBuf>,
}

impl Cli {
    /// `Some(true)` / `Some(false)` if the user supplied a flag, else `None`.
    pub(crate) fn quarantine_override(&self) -> Option<bool> {
        if self.quarantine {
            Some(true)
        } else if self.no_quarantine {
            Some(false)
        } else {
            None
        }
    }

    /// Same shape as `quarantine_override` but for OS trash.
    pub(crate) fn trash_override(&self) -> Option<bool> {
        if self.trash {
            Some(true)
        } else if self.no_trash {
            Some(false)
        } else {
            None
        }
    }
}

/// `spacebooster move`.
#[derive(Debug, clap::Args)]
pub(crate) struct MoveArgs {
    /// What to move: files or folders (VM disks, AI models, old projects…).
    #[arg(required = true)]
    pub paths: Vec<PathBuf>,
    /// The folder on the other drive to move them into.
    #[arg(long)]
    pub to: PathBuf,
    /// Move now (otherwise only show what would happen).
    #[arg(long)]
    pub yes: bool,
}

#[derive(Debug, Subcommand)]
pub(crate) enum Cmd {
    /// Find space for everyone: plain-language groups (Downloads, Trash, browser and app
    /// caches, system junk, apps you don't use, large and old files, duplicates, cloud).
    /// Lists by default; `--clean` moves the ticked (SAFE) items to quarantine, and
    /// `spacebooster undo` brings them back.
    Find(FindArgs),
    /// What you could clean, by area and goal, biggest win first (the app's Home as text).
    /// Runs only the quick per-goal searches.
    Goals(GoalsArgs),
    /// One goal as text: its groups and items, with the ones that would be ticked marked.
    /// Lists by default; `--yes` moves the ticked items to quarantine. `spacebooster clean`
    /// alone lists the goals.
    Clean(CleanArgs),
    /// Move files or folders to another drive: copy, check every file with BLAKE3, then move
    /// the original to quarantine (so `spacebooster undo` brings it back). Shows the plan by
    /// default; `--yes` moves.
    Move(MoveArgs),
    /// Scan for reclaimable space and present an interactive picker (default).
    Scan(ScanArgs),
    /// List the built-in target catalogue and exit.
    List,
    /// Just compute the report and print JSON (machine-readable).
    Report(ScanArgs),
    /// Open the desktop app (also what `spacebooster` with no arguments does when started
    /// from a desktop rather than a terminal). `gui` is an alias.
    #[command(visible_alias = "gui")]
    App {
        /// Open on the summary and start "Find space" right away (what the low-space
        /// notification's button does).
        #[arg(long)]
        summary: bool,
        /// Open on this goal's screen (`downloads`, `large`, … as `spacebooster clean` lists
        /// them): what a reminder about one goal opens.
        #[arg(long, value_name = "GOAL")]
        goal: Option<String>,
        /// Open the component gallery instead: every part of the design system in each of its
        /// states, for reviewing the look (a developer tool).
        #[arg(long, hide = true)]
        gallery: bool,
        /// A `spacebooster:` link the system passes when a notification is clicked (Windows);
        /// `spacebooster:summary` is the same as `--summary`.
        #[arg(hide = true)]
        link: Option<String>,
    },
    /// Self-check the state DB, quarantine root, manifests, and config.
    /// Use `--reconstruct` to rebuild missing manifests / reimport orphans.
    Doctor {
        /// Try to repair what can be repaired automatically.
        #[arg(long)]
        reconstruct: bool,
    },
    /// Launch the full-screen text UI (ratatui-based). Same scan logic
    /// as `scan`, but lets you browse categories, filter, multi-select
    /// across categories, and trigger cleanup with a single key.
    Tui(ScanArgs),
    /// Print a one-line shell-prompt-friendly status. Reads cached
    /// numbers from the SQLite state DB — no filesystem scan.
    Status {
        /// Filter results to this scan root (defaults to home).
        #[arg(short, long)]
        root: Option<std::path::PathBuf>,
        /// Emit a JSON object instead of a one-line text status. Useful
        /// for prompt scripts that want to drive their own formatting,
        /// or for monitoring agents.
        #[arg(long)]
        json: bool,
    },
    /// Live disk-pressure monitor. Re-renders every `--interval` seconds
    /// (default 2) until Ctrl-C. Pass `--daemon` to drop the live
    /// rendering and run a quiet background loop that auto-runs the
    /// SAFE-only cleanup whenever the disk crosses a pressure
    /// threshold.
    Watch {
        /// Check the drives once and notify if one is almost full (or the monthly reminder is
        /// due), as switched on in the app's Settings → Reminders, then exit. This is what the
        /// OS scheduler runs every hour.
        #[arg(long, conflicts_with = "daemon")]
        once: bool,
        #[arg(short, long)]
        root: Option<std::path::PathBuf>,
        /// Refresh interval in seconds.
        #[arg(short, long, default_value_t = 2)]
        interval: u64,
        /// Run in background-daemon mode instead of the live monitor.
        /// Polls disk pressure every `--interval` seconds (default
        /// 60s in daemon mode). When the used-% crosses
        /// `--pressure`, triggers `scan --auto-clean-safe` against
        /// `--root`. Designed to be run from a long-lived terminal,
        /// `tmux`, or under `systemd-run --user`.
        #[arg(long)]
        daemon: bool,
        /// Pressure threshold (% used) at which the daemon runs an
        /// auto-clean. Only meaningful with `--daemon`.
        #[arg(long, default_value_t = 90)]
        pressure: u8,
        /// Minimum time between auto-clean runs, in seconds. Avoids
        /// thrash if a cleanup doesn't bring usage below the
        /// threshold immediately. Default: 1 hour.
        #[arg(long, default_value_t = 3600)]
        cooldown: u64,
    },
    /// Predict when this disk will fill up at current growth rate.
    /// Uses the SQLite scan history (needs ≥ 3 scans to extrapolate).
    Predict {
        #[arg(short, long)]
        root: Option<std::path::PathBuf>,
        /// Emit a JSON object with the prediction fields (slope, days
        /// until full, confidence, raw data points) instead of the
        /// human-readable summary card.
        #[arg(long)]
        json: bool,
    },
    /// Print paste-ready scheduler config for daily/weekly/monthly
    /// auto-cleanups. Platform-aware (systemd-user / launchd / Task
    /// Scheduler).
    Schedule {
        /// daily | weekly | monthly
        frequency: String,
        /// Don't just print — drop the unit/plist/Task XML in the
        /// canonical user-level location and run the enable command.
        /// Linux: writes `~/.config/systemd/user/spacebooster.{service,timer}`
        /// and runs `systemctl --user daemon-reload && systemctl --user
        /// enable --now spacebooster.timer`. macOS: writes the `LaunchAgent`
        /// plist under `~/Library/LaunchAgents/` and runs `launchctl load`.
        /// Windows: runs `schtasks /Create ...` directly.
        #[arg(long)]
        install: bool,
    },
    /// Manage the quarantine: list held sessions, restore items back to
    /// their original paths, purge sessions (manually or by TTL).
    #[command(subcommand)]
    Quarantine(QuarantineCmd),
    /// Restore the most recent quarantine session in one command —
    /// shorthand for `spacebooster quarantine restore <latest-id>`.
    /// Refuses to overwrite anything created at the original paths
    /// since quarantine; pass `--strategy overwrite|rename` to change.
    Undo {
        /// What to do if the destination already exists. When omitted,
        /// uses `default_restore_strategy` from config (built-in
        /// default "prompt").
        #[arg(long, value_parser = parse_strategy)]
        strategy: Option<RestoreStrategyArg>,
    },
    /// Print a shell completion script to stdout. Pipe it into the
    /// right rc-file location, e.g. `spacebooster completions bash > \
    /// /etc/bash_completion.d/spacebooster` or, for fish,
    /// `spacebooster completions fish > ~/.config/fish/completions/spacebooster.fish`.
    Completions {
        /// Target shell.
        #[arg(value_enum)]
        shell: clap_complete::Shell,
    },
    /// Show which scan targets are growing (or shrinking) the fastest
    /// at this root, based on the last ~60 days of scan history. No
    /// filesystem scan — reads from the SQLite history table.
    Growth {
        /// Scan root to analyse. Defaults to home.
        #[arg(short, long)]
        root: Option<std::path::PathBuf>,
        /// Show at most this many rows.
        #[arg(short = 'n', long, default_value_t = 15)]
        top_n: usize,
        /// Emit a JSON array of `{target, slope_per_day, delta_bytes,
        /// pct_change}` records instead of the human-readable table.
        #[arg(long)]
        json: bool,
    },
    /// Lifetime-of-the-tool recap card: total bytes freed, biggest
    /// single cleanup, longest streak, monthly trend. Reads from the
    /// SQLite history table — no filesystem scan.
    Recap {
        /// Emit a JSON object with the recap fields (totals, streaks,
        /// monthly aggregates) instead of the styled card.
        #[arg(long)]
        json: bool,
    },
    /// Manage the per-target snooze list. Snoozed targets are
    /// hidden from the post-scan picker and from guided cleanup
    /// for N days. Use this to silence "yes I know about my
    /// huge Cargo registry, please stop asking" while still
    /// being shown the rest of the catalogue.
    #[command(subcommand)]
    Snooze(SnoozeCmd),
    /// Manage the user catalogue overlay — extra `[[target]]`
    /// entries that augment the built-in catalogue (see
    /// `spacebooster list` to view both). Overlays live in
    /// `~/.spacebooster/catalogue/*.toml`.
    #[command(subcommand)]
    Catalogue(CatalogueCmd),
}

/// Arguments of `spacebooster find`.
#[expect(clippy::struct_excessive_bools, reason = "command-line flags")]
#[derive(Debug, Clone, clap::Args)]
pub(crate) struct FindArgs {
    /// Print the whole result as one JSON document (the model the app uses).
    #[arg(long, conflicts_with = "stream")]
    pub json: bool,
    /// Print events as JSON Lines while the search runs (groups as they are found).
    #[arg(long)]
    pub stream: bool,
    /// Also list the developer catalogue (caches, build outputs, toolchains).
    #[arg(long)]
    pub developer: bool,
    /// Only these sections. Repeatable.
    #[arg(long, value_enum, value_name = "SECTION")]
    pub section: Vec<spacebooster_core::find::Section>,
    /// Show every item with its id (for `--select`), not just the first few.
    #[arg(long)]
    pub all: bool,
    /// Move the ticked items (SAFE and undoable only) to quarantine.
    #[arg(long)]
    pub clean: bool,
    /// Also act on this finding (any risk: you chose it). Repeatable; ids come from `--all`.
    #[arg(long, value_name = "ID")]
    pub select: Vec<String>,
    /// Allow actions that can't be undone: emptying the Trash and OS cleanups
    /// (journalctl --vacuum, DISM, apt-get clean, flatpak uninstall --unused, snap remove…).
    #[arg(long)]
    pub confirm_irreversible: bool,
    /// Show what `--clean` / `--select` would do without changing anything.
    #[arg(long)]
    pub dry_run: bool,
    /// Label for the quarantine session.
    #[arg(long)]
    pub tag: Option<String>,
    /// Folders to search for large files and duplicates (default: your home). Repeatable.
    #[arg(long, value_name = "DIR")]
    pub path: Vec<PathBuf>,
    /// Files at least this many MiB are "large" (default 500).
    #[arg(long, value_name = "MIB")]
    pub large_min_mb: Option<u64>,
    /// Downloads and large files not opened for this many days are "old".
    #[arg(long, value_name = "DAYS")]
    pub old_days: Option<u64>,
    /// Which duplicate to keep, in order of preference. Repeatable
    /// (default: synced, personal-folder, oldest).
    #[arg(long, value_enum, value_name = "RULE")]
    pub keep: Vec<spacebooster_core::find::KeepRule>,
    /// Print the engine's English messages as a Fluent (.ftl) file and exit.
    #[arg(long)]
    pub print_ftl: bool,
    /// Search a fixture tree laid out like `--fixture-os` instead of this computer. Every OS
    /// operation is refused. For tests and demos.
    #[arg(long, hide = true, value_name = "DIR")]
    pub fixture_root: Option<PathBuf>,
    #[arg(long, hide = true, value_enum, default_value = "linux")]
    pub fixture_os: spacebooster_core::find::TargetOs,
}

/// Options shared by `goals` and `clean`.
#[derive(Debug, clap::Args)]
pub(crate) struct GoalSearchArgs {
    /// Print JSON for scripts instead of text.
    #[arg(long)]
    pub json: bool,
    /// Include the Developer area even when no developer tools are found.
    #[arg(long)]
    pub developer: bool,
    /// Folders to search for large files and duplicates (default: your home). Repeatable.
    #[arg(long, value_name = "DIR")]
    pub path: Vec<PathBuf>,
    /// Search a fixture tree laid out like `--fixture-os` instead of this computer. For tests.
    #[arg(long, hide = true, value_name = "DIR")]
    pub fixture_root: Option<PathBuf>,
    #[arg(long, hide = true, value_enum, default_value = "linux")]
    pub fixture_os: spacebooster_core::find::TargetOs,
    /// "Now" for the not-used filter, in seconds since the epoch. For tests.
    #[arg(long, hide = true)]
    pub now: Option<i64>,
}

#[derive(Debug, clap::Args)]
pub(crate) struct GoalsArgs {
    /// Only this area.
    #[arg(long, value_enum)]
    pub area: Option<spacebooster_core::find::Area>,
    #[command(flatten)]
    pub search: GoalSearchArgs,
}

#[expect(clippy::struct_excessive_bools, reason = "command-line flags")]
#[derive(Debug, clap::Args)]
pub(crate) struct CleanArgs {
    /// The goal (`spacebooster clean` lists them), or `update` with `--need` to make room for a
    /// system update.
    pub goal: Option<String>,
    /// With `update`: how much room is needed (`25G`, `800M`). The safest items across every
    /// goal are picked until it's reached.
    #[arg(long, value_name = "SIZE", value_parser = parse_size)]
    pub need: Option<u64>,
    /// Only count items not used for this long: `30d`, `6m`, `1y`, or `all` (default: the
    /// goal's own).
    #[arg(long, value_name = "AGE", value_parser = parse_age)]
    pub unused: Option<u32>,
    /// Move the ticked items to quarantine without asking.
    #[arg(long, short = 'y')]
    pub yes: bool,
    /// Also clean items rated "moderate" that are past the filter (personal files never).
    #[arg(long, value_enum, value_name = "RISK")]
    pub include: Option<IncludeRisk>,
    /// Also clean these items, whatever their rating. Ids come from `--all`. Repeatable or
    /// comma-separated.
    #[arg(long, value_name = "ID", value_delimiter = ',')]
    pub only: Vec<String>,
    /// Allow items that can't be undone (emptying the Trash, OS cleanups).
    #[arg(long)]
    pub allow_permanent: bool,
    /// Show what `--yes` would do without changing anything (listing is the default anyway).
    #[arg(long)]
    pub dry_run: bool,
    /// Show every item with its id, not just the first few per group.
    #[arg(long)]
    pub all: bool,
    /// Label for the quarantine session.
    #[arg(long)]
    pub tag: Option<String>,
    #[command(flatten)]
    pub search: GoalSearchArgs,
}

/// How far `--include` widens what `clean --yes` takes.
#[derive(Debug, Clone, Copy, PartialEq, Eq, ValueEnum)]
pub(crate) enum IncludeRisk {
    Moderate,
}

/// `30d`, `6m`, `1y`, `12w` or `all` → days (`all` is 0, "everything").
pub(crate) fn parse_age(s: &str) -> std::result::Result<u32, String> {
    let s = s.trim().to_ascii_lowercase();
    if s == "all" || s == "0" {
        return Ok(0);
    }
    let (num, unit) = s.split_at(s.find(|c: char| !c.is_ascii_digit()).unwrap_or(s.len()));
    let n: u32 = num.parse().map_err(|_| format!("`{s}`: use a number and d, w, m or y, like 6m"))?;
    let per = match unit {
        "" | "d" => 1,
        "w" => 7,
        "m" => 30,
        "y" => 365,
        _ => return Err(format!("`{s}`: the unit is d, w, m or y")),
    };
    Ok(n.saturating_mul(per))
}

/// `spacebooster snooze` subcommands.
#[derive(Debug, Subcommand)]
pub(crate) enum SnoozeCmd {
    /// Show every active snooze (or all, with `--all`). Reads the
    /// SQLite snooze table — no filesystem scan.
    List {
        /// Also show snoozes that have already expired (kept in
        /// the DB until manually cleared, useful for audit).
        #[arg(long)]
        all: bool,
        /// Restrict to a specific scan root (defaults to all roots).
        #[arg(short, long)]
        root: Option<std::path::PathBuf>,
    },
    /// Snooze a specific target id for N days under a given root.
    /// `target_id` matches what the picker / `spacebooster list`
    /// shows. The target need not currently exist on disk.
    Add {
        target_id: String,
        /// Days from now until the snooze expires.
        #[arg(short, long, default_value_t = 30)]
        days: i64,
        /// Scan root the snooze applies to (defaults to your home
        /// directory — the same default the scan uses).
        #[arg(short, long)]
        root: Option<std::path::PathBuf>,
    },
    /// Clear one target's snooze under a root.
    Remove {
        target_id: String,
        #[arg(short, long)]
        root: Option<std::path::PathBuf>,
    },
    /// Wipe every snooze (optionally scoped to a root).
    Clear {
        #[arg(short, long)]
        root: Option<std::path::PathBuf>,
    },
}

/// `spacebooster catalogue` subcommands. All operate on
/// `~/.spacebooster/catalogue/*.toml` — the user-level overlay layered
/// on top of the built-in catalogue at scan time.
#[derive(Debug, Subcommand)]
pub(crate) enum CatalogueCmd {
    /// Print the path to the overlay directory and the names of any
    /// files in it. Useful as the first stop when troubleshooting why
    /// a custom entry isn't showing up in `spacebooster list`.
    Path,
    /// Install (or refresh) an overlay file by copying a local TOML
    /// into the overlay directory. Existing files with the same name
    /// are replaced; the source is validated first, so a broken TOML
    /// won't clobber a working install.
    Install {
        /// Local path to a TOML file containing `[[target]]` entries.
        source: std::path::PathBuf,
        /// Optional: rename on copy. By default the source filename
        /// is preserved.
        #[arg(short, long)]
        name: Option<String>,
    },
    /// Validate a local TOML overlay file (or every file in the
    /// overlay directory if no path is given). Doesn't modify
    /// anything — just reports what would parse and what wouldn't.
    Validate { source: Option<std::path::PathBuf> },
    /// Remove a single overlay file by name from
    /// `~/.spacebooster/catalogue/`. Pass just the filename (e.g.
    /// `mycorp.toml`), not the absolute path.
    Remove { name: String },
}

/// Subcommands of `spacebooster quarantine ...`.
#[derive(Debug, Subcommand)]
pub(crate) enum QuarantineCmd {
    /// List active quarantine sessions (most recent first). Pass `--all`
    /// to also show sessions that have already been purged.
    List {
        /// Include sessions that were already purged.
        #[arg(long)]
        all: bool,
    },
    /// Show every item inside a specific session.
    Show {
        /// Session id (run `spacebooster quarantine list` to see them).
        session_id: String,
    },
    /// Restore a whole session or a single item back to its original path.
    Restore {
        /// Session id, or `session/item_id` to restore a single item.
        target: String,
        /// What to do if the destination already exists. When omitted,
        /// uses `default_restore_strategy` from config (built-in default
        /// "prompt").
        #[arg(long, value_parser = parse_strategy)]
        strategy: Option<RestoreStrategyArg>,
    },
    /// Purge quarantine data. By default purges every session whose TTL
    /// has expired. Pass a session id to purge a specific one, or
    /// `--all` to wipe everything.
    Purge {
        /// Specific session id to purge.
        session_id: Option<String>,
        /// Purge every session, regardless of TTL.
        #[arg(long)]
        all: bool,
    },
}

/// Mirrors `quarantine::RestoreStrategy` for clap parsing.
#[derive(Debug, Clone, Copy)]
pub enum RestoreStrategyArg {
    Prompt,
    Overwrite,
    Rename,
    Refuse,
}

fn parse_strategy(s: &str) -> Result<RestoreStrategyArg, String> {
    match s.to_ascii_lowercase().as_str() {
        "prompt" => Ok(RestoreStrategyArg::Prompt),
        "overwrite" => Ok(RestoreStrategyArg::Overwrite),
        "rename" => Ok(RestoreStrategyArg::Rename),
        "refuse" => Ok(RestoreStrategyArg::Refuse),
        other => Err(format!("unknown restore strategy '{other}' (try: prompt|overwrite|rename|refuse)")),
    }
}

impl From<RestoreStrategyArg> for spacebooster_core::quarantine::RestoreStrategy {
    fn from(a: RestoreStrategyArg) -> Self {
        use spacebooster_core::quarantine::RestoreStrategy as R;
        match a {
            RestoreStrategyArg::Prompt => R::Prompt,
            RestoreStrategyArg::Overwrite => R::Overwrite,
            RestoreStrategyArg::Rename => R::Rename,
            RestoreStrategyArg::Refuse => R::Refuse,
        }
    }
}

#[expect(clippy::struct_excessive_bools, reason = "command-line flags")]
#[derive(Debug, Clone, clap::Args)]
pub(crate) struct ScanArgs {
    /// Directory to scan for project-local artefacts & "big folders".
    /// Defaults to your home directory.
    #[arg(short, long)]
    pub root: Option<PathBuf>,

    /// Max recursion depth for project discovery.
    #[arg(long, default_value_t = 6)]
    pub max_depth: usize,

    /// Max depth for the "biggest folders" sweep.
    #[arg(long, default_value_t = 4)]
    pub bigdir_depth: usize,

    /// How many biggest folders to surface.
    #[arg(long, default_value_t = 30)]
    pub top_n: usize,

    /// Skip the disk-wide "biggest folders" sweep.
    #[arg(long)]
    pub no_big_folders: bool,

    /// Skip the bloated-`.git`-repo sweep. By default we look for repos
    /// where `git gc --aggressive` would meaningfully shrink things.
    #[arg(long)]
    pub no_git_repack: bool,

    /// Force SSD-style parallel scans, or force serial scans, or run the
    /// runtime random-stat probe (default). The probe is the source of
    /// truth — explicit overrides bypass it entirely.
    #[arg(long, value_enum)]
    pub ssd: Option<SsdOverride>,

    /// Skip the runtime speed probe and just trust the topology hint. By
    /// default we briefly probe random-read latency on the scan root and use
    /// that to pick parallel vs. serial — measured truth beats `/sys` lies.
    #[arg(long)]
    pub no_probe: bool,

    /// Don't ask — just print the plan and exit. Touches nothing.
    #[arg(long)]
    pub dry_run: bool,

    /// Skip the interactive picker and clean every SAFE-risk target.
    #[arg(long)]
    pub auto_safe: bool,

    /// One-shot non-interactive cleanup of every SAFE-risk target,
    /// without ever showing the picker or the post-scan menu. Useful
    /// for cron / systemd / CI: writes a one-line summary and exits.
    /// Combine with `--no-banner --quiet` for the quietest output.
    #[arg(long)]
    pub auto_clean_safe: bool,

    /// Show the picker as a tree grouped by Category (with collapsible
    /// section headers) instead of the flat ranked list. Useful when
    /// you want to triage all the Rust / Node / etc. caches together
    /// rather than walk a global by-size ranking.
    #[arg(long)]
    pub group: bool,

    /// Open the picker biggest first: every item in one list by size, its goal in brackets.
    /// Switch with `v` in the picker; the picker remembers the view you leave it in.
    #[arg(long, conflicts_with = "by_goal")]
    pub flat: bool,

    /// Open the picker by goal, under the app's areas and goals (the default).
    #[arg(long)]
    pub by_goal: bool,

    /// Allow cleaning DANGER-level targets. Without this flag they're skipped.
    #[arg(long)]
    pub force: bool,

    /// Skip the splash banner inside subcommand contexts.
    #[arg(long)]
    pub quiet: bool,

    /// Show every item, including HIGH/DANGER entries that are negligible
    /// relative to the total haul. By default those are filtered out so the
    /// list stays useful.
    #[arg(long)]
    pub show_all: bool,

    /// Benchmark mode — skip the picker, print one line of metrics
    /// (time / files-per-sec / MB/s read / IOPS) and exit. Designed for
    /// before/after measurement.
    #[arg(long)]
    pub bench: bool,

    /// Comma-separated target IDs to skip during the scan. Useful for
    /// benchmarks where you want to exclude one massive target (e.g.
    /// `--exclude sys-downloads-old`).
    #[arg(long, value_delimiter = ',')]
    pub exclude: Vec<String>,

    /// How to rank the result list. `size` is biggest first (default).
    /// `opportunity` weights bytes × age ÷ regen-cost — the items where
    /// cleanup is most worth doing. `age` is oldest first.
    #[arg(long, value_enum, default_value_t = spacebooster_core::opportunity::SortMode::Size)]
    pub sort: spacebooster_core::opportunity::SortMode,

    /// Knapsack mode: instead of opening the picker, automatically choose
    /// the *cheapest* set of items that frees at least this much disk.
    /// Accepts `"50G"`, `"100MB"`, `"2.5GiB"`, or a raw byte count.
    /// Pairs naturally with `--auto-safe` and `--quarantine`.
    #[arg(long, value_parser = parse_size)]
    pub free: Option<u64>,

    /// Write a self-contained HTML report to this path (no external CSS/JS,
    /// safe to email, view offline). Implies `--dry-run` semantics — we
    /// always produce the report file, never modify the disk.
    #[arg(long)]
    pub html: Option<std::path::PathBuf>,

    /// Optional tag attached to the resulting quarantine session, e.g.
    /// `--tag "pre-OS-upgrade"`. Persisted alongside the session id;
    /// shown by `spacebooster quarantine list` so you can identify
    /// sessions by intent rather than just timestamp.
    #[arg(long, value_name = "LABEL")]
    pub tag: Option<String>,
}

/// Parse a human-friendly byte size: `50G`, `2.5GiB`, `100MB`, etc.
pub(crate) fn parse_size(s: &str) -> Result<u64, String> {
    let s = s.trim();
    if s.is_empty() {
        return Err("empty size".into());
    }
    let (num_part, suffix) =
        s.find(|c: char| !c.is_ascii_digit() && c != '.').map_or((s, ""), |i| s.split_at(i));
    let n: f64 = num_part.parse().map_err(|e| format!("not a number: {e}"))?;
    let multiplier: u64 = match suffix.trim().to_ascii_uppercase().as_str() {
        "" | "B" => 1,
        "K" | "KB" => 1_000,
        "KI" | "KIB" => 1024,
        "M" | "MB" => 1_000_000,
        "MI" | "MIB" => 1024 * 1024,
        "G" | "GB" => 1_000_000_000,
        "GI" | "GIB" => 1024 * 1024 * 1024,
        "T" | "TB" => 1_000_000_000_000,
        "TI" | "TIB" => 1024u64 * 1024 * 1024 * 1024,
        other => return Err(format!("unknown size suffix: {other}")),
    };
    Ok(spacebooster_core::num::f64_to_u64(n * spacebooster_core::num::u64_to_f64(multiplier)))
}

#[derive(Debug, Clone, Copy, ValueEnum)]
pub(crate) enum SsdOverride {
    /// Treat the drive as SSD (parallel).
    Yes,
    /// Treat the drive as non-SSD (serial).
    No,
    /// Use detection (default).
    Auto,
}
