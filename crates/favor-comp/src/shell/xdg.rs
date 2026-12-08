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
            protocol::{wl_output, wl_seat, wl_surface::WlSurface},
            Resource,
        },
    },
    utils::{Logical, Point, Serial},
    wayland::{
        compositor::with_states,
        seat::WaylandFocus,
        shell::xdg::{
            Configure, PopupSurface, PositionerState, ToplevelSurface, XdgShellHandler, XdgShellState,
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
    fullscreen_output_geometry, FullscreenSurface, PointerMoveSurfaceGrab, PointerResizeSurfaceGrab,
    ResizeData, ResizeEdge, ResizeState, SurfaceData, WindowElement,
};

impl<BackendData: Backend + 'static> XdgShellHandler for FavorState<BackendData> {
    fn xdg_shell_state(&mut self) -> &mut XdgShellState {
        &mut self.xdg_shell_state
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
                let geometry = window.geometry();
                let Some(loc) = self.space.element_location(&window) else {
                    return;
                };
                let (initial_window_location, initial_window_size) = (loc, geometry.size);

                with_states(surface.wl_surface(), move |states| {
                    if let Some(cell) = states.data_map.get::<RefCell<SurfaceData>>() {
                        cell.borrow_mut().resize_state = ResizeState::Resizing(ResizeData {
                            edges: edges.into(),
                            initial_window_location,
                            initial_window_size,
                        });
                    }
                });

                let grab = TouchResizeSurfaceGrab {
                    start_data,
                    window,
                    edges: edges.into(),
                    initial_window_location,
                    initial_window_size,
                    last_window_size: initial_window_size,
                };

                touch.set_grab(self, grab, serial);
                return;
            }
        }

        let Some(pointer) = seat.get_pointer() else {
            return;
        };
        if !pointer.has_grab(serial) {
            return;
        }
        let Some(start_data) = pointer.grab_start_data() else {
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
                if window.is_ssd() != is_ssd {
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
            let output_geometry = fullscreen_output_geometry(wl_surface, wl_output.as_ref(), &mut self.space);

            if let Some(geometry) = output_geometry {
                let Some(output) = wl_output
                    .as_ref()
                    .and_then(Output::from_resource)
                    .or_else(|| self.space.outputs().next().cloned())
                else {
                    return;
                };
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
                    output.user_data().insert_if_missing(FullscreenSurface::default);
                    if let Some(fs) = output.user_data().get::<FullscreenSurface>() {
                        fs.set(window.clone());
                    }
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

        let ret = surface.with_pending_state(|state| {
            state.states.unset(xdg_toplevel::State::Fullscreen);
            state.size = None;
            state.fullscreen_output.take()
        });
        if let Some(output) = ret.as_ref().and_then(Output::from_resource) {
            if let Some(fullscreen) = output.user_data().get::<FullscreenSurface>() {
                trace!("Unfullscreening: {:?}", fullscreen.get());
                fullscreen.clear();
                self.backend_data.reset_buffers(&output);
                self.mark_dirty();
            }
        }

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
                let _ = self.wm_maximize_window(window.id());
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

    fn minimize_request(&mut self, surface: ToplevelSurface) {
        if self.is_installer_mode() && surface.parent().is_none() {
            return;
        }
        if let Some(window) = self.window_for_surface(surface.wl_surface()) {
            let _ = self.wm_minimize_window(window.id());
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

                let initial_window_location = self
                    .wm_unsnap_for_drag(window.id(), start_data.location)
                    .or_else(|| self.space.element_location(&window))
                    .unwrap_or_default();

                let grab = TouchMoveSurfaceGrab {
                    start_data,
                    window,
                    initial_window_location,
                };

                touch.set_grab(self, grab, serial);
                return;
            }
        }

        let Some(pointer) = seat.get_pointer() else {
            return;
        };
        if !pointer.has_grab(serial) {
            return;
        }
        let Some(start_data) = pointer.grab_start_data() else {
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

        self.install_pointer_move_grab(window, start_data, serial);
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

    fn install_pointer_move_grab(
        &mut self,
        window: WindowElement,
        start_data: PointerGrabStartData<Self>,
        serial: Serial,
    ) {
        let id = window.id();
        let _ = self.wm_focus_window(id);
        let pending_unsnap = self
            .wm
            .window_by_id(id)
            .is_some_and(|w| w.snap_state.is_tiled_or_maximized());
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

    fn install_pointer_resize_grab(
        &mut self,
        window: WindowElement,
        edges: ResizeEdge,
        start_data: PointerGrabStartData<Self>,
        serial: Serial,
    ) {
        let Some(surface) = window.wl_surface().map(|s| s.into_owned()) else {
            return;
        };
        let id = window.id();
        let _ = self.wm_focus_window(id);
        let geometry = window.geometry();
        let Some(loc) = self
            .space
            .element_location(&window)
            .or_else(|| self.wm.window_by_id(id).map(|w| w.location))
        else {
            return;
        };
        let (initial_window_location, initial_window_size) = (loc, geometry.size);

        if let Some(entry) = self.wm.window_by_id_mut(id) {
            entry.snap_state = WindowSnapState::Floating;
            entry.anim = None;
        }

        with_states(&surface, move |states| {
            if let Some(cell) = states.data_map.get::<RefCell<SurfaceData>>() {
                cell.borrow_mut().resize_state = ResizeState::Resizing(ResizeData {
                    edges,
                    initial_window_location,
                    initial_window_size,
                });
            }
        });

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

        let mut outputs_for_window = self.space.outputs_for_element(&window);
        let Some(first_output) = outputs_for_window.pop() else {
            return;
        };
        let Some(mut outputs_geo) = self.space.output_geometry(&first_output) else {
            return;
        };
        for output in outputs_for_window {
            if let Some(geo) = self.space.output_geometry(&output) {
                outputs_geo = outputs_geo.merge(geo);
            }
        }

        let Some(window_geo) = self.space.element_geometry(&window) else {
            return;
        };

        let mut target = outputs_geo;
        target.loc -= get_popup_toplevel_coords(&PopupKind::Xdg(popup.clone()));
        target.loc -= window_geo.loc;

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
