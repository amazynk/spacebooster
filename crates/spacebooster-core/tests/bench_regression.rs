//! Bench-mode regression test.
//!
//! Builds a small synthetic tree of files in a tempdir, runs `scan()`
//! against it, and asserts the elapsed time stays under a generous
//! threshold. Intent is not to measure absolute performance (CI
//! hardware varies wildly) but to catch *order-of-magnitude*
//! regressions — e.g. accidentally turning a parallel walk into a
//! sequential one, or losing the size-prefetch shortcut on Linux.
//!
//! Threshold is set conservatively at 10 s for a 1 000-file tree on
//! the assumption that GitHub Actions runners scan at >100 files/s
//! even at their slowest. Local Linux dev boxes typically clock this
//! tree in <100 ms; if CI fails it, something has actually broken.

#![allow(clippy::unwrap_used, clippy::expect_used, reason = "test")]

use std::{
    fs,
    path::PathBuf,
    time::{Duration, Instant},
};

use indicatif::{MultiProgress, ProgressDrawTarget};
use spacebooster_core::{
    models::{Category, CleanupMethod, RiskLevel, ScanTarget},
    scanner::scan,
};

const FILE_COUNT: usize = 1_000;
const FILE_SIZE_BYTES: usize = 4 * 1024; // 4 KiB each
/// Generous upper bound. See module doc for the reasoning.
const MAX_ELAPSED: Duration = Duration::from_secs(10);

fn build_fixture(root: &std::path::Path) {
    fs::create_dir_all(root).unwrap();
    // Spread the files across 10 subdirs so the walker has to recurse.
    let payload = vec![b'x'; FILE_SIZE_BYTES];
    for d in 0..10 {
        let dir = root.join(format!("sub{d:02}"));
        fs::create_dir_all(&dir).unwrap();
        for i in 0..(FILE_COUNT / 10) {
            fs::write(dir.join(format!("f{i:04}.bin")), &payload).unwrap();
        }
    }
}

/// Path where we stash the rolling baseline. Lives under `target/`
/// so it survives between local `cargo test` runs but is absent in
/// fresh CI checkouts (which fall back to the absolute threshold).
fn baseline_path() -> PathBuf {
    PathBuf::from(env!("CARGO_TARGET_TMPDIR")).join("bench_baseline_ms.txt")
}

fn read_baseline() -> Option<u128> {
    fs::read_to_string(baseline_path()).ok()?.trim().parse().ok()
}

fn write_baseline(ms: u128) {
    let _ = fs::write(baseline_path(), format!("{ms}\n"));
}

#[test]
fn scan_finishes_under_threshold() {
    // The scanner's mtime cache writes to the state DB; keep it out of the real home.
    // Create that DB before the clock starts: creating it from scratch isn't part of a
    // scan (a real run reuses the existing `~/.spacebooster/state.db`).
    let _home = spacebooster_testkit::IsolatedHome::new();
    drop(spacebooster_core::db::open().unwrap());
    let work = tempfile::tempdir().unwrap();
    let fixture = work.path().join("fixture");
    build_fixture(&fixture);

    // One synthetic ScanTarget pointing at the fixture root. The
    // scanner walks `paths[0]` recursively and sums everything.
    let target = ScanTarget::new(
        "bench-fixture",
        "bench fixture",
        Category::Other,
        RiskLevel::Safe,
        "synthetic",
        CleanupMethod::Delete,
        vec![PathBuf::from(&fixture)],
    );

    let mp = MultiProgress::with_draw_target(ProgressDrawTarget::hidden());
    let started = Instant::now();
    let (scanned, _auto) = scan(vec![target], /*parallel=*/ true, &mp);
    let elapsed = started.elapsed();

    let total_size: u64 = scanned.iter().map(|t| t.size).sum();
    let total_files: u64 = scanned.iter().map(|t| t.file_count).sum();
    eprintln!("bench fixture: {total_files} files, {total_size} bytes, scanned in {elapsed:?}");

    // Sanity: we found every file.
    assert_eq!(total_files, FILE_COUNT as u64, "scanner should walk every file in the fixture");
    assert!(
        total_size >= (FILE_COUNT * FILE_SIZE_BYTES) as u64,
        "scanner should account for at least the payload bytes"
    );

    // Absolute regression guard. Generous enough that CI's slow VMs
    // still pass; catches "the walker is now linear" class of bugs.
    assert!(
        elapsed < MAX_ELAPSED,
        "scan of {FILE_COUNT} files took {elapsed:?}, which is over the {MAX_ELAPSED:?} regression ceiling"
    );

    // Rolling baseline: locally we persist the previous measurement
    // under target/ and fail the build if a regression > 50% creeps
    // in. In CI (or anywhere `target/` is empty), there's no baseline
    // yet — we just record one and let it pass. The 50% headroom
    // absorbs noise without missing real slowdowns.
    let elapsed_ms = elapsed.as_millis();
    if let Some(baseline_ms) = read_baseline() {
        let allowed = (baseline_ms * 3).div_ceil(2); // ⌈1.5 × baseline⌉
        let allowed = allowed.max(100); // floor: 100 ms to ignore sub-ms jitter
        assert!(
            elapsed_ms <= allowed,
            "perf regression: scan took {} ms; baseline {} ms (allowed up to {} ms = +50 %). \
             If this is intentional (e.g. you changed the workload), delete {:?} to reset.",
            elapsed_ms,
            baseline_ms,
            allowed,
            baseline_path()
        );
        // Update baseline only on improvement, so a slow run doesn't
        // raise the floor forever.
        if elapsed_ms < baseline_ms {
            write_baseline(elapsed_ms);
        }
    } else {
        write_baseline(elapsed_ms);
    }
}

#[cfg(target_os = "linux")]
#[test]
fn fastwalk_smoke() {
    use std::{
        sync::{
            Arc,
            atomic::{AtomicU64, Ordering},
        },
        time::Instant,
    };

    // Build a tiny fixture: 5 subdirs × 20 files.
    let work = tempfile::tempdir().unwrap();
    for d in 0..5 {
        let sub = work.path().join(format!("sub{d}"));
        std::fs::create_dir_all(&sub).unwrap();
        for f in 0..20 {
            std::fs::write(sub.join(format!("f{f}.bin")), b"hello").unwrap();
        }
    }

    let cnt = Arc::new(AtomicU64::new(0));
    let cnt_c = cnt.clone();
    let started = Instant::now();
    let sink = spacebooster_core::scan_sink::AggSink::new(move |_len: u64| {
        cnt_c.fetch_add(1, Ordering::Relaxed);
    });
    fastwalk::walk(work.path(), &sink, &fastwalk::WalkOptions::default());
    let (size, count, _newest) = sink.finish();
    eprintln!(
        "walker: size={} count={} elapsed={:?} ticks={}",
        size,
        count,
        started.elapsed(),
        cnt.load(Ordering::Relaxed)
    );
    assert_eq!(count, 100);
    assert!(size >= 100 * 5);
}

#[cfg(target_os = "linux")]
#[test]
#[ignore = "ad-hoc perf check; run with `--ignored`"]
fn bigdirs_perf() {
    use std::time::Instant;
    let root = std::path::PathBuf::from("/home/user");
    let started = Instant::now();
    let f = spacebooster_core::big_dirs::find_biggest(&root, 4, 30, true);
    eprintln!("big_dirs: {} folders, took {:?}", f.len(), started.elapsed());
}

#[cfg(target_os = "linux")]
#[test]
#[ignore = "variance test; run with --ignored"]
fn bigdirs_variance() {
    use std::time::Instant;
    let root = std::path::PathBuf::from("/home/user");
    for i in 1..=20 {
        let t = Instant::now();
        let v = spacebooster_core::big_dirs::find_biggest(&root, 4, 30, true);
        let total: u64 = v.iter().map(|f| f.size).sum();
        let max: u64 = v.iter().map(|f| f.size).max().unwrap_or(0);
        eprintln!("run {:2}: top30 sum={} max={} count={} took={:?}", i, total, max, v.len(), t.elapsed());
    }
}
