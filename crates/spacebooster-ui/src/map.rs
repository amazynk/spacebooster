//! The space map's state: the measured tree, where the user is in it, and the tiles of the
//! folder shown. Pure data; the window turns it into tiles to draw.

use std::path::PathBuf;

use spacebooster_core::find::model::FileType;

use crate::{
    spacetree::{Node, NodeKind},
    treemap::{self, Direction, Rect, Slot},
};

/// Tiles smaller than this many square pixels fold into "smaller items".
pub const MIN_TILE_AREA: f32 = 36.0;
/// At most this many tiles are drawn.
pub const MAX_TILES: usize = 500;

/// Colour and pattern index of a tile (matches the markup's palette and patterns).
pub fn kind_index(kind: NodeKind) -> i32 {
    match kind {
        NodeKind::Folder => 0,
        NodeKind::File(FileType::Video) => 1,
        NodeKind::File(FileType::Picture) => 2,
        NodeKind::File(FileType::Audio) => 3,
        NodeKind::File(FileType::Document) => 4,
        NodeKind::File(FileType::Archive | FileType::DiskImage | FileType::Installer) => 5,
        NodeKind::File(FileType::VirtualMachine | FileType::App) => 6,
        NodeKind::File(FileType::Other | FileType::Folder) | NodeKind::OtherFiles(_) => 7,
    }
}

/// One tile of the folder shown: a child of it, or (inside a big enough folder tile) a
/// grandchild.
#[derive(Debug, Clone, PartialEq)]
pub struct Tile {
    pub rect: Rect,
    pub slot: Slot,
    /// For a grandchild: the child index of the folder it sits in.
    pub inside: Option<usize>,
    /// A folder tile drawn with its contents inside it (and its name in a header strip).
    pub nested: bool,
}

/// Height of the name strip at the top of a folder tile that shows its contents.
pub const HEADER: f32 = 22.0;
/// How far a folder tile's contents sit in from its sides and bottom: the same as its name,
/// so the boxes inside line up under it.
pub const INSET: f32 = 6.0;
/// The margin inside the map, so no tile runs into its rounded corners.
pub const PAD: f32 = 6.0;
/// The gap between tiles, the same everywhere (each tile is drawn half of it smaller).
pub const GAP: f32 = 3.0;
/// Folder tiles at least this big show their contents.
const NEST_MIN: (f32, f32) = (72.0, 56.0);

#[derive(Debug, Default)]
pub struct MapState {
    pub root: Option<Node>,
    /// Child indices from the root to the folder shown.
    pub path: Vec<usize>,
    pub tiles: Vec<Tile>,
    pub selected: Option<usize>,
    /// The selection was chosen (a click or the keys), not just hovered: leaving the map
    /// keeps it.
    pub pinned: bool,
    /// The tile under the pointer while a pinned selection holds the side panel.
    pub hovered: Option<usize>,
    /// Where the pointer last was on the map (a right-click acts on the tile there).
    pub pointer: Option<(f32, f32)>,
    pub size: (f32, f32),
}

impl MapState {
    pub fn set_root(&mut self, root: Option<Node>) {
        self.root = root;
        self.path.clear();
        self.selected = None;
        self.relayout();
    }

    /// Change the tree (fresher sizes coming in) and stay where we were: the same folder open,
    /// the same item selected, found by path (sizes may have reordered them).
    pub fn update(&mut self, change: impl FnOnce(&mut Option<Node>)) {
        let crumbs: Vec<PathBuf> = self.crumbs().iter().map(|n| n.path.clone()).collect();
        let selected = self.selected.and_then(|s| self.node(s)).map(|n| (n.path.clone(), n.is_rest()));
        let inside = self.selected.and_then(|s| self.tiles.get(s)).and_then(|t| t.inside).is_some();
        change(&mut self.root);
        self.path.clear();
        if let Some(mut node) = self.root.as_ref() {
            for want in crumbs.iter().skip(1) {
                let Some(i) = node.children.iter().position(|c| !c.is_rest() && &c.path == want) else {
                    break;
                };
                self.path.push(i);
                node = &node.children[i];
            }
        }
        self.relayout();
        self.selected = selected.and_then(|(path, rest)| {
            (0..self.tiles.len()).find(|i| {
                let t = &self.tiles[*i];
                t.inside.is_some() == inside
                    && match (t.slot, self.node(*i)) {
                        (Slot::Item(_), Some(n)) => !rest && n.path == path,
                        (Slot::Rest(_), _) => rest && self.owner(*i).is_some_and(|o| o.path == path),
                        _ => false,
                    }
            })
        });
    }

    /// The folder shown.
    pub fn current(&self) -> Option<&Node> {
        self.root.as_ref()?.at(&self.path)
    }

    /// Folders from the root to the one shown.
    pub fn crumbs(&self) -> Vec<&Node> {
        let Some(mut node) = self.root.as_ref() else { return Vec::new() };
        let mut out = vec![node];
        for i in &self.path {
            let Some(child) = node.children.get(*i) else { break };
            out.push(child);
            node = child;
        }
        out
    }

    pub fn resize(&mut self, w: f32, h: f32) {
        if (w - self.size.0).abs() < 0.5 && (h - self.size.1).abs() < 0.5 {
            return;
        }
        self.size = (w, h);
        self.relayout();
    }

    pub fn relayout(&mut self) {
        self.hovered = None;
        let bounds = self.bounds();
        let mut tiles: Vec<Tile> = Vec::new();
        if let Some(node) = self.current() {
            let sizes: Vec<u64> = node.children.iter().map(|c| c.size).collect();
            for (slot, rect) in treemap::layout(&sizes, bounds, MIN_TILE_AREA, MAX_TILES / 2) {
                tiles.push(Tile { rect, slot, inside: None, nested: false });
            }
            // A second level inside big folder tiles, within the overall tile budget.
            let mut inner = Vec::new();
            for t in &mut tiles {
                let Slot::Item(c) = t.slot else { continue };
                let Some(child) = node.children.get(c) else { continue };
                let r = t.rect;
                if !child.is_folder() || child.children.is_empty() || r.w < NEST_MIN.0 || r.h < NEST_MIN.1 {
                    continue;
                }
                let area = Rect::new(r.x + INSET, r.y + HEADER, r.w - 2.0 * INSET, r.h - HEADER - INSET);
                let sizes: Vec<u64> = child.children.iter().map(|g| g.size).collect();
                let budget = MAX_TILES.saturating_sub(MAX_TILES / 2 + inner.len()).min(60);
                if budget < 2 {
                    break;
                }
                t.nested = true;
                for (slot, rect) in treemap::layout(&sizes, area, MIN_TILE_AREA, budget) {
                    inner.push(Tile { rect, slot, inside: Some(c), nested: false });
                }
            }
            tiles.extend(inner);
        }
        self.tiles = tiles;
        if self.selected.is_some_and(|s| s >= self.tiles.len()) {
            self.selected = None;
        }
    }

    /// The node behind tile `i` (`None` for "smaller items").
    pub fn node(&self, i: usize) -> Option<&Node> {
        let t = self.tiles.get(i)?;
        let Slot::Item(c) = t.slot else { return None };
        let parent = match t.inside {
            Some(p) => self.current()?.children.get(p)?,
            None => self.current()?,
        };
        parent.children.get(c)
    }

    /// The node a tile's "smaller items" belong to.
    pub fn owner(&self, i: usize) -> Option<&Node> {
        match self.tiles.get(i)?.inside {
            Some(p) => self.current()?.children.get(p),
            None => self.current(),
        }
    }

    /// The tile under a point: the innermost one.
    pub fn tile_at(&self, x: f32, y: f32) -> Option<usize> {
        let inner = self.tiles.iter().position(|t| t.inside.is_some() && t.rect.contains(x, y));
        inner.or_else(|| self.tiles.iter().position(|t| t.inside.is_none() && t.rect.contains(x, y)))
    }

    /// Tiles of the folder itself (not the contents drawn inside folder tiles): what the list
    /// and the arrow keys go through.
    pub fn top_tiles(&self) -> Vec<usize> {
        (0..self.tiles.len()).filter(|i| self.tiles[*i].inside.is_none()).collect()
    }

    /// Tiles the arrow keys go between: every box you can see, so the boxes drawn inside a
    /// folder rather than the folder's frame round them.
    pub fn nav_tiles(&self) -> Vec<usize> {
        (0..self.tiles.len()).filter(|i| !self.tiles[*i].nested).collect()
    }

    /// Move the keyboard cursor to the next box that way; from nothing, start at the top left.
    pub fn step(&mut self, dir: Direction) {
        let nav = self.nav_tiles();
        let rects: Vec<Rect> = nav.iter().map(|i| self.tiles[*i].rect).collect();
        // From a folder's frame (picked in the list), start from the first box inside it.
        let from = self.selected.and_then(|s| {
            nav.iter().position(|i| *i == s).or_else(|| {
                let Slot::Item(c) = self.tiles.get(s)?.slot else { return None };
                nav.iter().position(|i| self.tiles[*i].inside == Some(c))
            })
        });
        let to = match from {
            None => (0..rects.len()).min_by(|a, b| {
                let (ra, rb) = (rects[*a], rects[*b]);
                (ra.x + ra.y).total_cmp(&(rb.x + rb.y))
            }),
            Some(from) => treemap::neighbour(&rects, from, dir).or(Some(from)),
        };
        self.selected = to.map(|k| nav[k]);
        self.pinned = true;
    }

    /// Open the selected folder. Returns whether it did.
    pub fn enter(&mut self) -> bool {
        let Some(sel) = self.selected else { return false };
        let Some(n) = self.node(sel) else { return false };
        if !n.can_open() {
            return false;
        }
        let Some(Tile { slot: Slot::Item(c), inside, .. }) = self.tiles.get(sel).cloned() else {
            return false;
        };
        if let Some(p) = inside {
            self.path.push(p);
        }
        self.path.push(c);
        self.relayout();
        self.selected = self.top_tiles().first().copied();
        true
    }

    /// A click on the map: a folder (or anything drawn inside a folder) opens that folder of
    /// this level, and the rect it had comes back for the zoom; a file is selected and pinned.
    pub fn click(&mut self, x: f32, y: f32) -> Option<Rect> {
        let hit = self.tile_at(x, y)?;
        let top = match self.tiles[hit].inside {
            None => hit,
            Some(p) => self.tiles.iter().position(|t| t.inside.is_none() && t.slot == Slot::Item(p))?,
        };
        let opens = self.node(top).is_some_and(Node::can_open);
        if !opens {
            // A second click on the chosen file lets it go: the panel follows the pointer again.
            if self.pinned && self.selected == Some(hit) {
                self.pinned = false;
            } else {
                self.selected = Some(hit);
                self.pinned = true;
            }
            self.hovered = None;
            return None;
        }
        let from = self.tiles[top].rect;
        self.selected = Some(top);
        self.enter();
        // The open folder itself is what the side panel acts on now.
        self.selected = None;
        self.pinned = false;
        Some(from)
    }

    /// The pointer moved over the map. Until something is chosen the side panel follows it;
    /// after a click it only marks the tile, so the pointer can cross other tiles on its way to
    /// the panel's buttons. Returns whether anything changed.
    pub fn point(&mut self, x: f32, y: f32) -> bool {
        self.pointer = Some((x, y));
        let hit = self.tile_at(x, y);
        if self.pinned {
            let hover = hit.filter(|h| Some(*h) != self.selected);
            let changed = hover != self.hovered;
            self.hovered = hover;
            return changed;
        }
        if hit.is_some() && hit != self.selected {
            self.selected = hit;
            return true;
        }
        false
    }

    /// Choose a tile (from the list beside the map): it holds the side panel like a click.
    pub fn pick(&mut self, index: Option<usize>) {
        self.selected = index;
        self.pinned = index.is_some();
        self.hovered = None;
    }

    /// The tile under the pointer, and whether it's a folder that opens.
    pub fn under_pointer(&self) -> Option<(usize, bool)> {
        let (x, y) = self.pointer?;
        let hit = self.tile_at(x, y)?;
        Some((hit, self.tiles[hit].inside.is_none() && self.node(hit).is_some_and(Node::can_open)))
    }

    /// A single file or folder, not a group of small ones ("1,381 other files").
    pub fn is_real(&self, index: usize) -> bool {
        self.node(index).is_some_and(|n| !n.is_rest())
    }

    /// A right-click: choose the file or folder under the pointer, as a click on a file would
    /// (a folder is chosen too, not opened). Returns whether there was one; a group isn't.
    pub fn pick_at_pointer(&mut self) -> bool {
        let Some((hit, _)) = self.under_pointer() else { return false };
        if !self.is_real(hit) {
            return false;
        }
        self.pick(Some(hit));
        true
    }

    /// The pointer left the map: a hovered (not chosen) selection goes, back to the folder.
    pub fn leave(&mut self) {
        self.hovered = None;
        if !self.pinned {
            self.selected = None;
        }
    }

    /// What the side panel acts on: the selection, or else the open folder (not the top of
    /// the map, which is what's being mapped). Path, size and whether it's a folder.
    pub fn target_path(&self) -> Option<(PathBuf, u64, bool)> {
        if self.selected.is_some() {
            return self.selected_path();
        }
        if self.path.is_empty() {
            return None;
        }
        let n = self.current()?;
        Some((n.path.clone(), n.size, true))
    }

    /// The bounds the tiles are laid out in: the map less its margin.
    pub fn bounds(&self) -> Rect {
        Rect::new(PAD, PAD, (self.size.0 - 2.0 * PAD).max(0.0), (self.size.1 - 2.0 * PAD).max(0.0))
    }

    /// Back to the parent, with the folder we came from selected.
    pub fn up(&mut self) -> bool {
        let Some(child) = self.path.pop() else { return false };
        self.pinned = false;
        self.relayout();
        self.selected = self
            .tiles
            .iter()
            .position(|t| t.inside.is_none() && t.slot == Slot::Item(child))
            .or_else(|| self.top_tiles().first().copied());
        true
    }

    pub fn to_depth(&mut self, depth: usize) {
        if depth < self.path.len() {
            let child = self.path[depth];
            self.path.truncate(depth);
            self.pinned = false;
            self.relayout();
            self.selected = self.tiles.iter().position(|t| t.inside.is_none() && t.slot == Slot::Item(child));
        }
    }

    /// The path of the selected tile, when it is a real file or folder.
    pub fn selected_path(&self) -> Option<(PathBuf, u64, bool)> {
        let n = self.node(self.selected?)?;
        if matches!(n.kind, NodeKind::OtherFiles(_)) {
            return None;
        }
        Some((n.path.clone(), n.size, n.is_folder()))
    }
}

/// How long a zoom in or out takes.
pub const ZOOM_MS: f32 = 180.0;

/// The frame the whole layout is drawn into, `t` (0 to 1) through a zoom that starts with the
/// layout squeezed into `from` (in) or with `from` blown up to fill the bounds (out).
#[must_use]
pub fn zoom_frame(bounds: Rect, from: Rect, zoom_in: bool, t: f32) -> Rect {
    let start = if zoom_in {
        from
    } else {
        // Blow the layout up so that `from` fills the bounds.
        let (sx, sy) = (bounds.w / from.w.max(1.0), bounds.h / from.h.max(1.0));
        Rect::new(bounds.x - from.x * sx, bounds.y - from.y * sy, bounds.w * sx, bounds.h * sy)
    };
    let e = 1.0 - (1.0 - t.clamp(0.0, 1.0)).powi(3);
    let lerp = |a: f32, b: f32| a + (b - a) * e;
    Rect::new(
        lerp(start.x, bounds.x),
        lerp(start.y, bounds.y),
        lerp(start.w, bounds.w),
        lerp(start.h, bounds.h),
    )
}

/// A tile's rect as drawn: half the gap smaller on every side, so gaps are even.
#[must_use]
pub fn drawn(r: Rect) -> Rect {
    let g = GAP / 2.0;
    Rect::new(r.x + g, r.y + g, (r.w - GAP).max(1.0), (r.h - GAP).max(1.0))
}

/// A tile's rect as drawn when the layout (made for `bounds`) is drawn into `frame`.
#[must_use]
pub fn in_frame(r: Rect, bounds: Rect, frame: Rect) -> Rect {
    let (sx, sy) = (frame.w / bounds.w.max(1.0), frame.h / bounds.h.max(1.0));
    Rect::new(frame.x + (r.x - bounds.x) * sx, frame.y + (r.y - bounds.y) * sy, r.w * sx, r.h * sy)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn file(name: &str, size: u64) -> Node {
        Node {
            name: name.into(),
            path: PathBuf::from(format!("/r/{name}")),
            size,
            kind: NodeKind::File(FileType::Other),
            children: Vec::new(),
            measured: 0,
        }
    }

    fn folder(name: &str, children: Vec<Node>) -> Node {
        let size = children.iter().map(|c| c.size).sum();
        Node {
            name: name.into(),
            path: PathBuf::from(format!("/r/{name}")),
            size,
            kind: NodeKind::Folder,
            children,
            measured: 1,
        }
    }

    #[test]
    fn a_click_opens_folders_and_selects_files() {
        let tree = folder(
            "r",
            vec![folder("Videos", vec![file("a.mkv", 600), file("b.mkv", 300)]), file("x.iso", 100)],
        );
        let mut m = MapState::default();
        m.resize(400.0, 300.0);
        m.set_root(Some(tree));
        // Nothing open yet: the panel has nothing to act on (the top is what's mapped).
        assert_eq!(m.target_path(), None);
        let videos = m.tiles[0].rect;
        let iso = m.tiles[1].rect;
        // A click on a video drawn inside the Videos tile opens Videos.
        assert_eq!(m.click(videos.x + 10.0, videos.y + 30.0), Some(videos));
        assert_eq!(m.crumbs().len(), 2);
        assert_eq!(m.selected, None);
        assert_eq!(m.target_path().map(|p| p.0), Some(PathBuf::from("/r/Videos")));
        // A file is selected and stays when the pointer leaves.
        let a = m.tiles[0].rect;
        assert_eq!(m.click(a.x + 5.0, a.y + 5.0), None);
        m.leave();
        assert_eq!(m.target_path().map(|p| p.0), Some(PathBuf::from("/r/a.mkv")));
        // Up, then a hovered tile goes when the pointer leaves.
        assert!(m.up());
        m.selected = m.tile_at(iso.x + 2.0, iso.y + 2.0);
        m.leave();
        assert_eq!(m.selected, None);
    }

    #[test]
    fn a_picked_file_keeps_the_panel_while_the_pointer_crosses_others() {
        let mut m = MapState::default();
        m.resize(400.0, 300.0);
        m.set_root(Some(folder("r", vec![file("a.bin", 500), file("b.bin", 300), file("c.bin", 200)])));
        let files: Vec<usize> =
            m.top_tiles().into_iter().filter(|i| m.node(*i).is_some_and(|n| !n.can_open())).collect();
        assert!(files.len() >= 2, "the test tree has two files at the top");
        let (a, b) = (m.tiles[files[0]].rect, m.tiles[files[1]].rect);
        // Before a click the panel follows the pointer.
        assert!(m.point(b.x + 2.0, b.y + 2.0));
        assert_eq!(m.selected, Some(files[1]));
        // A click picks a; crossing b only marks it.
        assert_eq!(m.click(a.x + 2.0, a.y + 2.0), None);
        assert!(m.point(b.x + 2.0, b.y + 2.0));
        assert_eq!((m.selected, m.hovered), (Some(files[0]), Some(files[1])));
        m.leave();
        assert_eq!((m.selected, m.hovered), (Some(files[0]), None));
        // A second click on a lets go: the panel follows the pointer again.
        assert_eq!(m.click(a.x + 2.0, a.y + 2.0), None);
        assert!(!m.pinned);
        assert!(m.point(b.x + 2.0, b.y + 2.0));
        assert_eq!(m.selected, Some(files[1]));
        // A pick from the list holds it like a click.
        m.pick(Some(files[0]));
        assert!(m.point(b.x + 2.0, b.y + 2.0));
        assert_eq!(m.selected, Some(files[0])); // A right-click chooses the tile under the pointer.
        assert!(m.pick_at_pointer());
        assert_eq!((m.selected, m.pinned), (Some(files[1]), true));
    }

    #[test]
    fn a_right_click_chooses_a_folder_without_opening_it() {
        let mut m = MapState::default();
        m.resize(400.0, 300.0);
        m.set_root(Some(folder(
            "r",
            vec![folder("Videos", vec![file("a.mkv", 600), file("b.mkv", 300)]), file("x.iso", 100)],
        )));
        let videos = m.tiles[0].rect;
        m.point(videos.x + 2.0, videos.y + 2.0);
        assert_eq!(m.under_pointer(), Some((0, true)));
        assert!(m.pick_at_pointer());
        assert!(m.crumbs().len() == 1 && m.pinned);
        assert_eq!(m.target_path().map(|p| p.0), Some(PathBuf::from("/r/Videos")));
    }

    #[test]
    fn arrows_walk_the_boxes_inside_a_big_folder() {
        // As a source tree: target holds two big builds over three small ones; a strip of
        // small folders beside it.
        let target = folder(
            "target",
            vec![
                folder("x86", vec![file("x1", 4300)]),
                folder("arm", vec![file("a1", 4300)]),
                folder("release", vec![file("r1", 520)]),
                folder("dist", vec![file("d1", 300)]),
                folder("macos", vec![file("m1", 300)]),
            ],
        );
        let tree = folder("r", vec![target, folder("crates", vec![file("c1", 170)]), file("app", 60)]);
        let mut m = MapState::default();
        m.resize(880.0, 720.0);
        m.set_root(Some(tree));
        let name = |m: &MapState| m.selected.and_then(|s| m.node(s)).map(|n| n.name.clone());
        m.step(Direction::Right);
        assert_eq!(name(&m).as_deref(), Some("x86"), "starts inside target, not on its frame");
        m.step(Direction::Right);
        assert_eq!(name(&m).as_deref(), Some("arm"));
        m.step(Direction::Down);
        assert!(matches!(name(&m).as_deref(), Some("release" | "dist" | "macos")), "{:?}", name(&m));
        // Left along that row, then on to x86.
        let mut seen = Vec::new();
        for _ in 0..3 {
            m.step(Direction::Left);
            seen.push(name(&m).unwrap_or_default());
        }
        assert!(seen.contains(&"x86".to_string()), "{seen:?}");
        m.step(Direction::Right);
        assert_eq!(name(&m).as_deref(), Some("arm"));
        m.step(Direction::Down);
        m.step(Direction::Up);
        assert_eq!(name(&m).as_deref(), Some("arm"));
        m.step(Direction::Right);
        assert_eq!(name(&m).as_deref(), Some("crates"), "on to the strip beside target");
    }

    #[test]
    fn zooms_start_from_the_tile_and_end_on_the_layout() {
        let b = Rect::new(0.0, 0.0, 400.0, 300.0);
        let tile = Rect::new(200.0, 150.0, 100.0, 75.0);
        // In: the layout starts squeezed into the tile.
        assert_eq!(zoom_frame(b, tile, true, 0.0), tile);
        assert_eq!(zoom_frame(b, tile, true, 1.0), b);
        // Out: the tile we came from starts filling the bounds.
        let f = zoom_frame(b, tile, false, 0.0);
        let drawn = in_frame(tile, b, f);
        assert!((drawn.x).abs() < 1e-3 && (drawn.w - 400.0).abs() < 1e-3 && (drawn.h - 300.0).abs() < 1e-3);
        assert_eq!(zoom_frame(b, tile, false, 1.0), b);
    }

    #[test]
    fn drill_down_and_back() {
        let tree = folder(
            "r",
            vec![folder("Videos", vec![file("a.mkv", 600), file("b.mkv", 300)]), file("x.iso", 100)],
        );
        let mut m = MapState::default();
        m.resize(400.0, 300.0);
        m.set_root(Some(tree));
        // Two tiles, and the two videos drawn inside the Videos tile.
        assert_eq!(m.top_tiles().len(), 2);
        assert_eq!(m.tiles.len(), 4);
        assert!(m.tiles[0].nested);
        assert_eq!(m.crumbs().len(), 1);
        assert!(!m.enter(), "nothing selected");
        // The point at the top of the Videos tile is its header; deeper in is a video.
        let r = m.tiles[0].rect;
        m.selected = m.tile_at(r.x + 4.0, r.y + 4.0);
        assert_eq!(m.selected_path().map(|p| p.0), Some(PathBuf::from("/r/Videos")));
        let inner = m.tile_at(r.x + 10.0, r.y + 30.0);
        assert!(inner.is_some_and(|i| m.tiles[i].inside == Some(0)));
        assert!(m.enter());
        assert_eq!(m.crumbs().iter().map(|n| n.name.as_str()).collect::<Vec<_>>(), ["r", "Videos"]);
        assert_eq!(m.tiles.len(), 2);
        assert!(m.tiles.iter().all(|t| t.inside.is_none() && !t.nested));
        // A file can't be opened as a folder.
        assert!(!m.enter());
        assert!(m.up());
        assert_eq!(m.selected_path().map(|p| p.0), Some(PathBuf::from("/r/Videos")));
        assert!(!m.up());
        // Arrow keys go between the boxes you see: from a video inside Videos, right is the
        // other video, then x.iso.
        m.selected = inner;
        m.step(Direction::Right);
        assert_eq!(m.selected_path().map(|p| p.0), Some(PathBuf::from("/r/b.mkv")));
        m.step(Direction::Right);
        assert_eq!(m.selected_path().map(|p| p.0), Some(PathBuf::from("/r/x.iso")));
        m.step(Direction::Down);
        assert!(m.selected.is_some());
        // Entering a folder shown inside a folder tile goes two levels down.
        m.selected = inner;
        assert!(!m.enter(), "a file isn't a folder");
        m.path = vec![0];
        m.relayout();
        m.to_depth(0);
        assert_eq!(m.path, [] as [usize; 0]);
    }

    #[test]
    fn many_small_files_are_aggregated() {
        let mut children = vec![file("big", 1_000_000)];
        children.extend((0..5_000).map(|i| file(&format!("f{i}"), 1)));
        let mut m = MapState::default();
        m.resize(1000.0, 700.0);
        m.set_root(Some(folder("r", children)));
        assert!(m.tiles.len() <= MAX_TILES);
        assert!(m.tiles.iter().any(|t| matches!(t.slot, Slot::Rest(_))));
        let rest = m.tiles.iter().position(|t| matches!(t.slot, Slot::Rest(_)));
        assert!(rest.is_some_and(|r| m.node(r).is_none()));
        // A right-click on the group has nothing to act on.
        let r = m.tiles[rest.unwrap()].rect;
        m.point(r.x + 1.0, r.y + 1.0);
        assert!(!m.pick_at_pointer());
    }

    #[test]
    fn kinds_have_distinct_patterns() {
        assert_eq!(kind_index(NodeKind::Folder), 0);
        assert_eq!(kind_index(NodeKind::File(FileType::Video)), 1);
        assert_eq!(kind_index(NodeKind::OtherFiles(3)), 7);
    }

    /// Give a test tree real nested paths under `at`.
    fn rooted(mut n: Node, at: &std::path::Path) -> Node {
        n.path = at.to_path_buf();
        n.children = n
            .children
            .into_iter()
            .map(|c| {
                let p = at.join(&c.name);
                rooted(c, &p)
            })
            .collect();
        n
    }

    #[test]
    fn fresher_sizes_keep_the_folder_and_item_in_view() {
        let r = std::path::Path::new("/r");
        let tree = rooted(
            folder(
                "r",
                vec![
                    folder("Videos", vec![file("a.mkv", 600), file("b.mkv", 300)]),
                    folder("Music", vec![file("c.flac", 500)]),
                    file("x.iso", 100),
                ],
            ),
            r,
        );
        let mut m = MapState::default();
        m.resize(400.0, 300.0);
        m.set_root(Some(tree));
        // Into Music, its file selected.
        let music = m.top_tiles().into_iter().find(|i| m.node(*i).is_some_and(|n| n.name == "Music"));
        m.selected = music;
        assert!(m.enter());
        m.selected = m.top_tiles().first().copied();
        assert_eq!(m.node(m.selected.unwrap_or(99)).map(|n| n.name.clone()).as_deref(), Some("c.flac"));
        // Music grows past Videos: the order at the top changes, the view doesn't.
        m.update(|root| {
            if let Some(r) = root.as_mut() {
                r.graft(rooted(
                    folder("Music", vec![file("c.flac", 5_000), file("d.flac", 10)]),
                    &r.path.join("Music"),
                ));
            }
        });
        assert_eq!(m.root.as_ref().map(|r| r.children[0].name.clone()).as_deref(), Some("Music"));
        assert_eq!(m.current().map(|n| n.name.clone()).as_deref(), Some("Music"));
        assert_eq!(m.path, [0]);
        assert_eq!(m.node(m.selected.unwrap_or(99)).map(|n| n.name.clone()).as_deref(), Some("c.flac"));
        // The folder on show gone in the fresher tree: back to where it still exists.
        m.update(|root| *root = Some(rooted(folder("r", vec![file("x.iso", 100)]), r)));
        assert_eq!(m.path, Vec::<usize>::new());
        assert_eq!(m.selected, None);
    }

    #[test]
    fn a_folder_known_only_by_size_opens_to_be_measured() {
        let mut unknown = folder("Unknown", Vec::new());
        unknown.size = 700;
        unknown.measured = 0;
        let mut empty = folder("Empty", Vec::new());
        empty.size = 0;
        let tree = folder("r", vec![unknown, file("x.iso", 300)]);
        let mut m = MapState::default();
        m.resize(400.0, 300.0);
        m.set_root(Some(tree));
        assert!(!empty.can_open(), "a measured empty folder has nothing to open");
        m.selected = m.top_tiles().into_iter().find(|i| m.node(*i).is_some_and(|n| n.name == "Unknown"));
        assert!(m.enter());
        assert_eq!(m.current().map(|n| n.name.clone()).as_deref(), Some("Unknown"));
        assert!(m.tiles.is_empty(), "nothing to draw until it's measured");
    }
}
