use std::{
    collections::{HashMap, HashSet},
    sync::{
        atomic::{AtomicBool, AtomicU64, Ordering},
        Mutex,
    },
    time::{Duration, Instant},
};

use smithay::{
    input::Seat,
    reexports::{
        wayland_protocols::{
            wp::content_type::v1::server::wp_content_type_v1,
            xdg::{
                activation::v1::server::{
                    xdg_activation_token_v1::{self, XdgActivationTokenV1},
                    xdg_activation_v1::{self, XdgActivationV1},
                },
                dialog::v1::server::{
                    xdg_dialog_v1::{self, XdgDialogV1},
                    xdg_wm_dialog_v1::{self, XdgWmDialogV1},
                },
                shell::server::xdg_toplevel::XdgToplevel,
            },
        },
        wayland_server::{
            backend::{ClientId, GlobalId, ObjectId},
            protocol::{wl_seat::WlSeat, wl_surface::WlSurface},
            Client, DataInit, Dispatch, DisplayHandle, GlobalDispatch, New, Resource,
        },
    },
    utils::Serial,
    wayland::{
        compositor::with_states,
        content_type::{ContentTypeState, ContentTypeSurfaceCachedState},
        xdg_foreign::{XdgForeignHandler, XdgForeignState},
        xdg_toplevel_icon::{
            ToplevelIconCachedState, XdgToplevelIconHandler, XdgToplevelIconManager,
        },
    },
};
use tracing::debug;

use crate::state::{Backend, FavorState};

// ---------------------------------------------------------------------------
// wp-content-type-v1
// ---------------------------------------------------------------------------

/// Content-type hint reported by a client via `wp_content_type_v1`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum ContentTypeHint {
    #[default]
    None,
    Photo,
    Video,
    Game,
}

impl From<wp_content_type_v1::Type> for ContentTypeHint {
    fn from(value: wp_content_type_v1::Type) -> Self {
        match value {
            wp_content_type_v1::Type::Photo => Self::Photo,
            wp_content_type_v1::Type::Video => Self::Video,
            wp_content_type_v1::Type::Game => Self::Game,
            _ => Self::None,
        }
    }
}

/// Read the committed `wp_content_type_v1` hint from `surface`.
pub fn read_surface_content_type(surface: &WlSurface) -> ContentTypeHint {
    with_states(surface, |states| {
        let mut guard = states.cached_state.get::<ContentTypeSurfaceCachedState>();
        ContentTypeHint::from(*guard.current().content_type())
    })
}

pub fn init_content_type<BackendData: Backend + 'static>(dh: &DisplayHandle) -> ContentTypeState {
    ContentTypeState::new::<FavorState<BackendData>>(dh)
}

// ---------------------------------------------------------------------------
// xdg-toplevel-icon-v1
// ---------------------------------------------------------------------------

/// Stored metadata from `xdg_toplevel_icon_v1` for docks and task switchers.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct ToplevelIconInfo {
    pub name: Option<String>,
    pub buffer_count: usize,
}

/// Read the committed `xdg_toplevel_icon_v1` metadata from `surface`.
pub fn read_surface_icon(surface: &WlSurface) -> Option<ToplevelIconInfo> {
    with_states(surface, |states| {
        let mut guard = states.cached_state.get::<ToplevelIconCachedState>();
        let current = guard.current();
        let name = current.icon_name().map(ToOwned::to_owned);
        let buffer_count = current.buffers().len();
        if name.is_some() || buffer_count > 0 {
            Some(ToplevelIconInfo { name, buffer_count })
        } else {
            None
        }
    })
}

pub fn init_xdg_toplevel_icon<BackendData: Backend + 'static>(
    dh: &DisplayHandle,
) -> XdgToplevelIconManager {
    let mut mgr = XdgToplevelIconManager::new::<FavorState<BackendData>>(dh);
    for size in [24, 32, 48, 64] {
        mgr.add_icon_size(size);
    }
    mgr
}

impl<BackendData: Backend + 'static> XdgToplevelIconHandler for FavorState<BackendData> {
    fn set_icon(&mut self, _toplevel: XdgToplevel, _wl_surface: WlSurface) {
        // Committed icon data is read from `ToplevelIconCachedState` in `wm_on_toplevel_commit`.
    }
}

// ---------------------------------------------------------------------------
// xdg-foreign-v2
// ---------------------------------------------------------------------------

impl<BackendData: Backend + 'static> XdgForeignHandler for FavorState<BackendData> {
    fn xdg_foreign_state(&mut self) -> &mut XdgForeignState {
        &mut self.xdg_foreign_state
    }
}

// ---------------------------------------------------------------------------
// xdg-activation-v1 (valid token focuses; missing/invalid token marks demands_attention)

/// Any activation token this young is honoured, with or without an input serial.
const FRESH_TOKEN_GRACE: std::time::Duration = std::time::Duration::from_secs(10);
// ---------------------------------------------------------------------------

const ACTIVATION_TOKEN_TTL: Duration = Duration::from_secs(10);
const ACTIVATION_TOKEN_GC_AGE: Duration = Duration::from_secs(30);

static NEXT_TOKEN_ID: AtomicU64 = AtomicU64::new(1);

#[derive(Debug, Clone)]
struct StoredActivationToken {
    authorized: bool,
    created_at: Instant,
}

#[derive(Debug, Default)]
struct PendingTokenBuilder {
    serial: Option<(Serial, WlSeat)>,
    app_id: Option<String>,
    surface: Option<WlSurface>,
}

/// Per-resource user data for `xdg_activation_token_v1`.
#[derive(Debug, Default)]
pub struct ActivationTokenUserData {
    committed: AtomicBool,
    builder: Mutex<PendingTokenBuilder>,
}

/// Compositor state for `xdg_activation_v1` that distinguishes authorized focus transfers
/// from unverified/tokenless activation requests (which mark windows as demanding attention).
#[derive(Debug)]
pub struct ActivationState {
    _global: GlobalId,
    tokens: HashMap<String, StoredActivationToken>,
}

impl ActivationState {
    pub fn new<BackendData: Backend + 'static>(dh: &DisplayHandle) -> Self {
        let global = dh.create_global::<FavorState<BackendData>, XdgActivationV1, _>(1, ());
        Self {
            _global: global,
            tokens: HashMap::new(),
        }
    }

    fn prune_expired(&mut self) {
        self.tokens
            .retain(|_, entry| entry.created_at.elapsed() < ACTIVATION_TOKEN_GC_AGE);
    }
}

impl<BackendData: Backend + 'static> GlobalDispatch<XdgActivationV1, ()>
    for FavorState<BackendData>
{
    fn bind(
        _state: &mut Self,
        _dh: &DisplayHandle,
        _client: &Client,
        resource: New<XdgActivationV1>,
        _global_data: &(),
        data_init: &mut DataInit<'_, Self>,
    ) {
        data_init.init(resource, ());
    }
}

impl<BackendData: Backend + 'static> Dispatch<XdgActivationV1, ()> for FavorState<BackendData> {
    fn request(
        state: &mut Self,
        _client: &Client,
        _resource: &XdgActivationV1,
        request: xdg_activation_v1::Request,
        _data: &(),
        _dh: &DisplayHandle,
        data_init: &mut DataInit<'_, Self>,
    ) {
        match request {
            xdg_activation_v1::Request::Destroy => {}
            xdg_activation_v1::Request::GetActivationToken { id } => {
                data_init.init(id, ActivationTokenUserData::default());
            }
            xdg_activation_v1::Request::Activate { token, surface } => {
                state.activation_state.prune_expired();
                let entry = state.activation_state.tokens.remove(&token);
                // A token handed on by a launcher (portal OpenURI, `flatpak run`, a browser's remote
                // open) often carries no input serial: a fresh one still means «the person just
                // asked for this» (a link clicked in Thunderbird/Claude must bring the browser up,
                // even minimized). Requests without any token only ask for attention.
                let authorized = entry.as_ref().is_some_and(|t| {
                    (t.authorized && t.created_at.elapsed() < ACTIVATION_TOKEN_TTL)
                        || t.created_at.elapsed() < FRESH_TOKEN_GRACE
                });

                let Some(win_id) = state.wm.window_for_surface(&surface).map(|w| w.id) else {
                    return;
                };

                if authorized && !state.is_session_locked() {
                    debug!(window_id = win_id, "Activating window via valid xdg-activation token");
                    let _ = state.wm_focus_window(win_id);
                } else {
                    debug!(
                        window_id = win_id,
                        "Marking window as demanding attention (missing/invalid activation token)"
                    );
                    state.wm_set_demands_attention(win_id, true);
                }
            }
            _ => {}
        }
    }
}

impl<BackendData: Backend + 'static> Dispatch<XdgActivationTokenV1, ActivationTokenUserData>
    for FavorState<BackendData>
{
    fn request(
        state: &mut Self,
        _client: &Client,
        resource: &XdgActivationTokenV1,
        request: xdg_activation_token_v1::Request,
        data: &ActivationTokenUserData,
        _dh: &DisplayHandle,
        _data_init: &mut DataInit<'_, Self>,
    ) {
        match request {
            xdg_activation_token_v1::Request::SetSerial { serial, seat } => {
                if data.committed.load(Ordering::Relaxed) {
                    resource.post_error(
                        xdg_activation_token_v1::Error::AlreadyUsed,
                        "activation token already committed",
                    );
                    return;
                }
                if let Ok(mut guard) = data.builder.lock() {
                    guard.serial = Some((Serial::from(serial), seat));
                }
            }
            xdg_activation_token_v1::Request::SetAppId { app_id } => {
                if data.committed.load(Ordering::Relaxed) {
                    resource.post_error(
                        xdg_activation_token_v1::Error::AlreadyUsed,
                        "activation token already committed",
                    );
                    return;
                }
                if let Ok(mut guard) = data.builder.lock() {
                    guard.app_id = Some(app_id);
                }
            }
            xdg_activation_token_v1::Request::SetSurface { surface } => {
                if data.committed.load(Ordering::Relaxed) {
                    resource.post_error(
                        xdg_activation_token_v1::Error::AlreadyUsed,
                        "activation token already committed",
                    );
                    return;
                }
                if let Ok(mut guard) = data.builder.lock() {
                    guard.surface = Some(surface);
                }
            }
            xdg_activation_token_v1::Request::Commit => {
                if data.committed.swap(true, Ordering::Relaxed) {
                    resource.post_error(
                        xdg_activation_token_v1::Error::AlreadyUsed,
                        "activation token already committed",
                    );
                    return;
                }

                let serial_seat = data
                    .builder
                    .lock()
                    .ok()
                    .and_then(|mut g| {
                        let _ = (g.app_id.take(), g.surface.take());
                        g.serial.take()
                    });

                let authorized = if let Some((serial, wl_seat)) = serial_seat {
                    let seat_matches = Seat::<Self>::from_resource(&wl_seat)
                        .is_some_and(|s| s == state.seat);
                    let kb_ok = state
                        .seat
                        .get_keyboard()
                        .and_then(|kb| kb.last_enter())
                        .is_some_and(|last| serial.is_no_older_than(&last));
                    let ptr_ok = state.pointer.current_focus().is_some();
                    seat_matches && (kb_ok || ptr_ok)
                } else {
                    false
                };

                let seq = NEXT_TOKEN_ID.fetch_add(1, Ordering::Relaxed);
                let token_str = format!("favor-act-{seq:016x}");
                state.activation_state.prune_expired();
                state.activation_state.tokens.insert(
                    token_str.clone(),
                    StoredActivationToken {
                        authorized,
                        created_at: Instant::now(),
                    },
                );
                resource.done(token_str);
            }
            xdg_activation_token_v1::Request::Destroy => {}
            _ => {}
        }
    }
}

// ---------------------------------------------------------------------------
// xdg-dialog-v1
// ---------------------------------------------------------------------------

/// Per-resource user data for `xdg_dialog_v1`.
#[derive(Debug)]
pub struct XdgDialogUserData {
    pub toplevel_id: ObjectId,
}

/// Tracks active `xdg_dialog_v1` associations to enforce `already_used` and modal state.
#[derive(Debug)]
pub struct XdgDialogState {
    _global: GlobalId,
    active_toplevels: HashSet<ObjectId>,
}

impl XdgDialogState {
    pub fn new<BackendData: Backend + 'static>(dh: &DisplayHandle) -> Self {
        let global = dh.create_global::<FavorState<BackendData>, XdgWmDialogV1, _>(1, ());
        Self {
            _global: global,
            active_toplevels: HashSet::new(),
        }
    }
}

impl<BackendData: Backend + 'static> GlobalDispatch<XdgWmDialogV1, ()> for FavorState<BackendData> {
    fn bind(
        _state: &mut Self,
        _dh: &DisplayHandle,
        _client: &Client,
        resource: New<XdgWmDialogV1>,
        _global_data: &(),
        data_init: &mut DataInit<'_, Self>,
    ) {
        data_init.init(resource, ());
    }
}

impl<BackendData: Backend + 'static> Dispatch<XdgWmDialogV1, ()> for FavorState<BackendData> {
    fn request(
        state: &mut Self,
        _client: &Client,
        manager: &XdgWmDialogV1,
        request: xdg_wm_dialog_v1::Request,
        _data: &(),
        _dh: &DisplayHandle,
        data_init: &mut DataInit<'_, Self>,
    ) {
        match request {
            xdg_wm_dialog_v1::Request::Destroy => {}
            xdg_wm_dialog_v1::Request::GetXdgDialog { id, toplevel } => {
                let toplevel_id = toplevel.id();
                if !state.xdg_dialog_state.active_toplevels.insert(toplevel_id.clone()) {
                    manager.post_error(
                        xdg_wm_dialog_v1::Error::AlreadyUsed,
                        "xdg_toplevel already has an xdg_dialog_v1 object",
                    );
                    return;
                }
                data_init.init(id, XdgDialogUserData { toplevel_id });
            }
            _ => {}
        }
    }
}

impl<BackendData: Backend + 'static> Dispatch<XdgDialogV1, XdgDialogUserData>
    for FavorState<BackendData>
{
    fn request(
        state: &mut Self,
        _client: &Client,
        _resource: &XdgDialogV1,
        request: xdg_dialog_v1::Request,
        data: &XdgDialogUserData,
        _dh: &DisplayHandle,
        _data_init: &mut DataInit<'_, Self>,
    ) {
        match request {
            xdg_dialog_v1::Request::SetModal => {
                set_modal_for_toplevel(state, &data.toplevel_id, true);
            }
            xdg_dialog_v1::Request::UnsetModal => {
                set_modal_for_toplevel(state, &data.toplevel_id, false);
            }
            xdg_dialog_v1::Request::Destroy => {
                state.xdg_dialog_state.active_toplevels.remove(&data.toplevel_id);
                set_modal_for_toplevel(state, &data.toplevel_id, false);
            }
            _ => {}
        }
    }

    fn destroyed(
        state: &mut Self,
        _client: ClientId,
        _resource: &XdgDialogV1,
        data: &XdgDialogUserData,
    ) {
        state.xdg_dialog_state.active_toplevels.remove(&data.toplevel_id);
        set_modal_for_toplevel(state, &data.toplevel_id, false);
    }
}

fn set_modal_for_toplevel<BackendData: Backend + 'static>(
    state: &mut FavorState<BackendData>,
    toplevel_id: &ObjectId,
    modal: bool,
) {
    let win_id = state.wm.windows.iter().find_map(|w| {
        #[allow(irrefutable_let_patterns)]
        let tl = w.window.0.toplevel()?;
        (tl.xdg_toplevel().id() == *toplevel_id).then_some(w.id)
    });
    if let Some(id) = win_id {
        if let Some(entry) = state.wm.window_by_id_mut(id) {
            entry.is_modal = modal;
        }
        if modal {
            state.wm_ensure_modal_stacking(id);
        }
        state.mark_dirty();
    }
}
