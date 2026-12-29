//! Remote desktop (VNC + `xrdp` bridge) integration for `favor-comp`.
//!
//! Bridges [`favor_remote::RemoteDesktopHost`] into the compositor's event-driven `calloop`
//! loop, damage-driven offscreen capture (capped at 15 fps on the primary output), and
//! standard seat input pipeline (supporting focus, hotkeys, and lock screen unlock).

use std::{
    fmt,
    net::SocketAddr,
    path::PathBuf,
    sync::Arc,
    time::{Duration, Instant},
};

use smithay::{
    backend::{
        input::{
            AbsolutePositionEvent, Axis, AxisRelativeDirection, AxisSource, ButtonState, Device,
            DeviceCapability, Event, InputBackend, InputEvent, KeyState, KeyboardKeyEvent,
            PointerAxisEvent, PointerButtonEvent, PointerMotionAbsoluteEvent, UnusedEvent,
        },
        renderer::{element::RenderElement, Color32F, Texture},
    },
    input::keyboard::Keycode,
    output::Output,
    utils::{Logical, Point},
    reexports::calloop::{
        channel,
        timer::{TimeoutAction, Timer},
        RegistrationToken,
    },
};
use tracing::{info, warn};
use favor_remote::{
    default_status_path, HostEvent, HostNotifier, RemoteDesktopHost, RemoteInputEvent,
    RemoteVncConfig,
};

use crate::{
    readback::Taken,
    render::{output_elements, FavorRenderer},
    screenshot::ScreenshotRenderer,
    state::{Backend, FavorState},
};

/// Minimum interval between published remote desktop frames (~15 fps cap).
pub const REMOTE_FRAME_INTERVAL: Duration = Duration::from_millis(67);

/// Decision returned by [`RemoteState::plan_capture`] for a primary-output render pass.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RemoteCapturePlan {
    /// No clients connected or no damage/pending capture — do zero work.
    Skip,
    /// Capture and publish the primary output framebuffer right now.
    CaptureNow,
    /// Damage occurred within the 15 fps throttle window; arm a one-shot timer for this delay.
    Defer(Duration),
}

/// Compositor-side remote desktop host state and 15 fps capture scheduler.
pub struct RemoteState {
    host: Option<RemoteDesktopHost>,
    config_path: Option<PathBuf>,
    status_path: Option<PathBuf>,
    /// Loopback port of the desktop's own server, where `favor-remoted` looks for it (0: any
    /// free one).
    pub bridge_port: u16,
    notifier: Option<HostNotifier>,
    channel_registered: bool,
    last_capture: Option<Instant>,
    force_capture: bool,
    deferred_damage: bool,
    /// The screen has changed since the last picture and nobody has asked for a new one yet.
    owed: bool,
    throttle_timer: Option<RegistrationToken>,
    last_known_size: (u32, u32),
    readback: crate::readback::Readback,
    /// Remote help goes on: the host is the one of `start_remote_help`.
    helping: bool,
    /// The two mice while the administrator may use theirs.
    pub(crate) hands: Option<crate::hands::Hands>,
    /// The events handled now are the administrator's.
    pub(crate) draining: bool,
    /// A phone is the touchpad and the keyboard, or asks for it.
    pub(crate) link: Option<crate::link_input::LinkInput>,
}

impl fmt::Debug for RemoteState {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("RemoteState")
            .field("listening", &self.is_listening())
            .field("clients", &self.client_count())
            .field("force_capture", &self.force_capture)
            .field("deferred_damage", &self.deferred_damage)
            .field("last_known_size", &self.last_known_size)
            .finish()
    }
}

impl RemoteState {
    pub fn disabled() -> Self {
        Self {
            host: None,
            config_path: None,
            status_path: None,
            bridge_port: favor_remote::bridge_port(),
            notifier: None,
            channel_registered: false,
            last_capture: None,
            force_capture: false,
            deferred_damage: false,
            owed: false,
            throttle_timer: None,
            last_known_size: (1280, 720),
            readback: Default::default(),
            helping: false,
            hands: None,
            draining: false,
            link: None,
        }
    }

    #[inline]
    pub fn has_clients(&self) -> bool {
        self.host.as_ref().is_some_and(RemoteDesktopHost::has_clients)
    }

    #[inline]
    pub fn client_count(&self) -> usize {
        self.host
            .as_ref()
            .map_or(0, RemoteDesktopHost::client_count)
    }

    #[inline]
    pub fn is_listening(&self) -> bool {
        self.host
            .as_ref()
            .is_some_and(RemoteDesktopHost::is_listening)
    }

    pub fn public_addr(&self) -> Option<SocketAddr> {
        self.host.as_ref().and_then(RemoteDesktopHost::public_addr)
    }

    pub fn bridge_addr(&self) -> Option<SocketAddr> {
        self.host.as_ref().and_then(RemoteDesktopHost::bridge_addr)
    }

    /// True when a connected client needs an immediate offscreen capture (initial frame on
    /// connect or a deferred damaged frame after the 15 fps cooldown expired).
    #[inline]
    pub fn needs_immediate_capture(&self) -> bool {
        self.has_clients() && self.force_capture
    }

    pub fn set_dimensions(&mut self, width: u32, height: u32) {
        let dims = (width.max(1), height.max(1));
        self.last_known_size = dims;
        if let Some(host) = &self.host {
            host.set_dimensions(dims.0, dims.1);
        }
    }

    /// Decide whether the current primary-output render pass should capture a remote frame.
    /// Returns [`RemoteCapturePlan::Skip`] whenever no clients are connected or no damage
    /// happened and no forced capture is pending.
    pub fn plan_capture(&mut self, has_damage: bool, now: Instant) -> RemoteCapturePlan {
        if !self.has_clients() {
            self.force_capture = false;
            self.deferred_damage = false;
            return RemoteCapturePlan::Skip;
        }
        if !has_damage && !self.force_capture {
            return RemoteCapturePlan::Skip;
        }
        // A client that is still busy with the last picture costs nothing.
        if !self.force_capture && !self.host.as_ref().is_some_and(RemoteDesktopHost::picture_asked) {
            self.owed = true;
            if let Some(host) = &self.host {
                host.set_stale(true);
            }
            return RemoteCapturePlan::Skip;
        }
        if let Some(last) = self.last_capture {
            let elapsed = now.saturating_duration_since(last);
            if elapsed < REMOTE_FRAME_INTERVAL {
                self.deferred_damage = true;
                return RemoteCapturePlan::Defer(REMOTE_FRAME_INTERVAL - elapsed);
            }
        }
        self.owed = false;
        if let Some(host) = &self.host {
            host.set_stale(false);
        }
        RemoteCapturePlan::CaptureNow
    }

    /// A client waits for a newer picture; `true` if there is something new to show it.
    fn picture_asked(&mut self) -> bool {
        self.force_capture |= std::mem::take(&mut self.owed);
        self.needs_immediate_capture()
    }

    /// Publish an offscreen-captured RGBA8 (`Fourcc::Abgr8888`) frame to connected clients
    /// and record the capture timestamp for 15 fps throttling.
    pub fn publish_rgba(&mut self, width: u32, height: u32, rgba: &[u8], now: Instant) {
        self.last_known_size = (width.max(1), height.max(1));
        self.last_capture = Some(now);
        self.force_capture = false;
        self.deferred_damage = false;
        if let Some(host) = &self.host {
            host.publish_frame_rgba(width, height, rgba);
        }
    }

    pub fn clear_force_capture(&mut self) {
        self.force_capture = false;
    }

    /// Capture from pre-built primary-output render elements if needed by remote clients.
    /// Returns `Some(delay)` if capture was rate-limited and the caller should arm a one-shot timer.
    pub fn capture_if_needed<R, E>(
        &mut self,
        renderer: &mut R,
        output: &Output,
        elements: &[E],
        clear_color: Color32F,
        is_primary: bool,
        has_damage: bool,
    ) -> Option<Duration>
    where
        R: ScreenshotRenderer + FavorRenderer,
        E: RenderElement<R>,
    {
        if !is_primary {
            return None;
        }
        let now = Instant::now();
        match self.plan_capture(has_damage, now) {
            RemoteCapturePlan::Skip => None,
            RemoteCapturePlan::Defer(delay) => Some(delay),
            RemoteCapturePlan::CaptureNow => {
                if let Some(later) = self.capture_beside(renderer, output, elements, clear_color, now) {
                    return later;
                }
                match renderer.capture_output_rgba(output, elements, clear_color) {
                    Ok((width, height, rgba)) => {
                        self.publish_rgba(width, height, &rgba, now);
                    }
                    Err(err) => {
                        warn!(output = %output.name(), %err, "Failed to capture remote desktop frame");
                        self.force_capture = false;
                    }
                }
                None
            }
        }
    }

    /// The picture is taken without waiting for it. `None`: it has to be done the plain way, else
    /// when to come again.
    fn capture_beside<R, E>(
        &mut self,
        renderer: &mut R,
        output: &Output,
        elements: &[E],
        clear_color: Color32F,
        now: Instant,
    ) -> Option<Option<Duration>>
    where
        R: ScreenshotRenderer + FavorRenderer,
        E: RenderElement<R>,
    {
        let publisher = self.host.as_ref()?.publisher();
        match renderer.capture_beside(&mut self.readback, output, elements, clear_color, move |w, h, px| publisher.publish(w, h, px)) {
            Taken::Yes => {
                if let Some(m) = output.current_mode() {
                    let s = output.current_transform().transform_size(m.size);
                    self.last_known_size = (s.w.max(1) as u32, s.h.max(1) as u32);
                }
                self.last_capture = Some(now);
                self.force_capture = false;
                self.deferred_damage = false;
                Some(None)
            }
            Taken::Later => {
                self.force_capture = false;
                self.deferred_damage = true;
                Some(Some(Duration::from_millis(10)))
            }
            Taken::No => None,
        }
    }

    pub fn drain_input_events(&self) -> Vec<RemoteInputEvent> {
        self.host
            .as_ref()
            .map_or_else(Vec::new, RemoteDesktopHost::drain_input_events)
    }

    pub fn write_status_file(&self) {
        if let Some(host) = &self.host {
            host.write_status_file();
        }
    }

    pub fn on_client_connected(&mut self) {
        self.force_capture = true;
        self.write_status_file();
    }

    pub fn on_client_disconnected(&mut self) -> Option<RegistrationToken> {
        self.write_status_file();
        if !self.has_clients() {
            self.force_capture = false;
            self.deferred_damage = false;
            return self.throttle_timer.take();
        }
        None
    }

    pub fn has_throttle_timer(&self) -> bool {
        self.throttle_timer.is_some()
    }

    pub fn set_throttle_timer(&mut self, token: RegistrationToken) {
        self.throttle_timer = Some(token);
    }

    pub fn take_throttle_timer(&mut self) -> Option<RegistrationToken> {
        self.throttle_timer.take()
    }

    pub fn on_throttle_timer_fired(&mut self) {
        self.throttle_timer = None;
        if self.has_clients() && self.deferred_damage {
            self.force_capture = true;
        }
    }
}

// ---------------------------------------------------------------------------
// Smithay `InputBackend` adapter for remote VNC / RDP input events
// ---------------------------------------------------------------------------

#[derive(Debug, Clone, PartialEq, Eq, Hash)]
struct RemoteDevice;

impl Device for RemoteDevice {
    fn id(&self) -> String {
        String::from("favor-remote")
    }

    fn name(&self) -> String {
        String::from("FavorOS Remote Desktop")
    }

    fn has_capability(&self, capability: DeviceCapability) -> bool {
        matches!(
            capability,
            DeviceCapability::Pointer | DeviceCapability::Keyboard
        )
    }

    fn usb_id(&self) -> Option<(u32, u32)> {
        None
    }

    fn syspath(&self) -> Option<PathBuf> {
        None
    }
}

struct RemoteKeyEvent {
    code: u32,
    state: KeyState,
    time_us: u64,
}

impl Event<RemoteInputBackend> for RemoteKeyEvent {
    fn time(&self) -> u64 {
        self.time_us
    }

    fn device(&self) -> RemoteDevice {
        RemoteDevice
    }
}

impl KeyboardKeyEvent<RemoteInputBackend> for RemoteKeyEvent {
    fn key_code(&self) -> Keycode {
        // XKB evdev keycodes are Linux evdev scancodes + 8.
        Keycode::from(self.code.saturating_add(8))
    }

    fn state(&self) -> KeyState {
        self.state
    }

    fn count(&self) -> u32 {
        1
    }
}

struct RemoteAbsMotionEvent {
    phys_x: f64,
    phys_y: f64,
    scale: f64,
    time_us: u64,
}

impl Event<RemoteInputBackend> for RemoteAbsMotionEvent {
    fn time(&self) -> u64 {
        self.time_us
    }

    fn device(&self) -> RemoteDevice {
        RemoteDevice
    }
}

impl AbsolutePositionEvent<RemoteInputBackend> for RemoteAbsMotionEvent {
    fn x(&self) -> f64 {
        self.phys_x
    }

    fn y(&self) -> f64 {
        self.phys_y
    }

    fn x_transformed(&self, width: i32) -> f64 {
        let scale = if self.scale > 0.0 { self.scale } else { 1.0 };
        let max_x = (width as f64 - 0.001).max(0.0);
        (self.phys_x / scale).clamp(0.0, max_x)
    }

    fn y_transformed(&self, height: i32) -> f64 {
        let scale = if self.scale > 0.0 { self.scale } else { 1.0 };
        let max_y = (height as f64 - 0.001).max(0.0);
        (self.phys_y / scale).clamp(0.0, max_y)
    }
}

impl PointerMotionAbsoluteEvent<RemoteInputBackend> for RemoteAbsMotionEvent {}

struct RemoteButtonEvent {
    code: u32,
    state: ButtonState,
    time_us: u64,
}

impl Event<RemoteInputBackend> for RemoteButtonEvent {
    fn time(&self) -> u64 {
        self.time_us
    }

    fn device(&self) -> RemoteDevice {
        RemoteDevice
    }
}

impl PointerButtonEvent<RemoteInputBackend> for RemoteButtonEvent {
    fn button_code(&self) -> u32 {
        self.code
    }

    fn state(&self) -> ButtonState {
        self.state
    }
}

struct RemoteAxisEvent {
    delta_x: f64,
    delta_y: f64,
    /// In 1/120 of a wheel step, when the sender knows it that finely.
    v120: Option<(f64, f64)>,
    time_us: u64,
}

impl Event<RemoteInputBackend> for RemoteAxisEvent {
    fn time(&self) -> u64 {
        self.time_us
    }

    fn device(&self) -> RemoteDevice {
        RemoteDevice
    }
}

impl PointerAxisEvent<RemoteInputBackend> for RemoteAxisEvent {
    fn amount(&self, axis: Axis) -> Option<f64> {
        match axis {
            Axis::Vertical => Some(self.delta_y),
            Axis::Horizontal => Some(self.delta_x).filter(|d| *d != 0.0),
        }
    }

    fn amount_v120(&self, axis: Axis) -> Option<f64> {
        if let Some((x, y)) = self.v120 {
            return Some(if axis == Axis::Horizontal { x } else { y }).filter(|v| *v != 0.0);
        }
        match axis {
            Axis::Vertical if self.delta_y != 0.0 => {
                Some(if self.delta_y < 0.0 { -120.0 } else { 120.0 })
            }
            _ => None,
        }
    }

    fn source(&self) -> AxisSource {
        AxisSource::Wheel
    }

    fn relative_direction(&self, _axis: Axis) -> AxisRelativeDirection {
        AxisRelativeDirection::Identical
    }
}

struct RemoteInputBackend;

impl InputBackend for RemoteInputBackend {
    type Device = RemoteDevice;
    type KeyboardKeyEvent = RemoteKeyEvent;
    type PointerAxisEvent = RemoteAxisEvent;
    type PointerButtonEvent = RemoteButtonEvent;
    type PointerMotionEvent = UnusedEvent;
    type PointerMotionAbsoluteEvent = RemoteAbsMotionEvent;
    type GestureSwipeBeginEvent = UnusedEvent;
    type GestureSwipeUpdateEvent = UnusedEvent;
    type GestureSwipeEndEvent = UnusedEvent;
    type GesturePinchBeginEvent = UnusedEvent;
    type GesturePinchUpdateEvent = UnusedEvent;
    type GesturePinchEndEvent = UnusedEvent;
    type GestureHoldBeginEvent = UnusedEvent;
    type GestureHoldEndEvent = UnusedEvent;
    type TouchDownEvent = UnusedEvent;
    type TouchUpEvent = UnusedEvent;
    type TouchMotionEvent = UnusedEvent;
    type TouchCancelEvent = UnusedEvent;
    type TouchFrameEvent = UnusedEvent;
    type TabletToolAxisEvent = UnusedEvent;
    type TabletToolProximityEvent = UnusedEvent;
    type TabletToolTipEvent = UnusedEvent;
    type TabletToolButtonEvent = UnusedEvent;
    type SwitchToggleEvent = UnusedEvent;
    type SpecialEvent = UnusedEvent;
}

// ---------------------------------------------------------------------------
// `FavorState` integration methods
// ---------------------------------------------------------------------------

/// This compositor is the remote sign-in screen (`FAVOR_REMOTE_GREETER`, started by
/// `favor-remoted` for each new remote viewer).
pub fn is_remote_greeter() -> bool {
    std::env::var_os("FAVOR_REMOTE_GREETER").is_some()
}

impl<BackendData: Backend + 'static> FavorState<BackendData> {
    fn ensure_remote_event_channel(&mut self) {
        if self.remote.channel_registered {
            return;
        }
        let (tx, rx) = channel::channel::<HostEvent>();
        match self.handle.insert_source(rx, |evt, _, data| {
            let channel::Event::Msg(host_evt) = evt else {
                return;
            };
            match host_evt {
                HostEvent::ClientConnected => {
                    data.remote.on_client_connected();
                }
                HostEvent::ClientDisconnected => {
                    if let Some(tok) = data.remote.on_client_disconnected() {
                        data.handle.remove(tok);
                    }
                    // Nobody watches any more (or the support service died): the badge goes too.
                    if data.remote.helping && !data.remote.has_clients() {
                        data.stop_remote_help();
                    }
                }
                HostEvent::InputReady => {
                    data.drain_remote_input();
                }
                HostEvent::PictureAsked => {
                    if data.remote.picture_asked() {
                        data.mark_dirty();
                    }
                }
            }
        }) {
            Ok(_) => {
                self.remote.notifier = Some(Arc::new(move |evt| {
                    let _ = tx.send(evt);
                }));
                self.remote.channel_registered = true;
            }
            Err(err) => {
                warn!(%err, "Failed to register remote desktop calloop notification channel");
            }
        }
    }

    fn primary_output_physical_size(&self) -> (u32, u32) {
        self.primary_output()
            .and_then(|output| {
                output.current_mode().map(|mode| {
                    let phys = output.current_transform().transform_size(mode.size);
                    (phys.w.max(1) as u32, phys.h.max(1) as u32)
                })
            })
            .unwrap_or(self.remote.last_known_size)
    }

    /// Initializes remote desktop support from `<config_root>/system/favor-remote.toml`.
    /// Listeners are only opened when VNC or RDP is enabled in the config.
    pub fn init_remote_desktop(&mut self) {
        self.ensure_remote_event_channel();
        if std::env::var_os("FAVOR_REMOTE_BRIDGE_PORT").is_some() {
            // A remote user session: its desktop is reachable only through its own bridge.
            let (w, h) = self.primary_output_physical_size();
            self.remote.last_known_size = (w, h);
            let host = RemoteDesktopHost::start_session_bridge(w, h, self.remote.notifier.clone());
            info!(bridge = ?host.bridge_addr(), "Started remote session bridge");
            self.remote.host = Some(host);
            return;
        }
        let config_path = self.wm.config_root().join("system").join("favor-remote.toml");
        self.remote.config_path = Some(config_path);
        self.remote.status_path = Some(default_status_path());
        self.reload_remote_config();
    }

    /// Starts an ephemeral loopback VNC host on a free port (`127.0.0.1:0`) for integration tests.
    pub fn enable_remote_ephemeral(
        &mut self,
        password: String,
        view_only: bool,
    ) -> std::io::Result<SocketAddr> {
        self.ensure_remote_event_channel();
        let (w, h) = self.primary_output_physical_size();
        self.remote.last_known_size = (w, h);
        let (host, addr) = RemoteDesktopHost::start_ephemeral(
            w,
            h,
            password,
            view_only,
            self.remote.notifier.clone(),
        )?;
        self.remote.host = Some(host);
        self.remote.last_capture = None;
        self.remote.force_capture = false;
        self.remote.deferred_damage = false;
        Ok(addr)
    }

    /// Remote help (the Support app, after the person agreed): a screen server on a free
    /// loopback port and a badge in the top bar that ends it. The person's own remote desktop
    /// server, if it is on, comes back afterwards.
    pub fn start_remote_help(&mut self, token: &str, view_only: bool, helper: &str) -> std::io::Result<SocketAddr> {
        if token.len() < 8 {
            return Err(std::io::Error::other("token is too short"));
        }
        let addr = self.enable_remote_ephemeral(token.to_string(), view_only)?;
        info!(%addr, view_only, "Remote help started");
        self.remote.helping = true;
        if !view_only {
            self.begin_hands();
        }
        self.sync_remote_help_ui(if helper.is_empty() { "FavorOS" } else { helper });
        self.awake_changed();
        Ok(addr)
    }

    pub fn stop_remote_help(&mut self) {
        if !self.remote.helping {
            return;
        }
        info!("Remote help ended");
        self.remote.helping = false;
        self.end_hands();
        self.remote.host = None;
        self.remote.force_capture = false;
        self.remote.deferred_damage = false;
        if let Some(tok) = self.remote.take_throttle_timer() {
            self.handle.remove(tok);
        }
        self.sync_remote_help_ui("");
        self.awake_changed();
        if self.remote.config_path.is_some() {
            self.reload_remote_config();
        }
    }

    #[inline]
    pub fn is_remote_help_active(&self) -> bool {
        self.remote.helping
    }

    /// Reloads `favor-remote.toml` live and reconciles VNC / `xrdp` bridge listeners.
    pub fn reload_remote_config(&mut self) {
        if self.remote.helping {
            return;
        }
        let Some(config_path) = self.remote.config_path.clone() else {
            return;
        };
        let cfg = RemoteVncConfig::load_from_path(&config_path);
        if let Some(host) = self.remote.host.as_mut() {
            let changed = host.reload_config_now();
            if changed {
                info!(
                    vnc_enabled = cfg.vnc_enabled,
                    vnc_port = cfg.vnc_port,
                    rdp_enabled = cfg.rdp_enabled,
                    "Reloaded remote desktop configuration"
                );
            }
            if !cfg.any_enabled() {
                self.remote.host = None;
                self.remote.force_capture = false;
                self.remote.deferred_damage = false;
                if let Some(tok) = self.remote.take_throttle_timer() {
                    self.handle.remove(tok);
                }
            }
        } else if cfg.any_enabled() {
            let (w, h) = self.primary_output_physical_size();
            self.remote.last_known_size = (w, h);
            let host = RemoteDesktopHost::start_with_options(
                w,
                h,
                config_path,
                self.remote.status_path.clone(),
                self.remote.bridge_port,
                self.remote.notifier.clone(),
            );
            info!(
                vnc_addr = ?host.public_addr(),
                rdp_bridge_addr = ?host.bridge_addr(),
                "Started remote desktop host"
            );
            self.remote.host = Some(host);
        }
    }

    /// Syncs the primary output's physical dimensions into the remote desktop host.
    pub fn sync_remote_output_size(&mut self) {
        let (w, h) = self.primary_output_physical_size();
        self.remote.set_dimensions(w, h);
    }

    /// Arms a one-shot calloop timer to capture deferred damage once the 15 fps cooldown expires.
    pub fn schedule_remote_throttle_timer(&mut self, delay: Duration) {
        if !self.remote.has_clients() || self.remote.has_throttle_timer() {
            return;
        }
        let timer = Timer::from_duration(delay.max(Duration::from_millis(1)));
        match self.handle.insert_source(timer, |_, _, data| {
            data.remote.on_throttle_timer_fired();
            TimeoutAction::Drop
        }) {
            Ok(token) => self.remote.set_throttle_timer(token),
            Err(err) => {
                warn!(%err, "Failed to schedule remote desktop throttle timer");
            }
        }
    }

    /// Drains queued remote pointer/keyboard events and injects them through the compositor's
    /// standard seat input pipeline (focus, hotkeys, and lock screen unlock).
    pub fn drain_remote_input(&mut self) -> usize {
        let events = self.remote.drain_input_events();
        if events.is_empty() {
            return 0;
        }
        let primary = self.primary_output();
        let output_name = primary.as_ref().map(Output::name).unwrap_or_default();
        let scale = primary
            .as_ref()
            .map(|o| o.current_scale().fractional_scale())
            .unwrap_or(1.0);
        let base_time_us = Duration::from(self.clock.now()).as_micros() as u64;

        let count = events.len();
        self.remote.draining = true;
        for (idx, ev) in events.into_iter().enumerate() {
            self.inject_remote_event(ev, &output_name, scale, base_time_us.saturating_add((idx as u64) * 1000));
        }
        self.remote.draining = false;
        count
    }

    /// One event from outside, on the primary output, through the way every key and click goes.
    pub fn inject_remote(&mut self, ev: RemoteInputEvent) {
        let name = self.primary_output().map(|o| o.name()).unwrap_or_default();
        let time_us = Duration::from(self.clock.now()).as_micros() as u64;
        self.inject_remote_event(ev, &name, 1.0, time_us);
    }

    /// Moves the pointer to `at`, or to the edge of the monitor when nothing is there.
    pub fn inject_pointer_at(&mut self, at: Point<f64, Logical>) {
        let here = self.pointer.current_location();
        let output = self.space.output_under(at).next().or_else(|| self.space.output_under(here).next()).cloned();
        let Some(output) = output.or_else(|| self.primary_output()) else { return };
        let Some(g) = self.space.output_geometry(&output) else { return };
        let within = |v: f64, start: i32, len: i32| (v - f64::from(start)).clamp(0.0, f64::from(len) - 1.0);
        let (x, y) = (within(at.x, g.loc.x, g.size.w), within(at.y, g.loc.y, g.size.h));
        let time_us = Duration::from(self.clock.now()).as_micros() as u64;
        self.inject_remote_event(RemoteInputEvent::PointerMotion { x, y }, &output.name(), 1.0, time_us);
    }

    /// Turns the wheel by 1/120 of a step.
    pub(crate) fn inject_scroll(&mut self, dx: f64, dy: f64) {
        let name = self.primary_output().map(|o| o.name()).unwrap_or_default();
        let time_us = Duration::from(self.clock.now()).as_micros() as u64;
        let event = RemoteAxisEvent { delta_x: dx / 8.0, delta_y: dy / 8.0, v120: Some((dx, dy)), time_us };
        self.process_input_event_windowed::<RemoteInputBackend>(InputEvent::PointerAxis { event }, &name);
    }

    fn inject_remote_event(&mut self, ev: RemoteInputEvent, output_name: &str, scale: f64, time_us: u64) {
        match ev {
            RemoteInputEvent::Key { code, pressed } => {
                let state = if pressed {
                    KeyState::Pressed
                } else {
                    KeyState::Released
                };
                self.process_input_event_windowed::<RemoteInputBackend>(
                    InputEvent::Keyboard {
                        event: RemoteKeyEvent {
                            code,
                            state,
                            time_us,
                        },
                    },
                    output_name,
                );
            }
            RemoteInputEvent::PointerMotion { x, y } => {
                self.process_input_event_windowed::<RemoteInputBackend>(
                    InputEvent::PointerMotionAbsolute {
                        event: RemoteAbsMotionEvent {
                            phys_x: x,
                            phys_y: y,
                            scale,
                            time_us,
                        },
                    },
                    output_name,
                );
            }
            RemoteInputEvent::PointerButton { button, pressed } => {
                let state = if pressed {
                    ButtonState::Pressed
                } else {
                    ButtonState::Released
                };
                self.process_input_event_windowed::<RemoteInputBackend>(
                    InputEvent::PointerButton {
                        event: RemoteButtonEvent {
                            code: button,
                            state,
                            time_us,
                        },
                    },
                    output_name,
                );
            }
            RemoteInputEvent::PointerScroll { delta_y } => {
                self.process_input_event_windowed::<RemoteInputBackend>(
                    InputEvent::PointerAxis {
                        event: RemoteAxisEvent { delta_x: 0.0, delta_y, v120: None, time_us },
                    },
                    output_name,
                );
            }
        }
    }

    /// Captures and publishes the primary output using `renderer` when remote clients are
    /// connected and either `has_damage` is true or a forced/initial capture is pending.
    /// Returns `true` if a frame was published to remote clients.
    pub fn capture_remote_frame_with_renderer<R>(
        &mut self,
        renderer: &mut R,
        output: &Output,
        has_damage: bool,
    ) -> bool
    where
        R: FavorRenderer + ScreenshotRenderer,
        R::TextureId: Clone + Send + Texture + 'static,
    {
        let is_primary = self
            .primary_output()
            .is_none_or(|primary| primary.name() == output.name());
        if !is_primary {
            return false;
        }
        let now = Instant::now();
        match self.remote.plan_capture(has_damage, now) {
            RemoteCapturePlan::Skip => false,
            RemoteCapturePlan::Defer(delay) => {
                self.schedule_remote_throttle_timer(delay);
                false
            }
            RemoteCapturePlan::CaptureNow => {
                let output_phys_size = output
                    .current_mode()
                    .map(|mode| output.current_transform().transform_size(mode.size))
                    .unwrap_or_default();
                let output_name = output.name();
                self.background.prepare_render(
                    renderer,
                    &mut self.shader_cache,
                    &output_name,
                    output_phys_size,
                );
                self.prepare_shell_render(output, renderer);
                let primary_name = self.shell_primary_output_name();
                let (elements, clear_color) = output_elements(
                    output,
                    &self.space,
                    &self.wm,
                    &self.session_lock,
                    &self.builtin_shell,
                    primary_name.as_deref(),
                    std::iter::empty(),
                    &mut self.background,
                    &mut self.shader_cache,
                    renderer,
                    self.show_window_preview,
                );
                if let Some(later) = self.remote.capture_beside(renderer, output, &elements, clear_color, now) {
                    if let Some(delay) = later {
                        self.schedule_remote_throttle_timer(delay);
                    }
                    return later.is_none();
                }
                match renderer.capture_output_rgba(output, &elements, clear_color) {
                    Ok((width, height, rgba)) => {
                        self.remote.publish_rgba(width, height, &rgba, now);
                        true
                    }
                    Err(err) => {
                        warn!(output = %output.name(), %err, "Failed to capture remote desktop frame");
                        self.remote.force_capture = false;
                        false
                    }
                }
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn plan_capture_skips_when_idle_or_no_clients_and_caps_at_15fps() {
        let mut remote = RemoteState::disabled();
        let t0 = Instant::now();

        // No host / no clients -> always Skip even with damage.
        assert_eq!(remote.plan_capture(true, t0), RemoteCapturePlan::Skip);
        assert!(!remote.needs_immediate_capture());

        // Start ephemeral host with 0 clients -> still Skip.
        let (host, addr) =
            RemoteDesktopHost::start_ephemeral(64, 64, String::new(), false, None).unwrap();
        remote.host = Some(host);
        assert_eq!(remote.plan_capture(true, t0), RemoteCapturePlan::Skip);

        // Connect a TCP client so has_clients() becomes true.
        let cli = std::net::TcpStream::connect(addr).unwrap();
        let deadline = Instant::now() + Duration::from_secs(1);
        while !remote.has_clients() && Instant::now() < deadline {
            std::thread::sleep(Duration::from_millis(5));
        }
        assert!(remote.has_clients());

        // No damage and no force_capture -> Skip (zero work while idle).
        assert_eq!(remote.plan_capture(false, t0), RemoteCapturePlan::Skip);

        // Damage while the client is busy with something else -> Skip, but it is remembered.
        assert_eq!(remote.plan_capture(true, t0), RemoteCapturePlan::Skip);
        assert!(!remote.needs_immediate_capture());
        assert!(remote.picture_asked());

        // Asked for -> CaptureNow.
        assert_eq!(remote.plan_capture(true, t0), RemoteCapturePlan::CaptureNow);
        remote.publish_rgba(64, 64, &vec![0u8; 64 * 64 * 4], t0);

        assert!(!remote.picture_asked(), "nothing new since the last picture");
        remote.force_capture = true;

        // Damage 16 ms later -> Defer(~51 ms), strictly respecting <= 15 fps.
        let defer = remote.plan_capture(true, t0 + Duration::from_millis(16));
        match defer {
            RemoteCapturePlan::Defer(d) => {
                assert!(d >= Duration::from_millis(50) && d <= Duration::from_millis(52));
            }
            other => panic!("expected Defer, got {other:?}"),
        }

        // Once 67 ms have elapsed, throttle timer fires -> force_capture -> CaptureNow.
        remote.on_throttle_timer_fired();
        assert!(remote.needs_immediate_capture());
        assert_eq!(
            remote.plan_capture(false, t0 + REMOTE_FRAME_INTERVAL),
            RemoteCapturePlan::CaptureNow
        );

        drop(cli);
    }

    #[test]
    fn remote_abs_motion_scales_physical_pixels_to_logical_coords() {
        let ev = RemoteAbsMotionEvent {
            phys_x: 960.0,
            phys_y: 540.0,
            scale: 1.5,
            time_us: 0,
        };
        assert!((ev.x_transformed(1280) - 640.0).abs() < 1e-6);
        assert!((ev.y_transformed(720) - 360.0).abs() < 1e-6);

        // Out-of-bounds physical coordinates clamp strictly inside logical output bounds.
        let edge = RemoteAbsMotionEvent {
            phys_x: 5000.0,
            phys_y: 5000.0,
            scale: 2.0,
            time_us: 0,
        };
        assert!(edge.x_transformed(960) < 960.0);
        assert!(edge.y_transformed(540) < 540.0);
    }
}
