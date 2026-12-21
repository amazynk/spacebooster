//! The space map, remembered: each folder or drive measured, cut down as the walk leaves it
//! ([`crate::spacetree`]), kept between runs so the map opens at once and is only measured
//! again when it's shown and old.
//!
//! Saved as a small binary file next to the settings. A file that can't be read is ignored:
//! the map is measured again.

use std::{
    fs, io,
    path::{Path, PathBuf},
};

use spacebooster_core::find::model::FileType;

use crate::spacetree::{Node, NodeKind};

/// A folder's contents are measured again when shown, once they are this old (seconds).
pub const STALE_AFTER: i64 = 10 * 60;

/// The file the map is kept in, in the settings folder.
pub const FILE_NAME: &str = "spacemap.bin";

const MAGIC: &[u8; 6] = b"SBMAP\x01";

#[derive(Debug, Default, Clone, PartialEq)]
pub struct Store {
    /// Each folder or drive measured from the top; none inside another.
    pub trees: Vec<Node>,
}

impl Store {
    /// What's known of `path`: the folder itself, from whichever tree holds it.
    pub fn get(&self, path: &Path) -> Option<&Node> {
        self.trees.iter().find_map(|t| t.find(path))
    }

    /// Keep a freshly measured folder: into the tree that holds it, or as a tree of its own
    /// (replacing those inside it).
    pub fn put(&mut self, tree: Node) {
        let path = tree.path.clone();
        let known = tree.is_known();
        let holder =
            self.trees.iter().position(|t| t.find(&path).is_some()).or_else(|| {
                self.trees.iter().position(|t| path.parent().is_some_and(|p| t.find(p).is_some()))
            });
        // Grafted when its place is found; kept as a tree of its own otherwise.
        let holder = match holder {
            Some(i)
                if self.trees[i].find(&path).is_some()
                    || path.parent().is_some_and(|p| self.trees[i].find(p).is_some()) =>
            {
                self.trees[i].graft(tree);
                self.trees[i].path.clone()
            }
            _ => {
                self.trees.push(tree);
                path.clone()
            }
        };
        // Trees kept on their own inside a folder now measured are part of it.
        if known {
            self.trees.retain(|t| t.path == holder || !t.path.starts_with(&path));
        }
    }

    /// A cleaned item: its bytes leave `from` and, when it went to the quarantine, arrive in
    /// `to`.
    pub fn moved(&mut self, from: &Path, to: Option<&Path>, bytes: u64) {
        for t in &mut self.trees {
            t.subtract(from, bytes);
            if let Some(to) = to {
                t.add(to, bytes);
            }
        }
    }

    /// Measure `path` again next time it's shown.
    pub fn mark_stale(&mut self, path: &Path) {
        for t in &mut self.trees {
            if path.starts_with(&t.path) {
                t.mark_stale(path);
            }
        }
    }

    pub fn load(path: &Path) -> Self {
        fs::read(path).ok().and_then(|b| decode(&b)).unwrap_or_default()
    }

    /// Write it out, replacing the file whole (a half-written file is never left behind).
    pub fn save(&self, path: &Path) -> io::Result<()> {
        write(path, &encode(self))
    }
}

/// Write an encoded map from a helper thread: saves are numbered as they're asked for, and one
/// older than a save already written is dropped, so overlapping saves never leave an older map.
pub fn write_in_order(path: &Path, bytes: &[u8], number: u64) -> io::Result<()> {
    static LAST: std::sync::Mutex<u64> = std::sync::Mutex::new(0);
    let mut last = LAST.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
    if number < *last {
        return Ok(());
    }
    write(path, bytes)?;
    *last = number;
    Ok(())
}

/// Write an encoded map to `path`, replacing the file whole.
pub fn write(path: &Path, bytes: &[u8]) -> io::Result<()> {
    if let Some(dir) = path.parent() {
        fs::create_dir_all(dir)?;
    }
    let tmp = path.with_extension("tmp");
    fs::write(&tmp, bytes)?;
    fs::rename(&tmp, path)
}

/// Whether a folder's contents need measuring again: never measured, or older than
/// [`STALE_AFTER`].
pub fn is_stale(node: &Node, now: i64) -> bool {
    node.is_folder() && (node.measured == 0 || now - node.measured >= STALE_AFTER)
}

const TYPES: [FileType; 11] = [
    FileType::Video,
    FileType::Audio,
    FileType::Picture,
    FileType::Document,
    FileType::Archive,
    FileType::DiskImage,
    FileType::Installer,
    FileType::VirtualMachine,
    FileType::Folder,
    FileType::App,
    FileType::Other,
];

pub fn encode(store: &Store) -> Vec<u8> {
    let mut out = Vec::new();
    out.extend_from_slice(MAGIC);
    put_u32(&mut out, store.trees.len());
    for t in &store.trees {
        let p = t.path.to_string_lossy();
        put_u32(&mut out, p.len());
        out.extend_from_slice(p.as_bytes());
        node(&mut out, t);
    }
    out
}

fn put_u32(out: &mut Vec<u8>, n: usize) {
    out.extend_from_slice(&u32::try_from(n).unwrap_or(u32::MAX).to_le_bytes());
}

fn node(out: &mut Vec<u8>, n: &Node) {
    let name = n.name.as_bytes();
    let len = name.len().min(usize::from(u16::MAX));
    out.extend_from_slice(&u16::try_from(len).unwrap_or(u16::MAX).to_le_bytes());
    out.extend_from_slice(&name[..len]);
    out.extend_from_slice(&n.size.to_le_bytes());
    match n.kind {
        NodeKind::Folder => out.push(0),
        NodeKind::File(t) => {
            out.push(1);
            out.push(u8::try_from(TYPES.iter().position(|x| *x == t).unwrap_or(10)).unwrap_or(10));
        }
        NodeKind::OtherFiles(c) => {
            out.push(2);
            out.extend_from_slice(&c.to_le_bytes());
        }
    }
    out.extend_from_slice(&n.measured.to_le_bytes());
    put_u32(out, n.children.len());
    for c in &n.children {
        node(out, c);
    }
}

struct Reader<'a> {
    b: &'a [u8],
    at: usize,
}

impl Reader<'_> {
    fn take(&mut self, n: usize) -> Option<&[u8]> {
        let s = self.b.get(self.at..self.at.checked_add(n)?)?;
        self.at += n;
        Some(s)
    }
    fn u8(&mut self) -> Option<u8> {
        self.take(1).map(|s| s[0])
    }
    fn u16(&mut self) -> Option<u16> {
        self.take(2).and_then(|s| s.try_into().ok()).map(u16::from_le_bytes)
    }
    fn u32(&mut self) -> Option<usize> {
        self.take(4)
            .and_then(|s| s.try_into().ok())
            .map(u32::from_le_bytes)
            .and_then(|n| usize::try_from(n).ok())
    }
    fn u64(&mut self) -> Option<u64> {
        self.take(8).and_then(|s| s.try_into().ok()).map(u64::from_le_bytes)
    }
    fn i64(&mut self) -> Option<i64> {
        self.take(8).and_then(|s| s.try_into().ok()).map(i64::from_le_bytes)
    }
}

pub fn decode(b: &[u8]) -> Option<Store> {
    let mut r = Reader { b, at: 0 };
    if r.take(MAGIC.len())? != MAGIC {
        return None;
    }
    let count = r.u32()?;
    let mut trees = Vec::new();
    for _ in 0..count {
        let len = r.u32()?;
        let path = PathBuf::from(String::from_utf8_lossy(r.take(len)?).into_owned());
        let mut t = read_node(&mut r, 0)?;
        t.path = path;
        set_paths(&mut t);
        trees.push(t);
    }
    (r.at == b.len()).then_some(Store { trees })
}

fn read_node(r: &mut Reader<'_>, depth: usize) -> Option<Node> {
    // A corrupt file can't nest without end.
    if depth > 4096 {
        return None;
    }
    let len = usize::from(r.u16()?);
    let name = String::from_utf8_lossy(r.take(len)?).into_owned();
    let size = r.u64()?;
    let kind = match r.u8()? {
        0 => NodeKind::Folder,
        1 => NodeKind::File(*TYPES.get(usize::from(r.u8()?))?),
        2 => NodeKind::OtherFiles(r.u64()?),
        _ => return None,
    };
    let measured = r.i64()?;
    let count = r.u32()?;
    let mut children = Vec::with_capacity(count.min(1024));
    for _ in 0..count {
        children.push(read_node(r, depth + 1)?);
    }
    Some(Node { name, path: PathBuf::new(), size, kind, children, measured })
}

/// Paths aren't saved: a child's is its folder's and its own name, the "smaller items"
/// entry's is the folder's.
fn set_paths(n: &mut Node) {
    let own = n.path.clone();
    for c in &mut n.children {
        c.path = if c.is_rest() { own.clone() } else { own.join(&c.name) };
        set_paths(c);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn file(path: &str, size: u64, t: FileType) -> Node {
        let p = Path::new(path);
        Node {
            name: crate::spacetree::display_name(p),
            path: p.to_path_buf(),
            size,
            kind: NodeKind::File(t),
            children: Vec::new(),
            measured: 0,
        }
    }

    fn folder(path: &str, children: Vec<Node>, measured: i64) -> Node {
        let mut n = Node::folder(Path::new(path), 0);
        n.size = children.iter().map(|c| c.size).sum();
        n.children = children;
        n.measured = measured;
        n
    }

    fn home() -> Node {
        let rest = Node { kind: NodeKind::OtherFiles(12), ..file("/u/me/Downloads", 40, FileType::Other) };
        folder(
            "/u/me",
            vec![
                folder(
                    "/u/me/Downloads",
                    vec![
                        file("/u/me/Downloads/film.mkv", 900, FileType::Video),
                        Node::folder(Path::new("/u/me/Downloads/small"), 60),
                        rest,
                    ],
                    1_000,
                ),
                file("/u/me/ünïcode name.pdf", 300, FileType::Document),
            ],
            1_000,
        )
    }

    #[test]
    fn saved_and_read_back_the_same_with_paths_rebuilt() {
        let store = Store {
            trees: vec![
                home(),
                folder("/Volumes/Disk", vec![file("/Volumes/Disk/a.iso", 5, FileType::DiskImage)], 7),
            ],
        };
        let bytes = encode(&store);
        assert_eq!(decode(&bytes), Some(store.clone()));
        // On disk, through a file, the same.
        let dir = tempfile::tempdir().unwrap_or_else(|e| panic!("{e}"));
        let path = dir.path().join("sub/spacemap.bin");
        store.save(&path).unwrap_or_else(|e| panic!("{e}"));
        assert_eq!(Store::load(&path), store);
        assert!(!path.with_extension("tmp").exists(), "no half-written file left");
        // The "smaller items" entry's path is its folder's.
        let back = decode(&bytes).unwrap_or_default();
        let dl = back.get(Path::new("/u/me/Downloads")).unwrap_or_else(|| panic!("no Downloads"));
        assert_eq!(dl.children[2].path, Path::new("/u/me/Downloads"));
        assert_eq!(dl.children[0].path, Path::new("/u/me/Downloads/film.mkv"));
    }

    #[test]
    fn a_damaged_file_is_ignored() {
        let bytes = encode(&Store { trees: vec![home()] });
        assert_eq!(decode(&bytes[..bytes.len() - 3]), None, "cut short");
        let mut extra = bytes.clone();
        extra.push(0);
        assert_eq!(decode(&extra), None, "trailing bytes");
        assert_eq!(decode(b"SBMAP\x02rest"), None, "another version");
        assert_eq!(decode(b""), None);
        let mut bad = bytes;
        let kind_at = MAGIC.len() + 4 + 4 + "/u/me".len() + 2 + "me".len() + 8;
        bad[kind_at] = 9;
        assert_eq!(decode(&bad), None, "an unknown kind");
        let dir = tempfile::tempdir().unwrap_or_else(|e| panic!("{e}"));
        assert_eq!(Store::load(&dir.path().join("missing.bin")), Store::default());
    }

    #[test]
    fn a_folder_inside_a_kept_tree_is_found_and_updated_in_it() {
        let mut store = Store { trees: vec![home()] };
        assert_eq!(store.get(Path::new("/u/me/Downloads")).map(|n| n.size), Some(1_000));
        assert!(store.get(Path::new("/u/me/Desktop")).is_none());
        assert!(store.get(Path::new("/elsewhere")).is_none());
        // Downloads measured again: it lands inside home, and home's size follows.
        store.put(folder(
            "/u/me/Downloads",
            vec![file("/u/me/Downloads/film.mkv", 100, FileType::Video)],
            2_000,
        ));
        assert_eq!(store.trees.len(), 1);
        assert_eq!(store.get(Path::new("/u/me")).map(|n| n.size), Some(400));
        assert_eq!(store.get(Path::new("/u/me/Downloads")).map(|n| n.measured), Some(2_000));
        // A folder below one known only by size becomes its own tree...
        store.put(folder(
            "/u/me/Downloads/small/inner",
            vec![file("/u/me/Downloads/small/inner/f", 5, FileType::Other)],
            3,
        ));
        assert_eq!(store.trees.len(), 2);
        // ...until the folder holding it is measured: then it's part of that, not kept twice.
        store.put(folder("/u/me/Downloads", vec![folder("/u/me/Downloads/small", Vec::new(), 9)], 9));
        assert_eq!(store.trees.len(), 1, "{:?}", store.trees.iter().map(|t| &t.path).collect::<Vec<_>>());
        store.put(folder("/u/me/Downloads/small/inner", Vec::new(), 3));
        // And when everything around is measured, the one tree.
        store.put(folder("/u", vec![folder("/u/me", Vec::new(), 4)], 4));
        assert_eq!(store.trees.len(), 1);
        assert_eq!(store.trees[0].path, Path::new("/u"));
    }

    #[test]
    fn old_folders_are_stale_and_cleaning_moves_bytes() {
        let n = folder("/x", Vec::new(), 1_000);
        assert!(!is_stale(&n, 1_000 + STALE_AFTER - 1));
        assert!(is_stale(&n, 1_000 + STALE_AFTER));
        assert!(is_stale(&Node::folder(Path::new("/y"), 5), 0), "never measured");
        assert!(!is_stale(&file("/f", 1, FileType::Other), 99_999), "files aren't measured");
        let mut store = Store { trees: vec![home()] };
        store.moved(
            Path::new("/u/me/Downloads/film.mkv"),
            Some(Path::new("/u/me/.spacebooster/quarantine")),
            900,
        );
        assert!(store.get(Path::new("/u/me/Downloads/film.mkv")).is_none());
        assert_eq!(store.get(Path::new("/u/me/Downloads")).map(|n| n.size), Some(100));
        // The quarantine isn't listed: home's own "smaller items" take the bytes, so home's
        // total stays what's on the disk.
        assert_eq!(store.get(Path::new("/u/me")).map(|n| n.size), Some(1_300));
        store.mark_stale(Path::new("/u/me/Downloads"));
        assert_eq!(store.get(Path::new("/u/me/Downloads")).map(|n| n.measured), Some(1));
    }
}
