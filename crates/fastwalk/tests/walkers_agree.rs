//! Property test: every native walker built for this platform reports the same tree as the
//! safe `std::fs` fallback walker.
//!
//! Random trees mix regular files of many sizes (including empty and sparse ones), nested and
//! empty directories, wide directories (more files than two io_uring batches, which the Linux
//! walker splits across threads), hard links, symlinks to files and directories (never
//! followed, never reported), and awkward names. For each tree, each walker's files are
//! compared as a multiset of (path, allocated size, kind, mtime) and its directories as a set
//! of paths.

#![allow(clippy::unwrap_used, clippy::expect_used, reason = "test")]

use std::{
    collections::{BTreeMap, BTreeSet, HashMap},
    fs,
    path::Path,
    sync::Mutex,
};

use fastwalk::{DirAction, FileMeta, WalkError, WalkOptions, WalkSink};
use proptest::{collection::btree_map, prelude::*};

/// One entry of a generated tree.
#[derive(Debug, Clone)]
enum Node {
    /// A regular file of `len` bytes; `sparse` writes only the last byte.
    File {
        len: u64,
        sparse: bool,
    },
    /// A second name for the first regular file created in the tree.
    HardLink,
    /// A symlink, to the tree's first file (`to_dir == false`) or to the root (`true`).
    #[cfg_attr(windows, allow(dead_code, reason = "symlinks need privileges on Windows"))]
    Symlink {
        to_dir: bool,
    },
    Dir(BTreeMap<String, Self>),
}

fn name() -> impl Strategy<Value = String> {
    prop_oneof![
        "[a-z]{1,8}",
        "[A-Za-z0-9 ._-]{1,16}"
            // `.`/`..` aren't names; Windows drops a trailing dot or space.
            .prop_filter("a valid file name", |n| n != "." && n != ".." && !n.ends_with(['.', ' '])),
        Just("node_modules".to_owned()),
        Just("ünïcödé 日本".to_owned()),
        Just(".hidden".to_owned()),
    ]
    // macOS and Windows file systems are usually case-insensitive: keep sibling names distinct.
    .prop_map(|n| if cfg!(target_os = "linux") { n } else { n.to_lowercase() })
}

fn leaf() -> impl Strategy<Value = Node> {
    prop_oneof![
        8 => (0u64..70_000, Just(false)).prop_map(|(len, sparse)| Node::File { len, sparse }),
        1 => (1u64 << 20..8u64 << 20).prop_map(|len| Node::File { len, sparse: true }),
        1 => Just(Node::HardLink),
        1 => any::<bool>().prop_map(|to_dir| Node::Symlink { to_dir }),
        1 => Just(Node::Dir(BTreeMap::new())),
    ]
}

fn tree() -> impl Strategy<Value = BTreeMap<String, Node>> {
    let node = leaf().prop_recursive(4, 120, 12, |inner| {
        prop_oneof![
            btree_map(name(), inner, 0..12).prop_map(Node::Dir),
            // A wide directory: more files than two batches of the smallest queue depth.
            btree_map("f[0-9]{1,4}", (0u64..5_000).prop_map(|len| Node::File { len, sparse: false }), 20..60)
                .prop_map(Node::Dir),
        ]
    });
    btree_map(name(), node, 0..12)
}

/// Create `entries` under `dir`. `first_file` is the target of hard links and file symlinks.
fn build(
    root: &Path,
    dir: &Path,
    entries: &BTreeMap<String, Node>,
    first_file: &mut Option<std::path::PathBuf>,
) {
    for (name, node) in entries {
        let path = dir.join(name);
        match node {
            Node::File { len, sparse } => {
                let f = fs::File::create(&path).unwrap();
                if *sparse && *len > 0 {
                    use std::io::{Seek, SeekFrom, Write};
                    let mut f = f;
                    f.seek(SeekFrom::Start(len - 1)).unwrap();
                    f.write_all(b"x").unwrap();
                } else {
                    use std::io::Write;
                    let mut f = f;
                    f.write_all(&vec![b'a'; usize::try_from(*len).unwrap()]).unwrap();
                }
                first_file.get_or_insert(path);
            }
            Node::HardLink => {
                if let Some(target) = first_file.as_ref() {
                    fs::hard_link(target, &path).unwrap();
                }
            }
            Node::Symlink { to_dir } => {
                #[cfg(unix)]
                {
                    let target = if *to_dir { Some(root.to_path_buf()) } else { first_file.clone() };
                    if let Some(target) = target {
                        std::os::unix::fs::symlink(target, &path).unwrap();
                    }
                }
                #[cfg(not(unix))]
                let _ = (root, to_dir);
            }
            Node::Dir(children) => {
                fs::create_dir(&path).unwrap();
                build(root, &path, children, first_file);
            }
        }
    }
}

/// Records what a walk reported, keyed by the walker's own directory ids.
#[derive(Default)]
struct Recorder {
    dirs: Mutex<HashMap<u64, (u64, Vec<u8>)>>,
    files: Mutex<Vec<(u64, Vec<u8>, FileMeta)>>,
    errors: Mutex<Vec<String>>,
}

impl WalkSink for Recorder {
    fn on_dir_enter(&self, dir_id: u64, parent_id: u64, name: &[u8]) -> DirAction {
        self.dirs.lock().unwrap().insert(dir_id, (parent_id, name.to_vec()));
        DirAction::Recurse
    }

    fn on_file(&self, parent_id: u64, name: &[u8], meta: FileMeta) {
        self.files.lock().unwrap().push((parent_id, name.to_vec(), meta));
    }

    fn on_error(&self, err: WalkError) {
        self.errors.lock().unwrap().push(err.to_string());
    }

    fn cancelled(&self) -> bool {
        false
    }
}

/// What a walk saw, independent of directory ids and callback order.
#[derive(Debug, PartialEq, Eq)]
struct Seen {
    dirs: BTreeSet<Vec<u8>>,
    /// (relative path, allocated size, is_file, mtime) with multiplicity.
    files: BTreeMap<(Vec<u8>, u64, bool, u64), usize>,
    errors: Vec<String>,
}

impl Recorder {
    fn into_seen(self) -> Seen {
        let dirs = self.dirs.into_inner().unwrap();
        let path_of = |mut id: u64| {
            let mut parts = Vec::new();
            while id != 0 {
                let (parent, name) = &dirs[&id];
                parts.push(name.clone());
                id = *parent;
            }
            parts.reverse();
            parts.join(&b'/')
        };
        let files = self.files.into_inner().unwrap();
        let mut seen_files = BTreeMap::new();
        for (parent, name, meta) in files {
            let mut path = path_of(parent);
            if !path.is_empty() {
                path.push(b'/');
            }
            path.extend_from_slice(&name);
            // Windows reports times through `FILETIME`, the fallback through `SystemTime`;
            // compare them on Unix only, where both are whole seconds from the same stat.
            let mtime = if cfg!(unix) { meta.mtime } else { 0 };
            *seen_files.entry((path, meta.size, meta.is_file, mtime)).or_insert(0) += 1;
        }
        Seen {
            dirs: dirs.keys().filter(|&&id| id != 0).map(|&id| path_of(id)).collect(),
            files: seen_files,
            errors: self.errors.into_inner().unwrap(),
        }
    }
}

type Walker = fn(&Path, &Recorder, &WalkOptions<'_>);

/// The native walkers built for this platform, by name.
fn native_walkers() -> Vec<(&'static str, Walker)> {
    let mut walkers: Vec<(&'static str, Walker)> = vec![("dispatch", |r, s, o| fastwalk::walk(r, s, o))];
    #[cfg(all(target_os = "linux", target_env = "gnu"))]
    if fastwalk::linux::is_supported() {
        walkers.push(("linux io_uring", |r, s, o| fastwalk::linux::walk(r, s, o)));
    }
    #[cfg(target_os = "macos")]
    if fastwalk::macos::is_supported() {
        walkers.push(("macos getattrlistbulk", |r, s, o| fastwalk::macos::walk(r, s, o)));
    }
    #[cfg(windows)]
    if fastwalk::windows::is_supported() {
        walkers.push(("windows FindFirstFileExW", |r, s, o| fastwalk::windows::walk(r, s, o)));
    }
    #[cfg(unix)]
    walkers.push(("bsd fstatat", |r, s, o| fastwalk::bsd::walk(r, s, o)));
    walkers
}

fn walk_with(walker: Walker, root: &Path, queue_depth: u32) -> Seen {
    let recorder = Recorder::default();
    let opts = WalkOptions { iouring_queue_depth: Some(queue_depth), ..WalkOptions::default() };
    walker(root, &recorder, &opts);
    recorder.into_seen()
}

proptest! {
    #![proptest_config(ProptestConfig { cases: 48, ..ProptestConfig::default() })]

    #[test]
    fn native_walkers_match_the_fallback(entries in tree(), queue_depth in prop_oneof![Just(8u32), Just(256)]) {
        let tmp = tempfile::tempdir().unwrap();
        let root = tmp.path().join("root");
        fs::create_dir(&root).unwrap();
        build(&root, &root, &entries, &mut None);

        let expected = walk_with(fastwalk::fallback::walk, &root, queue_depth);
        prop_assert!(expected.errors.is_empty(), "fallback errors: {:?}", expected.errors);
        for (name, walker) in native_walkers() {
            let seen = walk_with(walker, &root, queue_depth);
            prop_assert_eq!(&seen, &expected, "{} disagrees with the fallback walker", name);
        }
    }
}

/// Non-UTF-8 names are bytes on Unix; every walker passes them through unchanged.
#[cfg(unix)]
#[test]
fn non_utf8_names_match_the_fallback() {
    use std::{ffi::OsStr, os::unix::ffi::OsStrExt};

    let tmp = tempfile::tempdir().unwrap();
    let root = tmp.path().join("root");
    let odd = OsStr::from_bytes(b"caf\xe9 \xff\xfe");
    // Some filesystems only take UTF-8 names (APFS refuses these with "Illegal byte
    // sequence"); there the names can't exist, so there's nothing to compare.
    if let Err(e) = fs::create_dir_all(root.join(odd).join(odd)) {
        if e.raw_os_error() == Some(libc_eilseq()) {
            eprintln!("skipped: this filesystem refuses non-UTF-8 names ({e})");
            return;
        }
        panic!("creating the folders failed: {e}");
    }
    fs::write(root.join(odd).join(odd).join(odd), b"bytes").unwrap();
    fs::write(root.join(odd).join("plain"), b"").unwrap();

    let expected = walk_with(fastwalk::fallback::walk, &root, 256);
    assert_eq!(expected.files.len(), 2);
    for (name, walker) in native_walkers() {
        assert_eq!(walk_with(walker, &root, 256), expected, "{name} disagrees with the fallback walker");
    }
}

/// `EILSEQ`, "Illegal byte sequence": 92 on macOS and the BSDs, 84 on Linux.
#[cfg(unix)]
const fn libc_eilseq() -> i32 {
    if cfg!(any(
        target_os = "macos",
        target_os = "ios",
        target_os = "freebsd",
        target_os = "openbsd",
        target_os = "netbsd"
    )) {
        92
    } else {
        84
    }
}

#[cfg(unix)]
type PairWalker = fn(&Path, &Pairs, &WalkOptions<'_>);

#[cfg(unix)]
/// Counts folders entered and left, by id.
#[derive(Default)]
struct Pairs {
    entered: Mutex<BTreeSet<u64>>,
    left: Mutex<BTreeSet<u64>>,
}

#[cfg(unix)]
impl WalkSink for Pairs {
    fn on_dir_enter(&self, dir_id: u64, _parent_id: u64, _name: &[u8]) -> DirAction {
        self.entered.lock().unwrap().insert(dir_id);
        DirAction::Recurse
    }
    fn on_file(&self, _parent_id: u64, _name: &[u8], _meta: FileMeta) {}
    fn on_dir_exit(&self, dir_id: u64) {
        self.left.lock().unwrap().insert(dir_id);
    }
    fn on_error(&self, _err: WalkError) {}
    fn cancelled(&self) -> bool {
        false
    }
}

/// Every walker leaves every folder it entered, one it can't open too: the space map adds a
/// folder up once all its parts are done, and one never left kept a whole drive at 0 bytes.
#[cfg(unix)]
#[test]
fn every_folder_entered_is_left_even_when_unreadable() {
    use std::os::unix::fs::PermissionsExt;

    let tmp = tempfile::tempdir().unwrap();
    let root = tmp.path().join("root");
    fs::create_dir_all(root.join("open/inner")).unwrap();
    fs::create_dir_all(root.join("locked/hidden")).unwrap();
    fs::write(root.join("open/inner/file"), b"data").unwrap();
    fs::set_permissions(root.join("locked"), fs::Permissions::from_mode(0o000)).unwrap();

    let mut walkers: Vec<(&str, PairWalker)> = vec![
        ("dispatch", |r, s, o| fastwalk::walk(r, s, o)),
        ("fallback", |r, s, o| fastwalk::fallback::walk(r, s, o)),
        ("bsd fstatat", |r, s, o| fastwalk::bsd::walk(r, s, o)),
    ];
    #[cfg(all(target_os = "linux", target_env = "gnu"))]
    if fastwalk::linux::is_supported() {
        walkers.push(("linux io_uring", |r, s, o| fastwalk::linux::walk(r, s, o)));
    }
    #[cfg(target_os = "macos")]
    if fastwalk::macos::is_supported() {
        walkers.push(("macos getattrlistbulk", |r, s, o| fastwalk::macos::walk(r, s, o)));
    }
    for (name, walker) in walkers {
        let pairs = Pairs::default();
        walker(&root, &pairs, &WalkOptions::default());
        let entered = pairs.entered.into_inner().unwrap();
        let left = pairs.left.into_inner().unwrap();
        // The root, `open`, `open/inner` and `locked` (entered, then found unreadable).
        assert!(entered.len() >= 4, "{name} entered {entered:?}");
        assert_eq!(left, entered, "{name} entered folders it never left");
    }
    fs::set_permissions(root.join("locked"), fs::Permissions::from_mode(0o755)).unwrap();
}
