//! `fastwalk::WalkSink` implementations used by `scanner` and `big_dirs`.
//!
//! Two shapes:
//!
//! * [`AggSink`] — flat aggregation: total size, total count, newest
//!   mtime/atime. Used by `scanner::scan_one_target`, which only
//!   needs the per-target totals.
//!
//! * [`PerDirSink`] — per-directory totals plus a tree of ids so
//!   that, after the walk, we can materialise `HashMap<PathBuf,
//!   (size, count)>` for every visited directory. Used by
//!   `big_dirs::find_biggest`. To keep contention low, we accumulate
//!   into a thread-local `LocalAgg` during the same worker's
//!   `on_file` sequence and flush once at `on_dir_exit` — same
//!   lock-once-per-dir shape the previous in-tree walker had.
//!
//! Both sinks consult [`crate::cancel`] for cooperative Ctrl-C and
//! route errors through [`crate::walk_stats`] so the existing
//! end-of-scan advisory keeps working.

use std::{
    collections::{HashMap, HashSet},
    path::PathBuf,
    sync::{
        Mutex,
        atomic::{AtomicU64, Ordering},
    },
    time::{Duration, Instant},
};

use fastwalk::{DirAction, FileMeta, WalkError, WalkSink};

/// Dedupe key for hardlinked files. `(dev, inode)` uniquely names a
/// file on Unix; on Windows / macOS the walker leaves both fields
/// zero, so a tuple of `(0, 0)` collapses to a "skip dedupe" sentinel.
type FileId = (u64, u64);

/// Should the walker's emitted `meta` participate in hardlink dedupe?
/// Returns `Some((dev, inode))` when nlink > 1 AND the platform gave
/// us a non-zero inode; `None` when we should count the file normally.
fn dedupe_key(meta: &FileMeta) -> Option<FileId> {
    if meta.nlink > 1 && meta.inode != 0 { Some((meta.dev, meta.inode)) } else { None }
}

/// Append raw kernel-name bytes to a `PathBuf`. On Unix the bytes
/// are arbitrary (any non-NUL byte is valid in a filename), so we
/// reconstitute the `OsStr` via `OsStrExt`. On Windows the fastwalk
/// walker has already converted the underlying UTF-16 to UTF-8
/// (lossy), so the bytes here are guaranteed-valid UTF-8 and we
/// can push them as a `&str`. Other platforms fall back to a
/// best-effort lossy decode.
#[cfg(unix)]
fn push_kernel_name(p: &mut PathBuf, name: &[u8]) {
    use std::os::unix::ffi::OsStrExt;
    p.push(std::ffi::OsStr::from_bytes(name));
}

#[cfg(windows)]
fn push_kernel_name(p: &mut PathBuf, name: &[u8]) {
    // fastwalk's Windows walker normalises UTF-16 → UTF-8 (lossy)
    // before handing bytes to the sink, so this is always valid
    // UTF-8 in practice. Empty fallback keeps reconstruction
    // monotonic if something upstream did surface raw non-UTF-8.
    let s = std::str::from_utf8(name).unwrap_or("");
    p.push(s);
}

#[cfg(not(any(unix, windows)))]
fn push_kernel_name(p: &mut PathBuf, name: &[u8]) {
    let s = String::from_utf8_lossy(name);
    p.push(s.as_ref());
}

/// Reconstruct a `DirInfo`'s absolute path against the dense view
/// returned by [`PerDirSink::into_id_view`]. Walks the `parent`
/// chain until the root. O(depth) per call — only used for the
/// final top-N output and the slow-dir summary, never in a hot
/// loop.
pub fn reconstruct_path(infos: &[Option<DirInfo>], id: u64, root: &std::path::Path) -> Option<PathBuf> {
    let mut names: Vec<&[u8]> = Vec::with_capacity(8);
    let mut cur = id;
    loop {
        let slot = infos.get(usize::try_from(cur).unwrap_or(usize::MAX))?.as_ref()?;
        if cur == 0 {
            break;
        }
        names.push(&slot.name);
        if slot.parent == cur {
            break;
        }
        cur = slot.parent;
    }
    let mut p = root.to_path_buf();
    for name in names.iter().rev() {
        push_kernel_name(&mut p, name);
    }
    Some(p)
}

/// Reconstruct via the `HashMap` view that exists *during* the
/// walk (before `into_id_view` consumes the sink). Only used by
/// the slow-dir reporter thread.
fn reconstruct_via_hashmap(
    root: &std::path::Path,
    cache: &HashMap<u64, DirInfo>,
    id: u64,
) -> Option<PathBuf> {
    let mut names: Vec<Vec<u8>> = Vec::with_capacity(8);
    let mut cur = id;
    while cur != 0 {
        let info = cache.get(&cur)?;
        names.push(info.name.clone());
        if info.parent == cur {
            break;
        }
        cur = info.parent;
    }
    let mut p = root.to_path_buf();
    for name in names.iter().rev() {
        push_kernel_name(&mut p, name);
    }
    Some(p)
}

// ---------------------------------------------------------------------
// AggSink — flat aggregation used by the catalogue scanner.
// ---------------------------------------------------------------------

/// Aggregating sink: total bytes + file count + newest timestamp.
///
/// `tick` is invoked once per file with that file's size; callers
/// drive their progress bar from inside the closure.
pub struct AggSink<F>
where
    F: Fn(u64) + Send + Sync,
{
    size: AtomicU64,
    count: AtomicU64,
    newest: AtomicU64,
    /// Hardlink dedupe set, shared across the walker's worker
    /// threads. Files with `nlink > 1` count their `size` toward
    /// `self.size` only on their first observation; later sightings
    /// still bump `count` (so file-count statistics aren't lossy)
    /// and still fire `tick` for progress feedback, but their bytes
    /// don't compound. Without this, hardlinked trees (Docker overlay
    /// layers, rsnapshot backups, pnpm stores) inflate the reported
    /// reclaimable by Nx — the deletion side only frees the actual
    /// blocks once, so the numbers diverged from `df`.
    seen_inodes: Mutex<HashSet<FileId>>,
    /// Per-instance cancel flag. The global `cancel::requested()`
    /// is honored too, but callers that need their own deadline
    /// (e.g. `biggest_children`'s per-child budget) can install an
    /// `AtomicBool` here and flip it from a watchdog thread to
    /// short-circuit the walk without affecting Ctrl-C semantics.
    extra_cancel: Option<std::sync::Arc<std::sync::atomic::AtomicBool>>,
    tick: F,
}

impl<F: Fn(u64) + Send + Sync> std::fmt::Debug for AggSink<F> {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("AggSink")
            .field("size", &self.size)
            .field("count", &self.count)
            .field("newest", &self.newest)
            .finish_non_exhaustive()
    }
}

impl<F: Fn(u64) + Send + Sync> AggSink<F> {
    /// Construct a fresh sink. `tick` is called per file with the
    /// file's size; it must be `Send + Sync` because the walker
    /// invokes the sink from rayon workers.
    pub fn new(tick: F) -> Self {
        Self {
            size: AtomicU64::new(0),
            count: AtomicU64::new(0),
            newest: AtomicU64::new(0),
            seen_inodes: Mutex::new(HashSet::new()),
            extra_cancel: None,
            tick,
        }
    }

    /// Builder that adds a per-instance cancel flag. The walker's
    /// `cancelled()` returns `true` when *either* this flag or the
    /// global Ctrl-C flag is set.
    #[must_use]
    pub fn with_extra_cancel(mut self, flag: std::sync::Arc<std::sync::atomic::AtomicBool>) -> Self {
        self.extra_cancel = Some(flag);
        self
    }

    /// Consume the sink and return `(size, count, newest)`.
    pub fn finish(self) -> (u64, u64, u64) {
        (self.size.into_inner(), self.count.into_inner(), self.newest.into_inner())
    }
}

impl<F: Fn(u64) + Send + Sync> WalkSink for AggSink<F> {
    fn on_dir_enter(&self, _id: u64, _parent: u64, _name: &[u8]) -> DirAction {
        DirAction::Recurse
    }

    fn on_file(&self, _parent: u64, _name: &[u8], meta: FileMeta) {
        // Hardlink dedupe: only the first sighting of an inode
        // contributes its bytes to the reclaimable total. Subsequent
        // sightings still increment the file count and call `tick`
        // (so the progress bar advances normally), but their `size`
        // is dropped. The lock is taken only on `nlink > 1` files —
        // the common case (`nlink == 1`) bypasses it entirely.
        let counts_size = match dedupe_key(&meta) {
            Some(key) => {
                self.seen_inodes.lock().unwrap_or_else(std::sync::PoisonError::into_inner).insert(key)
            }
            None => true,
        };
        let counted_size = if counts_size { meta.size } else { 0 };
        if counts_size {
            self.size.fetch_add(meta.size, Ordering::Relaxed);
        }
        self.count.fetch_add(1, Ordering::Relaxed);
        let entry_newest = meta.mtime.max(meta.atime);
        let mut cur = self.newest.load(Ordering::Relaxed);
        while entry_newest > cur {
            match self.newest.compare_exchange_weak(cur, entry_newest, Ordering::Relaxed, Ordering::Relaxed) {
                Ok(_) => break,
                Err(actual) => cur = actual,
            }
        }
        // Tick the dedup'd size so the global progress total stays
        // consistent with the final target.size (otherwise a tree
        // full of hardlinks would show progress > the eventual sum).
        (self.tick)(counted_size);
    }

    fn on_error(&self, err: WalkError) {
        report_error(&err);
    }

    fn cancelled(&self) -> bool {
        if crate::cancel::requested() {
            return true;
        }
        if let Some(flag) = &self.extra_cancel
            && flag.load(std::sync::atomic::Ordering::Relaxed)
        {
            return true;
        }
        false
    }
}

// ---------------------------------------------------------------------
// PerDirSink — per-directory totals plus a tree for path
// reconstruction. Backs `big_dirs::find_biggest`.
// ---------------------------------------------------------------------

/// Number of mutex-protected shards used by [`PerDirSink`]. With
/// 16-thread parallel walks, 64 shards reduces lock contention to
/// effectively nothing: each shard sees ~`dirs / 64` writes over
/// the whole walk, and the hash distribution is uniform because
/// `dir_ids` are assigned monotonically.
const SHARDS: usize = 64;
const SHARD_MASK: u64 = (SHARDS as u64) - 1;

/// Per-directory aggregating sink.
///
/// `skip_names` is an exact-leaf-name match: any directory whose
/// final path component is in this list is reported via
/// [`on_dir_enter`] with [`DirAction::Skip`] and not recursed into.
///
/// Per-directory aggregates are sharded across [`SHARDS`]
/// mutex-protected `HashMap<u64, AggRecord>`s keyed on `dir_id`.
/// Each `on_file` takes its dir's shard lock briefly and updates
/// the entry directly — no thread-local accumulation. The earlier
/// thread-local design was faster on sequential walks but unsafe
/// when multiple workers report files for the same `dir_id`
/// concurrently (the intra-directory parallelism in the Linux
/// walker), since stragglers in other threads' thread-locals
/// would be lost — and could leak across consecutive walks via
/// rayon's persistent worker threads, corrupting the next walk's
/// dense view. Locking per file costs ~30 ns uncontended; with
/// 64 shards, contention even on a wide-dir parallel split stays
/// negligible.
pub struct PerDirSink<F>
where
    F: Fn(u64) + Send + Sync,
{
    root: PathBuf,
    skip_names: Vec<Vec<u8>>,
    agg_shards: [Mutex<HashMap<u64, AggRecord>>; SHARDS],
    /// Highest `dir_id` we've assigned so far, lock-free. Lets
    /// `into_id_view` size its dense vectors in O(1) instead of
    /// having to scan `path_cache.keys().max()`.
    max_id: AtomicU64,
    /// Per-walk inode dedupe set. Same role as the one on `AggSink`
    /// — for files with `nlink > 1` we count their `size` toward the
    /// directory aggregate only on first sighting so the per-dir
    /// totals reflect actual disk usage, not inflated logical sums.
    /// Shared across worker threads; one shared `HashSet` is fine
    /// because we touch it only on hardlinked files.
    seen_inodes: Mutex<HashSet<FileId>>,
    /// Live `dir_id` → `DirInfo` (path + parent `dir_id` + depth from
    /// root) populated incrementally at each `on_dir_enter`. Three
    /// consumers:
    ///   1. `active_oldest_path` surfaces the slow-dir hint to the
    ///      progress bar.
    ///   2. `into_id_view` hands the whole map to `big_dirs` so it
    ///      can roll subtree totals up the tree in `dir_id` space
    ///      without rebuilding `PathBuf` keys or sorting by
    ///      component-count.
    ///   3. Each `on_dir_enter` reads its parent's entry to derive
    ///      its own path / depth.
    path_cache: Mutex<HashMap<u64, DirInfo>>,
    /// `dir_id → started_at` for every directory currently in
    /// flight. The bar uses the *oldest* entry as its "currently
    /// scanning" hint — that's almost always the slow one, since
    /// fast dirs come and go below the bar's 80 ms repaint interval.
    /// Paths are reconstructed lazily in `active_oldest_path` via
    /// the parent chain in `path_cache`.
    active: Mutex<HashMap<u64, Instant>>,
    /// `(dir_id, wall_time)` rolled up on each `on_dir_exit`. After
    /// the walk completes the consumer (`big_dirs::find_biggest`)
    /// reads it back via [`take_durations`] and reconstructs paths
    /// from the dense view returned by [`into_id_view`].
    durations: Mutex<Vec<(u64, Duration)>>,
    tick: F,
}

/// Public view of a directory entry: parent `dir_id`, the leaf name
/// (bytes, as the kernel returned them), and depth from the scan
/// root. We deliberately don't store an eager `PathBuf` — building
/// one at every `on_dir_enter` cost three allocations per directory
/// (parent clone + join + active clone) which added up to millions
/// during a deep walk. Paths are reconstructed lazily via
/// [`DirInfo::reconstruct`] when the slow-dir reporter polls or
/// when the final top-N is emitted; both call sites need a path at
/// most a few hundred times per scan.
#[derive(Debug, Clone)]
pub struct DirInfo {
    /// Leaf name as kernel bytes (`Vec<u8>` on Unix). Empty for the
    /// scan root, which is reconstructed from `root` instead.
    pub name: Vec<u8>,
    pub parent: u64,
    /// Component count from the filesystem root. Consumers compute
    /// *relative* depth as `info.depth - root_depth`.
    pub depth: usize,
}

#[derive(Debug, Clone, Copy)]
struct AggRecord {
    size: u64,
    count: u64,
}

impl<F: Fn(u64) + Send + Sync> std::fmt::Debug for PerDirSink<F> {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("PerDirSink")
            .field("root", &self.root)
            .field("max_id", &self.max_id)
            .finish_non_exhaustive()
    }
}

impl<F: Fn(u64) + Send + Sync> PerDirSink<F> {
    /// Construct a per-directory sink. `skip_names` is the list of
    /// leaf names (e.g. `node_modules`, `.git`) whose subtrees are
    /// skipped entirely.
    pub fn new(root: PathBuf, skip_names: &[&str], tick: F) -> Self {
        let skip_names = skip_names.iter().map(|s| s.as_bytes().to_vec()).collect();
        let agg_shards: [Mutex<HashMap<u64, AggRecord>>; SHARDS] =
            core::array::from_fn(|_| Mutex::new(HashMap::with_capacity(128)));
        // Pre-populate the path cache with the root so children can
        // resolve their parent's depth on the first `on_dir_enter`
        // without any special-case. Root carries an empty `name`
        // because reconstruction always starts from `self.root`.
        let root_depth = root.components().count();
        let mut initial: HashMap<u64, DirInfo> = HashMap::new();
        initial.insert(0, DirInfo { name: Vec::new(), parent: 0, depth: root_depth });
        Self {
            root,
            skip_names,
            agg_shards,
            seen_inodes: Mutex::new(HashSet::new()),
            path_cache: Mutex::new(initial),
            active: Mutex::new(HashMap::new()),
            durations: Mutex::new(Vec::new()),
            max_id: AtomicU64::new(0),
            tick,
        }
    }

    /// Path of the currently-running directory that's been active
    /// the longest, plus how long it's been running. Used by the
    /// `big_dirs` reporter thread to surface the bottleneck.
    ///
    /// Reconstructs the path lazily by walking the parent chain in
    /// `path_cache` — we no longer store eager `PathBuf`s on
    /// `on_dir_enter`. With the reporter polling every 50–200 ms,
    /// reconstruction cost is negligible.
    ///
    /// Returns `None` when the walker has finished (no in-flight
    /// directories).
    pub fn active_oldest_path(&self) -> Option<(PathBuf, Duration)> {
        let (oldest_id, started) = {
            let active = self.active.lock().ok()?;
            let (&id, &t) = active.iter().min_by_key(|&(_, &t)| t)?;
            (id, t)
        };
        let cache = self.path_cache.lock().ok()?;
        let path = reconstruct_via_hashmap(&self.root, &cache, oldest_id)?;
        Some((path, started.elapsed()))
    }

    /// Move the per-directory wall-time list (keyed by `dir_id`) out
    /// of the sink. The consumer pairs each id with the path from
    /// the dense view returned by [`into_id_view`] — that way we
    /// never built `PathBuf`s in `on_dir_exit` either.
    pub fn take_durations(&self) -> Vec<(u64, Duration)> {
        self.durations.lock().map_or_default(|mut v| std::mem::take(&mut *v))
    }

    /// Consume the sink and return a *dense* view keyed by `dir_id`:
    /// * `aggs[id] = (direct_size, file_count)` — zero for ids that
    ///   were skipped or never had files.
    /// * `infos[id] = Some(DirInfo)` for every entered directory,
    ///   `None` for ids the walker assigned but later skipped (e.g.
    ///   names in `skip_names`).
    ///
    /// Both vectors are sized to `max_dir_id + 1`. The walker assigns
    /// ids monotonically via `fetch_add`, so the vectors are dense
    /// enough that lookups by `id as usize` are direct array
    /// indexing — orders of magnitude faster than `HashMap<u64, …>`
    /// when the consumer (`big_dirs`) has to do hundreds of thousands
    /// of lookups during subtree-size rollup.
    pub fn into_id_view(self) -> (Vec<(u64, u64)>, Vec<Option<DirInfo>>) {
        let path_cache = self.path_cache.into_inner().unwrap_or_else(std::sync::PoisonError::into_inner);
        // Drain every shard's `HashMap<u64, AggRecord>` into a
        // flat (dir_id, size, count) iterator. Each shard has
        // already deduped by dir_id (each on_file took the lock
        // and incremented the entry in place), so the only
        // remaining step is to fold them into the dense vector.
        let drained: Vec<(u64, AggRecord)> = self
            .agg_shards
            .into_iter()
            .flat_map(|m| m.into_inner().unwrap_or_else(std::sync::PoisonError::into_inner).into_iter())
            .collect();
        // Highest id we've ever assigned, tracked lock-free in
        // `on_dir_enter`. Beats scanning `path_cache.keys().max()`
        // (which was O(N) HashMap iteration) — by the time we get
        // here the consumer is single-threaded, so a Relaxed load
        // is correct.
        let n = usize::try_from(self.max_id.load(Ordering::Relaxed)).unwrap_or(usize::MAX) + 1;

        let mut infos: Vec<Option<DirInfo>> = Vec::with_capacity(n);
        infos.resize_with(n, || None);
        for (id, info) in path_cache {
            // Defensive: if for any reason a stray id is larger
            // than max_id (shouldn't happen — max_id is updated
            // before path_cache insert in on_dir_enter), skip it
            // rather than panic on out-of-bounds.
            if usize::try_from(id).unwrap_or(usize::MAX) < infos.len() {
                infos[usize::try_from(id).unwrap_or(usize::MAX)] = Some(info);
            }
        }

        let mut aggs: Vec<(u64, u64)> = vec![(0, 0); n];
        for (id, r) in drained {
            // Same defensive bound. A stale agg from a previous
            // walk leaking into this sink can't happen any more
            // (no thread-locals), but cheap insurance.
            let idx = usize::try_from(id).unwrap_or(usize::MAX);
            if idx >= aggs.len() {
                continue;
            }
            let slot = &mut aggs[idx];
            slot.0 += r.size;
            slot.1 += r.count;
        }
        (aggs, infos)
    }
}

impl<F: Fn(u64) + Send + Sync> WalkSink for PerDirSink<F> {
    fn on_dir_enter(&self, dir_id: u64, parent_id: u64, name: &[u8]) -> DirAction {
        // The walker reports the root with name=b"" and dir_id=0; we
        // pre-inserted that record in `new`.
        if dir_id == 0 {
            return DirAction::Recurse;
        }
        if self.skip_names.iter().any(|s| s.as_slice() == name) {
            return DirAction::Skip;
        }
        // Atomic max-id tracker — saves a full HashMap scan in
        // `into_id_view` when sizing the dense view. Relaxed is
        // fine: we read it once at consume time, and the consumer
        // is the only owner at that point.
        self.max_id.fetch_max(dir_id, Ordering::Relaxed);
        // Stash the leaf name + parent id + depth (= parent + 1).
        // The full `PathBuf` is no longer materialised — it cost
        // three allocations per directory in the hot loop and the
        // only paths we ever display are the slow-dir reporter's
        // current bottleneck (one per ~50 ms) and the final top-N
        // ranking (a handful at the end). Both reconstruct on
        // demand via the parent chain.
        let parent_depth = {
            let mut cache = self.path_cache.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
            let parent_depth =
                cache.get(&parent_id).map_or_else(|| self.root.components().count(), |i| i.depth);
            cache.insert(dir_id, DirInfo { name: name.to_vec(), parent: parent_id, depth: parent_depth + 1 });
            parent_depth
        };
        let _ = parent_depth; // silence the unused-binding warning
        self.active.lock().unwrap_or_else(std::sync::PoisonError::into_inner).insert(dir_id, Instant::now());
        DirAction::Recurse
    }

    fn on_file(&self, parent_id: u64, _name: &[u8], meta: FileMeta) {
        // Hardlink dedupe: subsequent sightings of the same inode
        // contribute their bytes to the directory's size only on
        // first observation. The file count still increments — a
        // tree with 1000 hardlinks really does have 1000 entries —
        // but the disk-bytes column reflects what `df` would show
        // after deleting them.
        let counted_size = match dedupe_key(&meta) {
            Some(key) => {
                let first =
                    self.seen_inodes.lock().unwrap_or_else(std::sync::PoisonError::into_inner).insert(key);
                if first { meta.size } else { 0 }
            }
            None => meta.size,
        };
        // Update the shard directly. Each `on_file` takes its dir's
        // shard mutex briefly and updates the entry — no
        // thread-local accumulation. The earlier thread-local
        // design lost stragglers under intra-directory parallelism
        // (multiple workers reporting on_file for the same
        // dir_id), and could leak across walks via rayon's
        // persistent pool threads. With 64 shards keyed by dir_id,
        // even a concurrent fan-out of statx workers onto one wide
        // dir hits the same shard but the lock window is ~20–50 ns
        // — far below the cost of the statx that produced the
        // metadata in the first place.
        let shard = (parent_id & SHARD_MASK) as usize;
        {
            let mut map = self.agg_shards[shard].lock().unwrap_or_else(std::sync::PoisonError::into_inner);
            let entry = map.entry(parent_id).or_insert(AggRecord { size: 0, count: 0 });
            entry.size += counted_size;
            entry.count += 1;
        }
        (self.tick)(counted_size);
    }

    fn on_dir_exit(&self, dir_id: u64) {
        // Wall-time bookkeeping. Pull the entry out of `active`
        // and push (dir_id, elapsed) onto the durations list. The
        // consumer pairs the id with a path from the dense view
        // returned by `into_id_view` — no PathBuf allocation in
        // this hot path.
        if let Some(started) =
            self.active.lock().unwrap_or_else(std::sync::PoisonError::into_inner).remove(&dir_id)
        {
            let elapsed = started.elapsed();
            self.durations.lock().unwrap_or_else(std::sync::PoisonError::into_inner).push((dir_id, elapsed));
        }
    }

    fn on_error(&self, err: WalkError) {
        report_error(&err);
    }

    fn cancelled(&self) -> bool {
        crate::cancel::requested()
    }
}

/// Route a `fastwalk::WalkError` into the legacy `walk_stats`
/// counters so the end-of-scan advisory keeps working.
fn report_error(err: &WalkError) {
    if err.is_permission_denied() {
        crate::walk_stats::bump_perm();
    } else {
        crate::walk_stats::bump_other();
    }
}
