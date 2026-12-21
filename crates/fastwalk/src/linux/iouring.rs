//! io_uring batched `statx(2)` engine.
//!
//! Constructing a [`StatBatcher`] costs one `io_uring_setup` syscall,
//! so callers should keep one per thread for as long as they're
//! scanning (see [`super::ringcache`]). Once constructed, each call
//! to [`StatBatcher::statx_at_mixed`] submits up to `queue_depth`
//! `statx` ops in a single batch and reaps the completions in one
//! more syscall.
//!
//! We pass `AT_STATX_DONT_SYNC | AT_SYMLINK_NOFOLLOW` and request
//! `STATX_BLOCKS | STATX_SIZE | STATX_MTIME | STATX_ATIME`. The block
//! count gives us the honest on-disk size for sparse files, the size
//! their logical length, and the timestamps satisfy the walker's
//! [`FileMeta`](crate::FileMeta) contract.
//!
//! ## Why a single buffer for names
//!
//! Submitting `N` ops with `N` separately-allocated `CString` paths
//! produces `N` heap allocations per batch. A 1.5 M-file scan would
//! pay that many allocations on top of the actual io_uring work. We
//! hold one growable `Vec<u8>` and emit names back-to-back with NUL
//! terminators, then pass pointers into it. The names buffer's
//! capacity is preserved across batches.

use std::{
    io,
    os::fd::{AsFd, AsRawFd, BorrowedFd},
    sync::Mutex,
};

use io_uring::{IoUring, opcode, types};

/// Result for a single statx — what consumers actually need.
#[derive(Debug, Clone, Copy, Default)]
pub(super) struct StatResult {
    /// Real disk bytes used (`st_blocks * 512`). Honest for sparse
    /// files.
    pub size: u64,
    /// Logical length in bytes (`stx_size`).
    pub len: u64,
    /// Last modification time (seconds since epoch). `0` if
    /// unavailable.
    pub mtime: u64,
    /// Last access time (seconds since epoch). `0` if unavailable.
    pub atime: u64,
    /// `true` for regular files.
    pub is_file: bool,
    /// Number of hardlinks to this inode. `1` means a unique file;
    /// `> 1` means consumers should dedupe by `(dev, inode)` before
    /// summing `size` — otherwise hardlinked files (Docker layers,
    /// rsnapshot/borg backups, pnpm stores) get counted N times.
    pub nlink: u64,
    /// Inode number. Pairs with `dev` to identify a unique file. `0`
    /// when the platform didn't return it.
    pub inode: u64,
    /// Device id (major << 32 | minor). Required to disambiguate
    /// inode numbers across mounts. `0` when unavailable.
    pub dev: u64,
}

/// Reusable batched statx engine.
pub(super) struct StatBatcher {
    ring: IoUring,
    queue_depth: u32,
    /// Single byte buffer holding every NUL-terminated path of the
    /// current batch back to back. Re-used across batches.
    name_buf: Vec<u8>,
    /// Start offset of each entry's name inside `name_buf`.
    name_offsets: Vec<usize>,
    /// One `statx` output slot per entry. Cleared and resized per
    /// batch but preserves its capacity.
    statx_bufs: Vec<libc::statx>,
    /// Set when `io_uring_enter` failed for good while statx ops were
    /// still in flight. The kernel may yet write to the buffers those ops
    /// point at, so they have been handed to [`retire`] and this batcher
    /// never submits again (see [`Self::is_broken`]).
    broken: bool,
}

/// Buffers that in-flight io_uring ops may still write to after the ring
/// failed. Kept alive for the rest of the process instead of being freed
/// under the kernel. Only reached after an unrecoverable `io_uring_enter`
/// error, which a working kernel doesn't produce.
static RETIRED: Mutex<Vec<(Vec<u8>, Vec<libc::statx>)>> = Mutex::new(Vec::new());

fn retire(names: Vec<u8>, bufs: Vec<libc::statx>) {
    RETIRED.lock().unwrap_or_else(std::sync::PoisonError::into_inner).push((names, bufs));
}

/// How often a transient `io_uring_enter` error (`EAGAIN`, `EBUSY`) is
/// retried before the batch is given up. `EINTR` is always retried: the
/// ops were submitted, only the wait was interrupted.
const TRANSIENT_RETRIES: u32 = 1000;

// Manual `Debug` is required because `IoUring` does not implement it.
// We surface the user-visible state (depth + buffer sizes) and elide
// the ring handle itself.
impl std::fmt::Debug for StatBatcher {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("StatBatcher")
            .field("queue_depth", &self.queue_depth)
            .field("name_buf_len", &self.name_buf.len())
            .field("statx_bufs_len", &self.statx_bufs.len())
            .field("broken", &self.broken)
            .finish_non_exhaustive()
    }
}

impl StatBatcher {
    /// Open a ring with the given queue depth. The value is clamped
    /// to `[8, 1024]` and rounded up to the next power of two; `256`
    /// is a good default.
    pub(super) fn new(queue_depth: u32) -> io::Result<Self> {
        let depth = queue_depth.clamp(8, 1024).next_power_of_two();
        let ring = IoUring::new(depth)?;
        Ok(Self {
            ring,
            queue_depth: depth,
            name_buf: Vec::with_capacity(64 * 1024),
            name_offsets: Vec::with_capacity(depth as usize),
            statx_bufs: Vec::with_capacity(depth as usize),
            broken: false,
        })
    }

    /// `true` once the ring failed with ops in flight. A broken batcher
    /// returns `None` for every entry; callers should make a new one.
    pub(super) const fn is_broken(&self) -> bool {
        self.broken
    }

    /// statx every entry in `entries`, where each entry is a
    /// `(dirfd, basename)` pair. Each `dirfd` is borrowed, so it stays
    /// open for the duration of this call. Returns a same-length vector
    /// of `Option<StatResult>` — `None` for any entry whose CQE returned
    /// an error.
    ///
    /// This is the hot path the walker uses to fan many directories'
    /// files into one io_uring batch.
    ///
    /// Every op this call submits has completed by the time it returns
    /// (the kernel is done with `name_buf` and `statx_bufs`), except
    /// after an unrecoverable ring error, when the buffers are retired
    /// instead and the batcher is marked broken.
    pub(super) fn statx_at_mixed(&mut self, entries: &[(BorrowedFd<'_>, &[u8])]) -> Vec<Option<StatResult>> {
        let n = entries.len();
        let mut results: Vec<Option<StatResult>> = vec![None; n];
        if n == 0 || self.broken {
            return results;
        }

        // Pack all names into `name_buf` and record their offsets.
        self.name_buf.clear();
        self.name_offsets.clear();
        self.name_offsets.reserve(n);
        for (_, name) in entries {
            self.name_offsets.push(self.name_buf.len());
            self.name_buf.extend_from_slice(name);
            self.name_buf.push(0);
        }
        self.statx_bufs.clear();
        self.statx_bufs.resize_with(n, zeroed_statx);

        let depth = self.queue_depth as usize;
        let mut submitted = 0usize;
        let mut completed = 0usize;

        while completed < n {
            // Fill the SQ up to `depth` in-flight ops.
            let in_flight = submitted - completed;
            let space = depth.saturating_sub(in_flight).min(n - submitted);
            for _ in 0..space {
                let idx = submitted;
                if !self.push_statx(entries[idx].0, idx) {
                    break;
                }
                submitted += 1;
            }
            if submitted == completed {
                // Nothing in flight and nothing could be queued (the SQ is
                // sized to `depth`, so this doesn't happen); waiting would
                // block forever.
                return results;
            }

            // Drive the kernel. Wait for at least one completion so
            // we never spin in user space.
            if let Err(e) = self.submit_and_wait(1) {
                // The walker treats each `None` as an entry we couldn't
                // stat. Ops already handed to the kernel may still write
                // to our buffers: keep those alive and stop using this ring.
                self.retire_buffers(&e);
                return results;
            }

            let mut cq = self.ring.completion();
            cq.sync();
            for cqe in &mut cq {
                let idx = cqe.user_data() as usize;
                if idx >= n {
                    completed += 1;
                    continue;
                }
                if cqe.result() >= 0 {
                    let st = &self.statx_bufs[idx];
                    let mode = u32::from(st.stx_mode);
                    let is_file = (mode & libc::S_IFMT) == libc::S_IFREG;
                    // The same number `stat` gives as `st_dev`, so a consumer can
                    // compare it with `std`'s `MetadataExt::dev`.
                    let dev = libc::makedev(st.stx_dev_major, st.stx_dev_minor);
                    results[idx] = Some(StatResult {
                        size: st.stx_blocks * 512,
                        len: st.stx_size,
                        mtime: st.stx_mtime.tv_sec.max(0) as u64,
                        atime: st.stx_atime.tv_sec.max(0) as u64,
                        is_file,
                        nlink: u64::from(st.stx_nlink),
                        inode: st.stx_ino,
                        dev,
                    });
                }
                completed += 1;
            }
        }

        results
    }

    /// Queue a `statx(dirfd, name_buf[name_offsets[idx]..], ...)` into
    /// `statx_bufs[idx]`. Returns `false` if the submission queue is full.
    #[allow(unsafe_code)]
    fn push_statx(&mut self, dirfd: BorrowedFd<'_>, idx: usize) -> bool {
        // In bounds: `name_offsets[idx]` was recorded while filling
        // `name_buf` for this batch, and that name ends in a NUL.
        let name_ptr = self.name_buf[self.name_offsets[idx]..].as_ptr().cast::<libc::c_char>();
        let buf_ptr = std::ptr::from_mut::<libc::statx>(&mut self.statx_bufs[idx]).cast();

        let sqe = opcode::Statx::new(types::Fd(dirfd.as_raw_fd()), name_ptr, buf_ptr)
            .flags(libc::AT_STATX_DONT_SYNC | libc::AT_SYMLINK_NOFOLLOW)
            // STATX_NLINK / STATX_INO let consumers dedupe
            // hardlinks; the cost is negligible (same syscall,
            // same kernel-side stat lookup, a few extra bytes
            // in the response).
            .mask(
                libc::STATX_BLOCKS
                    | libc::STATX_SIZE
                    | libc::STATX_MTIME
                    | libc::STATX_ATIME
                    | libc::STATX_NLINK
                    | libc::STATX_INO,
            )
            .build()
            .user_data(idx as u64);

        // SAFETY: `push` requires every buffer the SQE points at to stay
        // valid until its completion has been reaped. `name_ptr` points at
        // a NUL-terminated name inside `self.name_buf` and `buf_ptr` at
        // `self.statx_bufs[idx]`, a `libc::statx` the kernel may fill in
        // whole. Neither Vec is touched (cleared, resized, dropped) until
        // `statx_at_mixed` has reaped every op it submitted, and if the
        // ring fails before that, both Vecs are moved into `RETIRED`
        // (never freed) and the batcher refuses further work. `dirfd` is
        // borrowed by the caller for the whole `statx_at_mixed` call,
        // which outlives every op. `user_data` is the index, so each
        // completion is matched to its own slot.
        unsafe { self.ring.submission().push(&sqe).is_ok() }
    }

    /// `io_uring_enter` with retries for errors after which the ops are
    /// still in the kernel's hands and the wait can simply resume.
    fn submit_and_wait(&self, want: usize) -> io::Result<()> {
        let mut transient = 0;
        loop {
            match self.ring.submit_and_wait(want) {
                Ok(_) => return Ok(()),
                Err(e) if e.raw_os_error() == Some(libc::EINTR) => {}
                Err(e)
                    if matches!(e.raw_os_error(), Some(libc::EAGAIN | libc::EBUSY))
                        && transient < TRANSIENT_RETRIES =>
                {
                    transient += 1;
                    std::thread::yield_now();
                }
                Err(e) => return Err(e),
            }
        }
    }

    /// See [`Self::broken`].
    fn retire_buffers(&mut self, _cause: &io::Error) {
        self.broken = true;
        retire(std::mem::take(&mut self.name_buf), std::mem::take(&mut self.statx_bufs));
    }
}

/// An all-zero `statx`, the state the kernel fills in.
#[allow(unsafe_code)]
const fn zeroed_statx() -> libc::statx {
    // SAFETY: `libc::statx` is a `#[repr(C)]` struct of integer fields
    // and integer arrays (including the nested `statx_timestamp`s and
    // reserved padding), for which all-zero bits is a valid value.
    unsafe { std::mem::zeroed() }
}

/// Cheap probe: does this kernel actually support io_uring + statx?
/// Some CI containers and older WSL builds say "yes" until we try,
/// then refuse the statx op. We attempt one statx on `/` and confirm
/// it works.
#[must_use]
pub(super) fn supported() -> bool {
    let Ok(mut b) = StatBatcher::new(8) else {
        return false;
    };
    // `/` is absolute, so the directory fd is ignored by statx; any open
    // fd will do. (`AT_FDCWD` isn't an fd that `BorrowedFd` can hold.)
    let Ok(root) = std::fs::File::open("/") else {
        return false;
    };
    let r = b.statx_at_mixed(&[(root.as_fd(), b"/")]);
    r.first().is_some_and(Option::is_some)
}
