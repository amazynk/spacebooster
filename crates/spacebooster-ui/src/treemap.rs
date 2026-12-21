//! The space map's layout: squarified treemaps (Bruls, Huizing and van Wijk, 2000).
//!
//! Items are laid out biggest first in rows along the shorter side of the space left; an item
//! joins the current row only while that doesn't make the row's worst aspect ratio worse. The
//! result is rectangles close to squares, which are easy to compare and to click.
//!
//! The map never draws more than a few hundred rectangles: items too small to see are folded
//! into one "smaller items" tile, so the frame cost stays flat however big the folder is.

#![expect(
    clippy::cast_precision_loss,
    reason = "byte counts become pixel areas: far more precision than a pixel needs"
)]

/// A rectangle in pixels.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Rect {
    pub x: f32,
    pub y: f32,
    pub w: f32,
    pub h: f32,
}

impl Rect {
    pub const fn new(x: f32, y: f32, w: f32, h: f32) -> Self {
        Self { x, y, w, h }
    }

    pub fn area(&self) -> f32 {
        self.w * self.h
    }

    /// Longer side over shorter side; 1 for a square.
    pub fn aspect(&self) -> f32 {
        let (a, b) = (self.w.max(self.h), self.w.min(self.h));
        if b <= 0.0 { f32::INFINITY } else { a / b }
    }

    pub fn contains(&self, x: f32, y: f32) -> bool {
        x >= self.x && x < self.x + self.w && y >= self.y && y < self.y + self.h
    }

    pub fn center(&self) -> (f32, f32) {
        (self.x + self.w / 2.0, self.y + self.h / 2.0)
    }
}

/// Lay out `sizes` (biggest first) in `bounds`; one rectangle per size, in the same order.
/// Zero sizes get empty rectangles.
pub fn squarify(sizes: &[u64], bounds: Rect) -> Vec<Rect> {
    let mut out = vec![Rect::new(bounds.x, bounds.y, 0.0, 0.0); sizes.len()];
    let total: f64 = sizes.iter().map(|s| *s as f64).sum();
    if total <= 0.0 || bounds.area() <= 0.0 {
        return out;
    }
    let scale = f64::from(bounds.area()) / total;
    let areas: Vec<f64> = sizes.iter().map(|s| *s as f64 * scale).collect();

    let mut free = bounds;
    let mut start = 0;
    while start < areas.len() {
        if areas[start] <= 0.0 {
            start += 1;
            continue;
        }
        let side = f64::from(free.w.min(free.h));
        // Grow the row while its worst aspect ratio improves.
        let mut end = start + 1;
        let mut row_sum = areas[start];
        let mut worst = worst_aspect(&areas[start..end], row_sum, side);
        while end < areas.len() && areas[end] > 0.0 {
            let next_sum = row_sum + areas[end];
            let next_worst = worst_aspect(&areas[start..=end], next_sum, side);
            if next_worst > worst {
                break;
            }
            row_sum = next_sum;
            worst = next_worst;
            end += 1;
        }
        free = place_row(&areas[start..end], row_sum, free, &mut out[start..end]);
        start = end;
    }
    out
}

/// The worst aspect ratio of a row of `areas` laid along a side of length `side`.
fn worst_aspect(areas: &[f64], sum: f64, side: f64) -> f64 {
    if sum <= 0.0 || side <= 0.0 {
        return f64::INFINITY;
    }
    let (min, max) = areas.iter().fold((f64::INFINITY, 0.0f64), |(lo, hi), a| (lo.min(*a), hi.max(*a)));
    let s2 = side * side;
    let sum2 = sum * sum;
    (s2 * max / sum2).max(sum2 / (s2 * min))
}

/// Place one row along the shorter side of `free`; returns the space left.
#[expect(clippy::cast_possible_truncation, reason = "pixel coordinates fit f32")]
fn place_row(areas: &[f64], sum: f64, free: Rect, out: &mut [Rect]) -> Rect {
    if free.w >= free.h {
        // A column on the left, as wide as the row's area needs.
        let width = if free.h > 0.0 { (sum / f64::from(free.h)) as f32 } else { 0.0 };
        let width = width.min(free.w);
        let mut y = free.y;
        for (a, r) in areas.iter().zip(out.iter_mut()) {
            let h = if sum > 0.0 { (a / sum * f64::from(free.h)) as f32 } else { 0.0 };
            *r = Rect::new(free.x, y, width, h);
            y += h;
        }
        Rect::new(free.x + width, free.y, free.w - width, free.h)
    } else {
        // A row on top.
        let height = if free.w > 0.0 { (sum / f64::from(free.w)) as f32 } else { 0.0 };
        let height = height.min(free.h);
        let mut x = free.x;
        for (a, r) in areas.iter().zip(out.iter_mut()) {
            let w = if sum > 0.0 { (a / sum * f64::from(free.w)) as f32 } else { 0.0 };
            *r = Rect::new(x, free.y, w, height);
            x += w;
        }
        Rect::new(free.x, free.y + height, free.w, free.h - height)
    }
}

/// What a tile shows: one item, or the items folded into "smaller items".
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Slot {
    /// Index into the items passed to [`layout`].
    Item(usize),
    /// This many items, too small to draw one by one.
    Rest(usize),
}

/// Tiles for `sizes` (any order) in `bounds`: items smaller than `min_area` pixels, and any
/// beyond `max_tiles - 1`, fold into one [`Slot::Rest`] tile.
pub fn layout(sizes: &[u64], bounds: Rect, min_area: f32, max_tiles: usize) -> Vec<(Slot, Rect)> {
    let total: u64 = sizes.iter().sum();
    if total == 0 || max_tiles == 0 {
        return Vec::new();
    }
    let mut order: Vec<usize> = (0..sizes.len()).filter(|i| sizes[*i] > 0).collect();
    order.sort_by(|a, b| sizes[*b].cmp(&sizes[*a]).then(a.cmp(b)));
    let px_per_byte = f64::from(bounds.area()) / total as f64;
    let mut shown = Vec::new();
    let mut rest_count = 0usize;
    let mut rest_bytes = 0u64;
    for i in order {
        let area = sizes[i] as f64 * px_per_byte;
        if shown.len() + 1 < max_tiles && area >= f64::from(min_area) && rest_count == 0 {
            shown.push(i);
        } else {
            rest_count += 1;
            rest_bytes += sizes[i];
        }
    }
    // One leftover item is drawn as itself.
    if rest_count == 1 {
        if let Some(last) = (0..sizes.len()).find(|i| sizes[*i] > 0 && !shown.contains(i)) {
            shown.push(last);
        }
        rest_count = 0;
        rest_bytes = 0;
    }
    let mut slots: Vec<(Slot, u64)> = shown.iter().map(|i| (Slot::Item(*i), sizes[*i])).collect();
    if rest_count > 0 {
        slots.push((Slot::Rest(rest_count), rest_bytes));
        slots.sort_by_key(|s| std::cmp::Reverse(s.1));
    }
    let rects = squarify(&slots.iter().map(|s| s.1).collect::<Vec<_>>(), bounds);
    slots.into_iter().map(|s| s.0).zip(rects).collect()
}

/// Which way an arrow key moves.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Direction {
    Left,
    Right,
    Up,
    Down,
}

/// The tile an arrow key moves to from `from`: the nearest one whose centre lies that way,
/// favouring tiles straight ahead over ones off to the side.
pub fn neighbour(rects: &[Rect], from: usize, dir: Direction) -> Option<usize> {
    let cur = *rects.get(from)?;
    let (cx, cy) = cur.center();
    rects
        .iter()
        .enumerate()
        .filter(|(i, r)| *i != from && r.area() > 0.0)
        .filter_map(|(i, r)| {
            // How far past this tile's edge it starts (it must be on that side), how much it
            // runs alongside this tile, and how far off to the side its middle is.
            let (gap, overlap, off) = match dir {
                Direction::Right => (r.x - (cur.x + cur.w), span(cur.y, cur.h, r.y, r.h), r.center().1 - cy),
                Direction::Left => (cur.x - (r.x + r.w), span(cur.y, cur.h, r.y, r.h), r.center().1 - cy),
                Direction::Down => (r.y - (cur.y + cur.h), span(cur.x, cur.w, r.x, r.w), r.center().0 - cx),
                Direction::Up => (cur.y - (r.y + r.h), span(cur.x, cur.w, r.x, r.w), r.center().0 - cx),
            };
            if gap < -1.0 {
                return None;
            }
            // Side by side first, then the nearest, then the most in line.
            let beside: f32 = if overlap > 0.5 { 0.0 } else { 1.0 };
            Some((i, (beside, gap.max(0.0).round(), off.abs())))
        })
        .min_by(|a, b| a.1.0.total_cmp(&b.1.0).then(a.1.1.total_cmp(&b.1.1)).then(a.1.2.total_cmp(&b.1.2)))
        .map(|(i, _)| i)
}

/// How much two spans (start and length) overlap.
fn span(a: f32, al: f32, b: f32, bl: f32) -> f32 {
    ((a + al).min(b + bl) - a.max(b)).max(0.0)
}

#[cfg(test)]
mod tests {
    use super::*;

    const BOUNDS: Rect = Rect::new(10.0, 20.0, 600.0, 400.0);

    fn overlaps(a: &Rect, b: &Rect) -> bool {
        let eps = 0.01;
        a.x + eps < b.x + b.w && b.x + eps < a.x + a.w && a.y + eps < b.y + b.h && b.y + eps < a.y + a.h
    }

    fn check_tiling(sizes: &[u64], rects: &[Rect]) {
        let total: u64 = sizes.iter().sum();
        let area: f32 = rects.iter().map(Rect::area).sum();
        assert!((area - BOUNDS.area()).abs() / BOUNDS.area() < 1e-3, "area {area} vs {}", BOUNDS.area());
        for (i, (s, r)) in sizes.iter().zip(rects).enumerate() {
            let want = *s as f32 / total as f32 * BOUNDS.area();
            assert!(
                (r.area() - want).abs() <= want * 1e-3 + 0.5,
                "tile {i}: area {} wanted {want}",
                r.area()
            );
            assert!(r.x >= BOUNDS.x - 0.01 && r.y >= BOUNDS.y - 0.01, "tile {i} starts outside: {r:?}");
            assert!(
                r.x + r.w <= BOUNDS.x + BOUNDS.w + 0.05 && r.y + r.h <= BOUNDS.y + BOUNDS.h + 0.05,
                "tile {i} ends outside: {r:?}"
            );
        }
        for i in 0..rects.len() {
            for j in i + 1..rects.len() {
                assert!(
                    !overlaps(&rects[i], &rects[j]),
                    "tiles {i} and {j} overlap: {:?} {:?}",
                    rects[i],
                    rects[j]
                );
            }
        }
    }

    #[test]
    fn the_paper_example() {
        // Bruls et al.'s example: 6×4 with 6, 6, 4, 3, 2, 2, 1.
        let sizes = [6, 6, 4, 3, 2, 2, 1];
        let rects = squarify(&sizes, Rect::new(0.0, 0.0, 6.0, 4.0));
        let expected = [
            Rect::new(0.0, 0.0, 3.0, 2.0),
            Rect::new(0.0, 2.0, 3.0, 2.0),
            Rect::new(3.0, 0.0, 12.0 / 7.0, 7.0 / 3.0),
            Rect::new(3.0 + 12.0 / 7.0, 0.0, 9.0 / 7.0, 7.0 / 3.0),
        ];
        for (r, e) in rects.iter().zip(expected) {
            for (a, b) in [(r.x, e.x), (r.y, e.y), (r.w, e.w), (r.h, e.h)] {
                assert!((a - b).abs() < 1e-4, "{r:?} vs {e:?}");
            }
        }
        let total: f32 = rects.iter().map(Rect::area).sum();
        assert!((total - 24.0).abs() < 1e-4);
    }

    #[test]
    fn tiles_cover_the_bounds_without_overlap() {
        for sizes in [
            vec![1_000],
            vec![500, 300, 200],
            vec![9, 8, 7, 6, 5, 4, 3, 2, 1],
            (1..=200).rev().map(|i| i * i).collect::<Vec<u64>>(),
            vec![1_000_000, 1, 1, 1],
        ] {
            let rects = squarify(&sizes, BOUNDS);
            check_tiling(&sizes, &rects);
        }
    }

    #[test]
    fn aspect_ratios_stay_close_to_square() {
        // Equal sizes in a square make squares.
        let rects = squarify(&[1; 16], Rect::new(0.0, 0.0, 400.0, 400.0));
        assert!(rects.iter().all(|r| r.aspect() < 1.01), "{rects:?}");
        // A realistic spread: the median tile is far squarer than slicing into strips.
        let sizes: Vec<u64> = (1..=60).rev().map(|i| i * 37 % 101 + i * 10).collect();
        let mut sizes = sizes;
        sizes.sort_unstable_by(|a, b| b.cmp(a));
        let rects = squarify(&sizes, BOUNDS);
        let mut aspects: Vec<f32> = rects.iter().map(Rect::aspect).collect();
        aspects.sort_by(f32::total_cmp);
        let median = aspects[aspects.len() / 2];
        assert!(median < 2.0, "median aspect {median}");
        let strips = sizes.iter().map(|s| {
            let w = *s as f32 / sizes.iter().sum::<u64>() as f32 * BOUNDS.w;
            Rect::new(0.0, 0.0, w, BOUNDS.h).aspect()
        });
        let mut strips: Vec<f32> = strips.collect();
        strips.sort_by(f32::total_cmp);
        assert!(median * 10.0 < strips[strips.len() / 2]);
    }

    #[test]
    fn zero_and_empty_inputs() {
        assert_eq!(squarify(&[], BOUNDS).len(), 0);
        assert!(squarify(&[0, 0], BOUNDS).iter().all(|r| r.area() == 0.0));
        let rects = squarify(&[5, 0, 5], BOUNDS);
        assert_eq!(rects[1].area(), 0.0);
        assert!((rects[0].area() + rects[2].area() - BOUNDS.area()).abs() < 0.1);
        assert_eq!(layout(&[], BOUNDS, 1.0, 10).len(), 0);
    }

    #[test]
    fn small_items_fold_into_one_tile() {
        let mut sizes = vec![1_000_000u64, 500_000, 250_000];
        sizes.extend(std::iter::repeat_n(1, 5_000));
        let tiles = layout(&sizes, BOUNDS, 64.0, 400);
        assert_eq!(tiles.len(), 4);
        let rest: Vec<_> =
            tiles.iter().filter_map(|(s, _)| if let Slot::Rest(n) = s { Some(*n) } else { None }).collect();
        assert_eq!(rest, [5_000]);
        let area: f32 = tiles.iter().map(|t| t.1.area()).sum();
        assert!((area - BOUNDS.area()).abs() < 1.0);
        // The tile cap holds even when every item is big enough to see.
        let many: Vec<u64> = (0..5_000).map(|i| 1_000 + i).collect();
        let tiles = layout(&many, Rect::new(0.0, 0.0, 4_000.0, 4_000.0), 1.0, 500);
        assert_eq!(tiles.len(), 500);
        assert!(matches!(tiles.iter().find(|t| matches!(t.0, Slot::Rest(_))), Some((Slot::Rest(4_501), _))));
        // A single leftover is drawn as itself.
        let tiles = layout(&[100, 100, 1], BOUNDS, 0.0, 3);
        assert!(tiles.iter().all(|t| matches!(t.0, Slot::Item(_))));
        assert_eq!(tiles.len(), 3);
    }

    #[test]
    fn layout_of_5000_items_is_quick() {
        let sizes: Vec<u64> = (0..5_000u64).map(|i| (i * 7_919) % 100_003 + 1).collect();
        let started = std::time::Instant::now();
        let tiles = layout(&sizes, Rect::new(0.0, 0.0, 1_200.0, 800.0), 30.0, 600);
        let took = started.elapsed();
        assert!(tiles.len() <= 600);
        assert!(took < std::time::Duration::from_millis(50), "{took:?}");
    }

    #[test]
    fn arrow_keys_move_to_the_nearest_tile_that_way() {
        // A 2×2 grid.
        let rects = [
            Rect::new(0.0, 0.0, 10.0, 10.0),
            Rect::new(10.0, 0.0, 10.0, 10.0),
            Rect::new(0.0, 10.0, 10.0, 10.0),
            Rect::new(10.0, 10.0, 10.0, 10.0),
        ];
        assert_eq!(neighbour(&rects, 0, Direction::Right), Some(1));
        assert_eq!(neighbour(&rects, 0, Direction::Down), Some(2));
        assert_eq!(neighbour(&rects, 3, Direction::Left), Some(2));
        assert_eq!(neighbour(&rects, 3, Direction::Up), Some(1));
        assert_eq!(neighbour(&rects, 0, Direction::Left), None);
        assert_eq!(neighbour(&rects, 9, Direction::Left), None);
    }
}
