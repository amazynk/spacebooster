//! Pretty-print the scan report and present the interactive picker.

use std::collections::BTreeMap;

use anyhow::Result;
use console::{Alignment, pad_str};
use dialoguer::{Confirm, theme::ColorfulTheme};
use owo_colors::OwoColorize;
use spacebooster_core::{
    cleaner::CleanOutcome,
    config::Config as SbConfig,
    models::{Category, CleanupMethod, RiskLevel, ScanReport, ScanTarget},
};

use crate::theme;

/// Build the lines shown in the picker's detail panel for a single target.
/// Includes header metadata + (for path-based targets) the top-N biggest
/// immediate children of the first path. We deliberately don't recurse
/// further: even a 1-deep size sum can be expensive on huge dirs, and
/// the user usually just needs to see "what's eating this folder."
pub(crate) fn build_detail_lines(t: &ScanTarget) -> crate::picker::DetailContent {
    use owo_colors::OwoColorize;

    use crate::picker::DetailLine;
    let mut lines: Vec<DetailLine> = Vec::new();
    lines.push(DetailLine::info(format!("Name:        {}", t.name).bright_white().bold().to_string()));
    lines.push(DetailLine::info(format!("ID:          {}", t.id).bright_black().to_string()));
    lines.push(DetailLine::info(format!("Size:        {}", theme::bytes_coloured(t.size))));
    lines.push(DetailLine::info(format!("Files:       {}", t.file_count)));
    lines.push(DetailLine::info(format!("Risk:        {}", risk_label_for_detail(t.risk))));
    lines.push(DetailLine::info(format!("Category:    {}", t.category.label())));
    lines.push(DetailLine::info(format!("Last used:   {}", format_age(t.last_used))));
    lines.push(DetailLine::info(format!("Cleanup:     {}", method_short(t))));
    lines.push(DetailLine::info(String::new()));
    lines.push(DetailLine::info("Paths:".bright_black().to_string()));
    for p in &t.paths {
        lines.push(DetailLine::info(format!("  {}", p.display().to_string().bright_cyan())));
    }
    lines.push(DetailLine::info(String::new()));
    lines.push(DetailLine::info("Description:".bright_black().to_string()));
    for line in textwrap_lines(&t.description, 80) {
        lines.push(DetailLine::info(format!("  {line}")));
    }

    // For directory paths, list the top 10 biggest immediate
    // children — and make each one a *selectable* row so the user
    // can opt into cleaning a subset of the directory without
    // committing to the whole target.
    if let Some(p) = t.paths.first()
        && p.is_dir()
    {
        lines.push(DetailLine::info(String::new()));
        lines.push(DetailLine::info(
            format!("Top 10 inside {} (Space to pick):", p.display()).bright_white().bold().to_string(),
        ));
        for (size, name) in biggest_children(p, 10) {
            let text = format!("{:>10}  {}", theme::bytes_coloured(size), name.bright_cyan());
            let full_path = p.join(&name);
            lines.push(DetailLine::selectable(text, full_path, size));
        }
    }

    lines.push(DetailLine::info(String::new()));
    lines.push(DetailLine::info(
        "(↑↓ move · Space pick · Esc / Enter back)".bright_black().italic().to_string(),
    ));
    crate::picker::DetailContent::from_lines(lines)
}

fn risk_label_for_detail(r: RiskLevel) -> String {
    use owo_colors::OwoColorize;
    match r {
        RiskLevel::Safe => "SAFE — pure cache, regenerated automatically".bright_green().to_string(),
        RiskLevel::Low => "LOW — regenerable build output".green().to_string(),
        RiskLevel::Moderate => "MODERATE — costs network + CPU to regen".yellow().to_string(),
        RiskLevel::High => "HIGH — adjacent to user data; review carefully".bright_red().to_string(),
        RiskLevel::Danger => {
            "DANGER — could destroy user data; --force required".bright_red().bold().to_string()
        }
    }
}

/// Top-N biggest direct children of a directory. Synchronous; capped at
/// ~5000 entries scanned to avoid hanging on enormous flat dirs.
pub(crate) fn biggest_children(dir: &std::path::Path, n: usize) -> Vec<(u64, String)> {
    use std::{
        sync::{
            Arc,
            atomic::{AtomicBool, Ordering},
        },
        time::{Duration, Instant},
    };

    use rayon::prelude::*;

    // Overall deadline for the whole operation. On macOS we have to
    // be defensive about iCloud Drive lazy-load, TCC prompts, and
    // NFS/SMB mounts where `metadata()` or `read_dir()` can block
    // for seconds. Workers consult `deadline_hit` and bail out so
    // we always return *something* within a few seconds. The detail
    // panel showing "(partial)" is much better than a stuck spinner.
    let started = Instant::now();
    let budget = Duration::from_secs(5);
    let deadline_hit = Arc::new(AtomicBool::new(false));

    let Ok(rd) = std::fs::read_dir(dir) else {
        return Vec::new();
    };
    let kids: Vec<(std::path::PathBuf, String, bool, u64)> = rd
        .flatten()
        .take(5000)
        .map(|e| {
            let name = e.file_name().to_string_lossy().into_owned();
            let (is_dir, file_len) = match e.metadata() {
                Ok(m) if m.is_file() => (false, m.len()),
                Ok(m) if m.is_dir() => (true, 0),
                _ => (false, 0),
            };
            (e.path(), name, is_dir, file_len)
        })
        .collect();

    // Second pass: fan out across rayon. Workers bail when the global
    // deadline fires, even if they haven't started — that's the only
    // way to keep wall time bounded on a misbehaving filesystem.
    let dh = deadline_hit.clone();
    let mut entries: Vec<(u64, String)> = kids
        .into_par_iter()
        .map(|(path, name, is_dir, file_len)| {
            if dh.load(Ordering::Relaxed) || started.elapsed() > budget {
                dh.store(true, Ordering::Relaxed);
                return (file_len, name);
            }
            let size = if is_dir {
                // Tighter per-dir budget so a single bad child can't
                // consume the whole 5 s.
                dir_size_shallow_bounded(&path, Duration::from_millis(300))
            } else {
                file_len
            };
            (size, name)
        })
        .collect();

    entries.sort_by_key(|e| std::cmp::Reverse(e.0));
    entries.truncate(n);
    entries
}

/// Bounded subtree size via fastwalk + `io_uring` batched statx.
/// Replaces the previous jwalk-based implementation, which was both
/// slower (per-file `metadata()` syscalls) and prone to nested-rayon
/// starvation when called from within `biggest_children`'s
/// `par_iter`. A watchdog thread flips the `AggSink`'s per-instance
/// cancel flag after `limit`, so the walk short-circuits without
/// the work-stealing pool freezing on a single slow filesystem.
///
/// The returned size is `st_blocks * 512` per file — matches the
/// catalogue scan's accounting, so a `du`-equivalent for free.
fn dir_size_shallow_bounded(p: &std::path::Path, limit: std::time::Duration) -> u64 {
    use std::sync::{
        Arc,
        atomic::{AtomicBool, AtomicU64, Ordering},
    };

    let size = Arc::new(AtomicU64::new(0));
    let size_clone = size.clone();
    let tick = move |bytes: u64| {
        size_clone.fetch_add(bytes, Ordering::Relaxed);
    };

    // Watchdog: flip the cancel flag after `limit`. We give the
    // watchdog its own thread because fastwalk doesn't expose a
    // per-call timeout — instead it polls `sink.cancelled()` at
    // every directory boundary, so a flipped flag aborts within
    // tens of milliseconds.
    let cancel = Arc::new(AtomicBool::new(false));
    let cancel_clone = cancel.clone();
    std::thread::spawn(move || {
        std::thread::sleep(limit);
        cancel_clone.store(true, Ordering::Relaxed);
    });

    let sink = spacebooster_core::scan_sink::AggSink::new(tick).with_extra_cancel(cancel);
    fastwalk::walk(p, &sink, &fastwalk::WalkOptions::default());
    let (total, _, _) = sink.finish();
    total
}

/// Best-effort recursive size for the detail panel. Uses jwalk's
/// parallel walker rather than walkdir's serial one — each call is
/// already running on a rayon worker (see `biggest_children`), but
/// jwalk's stealing scheduler keeps the disk fed while we wait on
/// `metadata()` syscalls. Bounded by elapsed time so a huge tree
/// doesn't freeze the UI.
/// Per-platform suggestion for how to grant the missing permissions.
fn permission_advice() -> String {
    #[cfg(target_os = "macos")]
    {
        "grant Full Disk Access in System Settings → Privacy & Security → \
         Full Disk Access, then re-run"
            .to_string()
    }
    #[cfg(target_os = "linux")]
    {
        "system / other-user dirs need sudo; or pass --skip-path to ignore them".to_string()
    }
    #[cfg(target_os = "windows")]
    {
        "run as Administrator if you want to scan protected directories".to_string()
    }
    #[cfg(not(any(target_os = "linux", target_os = "macos", target_os = "windows")))]
    {
        "run with elevated permissions to access protected directories".to_string()
    }
}

/// Best-guess explanation for a slow scan. Returns `None` when the
/// scan was fast or no obvious reason applies; otherwise a short
/// human-readable string the caller can stitch onto the "Scan time"
/// line.
///
/// Heuristics — none are exact, all are intentional:
///   - Many files (`file_count` / `elapsed_secs` is low → small files dominate)
///   - SSD but slow throughput → cold cache (or shared with something)
///   - HDD → unsurprising, mention it
///   - One target way bigger than the rest → that target dragged
fn slow_scan_reason(report: &spacebooster_core::models::ScanReport, secs: f64) -> Option<String> {
    // "Slow" thresholds. Tuned for an order-of-magnitude SSD scan.
    let slow_threshold_ssd = 10.0;
    let slow_threshold_hdd = 30.0;
    let threshold = if report.ssd_detected { slow_threshold_ssd } else { slow_threshold_hdd };
    if secs < threshold {
        return None;
    }

    let total_files: u64 = report.targets.iter().map(|t| t.file_count).sum();
    let files_per_sec = if secs > 0.0 {
        spacebooster_core::num::f64_to_u64(spacebooster_core::num::u64_to_f64(total_files) / secs)
    } else {
        0
    };
    let biggest =
        report.targets.iter().max_by_key(|t| t.file_count).map_or_default(|t| (t.name.clone(), t.file_count));
    let total_count = total_files.max(1);
    let biggest_share =
        spacebooster_core::num::u64_to_f64(biggest.1) / spacebooster_core::num::u64_to_f64(total_count);

    // Pick the dominant cause in priority order.
    let humor = spacebooster_core::humor::enabled();
    let reason: String = if !report.ssd_detected {
        if humor {
            "spinning rust working hard, give it a moment".to_string()
        } else {
            "rotational disk; metadata reads are slow".to_string()
        }
    } else if biggest_share > 0.5 && biggest.1 > 100_000 {
        if humor {
            format!("one target ate the scan: {} alone has {} files", biggest.0, biggest.1)
        } else {
            format!(
                "one target dominated: {} ({} files = {:.0}% of total)",
                biggest.0,
                biggest.1,
                biggest_share * 100.0
            )
        }
    } else if files_per_sec < 30_000 && total_files > 100_000 {
        if humor {
            "lots of tiny files, hard to be brisk".to_string()
        } else {
            format!("metadata-bound: {files_per_sec} files / sec on small-file tree")
        }
    } else if total_files > 2_000_000 {
        if humor {
            format!("you have {total_files} files on this disk; that's quite a lot")
        } else {
            format!("large file count ({total_files}) — read budget exceeded")
        }
    } else if secs < threshold * 2.0 {
        // Slow but not extreme — most likely cold cache.
        if humor {
            "first run after a reboot, probably; second run will be quicker".to_string()
        } else {
            "likely cold page cache; subsequent runs should be faster".to_string()
        }
    } else {
        // Very slow but no obvious dominant cause.
        if humor {
            "we tried our best, this drive had other plans".to_string()
        } else {
            "throughput below expected; check for I/O contention".to_string()
        }
    };
    Some(reason)
}

/// Wrap `text` to roughly `width` columns. Cheap whitespace splitter —
/// good enough for the detail panel.
/// Render an integer with `,` thousands separators. `1234567` → `1,234,567`.
fn thousands(n: u64) -> String {
    let s = n.to_string();
    let bytes = s.as_bytes();
    let mut out = String::with_capacity(s.len() + s.len() / 3);
    let first_group = bytes.len() % 3;
    for (i, &b) in bytes.iter().enumerate() {
        if i > 0 && (i - first_group) % 3 == 0 && (first_group != 0 || i != 0) {
            out.push(',');
        }
        out.push(b as char);
    }
    out
}

pub(crate) fn textwrap_lines(text: &str, width: usize) -> Vec<String> {
    let mut out = Vec::new();
    let mut cur = String::new();
    for word in text.split_whitespace() {
        if cur.is_empty() {
            cur.push_str(word);
        } else if cur.len() + 1 + word.len() > width {
            out.push(std::mem::take(&mut cur));
            cur.push_str(word);
        } else {
            cur.push(' ');
            cur.push_str(word);
        }
    }
    if !cur.is_empty() {
        out.push(cur);
    }
    out
}

/// Print a list of `CleanOutcome`s, collapsing items below
/// `small_threshold_bytes` into a single summary line unless `show_small`
/// is true. Keeps the output focused on results that actually moved the
/// needle — a 4 KB freed line is noise next to a 16 GB one.
pub(crate) fn print_outcomes(outcomes: &[CleanOutcome], small_threshold_bytes: u64, show_small: bool) {
    let mut small_bytes: u64 = 0;
    let mut small_count: usize = 0;
    let mut small_ok: usize = 0;
    for o in outcomes {
        if !show_small && o.bytes_freed < small_threshold_bytes && o.success {
            small_bytes += o.bytes_freed;
            small_count += 1;
            small_ok += 1;
            continue;
        }
        let prefix =
            if o.success { "✓".bright_green().to_string() } else { "✗".bright_red().to_string() };
        println!(
            "  {} {:>10}  {}  {}",
            prefix,
            theme::human_bytes(o.bytes_freed),
            o.name.bright_cyan(),
            o.message.bright_black()
        );
    }
    if small_count > 0 {
        println!(
            "  {} {:>10}  {}",
            "·".bright_black(),
            theme::human_bytes(small_bytes),
            format!(
                "+ {} small item{} collapsed (under {} each){}",
                small_count,
                if small_count == 1 { "" } else { "s" },
                theme::human_bytes(small_threshold_bytes),
                if small_ok == small_count { String::new() } else { format!(", {small_ok} ok") }
            )
            .bright_black()
            .italic()
        );
    }
}

/// Print the scan summary to stdout.
///
/// `show_all=false` hides HIGH/DANGER items that are negligible relative to
/// the total haul. They're still in the report — just hidden from the
/// printed list.
/// Per-target growth signal — a noticeable size change since the last
/// recorded scan of this root. Used to flag "this thing ballooned"
/// inline in the Top-10 table and to drive the "Since your last scan"
/// section below the summary.
struct GrowthDelta {
    bytes_delta: i64,
    pct_delta: f64,
    days_since_prev: f64,
}

/// Build a `target_name → previous_size` map from the most recent
/// scan of `root`. Returns the map plus the prior scan's timestamp
/// so the caller can quote "5 days ago". The previous scan only
/// stored the top 20 targets — anything outside that list returns
/// no delta (we don't fabricate a baseline of zero, which would
/// flag every minor target as "new").
fn previous_target_sizes(root: &std::path::Path) -> Option<(std::collections::HashMap<String, u64>, i64)> {
    let prev = spacebooster_core::history::last_for_root(root)?;
    let mut map = std::collections::HashMap::with_capacity(prev.top_targets.len());
    for (name, size) in &prev.top_targets {
        map.insert(name.clone(), *size);
    }
    Some((map, prev.timestamp))
}

/// Decide whether a delta is worth surfacing. Filters out trivial
/// noise (small bytes OR small percentage); flags genuine
/// ballooning OR meaningful shrinkage.
fn classify_growth(current: u64, previous: u64, prev_timestamp: i64) -> Option<GrowthDelta> {
    let bytes_delta =
        spacebooster_core::num::u64_to_i64(current) - spacebooster_core::num::u64_to_i64(previous);
    if bytes_delta.unsigned_abs() < 100 * 1024 * 1024 {
        // < 100 MiB change — not worth a badge.
        return None;
    }
    let pct_delta = if previous == 0 {
        // Newly-discovered target: skip the badge (would always
        // be +∞%). The "Since your last scan" section has a
        // dedicated "new" line for these.
        return None;
    } else {
        (spacebooster_core::num::i64_to_f64(bytes_delta) / spacebooster_core::num::u64_to_f64(previous))
            * 100.0
    };
    if pct_delta.abs() < 25.0 {
        // < 25 % change — also not noteworthy.
        return None;
    }
    let now = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_or(prev_timestamp, |d| spacebooster_core::num::u64_to_i64(d.as_secs()));
    let days_since_prev = spacebooster_core::num::i64_to_f64((now - prev_timestamp).max(0)) / 86_400.0;
    Some(GrowthDelta { bytes_delta, pct_delta, days_since_prev })
}

/// IDs of targets whose size has *grown* enough since the previous
/// scan to warrant a growth badge. Used by the post-scan "Clean top
/// growers" bulk action: we want to feed exactly the same items into
/// guided mode that the user just saw flagged on screen.
///
/// Shrinkage is intentionally excluded — there's nothing to clean if
/// a target has *gotten smaller*. Brand-new ≥ 1 GiB targets *are*
/// included because they're the noisiest "where did this come from"
/// hits and almost always candidates for cleanup.
pub(crate) fn grower_target_ids(report: &spacebooster_core::models::ScanReport) -> Vec<String> {
    let Some((prev_map, prev_ts)) = previous_target_sizes(&report.root) else {
        return Vec::new();
    };
    let mut out = Vec::new();
    for t in &report.targets {
        match prev_map.get(&t.name).copied() {
            Some(prev_size) => {
                if let Some(d) = classify_growth(t.size, prev_size, prev_ts)
                    && d.bytes_delta > 0
                {
                    out.push(t.id.clone());
                }
            }
            None => {
                if t.size >= 1024 * 1024 * 1024 {
                    out.push(t.id.clone());
                }
            }
        }
    }
    out
}

fn format_signed_bytes(b: i64) -> String {
    let abs = b.unsigned_abs();
    let s = humansize::format_size(abs, humansize::DECIMAL);
    if b >= 0 { format!("+{s}") } else { format!("-{s}") }
}

#[expect(
    clippy::too_many_lines,
    reason = "interactive flow moved unchanged out of main.rs in milestone 0; to be split when the Slint app shares it"
)]
pub(crate) fn print_summary(report: &ScanReport, show_all: bool) {
    // Column widths (visible, not raw — ANSI codes don't count).
    const W_SIZE: usize = 11;
    const W_RISK: usize = 9;
    const W_AGE: usize = 12;
    const W_FILES: usize = 9;
    theme::section("Summary");
    let total: u64 = report.targets.iter().map(|t| t.size).sum();
    theme::info("Scan root", &report.root.display().to_string());
    theme::info(
        "Drive",
        &format!("{} (parallel={})", if report.ssd_detected { "SSD" } else { "non-SSD" }, report.parallel),
    );
    theme::info("Cleanup candidates", &report.targets.len().to_string());
    let files_seen: u64 = report.targets.iter().map(|t| t.file_count).sum();
    if files_seen > 0 {
        theme::info("Files seen", &thousands(files_seen));
    }
    theme::info("Reclaimable (approx)", &theme::bytes_coloured(total));
    if report.elapsed_ms > 0 {
        let secs = spacebooster_core::num::u64_to_f64(report.elapsed_ms) / 1000.0;
        let scan_time = if let Some(reason) = slow_scan_reason(report, secs) {
            format!("{secs:.2}s — {reason}")
        } else {
            format!("{secs:.2}s")
        };
        theme::info("Scan time", &scan_time);
    }
    // Walker errors we silently swallowed. The permission-denied count
    // is the actionable one on macOS (TCC) and on multi-user Linux
    // boxes. Surface it with a concrete remediation per-platform.
    let errs = spacebooster_core::walk_stats::snapshot();
    if !errs.is_empty() {
        if errs.perm_denied > 0 {
            let advice = permission_advice();
            theme::info(
                "Access denied",
                &format!(
                    "{} director{} the OS refused us — {}",
                    errs.perm_denied,
                    if errs.perm_denied == 1 { "y" } else { "ies" },
                    advice
                ),
            );
        }
        if errs.other > 0 {
            theme::info(
                "Skipped",
                &format!(
                    "{} director{} with read errors (file vanished, I/O failure, etc.)",
                    errs.other,
                    if errs.other == 1 { "y" } else { "ies" }
                ),
            );
        }
    }

    // Disk snapshot + a witty quip.
    let (disk_total, disk_free) = crate::quips::disk_snapshot(&report.root);
    if disk_total > 0 {
        theme::info(
            "Volume",
            &format!("{} total · {} free", theme::human_bytes(disk_total), theme::human_bytes(disk_free)),
        );
    }
    let q = crate::quips::quip(total, disk_total, disk_free);
    println!();
    println!("  {q}");

    // From the app's search: its board, area by area, goal by goal, as the app shows it.
    let places: Vec<Option<crate::engine_scan::Place>> =
        report.targets.iter().map(|t| crate::engine_scan::place(&t.id)).collect();
    if !places.is_empty() && places.iter().all(Option::is_some) {
        let mut goals: Vec<crate::engine_scan::Place> = places.into_iter().flatten().collect();
        goals.sort_by_key(|p| (p.area_rank, p.goal_rank));
        goals.dedup_by_key(|p| (p.area_rank, p.goal_rank));
        theme::section("By area and goal (as in the app)");
        let mut area = String::new();
        for p in &goals {
            if p.area != area {
                area.clone_from(&p.area);
                println!("  {}", area.bright_white().bold());
            }
            let stale = if p.goal_stale > 0 {
                format!("({} to free)", theme::human_bytes(p.goal_stale)).bright_black().to_string()
            } else {
                String::new()
            };
            println!("    {:<28} {:>10}  {stale}", p.goal, theme::human_bytes(p.goal_total));
        }
    } else {
        print_by_category(report);
    }

    // Compute which targets pass the visibility filter (small HIGH/DANGER
    // items hidden) and ALSO drop any target under the small-item
    // threshold from the headline list. Both totals still include the
    // collapsed items.
    let cfg_small = spacebooster_core::config::Config::load().small_item_threshold_bytes;
    let risk_size_pairs: Vec<_> = report.targets.iter().map(|t| (t.risk, t.size)).collect();
    let visible_full = crate::quips::visible_indices(risk_size_pairs.iter().copied(), show_all);
    let mut small_collapsed_bytes: u64 = 0;
    let mut small_collapsed_count: usize = 0;
    let visible: Vec<usize> = visible_full
        .into_iter()
        .filter(|&i| {
            if show_all {
                return true;
            }
            if report.targets[i].size < cfg_small {
                small_collapsed_bytes += report.targets[i].size;
                small_collapsed_count += 1;
                false
            } else {
                true
            }
        })
        .collect();
    let hidden = report.targets.len().saturating_sub(visible.len()) - small_collapsed_count;

    // Pull the previous scan's per-target sizes (if any) so we can
    // both annotate the Top-10 rows with growth markers *and* drive
    // the "Since your last scan" section below.
    let prev_sizes = previous_target_sizes(&report.root);

    // "Since your last scan" delta section. Surfaced *before* the
    // Top-10 table so it frames what the user is about to read.
    if let Some((prev_map, prev_ts)) = prev_sizes.as_ref() {
        let mut deltas: Vec<(String, i64, f64, u64)> = Vec::new();
        let mut new_entries: Vec<(String, u64)> = Vec::new();
        for t in &report.targets {
            match prev_map.get(&t.name).copied() {
                Some(prev_size) => {
                    if let Some(d) = classify_growth(t.size, prev_size, *prev_ts) {
                        deltas.push((t.name.clone(), d.bytes_delta, d.pct_delta, t.size));
                    }
                }
                None => {
                    if t.size >= 1024 * 1024 * 1024 {
                        // Brand new ≥ 1 GiB target — worth pointing
                        // out (e.g., a new toolchain version).
                        new_entries.push((t.name.clone(), t.size));
                    }
                }
            }
        }
        if !deltas.is_empty() || !new_entries.is_empty() {
            let now = std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .map_or(*prev_ts, |d| spacebooster_core::num::u64_to_i64(d.as_secs()));
            let days_ago = spacebooster_core::num::i64_to_f64((now - *prev_ts).max(0)) / 86_400.0;
            let when = if days_ago < 1.0 {
                format!("{:.1} h ago", days_ago * 24.0)
            } else {
                format!("{days_ago:.1} d ago")
            };
            theme::section(&format!("Since your last scan ({when})"));
            // Sort by absolute byte delta, biggest first — both
            // growth and shrinkage are interesting.
            deltas.sort_by_key(|d| std::cmp::Reverse(d.1.unsigned_abs()));
            for (name, bytes_delta, pct_delta, _curr) in deltas.iter().take(10) {
                let arrow = if *bytes_delta >= 0 {
                    "↑".bright_red().bold().to_string()
                } else {
                    "↓".bright_green().bold().to_string()
                };
                let bytes_str = format_signed_bytes(*bytes_delta);
                let pct_str = format!("{pct_delta:+.0}%");
                println!(
                    "  {} {:>12}  {:>7}   {}",
                    arrow,
                    bytes_str.bright_white(),
                    pct_str.bright_black(),
                    name.bright_cyan(),
                );
            }
            for (name, size) in new_entries.iter().take(5) {
                println!(
                    "  {} {:>12}  {:>7}   {}",
                    "✦".bright_yellow().bold(),
                    format!("+{}", theme::human_bytes(*size)).bright_white(),
                    "(new)".bright_black(),
                    name.bright_cyan(),
                );
            }
        }
    }

    // Top entries
    theme::section("Top 10 targets");
    println!(
        "  {} {} {} {} {}",
        pad_str(&"SIZE".bright_white().bold().to_string(), W_SIZE, Alignment::Right, None),
        pad_str(&"RISK".bright_white().bold().to_string(), W_RISK, Alignment::Left, None),
        pad_str(&"LAST USED".bright_white().bold().to_string(), W_AGE, Alignment::Left, None),
        pad_str(&"FILES".bright_white().bold().to_string(), W_FILES, Alignment::Right, None),
        "NAME".bright_white().bold(),
    );
    for &idx in visible.iter().take(10) {
        let t = &report.targets[idx];
        let size_s = theme::bytes_coloured(t.size);
        let risk_s = theme::risk_badge(t.risk);
        let age_s = age_coloured(t.last_used);
        let files_s = t.file_count.to_string();
        // Inline growth badge: appended to the name when this target
        // has grown noticeably since the previous scan. Uses the
        // same `classify_growth` heuristic the delta section above
        // uses, so the two views agree.
        let growth_suffix = prev_sizes
            .as_ref()
            .and_then(|(map, prev_ts)| {
                let prev_size = map.get(&t.name).copied()?;
                let d = classify_growth(t.size, prev_size, *prev_ts)?;
                let arrow = if d.bytes_delta > 0 { "⚠" } else { "↓" };
                let body = format!(
                    " {} {} ({:+.0}% in {:.0}d)",
                    arrow,
                    format_signed_bytes(d.bytes_delta),
                    d.pct_delta,
                    d.days_since_prev.max(1.0),
                );
                Some(if d.bytes_delta > 0 {
                    body.bright_red().bold().to_string()
                } else {
                    body.bright_green().to_string()
                })
            })
            .unwrap_or_default();
        println!(
            "  {} {} {} {} {}{}",
            pad_str(&size_s, W_SIZE, Alignment::Right, None),
            pad_str(&risk_s, W_RISK, Alignment::Left, None),
            pad_str(&age_s, W_AGE, Alignment::Left, None),
            pad_str(&files_s, W_FILES, Alignment::Right, None),
            t.name.bright_cyan(),
            growth_suffix,
        );
    }
    // Single combined "hidden items" line — collapses what used to
    // be two near-identical advisories (high-risk-hidden + small-
    // collapsed), both of which always ended in the same `--show-all`
    // pointer. One line is plenty.
    if hidden > 0 || small_collapsed_count > 0 {
        let mut parts: Vec<String> = Vec::new();
        if small_collapsed_count > 0 {
            parts.push(format!("{} small (<{} each)", small_collapsed_count, theme::human_bytes(cfg_small)));
        }
        if hidden > 0 {
            parts.push(format!("{hidden} small high-risk"));
        }
        let detail = parts.join(", ");
        if small_collapsed_count > 0 {
            // Lead with the byte total so the user sees "are these
            // hidden items worth my time?" — otherwise it reads as
            // an apologetic footnote.
            println!(
                "  {} {:>10}  {}",
                "·".bright_black(),
                theme::bytes_coloured(small_collapsed_bytes),
                format!("+ {detail} hidden — pass --show-all to see them.").bright_black().italic()
            );
        } else {
            println!(
                "  {} {} hidden — pass {} to see them.",
                "…".bright_black(),
                detail.bright_yellow(),
                "--show-all".bright_cyan(),
            );
        }
    }

    if !report.big_folders.is_empty() {
        // Same trick as the top-25 table: pad_str measures visible columns,
        // ignoring the ANSI escape bytes that `{:>10}` would mis-count.
        const W_SIZE: usize = 11;
        theme::section("Top 10 raw big folders");
        for f in report.big_folders.iter().take(10) {
            let label = match &f.note {
                Some(n) => format!(
                    "{}   {}",
                    f.path.display().to_string().bright_black(),
                    format!("· {n}").bright_magenta().italic()
                ),
                None => f.path.display().to_string().bright_black().to_string(),
            };
            let size_s = theme::bytes_coloured(f.size);
            println!("  {}  {}", pad_str(&size_s, W_SIZE, Alignment::Right, None), label);
        }
    }

    print_manual_cleanup_tips();
    print_stale_apps();
}

/// Show applications that haven't been touched in a long time
/// (`SPACEBOOSTER_STALE_APP_DAYS`, default 180). Informational —
/// these are NOT cleanable through spacebooster (the right tool is
/// each platform's uninstaller). The list is bounded to the top 8
/// by staleness so a hoarder's home dir doesn't bury the rest of
/// the summary.
fn print_stale_apps() {
    let apps = spacebooster_core::stale_apps::discover();
    if apps.is_empty() {
        return;
    }
    let n_total = apps.len();
    theme::section("Apps you haven't used in a while");
    let now = std::time::SystemTime::now();
    for app in apps.iter().take(8) {
        // When we have a real runtime signal (data-dir mtime on Linux,
        // app-bundle mtime on macOS), report it as days untouched.
        // When we don't (the install file's mtime is the only signal,
        // and it may be a preserved tarball timestamp from years
        // before the software even existed), say so honestly instead
        // of printing a misleading "7246d untouched".
        let when = match app.last_used {
            Some(t) => {
                let days = now.duration_since(t).map_or(0, |d| d.as_secs() / 86_400);
                format!("{days}d untouched")
            }
            None => "never opened on this machine".to_string(),
        };
        let size_str = if app.bundle_bytes > 0 {
            format!(" · {}", theme::human_bytes(app.bundle_bytes))
        } else {
            String::new()
        };
        println!(
            "  {} {} {}{}",
            "·".bright_black(),
            when.bright_yellow().bold(),
            app.name.bright_cyan(),
            size_str.bright_black(),
        );
    }
    if n_total > 8 {
        println!(
            "  {} {} more — set SPACEBOOSTER_STALE_APP_DAYS to a smaller / larger window",
            "…".bright_black(),
            (n_total - 8).to_string().bright_yellow()
        );
    }
    println!(
        "  {} {}",
        "·".bright_black(),
        "Uninstall via the platform's tools (App Store / apt / Add-Remove Programs); \
         spacebooster won't touch installed apps."
            .bright_black()
            .italic()
    );
}

/// Per-platform "things spacebooster won't touch but you might want
/// to clean yourself" footer. Currently Windows-only — surfaces the
/// `WinSxS` / DISM advice we used to ship as a no-op scan target,
/// without paying the 6-second walk on every run.
#[cfg(target_os = "windows")]
fn print_manual_cleanup_tips() {
    theme::section("Manual cleanup (out of scope)");
    println!(
        "  {} {}",
        "·".bright_yellow(),
        "WinSxS (Windows component store) — large, hardlinked, and managed by Windows Update.".bright_white()
    );
    println!(
        "    {} {}",
        "→".bright_black(),
        "From an elevated shell: Dism.exe /Online /Cleanup-Image /StartComponentCleanup".bright_cyan()
    );
    println!(
        "    {} {}",
        "→".bright_black(),
        "Details: https://learn.microsoft.com/en-us/windows-hardware/manufacture/desktop/clean-up-the-winsxs-folder"
            .bright_black()
    );
    println!(
        "    {} {}",
        "·".bright_black(),
        "spacebooster won't act on this — Windows Update needs it intact.".bright_black().italic()
    );
}

#[cfg(not(target_os = "windows"))]
fn print_manual_cleanup_tips() {
    // Nothing platform-specific to nudge about on Unix today.
}

/// Build a colourful, descriptive line for a single target in the multi-select.
///
/// Size column is right-padded to 10 visible chars (so all `[ SIZE ]`
/// brackets land in the same column). Risk badge is fixed-width 8. After
/// the category bracket we use a single space — the name column is
/// allowed to vary because the categories differ a lot in label length
/// and forcing alignment there pushed names too far right.
/// The classic per-category summary, for rows that aren't from the app's search.
fn print_by_category(report: &ScanReport) {
    theme::section("By category");
    let mut by_cat: BTreeMap<&'static str, (u64, usize)> = BTreeMap::new();
    for t in &report.targets {
        let entry = by_cat.entry(t.category.label()).or_insert((0, 0));
        entry.0 += t.size;
        entry.1 += 1;
    }
    let mut sorted: Vec<_> = by_cat.into_iter().collect();
    sorted.sort_by_key(|s| std::cmp::Reverse(s.1.0));
    for (cat, (size, n)) in sorted {
        println!(
            "  {:<26} {:>5} entries  {}",
            cat.bright_white().bold(),
            n.to_string().bright_black(),
            theme::bytes_coloured(size)
        );
    }
}

/// Where the picker's view is remembered (`v`): "flat" or "by-goal".
fn picker_view_path() -> std::path::PathBuf {
    spacebooster_core::db::data_dir().join("picker-view")
}

/// The view the picker was last left in: biggest first, else by goal.
fn picker_view_saved() -> bool {
    std::fs::read_to_string(picker_view_path()).is_ok_and(|s| s.trim() == "flat")
}

fn save_picker_view(flat: bool) {
    let _ = std::fs::write(picker_view_path(), if flat { "flat\n" } else { "by-goal\n" });
}

/// A row in the biggest-first view: its goal in brackets, since there are no headers.
fn flat_picker_line(t: &ScanTarget, goal: &str) -> String {
    format!(
        "[{:>10}] {} [{goal}] {} · last used {}",
        theme::human_bytes(t.size),
        theme::risk_badge(t.risk),
        t.name,
        format_age(t.last_used),
    )
}

fn target_picker_line(t: &ScanTarget) -> String {
    // A row from the app's search: its goal is the header above it, and it's cleaned as the
    // app cleans it, so neither is repeated on the row.
    if crate::engine_scan::place(&t.id).is_some() {
        return format!(
            "[{:>10}] {} {} · last used {}",
            theme::human_bytes(t.size),
            theme::risk_badge(t.risk),
            t.name,
            format_age(t.last_used),
        );
    }
    let cat_bracket = format!("[{}]", t.category.label());
    format!(
        "[{:>10}] {} {} {} · last used {} · {}",
        theme::human_bytes(t.size),
        theme::risk_badge(t.risk),
        cat_bracket,
        t.name,
        format_age(t.last_used),
        method_short(t),
    )
}

/// Human-readable age. `0` means "unknown" (no file timestamps were
/// observed — usually because the target has no on-disk paths, e.g.
/// `docker prune`-only entries).
pub(crate) fn format_age(last_used: u64) -> String {
    if last_used == 0 {
        return "—".into();
    }
    let now = spacebooster_core::scanner::now_epoch();
    let age = now.saturating_sub(last_used);
    let days = age / 86_400;
    if days < 1 {
        "today".into()
    } else if days == 1 {
        "yesterday".into()
    } else if days < 30 {
        format!("{days}d ago")
    } else if days < 365 {
        format!("{}mo ago", days / 30)
    } else if days < 365 * 99 {
        format!("{}y ago", days / 365)
    } else {
        "—".into()
    }
}

/// Colour the age string: red if very old (likely safe to clean), green if
/// fresh (you probably want it).
pub(crate) fn age_coloured(last_used: u64) -> String {
    use owo_colors::OwoColorize;
    if last_used == 0 {
        return "—".bright_black().to_string();
    }
    let now = spacebooster_core::scanner::now_epoch();
    let age_days = now.saturating_sub(last_used) / 86_400;
    let s = format_age(last_used);
    if age_days >= 180 {
        s.bright_red().bold().to_string()
    } else if age_days >= 60 {
        s.bright_yellow().to_string()
    } else if age_days >= 14 {
        s.bright_cyan().to_string()
    } else {
        s.bright_green().to_string()
    }
}

fn method_short(t: &ScanTarget) -> String {
    match &t.cleanup {
        spacebooster_core::models::CleanupMethod::Command { program, args, .. } => {
            format!("via `{} {}`", program, args.join(" "))
        }
        spacebooster_core::models::CleanupMethod::Delete => "delete files".into(),
        spacebooster_core::models::CleanupMethod::EmptyDir => "empty contents".into(),
    }
}

/// Interactive multi-select. Returns the ids the user wants cleaned.
///
/// `done_ids` is a list of target ids the user has already acted on in
/// the current session (quarantined or deleted). Those targets are
/// filtered out of the picker — re-opening the list shouldn't show
/// items the user already dispatched.
/// Result of the multi-select cleanup picker.
#[derive(Debug, Default)]
pub(crate) struct CleanupPickResult {
    /// `ScanTarget.id`s the user ticked in the main list (whole-
    /// target cleanups).
    pub picked_ids: Vec<String>,
    /// Absolute paths the user marked inside the detail dialog —
    /// each one a sub-path of some target's directory. The caller
    /// synthesises `ScanTarget`s from these and routes them
    /// through the regular cleanup dispatch.
    pub picked_extras: Vec<(std::path::PathBuf, u64)>,
}

#[expect(
    clippy::too_many_lines,
    reason = "interactive flow moved unchanged out of main.rs in milestone 0; to be split when the Slint app shares it"
)]
pub(crate) fn pick_cleanups(
    report: &ScanReport,
    auto_yes_safe: bool,
    show_all: bool,
    done_ids: &[String],
    group_mode: bool,
    // Biggest first (`Some(true)`) or by goal for this run; `None`: the view last left in.
    view: Option<bool>,
) -> Result<CleanupPickResult> {
    if report.targets.is_empty() {
        println!("{}", "Nothing to clean. 🎉".bright_green());
        return Ok(CleanupPickResult::default());
    }

    let cfg_small = spacebooster_core::config::Config::load().small_item_threshold_bytes;
    let risk_size_pairs: Vec<_> = report.targets.iter().map(|t| (t.risk, t.size)).collect();
    let mut visible_idx = crate::quips::visible_indices(risk_size_pairs.iter().copied(), show_all);
    // Also drop any target under the small-item threshold from the picker
    // list, mirroring the summary's behaviour. Without --show-all, a few
    // dozen ~1 MB items dominate the list and bury the GB-scale wins.
    let total_before = visible_idx.len();
    if !show_all {
        visible_idx.retain(|&i| report.targets[i].size >= cfg_small);
    }
    // Drop anything the user has already cleaned in this session — the
    // picker should reflect what's still left to do, not the original
    // scan list with stale entries.
    if !done_ids.is_empty() {
        visible_idx.retain(|&i| !done_ids.iter().any(|d| d == &report.targets[i].id));
    }
    // Filter out snoozed targets. `--show-snoozed` (or the env var
    // `SPACEBOOSTER_SHOW_SNOOZED=1`) opts out so the user can audit
    // what they've set aside.
    let show_snoozed =
        std::env::var_os("SPACEBOOSTER_SHOW_SNOOZED").is_some_and(|v| v != "0" && !v.is_empty());
    let snoozed_ids = if show_snoozed {
        std::collections::HashSet::new()
    } else {
        spacebooster_core::db::active_snoozed_ids_for_root(&report.root)
    };
    let n_snoozed_filtered = if snoozed_ids.is_empty() {
        0
    } else {
        let before = visible_idx.len();
        visible_idx.retain(|&i| !snoozed_ids.contains(&report.targets[i].id));
        before - visible_idx.len()
    };
    if visible_idx.is_empty() {
        // The user has already acted on everything this scan turned
        // up. Tell them directly instead of opening an empty picker.
        println!(
            "  {} {}",
            "·".bright_black(),
            "Everything from this scan has already been cleaned or quarantined this session.".bright_white()
        );
        return Ok(CleanupPickResult::default());
    }
    let collapsed_count = total_before - visible_idx.len();

    // Rows from the app's search sit under the app's areas and goals, in the board's order
    // (biggest "to free" first), each goal's biggest first.
    let places: Vec<Option<crate::engine_scan::Place>> =
        visible_idx.iter().map(|&i| crate::engine_scan::place(&report.targets[i].id)).collect();
    let on_board = places.iter().all(Option::is_some);
    if on_board {
        let mut order: Vec<(usize, crate::engine_scan::Place)> =
            visible_idx.iter().copied().zip(places.into_iter().flatten()).collect();
        order.sort_by(|(a, pa), (b, pb)| {
            (pa.area_rank, pa.goal_rank)
                .cmp(&(pb.area_rank, pb.goal_rank))
                .then(report.targets[*b].size.cmp(&report.targets[*a].size))
        });
        visible_idx = order.into_iter().map(|(i, _)| i).collect();
    }
    let board: Option<crate::picker::Board> = on_board.then(|| {
        let mut b =
            crate::picker::Board { flat: view.unwrap_or_else(picker_view_saved), ..Default::default() };
        for &i in &visible_idx {
            let t = &report.targets[i];
            let p = crate::engine_scan::place(&t.id).unwrap_or_else(|| unreachable!());
            b.flat_items.push(flat_picker_line(t, &p.goal));
            b.free.push(if p.stale { t.size } else { 0 });
            b.groups.push(p.header);
        }
        crate::picker::LAST_FLAT.store(b.flat, std::sync::atomic::Ordering::Relaxed);
        b
    });

    let items: Vec<String> = visible_idx.iter().map(|&i| target_picker_line(&report.targets[i])).collect();

    // Pre-tick safe items if the flag is on, else nothing.
    let defaults: Vec<bool> =
        visible_idx.iter().map(|&i| auto_yes_safe && report.targets[i].risk == RiskLevel::Safe).collect();

    if collapsed_count > 0 {
        println!(
            "  {} {} small targets (<{}) hidden from the picker — pass {} to see them.",
            "·".bright_black(),
            collapsed_count.to_string().bright_yellow(),
            theme::human_bytes(cfg_small),
            "--show-all".bright_cyan()
        );
    }
    if n_snoozed_filtered > 0 {
        println!(
            "  {} {} targets snoozed — set {} to see them, or run {} to clear.",
            "·".bright_black(),
            n_snoozed_filtered.to_string().bright_yellow(),
            "SPACEBOOSTER_SHOW_SNOOZED=1".bright_cyan(),
            "spacebooster snooze clear".bright_cyan()
        );
    }

    // Build a snapshot the detail callback can consult by index.
    // Picker takes a closure; we capture an `Arc<[ScanTarget]>`-ish view
    // by collecting the relevant targets up front so lifetimes are tidy.
    let detail_targets: Vec<ScanTarget> = visible_idx.iter().map(|&i| report.targets[i].clone()).collect();
    let detail_callback = move |idx: usize| -> crate::picker::DetailContent {
        match detail_targets.get(idx) {
            Some(t) => build_detail_lines(t),
            None => crate::picker::DetailContent::from_lines(vec![crate::picker::DetailLine::info(
                "(no target)".to_string(),
            )]),
        }
    };

    // Parallel slice of risk levels aligned with `items` — the picker
    // uses these for the in-picker risk filter ('f' key).
    let risks: Vec<spacebooster_core::models::RiskLevel> =
        visible_idx.iter().map(|&i| report.targets[i].risk).collect();
    // Parallel slice of sizes — the picker shows running totals in
    // the footer (visible total + selected total).
    let sizes: Vec<u64> = visible_idx.iter().map(|&i| report.targets[i].size).collect();
    // Parallel slice of each target's paths, so the picker can
    // render the `◐` partial-selection indicator when the user has
    // ticked sub-paths inside that target's detail dialog without
    // marking the whole target itself.
    let item_paths: Vec<Vec<std::path::PathBuf>> =
        visible_idx.iter().map(|&i| report.targets[i].paths.clone()).collect();

    // Use our custom crossterm picker (supports q to quit, h/? for help,
    // full-row highlight, proper scroll keeping top visible, Enter for
    // per-item detail, x to confirm, f to cycle risk filter). When the
    // user passed --group, swap in the tree-grouped picker — narrower
    // scope (no detail panel) but clusters items by Category with
    // collapsible headers.
    let pick_result = if group_mode {
        let groups: Vec<String> =
            visible_idx.iter().map(|&i| report.targets[i].category.label().to_string()).collect();
        if let Some(r) =
            crate::picker::pick_grouped(&items, &groups, &defaults, &sizes, "Select what to clean (grouped)")?
        {
            r
        } else {
            println!(
                "{}",
                spacebooster_core::humor::pick(
                    spacebooster_core::humor::CANCELLED,
                    "Cleanup cancelled — nothing was touched.",
                )
                .bright_black()
            );
            return Ok(CleanupPickResult::default());
        }
    } else if let Some(r) = {
        let picked = crate::picker::pick_with_detail(
            &items,
            &defaults,
            "Select what to clean",
            Some(detail_callback),
            Some(&risks),
            Some(&sizes),
            Some(&item_paths),
            board.as_ref(),
        )?;
        // The view it was left in, also when backed out of.
        if board.is_some() {
            save_picker_view(crate::picker::LAST_FLAT.load(std::sync::atomic::Ordering::Relaxed));
        }
        picked
    } {
        r
    } else {
        println!(
            "{}",
            spacebooster_core::humor::pick(
                spacebooster_core::humor::CANCELLED,
                "Cleanup cancelled — nothing was touched.",
            )
            .bright_black()
        );
        return Ok(CleanupPickResult::default());
    };
    let picked_local: Vec<usize> = pick_result
        .selected
        .iter()
        .enumerate()
        .filter_map(|(i, &f)| if f { Some(i) } else { None })
        .collect();
    let picked_extras = pick_result.extra;
    if picked_local.is_empty() && picked_extras.is_empty() {
        println!("{}", "No targets selected — done.".bright_black());
        return Ok(CleanupPickResult::default());
    }

    // Translate visible-list indices back to the report's full target list.
    let picked: Vec<usize> = picked_local.into_iter().map(|i| visible_idx[i]).collect();

    // Risk summary + confirm
    let mut by_risk: BTreeMap<&'static str, (u64, usize)> = BTreeMap::new();
    let mut total: u64 = 0;
    for idx in &picked {
        let t = &report.targets[*idx];
        let r = by_risk.entry(t.risk.as_str()).or_insert((0, 0));
        r.0 += t.size;
        r.1 += 1;
        total += t.size;
    }
    let extras_total: u64 = picked_extras.iter().map(|(_, s)| *s).sum();
    total += extras_total;
    theme::section("You picked");
    for (risk, (sz, n)) in by_risk {
        println!(
            "  {:<10} {:>5} entries  {}",
            risk.bright_white(),
            n.to_string().bright_black(),
            theme::bytes_coloured(sz),
        );
    }
    if !picked_extras.is_empty() {
        println!(
            "  {:<10} {:>5} entries  {}    {}",
            "DETAIL".bright_white(),
            picked_extras.len().to_string().bright_black(),
            theme::bytes_coloured(extras_total),
            "(individual paths picked inside the detail dialog)".bright_black().italic(),
        );
    }
    println!("  {} {}", "Total reclaimable:".bright_white().bold(), theme::bytes_coloured(total));

    // Danger gate — informational only. The cleanup dispatcher
    // enforces --force itself; we just want the user to know.
    // Sub-paths picked in the detail dialog are treated as HIGH
    // risk downstream, so we don't warn about those.
    let any_danger = picked.iter().any(|i| report.targets[*i].risk == RiskLevel::Danger);
    if any_danger {
        println!(
            "{}",
            "⚠ Some selected items are DANGER level — use --force to actually clean those."
                .bright_red()
                .bold()
        );
    }

    let confirm_theme = ColorfulTheme::default();
    let total_items = picked.len() + picked_extras.len();
    let ok = Confirm::with_theme(&confirm_theme)
        .with_prompt(format!("Proceed to clean {total_items} selected items?"))
        .default(false)
        .interact()?;
    if !ok {
        return Ok(CleanupPickResult::default());
    }

    let picked_ids = picked.into_iter().map(|i| report.targets[i].id.clone()).collect();
    Ok(CleanupPickResult { picked_ids, picked_extras })
}

/// What spacebooster will actually do to a selected target. Mirrors
/// the routing logic in `dispatch_cleanup` / `run_quarantine_cleanup`
/// so the pre-action recap matches the post-action reality.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Action {
    /// Move to per-session quarantine — files are recoverable for the
    /// quarantine TTL. Quarantine accepts Delete/EmptyDir targets only.
    Quarantine,
    /// Send Delete/EmptyDir targets to the OS trash (Finder/Recycle Bin).
    OsTrash,
    /// `rm -rf` equivalent: no quarantine, no OS trash.
    PermanentDelete,
    /// Run an external tool (cargo clean, docker prune, …).
    ExternalCommand,
    /// Dry-run: nothing happens regardless of method.
    DryRun,
    /// Danger-risk item without `--force` — quarantine skips it.
    SkippedDanger,
}

impl Action {
    fn label(self) -> &'static str {
        match self {
            Action::Quarantine => "→ quarantine (recoverable)",
            Action::OsTrash => "→ OS trash (recoverable via Finder/Recycle Bin)",
            Action::PermanentDelete => "→ permanent delete",
            Action::ExternalCommand => "→ external command (cargo clean, docker prune, …)",
            Action::DryRun => "→ dry-run (no disk changes)",
            Action::SkippedDanger => "→ skipped (DANGER — needs --force)",
        }
    }
}

fn classify_action(
    t: &ScanTarget,
    cfg: &SbConfig,
    cli_trash_override: Option<bool>,
    dry_run: bool,
    force: bool,
) -> Action {
    if dry_run {
        return Action::DryRun;
    }
    if matches!(t.cleanup, CleanupMethod::Command { .. }) {
        // Quarantine can't capture a `cargo clean`-style action;
        // dispatch falls back to running the command directly.
        return Action::ExternalCommand;
    }
    if cfg.quarantine {
        if t.risk == RiskLevel::Danger && !force {
            return Action::SkippedDanger;
        }
        return Action::Quarantine;
    }
    if cfg.use_os_trash(cli_trash_override) { Action::OsTrash } else { Action::PermanentDelete }
}

/// Pre-cleanup recap shown right before `dispatch_cleanup` runs.
/// Returns `Ok(true)` if the user confirms (or this is a dry-run),
/// `Ok(false)` if they decline.
pub(crate) fn dispatch_recap_and_confirm(
    picked: &[&ScanTarget],
    cfg: &SbConfig,
    cli_trash_override: Option<bool>,
    dry_run: bool,
    force: bool,
) -> Result<bool> {
    if picked.is_empty() {
        return Ok(false);
    }

    // Group by classified action: count + total bytes per bucket.
    // BTreeMap-equivalent ordering by Action discriminant keeps the
    // output sequence stable across runs.
    let mut buckets: Vec<(Action, u64, usize)> = Vec::new();
    let mut high_or_danger: Vec<(&str, RiskLevel, u64)> = Vec::new();
    let mut grand_total: u64 = 0;
    for t in picked {
        let act = classify_action(t, cfg, cli_trash_override, dry_run, force);
        match buckets.iter_mut().find(|(a, _, _)| *a == act) {
            Some(row) => {
                row.1 += t.size;
                row.2 += 1;
            }
            None => buckets.push((act, t.size, 1)),
        }
        // Don't fold SkippedDanger into the freed-bytes total — those
        // items aren't going anywhere this run.
        if act != Action::SkippedDanger {
            grand_total += t.size;
        }
        if matches!(t.risk, RiskLevel::High | RiskLevel::Danger) {
            high_or_danger.push((t.name.as_str(), t.risk, t.size));
        }
    }

    theme::section("About to clean");
    for (act, bytes, count) in &buckets {
        println!(
            "  {} {:>4} {}  {:>10}",
            "•".bright_black(),
            count.to_string().bright_white().bold(),
            act.label().bright_white(),
            theme::bytes_coloured(*bytes),
        );
    }
    println!("  {} {}", "Total to free this run:".bright_white().bold(), theme::bytes_coloured(grand_total));

    // High/Danger callout — the eye-catch line. We surface every
    // High/Danger pick (not just the count) because the names are
    // the actionable signal: "Ollama model store" rings a bell
    // differently than "1 HIGH item".
    if !high_or_danger.is_empty() {
        println!();
        for (name, risk, bytes) in &high_or_danger {
            let tag = match risk {
                RiskLevel::Danger => "⚠ DANGER",
                _ => "⚠ HIGH",
            };
            println!(
                "  {} {} · {}",
                tag.bright_red().bold(),
                name.bright_cyan(),
                theme::bytes_coloured(*bytes),
            );
        }
    }

    if dry_run {
        // Dry-run is by definition non-destructive; skip the
        // interactive gate so it stays scriptable.
        return Ok(true);
    }

    println!();
    let confirm_theme = ColorfulTheme::default();
    let ok = Confirm::with_theme(&confirm_theme)
        .with_prompt(format!("Proceed with {} item(s)?", picked.len()))
        .default(false)
        .interact()?;
    Ok(ok)
}

/// Display category counts in a tight, compact way.
#[allow(dead_code)]
pub(crate) fn categories_overview(report: &ScanReport) -> Vec<(Category, u64, usize)> {
    let mut by_cat: BTreeMap<Category, (u64, usize)> = BTreeMap::new();
    for t in &report.targets {
        let e = by_cat.entry(t.category).or_insert((0, 0));
        e.0 += t.size;
        e.1 += 1;
    }
    let mut v: Vec<_> = by_cat.into_iter().map(|(c, (s, n))| (c, s, n)).collect();
    v.sort_by_key(|x| std::cmp::Reverse(x.1));
    v
}

/// What the big-folder sweep noticed: printed right after its progress bar.
pub(crate) fn print_sweep_notes(notes: &spacebooster_core::big_dirs::SweepNotes) {
    if let Some(age) = &notes.cached_age {
        println!(
            "  {} BIGFOLDERS: served from cache (root mtime unchanged, {} ago) — set {}=0 to force a fresh walk",
            "·".bright_black(),
            age.bright_white(),
            "SPACEBOOSTER_BIGFOLDERS_CACHE".bright_cyan(),
        );
    }
    if !notes.slow_dirs.is_empty() {
        println!();
        println!("  {} {}", "·".bright_black(), "Slowest directories during this walk:".bright_white());
        for (path_str, dur) in &notes.slow_dirs {
            let secs = dur.as_secs_f64();
            let dur_str = if secs >= 1.0 { format!("{secs:.1}s") } else { format!("{}ms", dur.as_millis()) };
            println!("      {:>8}  {}", dur_str.bright_yellow(), path_str.bright_cyan());
        }
    }
}
