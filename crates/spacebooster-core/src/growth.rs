//! Growth analysis over `scan_history`.
//!
//! Per-target time series derived from the `top_targets` blob stored
//! in each `scan_history` row. We compute *bytes-per-day* growth for
//! every target observed in ≥ 2 scans at the chosen root, then rank
//! by absolute growth rate so the user sees what's drifting fastest.
//!
//! Caveats:
//!   - The series is only as good as the catalogue. A target seen in
//!     scan #1 but absent in scan #5 disappears from the growth list;
//!     we don't claim it shrank to zero (it might have been excluded,
//!     or the path stopped existing).
//!   - The "growth rate" is a linear fit between the *earliest* and
//!     *latest* observations. No smoothing — for ad-hoc inspection it's
//!     what users want; for a real time-series analysis they should
//!     export the data and use something better.
//!   - We only look at the last `MAX_HORIZON_DAYS` of history. Anything
//!     older is ignored so a one-year-old spike doesn't dominate the
//!     "growing fastest right now" view.

use std::{
    collections::HashMap,
    path::{Path, PathBuf},
};

use crate::history::{self, HistoryEntry};

const MAX_HORIZON_DAYS: i64 = 60;

#[derive(Debug)]
pub struct GrowthRow {
    pub name: String,
    /// First observed size in the window.
    pub start_bytes: u64,
    /// Last observed size in the window.
    pub end_bytes: u64,
    /// (end - start) / days. Signed — can be negative if the target shrank.
    pub bytes_per_day: f64,
    /// Number of scans contributing.
    pub samples: usize,
    /// Span of the time window, in days, with a 1-day floor so a same-day
    /// shift doesn't divide-by-zero.
    pub span_days: f64,
}

/// Compute growth rates for every target observed in ≥ 2 scans rooted
/// at `root`, restricted to scans within the trailing `MAX_HORIZON_DAYS`
/// window. Sorted by absolute bytes-per-day, descending.
pub fn compute(root: &Path) -> Vec<GrowthRow> {
    let canon: PathBuf = std::fs::canonicalize(root).unwrap_or_else(|_| root.to_path_buf());
    let now = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_or(0, |d| crate::num::u64_to_i64(d.as_secs()));
    let window_start = now - MAX_HORIZON_DAYS * 86_400;

    let entries: Vec<HistoryEntry> = history::load_all()
        .into_iter()
        .filter(|e| {
            let entry_root = std::fs::canonicalize(&e.root).unwrap_or_else(|_| e.root.clone());
            entry_root == canon && e.timestamp >= window_start
        })
        .collect();

    if entries.len() < 2 {
        return Vec::new();
    }

    // name → Vec<(timestamp, size)>
    let mut series: HashMap<String, Vec<(i64, u64)>> = HashMap::new();
    for e in &entries {
        for (name, size) in &e.top_targets {
            series.entry(name.clone()).or_default().push((e.timestamp, *size));
        }
    }

    let mut rows: Vec<GrowthRow> = series
        .into_iter()
        .filter(|(_, points)| points.len() >= 2)
        .map(|(name, mut points)| {
            points.sort_by_key(|p| p.0);
            let first = points.first().copied().unwrap_or((0, 0));
            let last = points.last().copied().unwrap_or((0, 0));
            let span_secs = (last.0 - first.0).max(86_400); // 1-day floor
            let span_days = crate::num::i64_to_f64(span_secs) / 86_400.0;
            let delta = crate::num::u64_to_i64(last.1) - crate::num::u64_to_i64(first.1);
            GrowthRow {
                name,
                start_bytes: first.1,
                end_bytes: last.1,
                bytes_per_day: crate::num::i64_to_f64(delta) / span_days,
                samples: points.len(),
                span_days,
            }
        })
        .collect();

    rows.sort_by(|a, b| {
        b.bytes_per_day.abs().partial_cmp(&a.bytes_per_day.abs()).unwrap_or(std::cmp::Ordering::Equal)
    });
    rows
}
