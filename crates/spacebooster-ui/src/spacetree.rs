//! Folder sizes for the space map: a walk of a folder or drive, cut down to what the map can
//! show, so it can be kept in memory and on disk, and drilled into at once.
//!
//! Sizes are disk usage (blocks), hard links counted once, symbolic links not followed, other
//! drives not entered. Each folder keeps its biggest items, files and folders alike, until they
//! make up most of it ([`Limits`]); the rest are summed into one "smaller items" entry. A small
//! folder keeps only its size: opening it on the map measures it then, which is quick.
//!
//! The walk goes through the top folder's subfolders one at a time and hands each one over as it
//! finishes ([`scan_parts`]), so the map can draw them while the rest is measured.

use std::{
    collections::{HashMap, HashSet},
    fs,
    path::{Path, PathBuf},
    sync::{
        Mutex, PoisonError,
        atomic::{AtomicBool, AtomicU64, Ordering},
    },
};

use fastwalk::{DirAction, FileMeta, IgnoreList, WalkError, WalkOptions, WalkSink};
use spacebooster_core::find::model::{FileType, file_type_of};

/// How much of each folder is kept item by item.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Limits {
    /// Items are kept, biggest first, until they make up this share of the folder...
    pub keep_share: f64,
    /// ...or there are this many...
    pub keep_max: usize,
    /// ...and none smaller than this share of the folder (it would be too small to see)...
    pub min_share: f64,
    /// ...or than this many bytes (a tile that small is never drawn on its own).
    pub min_item: u64,
    /// A folder smaller than this keeps only its size, not what's in it.
    pub floor: u64,
}

impl Default for Limits {
    fn default() -> Self {
        Self { keep_share: 0.95, keep_max: 50, min_share: 0.005, min_item: 64 << 10, floor: 1 << 20 }
    }
}

impl Limits {
    /// Files smaller than this can never be kept (they'd be under `min_share` of any folder
    /// that keeps its contents), so the walk doesn't hold on to their names.
    pub fn smallest_file(&self) -> u64 {
        #[expect(
            clippy::cast_precision_loss,
            clippy::cast_possible_truncation,
            clippy::cast_sign_loss,
            reason = "a size"
        )]
        let s = (self.floor as f64 * self.min_share) as u64;
        s.max(self.min_item)
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Node {
    pub name: String,
    pub path: PathBuf,
    pub size: u64,
    pub kind: NodeKind,
    /// Its biggest items, biggest first, then the smaller ones as one entry.
    pub children: Vec<Node>,
    /// For a folder: when what's in it was measured (Unix seconds). `0` when only its size is
    /// known: opening it measures it.
    pub measured: i64,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum NodeKind {
    Folder,
    File(FileType),
    /// A folder's items too small to list one by one: how many.
    OtherFiles(u64),
}

impl Node {
    pub fn is_folder(&self) -> bool {
        self.kind == NodeKind::Folder
    }

    /// The "smaller items" entry of a folder.
    pub fn is_rest(&self) -> bool {
        matches!(self.kind, NodeKind::OtherFiles(_))
    }

    /// The listed item of this folder called `name`.
    fn child(&self, name: &std::ffi::OsStr) -> Option<&Node> {
        self.children.iter().find(|c| !c.is_rest() && c.name.as_str() == name)
    }

    /// A folder whose contents are known.
    pub fn is_known(&self) -> bool {
        self.is_folder() && self.measured > 0
    }

    /// A folder that can be opened on the map: its contents are known and there is something
    /// in it, or they aren't known yet (opening it measures it).
    pub fn can_open(&self) -> bool {
        self.is_folder() && (!self.children.is_empty() || (self.measured == 0 && self.size > 0))
    }

    /// The node at `path` (indices into children), if it exists.
    pub fn at(&self, path: &[usize]) -> Option<&Node> {
        path.iter().try_fold(self, |n, i| n.children.get(*i))
    }

    /// A folder known only by its size.
    pub fn folder(path: &Path, size: u64) -> Self {
        Self {
            name: display_name(path),
            path: path.to_path_buf(),
            size,
            kind: NodeKind::Folder,
            children: Vec::new(),
            measured: 0,
        }
    }

    /// The node for `path` inside this one (or this one), if the tree goes that deep.
    pub fn find(&self, path: &Path) -> Option<&Node> {
        let rest = path.strip_prefix(&self.path).ok()?;
        let mut node = self;
        for part in rest.components() {
            node = node.child(part.as_os_str())?;
        }
        Some(node)
    }

    fn find_mut(&mut self, path: &Path) -> Option<&mut Node> {
        let rest = path.strip_prefix(&self.path).ok()?.to_path_buf();
        let mut node = self;
        for part in rest.components() {
            node = node.children.iter_mut().find(|c| !c.is_rest() && c.name.as_str() == part.as_os_str())?;
        }
        Some(node)
    }

    /// Put a freshly measured folder in its place inside this tree: it replaces the node at its
    /// path, or joins its parent's items. Sizes up the way follow. Returns whether it found a
    /// place (its parent is in the tree).
    pub fn graft(&mut self, sub: Node) -> bool {
        if sub.path == self.path {
            *self = sub;
            return true;
        }
        let Some(parent_path) = sub.path.parent().map(Path::to_path_buf) else { return false };
        let Some(parent) = self.find_mut(&parent_path) else { return false };
        if let Some(i) = parent.children.iter().position(|c| !c.is_rest() && c.name == sub.name) {
            parent.children[i] = sub;
        } else {
            parent.children.push(sub);
        }
        self.resum(&parent_path);
        true
    }

    /// Take `bytes` away at `path` (a file or folder that was cleaned): the node itself goes,
    /// or, when the tree doesn't go that deep, the nearest folder it's in shrinks (its "smaller
    /// items" first). Returns whether anything changed.
    pub fn subtract(&mut self, path: &Path, bytes: u64) -> bool {
        if !path.starts_with(&self.path) || path == self.path {
            return false;
        }
        // The deepest node on the way to `path`.
        let mut at = self.path.clone();
        let rest = path.strip_prefix(&self.path).map_or_else(|_| PathBuf::new(), Path::to_path_buf);
        let mut parts = rest.components().peekable();
        while let Some(part) = parts.next() {
            let next = at.join(part);
            if self.find(&at).and_then(|n| n.child(part.as_os_str())).is_none() {
                break;
            }
            if parts.peek().is_none() {
                // The cleaned item itself: it goes.
                if let Some(parent) = self.find_mut(&at) {
                    parent.children.retain(|c| c.is_rest() || c.name.as_str() != part.as_os_str());
                }
                self.resum(&at);
                return true;
            }
            at = next;
        }
        // Not listed by name: inside the "smaller items" of `at`, or inside a folder only known
        // by its size.
        let Some(node) = self.find_mut(&at) else { return false };
        if let Some(rest) = node.children.iter_mut().find(|c| c.is_rest()) {
            rest.size = rest.size.saturating_sub(bytes);
            if let NodeKind::OtherFiles(n) = rest.kind {
                rest.kind = NodeKind::OtherFiles(n.saturating_sub(1));
            }
            // A "smaller items" entry with nothing left in it goes.
            node.children.retain(|c| !c.is_rest() || (c.size > 0 && c.kind != NodeKind::OtherFiles(0)));
        } else if node.children.is_empty() {
            node.size = node.size.saturating_sub(bytes);
        } else {
            return false;
        }
        self.resum(&at);
        true
    }

    /// Add `bytes` at `path` (a cleaned item moved into the quarantine there): the nearest
    /// folder on the way grows.
    pub fn add(&mut self, path: &Path, bytes: u64) -> bool {
        if !path.starts_with(&self.path) {
            return false;
        }
        let mut at = path.to_path_buf();
        while self.find(&at).is_none() {
            if !at.pop() {
                return false;
            }
        }
        let Some(node) = self.find_mut(&at) else { return false };
        if node.children.is_empty() {
            node.size += bytes;
        } else if let Some(rest) = node.children.iter_mut().find(|c| c.is_rest()) {
            rest.size += bytes;
        } else {
            node.children.push(Node {
                name: String::new(),
                path: node.path.clone(),
                size: bytes,
                kind: NodeKind::OtherFiles(1),
                children: Vec::new(),
                measured: 0,
            });
        }
        self.resum(&at);
        true
    }

    /// Mark the folder at `path` (and the folders on the way) as measured long ago, so the
    /// map measures it again next time it's shown.
    pub fn mark_stale(&mut self, path: &Path) {
        let mut at = path.to_path_buf();
        loop {
            if let Some(n) = self.find_mut(&at)
                && n.measured > 0
            {
                n.measured = 1;
            }
            if at == self.path || !at.pop() {
                break;
            }
        }
    }

    /// Recount sizes from `path` up to the top, keeping each folder's items biggest first.
    fn resum(&mut self, path: &Path) {
        let mut at = path.to_path_buf();
        loop {
            if let Some(n) = self.find_mut(&at)
                && !n.children.is_empty()
            {
                n.size = n.children.iter().map(|c| c.size).sum();
                sort(&mut n.children);
            }
            if at == self.path || !at.pop() || !at.starts_with(&self.path) {
                break;
            }
        }
    }
}

/// Biggest first, by name between equals; the "smaller items" entry last.
fn sort(children: &mut [Node]) {
    children.sort_by(|a, b| {
        a.is_rest().cmp(&b.is_rest()).then(b.size.cmp(&a.size)).then_with(|| a.name.cmp(&b.name))
    });
}

/// Progress of a running walk, readable from another thread.
#[derive(Debug, Default)]
pub struct Progress {
    pub files: AtomicU64,
    pub bytes: AtomicU64,
}

/// What a walk needs besides the folder.
#[derive(Debug, Clone, Default)]
pub struct Opts {
    pub limits: Limits,
    /// Folders not to go into (other drives mounted inside this one).
    pub skip: Vec<PathBuf>,
    /// When the walk counts as done (Unix seconds), stamped on each folder it measured.
    pub now: i64,
    /// Nobody is waiting on it (the first measure of home, an old folder brought up to date):
    /// it runs at a low priority, so the window and the search come first.
    pub low: bool,
}

/// Measure `root`. Returns `None` if it isn't a folder or the walk was cancelled.
pub fn scan(root: &Path, cancel: &AtomicBool, progress: &Progress) -> Option<Node> {
    let opts = Opts { now: now(), ..Opts::default() };
    scan_parts(root, &opts, cancel, progress, &mut |_| {})
}

/// The current time, in Unix seconds.
pub fn now() -> i64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_or(0, |d| i64::try_from(d.as_secs()).unwrap_or(0))
}

/// Measure `root`, a top-level folder at a time: each one is passed to `part` as soon as it's
/// measured (already cut down), then the whole folder is returned. Returns `None` if `root`
/// isn't a folder, or the walk was cancelled (the parts handed over are complete, though).
pub fn scan_parts(
    root: &Path,
    opts: &Opts,
    cancel: &AtomicBool,
    progress: &Progress,
    part: &mut dyn FnMut(Node),
) -> Option<Node> {
    let meta = fs::symlink_metadata(root).ok()?;
    if !meta.is_dir() {
        return None;
    }
    let device = device_of(&meta);
    let seen = Mutex::new(HashSet::new());
    let skip = IgnoreList::from_paths(opts.skip.iter().filter(|s| s.starts_with(root) && *s != root));
    let small = opts.limits.smallest_file();
    let mut items: Vec<Node> = Vec::new();
    let (mut rest_count, mut rest_size) = (0u64, 0u64);
    let mut dirs = Vec::new();
    let threads = pool(opts.low);
    for entry in fs::read_dir(root).ok()?.flatten() {
        let Ok(m) = entry.metadata() else { continue };
        let path = entry.path();
        if m.is_dir() {
            if device.is_some() && device_of(&m) != device || skip.is_skipped(&path) {
                continue;
            }
            dirs.push(path);
        } else if m.is_file() {
            if !first_time(&seen, &m) {
                continue;
            }
            let size = disk_size(&m);
            progress.files.fetch_add(1, Ordering::Relaxed);
            progress.bytes.fetch_add(size, Ordering::Relaxed);
            if size >= small {
                items.push(file_node(&path, display_name(&path), size));
            } else {
                rest_count += 1;
                rest_size += size;
            }
        }
    }
    for dir in dirs {
        if cancel.load(Ordering::Relaxed) {
            return None;
        }
        let node = walk_folder(&dir, threads.as_ref(), opts, &skip, &seen, cancel, progress);
        if cancel.load(Ordering::Relaxed) {
            return None;
        }
        part(node.clone());
        items.push(node);
    }
    let mut node = Node::folder(root, 0);
    node.children = keep(items, rest_count, rest_size, root, &opts.limits);
    node.size = node.children.iter().map(|c| c.size).sum();
    node.measured = opts.now.max(1);
    Some(node)
}

fn file_node(path: &Path, name: String, size: u64) -> Node {
    Node {
        name,
        kind: NodeKind::File(file_type_of(path)),
        path: path.to_path_buf(),
        size,
        children: Vec::new(),
        measured: 0,
    }
}

/// A folder's items cut down to what's kept: the biggest, until they make up `keep_share` of
/// it or there are `keep_max`, none under `min_share` of it; the rest (with `rest_count` items
/// of `rest_size` already left out) as one "smaller items" entry.
pub fn keep(
    mut items: Vec<Node>,
    mut rest_count: u64,
    mut rest_size: u64,
    folder: &Path,
    l: &Limits,
) -> Vec<Node> {
    sort(&mut items);
    let total: u64 = items.iter().map(|n| n.size).sum::<u64>() + rest_size;
    #[expect(clippy::cast_precision_loss, reason = "shares of a size")]
    let (enough, smallest) =
        (total as f64 * l.keep_share, (total as f64 * l.min_share).max(l.min_item as f64));
    let mut kept = Vec::new();
    let mut sum = 0u64;
    for n in items {
        #[expect(clippy::cast_precision_loss, reason = "shares of a size")]
        let keep =
            kept.len() < l.keep_max && (sum as f64) < enough && n.size as f64 >= smallest && n.size > 0;
        if keep {
            sum += n.size;
            kept.push(n);
        } else {
            rest_count += match n.kind {
                NodeKind::OtherFiles(c) => c,
                _ => 1,
            };
            rest_size += n.size;
        }
    }
    if rest_size > 0 {
        kept.push(Node {
            name: String::new(),
            path: folder.to_path_buf(),
            size: rest_size,
            kind: NodeKind::OtherFiles(rest_count),
            children: Vec::new(),
            measured: 0,
        });
    }
    kept
}

/// One folder of the walk while it's being walked. It's cut down to a node, and let go, as
/// soon as it and everything in it are done, so the walk holds only the folders in progress.
#[derive(Debug, Default)]
struct Dir {
    path: PathBuf,
    parent: u64,
    /// Its own files: total size and count.
    bytes: u64,
    count: u64,
    /// Its biggest files big enough to be kept, at most `keep_max`.
    files: Vec<(Box<str>, u64)>,
    /// Its subfolders that are done, cut down.
    done: Vec<Node>,
    /// What's still to come: its own listing, and each subfolder not done.
    pending: u32,
}

const SHARDS: usize = 64;

/// Collects the walk of one folder, cutting each subfolder down as it completes.
struct Collect<'a> {
    shards: Vec<Mutex<HashMap<u64, Dir>>>,
    root: &'a Path,
    result: Mutex<Option<Node>>,
    opts: &'a Opts,
    seen: &'a Mutex<HashSet<(u64, u64)>>,
    cancel: &'a AtomicBool,
    progress: &'a Progress,
    small: u64,
    device: u64,
}

impl Collect<'_> {
    fn shard(&self, id: u64) -> std::sync::MutexGuard<'_, HashMap<u64, Dir>> {
        #[expect(clippy::cast_possible_truncation, reason = "a shard index")]
        let i = (id % SHARDS as u64) as usize;
        self.shards[i].lock().unwrap_or_else(PoisonError::into_inner)
    }

    /// One thing `id` was waiting for is done; when nothing is left, cut it down and hand it
    /// to its parent, and so on up.
    fn settle(&self, mut id: u64, mut child: Option<Node>) {
        loop {
            let finished = {
                let mut shard = self.shard(id);
                let Some(d) = shard.get_mut(&id) else { return };
                if let Some(c) = child.take() {
                    d.done.push(c);
                }
                d.pending = d.pending.saturating_sub(1);
                if d.pending > 0 {
                    return;
                }
                shard.remove(&id)
            };
            let Some(d) = finished else { return };
            let parent = d.parent;
            let node = finish(d, self.opts);
            if id == 0 {
                *self.result.lock().unwrap_or_else(PoisonError::into_inner) = Some(node);
                return;
            }
            id = parent;
            child = Some(node);
        }
    }
}

impl WalkSink for Collect<'_> {
    fn on_dir_enter(&self, dir_id: u64, parent_id: u64, name: &[u8]) -> DirAction {
        let path = if dir_id == 0 {
            self.root.to_path_buf()
        } else {
            let mut shard = self.shard(parent_id);
            let Some(p) = shard.get_mut(&parent_id) else { return DirAction::Skip };
            p.pending += 1;
            p.path.join(std::ffi::OsStr::new(&*String::from_utf8_lossy(name)))
        };
        self.shard(dir_id).insert(dir_id, Dir { path, parent: parent_id, pending: 1, ..Dir::default() });
        DirAction::Recurse
    }

    fn on_file(&self, parent_id: u64, name: &[u8], meta: FileMeta) {
        // Another drive's files (a mount the walker went into) don't count here.
        if self.device != 0 && meta.dev != 0 && meta.dev != self.device {
            return;
        }
        if meta.nlink > 1 && meta.inode != 0 {
            let first =
                self.seen.lock().unwrap_or_else(PoisonError::into_inner).insert((meta.dev, meta.inode));
            if !first {
                return;
            }
        }
        self.progress.files.fetch_add(1, Ordering::Relaxed);
        self.progress.bytes.fetch_add(meta.size, Ordering::Relaxed);
        let mut shard = self.shard(parent_id);
        let Some(d) = shard.get_mut(&parent_id) else { return };
        d.bytes += meta.size;
        d.count += 1;
        if meta.size < self.small {
            return;
        }
        if d.files.len() < self.opts.limits.keep_max {
            d.files.push((String::from_utf8_lossy(name).into(), meta.size));
        } else if let Some((i, _)) = d.files.iter().enumerate().min_by_key(|(_, f)| f.1)
            && d.files[i].1 < meta.size
        {
            d.files[i] = (String::from_utf8_lossy(name).into(), meta.size);
        }
    }

    fn on_dir_exit(&self, dir_id: u64) {
        self.settle(dir_id, None);
    }

    fn on_error(&self, _err: WalkError) {}

    fn cancelled(&self) -> bool {
        self.cancel.load(Ordering::Relaxed)
    }
}

/// Walk one folder (with the fast walker), cut down as it goes.
fn walk_folder(
    path: &Path,
    threads: Option<&rayon::ThreadPool>,
    opts: &Opts,
    skip: &IgnoreList,
    seen: &Mutex<HashSet<(u64, u64)>>,
    cancel: &AtomicBool,
    progress: &Progress,
) -> Node {
    let device = fs::symlink_metadata(path).ok().and_then(|m| device_of(&m)).unwrap_or(0);
    let sink = Collect {
        shards: (0..SHARDS).map(|_| Mutex::new(HashMap::new())).collect(),
        root: path,
        result: Mutex::new(None),
        opts,
        seen,
        cancel,
        progress,
        small: opts.limits.smallest_file(),
        device,
    };
    let walk = || fastwalk::walk(path, &sink, &WalkOptions { ignore: Some(skip), ..WalkOptions::default() });
    match threads {
        Some(p) => p.install(walk),
        None => walk(),
    }
    let result = sink.result.into_inner().unwrap_or_else(PoisonError::into_inner);
    result.unwrap_or_else(|| Node::folder(path, 0))
}

/// A walk's own threads (so a folder the user is waiting on isn't queued behind a bigger walk):
/// every core when someone's waiting on it, half of them at a low priority when nobody is.
fn pool(low: bool) -> Option<rayon::ThreadPool> {
    let cores = std::thread::available_parallelism().map_or(4, std::num::NonZero::get);
    let mut b = rayon::ThreadPoolBuilder::new()
        .num_threads(if low { (cores / 2).max(2) } else { cores })
        .thread_name(|i| format!("map-walk-{i}"));
    if low {
        b = b.start_handler(|_| fastwalk::background_priority());
    }
    b.build().ok()
}

/// A walked folder, everything in it done, as a node: cut down, or (when small) its size only.
fn finish(d: Dir, opts: &Opts) -> Node {
    let listed: u64 = d.files.iter().map(|f| f.1).sum();
    let listed_count = d.files.len() as u64;
    let mut items = d.done;
    for (name, size) in d.files {
        let p = d.path.join(&*name);
        items.push(file_node(&p, name.into(), size));
    }
    let size: u64 = items.iter().map(|n| n.size).sum::<u64>() + d.bytes - listed;
    let mut node = Node::folder(&d.path, size);
    if size < opts.limits.floor {
        // Small: only its size is kept.
        return node;
    }
    node.children = keep(items, d.count - listed_count, d.bytes - listed, &d.path, &opts.limits);
    node.size = node.children.iter().map(|c| c.size).sum();
    node.measured = opts.now.max(1);
    node
}

/// Whether this is the first time the walk sees this file (hard links count once).
fn first_time(seen: &Mutex<HashSet<(u64, u64)>>, meta: &fs::Metadata) -> bool {
    #[cfg(unix)]
    {
        use std::os::unix::fs::MetadataExt;
        if meta.nlink() > 1 {
            return seen.lock().unwrap_or_else(PoisonError::into_inner).insert((meta.dev(), meta.ino()));
        }
    }
    let _ = (seen, meta);
    true
}

fn disk_size(meta: &fs::Metadata) -> u64 {
    #[cfg(unix)]
    {
        use std::os::unix::fs::MetadataExt;
        meta.blocks() * 512
    }
    #[cfg(not(unix))]
    {
        meta.len()
    }
}

pub fn display_name(path: &Path) -> String {
    path.file_name().map_or_else(|| path.display().to_string(), |n| n.to_string_lossy().into_owned())
}

#[cfg_attr(unix, expect(clippy::unnecessary_wraps, reason = "no device elsewhere"))]
fn device_of(meta: &fs::Metadata) -> Option<u64> {
    #[cfg(unix)]
    {
        use std::os::unix::fs::MetadataExt;
        Some(meta.dev())
    }
    #[cfg(not(unix))]
    {
        let _ = meta;
        None
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn write(path: &Path, len: usize) {
        if let Some(p) = path.parent() {
            fs::create_dir_all(p).unwrap_or_else(|e| panic!("{e}"));
        }
        // Varied bytes so no file system compresses or dedupes them.
        let body: Vec<u8> = (0..len).map(|i| u8::try_from(i * 31 % 251).unwrap_or(0)).collect();
        fs::write(path, body).unwrap_or_else(|e| panic!("{e}"));
    }

    /// Limits scaled down to test-sized files: everything over 1 KiB a folder keeps.
    fn small() -> Opts {
        Opts {
            limits: Limits { floor: 1024, min_item: 0, ..Limits::default() },
            skip: Vec::new(),
            now: 1_000,
            low: false,
        }
    }

    fn sum(n: &Node) -> u64 {
        n.children.iter().map(|c| c.size).sum()
    }

    fn every(n: &Node, f: &mut dyn FnMut(&Node)) {
        f(n);
        for c in &n.children {
            every(c, f);
        }
    }

    fn file(path: &str, size: u64) -> Node {
        file_node(Path::new(path), display_name(Path::new(path)), size)
    }

    fn folder(path: &str, children: Vec<Node>) -> Node {
        let mut n = Node::folder(Path::new(path), 0);
        n.size = children.iter().map(|c| c.size).sum();
        n.children = children;
        n.measured = 100;
        n
    }

    #[test]
    fn sizes_add_up_biggest_first_and_parts_arrive_as_each_folder_finishes() {
        let dir = tempfile::tempdir().unwrap_or_else(|e| panic!("{e}"));
        let root = dir.path();
        write(&root.join("Videos/a.mkv"), 256 * 1024);
        write(&root.join("Videos/b.mp4"), 64 * 1024);
        write(&root.join("notes.txt"), 8 * 1024);
        write(&root.join("Deep/er/still/x.bin"), 32 * 1024);
        let progress = Progress::default();
        let mut parts = Vec::new();
        let tree = scan_parts(root, &small(), &AtomicBool::new(false), &progress, &mut |p| parts.push(p))
            .unwrap_or_else(|| panic!("no tree"));
        // One part per top-level folder, each whole, and together with the top's own files
        // they make the whole.
        let mut names: Vec<&str> = parts.iter().map(|p| p.name.as_str()).collect();
        names.sort_unstable();
        assert_eq!(names, ["Deep", "Videos"]);
        // (notes.txt itself is under the "smaller items": the folders make up 95%.)
        let notes = fs::metadata(root.join("notes.txt")).map_or(0, |m| disk_size(&m));
        assert_eq!(parts.iter().map(|p| p.size).sum::<u64>() + notes, tree.size);
        assert_eq!(tree.size, sum(&tree));
        assert_eq!(tree.children[0].name, "Videos");
        assert!(tree.children.windows(2).all(|w| w[0].size >= w[1].size));
        let videos = &tree.children[0];
        assert_eq!(videos.children[0].kind, NodeKind::File(FileType::Video));
        assert!(videos.children[0].size >= 256 * 1024);
        assert_eq!(videos.children[0].path, root.join("Videos/a.mkv"));
        assert_eq!(progress.files.load(Ordering::Relaxed), 4);
        // Every folder adds up, and is stamped with the walk's time.
        every(&tree, &mut |n| {
            if n.is_known() {
                assert_eq!(n.size, sum(n), "{}", n.path.display());
                assert_eq!(n.measured, 1_000);
            }
        });
        let still = tree.find(&root.join("Deep/er/still")).map(|n| n.size);
        assert!(still.is_some_and(|s| s >= 32 * 1024), "{still:?}");
        assert!(scan(&root.join("notes.txt"), &AtomicBool::new(false), &progress).is_none());
    }

    #[cfg(unix)]
    #[test]
    fn hard_links_count_once_at_the_top_and_deep_inside() {
        let dir = tempfile::tempdir().unwrap_or_else(|e| panic!("{e}"));
        let root = dir.path();
        write(&root.join("a/one.bin"), 128 * 1024);
        fs::create_dir_all(root.join("b/c")).unwrap_or_else(|e| panic!("{e}"));
        fs::hard_link(root.join("a/one.bin"), root.join("b/c/same.bin")).unwrap_or_else(|e| panic!("{e}"));
        fs::hard_link(root.join("a/one.bin"), root.join("top.bin")).unwrap_or_else(|e| panic!("{e}"));
        let tree = scan_parts(root, &small(), &AtomicBool::new(false), &Progress::default(), &mut |_| {})
            .unwrap_or_else(|| panic!("no tree"));
        let single = fs::metadata(root.join("a/one.bin")).map(|m| {
            use std::os::unix::fs::MetadataExt;
            m.blocks() * 512
        });
        assert_eq!(Some(tree.size), single.ok());
    }

    #[test]
    fn a_folder_keeps_its_biggest_items_to_95_percent_and_at_most_50() {
        // The share rules on their own (the 64 KB minimum is checked last).
        let l = Limits { min_item: 0, ..Limits::default() };
        // One huge item: it alone is past 95%, the rest fold.
        let items = vec![file("/f/big", 9_600), file("/f/a", 200), file("/f/b", 200)];
        let kept = keep(items, 0, 0, Path::new("/f"), &l);
        assert_eq!(kept.len(), 2, "{kept:?}");
        assert_eq!(kept[0].name, "big");
        assert_eq!(kept[1].kind, NodeKind::OtherFiles(2));
        assert_eq!(kept[1].size, 400);
        assert_eq!(kept[1].path, Path::new("/f"));
        // Many even items: 50 kept, the rest in one entry, sizes all there.
        let items: Vec<Node> = (0..120).map(|i| file(&format!("/g/{i:03}"), 1_000)).collect();
        let kept = keep(items, 7, 3_000, Path::new("/g"), &l);
        assert_eq!(kept.len(), 51);
        assert_eq!(kept[50].kind, NodeKind::OtherFiles(70 + 7));
        assert_eq!(kept.iter().map(|n| n.size).sum::<u64>(), 123_000);
        // Under half a percent of the folder: never kept, even with room.
        let items = vec![file("/h/big", 99_600), file("/h/tiny", 400)];
        let kept = keep(items, 0, 0, Path::new("/h"), &l);
        assert_eq!(kept.iter().filter(|n| !n.is_rest()).count(), 1);
        // A "smaller items" entry folded again counts what it held.
        let items = vec![file("/i/a", 10_000), Node { kind: NodeKind::OtherFiles(30), ..file("/i", 10) }];
        let kept = keep(items, 0, 0, Path::new("/i"), &l);
        assert!(kept.iter().any(|n| n.kind == NodeKind::OtherFiles(30)));
        // Under 64 KB: never on its own, however big a share.
        let items = vec![file("/j/a", 60 << 10), file("/j/b", 2 << 10)];
        let kept = keep(items, 0, 0, Path::new("/j"), &Limits::default());
        assert_eq!(kept.len(), 1);
        assert_eq!(kept[0].kind, NodeKind::OtherFiles(2));
        assert_eq!(Limits::default().smallest_file(), 64 << 10);
    }

    #[test]
    fn small_folders_keep_their_size_only_and_small_files_no_name() {
        let dir = tempfile::tempdir().unwrap_or_else(|e| panic!("{e}"));
        let root = dir.path();
        write(&root.join("big/movie.mkv"), 2 << 20);
        write(&root.join("big/tiny/a.txt"), 300);
        // Whole blocks, so the folder is as big where sizes are lengths (Windows).
        for i in 0..40 {
            write(&root.join(format!("big/crumbs/{i}.txt")), 4096);
        }
        let opts = Opts { limits: Limits::default(), now: 5, ..Opts::default() };
        let tree = scan_parts(root, &opts, &AtomicBool::new(false), &Progress::default(), &mut |_| {})
            .unwrap_or_else(|| panic!("no tree"));
        let big = tree.find(&root.join("big")).unwrap_or_else(|| panic!("no big"));
        assert!(big.is_known());
        assert_eq!(big.size, sum(big), "the folder still adds up");
        // The tiny folder isn't listed by name (under half a percent); its bytes are in the
        // "smaller items" entry. And no file under the smallest kept size has its own entry.
        assert!(big.children.iter().all(|c| c.name != "tiny"));
        let mut names = 0;
        every(&tree, &mut |n| {
            if let NodeKind::File(_) = n.kind {
                assert!(n.size >= opts.limits.smallest_file(), "{}", n.path.display());
                names += 1;
            }
        });
        assert_eq!(names, 1, "only the movie");
        // A folder under the floor: its size, nothing inside, and it can be opened to measure.
        let crumbs =
            scan_parts(&root.join("big"), &opts, &AtomicBool::new(false), &Progress::default(), &mut |_| {})
                .and_then(|t| t.find(&root.join("big/crumbs")).cloned());
        let crumbs = crumbs.unwrap_or_else(|| panic!("crumbs not listed on its own"));
        assert_eq!(crumbs.children, Vec::new());
        assert_eq!(crumbs.measured, 0);
        assert!(crumbs.can_open());
    }

    #[test]
    fn a_cancelled_walk_returns_nothing_and_skipped_folders_stay_out() {
        let dir = tempfile::tempdir().unwrap_or_else(|e| panic!("{e}"));
        let root = dir.path();
        write(&root.join("a/x.bin"), 4096);
        write(&root.join("mnt/y.bin"), 4096);
        let opts = Opts { skip: vec![root.join("mnt")], ..small() };
        let tree = scan_parts(root, &opts, &AtomicBool::new(false), &Progress::default(), &mut |_| {})
            .unwrap_or_else(|| panic!("no tree"));
        assert!(tree.find(&root.join("mnt")).is_none(), "a mount isn't walked");
        assert!(tree.find(&root.join("a")).is_some());
        let cancel = AtomicBool::new(false);
        let mut parts = 0;
        let out = scan_parts(root, &small(), &cancel, &Progress::default(), &mut |_| {
            parts += 1;
            cancel.store(true, Ordering::Relaxed);
        });
        assert!(out.is_none());
        assert_eq!(parts, 1, "the folder finished before the stop was handed over");
    }

    #[test]
    fn grafts_replace_or_join_and_sizes_follow() {
        let mut t = folder("/h", vec![folder("/h/a", vec![file("/h/a/x", 50)]), file("/h/f", 30)]);
        // A fresher folder replaces the old one; the top follows.
        assert!(t.graft(folder("/h/a", vec![file("/h/a/x", 50), file("/h/a/y", 100)])));
        assert_eq!(t.size, 180);
        assert_eq!(t.children[0].name, "a", "biggest first again");
        // A new folder joins its parent.
        assert!(t.graft(folder("/h/new", vec![file("/h/new/z", 500)])));
        assert_eq!(t.children[0].name, "new");
        assert_eq!(t.size, 680);
        // The top itself is replaced whole; somewhere unknown isn't grafted.
        assert!(!t.graft(folder("/elsewhere/q", Vec::new())));
        assert!(t.graft(folder("/h", vec![file("/h/only", 7)])));
        assert_eq!(t.size, 7);
    }

    #[test]
    fn cleaned_items_leave_and_the_quarantine_grows() {
        let rest = Node { kind: NodeKind::OtherFiles(3), ..file("/h/a", 90) };
        let mut t = folder(
            "/h",
            vec![
                folder("/h/a", vec![file("/h/a/x", 500), rest]),
                Node::folder(Path::new("/h/unknown"), 400),
                folder("/h/q", vec![file("/h/q/old", 10)]),
            ],
        );
        // Listed: it goes.
        assert!(t.subtract(Path::new("/h/a/x"), 500));
        assert!(t.find(Path::new("/h/a/x")).is_none());
        // In the "smaller items": that entry shrinks; emptied, it goes.
        assert!(t.subtract(Path::new("/h/a/small.txt"), 30));
        assert_eq!(t.find(Path::new("/h/a")).map(|a| a.size), Some(60));
        assert!(t.subtract(Path::new("/h/a/s2"), 30));
        assert!(t.subtract(Path::new("/h/a/s3"), 30));
        assert_eq!(t.find(Path::new("/h/a")).map(|a| a.children.len()), Some(0));
        // Inside a folder known only by size: it shrinks.
        assert!(t.subtract(Path::new("/h/unknown/deep/file"), 100));
        assert_eq!(t.find(Path::new("/h/unknown")).map(|n| n.size), Some(300));
        // Moved into the quarantine: it grows by as much.
        assert!(t.add(Path::new("/h/q/session/items/x"), 500));
        assert_eq!(t.find(Path::new("/h/q")).map(|n| n.size), Some(510));
        assert_eq!(t.size, sum(&t));
        assert!(!t.subtract(Path::new("/other/x"), 5));
        // Partly cleaned: measured again when next shown.
        t.mark_stale(Path::new("/h/q"));
        assert_eq!(t.find(Path::new("/h/q")).map(|n| n.measured), Some(1));
        assert_eq!(t.measured, 1);
    }
}
