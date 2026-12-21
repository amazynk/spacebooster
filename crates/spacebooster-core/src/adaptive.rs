//! Types shared by the scanner and its front ends: the per-category
//! progress bar and the autotuner's log.
//!
//! The adaptive worker pool that used to live here (start with one worker,
//! add workers while throughput climbs, back off one when it plateaus) was
//! superseded by fastwalk's own parallelism and had no callers left; it was
//! removed in milestone 0. [`AutotuneLog`] stays because `scanner::scan`
//! still returns an (always `None`) autotune slot that the command line
//! prints when present.

use std::sync::atomic::AtomicU64;

use indicatif::ProgressBar;

/// Per-window stats captured by the monitor — useful for a post-scan report.
#[derive(Debug, Clone)]
pub struct AutotuneLog {
    pub steps: Vec<AutotuneStep>,
    pub final_workers: usize,
    pub cap: usize,
}

#[derive(Debug, Clone, Copy)]
pub struct AutotuneStep {
    pub workers: usize,
    pub window_bytes: u64,
    pub elapsed_ms: u64,
}

/// One per-category progress bar plus its running byte tally.
#[derive(Debug)]
pub struct CategoryBar {
    pub bar: ProgressBar,
    pub bytes: AtomicU64,
}
