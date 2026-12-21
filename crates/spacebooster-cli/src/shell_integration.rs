//! Lightweight, shell-friendly subcommands.
//!
//!   - `status`  — one-line summary for shell prompts (starship, p10k, etc.)
//!   - `watch`   — live tick every second, summarising disk pressure
//!   - `predict` — based on history, estimate when you'll hit 0% free
//!   - `schedule`— generate a systemd-user / launchd / Task Scheduler stub
//!
//! These are deliberately tiny — they read SQLite for context and call
//! `sysinfo`/`quips::disk_snapshot` for live data, but they don't run a
//! full filesystem scan. Cheap enough to stick in your `PROMPT_COMMAND`.

use std::path::Path;

use anyhow::Result;
use owo_colors::OwoColorize;
use rusqlite::params;
use spacebooster_core::db;

use crate::{quips, theme};

// ─── one-line status ─────────────────────────────────────────────────

/// One-line, shell-prompt-friendly summary. Format:
///   `[disk 78% · reclaim 47G · quarantine 12G · 2 sessions]`
/// Designed for `PS1` / `starship` integration. Outputs plain text when
/// `NO_COLOR` is in effect.
pub(crate) fn status_line(root: &Path) -> String {
    let (disk_total, disk_free) = quips::disk_snapshot(root);
    let usage_pct = ((disk_total - disk_free) * 100).checked_div(disk_total).unwrap_or(0);

    // Read latest known reclaimable for this root from history (if any).
    let reclaim = last_reclaimable_for_root(root).unwrap_or(0);

    // Active quarantine total.
    let (q_bytes, q_sessions) = quarantine_totals().unwrap_or((0, 0));

    let usage_str = format!("disk {usage_pct}%");
    let parts = [
        usage_str,
        format!("reclaim {}", theme::human_bytes(reclaim)),
        format!(
            "quarantine {} · {} session{}",
            theme::human_bytes(q_bytes),
            q_sessions,
            if q_sessions == 1 { "" } else { "s" }
        ),
    ];
    format!("[{}]", parts.join(" · "))
}

/// JSON variant of `status_line`. Returns a compact one-line object
/// with the same fields exposed as bare numbers so a calling script
/// can drive its own formatting / colouring.
pub(crate) fn status_json(root: &Path) -> String {
    let (disk_total, disk_free) = quips::disk_snapshot(root);
    let usage_pct = ((disk_total - disk_free) * 100).checked_div(disk_total).unwrap_or(0);
    let reclaim = last_reclaimable_for_root(root).unwrap_or(0);
    let (q_bytes, q_sessions) = quarantine_totals().unwrap_or((0, 0));
    let body = serde_json::json!({
        "root": root.display().to_string(),
        "disk_total_bytes": disk_total,
        "disk_free_bytes": disk_free,
        "usage_pct": usage_pct,
        "reclaimable_bytes": reclaim,
        "quarantine_bytes": q_bytes,
        "quarantine_sessions": q_sessions,
    });
    body.to_string()
}

/// JSON variant of `print_prediction`. Returns an object describing
/// the linear-fit result, or `{ "available": false }` when there
/// isn't enough history (`< 3` data points).
pub(crate) fn prediction_json(root: &Path) -> Result<String> {
    match predict_disk_out(root)? {
        Some(p) => {
            let body = serde_json::json!({
                "available": true,
                "root": root.display().to_string(),
                "observations": p.observations,
                "bytes_per_day": p.bytes_per_day,
                "disk_total_bytes": p.disk_total,
                "disk_free_bytes": p.disk_free,
                "days_to_full": p.days_to_full,
            });
            Ok(body.to_string())
        }
        None => Ok(serde_json::json!({
            "available": false,
            "root": root.display().to_string(),
            "reason": "insufficient history (need >= 3 scans)"
        })
        .to_string()),
    }
}

fn last_reclaimable_for_root(root: &Path) -> Option<u64> {
    let conn = db::open().ok()?;
    conn.query_row(
        "SELECT total_bytes FROM scan_history WHERE root = ? \
         ORDER BY started_at DESC LIMIT 1",
        params![root.to_string_lossy().to_string()],
        |r| r.get::<_, i64>(0),
    )
    .ok()
    .map(spacebooster_core::num::nonneg_u64)
}

fn quarantine_totals() -> Option<(u64, usize)> {
    let conn = db::open().ok()?;
    let mut stmt = conn
        .prepare(
            "SELECT COALESCE(SUM(total_bytes), 0), COUNT(*) FROM quarantine_session \
             WHERE purged_at IS NULL",
        )
        .ok()?;
    stmt.query_row([], |r| {
        Ok((
            spacebooster_core::num::nonneg_u64(r.get::<_, i64>(0)?),
            usize::try_from(r.get::<_, i64>(1)?).unwrap_or(0),
        ))
    })
    .ok()
}

// ─── watch mode ──────────────────────────────────────────────────────

/// Re-render `status_line` every `interval_seconds` until interrupted.
/// Tracks a moving short-term-rate estimate so the user can see "you're
/// gaining 80 MB/min right now" alongside the snapshot.
pub(crate) fn watch(root: &Path, interval_seconds: u64) -> Result<()> {
    use std::time::{Duration, Instant};

    let interval = Duration::from_secs(interval_seconds.max(1));
    let mut last_used: Option<(Instant, u64)> = None;
    println!(
        "{} {}",
        "Watching".bright_cyan().bold(),
        format!("{} · interval {}s · Ctrl-C to stop", root.display(), interval_seconds).bright_black()
    );
    println!();
    loop {
        // Ctrl-C cooperative exit. We installed a SIGINT handler at
        // startup which sets the cancel atomic instead of terminating
        // the process, so this loop has to check.
        if spacebooster_core::cancel::requested() {
            println!();
            println!("{}", "stopped".bright_black());
            return Ok(());
        }
        let (disk_total, disk_free) = quips::disk_snapshot(root);
        let used = disk_total.saturating_sub(disk_free);
        let rate = if let Some((t, u)) = last_used {
            let dt = t.elapsed().as_secs_f64().max(0.001);
            let du = spacebooster_core::num::u64_to_i64(used) - spacebooster_core::num::u64_to_i64(u);
            Some(spacebooster_core::num::i64_to_f64(du) / dt)
        } else {
            None
        };
        last_used = Some((Instant::now(), used));

        let pct = (used * 100).checked_div(disk_total).unwrap_or(0);
        let rate_str = match rate {
            Some(r) if r.abs() < 1024.0 => format!("{r:>+8.0} B/s"),
            Some(r) if r.abs() < 1024.0 * 1024.0 => format!("{:>+6.1} KB/s", r / 1024.0),
            Some(r) if r.abs() < 1024.0 * 1024.0 * 1024.0 => {
                format!("{:>+6.1} MB/s", r / 1_048_576.0)
            }
            Some(r) => format!("{:>+6.2} GB/s", r / 1_073_741_824.0),
            None => "       —".to_string(),
        };
        let line = format!(
            "  {} {} used · {} free · {:>3}% · rate {}",
            chrono::Local::now().format("%H:%M:%S"),
            theme::human_bytes(used),
            theme::human_bytes(disk_free),
            pct,
            rate_str
        );
        println!("{line}");
        // Sleep in small ticks so Ctrl-C latency stays bounded
        // regardless of the user's interval setting.
        let deadline = Instant::now() + interval;
        while Instant::now() < deadline {
            if spacebooster_core::cancel::requested() {
                break;
            }
            std::thread::sleep(
                Duration::from_millis(100).min(deadline.saturating_duration_since(Instant::now())),
            );
        }
    }
}

// ─── background daemon ──────────────────────────────────────────────

/// Long-running daemon loop: poll disk pressure every `interval` seconds
/// and run `spacebooster scan --auto-clean-safe` against `root` when
/// `usage_pct >= pressure_threshold`. A cooldown gate prevents thrash
/// when one cleanup doesn't bring usage back below the threshold.
///
/// This is *not* a system daemon — there's no fork/setsid, no PID
/// file, no log rotation. It's designed to run under systemd-user, a
/// tmux pane, or `nohup spacebooster watch --daemon &`. Doing the
/// daemonisation here would be a maze of platform-specific code for
/// little gain.
pub(crate) fn watch_daemon(
    root: &Path,
    interval_seconds: u64,
    pressure_threshold: u8,
    cooldown_seconds: u64,
) -> Result<()> {
    use std::time::{Duration, Instant};

    let interval = Duration::from_secs(interval_seconds.max(5));
    let cooldown = Duration::from_secs(cooldown_seconds.max(60));
    let exe = std::env::current_exe().ok().unwrap_or_else(|| std::path::PathBuf::from("spacebooster"));

    println!(
        "{} {}",
        "Daemon started".bright_cyan().bold(),
        format!(
            "root={} · poll {}s · pressure ≥ {}% · cooldown {}s · Ctrl-C to stop",
            root.display(),
            interval.as_secs(),
            pressure_threshold,
            cooldown.as_secs()
        )
        .bright_black()
    );

    let mut last_run: Option<Instant> = None;
    loop {
        if spacebooster_core::cancel::requested() {
            println!("{}", "daemon stopped".bright_black());
            return Ok(());
        }
        let (total, free) = quips::disk_snapshot(root);
        let usage_pct =
            u8::try_from(((total - free) * 100).checked_div(total).unwrap_or(0)).unwrap_or(u8::MAX);
        let timestamp = chrono::Local::now().format("%Y-%m-%d %H:%M:%S");
        if total == 0 {
            println!(
                "  {} {} {}",
                timestamp,
                "·".bright_black(),
                "couldn't read disk space — skipping tick".bright_yellow()
            );
        } else if usage_pct >= pressure_threshold {
            // Some while `elapsed < cooldown`, i.e. a non-zero time is left.
            let cooldown_left =
                last_run.and_then(|t| cooldown.checked_sub(t.elapsed())).filter(|left| !left.is_zero());
            if let Some(cooldown_left) = cooldown_left {
                println!(
                    "  {} {} {}% usage but in cooldown ({}s left)",
                    timestamp,
                    "·".bright_yellow(),
                    usage_pct,
                    cooldown_left.as_secs()
                );
            } else {
                println!("  {} {} {}% usage — triggering auto-clean", timestamp, "⚠".bright_red(), usage_pct);
                let status = spacebooster_core::proc::command(&exe)
                    .args([
                        "scan",
                        "--auto-clean-safe",
                        "--no-banner",
                        "--quiet",
                        "--root",
                        &root.display().to_string(),
                    ])
                    .status();
                match status {
                    Ok(s) if s.success() => {
                        println!("  {} auto-clean run finished cleanly", "✓".bright_green());
                    }
                    Ok(s) => println!("  {} auto-clean exited with status {}", "✗".bright_red(), s),
                    Err(e) => println!("  {} couldn't spawn `spacebooster scan`: {}", "✗".bright_red(), e),
                }
                last_run = Some(Instant::now());
            }
        } else {
            // Heartbeat at low priority so the daemon's output stays
            // readable. Print every tick — useful for `journalctl
            // --user-unit` follow-along.
            println!(
                "  {} {} {}% usage (threshold {}%) — quiet",
                timestamp,
                "·".bright_black(),
                usage_pct,
                pressure_threshold
            );
        }
        // Sleep in small chunks so Ctrl-C stays responsive even when
        // the user picked a long --interval.
        let deadline = Instant::now() + interval;
        while Instant::now() < deadline {
            if spacebooster_core::cancel::requested() {
                break;
            }
            std::thread::sleep(
                Duration::from_millis(200).min(deadline.saturating_duration_since(Instant::now())),
            );
        }
    }
}

// ─── predictive disk-out ────────────────────────────────────────────

/// Use `scan_history` to fit a simple linear rate (bytes/day), then predict
/// when `total_bytes` (= live "used") will reach 100 % of `disk_total`.
///
/// Two implementation simplifications:
///   1. We use *reclaimable* growth as a proxy for overall disk pressure
///      growth — caches grow at roughly the rate user data grows on a
///      dev machine. Crude but useful.
///   2. We do a least-squares fit on the last 30 entries (≤ a few months
///      of usage) so a single weird run doesn't poison the prediction.
///
/// Returns `None` if there isn't enough history to bother extrapolating.
#[expect(clippy::similar_names, reason = "least-squares notation: Σy, Σxy, Σxx")]
pub(crate) fn predict_disk_out(root: &Path) -> Result<Option<PredictionReport>> {
    let conn = db::open()?;
    let mut stmt = conn.prepare(
        "SELECT started_at, total_bytes FROM scan_history \
         WHERE root = ? ORDER BY started_at DESC LIMIT 30",
    )?;
    let rows: Vec<(i64, u64)> = stmt
        .query_map(params![root.to_string_lossy().to_string()], |r| {
            Ok((r.get::<_, i64>(0)?, spacebooster_core::num::nonneg_u64(r.get::<_, i64>(1)?)))
        })?
        .collect::<rusqlite::Result<_>>()?;
    drop(stmt);
    if rows.len() < 3 {
        return Ok(None);
    }
    // Convert to (days since first, reclaimable_bytes) and fit y = a + b·x.
    let Some(&(oldest, _)) = rows.last() else {
        return Ok(None);
    };
    let t0 = spacebooster_core::num::i64_to_f64(oldest);
    let points: Vec<(f64, f64)> = rows
        .iter()
        .map(|(t, b)| {
            let x = (spacebooster_core::num::i64_to_f64(*t) - t0) / 86_400.0;
            let y = spacebooster_core::num::u64_to_f64(*b);
            (x, y)
        })
        .collect();
    let n = spacebooster_core::num::usize_to_f64(points.len());
    let sum_x: f64 = points.iter().map(|p| p.0).sum();
    let sum_y: f64 = points.iter().map(|p| p.1).sum();
    let sum_xy: f64 = points.iter().map(|p| p.0 * p.1).sum();
    let sum_xx: f64 = points.iter().map(|p| p.0 * p.0).sum();
    let denom = n * sum_xx - sum_x * sum_x;
    if denom.abs() < f64::EPSILON {
        return Ok(None);
    }
    let slope = (n * sum_xy - sum_x * sum_y) / denom; // bytes/day

    let (disk_total, disk_free) = quips::disk_snapshot(root);
    if disk_total == 0 {
        return Ok(None);
    }

    let days_to_full =
        if slope > 0.0 { Some(spacebooster_core::num::u64_to_f64(disk_free) / slope) } else { None };

    Ok(Some(PredictionReport {
        observations: rows.len(),
        bytes_per_day: slope,
        disk_total,
        disk_free,
        days_to_full,
    }))
}

#[derive(Debug, Clone)]
pub(crate) struct PredictionReport {
    pub observations: usize,
    pub bytes_per_day: f64,
    pub disk_total: u64,
    pub disk_free: u64,
    pub days_to_full: Option<f64>,
}

pub(crate) fn print_prediction(root: &Path) -> Result<()> {
    theme::section("Disk-out prediction");
    match predict_disk_out(root)? {
        Some(p) => {
            println!("  {} {} observations from history", "·".bright_black(), p.observations);
            let rate_label = if p.bytes_per_day >= 0.0 { "growing" } else { "shrinking" };
            let rate_abs = p.bytes_per_day.abs();
            println!(
                "  {} reclaimable {} at {} / day",
                "·".bright_black(),
                rate_label,
                theme::human_bytes(spacebooster_core::num::f64_to_u64(rate_abs))
            );
            println!(
                "  {} disk: {} of {} ({:.1}% free)",
                "·".bright_black(),
                theme::human_bytes(p.disk_free),
                theme::human_bytes(p.disk_total),
                (spacebooster_core::num::u64_to_f64(p.disk_free)
                    / spacebooster_core::num::u64_to_f64(p.disk_total))
                    * 100.0
            );
            match p.days_to_full {
                Some(d) if d.is_finite() && d > 0.0 => {
                    let label = if d < 14.0 {
                        format!("{d:.1} d").bright_red().bold().to_string()
                    } else if d < 60.0 {
                        format!("{d:.1} d").bright_yellow().to_string()
                    } else {
                        format!("{:.0} d (~{:.0} months)", d, d / 30.0).bright_green().to_string()
                    };
                    println!("  {} estimated time to disk-out: {}", "→".bright_cyan(), label);
                }
                _ => println!(
                    "  {} disk usage is stable or shrinking — no end in sight 🎉",
                    "→".bright_green()
                ),
            }
        }
        None => println!(
            "  {} not enough history yet — run a few more scans (need at least 3)",
            "·".bright_black()
        ),
    }
    Ok(())
}

// ─── schedule generator ──────────────────────────────────────────────

/// What kind of periodic schedule the user wants.
#[derive(Debug, Clone, Copy)]
pub(crate) enum ScheduleFrequency {
    Daily,
    Weekly,
    Monthly,
}

impl ScheduleFrequency {
    pub(crate) fn parse(s: &str) -> Option<Self> {
        match s.to_ascii_lowercase().as_str() {
            "daily" | "day" => Some(Self::Daily),
            "weekly" | "week" => Some(Self::Weekly),
            "monthly" | "month" => Some(Self::Monthly),
            _ => None,
        }
    }
}

/// Print a starter scheduler config for the user to copy into the right
/// place. We don't write it for them — schedulers live in privileged
/// dirs on most platforms and installation paths differ wildly. But the
/// content is correct and ready to paste.
pub(crate) fn print_schedule_template(
    #[cfg_attr(
        not(any(target_os = "linux", target_os = "macos", target_os = "windows")),
        allow(unused_variables)
    )]
    freq: ScheduleFrequency,
) {
    let exe =
        std::env::current_exe().ok().map_or_else(|| "spacebooster".to_string(), |p| p.display().to_string());

    theme::section("Scheduled cleanup — paste-ready templates");
    println!(
        "  {} run: {} {}",
        "·".bright_black(),
        exe.bright_white(),
        "scan --auto-safe --quiet".bright_black()
    );
    println!();

    #[cfg(target_os = "linux")]
    {
        println!("{}", "systemd user service + timer:".bright_cyan().bold());
        println!(
            "{}",
            format!(
                "  # ~/.config/systemd/user/spacebooster.service\n  \
                 [Unit]\n  Description=Spacebooster auto-clean\n\n  \
                 [Service]\n  Type=oneshot\n  ExecStart={} scan --auto-safe --quiet --no-banner\n\n\
                 # ~/.config/systemd/user/spacebooster.timer\n  \
                 [Unit]\n  Description=Spacebooster auto-clean schedule\n\n  \
                 [Timer]\n  OnCalendar={}\n  Persistent=true\n\n  [Install]\n  WantedBy=timers.target\n",
                exe,
                match freq {
                    ScheduleFrequency::Daily => "daily",
                    ScheduleFrequency::Weekly => "weekly",
                    ScheduleFrequency::Monthly => "monthly",
                }
            )
            .bright_black()
        );
        println!(
            "  enable:  systemctl --user daemon-reload && systemctl --user enable --now spacebooster.timer"
        );
    }
    #[cfg(target_os = "macos")]
    {
        let interval = match freq {
            ScheduleFrequency::Daily => 86_400,
            ScheduleFrequency::Weekly => 604_800,
            ScheduleFrequency::Monthly => 2_592_000,
        };
        println!("{}", "launchd LaunchAgent:".bright_cyan().bold());
        println!(
            "{}",
            format!(
                "  # ~/Library/LaunchAgents/com.spacebooster.autoclean.plist\n\
                 <?xml version=\"1.0\" encoding=\"UTF-8\"?>\n\
                 <!DOCTYPE plist PUBLIC \"-//Apple//DTD PLIST 1.0//EN\" \"http://www.apple.com/DTDs/PropertyList-1.0.dtd\">\n\
                 <plist version=\"1.0\"><dict>\n  \
                   <key>Label</key><string>com.spacebooster.autoclean</string>\n  \
                   <key>ProgramArguments</key>\n  <array>\n    <string>{exe}</string>\n    <string>scan</string>\n    <string>--auto-safe</string>\n    <string>--quiet</string>\n  </array>\n  \
                   <key>StartInterval</key><integer>{interval}</integer>\n  \
                   <key>RunAtLoad</key><false/>\n\
                 </dict></plist>\n"
            )
            .bright_black()
        );
        println!("  enable:  launchctl load ~/Library/LaunchAgents/com.spacebooster.autoclean.plist");
    }
    #[cfg(target_os = "windows")]
    {
        let trigger = match freq {
            ScheduleFrequency::Daily => "/SC DAILY",
            ScheduleFrequency::Weekly => "/SC WEEKLY",
            ScheduleFrequency::Monthly => "/SC MONTHLY",
        };
        println!("{}", "Windows Task Scheduler one-liner:".bright_cyan().bold());
        println!(
            "  {}",
            format!(
                "schtasks /Create /TN \"Spacebooster auto-clean\" {trigger} /TR \"\\\"{exe}\\\" scan --auto-safe --quiet --no-banner\""
            )
            .bright_black()
        );
    }
}

/// Actually write a schedule unit/plist/task to the canonical
/// user-level location and try to enable it. Refuses to overwrite an
/// existing file — the user has probably tweaked theirs — and prints
/// a clear path so they can re-run with `--install` after moving it.
///
/// We invoke `spacebooster scan --auto-clean-safe --no-banner --quiet`
/// rather than `--auto-safe`, because the auto-clean-safe path is the
/// fully non-interactive one (no post-scan menu, no picker — exactly
/// what a cron job wants).
#[cfg_attr(
    not(any(target_os = "linux", target_os = "macos", target_os = "windows")),
    allow(unused_variables)
)]
#[expect(
    clippy::too_many_lines,
    reason = "interactive flow moved unchanged out of main.rs in milestone 0; to be split when the Slint app shares it"
)]
#[cfg_attr(
    windows,
    expect(clippy::unnecessary_wraps, reason = "only the Linux and macOS installers can fail")
)]
pub(crate) fn install_schedule(freq: ScheduleFrequency) -> Result<()> {
    let exe =
        std::env::current_exe().ok().map_or_else(|| "spacebooster".to_string(), |p| p.display().to_string());
    theme::section("Installing scheduled auto-clean");

    #[cfg(target_os = "linux")]
    {
        let cfg_dir = dirs::config_dir()
            .ok_or_else(|| anyhow::anyhow!("can't resolve $XDG_CONFIG_HOME"))?
            .join("systemd")
            .join("user");
        std::fs::create_dir_all(&cfg_dir)?;
        let service_path = cfg_dir.join("spacebooster.service");
        let timer_path = cfg_dir.join("spacebooster.timer");
        if service_path.exists() || timer_path.exists() {
            anyhow::bail!(
                "refusing to overwrite an existing unit at {} or {} — move them aside and rerun.",
                service_path.display(),
                timer_path.display(),
            );
        }
        let cal = match freq {
            ScheduleFrequency::Daily => "daily",
            ScheduleFrequency::Weekly => "weekly",
            ScheduleFrequency::Monthly => "monthly",
        };
        let service = format!(
            "[Unit]\nDescription=Spacebooster auto-clean\n\n\
             [Service]\nType=oneshot\nExecStart={exe} scan --auto-clean-safe --no-banner --quiet\n"
        );
        let timer = format!(
            "[Unit]\nDescription=Spacebooster auto-clean schedule\n\n\
             [Timer]\nOnCalendar={cal}\nPersistent=true\n\n\
             [Install]\nWantedBy=timers.target\n"
        );
        std::fs::write(&service_path, service)?;
        std::fs::write(&timer_path, timer)?;
        println!("  {} wrote {}", "✓".bright_green(), service_path.display().to_string().bright_white());
        println!("  {} wrote {}", "✓".bright_green(), timer_path.display().to_string().bright_white());
        // Best-effort enable. If systemd-user isn't running (containers,
        // some servers), we surface the error but don't fail the
        // install — the user can re-run the enable step manually.
        let reload = spacebooster_core::proc::command("systemctl").args(["--user", "daemon-reload"]).status();
        let enable = spacebooster_core::proc::command("systemctl")
            .args(["--user", "enable", "--now", "spacebooster.timer"])
            .status();
        match (reload, enable) {
            (Ok(r), Ok(e)) if r.success() && e.success() => {
                println!(
                    "  {} timer enabled ({} cadence). check: {}",
                    "✓".bright_green(),
                    cal.bright_white(),
                    "systemctl --user status spacebooster.timer".bright_black()
                );
            }
            _ => {
                println!(
                    "  {} systemctl call failed — run this manually: {}",
                    "⚠".bright_yellow(),
                    "systemctl --user daemon-reload && systemctl --user enable --now spacebooster.timer"
                        .bright_black()
                );
            }
        }
    }

    #[cfg(target_os = "macos")]
    {
        let home = dirs::home_dir().ok_or_else(|| anyhow::anyhow!("no home dir"))?;
        let agents_dir = home.join("Library").join("LaunchAgents");
        std::fs::create_dir_all(&agents_dir)?;
        let plist_path = agents_dir.join("com.spacebooster.autoclean.plist");
        if plist_path.exists() {
            anyhow::bail!(
                "refusing to overwrite existing LaunchAgent at {} — move it aside and rerun.",
                plist_path.display()
            );
        }
        let interval = match freq {
            ScheduleFrequency::Daily => 86_400,
            ScheduleFrequency::Weekly => 604_800,
            ScheduleFrequency::Monthly => 2_592_000,
        };
        let plist = format!(
            "<?xml version=\"1.0\" encoding=\"UTF-8\"?>\n\
             <!DOCTYPE plist PUBLIC \"-//Apple//DTD PLIST 1.0//EN\" \
             \"http://www.apple.com/DTDs/PropertyList-1.0.dtd\">\n\
             <plist version=\"1.0\"><dict>\n  \
               <key>Label</key><string>com.spacebooster.autoclean</string>\n  \
               <key>ProgramArguments</key>\n  <array>\n    <string>{exe}</string>\n    \
                 <string>scan</string>\n    <string>--auto-clean-safe</string>\n    \
                 <string>--no-banner</string>\n    <string>--quiet</string>\n  </array>\n  \
               <key>StartInterval</key><integer>{interval}</integer>\n  \
               <key>RunAtLoad</key><false/>\n\
             </dict></plist>\n"
        );
        std::fs::write(&plist_path, plist)?;
        println!("  {} wrote {}", "✓".bright_green(), plist_path.display().to_string().bright_white());
        let load = spacebooster_core::proc::command("launchctl")
            .args(["load", &plist_path.display().to_string()])
            .status();
        match load {
            Ok(s) if s.success() => println!(
                "  {} LaunchAgent loaded — Spacebooster will run every {} seconds.",
                "✓".bright_green(),
                interval
            ),
            _ => println!(
                "  {} launchctl load failed — run this manually: {}",
                "⚠".bright_yellow(),
                format!("launchctl load {}", plist_path.display()).bright_black()
            ),
        }
    }

    #[cfg(target_os = "windows")]
    {
        let trigger = match freq {
            ScheduleFrequency::Daily => "DAILY",
            ScheduleFrequency::Weekly => "WEEKLY",
            ScheduleFrequency::Monthly => "MONTHLY",
        };
        let task_name = "Spacebooster auto-clean";
        // Quote the exe path explicitly so spaces in `C:\Program Files\…`
        // survive schtasks's own parsing of the /TR argument.
        let tr = format!("\"{exe}\" scan --auto-clean-safe --no-banner --quiet");
        let status = spacebooster_core::proc::command("schtasks")
            .args(["/Create", "/F", "/TN", task_name, "/SC", trigger, "/TR", &tr])
            .status();
        match status {
            Ok(s) if s.success() => println!(
                "  {} registered task \"{}\" with {} trigger.",
                "✓".bright_green(),
                task_name.bright_white(),
                trigger
            ),
            _ => println!(
                "  {} schtasks failed — try running this command from an elevated shell.",
                "⚠".bright_yellow()
            ),
        }
    }

    #[cfg(not(any(target_os = "linux", target_os = "macos", target_os = "windows")))]
    {
        anyhow::bail!("--install is only implemented for Linux, macOS, and Windows");
    }

    Ok(())
}
