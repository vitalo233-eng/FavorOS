//! Window arrangement for the overview (Super): windows of the current workspace are scaled
//! into rows inside the free area, keeping their aspect ratio and order, never enlarged.
//! The compositor animates real window textures to these rectangles; the Slint layer only
//! draws titles, close buttons and the hover frame on top.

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
}

/// Splits `sizes` (in order) into `rows` consecutive rows with roughly equal total width.
fn split_rows(sizes: &[(f32, f32)], rows: usize) -> Vec<std::ops::Range<usize>> {
    let total: f32 = sizes.iter().map(|s| s.0).sum();
    let target = total / rows as f32;
    let mut out = Vec::with_capacity(rows);
    let mut start = 0;
    let mut acc = 0.0;
    for (i, s) in sizes.iter().enumerate() {
        let remaining_rows = rows - out.len();
        let remaining_items = sizes.len() - i;
        // Close the row when it is full enough, but leave at least one item per later row.
        if i > start && (acc + s.0 / 2.0 > target || remaining_items < remaining_rows) && out.len() + 1 < rows {
            out.push(start..i);
            start = i;
            acc = 0.0;
        }
        acc += s.0;
    }
    out.push(start..sizes.len());
    out
}

/// Arranges windows of the given sizes inside `area` with `gap` between them.
/// Returns one rectangle per window, in the same order.
pub fn arrange(sizes: &[(f32, f32)], area: Rect, gap: f32) -> Vec<Rect> {
    if sizes.is_empty() || area.w <= 0.0 || area.h <= 0.0 {
        return Vec::new();
    }
    let sizes: Vec<(f32, f32)> = sizes.iter().map(|&(w, h)| (w.max(1.0), h.max(1.0))).collect();
    let mut best: Option<(f32, Vec<std::ops::Range<usize>>)> = None;
    for rows in 1..=sizes.len() {
        let ranges = split_rows(&sizes, rows);
        // Scale limited by the widest row and by the sum of row heights.
        let mut scale = 1.0f32;
        let mut height_sum = 0.0;
        for r in &ranges {
            let width: f32 = sizes[r.clone()].iter().map(|s| s.0).sum();
            let gaps = gap * (r.len() as f32 - 1.0);
            scale = scale.min((area.w - gaps).max(1.0) / width);
            height_sum += sizes[r.clone()].iter().map(|s| s.1).fold(0.0, f32::max);
        }
        let vgaps = gap * (ranges.len() as f32 - 1.0);
        scale = scale.min((area.h - vgaps).max(1.0) / height_sum);
        if best.as_ref().is_none_or(|(s, _)| scale > *s * 1.001) {
            best = Some((scale, ranges));
        }
    }
    let (scale, ranges) = best.expect("at least one row");
    let row_heights: Vec<f32> = ranges
        .iter()
        .map(|r| sizes[r.clone()].iter().map(|s| s.1).fold(0.0, f32::max) * scale)
        .collect();
    let total_h: f32 = row_heights.iter().sum::<f32>() + gap * (ranges.len() as f32 - 1.0);
    let mut y = area.y + (area.h - total_h) / 2.0;
    let mut out = vec![Rect::new(0.0, 0.0, 0.0, 0.0); sizes.len()];
    for (r, rh) in ranges.iter().zip(&row_heights) {
        let row_w: f32 = sizes[r.clone()].iter().map(|s| s.0 * scale).sum::<f32>() + gap * (r.len() as f32 - 1.0);
        let mut x = area.x + (area.w - row_w) / 2.0;
        for i in r.clone() {
            let (w, h) = (sizes[i].0 * scale, sizes[i].1 * scale);
            out[i] = Rect::new(x, y + (rh - h) / 2.0, w, h);
            x += w + gap;
        }
        y += rh + gap;
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    fn inside(r: &Rect, a: &Rect) -> bool {
        r.x >= a.x - 0.01 && r.y >= a.y - 0.01 && r.x + r.w <= a.x + a.w + 0.01 && r.y + r.h <= a.y + a.h + 0.01
    }

    fn overlap(a: &Rect, b: &Rect) -> bool {
        a.x < b.x + b.w - 0.01 && b.x < a.x + a.w - 0.01 && a.y < b.y + b.h - 0.01 && b.y < a.y + a.h - 0.01
    }

    #[test]
    fn single_small_window_is_not_enlarged_and_centred() {
        let area = Rect::new(0.0, 100.0, 1600.0, 700.0);
        let r = arrange(&[(800.0, 500.0)], area, 32.0);
        assert_eq!(r[0].w, 800.0);
        assert_eq!(r[0].h, 500.0);
        assert!((r[0].x - 400.0).abs() < 0.01 && (r[0].y - 200.0).abs() < 0.01);
    }

    #[test]
    fn many_windows_fit_without_overlap_and_keep_aspect() {
        let area = Rect::new(40.0, 160.0, 1840.0, 760.0);
        let sizes: Vec<(f32, f32)> = (0..7).map(|i| (900.0 + 120.0 * i as f32, 600.0 + 40.0 * (i % 3) as f32)).collect();
        let r = arrange(&sizes, area, 32.0);
        assert_eq!(r.len(), 7);
        for (i, a) in r.iter().enumerate() {
            assert!(inside(a, &area), "{a:?}");
            assert!(((a.w / a.h) - sizes[i].0 / sizes[i].1).abs() < 0.01);
            for b in &r[i + 1..] {
                assert!(!overlap(a, b), "{a:?} {b:?}");
            }
        }
        // More than one row for seven large windows on a wide screen.
        assert!(r.iter().any(|x| (x.y - r[0].y).abs() > 1.0));
    }

    #[test]
    fn order_is_kept_left_to_right_top_to_bottom() {
        let area = Rect::new(0.0, 0.0, 1000.0, 1000.0);
        let r = arrange(&[(500.0, 500.0); 4], area, 20.0);
        assert!(r[0].x < r[1].x);
        assert!(r[2].y > r[0].y);
    }

    #[test]
    fn empty_input() {
        assert!(arrange(&[], Rect::new(0.0, 0.0, 10.0, 10.0), 4.0).is_empty());
    }
}
