use std::cell::RefCell;

use smithay::{
    desktop::{space::SpaceElement, WindowSurface},
    input::{
        pointer::{
            AxisFrame, ButtonEvent, GestureHoldBeginEvent, GestureHoldEndEvent, GesturePinchBeginEvent,
            GesturePinchEndEvent, GesturePinchUpdateEvent, GestureSwipeBeginEvent, GestureSwipeEndEvent,
            GestureSwipeUpdateEvent, GrabStartData as PointerGrabStartData, MotionEvent, PointerGrab,
            PointerInnerHandle, RelativeMotionEvent,
        },
        touch::{GrabStartData as TouchGrabStartData, TouchGrab},
    },
    reexports::wayland_protocols::xdg::shell::server::xdg_toplevel,
    utils::{IsAlive, Logical, Point, Rectangle, Serial, Size, SERIAL_COUNTER as SCOUNTER},
    wayland::{compositor::with_states, shell::xdg::SurfaceCachedState},
};

use super::{SurfaceData, WindowElement};
use crate::{
    decorations::HEADER_BAR_HEIGHT,
    focus::PointerFocusTarget,
    state::{Backend, FavorState},
    wm::{client_size_for_frame, detect_snap_zone},
};

pub struct PointerMoveSurfaceGrab<BackendData: Backend + 'static> {
    pub start_data: PointerGrabStartData<FavorState<BackendData>>,
    pub window: WindowElement,
    pub initial_window_location: Point<i32, Logical>,
    pub pending_unsnap: bool,
}

const DRAG_UNSNAP_THRESHOLD_PX: f64 = 6.0;
/// A dragged window's edge sticks to a screen edge or a neighbour's edge this close.
const MAGNET_PX: i32 = 12;

/// Magnetic edges: the window's top-left after sticking to the work area's edges and to the
/// facing edges of other windows (when they overlap along the other axis). Each axis on its
/// own, the nearest target within [`MAGNET_PX`] wins; moving further away frees it again.
fn magnet_location(
    loc: Point<i32, Logical>,
    size: Size<i32, Logical>,
    work_area: Rectangle<i32, Logical>,
    others: &[Rectangle<i32, Logical>],
) -> Point<i32, Logical> {
    let (w, h) = (size.w, size.h);
    let pick = |cur: i32, cands: Vec<i32>| -> i32 {
        cands
            .into_iter()
            .filter(|c| (c - cur).abs() <= MAGNET_PX)
            .min_by_key(|c| (c - cur).abs())
            .unwrap_or(cur)
    };
    let (wl, wt) = (work_area.loc.x, work_area.loc.y);
    let (wr, wb) = (wl + work_area.size.w, wt + work_area.size.h);
    let mut xs = vec![wl, wr - w];
    let mut ys = vec![wt, wb - h];
    for o in others {
        let (ol, ot, or, ob) = (o.loc.x, o.loc.y, o.loc.x + o.size.w, o.loc.y + o.size.h);
        // Side by side: only when the windows share some height.
        if loc.y < ob && loc.y + h > ot {
            xs.push(or);
            xs.push(ol - w);
        }
        // One above the other: only when they share some width.
        if loc.x < or && loc.x + w > ol {
            ys.push(ob);
            ys.push(ot - h);
        }
    }
    Point::from((pick(loc.x, xs), pick(loc.y, ys)))
}

/// [`magnet_location`] against the other windows of the active workspace.
fn magnet_for<BackendData: Backend + 'static>(
    data: &FavorState<BackendData>,
    window: &WindowElement,
    loc: Point<i32, Logical>,
    work_area: Rectangle<i32, Logical>,
) -> Point<i32, Logical> {
    let me = window.id();
    let ws = data.wm.workspaces.active();
    let others: Vec<Rectangle<i32, Logical>> = data
        .wm
        .visible_windows_on_workspace(ws)
        .filter(|w| w.id != me && !w.minimized)
        .map(|w| w.frame_rect())
        .collect();
    magnet_location(loc, window.geometry().size, work_area, &others)
}

impl WindowElement {
    /// The smallest and largest size the program allows; 0 where it does not care.
    pub fn size_limits(&self) -> (Size<i32, Logical>, Size<i32, Logical>) {
        if let Some(xs) = self.0.x11_surface() {
            return (xs.min_size().unwrap_or_default(), xs.max_size().unwrap_or_default());
        }
        let Some(surface) = self.wl_surface() else { return Default::default() };
        with_states(&surface, |states| {
            let mut guard = states.cached_state.get::<SurfaceCachedState>();
            let data = guard.current();
            (data.min_size, data.max_size)
        })
    }

    /// A dialog, a splash: it has one size.
    pub fn fixed_size(&self) -> bool {
        let (min, max) = self.size_limits();
        min.w > 0 && min.h > 0 && min == max
    }
}

/// Whether the window follows now. A maximized or snapped one stays in place until the pointer or
/// finger has moved a little, then it becomes a floating window under it.
fn drag_begins<BackendData: Backend + 'static>(
    data: &mut FavorState<BackendData>,
    window: &WindowElement,
    at: Point<f64, Logical>,
    start: &mut Point<f64, Logical>,
    initial: &mut Point<i32, Logical>,
    pending_unsnap: &mut bool,
) -> bool {
    if !*pending_unsnap {
        return true;
    }
    let delta = at - *start;
    if delta.x * delta.x + delta.y * delta.y < DRAG_UNSNAP_THRESHOLD_PX * DRAG_UNSNAP_THRESHOLD_PX {
        return false;
    }
    *pending_unsnap = false;
    if let Some(loc) = data.wm_unsnap_for_drag(window.id(), at) {
        *initial = loc;
        *start = at;
    }
    data.mark_dirty();
    false
}

/// One way to move a window for the mouse, a finger, a pen and the arrow keys.
impl<BackendData: Backend + 'static> FavorState<BackendData> {
    pub(crate) fn drag_window(
        &mut self,
        window: &WindowElement,
        initial: Point<i32, Logical>,
        delta: Point<f64, Logical>,
        at: Point<f64, Logical>,
    ) {
        if self.pip_drag(window, initial, delta, at) {
            return;
        }
        // A fullscreen window has no other place than a whole monitor: it goes over to the one
        // under the pointer.
        if self.wm.window_by_id(window.id()).is_some_and(|w| w.fullscreen_on.is_some()) {
            let output = self.space.output_under(at).next().cloned();
            if let Some(output) = output {
                self.wm_move_window_to_output(window.id(), &output);
            }
            return;
        }
        let work_area = self.work_area_for_point(at);
        let mut loc = (initial.to_f64() + delta).to_i32_round();
        loc = magnet_for(self, window, loc, work_area);
        loc.y = loc.y.max(work_area.loc.y);

        self.space.map_element(window.clone(), loc, false);
        if let Some(entry) = self.wm.window_by_id_mut(window.id()) {
            entry.location = loc;
            if let Some(anim) = entry.anim.as_mut() {
                anim.update_drag_target_loc(loc);
            }
        }
        self.sync_space_stack_order();

        // Snap layouts panel near the top centre: a hovered cell decides the zone; elsewhere the
        // usual edge and corner zones apply. The arrow keys only move.
        if self.wm.keyboard_drag.is_none() && !self.wm_keeps_its_size(window.id()) {
            let animate = self.wm.animations_enabled();
            let wanted = crate::wm::snap_layouts_wanted(at, work_area, self.wm.snap_layouts.is_visible());
            self.wm.snap_layouts.set_visible(wanted, work_area, animate);
            let hit = if wanted { crate::wm::snap_layouts_hit(at, work_area) } else { None };
            self.wm.snap_layouts.hovered = hit;
            let over_panel = wanted && crate::wm::snap_layouts_geometry(work_area).0.contains(at);
            let zone = match hit {
                Some((_, z)) => Some(z),
                None if over_panel => None,
                None => detect_snap_zone(at, work_area),
            };
            self.wm.snap_preview.set_zone(zone, work_area, animate, Some(window.id()));
        }
        self.mark_dirty();
    }

    /// Ends a move: the window takes the place shown to the person, if any.
    pub(crate) fn drop_dragged_window(
        &mut self,
        window: &WindowElement,
        zone: Option<crate::wm::SnapZone>,
        at: Point<f64, Logical>,
    ) {
        if self.pip_drop(window, at) {
            return;
        }
        let area = self.work_area_for_point(at);
        if let Some(zone) = zone.filter(|_| window.alive()) {
            let _ = self.wm_snap_window_in(window.id(), zone, Some(area));
        }
        self.sync_x11_windows();
        self.mark_dirty();
    }

    pub(crate) fn forget_drag_zone(&mut self) {
        let animate = self.wm.animations_enabled();
        self.wm.snap_preview.clear(animate);
        let area = self.wm.snap_layouts.work_area;
        self.wm.snap_layouts.set_visible(false, area, animate);
        self.mark_dirty();
    }
}

impl<BackendData: Backend + 'static> PointerGrab<FavorState<BackendData>>
    for PointerMoveSurfaceGrab<BackendData>
{
    fn motion(
        &mut self,
        data: &mut FavorState<BackendData>,
        handle: &mut PointerInnerHandle<'_, FavorState<BackendData>>,
        _focus: Option<(PointerFocusTarget, Point<f64, Logical>)>,
        event: &MotionEvent,
    ) {
        handle.motion(data, None, event);

        if !drag_begins(data, &self.window, event.location, &mut self.start_data.location, &mut self.initial_window_location, &mut self.pending_unsnap) {
            return;
        }
        let delta = event.location - self.start_data.location;
        data.drag_window(&self.window, self.initial_window_location, delta, event.location);
    }

    fn relative_motion(
        &mut self,
        data: &mut FavorState<BackendData>,
        handle: &mut PointerInnerHandle<'_, FavorState<BackendData>>,
        focus: Option<(PointerFocusTarget, Point<f64, Logical>)>,
        event: &RelativeMotionEvent,
    ) {
        handle.relative_motion(data, focus, event);
    }

    fn button(
        &mut self,
        data: &mut FavorState<BackendData>,
        handle: &mut PointerInnerHandle<'_, FavorState<BackendData>>,
        event: &ButtonEvent,
    ) {
        handle.button(data, event);
        if handle.current_pressed().is_empty() {
            let zone = data.wm.snap_preview.zone;
            handle.unset_grab(self, data, event.serial, event.time, false);
            data.drop_dragged_window(&self.window, zone, handle.current_location());

            let pos = handle.current_location();
            let under = data.surface_under(pos);
            handle.motion(
                data,
                under,
                &MotionEvent {
                    location: pos,
                    serial: SCOUNTER.next_serial(),
                    time: event.time,
                },
            );
            handle.frame(data);
            data.mark_dirty();
        }
    }

    fn axis(
        &mut self,
        data: &mut FavorState<BackendData>,
        handle: &mut PointerInnerHandle<'_, FavorState<BackendData>>,
        details: AxisFrame,
    ) {
        handle.axis(data, details)
    }

    fn frame(
        &mut self,
        data: &mut FavorState<BackendData>,
        handle: &mut PointerInnerHandle<'_, FavorState<BackendData>>,
    ) {
        handle.frame(data);
    }

    fn gesture_swipe_begin(
        &mut self,
        data: &mut FavorState<BackendData>,
        handle: &mut PointerInnerHandle<'_, FavorState<BackendData>>,
        event: &GestureSwipeBeginEvent,
    ) {
        handle.gesture_swipe_begin(data, event);
    }

    fn gesture_swipe_update(
        &mut self,
        data: &mut FavorState<BackendData>,
        handle: &mut PointerInnerHandle<'_, FavorState<BackendData>>,
        event: &GestureSwipeUpdateEvent,
    ) {
        handle.gesture_swipe_update(data, event);
    }

    fn gesture_swipe_end(
        &mut self,
        data: &mut FavorState<BackendData>,
        handle: &mut PointerInnerHandle<'_, FavorState<BackendData>>,
        event: &GestureSwipeEndEvent,
    ) {
        handle.gesture_swipe_end(data, event);
    }

    fn gesture_pinch_begin(
        &mut self,
        data: &mut FavorState<BackendData>,
        handle: &mut PointerInnerHandle<'_, FavorState<BackendData>>,
        event: &GesturePinchBeginEvent,
    ) {
        handle.gesture_pinch_begin(data, event);
    }

    fn gesture_pinch_update(
        &mut self,
        data: &mut FavorState<BackendData>,
        handle: &mut PointerInnerHandle<'_, FavorState<BackendData>>,
        event: &GesturePinchUpdateEvent,
    ) {
        handle.gesture_pinch_update(data, event);
    }

    fn gesture_pinch_end(
        &mut self,
        data: &mut FavorState<BackendData>,
        handle: &mut PointerInnerHandle<'_, FavorState<BackendData>>,
        event: &GesturePinchEndEvent,
    ) {
        handle.gesture_pinch_end(data, event);
    }

    fn gesture_hold_begin(
        &mut self,
        data: &mut FavorState<BackendData>,
        handle: &mut PointerInnerHandle<'_, FavorState<BackendData>>,
        event: &GestureHoldBeginEvent,
    ) {
        handle.gesture_hold_begin(data, event);
    }

    fn gesture_hold_end(
        &mut self,
        data: &mut FavorState<BackendData>,
        handle: &mut PointerInnerHandle<'_, FavorState<BackendData>>,
        event: &GestureHoldEndEvent,
    ) {
        handle.gesture_hold_end(data, event);
    }

    fn start_data(&self) -> &PointerGrabStartData<FavorState<BackendData>> {
        &self.start_data
    }

    fn unset(&mut self, data: &mut FavorState<BackendData>) {
        data.wm.cursor_override = None;
        data.wm.keyboard_drag = None;
        data.forget_drag_zone();
    }
}

pub struct TouchMoveSurfaceGrab<BackendData: Backend + 'static> {
    pub start_data: TouchGrabStartData<FavorState<BackendData>>,
    pub window: WindowElement,
    pub initial_window_location: Point<i32, Logical>,
    pub pending_unsnap: bool,
    pub last_location: Point<f64, Logical>,
    /// Another finger on a picture: both resize it.
    pub second: Option<(smithay::backend::input::TouchSlot, Point<f64, Logical>)>,
}

impl<BackendData: Backend> TouchGrab<FavorState<BackendData>> for TouchMoveSurfaceGrab<BackendData> {
    fn down(
        &mut self,
        data: &mut FavorState<BackendData>,
        _handle: &mut smithay::input::touch::TouchInnerHandle<'_, FavorState<BackendData>>,
        _focus: Option<(
            <FavorState<BackendData> as smithay::input::SeatHandler>::TouchFocus,
            Point<f64, Logical>,
        )>,
        event: &smithay::input::touch::DownEvent,
        _seq: Serial,
    ) {
        if self.second.is_none() && event.slot != self.start_data.slot && data.pip_pinch_begins(&self.window, [self.last_location, event.location]) {
            self.second = Some((event.slot, event.location));
        }
    }

    fn up(
        &mut self,
        data: &mut FavorState<BackendData>,
        handle: &mut smithay::input::touch::TouchInnerHandle<'_, FavorState<BackendData>>,
        event: &smithay::input::touch::UpEvent,
        seq: Serial,
    ) {
        if self.second.is_some_and(|(slot, _)| slot == event.slot || event.slot == self.start_data.slot) {
            handle.up(data, event, seq);
            handle.unset_grab(self, data);
            data.pip_pinch_ends(&self.window);
            return;
        }
        if event.slot != self.start_data.slot {
            return;
        }

        handle.up(data, event, seq);
        let zone = data.wm.snap_preview.zone;
        handle.unset_grab(self, data);
        data.drop_dragged_window(&self.window, zone, self.last_location);
    }

    fn motion(
        &mut self,
        data: &mut FavorState<BackendData>,
        _handle: &mut smithay::input::touch::TouchInnerHandle<'_, FavorState<BackendData>>,
        _focus: Option<(
            <FavorState<BackendData> as smithay::input::SeatHandler>::TouchFocus,
            Point<f64, Logical>,
        )>,
        event: &smithay::input::touch::MotionEvent,
        _seq: Serial,
    ) {
        if let Some((slot, at)) = self.second.as_mut().filter(|(slot, _)| *slot == event.slot) {
            (*slot, *at) = (event.slot, event.location);
            data.pip_pinch_moves(&self.window, [self.last_location, event.location]);
            return;
        }
        if event.slot != self.start_data.slot {
            return;
        }

        self.last_location = event.location;
        if let Some((_, at)) = self.second {
            data.pip_pinch_moves(&self.window, [event.location, at]);
            return;
        }
        if !drag_begins(data, &self.window, event.location, &mut self.start_data.location, &mut self.initial_window_location, &mut self.pending_unsnap) {
            return;
        }
        let delta = event.location - self.start_data.location;
        data.drag_window(&self.window, self.initial_window_location, delta, event.location);
    }

    fn frame(
        &mut self,
        _data: &mut FavorState<BackendData>,
        _handle: &mut smithay::input::touch::TouchInnerHandle<'_, FavorState<BackendData>>,
        _seq: Serial,
    ) {
    }

    fn cancel(
        &mut self,
        data: &mut FavorState<BackendData>,
        handle: &mut smithay::input::touch::TouchInnerHandle<'_, FavorState<BackendData>>,
        seq: Serial,
    ) {
        handle.cancel(data, seq);
        handle.unset_grab(self, data);
        if self.second.is_some() {
            data.pip_pinch_ends(&self.window);
        }
    }

    fn shape(
        &mut self,
        data: &mut FavorState<BackendData>,
        handle: &mut smithay::input::touch::TouchInnerHandle<'_, FavorState<BackendData>>,
        event: &smithay::input::touch::ShapeEvent,
        seq: Serial,
    ) {
        handle.shape(data, event, seq);
    }

    fn orientation(
        &mut self,
        data: &mut FavorState<BackendData>,
        handle: &mut smithay::input::touch::TouchInnerHandle<'_, FavorState<BackendData>>,
        event: &smithay::input::touch::OrientationEvent,
        seq: Serial,
    ) {
        handle.orientation(data, event, seq);
    }

    fn start_data(&self) -> &smithay::input::touch::GrabStartData<FavorState<BackendData>> {
        &self.start_data
    }

    fn unset(&mut self, data: &mut FavorState<BackendData>) {
        data.forget_drag_zone();
    }
}

bitflags::bitflags! {
    #[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
    pub struct ResizeEdge: u32 {
        const NONE = 0;
        const TOP = 1;
        const BOTTOM = 2;
        const LEFT = 4;
        const TOP_LEFT = 5;
        const BOTTOM_LEFT = 6;
        const RIGHT = 8;
        const TOP_RIGHT = 9;
        const BOTTOM_RIGHT = 10;
    }
}

impl From<xdg_toplevel::ResizeEdge> for ResizeEdge {
    #[inline]
    fn from(x: xdg_toplevel::ResizeEdge) -> Self {
        Self::from_bits_truncate(x as u32)
    }
}

#[derive(Debug, Clone, Copy, Eq, PartialEq)]
pub struct ResizeData {
    pub edges: ResizeEdge,
    pub initial_window_location: Point<i32, Logical>,
    pub initial_window_size: Size<i32, Logical>,
}

#[derive(Debug, Clone, Copy, Eq, PartialEq, Default)]
pub enum ResizeState {
    #[default]
    NotResizing,
    Resizing(ResizeData),
    WaitingForFinalAck(ResizeData, Serial),
    WaitingForCommit(ResizeData),
}

/// X11 windows acknowledge nothing: the resize is over with the button. Left as it was, every
/// later picture of the window would pull the edge that was dragged back to its old place.
fn end_x11_resize(window: &WindowElement) {
    let Some(surface) = window.wl_surface() else { return };
    with_states(&surface, |states| {
        if let Some(cell) = states.data_map.get::<RefCell<SurfaceData>>() {
            cell.borrow_mut().resize_state = ResizeState::NotResizing;
        }
    });
}

fn clamp_resize_frame_size(
    window: &WindowElement,
    initial: Size<i32, Logical>,
    edges: ResizeEdge,
    delta: Point<f64, Logical>,
) -> Size<i32, Logical> {
    let (mut dx, mut dy) = delta.into();
    let mut new_w = initial.w;
    let mut new_h = initial.h;

    if edges.intersects(ResizeEdge::LEFT | ResizeEdge::RIGHT) {
        if edges.intersects(ResizeEdge::LEFT) {
            dx = -dx;
        }
        new_w = (initial.w as f64 + dx).round() as i32;
    }

    if edges.intersects(ResizeEdge::TOP | ResizeEdge::BOTTOM) {
        if edges.intersects(ResizeEdge::TOP) {
            dy = -dy;
        }
        new_h = (initial.h as f64 + dy).round() as i32;
    }

    let header_h = if window.is_ssd() { HEADER_BAR_HEIGHT } else { 0 };
    let (min_size, max_size) = window.size_limits();

    let min_width = min_size.w.max(160);
    let min_height = min_size.h.max(80) + header_h;
    let max_width = if max_size.w == 0 {
        i32::MAX
    } else {
        max_size.w.max(min_width)
    };
    let max_height = if max_size.h == 0 {
        i32::MAX
    } else {
        (max_size.h + header_h).max(min_height)
    };

    (new_w.clamp(min_width, max_width), new_h.clamp(min_height, max_height)).into()
}

pub struct PointerResizeSurfaceGrab<BackendData: Backend + 'static> {
    pub start_data: PointerGrabStartData<FavorState<BackendData>>,
    pub window: WindowElement,
    pub edges: ResizeEdge,
    pub initial_window_location: Point<i32, Logical>,
    pub initial_window_size: Size<i32, Logical>,
    pub last_window_size: Size<i32, Logical>,
}

impl<BackendData: Backend> PointerGrab<FavorState<BackendData>>
    for PointerResizeSurfaceGrab<BackendData>
{
    fn motion(
        &mut self,
        data: &mut FavorState<BackendData>,
        handle: &mut PointerInnerHandle<'_, FavorState<BackendData>>,
        _focus: Option<(PointerFocusTarget, Point<f64, Logical>)>,
        event: &MotionEvent,
    ) {
        handle.motion(data, None, event);

        if !self.window.alive() {
            handle.unset_grab(self, data, event.serial, event.time, true);
            return;
        }

        let delta = event.location - self.start_data.location;
        self.last_window_size =
            clamp_resize_frame_size(&self.window, self.initial_window_size, self.edges, delta);
        let client_size = client_size_for_frame(&self.window, self.last_window_size);

        match &self.window.0.underlying_surface() {
            WindowSurface::Wayland(xdg) => {
                xdg.with_pending_state(|state| {
                    state.states.set(xdg_toplevel::State::Resizing);
                    state.size = Some(client_size);
                });
                xdg.send_pending_configure();
            }
            WindowSurface::X11(_) => data.configure_x11_resize(&self.window, client_size),
        }
        data.mark_dirty();
    }

    fn relative_motion(
        &mut self,
        data: &mut FavorState<BackendData>,
        handle: &mut PointerInnerHandle<'_, FavorState<BackendData>>,
        focus: Option<(PointerFocusTarget, Point<f64, Logical>)>,
        event: &RelativeMotionEvent,
    ) {
        handle.relative_motion(data, focus, event);
    }

    fn button(
        &mut self,
        data: &mut FavorState<BackendData>,
        handle: &mut PointerInnerHandle<'_, FavorState<BackendData>>,
        event: &ButtonEvent,
    ) {
        handle.button(data, event);
        if handle.current_pressed().is_empty() {
            data.wm.cursor_override = None;
            handle.unset_grab(self, data, event.serial, event.time, false);

            if self.window.alive() {
                let client_size = client_size_for_frame(&self.window, self.last_window_size);
                match &self.window.0.underlying_surface() {
                    WindowSurface::Wayland(xdg) => {
                        xdg.with_pending_state(|state| {
                            state.states.unset(xdg_toplevel::State::Resizing);
                            state.size = Some(client_size);
                        });
                        xdg.send_pending_configure();
                        if self.edges.intersects(ResizeEdge::TOP_LEFT) {
                            if let Some(mut location) = data.space.element_location(&self.window) {
                                let geometry = self.window.geometry();
                                if self.edges.intersects(ResizeEdge::LEFT) {
                                    location.x = self.initial_window_location.x
                                        + (self.initial_window_size.w - geometry.size.w);
                                }
                                if self.edges.intersects(ResizeEdge::TOP) {
                                    location.y = self.initial_window_location.y
                                        + (self.initial_window_size.h - geometry.size.h);
                                }
                                data.space.map_element(self.window.clone(), location, false);
                                if let Some(entry) = data.wm.window_by_id_mut(self.window.id()) {
                                    entry.location = location;
                                }
                                data.sync_space_stack_order();
                            }
                        }

                        if let Some(surface) = self.window.wl_surface() {
                            with_states(&surface, |states| {
                                if let Some(cell) = states.data_map.get::<RefCell<SurfaceData>>() {
                                    let mut sdata = cell.borrow_mut();
                                    if let ResizeState::Resizing(resize_data) = sdata.resize_state {
                                        sdata.resize_state =
                                            ResizeState::WaitingForFinalAck(resize_data, event.serial);
                                    }
                                }
                            });
                        }
                    }
                    WindowSurface::X11(_) => {
                        if self.edges.intersects(ResizeEdge::TOP_LEFT) {
                            if let Some(mut location) = data.space.element_location(&self.window) {
                                if self.edges.intersects(ResizeEdge::LEFT) {
                                    location.x = self.initial_window_location.x + (self.initial_window_size.w - self.last_window_size.w);
                                }
                                if self.edges.intersects(ResizeEdge::TOP) {
                                    location.y = self.initial_window_location.y + (self.initial_window_size.h - self.last_window_size.h);
                                }
                                data.space.map_element(self.window.clone(), location, false);
                                if let Some(entry) = data.wm.window_by_id_mut(self.window.id()) {
                                    entry.location = location;
                                }
                            }
                        }
                        data.configure_x11_resize(&self.window, client_size);
                        end_x11_resize(&self.window);
                    }
                }
            }

            let pos = handle.current_location();
            let under = data.surface_under(pos);
            handle.motion(
                data,
                under,
                &MotionEvent {
                    location: pos,
                    serial: SCOUNTER.next_serial(),
                    time: event.time,
                },
            );
            handle.frame(data);
            data.mark_dirty();
        }
    }

    fn axis(
        &mut self,
        data: &mut FavorState<BackendData>,
        handle: &mut PointerInnerHandle<'_, FavorState<BackendData>>,
        details: AxisFrame,
    ) {
        handle.axis(data, details)
    }

    fn frame(
        &mut self,
        data: &mut FavorState<BackendData>,
        handle: &mut PointerInnerHandle<'_, FavorState<BackendData>>,
    ) {
        handle.frame(data);
    }

    fn gesture_swipe_begin(
        &mut self,
        data: &mut FavorState<BackendData>,
        handle: &mut PointerInnerHandle<'_, FavorState<BackendData>>,
        event: &GestureSwipeBeginEvent,
    ) {
        handle.gesture_swipe_begin(data, event);
    }

    fn gesture_swipe_update(
        &mut self,
        data: &mut FavorState<BackendData>,
        handle: &mut PointerInnerHandle<'_, FavorState<BackendData>>,
        event: &GestureSwipeUpdateEvent,
    ) {
        handle.gesture_swipe_update(data, event);
    }

    fn gesture_swipe_end(
        &mut self,
        data: &mut FavorState<BackendData>,
        handle: &mut PointerInnerHandle<'_, FavorState<BackendData>>,
        event: &GestureSwipeEndEvent,
    ) {
        handle.gesture_swipe_end(data, event);
    }

    fn gesture_pinch_begin(
        &mut self,
        data: &mut FavorState<BackendData>,
        handle: &mut PointerInnerHandle<'_, FavorState<BackendData>>,
        event: &GesturePinchBeginEvent,
    ) {
        handle.gesture_pinch_begin(data, event);
    }

    fn gesture_pinch_update(
        &mut self,
        data: &mut FavorState<BackendData>,
        handle: &mut PointerInnerHandle<'_, FavorState<BackendData>>,
        event: &GesturePinchUpdateEvent,
    ) {
        handle.gesture_pinch_update(data, event);
    }

    fn gesture_pinch_end(
        &mut self,
        data: &mut FavorState<BackendData>,
        handle: &mut PointerInnerHandle<'_, FavorState<BackendData>>,
        event: &GesturePinchEndEvent,
    ) {
        handle.gesture_pinch_end(data, event);
    }

    fn gesture_hold_begin(
        &mut self,
        data: &mut FavorState<BackendData>,
        handle: &mut PointerInnerHandle<'_, FavorState<BackendData>>,
        event: &GestureHoldBeginEvent,
    ) {
        handle.gesture_hold_begin(data, event);
    }

    fn gesture_hold_end(
        &mut self,
        data: &mut FavorState<BackendData>,
        handle: &mut PointerInnerHandle<'_, FavorState<BackendData>>,
        event: &GestureHoldEndEvent,
    ) {
        handle.gesture_hold_end(data, event);
    }

    fn start_data(&self) -> &PointerGrabStartData<FavorState<BackendData>> {
        &self.start_data
    }

    fn unset(&mut self, data: &mut FavorState<BackendData>) {
        data.wm.cursor_override = None;
        data.wm.keyboard_drag = None;
        data.mark_dirty();
    }
}

pub struct TouchResizeSurfaceGrab<BackendData: Backend + 'static> {
    pub start_data: TouchGrabStartData<FavorState<BackendData>>,
    pub window: WindowElement,
    pub edges: ResizeEdge,
    pub initial_window_location: Point<i32, Logical>,
    pub initial_window_size: Size<i32, Logical>,
    pub last_window_size: Size<i32, Logical>,
}

impl<BackendData: Backend> TouchGrab<FavorState<BackendData>> for TouchResizeSurfaceGrab<BackendData> {
    fn down(
        &mut self,
        _data: &mut FavorState<BackendData>,
        _handle: &mut smithay::input::touch::TouchInnerHandle<'_, FavorState<BackendData>>,
        _focus: Option<(
            <FavorState<BackendData> as smithay::input::SeatHandler>::TouchFocus,
            Point<f64, Logical>,
        )>,
        _event: &smithay::input::touch::DownEvent,
        _seq: Serial,
    ) {
    }

    fn up(
        &mut self,
        data: &mut FavorState<BackendData>,
        handle: &mut smithay::input::touch::TouchInnerHandle<'_, FavorState<BackendData>>,
        event: &smithay::input::touch::UpEvent,
        _seq: Serial,
    ) {
        if event.slot != self.start_data.slot {
            return;
        }
        handle.unset_grab(self, data);

        if !self.window.alive() {
            return;
        }

        let client_size = client_size_for_frame(&self.window, self.last_window_size);
        match self.window.0.underlying_surface() {
            WindowSurface::Wayland(xdg) => {
                xdg.with_pending_state(|state| {
                    state.states.unset(xdg_toplevel::State::Resizing);
                    state.size = Some(client_size);
                });
                xdg.send_pending_configure();
                if self.edges.intersects(ResizeEdge::TOP_LEFT) {
                    if let Some(mut location) = data.space.element_location(&self.window) {
                        let geometry = self.window.geometry();
                        if self.edges.intersects(ResizeEdge::LEFT) {
                            location.x =
                                self.initial_window_location.x + (self.initial_window_size.w - geometry.size.w);
                        }
                        if self.edges.intersects(ResizeEdge::TOP) {
                            location.y =
                                self.initial_window_location.y + (self.initial_window_size.h - geometry.size.h);
                        }
                        data.space.map_element(self.window.clone(), location, false);
                        if let Some(entry) = data.wm.window_by_id_mut(self.window.id()) {
                            entry.location = location;
                        }
                        data.sync_space_stack_order();
                    }
                }

                if let Some(surface) = self.window.wl_surface() {
                    with_states(&surface, |states| {
                        if let Some(cell) = states.data_map.get::<RefCell<SurfaceData>>() {
                            let mut sdata = cell.borrow_mut();
                            if let ResizeState::Resizing(resize_data) = sdata.resize_state {
                                sdata.resize_state =
                                    ResizeState::WaitingForFinalAck(resize_data, event.serial);
                            }
                        }
                    });
                }
                data.mark_dirty();
            }
            WindowSurface::X11(_) => {
                if self.edges.intersects(ResizeEdge::TOP_LEFT) {
                    if let Some(mut location) = data.space.element_location(&self.window) {
                        if self.edges.intersects(ResizeEdge::LEFT) {
                            location.x = self.initial_window_location.x + (self.initial_window_size.w - self.last_window_size.w);
                        }
                        if self.edges.intersects(ResizeEdge::TOP) {
                            location.y = self.initial_window_location.y + (self.initial_window_size.h - self.last_window_size.h);
                        }
                        data.space.map_element(self.window.clone(), location, false);
                        if let Some(entry) = data.wm.window_by_id_mut(self.window.id()) {
                            entry.location = location;
                        }
                    }
                }
                data.configure_x11_resize(&self.window, client_size);
                end_x11_resize(&self.window);
            }
        }
    }

    fn motion(
        &mut self,
        data: &mut FavorState<BackendData>,
        handle: &mut smithay::input::touch::TouchInnerHandle<'_, FavorState<BackendData>>,
        _focus: Option<(
            <FavorState<BackendData> as smithay::input::SeatHandler>::TouchFocus,
            Point<f64, Logical>,
        )>,
        event: &smithay::input::touch::MotionEvent,
        _seq: Serial,
    ) {
        if event.slot != self.start_data.slot {
            return;
        }

        if !self.window.alive() {
            handle.unset_grab(self, data);
            return;
        }

        let delta = event.location - self.start_data.location;
        self.last_window_size =
            clamp_resize_frame_size(&self.window, self.initial_window_size, self.edges, delta);
        let client_size = client_size_for_frame(&self.window, self.last_window_size);

        match self.window.0.underlying_surface() {
            WindowSurface::Wayland(xdg) => {
                xdg.with_pending_state(|state| {
                    state.states.set(xdg_toplevel::State::Resizing);
                    state.size = Some(client_size);
                });
                xdg.send_pending_configure();
            }
            WindowSurface::X11(_) => data.configure_x11_resize(&self.window, client_size),
        }
        data.mark_dirty();
    }

    fn frame(
        &mut self,
        _data: &mut FavorState<BackendData>,
        _handle: &mut smithay::input::touch::TouchInnerHandle<'_, FavorState<BackendData>>,
        _seq: Serial,
    ) {
    }

    fn cancel(
        &mut self,
        data: &mut FavorState<BackendData>,
        handle: &mut smithay::input::touch::TouchInnerHandle<'_, FavorState<BackendData>>,
        seq: Serial,
    ) {
        handle.cancel(data, seq);
        handle.unset_grab(self, data);
    }

    fn shape(
        &mut self,
        data: &mut FavorState<BackendData>,
        handle: &mut smithay::input::touch::TouchInnerHandle<'_, FavorState<BackendData>>,
        event: &smithay::input::touch::ShapeEvent,
        seq: Serial,
    ) {
        handle.shape(data, event, seq);
    }

    fn orientation(
        &mut self,
        data: &mut FavorState<BackendData>,
        handle: &mut smithay::input::touch::TouchInnerHandle<'_, FavorState<BackendData>>,
        event: &smithay::input::touch::OrientationEvent,
        seq: Serial,
    ) {
        handle.orientation(data, event, seq);
    }

    fn start_data(&self) -> &smithay::input::touch::GrabStartData<FavorState<BackendData>> {
        &self.start_data
    }

    fn unset(&mut self, _data: &mut FavorState<BackendData>) {}
}

#[cfg(test)]
mod magnet_tests {
    use super::*;

    #[test]
    fn magnet_sticks_to_screen_and_neighbour_edges() {
        let wa = Rectangle::new((0, 34).into(), (1920, 1000).into());
        let size = Size::from((800, 600));
        assert_eq!(magnet_location((9, 200).into(), size, wa, &[]).x, 0);
        assert_eq!(magnet_location((20, 200).into(), size, wa, &[]).x, 20);
        assert_eq!(magnet_location((1115, 200).into(), size, wa, &[]).x, 1120);
        assert_eq!(magnet_location((300, 430).into(), size, wa, &[]).y, 434);
        let other = Rectangle::new((1000, 100).into(), (500, 500).into());
        assert_eq!(magnet_location((195, 300).into(), size, wa, &[other]).x, 200);
        assert_eq!(magnet_location((195, 700).into(), size, wa, &[other]).x, 195);
    }
}
