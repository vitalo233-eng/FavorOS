//! Embedded Slint shell layers for ControlCenter, CalendarPopover, Osd, and Banner stack,
//! plus the shared `SystemStatus` snapshot fed from live Linux hardware/wireless state.

use std::cell::{Cell, RefCell};
use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::rc::Rc;
use std::time::{Duration, Instant};

use slint::platform::software_renderer::{PremultipliedRgbaColor, RepaintBufferType};
use slint::platform::WindowEvent;
use slint::{Color, ComponentHandle, Image, LogicalPosition, Model, ModelRc, SharedString, VecModel};
use smithay::backend::egl::{EGLContext, EGLDisplay};
use favor_config::Settings;

use crate::apps;
use crate::clock::{self, DateTime};
use crate::desktop::RectF;
use crate::gl_layer::GlLayer;
use crate::notify::{ActiveBanner, NotifyNote};
use crate::platform::{
    evdev_button_to_slint, init_platform, with_prepared_adapter, xkb_keysym_to_slint_text,
    LayerWindowAdapter,
};
use crate::topbar::SoftwareFrame;
use crate::ui::{
    BannerItem, BannerStackWindow, BtDeviceItem, CalendarPopoverWindow, ControlCenterWindow,
    DayCell, Icons, Notice, OsdWindow, ShellState, Theme, WifiNetItem,
};

/// Shadow padding around popovers, OSD, and banners inside their Slint windows.
pub const POPOVER_PAD_X: f32 = 32.0;
pub const POPOVER_PAD_TOP: f32 = 24.0;
pub const POPOVER_PAD_BOTTOM: f32 = 40.0;
/// Logical Y position of top-bar popovers (`ControlCenter`, `CalendarPopover`).
pub const POPOVER_TOP_Y: f32 = 42.0;
/// Bottom screen clearance kept below a height-clamped popover.
pub const POPOVER_BOTTOM_MARGIN: f32 = 12.0;
const MIN_POPOVER_HEIGHT: f32 = 120.0;
const MIN_BANNER_HEIGHT: f32 = 60.0;

const CONTROL_CENTER_WIDTH: f32 = 392.0;
const CALENDAR_POPOVER_WIDTH: f32 = 720.0;
const OSD_WIDTH: f32 = 300.0;
const OSD_HEIGHT: f32 = 54.0;
const BANNER_WIDTH: f32 = 380.0;
const MAX_POPOVER_NOTICES: usize = 6;
/// Stagger delay between consecutive notification cards during "Clear all".
pub const NOTICE_CLEAR_STAGGER_MS: u64 = 35;
/// Duration a single dismissed card stays in the model while sliding out & spring-collapsing
/// (45 ms lead + 240 ms collapse + 10 ms settle margin).
pub const NOTICE_DISMISS_DURATION_MS: u64 = 295;

/// Total visual duration of the staggered "Clear all" wave for `count` visible notifications.
pub fn notice_clear_all_duration(count: usize) -> Duration {
    if count == 0 {
        Duration::ZERO
    } else {
        Duration::from_millis(
            (count.saturating_sub(1) as u64) * NOTICE_CLEAR_STAGGER_MS + NOTICE_DISMISS_DURATION_MS,
        )
    }
}

/// Merges `target` notification IDs with currently `displayed` IDs while keeping `departing`
/// (mid-dismiss) cards in their original visual positions until their collapse animation ends.
pub fn merge_notice_display_ids(
    displayed: &[u32],
    target: &[u32],
    departing: &HashSet<u32>,
) -> Vec<u32> {
    let mut out = target.to_vec();
    for (old_idx, &dep_id) in displayed.iter().enumerate() {
        if !departing.contains(&dep_id) || out.contains(&dep_id) {
            continue;
        }
        let insert_pos = displayed[old_idx + 1..]
            .iter()
            .find_map(|after_id| out.iter().position(|id| id == after_id))
            .unwrap_or(out.len());
        out.insert(insert_pos, dep_id);
    }
    out
}

/// Maximum visible panel height for a top-bar popover inside an output of logical height `output_h`.
pub fn max_popover_panel_height(output_h: f32) -> f32 {
    (output_h - POPOVER_TOP_Y - POPOVER_BOTTOM_MARGIN).max(MIN_POPOVER_HEIGHT)
}

/// Resolves the target logical panel height from a Slint `preferred-height` measurement,
/// falling back to `fallback_h` when no valid measurement is available yet, and clamping to `max_h`.
pub fn resolve_popover_panel_height(
    measured_h: f32,
    fallback_h: f32,
    min_valid_h: f32,
    max_h: f32,
) -> f32 {
    let min_h = MIN_POPOVER_HEIGHT.min(min_valid_h.max(1.0));
    let limit = max_h.max(min_h);
    let raw = if measured_h.is_finite() && measured_h >= min_valid_h {
        measured_h.ceil()
    } else {
        fallback_h.ceil()
    };
    raw.clamp(min_h, limit)
}

/// Decides whether a popover/banner layer buffer must be resized for a new measured content height.
///
/// Clamps `measured_content_h` into `[min_panel_h, max_panel_h]` (so further growth beyond the
/// screen limit does not trigger redundant resizes once clamped) and returns `true` when the
/// resulting height differs from `current_panel_h` by at least 0.5 logical px.
pub fn popover_layer_needs_resize(
    current_panel_h: f32,
    measured_content_h: f32,
    min_panel_h: f32,
    max_panel_h: f32,
) -> bool {
    if !measured_content_h.is_finite() || measured_content_h <= 0.0 {
        return false;
    }
    let min_h = min_panel_h.max(1.0);
    let max_h = max_panel_h.max(min_h);
    let target_h = measured_content_h.ceil().clamp(min_h, max_h);
    (current_panel_h - target_h).abs() >= 0.5
}

/// Single scanned Wi-Fi network shown inside the quick-settings Wi-Fi drawer.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct WifiNetworkStatus {
    pub ssid: String,
    /// 1..=3 signal bars.
    pub signal_bars: i32,
    pub secured: bool,
    pub saved: bool,
    pub connected: bool,
    pub connecting: bool,
}

/// Single paired Bluetooth device shown inside the quick-settings Bluetooth drawer.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct BtDeviceStatus {
    pub mac: String,
    pub name: String,
    /// BlueZ icon hint (`audio-headphones`, `input-mouse`, `input-keyboard`, `input-gaming`, …).
    pub icon: String,
    pub connected: bool,
    pub battery: Option<u8>,
    pub busy: bool,
}

/// Live hardware/network/audio/DND state synchronized into `ShellState` across shell layers.
#[derive(Debug, Clone, PartialEq)]
pub struct SystemStatus {
    pub has_wifi: bool,
    pub wifi_on: bool,
    /// 0..=3 signal bars.
    pub wifi_signal: i32,
    pub wifi_ssid: String,
    /// Available Wi-Fi networks populated on demand when the Wi-Fi list is expanded.
    pub wifi_networks: Vec<WifiNetworkStatus>,
    pub wifi_scanning: bool,
    pub wifi_connecting_ssid: Option<String>,
    pub ethernet_connected: bool,
    pub ethernet_name: String,
    pub has_bt: bool,
    pub bt_on: bool,
    pub bt_device: String,
    /// Paired Bluetooth devices populated on demand when the Bluetooth list is expanded.
    pub bt_devices: Vec<BtDeviceStatus>,
    pub bt_scanning: bool,
    pub bt_busy_mac: Option<String>,
    /// Audio volume 0.0..=100.0.
    pub volume: f32,
    pub muted: bool,
    pub has_backlight: bool,
    /// Keyboard backlight (level, max level) when the laptop has one.
    pub kbd_light: Option<(u32, u32)>,
    /// Display brightness 0.0..=100.0.
    pub brightness: f32,
    /// `None` when the machine has no battery (e.g. desktop / VM) -> hides battery indicator.
    pub battery: Option<u8>,
    pub charging: bool,
    /// Estimated minutes until empty (discharging) or full (charging), rounded to 5; `None` unknown.
    pub battery_minutes: Option<u32>,
    pub dnd: bool,
    pub airplane: bool,
    /// 0 power saver, 1 balanced, 2 performance; `None` without a power profile backend.
    pub power_mode: Option<u8>,
    /// Audio outputs: (PipeWire node id, description, is default).
    pub sinks: Vec<(u32, String, bool)>,
    /// VPN: (connection name, 0 off / 1 busy / 2 connected); `None` when none is configured.
    pub vpn: Option<(String, i32)>,
}

impl Default for SystemStatus {
    fn default() -> Self {
        Self {
            has_wifi: false,
            wifi_on: false,
            wifi_signal: 0,
            wifi_ssid: String::new(),
            wifi_networks: Vec::new(),
            wifi_scanning: false,
            wifi_connecting_ssid: None,
            ethernet_connected: false,
            ethernet_name: String::new(),
            has_bt: false,
            bt_on: false,
            bt_device: String::new(),
            bt_devices: Vec::new(),
            bt_scanning: false,
            bt_busy_mac: None,
            volume: 50.0,
            muted: false,
            has_backlight: false,
            kbd_light: None,
            brightness: 80.0,
            battery: None,
            charging: false,
            battery_minutes: None,
            dnd: false,
            airplane: false,
            power_mode: None,
            vpn: None,
            sinks: Vec::new(),
        }
    }
}

/// Applies `SystemStatus` into a layer's `ShellState` global. Returns `true` if any field changed.
pub fn apply_system_status_to_shell_state(st: &ShellState<'_>, status: &SystemStatus) -> bool {
    let mut changed = false;
    let names: Vec<SharedString> = status.sinks.iter().map(|(_, d, _)| SharedString::from(d.as_str())).collect();
    let cur = status.sinks.iter().position(|(_, _, def)| *def).map(|i| i as i32).unwrap_or(-1);
    let model_names: Vec<SharedString> = (0..st.get_sinks().row_count()).filter_map(|i| st.get_sinks().row_data(i)).collect();
    if model_names != names {
        st.set_sinks(slint::ModelRc::new(slint::VecModel::from(names)));
        changed = true;
    }
    if st.get_sink_current() != cur {
        st.set_sink_current(cur);
        changed = true;
    }
    let (has_vpn, vpn_name, vpn_state) = match &status.vpn {
        Some((n, s)) => (true, n.as_str(), *s),
        None => (false, "", 0),
    };
    if st.get_has_vpn() != has_vpn || st.get_vpn_name().as_str() != vpn_name || st.get_vpn_state() != vpn_state {
        st.set_has_vpn(has_vpn);
        st.set_vpn_name(SharedString::from(vpn_name));
        st.set_vpn_state(vpn_state);
        changed = true;
    }
    let pm = status.power_mode.map(i32::from).unwrap_or(-1);
    if st.get_power_mode() != pm {
        st.set_power_mode(pm);
        changed = true;
    }

    if st.get_has_wifi() != status.has_wifi {
        st.set_has_wifi(status.has_wifi);
        changed = true;
    }
    if st.get_wifi_on() != status.wifi_on {
        st.set_wifi_on(status.wifi_on);
        changed = true;
    }
    let sig = status.wifi_signal.clamp(0, 3);
    if st.get_wifi_signal() != sig {
        st.set_wifi_signal(sig);
        changed = true;
    }
    if st.get_wifi_ssid().as_str() != status.wifi_ssid {
        st.set_wifi_ssid(SharedString::from(status.wifi_ssid.as_str()));
        changed = true;
    }
    let wifi_items: Vec<WifiNetItem> = status
        .wifi_networks
        .iter()
        .map(|n| WifiNetItem {
            ssid: SharedString::from(n.ssid.as_str()),
            bars: n.signal_bars.clamp(1, 3),
            secured: n.secured,
            saved: n.saved,
            connected: n.connected,
            connecting: n.connecting
                || status.wifi_connecting_ssid.as_deref() == Some(n.ssid.as_str()),
        })
        .collect();
    let cur_wifi: Vec<WifiNetItem> = (0..st.get_wifi_networks().row_count())
        .filter_map(|i| st.get_wifi_networks().row_data(i))
        .collect();
    if cur_wifi != wifi_items {
        st.set_wifi_networks(ModelRc::new(VecModel::from(wifi_items)));
        changed = true;
    }
    if st.get_wifi_scanning() != status.wifi_scanning {
        st.set_wifi_scanning(status.wifi_scanning);
        changed = true;
    }
    if st.get_ethernet_connected() != status.ethernet_connected {
        st.set_ethernet_connected(status.ethernet_connected);
        changed = true;
    }
    if st.get_ethernet_name().as_str() != status.ethernet_name {
        st.set_ethernet_name(SharedString::from(status.ethernet_name.as_str()));
        changed = true;
    }
    if st.get_has_bt() != status.has_bt {
        st.set_has_bt(status.has_bt);
        changed = true;
    }
    if st.get_bt_on() != status.bt_on {
        st.set_bt_on(status.bt_on);
        changed = true;
    }
    if st.get_bt_device().as_str() != status.bt_device {
        st.set_bt_device(SharedString::from(status.bt_device.as_str()));
        changed = true;
    }
    let bt_items: Vec<BtDeviceItem> = status
        .bt_devices
        .iter()
        .map(|d| BtDeviceItem {
            mac: SharedString::from(d.mac.as_str()),
            name: SharedString::from(d.name.as_str()),
            icon: SharedString::from(d.icon.as_str()),
            connected: d.connected,
            battery: d.battery.map(|b| i32::from(b.min(100))).unwrap_or(-1),
            busy: d.busy || status.bt_busy_mac.as_deref() == Some(d.mac.as_str()),
        })
        .collect();
    let cur_bt: Vec<BtDeviceItem> = (0..st.get_bt_devices().row_count())
        .filter_map(|i| st.get_bt_devices().row_data(i))
        .collect();
    if cur_bt != bt_items {
        st.set_bt_devices(ModelRc::new(VecModel::from(bt_items)));
        changed = true;
    }
    if st.get_bt_scanning() != status.bt_scanning {
        st.set_bt_scanning(status.bt_scanning);
        changed = true;
    }
    let vol = status.volume.clamp(0.0, 100.0);
    if (st.get_volume() - vol).abs() > 0.2 {
        st.set_volume(vol);
        changed = true;
    }
    if st.get_muted() != status.muted {
        st.set_muted(status.muted);
        changed = true;
    }
    let (kl, km) = status.kbd_light.map(|(l, m)| (l.min(m), m)).unwrap_or((0, 0));
    if st.get_kbd_light_max() != km as i32 {
        st.set_kbd_light_max(km as i32);
        changed = true;
    }
    let kpct = if km > 0 { kl as f32 * 100.0 / km as f32 } else { 0.0 };
    if (st.get_kbd_light() - kpct).abs() > 0.5 {
        st.set_kbd_light(kpct);
        changed = true;
    }
    if st.get_has_backlight() != status.has_backlight {
        st.set_has_backlight(status.has_backlight);
        changed = true;
    }
    let br = status.brightness.clamp(0.0, 100.0);
    if (st.get_brightness() - br).abs() > 0.2 {
        st.set_brightness(br);
        changed = true;
    }
    let bat = status.battery.map(|b| i32::from(b.min(100))).unwrap_or(-1);
    if st.get_battery() != bat {
        st.set_battery(bat);
        changed = true;
    }
    if st.get_charging() != status.charging {
        st.set_charging(status.charging);
        changed = true;
    }
    let mins = status.battery_minutes.map(|m| m.min(99 * 60) as i32).unwrap_or(-1);
    if st.get_battery_minutes() != mins {
        st.set_battery_minutes(mins);
        changed = true;
    }
    if st.get_dnd() != status.dnd {
        st.set_dnd(status.dnd);
        changed = true;
    }
    if st.get_airplane() != status.airplane {
        st.set_airplane(status.airplane);
        changed = true;
    }

    changed
}

// ---------------------------------------------------------------------------
// ControlCenterLayer
// ---------------------------------------------------------------------------

/// User actions emitted by `ControlCenter`.
#[derive(Debug, Clone, PartialEq)]
pub enum ControlAction {
    ToggleWifi,
    WifiDrawerOpened,
    WifiRescan,
    WifiConnect { ssid: String, password: String },
    OpenWifiSettings,
    ToggleBt,
    BtDrawerOpened,
    BtRescan,
    ToggleBtDevice { mac: String, connect: bool },
    OpenBtSettings,
    /// Inline Wi-Fi password field opened (`true`) or dismissed (`false`); routes keyboard focus.
    PasswordInputActive(bool),
    ToggleDnd,
    ToggleTheme,
    ToggleAirplane,
    CyclePowerMode,
    ToggleNightLight,
    ToggleVpn,
    /// Index into `SystemStatus::sinks`.
    SelectSink(usize),
    Screenshot,
    ToggleRecord,
    SetVolume(f32),
    ToggleMute,
    SetBrightness(f32),
    /// Keyboard backlight slider, 0.0..=100.0 (snapped to the hardware's levels).
    SetKbdLight(f32),
    OpenSettings,
    Lock,
    PowerMenu,
}

/// Embedded Slint `ControlCenterWindow` layer supporting GPU (FemtoVG) and software rendering.
pub struct ControlCenterLayer {
    component: ControlCenterWindow,
    adapter: Rc<LayerWindowAdapter>,
    actions: Rc<RefCell<Vec<ControlAction>>>,
    open: bool,
    has_backlight: bool,
    has_kbd_light: bool,
    has_vpn: bool,
    has_rendered: bool,
    output_w: f32,
    output_h: f32,
    scale: f32,
    panel_rect: RectF,
    window_rect: RectF,
    last_pointer: Cell<LogicalPosition>,
    pointer_inside: Cell<bool>,
    pointer_pressed: Cell<bool>,
    sw_buf: Vec<PremultipliedRgbaColor>,
    sw_rgba: Vec<u8>,
}

impl ControlCenterLayer {
    pub fn new_gl(
        display: &EGLDisplay,
        share: &EGLContext,
        output_w: u32,
        output_h: u32,
        scale: f32,
        settings: &Settings,
    ) -> Result<Self, String> {
        init_platform()?;
        let scale = sanitize_scale(scale);
        let init_w = (CONTROL_CENTER_WIDTH + 2.0 * POPOVER_PAD_X).ceil() as u32;
        let init_h = (360.0 + POPOVER_PAD_TOP + POPOVER_PAD_BOTTOM).ceil() as u32;
        let pw = ((init_w as f32) * scale).round().max(1.0) as u32;
        let ph = ((init_h as f32) * scale).round().max(1.0) as u32;
        let gl = GlLayer::new(display, share, pw, ph)?;
        let adapter = LayerWindowAdapter::new_gl(gl, scale)?;
        Self::finish_init(adapter, output_w, output_h, scale, settings)
    }

    pub fn new_software(
        output_w: u32,
        output_h: u32,
        scale: f32,
        settings: &Settings,
    ) -> Result<Self, String> {
        init_platform()?;
        let scale = sanitize_scale(scale);
        let init_w = (CONTROL_CENTER_WIDTH + 2.0 * POPOVER_PAD_X).ceil() as u32;
        let init_h = (360.0 + POPOVER_PAD_TOP + POPOVER_PAD_BOTTOM).ceil() as u32;
        let adapter =
            LayerWindowAdapter::new_software(init_w, init_h, scale, RepaintBufferType::ReusedBuffer);
        Self::finish_init(adapter, output_w, output_h, scale, settings)
    }

    fn finish_init(
        adapter: Rc<LayerWindowAdapter>,
        output_w: u32,
        output_h: u32,
        scale: f32,
        settings: &Settings,
    ) -> Result<Self, String> {
        let component = with_prepared_adapter(adapter.clone(), ControlCenterWindow::new)
            .map_err(|e| format!("ControlCenterWindow::new failed: {e}"))?;
        let actions = Rc::new(RefCell::new(Vec::new()));

        macro_rules! bind_cb {
            ($on:ident, $act:expr) => {{
                let q = actions.clone();
                component.$on(move || q.borrow_mut().push($act));
            }};
        }
        bind_cb!(on_wifi_toggled, ControlAction::ToggleWifi);
        bind_cb!(on_wifi_drawer_opened, ControlAction::WifiDrawerOpened);
        bind_cb!(on_wifi_rescan, ControlAction::WifiRescan);
        bind_cb!(on_open_wifi_settings, ControlAction::OpenWifiSettings);
        {
            let q = actions.clone();
            component.on_wifi_connect(move |ssid, password| {
                q.borrow_mut().push(ControlAction::WifiConnect {
                    ssid: ssid.to_string(),
                    password: password.to_string(),
                });
            });
        }
        bind_cb!(on_bt_toggled, ControlAction::ToggleBt);
        bind_cb!(on_bt_drawer_opened, ControlAction::BtDrawerOpened);
        bind_cb!(on_bt_rescan, ControlAction::BtRescan);
        bind_cb!(on_open_bt_settings, ControlAction::OpenBtSettings);
        {
            let q = actions.clone();
            component.on_bt_device_toggled(move |mac, connect| {
                q.borrow_mut().push(ControlAction::ToggleBtDevice {
                    mac: mac.to_string(),
                    connect,
                });
            });
        }
        {
            let q = actions.clone();
            component.on_password_input_active(move |active| {
                q.borrow_mut().push(ControlAction::PasswordInputActive(active));
            });
        }
        bind_cb!(on_dnd_toggled, ControlAction::ToggleDnd);
        bind_cb!(on_theme_toggled, ControlAction::ToggleTheme);
        bind_cb!(on_airplane_toggled, ControlAction::ToggleAirplane);
        bind_cb!(on_screenshot, ControlAction::Screenshot);
        bind_cb!(on_power_mode_clicked, ControlAction::CyclePowerMode);
        {
            let q = actions.clone();
            component.on_sink_selected(move |i| {
                if i >= 0 {
                    q.borrow_mut().push(ControlAction::SelectSink(i as usize));
                }
            });
        }
        bind_cb!(on_night_light_toggled, ControlAction::ToggleNightLight);
        bind_cb!(on_vpn_toggled, ControlAction::ToggleVpn);
        bind_cb!(on_record_toggled, ControlAction::ToggleRecord);
        bind_cb!(on_mute_toggled, ControlAction::ToggleMute);
        bind_cb!(on_open_settings, ControlAction::OpenSettings);
        bind_cb!(on_lock, ControlAction::Lock);
        bind_cb!(on_power_menu, ControlAction::PowerMenu);
        {
            let q = actions.clone();
            component.on_volume_changed(move |v| {
                q.borrow_mut().push(ControlAction::SetVolume(v.clamp(0.0, 100.0)));
            });
        }
        {
            let q = actions.clone();
            component.on_brightness_changed(move |v| {
                q.borrow_mut().push(ControlAction::SetBrightness(v.clamp(5.0, 100.0)));
            });
        }
        {
            let q = actions.clone();
            component.on_kbd_light_changed(move |v| {
                q.borrow_mut().push(ControlAction::SetKbdLight(v.clamp(0.0, 100.0)));
            });
        }

        let st = component.global::<ShellState>();
        apply_system_status_to_shell_state(&st, &SystemStatus::default());

        component
            .show()
            .map_err(|e| format!("ControlCenterWindow::show failed: {e}"))?;

        let mut layer = Self {
            component,
            adapter,
            actions,
            open: false,
            has_backlight: false,
            has_kbd_light: false,
            has_vpn: false,
            has_rendered: false,
            output_w: output_w.max(1) as f32,
            output_h: output_h.max(1) as f32,
            scale,
            panel_rect: RectF::new(0.0, POPOVER_TOP_Y, CONTROL_CENTER_WIDTH, 484.0),
            window_rect: RectF::new(0.0, 0.0, CONTROL_CENTER_WIDTH + 2.0 * POPOVER_PAD_X, 548.0),
            last_pointer: Cell::new(LogicalPosition::new(0.0, 0.0)),
            pointer_inside: Cell::new(false),
            pointer_pressed: Cell::new(false),
            sw_buf: Vec::new(),
            sw_rgba: Vec::new(),
        };
        layer.apply_settings(settings);
        layer.recompute_layout(true);
        Ok(layer)
    }

    pub fn is_open(&self) -> bool {
        self.open
    }

    pub fn is_pointer_pressed(&self) -> bool {
        self.open && self.pointer_pressed.get()
    }

    /// Visible glass popover rectangle in output-local logical coordinates.
    pub fn panel_rect(&self) -> RectF {
        self.panel_rect
    }

    /// Shadow-padded window rectangle in output-local logical coordinates.
    pub fn window_rect(&self) -> RectF {
        self.window_rect
    }

    pub fn physical_size(&self) -> (u32, u32) {
        self.adapter.physical_size()
    }

    /// Applies dark mode, accent colour, and animation settings through the shared helper.
    pub fn apply_theme(&mut self, theme: crate::ShellTheme) -> bool {
        let changed = crate::apply_theme_to_global(&self.component.global::<Theme>(), theme);
        if changed && self.open {
            self.adapter.request_redraw_now();
        }
        changed
    }

    /// Current `Theme.accent` colour applied to this layer as `[r, g, b]`.
    pub fn theme_accent_rgb(&self) -> [u8; 3] {
        crate::theme_accent_rgb(&self.component.global::<Theme>())
    }

    /// Night light tile state (on now, manually or by schedule).
    pub fn set_night_light(&mut self, on: bool) {
        let st = self.component.global::<ShellState>();
        if st.get_night_light() != on {
            st.set_night_light(on);
            self.adapter.request_redraw_now();
        }
    }

    pub fn apply_settings(&mut self, settings: &Settings) {
        favor_ui::apply_language(&settings.locale.language);
        let _ = crate::apply_theme_to_global(
            &self.component.global::<Theme>(),
            crate::ShellTheme::from_settings(settings),
        );
        let st = self.component.global::<ShellState>();
        if st.get_show_battery_percent() != settings.panel.show_battery_percent {
            st.set_show_battery_percent(settings.panel.show_battery_percent);
        }
        self.recompute_layout(false);
        if self.open {
            self.adapter.request_redraw_now();
        }
    }

    /// Pushes live `SystemStatus` into this layer's `ShellState`.
    pub fn apply_system_status(&mut self, status: &SystemStatus) -> bool {
        let st = self.component.global::<ShellState>();
        let changed = apply_system_status_to_shell_state(&st, status);
        let kbd = status.kbd_light.is_some_and(|(_, m)| m > 1);
        let vpn = status.vpn.is_some();
        let rows_changed = self.has_backlight != status.has_backlight
            || self.has_kbd_light != kbd
            || self.has_vpn != vpn;
        self.has_backlight = status.has_backlight;
        self.has_kbd_light = kbd;
        self.has_vpn = vpn;
        if changed || rows_changed {
            self.recompute_layout(false);
        }
        if changed && self.open {
            self.adapter.request_redraw_now();
        }
        changed
    }

    /// Updates the screen-recording tile state ("Screen recording" / "Stop recording" + timer).
    pub fn set_recording(&mut self, active: bool, elapsed_secs: u64) -> bool {
        let st = self.component.global::<ShellState>();
        let time_str = crate::topbar::format_recording_elapsed(elapsed_secs);
        let mut changed = false;
        if st.get_recording() != active {
            st.set_recording(active);
            changed = true;
        }
        if active && st.get_recording_time().as_str() != time_str {
            st.set_recording_time(SharedString::from(time_str));
            changed = true;
        }
        if changed && self.open {
            self.adapter.request_redraw_now();
        }
        changed
    }

    pub fn resize_output(&mut self, output_w: u32, output_h: u32, scale: f32) -> bool {
        let ow = output_w.max(1) as f32;
        let oh = output_h.max(1) as f32;
        let sc = sanitize_scale(scale);
        let changed = (self.output_w - ow).abs() > 0.5
            || (self.output_h - oh).abs() > 0.5
            || (self.scale - sc).abs() > 1e-4;
        self.output_w = ow;
        self.output_h = oh;
        self.scale = sc;
        if changed {
            self.recompute_layout(false);
        }
        changed
    }

    pub fn open(&mut self) {
        self.open = true;
        self.pointer_pressed.set(false);
        self.actions.borrow_mut().clear();
        self.component.set_expanded_drawer(0);
        self.component.set_pending_wifi_ssid(SharedString::new());
        self.component.set_wifi_password(SharedString::new());
        self.component.set_show_wifi_password(false);
        self.component.set_sinks_open(false);
        self.recompute_layout(false);
        self.adapter.request_redraw_now();
    }

    pub fn close(&mut self) {
        if self.open {
            self.open = false;
            self.pointer_pressed.set(false);
            self.component.set_expanded_drawer(0);
            self.component.set_pending_wifi_ssid(SharedString::new());
            self.component.set_wifi_password(SharedString::new());
            self.component.set_show_wifi_password(false);
            self.component.set_sinks_open(false);
            self.on_pointer_leave();
            self.actions.borrow_mut().clear();
        }
    }

    /// Currently expanded inline drawer (`0` none, `1` Wi-Fi, `2` Bluetooth).
    pub fn expanded_drawer(&self) -> i32 {
        self.component.get_expanded_drawer()
    }

    /// Programmatically sets the expanded inline drawer (`0` none, `1` Wi-Fi, `2` Bluetooth).
    pub fn set_expanded_drawer(&mut self, drawer: i32) {
        let clamped = drawer.clamp(0, 2);
        if self.component.get_expanded_drawer() != clamped {
            self.component.set_expanded_drawer(clamped);
            if clamped != 1 {
                self.component.set_pending_wifi_ssid(SharedString::new());
                self.component.set_wifi_password(SharedString::new());
                self.component.set_show_wifi_password(false);
            }
            self.adapter.request_redraw_now();
        }
    }

    /// True while the inline Wi-Fi password field is visible and expects keyboard input.
    pub fn is_password_input_active(&self) -> bool {
        self.open
            && self.component.get_expanded_drawer() == 1
            && !self.component.get_pending_wifi_ssid().is_empty()
    }

    /// Collapses an active password prompt or expanded list on Escape.
    /// Returns `true` if something inside the panel was collapsed (keeping the panel open),
    /// or `false` if nothing was expanded so the caller may close the panel itself.
    pub fn collapse_on_escape(&mut self) -> bool {
        if !self.open {
            return false;
        }
        if !self.component.get_pending_wifi_ssid().is_empty() {
            self.component.set_pending_wifi_ssid(SharedString::new());
            self.component.set_wifi_password(SharedString::new());
            self.component.set_show_wifi_password(false);
            self.actions
                .borrow_mut()
                .push(ControlAction::PasswordInputActive(false));
            self.adapter.request_redraw_now();
            return true;
        }
        if self.component.get_expanded_drawer() != 0 {
            self.component.set_expanded_drawer(0);
            self.adapter.request_redraw_now();
            return true;
        }
        if self.component.get_sinks_open() {
            self.component.set_sinks_open(false);
            self.adapter.request_redraw_now();
            return true;
        }
        false
    }

    /// Delivers keyboard input (e.g. typing into the inline Wi-Fi password field).
    pub fn on_key(&mut self, keysym: u32, utf8: Option<&str>, pressed: bool) {
        if !self.open {
            return;
        }
        if let Some(text) = xkb_keysym_to_slint_text(keysym, utf8) {
            let ev = if pressed {
                WindowEvent::KeyPressed { text }
            } else {
                WindowEvent::KeyReleased { text }
            };
            let _ = self.adapter.dispatch_event(ev);
        }
    }

    fn estimated_panel_height(&self) -> f32 {
        // 28 padding + 342 tiles (+8 with VPN) + 24 inter-section gaps + 52 volume box + 38 footer.
        484.0
            + if self.has_vpn { 8.0 } else { 0.0 }
            + if self.has_backlight { 38.0 } else { 0.0 }
            + if self.has_kbd_light { 38.0 } else { 0.0 }
    }

    fn apply_panel_height(&mut self, panel_h: f32, initial: bool) {
        let max_h = max_popover_panel_height(self.output_h);
        let clamped_h = panel_h.ceil().clamp(MIN_POPOVER_HEIGHT, max_h);
        let px = (self.output_w - CONTROL_CENTER_WIDTH - 10.0).max(8.0);
        let py = POPOVER_TOP_Y;
        let win_w = (CONTROL_CENTER_WIDTH + 2.0 * POPOVER_PAD_X).ceil();
        let win_h = (clamped_h + POPOVER_PAD_TOP + POPOVER_PAD_BOTTOM).ceil();

        self.panel_rect = RectF::new(px, py, CONTROL_CENTER_WIDTH, clamped_h);
        self.window_rect = RectF::new(px - POPOVER_PAD_X, py - POPOVER_PAD_TOP, win_w, win_h);
        if initial {
            self.adapter
                .sync_initial_geometry(win_w as u32, win_h as u32, self.scale);
        } else {
            self.adapter
                .set_logical_size_and_scale(win_w as u32, win_h as u32, self.scale);
        }
    }

    fn recompute_layout(&mut self, initial: bool) {
        let est_h = self.estimated_panel_height();
        let measured = self.component.get_panel_height();
        let max_h = max_popover_panel_height(self.output_h);
        // Before the first render, Slint has not instantiated `if` conditionals yet, so `measured`
        // can under-report the real height; take at least `est_h` until the first render pass.
        let panel_h = if self.has_rendered {
            resolve_popover_panel_height(measured, est_h, 200.0, max_h)
        } else {
            let best = if measured.is_finite() && measured >= 200.0 {
                measured.max(est_h)
            } else {
                est_h
            };
            best.ceil().clamp(MIN_POPOVER_HEIGHT, max_h)
        };
        self.apply_panel_height(panel_h, initial);
    }

    /// Re-checks `ControlCenter`'s live `preferred-height` and resizes the layer when it changed.
    /// Returns `true` if the layer size was updated.
    pub fn sync_content_size(&mut self) -> bool {
        if !self.has_rendered {
            return false;
        }
        let measured = self.component.get_panel_height();
        if !measured.is_finite() || measured < 200.0 {
            return false;
        }
        let max_h = max_popover_panel_height(self.output_h);
        if !popover_layer_needs_resize(self.panel_rect.h, measured, MIN_POPOVER_HEIGHT, max_h) {
            return false;
        }
        self.apply_panel_height(measured, false);
        true
    }

    /// Delivers mouse wheel / touchpad scroll delta at the last pointer position.
    pub fn on_pointer_scroll(&self, delta_x: f32, delta_y: f32) {
        if !self.open {
            return;
        }
        let position = self.last_pointer.get();
        let _ = self.adapter.dispatch_event(WindowEvent::PointerScrolled {
            position,
            delta_x,
            delta_y,
        });
    }

    pub fn on_pointer_motion(&self, local_x: f32, local_y: f32) {
        if !self.open {
            return;
        }
        let pos = LogicalPosition::new(local_x, local_y);
        self.last_pointer.set(pos);
        self.pointer_inside.set(true);
        let _ = self
            .adapter
            .dispatch_event(WindowEvent::PointerMoved { position: pos });
    }

    pub fn on_pointer_leave(&self) {
        if self.pointer_inside.replace(false) {
            let _ = self.adapter.dispatch_event(WindowEvent::PointerExited);
        }
    }

    pub fn on_pointer_button(&self, evdev_button: u32, pressed: bool) {
        if !self.open {
            return;
        }
        if evdev_button == 0x110 {
            self.pointer_pressed.set(pressed);
        }
        let position = self.last_pointer.get();
        let button = evdev_button_to_slint(evdev_button);
        let event = if pressed {
            WindowEvent::PointerPressed { position, button }
        } else {
            WindowEvent::PointerReleased { position, button }
        };
        let _ = self.adapter.dispatch_event(event);
    }

    pub fn take_actions(&self) -> Vec<ControlAction> {
        std::mem::take(&mut *self.actions.borrow_mut())
    }

    pub fn needs_redraw(&self) -> bool {
        self.open && self.adapter.needs_redraw()
    }

    pub fn has_active_animations(&self) -> bool {
        self.open && self.adapter.has_active_animations()
    }

    pub fn force_redraw(&self) {
        self.adapter.request_redraw_now();
    }

    pub fn gl_layer(&self) -> Option<&Rc<GlLayer>> {
        self.adapter.gl_layer()
    }

    pub fn render_gl_if_needed(&mut self) -> Result<Option<u64>, String> {
        if !self.open {
            return Ok(None);
        }
        // The GL texture must not be reallocated here: the compositor still holds the
        // imported one. A height change found after drawing is applied by the caller
        // (`sync_content_size`, then a render with `resized`), which re-imports it.
        let r = self.adapter.render_gl_if_needed()?;
        if r.is_some() {
            self.has_rendered = true;
        }
        Ok(r)
    }

    pub fn render_software_if_needed(&mut self) -> Option<SoftwareFrame<'_>> {
        if !self.open {
            return None;
        }
        if self.has_rendered {
            self.sync_content_size();
        }
        let mut damage = render_software_into(&self.adapter, &mut self.sw_buf, &mut self.sw_rgba)?;
        self.has_rendered = true;
        if self.sync_content_size() {
            damage = render_software_into(&self.adapter, &mut self.sw_buf, &mut self.sw_rgba)?;
        }
        let (phys_w, phys_h) = self.adapter.physical_size();
        Some(SoftwareFrame {
            width: phys_w,
            height: phys_h,
            rgba: &self.sw_rgba,
            damage,
        })
    }
}

// ---------------------------------------------------------------------------
// CalendarLayer
// ---------------------------------------------------------------------------

/// User actions emitted by `CalendarPopover`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum CalendarAction {
    ClearNotices,
    DismissNotice(u32),
    OpenNotice(u32),
}

struct CalendarNoticeState {
    model: Rc<VecModel<Notice>>,
    displayed_ids: Vec<u32>,
    departing: HashMap<u32, Instant>,
    clear_anim_until: Option<Instant>,
    open: bool,
    animations: bool,
}

impl CalendarNoticeState {
    fn earliest_deadline(&self) -> Option<Instant> {
        let dep_min = self.departing.values().copied().min();
        match (self.clear_anim_until, dep_min) {
            (Some(a), Some(b)) => Some(a.min(b)),
            (a, b) => a.or(b),
        }
    }

    fn flush_expired(&mut self, now: Instant) -> bool {
        let mut changed = false;
        if self.clear_anim_until.is_some_and(|until| now >= until) {
            self.clear_anim_until = None;
            self.departing.clear();
            while self.model.row_count() > 0 {
                self.model.remove(0);
            }
            if !self.displayed_ids.is_empty() {
                self.displayed_ids.clear();
                changed = true;
            }
        }
        if !self.departing.is_empty() {
            let expired: Vec<u32> = self
                .departing
                .iter()
                .filter_map(|(&id, &until)| (now >= until).then_some(id))
                .collect();
            for id in expired {
                self.departing.remove(&id);
                if let Some(pos) = self.displayed_ids.iter().position(|&x| x == id) {
                    self.displayed_ids.remove(pos);
                    if pos < self.model.row_count() {
                        self.model.remove(pos);
                    }
                    changed = true;
                }
            }
        }
        changed
    }
}

fn schedule_calendar_cleanup_timer(
    state: &Rc<RefCell<CalendarNoticeState>>,
    timer: &Rc<slint::Timer>,
    adapter: &Rc<LayerWindowAdapter>,
) {
    let deadline = state.borrow().earliest_deadline();
    let Some(deadline) = deadline else {
        timer.stop();
        return;
    };
    let delay = deadline
        .saturating_duration_since(Instant::now())
        .max(Duration::from_millis(1));
    let state_cb = state.clone();
    let timer_cb = timer.clone();
    let adapter_cb = adapter.clone();
    timer.start(slint::TimerMode::SingleShot, delay, move || {
        let changed = state_cb.borrow_mut().flush_expired(Instant::now());
        schedule_calendar_cleanup_timer(&state_cb, &timer_cb, &adapter_cb);
        if changed {
            adapter_cb.request_redraw_now();
        }
    });
}

/// Embedded Slint `CalendarPopoverWindow` layer (notification history + localized month calendar).
pub struct CalendarLayer {
    component: CalendarPopoverWindow,
    adapter: Rc<LayerWindowAdapter>,
    actions: Rc<RefCell<Vec<CalendarAction>>>,
    nav_delta: Rc<Cell<i32>>,
    notice_state: Rc<RefCell<CalendarNoticeState>>,
    cleanup_timer: Rc<slint::Timer>,
    data_dirs: Vec<PathBuf>,
    icon_cache: HashMap<String, Image>,
    open: bool,
    has_rendered: bool,
    lang: String,
    timezone: String,
    clock_24h: bool,
    view_year: i32,
    view_month: u32,
    today: DateTime,
    cached_notes: Vec<NotifyNote>,
    output_w: f32,
    output_h: f32,
    scale: f32,
    panel_rect: RectF,
    window_rect: RectF,
    last_pointer: Cell<LogicalPosition>,
    pointer_inside: Cell<bool>,
    pointer_pressed: Cell<bool>,
    sw_buf: Vec<PremultipliedRgbaColor>,
    sw_rgba: Vec<u8>,
}

impl CalendarLayer {
    pub fn new_gl(
        display: &EGLDisplay,
        share: &EGLContext,
        output_w: u32,
        output_h: u32,
        scale: f32,
        favor_root: &Path,
        settings: &Settings,
    ) -> Result<Self, String> {
        init_platform()?;
        let scale = sanitize_scale(scale);
        let init_w = (CALENDAR_POPOVER_WIDTH + 2.0 * POPOVER_PAD_X).ceil() as u32;
        let init_h = (360.0 + POPOVER_PAD_TOP + POPOVER_PAD_BOTTOM).ceil() as u32;
        let pw = ((init_w as f32) * scale).round().max(1.0) as u32;
        let ph = ((init_h as f32) * scale).round().max(1.0) as u32;
        let gl = GlLayer::new(display, share, pw, ph)?;
        let adapter = LayerWindowAdapter::new_gl(gl, scale)?;
        Self::finish_init(adapter, output_w, output_h, scale, favor_root, settings)
    }

    pub fn new_software(
        output_w: u32,
        output_h: u32,
        scale: f32,
        favor_root: &Path,
        settings: &Settings,
    ) -> Result<Self, String> {
        init_platform()?;
        let scale = sanitize_scale(scale);
        let init_w = (CALENDAR_POPOVER_WIDTH + 2.0 * POPOVER_PAD_X).ceil() as u32;
        let init_h = (360.0 + POPOVER_PAD_TOP + POPOVER_PAD_BOTTOM).ceil() as u32;
        let adapter =
            LayerWindowAdapter::new_software(init_w, init_h, scale, RepaintBufferType::ReusedBuffer);
        Self::finish_init(adapter, output_w, output_h, scale, favor_root, settings)
    }

    fn finish_init(
        adapter: Rc<LayerWindowAdapter>,
        output_w: u32,
        output_h: u32,
        scale: f32,
        favor_root: &Path,
        settings: &Settings,
    ) -> Result<Self, String> {
        let component = with_prepared_adapter(adapter.clone(), CalendarPopoverWindow::new)
            .map_err(|e| format!("CalendarPopoverWindow::new failed: {e}"))?;
        let actions = Rc::new(RefCell::new(Vec::new()));
        let nav_delta = Rc::new(Cell::new(0));
        let init_model = Rc::new(VecModel::<Notice>::default());
        component.set_notices(ModelRc::from(init_model.clone()));
        let notice_state = Rc::new(RefCell::new(CalendarNoticeState {
            model: init_model,
            displayed_ids: Vec::new(),
            departing: HashMap::new(),
            clear_anim_until: None,
            open: false,
            animations: settings.appearance.animations,
        }));
        let cleanup_timer = Rc::new(slint::Timer::default());

        {
            let nav = nav_delta.clone();
            component.on_prev_month(move || nav.set(nav.get() - 1));
        }
        {
            let nav = nav_delta.clone();
            component.on_next_month(move || nav.set(nav.get() + 1));
        }
        {
            let q = actions.clone();
            let st = notice_state.clone();
            let tm = cleanup_timer.clone();
            let ad = adapter.clone();
            component.on_clear_notices(move || {
                let mut need_timer = false;
                {
                    let mut guard = st.borrow_mut();
                    if guard.open && guard.animations && !guard.displayed_ids.is_empty() {
                        let dur = notice_clear_all_duration(guard.displayed_ids.len());
                        guard.clear_anim_until = Some(Instant::now() + dur);
                        guard.departing.clear();
                        need_timer = true;
                    } else {
                        guard.clear_anim_until = None;
                        guard.departing.clear();
                    }
                }
                if need_timer {
                    schedule_calendar_cleanup_timer(&st, &tm, &ad);
                }
                q.borrow_mut().push(CalendarAction::ClearNotices);
            });
        }
        {
            let q = actions.clone();
            let st = notice_state.clone();
            let tm = cleanup_timer.clone();
            let ad = adapter.clone();
            component.on_dismiss(move |idx| {
                if idx >= 0 {
                    let mut dismissed_id = None;
                    let mut need_timer = false;
                    {
                        let mut guard = st.borrow_mut();
                        if let Some(&id) = guard.displayed_ids.get(idx as usize) {
                            dismissed_id = Some(id);
                            if guard.open && guard.animations && guard.clear_anim_until.is_none() {
                                guard.departing.insert(
                                    id,
                                    Instant::now() + Duration::from_millis(NOTICE_DISMISS_DURATION_MS),
                                );
                                need_timer = true;
                            }
                        }
                    }
                    if need_timer {
                        schedule_calendar_cleanup_timer(&st, &tm, &ad);
                    }
                    if let Some(id) = dismissed_id {
                        q.borrow_mut().push(CalendarAction::DismissNotice(id));
                    }
                }
            });
        }
        {
            let q = actions.clone();
            let st = notice_state.clone();
            component.on_open_notice(move |idx| {
                if idx >= 0 {
                    let guard = st.borrow();
                    if guard.clear_anim_until.is_none() {
                        if let Some(&id) = guard.displayed_ids.get(idx as usize) {
                            if !guard.departing.contains_key(&id) {
                                q.borrow_mut().push(CalendarAction::OpenNotice(id));
                            }
                        }
                    }
                }
            });
        }

        component
            .show()
            .map_err(|e| format!("CalendarPopoverWindow::show failed: {e}"))?;

        let today = clock::now(&settings.locale.timezone);
        let data_dirs = apps::data_dirs(&favor_root.join("flatpak"));

        let mut layer = Self {
            component,
            adapter,
            actions,
            nav_delta,
            notice_state,
            cleanup_timer,
            data_dirs,
            icon_cache: HashMap::new(),
            open: false,
            has_rendered: false,
            lang: settings.locale.language.clone(),
            timezone: settings.locale.timezone.clone(),
            clock_24h: settings.panel.clock_24h,
            view_year: today.year,
            view_month: today.month,
            today,
            cached_notes: Vec::new(),
            output_w: output_w.max(1) as f32,
            output_h: output_h.max(1) as f32,
            scale,
            panel_rect: RectF::new(0.0, 42.0, CALENDAR_POPOVER_WIDTH, 344.0),
            window_rect: RectF::new(0.0, 0.0, CALENDAR_POPOVER_WIDTH + 2.0 * POPOVER_PAD_X, 408.0),
            last_pointer: Cell::new(LogicalPosition::new(0.0, 0.0)),
            pointer_inside: Cell::new(false),
            pointer_pressed: Cell::new(false),
            sw_buf: Vec::new(),
            sw_rgba: Vec::new(),
        };
        layer.apply_settings(settings);
        layer.rebuild_calendar_model();
        layer.recompute_layout(true);
        Ok(layer)
    }

    pub fn is_open(&self) -> bool {
        self.open
    }

    pub fn is_pointer_pressed(&self) -> bool {
        self.open && self.pointer_pressed.get()
    }

    pub fn panel_rect(&self) -> RectF {
        self.panel_rect
    }

    pub fn window_rect(&self) -> RectF {
        self.window_rect
    }

    pub fn physical_size(&self) -> (u32, u32) {
        self.adapter.physical_size()
    }

    pub fn viewed_year_month(&self) -> (i32, u32) {
        (self.view_year, self.view_month)
    }

    /// Applies dark mode, accent colour, and animation settings through the shared helper.
    pub fn apply_theme(&mut self, theme: crate::ShellTheme) -> bool {
        let changed = crate::apply_theme_to_global(&self.component.global::<Theme>(), theme);
        self.notice_state.borrow_mut().animations = theme.animations;
        if !theme.animations {
            let notes = self.cached_notes.clone();
            self.replace_notices_model(&notes);
        }
        if changed && self.open {
            self.adapter.request_redraw_now();
        }
        changed
    }

    /// Current `Theme.accent` colour applied to this layer as `[r, g, b]`.
    pub fn theme_accent_rgb(&self) -> [u8; 3] {
        crate::theme_accent_rgb(&self.component.global::<Theme>())
    }

    pub fn apply_settings(&mut self, settings: &Settings) {
        favor_ui::apply_language(&settings.locale.language);
        let _ = crate::apply_theme_to_global(
            &self.component.global::<Theme>(),
            crate::ShellTheme::from_settings(settings),
        );
        self.notice_state.borrow_mut().animations = settings.appearance.animations;
        self.lang = settings.locale.language.clone();
        self.timezone = settings.locale.timezone.clone();
        self.clock_24h = settings.panel.clock_24h;
        self.today = clock::now(&self.timezone);
        self.rebuild_calendar_model();
        let notes = self.cached_notes.clone();
        self.set_notices(&notes);
        if self.open {
            self.adapter.request_redraw_now();
        }
    }

    pub fn resize_output(&mut self, output_w: u32, output_h: u32, scale: f32) -> bool {
        let ow = output_w.max(1) as f32;
        let oh = output_h.max(1) as f32;
        let sc = sanitize_scale(scale);
        let changed = (self.output_w - ow).abs() > 0.5
            || (self.output_h - oh).abs() > 0.5
            || (self.scale - sc).abs() > 1e-4;
        self.output_w = ow;
        self.output_h = oh;
        self.scale = sc;
        if changed {
            self.recompute_layout(false);
        }
        changed
    }

    /// Opens the calendar popover reset to the current month.
    pub fn open(&mut self) {
        self.open = true;
        self.pointer_pressed.set(false);
        self.actions.borrow_mut().clear();
        self.nav_delta.set(0);
        self.notice_state.borrow_mut().open = true;
        let notes = self.cached_notes.clone();
        self.replace_notices_model(&notes);
        self.today = clock::now(&self.timezone);
        self.view_year = self.today.year;
        self.view_month = self.today.month;
        self.rebuild_calendar_model();
        self.recompute_layout(false);
        self.adapter.request_redraw_now();
    }

    pub fn close(&mut self) {
        if self.open {
            self.open = false;
            self.pointer_pressed.set(false);
            self.notice_state.borrow_mut().open = false;
            let notes = self.cached_notes.clone();
            self.replace_notices_model(&notes);
            self.on_pointer_leave();
            self.actions.borrow_mut().clear();
        }
    }

    /// Refreshes today's date highlight on clock ticks.
    pub fn refresh_today(&mut self) {
        let now_dt = clock::now(&self.timezone);
        if (now_dt.year, now_dt.month, now_dt.day) != (self.today.year, self.today.month, self.today.day) {
            self.today = now_dt;
            self.rebuild_calendar_model();
            if self.open {
                self.adapter.request_redraw_now();
            }
        }
    }

    /// Replaces `notices` with a brand-new `Rc<VecModel<Notice>>`, cancelling any in-flight
    /// clear/dismiss timers and firing Slint's `changed notices` reset handler.
    fn replace_notices_model(&mut self, notes: &[NotifyNote]) {
        self.cleanup_timer.stop();
        let mut ids = Vec::with_capacity(notes.len());
        let mut slint_notices = Vec::with_capacity(notes.len());
        let icons = self.component.global::<Icons>();
        for n in notes {
            ids.push(n.id);
            slint_notices.push(build_slint_notice(
                n,
                &self.data_dirs,
                &mut self.icon_cache,
                &icons,
                self.clock_24h,
            ));
        }
        let fresh_model = Rc::new(VecModel::from(slint_notices));
        {
            let mut st = self.notice_state.borrow_mut();
            st.model = fresh_model.clone();
            st.displayed_ids = ids;
            st.departing.clear();
            st.clear_anim_until = None;
        }
        self.component.set_notices(ModelRc::from(fresh_model));
    }

    /// Flushes any expired single-dismiss or clear-all animations at `now`.
    /// Returns `true` if any departed row was removed from the displayed model.
    pub fn tick_departures(&mut self, now: Instant) -> bool {
        let changed = self.notice_state.borrow_mut().flush_expired(now);
        schedule_calendar_cleanup_timer(&self.notice_state, &self.cleanup_timer, &self.adapter);
        if changed && self.open {
            self.adapter.request_redraw_now();
        }
        changed
    }

    /// Number of notification cards currently present in the Slint model (including departing ones).
    pub fn displayed_notice_count(&self) -> usize {
        self.notice_state.borrow().displayed_ids.len()
    }

    /// Updates the notification history displayed in the left column (newest first).
    pub fn set_notices(&mut self, notes: &[NotifyNote]) {
        self.cached_notes = notes.iter().take(MAX_POPOVER_NOTICES).cloned().collect();
        let animations = self.notice_state.borrow().animations;

        // When closed, unrendered, or with animations disabled, replace cleanly and resize.
        if !self.open || !self.has_rendered || !animations {
            let snapshot = self.cached_notes.clone();
            self.replace_notices_model(&snapshot);
            self.recompute_layout(false);
            if self.open {
                self.adapter.request_redraw_now();
            }
            return;
        }

        // Open with animations enabled: flush finished departures first.
        let now = Instant::now();
        let _ = self.notice_state.borrow_mut().flush_expired(now);

        let clearing_active = self.notice_state.borrow().clear_anim_until.is_some();
        if clearing_active {
            if self.cached_notes.is_empty() {
                // Keep the staggered clearing cards alive until the clear-all timer removes them.
                return;
            }
            // A brand-new notification arrived mid-clear: cancel the old clear wave and display it.
            let snapshot = self.cached_notes.clone();
            self.replace_notices_model(&snapshot);
            self.adapter.request_redraw_now();
            return;
        }

        // Diff the persistent `VecModel` in place so existing cards keep their state,
        // departing cards finish collapsing, and new top notifications slide in smoothly.
        let icons = self.component.global::<Icons>();
        let mut target_ids = Vec::with_capacity(self.cached_notes.len());
        let mut target_map = HashMap::with_capacity(self.cached_notes.len());
        for n in &self.cached_notes {
            target_ids.push(n.id);
            target_map.insert(
                n.id,
                build_slint_notice(
                    n,
                    &self.data_dirs,
                    &mut self.icon_cache,
                    &icons,
                    self.clock_24h,
                ),
            );
        }

        {
            let mut st = self.notice_state.borrow_mut();
            // If an ID that was departing re-appeared (replacement), stop treating it as departing.
            for id in &target_ids {
                st.departing.remove(id);
            }
            let dep_set: HashSet<u32> = st.departing.keys().copied().collect();
            let desired_ids = merge_notice_display_ids(&st.displayed_ids, &target_ids, &dep_set);

            // 1. Remove rows no longer present in `desired_ids` (back-to-front).
            for i in (0..st.displayed_ids.len()).rev() {
                if !desired_ids.contains(&st.displayed_ids[i]) {
                    st.displayed_ids.remove(i);
                    if i < st.model.row_count() {
                        st.model.remove(i);
                    }
                }
            }

            // 2. Insert new rows, reorder moved rows, and update changed payloads in place.
            for (pos, &want_id) in desired_ids.iter().enumerate() {
                if st.displayed_ids.get(pos) == Some(&want_id) {
                    if let Some(new_notice) = target_map.get(&want_id) {
                        if st.model.row_data(pos).as_ref() != Some(new_notice) {
                            st.model.set_row_data(pos, new_notice.clone());
                        }
                    }
                } else if let Some(rel) = st.displayed_ids[pos..].iter().position(|&id| id == want_id) {
                    let old_pos = pos + rel;
                    st.displayed_ids.remove(old_pos);
                    let moved = st.model.remove(old_pos);
                    let row = target_map.get(&want_id).cloned().unwrap_or(moved);
                    st.displayed_ids.insert(pos, want_id);
                    st.model.insert(pos, row);
                } else if let Some(new_notice) = target_map.get(&want_id) {
                    st.displayed_ids.insert(pos, want_id);
                    st.model.insert(pos, new_notice.clone());
                }
            }
        }
        schedule_calendar_cleanup_timer(&self.notice_state, &self.cleanup_timer, &self.adapter);
        self.adapter.request_redraw_now();
    }

    /// Advances the viewed month by `delta` months (used by `prev-month` / `next-month`).
    pub fn step_month(&mut self, delta: i32) {
        if delta == 0 {
            return;
        }
        let (y, m) = shift_year_month(self.view_year, self.view_month, delta);
        self.view_year = y;
        self.view_month = m;
        self.rebuild_calendar_model();
        if self.open {
            self.adapter.request_redraw_now();
        }
    }

    fn rebuild_calendar_model(&self) {
        let sunday_first = clock::sunday_first(&self.lang);
        let title = clock::month_title(self.view_year, self.view_month, &self.lang);
        let headers: Vec<SharedString> = clock::weekday_headers(&self.lang)
            .into_iter()
            .map(SharedString::from)
            .collect();
        let cells: Vec<DayCell> = clock::month_grid(
            self.view_year,
            self.view_month,
            Some((self.today.year, self.today.month, self.today.day)),
            sunday_first,
        )
        .into_iter()
        .map(|c| DayCell {
            day: c.day as i32,
            current_month: c.current_month,
            today: c.today,
        })
        .collect();

        self.component.set_month_title(SharedString::from(title));
        self.component
            .set_weekdays(ModelRc::new(VecModel::from(headers)));
        self.component.set_sunday_first(sunday_first);
        self.component.set_days(ModelRc::new(VecModel::from(cells)));
    }

    fn apply_panel_height(&mut self, panel_h: f32, initial: bool) {
        let max_h = max_popover_panel_height(self.output_h);
        let clamped_h = panel_h.ceil().clamp(MIN_POPOVER_HEIGHT, max_h);
        let px = ((self.output_w - CALENDAR_POPOVER_WIDTH) * 0.5).max(8.0);
        let py = POPOVER_TOP_Y;
        let win_w = (CALENDAR_POPOVER_WIDTH + 2.0 * POPOVER_PAD_X).ceil();
        let win_h = (clamped_h + POPOVER_PAD_TOP + POPOVER_PAD_BOTTOM).ceil();

        self.panel_rect = RectF::new(px, py, CALENDAR_POPOVER_WIDTH, clamped_h);
        self.window_rect = RectF::new(px - POPOVER_PAD_X, py - POPOVER_PAD_TOP, win_w, win_h);
        if initial {
            self.adapter
                .sync_initial_geometry(win_w as u32, win_h as u32, self.scale);
        } else {
            self.adapter
                .set_logical_size_and_scale(win_w as u32, win_h as u32, self.scale);
        }
    }

    fn recompute_layout(&mut self, initial: bool) {
        let notice_count = self.cached_notes.len();
        let notices_est = if notice_count == 0 {
            32.0 + 26.0 + 10.0 + 220.0
        } else {
            32.0 + 26.0 + 10.0 + (notice_count as f32) * 86.0 + (notice_count.saturating_sub(1) as f32) * 10.0
        };
        let cal_est = 32.0 + 28.0 + 10.0 + 7.0 * 38.0; // 336
        let est_h = notices_est.max(cal_est);
        let measured = self.component.get_panel_height();
        let max_h = max_popover_panel_height(self.output_h);
        let panel_h = if self.has_rendered {
            resolve_popover_panel_height(measured, est_h, 200.0, max_h)
        } else {
            let best = if measured.is_finite() && measured >= 200.0 {
                measured.max(est_h)
            } else {
                est_h
            };
            best.ceil().clamp(MIN_POPOVER_HEIGHT, max_h)
        };
        self.apply_panel_height(panel_h, initial);
    }

    /// Re-checks `CalendarPopover`'s live `preferred-height` and resizes the layer when it changed.
    /// Returns `true` if the layer size was updated.
    pub fn sync_content_size(&mut self) -> bool {
        if !self.has_rendered {
            return false;
        }
        let measured = self.component.get_panel_height();
        if !measured.is_finite() || measured < 200.0 {
            return false;
        }
        let max_h = max_popover_panel_height(self.output_h);
        if !popover_layer_needs_resize(self.panel_rect.h, measured, MIN_POPOVER_HEIGHT, max_h) {
            return false;
        }
        self.apply_panel_height(measured, false);
        true
    }

    /// Delivers mouse wheel / touchpad scroll delta at the last pointer position.
    pub fn on_pointer_scroll(&self, delta_x: f32, delta_y: f32) {
        if !self.open {
            return;
        }
        let position = self.last_pointer.get();
        let _ = self.adapter.dispatch_event(WindowEvent::PointerScrolled {
            position,
            delta_x,
            delta_y,
        });
    }

    pub fn on_pointer_motion(&self, local_x: f32, local_y: f32) {
        if !self.open {
            return;
        }
        let pos = LogicalPosition::new(local_x, local_y);
        self.last_pointer.set(pos);
        self.pointer_inside.set(true);
        let _ = self
            .adapter
            .dispatch_event(WindowEvent::PointerMoved { position: pos });
    }

    pub fn on_pointer_leave(&self) {
        if self.pointer_inside.replace(false) {
            let _ = self.adapter.dispatch_event(WindowEvent::PointerExited);
        }
    }

    pub fn on_pointer_button(&mut self, evdev_button: u32, pressed: bool) {
        if !self.open {
            return;
        }
        if evdev_button == 0x110 {
            self.pointer_pressed.set(pressed);
        }
        let position = self.last_pointer.get();
        let button = evdev_button_to_slint(evdev_button);
        let event = if pressed {
            WindowEvent::PointerPressed { position, button }
        } else {
            WindowEvent::PointerReleased { position, button }
        };
        let _ = self.adapter.dispatch_event(event);
        let delta = self.nav_delta.replace(0);
        if delta != 0 {
            self.step_month(delta);
        }
    }

    pub fn take_actions(&mut self) -> Vec<CalendarAction> {
        let delta = self.nav_delta.replace(0);
        if delta != 0 {
            self.step_month(delta);
        }
        std::mem::take(&mut *self.actions.borrow_mut())
    }

    pub fn needs_redraw(&self) -> bool {
        self.open && self.adapter.needs_redraw()
    }

    pub fn has_active_animations(&self) -> bool {
        if !self.open {
            return false;
        }
        let st = self.notice_state.borrow();
        self.adapter.has_active_animations()
            || st.clear_anim_until.is_some()
            || !st.departing.is_empty()
    }

    pub fn force_redraw(&self) {
        self.adapter.request_redraw_now();
    }

    pub fn gl_layer(&self) -> Option<&Rc<GlLayer>> {
        self.adapter.gl_layer()
    }

    pub fn render_gl_if_needed(&mut self) -> Result<Option<u64>, String> {
        if !self.open {
            return Ok(None);
        }
        // No texture reallocation here (see ControlCenterLayer::render_gl_if_needed).
        let r = self.adapter.render_gl_if_needed()?;
        if r.is_some() {
            self.has_rendered = true;
        }
        Ok(r)
    }

    pub fn render_software_if_needed(&mut self) -> Option<SoftwareFrame<'_>> {
        if !self.open {
            return None;
        }
        let _ = self.tick_departures(Instant::now());
        if self.has_rendered {
            self.sync_content_size();
        }
        let mut damage = render_software_into(&self.adapter, &mut self.sw_buf, &mut self.sw_rgba)?;
        self.has_rendered = true;
        if self.sync_content_size() {
            damage = render_software_into(&self.adapter, &mut self.sw_buf, &mut self.sw_rgba)?;
        }
        let (phys_w, phys_h) = self.adapter.physical_size();
        Some(SoftwareFrame {
            width: phys_w,
            height: phys_h,
            rgba: &self.sw_rgba,
            damage,
        })
    }
}

// ---------------------------------------------------------------------------
// OsdLayer
// ---------------------------------------------------------------------------

/// Which hardware control the OSD is currently displaying.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum OsdKind {
    Volume,
    Brightness,
    KbdBacklight,
}

/// Embedded Slint `OsdWindow` layer shown above the dock for 1.5 s on volume/brightness keys.
pub struct OsdLayer {
    component: OsdWindow,
    adapter: Rc<LayerWindowAdapter>,
    visible: bool,
    output_w: f32,
    output_h: f32,
    dock_clearance: f32,
    scale: f32,
    window_rect: RectF,
    sw_buf: Vec<PremultipliedRgbaColor>,
    sw_rgba: Vec<u8>,
    layout_count: usize,
}

impl OsdLayer {
    pub fn new_gl(
        display: &EGLDisplay,
        share: &EGLContext,
        output_w: u32,
        output_h: u32,
        scale: f32,
        settings: &Settings,
    ) -> Result<Self, String> {
        init_platform()?;
        let scale = sanitize_scale(scale);
        let win_w = (OSD_WIDTH + 2.0 * POPOVER_PAD_X).ceil() as u32;
        let win_h = (OSD_HEIGHT + POPOVER_PAD_TOP + POPOVER_PAD_BOTTOM).ceil() as u32;
        let pw = ((win_w as f32) * scale).round().max(1.0) as u32;
        let ph = ((win_h as f32) * scale).round().max(1.0) as u32;
        let gl = GlLayer::new(display, share, pw, ph)?;
        let adapter = LayerWindowAdapter::new_gl(gl, scale)?;
        Self::finish_init(adapter, output_w, output_h, scale, settings)
    }

    pub fn new_software(
        output_w: u32,
        output_h: u32,
        scale: f32,
        settings: &Settings,
    ) -> Result<Self, String> {
        init_platform()?;
        let scale = sanitize_scale(scale);
        let win_w = (OSD_WIDTH + 2.0 * POPOVER_PAD_X).ceil() as u32;
        let win_h = (OSD_HEIGHT + POPOVER_PAD_TOP + POPOVER_PAD_BOTTOM).ceil() as u32;
        let adapter =
            LayerWindowAdapter::new_software(win_w, win_h, scale, RepaintBufferType::ReusedBuffer);
        Self::finish_init(adapter, output_w, output_h, scale, settings)
    }

    fn finish_init(
        adapter: Rc<LayerWindowAdapter>,
        output_w: u32,
        output_h: u32,
        scale: f32,
        settings: &Settings,
    ) -> Result<Self, String> {
        let component = with_prepared_adapter(adapter.clone(), OsdWindow::new)
            .map_err(|e| format!("OsdWindow::new failed: {e}"))?;
        component
            .show()
            .map_err(|e| format!("OsdWindow::show failed: {e}"))?;

        let mut layer = Self {
            component,
            adapter,
            visible: false,
            output_w: output_w.max(1) as f32,
            output_h: output_h.max(1) as f32,
            dock_clearance: 100.0,
            scale,
            window_rect: RectF::new(0.0, 0.0, OSD_WIDTH + 2.0 * POPOVER_PAD_X, OSD_HEIGHT + POPOVER_PAD_TOP + POPOVER_PAD_BOTTOM),
            sw_buf: Vec::new(),
            sw_rgba: Vec::new(),
            layout_count: 1,
        };
        layer.apply_settings(settings);
        layer.recompute_layout(true);
        Ok(layer)
    }

    pub fn is_visible(&self) -> bool {
        self.visible
    }

    pub fn window_rect(&self) -> RectF {
        self.window_rect
    }

    pub fn physical_size(&self) -> (u32, u32) {
        self.adapter.physical_size()
    }

    /// Applies dark mode, accent colour, and animation settings through the shared helper.
    pub fn apply_theme(&mut self, theme: crate::ShellTheme) -> bool {
        let changed = crate::apply_theme_to_global(&self.component.global::<Theme>(), theme);
        if changed && self.visible {
            self.adapter.request_redraw_now();
        }
        changed
    }

    /// Current `Theme.accent` colour applied to this layer as `[r, g, b]`.
    pub fn theme_accent_rgb(&self) -> [u8; 3] {
        crate::theme_accent_rgb(&self.component.global::<Theme>())
    }

    pub fn apply_settings(&mut self, settings: &Settings) {
        let _ = crate::apply_theme_to_global(
            &self.component.global::<Theme>(),
            crate::ShellTheme::from_settings(settings),
        );
        self.dock_clearance = match settings.dock.position {
            favor_config::DockPosition::Bottom => (settings.dock.icon_size.clamp(32, 72) as f32) + 46.0,
            _ => 36.0,
        };
        self.recompute_layout(false);
        if self.visible {
            self.adapter.request_redraw_now();
        }
    }

    pub fn resize_output(&mut self, output_w: u32, output_h: u32, scale: f32) -> bool {
        let ow = output_w.max(1) as f32;
        let oh = output_h.max(1) as f32;
        let sc = sanitize_scale(scale);
        let changed = (self.output_w - ow).abs() > 0.5
            || (self.output_h - oh).abs() > 0.5
            || (self.scale - sc).abs() > 1e-4;
        self.output_w = ow;
        self.output_h = oh;
        self.scale = sc;
        if changed {
            self.recompute_layout(false);
        }
        changed
    }

    /// Shows or updates the OSD bar for volume or brightness.
    pub fn show(&mut self, kind: OsdKind, value: f32, muted: bool) {
        let val = value.clamp(0.0, 100.0);
        let icons = self.component.global::<Icons>();
        let icon = match kind {
            OsdKind::Volume => {
                if muted || val < 1.0 {
                    icons.get_volume_mute()
                } else if val < 45.0 {
                    icons.get_volume_low()
                } else {
                    icons.get_volume()
                }
            }
            OsdKind::Brightness => icons.get_brightness(),
            OsdKind::KbdBacklight => icons.get_keyboard(),
        };
        if self.component.get_layout_mode() {
            self.component.set_layout_mode(false);
            self.recompute_layout(false);
        }
        self.component.set_osd_icon(icon);
        self.component.set_value(val);
        self.component.set_muted(muted && kind == OsdKind::Volume);
        self.visible = true;
        self.adapter.request_redraw_now();
    }

    pub fn hide(&mut self) {
        self.visible = false;
    }

    /// Shows the keyboard layouts (`(short, name)`) in the middle of the screen with `current`
    /// highlighted.
    pub fn show_layouts(&mut self, layouts: &[(String, String)], current: usize) {
        let tiles: Vec<crate::ui::LayoutTile> = layouts
            .iter()
            .map(|(short, name)| crate::ui::LayoutTile { short: short.as_str().into(), name: name.as_str().into() })
            .collect();
        self.layout_count = tiles.len().max(1);
        self.component.set_layouts(slint::ModelRc::new(slint::VecModel::from(tiles)));
        self.component.set_layout_index(current as i32);
        self.component.set_layout_mode(true);
        self.recompute_layout(false);
        self.visible = true;
        self.adapter.request_redraw_now();
    }

    fn recompute_layout(&mut self, initial: bool) {
        if self.component.get_layout_mode() {
            // Centered tile row: 128 px tiles, 10 px gaps, 14 px padding.
            let n = self.layout_count as f32;
            let w = n * 128.0 + (n - 1.0) * 10.0 + 28.0;
            let h = 132.0;
            let win_w = (w + 2.0 * POPOVER_PAD_X).ceil();
            let win_h = (h + POPOVER_PAD_TOP + POPOVER_PAD_BOTTOM).ceil();
            let ox = ((self.output_w - w) * 0.5).max(8.0);
            let oy = ((self.output_h - h) * 0.5).max(48.0);
            self.window_rect = RectF::new(ox - POPOVER_PAD_X, oy - POPOVER_PAD_TOP, win_w, win_h);
            self.adapter.set_logical_size_and_scale(win_w as u32, win_h as u32, self.scale);
            return;
        }
        let ox = ((self.output_w - OSD_WIDTH) * 0.5).max(8.0);
        let oy = (self.output_h - self.dock_clearance - OSD_HEIGHT - 24.0).max(48.0);
        let win_w = (OSD_WIDTH + 2.0 * POPOVER_PAD_X).ceil();
        let win_h = (OSD_HEIGHT + POPOVER_PAD_TOP + POPOVER_PAD_BOTTOM).ceil();
        self.window_rect = RectF::new(ox - POPOVER_PAD_X, oy - POPOVER_PAD_TOP, win_w, win_h);
        if initial {
            self.adapter
                .sync_initial_geometry(win_w as u32, win_h as u32, self.scale);
        } else {
            self.adapter
                .set_logical_size_and_scale(win_w as u32, win_h as u32, self.scale);
        }
    }

    pub fn needs_redraw(&self) -> bool {
        self.visible && self.adapter.needs_redraw()
    }

    pub fn has_active_animations(&self) -> bool {
        self.visible && self.adapter.has_active_animations()
    }

    pub fn force_redraw(&self) {
        self.adapter.request_redraw_now();
    }

    pub fn gl_layer(&self) -> Option<&Rc<GlLayer>> {
        self.adapter.gl_layer()
    }

    pub fn render_gl_if_needed(&self) -> Result<Option<u64>, String> {
        if !self.visible {
            return Ok(None);
        }
        self.adapter.render_gl_if_needed()
    }

    pub fn render_software_if_needed(&mut self) -> Option<SoftwareFrame<'_>> {
        if !self.visible {
            return None;
        }
        render_software_common(&self.adapter, &mut self.sw_buf, &mut self.sw_rgba)
    }
}

// ---------------------------------------------------------------------------
// BannerLayer
// ---------------------------------------------------------------------------

/// User actions emitted by clicking or dismissing a top-right notification banner.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum BannerAction {
    Clicked { id: u32, is_local: bool },
    Action { id: u32, key: String, is_local: bool },
    Dismiss { id: u32, is_local: bool },
}

#[derive(Debug, Clone)]
struct BannerSlotMeta {
    id: u32,
    is_local: bool,
    action_keys: Vec<String>,
}

/// Embedded Slint `BannerStackWindow` layer rendering up to 3 active top-right banners.
pub struct BannerLayer {
    component: BannerStackWindow,
    adapter: Rc<LayerWindowAdapter>,
    actions: Rc<RefCell<Vec<BannerAction>>>,
    slots: Rc<RefCell<Vec<BannerSlotMeta>>>,
    data_dirs: Vec<PathBuf>,
    icon_cache: HashMap<String, Image>,
    clock_24h: bool,
    visible_count: usize,
    has_rendered: bool,
    output_w: f32,
    output_h: f32,
    scale: f32,
    hit_rect: RectF,
    window_rect: RectF,
    last_pointer: Cell<LogicalPosition>,
    pointer_inside: Cell<bool>,
    sw_buf: Vec<PremultipliedRgbaColor>,
    sw_rgba: Vec<u8>,
}

impl BannerLayer {
    pub fn new_gl(
        display: &EGLDisplay,
        share: &EGLContext,
        output_w: u32,
        output_h: u32,
        scale: f32,
        favor_root: &Path,
        settings: &Settings,
    ) -> Result<Self, String> {
        init_platform()?;
        let scale = sanitize_scale(scale);
        let init_w = (BANNER_WIDTH + 2.0 * POPOVER_PAD_X).ceil() as u32;
        let init_h = (120.0 + POPOVER_PAD_TOP + POPOVER_PAD_BOTTOM).ceil() as u32;
        let pw = ((init_w as f32) * scale).round().max(1.0) as u32;
        let ph = ((init_h as f32) * scale).round().max(1.0) as u32;
        let gl = GlLayer::new(display, share, pw, ph)?;
        let adapter = LayerWindowAdapter::new_gl(gl, scale)?;
        Self::finish_init(adapter, output_w, output_h, scale, favor_root, settings)
    }

    pub fn new_software(
        output_w: u32,
        output_h: u32,
        scale: f32,
        favor_root: &Path,
        settings: &Settings,
    ) -> Result<Self, String> {
        init_platform()?;
        let scale = sanitize_scale(scale);
        let init_w = (BANNER_WIDTH + 2.0 * POPOVER_PAD_X).ceil() as u32;
        let init_h = (120.0 + POPOVER_PAD_TOP + POPOVER_PAD_BOTTOM).ceil() as u32;
        let adapter =
            LayerWindowAdapter::new_software(init_w, init_h, scale, RepaintBufferType::ReusedBuffer);
        Self::finish_init(adapter, output_w, output_h, scale, favor_root, settings)
    }

    fn finish_init(
        adapter: Rc<LayerWindowAdapter>,
        output_w: u32,
        output_h: u32,
        scale: f32,
        favor_root: &Path,
        settings: &Settings,
    ) -> Result<Self, String> {
        let component = with_prepared_adapter(adapter.clone(), BannerStackWindow::new)
            .map_err(|e| format!("BannerStackWindow::new failed: {e}"))?;
        let actions = Rc::new(RefCell::new(Vec::new()));
        let slots = Rc::new(RefCell::new(Vec::<BannerSlotMeta>::new()));

        {
            let q = actions.clone();
            let s = slots.clone();
            component.on_clicked(move |idx| {
                if idx >= 0 {
                    if let Some(meta) = s.borrow().get(idx as usize) {
                        q.borrow_mut().push(BannerAction::Clicked {
                            id: meta.id,
                            is_local: meta.is_local,
                        });
                    }
                }
            });
        }
        {
            let q = actions.clone();
            let s = slots.clone();
            component.on_action(move |b_idx, a_idx| {
                if b_idx >= 0 && a_idx >= 0 {
                    if let Some(meta) = s.borrow().get(b_idx as usize) {
                        if let Some(key) = meta.action_keys.get(a_idx as usize) {
                            q.borrow_mut().push(BannerAction::Action {
                                id: meta.id,
                                key: key.clone(),
                                is_local: meta.is_local,
                            });
                        }
                    }
                }
            });
        }
        {
            let q = actions.clone();
            let s = slots.clone();
            component.on_dismiss(move |idx| {
                if idx >= 0 {
                    if let Some(meta) = s.borrow().get(idx as usize) {
                        q.borrow_mut().push(BannerAction::Dismiss {
                            id: meta.id,
                            is_local: meta.is_local,
                        });
                    }
                }
            });
        }

        component
            .show()
            .map_err(|e| format!("BannerStackWindow::show failed: {e}"))?;

        let data_dirs = apps::data_dirs(&favor_root.join("flatpak"));
        let mut layer = Self {
            component,
            adapter,
            actions,
            slots,
            data_dirs,
            icon_cache: HashMap::new(),
            clock_24h: settings.panel.clock_24h,
            visible_count: 0,
            has_rendered: false,
            output_w: output_w.max(1) as f32,
            output_h: output_h.max(1) as f32,
            scale,
            hit_rect: RectF::new(0.0, 44.0, BANNER_WIDTH, 0.0),
            window_rect: RectF::new(0.0, 20.0, BANNER_WIDTH + 2.0 * POPOVER_PAD_X, 184.0),
            last_pointer: Cell::new(LogicalPosition::new(0.0, 0.0)),
            pointer_inside: Cell::new(false),
            sw_buf: Vec::new(),
            sw_rgba: Vec::new(),
        };
        layer.apply_settings(settings);
        layer.recompute_layout(true, &[]);
        Ok(layer)
    }

    pub fn has_visible(&self) -> bool {
        self.visible_count > 0
    }

    pub fn hit_rect(&self) -> RectF {
        self.hit_rect
    }

    pub fn window_rect(&self) -> RectF {
        self.window_rect
    }

    pub fn physical_size(&self) -> (u32, u32) {
        self.adapter.physical_size()
    }

    /// Applies dark mode, accent colour, and animation settings through the shared helper.
    pub fn apply_theme(&mut self, theme: crate::ShellTheme) -> bool {
        let changed = crate::apply_theme_to_global(&self.component.global::<Theme>(), theme);
        if changed && self.visible_count > 0 {
            self.adapter.request_redraw_now();
        }
        changed
    }

    /// Current `Theme.accent` colour applied to this layer as `[r, g, b]`.
    pub fn theme_accent_rgb(&self) -> [u8; 3] {
        crate::theme_accent_rgb(&self.component.global::<Theme>())
    }

    pub fn apply_settings(&mut self, settings: &Settings) {
        favor_ui::apply_language(&settings.locale.language);
        let _ = crate::apply_theme_to_global(
            &self.component.global::<Theme>(),
            crate::ShellTheme::from_settings(settings),
        );
        self.clock_24h = settings.panel.clock_24h;
        if self.visible_count > 0 {
            self.adapter.request_redraw_now();
        }
    }

    pub fn resize_output(&mut self, output_w: u32, output_h: u32, scale: f32) -> bool {
        let ow = output_w.max(1) as f32;
        let oh = output_h.max(1) as f32;
        let sc = sanitize_scale(scale);
        let changed = (self.output_w - ow).abs() > 0.5
            || (self.output_h - oh).abs() > 0.5
            || (self.scale - sc).abs() > 1e-4;
        self.output_w = ow;
        self.output_h = oh;
        self.scale = sc;
        if changed {
            let stack_h = self.hit_rect.h.max(88.0);
            self.apply_geometry(false, stack_h);
        }
        changed
    }

    /// Synchronizes the Slint banner stack with the current `BannerQueue::visible()` slice.
    pub fn sync_banners(&mut self, active: &[ActiveBanner]) {
        self.visible_count = active.len();
        let icons = self.component.global::<Icons>();
        let mut metas = Vec::with_capacity(active.len());
        let mut items = Vec::with_capacity(active.len());

        for b in active {
            let mut keys = Vec::new();
            let mut labels = Vec::new();
            for (k, l) in &b.note.actions {
                if k == "default" {
                    continue;
                }
                if !l.is_empty() {
                    keys.push(k.clone());
                    labels.push(SharedString::from(l.as_str()));
                }
            }
            let notice = build_slint_notice(
                &b.note,
                &self.data_dirs,
                &mut self.icon_cache,
                &icons,
                self.clock_24h,
            );
            metas.push(BannerSlotMeta {
                id: b.note.id,
                is_local: b.is_local,
                action_keys: keys,
            });
            items.push(BannerItem {
                notice,
                actions: ModelRc::new(VecModel::from(labels)),
            });
        }

        *self.slots.borrow_mut() = metas;
        self.component
            .set_banners(ModelRc::new(VecModel::from(items)));
        self.recompute_layout(false, active);
        if self.visible_count > 0 {
            self.adapter.request_redraw_now();
        } else {
            self.on_pointer_leave();
        }
    }

    fn recompute_layout(&mut self, initial: bool, active: &[ActiveBanner]) {
        if active.is_empty() {
            self.apply_geometry(initial, 0.0);
            return;
        }
        let mut est_h = 0.0_f32;
        for (i, b) in active.iter().enumerate() {
            if i > 0 {
                est_h += 10.0;
            }
            let body_lines = ((b.note.body.chars().count() as f32) / 38.0).ceil().clamp(1.0, 5.0);
            let has_buttons = b.note.actions.iter().any(|(k, l)| k != "default" && !l.is_empty());
            est_h += 68.0 + body_lines * 16.0 + if has_buttons { 44.0 } else { 0.0 };
        }
        let measured = self.component.get_stack_height();
        let stack_h = if measured >= 60.0 && measured <= self.output_h {
            measured.ceil().max(est_h.ceil())
        } else {
            est_h.ceil()
        };
        self.apply_geometry(initial, stack_h);
    }

    fn apply_geometry(&mut self, initial: bool, stack_h: f32) {
        let bx = (self.output_w - BANNER_WIDTH - 12.0).max(8.0);
        let by = 44.0_f32;
        let max_h = (self.output_h - 60.0).max(88.0);
        let clamped_h = stack_h.ceil().min(max_h);
        self.hit_rect = RectF::new(bx, by, BANNER_WIDTH, clamped_h);
        let win_w = (BANNER_WIDTH + 2.0 * POPOVER_PAD_X).ceil();
        let win_h = (clamped_h.max(88.0) + POPOVER_PAD_TOP + POPOVER_PAD_BOTTOM).ceil();
        self.window_rect = RectF::new(bx - POPOVER_PAD_X, by - POPOVER_PAD_TOP, win_w, win_h);
        if initial {
            self.adapter
                .sync_initial_geometry(win_w as u32, win_h as u32, self.scale);
        } else if self.visible_count > 0 {
            self.adapter
                .set_logical_size_and_scale(win_w as u32, win_h as u32, self.scale);
        }
    }

    /// Re-checks the banner stack's live `preferred-height` and resizes the layer if needed.
    /// Returns `true` if the layer size was updated.
    pub fn sync_content_size(&mut self) -> bool {
        if self.visible_count == 0 || !self.has_rendered {
            return false;
        }
        let measured = self.component.get_stack_height();
        if !measured.is_finite() || measured < MIN_BANNER_HEIGHT {
            return false;
        }
        let max_h = (self.output_h - 60.0).max(88.0);
        if !popover_layer_needs_resize(self.hit_rect.h, measured, MIN_BANNER_HEIGHT, max_h) {
            return false;
        }
        self.apply_geometry(false, measured);
        true
    }

    pub fn on_pointer_motion(&self, local_x: f32, local_y: f32) {
        if self.visible_count == 0 {
            return;
        }
        let pos = LogicalPosition::new(local_x, local_y);
        self.last_pointer.set(pos);
        self.pointer_inside.set(true);
        let _ = self
            .adapter
            .dispatch_event(WindowEvent::PointerMoved { position: pos });
    }

    pub fn on_pointer_leave(&self) {
        if self.pointer_inside.replace(false) {
            let _ = self.adapter.dispatch_event(WindowEvent::PointerExited);
        }
    }

    pub fn on_pointer_button(&self, evdev_button: u32, pressed: bool) {
        if self.visible_count == 0 {
            return;
        }
        let position = self.last_pointer.get();
        let button = evdev_button_to_slint(evdev_button);
        let event = if pressed {
            WindowEvent::PointerPressed { position, button }
        } else {
            WindowEvent::PointerReleased { position, button }
        };
        let _ = self.adapter.dispatch_event(event);
    }

    pub fn take_actions(&self) -> Vec<BannerAction> {
        std::mem::take(&mut *self.actions.borrow_mut())
    }

    pub fn needs_redraw(&self) -> bool {
        self.visible_count > 0 && self.adapter.needs_redraw()
    }

    pub fn has_active_animations(&self) -> bool {
        self.visible_count > 0 && self.adapter.has_active_animations()
    }

    pub fn force_redraw(&self) {
        self.adapter.request_redraw_now();
    }

    pub fn gl_layer(&self) -> Option<&Rc<GlLayer>> {
        self.adapter.gl_layer()
    }

    pub fn render_gl_if_needed(&mut self) -> Result<Option<u64>, String> {
        if self.visible_count == 0 {
            return Ok(None);
        }
        // No texture reallocation here (see ControlCenterLayer::render_gl_if_needed).
        let r = self.adapter.render_gl_if_needed()?;
        if r.is_some() {
            self.has_rendered = true;
        }
        Ok(r)
    }

    pub fn render_software_if_needed(&mut self) -> Option<SoftwareFrame<'_>> {
        if self.visible_count == 0 {
            return None;
        }
        if self.has_rendered {
            self.sync_content_size();
        }
        let mut damage = render_software_into(&self.adapter, &mut self.sw_buf, &mut self.sw_rgba)?;
        self.has_rendered = true;
        if self.sync_content_size() {
            damage = render_software_into(&self.adapter, &mut self.sw_buf, &mut self.sw_rgba)?;
        }
        let (phys_w, phys_h) = self.adapter.physical_size();
        Some(SoftwareFrame {
            width: phys_w,
            height: phys_h,
            rgba: &self.sw_rgba,
            damage,
        })
    }
}

// ---------------------------------------------------------------------------
// Shared helpers
// ---------------------------------------------------------------------------

/// Shifts `(year, month)` (month 1..=12) by signed `delta` months.
pub fn shift_year_month(year: i32, month: u32, delta: i32) -> (i32, u32) {
    let total = year * 12 + (month as i32 - 1) + delta;
    let new_year = total.div_euclid(12);
    let new_month = (total.rem_euclid(12) + 1) as u32;
    (new_year, new_month)
}

fn build_slint_notice(
    note: &NotifyNote,
    data_dirs: &[PathBuf],
    icon_cache: &mut HashMap<String, Image>,
    icons: &Icons<'_>,
    clock_24h: bool,
) -> Notice {
    let resolved_icon = if !note.icon.is_empty() {
        let direct_path = Path::new(&note.icon);
        if direct_path.is_absolute() && direct_path.is_file() {
            Image::load_from_path(direct_path).unwrap_or_default()
        } else if let Some(cached) = icon_cache.get(&note.icon) {
            cached.clone()
        } else {
            let loaded = apps::find_icon(data_dirs, &note.icon)
                .and_then(|p| Image::load_from_path(&p).ok())
                .unwrap_or_default();
            if icon_cache.len() >= 128 {
                icon_cache.clear();
            }
            icon_cache.insert(note.icon.clone(), loaded.clone());
            loaded
        }
    } else {
        Image::default()
    };

    let (glyph, color_a, color_b) = fallback_notice_glyph(&note.icon, note.urgency, icons);
    let time_str = if note.time > 0 {
        let dt = clock::from_unix(note.time as libc::time_t);
        clock::time_text(&dt, clock_24h, false)
    } else {
        String::new()
    };

    Notice {
        app: SharedString::from(note.app.as_str()),
        glyph,
        icon: resolved_icon,
        color_a,
        color_b,
        title: SharedString::from(note.summary.as_str()),
        body: SharedString::from(note.body.as_str()),
        time: SharedString::from(time_str),
    }
}

fn fallback_notice_glyph(icon_name: &str, urgency: u8, icons: &Icons<'_>) -> (Image, Color, Color) {
    let lc = icon_name.to_ascii_lowercase();
    if urgency >= 2 || lc.contains("error") || lc.contains("critical") {
        (icons.get_error(), rgb(0xFB7185), rgb(0xE11D48))
    } else if lc.contains("warning") || lc.contains("warn") {
        (icons.get_warning(), rgb(0xFBBF24), rgb(0xD97706))
    } else if lc.contains("wifi") || lc.contains("wireless") || lc.contains("network") {
        (icons.get_wifi(), rgb(0x38BDF8), rgb(0x2563EB))
    } else if lc.contains("bluetooth") {
        (icons.get_bluetooth(), rgb(0x60A5FA), rgb(0x2563EB))
    } else if lc.contains("shield") || lc.contains("firewall") || lc.contains("security") {
        (icons.get_shield(), rgb(0x10B981), rgb(0x0EA5E9))
    } else if lc.contains("update") {
        (icons.get_update(), rgb(0x6366F1), rgb(0x8B5CF6))
    } else if lc.contains("video") || lc.contains("record") {
        (icons.get_file_video(), rgb(0xEF4444), rgb(0xDC2626))
    } else if lc.contains("camera") || lc.contains("screenshot") {
        (icons.get_camera(), rgb(0x38BDF8), rgb(0x6366F1))
    } else {
        (icons.get_bell(), rgb(0x6366F1), rgb(0x38BDF8))
    }
}

fn rgb(hex: u32) -> Color {
    Color::from_rgb_u8((hex >> 16) as u8, (hex >> 8) as u8, hex as u8)
}

fn sanitize_scale(scale: f32) -> f32 {
    if scale.is_finite() && scale > 0.1 {
        scale.clamp(0.5, 4.0)
    } else {
        1.0
    }
}

fn render_software_into(
    adapter: &LayerWindowAdapter,
    sw_buf: &mut Vec<PremultipliedRgbaColor>,
    sw_rgba: &mut Vec<u8>,
) -> Option<Vec<(i32, i32, i32, i32)>> {
    let (phys_w, phys_h) = adapter.physical_size();
    let pixel_count = (phys_w as usize).saturating_mul(phys_h as usize);
    if sw_buf.len() != pixel_count {
        sw_buf.clear();
        sw_buf.resize(pixel_count, PremultipliedRgbaColor::default());
    }
    let damage = adapter.render_software_if_needed(sw_buf, phys_w as usize)?;

    sw_rgba.clear();
    sw_rgba.reserve(pixel_count * 4);
    for px in sw_buf.iter() {
        sw_rgba.push(px.red);
        sw_rgba.push(px.green);
        sw_rgba.push(px.blue);
        sw_rgba.push(px.alpha);
    }
    Some(damage)
}

fn render_software_common<'a>(
    adapter: &LayerWindowAdapter,
    sw_buf: &mut Vec<PremultipliedRgbaColor>,
    sw_rgba: &'a mut Vec<u8>,
) -> Option<SoftwareFrame<'a>> {
    let damage = render_software_into(adapter, sw_buf, sw_rgba)?;
    let (phys_w, phys_h) = adapter.physical_size();
    Some(SoftwareFrame {
        width: phys_w,
        height: phys_h,
        rgba: sw_rgba,
        damage,
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::platform::update_timers_and_animations;

    #[test]
    fn popover_layer_needs_resize_detects_content_height_changes() {
        let min_h = 120.0;
        let max_h = 700.0;

        // Unchanged height does not trigger a resize.
        assert!(!popover_layer_needs_resize(522.0, 522.0, min_h, max_h));
        assert!(!popover_layer_needs_resize(522.0, 521.4, min_h, max_h));

        // Content grew (e.g. keyboard backlight, battery, expanded sinks) -> must resize.
        assert!(popover_layer_needs_resize(484.0, 522.0, min_h, max_h));
        assert!(popover_layer_needs_resize(522.0, 560.0, min_h, max_h));
        assert!(popover_layer_needs_resize(560.0, 680.0, min_h, max_h));

        // Content shrank (e.g. sinks collapsed, notices cleared) -> must resize.
        assert!(popover_layer_needs_resize(680.0, 560.0, min_h, max_h));

        // Content exceeds screen limit -> resizes up to max_h, then stays stable while clamped.
        assert!(popover_layer_needs_resize(560.0, 820.0, min_h, max_h));
        assert!(!popover_layer_needs_resize(700.0, 820.0, min_h, max_h));
        assert!(!popover_layer_needs_resize(700.0, 950.0, min_h, max_h));
        // Shrinking back below max_h triggers resize again.
        assert!(popover_layer_needs_resize(700.0, 560.0, min_h, max_h));

        // Invalid measurements never trigger a resize.
        assert!(!popover_layer_needs_resize(522.0, 0.0, min_h, max_h));
        assert!(!popover_layer_needs_resize(522.0, -10.0, min_h, max_h));
        assert!(!popover_layer_needs_resize(522.0, f32::NAN, min_h, max_h));
        assert!(!popover_layer_needs_resize(522.0, f32::INFINITY, min_h, max_h));
    }

    #[test]
    fn control_center_first_open_is_unclipped_and_tracks_dynamic_rows() {
        let mut settings = Settings::default();
        settings.appearance.animations = false;

        let mut cc = ControlCenterLayer::new_software(1280, 900, 1.0, &settings).expect("cc");
        let full_status = SystemStatus {
            has_wifi: true,
            wifi_on: true,
            wifi_ssid: "Home-5G".into(),
            has_bt: true,
            bt_on: true,
            volume: 70.0,
            has_backlight: true,
            brightness: 80.0,
            kbd_light: Some((2, 3)),
            battery: Some(100),
            charging: true,
            battery_minutes: Some(45),
            vpn: Some(("Office".into(), 2)),
            sinks: vec![
                (1, "Built-in Audio".into(), true),
                (2, "HDMI Monitor".into(), false),
            ],
            ..Default::default()
        };
        cc.apply_system_status(&full_status);
        cc.open();
        update_timers_and_animations();

        // First rendered frame must already match the full post-instantiation preferred height.
        let (first_h, footer_alpha) = {
            let frame = cc.render_software_if_needed().expect("first frame");
            let sample_x = (POPOVER_PAD_X as usize) + (CONTROL_CENTER_WIDTH as usize / 2);
            let sample_y = (frame.height as usize).saturating_sub(POPOVER_PAD_BOTTOM as usize + 24);
            let alpha = frame.rgba[(sample_y * frame.width as usize + sample_x) * 4 + 3];
            (frame.height, alpha)
        };
        let measured = cc.component.get_panel_height().ceil();
        assert!(
            (cc.panel_rect().h - measured).abs() < 1.0,
            "first open panel_rect.h ({}) must match preferred-height ({measured})",
            cc.panel_rect().h
        );
        let expected_win_h = (measured + POPOVER_PAD_TOP + POPOVER_PAD_BOTTOM).ceil() as u32;
        assert_eq!(first_h, expected_win_h);

        // Verify the bottom footer area inside the glass card is opaque (not clipped off).
        assert!(
            footer_alpha >= 240,
            "expected footer inside ControlCenter to be unclipped (alpha >= 240), got {footer_alpha}"
        );

        // Removing dynamic rows (backlight, keyboard backlight, VPN, battery) shrinks the layer.
        let minimal_status = SystemStatus {
            has_wifi: true,
            wifi_on: false,
            volume: 50.0,
            ..Default::default()
        };
        cc.apply_system_status(&minimal_status);
        update_timers_and_animations();
        let shrunk_h = cc.render_software_if_needed().expect("shrunk frame").height;
        let shrunk_measured = cc.component.get_panel_height().ceil();
        assert!(shrunk_measured < measured - 50.0);
        assert!((cc.panel_rect().h - shrunk_measured).abs() < 1.0);
        assert!(shrunk_h < first_h);

        // Adding dynamic rows back while open grows the layer again without closing.
        cc.apply_system_status(&full_status);
        update_timers_and_animations();
        let grown_h = cc.render_software_if_needed().expect("grown frame").height;
        assert!((cc.panel_rect().h - measured).abs() < 1.0);
        assert_eq!(grown_h, expected_win_h);
    }

    #[test]
    fn control_center_and_calendar_clamp_height_on_short_output() {
        let mut settings = Settings::default();
        settings.appearance.animations = false;
        let root = std::env::temp_dir();

        let short_h = 420u32;
        let max_h = max_popover_panel_height(short_h as f32);

        let mut cc = ControlCenterLayer::new_software(1280, short_h, 1.0, &settings).expect("cc");
        cc.apply_system_status(&SystemStatus {
            has_backlight: true,
            kbd_light: Some((1, 2)),
            battery: Some(85),
            ..Default::default()
        });
        cc.open();
        update_timers_and_animations();
        let cc_frame_h = cc.render_software_if_needed().expect("short cc frame").height;
        assert!(cc.component.get_panel_height() > max_h);
        assert!((cc.panel_rect().h - max_h).abs() < 1.0);
        assert!(cc.panel_rect().bottom() <= short_h as f32 - POPOVER_BOTTOM_MARGIN + 0.5);
        assert_eq!(
            cc_frame_h,
            (max_h + POPOVER_PAD_TOP + POPOVER_PAD_BOTTOM).ceil() as u32
        );
        // Wheel scrolling delivers cleanly to the clamped Flickable.
        cc.on_pointer_motion(POPOVER_PAD_X + 100.0, POPOVER_PAD_TOP + 100.0);
        cc.on_pointer_scroll(0.0, -60.0);
        update_timers_and_animations();
        let _ = cc.render_software_if_needed();

        let mut cal =
            CalendarLayer::new_software(1280, short_h, 1.0, &root, &settings).expect("calendar");
        let notices: Vec<NotifyNote> = (1..=6)
            .map(|id| NotifyNote {
                id,
                app: "App".into(),
                icon: String::new(),
                summary: format!("Notice {id}"),
                body: "Body text that takes vertical space inside the notification card.".into(),
                actions: Vec::new(),
                urgency: 1,
                timeout_ms: 5000,
                time: 1_765_090_800,
                sound: String::new(),
            })
            .collect();
        cal.set_notices(&notices);
        cal.open();
        update_timers_and_animations();
        let cal_frame_h = cal.render_software_if_needed().expect("short cal frame").height;
        assert!(cal.component.get_panel_height() > max_h);
        assert!((cal.panel_rect().h - max_h).abs() < 1.0);
        assert_eq!(
            cal_frame_h,
            (max_h + POPOVER_PAD_TOP + POPOVER_PAD_BOTTOM).ceil() as u32
        );
    }

    #[test]
    fn shift_year_month_wraps_across_years() {
        assert_eq!(shift_year_month(2026, 12, 1), (2027, 1));
        assert_eq!(shift_year_month(2026, 1, -1), (2025, 12));
        assert_eq!(shift_year_month(2026, 3, -14), (2025, 1));
    }

    #[test]
    fn software_control_calendar_osd_and_banner_layers_render() {
        let mut settings = Settings::default();
        settings.appearance.animations = false;
        let root = std::env::temp_dir();

        let mut cc = ControlCenterLayer::new_software(1280, 720, 1.0, &settings).expect("cc");
        cc.open();
        let status = SystemStatus {
            volume: 72.0,
            has_backlight: true,
            brightness: 65.0,
            battery: None,
            ..Default::default()
        };
        cc.apply_system_status(&status);
        update_timers_and_animations();
        assert!(cc.render_software_if_needed().is_some());

        let mut cal =
            CalendarLayer::new_software(1280, 720, 1.0, &root, &settings).expect("calendar");
        cal.open();
        let (y0, m0) = cal.viewed_year_month();
        cal.step_month(1);
        assert_eq!(cal.viewed_year_month(), shift_year_month(y0, m0, 1));
        cal.step_month(-1);
        assert_eq!(cal.viewed_year_month(), (y0, m0));
        update_timers_and_animations();
        let cal_frame = cal.render_software_if_needed().expect("calendar frame");
        // Verify nearly opaque background (>= 0.94 => alpha >= 240) inside the popover body
        // when rendered without compositor blur.
        let sample_x = (POPOVER_PAD_X as usize) + 60;
        let sample_y = (POPOVER_PAD_TOP as usize) + 60;
        let alpha = cal_frame.rgba[(sample_y * cal_frame.width as usize + sample_x) * 4 + 3];
        assert!(
            alpha >= 240,
            "expected calendar popover background alpha >= 240 without blur, got {alpha}"
        );

        let mut osd = OsdLayer::new_software(1280, 720, 1.0, &settings).expect("osd");
        osd.show(OsdKind::Volume, 55.0, false);
        update_timers_and_animations();
        assert!(osd.render_software_if_needed().is_some());

        let mut banner =
            BannerLayer::new_software(1280, 720, 1.0, &root, &settings).expect("banner");
        let active = vec![ActiveBanner {
            note: NotifyNote {
                id: 1,
                app: "App".into(),
                icon: String::new(),
                summary: "Hello".into(),
                body: "World".into(),
                actions: vec![("open".into(), "Open".into())],
                urgency: 1,
                timeout_ms: 5000,
                time: 1_765_090_800,
                sound: String::new(),
            },
            is_local: false,
            expires_at: None,
        }];
        banner.sync_banners(&active);
        update_timers_and_animations();
        assert!(banner.has_visible());
        assert!(banner.render_software_if_needed().is_some());
    }

    fn click_control(cc: &ControlCenterLayer, panel_x: f32, panel_y: f32) {
        let lx = POPOVER_PAD_X + panel_x;
        let ly = POPOVER_PAD_TOP + panel_y;
        cc.on_pointer_motion(lx, ly);
        cc.on_pointer_button(0x110, true);
        cc.on_pointer_button(0x110, false);
        update_timers_and_animations();
    }

    #[test]
    fn control_center_wifi_and_bt_drawers_expand_exclusively_and_handle_password_and_escape() {
        let mut settings = Settings::default();
        settings.appearance.animations = false;

        let mut cc = ControlCenterLayer::new_software(1280, 900, 1.0, &settings).expect("cc");
        let status = SystemStatus {
            has_wifi: true,
            wifi_on: true,
            wifi_signal: 3,
            wifi_ssid: "Home-5G".into(),
            wifi_networks: vec![
                WifiNetworkStatus {
                    ssid: "Home-5G".into(),
                    signal_bars: 3,
                    secured: true,
                    saved: true,
                    connected: true,
                    connecting: false,
                },
                WifiNetworkStatus {
                    ssid: "Office-Guest".into(),
                    signal_bars: 2,
                    secured: true,
                    saved: false,
                    connected: false,
                    connecting: false,
                },
                WifiNetworkStatus {
                    ssid: "Cafe Free".into(),
                    signal_bars: 1,
                    secured: false,
                    saved: false,
                    connected: false,
                    connecting: false,
                },
            ],
            has_bt: true,
            bt_on: true,
            bt_device: "Sony WH-1000XM5".into(),
            bt_devices: vec![
                BtDeviceStatus {
                    mac: "AA:BB:CC:11:22:33".into(),
                    name: "Sony WH-1000XM5".into(),
                    icon: "audio-headphones".into(),
                    connected: true,
                    battery: Some(85),
                    busy: false,
                },
                BtDeviceStatus {
                    mac: "AA:BB:CC:44:55:66".into(),
                    name: "MX Master 3S".into(),
                    icon: "input-mouse".into(),
                    connected: false,
                    battery: None,
                    busy: false,
                },
            ],
            volume: 65.0,
            ..Default::default()
        };
        cc.apply_system_status(&status);
        cc.open();
        update_timers_and_animations();
        let _ = cc.render_software_if_needed().expect("initial frame");
        let collapsed_h = cc.panel_rect().h;
        assert_eq!(cc.expanded_drawer(), 0);

        // Tile geometry: padding 14px, tile_w = (392 - 28 - 10) / 2 = 177px, tile height 62px.
        // Wi-Fi tile x = 14..191 (chevron zone x = 157..191), BT tile x = 201..378 (chevron x = 344..378).
        // 1. Clicking left toggle area of Wi-Fi emits ToggleWifi without expanding.
        click_control(&cc, 60.0, 44.0);
        assert_eq!(cc.take_actions(), vec![ControlAction::ToggleWifi]);
        assert_eq!(cc.expanded_drawer(), 0);

        // 2. Clicking Wi-Fi chevron expands Wi-Fi drawer, grows height, and emits WifiDrawerOpened.
        click_control(&cc, 174.0, 44.0);
        assert_eq!(cc.expanded_drawer(), 1);
        assert_eq!(cc.take_actions(), vec![ControlAction::WifiDrawerOpened]);
        let _ = cc.render_software_if_needed().expect("wifi open frame");
        let wifi_open_h = cc.panel_rect().h;
        assert!(
            wifi_open_h > collapsed_h + 100.0,
            "Wi-Fi drawer must grow panel height ({wifi_open_h} vs {collapsed_h})"
        );

        // 3. Clicking secured unsaved network ("Office-Guest", 2nd row in drawer) opens password box.
        // Drawer card starts at y = 14 + 62 + 10 = 86; header ~32px + pad 10 + gap 6 => row 0 ~134, row 1 ~175.
        click_control(&cc, 120.0, 175.0);
        assert!(cc.is_password_input_active(), "secured unsaved network should open password box");
        assert!(cc.take_actions().contains(&ControlAction::PasswordInputActive(true)));
        let _ = cc.render_software_if_needed().expect("wifi password frame");
        assert!(cc.panel_rect().h > wifi_open_h + 40.0);

        // Type password + Enter -> emits WifiConnect and closes password box.
        for (ks, ch) in [(0x70, "p"), (0x61, "a"), (0x73, "s"), (0x73, "s")] {
            cc.on_key(ks, Some(ch), true);
            cc.on_key(ks, Some(ch), false);
        }
        cc.on_key(0xff0d, None, true);
        cc.on_key(0xff0d, None, false);
        update_timers_and_animations();
        let actions = cc.take_actions();
        assert!(
            actions.contains(&ControlAction::WifiConnect {
                ssid: "Office-Guest".into(),
                password: "pass".into(),
            }),
            "expected WifiConnect with typed password, got {actions:?}"
        );
        assert!(!cc.is_password_input_active());

        // 4. Clicking Bluetooth chevron while Wi-Fi is open switches exclusively to Bluetooth drawer.
        click_control(&cc, 360.0, 44.0);
        assert_eq!(cc.expanded_drawer(), 2);
        assert_eq!(cc.take_actions(), vec![ControlAction::BtDrawerOpened]);
        let _ = cc.render_software_if_needed().expect("bt open frame");
        assert!(cc.panel_rect().h > collapsed_h + 80.0);

        // 5. Clicking first BT device ("Sony WH-1000XM5", currently connected) requests disconnect.
        click_control(&cc, 120.0, 148.0);
        assert_eq!(
            cc.take_actions(),
            vec![ControlAction::ToggleBtDevice {
                mac: "AA:BB:CC:11:22:33".into(),
                connect: false,
            }]
        );

        // 6. Escape collapses the open drawer and shrinks panel back to collapsed height;
        // a second Escape returns false so the compositor closes the popover.
        assert!(cc.collapse_on_escape());
        assert_eq!(cc.expanded_drawer(), 0);
        update_timers_and_animations();
        let _ = cc.render_software_if_needed().expect("collapsed frame");
        assert!(
            (cc.panel_rect().h - collapsed_h).abs() < 1.5,
            "panel height should return to collapsed height ({} vs {collapsed_h})",
            cc.panel_rect().h
        );
        assert!(!cc.collapse_on_escape());
    }

    fn sample_calendar_note(id: u32) -> NotifyNote {
        NotifyNote {
            id,
            app: format!("App {id}"),
            icon: String::new(),
            summary: format!("Notification {id}"),
            body: format!("Body message for notification #{id} in center."),
            actions: Vec::new(),
            urgency: 1,
            timeout_ms: 5000,
            time: 1_765_090_800 + u64::from(id) * 60,
            sound: String::new(),
        }
    }

    fn click_calendar(cal: &mut CalendarLayer, panel_x: f32, panel_y: f32) {
        let lx = POPOVER_PAD_X + panel_x;
        let ly = POPOVER_PAD_TOP + panel_y;
        cal.on_pointer_motion(lx, ly);
        cal.on_pointer_button(0x110, true);
        cal.on_pointer_button(0x110, false);
        update_timers_and_animations();
    }

    #[test]
    fn notice_clear_duration_and_merge_ids_preserve_departing_order() {
        assert_eq!(notice_clear_all_duration(0), Duration::ZERO);
        assert_eq!(
            notice_clear_all_duration(1),
            Duration::from_millis(NOTICE_DISMISS_DURATION_MS)
        );
        assert_eq!(
            notice_clear_all_duration(4),
            Duration::from_millis(3 * NOTICE_CLEAR_STAGGER_MS + NOTICE_DISMISS_DURATION_MS)
        );

        let dep_top: HashSet<u32> = [10].into_iter().collect();
        assert_eq!(
            merge_notice_display_ids(&[10, 20, 30], &[40, 20, 30], &dep_top),
            vec![40, 10, 20, 30]
        );

        let dep_mid: HashSet<u32> = [20].into_iter().collect();
        assert_eq!(
            merge_notice_display_ids(&[10, 20, 30], &[10, 30], &dep_mid),
            vec![10, 20, 30]
        );

        let dep_bot: HashSet<u32> = [30].into_iter().collect();
        assert_eq!(
            merge_notice_display_ids(&[10, 20, 30], &[10, 20], &dep_bot),
            vec![10, 20, 30]
        );

        let dep_pair: HashSet<u32> = [10, 20].into_iter().collect();
        assert_eq!(
            merge_notice_display_ids(&[10, 20, 30], &[30], &dep_pair),
            vec![10, 20, 30]
        );
        assert_eq!(
            merge_notice_display_ids(&[10, 20], &[], &dep_pair),
            vec![10, 20]
        );
    }

    fn step_calendar_frames(cal: &mut CalendarLayer, total_ms: u64, step_ms: u64) {
        let mut elapsed = 0u64;
        while elapsed < total_ms {
            let dt = step_ms.min(total_ms - elapsed);
            std::thread::sleep(Duration::from_millis(dt));
            elapsed += dt;
            update_timers_and_animations();
            let _ = cal.render_software_if_needed();
        }
    }

    #[test]
    fn calendar_animated_clear_single_dismiss_swipe_and_new_notice() {
        let mut settings = Settings::default();
        settings.appearance.animations = true;
        let root = std::env::temp_dir();

        let mut cal =
            CalendarLayer::new_software(1280, 900, 1.0, &root, &settings).expect("calendar");
        let mut notes: Vec<NotifyNote> = (1..=4).rev().map(sample_calendar_note).collect();
        cal.set_notices(&notes);
        cal.open();
        update_timers_and_animations();
        let _ = cal.render_software_if_needed().expect("initial frame");
        let h_four = cal.panel_rect().h;
        assert_eq!(cal.displayed_notice_count(), 4);
        assert!(h_four > 360.0, "expected 4 notices to exceed base calendar height, got {h_four}");

        // Arm entrance animations (32 ms timer); existing cards must NOT shrink or re-enter.
        step_calendar_frames(&mut cal, 64, 16);
        assert!(
            (cal.panel_rect().h - h_four).abs() < 1.5,
            "existing cards must stay at full height after entrance arming ({} vs {h_four})",
            cal.panel_rect().h
        );

        // 1. New notification arriving while open inserts at top and animates panel growth.
        notes.insert(0, sample_calendar_note(5));
        cal.set_notices(&notes);
        assert_eq!(cal.displayed_notice_count(), 5);
        update_timers_and_animations();
        let _ = cal.render_software_if_needed();
        std::thread::sleep(Duration::from_millis(8));
        update_timers_and_animations();
        step_calendar_frames(&mut cal, 320, 40);
        let h_five = cal.panel_rect().h;
        assert!(
            h_five > h_four + 40.0,
            "adding 5th notice should grow panel height ({h_five} vs {h_four})"
        );

        // 2. Mouse swipe right BELOW threshold springs back without dismissing.
        let card0_y = POPOVER_PAD_TOP + 16.0 + 28.0 + 10.0 + 36.0;
        let card0_x = POPOVER_PAD_X + 16.0 + 80.0;
        cal.on_pointer_motion(card0_x, card0_y);
        cal.on_pointer_button(0x110, true);
        cal.on_pointer_motion(card0_x + 48.0, card0_y);
        cal.on_pointer_button(0x110, false);
        update_timers_and_animations();
        assert!(
            cal.take_actions().is_empty(),
            "short swipe below threshold must not dismiss"
        );
        step_calendar_frames(&mut cal, 260, 40);

        // 3. Mouse swipe right PAST threshold dismisses card 0 (id=5) with departure animation.
        cal.on_pointer_motion(card0_x, card0_y);
        cal.on_pointer_button(0x110, true);
        assert!(cal.is_pointer_pressed());
        cal.on_pointer_motion(card0_x + 120.0, card0_y);
        cal.on_pointer_button(0x110, false);
        assert!(!cal.is_pointer_pressed());
        update_timers_and_animations();
        assert_eq!(cal.take_actions(), vec![CalendarAction::DismissNotice(5)]);

        notes.remove(0);
        cal.set_notices(&notes);
        // Departing card stays in model during slide+collapse animation.
        assert_eq!(cal.displayed_notice_count(), 5);
        assert!(cal.has_active_animations());

        // After departure completes, card is removed and height shrinks back smoothly.
        step_calendar_frames(&mut cal, 340, 40);
        assert_eq!(cal.displayed_notice_count(), 4);
        assert!(
            (cal.panel_rect().h - h_four).abs() < 2.0,
            "panel height should return to 4-notice height ({} vs {h_four})",
            cal.panel_rect().h
        );

        // 4. Touchpad horizontal scroll right dismisses top card (id=4).
        cal.on_pointer_motion(card0_x, card0_y);
        cal.on_pointer_scroll(55.0, 0.0);
        cal.on_pointer_scroll(55.0, 0.0);
        cal.on_pointer_scroll(40.0, 0.0);
        update_timers_and_animations();
        assert_eq!(cal.take_actions(), vec![CalendarAction::DismissNotice(4)]);
        notes.remove(0);
        cal.set_notices(&notes);
        step_calendar_frames(&mut cal, 340, 40);
        assert_eq!(cal.displayed_notice_count(), 3);

        // 5. Clicking "Clear" starts staggered wave and shrinks to empty state after animation.
        // Header row is at y = 16..44, "Clear" pill sits at right edge of 360px column (x ~ 345).
        click_calendar(&mut cal, 16.0 + 340.0, 16.0 + 14.0);
        assert_eq!(cal.take_actions(), vec![CalendarAction::ClearNotices]);
        cal.set_notices(&[]);
        assert_eq!(cal.displayed_notice_count(), 3);
        assert!(cal.has_active_animations());
        for _ in 0..3 {
            std::thread::sleep(Duration::from_millis(38));
            update_timers_and_animations();
        }
        let _ = cal.render_software_if_needed();

        step_calendar_frames(&mut cal, 340, 40);
        assert_eq!(cal.displayed_notice_count(), 0);

        // Wait for empty-state fade-in to settle so idle has zero active animations.
        step_calendar_frames(&mut cal, 340, 40);
        assert!(!cal.has_active_animations());
        assert!(cal.panel_rect().h <= 345.0);
    }

    #[test]
    fn calendar_animations_disabled_are_instant() {
        let mut settings = Settings::default();
        settings.appearance.animations = false;
        let root = std::env::temp_dir();

        let mut cal =
            CalendarLayer::new_software(1280, 900, 1.0, &root, &settings).expect("calendar");
        let mut notes: Vec<NotifyNote> = (1..=5).rev().map(sample_calendar_note).collect();
        cal.set_notices(&notes);
        cal.open();
        update_timers_and_animations();
        let _ = cal.render_software_if_needed().expect("initial frame");
        let tall_h = cal.panel_rect().h;
        assert_eq!(cal.displayed_notice_count(), 5);

        // Swipe right past threshold -> instant dismiss without keeping departing card.
        let card0_y = POPOVER_PAD_TOP + 16.0 + 28.0 + 10.0 + 36.0;
        let card0_x = POPOVER_PAD_X + 16.0 + 80.0;
        cal.on_pointer_motion(card0_x, card0_y);
        cal.on_pointer_button(0x110, true);
        cal.on_pointer_motion(card0_x + 135.0, card0_y);
        cal.on_pointer_button(0x110, false);
        update_timers_and_animations();
        assert_eq!(cal.take_actions(), vec![CalendarAction::DismissNotice(5)]);
        notes.remove(0);
        cal.set_notices(&notes);
        assert_eq!(cal.displayed_notice_count(), 4);
        assert!(!cal.has_active_animations());

        // Clear all -> instant empty state and immediate height shrink.
        click_calendar(&mut cal, 16.0 + 340.0, 16.0 + 14.0);
        assert_eq!(cal.take_actions(), vec![CalendarAction::ClearNotices]);
        cal.set_notices(&[]);
        update_timers_and_animations();
        let _ = cal.render_software_if_needed().expect("cleared frame");
        assert_eq!(cal.displayed_notice_count(), 0);
        assert!(!cal.has_active_animations());
        assert!(cal.panel_rect().h < tall_h - 100.0);
    }
}
