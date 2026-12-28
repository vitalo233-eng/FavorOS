//! `xdg_toplevel_drag_v1`: a browser tab torn off is a window under the pointer at once, and the
//! window goes on moving while the drag looks for another one to dock into.

use smithay::{
    reexports::{
        wayland_protocols::xdg::{
            shell::server::xdg_toplevel::XdgToplevel,
            toplevel_drag::v1::server::{
                xdg_toplevel_drag_manager_v1::{self, XdgToplevelDragManagerV1},
                xdg_toplevel_drag_v1::{self, XdgToplevelDragV1},
            },
        },
        wayland_server::{
            backend::ClientId, protocol::wl_data_source::WlDataSource, Client, DataInit, Dispatch, DisplayHandle,
            GlobalDispatch, New, Resource,
        },
    },
    utils::{Logical, Point},
};

use crate::{
    decorations::HEADER_BAR_HEIGHT,
    shell::WindowElement,
    state::{Backend, FavorState},
};

#[derive(Debug)]
struct TabDrag {
    object: XdgToplevelDragV1,
    source: WlDataSource,
    /// The window and where the pointer holds it.
    attached: Option<(XdgToplevel, Point<i32, Logical>)>,
}

#[derive(Debug, Default)]
pub struct TabDrags {
    all: Vec<TabDrag>,
    /// The drag going on, and where the pointer or finger is.
    live: Option<WlDataSource>,
    at: Option<Point<f64, Logical>>,
    /// The window moved by it: nothing is dropped into the window itself.
    pub carried: Option<u64>,
}

impl TabDrags {
    pub fn is_for(&self, source: &WlDataSource) -> bool {
        self.all.iter().any(|d| d.source == *source && d.attached.is_some())
    }
}

pub fn init<BackendData: Backend + 'static>(dh: &DisplayHandle) {
    dh.create_global::<FavorState<BackendData>, XdgToplevelDragManagerV1, _>(1, ());
}

impl<BackendData: Backend + 'static> FavorState<BackendData> {
    pub(crate) fn tab_drag_started(&mut self, source: Option<&WlDataSource>) {
        self.tab_drags.live = source.cloned();
        let by_pointer = !self.pointer.current_pressed().is_empty();
        self.tab_drags.at = by_pointer.then(|| self.pointer.current_location());
        self.tab_drag_carry();
    }

    /// The pointer or the finger of the drag has moved (called with the pointer locked).
    pub(crate) fn tab_drag_moved(&mut self, at: Point<f64, Logical>) {
        if self.tab_drags.live.is_some() {
            self.tab_drags.at = Some(at);
            self.tab_drag_carry();
        }
    }

    fn tab_drag_attached(&self) -> Option<(WindowElement, Point<i32, Logical>)> {
        let live = self.tab_drags.live.as_ref()?;
        let (toplevel, offset) = self.tab_drags.all.iter().find(|d| d.source == *live)?.attached.clone()?;
        let surface = self.xdg_shell_state.get_toplevel(&toplevel)?;
        Some((self.window_for_surface(surface.wl_surface())?, offset))
    }

    fn tab_drag_spot(&self, window: &WindowElement, offset: Point<i32, Logical>) -> Option<Point<i32, Logical>> {
        let bar = if window.is_ssd() { HEADER_BAR_HEIGHT } else { 0 };
        Some(self.tab_drags.at?.to_i32_round() - offset - Point::from((0, bar)))
    }

    /// Where a window that appears in the middle of its drag belongs: under the pointer.
    pub(crate) fn tab_drag_place(&mut self, id: u64) -> Option<Point<i32, Logical>> {
        let (window, offset) = self.tab_drag_attached().filter(|(w, _)| w.id() == id)?;
        self.tab_drags.carried = Some(id);
        self.tab_drag_spot(&window, offset)
    }

    fn tab_drag_carry(&mut self) {
        let Some((window, offset)) = self.tab_drag_attached() else {
            self.tab_drags.carried = None;
            return;
        };
        let id = window.id();
        let ready = self.wm.window_by_id(id).is_some_and(|w| w.placed && !w.minimized);
        if !ready || self.tablet_mode.holds(id) {
            return;
        }
        let Some(at) = self.tab_drags.at else { return };
        if self.tab_drags.carried != Some(id) {
            self.tab_drags.carried = Some(id);
            self.wm.raise_in_stack(id);
        }
        // A maximized window becomes a floating one, held where the pointer is on it.
        if self.wm.window_by_id(id).is_some_and(|w| w.snap_state.is_tiled_or_maximized()) {
            if let Some(loc) = self.wm_unsnap_for_drag(id, at) {
                let bar = if window.is_ssd() { HEADER_BAR_HEIGHT } else { 0 };
                let held = at.to_i32_round() - loc - Point::from((0, bar));
                let live = self.tab_drags.live.clone();
                if let Some(d) = self.tab_drags.all.iter_mut().find(|d| Some(&d.source) == live.as_ref()) {
                    if let Some(a) = d.attached.as_mut() {
                        a.1 = held;
                    }
                }
            }
        }
        let Some((_, offset)) = self.tab_drag_attached().or(Some((window.clone(), offset))) else { return };
        if let Some(loc) = self.tab_drag_spot(&window, offset) {
            self.drag_window(&window, loc, Point::default(), at);
        }
    }

    /// The button is let go: like the end of any other move, with the place at an edge shown before.
    pub(crate) fn tab_drag_dropped(&mut self, docked: bool) {
        let attached = self.tab_drag_attached().map(|(w, _)| w);
        let (carried, at) = (self.tab_drags.carried.take(), self.tab_drags.at.take());
        self.tab_drags.live = None;
        let (Some(window), Some(at)) = (attached.filter(|w| Some(w.id()) == carried), at) else { return };
        let zone = self.wm.snap_preview.zone.filter(|_| !docked);
        // The pointer is still locked by the drag here.
        self.handle.insert_idle(move |state| {
            state.forget_drag_zone();
            state.drop_dragged_window(&window, zone, at);
            if !docked {
                let _ = state.wm_focus_window(window.id());
            }
            state.schedule_pointer_focus_refresh();
        });
    }
}

impl<BackendData: Backend + 'static> GlobalDispatch<XdgToplevelDragManagerV1, ()> for FavorState<BackendData> {
    fn bind(
        _state: &mut Self,
        _dh: &DisplayHandle,
        _client: &Client,
        resource: New<XdgToplevelDragManagerV1>,
        _global_data: &(),
        data_init: &mut DataInit<'_, Self>,
    ) {
        data_init.init(resource, ());
    }
}

impl<BackendData: Backend + 'static> Dispatch<XdgToplevelDragManagerV1, ()> for FavorState<BackendData> {
    fn request(
        state: &mut Self,
        _client: &Client,
        manager: &XdgToplevelDragManagerV1,
        request: xdg_toplevel_drag_manager_v1::Request,
        _data: &(),
        _dh: &DisplayHandle,
        data_init: &mut DataInit<'_, Self>,
    ) {
        if let xdg_toplevel_drag_manager_v1::Request::GetXdgToplevelDrag { id, data_source } = request {
            let object = data_init.init(id, ());
            if state.tab_drags.all.iter().any(|d| d.source == data_source) {
                manager.post_error(
                    xdg_toplevel_drag_manager_v1::Error::InvalidSource,
                    "the data source already has a toplevel drag",
                );
                return;
            }
            state.tab_drags.all.push(TabDrag { object, source: data_source, attached: None });
        }
    }
}

impl<BackendData: Backend + 'static> Dispatch<XdgToplevelDragV1, ()> for FavorState<BackendData> {
    fn request(
        state: &mut Self,
        _client: &Client,
        object: &XdgToplevelDragV1,
        request: xdg_toplevel_drag_v1::Request,
        _data: &(),
        _dh: &DisplayHandle,
        _data_init: &mut DataInit<'_, Self>,
    ) {
        if let xdg_toplevel_drag_v1::Request::Attach { toplevel, x_offset, y_offset } = request {
            if let Some(d) = state.tab_drags.all.iter_mut().find(|d| d.object == *object) {
                d.attached = Some((toplevel, (x_offset, y_offset).into()));
                state.tab_drag_carry();
            }
        }
    }

    fn destroyed(state: &mut Self, _client: ClientId, object: &XdgToplevelDragV1, _data: &()) {
        state.tab_drags.all.retain(|d| d.object != *object);
    }
}
