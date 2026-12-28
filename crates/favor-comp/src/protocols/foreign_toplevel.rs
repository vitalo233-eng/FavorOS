use std::collections::HashMap;

use smithay::{
    output::Output,
    reexports::{
        wayland_protocols::xdg::shell::server::xdg_toplevel,
        wayland_protocols_wlr::foreign_toplevel::v1::server::{
            zwlr_foreign_toplevel_handle_v1::{self, ZwlrForeignToplevelHandleV1},
            zwlr_foreign_toplevel_manager_v1::{self, ZwlrForeignToplevelManagerV1},
        },
        wayland_server::{
            backend::{ClientId, GlobalId},
            Client, DataInit, Dispatch, DisplayHandle, GlobalDispatch, New, Resource,
        },
    },
    wayland::foreign_toplevel_list::{
        ForeignToplevelHandle, ForeignToplevelListHandler, ForeignToplevelListState,
    },
};

use crate::{
    protocols::security::{can_view, filter_for, ProtocolGlobal},
    state::{Backend, FavorState},
    wm::WindowSnapState,
};

/// User data stored inside `ext_foreign_toplevel_list_v1::ForeignToplevelHandle` so capture
/// sources can resolve the compositor window ID.
#[derive(Debug, Clone, Copy)]
pub struct ForeignToplevelWindowId(pub u64);

/// Snapshot of a window's foreign-toplevel state used to detect and push incremental updates.
#[derive(Debug, Clone, PartialEq, Eq)]
struct ToplevelSnapshot {
    title: String,
    app_id: String,
    maximized: bool,
    minimized: bool,
    activated: bool,
    fullscreen: bool,
    parent_id: Option<u64>,
    output_names: Vec<String>,
}

#[derive(Debug)]
struct ManagedToplevel {
    ext_handle: ForeignToplevelHandle,
    wlr_instances: Vec<ZwlrForeignToplevelHandleV1>,
    snapshot: ToplevelSnapshot,
}

/// User data for `zwlr_foreign_toplevel_handle_v1` resources.
#[derive(Debug, Clone, Copy)]
pub struct WlrForeignHandleData {
    pub window_id: u64,
}

/// Combined state for `ext-foreign-toplevel-list-v1` and `wlr-foreign-toplevel-management-v1`.
#[derive(Debug)]
pub struct ForeignToplevelState {
    pub ext_list: ForeignToplevelListState,
    _wlr_global: GlobalId,
    wlr_managers: Vec<ZwlrForeignToplevelManagerV1>,
    toplevels: HashMap<u64, ManagedToplevel>,
}

impl ForeignToplevelState {
    pub fn new<BackendData: Backend + 'static>(dh: &DisplayHandle) -> Self {
        let ext_list = ForeignToplevelListState::new_with_filter::<FavorState<BackendData>>(
            dh,
            filter_for(ProtocolGlobal::ExtForeignToplevelList),
        );
        let wlr_global =
            dh.create_global::<FavorState<BackendData>, ZwlrForeignToplevelManagerV1, _>(3, ());
        Self {
            ext_list,
            _wlr_global: wlr_global,
            wlr_managers: Vec::new(),
            toplevels: HashMap::new(),
        }
    }
}

impl<BackendData: Backend + 'static> ForeignToplevelListHandler for FavorState<BackendData> {
    fn foreign_toplevel_list_state(&mut self) -> &mut ForeignToplevelListState {
        &mut self.foreign_toplevels.ext_list
    }
}

impl<BackendData: Backend + 'static> GlobalDispatch<ZwlrForeignToplevelManagerV1, ()>
    for FavorState<BackendData>
{
    fn bind(
        state: &mut Self,
        dh: &DisplayHandle,
        client: &Client,
        resource: New<ZwlrForeignToplevelManagerV1>,
        _global_data: &(),
        data_init: &mut DataInit<'_, Self>,
    ) {
        let manager = data_init.init(resource, ());
        let version = manager.version();

        // Announce all currently tracked windows to the newly bound manager.
        let mut created_handles: Vec<(u64, ZwlrForeignToplevelHandleV1)> = Vec::new();
        for (&window_id, entry) in &mut state.foreign_toplevels.toplevels {
            if let Ok(handle) = client.create_resource::<ZwlrForeignToplevelHandleV1, _, Self>(
                dh,
                version,
                WlrForeignHandleData { window_id },
            ) {
                manager.toplevel(&handle);
                send_wlr_initial_state(
                    &handle,
                    &entry.snapshot,
                    client,
                    state.space.outputs(),
                );
                entry.wlr_instances.push(handle.clone());
                created_handles.push((window_id, handle));
            }
        }

        // Emit parent relationships (v3+) after all handles exist for this client.
        if version >= 3 {
            for (window_id, handle) in &created_handles {
                if let Some(parent_id) = state
                    .foreign_toplevels
                    .toplevels
                    .get(window_id)
                    .and_then(|e| e.snapshot.parent_id)
                {
                    if let Some((_, parent_handle)) =
                        created_handles.iter().find(|(id, _)| *id == parent_id)
                    {
                        handle.parent(Some(parent_handle));
                        handle.done();
                    }
                }
            }
        }

        state.foreign_toplevels.wlr_managers.push(manager);
    }

    fn can_view(client: Client, _global_data: &()) -> bool {
        can_view(&client, ProtocolGlobal::WlrForeignToplevelManagement)
    }
}

impl<BackendData: Backend + 'static> Dispatch<ZwlrForeignToplevelManagerV1, ()>
    for FavorState<BackendData>
{
    fn request(
        state: &mut Self,
        _client: &Client,
        manager: &ZwlrForeignToplevelManagerV1,
        request: zwlr_foreign_toplevel_manager_v1::Request,
        _data: &(),
        _dh: &DisplayHandle,
        _data_init: &mut DataInit<'_, Self>,
    ) {
        if let zwlr_foreign_toplevel_manager_v1::Request::Stop = request {
            state
                .foreign_toplevels
                .wlr_managers
                .retain(|m| m != manager);
            manager.finished();
        }
    }

    fn destroyed(
        state: &mut Self,
        _client: ClientId,
        manager: &ZwlrForeignToplevelManagerV1,
        _data: &(),
    ) {
        state
            .foreign_toplevels
            .wlr_managers
            .retain(|m| m != manager);
    }
}

impl<BackendData: Backend + 'static> Dispatch<ZwlrForeignToplevelHandleV1, WlrForeignHandleData>
    for FavorState<BackendData>
{
    fn request(
        state: &mut Self,
        _client: &Client,
        handle: &ZwlrForeignToplevelHandleV1,
        request: zwlr_foreign_toplevel_handle_v1::Request,
        data: &WlrForeignHandleData,
        _dh: &DisplayHandle,
        _data_init: &mut DataInit<'_, Self>,
    ) {
        let id = data.window_id;
        match request {
            zwlr_foreign_toplevel_handle_v1::Request::SetMaximized => {
                if !state.session_lock.is_locked() {
                    let _ = state.wm_maximize_window(id);
                }
            }
            zwlr_foreign_toplevel_handle_v1::Request::UnsetMaximized => {
                if !state.session_lock.is_locked() {
                    let _ = state.wm_restore_window(id);
                }
            }
            zwlr_foreign_toplevel_handle_v1::Request::SetMinimized => {
                if !state.session_lock.is_locked() {
                    let _ = state.wm_minimize_window(id);
                }
            }
            zwlr_foreign_toplevel_handle_v1::Request::UnsetMinimized => {
                if !state.session_lock.is_locked() {
                    let _ = state.wm_unminimize_window(id);
                }
            }
            zwlr_foreign_toplevel_handle_v1::Request::Activate { seat: _ } => {
                if !state.session_lock.is_locked() {
                    let _ = state.wm_focus_window(id);
                }
            }
            zwlr_foreign_toplevel_handle_v1::Request::Close => {
                let _ = state.wm_close_window(id);
            }
            zwlr_foreign_toplevel_handle_v1::Request::SetFullscreen { output } => {
                if !state.session_lock.is_locked() {
                    let _ = state.wm_set_fullscreen(id, true, output);
                }
            }
            zwlr_foreign_toplevel_handle_v1::Request::UnsetFullscreen => {
                if !state.session_lock.is_locked() {
                    let _ = state.wm_set_fullscreen(id, false, None);
                }
            }
            zwlr_foreign_toplevel_handle_v1::Request::SetRectangle {
                width, height, ..
            } => {
                if width < 0 || height < 0 {
                    handle.post_error(
                        zwlr_foreign_toplevel_handle_v1::Error::InvalidRectangle,
                        "foreign toplevel rectangle dimensions must be non-negative",
                    );
                }
            }
            zwlr_foreign_toplevel_handle_v1::Request::Destroy => {
                if let Some(entry) = state.foreign_toplevels.toplevels.get_mut(&id) {
                    entry.wlr_instances.retain(|h| h != handle);
                }
            }
            _ => {}
        }
    }

    fn destroyed(
        state: &mut Self,
        _client: ClientId,
        handle: &ZwlrForeignToplevelHandleV1,
        data: &WlrForeignHandleData,
    ) {
        if let Some(entry) = state.foreign_toplevels.toplevels.get_mut(&data.window_id) {
            entry.wlr_instances.retain(|h| h != handle);
        }
    }
}

fn encode_wlr_states(snapshot: &ToplevelSnapshot, version: u32) -> Vec<u8> {
    let mut states = Vec::with_capacity(4);
    if snapshot.maximized {
        states.push(zwlr_foreign_toplevel_handle_v1::State::Maximized as u32);
    }
    if snapshot.minimized {
        states.push(zwlr_foreign_toplevel_handle_v1::State::Minimized as u32);
    }
    if snapshot.activated {
        states.push(zwlr_foreign_toplevel_handle_v1::State::Activated as u32);
    }
    if snapshot.fullscreen && version >= 2 {
        states.push(zwlr_foreign_toplevel_handle_v1::State::Fullscreen as u32);
    }
    let mut bytes = Vec::with_capacity(states.len() * 4);
    for s in states {
        bytes.extend_from_slice(&s.to_ne_bytes());
    }
    bytes
}

fn send_wlr_initial_state<'a>(
    handle: &ZwlrForeignToplevelHandleV1,
    snapshot: &ToplevelSnapshot,
    client: &Client,
    outputs: impl Iterator<Item = &'a Output>,
) {
    handle.title(snapshot.title.clone());
    handle.app_id(snapshot.app_id.clone());
    handle.state(encode_wlr_states(snapshot, handle.version()));
    for output in outputs {
        if snapshot.output_names.iter().any(|n| n == &output.name()) {
            for wl_out in output.client_outputs(client) {
                handle.output_enter(&wl_out);
            }
        }
    }
    handle.done();
}

impl<BackendData: Backend + 'static> FavorState<BackendData> {
    /// Synchronize `ext-foreign-toplevel-list-v1` and `wlr-foreign-toplevel-management-v1`
    /// with the current WM window table.
    pub fn sync_foreign_toplevels(&mut self) {
        self.foreign_toplevels
            .wlr_managers
            .retain(Resource::is_alive);

        let active_id = self.wm.active_window_id;
        let mut live_snapshots: Vec<(u64, ToplevelSnapshot)> = Vec::with_capacity(self.wm.windows.len());

        for win in &self.wm.windows {
            let (app_id, title) = win.window.app_id_and_title();
            let fullscreen = {
                #[allow(irrefutable_let_patterns)]
                if let Some(tl) = win.window.0.toplevel() {
                    tl.current_state()
                        .states
                        .contains(xdg_toplevel::State::Fullscreen)
                } else {
                    false
                }
            };
            let parent_id = {
                #[allow(irrefutable_let_patterns)]
                if let Some(tl) = win.window.0.toplevel() {
                    tl.parent()
                        .and_then(|parent_surf| self.wm.window_for_surface(&parent_surf))
                        .map(|p| p.id)
                } else {
                    None
                }
            };
            let output_names: Vec<String> = self
                .space
                .outputs_for_element(&win.window)
                .into_iter()
                .map(|o| o.name())
                .collect();

            live_snapshots.push((
                win.id,
                ToplevelSnapshot {
                    title,
                    app_id,
                    maximized: win.snap_state == WindowSnapState::Maximized,
                    minimized: win.minimized,
                    activated: active_id == Some(win.id) && !win.minimized,
                    fullscreen,
                    parent_id,
                    output_names,
                },
            ));
        }

        // 1. Remove closed toplevels.
        let closed_ids: Vec<u64> = self
            .foreign_toplevels
            .toplevels
            .keys()
            .copied()
            .filter(|id| !live_snapshots.iter().any(|(live_id, _)| live_id == id))
            .collect();
        for closed_id in closed_ids {
            if let Some(entry) = self.foreign_toplevels.toplevels.remove(&closed_id) {
                self.foreign_toplevels
                    .ext_list
                    .remove_toplevel(&entry.ext_handle);
                for inst in entry.wlr_instances {
                    if inst.is_alive() {
                        inst.closed();
                    }
                }
            }
            self.screencopy.stop_toplevel_sessions(closed_id);
        }

        // 2. Add new toplevels or push diffs for existing ones.
        let outputs_snapshot: Vec<Output> = self.space.outputs().cloned().collect();
        let dh = self.display_handle.clone();

        for (window_id, snapshot) in live_snapshots {
            if let Some(entry) = self.foreign_toplevels.toplevels.get_mut(&window_id) {
                entry.wlr_instances.retain(Resource::is_alive);
                if entry.snapshot == snapshot {
                    continue;
                }

                let prev = &entry.snapshot;
                let title_changed = prev.title != snapshot.title;
                let app_id_changed = prev.app_id != snapshot.app_id;
                let state_changed = prev.maximized != snapshot.maximized
                    || prev.minimized != snapshot.minimized
                    || prev.activated != snapshot.activated
                    || prev.fullscreen != snapshot.fullscreen;
                let outputs_changed = prev.output_names != snapshot.output_names;
                let parent_changed = prev.parent_id != snapshot.parent_id;

                if title_changed || app_id_changed {
                    if title_changed {
                        entry.ext_handle.send_title(&snapshot.title);
                    }
                    if app_id_changed {
                        entry.ext_handle.send_app_id(&snapshot.app_id);
                    }
                    entry.ext_handle.send_done();
                }

                let prev_outputs = prev.output_names.clone();
                entry.snapshot = snapshot.clone();

                for inst in &entry.wlr_instances {
                    if title_changed {
                        inst.title(snapshot.title.clone());
                    }
                    if app_id_changed {
                        inst.app_id(snapshot.app_id.clone());
                    }
                    if state_changed {
                        inst.state(encode_wlr_states(&snapshot, inst.version()));
                    }
                    if outputs_changed {
                        if let Some(client) = inst.client() {
                            for output in &outputs_snapshot {
                                let name = output.name();
                                let was_in = prev_outputs.iter().any(|n| n == &name);
                                let now_in = snapshot.output_names.iter().any(|n| n == &name);
                                if now_in && !was_in {
                                    for wl_out in output.client_outputs(&client) {
                                        inst.output_enter(&wl_out);
                                    }
                                } else if was_in && !now_in {
                                    for wl_out in output.client_outputs(&client) {
                                        inst.output_leave(&wl_out);
                                    }
                                }
                            }
                        }
                    }
                    if !parent_changed {
                        inst.done();
                    }
                }

                if parent_changed {
                    self.send_wlr_parent_update(window_id, snapshot.parent_id);
                }
            } else {
                let ext_handle = self
                    .foreign_toplevels
                    .ext_list
                    .new_toplevel::<Self>(&snapshot.title, &snapshot.app_id);
                ext_handle
                    .user_data()
                    .insert_if_missing(|| ForeignToplevelWindowId(window_id));

                let mut wlr_instances = Vec::new();
                for manager in &self.foreign_toplevels.wlr_managers {
                    let Some(client) = manager.client() else {
                        continue;
                    };
                    if let Ok(handle) = client.create_resource::<ZwlrForeignToplevelHandleV1, _, Self>(
                        &dh,
                        manager.version(),
                        WlrForeignHandleData { window_id },
                    ) {
                        manager.toplevel(&handle);
                        send_wlr_initial_state(
                            &handle,
                            &snapshot,
                            &client,
                            outputs_snapshot.iter(),
                        );
                        wlr_instances.push(handle);
                    }
                }

                let parent_id = snapshot.parent_id;
                self.foreign_toplevels.toplevels.insert(
                    window_id,
                    ManagedToplevel {
                        ext_handle,
                        wlr_instances,
                        snapshot,
                    },
                );
                if parent_id.is_some() {
                    self.send_wlr_parent_update(window_id, parent_id);
                }
            }
        }
    }

    fn send_wlr_parent_update(&self, window_id: u64, parent_id: Option<u64>) {
        let Some(entry) = self.foreign_toplevels.toplevels.get(&window_id) else {
            return;
        };
        let parent_entry = parent_id.and_then(|pid| self.foreign_toplevels.toplevels.get(&pid));
        for inst in &entry.wlr_instances {
            if inst.version() >= 3 {
                let parent_handle = parent_entry.and_then(|pe| {
                    let client = inst.client()?;
                    pe.wlr_instances
                        .iter()
                        .find(|ph| ph.client().as_ref() == Some(&client))
                });
                inst.parent(parent_handle);
            }
            inst.done();
        }
    }
}
