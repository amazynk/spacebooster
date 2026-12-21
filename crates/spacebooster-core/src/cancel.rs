//! Cooperative cancellation: a global `AtomicBool` flipped by the
//! signal handler, polled by long-running operations.
//!
//! The handler installs once. On first Ctrl-C, `requested()` returns
//! `true` and consumers wind down gracefully:
//!   - walkers stop spawning new tasks (in-flight ones complete)
//!   - the scanner stops between targets
//!   - the cleaner stops between targets
//!   - quarantine session commits *do not* check — they're short and
//!     interrupting mid-`rename` leaves the FS half-changed; a second
//!     Ctrl-C still kills the process via libc's default disposition
//!     (we don't `block_signal`).
//!
//! `reset()` exists for tests and the interactive post-scan loop where
//! a user might want to "stop scanning, but keep the app open."

use std::sync::{
    Once,
    atomic::{AtomicBool, Ordering},
};

static CANCELLED: AtomicBool = AtomicBool::new(false);
static INSTALL: Once = Once::new();

/// Install the SIGINT / SIGTERM handler. Idempotent — safe to call
/// multiple times; only the first call wires up the OS-level handler.
pub fn install_handler() {
    INSTALL.call_once(|| {
        let _ = ctrlc::set_handler(move || {
            CANCELLED.store(true, Ordering::SeqCst);
        });
    });
}

/// `true` once Ctrl-C (or SIGTERM) has been received. Latches — call
/// `reset()` to clear, e.g. between iterations of the post-scan menu.
pub fn requested() -> bool {
    CANCELLED.load(Ordering::Relaxed)
}

/// Clear the cancellation flag. Subsequent `requested()` calls return
/// `false` until the next signal.
pub fn reset() {
    CANCELLED.store(false, Ordering::Relaxed);
}
