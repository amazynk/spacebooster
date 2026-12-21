//! Startup timing: from process launch to the window's first frame, reported on stderr when
//! `SPACEBOOSTER_TIMING=1` (the family's startup target is 200 ms).

use std::{
    cell::Cell,
    rc::Rc,
    sync::{Mutex, OnceLock, PoisonError},
    time::{Duration, Instant},
};

static LAUNCH: OnceLock<Instant> = OnceLock::new();
static FIRST_FRAME: Mutex<Option<Duration>> = Mutex::new(None);

/// Mark the moment the process started; call first thing in `main`.
pub fn launched(at: Instant) {
    let _ = LAUNCH.set(at);
}

fn enabled() -> bool {
    std::env::var_os("SPACEBOOSTER_TIMING").is_some_and(|v| v == "1")
}

/// Log a startup step when timing is on.
pub fn step(name: &str) {
    if enabled()
        && let Some(at) = LAUNCH.get()
    {
        eprintln!("spacebooster timing: {name} at {:.1} ms", at.elapsed().as_secs_f64() * 1000.0);
    }
}

/// Time from launch to the first frame, once there has been one.
pub fn first_frame() -> Option<Duration> {
    *FIRST_FRAME.lock().unwrap_or_else(PoisonError::into_inner)
}

/// Watch `window` for its first frame (and, with timing on, report frames drawn per second
/// while anything is drawn at all: an idle window reports nothing).
pub fn watch(window: &slint::Window) {
    let seen = Rc::new(Cell::new(false));
    let counted = Rc::new(Cell::new((Instant::now(), 0u32)));
    let result = window.set_rendering_notifier(move |state, _| {
        if !matches!(state, slint::RenderingState::AfterRendering) {
            return;
        }
        if !seen.replace(true) {
            let since = LAUNCH.get().map_or(Duration::ZERO, Instant::elapsed);
            *FIRST_FRAME.lock().unwrap_or_else(PoisonError::into_inner) = Some(since);
            step("first frame");
        }
        if enabled() {
            let (from, n) = counted.get();
            if from.elapsed() >= Duration::from_secs(2) {
                eprintln!(
                    "spacebooster timing: {:.1} frames/s",
                    f64::from(n + 1) / from.elapsed().as_secs_f64()
                );
                counted.set((Instant::now(), 0));
            } else {
                counted.set((from, n + 1));
            }
        }
    });
    if result.is_err() {
        // The software renderer reports no frames: count showing the window as the first frame.
        step("window shown (renderer reports no frames)");
    }
}
