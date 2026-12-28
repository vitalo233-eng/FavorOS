use smithay::{
    input::pointer::CursorIcon,
    utils::{Logical, Point, Rectangle, Size},
};

use crate::shell::ResizeEdge;

/// Edge trigger distance in logical pixels for drag-to-snap.
pub const SNAP_EDGE_THRESHOLD: f64 = 20.0;
/// Corner band size in logical pixels for quarter-screen snapping.
pub const SNAP_CORNER_SIZE: f64 = 96.0;
/// Total resize border thickness in logical pixels (8 px zone).
pub const RESIZE_BORDER_PX: i32 = 8;
/// Corner hit zone size in logical pixels for diagonal resize.
pub const RESIZE_CORNER_PX: i32 = 16;

/// Target region for window edge/corner snapping.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SnapZone {
    Left,
    Right,
    TopLeft,
    TopRight,
    BottomLeft,
    BottomRight,
    Maximize,
    LeftThird,
    CenterThird,
    RightThird,
    LeftTwoThirds,
    RightTwoThirds,
}

impl SnapZone {
    pub fn as_str(self) -> &'static str {
        match self {
            SnapZone::Left => "left",
            SnapZone::Right => "right",
            SnapZone::TopLeft => "top-left",
            SnapZone::TopRight => "top-right",
            SnapZone::BottomLeft => "bottom-left",
            SnapZone::BottomRight => "bottom-right",
            SnapZone::Maximize => "maximize",
            SnapZone::LeftThird => "left-third",
            SnapZone::CenterThird => "center-third",
            SnapZone::RightThird => "right-third",
            SnapZone::LeftTwoThirds => "left-two-thirds",
            SnapZone::RightTwoThirds => "right-two-thirds",
        }
    }

    pub fn parse(s: &str) -> Option<Self> {
        match s.trim().to_ascii_lowercase().as_str() {
            "left" => Some(SnapZone::Left),
            "right" => Some(SnapZone::Right),
            "top-left" | "topleft" => Some(SnapZone::TopLeft),
            "top-right" | "topright" => Some(SnapZone::TopRight),
            "bottom-left" | "bottomleft" => Some(SnapZone::BottomLeft),
            "bottom-right" | "bottomright" => Some(SnapZone::BottomRight),
            "maximize" | "top" | "full" => Some(SnapZone::Maximize),
            "left-third" => Some(SnapZone::LeftThird),
            "center-third" => Some(SnapZone::CenterThird),
            "right-third" => Some(SnapZone::RightThird),
            "left-two-thirds" => Some(SnapZone::LeftTwoThirds),
            "right-two-thirds" => Some(SnapZone::RightTwoThirds),
            _ => None,
        }
    }
}

/// Logical tiling / maximized state of a window.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum WindowSnapState {
    #[default]
    Floating,
    Snapped(SnapZone),
    Maximized,
}

impl WindowSnapState {
    pub fn as_str(self) -> &'static str {
        match self {
            WindowSnapState::Floating => "floating",
            WindowSnapState::Snapped(zone) => zone.as_str(),
            WindowSnapState::Maximized => "maximized",
        }
    }

    pub fn is_tiled_or_maximized(self) -> bool {
        !matches!(self, WindowSnapState::Floating)
    }
}

/// Detect which snap zone (if any) the pointer is triggering inside `work_area`.
pub fn detect_snap_zone(
    cursor: Point<f64, Logical>,
    work_area: Rectangle<i32, Logical>,
) -> Option<SnapZone> {
    if work_area.size.w <= 0 || work_area.size.h <= 0 {
        return None;
    }

    let left = work_area.loc.x as f64;
    let top = work_area.loc.y as f64;
    let right = (work_area.loc.x + work_area.size.w) as f64;
    let bottom = (work_area.loc.y + work_area.size.h) as f64;

    let corner_x = SNAP_CORNER_SIZE.min(work_area.size.w as f64 * 0.25);
    let corner_y = SNAP_CORNER_SIZE.min(work_area.size.h as f64 * 0.25);

    let near_left = cursor.x <= left + SNAP_EDGE_THRESHOLD;
    let near_right = cursor.x >= right - SNAP_EDGE_THRESHOLD;
    let near_top = cursor.y <= top + SNAP_EDGE_THRESHOLD;
    let near_bottom = cursor.y >= bottom - SNAP_EDGE_THRESHOLD;

    if near_left {
        if cursor.y <= top + corner_y {
            Some(SnapZone::TopLeft)
        } else if cursor.y >= bottom - corner_y {
            Some(SnapZone::BottomLeft)
        } else {
            Some(SnapZone::Left)
        }
    } else if near_right {
        if cursor.y <= top + corner_y {
            Some(SnapZone::TopRight)
        } else if cursor.y >= bottom - corner_y {
            Some(SnapZone::BottomRight)
        } else {
            Some(SnapZone::Right)
        }
    } else if near_top {
        if cursor.x <= left + corner_x {
            Some(SnapZone::TopLeft)
        } else if cursor.x >= right - corner_x {
            Some(SnapZone::TopRight)
        } else {
            Some(SnapZone::Maximize)
        }
    } else if near_bottom {
        if cursor.x <= left + corner_x {
            Some(SnapZone::BottomLeft)
        } else if cursor.x >= right - corner_x {
            Some(SnapZone::BottomRight)
        } else {
            None
        }
    } else {
        None
    }
}

/// Compute the target logical rectangle for `zone` inside `work_area`.
pub fn snap_rect(zone: SnapZone, work_area: Rectangle<i32, Logical>) -> Rectangle<i32, Logical> {
    let x = work_area.loc.x;
    let y = work_area.loc.y;
    let w = work_area.size.w.max(1);
    let h = work_area.size.h.max(1);

    let left_w = w / 2;
    let right_w = w - left_w;
    let top_h = h / 2;
    let bottom_h = h - top_h;

    match zone {
        SnapZone::Left => Rectangle::new((x, y).into(), (left_w.max(1), h).into()),
        SnapZone::Right => Rectangle::new((x + left_w, y).into(), (right_w.max(1), h).into()),
        SnapZone::TopLeft => Rectangle::new((x, y).into(), (left_w.max(1), top_h.max(1)).into()),
        SnapZone::TopRight => Rectangle::new((x + left_w, y).into(), (right_w.max(1), top_h.max(1)).into()),
        SnapZone::BottomLeft => {
            Rectangle::new((x, y + top_h).into(), (left_w.max(1), bottom_h.max(1)).into())
        }
        SnapZone::BottomRight => {
            Rectangle::new((x + left_w, y + top_h).into(), (right_w.max(1), bottom_h.max(1)).into())
        }
        SnapZone::Maximize => Rectangle::new((x, y).into(), (w, h).into()),
        SnapZone::LeftThird => Rectangle::new((x, y).into(), ((w / 3).max(1), h).into()),
        SnapZone::CenterThird => Rectangle::new((x + w / 3, y).into(), ((w * 2 / 3 - w / 3).max(1), h).into()),
        SnapZone::RightThird => Rectangle::new((x + w * 2 / 3, y).into(), ((w - w * 2 / 3).max(1), h).into()),
        SnapZone::LeftTwoThirds => Rectangle::new((x, y).into(), ((w * 2 / 3).max(1), h).into()),
        SnapZone::RightTwoThirds => Rectangle::new((x + w / 3, y).into(), ((w - w / 3).max(1), h).into()),
    }
}

/// Snap layouts offered by the panel that slides down while dragging a window to the top edge
/// (Windows 11 / Ubuntu style): each group is a mini screen split into zones.
pub const SNAP_LAYOUT_GROUPS: &[&[SnapZone]] = &[
    &[SnapZone::Left, SnapZone::Right],
    &[SnapZone::LeftTwoThirds, SnapZone::RightThird],
    &[SnapZone::LeftThird, SnapZone::CenterThird, SnapZone::RightThird],
    &[SnapZone::LeftThird, SnapZone::RightTwoThirds],
    &[SnapZone::TopLeft, SnapZone::TopRight, SnapZone::BottomLeft, SnapZone::BottomRight],
    &[SnapZone::Maximize],
];

pub const LAYOUT_GROUP_W: f64 = 104.0;
pub const LAYOUT_GROUP_H: f64 = 64.0;
pub const LAYOUT_PAD: f64 = 10.0;
pub const LAYOUT_CELL_GAP: f64 = 3.0;

/// Panel rectangle (top-centre of `work_area`) and every cell: (group index, zone, rect).
pub fn snap_layouts_geometry(
    work_area: Rectangle<i32, Logical>,
) -> (Rectangle<f64, Logical>, Vec<(usize, SnapZone, Rectangle<f64, Logical>)>) {
    let n = SNAP_LAYOUT_GROUPS.len() as f64;
    let pw = n * LAYOUT_GROUP_W + (n + 1.0) * LAYOUT_PAD;
    let ph = LAYOUT_GROUP_H + 2.0 * LAYOUT_PAD;
    let px = work_area.loc.x as f64 + (work_area.size.w as f64 - pw) / 2.0;
    let py = work_area.loc.y as f64 + 12.0;
    let panel = Rectangle::new(Point::from((px, py)), Size::from((pw, ph)));
    let mut cells = Vec::new();
    for (g, zones) in SNAP_LAYOUT_GROUPS.iter().enumerate() {
        let gx = px + LAYOUT_PAD + g as f64 * (LAYOUT_GROUP_W + LAYOUT_PAD);
        let gy = py + LAYOUT_PAD;
        // Map each zone's rect in a unit screen into the group's mini screen.
        let unit = Rectangle::<i32, Logical>::new((0, 0).into(), (600, 600).into());
        for z in zones.iter() {
            let r = snap_rect(*z, unit);
            let (fx, fy) = (r.loc.x as f64 / 600.0, r.loc.y as f64 / 600.0);
            let (fw, fh) = (r.size.w as f64 / 600.0, r.size.h as f64 / 600.0);
            let g2 = LAYOUT_CELL_GAP / 2.0;
            let cell = Rectangle::new(
                Point::from((gx + fx * LAYOUT_GROUP_W + g2, gy + fy * LAYOUT_GROUP_H + g2)),
                Size::from(((fw * LAYOUT_GROUP_W - LAYOUT_CELL_GAP).max(4.0), (fh * LAYOUT_GROUP_H - LAYOUT_CELL_GAP).max(4.0))),
            );
            cells.push((g, *z, cell));
        }
    }
    (panel, cells)
}

/// True while a dragged window's pointer is in the band that summons the layouts panel
/// (near the top, around the centre); a visible panel stays while the pointer is over it.
pub fn snap_layouts_wanted(cursor: Point<f64, Logical>, work_area: Rectangle<i32, Logical>, visible: bool) -> bool {
    let (panel, _) = snap_layouts_geometry(work_area);
    let top = work_area.loc.y as f64;
    let band = if visible { panel.loc.y + panel.size.h + 40.0 } else { top + 70.0 };
    let margin = if visible { 60.0 } else { 0.0 };
    cursor.y <= band
        && cursor.x >= panel.loc.x - margin
        && cursor.x <= panel.loc.x + panel.size.w + margin
}

/// Zone of the panel cell under `cursor`.
pub fn snap_layouts_hit(cursor: Point<f64, Logical>, work_area: Rectangle<i32, Logical>) -> Option<(usize, SnapZone)> {
    let (_, cells) = snap_layouts_geometry(work_area);
    cells
        .into_iter()
        .find(|(_, _, r)| {
            cursor.x >= r.loc.x - 1.5 && cursor.x <= r.loc.x + r.size.w + 1.5 && cursor.y >= r.loc.y - 1.5 && cursor.y <= r.loc.y + r.size.h + 1.5
        })
        .map(|(g, z, _)| (g, z))
}

/// Compute the new top-left position when detaching (unsnapping) a maximized or snapped window
/// during a pointer drag so it stays anchored proportionally under the cursor.
pub fn unsnap_drag_location(
    pointer: Point<f64, Logical>,
    current_rect: Rectangle<i32, Logical>,
    restored_size: Size<i32, Logical>,
    work_area: Rectangle<i32, Logical>,
    header_height: i32,
) -> Point<i32, Logical> {
    let cur_w = current_rect.size.w.max(1) as f64;
    let ratio_x = ((pointer.x - current_rect.loc.x as f64) / cur_w).clamp(0.1, 0.9);
    let new_x = (pointer.x - restored_size.w as f64 * ratio_x).round() as i32;

    let offset_y = (pointer.y - current_rect.loc.y as f64).clamp(
        4.0,
        (header_height.max(24) as f64).min(restored_size.h.max(24) as f64 * 0.5),
    );
    let new_y = (pointer.y - offset_y).round() as i32;

    let min_x = work_area.loc.x - restored_size.w / 2;
    let max_x = work_area.loc.x + work_area.size.w - restored_size.w / 2;
    let min_y = work_area.loc.y;
    let max_y = (work_area.loc.y + work_area.size.h - header_height.max(32)).max(min_y);

    Point::from((new_x.clamp(min_x, max_x.max(min_x)), new_y.clamp(min_y, max_y)))
}

/// Hit-test resize edges around `frame_rect`.
///
/// `outer_px` extends outside the frame edge; `inner_px` extends inside the frame edge.
pub fn detect_resize_edge(
    pointer: Point<f64, Logical>,
    frame_rect: Rectangle<i32, Logical>,
    outer_px: i32,
    inner_px: i32,
) -> ResizeEdge {
    if frame_rect.size.w <= 0 || frame_rect.size.h <= 0 {
        return ResizeEdge::NONE;
    }

    let left = frame_rect.loc.x as f64;
    let top = frame_rect.loc.y as f64;
    let right = (frame_rect.loc.x + frame_rect.size.w) as f64;
    let bottom = (frame_rect.loc.y + frame_rect.size.h) as f64;

    let outer = outer_px.max(0) as f64;
    let inner = inner_px.max(0) as f64;

    if pointer.x < left - outer
        || pointer.x > right + outer
        || pointer.y < top - outer
        || pointer.y > bottom + outer
    {
        return ResizeEdge::NONE;
    }

    let on_left = pointer.x <= left + inner;
    let on_right = pointer.x >= right - inner;
    let on_top = pointer.y <= top + inner;
    let on_bottom = pointer.y >= bottom - inner;

    if !on_left && !on_right && !on_top && !on_bottom {
        return ResizeEdge::NONE;
    }

    let corner = (RESIZE_CORNER_PX as f64)
        .min(frame_rect.size.w as f64 * 0.25)
        .min(frame_rect.size.h as f64 * 0.25);

    let mut edges = ResizeEdge::NONE;
    if on_left || (on_top || on_bottom) && pointer.x <= left + corner {
        edges |= ResizeEdge::LEFT;
    }
    if on_right || (on_top || on_bottom) && pointer.x >= right - corner {
        edges |= ResizeEdge::RIGHT;
    }
    if on_top || (on_left || on_right) && pointer.y <= top + corner {
        edges |= ResizeEdge::TOP;
    }
    if on_bottom || (on_left || on_right) && pointer.y >= bottom - corner {
        edges |= ResizeEdge::BOTTOM;
    }
    edges
}

/// Map a `ResizeEdge` bitmask to its standard Wayland `CursorIcon`.
pub fn cursor_for_resize_edge(edges: ResizeEdge) -> Option<CursorIcon> {
    match edges {
        e if e == ResizeEdge::TOP_LEFT => Some(CursorIcon::NwResize),
        e if e == ResizeEdge::TOP_RIGHT => Some(CursorIcon::NeResize),
        e if e == ResizeEdge::BOTTOM_LEFT => Some(CursorIcon::SwResize),
        e if e == ResizeEdge::BOTTOM_RIGHT => Some(CursorIcon::SeResize),
        e if e == ResizeEdge::TOP => Some(CursorIcon::NResize),
        e if e == ResizeEdge::BOTTOM => Some(CursorIcon::SResize),
        e if e == ResizeEdge::LEFT => Some(CursorIcon::WResize),
        e if e == ResizeEdge::RIGHT => Some(CursorIcon::EResize),
        _ => None,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn snap_rects_tile_without_gaps_even_on_odd_dimensions() {
        let work = Rectangle::new((10, 32).into(), (1919, 1047).into());

        let left = snap_rect(SnapZone::Left, work);
        let right = snap_rect(SnapZone::Right, work);
        assert_eq!(left.loc, (10, 32).into());
        assert_eq!(left.size.w + right.size.w, work.size.w);
        assert_eq!(left.loc.x + left.size.w, right.loc.x);
        assert_eq!(left.size.h, work.size.h);
        assert_eq!(right.size.h, work.size.h);

        let tl = snap_rect(SnapZone::TopLeft, work);
        let tr = snap_rect(SnapZone::TopRight, work);
        let bl = snap_rect(SnapZone::BottomLeft, work);
        let br = snap_rect(SnapZone::BottomRight, work);

        assert_eq!(tl.size.w + tr.size.w, work.size.w);
        assert_eq!(bl.size.w + br.size.w, work.size.w);
        assert_eq!(tl.size.h + bl.size.h, work.size.h);
        assert_eq!(tr.size.h + br.size.h, work.size.h);
        assert_eq!(tl.loc.y + tl.size.h, bl.loc.y);
        assert_eq!(tr.loc.x, tl.loc.x + tl.size.w);
        assert_eq!(br.loc, (tl.loc.x + tl.size.w, tl.loc.y + tl.size.h).into());

        assert_eq!(snap_rect(SnapZone::Maximize, work), work);
    }

    #[test]
    fn snap_layouts_panel_cells_and_hits() {
        let work: Rectangle<i32, Logical> = Rectangle::new((0, 32).into(), (1920, 1048).into());
        let (panel, cells) = snap_layouts_geometry(work);
        assert!((panel.loc.x + panel.size.w / 2.0 - 960.0).abs() < 0.5, "centred");
        assert_eq!(cells.len(), 2 + 2 + 3 + 2 + 4 + 1);
        let (_, z, r) = cells.iter().find(|(g, _, _)| *g == 2).copied().unwrap();
        assert_eq!(z, SnapZone::LeftThird);
        let hit = snap_layouts_hit(Point::from((r.loc.x + 2.0, r.loc.y + 2.0)), work);
        assert_eq!(hit, Some((2, SnapZone::LeftThird)));
        assert!(snap_layouts_wanted(Point::from((960.0, 60.0)), work, false));
        assert!(!snap_layouts_wanted(Point::from((100.0, 60.0)), work, false));
        assert!(!snap_layouts_wanted(Point::from((960.0, 400.0)), work, true));
        let t = snap_rect(SnapZone::RightTwoThirds, Rectangle::new((0, 0).into(), (1200, 800).into()));
        assert_eq!((t.loc.x, t.size.w), (400, 800));
    }

    #[test]
    fn detect_snap_zones_edges_and_corners() {
        let work = Rectangle::new((0, 0).into(), (1920, 1080).into());

        assert_eq!(detect_snap_zone((5.0, 540.0).into(), work), Some(SnapZone::Left));
        assert_eq!(detect_snap_zone((1915.0, 540.0).into(), work), Some(SnapZone::Right));
        assert_eq!(detect_snap_zone((960.0, 5.0).into(), work), Some(SnapZone::Maximize));
        assert_eq!(detect_snap_zone((5.0, 10.0).into(), work), Some(SnapZone::TopLeft));
        assert_eq!(detect_snap_zone((1915.0, 20.0).into(), work), Some(SnapZone::TopRight));
        assert_eq!(detect_snap_zone((5.0, 1070.0).into(), work), Some(SnapZone::BottomLeft));
        assert_eq!(detect_snap_zone((1915.0, 1070.0).into(), work), Some(SnapZone::BottomRight));
        assert_eq!(detect_snap_zone((960.0, 540.0).into(), work), None);
        assert_eq!(detect_snap_zone((960.0, 1075.0).into(), work), None);
    }

    #[test]
    fn parse_snap_zone_names() {
        assert_eq!(SnapZone::parse("left"), Some(SnapZone::Left));
        assert_eq!(SnapZone::parse("right"), Some(SnapZone::Right));
        assert_eq!(SnapZone::parse("top-left"), Some(SnapZone::TopLeft));
        assert_eq!(SnapZone::parse("top-right"), Some(SnapZone::TopRight));
        assert_eq!(SnapZone::parse("bottom-left"), Some(SnapZone::BottomLeft));
        assert_eq!(SnapZone::parse("bottom-right"), Some(SnapZone::BottomRight));
        assert_eq!(SnapZone::parse("maximize"), Some(SnapZone::Maximize));
        assert_eq!(SnapZone::parse("unknown"), None);
    }

    #[test]
    fn a_borderless_window_filling_its_monitor_has_no_resize_edges() {
        use smithay::utils::{Point, Size};
        let left = Rectangle::new(Point::from((0, 0)), Size::from((1920, 1080)));
        let right = Rectangle::new(Point::from((1920, 0)), Size::from((1920, 1080)));
        // A game's borderless window on the left monitor; a window that only touches it.
        assert!(crate::wm::covers(left, left));
        assert!(!crate::wm::covers(Rectangle::new(Point::from((100, 0)), Size::from((1820, 1080))), left));
        assert!(!crate::wm::covers(left, right));
        assert_eq!(crate::wm::edge_band(true, false), None);
        assert!(crate::wm::edge_band(false, false).is_some());
    }

    #[test]
    fn a_maximized_window_covers_the_edges_under_it() {
        use crate::wm::resize_edge_in_stack;
        let r = |x, y, w, h| Rectangle::<i32, Logical>::new((x, y).into(), (w, h).into());
        let small = r(400, 300, 600, 400);
        // The left edge of the small window, under a maximized one: nothing to grab.
        let p = Point::<f64, Logical>::from((401.0, 500.0));
        let maximized = ("max", r(0, 0, 1920, 1080), None);
        assert!(resize_edge_in_stack(p, [maximized, ("small", small, Some((4, 4)))].into_iter()).is_none());
        // Without the window over it the edge is there.
        assert_eq!(resize_edge_in_stack(p, [("small", small, Some((4, 4)))].into_iter()).map(|x| x.0), Some("small"));
        // A normal window above, next to the edge, does not cover it.
        let beside = ("beside", r(1200, 0, 300, 300), Some((4, 4)));
        assert_eq!(resize_edge_in_stack(p, [beside, ("small", small, Some((4, 4)))].into_iter()).map(|x| x.0), Some("small"));
    }

    #[test]
    fn detect_resize_edges_and_corners_8px_zone() {
        let frame = Rectangle::new((100, 100).into(), (800, 600).into());

        assert_eq!(detect_resize_edge((100.0, 400.0).into(), frame, 4, 4), ResizeEdge::LEFT);
        assert_eq!(detect_resize_edge((900.0, 400.0).into(), frame, 4, 4), ResizeEdge::RIGHT);
        assert_eq!(detect_resize_edge((500.0, 100.0).into(), frame, 4, 4), ResizeEdge::TOP);
        assert_eq!(detect_resize_edge((500.0, 700.0).into(), frame, 4, 4), ResizeEdge::BOTTOM);
        assert_eq!(detect_resize_edge((100.0, 100.0).into(), frame, 4, 4), ResizeEdge::TOP_LEFT);
        assert_eq!(detect_resize_edge((900.0, 100.0).into(), frame, 4, 4), ResizeEdge::TOP_RIGHT);
        assert_eq!(detect_resize_edge((100.0, 700.0).into(), frame, 4, 4), ResizeEdge::BOTTOM_LEFT);
        assert_eq!(detect_resize_edge((900.0, 700.0).into(), frame, 4, 4), ResizeEdge::BOTTOM_RIGHT);
        assert_eq!(detect_resize_edge((500.0, 400.0).into(), frame, 4, 4), ResizeEdge::NONE);
        assert_eq!(detect_resize_edge((90.0, 400.0).into(), frame, 4, 4), ResizeEdge::NONE);
    }

    #[test]
    fn unsnap_preserves_horizontal_pointer_ratio() {
        let work = Rectangle::new((0, 0).into(), (1920, 1080).into());
        let maximized = work;
        let saved = Size::from((800, 600));

        // Pointer at center of maximized titlebar -> restored window centered under pointer.
        let loc = unsnap_drag_location((960.0, 16.0).into(), maximized, saved, work, 38);
        assert_eq!(loc.x, 560);
        assert_eq!(loc.y, 0);
    }
}
