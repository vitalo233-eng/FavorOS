//! Finds how far a program has scrolled from two pictures of its window, and joins such pictures
//! into a long one.

/// The width of a picture is looked at in so many parts.
const PARTS: usize = 64;
/// How much a part may differ and still be the same: edges of letters move by parts of a pixel.
const NEAR: u8 = 5;

/// Pixels of a window, RGBA.
#[derive(Clone)]
pub struct Pic {
    pub w: usize,
    pub h: usize,
    pub rgba: std::sync::Arc<Vec<u8>>,
}

impl Pic {
    fn row(&self, y: usize, l: usize, r: usize) -> &[u8] {
        &self.rgba[(y * self.w + l) * 4..(y * self.w + r) * 4]
    }

    fn px(&self, x: usize, y: usize) -> [u8; 4] {
        let i = (y * self.w + x) * 4;
        [self.rgba[i], self.rgba[i + 1], self.rgba[i + 2], self.rgba[i + 3]]
    }

    /// Without `by` pixels at each side.
    pub fn inner(self, by: usize) -> Self {
        if by == 0 || self.w <= by * 2 || self.h <= by * 2 {
            return self;
        }
        let (w, h) = (self.w - by * 2, self.h - by * 2);
        let rgba = (by..by + h).flat_map(|y| self.row(y, by, by + w)).copied().collect();
        Self { w, h, rgba: std::sync::Arc::new(rgba) }
    }
}

/// How bright each part of each row is.
#[derive(Clone)]
pub struct Rows {
    w: usize,
    h: usize,
    parts: Vec<u8>,
}

impl Rows {
    pub fn of(p: &Pic) -> Self {
        let mut parts = Vec::with_capacity(p.h * PARTS);
        for y in 0..p.h {
            for i in 0..PARTS {
                let (a, b) = (i * p.w / PARTS, ((i + 1) * p.w / PARTS).max(i * p.w / PARTS + 1).min(p.w));
                let sum: u32 = p.row(y, a, b).chunks_exact(4).map(|c| u32::from(c[0]) * 2 + u32::from(c[1]) * 5 + u32::from(c[2])).sum();
                parts.push((sum / (8 * (b - a).max(1) as u32)) as u8);
            }
        }
        Self { w: p.w, h: p.h, parts }
    }

    fn row(&self, y: usize) -> &[u8] {
        &self.parts[y * PARTS..(y + 1) * PARTS]
    }
}

/// What of the window scrolls: rows and columns.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Area {
    pub top: usize,
    pub bottom: usize,
    pub left: usize,
    pub right: usize,
}

impl Area {
    pub fn height(&self) -> usize {
        self.bottom - self.top
    }

    pub fn with(self, o: Self) -> Self {
        Self { top: self.top.min(o.top), bottom: self.bottom.max(o.bottom), left: self.left.min(o.left), right: self.right.max(o.right) }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Moved {
    /// It stands where it stood.
    No,
    /// By so many pixels, more than 0: further down in the text.
    By(i32, Area),
    /// Another picture.
    Lost,
}

/// Where the picture `b` is, seen from `a`; `near`: about where it should be.
pub fn moved(a: &Rows, b: &Rows, near: i32) -> Moved {
    if (a.w, a.h) != (b.w, b.h) || a.h < 16 {
        return Moved::Lost;
    }
    // What has changed at all: bars around the text have not.
    let mut changed = vec![false; a.parts.len()];
    let (mut in_row, mut in_part) = (vec![0usize; a.h], [0usize; PARTS]);
    for (i, c) in changed.iter_mut().enumerate() {
        *c = a.parts[i].abs_diff(b.parts[i]) > NEAR;
        if *c {
            in_row[i / PARTS] += 1;
            in_part[i % PARTS] += 1;
        }
    }
    let all: usize = in_row.iter().sum();
    // A blinking cursor, a clock.
    if all < a.h * PARTS / 400 {
        return Moved::No;
    }
    // One part of a few rows alone is the scroll bar or such a thing.
    let wide = in_part.iter().filter(|n| **n > a.h / 200).count();
    let row_counts = |y: &usize| in_row[*y] >= if wide > 4 { 2 } else { 1 };
    let (Some(top), Some(last)) = ((0..a.h).find(row_counts), (0..a.h).rev().find(row_counts)) else { return Moved::No };
    let bottom = last + 1;
    if bottom - top < 16 {
        return Moved::No;
    }
    let some = |n: &usize| *n > (bottom - top) / 200;
    let (Some(l), Some(r)) = (in_part.iter().position(some), in_part.iter().rposition(some)) else { return Moved::No };
    let area = Area { top, bottom, left: l * a.w / PARTS, right: (r + 1) * a.w / PARTS };

    // How well a movement by `d` explains what has changed.
    let score = |d: i32, step: usize| -> f32 {
        let (mut good, mut seen) = (0usize, 0usize);
        for y in (top..bottom).step_by(step) {
            let from = y as i32 + d;
            if from < top as i32 || from >= bottom as i32 {
                continue;
            }
            let (row, was) = (b.row(y), a.row(from as usize));
            for i in l..=r {
                if changed[y * PARTS + i] {
                    seen += 1;
                    good += usize::from(row[i].abs_diff(was[i]) <= NEAR);
                }
            }
        }
        if seen < (r - l + 1) * 4 / step { 0.0 } else { good as f32 / seen as f32 }
    };
    let most = ((bottom - top) as f32 * 0.86) as i32;
    let mut all: Vec<(f32, i32)> = (-most..=most).filter(|d| *d != 0).map(|d| (score(d, 3), d)).collect();
    let best = all.iter().map(|s| s.0).fold(0.0, f32::max);
    all.retain(|s| s.0 >= best - 0.06);
    all.sort_by_key(|s| (s.1 - near).abs());
    all.truncate(80);
    for s in &mut all {
        s.0 = score(s.1, 1);
    }
    let best = all.iter().map(|s| s.0).fold(0.0, f32::max);
    if best < 0.8 {
        return Moved::Lost;
    }
    // Lists of the same rows fit in several places: the one that was asked for.
    let d = all.iter().filter(|s| s.0 > best - 0.01).min_by_key(|s| (s.1 - near).abs()).map_or(0, |s| s.1);
    Moved::By(d, area)
}

/// A picture and how far down the text its upper edge is.
#[derive(Clone)]
pub struct Tile {
    pub at: i32,
    pub pic: Pic,
}

/// The long picture, and where the first tile is in it, from and to.
pub fn join(tiles: &[Tile], area: Area) -> Option<(Pic, (usize, usize))> {
    let first = tiles.first()?;
    let area = with_margins(&first.pic, area);
    let (from, to) = (tiles.iter().map(|t| t.at).min()?, tiles.iter().map(|t| t.at).max()?);
    let (w, h) = (area.right - area.left, (to - from) as usize + area.height());
    let mut order: Vec<&Tile> = tiles.iter().collect();
    order.sort_by_key(|t| t.at);
    let mut rgba = Vec::with_capacity(w * h * 4);
    let mut y = 0;
    for t in order {
        let top = (t.at - from) as usize;
        if top > y {
            // Nothing knows what is between.
            return None;
        }
        for row in y - top..area.height() {
            rgba.extend_from_slice(t.pic.row(area.top + row, area.left, area.right));
            y += 1;
        }
    }
    let start = (first.at - from) as usize;
    Some((Pic { w, h: y, rgba: std::sync::Arc::new(rgba) }, (start, start + area.height())))
}

/// The empty margins of the page belong to it.
fn with_margins(p: &Pic, mut a: Area) -> Area {
    let plain = |x: usize, color: [u8; 4]| (a.top..a.bottom).all(|y| p.px(x, y) == color);
    let (left, right) = (p.px(a.left, a.top), p.px(a.right - 1, a.top));
    let l = (0..a.left).rev().take_while(|x| plain(*x, left)).last().unwrap_or(a.left);
    let r = (a.right..p.w).take_while(|x| plain(*x, right)).last().map_or(a.right, |x| x + 1);
    a.left = l;
    a.right = r;
    a
}

#[cfg(test)]
mod tests {
    use super::*;

    const W: usize = 640;
    const H: usize = 480;

    /// A window: a head of 40, a foot of 30, a list of names at the left 120, a page between with
    /// lines of "text" from `at` on, of `long` pixels in all.
    fn window(at: i32, bar: bool) -> Pic {
        let mut rgba = Vec::with_capacity(W * H * 4);
        for y in 0..H {
            for x in 0..W {
                let page = (40..H - 30).contains(&y) && x >= 120;
                let v = if page {
                    let line = y as i32 - 40 + at;
                    let (n, inside) = (line.div_euclid(22) as u32, line.rem_euclid(22));
                    let word = (x as u32 / 9).wrapping_mul(2_654_435_761).wrapping_add(n.wrapping_mul(40_503)).wrapping_mul(n | 1) >> 7;
                    if bar && x >= W - 6 && (y as i32 - 40 - at / 4).abs() < 40 { 90 } else if x > 160 && x < W - 60 && inside > 5 && inside < 17 && word % 3 != 0 { 20 } else { 250 }
                } else {
                    if (y / 13 + x / 17) % 4 == 0 { 60 } else { 200 }
                };
                rgba.extend([v, v, v, 255]);
            }
        }
        Pic { w: W, h: H, rgba: std::sync::Arc::new(rgba) }
    }

    #[test]
    fn a_scrolled_page_is_found_and_joined() {
        let at = [0, 205, 390, 611, -180];
        let pics: Vec<Pic> = at.iter().map(|a| window(*a, true)).collect();
        let rows: Vec<Rows> = pics.iter().map(Rows::of).collect();
        assert_eq!(moved(&rows[0], &rows[0], 0), Moved::No);
        let mut area = None::<Area>;
        for (a, b) in [(0, 1), (1, 2), (2, 3), (0, 4)] {
            let Moved::By(d, seen) = moved(&rows[a], &rows[b], 200) else { panic!("{a} {b}") };
            assert_eq!(d, at[b] - at[a]);
            assert!(seen.top >= 40 && seen.bottom <= H - 30 && seen.left >= 120, "{seen:?}");
            area = Some(area.map_or(seen, |s| s.with(seen)));
        }
        let area = area.unwrap();
        assert!(area.top < 50 && area.bottom > H - 40, "{area:?}");
        let tiles: Vec<Tile> = at.iter().zip(&pics).map(|(at, pic)| Tile { at: *at, pic: pic.clone() }).collect();
        let (long, (from, to)) = join(&tiles, area).unwrap();
        assert_eq!((from, to - from, long.h), (180, area.height(), 180 + 611 + area.height()));
        // The margin of the page is there, the list of names is not.
        assert_eq!(long.w, W - 120);
        // Every row is that of the page.
        for y in 0..long.h {
            let line = y as i32 + at[4] + area.top as i32 - 40;
            let whole = window(line, false);
            assert_eq!(long.row(y, 0, long.w - 8), whole.row(40, 120, W - 8), "row {y}");
        }
    }

    #[test]
    fn other_pictures_are_not_joined() {
        let (a, mut other) = (window(0, false), window(5000, false));
        assert_eq!(moved(&Rows::of(&a), &Rows::of(&other), 100), Moved::Lost);
        // A blinking cursor is no movement.
        other = a.clone();
        let mut px = (*other.rgba).clone();
        for y in 100..116 {
            px[(y * W + 300) * 4..(y * W + 302) * 4].fill(0);
        }
        other.rgba = std::sync::Arc::new(px);
        assert_eq!(moved(&Rows::of(&a), &Rows::of(&other), 100), Moved::No);
        let tiles = [Tile { at: 0, pic: a.clone() }, Tile { at: 900, pic: a }];
        assert!(join(&tiles, Area { top: 40, bottom: 450, left: 120, right: 640 }).is_none(), "a hole");
    }

    #[test]
    fn rows_that_repeat_go_where_they_were_asked_to() {
        let list = |at: usize| {
            let rgba = (0..H).flat_map(|y| (0..W).flat_map(move |x| {
                let v = if (y + at) % 40 < 20 && (x / 30) % 2 == 0 { 30 } else { 240 };
                [v, v, v, 255]
            }));
            Pic { w: W, h: H, rgba: std::sync::Arc::new(rgba.collect()) }
        };
        assert!(matches!(moved(&Rows::of(&list(0)), &Rows::of(&list(130)), 128), Moved::By(130, _)));
    }
}
