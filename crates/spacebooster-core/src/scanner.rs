//! Size the candidate targets. Hot path of the whole tool.
//!
//! Design (post-optimization):
//!   - **Intra-target parallelism via `jwalk`**: directory traversal fans
//!     out across the rayon thread pool so a huge target like Downloads
//!     (1.35M files in one tree) actually saturates the disk, instead of
//!     being pinned to one thread.
//!   - **Serial outer loop**: we no longer drive an outer adaptive pool —
//!     the rayon work-stealer inside `jwalk` already keeps every core busy
//!     and back-pressures itself when there's nothing to do.
//!   - **Throttled progress**: the global progress bar takes an internal
//!     lock on every update. At 100k+ files/sec/thread that lock becomes a
//!     real bottleneck. We accumulate locally and flush at most every 1024
//!     files / 50 ms.
//!
//! The `parallel: bool` toggle just chooses `RayonDefaultPool` vs `Serial`
//! for `jwalk` — there is no "outer" parallel mode any more.

use std::{
    collections::BTreeMap,
    path::{Path, PathBuf},
    sync::{
        Arc,
        atomic::{AtomicU64, Ordering},
    },
    time::{Duration, SystemTime, UNIX_EPOCH},
};

use indicatif::{DecimalBytes, MultiProgress, ProgressBar, ProgressStyle};

use crate::{
    adaptive::{AutotuneLog, CategoryBar},
    models::{Category, ScanTarget},
};

fn style_main() -> ProgressStyle {
    crate::progress::style(
        "{spinner:.bright_magenta} {prefix:.bright_cyan.bold} {wide_msg} \
         {bytes:.bright_yellow.bold} discovered in {elapsed:.bright_black}",
    )
    .tick_strings(&["⠋", "⠙", "⠹", "⠸", "⠼", "⠴", "⠦", "⠧", "⠇", "⠏", "✓"])
    .progress_chars("█▓▒░ ")
}

fn style_category() -> ProgressStyle {
    // Note: no `{bytes}` here — the bar's `position` is the number of
    // *targets* completed (1, 2, 3 …), not a byte count. Showing it via
    // {bytes} produced the bogus "4 B" / "215 B" column at the right edge.
    // The accurate per-category total appears in `finish_with_message`
    // (e.g. "✓ 2.23 GiB") once the category is done.
    crate::progress::style(
        "  {spinner:.green} {prefix:!.bright_white.bold} {pos:>2}/{len:<2} \
         {wide_msg:.bright_black}",
    )
    .tick_strings(&["⠋", "⠙", "⠹", "⠸", "⠼", "⠴", "⠦", "⠧", "⠇", "⠏", "✔"])
}

/// Compute size + file count + recency for every candidate target.
///
/// Returns the populated target list. The autotune slot of the tuple is
/// kept for compatibility with existing callers, but it's always `None`
/// now that parallelism is driven by `jwalk`/rayon directly.
pub fn scan(
    mut candidates: Vec<ScanTarget>,
    parallel: bool,
    mp: &MultiProgress,
) -> (Vec<ScanTarget>, Option<AutotuneLog>) {
    use rayon::prelude::*;
    for t in &mut candidates {
        dedupe_paths(&mut t.paths);
    }
    resolve_overlaps(&mut candidates);
    // Folders other rows list, which Old Downloads leaves to them.
    let listed: Vec<PathBuf> = candidates
        .iter()
        .filter(|t| t.id != OLD_DOWNLOADS_ID)
        .flat_map(|t| t.paths.iter().map(|p| canonical(p)))
        .collect();
    candidates.retain(|t| match &t.cleanup {
        crate::models::CleanupMethod::Command { .. } if t.paths.is_empty() => {
            tool_available(&extract_program(&t.cleanup))
        }
        _ => t.paths.iter().any(|p| p.exists()),
    });

    let cap = std::thread::available_parallelism().map_or(4, std::num::NonZero::get);

    // Zero per-scan walker error counters so previous-invocation state
    // doesn't bleed into this report.
    crate::walk_stats::reset();

    // fastwalk internally probes for and selects the best available
    // platform fastpath (io_uring statx on Linux, getattrlistbulk on
    // macOS, FindFirstFileExW on Windows, fstatat on other Unixes).
    // The label here is purely informational for the progress prefix.
    let fastpath_label: Option<&'static str> = {
        #[cfg(target_os = "linux")]
        {
            let _ = parallel;
            Some("io_uring statx")
        }
        #[cfg(target_os = "macos")]
        {
            let _ = parallel;
            Some("getattrlistbulk")
        }
        #[cfg(target_os = "windows")]
        {
            let _ = parallel;
            Some("FindFirstFileEx")
        }
        #[cfg(not(any(target_os = "linux", target_os = "macos", target_os = "windows")))]
        {
            let _ = parallel;
            None
        }
    };

    let main = mp.add(ProgressBar::new_spinner());
    main.set_style(style_main());
    // Only mention the *mechanism* when it's a slow fallback that the
    // user might want to know about. On the happy path (native
    // fastpath available on this OS), the message stays terse — just
    // "≤N threads" — because that's what the user actually cares
    // about. Slow-fallback paths get an explicit "(jwalk fallback)" /
    // "(serial)" so the user understands why scanning feels sluggish.
    main.set_prefix(match fastpath_label {
        Some(_) => format!("◆ SCANNING (≤{cap} threads)"),
        None if parallel => format!("◆ SCANNING (jwalk fallback · ≤{cap} threads)"),
        None => "◆ SCANNING (serial fallback · 1 thread)".to_string(),
    });
    main.enable_steady_tick(Duration::from_millis(80));

    let total_bytes = Arc::new(AtomicU64::new(0));

    let mut counts: BTreeMap<Category, u64> = BTreeMap::new();
    for t in &candidates {
        *counts.entry(t.category).or_insert(0) += 1;
    }
    let mut bars: BTreeMap<Category, Arc<CategoryBar>> = BTreeMap::new();
    for (cat, n) in counts {
        let bar = mp.insert_before(&main, ProgressBar::new(n));
        bar.set_style(style_category());
        bar.set_prefix(cat.label().to_string());
        bar.enable_steady_tick(Duration::from_millis(80));
        bars.insert(cat, Arc::new(CategoryBar { bar, bytes: AtomicU64::new(0) }));
    }

    // Sort largest-estimate first so the long-tail targets (Downloads etc.)
    // start running as early as possible. Rayon's work stealer will
    // pick the head of the list first via `par_iter_mut`.
    candidates.sort_by_key(|t| std::cmp::Reverse(t.paths.len()));

    // Cross-target parallelism via rayon. Safe to do now because the
    // Linux walker (`iouring_walk`) owns its own `IoUring` per call
    // and submits no work to the global rayon pool. macOS/Windows
    // walkers use level-by-level `par_iter` BFS, which is also fine
    // to call from inside another rayon task.
    if parallel {
        candidates.par_iter_mut().for_each(|t| {
            // Cooperative Ctrl-C: stop spawning new target work. Any
            // already-running task finishes its current dir then exits
            // via the cancellation check inside the walker.
            if crate::cancel::requested() {
                return;
            }
            if let Some(bar) = bars.get(&t.category).cloned() {
                scan_one_target(t, &bar, &total_bytes, &main, parallel, &listed);
            }
        });
    } else {
        for t in &mut candidates {
            if crate::cancel::requested() {
                break;
            }
            if let Some(bar) = bars.get(&t.category).cloned() {
                scan_one_target(t, &bar, &total_bytes, &main, parallel, &listed);
            }
        }
    }

    for cb in bars.values() {
        let total = cb.bytes.load(Ordering::Relaxed);
        // Suppress the "✓ 0 B" finish for categories that ended up
        // empty after the size pass — they add noise without
        // information. Categories with non-zero totals still show
        // their reclaimable footprint.
        if total == 0 {
            cb.bar.finish_and_clear();
        } else {
            cb.bar.finish_with_message(format!("✓ {}", DecimalBytes(total)));
        }
    }

    let total = total_bytes.load(Ordering::Relaxed);
    main.finish_with_message(format!(
        "scan complete — {} across {} target(s)",
        DecimalBytes(total),
        candidates.len(),
    ));

    candidates.retain(|t| t.size > 0 || matches!(t.cleanup, crate::models::CleanupMethod::Command { .. }));
    candidates.sort_by_key(|t| std::cmp::Reverse(t.size));
    (candidates, None)
}

fn scan_one_target(
    t: &mut ScanTarget,
    bar: &Arc<CategoryBar>,
    total_bytes: &Arc<AtomicU64>,
    main: &ProgressBar,
    parallel: bool,
    listed: &[PathBuf],
) {
    // Profile checkpoint at function entry. The recorder is a
    // no-op fast path when SPACEBOOSTER_PROFILE isn't set, so this
    // doesn't measurably affect untracked scans. We capture the
    // target's display name *before* mutating `t` below so the
    // breakdown points at the right thing.
    let t_target_start = std::time::Instant::now();
    let profile_name = t.name.clone();
    let display = t.paths.first().map_or_else(|| t.name.clone(), |p| short_path(p));
    // Optional observational verb when humor is on — purely cosmetic
    // colour in the category bar's status line.
    let final_msg = if crate::humor::enabled() {
        format!("{} {}", crate::humor::pick(crate::humor::SCAN_SPINNER, "scanning"), display)
    } else {
        display
    };
    bar.bar.set_message(final_msg);

    let mut size: u64 = 0;
    let mut count: u64 = 0;
    let mut newest: u64 = 0;

    // Progress bookkeeping.
    //
    // *Always* update both atomic counters per tick — the global
    // `total_bytes` and the per-category bar's `bytes`. The previous
    // shape (batch into a local `pending_global_bytes` until 1024
    // files / 50 ms) silently dropped the un-flushed tail when the
    // closure was dropped at end-of-target, causing run-to-run
    // variance in the on-bar "discovered" number even though the
    // summary (computed from `t.size`) was stable.
    //
    // `ProgressBar::set_position` does a single internal atomic store
    // and re-draws lazily on indicatif's steady tick, so we can call
    // it per file without throttling.
    let bar_clone_for_tick = bar.clone();
    let total_clone_for_tick = total_bytes.clone();
    let main_clone_for_tick = main.clone();
    let tick = move |len: u64| {
        bar_clone_for_tick.bytes.fetch_add(len, Ordering::Relaxed);
        let total = total_clone_for_tick.fetch_add(len, Ordering::Relaxed) + len;
        main_clone_for_tick.set_position(total);
    };

    // Old Downloads: only what hasn't been used for `OLD_DOWNLOAD_DAYS`, never the whole folder.
    if t.id == OLD_DOWNLOADS_ID {
        let (s, c, n) = keep_old_downloads(t, &tick, listed);
        main.set_position(total_bytes.load(Ordering::Relaxed));
        t.size = s;
        t.file_count = c;
        t.last_used = n;
        bar.bar.inc(1);
        crate::profile::global().record_target(profile_name, t_target_start.elapsed());
        return;
    }

    // mtime cache: reuse a folder's last size while the folder's own mtime hasn't moved.
    //
    // That only holds when nothing is added below the top level, and caches don't work that
    // way: npm's `_cacache`, Cargo's registry, the Hugging Face hub and the like all write into
    // subfolders, so the top folder keeps its mtime for years while gigabytes arrive below it.
    // So every target is walked, and the cache is opt-in (`SPACEBOOSTER_MTIME_CACHE`), except
    // for the audit-only VHDX targets (WSL2, Docker Desktop): one huge file each, slow to reach
    // on Windows, informational only, and their folder's mtime moves when something real
    // changes.
    let audit_only_id = matches!(t.id.as_str(), "win-wsl-vhdx" | "win-docker-desktop-vhdx");
    let cache_on = crate::db::mtime_cache_enabled() || audit_only_id;
    let mut cache_conn = if cache_on { crate::db::open().ok() } else { None };

    for path in &t.paths {
        if !path.exists() {
            continue;
        }

        // A file is its own size (the walk below only goes into folders).
        if let Some(st) = crate::find::fsinfo::lstat(path)
            && !st.is_dir
        {
            if !st.is_symlink {
                size += st.disk;
                count += 1;
                newest = newest.max(st.last_used().and_then(|u| u64::try_from(u).ok()).unwrap_or(0));
                tick(st.disk);
            }
            continue;
        }

        if let Some(conn) = cache_conn.as_ref() {
            let mtime = crate::db::path_mtime_secs(path);
            if let Some(hit) = crate::db::mtime_cache_lookup(conn, &t.id, path, mtime) {
                size += hit.size_bytes;
                count += hit.file_count;
                if hit.newest_used > newest {
                    newest = hit.newest_used;
                }
                // Credit the global counter so the progress bar moves.
                tick(hit.size_bytes);
                continue;
            }
        }

        // fastwalk dispatches to the best platform fastpath
        // (io_uring statx, getattrlistbulk, FindFirstFileExW, fstatat)
        // and falls back to its jwalk-based walker on anything it
        // can't fastpath. The aggregating sink accumulates per-target
        // totals and feeds the progress tick.
        let _ = parallel;
        let ignore = crate::walk_stats::current_ignore_list();
        let sink = crate::scan_sink::AggSink::new(&tick);
        fastwalk::walk(path, &sink, &fastwalk::WalkOptions { ignore: Some(&ignore), ..Default::default() });
        let (s, c, n) = sink.finish();
        size += s;
        count += c;
        if n > newest {
            newest = n;
        }

        // Record this folder's own figures (not the running total across the target's
        // folders, which the lookup above would add again on top of the others).
        if let Some(conn) = cache_conn.as_mut() {
            let mtime = crate::db::path_mtime_secs(path);
            let entry = crate::db::MtimeCacheEntry { size_bytes: s, file_count: c, newest_used: n };
            let _ = crate::db::mtime_cache_record(conn, &t.id, path, mtime, &entry);
        }
    }

    // Final flush is handled by `tick` being dropped at end-of-scope, but
    // make absolutely sure the global bar reflects the tail bytes.
    main.set_position(total_bytes.load(Ordering::Relaxed));

    t.size = size;
    t.file_count = count;
    t.last_used = newest;
    bar.bar.inc(1);
    crate::profile::global().record_target(profile_name, t_target_start.elapsed());
}

/// Drops a target's paths that name a folder it already lists (on macOS the per-OS cache folder
/// *is* `~/Library/Caches`, so `cache_dir()/pip` and `Library/Caches/pip` are one folder), so
/// nothing is measured twice. Symlinks are resolved for the comparison; the first spelling stays.
fn dedupe_paths(paths: &mut Vec<PathBuf>) {
    let mut seen = std::collections::HashSet::new();
    paths.retain(|p| seen.insert(std::fs::canonicalize(p).unwrap_or_else(|_| p.clone())));
}

/// `p` with symlinks resolved, or as given when it can't be (a missing path).
fn canonical(p: &Path) -> PathBuf {
    std::fs::canonicalize(p).unwrap_or_else(|_| p.to_path_buf())
}

/// Makes the rows add up: every folder is counted by one row only.
///
/// - The more specific row wins. A row that deletes or empties a whole folder (macOS's
///   `~/Library/Caches` and `~/Library/Logs`, `~/fvm/versions`) gives up the entries other rows
///   list, as the app's user caches do, and becomes the rest of that folder's entries, each
///   deleted.
/// - A row inside a folder another row removes with its own tool (`fvm remove`) gives that path
///   up: the tool can't leave part of its folder behind.
/// - A `git gc` row inside a folder another row removes is dropped: it only shrinks a repo that
///   the bigger row deletes anyway (git checkouts in the Dart pub cache).
/// - The same folder in two rows stays with the first.
///
/// Rows left with no folders are dropped. Old Downloads is narrowed when it's measured.
pub fn resolve_overlaps(targets: &mut Vec<ScanTarget>) {
    use crate::models::CleanupMethod;
    let canon: Vec<Vec<PathBuf>> =
        targets.iter().map(|t| t.paths.iter().map(|p| canonical(p)).collect()).collect();
    let tool = |t: &ScanTarget| matches!(t.cleanup, CleanupMethod::Command { .. });
    let repack = |t: &ScanTarget| t.id.starts_with("git-repack-");
    let mut emptied = vec![false; targets.len()];
    // Paths another row takes: a tool removing a bigger folder, a repo a bigger row deletes,
    // or the same folder listed earlier.
    for i in 0..targets.len() {
        let mut keep = Vec::new();
        for (p, c) in targets[i].paths.iter().zip(&canon[i]) {
            let covered = (0..targets.len()).any(|j| {
                j != i
                    && canon[j].iter().any(|o| {
                        (o == c && j < i)
                            || (o != c
                                && c.starts_with(o)
                                && targets[j].id != OLD_DOWNLOADS_ID
                                && (tool(&targets[j]) || repack(&targets[i])))
                    })
            });
            if !covered {
                keep.push(p.clone());
            }
        }
        if keep.len() != targets[i].paths.len() {
            emptied[i] = keep.is_empty();
            targets[i].paths = keep;
        }
    }
    let canon: Vec<Vec<PathBuf>> =
        targets.iter().map(|t| t.paths.iter().map(|p| canonical(p)).collect()).collect();
    // Catch-alls give up what other rows list.
    for j in 0..targets.len() {
        if targets[j].id == OLD_DOWNLOADS_ID
            || !matches!(targets[j].cleanup, CleanupMethod::EmptyDir | CleanupMethod::Delete)
        {
            continue;
        }
        let others: Vec<&PathBuf> =
            (0..targets.len()).filter(|&i| i != j).flat_map(|i| canon[i].iter()).collect();
        let nests = canon[j].iter().any(|o| others.iter().any(|c| *c != o && c.starts_with(o)));
        if !nests {
            continue;
        }
        let mut entries = Vec::new();
        for (p, o) in targets[j].paths.iter().zip(&canon[j]) {
            everything_but(p, o, &others, &mut entries);
        }
        emptied[j] = entries.is_empty();
        targets[j].paths = entries;
        targets[j].cleanup = CleanupMethod::Delete;
    }
    let mut i = 0;
    targets.retain(|_| {
        i += 1;
        !emptied[i - 1]
    });
}

/// The entries below `dir` (`real` with symlinks resolved) that hold none of `others`: an entry
/// that is one of them is left out, one that holds some is gone into, so the rest of it stays.
fn everything_but(dir: &Path, real: &Path, others: &[&PathBuf], out: &mut Vec<PathBuf>) {
    let Ok(rd) = std::fs::read_dir(dir) else { return };
    let mut list: Vec<PathBuf> = rd.flatten().map(|e| e.path()).collect();
    list.sort();
    for e in list {
        let r = real.join(e.file_name().unwrap_or_default());
        if others.iter().any(|c| **c == r) {
            continue;
        }
        let holds = others.iter().any(|c| c.starts_with(&r));
        let is_dir = crate::find::fsinfo::lstat(&e).is_some_and(|s| s.is_dir && !s.is_symlink);
        if holds && is_dir {
            everything_but(&e, &r, others, out);
        } else if !holds {
            out.push(e);
        }
    }
}

/// The catalogue target for old downloads.
pub const OLD_DOWNLOADS_ID: &str = "sys-downloads-old";
/// How long a download goes unused before it counts as old (the app's default too).
pub const OLD_DOWNLOAD_DAYS: u64 = 180;

/// Narrows the Old Downloads target to the entries at the top of each Downloads folder last
/// used (opened or changed, anything inside for a folder) more than [`OLD_DOWNLOAD_DAYS`] ago,
/// as the app does. Its paths become those entries, so cleaning removes only them. Returns
/// (bytes, files, newest use).
fn keep_old_downloads(t: &mut ScanTarget, tick: &impl Fn(u64), listed: &[PathBuf]) -> (u64, u64, u64) {
    let now = SystemTime::now().duration_since(UNIX_EPOCH).map_or(0, |d| d.as_secs());
    let cutoff = now.saturating_sub(OLD_DOWNLOAD_DAYS * 86_400);
    let os = crate::find::layout::TargetOs::current();
    let cancel = std::sync::atomic::AtomicBool::new(false);
    let (mut size, mut count, mut newest) = (0u64, 0u64, 0u64);
    let mut keep = Vec::new();
    for root in &t.paths {
        let Ok(dir) = std::fs::read_dir(root) else { continue };
        let mut entries: Vec<_> = dir.flatten().map(|e| e.path()).collect();
        entries.sort();
        for path in entries {
            if crate::cancel::requested() {
                break;
            }
            let Some(st) = crate::find::fsinfo::lstat(&path) else { continue };
            let name = crate::find::fsinfo::name_of(&path);
            if st.is_symlink || name.starts_with('.') || name.eq_ignore_ascii_case("desktop.ini") {
                continue;
            }
            // Another row has it (a project's build folder, a model): that row counts it.
            let real = canonical(&path);
            if listed.iter().any(|l| l.starts_with(&real)) {
                continue;
            }
            let (bytes, files, used) = if st.is_dir {
                let u = crate::find::fsinfo::usage(&path, os, &cancel);
                (u.bytes, u.files, u.newest_used)
            } else {
                (st.disk, 1, st.last_used())
            };
            let used = used.and_then(|u| u64::try_from(u).ok());
            // Unknown dates aren't old: nothing is offered without proof it sat unused.
            if bytes == 0 || used.is_none_or(|u| u >= cutoff) {
                continue;
            }
            tick(bytes);
            size += bytes;
            count += files;
            newest = newest.max(used.unwrap_or(0));
            keep.push(path);
        }
    }
    t.paths = keep;
    (size, count, newest)
}

fn short_path(p: &Path) -> String {
    let comps: Vec<_> = p.components().collect();
    if comps.len() <= 3 {
        return p.display().to_string();
    }
    let tail: Vec<&std::ffi::OsStr> =
        comps.iter().rev().take(3).map(|c| c.as_os_str()).collect::<Vec<_>>().into_iter().rev().collect();
    let mut s = String::from("…");
    for t in tail {
        s.push('/');
        s.push_str(&t.to_string_lossy());
    }
    s
}

pub fn now_epoch() -> u64 {
    SystemTime::now().duration_since(UNIX_EPOCH).map_or(0, |d| d.as_secs())
}

fn extract_program(cleanup: &crate::models::CleanupMethod) -> String {
    match cleanup {
        crate::models::CleanupMethod::Command { program, .. } => program.clone(),
        _ => String::new(),
    }
}

fn tool_available(prog: &str) -> bool {
    if prog.is_empty() {
        return false;
    }
    let path = std::env::var_os("PATH").unwrap_or_default();
    for dir in std::env::split_paths(&path) {
        let candidate = dir.join(prog);
        if candidate.is_file() {
            return true;
        }
        #[cfg(windows)]
        {
            for ext in ["exe", "cmd", "bat"] {
                let mut c = candidate.clone();
                c.set_extension(ext);
                if c.is_file() {
                    return true;
                }
            }
        }
    }
    false
}

#[cfg(test)]
mod tests {
    use std::{
        fs::{self, File, FileTimes},
        time::{Duration, SystemTime},
    };

    use super::*;
    use crate::models::{CleanupMethod, RiskLevel};

    fn age(path: &Path, days: u64) {
        let t = SystemTime::now() - Duration::from_secs(days * 86_400);
        File::options()
            .write(true)
            .open(path)
            .unwrap()
            .set_times(FileTimes::new().set_accessed(t).set_modified(t))
            .unwrap();
    }

    #[test]
    fn old_downloads_keep_only_what_sat_unused() {
        let dir = tempfile::tempdir().unwrap();
        let old = dir.path().join("old.dmg");
        let new = dir.path().join("new.zip");
        let folder = dir.path().join("folder");
        fs::write(&old, vec![1u8; 40_000]).unwrap();
        fs::write(&new, vec![1u8; 40_000]).unwrap();
        fs::create_dir(&folder).unwrap();
        // A folder with one fresh file inside is in use, however old the rest is.
        fs::write(folder.join("a"), vec![1u8; 40_000]).unwrap();
        fs::write(folder.join("b"), vec![1u8; 40_000]).unwrap();
        age(&old, 400);
        age(&folder.join("a"), 400);
        fs::write(dir.path().join(".hidden"), b"x").unwrap();
        age(&dir.path().join(".hidden"), 400);

        let mut t = ScanTarget::new(
            OLD_DOWNLOADS_ID,
            "Old Downloads",
            Category::Trash,
            RiskLevel::High,
            "",
            CleanupMethod::Delete,
            vec![dir.path().to_path_buf()],
        );
        let (size, files, newest) = keep_old_downloads(&mut t, &|_| {}, &[]);
        assert_eq!(t.paths, vec![old]);
        assert_eq!(files, 1);
        assert!(size >= 40_000, "{size}");
        assert!(
            newest > 0
                && newest < SystemTime::now().duration_since(UNIX_EPOCH).unwrap().as_secs() - 300 * 86_400
        );
    }
}

#[cfg(test)]
mod dedupe_tests {
    #![allow(clippy::unwrap_used, reason = "tests")]

    #[test]
    fn a_folder_listed_twice_is_measured_once() {
        let dir = tempfile::tempdir().unwrap();
        let a = dir.path().join("a");
        std::fs::create_dir(&a).unwrap();
        let mut paths = vec![a.clone(), dir.path().join("b"), a.join("."), a.clone()];
        super::dedupe_paths(&mut paths);
        assert_eq!(paths, vec![a, dir.path().join("b")]);
    }
}

#[cfg(test)]
mod overlap_tests {
    #![allow(clippy::unwrap_used, reason = "tests")]
    use std::fs;

    use super::*;
    use crate::models::{CleanupMethod, RiskLevel};

    fn row(id: &str, cleanup: CleanupMethod, paths: Vec<PathBuf>) -> ScanTarget {
        ScanTarget::new(id, id, Category::Other, RiskLevel::Safe, "", cleanup, paths)
    }

    #[test]
    fn every_folder_is_counted_by_one_row() {
        let d = tempfile::tempdir().unwrap();
        let caches = d.path().join("Caches");
        for sub in ["pip", "misc", "Google/Chrome", "Google/Other"] {
            fs::create_dir_all(caches.join(sub)).unwrap();
        }
        let pub_cache = d.path().join("pub-cache");
        fs::create_dir_all(pub_cache.join("git/repo/.git")).unwrap();
        let gc = || CleanupMethod::Command { program: "git".into(), args: vec!["gc".into()], cwd: None };
        let mut rows = vec![
            row("user-caches", CleanupMethod::EmptyDir, vec![caches.clone()]),
            row("pip", CleanupMethod::EmptyDir, vec![caches.join("pip")]),
            row("chrome", CleanupMethod::Delete, vec![caches.join("Google/Chrome")]),
            row("pub", CleanupMethod::Delete, vec![pub_cache.clone()]),
            row("git-repack-1", gc(), vec![pub_cache.join("git/repo/.git")]),
            row("pip-again", CleanupMethod::Delete, vec![caches.join("pip")]),
        ];
        resolve_overlaps(&mut rows);
        let ids: Vec<&str> = rows.iter().map(|r| r.id.as_str()).collect();
        // The repo inside the deleted pub cache, and pip listed a second time, are gone.
        assert_eq!(ids, ["user-caches", "pip", "chrome", "pub"]);
        // The catch-all keeps the rest of its folder, entry by entry, going into a folder that
        // holds another row's (Google, for Chrome) to keep the rest of it.
        assert_eq!(rows[0].paths, vec![caches.join("Google/Other"), caches.join("misc")]);
        assert!(matches!(rows[0].cleanup, CleanupMethod::Delete));
        assert_eq!(rows[1].paths, vec![caches.join("pip")]);
    }

    #[test]
    fn a_tool_row_keeps_its_folder_and_a_bigger_delete_row_keeps_the_rest() {
        let d = tempfile::tempdir().unwrap();
        let versions = d.path().join("fvm/versions");
        for v in ["3.1/bin/cache/artifacts", "3.2", "stable"] {
            fs::create_dir_all(versions.join(v)).unwrap();
        }
        let fvm = |v: &str| CleanupMethod::Command {
            program: "fvm".into(),
            args: vec!["remove".into(), v.into()],
            cwd: None,
        };
        let mut rows = vec![
            row(
                "engine",
                CleanupMethod::Delete,
                vec![versions.clone(), versions.join("3.1/bin/cache/artifacts")],
            ),
            row("fvm-3.1", fvm("3.1"), vec![versions.join("3.1")]),
            row("fvm-3.2", fvm("3.2"), vec![versions.join("3.2")]),
        ];
        resolve_overlaps(&mut rows);
        // Each version stays its own row (with what's inside it); the engine row is the rest.
        assert_eq!(rows[0].paths, vec![versions.join("stable")]);
        assert_eq!(rows[1].paths, vec![versions.join("3.1")]);
        assert_eq!(rows[2].paths, vec![versions.join("3.2")]);
    }

    #[test]
    fn rows_that_do_not_overlap_are_left_alone() {
        let d = tempfile::tempdir().unwrap();
        fs::create_dir_all(d.path().join("a/x")).unwrap();
        fs::create_dir_all(d.path().join("b")).unwrap();
        let mut rows = vec![
            row("a", CleanupMethod::EmptyDir, vec![d.path().join("a")]),
            row("b", CleanupMethod::Delete, vec![d.path().join("b")]),
        ];
        resolve_overlaps(&mut rows);
        assert_eq!(rows[0].paths, vec![d.path().join("a")]);
        assert!(matches!(rows[0].cleanup, CleanupMethod::EmptyDir));
        assert_eq!(rows.len(), 2);
    }
}
