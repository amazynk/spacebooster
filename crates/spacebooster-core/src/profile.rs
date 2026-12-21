//! Phase-level wall-time profiler, enabled by `SPACEBOOSTER_PROFILE=1`.
//!
//! Off by default — when disabled every `record_*` call is a no-op
//! after an atomic load, so leaving the hooks scattered through hot
//! code is free. When enabled the recorder collects:
//!
//!   - **Phases**: named scan stages (`ssd detect`, `discover`,
//!     `catalogue scan`, `big folders`, …). Each is one entry with
//!     a label and a duration; the start/stop is at the caller.
//!   - **Slow targets**: per-`ScanTarget` wall time the scanner
//!     spends inside `scan_one_target`. Printed sorted-descending
//!     so you can see which 5 targets ate the budget.
//!
//! On scan exit, the front end prints [`Phases::snapshot`]: a compact breakdown with
//! percentages relative to the total, plus the slowest-targets
//! list. The point is to give the user enough detail to tell
//! whether the 50-second scan on their box is the walk itself, a
//! particular target, or post-walk bookkeeping.

use std::{
    sync::{
        Mutex, OnceLock,
        atomic::{AtomicBool, Ordering},
    },
    time::{Duration, Instant},
};

/// Per-process recorder. We keep it in a static `OnceLock` so any
/// module can call `profile::global().record(…)` without threading
/// the recorder through every function signature. Costs nothing
/// when profiling is disabled.
static GLOBAL: OnceLock<Phases> = OnceLock::new();

/// Cached "is profiling on?" check. Read at the top of every
/// `record_*` so the no-op fast path is one atomic load instead of
/// an env-var lookup.
static ENABLED: AtomicBool = AtomicBool::new(false);
static ENABLED_INIT: std::sync::Once = std::sync::Once::new();

fn enabled() -> bool {
    ENABLED_INIT.call_once(|| {
        let on = std::env::var_os("SPACEBOOSTER_PROFILE").is_some_and(|v| v != "0" && !v.is_empty());
        ENABLED.store(on, Ordering::Relaxed);
    });
    ENABLED.load(Ordering::Relaxed)
}

/// Public entry point: returns the process-wide recorder. Lazily
/// initialised on first call.
pub fn global() -> &'static Phases {
    GLOBAL.get_or_init(Phases::new)
}

#[derive(Debug)]
pub struct Phases {
    started: Instant,
    entries: Mutex<Vec<(String, Duration)>>,
    per_target: Mutex<Vec<(String, Duration)>>,
}

impl Phases {
    pub fn new() -> Self {
        Self { started: Instant::now(), entries: Mutex::new(Vec::new()), per_target: Mutex::new(Vec::new()) }
    }

    /// Record a named phase + its duration. Cheap no-op when off.
    pub fn record(&self, label: impl Into<String>, dur: Duration) {
        if !enabled() {
            return;
        }
        if let Ok(mut p) = self.entries.lock() {
            p.push((label.into(), dur));
        }
    }

    /// Record a per-target sizing duration. Same no-op rule.
    pub fn record_target(&self, name: impl Into<String>, dur: Duration) {
        if !enabled() {
            return;
        }
        if let Ok(mut p) = self.per_target.lock() {
            p.push((name.into(), dur));
        }
    }

    /// Everything recorded so far, for the front end to print once at
    /// the end of a scan. `None` when profiling is off.
    pub fn snapshot(&self) -> Option<Snapshot> {
        if !enabled() {
            return None;
        }
        let total = self.started.elapsed();
        let phases = self.entries.lock().map_or_default(|p| p.clone());
        let mut targets = self.per_target.lock().map_or_default(|p| p.clone());
        targets.sort_by_key(|t| std::cmp::Reverse(t.1));
        Some(Snapshot { total, phases, targets })
    }
}

/// What [`Phases::snapshot`] returns.
#[derive(Debug, Clone)]
pub struct Snapshot {
    /// Time since the recorder was created.
    pub total: Duration,
    /// Named phases in the order they were recorded.
    pub phases: Vec<(String, Duration)>,
    /// Per-target wall time, slowest first.
    pub targets: Vec<(String, Duration)>,
}

impl Default for Phases {
    fn default() -> Self {
        Self::new()
    }
}
