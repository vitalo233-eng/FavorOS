//! Windows return to the monitor they were on.
//!
//! When a monitor is unplugged (a laptop leaves its dock, a television is switched off) its windows
//! go to the main one. When it comes back they return to where they were, except those the person has
//! moved meanwhile.

use smithay::{
    output::Output,
    utils::{Logical, Point, Rectangle},
};

use super::snap::WindowSnapState;
use crate::state::{Backend, FavorState};

/// Where a window was before its monitor went away.
#[derive(Debug, Clone, PartialEq)]
pub struct Away {
    screen: Screen,
    /// Relative to the corner of the monitor.
    rect: Rectangle<i32, Logical>,
    snap: WindowSnapState,
    /// The place it was given meanwhile: found elsewhere, it was moved by the person.
    shelter: Option<(Point<i32, Logical>, WindowSnapState)>,
}

impl Away {
    /// Still where it was put when its monitor went. A tiled window is moved by the panel or a new
    /// resolution, not only by the person: its zone tells.
    fn stayed(&self, (loc, snap): (Point<i32, Logical>, WindowSnapState)) -> bool {
        self.shelter.is_some_and(|(l, s)| s == snap && (snap != WindowSnapState::Floating || l == loc))
    }
}

/// A monitor by its connector, and by what it is: a dock may give it another connector next time.
#[derive(Debug, Clone, PartialEq, Eq)]
struct Screen {
    name: String,
    model: Option<(String, String)>,
}

impl Screen {
    fn of(output: &Output) -> Self {
        let p = output.physical_properties();
        let known = |s: &str| !s.is_empty() && !s.eq_ignore_ascii_case("unknown");
        Self {
            name: output.name(),
            model: (known(&p.make) && known(&p.model)).then_some((p.make, p.model)),
        }
    }

    /// The same monitor among `there`: on the same connector, or the only one of its model.
    fn find<'a>(&self, there: &'a [(Screen, Output)]) -> Option<&'a Output> {
        let same_model = |s: &Screen| self.model.is_some() && s.model == self.model;
        if let Some((s, o)) = there.iter().find(|(s, _)| s.name == self.name) {
            // Another monitor on its connector is not its monitor.
            if self.model.is_none() || s.model.is_none() || same_model(s) {
                return Some(o);
            }
        }
        let mut same = there.iter().filter(|(s, _)| same_model(s));
        let first = same.next()?;
        same.next().is_none().then_some(&first.1)
    }
}

impl<BackendData: Backend + 'static> FavorState<BackendData> {
    /// `output` is about to go: its windows remember their places. Before it leaves the space.
    pub fn wm_remember_screen(&mut self, output: &Output) {
        let Some(geo) = self.space.output_geometry(output) else { return };
        self.wm.sync_locations_from_space(&self.space);
        for w in self.wm.windows.iter_mut().filter(|w| w.pip.is_none()) {
            let rect = w.frame_rect();
            let center = rect.loc + Point::from((rect.size.w / 2, rect.size.h / 2));
            if !geo.contains(center) {
                continue;
            }
            // Already a guest here: its home stays the first monitor.
            let at = (w.location, w.snap_state);
            if let Some(a) = w.away.as_mut().filter(|a| a.stayed(at)) {
                a.shelter = None;
                continue;
            }
            w.away = Some(Box::new(Away {
                screen: Screen::of(output),
                rect: Rectangle::new(rect.loc - geo.loc, rect.size),
                snap: w.snap_state,
                shelter: None,
            }));
        }
    }

    /// The windows of the monitor that went have been given other places.
    pub fn wm_note_shelter(&mut self) {
        for w in &mut self.wm.windows {
            let at = (w.location, w.snap_state);
            if let Some(a) = &mut w.away {
                a.shelter.get_or_insert(at);
            }
        }
    }

    /// Windows whose monitor is back. Before the monitors are laid out: that moves windows too.
    pub(crate) fn wm_going_home(&mut self) -> Vec<(u64, Away, Output)> {
        if self.display_state.mirror || self.wm.windows.iter().all(|w| w.away.is_none()) {
            return Vec::new();
        }
        self.wm.sync_locations_from_space(&self.space);
        let there = self.screens_there();
        let mut back = Vec::new();
        for w in &mut self.wm.windows {
            // Without a shelter the monitor is only now going.
            let Some(a) = w.away.as_ref().filter(|a| a.shelter.is_some()) else { continue };
            let Some(output) = a.screen.find(&there).cloned() else { continue };
            let stayed = a.stayed((w.location, w.snap_state));
            let Some(a) = w.away.take() else { continue };
            if stayed && w.pip.is_none() {
                back.push((w.id, *a, output));
            }
        }
        back
    }

    /// Monitors are laid out: the windows of [`Self::wm_going_home`] return.
    pub(crate) fn wm_return_to_screens(&mut self, back: Vec<(u64, Away, Output)>) {
        if back.is_empty() {
            return;
        }
        for (id, a, output) in back {
            self.wm_move_window_to_output(id, &output);
            // It fills the monitor again.
            if self.wm.window_by_id(id).is_some_and(|w| w.fullscreen_on.is_some()) {
                continue;
            }
            let Some(geo) = self.space.output_geometry(&output) else { continue };
            match a.snap {
                WindowSnapState::Floating => {
                    // The monitor may have come back smaller.
                    let area = self.work_area_for_output(&output);
                    let want = a.rect.loc + geo.loc;
                    let max = area.loc + Point::from((
                        (area.size.w - a.rect.size.w).max(0),
                        (area.size.h - a.rect.size.h).max(0),
                    ));
                    let loc = Point::from((
                        want.x.min(max.x).max(area.loc.x.min(want.x)),
                        want.y.clamp(area.loc.y, max.y),
                    ));
                    let active = self.wm.workspaces.active();
                    let Some(w) = self.wm.window_by_id_mut(id) else { continue };
                    w.location = loc;
                    if w.workspace == active && !w.minimized {
                        let window = w.window.clone();
                        self.space.map_element(window, loc, false);
                    }
                }
                // `wm_move_window_to_output` has filled the same zone there.
                WindowSnapState::Maximized | WindowSnapState::Snapped(_) => {}
            }
        }
        self.sync_space_stack_order();
        self.mark_dirty();
    }

    fn screens_there(&self) -> Vec<(Screen, Output)> {
        self.space.outputs().map(|o| (Screen::of(o), o.clone())).collect()
    }
}
