//! Find the largest directories under a root.
//!
//! Two-phase: cheap walk gathers a candidate set (every directory up to
//! `max_depth`); then we size each one. Same fancy progress UX as `scanner`.

use std::{
    path::Path,
    sync::{
        Arc,
        atomic::{AtomicBool, AtomicU64, Ordering},
    },
    time::Duration,
};

use indicatif::{DecimalBytes, MultiProgress, ProgressBar, ProgressStyle};

use crate::models::BigFolder;

/// Directories we skip while exploring: they're either system-only,
/// covered by dedicated targets, or known wide-tail offenders that
/// inflate scan time without giving the user actionable signal.
/// Names are matched on the leaf component only, so we can list both
/// well-known caches (`.cache`) and known-massive app-state dirs
/// (`.var/app`, `snap`) without false positives. Anything the user
/// actually wants to clean here is covered by a dedicated target in
/// `targets.rs`.
const SKIP: &[&str] = &[
    // Build / package caches
    "node_modules",
    "target",
    "build",
    ".git",
    ".dart_tool",
    ".next",
    ".turbo",
    ".cache",
    "DerivedData",
    "Pods",
    ".gradle",
    ".m2",
    ".cargo",
    ".rustup",
    ".npm",
    ".pnpm-store",
    // Linux app-state dirs that fan out very wide — Flatpak's
    // `.var/app/<bundle>/` and Snap's `snap/<pkg>/<rev>/` each
    // contain per-app config + caches with their own deep trees.
    // The slow-dir reporter consistently identified these as the
    // bottleneck on Linux home dirs.
    ".var",
    "snap",
    // Browser profiles & email clients — extremely wide indexes,
    // per-site caches, and IMAP mail spools. Browser caches are
    // already a dedicated cleanup target, so excluding them here
    // doesn't lose user-actionable signal.
    ".thunderbird",
    ".mozilla",
    "google-chrome",
    "Chromium",
    "BraveSoftware",
    "Microsoft Edge",
    // Steam library + Docker storage. Both heavy hardlink users;
    // not the kind of thing BIGFOLDERS should surface anyway.
    ".steam",
    ".docker",
    // OS-level junk on macOS (when scanning a home dir that lives
    // under one). Harmless on other platforms.
    "Library",
];

fn style() -> ProgressStyle {
    crate::progress::style(
        "{spinner:.bright_blue} {prefix:.bright_cyan.bold} {wide_msg} \
         {bytes:.bright_yellow.bold} {elapsed:.bright_black}",
    )
    .tick_strings(&["⡀", "⡄", "⡆", "⡇", "⣇", "⣧", "⣷", "⣿", "✓"])
}

/// Walk `root` to `max_depth`, then size each candidate dir, returning the
/// top `top_n` largest. Skips well-known artefact dirs so we don't
/// double-count.
///
/// Linux implementation: a *single* `io_uring` walk records every dir's
/// direct-file size, then we propagate sums up the tree depth-first.
/// Compared to the previous "one walkdir per candidate" shape, this
/// eliminates the N× redundancy where overlapping candidates (`~/`,
/// `~/Pictures`, `~/Pictures/2024`) walked the same leaves repeatedly.
///
/// `max_depth` controls how deep a directory can be and still be
/// considered as a candidate for the "biggest" ranking — files
/// below that depth still contribute their bytes upward to whichever
/// of their ancestors *is* a candidate.
pub fn find_biggest(root: &Path, max_depth: usize, top_n: usize, parallel: bool) -> Vec<BigFolder> {
    find_biggest_with_notes(root, max_depth, top_n, parallel).0
}

/// What a sweep has to tell the person besides its ranking; the front end
/// prints it right after the sweep's progress bar.
#[derive(Debug, Clone, Default)]
pub struct SweepNotes {
    /// The ranking came from the mtime cache instead of a walk, stored this
    /// long ago (`"42s"`, `"3m"`, `"1h5m"`).
    pub cached_age: Option<String>,
    /// The slowest directories of the walk, slowest first: at most 5, each
    /// at least 200 ms. The path is shortened for display.
    pub slow_dirs: Vec<(String, Duration)>,
}

/// [`find_biggest`], plus the [`SweepNotes`] the command line prints.
#[expect(
    clippy::too_many_lines,
    reason = "walk, roll-up and ranking in one place; moved unchanged in milestone 0, split with the milestone-1 engine work"
)]
pub fn find_biggest_with_notes(
    root: &Path,
    max_depth: usize,
    top_n: usize,
    _parallel: bool,
) -> (Vec<BigFolder>, SweepNotes) {
    // Mtime-based cache. If the scan root's mtime hasn't moved
    // since we last ran AND the cache row is fresh
    // (`BIG_FOLDERS_CACHE_TTL_SECS`), return the stored ranked list
    // without walking. Off by default — enable with
    // `SPACEBOOSTER_BIGFOLDERS_CACHE=1`. Off-by-default because the
    // root's mtime doesn't move when *children* are added/removed
    // deeper down (cleanups inside a subtree don't bump it), so
    // hits can be slightly stale; the TTL caps that staleness.
    if big_folders_cache_enabled()
        && let Some((cached, age)) = try_cache_hit(
            root,
            u32::try_from(max_depth).unwrap_or(u32::MAX),
            u32::try_from(top_n).unwrap_or(u32::MAX),
        )
    {
        return (cached, SweepNotes { cached_age: Some(age), slow_dirs: Vec::new() });
    }

    let mp = MultiProgress::new();
    let bar = mp.add(ProgressBar::new_spinner());
    bar.set_style(style());
    bar.set_prefix("◆ BIGFOLDERS");
    bar.enable_steady_tick(std::time::Duration::from_millis(80));
    bar.set_message(format!("Deeply exploring {}", root.display()));

    let running_total: Arc<AtomicU64> = Arc::new(AtomicU64::new(0));
    let tick_counter: Arc<AtomicU64> = Arc::new(AtomicU64::new(0));

    let rt = running_total.clone();
    let tc = tick_counter.clone();
    let bar_c = bar.clone();
    let tick = move |size: u64| {
        rt.fetch_add(size, Ordering::Relaxed);
        if tc.fetch_add(1, Ordering::Relaxed).is_multiple_of(256) {
            bar_c.set_position(rt.load(Ordering::Relaxed));
        }
    };

    // fastwalk drives the platform fastpath and feeds a per-directory
    // aggregating sink. The sink materialises the same
    // `HashMap<PathBuf, (size, count)>` shape the old in-tree walker
    // returned.
    //
    // A background reporter thread borrows the sink (scoped thread)
    // while the walker drives it. The reporter polls
    // `active_oldest_path` every ~50 ms and, when there's a directory
    // that's been live for more than half a second, surfaces it in the
    // bar's `wide_msg` — that's the user-visible "I'm stuck on this
    // dir" line they asked for.
    let sink = crate::scan_sink::PerDirSink::new(root.to_path_buf(), SKIP, tick);
    let stop_reporter = AtomicBool::new(false);
    std::thread::scope(|scope| {
        let reporter_handle = scope.spawn(|| {
            // 50 ms poll = at most one tick of latency between the
            // walk finishing and the reporter noticing the stop
            // signal. The previous 200 ms cadence was the dominant
            // post-walk wait for fast scans. Reporter work per
            // tick is cheap (one HashMap min + one parent-chain
            // reconstruction), so polling faster doesn't cost much.
            while !stop_reporter.load(Ordering::Relaxed) {
                std::thread::sleep(Duration::from_millis(50));
                if let Some((path, dur)) = sink.active_oldest_path() {
                    // Only surface dirs that have been live long
                    // enough to be worth a UI change. Below 500 ms
                    // the bar would flicker through every transient
                    // directory and you'd never read it.
                    if dur >= Duration::from_millis(500) {
                        bar.set_message(format!(
                            "Slow dir: {} ({}s)",
                            shorten_for_bar(&path, root),
                            dur.as_secs().max(1),
                        ));
                    }
                }
            }
        });

        fastwalk::walk(root, &sink, &fastwalk::WalkOptions::default());

        // Stop the reporter; it exits on its next poll. (Joined
        // explicitly so a reporter panic is ignored, as before,
        // instead of re-raised by the scope.)
        stop_reporter.store(true, Ordering::Relaxed);
        let _ = reporter_handle.join();
    });
    // Read out the per-directory wall-time list before `into_id_view`
    // consumes the sink.
    let mut durations = sink.take_durations();
    let sink_owned = sink;
    // Final flush so the displayed total matches reality.
    bar.set_position(running_total.load(Ordering::Relaxed));

    // Make each phase of the post-walk pipeline visible. The whole
    // thing is usually <1 s now, but the bar previously showed one
    // opaque "sizing N directories" message the entire time —
    // surfacing each step makes it obvious work is still
    // happening (and which step is slow if any).
    bar.set_message("draining walker state…".to_string());
    let (aggs, infos) = sink_owned.into_id_view();
    let n = infos.len();
    bar.set_message(format!("rolling up {n} directories"));

    let root_depth = infos.first().and_then(|o| o.as_ref()).map_or(0, |i| i.depth);

    // Subtree totals start from each dir's direct-file size.
    // Skipped slots (None infos) keep their default 0 and don't
    // participate in propagation.
    let mut subtree: Vec<u64> = aggs.iter().map(|(s, _)| *s).collect();

    // Walk in descending `dir_id` order. The walker assigns ids
    // monotonically via `fetch_add`, and `on_dir_enter` for a
    // child runs after its parent's, so `child.id > parent.id` —
    // iterating `n..0` is therefore a valid "deepest first" order,
    // achieved without any sorting.
    for id in (1..n).rev() {
        let total_here = subtree[id];
        if total_here == 0 {
            continue;
        }
        let Some(info) = &infos[id] else { continue };
        let parent = usize::try_from(info.parent).unwrap_or(usize::MAX);
        if parent < n && parent != id && infos[parent].is_some() {
            subtree[parent] += total_here;
        }
    }

    // Actual total disk usage walked. The previous shape — summing
    // subtree sizes at every depth ≤ max_depth — was wrong because
    // subtrees nest (root's subtree contains its children's
    // subtrees), so it produced an inflated number that varied with
    // partition granularity. The accumulated running total is the
    // authoritative byte count: every file's size was added to it
    // exactly once during the walk.
    let total: u64 = running_total.load(Ordering::Relaxed);
    bar.set_position(total);

    bar.set_message(format!("ranking biggest of {n}"));
    // Two-phase ranking. `classify` does extra `read_dir` calls
    // (adult-content sniffer + folder-size hint), so we delay it
    // until after we've truncated to top_n — otherwise it ran for
    // every in-scope directory and dominated the "sizing" wall
    // time. The candidate collection itself is one pass over the
    // dense `infos` vec; no HashMap traffic.
    let mut candidates: Vec<(usize, u64)> = Vec::with_capacity(n);
    for (id, slot) in infos.iter().enumerate() {
        if id == 0 {
            continue;
        }
        let Some(info) = slot else { continue };
        let d = info.depth.saturating_sub(root_depth);
        if d == 0 || d > max_depth {
            continue;
        }
        candidates.push((id, subtree[id]));
    }
    // Partial selection: move the `top_n` largest to the front in
    // O(n), then sort only those `top_n` for stable ordering. Saves
    // an O(n log n) full sort on the long-tail majority we'd then
    // throw away.
    let final_n = candidates.len().min(top_n);
    if !candidates.is_empty() && final_n < candidates.len() {
        candidates.select_nth_unstable_by_key(final_n - 1, |&(_, s)| std::cmp::Reverse(s));
        candidates.truncate(final_n);
    }
    candidates.sort_unstable_by_key(|&(_, s)| std::cmp::Reverse(s));

    bar.set_message(format!("classifying top {}", candidates.len()));
    let ranked: Vec<BigFolder> = candidates
        .into_iter()
        .filter_map(|(id, size)| {
            // Paths are reconstructed on demand here — `DirInfo`
            // no longer carries an eager `PathBuf`. We only do it
            // for the top-N survivors, so the per-call O(depth)
            // cost is negligible.
            let path = crate::scan_sink::reconstruct_path(&infos, id as u64, root)?;
            let note = classify(&path);
            Some(BigFolder { path, size, note })
        })
        .collect();

    bar.finish_with_message(format!("top {} ready — {} total", ranked.len(), DecimalBytes(total)));

    // Slow-directory report. The sink hands us `(dir_id, duration)`
    // pairs; reconstruct paths now (only for the top 5) so the
    // wall-time row carries something readable.
    durations.retain(|(_, d)| *d >= Duration::from_millis(200));
    durations.sort_by_key(|(_, d)| std::cmp::Reverse(*d));
    durations.truncate(5);
    let slow_dirs = durations
        .iter()
        .map(|(id, dur)| {
            let path_str = crate::scan_sink::reconstruct_path(&infos, *id, root)
                .map_or_else(|| format!("(dir_id {id})"), |p| shorten_for_bar(&p, root));
            (path_str, *dur)
        })
        .collect();

    // Store the result in the cache for next time. Only stored on
    // successful walks (we have a non-zero ranked list or a zero
    // ranked list with explanation). Failures pre-empt this.
    if big_folders_cache_enabled() {
        let _ = store_cache(
            root,
            u32::try_from(max_depth).unwrap_or(u32::MAX),
            u32::try_from(top_n).unwrap_or(u32::MAX),
            total,
            &ranked,
        );
    }

    (ranked, SweepNotes { cached_age: None, slow_dirs })
}

/// Cache opt-in. Default off so users who expect fresh data on
/// every run aren't surprised; set `SPACEBOOSTER_BIGFOLDERS_CACHE=1`
/// to enable.
fn big_folders_cache_enabled() -> bool {
    std::env::var_os("SPACEBOOSTER_BIGFOLDERS_CACHE").is_some_and(|v| v != "0" && !v.is_empty())
}

/// Try to return a cached `Vec<BigFolder>` instead of walking. Hits
/// only when the root mtime is unchanged AND the entry is younger
/// than the TTL.
/// Returns the ranking and how long ago it was stored.
fn try_cache_hit(root: &Path, max_depth: u32, top_n: u32) -> Option<(Vec<BigFolder>, String)> {
    let conn = crate::db::open().ok()?;
    let entry = crate::db::big_folders_cache_lookup(&conn, root, max_depth, top_n)?;
    let current_mtime = crate::db::path_mtime_secs(root);
    if entry.root_mtime != current_mtime {
        return None;
    }
    let now = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_or(0, |d| crate::num::u64_to_i64(d.as_secs()));
    if now - entry.recorded_at > crate::db::BIG_FOLDERS_CACHE_TTL_SECS {
        return None;
    }
    let ranked: Vec<BigFolder> = serde_json::from_str(&entry.payload).ok()?;
    // For the front end's note that the user is seeing cached data.
    let age_secs = (now - entry.recorded_at).max(0);
    let age_str = if age_secs < 60 {
        format!("{age_secs}s")
    } else if age_secs < 3600 {
        format!("{}m", age_secs / 60)
    } else {
        format!("{}h{}m", age_secs / 3600, (age_secs % 3600) / 60)
    };
    let _ = entry.total_bytes;
    Some((ranked, age_str))
}

fn store_cache(
    root: &Path,
    max_depth: u32,
    top_n: u32,
    total: u64,
    ranked: &[BigFolder],
) -> anyhow::Result<()> {
    let conn = crate::db::open()?;
    let payload = serde_json::to_string(ranked)?;
    let mtime = crate::db::path_mtime_secs(root);
    crate::db::big_folders_cache_store(&conn, root, max_depth, top_n, mtime, total, &payload)?;
    Ok(())
}

/// Compact a path for display on the spinner / in the summary —
/// strips the leading root prefix so `/home/user/Pictures/2024`
/// scanned at `/home/user` shows as `~/Pictures/2024`. Falls back
/// to the original path when the prefix doesn't match.
fn shorten_for_bar(path: &Path, root: &Path) -> String {
    if let Ok(rel) = path.strip_prefix(root) {
        let s = rel.display().to_string();
        if s.is_empty() {
            return root.display().to_string();
        }
        // Use `~` when the root is the user's home — most readable.
        if let Some(home) = dirs::home_dir()
            && root == home
        {
            return format!("~/{s}");
        }
        return format!("{}/{}", root.display(), s);
    }
    path.display().to_string()
}

/// Light-touch classifier for big-folder annotations. We check folder
/// names and (for the adult-content tip-off) a quick peek at child video
/// filenames. We *never* read file contents and we *never* recommend any
/// destructive action based on this — the whole feature is informational
/// and politely declines to even discuss deletion of obviously personal
/// archives.
fn classify(p: &std::path::Path) -> Option<String> {
    let name = p.file_name()?.to_string_lossy().to_lowercase();
    let parent_chain =
        p.components().map(|c| c.as_os_str().to_string_lossy().to_lowercase()).collect::<Vec<_>>().join("/");

    // The wink-and-move-on classifier — by folder name.
    let adult_hints =
        ["porn", "p0rn", "nsfw", "xxx", "hentai", "erotic", "adult", "onlyfans", "boobs", "naughty", "stash"];
    if adult_hints.iter().any(|h| name.contains(h) || parent_chain.contains(&format!("/{h}"))) {
        return Some(adult_personal_archive_note(folder_size_hint(p)));
    }

    // Content-aware sniff: if the folder has lots of video files whose
    // filenames hit adult-content keywords, classify it likewise. This
    // catches the case where the user named it "movies" but, well, it's
    // not the kind of movies one shows their grandmother.
    if let Some(score) = video_filename_adult_score(p)
        && score.matched_share >= 0.30
        && score.video_count >= 5
    {
        return Some(adult_personal_archive_note(folder_size_hint(p)));
    }

    // Phone-camera / DCIM heuristic. The previous shape always
    // labelled `Camera/` as "Photos", but on a modern phone backup
    // the Camera folder is typically a mix of stills and clips —
    // and frequently dominated by 4K video. Peek at the immediate
    // contents and pick a more honest label.
    let camera_names = ["camera", "dcim", "photos & videos", "photos and videos"];
    if camera_names.iter().any(|h| name == *h || name.contains(h))
        && let Some(mix) = camera_content_mix(p)
    {
        let label = match mix {
            CameraMix::MostlyVideos => "Personal videos (phone)",
            CameraMix::MostlyPhotos => "Personal photos (phone)",
            CameraMix::Mixed => "Personal photos & videos (phone)",
        };
        let base = format!("Looks like {label}. Probably user content — review carefully before deleting.");
        return Some(if crate::humor::enabled() { base } else { format!("Looks like {label}.") });
    }
    // Fall through to the generic media-hints table if the
    // peek didn't find clear evidence (empty / read failure).

    let media_hints: [(&str, &[&str], &str); 8] = [
        (
            "Photos",
            &["photos", "pictures", "camera"],
            "Probably user content — review carefully before deleting.",
        ),
        ("Music", &["music", "itunes", "spotify"], "Your record collection on disk. Review before deleting."),
        ("Videos", &["videos", "movies", "tv", "anime"], "Films / shows. Review before deleting."),
        (
            "Games",
            &["steamapps", "epic games", "battle.net", "gog"],
            "Steam et al. Uninstall via the launcher, not us — they keep their own bookkeeping.",
        ),
        (
            "Backups",
            &["backup", "backups", "timemachine", "borg", "restic"],
            "Backups. Maybe don't delete the only copy of your previous decade.",
        ),
        (
            "VM images",
            &["vmware", "vbox", ".vbox", "parallels", "qcow2", "vmdk", "vdi", "utm"],
            "Virtual machine disks. Often big, often forgotten. Often booting Windows 7.",
        ),
        (
            "Download archives",
            &["downloads", "isos", "torrents"],
            "Old .zips, .isos and the 'I'll watch it later' folder. Worth a glance.",
        ),
        (
            "Mail archives",
            &["mail", "thunderbird", "outlook"],
            "Local mail store. Re-syncs from the server — usually safe to part with.",
        ),
    ];
    for (label, hints, note) in &media_hints {
        if hints.iter().any(|h| name.contains(h)) {
            let base = format!("Looks like {label}. {note}");
            return Some(if crate::humor::enabled() { base } else { format!("Looks like {label}.") });
        }
    }

    None
}

/// Walks the immediate contents of `p` (no recursion) and counts how
/// many video files have names hitting an adult-content keyword. Used
/// for the content-aware tip-off above. Returns `None` if there aren't
/// any video files to judge.
fn video_filename_adult_score(p: &std::path::Path) -> Option<AdultScore> {
    let entries = std::fs::read_dir(p).ok()?;
    let video_exts = [".mp4", ".mkv", ".avi", ".mov", ".wmv", ".webm", ".flv", ".m4v", ".ts"];
    // Tasteful, indicative keyword list. We never read file content,
    // only file names. Expanded set covers common studio names,
    // performer/category prefixes, and recurring tag-style markers so
    // the detector reliably catches obvious archives without needing a
    // 1000-word dictionary.
    let keywords = [
        // Generic markers
        "xxx",
        "porn",
        "p0rn",
        "nsfw",
        "18+",
        "erotic",
        "adult",
        "onlyfans",
        "manyvids",
        "fansly",
        "camgirl",
        "camshow",
        // Anime/manga adult
        "hentai",
        "doujin",
        "ecchi",
        "rule34",
        // Asian-market markers
        "jav",
        "javhd",
        "av-",
        // Common category tags
        "anal",
        "blowjob",
        "milf",
        "gangbang",
        "threesome",
        "lesbian",
        "creampie",
        "deepthroat",
        "bukkake",
        "interracial",
        "ebony",
        "pov-",
        "amateur-",
        "casting",
        "bondage",
        "fetish",
        "femdom",
        "cuckold",
        "stepmom",
        "stepsis",
        "stepsister",
        "stepbro",
        // Major studio names (well-known imprints)
        "brazzers",
        "bangbros",
        "evilangel",
        "blacked",
        "vixen",
        "tushy",
        "deeper",
        "mofos",
        "naughtyamerica",
        "realitykings",
        "twistys",
        "digitalplayground",
        "newsensations",
        "wickedpictures",
        "kinkdotcom",
        "kink-com",
        "adulttime",
        "adultime",
        "letstryanal",
        "teamskeet",
        "babes-",
        "metart",
        "x-art",
        "private-",
        "scoreland",
        // Common scene-release / pirate-distro tags (often appear in
        // filenames downloaded from indexers)
        "1080p-xxx",
        "720p-xxx",
        "wmv-xxx",
        "kleenex",
    ];

    let mut videos = 0usize;
    let mut matched = 0usize;
    for entry in entries.flatten() {
        let name = entry.file_name().to_string_lossy().to_lowercase();
        if !video_exts.iter().any(|ext| name.ends_with(ext)) {
            continue;
        }
        videos += 1;
        if keywords.iter().any(|kw| name.contains(kw)) {
            matched += 1;
        }
    }
    if videos == 0 {
        return None;
    }
    Some(AdultScore {
        video_count: videos,
        matched_count: matched,
        matched_share: crate::num::usize_to_f32(matched) / crate::num::usize_to_f32(videos),
    })
}

struct AdultScore {
    video_count: usize,
    #[allow(dead_code)] // kept for future tuning of the classifier
    matched_count: usize,
    matched_share: f32,
}

/// Mix of immediate-content kinds in a camera-style folder.
#[derive(Debug, Clone, Copy)]
enum CameraMix {
    MostlyPhotos,
    MostlyVideos,
    Mixed,
}

/// Peek at the first few hundred direct children of `p` and classify
/// by extension. Used to disambiguate `Camera/` — phone exports are
/// often dominated by video clips, but the old hint table labelled
/// every match as "Photos". Returns `None` when there's no useful
/// signal (empty dir, read failure, or no photo/video files found).
///
/// We deliberately cap the scan at 256 entries (file-name + extension
/// only, no metadata syscalls) so this stays well under a millisecond
/// even on huge DCIM folders.
fn camera_content_mix(p: &std::path::Path) -> Option<CameraMix> {
    let rd = std::fs::read_dir(p).ok()?;
    let image_exts = [
        "jpg", "jpeg", "png", "heic", "heif", "raw", "dng", "cr2", "nef", "arw", "tif", "tiff", "webp",
        "gif", "bmp",
    ];
    let video_exts = ["mp4", "mov", "m4v", "avi", "mkv", "webm", "3gp", "wmv", "flv", "mpg", "mpeg", "hevc"];
    let mut photos = 0usize;
    let mut videos = 0usize;
    for entry in rd.flatten().take(256) {
        let name = entry.file_name().to_string_lossy().to_lowercase();
        let Some((_, ext)) = name.rsplit_once('.') else {
            continue;
        };
        if image_exts.contains(&ext) {
            photos += 1;
        } else if video_exts.contains(&ext) {
            videos += 1;
        }
    }
    let total = photos + videos;
    if total < 3 {
        // Too few examples to call it — let the generic media
        // hints handle the labelling.
        return None;
    }
    let pct_videos = crate::num::usize_to_f32(videos) / crate::num::usize_to_f32(total);
    let pct_photos = crate::num::usize_to_f32(photos) / crate::num::usize_to_f32(total);
    if pct_videos >= 0.70 {
        Some(CameraMix::MostlyVideos)
    } else if pct_photos >= 0.70 {
        Some(CameraMix::MostlyPhotos)
    } else {
        Some(CameraMix::Mixed)
    }
}

/// Sniff folder size cheaply (top-level only) for the tone of the
/// classification note. We don't want to walk recursively here — the
/// scanner already does that. We use the `file_metadata` that `ReadDir`
/// gives us "for free."
fn folder_size_hint(p: &std::path::Path) -> u64 {
    let Ok(rd) = std::fs::read_dir(p) else {
        return 0;
    };
    let mut total: u64 = 0;
    for e in rd.flatten() {
        if let Ok(m) = e.metadata()
            && m.is_file()
        {
            total += m.len();
        }
    }
    total
}

/// Choose the cheek-level of the personal-archive note based on size.
/// Strictly humorous — never instructional. The note's sole purpose is
/// to tell the user "we noticed, we will not touch it, please carry on."
fn adult_personal_archive_note(size: u64) -> String {
    const GIB: u64 = 1024 * 1024 * 1024;
    let tier = match size {
        b if b < GIB => 0,
        b if b < 10 * GIB => 1,
        b if b < 100 * GIB => 2,
        b if b < 500 * GIB => 3,
        _ => 4,
    };
    match tier {
        0 => "A modest personal-media folder. We respectfully avert our gaze, and we will not touch it.".to_string(),
        1 => "A non-trivial personal-media collection. We are a disk cleaner, not a critic — and we will absolutely not touch this.".to_string(),
        2 => "A substantial personal-media archive. What consenting adults curate is none of our business. We will not touch it.".to_string(),
        3 => "A museum-grade personal-media library. We are extremely impressed and a little flattered to have been shown the door. We will not touch it.".to_string(),
        _ => "An honestly historic personal-media archive. We are mildly concerned for your SSD's longevity and deeply confident this tool should not go anywhere near it. Not. Touching. It.".to_string(),
    }
}
