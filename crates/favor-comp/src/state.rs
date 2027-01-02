use std::{
    collections::HashMap,
    ffi::OsStr,
    fs,
    io::{self, Write},
    mem::MaybeUninit,
    os::unix::{
        ffi::OsStrExt,
        io::{AsFd, BorrowedFd, OwnedFd},
    },
    path::{Path, PathBuf},
    process::Child,
    sync::{atomic::AtomicBool, Arc},
    time::{Duration, Instant},
};

use tracing::{info, warn};

/// Written when a person signs in on the lock screen as someone else: the next session starts
/// unlocked (they have just typed their password).
const SIGNED_IN_MARKER: &str = "/run/favor-signed-in";

use smithay::{
    backend::{
        input::TabletToolDescriptor,
        renderer::element::{
            default_primary_scanout_output_compare, utils::select_dmabuf_feedback, RenderElementStates,
        },
    },
    delegate_compositor, delegate_content_type, delegate_cursor_shape, delegate_data_control,
    delegate_data_device, delegate_foreign_toplevel_list, delegate_fractional_scale,
    delegate_idle_inhibit, delegate_idle_notify, delegate_input_method_manager,
    delegate_keyboard_shortcuts_inhibit, delegate_layer_shell, delegate_output,
    delegate_pointer_constraints, delegate_pointer_gestures, delegate_presentation,
    delegate_primary_selection, delegate_relative_pointer, delegate_seat,
    delegate_security_context, delegate_session_lock, delegate_shm, delegate_tablet_manager,
    delegate_text_input_manager, delegate_viewporter, delegate_virtual_keyboard_manager,
    delegate_xdg_decoration, delegate_xdg_shell,
    desktop::{
        space::SpaceElement,
        utils::{
            send_dmabuf_feedback_surface_tree, send_frames_surface_tree,
            surface_presentation_feedback_flags_from_states, surface_primary_scanout_output,
            take_presentation_feedback_surface_tree, update_surface_primary_scanout_output,
            with_surfaces_surface_tree, OutputPresentationFeedback,
        },
        PopupKind, PopupManager, Space,
    },
    input::{
        keyboard::{Keycode, LedState, XkbConfig},
        pointer::{CursorImageStatus, CursorImageSurfaceData, PointerHandle},
        Seat, SeatHandler, SeatState,
    },
    output::Output,
    reexports::{
        calloop::{
            channel,
            generic::Generic,
            timer::{TimeoutAction, Timer},
            Interest, LoopHandle, Mode, PostAction, RegistrationToken,
        },
        rustix::fs::inotify,
        wayland_protocols::xdg::decoration::{
            self as xdg_decoration, zv1::server::zxdg_toplevel_decoration_v1::Mode as DecorationMode,
        },
        wayland_server::{
            backend::{ClientData, ClientId, DisconnectReason},
            protocol::{wl_data_source::WlDataSource, wl_surface::WlSurface},
            Client, Display, DisplayHandle, Resource,
        },
    },
    utils::{Clock, IsAlive, Logical, Monotonic, Point, Rectangle, Time},
    wayland::{
        commit_timing::{CommitTimerBarrierStateUserData, CommitTimingManagerState},
        compositor::{get_parent, with_states, CompositorClientState, CompositorHandler, CompositorState},
        content_type::ContentTypeState,
        cursor_shape::CursorShapeManagerState,
        dmabuf::DmabufFeedback,
        fifo::{FifoBarrierCachedState, FifoManagerState},
        fractional_scale::{with_fractional_scale, FractionalScaleHandler, FractionalScaleManagerState},
        input_method::{InputMethodHandler, InputMethodManagerState, PopupSurface},
        keyboard_shortcuts_inhibit::{
            KeyboardShortcutsInhibitHandler, KeyboardShortcutsInhibitState, KeyboardShortcutsInhibitor,
        },
        output::{OutputHandler, OutputManagerState},
        pointer_constraints::{with_pointer_constraint, PointerConstraintsHandler, PointerConstraintsState},
        pointer_gestures::PointerGesturesState,
        presentation::PresentationState,
        relative_pointer::RelativePointerManagerState,
        seat::WaylandFocus,
        security_context::SecurityContext,
        selection::{
            data_device::{
                set_data_device_focus, set_data_device_selection, ClientDndGrabHandler,
                DataDeviceHandler, DataDeviceState, ServerDndGrabHandler,
            },
            primary_selection::{set_primary_focus, PrimarySelectionHandler, PrimarySelectionState},
            wlr_data_control::{DataControlHandler, DataControlState},
            SelectionHandler, SelectionSource, SelectionTarget,
        },
        shell::{
            wlr_layer::WlrLayerShellState,
            xdg::{
                decoration::{XdgDecorationHandler, XdgDecorationState},
                ToplevelSurface, XdgShellState,
            },
        },
        shm::{ShmHandler, ShmState},
        single_pixel_buffer::SinglePixelBufferState,
        socket::ListeningSocketSource,
        tablet_manager::{TabletManagerState, TabletSeatHandler},
        text_input::TextInputManagerState,
        viewporter::ViewporterState,
        virtual_keyboard::VirtualKeyboardManagerState,
        xdg_foreign::XdgForeignState,
    },
};

use crate::{
    background::{WallpaperDecodeMessage, WallpaperManager},
    builtin_shell::BuiltinShell,
    decorations::HEADER_BAR_HEIGHT,
    display::{
        find_saved_output_config, match_mode, parse_transform, sanitize_scale, DisplayState,
        DisplayTrial, OutputAction, OutputCommand, OutputSnapshot,
    },
    focus::{KeyboardFocusTarget, PointerFocusTarget},
    frame_stats::{BackendKind, FrameStats},
    ipc::{self, IpcState},
    protocols::{
        cursor_shape::init_cursor_shape,
        foreign_toplevel::ForeignToplevelState,
        idle::IdleState,
        layer_shell::init_layer_shell,
        screencopy::ScreencopyState,
        embed::EmbedState,
        security::{filter_for, init_security_context, ProtocolGlobal},
        session_lock::SessionLock,
        xdg_extras::{
            init_content_type, init_xdg_toplevel_icon, ActivationState, XdgDialogState,
            XdgToplevelIconState,
        },
    },
    remote::RemoteState,
    render::ShaderCache,
    rotation_transition::RotationTransition,
    screenshot::{ActiveRecording, CaptureResult, SavedShot, RecordTarget, RecordingState, ScreenshotQueue},
    shell::WindowElement,
    theme_transition::{ThemeTransition, SUN_REVEAL_CENTER},
    wm::WmState,
};

#[derive(Debug, Default)]
pub struct ClientState {
    pub compositor_state: CompositorClientState,
    pub security_context: Option<SecurityContext>,
}

impl ClientData for ClientState {
    fn initialized(&self, _client_id: ClientId) {}
    fn disconnected(&self, _client_id: ClientId, _reason: DisconnectReason) {}
}

/// How long a window may wait for a frame callback when nothing is being redrawn.
const FRAME_CALLBACK_WATCH: Duration = Duration::from_millis(100);

/// See [`FavorState::last_press`].
#[derive(Debug)]
pub struct LastPress<BackendData: Backend + 'static> {
    pub serial: smithay::utils::Serial,
    pub start: smithay::input::pointer::GrabStartData<FavorState<BackendData>>,
    pub pen: bool,
}

#[derive(Debug)]
pub struct FavorState<BackendData: Backend + 'static> {
    pub backend_data: BackendData,
    pub night_light: crate::night_light::NightLightState,
    pub socket_name: String,
    pub display_handle: DisplayHandle,
    pub running: Arc<AtomicBool>,
    pub handle: LoopHandle<'static, FavorState<BackendData>>,
    /// Shell actions from pointer or keyboard input wait here until that event is handled and the
    /// pointer and keyboard locks are free (see `queue_shell_actions`).
    pub shell_actions_queued: bool,
    pub background: WallpaperManager,
    pub gpu_clock: crate::gpu_clock::GpuClock,
    pub theme_transition: ThemeTransition,
    pub tablet_mode: crate::tablet_mode::TabletMode,
    pub posture: crate::posture::Posture,
    pub tablet_nav: crate::tablet_nav::TabletNav,
    pub finger: crate::finger::Finger,
    pub feeler: crate::feel::Feeler,
    pub light: crate::light::Light,
    /// Where a device that only knows places (a remote desktop, a virtual machine) was last.
    pub(crate) absolute_at: Option<Point<f64, Logical>>,
    pub tour: crate::tour::Tour,
    pub one_hand: crate::one_hand::OneHand,
    pub pinned: crate::pinned::Pinned,
    pub rotation_transition: RotationTransition,
    pub shader_cache: ShaderCache,
    pub builtin_shell: BuiltinShell,
    pub wm: WmState,
    pub display_state: DisplayState,
    pub frame_stats: FrameStats,
    pub ipc: IpcState,
    pub screenshots: ScreenshotQueue,
    pub recording: RecordingState,
    pub remote: RemoteState,
    /// Touch mode: the volume button that is down.
    pub(crate) volume_key: Option<crate::side_keys::VolumeKey>,
    config_reload_timer: Option<RegistrationToken>,
    spawned_children: Vec<Child>,
    autostart_ran: bool,
    /// XWayland is starting and the session user may not connect to it yet: Wine (autostart,
    /// `favor-win prepare`) must not start before that, or its session-wide `explorer.exe`
    /// falls back to winewayland for the whole session.
    pub(crate) xwayland_pending: bool,
    pub(crate) autostart_waiting: bool,
    dirty: bool,
    /// Who asked for the last frame.
    pub(crate) dirty_by: Option<&'static std::panic::Location<'static>>,
    /// A `watch_frame_callbacks` timer is pending.
    frame_callback_watch: bool,

    // Desktop state
    pub space: Space<WindowElement>,
    pub popups: PopupManager,

    // Wayland protocol states
    pub compositor_state: CompositorState,
    pub data_device_state: DataDeviceState,
    pub layer_shell_state: WlrLayerShellState,
    _output_manager_state: OutputManagerState,
    pub primary_selection_state: PrimarySelectionState,
    /// The primary selection is not the one of programs ([`Self::sync_middle_paste`]).
    pub middle_paste_ours: bool,
    pub data_control_state: DataControlState,
    pub seat_state: SeatState<FavorState<BackendData>>,
    pub keyboard_shortcuts_inhibit_state: KeyboardShortcutsInhibitState,
    pub shm_state: ShmState,
    _viewporter_state: ViewporterState,
    pub activation_state: ActivationState,
    pub xdg_decoration_state: XdgDecorationState,
    /// KDE's server-decoration protocol: GTK3 apps (Firefox, …) ask for decorations through it,
    /// not through xdg-decoration; server-side by default so they get FavorOS titlebars.
    pub kde_decoration_state: smithay::wayland::shell::kde::decoration::KdeDecorationState,
    pub xdg_shell_state: XdgShellState,
    pub xwayland_shell_state: smithay::wayland::xwayland_shell::XWaylandShellState,
    /// X11 window manager for XWayland (None until XWayland is ready).
    pub xwm: Option<smithay::xwayland::X11Wm>,
    pub xdisplay: Option<u32>,
    /// The XWayland client: its scale is the display scale (X11 programs draw at full resolution).
    pub xwayland_client: Option<smithay::reexports::wayland_server::Client>,
    /// The X11 window that still has the X11 focus while the shell borrows its keys.
    pub(crate) x11_focus_kept: Option<smithay::xwayland::X11Surface>,
    /// Scale XWayland runs at (0 until first set), see `sync_xwayland_scale`.
    pub xwayland_scale: f64,
    /// Last published X11 `_NET_WORKAREA` / `_GTK_WORKAREAS_D0` rectangles.
    pub x11_workareas: Vec<Rectangle<i32, Logical>>,
    /// The main monitor X11 programs were told of, and the monitors there were then.
    pub x11_primary: Option<(String, Vec<String>)>,
    pub xdg_dialog_state: XdgDialogState,
    pub tab_drags: crate::protocols::tab_drag::TabDrags,
    pub small: crate::protocols::small::SmallProtocols,
    _xdg_toplevel_icon_state: XdgToplevelIconState,
    _content_type_state: ContentTypeState,
    _cursor_shape_state: CursorShapeManagerState,
    _presentation_state: PresentationState,
    _fractional_scale_manager_state: FractionalScaleManagerState,
    pub xdg_foreign_state: XdgForeignState,
    _single_pixel_buffer_state: SinglePixelBufferState,
    _fifo_manager_state: FifoManagerState,
    _commit_timing_manager_state: CommitTimingManagerState,
    pub idle: IdleState<BackendData>,
    pub always_on: crate::always_on::AlwaysOnState,
    pub pocket: crate::pocket::Pocket,
    pub calls: crate::calls::Calls,
    pub nfc: crate::nfc::Nfc,
    pub session_lock: SessionLock,
    /// The welcome window (release intro, tour) waits for the first unlock: started at session
    /// start it would play its intro behind the login screen.
    pub welcome_pending: bool,
    pub foreign_toplevels: ForeignToplevelState,
    pub screencopy: ScreencopyState,
    pub embed: EmbedState,

    pub dnd_icon: Option<DndIcon>,
    /// Files being dragged out of Files by the compositor (server-side drag and drop).
    pub server_dnd_files: Option<Arc<FileClipboard>>,
    /// They were named by a program of the person, not by the system.
    pub server_dnd_foreign: bool,
    /// Where the drag of a program is.
    client_drag_at: Point<f64, Logical>,
    /// Icons of the desktop are over a window, dragged as files.
    pub(crate) desktop_icons_out: bool,

    // Input state
    pub suppressed_keys: Vec<Keycode>,
    /// Alt is held and a key pressed with it was taken by a shortcut; whether the program that has
    /// the keyboard now was told.
    pub alt_spent: Option<bool>,
    /// Shortcuts of programs that work in any window.
    pub hotkeys: crate::hotkeys::Hotkeys,
    /// Client pid recording a key combination, and since when (ends by itself after a minute).
    pub key_capture: Option<(u32, std::time::Instant)>,
    /// Sticky keys (Settings → Accessibility).
    pub sticky: crate::sticky::StickyKeys,
    /// The on-screen keyboard.
    pub osk: crate::osk::Osk,
    /// Transform the accelerometer asks for, kept while turning is switched off.
    pub last_orientation: Option<String>,
    pub turn: crate::turn::Turn,
    /// Brightness by the light around.
    pub auto_light: crate::auto_light::AutoLight,
    reader_on: bool,
    /// Clipboard history shared with the capture threads.
    pub clip_history: crate::clip_history::Shared,
    pub super_tap_pending: Option<u16>,
    /// Width / height of each tablet (by device id), from libinput: keeps the screen's
    /// proportions on the tablet.
    pub tablet_aspects: HashMap<String, f64>,
    /// Extended runtime state for graphics tablets, pen displays, and TabletPad ExpressKeys.
    pub tablet_rt: crate::tablet::TabletRuntimeState,
    /// Calibration of a pen display while it is on the screen.
    pub pen_calibration: Option<crate::pen_calibration::PenCalibration>,
    /// The pen pressed a mouse button for a program or panel that does not know tablets.
    pub pen_buttons: Vec<u32>,
    /// The last button press, for programs that ask for a move or resize by its serial.
    pub last_press: Option<LastPress<BackendData>>,
    /// A pen the program listens to moves or resizes a window: lifting it ends that.
    pub pen_drag: bool,
    /// Keys and mouse buttons whose press was mirrored to Xwayland without focus
    /// (input_handler::mirror_*_to_xwayland): their release always follows.
    pub xwayland_mirrored_keys: std::collections::HashSet<u32>,
    pub xwayland_mirrored_buttons: std::collections::HashSet<u32>,
    /// Buttons held on a mouse, as the device tells it.
    pub(crate) mouse_held: std::collections::HashSet<u32>,
    pub swipe_gesture: crate::gestures::SwipeGestureState,
    pub active_layout_index: u32,
    /// Keyboard layouts, the last used first (switching goes back to the previous one, like GNOME).
    pub layout_mru: Vec<u32>,
    /// While the keys of the layout shortcut are held: the order it walks and how far it went.
    pub layout_walk: Option<(Vec<u32>, usize)>,
    pub cursor_status: CursorImageStatus,
    pub seat_name: String,
    pub seat: Seat<FavorState<BackendData>>,
    pub clock: Clock<Monotonic>,
    pub pointer: PointerHandle<FavorState<BackendData>>,

    pub show_window_preview: bool,
}

#[derive(Debug)]
pub struct DndIcon {
    pub surface: WlSurface,
    pub offset: Point<i32, Logical>,
}

delegate_compositor!(@<BackendData: Backend + 'static> FavorState<BackendData>);

impl<BackendData: Backend> DataDeviceHandler for FavorState<BackendData> {
    fn data_device_state(&self) -> &DataDeviceState {
        &self.data_device_state
    }

    /// Ctrl copies what is dragged, Shift moves it, whatever the program under it would do.
    fn action_choice(
        &mut self,
        available: smithay::reexports::wayland_server::protocol::wl_data_device_manager::DndAction,
        preferred: smithay::reexports::wayland_server::protocol::wl_data_device_manager::DndAction,
    ) -> smithay::reexports::wayland_server::protocol::wl_data_device_manager::DndAction {
        use smithay::reexports::wayland_server::protocol::wl_data_device_manager::DndAction;
        let mods = self.seat.get_keyboard().map(|kb| kb.modifier_state()).unwrap_or_default();
        let held = match (mods.ctrl, mods.shift) {
            (true, false) => DndAction::Copy,
            (false, true) => DndAction::Move,
            _ => preferred,
        };
        [held, preferred, DndAction::Copy, DndAction::Move]
            .into_iter()
            .find(|a| !a.is_empty() && available.contains(*a))
            .unwrap_or(DndAction::None)
    }
}

impl<BackendData: Backend> ClientDndGrabHandler for FavorState<BackendData> {
    fn started(&mut self, source: Option<WlDataSource>, icon: Option<WlSurface>, _seat: Seat<Self>) {
        let offset = if let CursorImageStatus::Surface(ref surface) = self.effective_cursor_status() {
            with_states(surface, |states| {
                states
                    .data_map
                    .get::<CursorImageSurfaceData>()
                    .and_then(|attrs| attrs.lock().ok())
                    .map(|attrs| Point::from((-attrs.hotspot.x, -attrs.hotspot.y)))
                    .unwrap_or_default()
            })
        } else {
            (0, 0).into()
        };
        self.dnd_icon = icon.map(|surface| DndIcon { surface, offset });
        self.tab_drag_started(source.as_ref());
        self.mark_dirty();
    }

    fn moved(&mut self, location: Point<f64, Logical>, _seat: Seat<Self>) {
        self.client_drag_at = location;
        self.tab_drag_moved(location);
    }

    fn carries_window(&mut self, source: &WlDataSource) -> bool {
        self.tab_drags.is_for(source) || self.take_files_of_program(source)
    }

    fn dropped(&mut self, _target: Option<WlSurface>, validated: bool, _seat: Seat<Self>) {
        self.tab_drag_dropped(validated);
        self.dnd_icon = None;
        self.mark_dirty();
    }
}

impl<BackendData: Backend> ServerDndGrabHandler for FavorState<BackendData> {
    /// The drop target reads the dragged files (from Files) in the type it chose.
    fn send(&mut self, mime_type: String, fd: OwnedFd, _seat: Seat<Self>) {
        let Some(files) = self.server_dnd_files.clone() else { return };
        if mime_type == PORTAL_FILE_TRANSFER {
            send_portal_transfer(&files, fd);
        } else if let Some(bytes) = file_clipboard_bytes(&files, &mime_type) {
            let _ = std::thread::Builder::new().name("favor-dnd-send".into()).spawn(move || {
                let mut file = fs::File::from(fd);
                let _ = file.write_all(bytes.as_bytes());
            });
        }
    }

    fn dropped(&mut self, _seat: Seat<Self>) {
        self.builtin_shell.hide_drag_ghost();
        self.mark_dirty();
    }

    fn finished(&mut self, _seat: Seat<Self>) {
        self.server_dnd_files = None;
        self.builtin_shell.hide_drag_ghost();
    }

    fn cancelled(&mut self, _seat: Seat<Self>) {
        // When a Wayland server-side file drag is released over an XWayland / Wine window,
        // XWayland has no wl_data_device offer so Smithay cancels the Wayland drag. Bridge the
        // drop directly to the X11 window underneath the cursor via XDND v5.
        self.builtin_shell.hide_drag_ghost();
        self.mark_dirty();
        // Called from inside the pointer grab, with the pointer locked: asking it for its
        // location here hung the compositor (a drop over the desktop). Look once the grab ended.
        if let Some(files) = self.server_dnd_files.take() {
            let foreign = self.server_dnd_foreign;
            let display = self.xdisplay;
            self.handle.insert_idle(move |state| {
                let pos = state.pointer.current_location();
                match state.wm_window_under(pos) {
                    Some((_, win)) => {
                        if let (Some(xs), Some(display)) = (win.0.x11_surface(), display) {
                            let k = state.xwayland_scale.max(1.0);
                            crate::shell::xdnd::drop_uris_on_x11(
                                display,
                                xs.window_id(),
                                (pos.x * k).round() as i32,
                                (pos.y * k).round() as i32,
                                files.uris.clone(),
                            );
                        } else if win.0.toplevel().is_some_and(|t| toplevel_app_id(t.wl_surface()) == "favor-shelf") {
                            // Slint takes no dropped files: the running shelf gets them from a second start.
                            let mut cmd = vec!["favor-shelf".to_string()];
                            cmd.extend(files.uris.iter().filter_map(|u| favor_fileops::xbel::file_uri_to_path(u)).map(|p| p.to_string_lossy().into_owned()));
                            state.spawn_shell_command(&cmd);
                        }
                    }
                    // No window there: the files land on the desktop.
                    None => state.drop_files_on_desktop(&files.uris, foreign, pos),
                }
            });
        }
    }
}
delegate_data_device!(@<BackendData: Backend + 'static> FavorState<BackendData>);

impl<BackendData: Backend> OutputHandler for FavorState<BackendData> {}
delegate_output!(@<BackendData: Backend + 'static> FavorState<BackendData>);

/// Server-side clipboard payload owned by the compositor (e.g. PNG screenshot data).
#[derive(Debug, Clone, Default)]
pub struct CompositorClipboard {
    pub png: Option<Arc<Vec<u8>>>,
    /// Text re-offered from the clipboard history / emoji panel.
    pub text: Option<Arc<String>>,
    /// Files copied or cut in Files: offered as `text/uri-list` (Qt, GTK, browsers, Telegram),
    /// `x-special/gnome-copied-files` (file managers) and plain text (paths).
    pub files: Option<Arc<FileClipboard>>,
    /// The primary selection repeats the clipboard (Settings → Mouse → Wheel click).
    pub clipboard: bool,
}

impl CompositorClipboard {
    pub fn is_empty(&self) -> bool {
        self.png.is_none() && self.text.is_none() && self.files.is_none() && !self.clipboard
    }
}

/// Converts PNG bytes to BMP bytes on the fly so Wine (`winex11.drv` -> `CF_DIB`) can paste images.
pub fn png_to_bmp_bytes(png: &[u8]) -> Option<Vec<u8>> {
    let img = image::load_from_memory_with_format(png, image::ImageFormat::Png).ok()?;
    let mut cursor = std::io::Cursor::new(Vec::new());
    img.write_to(&mut cursor, image::ImageFormat::Bmp).ok()?;
    Some(cursor.into_inner())
}

/// Writes a compositor-owned clipboard payload into `fd` for `mime_type`.
/// Returns `true` if the payload handled this request.
pub fn serve_compositor_clipboard(user_data: &CompositorClipboard, mime_type: &str, fd: OwnedFd) -> bool {
    if let Some(files) = user_data.files.clone() {
        if mime_type == PORTAL_FILE_TRANSFER {
            send_portal_transfer(&files, fd);
            return true;
        }
        if let Some(bytes) = file_clipboard_bytes(&files, mime_type) {
            let _ = std::thread::Builder::new().name("favor-clip-send".into()).spawn(move || {
                let mut file = fs::File::from(fd);
                let _ = file.write_all(bytes.as_bytes());
            });
            return true;
        }
        return false;
    }
    if let (Some(text), true) = (user_data.text.clone(), TEXT_MIMES.contains(&mime_type)) {
        let _ = std::thread::Builder::new().name("favor-clip-send".into()).spawn(move || {
            let mut file = fs::File::from(fd);
            let _ = file.write_all(text.as_bytes());
        });
        return true;
    }
    if let Some(bytes) = user_data.png.clone() {
        if mime_type == "image/png" {
            let _ = std::thread::Builder::new().name("favor-clip-send".into()).spawn(move || {
                let mut file = fs::File::from(fd);
                let _ = file.write_all(&bytes);
            });
            return true;
        }
        if mime_type == "image/bmp" {
            let _ = std::thread::Builder::new().name("favor-clip-bmp".into()).spawn(move || {
                if let Some(bmp) = png_to_bmp_bytes(&bytes) {
                    let mut file = fs::File::from(fd);
                    let _ = file.write_all(&bmp);
                }
            });
            return true;
        }
    }
    false
}

/// Files on the clipboard: `cut` and `file://` URIs (percent-encoded).
#[derive(Debug)]
pub struct FileClipboard {
    pub cut: bool,
    pub uris: Vec<String>,
}

/// `file:///a%20b` → `/a b` (anything else unchanged).
fn uri_to_path(uri: &str) -> String {
    let Some(rest) = uri.strip_prefix("file://") else { return uri.to_string() };
    let b = rest.as_bytes();
    let mut out = Vec::with_capacity(b.len());
    let mut i = 0;
    while i < b.len() {
        if b[i] == b'%' && i + 2 < b.len() {
            if let Ok(v) = u8::from_str_radix(std::str::from_utf8(&b[i + 1..i + 3]).unwrap_or("zz"), 16) {
                out.push(v);
                i += 3;
                continue;
            }
        }
        out.push(b[i]);
        i += 1;
    }
    String::from_utf8_lossy(&out).into_owned()
}

#[cfg(test)]
mod file_clipboard_tests {
    use super::*;

    #[test]
    fn copied_files_in_every_format() {
        let f = FileClipboard { cut: false, uris: vec!["file:///home/a/My%20Doc.pdf".into(), "file:///tmp/x".into()] };
        assert_eq!(file_clipboard_bytes(&f, "text/uri-list").unwrap(), "file:///home/a/My%20Doc.pdf\r\nfile:///tmp/x\r\n");
        assert_eq!(file_clipboard_bytes(&f, "x-special/gnome-copied-files").unwrap(), "copy\nfile:///home/a/My%20Doc.pdf\nfile:///tmp/x");
        assert_eq!(file_clipboard_bytes(&f, "text/plain").unwrap(), "/home/a/My Doc.pdf\n/tmp/x");
        assert!(file_clipboard_bytes(&f, "image/png").is_none());
    }

    #[test]
    fn png_clipboard_transcodes_to_bmp_for_wine() {
        let img = image::RgbaImage::from_pixel(2, 2, image::Rgba([255, 0, 0, 255]));
        let mut png_cur = std::io::Cursor::new(Vec::new());
        img.write_to(&mut png_cur, image::ImageFormat::Png).unwrap();
        let bmp = png_to_bmp_bytes(png_cur.get_ref()).expect("bmp conversion");
        assert!(bmp.starts_with(b"BM"));
        let decoded = image::load_from_memory_with_format(&bmp, image::ImageFormat::Bmp).unwrap();
        assert_eq!(decoded.width(), 2);
        assert_eq!(decoded.height(), 2);
    }
}

/// MIME types offered for copied files.
/// Files for sandboxed (Flatpak) programs, which cannot open host paths: a document-portal
/// transfer key (what GTK and Qt offer next to `text/uri-list`).
pub const PORTAL_FILE_TRANSFER: &str = "application/vnd.portal.filetransfer";

/// Writes a new portal transfer key for `files` into `fd`. The key comes from
/// `favor-filetransfer`, run as the desktop user (the portal lives on the user's session bus);
/// it writes straight into the receiver's pipe and stays until the files are taken.
fn send_portal_transfer(files: &FileClipboard, fd: OwnedFd) {
    let mut argv = vec!["favor-filetransfer".to_string()];
    argv.extend(files.uris.iter().map(|u| uri_to_path(u)));
    let argv = favor_fileops::apps::as_user_argv(&argv);
    let mut cmd = std::process::Command::new(&argv[0]);
    cmd.args(&argv[1..])
        .stdin(std::process::Stdio::null())
        .stdout(std::process::Stdio::from(fd))
        .stderr(std::process::Stdio::null());
    match cmd.spawn() {
        Ok(mut child) => {
            let _ = std::thread::Builder::new().name("favor-filetransfer".into()).spawn(move || child.wait());
        }
        Err(err) => warn!(?err, "favor-filetransfer"),
    }
}

/// Marks files dragged by the compositor (out of Files, off the desktop): who takes them moves
/// them itself. See `favor_drop::OURS`.
pub const OUR_FILES: &str = "application/x-favor-files";

pub const FILE_MIMES: [&str; 7] = [
    "text/uri-list",
    PORTAL_FILE_TRANSFER,
    "x-special/gnome-copied-files",
    "text/plain;charset=utf-8",
    "text/plain",
    "UTF8_STRING",
    "STRING",
];

/// The bytes of copied files in `mime` (None: not offered).
pub fn file_clipboard_bytes(f: &FileClipboard, mime: &str) -> Option<String> {
    match mime {
        "text/uri-list" => Some(f.uris.iter().map(|u| format!("{u}\r\n")).collect()),
        "x-special/gnome-copied-files" => {
            Some(format!("{}\n{}", if f.cut { "cut" } else { "copy" }, f.uris.join("\n")))
        }
        m if TEXT_MIMES.contains(&m) => Some(
            f.uris
                .iter()
                .map(|u| uri_to_path(u))
                .collect::<Vec<_>>()
                .join("\n"),
        ),
        _ => None,
    }
}

/// Text MIME types the compositor offers for history entries.
pub const TEXT_MIMES: [&str; 4] = ["text/plain;charset=utf-8", "text/plain", "UTF8_STRING", "STRING"];

impl<BackendData: Backend> SelectionHandler for FavorState<BackendData> {
    type SelectionUserData = CompositorClipboard;

    fn new_selection(
        &mut self,
        ty: SelectionTarget,
        source: Option<SelectionSource>,
        seat: Seat<Self>,
    ) {
        if let Some(xwm) = self.xwm.as_mut() {
            let mimes = source.as_ref().map(|s| s.mime_types());
            if let Err(err) = xwm.new_selection(ty, mimes) {
                warn!(?err, "Failed to offer the selection to X11 clients");
            }
        }
        if ty == SelectionTarget::Clipboard {
            let mimes = source.as_ref().map(|s| s.mime_types()).unwrap_or_default();
            // Copy every client selection into the history (Super+V).
            if source.is_some() {
                // Only after this call it is the selection of the seat: now the one before would be read.
                let (mimes, seat) = (mimes.clone(), seat.clone());
                self.handle.insert_idle(move |state| {
                    if let Some((mime, fd)) = state.clip_copied(&mimes, false) {
                        if let Err(err) = smithay::wayland::selection::data_device::request_data_device_client_selection(&seat, mime, fd) {
                            tracing::debug!(?err, "Cannot read the selection for clipboard history");
                        }
                        let _ = state.display_handle.flush_clients();
                    }
                });
            }
            self.builtin_shell.set_clipboard_mimes(mimes);
        }
        self.sync_middle_paste();
    }

    fn send_selection(
        &mut self,
        ty: SelectionTarget,
        mime_type: String,
        fd: OwnedFd,
        _seat: Seat<Self>,
        user_data: &Self::SelectionUserData,
    ) {
        if user_data.clipboard {
            self.send_clipboard(mime_type, fd);
            return;
        }
        // Selections owned by an X11 client have an empty CompositorClipboard and are served by XWM.
        if user_data.is_empty() {
            if let Some(xwm) = self.xwm.as_mut() {
                if let Err(err) = xwm.send_selection(ty, mime_type, fd, self.handle.clone()) {
                    warn!(?err, "Failed to read the X11 selection");
                }
                return;
            }
        }
        if ty != SelectionTarget::Clipboard {
            return;
        }
        let _ = serve_compositor_clipboard(user_data, &mime_type, fd);
    }
}

impl<BackendData: Backend> PrimarySelectionHandler for FavorState<BackendData> {
    fn primary_selection_state(&self) -> &PrimarySelectionState {
        &self.primary_selection_state
    }
}
delegate_primary_selection!(@<BackendData: Backend + 'static> FavorState<BackendData>);

impl<BackendData: Backend> DataControlHandler for FavorState<BackendData> {
    fn data_control_state(&self) -> &DataControlState {
        &self.data_control_state
    }
}
delegate_data_control!(@<BackendData: Backend + 'static> FavorState<BackendData>);

impl<BackendData: Backend> ShmHandler for FavorState<BackendData> {
    fn shm_state(&self) -> &ShmState {
        &self.shm_state
    }
}
delegate_shm!(@<BackendData: Backend + 'static> FavorState<BackendData>);

impl<BackendData: Backend> SeatHandler for FavorState<BackendData> {
    type KeyboardFocus = KeyboardFocusTarget;
    type PointerFocus = PointerFocusTarget;
    type TouchFocus = PointerFocusTarget;

    fn seat_state(&mut self) -> &mut SeatState<FavorState<BackendData>> {
        &mut self.seat_state
    }

    fn focus_changed(&mut self, seat: &Seat<Self>, target: Option<&KeyboardFocusTarget>) {
        // Alt still down is pressed anew for who gets the keyboard, also for the one that had it.
        self.alt_spent = self.alt_spent.map(|_| false);
        info!(target = %describe_keyboard_focus(target), "keyboard focus");
        self.x11_focus_goes_to(target);
        let dh = &self.display_handle;
        let wl_surface = target.and_then(WaylandFocus::wl_surface);
        let focus = wl_surface.and_then(|s| dh.get_client(s.id()).ok());
        set_data_device_focus(dh, seat, focus.clone());
        set_primary_focus(dh, seat, focus);
        // Only the X11 program with the keyboard may read the clipboard. What was copied while it
        // had none it took for an empty clipboard, so it hears of it again.
        if matches!(target, Some(KeyboardFocusTarget::Window(w)) if w.x11_surface().is_some()) {
            if let Some(Err(err)) = self.xwm.as_mut().map(|x| x.offer_selection_again()) {
                tracing::debug!(?err, "The clipboard was not offered to X11 programs again");
            }
        }
    }

    fn cursor_image(&mut self, _seat: &Seat<Self>, image: CursorImageStatus) {
        self.cursor_status = image;
        self.osk.pointer_said();
        self.mark_dirty();
    }

    fn led_state_changed(&mut self, _seat: &Seat<Self>, led_state: LedState) {
        self.backend_data.update_led_state(led_state)
    }
}
delegate_seat!(@<BackendData: Backend + 'static> FavorState<BackendData>);

impl<BackendData: Backend> TabletSeatHandler for FavorState<BackendData> {
    fn tablet_tool_image(&mut self, _tool: &TabletToolDescriptor, image: CursorImageStatus) {
        // Keep the stylus tool's cursor separate from the mouse pointer's cursor_status.
        self.tablet_rt.tool_cursor_status = Some(image);
        self.mark_dirty();
    }
}
delegate_tablet_manager!(@<BackendData: Backend + 'static> FavorState<BackendData>);

delegate_text_input_manager!(@<BackendData: Backend + 'static> FavorState<BackendData>);

impl<BackendData: Backend> InputMethodHandler for FavorState<BackendData> {
    fn new_popup(&mut self, surface: PopupSurface) {
        if let Err(err) = self.popups.track_popup(PopupKind::from(surface)) {
            warn!("Failed to track popup: {}", err);
        }
        self.mark_dirty();
    }

    fn popup_repositioned(&mut self, _: PopupSurface) {
        self.mark_dirty();
    }

    fn dismiss_popup(&mut self, surface: PopupSurface) {
        if let Some(parent) = surface.get_parent().map(|parent| parent.surface.clone()) {
            let _ = PopupManager::dismiss_popup(&parent, &PopupKind::from(surface));
            self.mark_dirty();
        }
    }

    fn parent_geometry(&self, parent: &WlSurface) -> Rectangle<i32, Logical> {
        self.space
            .elements()
            .find_map(|window| (window.wl_surface().as_deref() == Some(parent)).then(|| window.geometry()))
            .unwrap_or_default()
    }
}
delegate_input_method_manager!(@<BackendData: Backend + 'static> FavorState<BackendData>);

impl<BackendData: Backend> KeyboardShortcutsInhibitHandler for FavorState<BackendData> {
    fn keyboard_shortcuts_inhibit_state(&mut self) -> &mut KeyboardShortcutsInhibitState {
        &mut self.keyboard_shortcuts_inhibit_state
    }

    fn new_inhibitor(&mut self, inhibitor: KeyboardShortcutsInhibitor) {
        inhibitor.activate();
    }
}
delegate_keyboard_shortcuts_inhibit!(@<BackendData: Backend + 'static> FavorState<BackendData>);

delegate_virtual_keyboard_manager!(@<BackendData: Backend + 'static> FavorState<BackendData>);
delegate_pointer_gestures!(@<BackendData: Backend + 'static> FavorState<BackendData>);
delegate_relative_pointer!(@<BackendData: Backend + 'static> FavorState<BackendData>);

impl<BackendData: Backend> PointerConstraintsHandler for FavorState<BackendData> {
    fn new_constraint(&mut self, surface: &WlSurface, pointer: &PointerHandle<Self>) {
        let Some(current_focus) = pointer.current_focus() else {
            return;
        };
        if current_focus.wl_surface().as_deref() == Some(surface) && self.may_hold_pointer(surface) {
            with_pointer_constraint(surface, pointer, |constraint| {
                if let Some(constraint) = constraint {
                    constraint.activate();
                }
            });
        }
    }

    fn cursor_position_hint(
        &mut self,
        surface: &WlSurface,
        pointer: &PointerHandle<Self>,
        location: Point<f64, Logical>,
    ) {
        if with_pointer_constraint(surface, pointer, |constraint| {
            constraint.is_some_and(|c| c.is_active())
        }) {
            let origin = self
                .space
                .elements()
                .find_map(|window| {
                    if window.wl_surface().as_deref() == Some(surface) {
                        let mut loc = self.space.element_location(window)?;
                        if window.is_ssd() {
                            loc.y += HEADER_BAR_HEIGHT;
                        }
                        Some(loc)
                    } else {
                        None
                    }
                })
                .unwrap_or_default()
                .to_f64();

            let mut target = origin + location;
            let fullscreen_geo = self.space.outputs().find_map(|output| {
                let fs = self.active_fullscreen_on_output(output)?;
                if fs.wl_surface().as_deref() == Some(surface) {
                    self.space.output_geometry(output)
                } else {
                    None
                }
            });
            target = if let Some(geo) = fullscreen_geo {
                clamp_point_to_rect(target, geo)
            } else {
                self.clamp_coords(target)
            };

            pointer.set_location(target);
            self.mark_dirty();
        }
    }
}
delegate_pointer_constraints!(@<BackendData: Backend + 'static> FavorState<BackendData>);

delegate_viewporter!(@<BackendData: Backend + 'static> FavorState<BackendData>);
delegate_content_type!(@<BackendData: Backend + 'static> FavorState<BackendData>);
delegate_cursor_shape!(@<BackendData: Backend + 'static> FavorState<BackendData>);
delegate_idle_notify!(@<BackendData: Backend + 'static> FavorState<BackendData>);
delegate_idle_inhibit!(@<BackendData: Backend + 'static> FavorState<BackendData>);
delegate_session_lock!(@<BackendData: Backend + 'static> FavorState<BackendData>);
delegate_foreign_toplevel_list!(@<BackendData: Backend + 'static> FavorState<BackendData>);

/// `app_id` of an xdg toplevel surface ("" if not set yet).
fn toplevel_app_id(surface: &WlSurface) -> String {
    with_states(surface, |states| {
        states
            .data_map
            .get::<smithay::wayland::shell::xdg::XdgToplevelSurfaceData>()
            .and_then(|data| data.lock().ok())
            .and_then(|data| data.app_id.clone())
    })
    .unwrap_or_default()
}

impl<BackendData: Backend> XdgDecorationHandler for FavorState<BackendData> {
    fn new_decoration(&mut self, toplevel: ToplevelSurface) {
        use xdg_decoration::zv1::server::zxdg_toplevel_decoration_v1::Mode;
        // Prefer server-side FavorOS titlebars for clients that support xdg-decoration.
        toplevel.with_pending_state(|state| {
            state.decoration_mode = Some(Mode::ServerSide);
        });
    }

    fn request_mode(&mut self, toplevel: ToplevelSurface, mode: DecorationMode) {
        use xdg_decoration::zv1::server::zxdg_toplevel_decoration_v1::Mode;

        // Honor client-side requests (e.g. GTK CSD), otherwise prefer server-side; programs whose
        // own title bar is part of their interface keep it even when they ask for ours.
        let own = crate::shell::keeps_own_titlebar(&toplevel_app_id(toplevel.wl_surface()))
            || crate::shell::draws_own_titlebar(&self.display_handle, toplevel.wl_surface());
        toplevel.with_pending_state(|state| {
            state.decoration_mode = Some(match mode {
                DecorationMode::ClientSide => Mode::ClientSide,
                _ if own => Mode::ClientSide,
                _ => Mode::ServerSide,
            });
        });

        if toplevel.is_initial_configure_sent() {
            toplevel.send_pending_configure();
        }
    }

    fn unset_mode(&mut self, toplevel: ToplevelSurface) {
        use xdg_decoration::zv1::server::zxdg_toplevel_decoration_v1::Mode;
        toplevel.with_pending_state(|state| {
            state.decoration_mode = Some(Mode::ServerSide);
        });

        if toplevel.is_initial_configure_sent() {
            toplevel.send_pending_configure();
        }
    }
}
delegate_xdg_decoration!(@<BackendData: Backend + 'static> FavorState<BackendData>);

/// The KDE decoration object that last asked for our title bar and did not get it.
#[derive(Default)]
struct KdeRefused(std::sync::Mutex<Option<smithay::reexports::wayland_server::backend::ObjectId>>);

impl<BackendData: Backend> smithay::wayland::shell::kde::decoration::KdeDecorationHandler for FavorState<BackendData> {
    fn kde_decoration_state(&self) -> &smithay::wayland::shell::kde::decoration::KdeDecorationState {
        &self.kde_decoration_state
    }

    fn request_mode(
        &mut self,
        surface: &WlSurface,
        decoration: &smithay::reexports::wayland_protocols_misc::server_decoration::server::org_kde_kwin_server_decoration::OrgKdeKwinServerDecoration,
        mode: smithay::reexports::wayland_server::WEnum<
            smithay::reexports::wayland_protocols_misc::server_decoration::server::org_kde_kwin_server_decoration::Mode,
        >,
    ) {
        use smithay::reexports::wayland_protocols_misc::server_decoration::server::org_kde_kwin_server_decoration::Mode as KdeMode;
        use xdg_decoration::zv1::server::zxdg_toplevel_decoration_v1::Mode;
        let smithay::reexports::wayland_server::WEnum::Value(mut mode) = mode else { return };
        let mut refused = false;
        // Firefox (GTK3) asks for a server-side title bar on some windows (sign-in pop-ups) while
        // still drawing its own: programs with their own title bar never get ours on top.
        if mode == KdeMode::Server
            && (crate::shell::keeps_own_titlebar(&toplevel_app_id(surface))
                || crate::shell::draws_own_titlebar(&self.display_handle, surface))
        {
            mode = KdeMode::Client;
            refused = true;
        }
        // GTK3 asks again after every answer that is not what it asked for. Refused once, the
        // same frame gets no more answers, else the two would talk without end and take the
        // processor (tens of thousands of messages a second).
        let known = with_states(surface, |states| {
            let last = states.data_map.get_or_insert_threadsafe(KdeRefused::default);
            let mut last = last.0.lock().unwrap_or_else(|e| e.into_inner());
            let new = refused.then(|| decoration.id());
            std::mem::replace(&mut *last, new.clone()) == new && refused
        });
        if !known {
            decoration.mode(mode);
        }
        // Carry the choice into the toplevel state: the commit/ack path draws (or drops) the
        // FavorOS titlebar from `decoration_mode`, as for xdg-decoration clients.
        let server = mode == KdeMode::Server;
        if let Some(window) = self.window_for_surface(surface) {
            if let Some(toplevel) = window.0.toplevel() {
                toplevel.with_pending_state(|state| {
                    state.decoration_mode = Some(if server { Mode::ServerSide } else { Mode::ClientSide });
                });
                if toplevel.is_initial_configure_sent() {
                    toplevel.send_pending_configure();
                }
            }
        }
    }
}
smithay::delegate_kde_decoration!(@<BackendData: Backend + 'static> FavorState<BackendData>);

delegate_xdg_shell!(@<BackendData: Backend + 'static> FavorState<BackendData>);
smithay::delegate_xwayland_shell!(@<BackendData: Backend + 'static> FavorState<BackendData>);
delegate_layer_shell!(@<BackendData: Backend + 'static> FavorState<BackendData>);
delegate_presentation!(@<BackendData: Backend + 'static> FavorState<BackendData>);

impl<BackendData: Backend> FractionalScaleHandler for FavorState<BackendData> {
    fn new_fractional_scale(&mut self, surface: WlSurface) {
        #[allow(clippy::redundant_clone)]
        let mut root = surface.clone();
        while let Some(parent) = get_parent(&root) {
            root = parent;
        }

        // Found before `with_states`: it reads the window's size, which locks the same surface.
        let window_output = self
            .window_for_surface(&root)
            .and_then(|window| self.wm_output_of_window(&window));

        with_states(&surface, |states| {
            let primary_scanout_output = surface_primary_scanout_output(&surface, states)
                .or_else(|| {
                    (root != surface)
                        .then(|| with_states(&root, |states| surface_primary_scanout_output(&root, states)))
                        .flatten()
                })
                .or(window_output)
                .or_else(|| self.space.outputs().next().cloned());
            if let Some(output) = primary_scanout_output {
                with_fractional_scale(states, |fractional_scale| {
                    fractional_scale.set_preferred_scale(output.current_scale().fractional_scale());
                });
            }
        });
    }
}
delegate_fractional_scale!(@<BackendData: Backend + 'static> FavorState<BackendData>);

delegate_security_context!(@<BackendData: Backend + 'static> FavorState<BackendData>);
smithay::delegate_xdg_foreign!(@<BackendData: Backend + 'static> FavorState<BackendData>);
smithay::delegate_single_pixel_buffer!(@<BackendData: Backend + 'static> FavorState<BackendData>);
smithay::delegate_fifo!(@<BackendData: Backend + 'static> FavorState<BackendData>);
smithay::delegate_commit_timing!(@<BackendData: Backend + 'static> FavorState<BackendData>);

/// Events a program may leave unread before it is disconnected, which ends it with all its windows.
/// libwayland's own 4 KB are a few milliseconds of an 8000 Hz mouse: on a busy computer a living
/// program is later than that. Memory is taken only as the queue grows; this is about a minute.
const CLIENT_QUEUE: usize = 16 << 20;

/// The name instead of a socket when nothing is bound: tests, which must not see this computer.
pub const HEADLESS: &str = "headless";

impl<BackendData: Backend + 'static> FavorState<BackendData> {
    pub fn init(
        display: Display<FavorState<BackendData>>,
        handle: LoopHandle<'static, FavorState<BackendData>>,
        backend_data: BackendData,
        socket_name: &str,
        backend_kind: BackendKind,
    ) -> FavorState<BackendData> {
        Self::init_with_mode(display, handle, backend_data, socket_name, backend_kind, false)
    }

    pub fn init_with_mode(
        display: Display<FavorState<BackendData>>,
        handle: LoopHandle<'static, FavorState<BackendData>>,
        backend_data: BackendData,
        socket_name: &str,
        backend_kind: BackendKind,
        installer_mode: bool,
    ) -> FavorState<BackendData> {
        let source = ListeningSocketSource::with_name(socket_name)
            .unwrap_or_else(|err| panic!("Failed to bind Wayland socket '{socket_name}': {err}"));
        let bound_socket_name = source.socket_name().to_string_lossy().into_owned();
        handle
            .insert_source(source, |client_stream, _, data| {
                if let Err(err) = data
                    .display_handle
                    .insert_client(client_stream, Arc::new(ClientState::default()))
                {
                    warn!("Error adding wayland client: {}", err);
                }
            })
            .expect("Failed to register Wayland listening socket source");
        info!(name = %bound_socket_name, installer_mode, "Listening on Wayland socket");
        // Programs of the desktop user (not root) connect too: open the socket for them right
        // away (the runtime dir itself is 0711, so it is reachable but not listable).
        if let Some(rt) = std::env::var_os("XDG_RUNTIME_DIR") {
            use std::os::unix::fs::PermissionsExt;
            let path = std::path::Path::new(&rt).join(&bound_socket_name);
            let _ = std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o666));
        }

        let ipc = IpcState::start(&handle);
        let mut builtin_shell = BuiltinShell::new_enabled();
        builtin_shell.set_installer_mode(installer_mode);
        let mut state = Self::init_core(
            display,
            handle.clone(),
            backend_data,
            bound_socket_name,
            backend_kind,
            ipc,
            builtin_shell,
        );
        state.wm.top_panel_height = if installer_mode { 0 } else { crate::builtin_shell::top_panel_height(&state.wm.settings) };
        // Started with the top bar off: no bar, its status area in the dock from the first frame
        // (not only after the setting changes).
        state.builtin_shell.set_top_bar_off(!state.wm.settings.dock.top_bar);
        // No graphics acceleration (the processor draws everything): effects off, also in the
        // installer; they return when a GPU driver is there.
        let accelerated = favor_config::hardware_acceleration();
        if state.wm.settings.appearance.fit_effects_to_hardware(accelerated) {
            info!(accelerated, "Effects matched to the graphics hardware");
            // The wallpaper was made with the settings as they were.
            let (appearance, now) = (state.wm.settings.appearance.clone(), state.clock.now().into());
            state.background.apply_appearance(&appearance, now);
            if let Err(err) = state.wm.save_settings() {
                warn!(%err, "Failed to save effects settings");
            }
        }
        let system_dir = state.wm.config_root().join("system");
        register_config_inotify_watcher(&handle, system_dir);
        state.init_remote_desktop();
        state.start_shell_services();
        if !installer_mode {
            if state.apply_startup_lock_policy() {
                state.welcome_pending = true;
            } else {
                state.handle.insert_idle(|state| state.launch_welcome());
            }
        }
        state
    }

    /// Initialize `FavorState` without binding a filesystem Wayland socket or IPC socket,
    /// registering the exact same Wayland protocol globals for headless integration tests.
    pub fn init_headless(
        display: Display<FavorState<BackendData>>,
        handle: LoopHandle<'static, FavorState<BackendData>>,
        backend_data: BackendData,
        backend_kind: BackendKind,
    ) -> FavorState<BackendData> {
        Self::init_core(
            display,
            handle,
            backend_data,
            String::from(HEADLESS),
            backend_kind,
            IpcState::disabled(),
            BuiltinShell::disabled(),
        )
    }

    fn init_core(
        display: Display<FavorState<BackendData>>,
        handle: LoopHandle<'static, FavorState<BackendData>>,
        backend_data: BackendData,
        bound_socket_name: String,
        backend_kind: BackendKind,
        ipc: IpcState,
        builtin_shell: BuiltinShell,
    ) -> FavorState<BackendData> {
        let dh = display.handle();
        dh.backend_handle().set_default_max_buffer_size(CLIENT_QUEUE);
        favor_shell::set_frost(backend_kind != BackendKind::Pixman);
        let clock = Clock::new();

        handle
            .insert_source(
                Generic::new(display, Interest::READ, Mode::Level),
                |_, display, data| {
                    profiling::scope!("dispatch_clients");
                    // SAFETY: The display is owned by the event loop source and is never dropped here.
                    unsafe {
                        if let Err(err) = display.get_mut().dispatch_clients(data) {
                            warn!("Error dispatching Wayland clients: {err}");
                        }
                    }
                    Ok(PostAction::Continue)
                },
            )
            .expect("Failed to register Wayland server display source");

        let wm = WmState::new();
        let always_on = crate::always_on::AlwaysOnState::new(&wm.settings);

        // Initialize Wayland globals (privileged globals are filtered by wp_security_context_v1).
        let compositor_state = CompositorState::new::<Self>(&dh);
        let data_device_state = DataDeviceState::new::<Self>(&dh);
        let layer_shell_state = init_layer_shell::<BackendData>(&dh);
        let output_manager_state = OutputManagerState::new_with_xdg_output::<Self>(&dh);
        let primary_selection_state = PrimarySelectionState::new::<Self>(&dh);
        let data_control_state = DataControlState::new::<Self, _>(
            &dh,
            Some(&primary_selection_state),
            filter_for(ProtocolGlobal::WlrDataControl),
        );
        let mut seat_state = SeatState::new();
        let shm_state = ShmState::new::<Self>(&dh, vec![]);
        let viewporter_state = ViewporterState::new::<Self>(&dh);
        let activation_state = ActivationState::new::<BackendData>(&dh);
        let xdg_decoration_state = XdgDecorationState::new::<Self>(&dh);
        let kde_decoration_state = smithay::wayland::shell::kde::decoration::KdeDecorationState::new::<Self>(
            &dh,
            smithay::reexports::wayland_protocols_misc::server_decoration::server::org_kde_kwin_server_decoration_manager::Mode::Server,
        );
        let xdg_shell_state = XdgShellState::new::<Self>(&dh);
        let xwayland_shell_state = smithay::wayland::xwayland_shell::XWaylandShellState::new::<Self>(&dh);
        let xdg_dialog_state = XdgDialogState::new::<BackendData>(&dh);
        crate::protocols::tab_drag::init::<BackendData>(&dh);
        crate::protocols::small::init::<BackendData>(&dh);
        let xdg_toplevel_icon_state = init_xdg_toplevel_icon::<BackendData>(&dh);
        let content_type_state = init_content_type::<BackendData>(&dh);
        let cursor_shape_state = init_cursor_shape::<BackendData>(&dh);
        let presentation_state = PresentationState::new::<Self>(&dh, clock.id() as u32);
        let fractional_scale_manager_state = FractionalScaleManagerState::new::<Self>(&dh);
        let xdg_foreign_state = XdgForeignState::new::<Self>(&dh);
        let single_pixel_buffer_state = SinglePixelBufferState::new::<Self>(&dh);
        let fifo_manager_state = FifoManagerState::new::<Self>(&dh);
        let commit_timing_manager_state = CommitTimingManagerState::new::<Self>(&dh);
        let idle = IdleState::new(
            &dh,
            &handle,
            wm.settings.session.screen_off_min,
            wm.settings.session.lock_after_min,
        );
        let session_lock = SessionLock::new::<BackendData>(&dh);
        let foreign_toplevels = ForeignToplevelState::new::<BackendData>(&dh);
        let screencopy = ScreencopyState::new::<BackendData>(&dh);
        let embed = EmbedState::new::<BackendData>(&dh);
        crate::protocols::gesture_exclusion::init::<BackendData>(&dh);

        TextInputManagerState::new::<Self>(&dh);
        InputMethodManagerState::new::<Self, _>(&dh, filter_for(ProtocolGlobal::InputMethod));
        VirtualKeyboardManagerState::new::<Self, _>(
            &dh,
            filter_for(ProtocolGlobal::VirtualKeyboard),
        );
        if BackendData::HAS_RELATIVE_MOTION {
            RelativePointerManagerState::new::<Self>(&dh);
        }
        PointerConstraintsState::new::<Self>(&dh);
        if BackendData::HAS_GESTURES {
            PointerGesturesState::new::<Self>(&dh);
        }
        TabletManagerState::new::<Self>(&dh);
        init_security_context::<BackendData>(&dh);

        // Initialize seat and input devices
        let seat_name = backend_data.seat_name();
        let mut seat = seat_state.new_wl_seat(&dh, seat_name.clone());
        let pointer = seat.add_pointer();

        let layout_str = wm.input_config.layouts.join(",");
        let variant_str = wm.input_config.variants.join(",");
        let options_str = wm.input_config.xkb_options();
        let xkb_cfg = XkbConfig {
            rules: "evdev",
            model: "",
            layout: &layout_str,
            variant: &variant_str,
            options: (!options_str.is_empty()).then_some(options_str),
        };
        let repeat_delay = wm.settings.keyboard.repeat_delay.clamp(100, 2000);
        let repeat_rate = wm.settings.keyboard.repeat_rate.clamp(1, 100);
        let keyboard = seat
            .add_keyboard(xkb_cfg, repeat_delay, repeat_rate)
            .or_else(|err| {
                warn!(?err, "Failed to compile configured XKB keymap, falling back to default");
                seat.add_keyboard(XkbConfig::default(), repeat_delay, repeat_rate)
            })
            .expect("Failed to initialize XKB keyboard");

        let mut backend_data = backend_data;
        if wm.settings.keyboard.numlock_on_start {
            let mut mods = keyboard.modifier_state();
            mods.num_lock = true;
            keyboard.set_modifier_state(mods);
            backend_data.update_led_state(keyboard.led_state());
        }

        let keyboard_shortcuts_inhibit_state = KeyboardShortcutsInhibitState::new::<Self>(&dh);

        let (wp_tx, wp_rx) = channel::channel::<WallpaperDecodeMessage>();
        let background = WallpaperManager::new(&wm.settings.appearance, Some(wp_tx));
        if let Err(err) = handle.insert_source(wp_rx, |event, _, data| {
            if let channel::Event::Msg(msg) = event {
                let now: Duration = data.clock.now().into();
                if data.background.on_image_decoded(msg, now) {
                    data.mark_dirty();
                }
            }
        }) {
            warn!("Failed to register wallpaper decode channel: {err}");
        }

        let mut state = FavorState {
            backend_data,
            night_light: Default::default(),
            display_handle: dh,
            socket_name: bound_socket_name,
            running: Arc::new(AtomicBool::new(true)),
            handle,
            background,
            gpu_clock: Default::default(),
            theme_transition: ThemeTransition::default(),
            tablet_mode: Default::default(),
            posture: Default::default(),
            tablet_nav: Default::default(),
            finger: Default::default(),
            feeler: Default::default(),
            light: Default::default(),
            absolute_at: None,
            tour: Default::default(),
            one_hand: Default::default(),
            pinned: Default::default(),
            rotation_transition: RotationTransition::default(),
            shader_cache: ShaderCache::default(),
            builtin_shell,
            wm,
            display_state: DisplayState::default(),
            frame_stats: FrameStats::new(backend_kind),
            ipc,
            screenshots: ScreenshotQueue::default(),
            recording: RecordingState::default(),
            remote: RemoteState::disabled(),
            volume_key: None,
            config_reload_timer: None,
            spawned_children: Vec::new(),
            autostart_ran: false,
            xwayland_pending: false,
            autostart_waiting: false,
            dirty: true,
            dirty_by: None,
            frame_callback_watch: false,
            space: Space::default(),
            popups: PopupManager::default(),
            compositor_state,
            data_device_state,
            layer_shell_state,
            _output_manager_state: output_manager_state,
            primary_selection_state,
            middle_paste_ours: false,
            data_control_state,
            seat_state,
            keyboard_shortcuts_inhibit_state,
            shm_state,
            _viewporter_state: viewporter_state,
            activation_state,
            xdg_decoration_state,
            kde_decoration_state,
            xdg_shell_state,
            xwayland_shell_state,
            xwm: None,
            xdisplay: None,
            xwayland_client: None,
            x11_focus_kept: None,
            xwayland_scale: 0.0,
            x11_workareas: Vec::new(),
            x11_primary: None,
            xdg_dialog_state,
            tab_drags: Default::default(),
            small: Default::default(),
            _xdg_toplevel_icon_state: xdg_toplevel_icon_state,
            _content_type_state: content_type_state,
            _cursor_shape_state: cursor_shape_state,
            _presentation_state: presentation_state,
            _fractional_scale_manager_state: fractional_scale_manager_state,
            xdg_foreign_state,
            _single_pixel_buffer_state: single_pixel_buffer_state,
            _fifo_manager_state: fifo_manager_state,
            _commit_timing_manager_state: commit_timing_manager_state,
            idle,
            always_on,
            calls: Default::default(),
            nfc: Default::default(),
            pocket: Default::default(),
            session_lock,
            welcome_pending: false,
            foreign_toplevels,
            screencopy,
            embed,
            dnd_icon: None,
            server_dnd_files: None,
            server_dnd_foreign: false,
            client_drag_at: Point::default(),
            desktop_icons_out: false,
            suppressed_keys: Vec::new(),
            alt_spent: None,
            hotkeys: Default::default(),
            key_capture: None,
            sticky: Default::default(),
            osk: Default::default(),
            last_orientation: None,
            turn: Default::default(),
            auto_light: Default::default(),
            reader_on: false,
            clip_history: {
                let (run, pinned) = crate::clip_history::ClipHistory::default_dirs();
                let history = Arc::new(std::sync::Mutex::new(crate::clip_history::ClipHistory::new(run, pinned)));
                favor_shell::platform::set_clipboard_source(crate::clip_history::newest_text(history.clone()));
                history
            },
            super_tap_pending: None,
            tablet_aspects: HashMap::new(),
            tablet_rt: crate::tablet::TabletRuntimeState::default(),
            pen_calibration: None,
            pen_buttons: Vec::new(),
            last_press: None,
            pen_drag: false,
            xwayland_mirrored_keys: Default::default(),
            xwayland_mirrored_buttons: Default::default(),
            mouse_held: Default::default(),
            swipe_gesture: crate::gestures::SwipeGestureState::default(),
            active_layout_index: 0,
            layout_mru: Vec::new(),
            layout_walk: None,
            cursor_status: CursorImageStatus::default_named(),
            seat_name,
            seat,
            pointer,
            clock,
            shell_actions_queued: false,
            show_window_preview: false,
        };
        // The mode that was on before the restart is on from the first frame, not only after some
        // setting changes.
        state.sync_tablet_mode();
        state
    }

    #[track_caller]
    pub fn mark_dirty(&mut self) {
        self.dirty = true;
        self.dirty_by = Some(std::panic::Location::caller());
    }

    pub fn take_dirty(&mut self) -> bool {
        std::mem::replace(&mut self.dirty, false)
    }

    pub fn effective_cursor_status(&self) -> CursorImageStatus {
        match self.own_cursor_status() {
            // The administrator's arrow is told by its colour, which a picture of a program has not.
            CursorImageStatus::Surface(_) if self.remote.hands.as_ref().is_some_and(|h| h.remote) => CursorImageStatus::default_named(),
            status => status,
        }
    }

    fn own_cursor_status(&self) -> CursorImageStatus {
        if self.is_calibrating_pen() && self.tablet_rt.stylus_cursor_active {
            // The user aims with the tip, not with a pointer that is still off.
            CursorImageStatus::Hidden
        } else if self.tablet_rt.tip_is_finger || (self.finger.active && !self.tablet_rt.stylus_cursor_active) {
            CursorImageStatus::Hidden
        } else if self.builtin_shell.long_shot.is_some() {
            // It stands on the window only to turn its wheel.
            CursorImageStatus::Hidden
        } else if let Some(icon) = self.wm.cursor_override {
            CursorImageStatus::Named(icon)
        } else if self.tablet_rt.stylus_cursor_active {
            match &self.tablet_rt.tool_cursor_status {
                Some(CursorImageStatus::Surface(s)) if s.alive() => {
                    CursorImageStatus::Surface(s.clone())
                }
                Some(CursorImageStatus::Hidden) => CursorImageStatus::Hidden,
                Some(CursorImageStatus::Named(icon)) => CursorImageStatus::Named(*icon),
                _ if self.should_draw_stylus_cursor() => {
                    CursorImageStatus::Named(smithay::input::pointer::CursorIcon::Crosshair)
                }
                _ => self.cursor_status.clone(),
            }
        } else {
            self.cursor_status.clone()
        }
    }

    #[inline]
    pub fn is_gpu_backend(&self) -> bool {
        !matches!(self.frame_stats.backend(), BackendKind::Pixman)
    }

    /// True when running in live `--installer` mode (no dock/panel/overview, borderless fullscreen installer).
    #[inline]
    pub fn is_installer_mode(&self) -> bool {
        self.builtin_shell.is_installer_mode()
    }

    /// Enables live installer mode (used by `--installer` and integration tests).
    pub fn enter_installer_mode(&mut self) {
        self.builtin_shell.set_installer_mode(true);
        self.wm.top_panel_height = 0;
        let outputs: Vec<Output> = self.space.outputs().cloned().collect();
        for output in &outputs {
            self.wm_relayout_for_work_area_change(output);
        }
        self.mark_dirty();
    }

    /// Transitions seamlessly from live `--installer` mode into the normal FavorOS desktop session
    /// without restarting the compositor (triggered when `favor-install` exits with code 3).
    pub fn exit_installer_mode(&mut self) {
        if !self.builtin_shell.is_installer_mode() {
            return;
        }
        info!("Transitioning from live installer mode to normal FavorOS desktop session");
        self.builtin_shell.set_installer_mode(false);
        self.wm.top_panel_height = crate::builtin_shell::top_panel_height(&self.wm.settings);
        self.sync_tablet_mode();

        let outputs: Vec<Output> = self.space.outputs().cloned().collect();
        for w in &mut self.wm.windows {
            w.fullscreen_on = None;
        }
        for output in &outputs {
            self.wm_relayout_for_work_area_change(output);
            self.backend_data.reset_buffers(output);
        }
        self.wm.sync_locations_from_space(&self.space);
        self.sync_space_stack_order();
        self.sync_shell_wm_state();
        self.sync_dock_visibility();
        self.run_autostart_once();

        self.launch_welcome();

        ipc::broadcast_event(self, "session-normal");
        self.schedule_pointer_focus_refresh();
        self.mark_dirty();
    }

    /// Runs session autostart (`Startup` folder + `~/.config/autostart/*.desktop`) once per normal session.
    pub fn run_autostart_once(&mut self) {
        if self.autostart_ran || self.is_installer_mode() {
            return;
        }
        // Nested test instances (`--winit`) must not start the session's programs a second time.
        if std::env::var_os("FAVOR_COMP_NO_AUTOSTART").is_some() {
            self.autostart_ran = true;
            return;
        }
        if self.xwayland_pending {
            self.autostart_waiting = true;
            return;
        }
        self.autostart_ran = true;
        self.osk.synced = true;
        self.sync_screen_keyboard();
        apply_proxy_env(&self.wm.settings.network);
        // Windows programs: create / update the user's Wine prefix now, quietly and at low
        // priority, so the first .exe opens at once with no setup windows in front of it.
        if std::path::Path::new("/opt/favoros/runtime/bin/wine").exists() {
            let _ = std::process::Command::new("/usr/bin/favor-win")
                .arg("prepare")
                .env_remove("DISPLAY")
                .env_remove("WAYLAND_DISPLAY")
                .stdin(std::process::Stdio::null())
                .stdout(std::process::Stdio::null())
                .stderr(std::process::Stdio::null())
                .spawn()
                .map(|mut c| std::thread::spawn(move || c.wait()));
            // COM ports of Windows drivers as /dev/ttyFavorN (idle while no device is in
            // Windows mode).
            if std::path::Path::new("/usr/lib/favoros/favor-combridge.exe").exists() {
                let _ = std::process::Command::new("/usr/bin/favor-win")
                    .arg("device-bridge")
                    .stdin(std::process::Stdio::null())
                    .stdout(std::process::Stdio::null())
                    .stderr(std::process::Stdio::null())
                    .spawn()
                    .map(|mut c| std::thread::spawn(move || c.wait()));
            }
        }
        let entries = crate::autostart::collect_all(
            self.wm.config_root(),
            &self.wm.settings.session.user_name,
        );
        if entries.is_empty() {
            return;
        }
        let children = crate::autostart::spawn_entries(&entries, &self.socket_name);
        for child in children {
            self.track_child(child);
        }
    }

    /// True when locked either by an external `ext-session-lock-v1` client or the built-in lock screen.
    #[inline]
    pub fn is_session_locked(&self) -> bool {
        self.session_lock.is_locked() || self.builtin_shell.is_locked()
    }

    /// Signs another person in: their name and picture become the session's, the current
    /// person's are kept for later, and the compositor exits so favor-init restarts the session
    /// as them (it reads `system/session-user`).
    /// Releases every key the keyboard still thinks is held (their releases were lost while the
    /// screen belonged to another desktop or terminal), for the compositor and the focused app.
    pub fn release_stuck_keys(&mut self) {
        let Some(kb) = self.seat.get_keyboard() else { return };
        let keys = kb.pressed_keys();
        if keys.is_empty() {
            return;
        }
        info!(count = keys.len(), "Releasing keys held when the screen was given away");
        let time = self.clock.now().as_millis() as u32;
        for k in keys {
            let (_, changed) = kb.input_intercept::<(), _>(self, k, smithay::backend::input::KeyState::Released, |_, _, _| ());
            kb.input_forward(self, k, smithay::backend::input::KeyState::Released, smithay::utils::SERIAL_COUNTER.next_serial(), time, changed);
        }
    }

    pub fn switch_session_user(&mut self, login: Option<String>) {
        // Fast user switching: the other person gets their own desktop on another terminal;
        // this one stays as it is, locked, with all its programs.
        let root = self.wm.config_root().to_path_buf();
        let target = login.unwrap_or_else(|| favor_config::users::primary_login(&root));
        let own = favor_config::session_account().map(|a| a.0);
        // Already signed in at another desktop: go there (this one stays as it is).
        let elsewhere = crate::user_sessions::find_other(&target).is_some();
        if own.as_deref() == Some(target.as_str()) && !elsewhere {
            self.unlock_builtin_session();
            return;
        }
        info!(%target, "user switch: moving to their desktop");
        // The sign-in sound comes from their desktop as it opens.
        // The screen goes dark first; the terminal changes hands behind the black.
        self.run_switch_fade(1.0, Some(Box::new(move |state: &mut Self| {
            if !crate::user_sessions::switch_to(&target, crate::user_sessions::active_vt()) {
                state.run_switch_fade(0.0, None);
                state.unlock_builtin_session();
                return;
            }
            // Back on this lock screen, it shows this desktop's own person again.
            state.reset_lock_screen_to_own_person();
        })));
    }

    /// Animates the user-switch black to `to`, then runs `then`.
    pub fn run_switch_fade(&mut self, to: f32, then: Option<Box<dyn FnOnce(&mut Self)>>) {
        const DUR: Duration = Duration::from_millis(260);
        let from = crate::user_sessions::switch_fade();
        let mut then = then;
        if !self.wm.animations_enabled() || (from - to).abs() < 0.001 {
            crate::user_sessions::set_switch_fade(to);
            self.mark_dirty();
            if let Some(f) = then.take() {
                f(self);
            }
            return;
        }
        let started = std::time::Instant::now();
        let tick = Duration::from_millis(16);
        let res = self.handle.insert_source(Timer::from_duration(tick), move |_, _, data| {
            let t = (started.elapsed().as_secs_f32() / DUR.as_secs_f32()).min(1.0);
            let e = t * t * (3.0 - 2.0 * t);
            crate::user_sessions::set_switch_fade(from + (to - from) * e);
            data.mark_dirty();
            if t >= 1.0 {
                if let Some(f) = then.take() {
                    f(data);
                }
                TimeoutAction::Drop
            } else {
                TimeoutAction::ToDuration(tick)
            }
        });
        if res.is_err() {
            crate::user_sessions::set_switch_fade(to);
        }
    }

    /// Welcome window: festive release intro after an install or a new release, then the tour
    /// (`favor-help --first-run` decides what, if anything, to show).
    /// The first sign-in of an installation or release: the release intro scene first (when
    /// it can be drawn here), then the welcome window.
    pub fn launch_welcome(&mut self) {
        self.welcome_pending = false;
        if crate::release_intro::is_active() {
            // Started at the sign-in already; the welcome window follows the scene.
            return;
        }
        let started = match self.release_intro_due() {
            Some(name) => self.start_release_intro(name, true),
            None => false,
        };
        if !started {
            self.spawn_welcome();
        }
    }

    /// The release whose intro should play now, if any.
    pub fn release_intro_due(&self) -> Option<String> {
        use crate::release_intro as intro;
        let name = favor_sys::updater::read_release_name()?;
        let ok = !intro::is_active()
            && intro::is_due(&favor_config::favor_root(), Some(&name))
            && intro::can_draw(&name)
            // Only with 3D acceleration (and effects on): favor-help plays its small intro otherwise.
            && self.wm.animations_enabled()
            && favor_config::hardware_acceleration()
            // The scene is a GPU shader: nothing would show with the software renderer.
            && self.frame_stats.backend() != crate::frame_stats::BackendKind::Pixman;
        ok.then_some(name)
    }

    /// Starts the full-screen release intro; the welcome window follows it.
    pub fn start_release_intro(&mut self, name: String, from_black: bool) -> bool {
        use crate::release_intro as intro;
        let root = favor_config::favor_root();
        intro::start(&name, from_black);
        let timer = Timer::from_duration(intro::TICK);
        let res = self.handle.insert_source(timer, move |_, _, data| {
            data.mark_dirty();
            match intro::time() {
                Some(t) if t < intro::DURATION => TimeoutAction::ToDuration(intro::TICK),
                _ => {
                    intro::stop();
                    intro::write_marker(&root, &name);
                    // Before the first setup there is nobody to welcome yet.
                    if !data.is_installer_mode() {
                        data.spawn_welcome();
                    }
                    TimeoutAction::Drop
                }
            }
        });
        if let Err(err) = res {
            warn!("Failed to start the release intro: {err}");
            intro::stop();
            return false;
        }
        info!(from_black, "Release intro started");
        self.mark_dirty();
        true
    }

    /// The first start of a new device opens with the release intro; so much later its setup may
    /// begin, to be there when the scene fades.
    pub fn first_start_scene(&mut self) -> Duration {
        use crate::release_intro as intro;
        const AHEAD: f32 = 2.0;
        if self.release_intro_due().is_some_and(|name| self.start_release_intro(name, true)) {
            Duration::from_secs_f32(intro::REVEAL_AT - intro::DARKEN - AHEAD)
        } else {
            Duration::ZERO
        }
    }

    fn spawn_welcome(&mut self) {
        // The welcome of a new account comes first and starts the tour itself.
        let Some(program) = ["/usr/bin/favor-oobe", "/usr/bin/favor-help"].into_iter().find(|p| Path::new(p).is_file()) else {
            return;
        };
        match std::process::Command::new(program)
            .arg("--first-run")
            .env("WAYLAND_DISPLAY", &self.socket_name)
            .env("XDG_SESSION_TYPE", "wayland")
            .env("XDG_CURRENT_DESKTOP", "favor")
            .env("GNOME_DESKTOP_SESSION_ID", "this-is-deprecated")
            .stdin(std::process::Stdio::null())
            .spawn()
        {
            Ok(child) => self.track_child(child),
            Err(err) => warn!(%err, program, "The welcome window did not start"),
        }
    }

    /// Applies the startup login policy (`Settings.session.auto_login`):
    /// enters the desktop immediately when auto-login is enabled or no password is set,
    /// otherwise locks the session on startup as the login screen.
    pub fn apply_startup_lock_policy(&mut self) -> bool {
        // The person just signed in on the previous session's lock screen (user switch).
        if crate::remote::is_remote_greeter() {
            STARTUP_LOCK.store(true, std::sync::atomic::Ordering::Relaxed);
            self.lock_builtin_session();
            return true;
        }
        if std::env::var_os("FAVOR_SESSION_USER").is_some() {
            return false; // a remote session: the person already signed in on the sign-in screen
        }
        if std::fs::remove_file(SIGNED_IN_MARKER).is_ok() {
            if crate::first_light::arm() {
                if !self.wm.animations_enabled() || !favor_config::hardware_acceleration() {
                    crate::first_light::cancel();
                }
                let shine = self.handle.insert_source(Timer::from_duration(crate::first_light::WAIT), |_, _, data| {
                    crate::first_light::go();
                    data.mark_dirty();
                    TimeoutAction::Drop
                });
                if shine.is_err() {
                    crate::first_light::cancel();
                }
            }
            return false;
        }
        if self.builtin_shell.is_enabled()
            && favor_shell::lock::should_lock_on_startup(&self.wm.settings, self.wm.config_root())
        {
            STARTUP_LOCK.store(true, std::sync::atomic::Ordering::Relaxed);
            self.lock_builtin_session();
            true
        } else {
            false
        }
    }

    /// True while a maximized or fullscreen window completely covers `output`'s background
    /// (excluding overview, session lock, and workspace slide transitions).
    pub fn is_output_background_occluded(&self, output: &Output) -> bool {
        if self.is_session_locked()
            || self.show_window_preview
            || self.builtin_shell.is_overview_visible()
            || self.wm.workspaces.is_transitioning()
        {
            return false;
        }
        if self.active_fullscreen_on_output(output).is_some() {
            return true;
        }
        let active_ws = self.wm.workspaces.active();
        let output_geo = self.space.output_geometry(output);
        self.wm.visible_windows_on_workspace(active_ws).any(|win| {
            if win.minimized
                || win.anim.is_some()
                || win.snap_state != crate::wm::WindowSnapState::Maximized
                || !win.window.alive()
            {
                return false;
            }
            if self.space.outputs_for_element(&win.window).contains(output) {
                return true;
            }
            output_geo.is_some_and(|geo| geo.contains(win.location))
        })
    }

    /// True if `output` should schedule 30 fps live wallpaper frames while otherwise idle.
    pub fn needs_wallpaper_animation_for_output(&self, output: &Output) -> bool {
        self.is_gpu_backend()
            && !self.idle.is_screen_off()
            && self.background.is_live_animating()
            && !self.background.is_resting()
            && !self.is_output_background_occluded(output)
    }

    /// True while any full-refresh-rate animation (WM, shell, wallpaper crossfade/lock morph,
    /// or circular theme reveal) is actively running.
    pub fn has_active_animations(&self) -> bool {
        self.wm.spots.fade() || self.moving().any(|(_, moves)| moves)
    }

    /// Who asks for frames, one after another (`favor-ctl stats` names them).
    pub fn moving(&self) -> impl Iterator<Item = (&'static str, bool)> + '_ {
        const PARTS: usize = 13;
        (0..PARTS).map(|i| match i {
            0 => ("windows", self.wm.has_active_animations()),
            1 => ("shell", self.builtin_shell.has_active_animations()),
            2 => ("background", self.background.has_transition_animations()),
            3 => ("theme", self.theme_transition.is_active()),
            4 => ("tablet-mode", self.tablet_mode.is_active()),
            5 => ("tablet-nav", self.tablet_nav.is_active()),
            6 => ("finger", self.finger.is_active()),
            7 => ("tour", self.tour.is_active()),
            8 => ("keyboard", self.osk.is_active()),
            9 => ("rotation", self.rotation_transition.is_active()),
            11 => ("one-hand", self.one_hand.is_active()),
            10 => ("intro", crate::release_intro::is_active()),
            _ => ("first-light", crate::first_light::is_active()),
        })
    }

    /// True when the circular-reveal theme transition can run (animations enabled, udev GLES
    /// backend, display awake, and at least one mapped output).
    pub fn can_animate_theme_reveal(&self) -> bool {
        self.wm.animations_enabled()
            && self.frame_stats.backend() == BackendKind::Gles
            && !self.idle.is_screen_off()
            && self.space.outputs().next().is_some()
    }

    /// Schedules an old-theme GPU snapshot across all mapped outputs before applying `dark`.
    pub fn request_theme_transition(&mut self, dark: bool, center: [f32; 2], save_settings: bool) {
        let outputs: Vec<String> = self.space.outputs().map(Output::name).collect();
        if outputs.is_empty() {
            let _ = self.theme_transition.cancel();
            self.apply_theme_dark_now(dark, save_settings, false);
            return;
        }
        self.theme_transition
            .request_capture(dark, center, save_settings, outputs);
        self.mark_dirty();
    }

    /// Smoothly rotates `output_name` to `to_transform` with a GPU snapshot crossfade + glass
    /// motion-blur animation when animations are enabled on GLES, or applies immediately otherwise.
    /// Settings → Display → «Rotate automatically»; unset, a tablet turns and a laptop does not.
    pub fn auto_rotates(&self) -> bool {
        self.wm.settings.display.rotates()
    }

    /// The surface belongs to the on-screen keyboard this compositor started itself.
    pub fn started_osk(&self, surface: &WlSurface) -> bool {
        use smithay::reexports::wayland_server::Resource;
        let pid = surface.client().and_then(|c| c.get_credentials(&self.display_handle).ok()).map(|c| c.pid as u32);
        pid.is_some_and(|p| self.osk.started(p))
    }

    pub fn request_rotation_transition(&mut self, output_name: &str, to_transform: String) {
        let cur_transform = self
            .display_state
            .get(output_name)
            .map(|o| o.transform.clone())
            .unwrap_or_else(|| "normal".to_string());
        if self.rotation_transition.target_transform_for(output_name) == Some(to_transform.as_str()) {
            return;
        }
        if cur_transform == to_transform {
            let _ = self.rotation_transition.cancel();
            return;
        }
        if self.can_animate_theme_reveal()
            && self.rotation_transition.request_capture(
                output_name.to_string(),
                cur_transform,
                to_transform.clone(),
            )
        {
            self.mark_dirty();
        } else {
            let _ = self.rotation_transition.cancel();
            if self
                .apply_output_action(output_name, &crate::display::OutputAction::Transform(to_transform))
                .is_ok()
            {
                self.relayout_outputs();
            }
        }
    }

    /// Which full-screen view the wallpaper morph is for right now, if any: the lock screen wins,
    /// then the app menu (overview's app grid), then the overview / window preview.
    fn wallpaper_view_now(&self) -> Option<crate::background::WallpaperView> {
        use crate::background::WallpaperView;
        if self.is_session_locked() {
            Some(WallpaperView::Lock)
        } else if self.builtin_shell.is_compact_menu() {
            None
        } else if self.builtin_shell.is_overview_open() {
            Some(match self.builtin_shell.overview_stage() {
                crate::gestures::OverviewStage::AppGrid => WallpaperView::Menu,
                _ => WallpaperView::Overview,
            })
        } else if self.show_window_preview {
            Some(WallpaperView::Overview)
        } else {
            None
        }
    }

    /// Session sounds: the first time the desktop appears (after the sign-in screen or with
    /// automatic sign-in) is the login sound; later locks and unlocks have their own.
    fn session_sounds(&self) {
        use favor_config::sound::{event, play};
        use std::sync::atomic::{AtomicU8, Ordering};
        // 0 = nothing seen yet, 1 = locked, 2 = desktop shown at least once (unlocked), 3 = locked again.
        static STATE: AtomicU8 = AtomicU8::new(0);
        if !self.builtin_shell.is_enabled() || self.builtin_shell.is_installer_mode() {
            return;
        }
        let locked = self.is_session_locked();
        let prev = STATE.load(Ordering::Relaxed);
        let next = match (prev, locked) {
            (0, true) => 1,
            (0 | 1, false) => {
                play(event::LOGIN);
                2
            }
            (2, true) => {
                play(event::LOCK);
                3
            }
            (3, false) => {
                play(event::UNLOCK);
                2
            }
            (p, _) => p,
        };
        if next != prev {
            STATE.store(next, Ordering::Relaxed);
        }
    }

    /// Sets the wallpaper's view and lock/overview target; true when anything changed.
    fn apply_wallpaper_view(&mut self, now: Duration) -> bool {
        self.session_sounds();
        let view = self.wallpaper_view_now();
        // The lock screen never waits, neither coming nor going.
        if !self.is_session_locked() && !self.background.is_locked_look() && self.background.look_waits() {
            return false;
        }
        // With no view the last one stays, so the fade back to the desktop keeps its look.
        let changed = view.is_some_and(|v| self.background.set_view(v));
        self.background.set_lock_active(view.is_some(), now) || changed
    }

    /// Sync the wallpaper lock/overview target (`1.0` when locked or in overview, `0.0` otherwise).
    pub fn sync_wallpaper_lock_target(&mut self) {
        // Where the wallpaper gives way, the next frame tells whether its look has to wait.
        let touch = self.wm.settings.desktop.tablet_mode;
        if !self.is_session_locked() && !self.background.is_locked_look() && self.background.gives_way(touch) {
            self.mark_dirty();
            return;
        }
        let now: Duration = self.clock.now().into();
        if self.apply_wallpaper_view(now) {
            self.mark_dirty();
        }
    }

    pub fn advance_animations(&mut self, now: Duration) -> bool {
        let output = self.space.outputs().next().cloned();
        match output {
            Some(ref out) => self.advance_animations_for_output(now, out),
            None => {
                self.apply_wallpaper_view(now);
                let wm = self.wm.advance_animations(now);
                let shell = self.shell_tick_animations_at(now);
                let bg = self
                    .background
                    .advance(now, 60_000, !self.is_gpu_backend() || self.idle.is_screen_off());
                let (theme_prog, pending_theme) = self
                    .theme_transition
                    .advance(now, self.wm.animations_enabled());
                if let Some((dark, save_settings)) = pending_theme {
                    self.apply_theme_dark_now(dark, save_settings, false);
                }
                let (rot_prog, pending_rot) = self
                    .rotation_transition
                    .advance(now, self.wm.animations_enabled());
                if let Some((out_name, to_tr)) = pending_rot {
                    if self
                        .apply_output_action(&out_name, &crate::display::OutputAction::Transform(to_tr))
                        .is_ok()
                    {
                        self.relayout_outputs();
                    }
                }
                wm || shell || bg || theme_prog || rot_prog
            }
        }
    }

    /// The graphics chip is not to wait for its governor, but for a battery that has to last.
    pub(crate) fn something_moves(&self) {
        if self.wm.settings.power.profile != favor_config::PowerProfile::PowerSaver {
            self.gpu_clock.moves();
        }
    }

    pub fn advance_animations_for_output(&mut self, now: Duration, output: &Output) -> bool {
        self.tick_tablet_mode(now);
        self.tick_tablet_nav(now);
        self.tick_tablet_split(now);
        self.tick_finger(now);
        self.tick_tour(now);
        self.tick_one_hand(now);
        self.tick_osk(now);
        self.tick_turn();
        // The wallpaper's own changes are no reason for it to stand still.
        let moves = self.finger.is_down() || self.moving().any(|(what, moves)| moves && what != "background");
        let touch = self.wm.settings.desktop.tablet_mode;
        self.background.set_rest(moves, self.builtin_shell.is_overview_open(), touch);
        if moves || self.background.is_comparing() {
            self.something_moves();
        }
        self.apply_wallpaper_view(now);
        let wm = self.wm.advance_animations(now);
        let shell = self.shell_tick_animations_at(now);
        let motion = self.has_active_animations();
        self.builtin_shell.calm = !self.finger.is_down() && !motion;
        let refresh_mhz = output
            .current_mode()
            .map(|mode| mode.refresh.max(0) as u32)
            .unwrap_or(60_000);
        // The wallpaper's time is shared by all monitors: it stops only when a fullscreen or
        // maximized window covers every one of them (a covered monitor just stops drawing it).
        let _ = output;
        let live_paused = !self.is_gpu_backend()
            || self.idle.is_screen_off()
            || self.space.outputs().all(|o| self.is_output_background_occluded(o));
        let bg = self.background.advance(now, refresh_mhz, live_paused);
        let (theme_prog, pending_theme) = self
            .theme_transition
            .advance(now, self.wm.animations_enabled());
        if let Some((dark, save_settings)) = pending_theme {
            self.apply_theme_dark_now(dark, save_settings, false);
        }
        let (rot_prog, pending_rot) = self
            .rotation_transition
            .advance(now, self.wm.animations_enabled());
        if let Some((out_name, to_tr)) = pending_rot {
            if self
                .apply_output_action(&out_name, &crate::display::OutputAction::Transform(to_tr))
                .is_ok()
            {
                self.relayout_outputs();
            }
        }
        wm || shell || bg || theme_prog || rot_prog
    }

    /// Schedule a debounced (100 ms) one-shot config reload after an inotify event on `system/`.
    pub fn schedule_config_reload(&mut self) {
        if let Some(old_token) = self.config_reload_timer.take() {
            self.handle.remove(old_token);
        }
        let timer = Timer::from_duration(CONFIG_RELOAD_DEBOUNCE);
        match self.handle.insert_source(timer, |_, _, data| {
            data.config_reload_timer = None;
            data.poll_config_changes();
            TimeoutAction::Drop
        }) {
            Ok(token) => {
                self.config_reload_timer = Some(token);
            }
            Err(err) => {
                warn!("Failed to schedule config reload debounce timer: {err}");
                self.poll_config_changes();
            }
        }
    }

    /// Poll `favor.toml`, `input.conf`, `shortcuts.conf`, and `favor-remote.toml` for changes
    /// and apply them live.
    pub fn poll_config_changes(&mut self) -> bool {
        self.reload_remote_config();
        let changes = self.wm.reload_config_if_changed();
        self.light_refresh();
        if self.wm.settings.session.screen_off_min != self.idle.screen_off_minutes() {
            let handle = self.handle.clone();
            self.idle
                .set_screen_off_minutes(self.wm.settings.session.screen_off_min, &handle);
        }
        let sleep_min = self.idle_sleep_minutes();
        if sleep_min != self.idle.suspend_minutes() {
            let handle = self.handle.clone();
            self.idle.arm_suspend_timer(&handle, sleep_min);
        }
        if self.wm.settings.session.lock_after_min != self.idle.lock_after_minutes() {
            let handle = self.handle.clone();
            let locked = self.is_session_locked();
            self.idle
                .set_lock_after_minutes(self.wm.settings.session.lock_after_min, &handle, locked);
        }
        if changes.accessibility && self.wm.settings.accessibility.screen_reader != self.reader_on {
            self.reader_on = self.wm.settings.accessibility.screen_reader;
            let lang = self.wm.settings.locale.language.clone();
            let msg = match (self.reader_on, lang.as_str()) {
                (true, "uk") => "Екранний диктор увімкнено",
                (true, "en") => "Screen reader on",
                (true, _) => "Экранный диктор включён",
                (false, _) => "",
            };
            if self.reader_on {
                crate::speech::speak(msg, &lang);
            } else {
                crate::speech::stop();
            }
        }
        if changes.tablet {
            // Settings win over what the tablet's own buttons switched before.
            self.tablet_rt.output_override.clear();
            self.tablet_rt.relative_override.clear();
            self.tablet_rt.relative_last.clear();
        }
        if changes.network {
            apply_proxy_env(&self.wm.settings.network);
        }
        if changes.accessibility || !self.osk.synced {
            self.osk.synced = true;
            self.sync_screen_keyboard();
        }
        if changes.pointer {
            let pointer_cfg = self.wm.settings.pointer.clone();
            self.backend_data.apply_pointer_config(&pointer_cfg);
            self.sync_middle_paste();
        }
        if changes.input_config {
            self.reload_xkb_keymap();
        }
        if changes.keyboard {
            if let Some(keyboard) = self.seat.get_keyboard() {
                let delay = self.wm.settings.keyboard.repeat_delay.clamp(100, 2000);
                let rate = self.wm.settings.keyboard.repeat_rate.clamp(1, 100);
                keyboard.change_repeat_info(rate, delay);
            }
        }
        if changes.display && self.display_state.trial.is_none() {
            self.apply_display_config_from_settings();
            self.follow_orientation();
        }
        self.sync_auto_light();
        self.always_on_settings_changed();
        let defer_theme = if let Some(new_dark) = changes.theme_dark_changed {
            if self.can_animate_theme_reveal() {
                // Keep the previous `appearance.dark` active until `render_surface` captures
                // the old-theme GPU snapshot, then apply `new_dark` with the updated settings.
                self.wm.settings.appearance.dark = !new_dark;
                let center = crate::theme_transition::take_next_reveal_center().unwrap_or(SUN_REVEAL_CENTER);
                self.request_theme_transition(new_dark, center, false);
                true
            } else {
                let _ = self.theme_transition.cancel();
                false
            }
        } else {
            if !self.wm.animations_enabled() {
                if let Some((dark, save_settings)) = self.theme_transition.cancel() {
                    self.apply_theme_dark_now(dark, save_settings, false);
                }
            }
            false
        };
        if !defer_theme {
            if changes.visual {
                let appearance = self.wm.settings.appearance.clone();
                let now: Duration = self.clock.now().into();
                self.background.apply_appearance(&appearance, now);
            }
            if changes.shell || changes.visual {
                self.on_shell_settings_changed();
            }
        }
        if changes.visual || changes.display || changes.shell || defer_theme {
            self.mark_dirty();
            true
        } else {
            false
        }
    }

    /// Return `(active_layout_index, short_name)` for status/events.
    pub fn current_layout_info(&self) -> (u32, String) {
        let idx = self.active_layout_index;
        let short = self
            .wm
            .input_config
            .layouts
            .get(idx as usize)
            .cloned()
            .unwrap_or_else(|| {
                self.wm
                    .input_config
                    .layouts
                    .first()
                    .cloned()
                    .unwrap_or_else(|| "us".to_string())
            });
        (idx, short)
    }

    /// Read effective layout from XKB state, updating `active_layout_index` and broadcasting
    /// a `layout <idx> <short-name>` event if it changed.
    pub fn sync_active_layout_and_broadcast(&mut self) -> bool {
        let Some(keyboard) = self.seat.get_keyboard() else {
            return false;
        };
        let effective = keyboard.with_xkb_state(self, |ctx| {
            ctx.xkb()
                .lock()
                .map(|xkb| xkb.active_layout().0)
                .unwrap_or(0)
        });
        if effective != self.active_layout_index {
            // XKB's own shortcut (`grp:...`) moved one layout on: walk the recent order instead.
            if self.wm.input_config.layouts.len() > 2 {
                self.layout_shortcut_step();
                return true;
            }
            self.active_layout_index = effective;
            self.note_layout_used();
            let (idx, short) = self.current_layout_info();
            ipc::broadcast_event(self, &format!("layout {idx} {short}"));
            self.sync_shell_wm_state();
            self.show_layout_osd();
            true
        } else {
            false
        }
    }

    /// Layouts from the last used, every configured one once.
    fn layout_order(&self) -> Vec<u32> {
        let n = self.wm.input_config.layouts.len().max(1) as u32;
        layout_recent_order(&self.layout_mru, self.active_layout_index, n)
    }

    fn note_layout_used(&mut self) {
        if self.layout_walk.is_none() {
            self.layout_mru = self.layout_order();
        }
    }

    /// One press of the layout shortcut, like GNOME: the first goes to the layout used before,
    /// more presses while its keys are held go on through the older ones.
    pub fn layout_shortcut_step(&mut self) -> (u32, String) {
        let (order, step) = self.layout_walk.take().unwrap_or_else(|| (self.layout_order(), 0));
        let step = step + 1;
        let target = order[step % order.len()];
        self.layout_walk = Some((order, step));
        if self.switch_layout_index(target).is_err() {
            self.layout_walk = None;
        }
        self.current_layout_info()
    }

    /// The keys of the shortcut were let go: the layout reached is now the last used.
    pub fn layout_shortcut_released(&mut self) {
        if self.layout_walk.take().is_some() {
            self.layout_mru = self.layout_order();
        }
    }

    /// Cycle forward to the next configured keyboard layout and notify IPC subscribers.
    pub fn switch_layout_next(&mut self) -> (u32, String) {
        let Some(keyboard) = self.seat.get_keyboard() else {
            return self.current_layout_info();
        };
        let new_idx = keyboard.with_xkb_state(self, |mut ctx| {
            ctx.cycle_next_layout();
            ctx.xkb()
                .lock()
                .map(|xkb| xkb.active_layout().0)
                .unwrap_or(0)
        });
        if new_idx != self.active_layout_index {
            self.active_layout_index = new_idx;
            self.note_layout_used();
            let (idx, short) = self.current_layout_info();
            ipc::broadcast_event(self, &format!("layout {idx} {short}"));
            self.sync_shell_wm_state();
            self.show_layout_osd();
        }
        self.current_layout_info()
    }

    /// Switch directly to 0-based layout `target` and notify IPC subscribers.
    pub fn switch_layout_index(&mut self, target: u32) -> Result<(u32, String), String> {
        let count = self.wm.input_config.layouts.len().max(1) as u32;
        if target >= count {
            return Err(format!("layout index {target} out of range (0..{count})"));
        }
        let Some(keyboard) = self.seat.get_keyboard() else {
            return Err("no keyboard initialized".to_string());
        };
        let new_idx = keyboard.with_xkb_state(self, |mut ctx| {
            ctx.set_layout(smithay::input::keyboard::Layout(target));
            ctx.xkb()
                .lock()
                .map(|xkb| xkb.active_layout().0)
                .unwrap_or(target)
        });
        // XKB knows the layout already; anything it was cycling to is replaced.
        self.active_layout_index = u32::MAX;
        if new_idx != self.active_layout_index {
            self.active_layout_index = new_idx;
            self.note_layout_used();
            let (idx, short) = self.current_layout_info();
            ipc::broadcast_event(self, &format!("layout {idx} {short}"));
            self.sync_shell_wm_state();
            self.show_layout_osd();
        }
        Ok(self.current_layout_info())
    }

    /// Recompile and apply the XKB keymap from `self.wm.input_config` live.
    pub fn reload_xkb_keymap(&mut self) {
        let Some(keyboard) = self.seat.get_keyboard() else {
            return;
        };
        let prev_num_lock = keyboard.modifier_state().num_lock;
        let prev_idx = self.active_layout_index;
        let layout_count = self.wm.input_config.layouts.len().max(1) as u32;
        let target_idx = if prev_idx < layout_count { prev_idx } else { 0 };

        let layout_str = self.wm.input_config.layouts.join(",");
        let variant_str = self.wm.input_config.variants.join(",");
        let options_str = self.wm.input_config.xkb_options();
        let xkb_cfg = XkbConfig {
            rules: "evdev",
            model: "",
            layout: &layout_str,
            variant: &variant_str,
            options: (!options_str.is_empty()).then_some(options_str),
        };
        if let Err(err) = keyboard.set_xkb_config(self, xkb_cfg) {
            warn!(?err, layouts = %layout_str, "Failed to reload XKB keymap");
            return;
        }
        if prev_num_lock {
            let mut mods = keyboard.modifier_state();
            mods.num_lock = true;
            keyboard.set_modifier_state(mods);
            self.backend_data.update_led_state(keyboard.led_state());
        }
        keyboard.with_xkb_state(self, |mut ctx| {
            ctx.set_layout(smithay::input::keyboard::Layout(target_idx));
        });
        self.active_layout_index = target_idx;
        let (idx, short) = self.current_layout_info();
        info!(idx, layout = %short, layouts = %layout_str, "Reloaded XKB keymap");
        ipc::broadcast_event(self, &format!("layout {idx} {short}"));
        self.sync_shell_wm_state();
    }

    /// Push the current fractional scale of `output` to every Wayland surface on that output.
    pub fn notify_fractional_scale_for_output(&self, output: &Output) {
        let frac = output.current_scale().fractional_scale();
        self.space.elements().for_each(|window| {
            if self.space.outputs_for_element(window).contains(output) {
                window.with_surfaces(|_, states| {
                    with_fractional_scale(states, |fs| fs.set_preferred_scale(frac));
                });
            }
        });
        let map = smithay::desktop::layer_map_for_output(output);
        for layer_surface in map.layers() {
            layer_surface.with_surfaces(|_, states| {
                with_fractional_scale(states, |fs| fs.set_preferred_scale(frac));
            });
        }
        drop(map);
        if let Some(lock_surface) = self.session_lock.surface_for_output(output) {
            with_surfaces_surface_tree(lock_surface.wl_surface(), |_, states| {
                with_fractional_scale(states, |fs| fs.set_preferred_scale(frac));
            });
        }
    }

    /// Recompute logical positions for all enabled outputs, map them in `space`,
    /// arrange layer-shell surfaces, and re-fit maximized/snapped windows.
    pub fn relayout_outputs(&mut self) {
        self.display_state.mirror = self.wm.settings.display.screens == "mirror";
        let going_home = self.wm_going_home();
        let positions = self.display_state.recompute_positions();
        let outputs: Vec<Output> = self.space.outputs().cloned().collect();
        for (name, pos) in positions {
            if let Some(output) = outputs.iter().find(|o| o.name() == name) {
                output.change_current_state(None, None, None, Some(pos));
                self.space.map_output(output, pos);
                smithay::desktop::layer_map_for_output(output).arrange();
                self.session_lock.reconfigure_output(output);
                self.notify_fractional_scale_for_output(output);
                self.sync_shell_output_geometry(output);
                self.wm_relayout_for_work_area_change(output);
            }
        }
        self.wm_return_to_screens(going_home);
        self.builtin_shell.set_mirror_outputs(self.display_state.mirror_names());
        self.refresh_desktop_screens();
        self.sync_remote_output_size();
        self.mark_dirty();
    }

    /// Several monitors: one wide desktop (`mirror = false`) or the same picture on all.
    /// Mirroring gives every monitor the largest resolution they all have and the main
    /// monitor's scale; extending again brings back the resolutions they had.
    pub fn set_screens_mirror(&mut self, mirror: bool) {
        let mode = if mirror { "mirror" } else { "extend" };
        if self.display_state.mirror == mirror && self.wm.settings.display.screens == mode {
            return;
        }
        if self.wm.settings.display.screens != mode {
            self.wm.settings.display.screens = mode.into();
        }
        self.display_state.mirror = mirror;
        if mirror {
            if let Some((w, h)) = self.display_state.common_mode() {
                let main_scale = self
                    .display_state
                    .outputs
                    .iter()
                    .find(|o| o.enabled && o.primary)
                    .map(|o| o.scale);
                let outs: Vec<_> = self.display_state.outputs.iter().filter(|o| o.enabled).cloned().collect();
                for o in outs {
                    if let Some(cur) = o.current.filter(|c| c.width != w || c.height != h) {
                        self.display_state.premirror.retain(|(n, _)| *n != o.name);
                        self.display_state.premirror.push((o.name.clone(), (cur.width, cur.height, cur.refresh_mhz)));
                        let rate = o
                            .modes
                            .iter()
                            .filter(|m| m.width == w && m.height == h)
                            .map(|m| m.refresh_mhz)
                            .max();
                        let _ = self.apply_output_action(
                            &o.name,
                            &OutputAction::Mode { width: w, height: h, refresh_mhz: rate },
                        );
                    }
                    if let Some(sc) = main_scale.filter(|sc| (o.scale - sc).abs() > 1e-4) {
                        let _ = self.apply_output_action(&o.name, &OutputAction::Scale(sc));
                    }
                }
            }
        } else {
            for (name, (w, h, r)) in std::mem::take(&mut self.display_state.premirror) {
                let _ = self.apply_output_action(
                    &name,
                    &OutputAction::Mode { width: w, height: h, refresh_mhz: Some(r) },
                );
            }
        }
        // Windows on a monitor that becomes a copy move to the main one.
        let main = self.primary_output();
        let old_geos: Vec<Rectangle<i32, Logical>> = self
            .space
            .outputs()
            .filter(|o| Some(*o) != main.as_ref())
            .filter_map(|o| self.space.output_geometry(o))
            .collect();
        // Floating windows keep their places when the copies become screens of their own.
        let floating: Vec<(u64, Point<i32, Logical>)> = self
            .wm
            .windows
            .iter()
            .filter(|w| matches!(w.snap_state, crate::wm::WindowSnapState::Floating))
            .map(|w| (w.id, w.location))
            .collect();
        self.relayout_outputs();
        if let Some(target) = self.primary_output() {
            let main_geo = self.space.output_geometry(&target);
            if mirror {
                for geo in old_geos {
                    if Some(geo) != main_geo {
                        self.wm_relocate_windows_from_output(geo, &target);
                    }
                }
            } else {
                let new_geos: Vec<_> = self
                    .space
                    .outputs()
                    .filter(|o| *o != &target)
                    .filter_map(|o| self.space.output_geometry(o))
                    .collect();
                for geo in new_geos {
                    self.wm_relocate_windows_from_output(geo, &target);
                }
                let active_ws = self.wm.workspaces.active();
                for (id, loc) in floating {
                    let Some(entry) = self.wm.window_by_id_mut(id) else { continue };
                    entry.location = loc;
                    let (window, ws, min) = (entry.window.clone(), entry.workspace, entry.minimized);
                    if ws == active_ws && !min {
                        self.space.map_element(window, loc, false);
                    }
                }
            }
        }
        self.persist_display_config();
    }

    /// Apply an IPC `output <name> ...` command, optionally with a `--try <secs>` rollback timer.
    pub fn apply_output_command(&mut self, cmd: OutputCommand) -> Result<(), String> {
        if self.display_state.get(&cmd.name).is_none() {
            return Err(format!("unknown output: {}", cmd.name));
        }

        // Preserve the original confirmed state when starting or replacing a trial.
        let pre_trial_snapshot = if cmd.try_secs.is_some() {
            if let Some(mut trial) = self.display_state.trial.take() {
                if let Some(token) = trial.timer_token.take() {
                    self.handle.remove(token);
                }
                Some(trial.snapshots)
            } else {
                Some(self.display_state.snapshot())
            }
        } else {
            // Non-trial command cancels any pending trial timer.
            if let Some(mut trial) = self.display_state.trial.take() {
                if let Some(token) = trial.timer_token.take() {
                    self.handle.remove(token);
                }
            }
            None
        };

        let result = self.apply_output_action(&cmd.name, &cmd.action);
        if let Err(err) = result {
            if let Some(snaps) = pre_trial_snapshot {
                // Keep previous trial untouched? Restore snapshot cleanly on failed try.
                let _ = self.restore_display_snapshots(&snaps);
            }
            return Err(err);
        }

        if let Some(secs) = cmd.try_secs {
            let timer = Timer::from_duration(Duration::from_secs(secs));
            let token = self
                .handle
                .insert_source(timer, |_, _, state| {
                    info!("Display trial expired without confirmation, reverting");
                    let _ = state.revert_display_trial();
                    TimeoutAction::Drop
                })
                .ok();
            self.display_state.trial = Some(DisplayTrial {
                snapshots: pre_trial_snapshot.unwrap_or_else(|| self.display_state.snapshot()),
                timer_token: token,
            });
        } else {
            self.persist_display_config();
        }

        Ok(())
    }

    /// Confirm an active `--try` display change and persist it to `favor.toml`.
    pub fn confirm_display_trial(&mut self) -> Result<(), String> {
        let Some(mut trial) = self.display_state.trial.take() else {
            return Ok(());
        };
        if let Some(token) = trial.timer_token.take() {
            self.handle.remove(token);
        }
        self.persist_display_config();
        info!("Confirmed display trial settings and saved favor.toml");
        Ok(())
    }

    /// Revert an active `--try` display change immediately back to the pre-trial snapshot.
    pub fn revert_display_trial(&mut self) -> Result<(), String> {
        let Some(mut trial) = self.display_state.trial.take() else {
            return Ok(());
        };
        if let Some(token) = trial.timer_token.take() {
            self.handle.remove(token);
        }
        self.restore_display_snapshots(&trial.snapshots)?;
        info!("Reverted display trial settings");
        Ok(())
    }

    fn persist_display_config(&mut self) {
        self.wm.settings.display = self
            .display_state
            .merge_into_config(&self.wm.settings.display);
        if let Err(err) = self.wm.save_settings() {
            warn!(%err, "Failed to save display settings to favor.toml");
        }
    }

    fn restore_display_snapshots(&mut self, snapshots: &[OutputSnapshot]) -> Result<(), String> {
        for snap in snapshots {
            let Some(cur_info) = self.display_state.get(&snap.name).cloned() else {
                continue;
            };
            if snap.enabled && !cur_info.enabled {
                let _ = self.apply_output_action(&snap.name, &OutputAction::Enable);
            }
            if snap.enabled {
                if let Some(mode) = snap.current {
                    if cur_info.current != Some(mode) {
                        let _ = self.apply_output_action(
                            &snap.name,
                            &OutputAction::Mode {
                                width: mode.width,
                                height: mode.height,
                                refresh_mhz: Some(mode.refresh_mhz),
                            },
                        );
                    }
                }
                if (cur_info.scale - snap.scale).abs() > 1e-4 {
                    let _ = self.apply_output_action(&snap.name, &OutputAction::Scale(snap.scale));
                }
                if cur_info.transform != snap.transform {
                    let _ = self.apply_output_action(
                        &snap.name,
                        &OutputAction::Transform(snap.transform.clone()),
                    );
                }
                if cur_info.vrr != snap.vrr {
                    let _ = self.apply_output_action(&snap.name, &OutputAction::Vrr(snap.vrr));
                }
            }
            if let Some(out) = self.display_state.get_mut(&snap.name) {
                out.explicit_position = snap.explicit_position;
                out.primary = snap.primary;
            }
            if !snap.enabled && cur_info.enabled {
                let _ = self.apply_output_action(&snap.name, &OutputAction::Disable);
            }
        }
        self.relayout_outputs();
        Ok(())
    }

    pub(crate) fn apply_output_action(&mut self, name: &str, action: &OutputAction) -> Result<(), String> {
        match action {
            OutputAction::Mode {
                width,
                height,
                refresh_mhz,
            } => {
                let info = self
                    .display_state
                    .get(name)
                    .cloned()
                    .ok_or_else(|| format!("unknown output: {name}"))?;
                if !info.enabled {
                    return Err(format!("output {name} is disabled"));
                }
                let target_mode = match_mode(&info.modes, *width, *height, *refresh_mhz).ok_or_else(|| {
                    format!(
                        "mode {}x{}{} not supported on {name}",
                        width,
                        height,
                        refresh_mhz
                            .map(|r| format!("@{:.2}", r as f64 / 1000.0))
                            .unwrap_or_default()
                    )
                })?;

                self.backend_data.apply_output_mode(name, target_mode)?;
                if let Some(slot) = self.display_state.get_mut(name) {
                    slot.current = Some(target_mode);
                }
                self.relayout_outputs();
                Ok(())
            }
            OutputAction::Scale(scale) => {
                let snapped = sanitize_scale(*scale);
                let output = self
                    .space
                    .outputs()
                    .find(|o| o.name() == name)
                    .cloned();
                if let Some(slot) = self.display_state.get_mut(name) {
                    slot.scale = snapped;
                } else {
                    return Err(format!("unknown output: {name}"));
                }
                if let Some(output) = output {
                    output.change_current_state(
                        None,
                        None,
                        Some(smithay::output::Scale::Fractional(snapped)),
                        None,
                    );
                    self.backend_data.reset_buffers(&output);
                }
                self.relayout_outputs();
                Ok(())
            }
            OutputAction::Transform(t_str) => {
                let transform = parse_transform(t_str)
                    .ok_or_else(|| format!("invalid transform: {t_str}"))?;
                let output = self
                    .space
                    .outputs()
                    .find(|o| o.name() == name)
                    .cloned();
                if let Some(slot) = self.display_state.get_mut(name) {
                    slot.transform = t_str.clone();
                } else {
                    return Err(format!("unknown output: {name}"));
                }
                if let Some(output) = output {
                    let hw_transform = self.backend_data.compose_output_transform(transform);
                    output.change_current_state(None, Some(hw_transform), None, None);
                    self.backend_data.reset_buffers(&output);
                }
                self.relayout_outputs();
                Ok(())
            }
            OutputAction::Enable => {
                let info = self
                    .display_state
                    .get(name)
                    .cloned()
                    .ok_or_else(|| format!("unknown output: {name}"))?;
                if info.enabled {
                    return Ok(());
                }
                let maybe_output = self.backend_data.set_output_enabled(name, true)?;
                if let Some(slot) = self.display_state.get_mut(name) {
                    slot.enabled = true;
                }
                if let Some(output) = maybe_output {
                    let scale = smithay::output::Scale::Fractional(sanitize_scale(info.scale));
                    let tr = self.backend_data.compose_output_transform(
                        parse_transform(&info.transform).unwrap_or(smithay::utils::Transform::Normal),
                    );
                    output.change_current_state(None, Some(tr), Some(scale), None);
                    self.space.map_output(&output, (0, 0));
                    self.backend_data.reset_buffers(&output);
                }
                self.relayout_outputs();
                Ok(())
            }
            OutputAction::Disable => {
                let info = self
                    .display_state
                    .get(name)
                    .cloned()
                    .ok_or_else(|| format!("unknown output: {name}"))?;
                if !info.enabled {
                    return Ok(());
                }
                if self.display_state.enabled_count() <= 1 {
                    return Err("cannot disable the last enabled output".to_string());
                }
                let old_output = self.space.outputs().find(|o| o.name() == name).cloned();
                let old_geo = old_output
                    .as_ref()
                    .and_then(|o| self.space.output_geometry(o));

                self.backend_data.set_output_enabled(name, false)?;
                if let Some(output) = &old_output {
                    self.wm_remember_screen(output);
                }
                if let Some(output) = old_output {
                    self.space.unmap_output(&output);
                }
                if let Some(slot) = self.display_state.get_mut(name) {
                    slot.enabled = false;
                    slot.primary = false;
                }
                self.display_state.ensure_single_primary();
                self.relayout_outputs();

                if let Some(old_geo) = old_geo {
                    if let Some(target) = self.primary_output() {
                        self.wm_relocate_windows_from_output(old_geo, &target);
                    }
                }
                self.wm_note_shelter();
                Ok(())
            }
            OutputAction::Primary => {
                self.display_state.set_primary(name)?;
                self.relayout_outputs();
                Ok(())
            }
            OutputAction::Position(x, y) => {
                let Some(slot) = self.display_state.get_mut(name) else {
                    return Err(format!("unknown output: {name}"));
                };
                slot.explicit_position = Some((*x, *y));
                self.relayout_outputs();
                Ok(())
            }
            OutputAction::Vrr(enabled) => {
                let info = self
                    .display_state
                    .get(name)
                    .cloned()
                    .ok_or_else(|| format!("unknown output: {name}"))?;
                if *enabled && !info.vrr_capable {
                    return Err(format!("output {name} does not support VRR"));
                }
                self.backend_data.set_output_vrr(name, *enabled)?;
                if let Some(slot) = self.display_state.get_mut(name) {
                    slot.vrr = *enabled;
                }
                self.mark_dirty();
                Ok(())
            }
        }
    }

    /// Apply changes from `self.wm.settings.display` when `favor.toml` is edited externally.
    pub fn apply_display_config_from_settings(&mut self) {
        let cfg = self.wm.settings.display.clone();
        let names: Vec<(String, String)> = self
            .display_state
            .outputs
            .iter()
            .map(|o| (o.name.clone(), o.make_model()))
            .collect();

        for (name, mm) in names {
            let Some(saved) = find_saved_output_config(&cfg, &name, &mm) else {
                continue;
            };
            let Some(cur) = self.display_state.get(&name).cloned() else {
                continue;
            };

            if saved.enabled != cur.enabled {
                let act = if saved.enabled {
                    OutputAction::Enable
                } else {
                    OutputAction::Disable
                };
                if let Err(err) = self.apply_output_action(&name, &act) {
                    warn!(output = %name, %err, "Failed to apply enabled state from favor.toml");
                }
            }
            if !saved.enabled {
                continue;
            }
            if let Some((w, h, r)) = saved.mode {
                let same = cur
                    .current
                    .is_some_and(|m| m.width == w && m.height == h && m.refresh_mhz.abs_diff(r) <= 1000);
                if !same {
                    if let Err(err) = self.apply_output_action(
                        &name,
                        &OutputAction::Mode {
                            width: w,
                            height: h,
                            refresh_mhz: Some(r),
                        },
                    ) {
                        warn!(output = %name, %err, "Failed to apply mode from favor.toml");
                    }
                }
            }
            let target_scale = sanitize_scale(saved.scale);
            if (cur.scale - target_scale).abs() > 1e-4 {
                let _ = self.apply_output_action(&name, &OutputAction::Scale(target_scale));
            }
            if !saved.transform.is_empty() && cur.transform != saved.transform {
                let _ = self.apply_output_action(&name, &OutputAction::Transform(saved.transform.clone()));
            }
            if cur.explicit_position != saved.position {
                if let Some(slot) = self.display_state.get_mut(&name) {
                    slot.explicit_position = saved.position;
                }
            }
            if cur.vrr != saved.vrr && (!saved.vrr || cur.vrr_capable) {
                let _ = self.apply_output_action(&name, &OutputAction::Vrr(saved.vrr));
            }
            if saved.primary && !cur.primary {
                let _ = self.display_state.set_primary(&name);
            }
        }
        let mirror = cfg.screens == "mirror";
        if mirror != self.display_state.mirror {
            self.set_screens_mirror(mirror);
        }
        self.relayout_outputs();
    }

    /// Return the primary enabled `Output` (or the first mapped output as fallback).
    pub fn primary_output(&self) -> Option<Output> {
        if let Some(name) = self.display_state.primary_name() {
            if let Some(out) = self.space.outputs().find(|o| o.name() == name) {
                return Some(out.clone());
            }
        }
        self.space.outputs().next().cloned()
    }

    /// Places raw PNG bytes into the Wayland clipboard (`wl_data_device`) as `image/png`.
    pub fn copy_png_bytes_to_clipboard(&mut self, bytes: Vec<u8>) {
        if bytes.is_empty() {
            return;
        }
        let payload = CompositorClipboard {
            png: Some(Arc::new(bytes)),
            ..Default::default()
        };
        self.own_clipboard(vec!["image/png".to_string(), "image/bmp".to_string()], payload);
    }

    /// The compositor owns the clipboard: Wayland and X11 (Windows programs too) are told of it.
    fn own_clipboard(&mut self, mimes: Vec<String>, payload: CompositorClipboard) {
        set_data_device_selection(&self.display_handle, &self.seat, mimes.clone(), payload);
        if let Some(xwm) = self.xwm.as_mut() {
            if let Err(err) = xwm.new_selection(SelectionTarget::Clipboard, Some(mimes.clone())) {
                warn!(?err, "Failed to offer the selection to X11 clients");
            }
        }
        self.builtin_shell.set_clipboard_mimes(mimes);
        self.sync_middle_paste();
        let _ = self.display_handle.flush_clients();
    }

    /// Offers `text` as the clipboard selection, owned by the compositor.
    pub fn copy_text_to_clipboard(&mut self, text: String) {
        let payload = CompositorClipboard { text: Some(Arc::new(text)), ..Default::default() };
        self.own_clipboard(TEXT_MIMES.iter().map(|s| s.to_string()).collect(), payload);
    }

    /// Files copied or cut in Files, owned by the compositor so every MIME type a program may
    /// ask for is there (`wl-copy` can offer only one).
    pub fn copy_files_to_clipboard(&mut self, cut: bool, uris: Vec<String>) {
        self.clip_files_copied(&uris);
        let payload = CompositorClipboard {
            files: Some(Arc::new(FileClipboard { cut, uris })),
            ..Default::default()
        };
        self.own_clipboard(FILE_MIMES.iter().map(|s| s.to_string()).collect(), payload);
    }

    /// Files dragged out of the Files window: the compositor takes over the pointer grab and
    /// drags them as files (`text/uri-list` and the rest) to any program — a Slint window cannot
    /// start a Wayland drag itself. Needs the button still held (the client's click grab).
    pub fn start_file_drag(&mut self, uris: Vec<String>) -> Result<(), String> {
        let from = self.pointer.current_location();
        self.drag_files(uris)?;
        let files = self.server_dnd_files.clone();
        self.builtin_shell.drag_ghost_pos = from;
        self.builtin_shell.show_drag_ghost(files.iter().flat_map(|f| &f.uris).filter_map(|u| favor_fileops::xbel::file_uri_to_path(u)).collect());
        Ok(())
    }

    /// [`Self::start_file_drag`] asked by process `pid` without rights: only while the button is
    /// pressed in a window of its own.
    pub fn start_file_drag_of(&mut self, pid: i32, uris: Vec<String>) -> Result<(), String> {
        use smithay::reexports::wayland_server::Resource;
        if uris.is_empty() {
            return Err("no files".into());
        }
        let pressed = self.pointer.grab_start_data().and_then(|g| g.focus).and_then(|(on, _)| match on {
            PointerFocusTarget::WlSurface(s) => s.client()?.get_credentials(&self.display_handle).ok(),
            _ => None,
        });
        if pressed.map(|c| c.pid) != Some(pid) {
            return Err("the button is not pressed in its window".into());
        }
        self.start_file_drag(uris)?;
        self.server_dnd_foreign = true;
        Ok(())
    }

    /// [`Self::start_file_drag`] without a picture beside the pointer: the icons of the desktop
    /// are seen themselves.
    pub fn drag_files(&mut self, uris: Vec<String>) -> Result<(), String> {
        use smithay::input::pointer::GrabStartData;
        use smithay::wayland::selection::data_device::{start_dnd, SourceMetadata};
        use smithay::reexports::wayland_server::protocol::wl_data_device_manager::DndAction;
        let pointer = self.pointer.clone();
        let start = pointer.grab_start_data().ok_or_else(|| "no button held".to_string())?;
        let start = GrabStartData { focus: None, button: start.button, location: start.location };
        self.server_dnd_files = Some(Arc::new(FileClipboard { cut: false, uris }));
        self.server_dnd_foreign = false;
        let serial = smithay::utils::SERIAL_COUNTER.next_serial();
        let dh = self.display_handle.clone();
        let seat = self.seat.clone();
        start_dnd(
            &dh,
            &seat,
            self,
            serial,
            Some(start),
            None,
            // Like Nautilus: the receiver picks copy or move (it does the moving itself).
            SourceMetadata {
                mime_types: FILE_MIMES.iter().chain(&[OUR_FILES]).map(|s| s.to_string()).collect(),
                dnd_action: DndAction::Copy | DndAction::Move,
            },
        );
        self.mark_dirty();
        Ok(())
    }

    /// Files a program drags are let go where no window is: they are copied onto the desktop.
    /// Asked before the program hears how its drag ended, so that it still sends them.
    fn take_files_of_program(&mut self, source: &WlDataSource) -> bool {
        use smithay::wayland::selection::data_device::with_source_metadata;
        let at = self.client_drag_at;
        let files = with_source_metadata(source, |m| m.mime_types.iter().any(|t| t == "text/uri-list")).unwrap_or(false);
        if !files || !self.builtin_shell.is_enabled() || self.wm_window_under(at).is_some() {
            return false;
        }
        let Ok((read, write)) = std::io::pipe() else { return false };
        let (tx, rx) = smithay::reexports::calloop::channel::channel::<Vec<PathBuf>>();
        let heard = self.handle.insert_source(rx, move |event, _, state| {
            if let smithay::reexports::calloop::channel::Event::Msg(paths) = event {
                state.drop_paths_on_desktop(paths, favor_fileops::clipboard::DragAction::Copy, at);
            }
        });
        if heard.is_err() {
            return false;
        }
        source.send("text/uri-list".into(), std::os::fd::AsFd::as_fd(&write));
        // Our copy of the writing end closes once the program has been sent its own.
        self.handle.insert_idle(move |state| {
            let _ = state.display_handle.flush_clients();
            drop(write);
        });
        std::thread::Builder::new()
            .name("favor-drop-read".into())
            .spawn(move || {
                let mut text = Vec::new();
                let _ = std::io::Read::read_to_end(&mut std::io::Read::take(read, 8 << 20), &mut text);
                let paths = favor_fileops::clipboard::parse_uri_list(&String::from_utf8_lossy(&text));
                if !paths.is_empty() {
                    let _ = tx.send(paths);
                }
            })
            .is_ok()
    }

    /// Clipboard panel: makes history entry `id` the clipboard and pastes it into the focused
    /// window once the panel has closed.
    pub fn paste_clip_entry(&mut self, id: u64) -> Result<(), String> {
        let (kind, bytes) = self.clip_history.lock().ok().and_then(|h| h.content(id)).ok_or("no such entry")?;
        match kind {
            crate::clip_history::Kind::Text => self.copy_text_to_clipboard(String::from_utf8_lossy(&bytes).into_owned()),
            crate::clip_history::Kind::Image => self.copy_png_bytes_to_clipboard(bytes),
        }
        self.schedule_paste();
        Ok(())
    }

    /// Emoji/symbol panel: types `text` through the clipboard.
    pub fn paste_text(&mut self, text: String) {
        self.copy_text_to_clipboard(text);
        self.schedule_paste();
    }

    /// Presses Ctrl+V (Ctrl+Shift+V in terminals) in the focused window shortly after the
    /// panel closed and focus went back.
    fn schedule_paste(&mut self) {
        let timer = Timer::from_duration(Duration::from_millis(220));
        let _ = self.handle.insert_source(timer, |_, _, data| {
            let terminal = data
                .wm
                .active_window_id
                .and_then(|id| data.wm.window_by_id(id))
                .map(|w| w.window.app_id_and_title().0)
                .is_some_and(|a| ["favor-terminal", "org.wezfurlong.wezterm", "foot", "kitty", "Alacritty", "org.gnome.Console"].iter().any(|t| a.contains(t)));
            // evdev: Ctrl 29, Shift 42, V 47.
            let mods: &[u32] = if terminal { &[29, 42] } else { &[29] };
            data.inject_chord(47, mods);
            TimeoutAction::Drop
        });
    }

    /// Reads a PNG file from disk and copies it to the Wayland clipboard as `image/png`.
    pub fn copy_png_file_to_clipboard(&mut self, path: &Path) {
        match fs::read(path) {
            Ok(bytes) => self.copy_png_bytes_to_clipboard(bytes),
            Err(err) => warn!(path = %path.display(), %err, "Failed to read PNG for clipboard copy"),
        }
    }

    /// Queue a full-screen screenshot saved to the localized screenshots directory.
    pub fn trigger_screenshot_full(&mut self) {
        let output_names: Vec<String> = self.space.outputs().map(|o| o.name()).collect();
        let path = crate::screenshot::default_screenshot_path(&self.wm.settings.locale.language);
        let include_pointer = self.wm.settings.screenshot.show_pointer;
        match self
            .screenshots
            .enqueue_user(path.clone(), &output_names, None, None, include_pointer, None)
        {
            Ok(()) => {
                info!(path = %path.display(), include_pointer, "Queued full-screen screenshot");
                self.mark_dirty();
            }
            Err(err) => warn!(%err, "Failed to queue full-screen screenshot"),
        }
    }

    /// Queue a full screenshot of a single named output.
    pub fn trigger_screenshot_output(&mut self, output_name: &str, include_pointer: bool) {
        let path = crate::screenshot::default_screenshot_path(&self.wm.settings.locale.language);
        match self.screenshots.enqueue_user(
            path.clone(),
            &[output_name.to_string()],
            None,
            None,
            include_pointer,
            None,
        ) {
            Ok(()) => {
                info!(path = %path.display(), output = output_name, include_pointer, "Queued output screenshot");
                self.mark_dirty();
            }
            Err(err) => warn!(%err, "Failed to queue output screenshot"),
        }
    }

    /// Queue a standalone screenshot of `window_id` with rounded corners & shadow on a transparent
    /// background, saved to the localized screenshots directory.
    pub fn trigger_screenshot_window(&mut self, window_id: u64) {
        self.screenshot_window_from(window_id, None);
    }

    /// `from`: where the person sees the window, if not in its own place.
    pub(crate) fn screenshot_window_from(&mut self, window_id: u64, from: Option<Rectangle<i32, Logical>>) {
        let Some(win) = self.wm.window_by_id(window_id) else {
            self.trigger_screenshot_full();
            return;
        };
        let loc = self
            .space
            .element_location(&win.window)
            .unwrap_or(win.location);
        let size = win.window.geometry().size;
        if size.w <= 0 || size.h <= 0 {
            self.trigger_screenshot_full();
            return;
        }
        let Some(output) = self
            .wm_output_of_window(&win.window)
            .or_else(|| self.space.outputs().next().cloned())
        else {
            return;
        };
        let Some(out_geo) = self.space.output_geometry(&output) else {
            return;
        };
        let rel_rect = Rectangle::new(Point::from((loc.x - out_geo.loc.x, loc.y - out_geo.loc.y)), size);
        let path = crate::screenshot::default_screenshot_path(&self.wm.settings.locale.language);
        match self.screenshots.enqueue_user(
            path.clone(),
            &[output.name()],
            None,
            Some(window_id),
            false,
            Some(from.unwrap_or(rel_rect)),
        ) {
            Ok(()) => {
                info!(path = %path.display(), window_id, "Queued standalone window screenshot");
                self.mark_dirty();
            }
            Err(err) => warn!(%err, "Failed to queue window screenshot"),
        }
    }

    /// Queue a screenshot of the currently active window (with shadow & rounded corners on
    /// transparent background), falling back to full-screen when no window is focused.
    pub fn trigger_screenshot_active_window(&mut self) {
        if let Some(active_id) = self.wm.active_window_id {
            self.trigger_screenshot_window(active_id);
        } else {
            self.trigger_screenshot_full();
        }
    }

    /// Queue a screenshot cropped to an output-local logical rectangle on `output_name`.
    pub fn trigger_screenshot_region_on_output(
        &mut self,
        output_name: &str,
        local_rect: Rectangle<i32, Logical>,
        include_pointer: bool,
    ) {
        if local_rect.size.w < 2 || local_rect.size.h < 2 {
            return;
        }
        let path = crate::screenshot::default_screenshot_path(&self.wm.settings.locale.language);
        match self.screenshots.enqueue_user(
            path.clone(),
            &[output_name.to_string()],
            Some(local_rect),
            None,
            include_pointer,
            Some(local_rect),
        ) {
            Ok(()) => {
                info!(
                    path = %path.display(),
                    output = output_name,
                    ?local_rect,
                    include_pointer,
                    "Queued region screenshot"
                );
                self.mark_dirty();
            }
            Err(err) => warn!(%err, "Failed to queue region screenshot"),
        }
    }

    /// Queue a screenshot cropped to an arbitrary logical rectangle in compositor space.
    pub fn trigger_screenshot_region(&mut self, region: Rectangle<i32, Logical>) {
        if region.size.w < 2 || region.size.h < 2 {
            return;
        }
        let center = Point::from((
            region.loc.x + region.size.w / 2,
            region.loc.y + region.size.h / 2,
        ));
        let Some(output) = self
            .space
            .outputs()
            .find(|o| self.space.output_geometry(o).is_some_and(|g| g.contains(center)))
            .or_else(|| self.space.outputs().next())
            .cloned()
        else {
            return;
        };
        let Some(out_geo) = self.space.output_geometry(&output) else {
            return;
        };
        let rel_rect = Rectangle::new(
            Point::from((region.loc.x - out_geo.loc.x, region.loc.y - out_geo.loc.y)),
            region.size,
        );
        let include_pointer = self.wm.settings.screenshot.show_pointer;
        self.trigger_screenshot_region_on_output(&output.name(), rel_rect, include_pointer);
    }

    /// Starts a background H.264/MP4 screen recording session targeting an output, region, or window.
    pub fn start_screen_recording(
        &mut self,
        target: RecordTarget,
        include_pointer: bool,
        custom_path: Option<PathBuf>,
    ) -> Result<PathBuf, String> {
        self.start_screen_recording_with(target, include_pointer, custom_path, Default::default())
    }

    pub(crate) fn start_screen_recording_with(
        &mut self,
        target: RecordTarget,
        include_pointer: bool,
        custom_path: Option<PathBuf>,
        sound: crate::screenshot::RecordSound,
    ) -> Result<PathBuf, String> {
        if self.recording.is_active() {
            let _ = self.stop_screen_recording();
        }
        let output_name = target.output_name().to_string();
        let output = self
            .space
            .outputs()
            .find(|o| o.name() == output_name)
            .cloned()
            .ok_or_else(|| format!("unknown output for recording: {output_name}"))?;
        let mode = output
            .current_mode()
            .ok_or_else(|| format!("output {output_name} has no active mode"))?;
        let phys_size = output.current_transform().transform_size(mode.size);
        let phys_w = phys_size.w.max(1) as u32;
        let phys_h = phys_size.h.max(1) as u32;
        let scale = output.current_scale().fractional_scale();

        let (raw_w, raw_h) = match &target {
            RecordTarget::Output { crop: None, .. } => (phys_w, phys_h),
            RecordTarget::Output {
                crop: Some(rect), ..
            } => {
                let (_, _, cw, ch) =
                    crate::screenshot::logical_rect_to_physical_crop(*rect, scale, phys_w, phys_h);
                if cw < 16 || ch < 16 {
                    return Err("recording region is too small".to_string());
                }
                (cw as u32, ch as u32)
            }
            RecordTarget::Window { window_id, .. } => {
                let win = self
                    .wm
                    .window_by_id(*window_id)
                    .ok_or_else(|| format!("window {window_id} not found for recording"))?;
                let sz = win.window.geometry().size;
                if sz.w <= 0 || sz.h <= 0 {
                    return Err("window has empty geometry".to_string());
                }
                let ww = (f64::from(sz.w) * scale).round().max(16.0) as u32;
                let wh = (f64::from(sz.h) * scale).round().max(16.0) as u32;
                (ww, wh)
            }
        };

        let (width, height) = favor_record::align_even_dimensions(raw_w, raw_h);
        let fps = self.wm.settings.screenshot.clamped_record_fps();
        let path = custom_path
            .unwrap_or_else(|| favor_record::default_recording_path(&self.wm.settings.locale.language));
        let mut cfg = favor_record::RecordConfig::new(path.clone(), width, height, fps);
        (cfg.microphone, cfg.device_audio) = (sound.microphone, sound.device);
        let recorder = favor_record::ScreenRecorder::start(cfg)?;

        let started_at = Instant::now();
        self.recording.set_active(ActiveRecording {
            recorder,
            target,
            include_pointer,
            sound,
            fps,
            started_at,
            last_capture: None,
            frame_timer: None,
            elapsed_timer: None,
            force_capture: true,
        });
        info!(path = %path.display(), width, height, fps, include_pointer, "Started screen recording");
        self.sync_recording_shell_ui();
        self.schedule_recording_elapsed_timer();
        self.mark_dirty();
        Ok(path)
    }

    /// Starts full-screen recording on the primary output using current screenshot settings.
    pub fn start_screen_recording_full(&mut self) -> Result<PathBuf, String> {
        let output = self
            .primary_output()
            .ok_or_else(|| "no outputs available for recording".to_string())?;
        let include_pointer = self.wm.settings.screenshot.record_pointer;
        self.start_screen_recording(
            RecordTarget::Output {
                output_name: output.name(),
                crop: None,
            },
            include_pointer,
            None,
        )
    }

    /// Stops an active screen recording, finalizes the MP4 file, clears UI indicators, and posts
    /// a completion (or low-disk/error) notification.
    pub fn stop_screen_recording(&mut self) -> Option<favor_record::RecordingSummary> {
        let mut active = self.recording.take_active()?;
        if let Some(tok) = active.frame_timer.take() {
            self.handle.remove(tok);
        }
        if let Some(tok) = active.elapsed_timer.take() {
            self.handle.remove(tok);
        }
        self.show_touches(false);
        self.selfie_wanted(false);
        self.sync_recording_shell_ui();
        self.mark_dirty();

        match active.recorder.stop() {
            Ok(summary) => {
                info!(
                    path = %summary.path.display(),
                    frames = summary.frames_written,
                    dropped = summary.frames_dropped,
                    duration_ms = summary.duration.as_millis() as u64,
                    reason = ?summary.reason,
                    "Stopped screen recording"
                );
                self.push_recording_finished_notification(&summary);
                Some(summary)
            }
            Err(err) => {
                warn!(%err, "Failed to finalize screen recording");
                self.push_recording_error_notification(&err);
                None
            }
        }
    }

    /// Starts full-screen recording if idle, or stops the active recording.
    pub fn toggle_screen_recording(&mut self) {
        use favor_config::sound::{event, play};
        if self.recording.is_active() {
            play(event::RECORDING_STOP);
            let _ = self.stop_screen_recording();
        } else if let Err(err) = self.start_screen_recording_full() {
            warn!(%err, "Failed to start screen recording");
            self.push_recording_error_notification(&err);
        } else {
            play(event::RECORDING_START);
        }
    }

    /// Arms a one-shot timer to wake the compositor for the next paced screen-recording frame.
    pub fn schedule_recording_frame_timer(&mut self, delay: Duration) {
        let Some(rec) = self.recording.active_mut() else {
            return;
        };
        if rec.frame_timer.is_some() {
            return;
        }
        let timer = Timer::from_duration(delay.max(Duration::from_millis(1)));
        match self.handle.insert_source(timer, |_, _, state| {
            if let Some(active) = state.recording.active_mut() {
                active.frame_timer = None;
                active.force_capture = true;
            }
            state.check_recording_health();
            if state.recording.is_active() {
                state.mark_dirty();
            }
            TimeoutAction::Drop
        }) {
            Ok(tok) => {
                if let Some(active) = self.recording.active_mut() {
                    active.frame_timer = Some(tok);
                }
            }
            Err(err) => warn!(%err, "Failed to arm recording frame timer"),
        }
    }

    /// Arms a 1-second timer to refresh the recording timer badge in TopBar/ControlCenter and
    /// monitor background encoder health (e.g. low disk space stop).
    pub fn schedule_recording_elapsed_timer(&mut self) {
        if let Some(old) = self
            .recording
            .active_mut()
            .and_then(|r| r.elapsed_timer.take())
        {
            self.handle.remove(old);
        }
        if !self.recording.is_active() {
            return;
        }
        let timer = Timer::from_duration(Duration::from_secs(1));
        if let Ok(tok) = self.handle.insert_source(timer, |_, _, state| {
            if let Some(active) = state.recording.active_mut() {
                active.elapsed_timer = None;
            }
            state.check_recording_health();
            if state.recording.is_active() {
                state.sync_recording_shell_ui();
                state.schedule_recording_elapsed_timer();
                state.mark_dirty();
            }
            TimeoutAction::Drop
        }) {
            if let Some(active) = self.recording.active_mut() {
                active.elapsed_timer = Some(tok);
            }
        }
    }

    /// Finalizes the recording immediately if the encoder exited early (low disk space / error)
    /// or if a targeted window closed.
    pub fn check_recording_health(&mut self) {
        let should_stop = if self.recording.has_worker_stopped() {
            true
        } else if let Some(active) = self.recording.active() {
            match &active.target {
                RecordTarget::Window { window_id, .. } => self
                    .wm
                    .window_by_id(*window_id)
                    .is_none_or(|w| !w.window.alive()),
                RecordTarget::Output { .. } => false,
            }
        } else {
            false
        };
        if should_stop {
            let _ = self.stop_screen_recording();
        }
    }

    pub fn track_child(&mut self, child: Child) {
        self.spawned_children.push(child);
    }

    pub fn reap_children(&mut self) {
        self.spawned_children
            .retain_mut(|child| matches!(child.try_wait(), Ok(None)));
    }

    pub fn complete_screenshot_output(
        &mut self,
        output_name: &str,
        results: &[CaptureResult],
    ) {
        let results = self.long_shot_takes(results);
        let (taken, failed): (Vec<_>, Vec<_>) = results.iter().cloned().partition(|(_, r)| r.is_ok());
        if !failed.is_empty() {
            let failed: Vec<SavedShot> = failed.into_iter().map(|(p, r)| (p, r.map(|s| s.picture))).collect();
            self.screenshots_saved(output_name, &failed);
        }
        if taken.is_empty() {
            return;
        }
        // Shown at once; the file of a large screen takes many frames to write.
        let paths: Vec<PathBuf> = taken.iter().map(|(p, _)| p.clone()).collect();
        let now = self.screenshots.asker.is_none();
        for (path, from) in self.screenshots.note_taken(output_name, &paths, now) {
            if now {
                let picture = taken.iter().find(|(p, _)| *p == path).and_then(|(_, s)| s.as_ref().ok()?.picture.clone());
                self.show_taken(path, picture, output_name, from);
            }
        }
        let (tx, rx) = smithay::reexports::calloop::channel::channel::<Vec<SavedShot>>();
        let name = output_name.to_string();
        let _ = self.handle.insert_source(rx, move |event, _, state| {
            if let smithay::reexports::calloop::channel::Event::Msg(saved) = event {
                state.screenshots_saved(&name, &saved);
                state.mark_dirty();
            }
        });
        std::thread::spawn(move || {
            let save = |(path, shot): CaptureResult| {
                let saved = shot.and_then(|s| s.save(&path));
                (path, saved)
            };
            let _ = tx.send(taken.into_iter().map(save).collect());
        });
    }

    /// The person sees that a screenshot was taken.
    fn show_taken(&mut self, path: PathBuf, picture: Option<crate::screenshot::Picture>, output_name: &str, from: Option<Rectangle<i32, Logical>>) {
        favor_config::sound::play(favor_config::sound::event::SCREENSHOT);
        match picture.filter(|_| self.shot_card_wanted()) {
            Some(p) => self.show_shot_card(path, p, output_name, from),
            None => self.trigger_screenshot_flash(output_name, from),
        }
    }

    fn screenshots_saved(&mut self, output_name: &str, results: &[SavedShot]) {
        let completed = self.screenshots.record_output_results(output_name, results);
        for (client_id, response) in completed {
            ipc::send_response(self, client_id, &response);
        }
        let user_done = self.screenshots.take_completed_user_captures();
        let (user_done, for_program) = self.give_pictures_to_program(user_done);
        for cap in for_program.iter().filter(|c| c.result.is_ok()) {
            favor_config::sound::play(favor_config::sound::event::SCREENSHOT);
            self.trigger_screenshot_flash(&cap.output_name, cap.flash_rect);
        }
        for cap in user_done {
            match cap.result {
                Ok(()) => {
                    let card = cap.picture.is_some() && self.shot_card_wanted();
                    if !cap.shown {
                        self.show_taken(cap.path.clone(), cap.picture, &cap.output_name, cap.flash_rect);
                    }
                    if self.wm.settings.screenshot.copy_to_clipboard {
                        self.copy_png_file_to_clipboard(&cap.path);
                    }
                    self.push_screenshot_saved_notification(&cap.path, &cap.output_name, !card);
                }
                Err(err) => {
                    warn!(path = %cap.path.display(), %err, "User screenshot failed");
                    self.push_screenshot_error_notification(&err);
                }
            }
        }
    }

    pub fn handle_output_disconnected(&mut self, output_name: &str) {
        let completed = self.screenshots.remove_output(output_name);
        for (client_id, response) in completed {
            ipc::send_response(self, client_id, &response);
        }
        if self.recording.is_active_for_output(output_name) {
            let _ = self.stop_screen_recording();
        }
        self.screencopy.stop_output_sessions(output_name);
        let now: Duration = self.clock.now().into();
        if let Some((dark, save_settings)) = self.theme_transition.remove_output(output_name, now) {
            let snap = self.theme_transition.is_running();
            self.apply_theme_dark_now(dark, save_settings, snap);
        }
        self.rotation_transition.remove_output(output_name);
    }

    pub fn record_frame(&mut self, render_time: Duration) {
        if self.frame_stats.record_frame(render_time) {
            let timer = Timer::from_duration(Duration::from_secs(10));
            match self.handle.insert_source(timer, |_, _, data| {
                data.frame_stats.flush_window();
                TimeoutAction::Drop
            }) {
                Ok(token) => self.frame_stats.set_timer_token(token),
                Err(err) => warn!("Failed to arm frame stats timer: {err}"),
            }
        }
    }

    pub fn pre_repaint(&mut self, output: &Output, frame_target: impl Into<Time<Monotonic>>) {
        let frame_target = frame_target.into();

        #[allow(clippy::mutable_key_type)]
        let mut clients: HashMap<ClientId, Client> = HashMap::new();
        self.space.elements().for_each(|window| {
            window.with_surfaces(|surface, states| {
                if let Some(mut commit_timer_state) = states
                    .data_map
                    .get::<CommitTimerBarrierStateUserData>()
                    .and_then(|commit_timer| commit_timer.lock().ok())
                {
                    commit_timer_state.signal_until(frame_target);
                    if let Some(client) = surface.client() {
                        clients.insert(client.id(), client);
                    }
                }
            });
        });

        let map = smithay::desktop::layer_map_for_output(output);
        for layer_surface in map.layers() {
            layer_surface.with_surfaces(|surface, states| {
                if let Some(mut commit_timer_state) = states
                    .data_map
                    .get::<CommitTimerBarrierStateUserData>()
                    .and_then(|commit_timer| commit_timer.lock().ok())
                {
                    commit_timer_state.signal_until(frame_target);
                    if let Some(client) = surface.client() {
                        clients.insert(client.id(), client);
                    }
                }
            });
        }
        std::mem::drop(map);

        if let CursorImageStatus::Surface(ref surface) = self.effective_cursor_status() {
            with_surfaces_surface_tree(surface, |surface, states| {
                if let Some(mut commit_timer_state) = states
                    .data_map
                    .get::<CommitTimerBarrierStateUserData>()
                    .and_then(|commit_timer| commit_timer.lock().ok())
                {
                    commit_timer_state.signal_until(frame_target);
                    if let Some(client) = surface.client() {
                        clients.insert(client.id(), client);
                    }
                }
            });
        }

        if let Some(surface) = self.dnd_icon.as_ref().map(|icon| &icon.surface) {
            with_surfaces_surface_tree(surface, |surface, states| {
                if let Some(mut commit_timer_state) = states
                    .data_map
                    .get::<CommitTimerBarrierStateUserData>()
                    .and_then(|commit_timer| commit_timer.lock().ok())
                {
                    commit_timer_state.signal_until(frame_target);
                    if let Some(client) = surface.client() {
                        clients.insert(client.id(), client);
                    }
                }
            });
        }

        if let Some(lock_surface) = self.session_lock.surface_for_output(output) {
            with_surfaces_surface_tree(lock_surface.wl_surface(), |surface, states| {
                if let Some(mut commit_timer_state) = states
                    .data_map
                    .get::<CommitTimerBarrierStateUserData>()
                    .and_then(|commit_timer| commit_timer.lock().ok())
                {
                    commit_timer_state.signal_until(frame_target);
                    if let Some(client) = surface.client() {
                        clients.insert(client.id(), client);
                    }
                }
            });
        }

        let dh = self.display_handle.clone();
        for client in clients.into_values() {
            self.client_compositor_state(&client).blocker_cleared(self, &dh);
        }
    }

    pub fn post_repaint(
        &mut self,
        output: &Output,
        time: impl Into<Duration>,
        dmabuf_feedback: Option<SurfaceDmabufFeedback>,
        render_element_states: &RenderElementStates,
    ) {
        let time = time.into();
        let throttle = Some(Duration::from_secs(1));

        #[allow(clippy::mutable_key_type)]
        let mut clients: HashMap<ClientId, Client> = HashMap::new();

        self.space.elements().for_each(|window| {
            window.with_surfaces(|surface, states| {
                let primary_scanout_output = surface_primary_scanout_output(surface, states);

                if let Some(output) = primary_scanout_output.as_ref() {
                    with_fractional_scale(states, |fraction_scale| {
                        fraction_scale.set_preferred_scale(output.current_scale().fractional_scale());
                    });
                }

                if primary_scanout_output
                    .as_ref()
                    .map(|o| o == output)
                    .unwrap_or(true)
                {
                    let fifo_barrier = states
                        .cached_state
                        .get::<FifoBarrierCachedState>()
                        .current()
                        .barrier
                        .take();

                    if let Some(fifo_barrier) = fifo_barrier {
                        fifo_barrier.signal();
                        if let Some(client) = surface.client() {
                            clients.insert(client.id(), client);
                        }
                    }
                }
            });

            if self.space.outputs_for_element(window).contains(output) {
                window.send_frame(output, time, throttle, surface_primary_scanout_output);
                if let Some(root) = window.0.wl_surface() {
                    crate::protocols::embed::send_frames(&root, output, time, throttle, surface_primary_scanout_output);
                }
                if let Some(dmabuf_feedback) = dmabuf_feedback.as_ref() {
                    window.send_dmabuf_feedback(output, surface_primary_scanout_output, |surface, _| {
                        select_dmabuf_feedback(
                            surface,
                            render_element_states,
                            &dmabuf_feedback.render_feedback,
                            &dmabuf_feedback.scanout_feedback,
                        )
                    });
                }
            }
        });

        let map = smithay::desktop::layer_map_for_output(output);
        for layer_surface in map.layers() {
            layer_surface.with_surfaces(|surface, states| {
                let primary_scanout_output = surface_primary_scanout_output(surface, states);

                if let Some(output) = primary_scanout_output.as_ref() {
                    with_fractional_scale(states, |fraction_scale| {
                        fraction_scale.set_preferred_scale(output.current_scale().fractional_scale());
                    });
                }

                if primary_scanout_output
                    .as_ref()
                    .map(|o| o == output)
                    .unwrap_or(true)
                {
                    let fifo_barrier = states
                        .cached_state
                        .get::<FifoBarrierCachedState>()
                        .current()
                        .barrier
                        .take();

                    if let Some(fifo_barrier) = fifo_barrier {
                        fifo_barrier.signal();
                        if let Some(client) = surface.client() {
                            clients.insert(client.id(), client);
                        }
                    }
                }
            });

            layer_surface.send_frame(output, time, throttle, surface_primary_scanout_output);
            if let Some(dmabuf_feedback) = dmabuf_feedback.as_ref() {
                layer_surface.send_dmabuf_feedback(output, surface_primary_scanout_output, |surface, _| {
                    select_dmabuf_feedback(
                        surface,
                        render_element_states,
                        &dmabuf_feedback.render_feedback,
                        &dmabuf_feedback.scanout_feedback,
                    )
                });
            }
        }
        std::mem::drop(map);

        if let CursorImageStatus::Surface(ref surface) = self.effective_cursor_status() {
            with_surfaces_surface_tree(surface, |surface, states| {
                let primary_scanout_output = surface_primary_scanout_output(surface, states);

                if let Some(output) = primary_scanout_output.as_ref() {
                    with_fractional_scale(states, |fraction_scale| {
                        fraction_scale.set_preferred_scale(output.current_scale().fractional_scale());
                    });
                }

                if primary_scanout_output
                    .as_ref()
                    .map(|o| o == output)
                    .unwrap_or(true)
                {
                    let fifo_barrier = states
                        .cached_state
                        .get::<FifoBarrierCachedState>()
                        .current()
                        .barrier
                        .take();

                    if let Some(fifo_barrier) = fifo_barrier {
                        fifo_barrier.signal();
                        if let Some(client) = surface.client() {
                            clients.insert(client.id(), client);
                        }
                    }
                }
            });
            // Xwayland waits for this before it shows the next pointer shape: without it the first
            // one (an arrow, a resize handle) stayed for good.
            send_frames_surface_tree(surface, output, time, throttle, |s, states| {
                surface_primary_scanout_output(s, states).or_else(|| Some(output.clone()))
            });
        }

        if let Some(surface) = self.dnd_icon.as_ref().map(|icon| &icon.surface) {
            with_surfaces_surface_tree(surface, |surface, states| {
                let primary_scanout_output = surface_primary_scanout_output(surface, states);

                if let Some(output) = primary_scanout_output.as_ref() {
                    with_fractional_scale(states, |fraction_scale| {
                        fraction_scale.set_preferred_scale(output.current_scale().fractional_scale());
                    });
                }

                if primary_scanout_output
                    .as_ref()
                    .map(|o| o == output)
                    .unwrap_or(true)
                {
                    let fifo_barrier = states
                        .cached_state
                        .get::<FifoBarrierCachedState>()
                        .current()
                        .barrier
                        .take();

                    if let Some(fifo_barrier) = fifo_barrier {
                        fifo_barrier.signal();
                        if let Some(client) = surface.client() {
                            clients.insert(client.id(), client);
                        }
                    }
                }
            });
            send_frames_surface_tree(surface, output, time, throttle, |s, states| {
                surface_primary_scanout_output(s, states).or_else(|| Some(output.clone()))
            });
        }

        if let Some(lock_surface) = self.session_lock.surface_for_output(output) {
            let wl = lock_surface.wl_surface();
            with_surfaces_surface_tree(wl, |surface, states| {
                let primary_scanout_output = surface_primary_scanout_output(surface, states);
                if let Some(out) = primary_scanout_output.as_ref() {
                    with_fractional_scale(states, |fraction_scale| {
                        fraction_scale.set_preferred_scale(out.current_scale().fractional_scale());
                    });
                }
                if primary_scanout_output
                    .as_ref()
                    .map(|o| o == output)
                    .unwrap_or(true)
                {
                    let fifo_barrier = states
                        .cached_state
                        .get::<FifoBarrierCachedState>()
                        .current()
                        .barrier
                        .take();
                    if let Some(fifo_barrier) = fifo_barrier {
                        fifo_barrier.signal();
                        if let Some(client) = surface.client() {
                            clients.insert(client.id(), client);
                        }
                    }
                }
            });
            send_frames_surface_tree(wl, output, time, throttle, surface_primary_scanout_output);
        }

        // X11 override-redirect and popup windows (Steam/CEF, Chromium/Electron, Wine, Qt/GTK-X11
        // dropdown menus & tooltips) are not in `self.space`, so drive their wl_surface lifecycle
        // explicitly here — otherwise XWayland/CEF stalls waiting for frame/dmabuf callbacks and
        // renders dropdowns as solid black rectangles.
        let output_geo = self.space.output_geometry(output);
        for xs in &self.wm.x11_overrides {
            let Some(wl) = xs.wl_surface() else { continue };
            let overlaps = output_geo.map_or(true, |og| og.overlaps(xs.geometry()));
            if !overlaps {
                continue;
            }
            output.enter(&wl);
            with_surfaces_surface_tree(&wl, |surface, states| {
                let primary_scanout_output = surface_primary_scanout_output(surface, states);
                if let Some(out) = primary_scanout_output.as_ref() {
                    with_fractional_scale(states, |fraction_scale| {
                        fraction_scale.set_preferred_scale(out.current_scale().fractional_scale());
                    });
                }
                if primary_scanout_output
                    .as_ref()
                    .map(|o| o == output)
                    .unwrap_or(true)
                {
                    let fifo_barrier = states
                        .cached_state
                        .get::<FifoBarrierCachedState>()
                        .current()
                        .barrier
                        .take();
                    if let Some(fifo_barrier) = fifo_barrier {
                        fifo_barrier.signal();
                        if let Some(client) = surface.client() {
                            clients.insert(client.id(), client);
                        }
                    }
                }
            });
            send_frames_surface_tree(&wl, output, time, throttle, |s, states| {
                surface_primary_scanout_output(s, states).or_else(|| Some(output.clone()))
            });
            if let Some(dmabuf_feedback) = dmabuf_feedback.as_ref() {
                send_dmabuf_feedback_surface_tree(
                    &wl,
                    output,
                    |s, states| surface_primary_scanout_output(s, states).or_else(|| Some(output.clone())),
                    |surface, _| {
                        select_dmabuf_feedback(
                            surface,
                            render_element_states,
                            &dmabuf_feedback.render_feedback,
                            &dmabuf_feedback.scanout_feedback,
                        )
                    },
                );
            }
        }

        self.watch_frame_callbacks(FRAME_CALLBACK_WATCH);

        let dh = self.display_handle.clone();
        for client in clients.into_values() {
            self.client_compositor_state(&client).blocker_cleared(self, &dh);
        }
    }

    /// Makes sure no window is left waiting for a frame callback once the screen stops changing.
    ///
    /// `post_repaint` throttles windows that were not on screen in the frame just drawn (a window
    /// being mapped, an occluded one). With nothing else to draw there is no later repaint to
    /// answer them, and XWayland then holds back the next buffer: the window stays at its first,
    /// usually black, frame. Answer them from a timer instead, without redrawing.
    fn watch_frame_callbacks(&mut self, delay: Duration) {
        if self.frame_callback_watch || !self.any_frame_callback_waiting() {
            return;
        }
        let timer = smithay::reexports::calloop::timer::Timer::from_duration(delay);
        let armed = self.handle.insert_source(timer, |_, _, data| {
            data.frame_callback_watch = false;
            data.answer_waiting_frame_callbacks();
            smithay::reexports::calloop::timer::TimeoutAction::Drop
        });
        self.frame_callback_watch = armed.is_ok();
    }

    fn any_frame_callback_waiting(&self) -> bool {
        let waiting = |states: &smithay::wayland::compositor::SurfaceData| {
            !states.cached_state.get::<smithay::wayland::compositor::SurfaceAttributes>().current().frame_callbacks.is_empty()
        };
        let mut found = false;
        for window in self.space.elements() {
            window.with_surfaces(|_, states| found |= waiting(states));
        }
        for wl in self.wm.x11_overrides.iter().filter_map(|xs| xs.wl_surface()) {
            with_surfaces_surface_tree(&wl, |_, states| found |= waiting(states));
        }
        found
    }

    fn answer_waiting_frame_callbacks(&mut self) {
        if self.idle.is_screen_off() {
            // The repaint that wakes the screen starts the watch again.
            return;
        }
        let time: Duration = self.clock.now().into();
        let throttle = Some(FRAME_CALLBACK_WATCH);
        for output in self.space.outputs() {
            for window in self.space.elements() {
                window.send_frame(output, time, throttle, surface_primary_scanout_output);
            }
            for wl in self.wm.x11_overrides.iter().filter_map(|xs| xs.wl_surface()) {
                send_frames_surface_tree(&wl, output, time, throttle, surface_primary_scanout_output);
            }
        }
        self.watch_frame_callbacks(FRAME_CALLBACK_WATCH);
    }
}

pub fn update_primary_scanout_output(
    space: &Space<WindowElement>,
    output: &Output,
    dnd_icon: &Option<DndIcon>,
    cursor_status: &CursorImageStatus,
    lock_surface: Option<&WlSurface>,
    x11_overrides: &[smithay::xwayland::X11Surface],
    render_element_states: &RenderElementStates,
) {
    if let Some(surface) = lock_surface {
        with_surfaces_surface_tree(surface, |surface, states| {
            update_surface_primary_scanout_output(
                surface,
                output,
                states,
                render_element_states,
                default_primary_scanout_output_compare,
            );
        });
    }
    space.elements().for_each(|window| {
        window.with_surfaces(|surface, states| {
            update_surface_primary_scanout_output(
                surface,
                output,
                states,
                render_element_states,
                default_primary_scanout_output_compare,
            );
        });
    });
    let map = smithay::desktop::layer_map_for_output(output);
    for layer_surface in map.layers() {
        layer_surface.with_surfaces(|surface, states| {
            update_surface_primary_scanout_output(
                surface,
                output,
                states,
                render_element_states,
                default_primary_scanout_output_compare,
            );
        });
    }

    if let CursorImageStatus::Surface(ref surface) = cursor_status {
        with_surfaces_surface_tree(surface, |surface, states| {
            update_surface_primary_scanout_output(
                surface,
                output,
                states,
                render_element_states,
                default_primary_scanout_output_compare,
            );
        });
    }

    if let Some(surface) = dnd_icon.as_ref().map(|icon| &icon.surface) {
        with_surfaces_surface_tree(surface, |surface, states| {
            update_surface_primary_scanout_output(
                surface,
                output,
                states,
                render_element_states,
                default_primary_scanout_output_compare,
            );
        });
    }

    for xs in x11_overrides {
        if let Some(wl) = xs.wl_surface() {
            with_surfaces_surface_tree(&wl, |surface, states| {
                update_surface_primary_scanout_output(
                    surface,
                    output,
                    states,
                    render_element_states,
                    default_primary_scanout_output_compare,
                );
            });
        }
    }
}

#[derive(Debug, Clone)]
pub struct SurfaceDmabufFeedback {
    pub render_feedback: DmabufFeedback,
    pub scanout_feedback: DmabufFeedback,
}

#[profiling::function]
pub fn take_presentation_feedback(
    output: &Output,
    space: &Space<WindowElement>,
    lock_surface: Option<&WlSurface>,
    x11_overrides: &[smithay::xwayland::X11Surface],
    render_element_states: &RenderElementStates,
) -> OutputPresentationFeedback {
    let mut output_presentation_feedback = OutputPresentationFeedback::new(output);

    if let Some(surface) = lock_surface {
        take_presentation_feedback_surface_tree(
            surface,
            &mut output_presentation_feedback,
            surface_primary_scanout_output,
            |surface, _| surface_presentation_feedback_flags_from_states(surface, render_element_states),
        );
        return output_presentation_feedback;
    }

    space.elements().for_each(|window| {
        if space.outputs_for_element(window).contains(output) {
            window.take_presentation_feedback(
                &mut output_presentation_feedback,
                surface_primary_scanout_output,
                |surface, _| surface_presentation_feedback_flags_from_states(surface, render_element_states),
            );
        }
    });
    let map = smithay::desktop::layer_map_for_output(output);
    for layer_surface in map.layers() {
        layer_surface.take_presentation_feedback(
            &mut output_presentation_feedback,
            surface_primary_scanout_output,
            |surface, _| surface_presentation_feedback_flags_from_states(surface, render_element_states),
        );
    }

    for xs in x11_overrides {
        if let Some(wl) = xs.wl_surface() {
            take_presentation_feedback_surface_tree(
                &wl,
                &mut output_presentation_feedback,
                surface_primary_scanout_output,
                |surface, _| {
                    surface_presentation_feedback_flags_from_states(surface, render_element_states)
                },
            );
        }
    }

    output_presentation_feedback
}

pub trait Backend {
    const HAS_RELATIVE_MOTION: bool = false;
    const HAS_GESTURES: bool = false;
    fn seat_name(&self) -> String;
    fn reset_buffers(&mut self, output: &Output);
    fn early_import(&mut self, surface: &WlSurface);
    fn update_led_state(&mut self, led_state: LedState);
    fn screencopy_dmabuf_device(&self) -> Option<u64> {
        None
    }
    fn screencopy_dmabuf_formats(&self) -> Vec<(u32, Vec<u64>)> {
        Vec::new()
    }
    fn set_dpms(&mut self, _on: bool) {}
    /// All monitors off but these, which stay on (or come on) to show the resting clock.
    fn set_dpms_keeping(&mut self, _keep: &[String]) {}
    /// `low`: these monitors go to the slowest refresh rate they can change to unseen; else all go
    /// back to theirs.
    fn rest_refresh(&mut self, _outputs: &[String], _low: bool) {}
    /// Multiplies the output colour channels (night light); DRM backends set CRTC gamma.
    fn set_color_gains(&mut self, _gains: [f32; 3]) {}
    /// Colours are mixed by this matrix before the gains; `inverted`: the curves run from light to
    /// dark. Kept for the next [`Self::set_color_gains`].
    fn set_colour_matrix(&mut self, _matrix: favor_config::vision::Matrix, _inverted: bool) {}
    /// Every screen can do that.
    fn mixes_colours(&self) -> bool {
        false
    }
    fn compose_output_transform(
        &self,
        logical: smithay::utils::Transform,
    ) -> smithay::utils::Transform {
        logical
    }
    fn apply_output_mode(
        &mut self,
        _output_name: &str,
        _mode: crate::display::DisplayMode,
    ) -> Result<(), String> {
        Err("mode switching is not supported on this backend".to_string())
    }
    fn set_output_enabled(&mut self, _output_name: &str, _enabled: bool) -> Result<Option<Output>, String> {
        Err("enabling/disabling outputs is not supported on this backend".to_string())
    }
    fn set_output_vrr(&mut self, _output_name: &str, _enabled: bool) -> Result<(), String> {
        Err("VRR is not supported on this backend".to_string())
    }
    fn apply_pointer_config(&mut self, _cfg: &favor_config::Pointer) {}
}

/// The lock screen is the session's first sign-in (nobody signed in yet): it lists everyone.
pub static STARTUP_LOCK: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);

/// One-shot debounce delay after an inotify event on `<config_root>/system/`.
const CONFIG_RELOAD_DEBOUNCE: Duration = Duration::from_millis(100);

fn is_watched_config_file(name: &OsStr) -> bool {
    matches!(
        name.to_str(),
        Some("favor.toml" | "input.conf" | "shortcuts.conf" | "favor-remote.toml")
    ) || name.to_str().is_some_and(|n| n.starts_with("favor-user-") && n.ends_with(".toml"))
}

/// Non-blocking inotify watcher on the `system/` config directory (zero idle wakeups).
pub struct ConfigInotifyWatcher {
    fd: OwnedFd,
}

impl ConfigInotifyWatcher {
    pub fn new(system_dir: &Path) -> io::Result<Self> {
        if !system_dir.exists() {
            fs::create_dir_all(system_dir)?;
        }
        let fd = inotify::init(inotify::CreateFlags::NONBLOCK | inotify::CreateFlags::CLOEXEC)
            .map_err(io::Error::from)?;
        let flags = inotify::WatchFlags::CLOSE_WRITE
            | inotify::WatchFlags::MOVED_TO
            | inotify::WatchFlags::CREATE
            | inotify::WatchFlags::MODIFY
            | inotify::WatchFlags::DELETE
            | inotify::WatchFlags::ATTRIB;
        inotify::add_watch(&fd, system_dir, flags).map_err(io::Error::from)?;
        Ok(Self { fd })
    }

    /// Drain all queued inotify events and return `true` if any watched config file changed.
    pub fn drain_relevant(&self) -> io::Result<bool> {
        let mut buf = [MaybeUninit::<u8>::uninit(); 4096];
        let mut reader = inotify::Reader::new(&self.fd, &mut buf);
        let mut relevant = false;

        loop {
            match reader.next() {
                Ok(entry) => {
                    let flags = entry.events();
                    if flags.intersects(
                        inotify::ReadFlags::QUEUE_OVERFLOW
                            | inotify::ReadFlags::DELETE_SELF
                            | inotify::ReadFlags::MOVE_SELF
                            | inotify::ReadFlags::IGNORED,
                    ) {
                        relevant = true;
                        continue;
                    }
                    if let Some(c_name) = entry.file_name() {
                        if is_watched_config_file(OsStr::from_bytes(c_name.to_bytes())) {
                            relevant = true;
                        }
                    }
                }
                Err(err) => {
                    let io_err = io::Error::from(err);
                    if io_err.kind() == io::ErrorKind::WouldBlock {
                        return Ok(relevant);
                    }
                    if io_err.kind() == io::ErrorKind::Interrupted {
                        continue;
                    }
                    return Err(io_err);
                }
            }
        }
    }
}

impl AsFd for ConfigInotifyWatcher {
    fn as_fd(&self) -> BorrowedFd<'_> {
        self.fd.as_fd()
    }
}

fn register_config_inotify_watcher<BackendData: Backend + 'static>(
    handle: &LoopHandle<'static, FavorState<BackendData>>,
    system_dir: PathBuf,
) {
    match ConfigInotifyWatcher::new(&system_dir) {
        Ok(watcher) => {
            info!(dir = %system_dir.display(), "Watching system config directory via inotify");
            let source = Generic::new(watcher, Interest::READ, Mode::Level);
            if let Err(err) = handle.insert_source(source, |_, watcher, data| {
                match watcher.drain_relevant() {
                    Ok(true) => data.schedule_config_reload(),
                    Ok(false) => {}
                    Err(err) => {
                        warn!(%err, "Error reading config inotify events; removing watcher");
                        return Ok(PostAction::Remove);
                    }
                }
                Ok(PostAction::Continue)
            }) {
                warn!(dir = %system_dir.display(), %err, "Failed to register config inotify source");
            }
        }
        Err(err) => {
            warn!(
                dir = %system_dir.display(),
                %err,
                "Failed to initialize inotify on system config directory"
            );
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::atomic::{AtomicU64, Ordering};

    static WATCH_TEST_ID: AtomicU64 = AtomicU64::new(0);

    struct TestDir(PathBuf);

    impl TestDir {
        fn new(label: &str) -> Self {
            let n = WATCH_TEST_ID.fetch_add(1, Ordering::Relaxed);
            let path = std::env::temp_dir().join(format!(
                "favor-comp-cfg-watch-{label}-{}-{n}",
                std::process::id()
            ));
            fs::create_dir_all(&path).expect("create temp dir");
            Self(path)
        }
    }

    impl Drop for TestDir {
        fn drop(&mut self) {
            let _ = fs::remove_dir_all(&self.0);
        }
    }

    #[test]
    fn config_inotify_detects_atomic_rename_and_direct_writes() {
        let dir = TestDir::new("atomic");
        let sys = dir.0.join("system");
        let watcher = ConfigInotifyWatcher::new(&sys).expect("init config inotify watcher");

        // Unrelated file writes are ignored.
        fs::write(sys.join("unrelated.tmp"), b"ignored").expect("write unrelated");
        assert!(!watcher.drain_relevant().expect("drain unrelated"));

        // Atomic rename of favor.toml triggers reload.
        let tmp = sys.join("favor.toml.tmp");
        let target = sys.join("favor.toml");
        fs::write(&tmp, b"[appearance]\ndark = false\n").expect("write tmp");
        fs::rename(&tmp, &target).expect("atomic rename");
        assert!(watcher.drain_relevant().expect("drain favor.toml rename"));

        // No spurious second trigger when idle.
        assert!(!watcher.drain_relevant().expect("drain idle"));

        // Direct writes to input.conf and shortcuts.conf also trigger reload.
        fs::write(sys.join("input.conf"), b"layouts = us,ru\n").expect("write input.conf");
        assert!(watcher.drain_relevant().expect("drain input.conf"));

        fs::write(sys.join("shortcuts.conf"), b"terminal = Ctrl+Alt+T\n").expect("write shortcuts.conf");
        assert!(watcher.drain_relevant().expect("drain shortcuts.conf"));

        fs::write(sys.join("favor-remote.toml"), b"vnc_enabled = true\n")
            .expect("write favor-remote.toml");
        assert!(watcher.drain_relevant().expect("drain favor-remote.toml"));
    }
}

/// Proxy settings for programs started from now on (they inherit the compositor environment).
pub fn apply_proxy_env(net: &favor_config::Network) {
    for k in ["http_proxy", "HTTP_PROXY", "https_proxy", "HTTPS_PROXY", "all_proxy", "ALL_PROXY", "no_proxy", "NO_PROXY"] {
        std::env::remove_var(k);
    }
    for (k, v) in net.proxy_env() {
        std::env::set_var(k, v);
    }
}

/// Short description of a keyboard focus target for the log (focus problems with games).
fn describe_keyboard_focus(target: Option<&KeyboardFocusTarget>) -> String {
    use smithay::desktop::WindowSurface;
    match target {
        None => "none".into(),
        Some(KeyboardFocusTarget::Window(w)) => match w.underlying_surface() {
            WindowSurface::Wayland(t) => {
                let app_id = smithay::wayland::compositor::with_states(t.wl_surface(), |states| {
                    states
                        .data_map
                        .get::<smithay::wayland::shell::xdg::XdgToplevelSurfaceData>()
                        .and_then(|d| d.lock().ok().and_then(|d| d.app_id.clone()))
                })
                .unwrap_or_default();
                format!("wayland window {app_id}")
            }
            WindowSurface::X11(s) => format!(
                "x11 window {:#x} '{}' ({}), wl_surface {}",
                s.window_id(),
                s.title(),
                s.class(),
                if s.wl_surface().is_some() { "yes" } else { "not yet" }
            ),
        },
        Some(KeyboardFocusTarget::LayerSurface(l)) => format!("layer surface {}", l.namespace()),
        Some(KeyboardFocusTarget::Popup(_)) => "popup".into(),
        Some(KeyboardFocusTarget::LockSurface(_)) => "lock surface".into(),
        Some(KeyboardFocusTarget::ShellLayer(id)) => format!("shell {id:?}"),
    }
}

/// `recent` (last used first) made whole: `active` first, then the rest of `recent`, then layouts
/// never used in their own order.
pub(crate) fn layout_recent_order(recent: &[u32], active: u32, count: u32) -> Vec<u32> {
    let mut order = Vec::with_capacity(count as usize);
    for i in std::iter::once(active).chain(recent.iter().copied()).chain(0..count) {
        if i < count && !order.contains(&i) {
            order.push(i);
        }
    }
    order
}

pub(crate) fn clamp_point_to_rect(
    pt: Point<f64, Logical>,
    rect: Rectangle<i32, Logical>,
) -> Point<f64, Logical> {
    let min_x = rect.loc.x as f64;
    let min_y = rect.loc.y as f64;
    let max_x = (rect.loc.x + rect.size.w - 1).max(rect.loc.x) as f64;
    let max_y = (rect.loc.y + rect.size.h - 1).max(rect.loc.y) as f64;
    Point::from((pt.x.clamp(min_x, max_x), pt.y.clamp(min_y, max_y)))
}

#[cfg(test)]
mod layout_order_tests {
    use super::{clamp_point_to_rect, layout_recent_order};
    use smithay::utils::{Logical, Point, Rectangle, Size};

    #[test]
    fn recent_order_is_whole_and_starts_at_the_active_layout() {
        assert_eq!(layout_recent_order(&[], 0, 3), vec![0, 1, 2]);
        assert_eq!(layout_recent_order(&[2, 0, 1], 2, 3), vec![2, 0, 1]);
        // Switched to 1 by other means: it is the last used now.
        assert_eq!(layout_recent_order(&[2, 0, 1], 1, 3), vec![1, 2, 0]);
        // A layout was removed.
        assert_eq!(layout_recent_order(&[3, 1, 0, 2], 1, 3), vec![1, 0, 2]);
    }

    #[test]
    fn cursor_hint_clamps_inside_fullscreen_output() {
        let output = Rectangle::new(Point::<i32, Logical>::from((0, 0)), Size::from((1920, 1080)));
        // Exact bottom-right boundary (1920, 1080) lies outside [0, 1920) x [0, 1080).
        let clamped = clamp_point_to_rect(Point::from((1920.0, 1080.0)), output);
        assert!(output.to_f64().contains(clamped));
        assert_eq!(clamped, Point::from((1919.0, 1079.0)));

        // Hint overshooting onto a neighbouring monitor stays on the fullscreen monitor.
        let overshot = clamp_point_to_rect(Point::from((2400.0, 500.0)), output);
        assert!(output.to_f64().contains(overshot));
        assert_eq!(overshot, Point::from((1919.0, 500.0)));
    }
}
