use smithay::utils::{Logical, Point, Rectangle, Size};

/// Cascade step for newly opened floating windows (+32 px horizontally and vertically).
pub const CASCADE_STEP_PX: i32 = 32;

/// Place a new floating window centered in `work_area` with a +32 px cascade for subsequent
/// windows, clamped so the window never extends outside `work_area`.
/// The first cascade step whose spot no other window's top-left corner occupies (0 = centred).
pub fn free_cascade_step(
    work_area: Rectangle<i32, Logical>,
    window_size: Size<i32, Logical>,
    taken: &[Point<i32, Logical>],
) -> u32 {
    let near = |a: Point<i32, Logical>, b: Point<i32, Logical>| {
        (a.x - b.x).abs() < CASCADE_STEP_PX / 2 && (a.y - b.y).abs() < CASCADE_STEP_PX / 2
    };
    (0..64)
        .find(|&step| {
            let spot = place_centered_cascade(work_area, window_size, step);
            !taken.iter().any(|&t| near(t, spot))
        })
        .unwrap_or(0)
}

pub fn place_centered_cascade(
    work_area: Rectangle<i32, Logical>,
    window_size: Size<i32, Logical>,
    cascade_index: u32,
) -> Point<i32, Logical> {
    let win_w = window_size.w.max(1);
    let win_h = window_size.h.max(1);

    let slack_x = (work_area.size.w - win_w).max(0);
    let slack_y = (work_area.size.h - win_h).max(0);

    let center_x = work_area.loc.x + slack_x / 2;
    let center_y = work_area.loc.y + slack_y / 2;

    let max_right = work_area.loc.x + slack_x;
    let max_bottom = work_area.loc.y + slack_y;

    let steps_x = ((max_right - center_x) / CASCADE_STEP_PX).max(0) as u32;
    let steps_y = ((max_bottom - center_y) / CASCADE_STEP_PX).max(0) as u32;
    let max_steps = steps_x.min(steps_y) + 1;

    let step = (cascade_index % max_steps) as i32;
    let x = (center_x + step * CASCADE_STEP_PX).clamp(work_area.loc.x, max_right);
    let y = (center_y + step * CASCADE_STEP_PX).clamp(work_area.loc.y, max_bottom);

    Point::from((x, y))
}

/// Clamp an existing window position so the window stays inside `work_area` (or aligned to
/// `work_area.loc` when larger than the work area).
pub fn clamp_window_to_work_area(
    loc: Point<i32, Logical>,
    window_size: Size<i32, Logical>,
    work_area: Rectangle<i32, Logical>,
) -> Point<i32, Logical> {
    let max_x = work_area.loc.x + (work_area.size.w - window_size.w.max(1)).max(0);
    let max_y = work_area.loc.y + (work_area.size.h - window_size.h.max(1)).max(0);
    Point::from((
        loc.x.clamp(work_area.loc.x, max_x),
        loc.y.clamp(work_area.loc.y, max_y),
    ))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn lone_window_is_centred_however_many_were_opened_before() {
        let work = Rectangle::new((0, 0).into(), (1920, 1080).into());
        let win = Size::from((800, 600));
        let centre = place_centered_cascade(work, win, 0);
        assert_eq!(free_cascade_step(work, win, &[]), 0);
        // A window elsewhere does not push the new one off centre.
        assert_eq!(free_cascade_step(work, win, &[Point::from((10, 10))]), 0);
        // One already at the centre: the next spot down-right.
        assert_eq!(free_cascade_step(work, win, &[centre]), 1);
        let one = place_centered_cascade(work, win, 1);
        assert_eq!(free_cascade_step(work, win, &[centre, one]), 2);
    }

    #[test]
    fn first_window_is_centered_and_subsequent_cascade_by_32px() {
        let work = Rectangle::new((0, 0).into(), (1920, 1080).into());
        let win = Size::from((800, 600));

        let p0 = place_centered_cascade(work, win, 0);
        assert_eq!(p0, Point::from((560, 240)));

        let p1 = place_centered_cascade(work, win, 1);
        assert_eq!(p1, Point::from((592, 272)));

        let p2 = place_centered_cascade(work, win, 2);
        assert_eq!(p2, Point::from((624, 304)));
    }

    #[test]
    fn placement_never_exceeds_work_area() {
        let work = Rectangle::new((20, 36).into(), (1280, 720).into());
        let win = Size::from((1000, 650));

        for idx in 0..20 {
            let p = place_centered_cascade(work, win, idx);
            assert!(p.x >= work.loc.x);
            assert!(p.y >= work.loc.y);
            assert!(p.x + win.w <= work.loc.x + work.size.w);
            assert!(p.y + win.h <= work.loc.y + work.size.h);
        }
    }

    #[test]
    fn oversized_window_clamps_to_origin() {
        let work = Rectangle::new((10, 30).into(), (800, 600).into());
        let win = Size::from((1200, 900));

        let p = place_centered_cascade(work, win, 3);
        assert_eq!(p, work.loc);
    }
}
