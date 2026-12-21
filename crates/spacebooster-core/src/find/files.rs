//! One walk of the user's folders feeds three sections: large and old files, exact duplicates,
//! and "keep online only" for synced files.
//!
//! The walk stays out of system and app folders (`~/Library`, `AppData`, hidden folders, app
//! and photo-library bundles, `node_modules`), doesn't follow links or cross onto other drives,
//! and never reads an online-only placeholder (that would download it).

use std::{
    collections::HashMap,
    path::{Path, PathBuf},
    sync::{Arc, atomic::Ordering},
};

use super::{
    cloud::{self, CloudRoot, CloudUsage},
    duplicates,
    engine::Scan,
    fsinfo::{self, FileStat},
    layout::{Layout, TargetOs},
    model::{
        Action, CloudState, FileType, Finding, FindingKind, Group, Icon, Msg, RiskLevel, Section, UsedSource,
        file_type_of,
    },
};

/// A file worth a second look (at least the smallest size any section cares about).
#[derive(Debug, Clone)]
pub struct IndexEntry {
    pub path: PathBuf,
    pub stat: FileStat,
    pub cloud: Option<CloudState>,
}

/// Bundles whose insides belong to an app (a Photos library is personal, but managed by Photos).
const BUNDLE_EXTS: &[&str] = &[
    "app",
    "photoslibrary",
    "musiclibrary",
    "tvlibrary",
    "imovielibrary",
    "fcpbundle",
    "logicx",
    "aplibrary",
    "lrdata",
    "migratedphotolibrary",
    "photolibrary",
    "bundle",
    "framework",
];

/// Folder names never walked into.
const SKIP_NAMES: &[&str] =
    &["node_modules", "__pycache__", "$recycle.bin", "system volume information", "appdata"];

/// Folders to walk and folders to leave out.
fn walk_plan(scan: &Scan<'_>) -> (Vec<PathBuf>, Vec<PathBuf>) {
    let l = scan.layout();
    let mut roots =
        if scan.opts.file_roots.is_empty() { vec![l.home.clone()] } else { scan.opts.file_roots.clone() };
    let mut excluded = excluded_dirs(l);
    // Developer mode lists these in its own groups (package caches, SDKs and the like).
    if leaves_developer_folders(scan) {
        excluded.extend(super::developer::claimed(l));
    }
    for c in &scan.cloud {
        let covered =
            roots.iter().any(|r| c.path.starts_with(r)) && !excluded.iter().any(|e| c.path.starts_with(e));
        if !covered {
            roots.push(c.path.clone());
        }
    }
    (roots, excluded)
}

fn excluded_dirs(l: &Layout) -> Vec<PathBuf> {
    let mut v = match l.os {
        TargetOs::MacOs => vec![l.home.join("Library"), l.home.join("Applications")],
        TargetOs::Windows => {
            vec![l.home.join("AppData"), l.local_app_data.clone(), l.roaming_app_data.clone()]
        }
        TargetOs::Linux => vec![l.home.join("snap")],
    };
    v.extend([
        l.windir.clone(),
        l.program_data.clone(),
        l.sys("System"),
        l.sys("usr"),
        l.sys("var"),
        l.sys("proc"),
        l.sys("sys"),
        l.sys("dev"),
        l.sys("run"),
        l.sys("boot"),
        l.sys("snap"),
        l.sys("opt"),
        l.sys("etc"),
        l.sys("private"),
    ]);
    v.extend(l.program_files.iter().cloned());
    v
}

/// What the walk keeps: the files worth a second look, and each cloud root's totals.
#[derive(Default)]
struct Found {
    entries: Vec<IndexEntry>,
    usage: HashMap<PathBuf, CloudUsage>,
}

impl Found {
    /// One file the walk reached, with its `stat`.
    fn take(&mut self, scan: &Scan<'_>, path: PathBuf, stat: FileStat, min_len: u64) {
        let root_of = cloud::root_for(&path, &scan.cloud);
        let placeholder = stat.is_placeholder(scan.os(), root_of.is_some());
        if let Some(r) = root_of {
            let u = self.usage.entry(r.path.clone()).or_insert_with(|| CloudUsage {
                provider: Some(r.provider),
                path: r.path.clone(),
                ..CloudUsage::default()
            });
            if placeholder {
                u.online_only_files += 1;
                u.online_only_logical_bytes += stat.len;
            } else {
                u.local_bytes += stat.disk;
            }
        }
        if placeholder || stat.len < min_len {
            return;
        }
        let cloud = root_of.map(|r: &CloudRoot| CloudState {
            provider: r.provider,
            root: r.path.clone(),
            online_only: false,
        });
        self.entries.push(IndexEntry { path, stat, cloud });
    }
}

/// Whether developer mode lists developer folders (and build outputs) in its own groups, so the
/// Files walk leaves them out rather than counting them twice.
fn leaves_developer_folders(scan: &Scan<'_>) -> bool {
    scan.opts.developer_source.is_some() && scan.opts.wants(Section::Developer)
}

/// A folder the walk leaves out by its (lower-case) name: hidden, `node_modules` and the like,
/// or a bundle an app manages.
fn skipped_name(name: &str) -> bool {
    if name.starts_with('.') || SKIP_NAMES.contains(&name) {
        return true;
    }
    name.rsplit_once('.').is_some_and(|(_, ext)| BUNDLE_EXTS.contains(&ext))
}

/// Whether `path` is on another drive than the walk's root (network and FUSE mounts can be
/// slow or remote).
fn other_drive(root_dev: Option<u64>, path: &Path) -> bool {
    match (root_dev, fsinfo::lstat(path).and_then(|s| s.dev_ino)) {
        (Some(r), Some((d, _))) => r != d,
        _ => false,
    }
}

/// Walk the plan and keep files of at least `min_len` bytes; also total each cloud root.
pub fn build_index(scan: &Scan<'_>, min_len: u64) -> (Vec<IndexEntry>, Vec<CloudUsage>) {
    build_index_live(scan, min_len, &mut |_| {})
}

/// [`build_index`], telling `so_far` the files found so far now and then while it walks.
pub fn build_index_live(
    scan: &Scan<'_>,
    min_len: u64,
    so_far: &mut dyn FnMut(&[IndexEntry]),
) -> (Vec<IndexEntry>, Vec<CloudUsage>) {
    let (roots, excluded) = walk_plan(scan);
    let found = std::sync::Mutex::new(Found::default());
    let done = std::sync::atomic::AtomicBool::new(false);
    let walk = || {
        let mut seen_roots: Vec<PathBuf> = Vec::new();
        for root in roots {
            if seen_roots
                .iter()
                .any(|r| root.starts_with(r) && root != *r && !excluded.iter().any(|e| root.starts_with(e)))
            {
                continue;
            }
            seen_roots.push(root.clone());
            let root_dev = fsinfo::lstat(&root).and_then(|s| s.dev_ino).map(|d| d.0);
            #[cfg(unix)]
            if scan.os() != TargetOs::Windows {
                walk_fast(scan, &root, root_dev, &excluded, min_len, &found);
                continue;
            }
            walk_each(scan, &root, root_dev, &excluded, min_len, &found);
        }
        done.store(true, Ordering::Release);
    };
    // The walk runs on the detector's threads; this one looks in on it.
    rayon::in_place_scope(|s| {
        s.spawn(|_| walk());
        let mut live = super::engine::Live::new();
        let mut told = 0;
        while !done.load(Ordering::Acquire) {
            std::thread::sleep(std::time::Duration::from_millis(100));
            if !live.due() {
                continue;
            }
            let mut snapshot = {
                let found = found.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
                if found.entries.len() == told {
                    continue;
                }
                told = found.entries.len();
                found.entries.clone()
            };
            snapshot.sort_by(|a, b| a.path.cmp(&b.path));
            so_far(&snapshot);
        }
    });
    let Found { mut entries, usage } = found.into_inner().unwrap_or_else(std::sync::PoisonError::into_inner);
    // The walk is parallel; keep the index in one order, whatever order files turned up in.
    entries.sort_by(|a, b| a.path.cmp(&b.path));
    let mut usage: Vec<CloudUsage> = usage.into_values().collect();
    for r in &scan.cloud {
        if !usage.iter().any(|u| u.path == r.path) {
            usage.push(CloudUsage {
                provider: Some(r.provider),
                path: r.path.clone(),
                ..CloudUsage::default()
            });
        }
    }
    usage.sort_by(|a, b| a.path.cmp(&b.path));
    (entries, usage)
}

/// The walk with `fastwalk`: whole folders' entries and sizes come back in one call, across
/// threads, so only the files that could matter (big enough, or in a sync folder) are looked at
/// one by one.
#[cfg(unix)]
fn walk_fast(
    scan: &Scan<'_>,
    root: &Path,
    root_dev: Option<u64>,
    excluded: &[PathBuf],
    min_len: u64,
    found: &std::sync::Mutex<Found>,
) {
    use std::{
        ffi::OsStr,
        os::unix::ffi::OsStrExt,
        sync::{Mutex, PoisonError},
    };

    use fastwalk::{DirAction, FileMeta, WalkError, WalkSink};

    struct Sink<'a, 'b> {
        scan: &'a Scan<'b>,
        root_dev: Option<u64>,
        excluded: &'a [PathBuf],
        /// Leave build outputs to the Builds groups.
        builds: bool,
        min_len: u64,
        found: &'a Mutex<Found>,
        /// The folders being walked: their paths, and whether they're in a sync folder.
        dirs: Mutex<HashMap<u64, (Arc<PathBuf>, bool)>>,
    }

    impl Sink<'_, '_> {
        fn dir(&self, id: u64) -> Option<(Arc<PathBuf>, bool)> {
            self.dirs.lock().unwrap_or_else(PoisonError::into_inner).get(&id).cloned()
        }
        fn enter(&self, id: u64, path: PathBuf) {
            let cloud = cloud::root_for(&path, &self.scan.cloud).is_some();
            self.dirs.lock().unwrap_or_else(PoisonError::into_inner).insert(id, (Arc::new(path), cloud));
        }
    }

    impl WalkSink for Sink<'_, '_> {
        fn on_dir_enter(&self, id: u64, parent: u64, name: &[u8]) -> DirAction {
            if id == 0 {
                return DirAction::Recurse;
            }
            if skipped_name(&String::from_utf8_lossy(name).to_lowercase()) {
                return DirAction::Skip;
            }
            let Some((parent, _)) = self.dir(parent) else { return DirAction::Skip };
            let path = parent.join(OsStr::from_bytes(name));
            if self.excluded.contains(&path)
                || other_drive(self.root_dev, &path)
                || (self.builds && super::builds::is_artefact(&path))
            {
                return DirAction::Skip;
            }
            self.enter(id, path);
            DirAction::Recurse
        }

        fn on_file(&self, parent: u64, name: &[u8], meta: FileMeta) {
            let Some((dir, cloud)) = self.dir(parent) else { return };
            // Smaller than any section cares about (and not in a sync folder, whose totals
            // count every file): the size the walker read is enough to pass it by.
            if !cloud && meta.size.max(meta.len) < self.min_len {
                return;
            }
            let path = dir.join(OsStr::from_bytes(name));
            let Some(stat) = fsinfo::lstat(&path) else { return };
            if !stat.is_file {
                return;
            }
            self.found.lock().unwrap_or_else(PoisonError::into_inner).take(
                self.scan,
                path,
                stat,
                self.min_len,
            );
        }

        fn on_dir_exit(&self, id: u64) {
            // Its files and subfolders have all been reached by now.
            self.dirs.lock().unwrap_or_else(PoisonError::into_inner).remove(&id);
        }

        fn on_error(&self, _err: WalkError) {}

        fn cancelled(&self) -> bool {
            self.scan.cancelled()
        }
    }

    let builds = scan.opts.wants(Section::Builds);
    let sink = Sink { scan, root_dev, excluded, builds, min_len, found, dirs: Mutex::new(HashMap::new()) };
    sink.enter(0, root.to_path_buf());
    fastwalk::walk(root, &sink, &fastwalk::WalkOptions::default());
}

/// The walk with a `stat` per file (Windows, whose placeholders are told by attributes).
fn walk_each(
    scan: &Scan<'_>,
    root: &Path,
    root_dev: Option<u64>,
    excluded: &[PathBuf],
    min_len: u64,
    found: &std::sync::Mutex<Found>,
) {
    let ex: Arc<Vec<PathBuf>> = Arc::new(excluded.to_vec());
    let builds = scan.opts.wants(Section::Builds);
    let walker = jwalk::WalkDir::new(root).skip_hidden(false).follow_links(false).process_read_dir(
        move |_depth, dir, _state, children| {
            children.retain(|res| {
                let Ok(entry) = res else { return false };
                if !entry.file_type().is_dir() {
                    return true;
                }
                if skipped_name(&entry.file_name().to_string_lossy().to_lowercase()) {
                    return false;
                }
                let path = dir.join(entry.file_name());
                !ex.contains(&path)
                    && !other_drive(root_dev, &path)
                    && (!builds || !super::builds::is_artefact(&path))
            });
        },
    );
    for entry in walker {
        if scan.cancel.load(Ordering::Relaxed) {
            break;
        }
        let Ok(entry) = entry else { continue };
        if !entry.file_type().is_file() {
            continue;
        }
        let path = entry.path();
        let Some(stat) = fsinfo::lstat(&path) else { continue };
        found.lock().unwrap_or_else(std::sync::PoisonError::into_inner).take(scan, path, stat, min_len);
    }
}

pub(super) fn detect(scan: &Scan<'_>, emit: &mut dyn FnMut(Group)) {
    let o = scan.opts;
    let min = [o.large_file_min_bytes, o.old_file_min_bytes, o.duplicate_min_bytes, o.online_only_min_bytes]
        .into_iter()
        .min()
        .unwrap_or(0)
        .max(1);
    // The large files so far, while the walk goes on (duplicates need it all).
    let mut so_far = |index: &[IndexEntry]| {
        if o.wants(Section::Large) {
            for g in large_groups(scan, index) {
                emit(g);
            }
        }
    };
    let (index, usage) = build_index_live(scan, min, &mut so_far);
    scan.set_cloud_usage(usage);
    if scan.cancelled() {
        return;
    }
    if o.wants(Section::Large) {
        for g in large_groups(scan, &index) {
            emit(g);
        }
    }
    if o.wants(Section::Cloud) {
        emit(online_only_group(scan, &index));
    }
    if o.wants(Section::Duplicates) {
        emit(duplicates::group(scan, &index));
    }
}

fn large_group_for(t: FileType) -> (&'static str, Icon, &'static str) {
    match t {
        FileType::Video => ("large.videos", Icon::Video, "large-videos-title"),
        FileType::DiskImage => ("large.disk-images", Icon::DiskImage, "large-disk-images-title"),
        FileType::Archive => ("large.archives", Icon::Archive, "large-archives-title"),
        FileType::VirtualMachine => ("large.vms", Icon::VirtualMachine, "large-vms-title"),
        FileType::Audio => ("large.audio", Icon::Audio, "large-audio-title"),
        FileType::Picture => ("large.pictures", Icon::Picture, "large-pictures-title"),
        FileType::Document => ("large.documents", Icon::Document, "large-documents-title"),
        FileType::Installer | FileType::Folder | FileType::App | FileType::Other => {
            ("large.other", Icon::File, "large-other-title")
        }
    }
}

/// Large files, and smaller ones not opened for a long time, grouped by type. Listed only:
/// never ticked, and synced files are left to "keep online only".
fn large_groups(scan: &Scan<'_>, index: &[IndexEntry]) -> Vec<Group> {
    let o = scan.opts;
    let old_cutoff = scan.ctx.now - fsinfo::days(o.old_file_days);
    let mut groups: Vec<Group> = Vec::new();
    for e in index {
        if e.cloud.is_some() {
            continue;
        }
        let last_used = e.stat.last_used();
        let large = e.stat.len >= o.large_file_min_bytes;
        let old = e.stat.len >= o.old_file_min_bytes && last_used.is_some_and(|t| t < old_cutoff);
        if !large && !old {
            continue;
        }
        let ft = file_type_of(&e.path);
        let (id, icon, title) = large_group_for(ft);
        let idx = groups.iter().position(|g| g.id == id).unwrap_or_else(|| {
            groups.push(Group::new(id, Section::Large, icon, Msg::new(title), Msg::new("large-why")));
            groups.len() - 1
        });
        let personal = ft.is_personal() || ft == FileType::Other;
        let risk = if personal { RiskLevel::High } else { RiskLevel::Moderate };
        let mut f =
            Finding::new(id, e.path.clone(), e.stat.disk, FindingKind::File, ft, risk, Action::quarantine())
                .used(last_used, UsedSource::Opened)
                .personal(personal);
        if let Some(t) = last_used {
            f = f.note(Msg::new("large-last-opened").date("date", t));
        }
        groups[idx].items.push(f);
    }
    groups
}

/// Big synced files that are stored locally: free them with the provider's "online only".
fn online_only_group(scan: &Scan<'_>, index: &[IndexEntry]) -> Group {
    let mut g = Group::new(
        "cloud.online-only",
        Section::Cloud,
        Icon::Cloud,
        Msg::new("cloud-online-only-title"),
        Msg::new("cloud-online-only-why"),
    );
    for e in index {
        let Some(c) = &e.cloud else { continue };
        if e.stat.len < scan.opts.online_only_min_bytes {
            continue;
        }
        let Some(command) = cloud::evict_command(scan.os(), c.provider, &e.path) else { continue };
        let ft = file_type_of(&e.path);
        let mut f = Finding::new(
            &g.id,
            e.path.clone(),
            e.stat.disk,
            FindingKind::File,
            ft,
            RiskLevel::Safe,
            Action::MakeOnlineOnly { provider: c.provider, command },
        )
        .used(e.stat.last_used(), UsedSource::Opened)
        .note(Msg::new("cloud-in-provider").text("provider", c.provider.name()));
        f.cloud = Some(c.clone());
        g.items.push(f);
    }
    g
}

/// The personal-folder test the keep-rules use.
pub fn in_personal_folder(l: &Layout, p: &Path) -> bool {
    l.personal_folders().iter().any(|d| p.starts_with(d))
}
