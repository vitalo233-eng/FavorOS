use std::{
    collections::{HashMap, HashSet},
    sync::{
        atomic::{AtomicBool, AtomicU64, Ordering},
        Mutex, OnceLock,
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
                toplevel_icon::v1::server::{
                    xdg_toplevel_icon_manager_v1::{self, XdgToplevelIconManagerV1},
                    xdg_toplevel_icon_v1::{self, XdgToplevelIconV1},
                },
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
        compositor::{with_states, Cacheable},
        content_type::{ContentTypeState, ContentTypeSurfaceCachedState},
        shm::with_buffer_contents,
        xdg_foreign::{XdgForeignHandler, XdgForeignState},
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
//
// Custom implementation replacing Smithay's `XdgToplevelIconManager`: Smithay 0.7 registers a
// `ShmBufferUserData` destruction hook that calls `icon.post_error(NoBuffer, ...)` when an icon
// buffer is destroyed before the `xdg_toplevel_icon_v1` object. During `wl_client_destroy`
// (client disconnect), libwayland clears the client's user data before tearing down remaining
// resources in ID order, so `wayland-backend::post_error` unwraps `None` and aborts the server.

const TOPLEVEL_ICON_SIZES: [i32; 4] = [24, 32, 48, 64];

/// Stored metadata from `xdg_toplevel_icon_v1` for docks and task switchers.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct ToplevelIconInfo {
    pub name: Option<String>,
    pub buffer_count: usize,
}

#[derive(Debug, Default)]
struct IconBuildData {
    icon_name: Option<String>,
    buffer_dims: Vec<(i32, i32)>,
}

/// Per-resource user data for `xdg_toplevel_icon_v1`.
#[derive(Debug, Default)]
pub struct XdgToplevelIconUserData {
    builder: Mutex<IconBuildData>,
    frozen: OnceLock<ToplevelIconInfo>,
}

impl XdgToplevelIconUserData {
    fn freeze(&self) -> ToplevelIconInfo {
        self.frozen
            .get_or_init(|| {
                let data = std::mem::take(&mut *self.builder.lock().unwrap());
                ToplevelIconInfo {
                    name: data.icon_name,
                    buffer_count: data.buffer_dims.len(),
                }
            })
            .clone()
    }

    fn is_immutable(&self) -> bool {
        self.frozen.get().is_some()
    }
}

#[derive(Debug, Clone, Default)]
struct FavorToplevelIconCachedState {
    info: Option<ToplevelIconInfo>,
}

impl Cacheable for FavorToplevelIconCachedState {
    fn commit(&mut self, _dh: &DisplayHandle) -> Self {
        self.clone()
    }

    fn merge_into(self, into: &mut Self, _dh: &DisplayHandle) {
        *into = self;
    }
}

/// Read the committed `xdg_toplevel_icon_v1` metadata from `surface`.
pub fn read_surface_icon(surface: &WlSurface) -> Option<ToplevelIconInfo> {
    with_states(surface, |states| {
        let mut guard = states.cached_state.get::<FavorToplevelIconCachedState>();
        guard.current().info.clone().filter(|info| {
            info.name.is_some() || info.buffer_count > 0
        })
    })
}

/// State holding the `xdg_toplevel_icon_manager_v1` global.
#[derive(Debug)]
pub struct XdgToplevelIconState {
    _global: GlobalId,
}

pub fn init_xdg_toplevel_icon<BackendData: Backend + 'static>(
    dh: &DisplayHandle,
) -> XdgToplevelIconState {
    let global = dh.create_global::<FavorState<BackendData>, XdgToplevelIconManagerV1, _>(1, ());
    XdgToplevelIconState { _global: global }
}

impl<BackendData: Backend + 'static> GlobalDispatch<XdgToplevelIconManagerV1, ()>
    for FavorState<BackendData>
{
    fn bind(
        _state: &mut Self,
        _dh: &DisplayHandle,
        _client: &Client,
        resource: New<XdgToplevelIconManagerV1>,
        _global_data: &(),
        data_init: &mut DataInit<'_, Self>,
    ) {
        let manager = data_init.init(resource, ());
        for size in TOPLEVEL_ICON_SIZES {
            manager.icon_size(size);
        }
        manager.done();
    }
}

impl<BackendData: Backend + 'static> Dispatch<XdgToplevelIconManagerV1, ()>
    for FavorState<BackendData>
{
    fn request(
        state: &mut Self,
        _client: &Client,
        _resource: &XdgToplevelIconManagerV1,
        request: xdg_toplevel_icon_manager_v1::Request,
        _data: &(),
        _dh: &DisplayHandle,
        data_init: &mut DataInit<'_, Self>,
    ) {
        match request {
            xdg_toplevel_icon_manager_v1::Request::CreateIcon { id } => {
                data_init.init(id, XdgToplevelIconUserData::default());
            }
            xdg_toplevel_icon_manager_v1::Request::SetIcon { toplevel, icon } => {
                let Some(tl) = state.xdg_shell_state.get_toplevel(&toplevel) else {
                    return;
                };
                with_states(tl.wl_surface(), |states| {
                    let mut cached = states.cached_state.get::<FavorToplevelIconCachedState>();
                    cached.pending().info = icon.and_then(|ic| {
                        ic.data::<XdgToplevelIconUserData>().map(XdgToplevelIconUserData::freeze)
                    });
                });
            }
            xdg_toplevel_icon_manager_v1::Request::Destroy => {}
            _ => {}
        }
    }
}

impl<BackendData: Backend + 'static> Dispatch<XdgToplevelIconV1, XdgToplevelIconUserData>
    for FavorState<BackendData>
{
    fn request(
        _state: &mut Self,
        _client: &Client,
        icon: &XdgToplevelIconV1,
        request: xdg_toplevel_icon_v1::Request,
        data: &XdgToplevelIconUserData,
        _dh: &DisplayHandle,
        _data_init: &mut DataInit<'_, Self>,
    ) {
        match request {
            xdg_toplevel_icon_v1::Request::SetName { icon_name } => {
                if data.is_immutable() {
                    if icon.client().is_some() {
                        icon.post_error(
                            xdg_toplevel_icon_v1::Error::Immutable,
                            "Request made after the icon has been assigned via 'set_icon'",
                        );
                    }
                    return;
                }
                data.builder.lock().unwrap().icon_name = Some(icon_name);
            }
            xdg_toplevel_icon_v1::Request::AddBuffer { buffer, scale } => {
                if data.is_immutable() {
                    if icon.client().is_some() {
                        icon.post_error(
                            xdg_toplevel_icon_v1::Error::Immutable,
                            "Request made after the icon has been assigned via 'set_icon'",
                        );
                    }
                    return;
                }
                let Ok((width, height)) =
                    with_buffer_contents(&buffer, |_, _, spec| (spec.width, spec.height))
                else {
                    if icon.client().is_some() {
                        icon.post_error(
                            xdg_toplevel_icon_v1::Error::InvalidBuffer,
                            "The wl_buffer must be backed by wl_shm",
                        );
                    }
                    return;
                };
                if width != height {
                    if icon.client().is_some() {
                        icon.post_error(
                            xdg_toplevel_icon_v1::Error::InvalidBuffer,
                            "The wl_buffer must be a square",
                        );
                    }
                    return;
                }
                let mut guard = data.builder.lock().unwrap();
                let key = (width, scale);
                if !guard.buffer_dims.contains(&key) {
                    guard.buffer_dims.push(key);
                }
            }
            xdg_toplevel_icon_v1::Request::Destroy => {}
            _ => {}
        }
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

/// A token this young is honoured without an input serial when another program hands it on
/// (a launcher, the portal, a link opened from another app). A program's own serial-less token
/// (Qt/Telegram ask this way for attention on a new message) only marks it as wanting attention.
const FRESH_TOKEN_GRACE: std::time::Duration = std::time::Duration::from_secs(10);
// ---------------------------------------------------------------------------

const ACTIVATION_TOKEN_TTL: Duration = Duration::from_secs(10);
const ACTIVATION_TOKEN_GC_AGE: Duration = Duration::from_secs(30);

static NEXT_TOKEN_ID: AtomicU64 = AtomicU64::new(1);

#[derive(Debug, Clone)]
struct StoredActivationToken {
    authorized: bool,
    /// The serial is from input the program got after the keyboard last changed hands.
    from_current_input: bool,
    created_at: Instant,
    /// The client that asked for the token.
    creator: Option<smithay::reexports::wayland_server::backend::ClientId>,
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
        client: &Client,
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
                let handed_on = |t: &StoredActivationToken| t.creator.as_ref() != Some(&client.id());
                let authorized = entry.as_ref().is_some_and(|t| {
                    (t.authorized && t.created_at.elapsed() < ACTIVATION_TOKEN_TTL)
                        || (handed_on(t) && t.created_at.elapsed() < FRESH_TOKEN_GRACE)
                })
                    // A click on the program's tray icon, its tray menu or its notification was
                    // made in the shell, so the program has no input of its own to show for it.
                    || state.wm_shell_request_just_now();

                let Some(win_id) = state.wm.window_for_surface(&surface).map(|w| w.id) else {
                    return;
                };

                // Over a fullscreen game the word of the program is not enough: its window may be
                // brought up by the user's own click or key only.
                let vouched = entry.as_ref().is_some_and(|t| t.from_current_input) || state.wm_user_request_recent();
                let interrupts = !vouched
                    && state
                        .wm
                        .window_by_id(win_id)
                        .map(|w| w.window.clone())
                        .is_some_and(|w| state.wm_interrupts_by_activation(&w));

                if authorized && !interrupts && !state.is_session_locked() {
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
        client: &Client,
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

                let (authorized, from_current_input) = if let Some((serial, wl_seat)) = serial_seat {
                    let seat_matches = Seat::<Self>::from_resource(&wl_seat)
                        .is_some_and(|s| s == state.seat);
                    let kb_ok = state
                        .seat
                        .get_keyboard()
                        .and_then(|kb| kb.last_enter())
                        .is_some_and(|last| serial.is_no_older_than(&last));
                    // A click: the pointer is over this program's own window.
                    use smithay::wayland::seat::WaylandFocus;
                    let ptr_ok = state
                        .pointer
                        .current_focus()
                        .and_then(|f| f.wl_surface().map(|s| s.client().map(|c| c.id())))
                        .flatten()
                        .is_some_and(|id| id == client.id());
                    (seat_matches && (kb_ok || ptr_ok), seat_matches && kb_ok)
                } else {
                    (false, false)
                };

                let seq = NEXT_TOKEN_ID.fetch_add(1, Ordering::Relaxed);
                let token_str = format!("favor-act-{seq:016x}");
                state.activation_state.prune_expired();
                state.activation_state.tokens.insert(
                    token_str.clone(),
                    StoredActivationToken {
                        authorized,
                        from_current_input,
                        created_at: Instant::now(),
                        creator: Some(client.id()),
                    },
                );
                resource.done(token_str);
            }
            xdg_activation_token_v1::Request::Destroy => {}
            _ => {}
        }
    }
}

impl<BackendData: Backend + 'static> FavorState<BackendData> {
    /// A token for a program the person has just turned to in the shell (its notification).
    pub(crate) fn issue_activation_token(&mut self) -> String {
        self.activation_state.prune_expired();
        let token = format!("favor-act-{:016x}", NEXT_TOKEN_ID.fetch_add(1, Ordering::Relaxed));
        self.activation_state.tokens.insert(
            token.clone(),
            StoredActivationToken {
                authorized: true,
                from_current_input: true,
                created_at: Instant::now(),
                creator: None,
            },
        );
        token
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
