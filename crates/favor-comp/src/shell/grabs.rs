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

        let delta = event.location - self.start_data.location;

        if self.pending_unsnap {
            let dist_sq = delta.x * delta.x + delta.y * delta.y;
            if dist_sq < DRAG_UNSNAP_THRESHOLD_PX * DRAG_UNSNAP_THRESHOLD_PX {
                return;
            }
            self.pending_unsnap = false;
            if let Some(new_loc) = data.wm_unsnap_for_drag(self.window.id(), event.location) {
                self.initial_window_location = new_loc;
                self.start_data.location = event.location;
            }
            data.mark_dirty();
            return;
        }

        let work_area = data.work_area_for_point(event.location);
        let mut new_location = (self.initial_window_location.to_f64() + delta).to_i32_round();
        new_location = magnet_for(data, &self.window, new_location, work_area);
        if new_location.y < work_area.loc.y {
            new_location.y = work_area.loc.y;
        }

        data.space.map_element(self.window.clone(), new_location, false);
        if let Some(entry) = data.wm.window_by_id_mut(self.window.id()) {
            entry.location = new_location;
            if let Some(anim) = entry.anim.as_mut() {
                anim.update_drag_target_loc(new_location);
            }
        }
        data.sync_space_stack_order();

        // Snap layouts panel near the top centre (Windows 11 / Ubuntu): a hovered cell decides
        // the zone; elsewhere the usual edge/corner zones apply.
        let animate = data.wm.animations_enabled();
        let panel_wanted = crate::wm::snap_layouts_wanted(event.location, work_area, data.wm.snap_layouts.is_visible());
        data.wm.snap_layouts.set_visible(panel_wanted, work_area, animate);
        let layout_hit = if panel_wanted { crate::wm::snap_layouts_hit(event.location, work_area) } else { None };
        data.wm.snap_layouts.hovered = layout_hit;
        let over_panel = panel_wanted && {
            let (p, _) = crate::wm::snap_layouts_geometry(work_area);
            event.location.x >= p.loc.x && event.location.x <= p.loc.x + p.size.w && event.location.y >= p.loc.y && event.location.y <= p.loc.y + p.size.h
        };
        let zone = match layout_hit {
            Some((_, z)) => Some(z),
            None if over_panel => None,
            None => detect_snap_zone(event.location, work_area),
        };
        data.wm
            .snap_preview
            .set_zone(zone, work_area, animate, Some(self.window.id()));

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
            let pending_zone = data.wm.snap_preview.zone;
            let animate = data.wm.animations_enabled();
            data.wm.snap_preview.clear(animate);
            let wa = data.wm.snap_layouts.work_area;
            data.wm.snap_layouts.set_visible(false, wa, animate);
            data.wm.cursor_override = None;

            handle.unset_grab(self, data, event.serial, event.time, false);

            if let Some(zone) = pending_zone {
                let _ = data.wm_snap_window(self.window.id(), zone);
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
        let animate = data.wm.animations_enabled();
        data.wm.snap_preview.clear(animate);
        data.wm.cursor_override = None;
        data.mark_dirty();
    }
}

pub struct TouchMoveSurfaceGrab<BackendData: Backend + 'static> {
    pub start_data: TouchGrabStartData<FavorState<BackendData>>,
    pub window: WindowElement,
    pub initial_window_location: Point<i32, Logical>,
}

impl<BackendData: Backend> TouchGrab<FavorState<BackendData>> for TouchMoveSurfaceGrab<BackendData> {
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
        seq: Serial,
    ) {
        if event.slot != self.start_data.slot {
            return;
        }

        handle.up(data, event, seq);
        handle.unset_grab(self, data);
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
        if event.slot != self.start_data.slot {
            return;
        }

        let delta = event.location - self.start_data.location;
        let work_area = data.work_area_for_point(event.location);
        let mut new_location = (self.initial_window_location.to_f64() + delta).to_i32_round();
        new_location = magnet_for(data, &self.window, new_location, work_area);
        if new_location.y < work_area.loc.y {
            new_location.y = work_area.loc.y;
        }
        data.space.map_element(self.window.clone(), new_location, false);
        if let Some(entry) = data.wm.window_by_id_mut(self.window.id()) {
            entry.location = new_location;
            if let Some(anim) = entry.anim.as_mut() {
                anim.update_drag_target_loc(new_location);
            }
        }
        data.sync_space_stack_order();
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
    let (min_size, max_size) = if let Some(surface) = window.wl_surface() {
        with_states(&surface, |states| {
            let mut guard = states.cached_state.get::<SurfaceCachedState>();
            let data = guard.current();
            (data.min_size, data.max_size)
        })
    } else {
        ((0, 0).into(), (0, 0).into())
    };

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
