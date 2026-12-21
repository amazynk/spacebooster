//! Honest file facts: disk usage (hard links once, placeholders as 0), times, and identity.

use std::{
    collections::HashSet,
    fs::Metadata,
    path::Path,
    sync::atomic::{AtomicBool, Ordering},
    time::{SystemTime, UNIX_EPOCH},
};

use super::layout::TargetOs;

/// Raw attributes a placeholder check needs, gathered per OS.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct RawAttrs {
    /// Windows `dwFileAttributes`.
    pub windows_attributes: Option<u32>,
    /// macOS / BSD `st_flags`.
    pub st_flags: Option<u32>,
    /// Logical length.
    pub len: u64,
    /// Bytes on disk.
    pub disk_bytes: u64,
}

/// Windows: the file's data is fetched when it is opened (Cloud Files placeholder).
pub const FILE_ATTRIBUTE_RECALL_ON_DATA_ACCESS: u32 = 0x0040_0000;
/// Windows: the entry is fetched when it is opened.
pub const FILE_ATTRIBUTE_RECALL_ON_OPEN: u32 = 0x0004_0000;
/// Windows: the data is not available locally.
pub const FILE_ATTRIBUTE_OFFLINE: u32 = 0x0000_1000;
/// Windows: "always keep on this device" (pinned).
pub const FILE_ATTRIBUTE_PINNED: u32 = 0x0008_0000;
/// macOS: `SF_DATALESS`, a file whose content lives with its File Provider.
pub const SF_DATALESS: u32 = 0x4000_0000;

/// Whether these attributes describe an online-only placeholder on `os`.
///
/// - Windows: `RECALL_ON_DATA_ACCESS`, `RECALL_ON_OPEN` or `OFFLINE`.
/// - macOS: `SF_DATALESS`.
/// - Linux: no standard flag. Only inside a known cloud folder (`in_cloud_root`), a file with
///   content but no blocks on disk counts as online-only.
pub fn is_placeholder(os: TargetOs, a: RawAttrs, in_cloud_root: bool) -> bool {
    match os {
        TargetOs::Windows => a.windows_attributes.is_some_and(|w| {
            w & (FILE_ATTRIBUTE_RECALL_ON_DATA_ACCESS
                | FILE_ATTRIBUTE_RECALL_ON_OPEN
                | FILE_ATTRIBUTE_OFFLINE)
                != 0
        }),
        TargetOs::MacOs => a.st_flags.is_some_and(|f| f & SF_DATALESS != 0),
        TargetOs::Linux => in_cloud_root && a.len > 0 && a.disk_bytes == 0,
    }
}

/// What a scan needs to know about one entry.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct FileStat {
    pub len: u64,
    /// Bytes on disk (blocks × 512 on Unix, length elsewhere).
    pub disk: u64,
    pub mtime: Option<i64>,
    pub atime: Option<i64>,
    /// (device, inode) on Unix; `None` where std can't tell (Windows).
    pub dev_ino: Option<(u64, u64)>,
    pub nlink: u64,
    pub is_dir: bool,
    pub is_file: bool,
    pub is_symlink: bool,
    pub attrs: RawAttrs,
}

impl FileStat {
    /// Last opened if the system recorded it later than the last change, else last modified.
    pub fn last_used(&self) -> Option<i64> {
        match (self.atime, self.mtime) {
            (Some(a), Some(m)) => Some(a.max(m)),
            (a, m) => a.or(m),
        }
    }

    /// A placeholder for the host OS's rules (see [`is_placeholder`]).
    pub fn is_placeholder(&self, os: TargetOs, in_cloud_root: bool) -> bool {
        is_placeholder(os, self.attrs, in_cloud_root)
    }
}

fn secs(t: std::io::Result<SystemTime>) -> Option<i64> {
    let t = t.ok()?;
    match t.duration_since(UNIX_EPOCH) {
        Ok(d) => i64::try_from(d.as_secs()).ok(),
        Err(e) => i64::try_from(e.duration().as_secs()).ok().map(|s| -s),
    }
}

/// Open a file to read its content without that counting as a use of it.
///
/// Linux records a read as the file's last access, so every file a scan hashed would look
/// used today in the next one. A file's owner may ask for the read to go unrecorded; for
/// anyone else's file the plain open is all there is.
#[cfg(target_os = "linux")]
pub fn open_unnoticed(path: &Path) -> std::io::Result<std::fs::File> {
    use std::os::unix::fs::OpenOptionsExt;
    let no_atime = i32::try_from(rustix::fs::OFlags::NOATIME.bits()).unwrap_or(0);
    std::fs::File::options()
        .read(true)
        .custom_flags(no_atime)
        .open(path)
        .or_else(|_| std::fs::File::open(path))
}

/// Open a file to read its content without that counting as a use of it.
#[cfg(not(target_os = "linux"))]
pub fn open_unnoticed(path: &Path) -> std::io::Result<std::fs::File> {
    std::fs::File::open(path)
}

/// What names one file on its drive, so two hard links to it count once: `stat`'s device and
/// inode on Unix, and on Windows (where that needs the file opened) its volume and file index.
#[cfg(not(windows))]
pub fn file_id(_path: &Path, stat: &FileStat) -> Option<(u64, u64)> {
    stat.dev_ino
}

/// What names one file on its drive, so two hard links to it count once: `stat`'s device and
/// inode on Unix, and on Windows (where that needs the file opened) its volume and file index.
#[cfg(windows)]
pub fn file_id(path: &Path, stat: &FileStat) -> Option<(u64, u64)> {
    if !stat.is_file {
        return None;
    }
    let handle = winapi_util::Handle::from_path_any(path).ok()?;
    let info = winapi_util::file::information(&handle).ok()?;
    Some((info.volume_serial_number(), info.file_index()))
}

/// Facts from `symlink_metadata`-style metadata.
pub fn stat_of(meta: &Metadata) -> FileStat {
    let ft = meta.file_type();
    let len = meta.len();
    let disk = crate::sizing::actual_size(meta);
    let mut st = FileStat {
        len,
        disk: if ft.is_file() { disk } else { 0 },
        mtime: secs(meta.modified()),
        atime: secs(meta.accessed()),
        dev_ino: None,
        nlink: 1,
        is_dir: ft.is_dir(),
        is_file: ft.is_file(),
        is_symlink: ft.is_symlink(),
        attrs: RawAttrs { windows_attributes: None, st_flags: None, len, disk_bytes: disk },
    };
    platform_fill(meta, &mut st);
    st
}

#[cfg(unix)]
fn platform_fill(meta: &Metadata, st: &mut FileStat) {
    use std::os::unix::fs::MetadataExt;
    st.dev_ino = Some((meta.dev(), meta.ino()));
    st.nlink = meta.nlink();
    #[cfg(target_os = "macos")]
    {
        use std::os::macos::fs::MetadataExt as _;
        st.attrs.st_flags = Some(meta.st_flags());
    }
}

#[cfg(windows)]
fn platform_fill(meta: &Metadata, st: &mut FileStat) {
    use std::os::windows::fs::MetadataExt;
    st.attrs.windows_attributes = Some(meta.file_attributes());
}

#[cfg(not(any(unix, windows)))]
fn platform_fill(_meta: &Metadata, _st: &mut FileStat) {}

/// `stat` without following a final symlink.
pub fn lstat(path: &Path) -> Option<FileStat> {
    std::fs::symlink_metadata(path).ok().map(|m| stat_of(&m))
}

/// Totals for a folder tree.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct Usage {
    /// Bytes on disk; hard links once; placeholders 0.
    pub bytes: u64,
    pub files: u64,
    /// Newest modification time inside (including the root).
    pub newest_mtime: Option<i64>,
    /// Newest "last used" (access or modification) inside.
    pub newest_used: Option<i64>,
}

/// Disk usage of `path` (a file or a folder tree). Symlinks are not followed and count 0.
/// Placeholders (for `os`) count 0. Stops early when `cancel` is set.
pub fn usage(path: &Path, os: TargetOs, cancel: &AtomicBool) -> Usage {
    // A folder is measured with the batched, parallel walker (several times faster than a
    // `stat` per entry). Windows keeps the walk below: its placeholders are told by attributes
    // the fast walker doesn't read.
    #[cfg(unix)]
    if os != TargetOs::Windows
        && let Ok(meta) = std::fs::symlink_metadata(path)
        && meta.is_dir()
    {
        return fast_usage(path, &stat_of(&meta), cancel);
    }
    let mut seen: HashSet<(u64, u64)> = HashSet::new();
    usage_with(path, os, cancel, &mut seen, |_| true)
}

/// [`usage`] of a folder with `fastwalk`. Files' sizes are what's allocated on disk, so an
/// online-only placeholder (no data here) counts 0 as it should; hard links count once. The
/// newest times are the root's own and its files' (the walker doesn't time subfolders).
#[cfg(unix)]
fn fast_usage(root: &Path, root_stat: &FileStat, cancel: &AtomicBool) -> Usage {
    use std::sync::{
        Mutex, PoisonError,
        atomic::{AtomicI64, AtomicU64},
    };

    use fastwalk::{DirAction, FileMeta, WalkError, WalkSink};

    struct Sink<'a> {
        cancel: &'a AtomicBool,
        bytes: AtomicU64,
        files: AtomicU64,
        newest_mtime: AtomicI64,
        newest_used: AtomicI64,
        seen: Mutex<HashSet<(u64, u64)>>,
    }
    impl WalkSink for Sink<'_> {
        fn on_dir_enter(&self, _dir: u64, _parent: u64, _name: &[u8]) -> DirAction {
            DirAction::Recurse
        }
        fn on_file(&self, _parent: u64, _name: &[u8], m: FileMeta) {
            if !m.is_file {
                return;
            }
            self.files.fetch_add(1, Ordering::Relaxed);
            let mtime = i64::try_from(m.mtime).unwrap_or(0);
            let used = mtime.max(i64::try_from(m.atime).unwrap_or(0));
            if mtime > 0 {
                self.newest_mtime.fetch_max(mtime, Ordering::Relaxed);
            }
            if used > 0 {
                self.newest_used.fetch_max(used, Ordering::Relaxed);
            }
            if m.nlink > 1
                && m.inode != 0
                && !self.seen.lock().unwrap_or_else(PoisonError::into_inner).insert((m.dev, m.inode))
            {
                return;
            }
            self.bytes.fetch_add(m.size, Ordering::Relaxed);
        }
        fn on_error(&self, _err: WalkError) {}
        fn cancelled(&self) -> bool {
            self.cancel.load(Ordering::Relaxed)
        }
    }

    let sink = Sink {
        cancel,
        bytes: AtomicU64::new(0),
        files: AtomicU64::new(0),
        newest_mtime: AtomicI64::new(i64::MIN),
        newest_used: AtomicI64::new(i64::MIN),
        seen: Mutex::new(HashSet::new()),
    };
    fastwalk::walk(root, &sink, &fastwalk::WalkOptions::default());
    let newest = |a: &AtomicI64, own: Option<i64>| {
        let found = Some(a.load(Ordering::Relaxed)).filter(|t| *t != i64::MIN);
        match (found, own) {
            (Some(f), Some(o)) => Some(f.max(o)),
            (f, o) => f.or(o),
        }
    };
    Usage {
        bytes: sink.bytes.load(Ordering::Relaxed),
        files: sink.files.load(Ordering::Relaxed),
        newest_mtime: newest(&sink.newest_mtime, root_stat.mtime),
        newest_used: newest(&sink.newest_used, root_stat.last_used()),
    }
}

/// [`usage`] counting only entries `keep` accepts (applied to every entry; rejecting a
/// directory skips its subtree), sharing a hard-link set across calls.
pub fn usage_with(
    path: &Path,
    os: TargetOs,
    cancel: &AtomicBool,
    seen: &mut HashSet<(u64, u64), impl std::hash::BuildHasher>,
    keep: impl Fn(&walkdir::DirEntry) -> bool,
) -> Usage {
    let mut u = Usage::default();
    let walker = walkdir::WalkDir::new(path)
        .follow_links(false)
        .into_iter()
        .filter_entry(|e| e.depth() == 0 || keep(e));
    for entry in walker.flatten() {
        if cancel.load(Ordering::Relaxed) {
            break;
        }
        let Ok(meta) = entry.metadata() else { continue };
        let st = stat_of(&meta);
        bump(&mut u.newest_mtime, st.mtime);
        bump(&mut u.newest_used, st.last_used());
        if !st.is_file {
            continue;
        }
        u.files += 1;
        if st.is_placeholder(os, false) {
            continue;
        }
        if st.nlink > 1
            && let Some(id) = st.dev_ino
            && !seen.insert(id)
        {
            continue;
        }
        u.bytes += st.disk;
    }
    u
}

fn bump(slot: &mut Option<i64>, t: Option<i64>) {
    if let Some(t) = t
        && slot.is_none_or(|s| t > s)
    {
        *slot = Some(t);
    }
}

/// Children of a folder, sorted by name (empty if unreadable).
pub fn children(dir: &Path) -> Vec<std::path::PathBuf> {
    let Ok(rd) = std::fs::read_dir(dir) else { return Vec::new() };
    let mut out: Vec<_> = rd.flatten().map(|e| e.path()).collect();
    out.sort();
    out
}

/// The last path component as text (empty if none).
pub fn name_of(path: &Path) -> String {
    path.file_name().map_or_default(|n| n.to_string_lossy().into_owned())
}

/// Whether `name` ends in `.ext`, ignoring case.
pub fn has_ext(name: &str, ext: &str) -> bool {
    Path::new(name).extension().is_some_and(|e| e.eq_ignore_ascii_case(ext))
}

/// Current time in seconds since the epoch.
pub fn now_secs() -> i64 {
    secs(Ok(SystemTime::now())).unwrap_or(0)
}

/// Seconds in `days` days.
pub fn days(d: u64) -> i64 {
    i64::try_from(d.saturating_mul(86_400)).unwrap_or(i64::MAX)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn placeholder_rules_per_os() {
        let win = RawAttrs {
            windows_attributes: Some(FILE_ATTRIBUTE_RECALL_ON_DATA_ACCESS | 0x20),
            ..RawAttrs::default()
        };
        assert!(is_placeholder(TargetOs::Windows, win, false));
        let win_offline =
            RawAttrs { windows_attributes: Some(FILE_ATTRIBUTE_OFFLINE), ..RawAttrs::default() };
        assert!(is_placeholder(TargetOs::Windows, win_offline, false));
        let win_local =
            RawAttrs { windows_attributes: Some(0x20 | FILE_ATTRIBUTE_PINNED), ..RawAttrs::default() };
        assert!(!is_placeholder(TargetOs::Windows, win_local, false));

        let mac = RawAttrs { st_flags: Some(SF_DATALESS), len: 10, ..RawAttrs::default() };
        assert!(is_placeholder(TargetOs::MacOs, mac, false));
        assert!(!is_placeholder(
            TargetOs::MacOs,
            RawAttrs { st_flags: Some(0), ..RawAttrs::default() },
            true
        ));

        let sparse = RawAttrs { len: 4096, disk_bytes: 0, ..RawAttrs::default() };
        assert!(is_placeholder(TargetOs::Linux, sparse, true));
        assert!(!is_placeholder(TargetOs::Linux, sparse, false), "outside a cloud folder it is just sparse");
    }
}
