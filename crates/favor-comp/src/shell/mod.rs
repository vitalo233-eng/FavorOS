use std::cell::RefCell;

use smithay::{
    backend::renderer::utils::on_commit_buffer_handler,
    desktop::{layer_map_for_output, space::SpaceElement, PopupKind, PopupManager, Space},
    input::pointer::{CursorImageStatus, CursorImageSurfaceData},
    output::Output,
    reexports::{
        calloop::Interest,
        wayland_server::{
            protocol::{wl_buffer::WlBuffer, wl_output, wl_surface::WlSurface},
            Client, Resource,
        },
    },
    utils::{IsAlive, Logical, Point, Rectangle, Size},
    wayland::{
        buffer::BufferHandler,
        compositor::{
            add_blocker, add_pre_commit_hook, get_parent, is_sync_subsurface, with_states,
            with_surface_tree_upward, BufferAssignment, CompositorClientState, CompositorHandler,
            CompositorState, SurfaceAttributes, TraversalAction,
        },
        dmabuf::get_dmabuf,
        drm_syncobj::DrmSyncobjCachedState,
        shell::xdg::XdgToplevelSurfaceData,
    },
};
use tracing::warn;

use crate::{
    state::{Backend, FavorState},
    ClientState,
};

mod element;
mod grabs;
pub(crate) mod ssd;
mod xdg;
pub mod x11;

pub use self::element::*;
pub use self::grabs::*;

fn fullscreen_output_geometry(
    wl_surface: &WlSurface,
    wl_output: Option<&wl_output::WlOutput>,
    space: &mut Space<WindowElement>,
) -> Option<Rectangle<i32, Logical>> {
    wl_output
        .and_then(Output::from_resource)
        .or_else(|| {
            let w = space
                .elements()
                .find(|window| window.wl_surface().map(|s| &*s == wl_surface).unwrap_or(false));
            w.and_then(|w| space.outputs_for_element(w).first().cloned())
        })
        .as_ref()
        .and_then(|o| space.output_geometry(o))
}

#[derive(Default)]
pub struct FullscreenSurface(RefCell<Option<WindowElement>>);

impl FullscreenSurface {
    pub fn set(&self, window: WindowElement) {
        *self.0.borrow_mut() = Some(window);
    }

    pub fn get(&self) -> Option<WindowElement> {
        let mut window = self.0.borrow_mut();
        if window.as_ref().map(|w| !w.alive()).unwrap_or(false) {
            *window = None;
        }
        window.clone()
    }

    pub fn clear(&self) -> Option<WindowElement> {
        self.0.borrow_mut().take()
    }
}

impl<BackendData: Backend> BufferHandler for FavorState<BackendData> {
    fn buffer_destroyed(&mut self, _buffer: &WlBuffer) {}
}

impl<BackendData: Backend> CompositorHandler for FavorState<BackendData> {
    fn compositor_state(&mut self) -> &mut CompositorState {
        &mut self.compositor_state
    }

    fn client_compositor_state<'a>(&self, client: &'a Client) -> &'a CompositorClientState {
        if let Some(state) = client.get_data::<smithay::xwayland::XWaylandClientData>() {
            return &state.compositor_state;
        }
        &client
            .get_data::<ClientState>()
            .expect("Wayland client missing ClientState")
            .compositor_state
    }

    fn new_surface(&mut self, surface: &WlSurface) {
        add_pre_commit_hook::<Self, _>(surface, move |state, _dh, surface| {
            let mut acquire_point = None;
            let maybe_dmabuf = with_states(surface, |surface_data| {
                acquire_point.clone_from(
                    &surface_data
                        .cached_state
                        .get::<DrmSyncobjCachedState>()
                        .pending()
                        .acquire_point,
                );
                surface_data
                    .cached_state
                    .get::<SurfaceAttributes>()
                    .pending()
                    .buffer
                    .as_ref()
                    .and_then(|assignment| match assignment {
                        BufferAssignment::NewBuffer(buffer) => get_dmabuf(buffer).cloned().ok(),
                        _ => None,
                    })
            });
            if let Some(dmabuf) = maybe_dmabuf {
                if let Some(acquire_point) = acquire_point {
                    if let Ok((blocker, source)) = acquire_point.generate_blocker() {
                        if let Some(client) = surface.client() {
                            let res = state.handle.insert_source(source, move |_, _, data| {
                                let dh = data.display_handle.clone();
                                data.client_compositor_state(&client).blocker_cleared(data, &dh);
                                Ok(())
                            });
                            if res.is_ok() {
                                add_blocker(surface, blocker);
                                return;
                            }
                        }
                    }
                }
                if let Ok((blocker, source)) = dmabuf.generate_blocker(Interest::READ) {
                    if let Some(client) = surface.client() {
                        let res = state.handle.insert_source(source, move |_, _, data| {
                            let dh = data.display_handle.clone();
                            data.client_compositor_state(&client).blocker_cleared(data, &dh);
                            Ok(())
                        });
                        if res.is_ok() {
                            add_blocker(surface, blocker);
                        }
                    }
                }
            }
        });
    }

    fn commit(&mut self, surface: &WlSurface) {
        on_commit_buffer_handler::<Self>(surface);
        self.backend_data.early_import(surface);

        if !is_sync_subsurface(surface) {
            let mut root = surface.clone();
            while let Some(parent) = get_parent(&root) {
                root = parent;
            }
            if let Some(window) = self.window_for_surface(&root) {
                window.0.on_commit();

                if &root == surface {
                    let buffer_offset = with_states(surface, |states| {
                        states
                            .cached_state
                            .get::<SurfaceAttributes>()
                            .current()
                            .buffer_delta
                            .take()
                    });

                    if let Some(buffer_offset) = buffer_offset {
                        if let Some(current_loc) = self.space.element_location(&window) {
                            let new_loc = current_loc + buffer_offset;
                            let id = window.id();
                            self.space.map_element(window, new_loc, false);
                            if let Some(entry) = self.wm.window_by_id_mut(id) {
                                entry.location = new_loc;
                            }
                            self.sync_space_stack_order();
                        }
                    }
                }

                // Run WM placement and resize anchoring after `on_commit_buffer_handler` and
                // `window.0.on_commit()` so `window.geometry()` reflects the newly committed buffer.
                self.wm_on_toplevel_commit(&root);
                if xdg::handle_toplevel_commit(&mut self.space, &mut self.wm, &root).is_some() {
                    self.sync_space_stack_order();
                }
            }
        }
        self.popups.commit(surface);

        if matches!(&self.cursor_status, CursorImageStatus::Surface(cursor_surface) if cursor_surface == surface)
        {
            with_states(surface, |states| {
                if let Some(mut cursor_image_attributes) = states
                    .data_map
                    .get::<CursorImageSurfaceData>()
                    .and_then(|attrs| attrs.lock().ok())
                {
                    let buffer_delta = states
                        .cached_state
                        .get::<SurfaceAttributes>()
                        .current()
                        .buffer_delta
                        .take();
                    if let Some(buffer_delta) = buffer_delta {
                        tracing::trace!(hotspot = ?cursor_image_attributes.hotspot, ?buffer_delta, "decrementing cursor hotspot");
                        cursor_image_attributes.hotspot -= buffer_delta;
                    }
                }
            });
        }

        if let Some(dnd_icon) = self.dnd_icon.as_mut() {
            if &dnd_icon.surface == surface {
                with_states(&dnd_icon.surface, |states| {
                    let buffer_delta = states
                        .cached_state
                        .get::<SurfaceAttributes>()
                        .current()
                        .buffer_delta
                        .take()
                        .unwrap_or_default();
                    tracing::trace!(offset = ?dnd_icon.offset, ?buffer_delta, "moving dnd offset");
                    dnd_icon.offset += buffer_delta;
                });
            }
        }

        if !ensure_initial_configure(surface, &self.space, &self.wm, &mut self.popups) {
            crate::protocols::layer_shell::on_layer_surface_commit(self, surface);
        }
        self.mark_dirty();
    }
}

impl<BackendData: Backend> FavorState<BackendData> {
    pub fn window_for_surface(&self, surface: &WlSurface) -> Option<WindowElement> {
        self.wm
            .window_for_surface(surface)
            .map(|w| w.window.clone())
            .or_else(|| {
                self.space
                    .elements()
                    .find(|window| window.wl_surface().map(|s| &*s == surface).unwrap_or(false))
                    .cloned()
            })
    }
}

#[derive(Default)]
pub struct SurfaceData {
    pub resize_state: ResizeState,
}

fn ensure_initial_configure(
    surface: &WlSurface,
    space: &Space<WindowElement>,
    wm: &crate::wm::WmState,
    popups: &mut PopupManager,
) -> bool {
    with_surface_tree_upward(
        surface,
        (),
        |_, _, _| TraversalAction::DoChildren(()),
        |_, states, _| {
            states
                .data_map
                .insert_if_missing(|| RefCell::new(SurfaceData::default()));
        },
        |_, _, _| true,
    );

    if let Some(window) = wm
        .window_for_surface(surface)
        .map(|w| w.window.clone())
        .or_else(|| {
            space
                .elements()
                .find(|window| window.wl_surface().map(|s| &*s == surface).unwrap_or(false))
                .cloned()
        })
    {
        #[allow(irrefutable_let_patterns)]
        if let Some(toplevel) = window.0.toplevel() {
            let initial_configure_sent = with_states(surface, |states| {
                states
                    .data_map
                    .get::<XdgToplevelSurfaceData>()
                    .and_then(|data| data.lock().ok())
                    .map(|data| data.initial_configure_sent)
                    .unwrap_or(true)
            });
            if !initial_configure_sent {
                // Programs whose own title bar is part of their interface (tabs, menus) keep it;
                // asking them for server-side would give two bars (Firefox's tab strip under ours).
                let app_id = with_states(surface, |states| {
                    states
                        .data_map
                        .get::<XdgToplevelSurfaceData>()
                        .and_then(|data| data.lock().ok())
                        .and_then(|data| data.app_id.clone())
                })
                .unwrap_or_default();
                if keeps_own_titlebar(&app_id) {
                    use smithay::reexports::wayland_protocols::xdg::decoration::zv1::server::zxdg_toplevel_decoration_v1::Mode;
                    toplevel.with_pending_state(|state| {
                        if state.decoration_mode == Some(Mode::ServerSide) {
                            state.decoration_mode = Some(Mode::ClientSide);
                        }
                    });
                }
                toplevel.send_configure();
            }
        }

        with_states(surface, |states| {
            if let Some(data_cell) = states.data_map.get::<RefCell<SurfaceData>>() {
                let mut data = data_cell.borrow_mut();
                if let ResizeState::WaitingForCommit(_) = data.resize_state {
                    data.resize_state = ResizeState::NotResizing;
                }
            }
        });

        return true;
    }

    if let Some(popup) = popups.find_popup(surface) {
        let popup = match popup {
            PopupKind::Xdg(ref popup) => popup,
            PopupKind::InputMethod(ref _input_popup) => return true,
        };

        if !popup.is_initial_configure_sent() {
            if let Err(err) = popup.send_configure() {
                warn!("Failed to send initial popup configure: {err}");
            }
        }

        return true;
    }

    false
}

fn place_new_window(
    space: &mut Space<WindowElement>,
    pointer_location: Point<f64, Logical>,
    window: &WindowElement,
    activate: bool,
) {
    let output = space
        .output_under(pointer_location)
        .next()
        .or_else(|| space.outputs().next())
        .cloned();
    let output_geometry = output
        .map(|o| crate::protocols::layer_shell::output_work_area(space, &o))
        .unwrap_or_else(|| Rectangle::from_size((1280, 800).into()));

    let win_size = window.geometry().size;
    let loc = crate::wm::place_centered_cascade(output_geometry, win_size, 0);
    space.map_element(window.clone(), loc, activate);
}

pub fn fixup_positions(space: &mut Space<WindowElement>, pointer_location: Point<f64, Logical>) {
    let mut offset = Point::<i32, Logical>::from((0, 0));
    for output in space.outputs().cloned().collect::<Vec<_>>() {
        let size = space
            .output_geometry(&output)
            .map(|geo| geo.size)
            .unwrap_or_else(|| Size::from((0, 0)));
        space.map_output(&output, offset);
        layer_map_for_output(&output).arrange();
        offset.x += size.w;
    }

    let mut orphaned_windows = Vec::new();
    let outputs = space
        .outputs()
        .map(|o| crate::protocols::layer_shell::output_work_area(space, o))
        .collect::<Vec<_>>();
    for window in space.elements() {
        let Some(window_location) = space.element_location(window) else {
            continue;
        };
        let geo_loc = window.bbox().loc + window_location;

        if !outputs.iter().any(|o_geo| o_geo.contains(geo_loc)) {
            orphaned_windows.push(window.clone());
        }
    }
    for window in orphaned_windows {
        place_new_window(space, pointer_location, &window, false);
    }
}

/// Programs with their own title bar built into the interface (browser tab strips, Electron and
/// Qt frameless windows): they keep it instead of the FavorOS one.
pub fn keeps_own_titlebar(app_id: &str) -> bool {
    const OWN: [&str; 16] = [
        "firefox", "librewolf", "waterfox", "floorp", "zen", "chromium", "chrome", "brave",
        "vivaldi", "microsoft-edge", "opera", "yandex-browser", "telegram", "code", "discord", "obsidian",
    ];
    let id = app_id.to_lowercase();
    // `org.mozilla.firefox` (Flatpak), `firefox`, `com.visualstudio.code`, `org.telegram.desktop`…
    id.split(['.', '-', '_']).any(|part| OWN.contains(&part)) || OWN.iter().any(|o| id == *o)
}

#[cfg(test)]
mod titlebar_tests {
    use super::keeps_own_titlebar;

    #[test]
    fn browsers_keep_their_bars_others_get_ours() {
        assert!(keeps_own_titlebar("org.mozilla.firefox"));
        assert!(keeps_own_titlebar("firefox"));
        assert!(keeps_own_titlebar("chromium-browser"));
        assert!(keeps_own_titlebar("org.telegram.desktop"));
        assert!(keeps_own_titlebar("microsoft-edge"));
        assert!(!keeps_own_titlebar("favor-files"));
        assert!(!keeps_own_titlebar("org.gnome.TextEditor"));
        assert!(!keeps_own_titlebar("winbox.exe"));
    }
}
