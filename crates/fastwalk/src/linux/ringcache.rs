//! Thread-local cache of one `StatBatcher` per worker thread.
//!
//! Each `StatBatcher` consumes locked memory for its submission and
//! completion rings (counted against `RLIMIT_MEMLOCK`). On a wide
//! parallel walk we used to construct *thousands* of rings — one
//! per partition × walker invocation — and eventually trip ENOMEM
//! from `io_uring_setup`. Caching one ring per rayon worker thread
//! pins the working set to roughly `num_cpus` rings for the entire
//! process lifetime.

use std::cell::RefCell;

use super::iouring::StatBatcher;

thread_local! {
    static THREAD_BATCHER: RefCell<Option<StatBatcher>> = const { RefCell::new(None) };
}

/// Run `body` with a thread-local [`StatBatcher`]. The ring is
/// created lazily on first use per thread; once constructed it lives
/// until the thread exits.
///
/// Returns `None` if the kernel rejected `io_uring_setup` on this
/// thread (typically a containerised build with no io_uring access).
pub(super) fn with_thread_batcher<R>(
    queue_depth: u32,
    body: impl FnOnce(&mut StatBatcher) -> R,
) -> Option<R> {
    THREAD_BATCHER.with(|cell| {
        let mut slot = cell.borrow_mut();
        // A ring that failed mid-batch is never reused (its buffers were
        // retired, see `StatBatcher::is_broken`); open a fresh one.
        if slot.as_ref().is_some_and(StatBatcher::is_broken) {
            *slot = None;
        }
        let batcher = match &mut *slot {
            Some(b) => b,
            empty @ None => empty.insert(StatBatcher::new(queue_depth).ok()?),
        };
        Some(body(batcher))
    })
}
