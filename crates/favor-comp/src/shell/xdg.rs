use std::cell::RefCell;

use smithay::{
    desktop::{
        find_popup_root_surface, get_popup_toplevel_coords, layer_map_for_output, space::SpaceElement,
        PopupKeyboardGrab, PopupKind, PopupPointerGrab, PopupUngrabStrategy, Space, Window,
        WindowSurfaceType,
    },
    input::{
        pointer::{CursorIcon, Focus, GrabStartData as PointerGrabStartData},
        Seat,
    },
    output::Output,
    reexports::{
        wayland_protocols::xdg::{decoration as xdg_decoration, shell::server::xdg_toplevel},
        wayland_server::{
            backend::ObjectId,
            protocol::{wl_output, wl_seat, wl_surface::WlSurface},
            Resource,
        },
    },
    utils::{Logical, Point, Serial, Size},
    wayland::{
        compositor::with_states,
        seat::WaylandFocus,
        shell::xdg::{
            Configure, PopupSurface, PositionerState, ShellClient, ToplevelSurface, XdgShellHandler, XdgShellState,
            XdgToplevelSurfaceData,
        },
    },
};
use tracing::{trace, warn};

use crate::{
    focus::KeyboardFocusTarget,
    shell::{TouchMoveSurfaceGrab, TouchResizeSurfaceGrab},
    state::{Backend, FavorState},
    wm::{cursor_for_resize_edge, WindowSnapState, WmState},
};

use super::{
    PointerMoveSurfaceGrab, PointerResizeSurfaceGrab,
    ResizeData, ResizeEdge, ResizeState, SurfaceData, WindowElement,
};

impl<BackendData: Backend + 'static> XdgShellHandler for FavorState<BackendData> {
    fn xdg_shell_state(&mut self) -> &mut XdgShellState {
        &mut self.xdg_shell_state
    }

    fn client_pong(&mut self, client: ShellClient) {
        let answered: Vec<u64> = self
            .wm
            .windows
            .iter()
            .filter(|w| w.window.0.toplevel().is_some_and(|t| t.alive() && t.client() == client))
            .map(|w| w.id)
            .collect();
        self.wm_window_answered(&answered);
    }

    fn parent_changed(&mut self, _surface: ToplevelSurface) {
        self.sync_space_stack_order();
        self.sync_shell_wm_state();
        self.mark_dirty();
    }

    fn new_toplevel(&mut self, surface: ToplevelSurface) {
        let window = WindowElement(Window::new_wayland_window(surface.clone()));
        self.wm_add_window(window);
        self.mark_dirty();
    }

    fn toplevel_destroyed(&mut self, _surface: ToplevelSurface) {
        self.wm_cleanup_dead_windows();
    }

    fn new_popup(&mut self, surface: PopupSurface, _positioner: PositionerState) {
        self.unconstrain_popup(&surface);

        if let Err(err) = self.popups.track_popup(PopupKind::from(surface)) {
            warn!("Failed to track popup: {}", err);
        }
        self.mark_dirty();
    }

    fn reposition_request(&mut self, surface: PopupSurface, positioner: PositionerState, token: u32) {
        surface.with_pending_state(|state| {
            let geometry = positioner.get_geometry();
            state.geometry = geometry;
            state.positioner = positioner;
        });
        self.unconstrain_popup(&surface);
        surface.send_repositioned(token);
        self.mark_dirty();
    }

    fn move_request(&mut self, surface: ToplevelSurface, seat: wl_seat::WlSeat, serial: Serial) {
        if self.is_installer_mode() && surface.parent().is_none() {
            return;
        }
        let Some(seat) = Seat::<FavorState<BackendData>>::from_resource(&seat) else {
            return;
        };
        self.move_request_xdg(&surface, &seat, serial)
    }

    fn resize_request(
        &mut self,
        surface: ToplevelSurface,
        seat: wl_seat::WlSeat,
        serial: Serial,
        edges: xdg_toplevel::ResizeEdge,
    ) {
        if self.is_installer_mode() && surface.parent().is_none() {
            return;
        }
        let Some(seat) = Seat::<FavorState<BackendData>>::from_resource(&seat) else {
            return;
        };

        if let Some(touch) = seat.get_touch() {
            if touch.has_grab(serial) {
                let Some(start_data) = touch.grab_start_data() else {
                    return;
                };
                let Some(window) = self.window_for_surface(surface.wl_surface()) else {
                    return;
                };

                if !start_data
                    .focus
                    .as_ref()
                    .is_some_and(|(target, _)| target.same_client_as(&surface.wl_surface().id()))
                {
                    return;
                }
                self.install_touch_resize_grab(window, edges.into(), start_data, serial);
                return;
            }
        }

        let Some(start_data) = self.press_of_request(&surface.wl_surface().id(), serial) else {
            return;
        };
        let Some(window) = self.window_for_surface(surface.wl_surface()) else {
            return;
        };

        self.install_pointer_resize_grab(window, edges.into(), start_data, serial);
    }

    fn ack_configure(&mut self, surface: WlSurface, configure: Configure) {
        if let Configure::Toplevel(configure) = configure {
            if let Some(serial) = with_states(&surface, |states| {
                if let Some(data) = states.data_map.get::<RefCell<SurfaceData>>() {
                    if let ResizeState::WaitingForFinalAck(_, serial) = data.borrow().resize_state {
                        return Some(serial);
                    }
                }
                None
            }) {
                let is_resizing = with_states(&surface, |states| {
                    states
                        .data_map
                        .get::<XdgToplevelSurfaceData>()
                        .and_then(|d| d.lock().ok())
                        .map(|d| d.current.states.contains(xdg_toplevel::State::Resizing))
                        .unwrap_or(false)
                });

                if configure.serial >= serial && is_resizing {
                    with_states(&surface, |states| {
                        if let Some(cell) = states.data_map.get::<RefCell<SurfaceData>>() {
                            let mut data = cell.borrow_mut();
                            if let ResizeState::WaitingForFinalAck(resize_data, _) = data.resize_state {
                                data.resize_state = ResizeState::WaitingForCommit(resize_data);
                            }
                        }
                    });
                }
            }

            if let Some(window) = self.window_for_surface(&surface) {
                use xdg_decoration::zv1::server::zxdg_toplevel_decoration_v1::Mode;
                let is_fullscreen = configure
                    .state
                    .states
                    .contains(xdg_toplevel::State::Fullscreen);
                let is_installer_root = self.is_installer_mode()
                    && window
                        .0
                        .toplevel()
                        .is_some_and(|tl| tl.parent().is_none());
                let is_ssd = !is_fullscreen
                    && !is_installer_root
                    && configure
                        .state
                        .decoration_mode
                        .map(|mode| mode == Mode::ServerSide)
                        .unwrap_or(false);
                if window.wants_ssd() != is_ssd {
                    window.set_ssd(is_ssd);
                    let id = window.id();
                    if let Some(snap_state) = self.wm.window_by_id(id).map(|w| w.snap_state) {
                        match snap_state {
                            WindowSnapState::Maximized => {
                                let work_area = self.work_area_for_window(&window);
                                let client_size = crate::wm::client_size_for_frame(&window, work_area.size);
                                #[allow(irrefutable_let_patterns)]
                                if let Some(toplevel) = window.0.toplevel() {
                                    toplevel.with_pending_state(|state| {
                                        state.size = Some(client_size);
                                    });
                                    toplevel.send_pending_configure();
                                }
                            }
                            WindowSnapState::Snapped(zone) => {
                                let work_area = self.work_area_for_window(&window);
                                let target = crate::wm::snap_rect(zone, work_area);
                                let client_size = crate::wm::client_size_for_frame(&window, target.size);
                                #[allow(irrefutable_let_patterns)]
                                if let Some(toplevel) = window.0.toplevel() {
                                    toplevel.with_pending_state(|state| {
                                        state.size = Some(client_size);
                                    });
                                    toplevel.send_pending_configure();
                                }
                            }
                            WindowSnapState::Floating => {}
                        }
                    }
                    self.mark_dirty();
                }
            }
        }
    }

    fn fullscreen_request(&mut self, surface: ToplevelSurface, mut wl_output: Option<wl_output::WlOutput>) {
        if surface
            .current_state()
            .capabilities
            .contains(xdg_toplevel::WmCapabilities::Fullscreen)
        {
            let wl_surface = surface.wl_surface();
            // The monitor the program named, else the one the window is on: the size and the
            // monitor must be the same one.
            let output = wl_output
                .as_ref()
                .and_then(Output::from_resource)
                .or_else(|| {
                    self.window_for_surface(wl_surface)
                        .and_then(|w| self.wm_output_of_window(&w))
                })
                .or_else(|| self.space.outputs().next().cloned());
            let output_geometry = output.as_ref().and_then(|o| self.space.output_geometry(o));

            if let (Some(geometry), Some(output)) = (output_geometry, output) {
                let Ok(client) = self.display_handle.get_client(wl_surface.id()) else {
                    return;
                };
                for output in output.client_outputs(&client) {
                    wl_output = Some(output);
                }
                let window = self.window_for_surface(wl_surface);
                if let Some(window) = window {
                    surface.with_pending_state(|state| {
                        state.states.set(xdg_toplevel::State::Fullscreen);
                        state.size = Some(geometry.size);
                        state.fullscreen_output = wl_output;
                    });
                    self.wm_place_fullscreen(&window, &output);
                    trace!("Fullscreening: {:?}", window);
                    self.sync_foreign_toplevels();
                    self.mark_dirty();
                }
            }
        }

        if surface.is_initial_configure_sent() {
            surface.send_configure();
        }
    }

    fn unfullscreen_request(&mut self, surface: ToplevelSurface) {
        if self.is_installer_mode() && surface.parent().is_none() {
            return;
        }
        if !surface
            .current_state()
            .states
            .contains(xdg_toplevel::State::Fullscreen)
        {
            return;
        }

        // Back to its place: a maximized or snapped window gets that size again (it still has the
        // Maximized/Tiled state, so the program shows "restore" — with no size it would fall back
        // to its floating size). A floating one keeps its own size.
        let size = self.window_for_surface(surface.wl_surface()).and_then(|w| {
            self.wm_unplace_fullscreen(&w)
                .filter(|(_, layout)| *layout)
                .map(|(r, _)| crate::wm::client_size_for_frame(&w, r.size))
        });
        surface.with_pending_state(|state| {
            state.states.unset(xdg_toplevel::State::Fullscreen);
            state.size = size;
            state.fullscreen_output = None;
        });

        surface.send_pending_configure();
        self.sync_foreign_toplevels();
    }

    fn maximize_request(&mut self, surface: ToplevelSurface) {
        if surface
            .current_state()
            .capabilities
            .contains(xdg_toplevel::WmCapabilities::Maximize)
        {
            if let Some(window) = self.window_for_surface(surface.wl_surface()) {
                let _ = self.wm_maximize_window_in(window.id(), None);
                return;
            }
        }

        if surface.is_initial_configure_sent() {
            surface.send_configure();
        }
    }

    fn unmaximize_request(&mut self, surface: ToplevelSurface) {
        if self.is_installer_mode() && surface.parent().is_none() {
            return;
        }
        if let Some(window) = self.window_for_surface(surface.wl_surface()) {
            let _ = self.wm_restore_window(window.id());
        }
    }

    fn show_window_menu(
        &mut self,
        surface: ToplevelSurface,
        _seat: wl_seat::WlSeat,
        _serial: Serial,
        location: Point<i32, Logical>,
    ) {
        let Some(window) = self.window_for_surface(surface.wl_surface()) else { return };
        let Some(origin) = self.space.element_location(&window) else { return };
        let bar = if window.is_ssd() { crate::decorations::HEADER_BAR_HEIGHT } else { 0 };
        let at = origin + location + Point::from((0, bar)) ;
        self.open_window_menu(window.id(), Some(at.to_f64()));
    }

    fn minimize_request(&mut self, surface: ToplevelSurface) {
        if self.is_installer_mode() && surface.parent().is_none() {
            return;
        }
        let is_fullscreen = surface
            .current_state()
            .states
            .contains(xdg_toplevel::State::Fullscreen);
        if let Some(window) = self.window_for_surface(surface.wl_surface()) {
            if self.wm_keeps_fullscreen_shown(is_fullscreen, &window) {
                trace!("Wayland fullscreen window kept: focus went to another monitor");
                return;
            }
            if !self.nav_leaves(window.id()) {
                self.wm_minimize_for_program(window.id());
            }
        }
    }

    fn grab(&mut self, surface: PopupSurface, seat: wl_seat::WlSeat, serial: Serial) {
        let Some(seat) = Seat::<FavorState<BackendData>>::from_resource(&seat) else {
            return;
        };
        if self.is_session_locked() {
            // Menus of hidden windows must not capture input from the lock screen.
            surface.send_popup_done();
            return;
        }
        let kind = PopupKind::Xdg(surface);
        if let Some(root) = find_popup_root_surface(&kind).ok().and_then(|root| {
            self.window_for_surface(&root)
                .map(KeyboardFocusTarget::from)
                .or_else(|| {
                    self.space
                        .outputs()
                        .find_map(|o| {
                            let map = layer_map_for_output(o);
                            map.layer_for_surface(&root, WindowSurfaceType::TOPLEVEL).cloned()
                        })
                        .map(KeyboardFocusTarget::LayerSurface)
                })
        }) {
            let ret = self.popups.grab_popup(root, kind, &seat, serial);

            if let Ok(mut grab) = ret {
                if let Some(keyboard) = seat.get_keyboard() {
                    if keyboard.is_grabbed()
                        && !(keyboard.has_grab(serial)
                            || keyboard.has_grab(grab.previous_serial().unwrap_or(serial)))
                    {
                        grab.ungrab(PopupUngrabStrategy::All);
                        return;
                    }
                    keyboard.set_focus(self, grab.current_grab(), serial);
                    keyboard.set_grab(self, PopupKeyboardGrab::new(&grab), serial);
                }
                if let Some(pointer) = seat.get_pointer() {
                    if pointer.is_grabbed()
                        && !(pointer.has_grab(serial)
                            || pointer.has_grab(grab.previous_serial().unwrap_or_else(|| grab.serial())))
                    {
                        grab.ungrab(PopupUngrabStrategy::All);
                        return;
                    }
                    pointer.set_grab(self, PopupPointerGrab::new(&grab), serial, Focus::Keep);
                }
            }
        }
    }
}

impl<BackendData: Backend + 'static> FavorState<BackendData> {
    pub fn move_request_xdg(&mut self, surface: &ToplevelSurface, seat: &Seat<Self>, serial: Serial) {
        if let Some(touch) = seat.get_touch() {
            if touch.has_grab(serial) {
                let Some(start_data) = touch.grab_start_data() else {
                    return;
                };
                let Some(window) = self.window_for_surface(surface.wl_surface()) else {
                    return;
                };

                if !start_data
                    .focus
                    .as_ref()
                    .is_some_and(|(target, _)| target.same_client_as(&surface.wl_surface().id()))
                {
                    return;
                }

                self.install_touch_move_grab(window, start_data, serial);
                return;
            }
        }

        let Some(start_data) = self.press_of_request(&surface.wl_surface().id(), serial) else {
            return;
        };
        let Some(window) = self.window_for_surface(surface.wl_surface()) else {
            return;
        };

        self.install_pointer_move_grab(window, start_data, serial);
    }

    /// The press a program names when it asks for its window to be moved or resized: the serial of
    /// a button that is still held, pressed in that program. The press may be under a menu's or a
    /// drag's grab by now, or be the tip of a pen the program listens to.
    fn press_of_request(&mut self, program: &ObjectId, serial: Serial) -> Option<PointerGrabStartData<Self>> {
        let start = if self.pointer.has_grab(serial) {
            self.pointer.grab_start_data()?
        } else {
            let press = self.last_press.as_ref().filter(|p| p.serial == serial)?;
            if !press.pen && self.pointer.current_pressed().is_empty() {
                return None;
            }
            self.pen_drag = press.pen;
            press.start.clone()
        };
        start.focus.as_ref().is_some_and(|(target, _)| target.same_client_as(program)).then_some(start)
    }

    pub(super) fn install_touch_move_grab(
        &mut self,
        window: WindowElement,
        start_data: smithay::input::touch::GrabStartData<Self>,
        serial: Serial,
    ) {
        let Some(touch) = self.seat.get_touch() else { return };
        let id = window.id();
        if self.tablet_mode.holds(id) {
            return;
        }
        let _ = self.wm_focus_window(id);
        let pending_unsnap = self.wm.window_by_id(id).is_some_and(|w| w.snap_state.is_tiled_or_maximized());
        if !pending_unsnap {
            if let Some(entry) = self.wm.window_by_id_mut(id) {
                entry.anim = None;
            }
        }
        let Some(initial_window_location) = self
            .space
            .element_location(&window)
            .or_else(|| self.wm.window_by_id(id).map(|w| w.location))
        else {
            return;
        };
        let last_location = start_data.location;
        let grab = TouchMoveSurfaceGrab { start_data, window, initial_window_location, pending_unsnap, last_location, second: None };
        touch.set_grab(self, grab, serial);
        self.mark_dirty();
    }

    pub(super) fn install_touch_resize_grab(
        &mut self,
        window: WindowElement,
        edges: ResizeEdge,
        start_data: smithay::input::touch::GrabStartData<Self>,
        serial: Serial,
    ) {
        let Some(touch) = self.seat.get_touch() else { return };
        let Some((initial_window_location, initial_window_size)) = self.begin_resize(&window, edges) else {
            return;
        };
        let grab = TouchResizeSurfaceGrab {
            start_data,
            window,
            edges,
            initial_window_location,
            initial_window_size,
            last_window_size: initial_window_size,
        };
        touch.set_grab(self, grab, serial);
        self.mark_dirty();
    }

    /// A finger on the title bar of a window: the window goes with it.
    pub fn start_touch_move_grab(
        &mut self,
        window: WindowElement,
        slot: smithay::backend::input::TouchSlot,
        serial: Serial,
        location: Point<f64, Logical>,
    ) {
        let start_data = smithay::input::touch::GrabStartData { focus: None, slot, location };
        self.install_touch_move_grab(window, start_data, serial);
    }

    /// A finger on the edge of a window: the edge goes with it.
    pub fn start_touch_resize_grab(
        &mut self,
        window: WindowElement,
        edges: ResizeEdge,
        slot: smithay::backend::input::TouchSlot,
        serial: Serial,
        location: Point<f64, Logical>,
    ) {
        let start_data = smithay::input::touch::GrabStartData { focus: None, slot, location };
        self.install_touch_resize_grab(window, edges, start_data, serial);
    }

    /// Prepares a window for resizing by `edges`: its place and size now.
    fn begin_resize(
        &mut self,
        window: &WindowElement,
        edges: ResizeEdge,
    ) -> Option<(Point<i32, Logical>, Size<i32, Logical>)> {
        let surface = window.wl_surface().map(|s| s.into_owned())?;
        let id = window.id();
        if self.tablet_mode.holds(id) {
            return None;
        }
        let _ = self.wm_focus_window(id);
        let size = window.geometry().size;
        let loc = self
            .space
            .element_location(window)
            .or_else(|| self.wm.window_by_id(id).map(|w| w.location))?;
        if let Some(entry) = self.wm.window_by_id_mut(id) {
            entry.snap_state = WindowSnapState::Floating;
            entry.anim = None;
        }
        with_states(&surface, |states| {
            if let Some(cell) = states.data_map.get::<RefCell<SurfaceData>>() {
                cell.borrow_mut().resize_state = ResizeState::Resizing(ResizeData {
                    edges,
                    initial_window_location: loc,
                    initial_window_size: size,
                });
            }
        });
        Some((loc, size))
    }

    /// Start a compositor-initiated move grab (e.g. Super+Left-drag anywhere on a window).
    pub fn start_compositor_move_grab(
        &mut self,
        window: WindowElement,
        button: u32,
        serial: Serial,
        location: Point<f64, Logical>,
    ) {
        let start_data = PointerGrabStartData {
            focus: None,
            button,
            location,
        };
        self.install_pointer_move_grab(window, start_data, serial);
    }

    /// Start a compositor-initiated resize grab (e.g. clicking the 8 px edge/corner zone).
    pub fn start_compositor_resize_grab(
        &mut self,
        window: WindowElement,
        edges: ResizeEdge,
        button: u32,
        serial: Serial,
        location: Point<f64, Logical>,
    ) {
        let start_data = PointerGrabStartData {
            focus: None,
            button,
            location,
        };
        self.install_pointer_resize_grab(window, edges, start_data, serial);
    }

    pub(super) fn install_pointer_move_grab(
        &mut self,
        window: WindowElement,
        start_data: PointerGrabStartData<Self>,
        serial: Serial,
    ) {
        let id = window.id();
        let _ = self.wm_focus_window(id);
        if self.tablet_mode.holds(id) {
            return;
        }
        let pending_unsnap = self
            .wm
            .window_by_id(id)
            .is_some_and(|w| w.snap_state.is_tiled_or_maximized() && w.fullscreen_on.is_none());
        if !pending_unsnap {
            if let Some(entry) = self.wm.window_by_id_mut(id) {
                entry.anim = None;
            }
        }

        let pointer = self.pointer.clone();
        let initial_window_location = self
            .space
            .element_location(&window)
            .or_else(|| self.wm.window_by_id(id).map(|w| w.location))
            .unwrap_or_default();

        self.wm.cursor_override = Some(CursorIcon::Grabbing);
        let grab = PointerMoveSurfaceGrab {
            start_data,
            window,
            initial_window_location,
            pending_unsnap,
        };

        pointer.set_grab(self, grab, serial, Focus::Clear);
        self.mark_dirty();
    }

    pub(super) fn install_pointer_resize_grab(
        &mut self,
        window: WindowElement,
        edges: ResizeEdge,
        start_data: PointerGrabStartData<Self>,
        serial: Serial,
    ) {
        let Some((initial_window_location, initial_window_size)) = self.begin_resize(&window, edges) else {
            return;
        };

        self.wm.cursor_override = cursor_for_resize_edge(edges);

        let grab = PointerResizeSurfaceGrab {
            start_data,
            window,
            edges,
            initial_window_location,
            initial_window_size,
            last_window_size: initial_window_size,
        };

        let pointer = self.pointer.clone();
        pointer.set_grab(self, grab, serial, Focus::Clear);
        self.mark_dirty();
    }

    fn unconstrain_popup(&self, popup: &PopupSurface) {
        let Ok(root) = find_popup_root_surface(&PopupKind::Xdg(popup.clone())) else {
            return;
        };
        let Some(window) = self.window_for_surface(&root) else {
            return;
        };

        let Some(window_loc) = self.space.element_location(&window) else {
            return;
        };
        let header_y = if window.is_ssd() {
            super::ssd::HEADER_BAR_HEIGHT
        } else {
            0
        };
        let client_loc = Point::from((window_loc.x, window_loc.y + header_y));

        let parent_loc = client_loc + get_popup_toplevel_coords(&PopupKind::Xdg(popup.clone()));

        // The monitor of what was clicked (a window may lie across two), and of it the part the
        // panel and the dock leave free: a menu must not end under the dock. Over a fullscreen
        // window there are no panels; nor may a menu that needs the whole height lose its end.
        let (mut anchor, size) =
            popup.with_pending_state(|state| (state.positioner.anchor_rect, state.positioner.rect_size));
        anchor.loc += parent_loc;
        let Some(output) = self.output_of_rect(anchor) else {
            return;
        };
        let Some(monitor) = self.space.output_geometry(&output) else {
            return;
        };
        let free = self.work_area_for_output(&output);
        let fullscreen = self.active_fullscreen_on_output(&output).as_ref() == Some(&window);
        let mut target = if fullscreen || size.w > free.size.w || size.h > free.size.h {
            monitor
        } else {
            free
        };
        target.loc -= parent_loc;
        popup.with_pending_state(|state| {
            state.geometry = state.positioner.get_unconstrained_geometry(target);
        });
    }
}

pub(super) fn handle_toplevel_commit(
    space: &mut Space<WindowElement>,
    wm: &mut WmState,
    surface: &WlSurface,
) -> Option<()> {
    let window = wm
        .window_for_surface(surface)
        .map(|w| w.window.clone())
        .or_else(|| {
            space
                .elements()
                .find(|w| w.wl_surface().as_deref() == Some(surface))
                .cloned()
        })?;

    let mut window_loc = space.element_location(&window)?;
    let geometry = window.geometry();

    let new_loc: Point<Option<i32>, Logical> = with_states(window.wl_surface().as_deref()?, |states| {
        let data = states.data_map.get::<RefCell<SurfaceData>>()?.borrow();

        if let ResizeState::Resizing(resize_data) = data.resize_state {
            let edges = resize_data.edges;
            let loc = resize_data.initial_window_location;
            let size = resize_data.initial_window_size;

            edges.intersects(ResizeEdge::TOP_LEFT).then(|| {
                let new_x = edges
                    .intersects(ResizeEdge::LEFT)
                    .then_some(loc.x + (size.w - geometry.size.w));

                let new_y = edges
                    .intersects(ResizeEdge::TOP)
                    .then_some(loc.y + (size.h - geometry.size.h));

                (new_x, new_y).into()
            })
        } else {
            None
        }
    })?;

    if let Some(new_x) = new_loc.x {
        window_loc.x = new_x;
    }
    if let Some(new_y) = new_loc.y {
        window_loc.y = new_y;
    }

    if new_loc.x.is_some() || new_loc.y.is_some() {
        let id = window.id();
        space.map_element(window, window_loc, false);
        if let Some(entry) = wm.window_by_id_mut(id) {
            entry.location = window_loc;
        }
    }

    Some(())
}
