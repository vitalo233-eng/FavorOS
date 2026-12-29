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
use favor_config::{quick, Settings};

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
    AppVolume, BannerItem, BannerSpot, QuickTileItem, QuickSection, BannerStackWindow, BtDeviceItem, CalendarPopoverWindow, ControlCenterWindow,
    DayCell, DisplayLight, Icons, Notice, OsdWindow, ShellState, Theme, WifiNetItem,
};

/// Shadow padding around popovers, OSD, and banners inside their Slint windows.
pub const POPOVER_PAD_X: f32 = 32.0;
pub const POPOVER_PAD_TOP: f32 = 24.0;
pub const POPOVER_PAD_BOTTOM: f32 = 40.0;
/// Logical Y position of top-bar popovers (`ControlCenter`, `CalendarPopover`).
pub const POPOVER_TOP_Y: f32 = 42.0;
/// Bottom screen clearance kept below a height-clamped popover.
pub const POPOVER_BOTTOM_MARGIN: f32 = 12.0;
/// Room under the words at the bottom for their shadow; `said` in `shell.slint` keeps it as well.
const HINT_SHADOW: f32 = 16.0;
const MIN_POPOVER_HEIGHT: f32 = 120.0;
const MIN_BANNER_HEIGHT: f32 = 60.0;

/// Narrower than this the screen is that of a phone.
const NARROW: f32 = 600.0;
const CONTROL_CENTER_WIDTH: f32 = 392.0;
/// Width of a tile of the quick settings with usual text, and of the sliders beside the tiles
/// (`control.slint`).
const QUICK_TILE_W: f32 = 177.0;
const QUICK_SIDE_W: f32 = 300.0;
/// Less room than this above the dock is too little for a panel: it covers the dock.
const LOW_ROOM: f32 = 320.0;
const CALENDAR_POPOVER_WIDTH: f32 = 720.0;
const OSD_WIDTH: f32 = 300.0;
const OSD_HEIGHT: f32 = 54.0;
const BANNER_WIDTH: f32 = 380.0;
const TOUCH_BANNER_WIDTH: f32 = 480.0;
/// Every stored notification is listed; five cards are shown, the rest scroll.
const MAX_POPOVER_NOTICES: usize = crate::notify::MAX_HISTORY;
const VISIBLE_POPOVER_NOTICES: usize = 5;
/// Stagger delay between consecutive notification cards during "Clear all".
pub const NOTICE_CLEAR_STAGGER_MS: u64 = 35;
/// Duration a single dismissed card stays in the model while sliding out & spring-collapsing
/// (45 ms lead + 240 ms collapse + 10 ms settle margin).
pub const NOTICE_DISMISS_DURATION_MS: u64 = 295;
/// The same for a card a finger threw out: it first leaves the screen, in 400 ms at most.
const NOTICE_SWEEP_DURATION_MS: u64 = 590;
/// How long a card folds away (a group closing) before its row leaves the list.
pub const NOTICE_FOLD_DURATION_MS: u64 = 330;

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
/// Tallest panel: under the top bar down to the bottom margin, or from the top margin down to
/// the dock (`bottom_anchor`).
pub fn popover_max_height(output_h: f32, bottom_anchor: Option<f32>, dock: f32) -> f32 {
    match bottom_anchor {
        Some(b) => {
            let above_dock = b - 2.0 * POPOVER_BOTTOM_MARGIN;
            if above_dock >= LOW_ROOM { above_dock } else { (output_h - 2.0 * POPOVER_BOTTOM_MARGIN).max(MIN_POPOVER_HEIGHT) }
        }
        None => {
            // Down to the dock at the bottom edge, `dock` thick; a screen too low for that gives
            // the panel its whole height.
            let above_dock = max_popover_panel_height(output_h - dock);
            if above_dock >= LOW_ROOM { above_dock } else { max_popover_panel_height(output_h) }
        }
    }
}

/// Columns and width of the quick settings on a screen `output_w` wide where a panel may be
/// `max_h` high, and whether the sliders stand beside the tiles.
/// `tile` is the width of a tile and the height of a row with its gap, `rows(columns)` the number of rows the tiles take, `rest_h` the height of all but the tiles.
///
/// Two columns, as long as every tile is seen in them; else as many more as the screen is wide
/// enough for. What still does not fit scrolls.
fn quick_columns(output_w: f32, max_h: f32, rest_h: f32, tile: (f32, f32), rows: impl Fn(u32) -> u32) -> (u32, f32, bool) {
    let width = |cols: u32| 28.0 + cols as f32 * (tile.0 + 10.0) - 10.0;
    if output_w < NARROW {
        return (2, popover_width(output_w, CONTROL_CENTER_WIDTH), false);
    }
    let room = output_w - 20.0;
    // A wide low screen: a phone on its side.
    let beside = max_h < rest_h + 3.0 * tile.1;
    let more = if beside { QUICK_SIDE_W + 12.0 } else { 0.0 };
    let tiles_h = if beside { max_h - 28.0 } else { max_h - rest_h } + 10.0;
    let widest = (3..=4).take_while(|c| width(*c) + more <= room).last().unwrap_or(2);
    let cols = (2..=widest).find(|c| rows(*c) as f32 * tile.1 <= tiles_h).unwrap_or(widest);
    (cols, (width(cols) + more).min(room), beside)
}

/// Width of a panel that likes to be `w` wide: on a phone, the screen without narrow margins.
fn popover_width(output_w: f32, w: f32) -> f32 {
    if output_w < NARROW { output_w - 16.0 } else { w }
}

/// Left edge of a popover `w` wide centred over `centre`, kept 10 px inside the screen, or in its
/// middle where there is less room than that (phones).
pub fn popover_x(output_w: f32, w: f32, centre: Option<f32>) -> Option<f32> {
    let room = (output_w - w).max(0.0);
    let margin = (room / 2.0).min(10.0);
    Some((centre? - w / 2.0).clamp(margin, room - margin))
}

/// Top of a panel of height `h`: under the top bar, or right above the dock.
pub fn popover_y(bottom_anchor: Option<f32>, h: f32) -> f32 {
    match bottom_anchor {
        Some(b) => (b - h).max(POPOVER_BOTTOM_MARGIN),
        None => POPOVER_TOP_Y,
    }
}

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

/// A program's sound for the volume mixer: one PipeWire playback stream.
#[derive(Debug, Clone, PartialEq, Default)]
pub struct StreamStatus {
    pub id: u32,
    /// What the program calls itself (`application.name`).
    pub app: String,
    /// Binary name, application id, Flatpak id: names to find its menu entry by.
    pub names: Vec<String>,
    /// 0..=150, the scale of the main volume slider.
    pub volume: f32,
    pub muted: bool,
}

/// The list of the hotspot tile among the drawers of the quick settings.
pub const HOTSPOT_DRAWER: i32 = 17;

/// The mobile network as the panel and the quick settings show it.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct MobileStatus {
    /// 1 no card or it does not work, 2 radio off, 3 no network, 4 connected.
    pub state: i32,
    /// Internet over the card is wanted.
    pub data: bool,
    /// It goes over the card right now.
    pub online: bool,
    /// 0 to 4.
    pub bars: u8,
    /// `4G`
    pub generation: &'static str,
    pub operator: String,
    pub roaming: bool,
}

/// The hotspot as the quick settings show it.
#[derive(Clone, PartialEq, Eq, Default)]
pub struct HotspotStatus {
    /// 0 off, 1 being switched on, 2 on.
    pub state: i32,
    pub name: String,
    pub password: String,
    pub guests: usize,
    /// Why it cannot be switched on.
    pub cannot: Option<favor_hotspot::Why>,
}

impl HotspotStatus {
    /// `None`: nothing on this computer can share.
    pub fn of(s: &favor_hotspot::State) -> Option<Self> {
        use favor_hotspot::Phase;
        s.offered().then(|| Self {
            state: match s.phase {
                Phase::Off => 0,
                Phase::Starting | Phase::Waiting => 1,
                Phase::On => 2,
            },
            name: s.config.name.clone(),
            password: s.config.password.clone(),
            guests: s.live.guests.len(),
            cannot: s.cannot.filter(|_| !s.is_on()),
        })
    }
}

/// Without the name and the password: this may end up in a log.
impl std::fmt::Debug for HotspotStatus {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("HotspotStatus").field("state", &self.state).field("guests", &self.guests).finish_non_exhaustive()
    }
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
    /// The lamp at the camera is lit; `None` without one.
    pub torch: Option<bool>,
    /// Its level and the most it has; `None`: it is only on or off.
    pub torch_level: Option<(u32, u32)>,
    /// Mobile networks; `None` without a modem.
    pub mobile: Option<MobileStatus>,
    /// NFC is on; `None` without an adapter.
    pub nfc: Option<bool>,
    /// Display brightness 0.0..=100.0.
    pub brightness: f32,
    /// Every screen whose brightness can be set, `(name, 0..=100)`; two or more get a slider
    /// each.
    pub displays: Vec<(String, f32)>,
    /// `None` when the machine has no battery (e.g. desktop / VM) -> hides battery indicator.
    pub battery: Option<u8>,
    pub charging: bool,
    /// A cable or a wireless charger gives power, enough or not.
    pub plugged: bool,
    /// It gives less than is used: the battery falls all the same.
    pub weak_source: bool,
    /// Estimated minutes until empty (discharging) or full (charging), rounded to 5; `None` unknown.
    pub battery_minutes: Option<u32>,
    /// Wireless / Bluetooth graphics tablet battery `(device_name, percent)`.
    /// Name, percent, and whether it is charging.
    pub tablet_battery: Option<(String, u8, bool)>,
    pub dnd: bool,
    /// Calls and notifications (`Settings::ring`).
    pub ring: favor_config::Ring,
    pub airplane: bool,
    /// 0 power saver, 1 balanced, 2 performance; `None` without a power profile backend.
    pub power_mode: Option<u8>,
    /// Audio outputs: (PipeWire node id, description, is default).
    pub sinks: Vec<(u32, String, bool)>,
    /// Programs playing sound, for the mixer.
    pub streams: Vec<StreamStatus>,
    /// VPN: (connection name, 0 off / 1 busy / 2 connected); `None` when none is configured.
    pub vpn: Option<(String, i32)>,
    /// `None` when there is no card that could share.
    pub hotspot: Option<HotspotStatus>,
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
            torch: None,
            torch_level: None,
            mobile: None,
            nfc: None,
            brightness: 80.0,
            displays: Vec::new(),
            battery: None,
            charging: false,
            plugged: false,
            weak_source: false,
            battery_minutes: None,
            tablet_battery: None,
            dnd: false,
            ring: favor_config::Ring::Sound,
            airplane: false,
            power_mode: None,
            vpn: None,
            hotspot: None,
            sinks: Vec::new(),
            streams: Vec::new(),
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
    let (hotspot, guests) = status.hotspot.as_ref().map_or((0, 0), |h| (h.state, h.guests as i32));
    if st.get_hotspot_state() != hotspot || st.get_hotspot_guests() != guests {
        st.set_hotspot_state(hotspot);
        st.set_hotspot_guests(guests);
        changed = true;
    }
    let none = MobileStatus::default();
    let m = status.mobile.as_ref().unwrap_or(&none);
    let now = (st.get_mobile_state(), st.get_mobile_data(), st.get_mobile_bars(), st.get_mobile_roaming());
    if now != (m.state, m.data, i32::from(m.bars), m.roaming) || st.get_mobile_generation() != m.generation || st.get_mobile_operator() != m.operator {
        st.set_mobile_state(m.state);
        st.set_mobile_data(m.data);
        st.set_mobile_bars(m.bars.into());
        st.set_mobile_roaming(m.roaming);
        st.set_mobile_generation(m.generation.into());
        st.set_mobile_operator(m.operator.as_str().into());
        changed = true;
    }
    if st.get_nfc() != (status.nfc == Some(true)) {
        st.set_nfc(status.nfc == Some(true));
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
    if st.get_torch() != (status.torch == Some(true)) {
        st.set_torch(status.torch == Some(true));
        changed = true;
    }
    let (tl, tm) = status.torch_level.map_or((0, 0), |(l, m)| (l as i32, m as i32));
    if st.get_torch_max() != tm || st.get_torch_level() != tl {
        st.set_torch_max(tm);
        st.set_torch_level(tl);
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
    let displays: Vec<DisplayLight> = status
        .displays
        .iter()
        .map(|(n, v)| DisplayLight { name: n.as_str().into(), value: v.clamp(0.0, 100.0) })
        .collect();
    let cur = st.get_displays();
    let same_rows = cur.row_count() == displays.len()
        && displays.iter().enumerate().all(|(i, d)| cur.row_data(i).is_some_and(|c| c.name == d.name));
    if same_rows {
        // Same screens: update values in place. Replacing the model would recreate the rows and
        // drop a slider the user is dragging.
        for (i, d) in displays.into_iter().enumerate() {
            if cur.row_data(i).is_some_and(|c| (c.value - d.value).abs() > 0.2) {
                cur.set_row_data(i, d);
                changed = true;
            }
        }
    } else {
        st.set_displays(slint::ModelRc::new(slint::VecModel::from(displays)));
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
    if st.get_plugged() != status.plugged {
        st.set_plugged(status.plugged);
        changed = true;
    }
    if st.get_weak_source() != status.weak_source {
        st.set_weak_source(status.weak_source);
        changed = true;
    }
    let mins = status.battery_minutes.map(|m| m.min(99 * 60) as i32).unwrap_or(-1);
    if st.get_battery_minutes() != mins {
        st.set_battery_minutes(mins);
        changed = true;
    }
    let (tbat, tname) = match &status.tablet_battery {
        Some((name, pct, _)) => (i32::from((*pct).min(100)), name.as_str()),
        None => (-1, ""),
    };
    if st.get_tablet_battery() != tbat {
        st.set_tablet_battery(tbat);
        changed = true;
    }
    if st.get_tablet_battery_name().as_str() != tname {
        st.set_tablet_battery_name(tname.into());
        changed = true;
    }
    if st.get_ring() != status.ring as i32 {
        st.set_ring(status.ring as i32);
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
    ToggleKeepAwake,
    ToggleTorch,
    /// The light of the camera at a level, 0: out; `true`: the finger left the slider.
    SetTorch(u32, bool),
    /// A tile that is only a setting: «dim», «invert», «correct», «onehand».
    ToggleSetting(String),
    ToggleMobile,
    ToggleNfc,
    OpenGameBar,
    ToggleAutoRotate,
    ToggleAutoLight,
    ToggleScreenKeyboard,
    /// The person's own set of tiles, to be saved ([`favor_config::quick`]).
    SetQuickTiles(Vec<String>),
    /// Tablet mode on or off.
    SetTabletMode(bool),
    /// 0 power saver, 1 balanced, 2 performance.
    SetPowerMode(u8),
    ToggleVpn,
    ToggleHotspot,
    HotspotDrawerOpened,
    /// Index into `SystemStatus::sinks`.
    SelectSink(usize),
    /// Volume of one program in the mixer (all of its streams), 0..=100.
    SetAppVolume { ids: Vec<u32>, volume: f32 },
    SetAppMute { ids: Vec<u32>, mute: bool },
    Screenshot,
    ToggleRecord,
    /// Asks what to record and with which sound first.
    ChooseRecord,
    SetVolume(f32),
    ToggleMute,
    SetBrightness(f32),
    /// Brightness of one screen of [`SystemStatus::displays`].
    SetDisplayBrightness(usize, f32),
    /// Keyboard backlight slider, 0.0..=100.0 (snapped to the hardware's levels).
    SetKbdLight(f32),
    OpenSettings,
    /// "Close this app" in the list of who uses the camera: the name of its file.
    ClosePrivacyApp(String),
    /// A page of Settings, of a tile that was held.
    OpenSettingsPage(String),
    /// The player: as [`crate::dock::DockAction::Player`].
    Player { name: String, command: String },
    /// Sound effects of the output on or off (Settings → Sound).
    ToggleSoundFx,
    /// Microphone processing (noise suppression) on or off.
    ToggleDenoise,
    /// Settings → Sound, Equalizer tab.
    OpenSoundSettings,
    Lock,
    PowerMenu,
}

/// The tiles of the menu as the person arranges them, and their model on screen.
struct QuickTiles {
    tiles: Vec<quick::QuickTile>,
    model: Rc<VecModel<QuickTileItem>>,
    sections: Rc<VecModel<QuickSection>>,
    /// Tiles whose hardware or connection this computer does not have now.
    missing: Vec<&'static str>,
    columns: u32,
    /// For a finger: half a tile is a cell too.
    fine: bool,
    /// How they stood before each step of the editing.
    before: Vec<Vec<quick::QuickTile>>,
}

impl QuickTiles {
    fn grid(&self) -> quick::Grid {
        quick::Grid { cols: self.columns, fine: self.fine }
    }

    /// A step back leads somewhere: a tile lifted and put where it was is no step.
    fn can_undo(&self) -> bool {
        self.before.iter().any(|b| *b != self.tiles)
    }

    fn undo(&mut self) {
        while let Some(b) = self.before.pop() {
            if b != self.tiles {
                self.tiles = b;
                break;
            }
        }
    }

    /// The tile selected once `id` is gone: the next one, or the one before; without `id` the first.
    fn beside(&self, id: &str) -> &'static str {
        let seen: Vec<_> = self.tiles.iter().map(|t| t.id).filter(|t| !self.missing.contains(t)).collect();
        match seen.iter().position(|t| *t == id) {
            Some(i) => seen.get(i + 1).or(i.checked_sub(1).and_then(|i| seen.get(i))).copied().unwrap_or(""),
            None => seen.first().copied().unwrap_or(""),
        }
    }

    /// Puts the current places on screen; returns the rows of the menu and of the shelf.
    fn show(&self) -> (i32, i32) {
        let l = quick::layout_in(&self.tiles, self.grid(), |id| !self.missing.contains(&id));
        for (i, p) in l.places.iter().enumerate() {
            let item = QuickTileItem {
                id: p.id.into(),
                shown: p.shown,
                available: p.available,
                row: p.row as i32,
                col: p.col as i32,
                wide: p.wide,
                asked_wide: p.asked_wide,
                span: p.span as i32,
                small: p.small,
                section: p.shelf.0 as i32,
                shelf_row: p.shelf.1 as i32,
                shelf_col: p.shelf.2 as i32,
            };
            if self.model.row_data(i).as_ref() != Some(&item) {
                if i < self.model.row_count() {
                    self.model.set_row_data(i, item);
                } else {
                    self.model.push(item);
                }
            }
        }
        let sections: Vec<_> = l.sections.iter().map(|&(kind, row, rows)| QuickSection { kind: kind as i32, row: row as i32, rows: rows as i32 }).collect();
        if !self.sections.iter().eq(sections.iter().cloned()) {
            self.sections.set_vec(sections);
        }
        (l.rows as i32, l.shelf_rows as i32)
    }
}

/// Embedded Slint `ControlCenterWindow` layer supporting GPU (FemtoVG) and software rendering.
pub struct ControlCenterLayer {
    component: ControlCenterWindow,
    adapter: Rc<LayerWindowAdapter>,
    actions: Rc<RefCell<Vec<ControlAction>>>,
    player: Option<crate::tray::Player>,
    open: bool,
    has_backlight: bool,
    /// Screens with their own brightness slider (0 when there is one slider).
    n_displays: usize,
    has_kbd_light: bool,
    quick: Rc<RefCell<QuickTiles>>,
    /// The keyboard tile has a use on this device.
    keyboard_offered: bool,
    /// Sensors this device has: how it is held, how light it is around.
    can_rotate: bool,
    /// Settings → Games: the game bar is on.
    game_bar: bool,
    can_sense_light: bool,
    /// The screen can mix colours, for the tile «Colour correction».
    mixes_colours: bool,
    has_rendered: bool,
    output_w: f32,
    output_h: f32,
    scale: f32,
    panel_rect: RectF,
    /// The top bar is off: the panel sits above the dock, its bottom edge at this y.
    bottom_anchor: Option<f32>,
    /// What the dock takes at the bottom, left and right edges.
    dock_insets: (f32, f32, f32),
    /// Above the dock: centre of the button that opened it (the panel opens over it).
    anchor_x: Option<f32>,
    window_rect: RectF,
    last_pointer: Cell<LogicalPosition>,
    pointer_inside: Cell<bool>,
    pointer_pressed: Cell<bool>,
    sw_buf: Vec<PremultipliedRgbaColor>,
    sw_rgba: Vec<u8>,
    mixer: Mixer,
}

/// Programs playing sound, one row each with the program's name, icon and own volume.
struct Mixer {
    data_dirs: Vec<PathBuf>,
    lang: String,
    catalog: Vec<apps::App>,
    scanned: Option<Instant>,
    streams: Vec<StreamStatus>,
    /// Stream ids and the mute state of each row; the row callbacks read them.
    groups: Rc<RefCell<Vec<(Vec<u32>, bool)>>>,
    keys: Vec<String>,
    model: Rc<VecModel<AppVolume>>,
    icons: HashMap<String, Image>,
}

impl Mixer {
    fn new(lang: &str) -> Self {
        Self {
            data_dirs: apps::data_dirs(&favor_config::favor_root().join("flatpak")),
            lang: lang.to_string(),
            catalog: Vec::new(),
            scanned: None,
            streams: Vec::new(),
            groups: Rc::default(),
            keys: Vec::new(),
            model: Rc::new(VecModel::default()),
            icons: HashMap::new(),
        }
    }

    fn find_app(&self, s: &StreamStatus) -> Option<&apps::App> {
        s.names.iter().chain(std::iter::once(&s.app)).filter(|n| !n.is_empty()).find_map(|n| apps::for_window(&self.catalog, n))
    }

    /// Rebuilds the rows from the streams; `true` when rows came or went.
    fn update(&mut self, streams: &[StreamStatus]) -> bool {
        if streams == self.streams.as_slice() {
            return false;
        }
        self.streams = streams.to_vec();
        // The menu entries are read once and again when a program is not found in them (it
        // was installed after), at most every 20 seconds.
        let stale = self.scanned.is_none_or(|t| t.elapsed() > Duration::from_secs(20));
        if stale && (self.scanned.is_none() || streams.iter().any(|s| self.find_app(s).is_none())) {
            self.catalog = apps::scan(&self.data_dirs, &self.lang);
            self.scanned = Some(Instant::now());
        }
        // One row per program, whatever number of streams it plays.
        let mut rows: Vec<(String, String, String, Vec<u32>, f32, bool)> = Vec::new();
        for s in streams {
            let app = self.find_app(s);
            let key = app.map(|a| a.id.clone()).unwrap_or_else(|| s.app.to_lowercase());
            let (name, icon) = match app {
                Some(a) => (a.name.clone(), a.icon.clone()),
                None => (s.app.clone(), s.names.last().cloned().unwrap_or_default()),
            };
            match rows.iter_mut().find(|r| r.0 == key) {
                Some(r) => {
                    r.3.push(s.id);
                    r.4 = r.4.max(s.volume);
                    r.5 &= s.muted;
                }
                None => rows.push((key, name, icon, vec![s.id], s.volume, s.muted)),
            }
        }
        *self.groups.borrow_mut() = rows.iter().map(|r| (r.3.clone(), r.5)).collect();
        let keys: Vec<String> = rows.iter().map(|r| r.0.clone()).collect();
        let items: Vec<AppVolume> = rows
            .iter()
            .map(|(key, name, icon, _, volume, muted)| {
                let image = self
                    .icons
                    .entry(key.clone())
                    .or_insert_with(|| {
                        apps::find_icon(&self.data_dirs, icon)
                            .or_else(|| apps::find_icon(&self.data_dirs, key))
                            .and_then(|p| Image::load_from_path(&p).ok())
                            .unwrap_or_default()
                    })
                    .clone();
                AppVolume { name: name.into(), icon: image, volume: volume.min(100.0), muted: *muted }
            })
            .collect();
        if keys == self.keys {
            // Same programs: touch only the rows that changed, a slider being dragged keeps going.
            for (i, it) in items.into_iter().enumerate() {
                let old = self.model.row_data(i);
                if old.as_ref().is_none_or(|o| (o.volume - it.volume).abs() > 0.5 || o.muted != it.muted) {
                    self.model.set_row_data(i, it);
                }
            }
            false
        } else {
            self.keys = keys;
            self.model.set_vec(items);
            true
        }
    }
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
        let (output_w, output_h, scale) = crate::inner_output(output_w, output_h, scale);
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
        bind_cb!(on_keep_awake_toggled, ControlAction::ToggleKeepAwake);
        bind_cb!(on_auto_rotate_toggled, ControlAction::ToggleAutoRotate);
        bind_cb!(on_auto_light_toggled, ControlAction::ToggleAutoLight);
        bind_cb!(on_torch_toggled, ControlAction::ToggleTorch);
        component.on_torch_changed({
            let q = actions.clone();
            move |level, last| q.borrow_mut().push(ControlAction::SetTorch(level.max(0) as u32, last))
        });
        bind_cb!(on_mobile_toggled, ControlAction::ToggleMobile);
        bind_cb!(on_nfc_toggled, ControlAction::ToggleNfc);
        {
            let q = actions.clone();
            component.on_setting_toggled(move |id| q.borrow_mut().push(ControlAction::ToggleSetting(id.into())));
        }
        bind_cb!(on_game_bar, ControlAction::OpenGameBar);
        bind_cb!(on_screen_keyboard_toggled, ControlAction::ToggleScreenKeyboard);
        bind_cb!(on_vpn_toggled, ControlAction::ToggleVpn);
        bind_cb!(on_hotspot_toggled, ControlAction::ToggleHotspot);
        bind_cb!(on_hotspot_drawer_opened, ControlAction::HotspotDrawerOpened);
        bind_cb!(on_record_toggled, ControlAction::ToggleRecord);
        bind_cb!(on_mute_toggled, ControlAction::ToggleMute);
        bind_cb!(on_open_settings, ControlAction::OpenSettings);
        bind_cb!(on_privacy_more, ControlAction::OpenSettingsPage("privacy".into()));
        {
            let (q, weak) = (actions.clone(), component.as_weak());
            component.on_privacy_close(move |i| {
                use slint::Model;
                let Some(c) = weak.upgrade() else { return };
                if let Some(u) = c.global::<ShellState>().get_privacy_uses().row_data(i as usize) {
                    q.borrow_mut().push(ControlAction::ClosePrivacyApp(u.program.to_string()));
                }
            });
        }
        bind_cb!(on_fx_toggled, ControlAction::ToggleSoundFx);
        bind_cb!(on_denoise_toggled, ControlAction::ToggleDenoise);
        bind_cb!(on_open_sound_settings, ControlAction::OpenSoundSettings);
        bind_cb!(on_lock, ControlAction::Lock);
        bind_cb!(on_power_menu, ControlAction::PowerMenu);
        {
            let q = actions.clone();
            crate::tray::on_player_command(&component.global::<ShellState>(), component.as_weak(), move |name, command| {
                q.borrow_mut().push(ControlAction::Player { name, command });
            });
        }
        {
            let q = actions.clone();
            component.on_tile_held(move |page| {
                if page == "record" {
                    q.borrow_mut().push(ControlAction::ChooseRecord);
                } else if !page.is_empty() {
                    q.borrow_mut().push(ControlAction::OpenSettingsPage(page.to_string()));
                }
            });
        }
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
            component.on_display_brightness_changed(move |i, v| {
                q.borrow_mut().push(ControlAction::SetDisplayBrightness(i.max(0) as usize, v.clamp(5.0, 100.0)));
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

        let quick = Rc::new(RefCell::new(QuickTiles {
            tiles: quick::tiles(&settings.panel.quick_tiles),
            model: Rc::new(VecModel::default()),
            sections: Rc::new(VecModel::default()),
            missing: Vec::new(),
            columns: 2,
            fine: component.global::<Theme>().get_touch(),
            before: Vec::new(),
        }));
        component.set_quick_tiles(ModelRc::from(quick.borrow().model.clone()));
        component.set_shelf_sections(ModelRc::from(quick.borrow().sections.clone()));
        macro_rules! edit_tiles {
            ($on:ident, |$tiles:ident, $missing:ident, $columns:ident $(, $arg:ident)*| $body:expr) => {{
                let (state, weak) = (quick.clone(), component.as_weak());
                component.$on(move |$($arg),*| {
                    let rows = {
                        let mut state = state.borrow_mut();
                        let $columns = state.grid();
                        let QuickTiles { tiles: $tiles, missing: $missing, .. } = &mut *state;
                        $body;
                        state.show()
                    };
                    if let Some(c) = weak.upgrade() {
                        c.set_quick_rows(rows.0);
                        c.set_shelf_rows(rows.1);
                        c.set_can_undo(state.borrow().can_undo());
                    }
                });
            }};
        }
        edit_tiles!(on_tile_placed, |tiles, missing, grid, id, row, col| {
            quick::place_in(tiles, &id, grid, row.max(0) as u32, col.max(0) as u32, |t| !missing.contains(&t))
        });
        edit_tiles!(on_tile_hidden, |tiles, _missing, _grid, id| quick::hide(tiles, &id));
        edit_tiles!(on_tile_resized, |tiles, _missing, grid, id| if grid.fine { quick::toggle_small(tiles, &id) } else { quick::toggle_wide(tiles, &id) });
        edit_tiles!(on_tiles_reset, |tiles, _missing, _grid| *tiles = quick::tiles(&[]));
        {
            let state = quick.clone();
            component.on_tiles_mark(move || {
                let state = &mut *state.borrow_mut();
                if state.before.last() != Some(&state.tiles) {
                    state.before.push(state.tiles.clone());
                }
            });
        }
        {
            let (state, weak) = (quick.clone(), component.as_weak());
            component.on_tiles_undo(move || {
                let rows = {
                    let mut state = state.borrow_mut();
                    state.undo();
                    state.show()
                };
                if let Some(c) = weak.upgrade() {
                    c.set_quick_rows(rows.0);
                    c.set_shelf_rows(rows.1);
                    c.set_can_undo(state.borrow().can_undo());
                    if !state.borrow().tiles.iter().any(|t| c.get_selected_tile() == t.id) {
                        c.set_selected_tile(state.borrow().beside("").into());
                    }
                }
            });
        }
        {
            let state = quick.clone();
            component.on_tile_beside(move |id| state.borrow().beside(&id).into());
        }
        {
            let (state, q) = (quick.clone(), actions.clone());
            component.on_tiles_done(move || {
                state.borrow_mut().before.clear();
                q.borrow_mut().push(ControlAction::SetQuickTiles(quick::to_saved(&state.borrow().tiles)));
            });
        }
        {
            let q = actions.clone();
            component.on_tablet_mode_selected(move |on| q.borrow_mut().push(ControlAction::SetTabletMode(on)));
        }
        {
            let q = actions.clone();
            component.on_power_mode_selected(move |m| {
                q.borrow_mut().push(ControlAction::SetPowerMode(m.clamp(0, 2) as u8));
            });
        }

        let mixer = Mixer::new(&settings.locale.language);
        component.set_app_volumes(ModelRc::from(mixer.model.clone()));
        {
            let (q, groups) = (actions.clone(), mixer.groups.clone());
            component.on_app_volume_changed(move |i, v| {
                if let Some((ids, _)) = groups.borrow().get(i as usize) {
                    q.borrow_mut().push(ControlAction::SetAppVolume { ids: ids.clone(), volume: v.clamp(0.0, 100.0) });
                }
            });
        }
        {
            let (q, groups) = (actions.clone(), mixer.groups.clone());
            component.on_app_mute_toggled(move |i| {
                if let Some((ids, muted)) = groups.borrow().get(i as usize) {
                    q.borrow_mut().push(ControlAction::SetAppMute { ids: ids.clone(), mute: !muted });
                }
            });
        }
        component
            .show()
            .map_err(|e| format!("ControlCenterWindow::show failed: {e}"))?;

        let mut layer = Self {
            component,
            adapter,
            actions,
            open: false,
            has_backlight: false,
            n_displays: 0,
            has_kbd_light: false,
            quick,
            keyboard_offered: false,
            can_rotate: favor_config::board::can_rotate(),
            game_bar: false,
            can_sense_light: favor_config::board::can_sense_light(),
            mixes_colours: false,
            player: None,
            has_rendered: false,
            output_w: output_w.max(1) as f32,
            output_h: output_h.max(1) as f32,
            scale,
            panel_rect: RectF::new(0.0, POPOVER_TOP_Y, CONTROL_CENTER_WIDTH, 484.0),
            bottom_anchor: None,
            dock_insets: (0.0, 0.0, 0.0),
            anchor_x: None,
            window_rect: RectF::new(0.0, 0.0, CONTROL_CENTER_WIDTH + 2.0 * POPOVER_PAD_X, 548.0),
            last_pointer: Cell::new(LogicalPosition::new(0.0, 0.0)),
            pointer_inside: Cell::new(false),
            pointer_pressed: Cell::new(false),
            sw_buf: Vec::new(),
            sw_rgba: Vec::new(),
            mixer,
        };
        layer.apply_settings(settings);
        layer.recompute_layout(true);
        Ok(layer)
    }

    pub fn is_open(&self) -> bool {
        self.open
    }

    /// Flips a sound effects switch on screen at once; the saved settings follow.
    pub fn flip_sound_fx(&mut self, mic: bool) {
        if mic {
            self.component.set_denoise_on(!self.component.get_denoise_on());
        } else {
            self.component.set_fx_on(!self.component.get_fx_on());
        }
        if self.open {
            self.adapter.request_redraw_now();
        }
    }

    pub fn is_pointer_pressed(&self) -> bool {
        self.open && self.pointer_pressed.get()
    }

    /// Visible glass popover rectangle in output-local logical coordinates.
    /// Its list cannot go further up: a finger that pulls on closes it.
    pub fn is_at_end(&self) -> bool {
        self.component.get_at_end()
    }

    pub fn panel_rect(&self) -> RectF {
        self.panel_rect.times(crate::elements())
    }

    /// Shadow-padded window rectangle in output-local logical coordinates.
    pub fn window_rect(&self) -> RectF {
        self.window_rect.times(crate::elements())
    }

    pub fn physical_size(&self) -> (u32, u32) {
        self.adapter.physical_size()
    }

    /// Applies dark mode, accent colour, and animation settings through the shared helper.
    pub fn apply_theme(&mut self, theme: crate::ShellTheme) -> bool {
        let changed = crate::apply_theme_to_global(&self.component.global::<Theme>(), theme.scaled_whole());
        if changed && self.open {
            self.adapter.request_redraw_now();
        }
        if changed {
            self.recompute_layout(false);
        }
        changed
    }

    /// Current `Theme.accent` colour applied to this layer as `[r, g, b]`.
    pub fn theme_accent_rgb(&self) -> [u8; 3] {
        crate::theme_accent_rgb(&self.component.global::<Theme>())
    }

    /// Tile «Keep awake»: asked for by the person, and the program that keeps the screen on.
    pub fn set_keep_awake(&mut self, on: bool, by: &str) {
        let st = self.component.global::<ShellState>();
        if st.get_keep_awake() != on || st.get_awake_by() != by {
            st.set_keep_awake(on);
            st.set_awake_by(by.into());
            self.adapter.request_redraw_now();
        }
    }

    /// Tile «On-screen keyboard»: it is up now, and this device has a use for it.
    pub fn set_screen_keyboard(&mut self, up: bool, offered: bool) {
        if self.keyboard_offered != offered {
            self.keyboard_offered = offered;
            {
                let missing = &mut self.quick.borrow_mut().missing;
                missing.retain(|id| *id != "keyboard");
                if !offered {
                    missing.push("keyboard");
                }
            }
            self.show_quick_tiles();
            self.recompute_layout(false);
            self.adapter.request_redraw_now();
        }
        let st = self.component.global::<ShellState>();
        if st.get_screen_keyboard() != up {
            st.set_screen_keyboard(up);
            self.adapter.request_redraw_now();
        }
    }

    /// For pictures: the end of the page where the tiles are edited, and the question about a reset.
    #[doc(hidden)]
    pub fn show_edit_end(&self, asking: bool) {
        self.component.invoke_to_end();
        self.component.set_asking(asking);
        self.adapter.request_redraw_now();
    }

    /// For pictures.
    #[doc(hidden)]
    pub fn show_torch_card(&self) {
        self.component.set_torch_open(true);
        self.adapter.request_redraw_now();
    }

    /// Puts the tiles where the person keeps them.
    fn show_quick_tiles(&self) {
        {
            let mut q = self.quick.borrow_mut();
            q.fine = self.component.global::<Theme>().get_touch();
            self.component.set_cells(q.grid().cells() as i32);
        }
        let (rows, shelf) = self.quick.borrow().show();
        self.component.set_quick_rows(rows);
        self.component.set_shelf_rows(shelf);
    }

    /// Ends editing of the tiles; what was arranged is saved.
    fn finish_editing(&mut self) -> bool {
        if !self.component.get_editing() {
            return false;
        }
        self.component.set_editing(false);
        self.component.set_can_undo(false);
        self.component.invoke_tiles_done();
        self.adapter.request_redraw_now();
        true
    }

    /// Tiles «Auto-rotate» and «Auto brightness».
    pub fn set_sensor_tiles(&mut self, display: &favor_config::Display) {
        let st = self.component.global::<ShellState>();
        let (rotates, lights) = (display.rotates(), display.auto_brightness);
        if st.get_auto_rotate() != rotates || st.get_auto_light() != lights {
            st.set_auto_rotate(rotates);
            st.set_auto_light(lights);
            self.adapter.request_redraw_now();
        }
    }

    pub fn set_mixes_colours(&mut self, can: bool) {
        self.mixes_colours = can;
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
            crate::ShellTheme::from_settings(settings).scaled_whole(),
        );
        // The drawer shows the shared output settings (per-device ones apply all the same).
        let fx = &settings.audio.fx;
        let out = if fx.per_device { fx.devices.values().next().unwrap_or(&fx.output) } else { &fx.output };
        self.component.set_fx_on(out.enabled);
        self.component.set_fx_preset(out.preset.as_str().into());
        self.component.set_denoise_on(fx.mic.enabled);
        let st = self.component.global::<ShellState>();
        if st.get_show_battery_percent() != settings.panel.show_battery_percent {
            st.set_show_battery_percent(settings.panel.show_battery_percent);
        }
        st.set_tablet_mode(settings.desktop.tablet_mode);
        let v = &settings.display.vision;
        st.set_dim(v.dim);
        st.set_invert(v.invert);
        st.set_correct(v.correct);
        st.set_one_hand(settings.desktop.one_hand);
        self.set_sensor_tiles(&settings.display);
        self.game_bar = settings.gaming.gamebar_enabled;
        // Not while the person moves them.
        if !self.component.get_editing() {
            self.quick.borrow_mut().tiles = quick::tiles(&settings.panel.quick_tiles);
            self.show_quick_tiles();
        }
        self.recompute_layout(false);
        if self.open {
            self.adapter.request_redraw_now();
        }
    }

    /// Pushes live `SystemStatus` into this layer's `ShellState`.
    pub fn apply_system_status(&mut self, status: &SystemStatus) -> bool {
        let st = self.component.global::<ShellState>();
        let mut changed = apply_system_status_to_shell_state(&st, status);
        changed |= self.mixer.streams != status.streams;
        if let Some(h) = &status.hotspot {
            let why = h.cannot.map_or("", favor_hotspot::text::why);
            if st.get_hotspot_why() != why {
                st.set_hotspot_why(why.into());
                changed = true;
            }
            if (st.get_hotspot_name().as_str(), st.get_hotspot_password().as_str()) != (&h.name, &h.password) {
                st.set_hotspot_name(h.name.as_str().into());
                st.set_hotspot_password(h.password.as_str().into());
                st.set_hotspot_code(favor_hotspot::qr::draw(&h.name, &h.password).map_or_else(slint::Image::default, |(rgba, side)| {
                    slint::Image::from_rgba8(slint::SharedPixelBuffer::clone_from_slice(&rgba, side, side))
                }));
                changed = true;
            }
        }
        let mixer_rows = self.mixer.update(&status.streams);
        let kbd = status.kbd_light.is_some_and(|(_, m)| m > 1);
        let missing: Vec<&'static str> = [
            ("wifi", status.has_wifi || status.ethernet_connected),
            ("bluetooth", status.has_bt),
            ("power", status.power_mode.is_some()),
            ("vpn", status.vpn.is_some()),
            ("hotspot", status.hotspot.is_some()),
            ("keyboard", self.keyboard_offered),
            ("rotate", self.can_rotate),
            ("autolight", self.can_sense_light),
            ("torch", status.torch.is_some()),
            ("gamebar", self.game_bar),
            ("mobile", status.mobile.is_some()),
            ("nfc", status.nfc.is_some()),
            ("dim", st.get_tablet_mode()),
            ("invert", st.get_tablet_mode()),
            ("correct", st.get_tablet_mode() && self.mixes_colours),
            ("onehand", st.get_tablet_mode()),
        ]
        .into_iter()
        .filter_map(|(id, has)| (!has).then_some(id))
        .collect();
        let tiles_changed = self.quick.borrow().missing != missing;
        if tiles_changed {
            self.quick.borrow_mut().missing = missing;
            self.show_quick_tiles();
        }
        let n_displays = if status.displays.len() >= 2 { status.displays.len() } else { 0 };
        let rows_changed = mixer_rows
            || self.has_backlight != status.has_backlight
            || self.n_displays != n_displays
            || self.has_kbd_light != kbd
            || tiles_changed;
        self.has_backlight = status.has_backlight;
        self.n_displays = n_displays;
        self.has_kbd_light = kbd;
        if changed || rows_changed {
            self.recompute_layout(false);
        }
        if changed && self.open {
            self.adapter.request_redraw_now();
        }
        changed
    }

    /// Updates the screen-recording tile state ("Screen recording" / "Stop recording" + timer).
    pub fn set_recording(&mut self, active: bool, time: crate::topbar::RecordTime) -> bool {
        let st = self.component.global::<ShellState>();
        let time_str = time.text();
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
        let (output_w, output_h, scale) = crate::inner_output(output_w, output_h, scale);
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

    /// The program that plays now; none closes its card.
    /// Who uses the camera, the microphone and the screen: whether it can be closed, and whether
    /// it still does. What did not change is left alone: an open card stays open.
    pub fn set_privacy_uses(&mut self, uses: &[(bool, favor_config::privacy::Usage, bool)]) {
        use slint::Model;
        let new: Vec<crate::ui::PrivacyUse> = uses
            .iter()
            .map(|(closable, u, active)| crate::ui::PrivacyUse {
                sensor: match u.sensor.as_str() {
                    "camera" => 0,
                    "microphone" => 1,
                    _ => 2,
                },
                app: u.app.as_str().into(),
                program: u.program.as_str().into(),
                active: *active,
                closable: *closable,
            })
            .collect();
        let st = self.component.global::<ShellState>();
        if !st.get_privacy_uses().iter().eq(new.iter().cloned()) {
            st.set_privacy_uses(std::rc::Rc::new(slint::VecModel::from(new)).into());
            self.adapter.request_redraw_now();
        }
    }

    pub fn show_privacy_list(&mut self) {
        self.component.global::<ShellState>().set_privacy_list(true);
        self.adapter.request_redraw_now();
    }

    pub fn set_player(&mut self, player: Option<&crate::tray::Player>) {
        self.player = player.cloned();
        crate::tray::show_player(&self.component.global::<ShellState>(), player);
        self.recompute_layout(false);
        self.adapter.request_redraw_now();
    }

    /// Opens the list of what the sound can go to.
    pub fn show_sound_outputs(&mut self) {
        self.component.set_sinks_open(true);
    }

    pub fn open(&mut self) {
        self.component.global::<ShellState>().set_privacy_list(false);
        self.open = true;
        self.pointer_pressed.set(false);
        self.actions.borrow_mut().clear();
        // Where the song is by now.
        let st = self.component.global::<ShellState>();
        crate::tray::show_player(&st, self.player.as_ref());
        st.set_player_seen(true);
        self.component.set_expanded_drawer(0);
        self.component.invoke_to_top();
        self.component.set_pending_wifi_ssid(SharedString::new());
        self.component.set_wifi_password(SharedString::new());
        self.component.set_show_wifi_password(false);
        self.component.set_sinks_open(false);
        self.component.set_displays_open(false);
        self.recompute_layout(false);
        self.adapter.request_redraw_now();
    }

    /// The panel starts to leave the screen: ends editing first and returns what is to be saved.
    pub fn about_to_close(&mut self) -> Vec<ControlAction> {
        if self.finish_editing() { self.take_actions() } else { Vec::new() }
    }

    pub fn close(&mut self) {
        if self.open {
            self.open = false;
            self.component.global::<ShellState>().set_player_seen(false);
            self.pointer_pressed.set(false);
            self.component.set_editing(false);
            self.component.set_torch_open(false);
            self.component.set_expanded_drawer(0);
            self.component.set_pending_wifi_ssid(SharedString::new());
            self.component.set_wifi_password(SharedString::new());
            self.component.set_show_wifi_password(false);
            self.component.set_sinks_open(false);
            self.component.set_displays_open(false);
            self.on_pointer_leave();
            self.actions.borrow_mut().clear();
        }
    }

    /// Currently expanded inline drawer (`0` none, `1` Wi-Fi, `2` Bluetooth, `3` modes,
    /// [`HOTSPOT_DRAWER`]).
    /// Middle of the button that opens the list of the tile `id`, in the panel not yet scrolled.
    pub fn list_button(&self, id: &str) -> (f32, f32) {
        let q = self.quick.borrow();
        let l = quick::layout_in(&q.tiles, q.grid(), |id| !q.missing.contains(&id));
        let Some(p) = l.places.iter().find(|p| p.id == id) else { return (0.0, 0.0) };
        let grid = self.component.get_panel_w() - 28.0 - if self.component.get_beside() { QUICK_SIDE_W + 12.0 } else { 0.0 };
        let step = (grid + 10.0) / q.grid().cells() as f32;
        let end = 14.0 + (p.col + p.span) as f32 * step - 10.0;
        (end - 17.0, 14.0 + (p.row as f32 + 0.5) * self.tile_size().1 - 5.0)
    }

    pub fn expanded_drawer(&self) -> i32 {
        self.component.get_expanded_drawer()
    }

    /// Programmatically sets the expanded inline drawer (`0` none, `1` Wi-Fi, `2` Bluetooth, `3` modes).
    pub fn set_expanded_drawer(&mut self, drawer: i32) {
        let clamped = if drawer == HOTSPOT_DRAWER { drawer } else { drawer.clamp(0, 3) };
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
        if self.component.get_torch_open() {
            self.component.set_torch_open(false);
            self.adapter.request_redraw_now();
            return true;
        }
        // "Back" first leaves the question and the choice of a place.
        if self.component.get_asking() || self.component.get_placing() {
            self.component.set_asking(false);
            self.component.set_placing(false);
            self.adapter.request_redraw_now();
            return true;
        }
        if self.finish_editing() {
            return true;
        }
        if self.component.get_expanded_drawer() != 0 {
            self.component.set_expanded_drawer(0);
            self.adapter.request_redraw_now();
            return true;
        }
        if self.component.get_sinks_open() || self.component.get_displays_open() {
            self.component.set_sinks_open(false);
            self.component.set_displays_open(false);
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

    /// Width of a tile and height of a row with its gap: they grow a little with the text
    /// (`Theme.tall`).
    fn tile_size(&self) -> (f32, f32) {
        let theme = self.component.global::<Theme>();
        let more = 1.0 + (theme.get_text_scale() - 1.0).max(0.0) * 0.6;
        ((QUICK_TILE_W * more).round(), if theme.get_touch() { 72.0 } else { 62.0 } * more + 10.0)
    }

    /// Everything in the panel but the tiles: edges, gaps, sliders and the row of buttons.
    fn rest_height(&self) -> f32 {
        let touch = self.component.global::<Theme>().get_touch();
        let (slider, button) = if touch { (52.0, 48.0) } else { (32.0, 38.0) };
        let sliders = 1.0 + f32::from(u8::from(self.has_backlight)) + f32::from(u8::from(self.has_kbd_light));
        // What plays stands above the tiles.
        let player = if touch && self.player.is_some() { 92.0 } else { 0.0 };
        player + 28.0 + 24.0 + 20.0 + sliders * (slider + 6.0) - 6.0 + button
    }

    fn estimated_panel_height(&self) -> f32 {
        let tiles = self.tile_size().1 * self.component.get_quick_rows().max(0) as f32 - 10.0;
        if self.component.get_beside() {
            (tiles + 28.0).max(self.rest_height() - 12.0)
        } else {
            tiles + self.rest_height()
        }
    }

    fn max_panel_height(&self) -> f32 {
        popover_max_height(self.output_h, self.bottom_anchor, self.dock_insets.0)
    }

    /// As many columns of tiles as this screen asks for. Not while the person moves the tiles.
    fn choose_columns(&self) {
        if self.component.get_editing() {
            return;
        }
        let (cols, w, beside) = {
            let q = self.quick.borrow();
            let rows = |cols| quick::layout_in(&q.tiles, quick::Grid { cols, fine: q.fine }, |id| !q.missing.contains(&id)).rows;
            quick_columns(self.output_w, self.max_panel_height(), self.rest_height(), self.tile_size(), rows)
        };
        self.component.set_panel_w(w);
        self.component.set_beside(beside);
        if self.quick.borrow().columns != cols {
            self.quick.borrow_mut().columns = cols;
            self.component.set_columns(cols as i32);
            self.show_quick_tiles();
        }
    }

    fn apply_panel_height(&mut self, panel_h: f32, initial: bool) {
        let clamped_h = panel_h.ceil().clamp(MIN_POPOVER_HEIGHT, self.max_panel_height());
        let w = self.component.get_panel_w();
        let px = popover_x(self.output_w, w, self.bottom_anchor.and(self.anchor_x))
            .unwrap_or((self.output_w - self.dock_insets.2 - w - 10.0).max(8.0));
        let py = popover_y(self.bottom_anchor, clamped_h);
        let win_w = (w + 2.0 * POPOVER_PAD_X).ceil();
        let win_h = (clamped_h + POPOVER_PAD_TOP + POPOVER_PAD_BOTTOM).ceil();

        self.panel_rect = RectF::new(px, py, w, clamped_h);
        self.window_rect = RectF::new(px - POPOVER_PAD_X, py - POPOVER_PAD_TOP, win_w, win_h);
        if initial {
            self.adapter
                .sync_initial_geometry(win_w as u32, win_h as u32, self.scale);
        } else {
            self.adapter
                .set_logical_size_and_scale(win_w as u32, win_h as u32, self.scale);
        }
    }

    /// The top bar is off: open above the dock (bottom edge at `y`); `None` under the top bar.
    pub fn set_bottom_anchor(&mut self, y: Option<f32>) {
        let y = y.map(|y| y / crate::elements());
        if self.bottom_anchor != y {
            self.bottom_anchor = y;
            self.recompute_layout(false);
        }
    }

    /// Above a bottom dock: centred over its button at `x` (kept on screen); `None` at the
    /// right edge.
    pub fn set_anchor_x(&mut self, x: Option<f32>) {
        let x = x.map(|x| x / crate::elements());
        if self.anchor_x != x {
            self.anchor_x = x;
            self.recompute_layout(false);
        }
    }

    /// The dock on the screen: how much it takes at the bottom, left and right edges.
    pub fn set_dock_insets(&mut self, (bottom, left, right): (f32, f32, f32)) {
        let k = crate::elements();
        let insets = (bottom / k, left / k, right / k);
        if self.dock_insets != insets {
            self.dock_insets = insets;
            self.recompute_layout(false);
        }
    }

    fn recompute_layout(&mut self, initial: bool) {
        self.component.set_max_panel_h(self.max_panel_height());
        self.choose_columns();
        let est_h = self.estimated_panel_height();
        let measured = self.component.get_panel_height();
        let max_h = self.max_panel_height();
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
        let max_h = self.max_panel_height();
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
        let pos = LogicalPosition::new(local_x / crate::elements(), local_y / crate::elements());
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
    /// The player: as [`crate::dock::DockAction::Player`].
    Player { name: String, command: String },
    /// The card under the finger came off its place, or caught there again.
    Felt,
    ClearNotices,
    DismissNotice(u32),
    OpenNotice(u32),
    /// A button of a note.
    Use { id: u32, key: String },
    /// A field for an answer opened or closed.
    Typing { id: u32, on: bool },
    Reply { id: u32, text: String },
    /// These come back after so many minutes.
    Snooze { ids: Vec<u32>, minutes: u32 },
    /// The program of a note may make itself heard, or not.
    Loud { id: u32, loud: bool },
    /// The program of a note says nothing more.
    TurnOff(u32),
    /// The page of the settings about the program of a note.
    NoteSettings(u32),
    /// The buttons beside «Clear» in touch mode: a page of Settings.
    Page(&'static str),
    /// The notes without a sound are not needed any more.
    ClearQuiet(Vec<u32>),
}

struct CalendarNoticeState {
    /// Touch mode: the notes without a sound, which stand last.
    quiet: Vec<u32>,
    /// The note whose card says for how long it is put to sleep; it goes when the card closes.
    snooze: Option<(u32, u32)>,
    model: Rc<VecModel<Notice>>,
    displayed_ids: Vec<u32>,
    departing: HashMap<u32, Instant>,
    clear_anim_until: Option<Instant>,
    open: bool,
    animations: bool,
    /// Group key (the app) of every displayed card, by note id.
    group_of: HashMap<u32, String>,
    /// A closed group's leading card → the older notes folded under it.
    folded: HashMap<u32, Vec<u32>>,
    /// Keys of the buttons of every displayed card.
    keys_of: HashMap<u32, Vec<String>>,
    /// The note an answer is being typed to.
    typing: Option<u32>,
    /// The group whose card or chip was clicked to open or close it.
    group_toggle: Option<String>,
}

impl CalendarNoticeState {
    /// The note of a row that is not on its way out.
    fn note_at(&self, row: i32) -> Option<u32> {
        let id = *self.displayed_ids.get(usize::try_from(row).ok()?)?;
        (self.clear_anim_until.is_none() && !self.departing.contains_key(&id)).then_some(id)
    }

    /// The chosen sleep; a closed group sleeps as a whole.
    fn take_snooze(&mut self) -> Option<CalendarAction> {
        let (id, minutes) = self.snooze.take()?;
        let ids = std::iter::once(id).chain(self.folded.get(&id).into_iter().flatten().copied()).collect();
        Some(CalendarAction::Snooze { ids, minutes })
    }

    fn set_groups(&mut self, rows: &[NoticeRow<'_>]) {
        self.group_of = rows.iter().map(|r| (r.note.id, r.note.app.clone())).collect();
        self.keys_of = rows.iter().map(|r| (r.note.id, buttons_of(r.note).0)).collect();
        self.folded = rows
            .iter()
            .filter(|r| !r.folded.is_empty())
            .map(|r| (r.note.id, r.folded.clone()))
            .collect();
    }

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
    player: Option<crate::tray::Player>,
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
    rules: favor_config::Notifications,
    /// Notes of the system itself, which no rule holds for.
    fixed_notes: HashSet<u32>,
    /// Apps whose grouped notifications are opened out (closed again with the panel).
    expanded_groups: HashSet<String>,
    output_w: f32,
    output_h: f32,
    scale: f32,
    panel_rect: RectF,
    /// The top bar is off: the panel sits above the dock, its bottom edge at this y.
    bottom_anchor: Option<f32>,
    /// What the dock takes at the bottom, left and right edges.
    dock_insets: (f32, f32, f32),
    /// Above the dock: centre of the button that opened it (the panel opens over it).
    anchor_x: Option<f32>,
    window_rect: RectF,
    last_pointer: Cell<LogicalPosition>,
    pointer_inside: Cell<bool>,
    pointer_pressed: Cell<bool>,
    sw_buf: Vec<PremultipliedRgbaColor>,
    sw_rgba: Vec<u8>,
}

impl CalendarLayer {
    /// How many times a card of the list was pressed or opened.
    #[doc(hidden)]
    pub fn note_opened(&self) -> i32 {
        self.component.get_note_turn()
    }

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
        let (output_w, output_h, scale) = crate::inner_output(output_w, output_h, scale);
        let component = with_prepared_adapter(adapter.clone(), CalendarPopoverWindow::new)
            .map_err(|e| format!("CalendarPopoverWindow::new failed: {e}"))?;
        let actions = Rc::new(RefCell::new(Vec::new()));
        let nav_delta = Rc::new(Cell::new(0));
        let init_model = Rc::new(VecModel::<Notice>::default());
        component.set_notices(ModelRc::from(init_model.clone()));
        let notice_state = Rc::new(RefCell::new(CalendarNoticeState {
            quiet: Vec::new(),
            snooze: None,
            model: init_model,
            displayed_ids: Vec::new(),
            departing: HashMap::new(),
            clear_anim_until: None,
            open: false,
            animations: settings.appearance.animations,
            group_of: HashMap::new(),
            folded: HashMap::new(),
            keys_of: HashMap::new(),
            typing: None,
            group_toggle: None,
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
            crate::tray::on_player_command(&component.global::<ShellState>(), component.as_weak(), move |name, command| {
                q.borrow_mut().push(CalendarAction::Player { name, command });
            });
        }
        {
            let q = actions.clone();
            component.on_felt(move || q.borrow_mut().push(CalendarAction::Felt));
        }
        {
            let q = actions.clone();
            let st = notice_state.clone();
            let tm = cleanup_timer.clone();
            let ad = adapter.clone();
            let weak = component.as_weak();
            component.on_dismiss(move |idx| {
                let touch = weak.upgrade().is_some_and(|c| c.global::<Theme>().get_touch());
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
                                    Instant::now() + Duration::from_millis(if touch { NOTICE_SWEEP_DURATION_MS } else { NOTICE_DISMISS_DURATION_MS }),
                                );
                                need_timer = true;
                            }
                        }
                    }
                    if need_timer {
                        schedule_calendar_cleanup_timer(&st, &tm, &ad);
                    }
                    if let Some(id) = dismissed_id {
                        // Dismissing a closed group dismisses every notification folded in it.
                        let folded = st.borrow().folded.get(&id).cloned().unwrap_or_default();
                        let mut q = q.borrow_mut();
                        q.push(CalendarAction::DismissNotice(id));
                        q.extend(folded.into_iter().map(CalendarAction::DismissNotice));
                    }
                }
            });
        }
        {
            let q = actions.clone();
            let st = notice_state.clone();
            component.on_open_notice(move |idx| {
                if let Some(id) = st.borrow().note_at(idx) {
                    q.borrow_mut().push(CalendarAction::OpenNotice(id));
                }
            });
        }
        {
            let (q, st) = (actions.clone(), notice_state.clone());
            component.on_use_action(move |idx, button| {
                let st = st.borrow();
                let key = |id: &u32| Some((*id, st.keys_of.get(id)?.get(usize::try_from(button).ok()?)?.clone()));
                if let Some((id, key)) = st.note_at(idx).as_ref().and_then(key) {
                    q.borrow_mut().push(CalendarAction::Use { id, key });
                }
            });
        }
        {
            let (q, st) = (actions.clone(), notice_state.clone());
            component.on_typing(move |idx, on| {
                let mut st = st.borrow_mut();
                // A card on its way out closes its field, but does not open one.
                let id = if on { st.note_at(idx) } else { st.typing.take() };
                if let Some(id) = id {
                    st.typing = on.then_some(id);
                    q.borrow_mut().push(CalendarAction::Typing { id, on });
                }
            });
        }
        {
            let (q, st) = (actions.clone(), notice_state.clone());
            component.on_reply(move |idx, text| {
                let mut st = st.borrow_mut();
                st.typing = None;
                if let Some(id) = st.note_at(idx) {
                    q.borrow_mut().push(CalendarAction::Reply { id, text: text.to_string() });
                }
            });
        }

        {
            let st = notice_state.clone();
            component.on_snooze(move |idx, minutes| {
                let mut st = st.borrow_mut();
                st.snooze = st.note_at(idx).zip(u32::try_from(minutes).ok().filter(|m| *m > 0));
            });
        }
        {
            let (q, st) = (actions.clone(), notice_state.clone());
            component.on_snooze_done(move |_| q.borrow_mut().extend(st.borrow_mut().take_snooze()));
        }
        {
            let (q, st) = (actions.clone(), notice_state.clone());
            component.on_note_rule(move |idx, loud| {
                if let Some(id) = st.borrow().note_at(idx) {
                    q.borrow_mut().push(CalendarAction::Loud { id, loud });
                }
            });
        }
        {
            let (q, st) = (actions.clone(), notice_state.clone());
            let (all, quiet) = (q.clone(), st.clone());
            component.on_clear_quiet(move || all.borrow_mut().push(CalendarAction::ClearQuiet(quiet.borrow().quiet.clone())));
            component.on_note_off(move |idx| q.borrow_mut().extend(st.borrow().note_at(idx).map(CalendarAction::TurnOff)));
        }
        {
            let (q, st) = (actions.clone(), notice_state.clone());
            let q2 = q.clone();
            component.on_notes_page(move |history| q2.borrow_mut().push(CalendarAction::Page(if history { "notification-history" } else { "notifications" })));
            component.on_note_settings(move |idx| q.borrow_mut().extend(st.borrow().note_at(idx).map(CalendarAction::NoteSettings)));
        }
        {
            let (q, st) = (actions.clone(), notice_state.clone());
            component.on_toggle_group(move |idx| {
                if idx >= 0 {
                    let mut guard = st.borrow_mut();
                    // The card with the field may fold away.
                    if let Some(id) = guard.typing.take() {
                        q.borrow_mut().push(CalendarAction::Typing { id, on: false });
                    }
                    let key = guard
                        .displayed_ids
                        .get(idx as usize)
                        .and_then(|id| guard.group_of.get(id))
                        .cloned();
                    if guard.clear_anim_until.is_none() {
                        guard.group_toggle = key;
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
            player: None,
            has_rendered: false,
            lang: settings.locale.language.clone(),
            timezone: settings.locale.timezone.clone(),
            clock_24h: settings.panel.clock_24h,
            view_year: today.year,
            view_month: today.month,
            today,
            cached_notes: Vec::new(),
            rules: settings.notifications.clone(),
            fixed_notes: HashSet::new(),
            expanded_groups: HashSet::new(),
            output_w: output_w.max(1) as f32,
            output_h: output_h.max(1) as f32,
            scale,
            panel_rect: RectF::new(0.0, 42.0, CALENDAR_POPOVER_WIDTH, 344.0),
            bottom_anchor: None,
            dock_insets: (0.0, 0.0, 0.0),
            anchor_x: None,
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

    /// Its list cannot go further up: a finger that pulls on closes it.
    pub fn is_at_end(&self) -> bool {
        self.component.get_at_end()
    }

    pub fn panel_rect(&self) -> RectF {
        self.panel_rect.times(crate::elements())
    }

    pub fn window_rect(&self) -> RectF {
        self.window_rect.times(crate::elements())
    }

    pub fn physical_size(&self) -> (u32, u32) {
        self.adapter.physical_size()
    }

    pub fn viewed_year_month(&self) -> (i32, u32) {
        (self.view_year, self.view_month)
    }

    /// Applies dark mode, accent colour, and animation settings through the shared helper.
    pub fn apply_theme(&mut self, theme: crate::ShellTheme) -> bool {
        let changed = crate::apply_theme_to_global(&self.component.global::<Theme>(), theme.scaled_whole());
        self.notice_state.borrow_mut().animations = theme.animations;
        if !theme.animations {
            self.replace_notices_model();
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
            crate::ShellTheme::from_settings(settings).scaled_whole(),
        );
        self.notice_state.borrow_mut().animations = settings.appearance.animations;
        self.lang = settings.locale.language.clone();
        self.timezone = settings.locale.timezone.clone();
        self.clock_24h = settings.panel.clock_24h;
        self.rules = settings.notifications.clone();
        self.today = clock::now(&self.timezone);
        self.rebuild_calendar_model();
        let notes = self.cached_notes.clone();
        self.set_notices(&notes);
        if self.open {
            self.adapter.request_redraw_now();
        }
    }

    pub fn resize_output(&mut self, output_w: u32, output_h: u32, scale: f32) -> bool {
        let (output_w, output_h, scale) = crate::inner_output(output_w, output_h, scale);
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

    /// The program that plays now; none closes its card.
    pub fn set_player(&mut self, player: Option<&crate::tray::Player>) {
        self.player = player.cloned();
        crate::tray::show_player(&self.component.global::<ShellState>(), player);
        self.recompute_layout(false);
        self.adapter.request_redraw_now();
    }

    /// Opens the calendar popover reset to the current month.
    pub fn open(&mut self) {
        self.open = true;
        self.pointer_pressed.set(false);
        self.actions.borrow_mut().clear();
        // Where the song is by now.
        let st = self.component.global::<ShellState>();
        crate::tray::show_player(&st, self.player.as_ref());
        st.set_player_seen(true);
        self.nav_delta.set(0);
        self.notice_state.borrow_mut().open = true;
        self.replace_notices_model();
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
            self.component.global::<ShellState>().set_player_seen(false);
            self.pointer_pressed.set(false);
            self.notice_state.borrow_mut().open = false;
            // Groups open closed again for the next time the panel is shown.
            self.expanded_groups.clear();
            self.replace_notices_model();
            self.on_pointer_leave();
            self.actions.borrow_mut().clear();
        }
    }

    /// The panel goes: what sleeps goes to sleep.
    pub fn take_snooze(&mut self) -> Option<CalendarAction> {
        self.notice_state.borrow_mut().take_snooze()
    }

    /// The rules of the programs, and the notes these do not hold for.
    pub fn set_note_rules(&mut self, rules: &favor_config::Notifications, fixed: HashSet<u32>) {
        self.rules = rules.clone();
        self.fixed_notes = fixed;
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
    fn replace_notices_model(&mut self) {
        self.cleanup_timer.stop();
        let rows = group_notices(&self.cached_notes, &self.expanded_groups);
        let mut ids = Vec::with_capacity(rows.len());
        let mut slint_notices = Vec::with_capacity(rows.len());
        let icons = self.component.global::<Icons>();
        for row in &rows {
            ids.push(row.note.id);
            let notice = build_slint_notice(row.note, &self.data_dirs, &mut self.icon_cache, &icons, self.clock_24h);
            let mut notice = row.apply(with_rules(notice, row.note, &self.rules, &self.fixed_notes));
            notice.quiet_head = self.notice_state.borrow().quiet.first() == Some(&row.note.id);
            slint_notices.push(notice);
        }
        let fresh_model = Rc::new(VecModel::from(slint_notices));
        {
            let mut st = self.notice_state.borrow_mut();
            st.set_groups(&rows);
            st.model = fresh_model.clone();
            st.displayed_ids = ids;
            st.departing.clear();
            st.typing = None;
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

    /// The card of a note opens to what may be done with its program, as if it had been held.
    pub fn open_card_of(&mut self, id: u32) {
        let row = {
            let st = self.notice_state.borrow();
            st.displayed_ids.iter().position(|d| *d == id || st.folded.get(d).is_some_and(|f| f.contains(&id)))
        };
        // Said once the rows are there.
        self.component.set_guts_wanted(-1);
        let weak = self.component.as_weak();
        slint::Timer::single_shot(Duration::from_millis(60), move || {
            if let Some((c, row)) = weak.upgrade().zip(row) {
                c.set_guts_wanted(row as i32);
            }
        });
        self.adapter.request_redraw_now();
    }

    /// Updates the notification history displayed in the left column (newest first).
    pub fn set_notices(&mut self, notes: &[NotifyNote]) {
        self.cached_notes = notes.iter().take(MAX_POPOVER_NOTICES).cloned().collect();
        let mut quiet = Vec::new();
        if self.component.global::<Theme>().get_touch() {
            let mute = |n: &NotifyNote| {
                let rule = self.rules.rule(&n.app);
                n.urgency == 0 || (!n.app.trim().is_empty() && !self.fixed_notes.contains(&n.id) && !(rule.sound && rule.banners))
            };
            // The notes of a program stay together.
            let loud: HashSet<String> = self.cached_notes.iter().filter(|n| !mute(n)).map(|n| n.app.clone()).collect();
            let of_quiet = |n: &NotifyNote| if n.app.is_empty() { mute(n) } else { !loud.contains(&n.app) };
            quiet = self.cached_notes.iter().filter(|n| of_quiet(n)).map(|n| n.id).collect();
            self.cached_notes.sort_by_key(|n| quiet.contains(&n.id));
        }
        self.notice_state.borrow_mut().quiet = quiet;
        self.show_notices();
    }

    /// Opens or closes the clicked app group, if one was clicked.
    fn apply_group_toggle(&mut self) {
        let Some(key) = self.notice_state.borrow_mut().group_toggle.take() else {
            return;
        };
        if !self.expanded_groups.remove(&key) {
            self.expanded_groups.insert(key);
        }
        self.show_notices();
    }

    /// Shows `cached_notes`, grouped by app, animating the changes while the panel is open.
    fn show_notices(&mut self) {
        // The field with an answer is kept: the rows are changed one by one then.
        let animations = {
            let st = self.notice_state.borrow();
            st.animations || st.typing.is_some()
        };

        // When closed, unrendered, or with animations disabled, replace cleanly and resize.
        if !self.open || !self.has_rendered || !animations {
            self.replace_notices_model();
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
            self.replace_notices_model();
            self.adapter.request_redraw_now();
            return;
        }

        // Diff the persistent `VecModel` in place so existing cards keep their state,
        // departing cards finish collapsing, and new top notifications slide in smoothly.
        let icons = self.component.global::<Icons>();
        let rows = group_notices(&self.cached_notes, &self.expanded_groups);
        let mut target_ids = Vec::with_capacity(rows.len());
        let mut target_map = HashMap::with_capacity(rows.len());
        for row in &rows {
            target_ids.push(row.note.id);
            target_map.insert(
                row.note.id,
                row.apply(with_rules(
                    build_slint_notice(row.note, &self.data_dirs, &mut self.icon_cache, &icons, self.clock_24h),
                    row.note,
                    &self.rules,
                    &self.fixed_notes,
                )),
            );
        }

        {
            let mut st = self.notice_state.borrow_mut();
            st.set_groups(&rows);
            if let Some(first) = st.quiet.first().and_then(|id| target_map.get_mut(id)) {
                first.quiet_head = true;
            }
            // If an ID that was departing re-appeared (replacement), stop treating it as departing.
            for id in &target_ids {
                st.departing.remove(id);
            }
            // Cards that leave the list for any other reason than a dismiss (their group closed,
            // their note went away) fold away first instead of vanishing.
            let until = now + Duration::from_millis(NOTICE_FOLD_DURATION_MS);
            let leaving: Vec<(usize, u32)> = st
                .displayed_ids
                .iter()
                .enumerate()
                .filter(|(_, id)| !target_map.contains_key(id) && !st.departing.contains_key(id))
                .map(|(i, &id)| (i, id))
                .collect();
            for (i, id) in leaving {
                if let Some(mut row) = st.model.row_data(i) {
                    row.folding = true;
                    st.model.set_row_data(i, row);
                }
                st.departing.insert(id, until);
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
                    if let Some(new_notice) = target_map.get_mut(&want_id) {
                        let old = st.model.row_data(pos);
                        // The same buttons stay as they are, with the pointer perhaps on one.
                        if let Some(old) = old.as_ref().filter(|o| o.actions.iter().eq(new_notice.actions.iter())) {
                            new_notice.actions = old.actions.clone();
                        }
                        if old.as_ref() != Some(&*new_notice) {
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

    pub fn on_key(&self, keysym: u32, utf8: Option<&str>, pressed: bool) {
        if let Some(text) = xkb_keysym_to_slint_text(keysym, utf8) {
            let _ = self.adapter.dispatch_event(if pressed {
                WindowEvent::KeyPressed { text }
            } else {
                WindowEvent::KeyReleased { text }
            });
        }
    }

    /// The keys go to a window now: a field with nothing in it closes.
    pub fn keys_left(&self) {
        self.component.set_keys_left(self.component.get_keys_left().wrapping_add(1));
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
        let max_h = self.max_panel_height();
        let clamped_h = panel_h.ceil().clamp(MIN_POPOVER_HEIGHT, max_h);
        // Under the top bar: centred under the clock; above the dock: at the right, by the clock.
        // Without room for both side by side the month goes under the notifications.
        let w = if self.output_w < CALENDAR_POPOVER_WIDTH + 16.0 { (self.output_w - 16.0).min(520.0) } else { CALENDAR_POPOVER_WIDTH };
        self.component.set_panel_w(w);
        let px = if let Some(x) = popover_x(self.output_w, w, self.bottom_anchor.and(self.anchor_x)) {
            x
        } else if self.bottom_anchor.is_some() {
            (self.output_w - w - 10.0).max(8.0)
        } else {
            ((self.output_w - w) * 0.5).max(8.0)
        };
        let py = popover_y(self.bottom_anchor, clamped_h);
        let win_w = (w + 2.0 * POPOVER_PAD_X).ceil();
        let win_h = (clamped_h + POPOVER_PAD_TOP + POPOVER_PAD_BOTTOM).ceil();

        self.panel_rect = RectF::new(px, py, w, clamped_h);
        self.window_rect = RectF::new(px - POPOVER_PAD_X, py - POPOVER_PAD_TOP, win_w, win_h);
        if initial {
            self.adapter
                .sync_initial_geometry(win_w as u32, win_h as u32, self.scale);
        } else {
            self.adapter
                .set_logical_size_and_scale(win_w as u32, win_h as u32, self.scale);
        }
    }

    /// The top bar is off: open above the dock (bottom edge at `y`); `None` under the top bar.
    pub fn set_bottom_anchor(&mut self, y: Option<f32>) {
        let y = y.map(|y| y / crate::elements());
        if self.bottom_anchor != y {
            self.bottom_anchor = y;
            self.recompute_layout(false);
        }
    }

    /// Above a bottom dock: centred over its button at `x` (kept on screen); `None` at the
    /// right edge.
    pub fn set_anchor_x(&mut self, x: Option<f32>) {
        let x = x.map(|x| x / crate::elements());
        if self.anchor_x != x {
            self.anchor_x = x;
            self.recompute_layout(false);
        }
    }

    fn max_panel_height(&self) -> f32 {
        popover_max_height(self.output_h, self.bottom_anchor, self.dock_insets.0)
    }

    /// The dock on the screen: how much it takes at the bottom, left and right edges.
    pub fn set_dock_insets(&mut self, (bottom, left, right): (f32, f32, f32)) {
        let k = crate::elements();
        let insets = (bottom / k, left / k, right / k);
        if self.dock_insets != insets {
            self.dock_insets = insets;
            self.recompute_layout(false);
        }
    }

    fn recompute_layout(&mut self, initial: bool) {
        self.component.set_max_panel_h(self.max_panel_height());
        let notice_count = group_notices(&self.cached_notes, &self.expanded_groups)
            .len()
            .min(VISIBLE_POPOVER_NOTICES);
        let notices_est = if notice_count == 0 {
            32.0 + 26.0 + 10.0 + 220.0
        } else {
            32.0 + 26.0 + 10.0 + (notice_count as f32) * 86.0 + (notice_count.saturating_sub(1) as f32) * 10.0
        };
        let cal_est = 32.0 + 28.0 + 10.0 + 7.0 * 38.0; // 336
        let est_h = notices_est.max(cal_est);
        let measured = self.component.get_panel_height();
        let max_h = self.max_panel_height();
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
        let max_h = self.max_panel_height();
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
        let pos = LogicalPosition::new(local_x / crate::elements(), local_y / crate::elements());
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
        self.apply_group_toggle();
    }

    pub fn take_actions(&mut self) -> Vec<CalendarAction> {
        let delta = self.nav_delta.replace(0);
        if delta != 0 {
            self.step_month(delta);
        }
        self.apply_group_toggle();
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

/// What a finger does on the volume panel.
#[derive(Debug, Clone, Copy, PartialEq)]
pub enum OsdAction {
    SetVolume(f32),
    /// Calls and notifications from now on.
    Ring(favor_config::Ring),
    OpenSettings,
    /// It is in use: it stays longer.
    Used,
    Felt,
    /// The screen is to turn the way the device is held.
    Turn,
}

/// Size of the volume panel without its slider, the slider, and the way to the edge (`dimens.xml`).
const PANEL_WIDTH: f32 = 60.0;
/// A button of the ring modes and the way to the next.
const RING_STEP: f32 = 52.0;
const PANEL_BUTTONS: f32 = 116.0;
const PANEL_SLIDER: f32 = 254.0;
const PANEL_MARGIN: f32 = 12.0;
const PANEL_PAD: f32 = 24.0;
/// The button that turns the screen, and its way to the corner.
const TURN_SIZE: f32 = 52.0;
const TURN_MARGIN: f32 = 20.0;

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
    /// The leaving animation runs: still drawn, about to go.
    hiding: bool,
    /// Layout pill: the text cursor it sits above — centre x, top, bottom, and the size of the
    /// monitor it is on (logical, relative to that monitor). `None`: above the dock.
    anchor: Option<[f32; 5]>,
    /// Near the top: a call covers the screen, its buttons are at the bottom.
    on_top: bool,
    /// The corner of the button that turns the screen: right, bottom, and how far from the edges above
    /// and below it stays.
    turn_corner: (bool, bool, f32),
    actions: Rc<RefCell<Vec<OsdAction>>>,
    last_pointer: Cell<LogicalPosition>,
}

impl OsdLayer {
    /// Near the top of the screen instead of above the dock.
    pub fn set_on_top(&mut self, on_top: bool) {
        if self.on_top != on_top {
            self.on_top = on_top;
            self.recompute_layout(false);
        }
    }

    /// Where the layout pill goes: above this text cursor, or above the dock.
    pub fn set_layout_anchor(&mut self, anchor: Option<[f32; 5]>) {
        self.anchor = anchor.map(|a| a.map(|v| v / crate::elements()));
    }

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
        let (output_w, output_h, scale) = crate::inner_output(output_w, output_h, scale);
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
            hiding: false,
            anchor: None,
            on_top: false,
            turn_corner: (false, true, 0.0),
            actions: Rc::default(),
            last_pointer: Cell::default(),
        };
        let push = |a: &Rc<RefCell<Vec<OsdAction>>>| {
            let a = a.clone();
            move |what| a.borrow_mut().push(what)
        };
        let q = push(&layer.actions);
        layer.component.on_set(move |v| q(OsdAction::SetVolume(v)));
        let q = push(&layer.actions);
        layer.component.on_ring_picked(move |to| q(OsdAction::Ring(match to {
            1 => favor_config::Ring::Silent,
            2 => favor_config::Ring::Vibrate,
            _ => favor_config::Ring::Sound,
        })));
        let q = push(&layer.actions);
        layer.component.on_settings(move || q(OsdAction::OpenSettings));
        let q = push(&layer.actions);
        layer.component.on_used(move || q(OsdAction::Used));
        let q = push(&layer.actions);
        layer.component.on_felt(move || q(OsdAction::Felt));
        let q = push(&layer.actions);
        layer.component.on_turn(move || q(OsdAction::Turn));
        layer.apply_settings(settings);
        layer.recompute_layout(true);
        Ok(layer)
    }

    pub fn is_visible(&self) -> bool {
        self.visible
    }

    /// The glass of the level or of the languages: the place, the radius, how much is seen.
    pub fn pill_glass(&self) -> Option<(RectF, f32, f32)> {
        let c = &self.component;
        let (w, h) = (c.get_pill_width(), c.get_pill_height());
        if !self.visible || w <= 0.0 {
            return None;
        }
        let k = crate::elements();
        Some((RectF::new(self.window_rect.x + c.get_pill_x(), self.window_rect.y + c.get_pill_y(), w, h).times(k), c.get_pill_radius() * k, c.get_pill_shown()))
    }

    /// The glass of the volume slider with its ring modes, where it is now.
    pub fn volume_glass(&self) -> Option<RectF> {
        let c = &self.component;
        if !self.visible || !c.get_panel_mode() {
            return None;
        }
        let up = if c.get_ring_side() { 0.0 } else { c.get_volume_way() };
        let r = RectF { x: self.window_rect.x + c.get_volume_x(), y: self.window_rect.y + c.get_volume_y() - up, w: 60.0, h: c.get_slider_height() + 116.0 + up };
        Some(r.times(crate::elements()))
    }

    pub fn window_rect(&self) -> RectF {
        self.window_rect.times(crate::elements())
    }

    pub fn physical_size(&self) -> (u32, u32) {
        self.adapter.physical_size()
    }

    /// Applies dark mode, accent colour, and animation settings through the shared helper.
    pub fn apply_theme(&mut self, theme: crate::ShellTheme) -> bool {
        let changed = crate::apply_theme_to_global(&self.component.global::<Theme>(), theme.scaled_whole());
        if (self.component.get_panel_mode() || self.component.get_turn_mode()) && !theme.touch {
            self.hide();
            self.component.set_panel_mode(false);
            self.component.set_turn_mode(false);
            self.recompute_layout(false);
        }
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
            crate::ShellTheme::from_settings(settings).scaled_whole(),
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
        let (output_w, output_h, scale) = crate::inner_output(output_w, output_h, scale);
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
        let panel = kind == OsdKind::Volume && !self.on_top && self.component.global::<Theme>().get_touch();
        if self.component.get_layout_mode() || self.component.get_toast_mode() || self.component.get_panel_mode() != panel || self.component.get_turn_mode() {
            self.component.set_layout_mode(false);
            self.component.set_toast_mode(false);
            self.component.set_turn_mode(false);
            self.component.set_panel_mode(panel);
            self.recompute_layout(false);
        }
        self.component.set_osd_icon(icon);
        self.component.set_value(val);
        self.component.set_muted(muted && kind == OsdKind::Volume);
        self.component.set_shown(true);
        self.hiding = false;
        self.visible = true;
        self.adapter.request_redraw_now();
    }

    /// What the button of calls and notifications shows; `vibrates`: there is a motor.
    pub fn set_ring(&mut self, ring: favor_config::Ring, vibrates: bool) {
        self.component.set_ring(ring as i32);
        if self.component.get_vibrates() != vibrates {
            self.component.set_vibrates(vibrates);
            self.recompute_layout(false);
        }
    }

    pub fn hide(&mut self) {
        self.component.set_ring_open(false);
        self.component.set_shown(false);
        self.hiding = false;
        self.visible = false;
    }

    /// The volume panel is there and takes the finger.
    pub fn is_panel(&self) -> bool {
        self.visible && !self.hiding && self.component.get_panel_mode()
    }

    /// The button that turns the screen is there.
    pub fn is_turn(&self) -> bool {
        self.visible && !self.hiding && self.component.get_turn_mode()
    }

    /// Offers to turn the screen, `left` or right, from the corner given by `right` and `bottom`;
    /// `clear` is kept free at that edge.
    pub fn show_turn(&mut self, left: bool, right: bool, bottom: bool, clear: f32) {
        self.component.set_layout_mode(false);
        self.component.set_toast_mode(false);
        self.component.set_panel_mode(false);
        self.component.set_turn_mode(true);
        self.component.set_turn_left(left);
        self.turn_corner = (right, bottom, clear / crate::elements());
        self.recompute_layout(false);
        self.component.set_shown(true);
        self.hiding = false;
        self.visible = true;
        self.adapter.request_redraw_now();
    }

    /// How far the drawer of the ring modes opens.
    fn ring_room(&self) -> f32 {
        RING_STEP * if self.component.get_vibrates() { 2.0 } else { 1.0 }
    }

    /// Where the panel itself is.
    pub fn panel_rect(&self) -> RectF {
        let r = self.window_rect;
        if self.component.get_turn_mode() {
            return RectF::new(r.x + PANEL_PAD, r.y + PANEL_PAD, TURN_SIZE, r.h - 2.0 * PANEL_PAD).times(crate::elements());
        }
        // The drawer of the ring modes takes the finger only while it is open.
        let (side, up) = match (self.component.get_ring_open(), self.component.get_ring_side()) {
            (true, _) => (0.0, 0.0),
            (false, true) => (self.ring_room(), 0.0),
            (false, false) => (0.0, self.ring_room()),
        };
        RectF::new(r.x + PANEL_PAD + side, r.y + PANEL_PAD + up, r.w - PANEL_PAD - PANEL_MARGIN - side, r.h - 2.0 * PANEL_PAD - up).times(crate::elements())
    }

    pub fn on_pointer_motion(&self, x: f32, y: f32) {
        let position = LogicalPosition::new(x / crate::elements(), y / crate::elements());
        self.last_pointer.set(position);
        let _ = self.adapter.dispatch_event(WindowEvent::PointerMoved { position });
    }

    pub fn on_pointer_leave(&self) {
        let _ = self.adapter.dispatch_event(WindowEvent::PointerExited);
    }

    pub fn on_pointer_button(&self, evdev_button: u32, pressed: bool) {
        let (position, button) = (self.last_pointer.get(), evdev_button_to_slint(evdev_button));
        let _ = self.adapter.dispatch_event(match pressed {
            true => WindowEvent::PointerPressed { position, button },
            false => WindowEvent::PointerReleased { position, button },
        });
    }

    pub fn take_actions(&self) -> Vec<OsdAction> {
        std::mem::take(&mut *self.actions.borrow_mut())
    }

    /// The system has a new level while the panel is open.
    pub fn follow(&mut self, volume: f32, muted: bool) {
        if self.is_panel() {
            self.show(OsdKind::Volume, volume, muted);
        }
    }

    /// Starts the leaving animation; [`Self::finish_hide`] takes the layer down when it is over.
    pub fn begin_hide(&mut self) {
        if self.visible && !self.hiding {
            self.hiding = true;
            self.component.set_shown(false);
            self.adapter.request_redraw_now();
        }
    }

    /// Takes the layer down unless it was shown again meanwhile.
    pub fn finish_hide(&mut self) {
        if self.hiding {
            self.component.set_ring_open(false);
            self.hiding = false;
            self.visible = false;
        }
    }

    /// Shows the keyboard layouts (`(short, name)`) as a small pill above the dock with
    /// `current` highlighted.
    pub fn show_layouts(&mut self, layouts: &[(String, String)], current: usize) {
        let tiles: Vec<crate::ui::LayoutTile> = layouts
            .iter()
            .map(|(short, name)| crate::ui::LayoutTile { short: short.as_str().into(), name: name.as_str().into() })
            .collect();
        self.layout_count = tiles.len().max(1);
        self.component.set_layouts(slint::ModelRc::new(slint::VecModel::from(tiles)));
        self.component.set_layout_index(current as i32);
        self.component.set_toast_mode(false);
        self.component.set_panel_mode(false);
        self.component.set_turn_mode(false);
        self.component.set_layout_mode(true);
        self.recompute_layout(false);
        self.component.set_shown(true);
        self.hiding = false;
        self.visible = true;
        self.adapter.request_redraw_now();
    }

    /// Says in words what calls and notifications do from now on; `level`: how loud.
    pub fn show_hint(&mut self, ring: favor_config::Ring, level: f32) {
        self.component.set_hint(ring as i32 + 1);
        self.component.set_hint_level(slint::format!("{}%", level.round() as i32));
        self.hint_comes();
    }

    /// Other words in the same place.
    pub fn show_hint_text(&mut self, text: &str) {
        self.component.set_hint_text(text.into());
        self.component.set_hint(4);
        self.hint_comes();
    }

    fn hint_comes(&mut self) {
        self.recompute_layout(false);
        self.component.set_shown(true);
        self.hiding = false;
        self.visible = true;
        self.adapter.request_redraw_now();
    }

    pub fn is_leaving(&self) -> bool {
        self.hiding
    }

    /// Shows a brief text toast pill above the dock (e.g. tablet screen / mode / dial change).
    pub fn show_toast(&mut self, text: &str) {
        self.component.set_layout_mode(false);
        self.component.set_panel_mode(false);
        self.component.set_turn_mode(false);
        self.component.set_toast_text(text.into());
        self.component.set_toast_mode(true);
        self.recompute_layout(false);
        self.component.set_shown(true);
        self.hiding = false;
        self.visible = true;
        self.adapter.request_redraw_now();
    }

    fn recompute_layout(&mut self, initial: bool) {
        if self.component.get_hint() > 0 {
            // As wide as its words, in two lines at most, over the dock.
            let (w, h) = ((self.output_w - 32.0).min(400.0) + 2.0 * POPOVER_PAD_X, 64.0 + 2.0 * POPOVER_PAD_TOP + HINT_SHADOW);
            let y = self.output_h - self.dock_clearance - h + HINT_SHADOW;
            self.window_rect = RectF::new(((self.output_w - w) * 0.5).round(), y.round(), w.round(), h.round());
            self.adapter.set_logical_size_and_scale(w.round() as u32, h.round() as u32, self.scale);
            return;
        }
        if self.component.get_toast_mode() {
            let w = 268.0f32;
            let h = 44.0f32;
            let win_w = (w + 2.0 * POPOVER_PAD_X).ceil();
            let win_h = (h + POPOVER_PAD_TOP + POPOVER_PAD_BOTTOM + 16.0).ceil();
            let ox = ((self.output_w - w) * 0.5).max(8.0);
            let oy = (self.output_h - self.dock_clearance - h - 28.0).max(48.0);
            self.window_rect = RectF::new(ox - POPOVER_PAD_X, oy - POPOVER_PAD_TOP, win_w, win_h);
            self.adapter.set_logical_size_and_scale(win_w as u32, win_h as u32, self.scale);
            return;
        }
        if self.component.get_layout_mode() {
            // Pill of codes above the dock: 50 px chips, 4 px gaps, 5 px padding; room below
            // for the rise of the entrance.
            let n = self.layout_count as f32;
            let w = n * 50.0 + (n - 1.0) * 4.0 + 10.0;
            let h = 44.0;
            let win_w = (w + 2.0 * POPOVER_PAD_X).ceil();
            let win_h = (h + POPOVER_PAD_TOP + POPOVER_PAD_BOTTOM + 16.0).ceil();
            let (ox, oy) = match self.anchor {
                Some([cx, top, bottom, out_w, out_h]) => {
                    let (ox, oy) = layout_pill_origin(cx, top, bottom, w, h, out_w, out_h);
                    (ox, oy)
                }
                None => (
                    ((self.output_w - w) * 0.5).max(8.0),
                    (self.output_h - self.dock_clearance - h - 28.0).max(48.0),
                ),
            };
            self.window_rect = RectF::new(ox - POPOVER_PAD_X, oy - POPOVER_PAD_TOP, win_w, win_h);
            self.adapter.set_logical_size_and_scale(win_w as u32, win_h as u32, self.scale);
            return;
        }
        if self.component.get_turn_mode() {
            let (right, bottom, clear) = self.turn_corner;
            let win = TURN_SIZE + 2.0 * PANEL_PAD;
            let x = if right { self.output_w - TURN_MARGIN - TURN_SIZE } else { TURN_MARGIN };
            let y = if bottom { self.output_h - clear - TURN_MARGIN - TURN_SIZE } else { clear + TURN_MARGIN };
            self.window_rect = RectF::new(x - PANEL_PAD, y - PANEL_PAD, win, win);
            self.adapter.set_logical_size_and_scale(win as u32, win as u32, self.scale);
            return;
        }
        if self.component.get_panel_mode() {
            // In the middle of the height; on a phone on its side the slider is shorter.
            let slider = PANEL_SLIDER.min(self.output_h - PANEL_BUTTONS - 96.0).max(80.0);
            self.component.set_slider_height(slider);
            let (w, h) = (PANEL_WIDTH, slider + PANEL_BUTTONS);
            // The ring modes open upwards, on a phone on its side to the side (`volume_dialog_
            // ringer_drawer_should_open_to_the_side`).
            let side = self.output_w > self.output_h && self.output_h < 600.0;
            self.component.set_ring_side(side);
            let room = self.ring_room();
            let top = ((self.output_h - h) * 0.5).round() - PANEL_PAD;
            let (win_w, win_h) = (w + PANEL_PAD + PANEL_MARGIN, h + 2.0 * PANEL_PAD);
            self.window_rect = if side {
                RectF::new(self.output_w - win_w - room, top, win_w + room, win_h)
            } else {
                RectF::new(self.output_w - win_w, top - room, win_w, win_h + room)
            };
            let (win_w, win_h) = (self.window_rect.w, self.window_rect.h);
            self.adapter.set_logical_size_and_scale(win_w as u32, win_h as u32, self.scale);
            return;
        }
        let ox = ((self.output_w - OSD_WIDTH) * 0.5).max(8.0);
        let oy = if self.on_top {
            self.output_h * 0.12
        } else {
            (self.output_h - self.dock_clearance - OSD_HEIGHT - 24.0).max(48.0)
        };
        let win_w = (OSD_WIDTH + 2.0 * POPOVER_PAD_X).ceil();
        let win_h = (OSD_HEIGHT + POPOVER_PAD_TOP + POPOVER_PAD_BOTTOM + 16.0).ceil();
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
    /// Its card opened or closed.
    Guts { id: u32, on: bool },
    /// What that card asks for.
    Card { is_local: bool, does: CalendarAction },
    /// The banner under the finger came off its place, or caught there again.
    Felt,
    Clicked { id: u32, is_local: bool },
    Action { id: u32, key: String, is_local: bool },
    Dismiss { id: u32, is_local: bool },
    /// The field for an answer opened, or closed.
    Typing { id: u32, on: bool },
    /// An answer was sent.
    Reply { id: u32, text: String },
}

#[derive(Debug, Clone)]
struct BannerSlotMeta {
    id: u32,
    is_local: bool,
    action_keys: Vec<String>,
    note: NotifyNote,
    /// On its way out; the row goes at this time.
    gone_at: Option<Instant>,
}

/// Height the banners will take, before they are laid out.
fn estimated_stack_height(active: &[ActiveBanner]) -> f32 {
    let one = |b: &ActiveBanner| {
        let body_lines = ((b.note.body.chars().count() as f32) / 38.0).ceil().clamp(1.0, 5.0);
        let has_buttons = b.note.actions.iter().any(|(k, l)| k != "default" && !l.is_empty());
        72.0 + body_lines * 18.0 + if has_buttons { 60.0 } else { 0.0 } + if b.note.value >= 0 { 11.0 } else { 0.0 }
    };
    let gaps = active.len().saturating_sub(1) as f32 * BANNER_GAP;
    (active.iter().map(one).sum::<f32>() + gaps).ceil()
}

/// Time a leaving banner needs for its motion (see `BannerRow`).
const BANNER_LEAVE: Duration = Duration::from_millis(420);
/// Time after which a new banner stands still.
const BANNER_SETTLE: Duration = Duration::from_millis(400);
/// Space between banners.
const BANNER_GAP: f32 = 10.0;

/// The rows on the screen: the banners shown and those still leaving.
struct BannerRows {
    model: Rc<VecModel<BannerItem>>,
    slots: Vec<BannerSlotMeta>,
    /// Until then something moves and the layer keeps its size.
    /// Where the cards are now, by their number.
    spots: Vec<Option<BannerSpot>>,
    moving_until: Option<Instant>,
}

impl BannerRows {
    /// The banner shown in row `i`; leaving ones no longer answer.
    fn shown(&self, i: i32) -> Option<&BannerSlotMeta> {
        usize::try_from(i).ok().and_then(|i| self.slots.get(i)).filter(|s| s.gone_at.is_none())
    }

    fn flush(&mut self, now: Instant) {
        for i in (0..self.slots.len()).rev() {
            if self.slots[i].gone_at.is_some_and(|t| now >= t) {
                self.slots.remove(i);
                self.model.remove(i);
            }
        }
        if self.moving_until.is_some_and(|t| now >= t) {
            self.moving_until = None;
        }
    }

    fn next_change(&self) -> Option<Instant> {
        self.slots.iter().filter_map(|s| s.gone_at).chain(self.moving_until).min()
    }
}

fn schedule_banner_cleanup(rows: &Rc<RefCell<BannerRows>>, timer: &Rc<slint::Timer>, adapter: &Rc<LayerWindowAdapter>) {
    let Some(at) = rows.borrow().next_change() else {
        timer.stop();
        return;
    };
    let delay = at.saturating_duration_since(Instant::now()).max(Duration::from_millis(1));
    let (r, t, a) = (rows.clone(), timer.clone(), adapter.clone());
    timer.start(slint::TimerMode::SingleShot, delay, move || {
        r.borrow_mut().flush(Instant::now());
        schedule_banner_cleanup(&r, &t, &a);
        a.request_redraw_now();
    });
}

/// Embedded Slint `BannerStackWindow` layer rendering up to 3 active top-right banners.
pub struct BannerLayer {
    component: BannerStackWindow,
    adapter: Rc<LayerWindowAdapter>,
    actions: Rc<RefCell<Vec<BannerAction>>>,
    rows: Rc<RefCell<BannerRows>>,
    cleanup_timer: Rc<slint::Timer>,
    rules: favor_config::Notifications,
    fixed_notes: HashSet<u32>,
    rules_changed: bool,
    /// The height of the banners while no card is open.
    closed_h: f32,
    animations: bool,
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
        let (output_w, output_h, scale) = crate::inner_output(output_w, output_h, scale);
        let component = with_prepared_adapter(adapter.clone(), BannerStackWindow::new)
            .map_err(|e| format!("BannerStackWindow::new failed: {e}"))?;
        let actions = Rc::new(RefCell::new(Vec::new()));
        let model = Rc::new(VecModel::<BannerItem>::default());
        component.set_banners(ModelRc::from(model.clone()));
        let rows = Rc::new(RefCell::new(BannerRows { model, slots: Vec::new(), spots: Vec::new(), moving_until: None }));

        {
            let q = actions.clone();
            let r = rows.clone();
            component.on_clicked(move |idx| {
                if let Some(meta) = r.borrow().shown(idx) {
                    q.borrow_mut().push(BannerAction::Clicked { id: meta.id, is_local: meta.is_local });
                }
            });
        }
        {
            let q = actions.clone();
            let r = rows.clone();
            component.on_action(move |b_idx, a_idx| {
                if let Some(meta) = r.borrow().shown(b_idx) {
                    if let Some(key) = usize::try_from(a_idx).ok().and_then(|a| meta.action_keys.get(a)) {
                        q.borrow_mut().push(BannerAction::Action {
                            id: meta.id,
                            key: key.clone(),
                            is_local: meta.is_local,
                        });
                    }
                }
            });
        }
        {
            let q = actions.clone();
            component.on_felt(move || q.borrow_mut().push(BannerAction::Felt));
        }
        {
            let spots = Rc::downgrade(&rows);
            component.on_placed(move |s| {
                let (Some(rows), Ok(i)) = (spots.upgrade(), usize::try_from(s.index)) else { return };
                // A row being made tells of itself while the list is held.
                let Ok(mut rows) = rows.try_borrow_mut() else { return };
                if rows.spots.len() <= i {
                    rows.spots.resize(i + 1, None);
                }
                rows.spots[i] = Some(s);
            });
        }
        {
            let q = actions.clone();
            let r = rows.clone();
            component.on_dismiss(move |idx| {
                if let Some(meta) = r.borrow().shown(idx) {
                    q.borrow_mut().push(BannerAction::Dismiss { id: meta.id, is_local: meta.is_local });
                }
            });
        }

        {
            let q = actions.clone();
            let r = rows.clone();
            component.on_typing(move |idx, on, _| {
                if let Some(meta) = r.borrow().shown(idx) {
                    q.borrow_mut().push(BannerAction::Typing { id: meta.id, on });
                }
            });
        }
        {
            let q = actions.clone();
            let r = rows.clone();
            component.on_reply(move |idx, text| {
                if let Some(meta) = r.borrow().shown(idx) {
                    q.borrow_mut().push(BannerAction::Reply { id: meta.id, text: text.to_string() });
                }
            });
        }

        let cleanup_timer = Rc::new(slint::Timer::default());
        {
            let (q, r, t, a) = (actions.clone(), rows.clone(), cleanup_timer.clone(), adapter.clone());
            component.on_guts_open(move |idx, on| {
                let id = r.borrow().shown(idx).map(|m| m.id);
                let Some(id) = id else { return };
                q.borrow_mut().push(BannerAction::Guts { id, on });
                r.borrow_mut().moving_until = Some(Instant::now() + BANNER_SETTLE);
                schedule_banner_cleanup(&r, &t, &a);
            });
        }
        let asks = |does: fn(u32, bool) -> CalendarAction| {
            let (q, r) = (actions.clone(), rows.clone());
            move |idx: i32, on: bool| {
                if let Some(m) = r.borrow().shown(idx) {
                    q.borrow_mut().push(BannerAction::Card { is_local: m.is_local, does: does(m.id, on) });
                }
            }
        };
        component.on_rule(asks(|id, loud| CalendarAction::Loud { id, loud }));
        let off = asks(|id, _| CalendarAction::TurnOff(id));
        component.on_off(move |idx| off(idx, true));
        let more = asks(|id, _| CalendarAction::NoteSettings(id));
        component.on_more(move |idx| more(idx, true));

        component
            .show()
            .map_err(|e| format!("BannerStackWindow::show failed: {e}"))?;

        let data_dirs = apps::data_dirs(&favor_root.join("flatpak"));
        let mut layer = Self {
            component,
            adapter,
            actions,
            rows,
            cleanup_timer,
            rules: settings.notifications.clone(),
            fixed_notes: HashSet::new(),
            rules_changed: false,
            closed_h: 0.0,
            animations: settings.appearance.animations,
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
        layer.apply_geometry(true, 0.0);
        Ok(layer)
    }

    /// A banner to look at and click on.
    pub fn has_visible(&self) -> bool {
        self.visible_count > 0
    }

    /// Something to draw: a banner, or one still leaving.
    pub fn is_showing(&self) -> bool {
        !self.rows.borrow().slots.is_empty()
    }

    /// A finger has pushed the banners up by so much (negative).
    pub fn lift_to(&self, y: f32) {
        self.component.set_lifting(true);
        self.component.set_lift(y / crate::elements());
        self.adapter.request_redraw_now();
    }

    /// The finger let go of them: up and away, or back down.
    pub fn lift_end(&self, away: bool) {
        self.component.set_lifting(false);
        self.component.set_lift(if away { -(self.hit_rect.y + self.hit_rect.h) } else { 0.0 });
        self.adapter.request_redraw_now();
    }

    fn is_moving(&self) -> bool {
        self.rows.borrow().moving_until.is_some()
    }

    pub fn hit_rect(&self) -> RectF {
        self.hit_rect.times(crate::elements())
    }

    pub fn window_rect(&self) -> RectF {
        self.window_rect.times(crate::elements())
    }

    /// The cards where they are now: the place, the radius of the corners, how much is seen.
    pub fn glass(&self) -> Vec<(RectF, f32, f32)> {
        let radius = if self.component.global::<Theme>().get_touch() { 28.0 } else { 20.0 };
        let k = crate::elements();
        let rows = self.rows.borrow();
        let spots = rows.spots.iter().take(rows.slots.len()).flatten();
        spots
            .map(|s| (RectF::new(self.window_rect.x + s.x, self.window_rect.y + s.y, s.width, s.height).times(k), radius * k, s.shown))
            .collect()
    }

    pub fn physical_size(&self) -> (u32, u32) {
        self.adapter.physical_size()
    }

    /// Applies dark mode, accent colour, and animation settings through the shared helper.
    pub fn apply_theme(&mut self, theme: crate::ShellTheme) -> bool {
        let touch = self.component.global::<Theme>().get_touch();
        let changed = crate::apply_theme_to_global(&self.component.global::<Theme>(), theme.scaled_whole());
        if touch != theme.touch {
            self.apply_geometry(false, self.hit_rect.h);
        }
        if changed && self.is_showing() {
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
            crate::ShellTheme::from_settings(settings).scaled_whole(),
        );
        self.clock_24h = settings.panel.clock_24h;
        self.animations = settings.appearance.animations;
        if self.is_showing() {
            self.adapter.request_redraw_now();
        }
    }

    pub fn resize_output(&mut self, output_w: u32, output_h: u32, scale: f32) -> bool {
        let (output_w, output_h, scale) = crate::inner_output(output_w, output_h, scale);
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

    /// How loud each program may be, and the notes nobody can change that for.
    pub fn set_note_rules(&mut self, rules: &favor_config::Notifications, fixed: HashSet<u32>) {
        self.rules_changed |= self.rules != *rules || self.fixed_notes != fixed;
        self.rules = rules.clone();
        self.fixed_notes = fixed;
    }

    /// Something beside the banners was pressed: an open card closes.
    pub fn close_guts(&self) {
        self.component.set_guts_turn(self.component.get_guts_turn() + 1);
        self.adapter.request_redraw_now();
    }

    /// Brings the rows in line with the current `BannerQueue::visible()` slice: rows that stay
    /// keep their place and motion, new ones slide in, and the ones gone from it slide out.
    pub fn sync_banners(&mut self, active: &[ActiveBanner]) {
        let now = Instant::now();
        let rules_changed = std::mem::take(&mut self.rules_changed);
        let icons = self.component.global::<Icons>();
        let mut rows = self.rows.borrow_mut();
        rows.flush(now);
        let had_rows = !rows.slots.is_empty();
        if !had_rows {
            self.component.set_lifting(true);
            self.component.set_lift(0.0);
        }
        let mut moved = false;
        let is = |m: &BannerSlotMeta, b: &ActiveBanner| m.id == b.note.id && m.is_local == b.is_local && m.gone_at.is_none();

        for i in (0..rows.slots.len()).rev() {
            if rows.slots[i].gone_at.is_some() || active.iter().any(|b| is(&rows.slots[i], b)) {
                continue;
            }
            moved = true;
            if self.animations {
                rows.slots[i].gone_at = Some(now + BANNER_LEAVE);
                if let Some(mut item) = rows.model.row_data(i) {
                    item.leaving = true;
                    rows.model.set_row_data(i, item);
                }
            } else {
                rows.slots.remove(i);
                rows.model.remove(i);
            }
        }

        // From the last to the first, so that each new one goes right before its neighbour.
        let mut place = rows.slots.len();
        for b in active.iter().rev() {
            let row = rows.slots.iter().position(|m| is(m, b));
            // Nothing new: the row, with the pointer perhaps on one of its buttons, is left alone.
            if let Some(i) = row.filter(|&i| !rules_changed && rows.slots[i].note == b.note) {
                place = i;
                continue;
            }
            let (keys, _) = buttons_of(&b.note);
            let item = BannerItem {
                notice: with_rules(build_slint_notice(&b.note, &self.data_dirs, &mut self.icon_cache, &icons, self.clock_24h), &b.note, &self.rules, &self.fixed_notes),
                leaving: false,
            };
            let meta = BannerSlotMeta { id: b.note.id, is_local: b.is_local, action_keys: keys, note: b.note.clone(), gone_at: None };
            if let Some(i) = row {
                rows.slots[i] = meta;
                rows.model.set_row_data(i, item);
                place = i;
            } else {
                rows.slots.insert(place, meta);
                rows.model.insert(place, item);
                moved = true;
            }
        }
        if moved && self.animations {
            rows.moving_until = Some(now + BANNER_SETTLE);
        }
        drop(rows);

        self.visible_count = active.len();
        schedule_banner_cleanup(&self.rows, &self.cleanup_timer, &self.adapter);
        // Room for everything at once: the layer is not resized while its banners move.
        let room = estimated_stack_height(active);
        self.closed_h = room;
        let leaving = if had_rows { self.hit_rect.h } else { 0.0 };
        self.apply_geometry(false, room.max(leaving));
        if self.is_showing() {
            self.adapter.request_redraw_now();
        }
        if self.visible_count == 0 {
            self.on_pointer_leave();
        }
    }

    fn apply_geometry(&mut self, initial: bool, stack_h: f32) {
        // In the corner for the mouse; under a finger from side to side of a phone, in the middle
        // of the top edge of a tablet.
        let touch = self.component.global::<Theme>().get_touch();
        let w = if self.output_w < NARROW {
            popover_width(self.output_w, 0.0)
        } else if touch {
            TOUCH_BANNER_WIDTH
        } else {
            BANNER_WIDTH
        };
        self.component.set_card_width(w);
        let bx = if touch { (self.output_w - w) / 2.0 } else { (self.output_w - w - 12.0).max(8.0) };
        let by = 44.0_f32;
        let max_h = (self.output_h - 60.0).max(88.0);
        let clamped_h = stack_h.ceil().min(max_h);
        self.hit_rect = RectF::new(bx, by, w, clamped_h);
        let win_w = (w + 2.0 * POPOVER_PAD_X).ceil();
        let win_h = (clamped_h.max(88.0) + POPOVER_PAD_TOP + POPOVER_PAD_BOTTOM).ceil();
        self.window_rect = RectF::new(bx - POPOVER_PAD_X, by - POPOVER_PAD_TOP, win_w, win_h);
        if initial {
            self.adapter
                .sync_initial_geometry(win_w as u32, win_h as u32, self.scale);
        } else if self.is_showing() {
            self.adapter
                .set_logical_size_and_scale(win_w as u32, win_h as u32, self.scale);
        }
    }

    /// Re-checks the banner stack's live `preferred-height` and resizes the layer if needed.
    /// Returns `true` if the layer size was updated.
    pub fn sync_content_size(&mut self) -> bool {
        if !self.is_showing() || !self.has_rendered {
            return false;
        }
        let mut measured = self.component.get_stack_height() - BANNER_GAP;
        let grows = self.component.get_grows();
        if grows > 0.0 {
            // Room for the whole card at once.
            measured = measured.max(self.closed_h + grows);
        } else if !self.is_moving() {
            self.closed_h = measured;
        }
        if !measured.is_finite() || measured < MIN_BANNER_HEIGHT {
            return false;
        }
        let max_h = (self.output_h - 60.0).max(88.0);
        if !popover_layer_needs_resize(self.hit_rect.h, measured, MIN_BANNER_HEIGHT, max_h)
            || (self.is_moving() && measured < self.hit_rect.h)
        {
            return false;
        }
        self.apply_geometry(false, measured);
        true
    }

    pub fn on_pointer_motion(&self, local_x: f32, local_y: f32) {
        if self.visible_count == 0 {
            return;
        }
        let pos = LogicalPosition::new(local_x / crate::elements(), local_y / crate::elements());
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

    /// A key for the field of an answer.
    pub fn on_key(&self, keysym: u32, utf8: Option<&str>, pressed: bool) {
        if let Some(text) = xkb_keysym_to_slint_text(keysym, utf8) {
            let _ = self.adapter.dispatch_event(if pressed {
                WindowEvent::KeyPressed { text }
            } else {
                WindowEvent::KeyReleased { text }
            });
        }
    }

    /// The keys go to a window now: a field with nothing in it closes.
    pub fn keys_left(&self) {
        self.component.set_keys_left(self.component.get_keys_left().wrapping_add(1));
    }

    pub fn take_actions(&self) -> Vec<BannerAction> {
        std::mem::take(&mut *self.actions.borrow_mut())
    }

    pub fn needs_redraw(&self) -> bool {
        self.is_showing() && self.adapter.needs_redraw()
    }

    pub fn has_active_animations(&self) -> bool {
        self.is_showing() && (self.is_moving() || self.adapter.has_active_animations())
    }

    pub fn force_redraw(&self) {
        self.adapter.request_redraw_now();
    }

    pub fn gl_layer(&self) -> Option<&Rc<GlLayer>> {
        self.adapter.gl_layer()
    }

    pub fn render_gl_if_needed(&mut self) -> Result<Option<u64>, String> {
        if !self.is_showing() {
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
        if !self.is_showing() {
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

/// The file of an icon named directly or through a program's desktop id.
fn program_icon(data_dirs: &[PathBuf], name: &str) -> Option<PathBuf> {
    apps::find_icon(data_dirs, name).or_else(|| {
        let text = std::fs::read_to_string(apps::desktop_file_path(data_dirs, name)?).ok()?;
        let icon = text.lines().find_map(|l| l.strip_prefix("Icon="))?;
        apps::find_icon(data_dirs, icon)
    })
}

/// Keys and labels of the buttons of a note.
fn buttons_of(note: &NotifyNote) -> (Vec<String>, Vec<SharedString>) {
    let shown = note.actions.iter().filter(|(k, l)| k != "default" && !l.is_empty());
    shown.map(|(k, l)| (k.clone(), SharedString::from(l.as_str()))).unzip()
}

pub(crate) fn build_slint_notice(
    note: &NotifyNote,
    data_dirs: &[PathBuf],
    icon_cache: &mut HashMap<String, Image>,
    icons: &Icons<'_>,
    clock_24h: bool,
) -> Notice {
    let mut load = |name: &str| -> Image {
        if name.is_empty() {
            return Image::default();
        }
        let direct_path = Path::new(name);
        if direct_path.is_absolute() && direct_path.is_file() {
            return Image::load_from_path(direct_path).unwrap_or_default();
        }
        if let Some(cached) = icon_cache.get(name) {
            return cached.clone();
        }
        let loaded = program_icon(data_dirs, name)
            .and_then(|p| Image::load_from_path(&p).ok())
            .unwrap_or_default();
        if icon_cache.len() >= 128 {
            icon_cache.clear();
        }
        icon_cache.insert(name.to_string(), loaded.clone());
        loaded
    };
    let mut resolved_icon = load(&note.icon);
    if resolved_icon.size().width == 0 && note.desktop != note.icon {
        resolved_icon = load(&note.desktop);
    }
    // Several are shown one after another: a picture is read once, when its row is made.
    let picture = Path::new(&note.image)
        .is_file()
        .then(|| Image::load_from_path(Path::new(&note.image)).ok())
        .flatten()
        .unwrap_or_default();

    let (glyph, color_a, color_b) = fallback_notice_glyph(&note.icon, note.urgency, icons);
    let time_str = if note.time > 0 {
        let dt = clock::from_unix(note.time as libc::time_t);
        clock::time_text(&dt, clock_24h, false)
    } else {
        String::new()
    };

    let (keys, labels) = buttons_of(note);
    Notice {
        reply_at: keys.iter().position(|k| k == "inline-reply").map_or(-1, |i| i as i32),
        reply_hint: note.reply_hint.as_str().into(),
        actions: ModelRc::new(VecModel::from(labels)),
        app: SharedString::from(note.app.as_str()),
        glyph,
        icon: resolved_icon,
        color_a,
        color_b,
        title: SharedString::from(note.summary.as_str()),
        body: SharedString::from(note.body.as_str()),
        time: SharedString::from(time_str),
        stack: 1,
        expanded: false,
        member: false,
        folding: false,
        picture,
        progress: note.value,
        loud: true,
        fixed: false,
        sleeps: false,
        quiet_head: false,
    }
}

fn with_rules(mut notice: Notice, note: &NotifyNote, rules: &favor_config::Notifications, fixed: &HashSet<u32>) -> Notice {
    let rule = rules.rule(&note.app);
    notice.fixed = note.app.trim().is_empty() || fixed.contains(&note.id);
    notice.loud = notice.fixed || (rule.sound && rule.banners);
    // What goes on (a download, a player) does not sleep.
    notice.sleeps = rules.snooze && note.value < 0 && !note.resident;
    notice
}

/// One card of the notification list: a note and its place in its app's group.
struct NoticeRow<'a> {
    note: &'a NotifyNote,
    /// Size of the group this card leads (1 = alone); 0 for the older cards of an open group.
    stack: usize,
    expanded: bool,
    member: bool,
    /// Older notes of a closed group, hidden under this card.
    folded: Vec<u32>,
}

impl NoticeRow<'_> {
    fn apply(&self, mut notice: Notice) -> Notice {
        notice.stack = self.stack as i32;
        notice.expanded = self.expanded;
        notice.member = self.member;
        notice
    }
}

/// Notifications grouped by app (newest first): two or more from one app become one group at the
/// place of its newest, closed to that card unless the app is in `expanded`. Notes without an app
/// name stay on their own.
fn group_notices<'a>(notes: &'a [NotifyNote], expanded: &HashSet<String>) -> Vec<NoticeRow<'a>> {
    let mut by_app: HashMap<&str, Vec<&NotifyNote>> = HashMap::new();
    for n in notes.iter().filter(|n| !n.app.is_empty()) {
        by_app.entry(n.app.as_str()).or_default().push(n);
    }
    let mut rows = Vec::with_capacity(notes.len());
    let mut placed: HashSet<&str> = HashSet::new();
    for n in notes {
        let group = by_app.get(n.app.as_str()).filter(|g| g.len() > 1);
        let Some(group) = group else {
            rows.push(NoticeRow { note: n, stack: 1, expanded: false, member: false, folded: Vec::new() });
            continue;
        };
        if !placed.insert(n.app.as_str()) {
            continue;
        }
        let open = expanded.contains(&n.app);
        rows.push(NoticeRow {
            note: n,
            stack: group.len(),
            expanded: open,
            member: false,
            folded: if open { Vec::new() } else { group[1..].iter().map(|m| m.id).collect() },
        });
        if open {
            rows.extend(group[1..].iter().map(|m| NoticeRow {
                note: m,
                stack: 0,
                expanded: false,
                member: true,
                folded: Vec::new(),
            }));
        }
    }
    rows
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
    } else if lc.contains("tablet") {
        (icons.get_tablet(), rgb(0x38BDF8), rgb(0x6366F1))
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
    fn popovers_above_the_dock_fit_any_screen() {
        for output_w in [240.0, 360.0, 392.7, 411.0, 540.0, 800.0, 1920.0f32] {
            for w in [popover_width(output_w, 380.0), 380.0, output_w - 20.0, output_w, output_w + 40.0] {
                for centre in [0.0, output_w * 0.5, output_w] {
                    let x = popover_x(output_w, w, Some(centre)).unwrap();
                    assert!(x >= 0.0 && (w > output_w || x + w <= output_w + 0.01), "{output_w} {w} {centre}: {x}");
                }
            }
        }
        assert_eq!(popover_x(400.0, 384.0, Some(390.0)), Some(8.0));
        assert_eq!(popover_x(1920.0, 380.0, Some(1900.0)), Some(1530.0));
        assert_eq!(popover_x(400.0, 384.0, None), None);
    }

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

    /// Renders the panel with two monitors (collapsed, then expanded) into
    /// `$FAVOR_SHOT_DIR/cc-displays-{0,1}.ppm` for a look; `cargo test -- --ignored`.
    #[test]
    #[ignore]
    fn shot_display_brightness() {
        let dir = std::env::var("FAVOR_SHOT_DIR").unwrap();
        let mut settings = Settings::default();
        settings.appearance.animations = false;
        let mut cc = ControlCenterLayer::new_software(1920, 1080, 1.0, &settings).expect("cc");
        let status = SystemStatus {
            has_wifi: false,
            volume: 70.0,
            has_backlight: true,
            brightness: 55.0,
            displays: vec![("P27FBB-RGGL".into(), 55.0), ("PHL 27E1N1100A".into(), 1.0)],
            sinks: vec![(1, "Built-in Audio".into(), true), (2, "HDMI Monitor".into(), false)],
            ..Default::default()
        };
        cc.apply_system_status(&status);
        cc.open();
        for (n, open) in [(0, false), (1, true)] {
            cc.component.set_displays_open(open);
            cc.recompute_layout(false);
            update_timers_and_animations();
            cc.adapter.request_redraw_now();
            let frame = cc.render_software_if_needed().expect("frame");
            let mut out = format!("P6\n{} {}\n255\n", frame.width, frame.height).into_bytes();
            for px in frame.rgba.chunks(4) {
                let a = px[3] as u32;
                // Over a dark grey desktop.
                for c in &px[..3] {
                    out.push(((*c as u32) + 30 * (255 - a) / 255).min(255) as u8);
                }
            }
            std::fs::write(format!("{dir}/cc-displays-{n}.ppm"), out).unwrap();
        }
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
            footer_alpha >= 120,
            "expected footer inside ControlCenter to be unclipped (glass alpha >= 120), got {footer_alpha}"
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

    /// A tablet with every tile there is, three sliders and lists to open.
    fn status_of_a_full_tablet() -> SystemStatus {
        SystemStatus {
            kbd_light: Some((2, 3)),
            torch: Some(false),
            nfc: Some(true),
            mobile: Some(Default::default()),
            vpn: Some(("Office".into(), 2)),
            hotspot: Some(Default::default()),
            battery_minutes: Some(320),
            charging: true,
            tablet_battery: Some(("Pen".into(), 64, false)),
            sinks: vec![(1, "Built-in Audio".into(), true), (2, "HDMI Monitor".into(), false)],
            streams: (0..4).map(|i| StreamStatus { app: format!("Program {i}"), volume: 80.0, ..Default::default() }).collect(),
            wifi_networks: (0..9).map(|i| WifiNetworkStatus { ssid: format!("Net {i}"), signal_bars: 3, secured: true, saved: false, connected: false, connecting: false }).collect(),
            ..status_of_a_laptop()
        }
    }

    /// Screens in logical pixels: PC, tablets both ways (3200×2136 at 2.5 among them), phones both
    /// ways, and the same with everything a third larger.
    const SCREENS: [(u32, u32); 14] = [
        (1920, 1080), (2560, 1440), (1366, 768), (1280, 720), (1280, 854), (854, 1280), (1280, 800), (800, 1280),
        (985, 657), (657, 985), (432, 960), (960, 432), (332, 738), (738, 332),
    ];

    #[test]
    fn panels_fit_every_screen_with_sliders_and_buttons_in_sight() {
        let root = std::env::temp_dir();
        for (w, h) in SCREENS {
            for (touch, dock, bar, text, weak) in [
                (false, 78.0, true, 100, false), (true, 0.0, true, 100, false), (true, 94.0, true, 100, false), (true, 94.0, false, 100, false),
                (false, 78.0, true, 150, false), (true, 94.0, true, 150, false), (true, 94.0, true, 100, true), (true, 94.0, true, 150, true),
            ] {
                let mut settings = Settings::default();
                settings.appearance.animations = false;
                settings.desktop.tablet_mode = touch;
                (settings.sizes.text, settings.sizes.tablet_text) = (Some(text), Some(text));
                let mut cc = ControlCenterLayer::new_software(w, h, 1.0, &settings).expect("cc");
                (cc.can_rotate, cc.can_sense_light, cc.mixes_colours) = (true, true, true);
                cc.set_screen_keyboard(false, true);
                let mut status = status_of_a_full_tablet();
                if dock == 94.0 && bar {
                    status.tablet_battery = None;
                }
                if weak {
                    (status.charging, status.plugged, status.weak_source) = (false, true, true);
                }
                cc.apply_system_status(&status);
                cc.set_dock_insets((dock, 0.0, 0.0));
                cc.set_bottom_anchor((!bar).then(|| h as f32 - dock.max(40.0) - 10.0));
                assert_eq!(cc.component.global::<Theme>().get_touch(), touch);
                let frame = |cc: &mut ControlCenterLayer| {
                    for _ in 0..4 {
                        update_timers_and_animations();
                        cc.adapter.request_redraw_now();
                        let _ = cc.render_software_if_needed();
                        cc.sync_content_size();
                    }
                };
                let what = format!("{w}x{h}, touch {touch}, dock {dock}, top bar {bar}, text {text}, weak source {weak}");
                let two_rows = 2.0 * cc.tile_size().1 - 10.5;
                let above = |r: RectF, what: &str| {
                    let anchor = h as f32 - dock.max(40.0) - 10.0;
                    let end = if !bar && anchor - 2.0 * POPOVER_BOTTOM_MARGIN >= LOW_ROOM { anchor } else { h as f32 - POPOVER_BOTTOM_MARGIN };
                    assert!(r.y >= POPOVER_BOTTOM_MARGIN - 0.5 && r.bottom() <= end + 0.5, "{what}: {r:?} leaves the screen");
                    assert!(r.x >= 0.0 && r.x + r.w <= w as f32, "{what}: {r:?} is wider than the screen");
                    if bar && dock > 0.0 && h as f32 - dock - POPOVER_TOP_Y - POPOVER_BOTTOM_MARGIN >= LOW_ROOM {
                        assert!(r.bottom() <= h as f32 - dock, "{what}: {r:?} is under the dock");
                    }
                };
                let whole = |cc: &ControlCenterLayer, what: &str| {
                    above(cc.panel_rect(), what);
                    let over = cc.component.get_buttons_over();
                    assert!(over <= 0.5, "{what}: the row of buttons is {over} px too long");
                    let end = cc.component.get_buttons_bottom();
                    assert!(end <= cc.panel_rect().h - 13.0, "{what}: the buttons end at {end} of {}", cc.panel_rect().h);
                    assert!(end >= cc.panel_rect().h - 16.0, "{what}: the buttons end at {end} of {}", cc.panel_rect().h);
                };
                let tiles = |cc: &ControlCenterLayer, least: f32, what: &str| {
                    let seen = cc.component.get_tiles_seen();
                    assert!(seen >= least, "{what}: {seen} px of tiles are seen");
                    assert!(cc.component.get_sliders_cut() < 0.5, "{what}: a slider is cut");
                };
                cc.open();
                frame(&mut cc);
                whole(&cc, &what);
                // Two rows at least, whatever is open.
                tiles(&cc, two_rows, &what);
                let est = cc.estimated_panel_height();
                let real = cc.component.get_panel_height();
                assert!((est - real).abs() < if text == 100 { 1.0 } else { 14.0 }, "{what}: first shown at {est}, then {real}");
                let base = cc.panel_rect();
                for drawer in [1, 2, 3, 17] {
                    cc.component.set_expanded_drawer(drawer);
                    frame(&mut cc);
                    whole(&cc, &format!("{what}, list {drawer}"));
                    tiles(&cc, two_rows, &format!("{what}, list {drawer}"));
                    assert_eq!(cc.panel_rect().w, base.w, "{what}: list {drawer} changes the width");
                }
                cc.component.set_expanded_drawer(0);
                // The devices and programs of the sound scroll in their own part.
                cc.component.set_sinks_open(true);
                frame(&mut cc);
                whole(&cc, &format!("{what}, sound"));
                assert!(cc.component.get_tiles_seen() >= two_rows, "{what}: the sound hides the tiles");
                cc.component.set_sinks_open(false);
                cc.component.set_editing(true);
                frame(&mut cc);
                whole(&cc, &format!("{what}, editing"));
                cc.component.set_editing(false);
                frame(&mut cc);
                assert_eq!(cc.panel_rect(), base, "{what}: back to where it was");

                let mut cal = CalendarLayer::new_software(w, h, 1.0, &root, &settings).expect("calendar");
                cal.set_dock_insets((dock, 0.0, 0.0));
                cal.set_bottom_anchor((!bar).then(|| h as f32 - dock.max(40.0) - 10.0));
                let notices: Vec<NotifyNote> = (1..=9)
                    .map(|id| NotifyNote { id, app: format!("App {id}"), summary: "Notice".into(), body: "Two lines of the text of a notification in its card.".into(), ..NotifyNote::default() })
                    .collect();
                cal.set_notices(&notices);
                cal.open();
                for _ in 0..4 {
                    update_timers_and_animations();
                    cal.adapter.request_redraw_now();
                    let _ = cal.render_software_if_needed();
                    cal.sync_content_size();
                }
                above(cal.panel_rect(), &format!("{what}, calendar"));
                // Held upright the month is under the notifications and in sight without scrolling.
                if h >= 850 {
                    let need = cal.component.get_panel_height();
                    assert!(need <= cal.panel_rect().h + 1.0, "{what}: calendar {need} of {}", cal.panel_rect().h);
                }
            }
        }
    }

    #[test]
    fn a_wide_screen_shows_every_tile_in_more_columns() {
        let mut settings = Settings::default();
        settings.appearance.animations = false;
        settings.desktop.tablet_mode = true;
        let of = |w, h, dock| {
            let mut cc = ControlCenterLayer::new_software(w, h, 1.0, &settings).expect("cc");
            (cc.can_rotate, cc.can_sense_light, cc.mixes_colours) = (true, true, true);
            cc.set_screen_keyboard(false, true);
            cc.apply_system_status(&status_of_a_full_tablet());
            cc.set_dock_insets((dock, 0.0, 0.0));
            (cc.component.get_columns(), cc.component.get_beside(), cc.component.get_quick_rows())
        };
        // Xiaomi Pad 8 Pro both ways, a PC, a phone both ways.
        assert_eq!(of(1280, 854, 94.0), (3, false, 4));
        assert_eq!(of(854, 1280, 94.0), (2, false, 6));
        assert_eq!(of(2560, 1440, 78.0), (2, false, 6));
        assert_eq!(of(432, 960, 94.0), (2, false, 6));
        assert_eq!(of(960, 432, 94.0), (3, true, 4));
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
        // The sliders stand beside the tiles here, so all of it fits.
        assert!(cc.component.get_beside());
        assert!(cc.component.get_panel_height() <= max_h);
        assert!(cc.panel_rect().bottom() <= short_h as f32 - POPOVER_BOTTOM_MARGIN + 0.5);
        assert_eq!(
            cc_frame_h,
            (cc.panel_rect().h + POPOVER_PAD_TOP + POPOVER_PAD_BOTTOM).ceil() as u32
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
                app: format!("App {id}"),
                icon: String::new(),
                summary: format!("Notice {id}"),
                body: "Body text that takes vertical space inside the notification card.".into(),
                actions: Vec::new(),
                urgency: 1,
                timeout_ms: 5000,
                time: 1_765_090_800,
                sound: String::new(),
                ..NotifyNote::default()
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
        // The popover body is drawn (glass follows Settings → Window transparency, so it is
        // translucent but never empty).
        let sample_x = (POPOVER_PAD_X as usize) + 60;
        let sample_y = (POPOVER_PAD_TOP as usize) + 60;
        let alpha = cal_frame.rgba[(sample_y * cal_frame.width as usize + sample_x) * 4 + 3];
        assert!(
            alpha >= 120,
            "expected calendar popover glass alpha >= 120, got {alpha}"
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
                ..NotifyNote::default()
            },
            is_local: false,
            expires_at: None,
        }];
        banner.sync_banners(&active);
        update_timers_and_animations();
        assert!(banner.has_visible());
        assert!(banner.render_software_if_needed().is_some());
    }

    fn banner(id: u32, summary: &str) -> ActiveBanner {
        let note = NotifyNote { id, app: "App".into(), summary: summary.into(), body: "Body".into(), ..NotifyNote::default() };
        ActiveBanner { note, is_local: false, expires_at: None }
    }

    #[test]
    fn banners_leave_with_a_motion_and_new_ones_take_their_place() {
        let root = std::env::temp_dir();
        let mut layer = BannerLayer::new_software(1280, 720, 1.0, &root, &Settings::default()).expect("banner");
        let ids = |l: &BannerLayer| l.rows.borrow().slots.iter().map(|s| (s.id, s.gone_at.is_some())).collect::<Vec<_>>();
        layer.sync_banners(&[banner(2, "b"), banner(1, "a")]);
        assert_eq!(ids(&layer), [(2, false), (1, false)]);
        let height = layer.window_rect().h;
        // The first goes, a third comes: the row of the leaving one stays until its motion ends.
        layer.sync_banners(&[banner(3, "c"), banner(2, "b")]);
        assert_eq!(ids(&layer), [(3, false), (2, false), (1, true)]);
        assert!(layer.window_rect().h >= height);
        layer.sync_banners(&[]);
        assert!(!layer.has_visible() && layer.is_showing() && layer.has_active_animations());
        assert!(layer.rows.borrow().shown(0).is_none());
        layer.rows.borrow_mut().flush(Instant::now() + BANNER_LEAVE);
        assert!(!layer.is_showing());
        // Without animations nothing lingers.
        layer.animations = false;
        layer.sync_banners(&[banner(4, "d")]);
        layer.sync_banners(&[]);
        assert!(!layer.is_showing());
    }

    #[test]
    fn an_answer_is_typed_into_the_banner() {
        let mut settings = Settings::default();
        settings.appearance.animations = false;
        let mut layer = BannerLayer::new_software(1280, 720, 1.0, &std::env::temp_dir(), &settings).expect("banner");
        let mut b = banner(5, "Anna");
        b.note.actions = vec![("inline-reply".into(), "Reply".into()), ("read".into(), "Read".into())];
        layer.sync_banners(&[b]);
        let mut frame = |l: &mut BannerLayer| {
            update_timers_and_animations();
            let _ = l.render_software_if_needed();
        };
        frame(&mut layer);
        let click = |l: &BannerLayer, x: f32, y: f32| {
            l.on_pointer_motion(x, y);
            l.on_pointer_button(0x110, true);
            l.on_pointer_button(0x110, false);
        };
        // The row of buttons is the last thing in the card.
        let y = POPOVER_PAD_TOP + layer.hit_rect().h - 14.0 - 16.0;
        let left = POPOVER_PAD_X + 60.0;
        click(&layer, left, y);
        assert_eq!(layer.take_actions(), [BannerAction::Typing { id: 5, on: true }]);
        frame(&mut layer);
        let key = |l: &BannerLayer, sym: u32, text: Option<&str>| {
            l.on_key(sym, text, true);
            l.on_key(sym, text, false);
        };
        // An empty answer is not sent; Escape closes the field and keeps what was written.
        key(&layer, 0xff0d, Some("\r"));
        assert!(layer.take_actions().is_empty());
        for c in ["П", "р"] {
            key(&layer, 0, Some(c));
        }
        key(&layer, 0xff1b, None);
        assert_eq!(layer.take_actions(), [BannerAction::Typing { id: 5, on: false }]);
        click(&layer, left, y);
        assert_eq!(layer.take_actions(), [BannerAction::Typing { id: 5, on: true }]);
        // Written text stays when the keys go elsewhere.
        layer.keys_left();
        frame(&mut layer);
        assert!(layer.take_actions().is_empty());
        for c in ["и", "!"] {
            key(&layer, 0, Some(c));
        }
        key(&layer, 0xff0d, Some("\r"));
        assert_eq!(layer.take_actions(), [BannerAction::Reply { id: 5, text: "При!".into() }]);
        // The other button is a button again.
        frame(&mut layer);
        click(&layer, POPOVER_PAD_X + 300.0, y);
        assert_eq!(layer.take_actions(), [BannerAction::Action { id: 5, key: "read".into(), is_local: false }]);
    }

    /// `FAVOR_PREVIEW_DIR=… cargo test … -- --ignored banner_frames`: frames of banners coming
    /// and going, to look at.
    #[test]
    #[ignore]
    fn banner_frames() {
        let dir = PathBuf::from(std::env::var("FAVOR_PREVIEW_DIR").expect("FAVOR_PREVIEW_DIR"));
        let face = dir.join("face.png");
        let px = |x: u32, y: u32| image::Rgba([(x * 2) as u8, 90, (y * 2) as u8, 255]);
        image::RgbaImage::from_fn(120, 120, px).save(&face).unwrap();
        for dark in [true, false] {
            let mut settings = Settings::default();
            settings.appearance.dark = dark;
            let mut layer = BannerLayer::new_software(1280, 720, 2.0, Path::new("/"), &settings).expect("banner");
            let mut chat = banner(1, "Анна");
            chat.note.app = "Telegram".into();
            chat.note.body = "Привет! Посмотри фотографии с выходных, там есть очень смешные.".into();
            chat.note.icon = "favor-files".into();
            chat.note.image = face.to_string_lossy().into_owned();
            chat.note.actions = vec![("reply".into(), "Ответить".into()), ("read".into(), "Прочитано".into())];
            let mut copy = banner(2, "Копирование");
            copy.note.app = "Файлы".into();
            copy.note.body = "12 из 40 файлов".into();
            copy.note.value = 30;
            let mut step = |layer: &mut BannerLayer, name: &str, times: &[u64]| {
                let start = Instant::now();
                for &t in times {
                    while start.elapsed() < Duration::from_millis(t) {
                        update_timers_and_animations();
                        let _ = layer.render_software_if_needed();
                        std::thread::sleep(Duration::from_millis(8));
                    }
                    layer.force_redraw();
                    if let Some(f) = layer.render_software_if_needed() {
                        let mut img = image::RgbaImage::from_raw(f.width, f.height, f.rgba.to_vec()).unwrap();
                        let bg = if dark { [40u32, 60, 100] } else { [150, 180, 220] };
                        for p in img.pixels_mut() {
                            let a = u32::from(p.0[3]);
                            for c in 0..3 {
                                p.0[c] = (u32::from(p.0[c]) + bg[c] * (255 - a) / 255).min(255) as u8;
                            }
                            p.0[3] = 255;
                        }
                        img.save(dir.join(format!("{}-{name}-{t:03}.png", if dark { "dark" } else { "light" }))).unwrap();
                    }
                }
            };
            layer.sync_banners(&[copy.clone()]);
            step(&mut layer, "a", &[40, 120, 400]);
            layer.sync_banners(&[chat.clone(), copy.clone()]);
            step(&mut layer, "b", &[40, 120, 400]);
            copy.note.value = 80;
            layer.sync_banners(&[copy.clone()]);
            step(&mut layer, "c", &[40, 120, 200, 420]);
        }
    }

    fn status_of_a_laptop() -> SystemStatus {
        SystemStatus {
            has_wifi: true,
            wifi_on: true,
            wifi_ssid: "Home-5G".into(),
            has_bt: true,
            bt_on: true,
            power_mode: Some(1),
            volume: 65.0,
            has_backlight: true,
            brightness: 70.0,
            battery: Some(82),
            ..Default::default()
        }
    }

    #[test]
    fn tiles_are_carried_removed_added_and_kept_after_closing() {
        let mut settings = Settings::default();
        settings.appearance.animations = false;
        let mut cc = ControlCenterLayer::new_software(1280, 1000, 1.0, &settings).expect("cc");
        cc.apply_system_status(&status_of_a_laptop());
        cc.open();
        update_timers_and_animations();
        let _ = cc.render_software_if_needed();
        let order = |cc: &ControlCenterLayer| cc.quick.borrow().tiles.iter().map(|t| t.id).collect::<Vec<_>>();
        let normal_h = cc.panel_rect().h;

        // The pencil is the fourth round button from the right in the last row.
        click_control(&cc, 392.0 - 14.0 - 3.0 * 46.0 - 19.0, normal_h - 14.0 - 19.0);
        assert!(cc.component.get_editing());
        update_timers_and_animations();
        let _ = cc.render_software_if_needed();
        assert!(cc.panel_rect().h > normal_h + 80.0, "the shelf is seen");

        // Wi-Fi is carried to the right half of the second row; tiles make room on the way.
        let at = |x: f32, y: f32| (POPOVER_PAD_X + 14.0 + x, POPOVER_PAD_TOP + 14.0 + y);
        let (x, y) = at(40.0, 30.0);
        cc.on_pointer_motion(x, y);
        cc.on_pointer_button(0x110, true);
        for (x, y) in [at(60.0, 50.0), at(120.0, 100.0), at(240.0, 100.0)] {
            cc.on_pointer_motion(x, y);
            update_timers_and_animations();
        }
        cc.on_pointer_button(0x110, false);
        update_timers_and_animations();
        assert_eq!(&order(&cc)[..4], &["bluetooth", "modes", "dnd", "wifi"]);

        // The cross takes Bluetooth out, the plus on the shelf brings it back at the end.
        click_control(&cc, 14.0 + 177.0 - 18.0, 14.0 + 15.0);
        assert!(!order(&cc).contains(&"bluetooth"));
        let rows = cc.component.get_quick_rows() as f32;
        let _ = cc.render_software_if_needed();
        click_control(&cc, 14.0 + 60.0, 14.0 + rows * 72.0 - 10.0 + 14.0 + 24.0 + 30.0);
        assert_eq!(order(&cc).last(), Some(&"bluetooth"));

        // Nothing was switched while editing; Escape ends it and gives the arrangement to save.
        assert_eq!(cc.take_actions(), vec![]);
        assert!(cc.collapse_on_escape());
        assert!(!cc.component.get_editing());
        let saved = match cc.take_actions().as_slice() {
            [ControlAction::SetQuickTiles(t)] => t.clone(),
            other => panic!("unexpected {other:?}"),
        };
        assert_eq!(&saved[..3], &["modes", "dnd", "wifi"]);
        settings.panel.quick_tiles = saved;
        cc.apply_settings(&settings);
        assert_eq!(&order(&cc)[..3], &["modes", "dnd", "wifi"]);

        // Wi-Fi now stands lower and its list opens under it.
        update_timers_and_animations();
        let _ = cc.render_software_if_needed();
        click_control(&cc, 14.0 + 160.0, 14.0 + 72.0 + 30.0);
        assert_eq!(cc.expanded_drawer(), 1);
    }

    /// Under a finger the tiles are edited as in Android 17: a tap selects, the bar removes and undoes.
    #[test]
    fn tiles_are_edited_as_in_android_under_a_finger() {
        let mut settings = Settings::default();
        settings.appearance.animations = false;
        settings.desktop.tablet_mode = true;
        let mut cc = ControlCenterLayer::new_software(1280, 1000, 1.0, &settings).expect("cc");
        cc.apply_settings(&settings);
        cc.apply_system_status(&status_of_a_laptop());
        cc.open();
        let settle = |cc: &mut ControlCenterLayer| {
            update_timers_and_animations();
            let _ = cc.render_software_if_needed();
        };
        settle(&mut cc);
        let order = |cc: &ControlCenterLayer| cc.quick.borrow().tiles.iter().map(|t| t.id).collect::<Vec<_>>();
        let seen = |cc: &ControlCenterLayer| cc.quick.borrow().beside("").to_string();
        let r = cc.panel_rect();
        click_control(&cc, r.w - 14.0 - 3.5 * 48.0 - 24.0, r.h - 14.0 - 24.0);
        settle(&mut cc);
        assert!(cc.component.get_editing());
        assert_eq!(cc.component.get_selected_tile(), seen(&cc), "the first one is selected");
        let first = order(&cc);
        let (r, step) = (cc.panel_rect(), cc.tile_size().1);
        let cols = cc.component.get_columns() as f32;
        let wide = (r.w - 28.0 - (cols - 1.0) * 10.0) / cols + 10.0;
        let tile = |col: f32, row: f32| (14.0 + col * wide + 40.0, 14.0 + 116.0 + row * step + 30.0);
        let away = (r.w - 40.0, 8.0 + 24.0);
        // Nothing to undo yet; a tap selects and nothing is switched.
        assert!(!cc.component.get_can_undo());
        let (x, y) = tile(1.0, 0.0);
        click_control(&cc, x, y);
        assert_eq!(cc.component.get_selected_tile(), "bluetooth");
        // Taken away: the next one is selected; a step back brings it.
        settle(&mut cc);
        click_control(&cc, away.0, away.1);
        assert!(!order(&cc).contains(&"bluetooth") && cc.component.get_can_undo());
        assert_eq!(cc.component.get_selected_tile(), first[2]);
        cc.component.invoke_tiles_undo();
        assert!(order(&cc) == first && !cc.component.get_can_undo());
        settle(&mut cc);
        // Two taps, and a third says where it goes.
        std::thread::sleep(Duration::from_millis(600));
        for _ in 0..2 {
            click_control(&cc, x, y);
        }
        assert!(cc.component.get_placing() && cc.component.get_selected_tile() == "bluetooth");
        settle(&mut cc);
        let (x, y) = tile(0.0, 0.0);
        click_control(&cc, x, y);
        assert!(!cc.component.get_placing());
        assert_eq!(&order(&cc)[..2], &["bluetooth", "wifi"]);
        // A finger that moves at once scrolls; one that waits carries.
        settle(&mut cc);
        let now = order(&cc);
        let hand = |cc: &ControlCenterLayer, wait: u64| {
            let at = |x: f32, y: f32| cc.on_pointer_motion(POPOVER_PAD_X + x, POPOVER_PAD_TOP + y);
            let (x, y) = tile(0.0, 0.0);
            at(x, y);
            cc.on_pointer_button(0x110, true);
            // The part that scrolls hands a press on a little later.
            for _ in 0..wait / 10 {
                std::thread::sleep(Duration::from_millis(10));
                update_timers_and_animations();
            }
            let (x, y) = tile(1.0, 1.0);
            at(x - 20.0, y);
            update_timers_and_animations();
            at(x, y);
            cc.on_pointer_button(0x110, false);
            update_timers_and_animations();
        };
        hand(&cc, 0);
        assert_eq!(order(&cc), now);
        settle(&mut cc);
        std::thread::sleep(Duration::from_millis(300));
        settle(&mut cc);
        cc.component.invoke_to_top();
        cc.component.invoke_tiles_undo();
        cc.component.invoke_tiles_undo();
        settle(&mut cc);
        let now = order(&cc);
        hand(&cc, 650);
        assert_ne!(order(&cc), now);
        assert_eq!(cc.component.get_selected_tile(), now[0]);
        // The handle of a sign gives it its name; the last large one becomes a sign.
        while cc.component.get_can_undo() {
            cc.component.invoke_tiles_undo();
        }
        settle(&mut cc);
        let small = |cc: &ControlCenterLayer, id: &str| cc.quick.borrow().tiles.iter().find(|t| t.id == id).unwrap().small;
        assert!(small(&cc, "power") && !small(&cc, "wifi"));
        let y = 14.0 + 116.0 + 2.0 * step + 30.0;
        click_control(&cc, 14.0 + 20.0, y);
        assert_eq!(cc.component.get_selected_tile(), "power");
        settle(&mut cc);
        click_control(&cc, 14.0 + wide / 2.0 - 12.0, y);
        assert!(!small(&cc, "power"));
        // "Back" leaves the choice of a place first, then the editing, which is saved.
        cc.component.set_placing(true);
        assert!(cc.collapse_on_escape() && cc.component.get_editing());
        assert!(cc.collapse_on_escape() && !cc.component.get_editing());
        assert!(matches!(cc.take_actions().as_slice(), [ControlAction::SetQuickTiles(_)]));
    }

    /// A sign alone switches at a tap and opens its list when held.
    #[test]
    fn a_small_tile_opens_its_list_when_held() {
        let mut settings = Settings::default();
        settings.appearance.animations = false;
        settings.desktop.tablet_mode = true;
        settings.panel.quick_tiles = ["bluetooth:small", "dnd"].map(String::from).to_vec();
        let mut cc = ControlCenterLayer::new_software(1280, 1000, 1.0, &settings).expect("cc");
        cc.apply_settings(&settings);
        cc.apply_system_status(&status_of_a_laptop());
        cc.open();
        update_timers_and_animations();
        let _ = cc.render_software_if_needed();
        click_control(&cc, 14.0 + 30.0, 14.0 + 30.0);
        assert_eq!(cc.take_actions(), vec![ControlAction::ToggleBt]);
        cc.on_pointer_motion(POPOVER_PAD_X + 44.0, POPOVER_PAD_TOP + 44.0);
        cc.on_pointer_button(0x110, true);
        std::thread::sleep(Duration::from_millis(550));
        update_timers_and_animations();
        cc.on_pointer_button(0x110, false);
        update_timers_and_animations();
        assert_eq!(cc.expanded_drawer(), 2);
        assert!(!cc.take_actions().contains(&ControlAction::ToggleBt));
    }

    #[test]
    fn modes_are_chosen_from_the_list_of_their_tile() {
        let mut settings = Settings::default();
        settings.appearance.animations = false;
        let mut cc = ControlCenterLayer::new_software(1280, 1000, 1.0, &settings).expect("cc");
        cc.apply_system_status(&status_of_a_laptop());
        cc.open();
        update_timers_and_animations();
        let _ = cc.render_software_if_needed();
        click_control(&cc, 14.0 + 160.0, 14.0 + 72.0 + 30.0);
        assert_eq!(cc.expanded_drawer(), 3);
        let _ = cc.render_software_if_needed();
        // The right card, then the last power mode.
        let list = 14.0 + 72.0 + 62.0 + 10.0;
        click_control(&cc, 290.0, list + 50.0);
        assert_eq!(cc.take_actions(), vec![ControlAction::SetTabletMode(true)]);
        click_control(&cc, 330.0, list + 10.0 + 92.0 + 8.0 + 50.0 + 8.0 + 24.0 + 8.0 + 17.0);
        assert_eq!(cc.take_actions(), vec![ControlAction::SetPowerMode(2)]);
    }

    /// Extra dim, inversion, correction and the mode for one hand wait on the shelf of touch mode;
    /// a computer with a mouse does not see them.
    #[test]
    fn tiles_of_settings_are_for_a_finger() {
        const OURS: [&str; 4] = ["dim", "invert", "correct", "onehand"];
        let mut settings = Settings::default();
        settings.locale.language = "en".into();
        for touch in [false, true] {
            settings.desktop.tablet_mode = touch;
            settings.display.vision.dim = touch;
            let mut cc = ControlCenterLayer::new_software(432, 940, 2.0, &settings).expect("cc");
            (cc.can_rotate, cc.can_sense_light, cc.mixes_colours) = (true, true, true);
            cc.apply_settings(&settings);
            cc.apply_system_status(&status_of_a_full_tablet());
            let missing = cc.quick.borrow().missing.clone();
            assert!(OURS.iter().all(|t| missing.contains(t) != touch), "{missing:?}");
            assert!(!cc.quick.borrow().tiles.iter().any(|t| OURS.contains(&t.id)), "not in a new menu");
            if !touch {
                continue;
            }
            cc.open();
            cc.component.invoke_setting_toggled("invert".into());
            assert!(cc.take_actions().contains(&ControlAction::ToggleSetting("invert".into())));
            for t in OURS {
                quick::place_in(&mut cc.quick.borrow_mut().tiles, t, quick::Grid { cols: 2, fine: true }, 0, 0, |_| true);
            }
            quick::toggle_small(&mut cc.quick.borrow_mut().tiles, "onehand");
            quick::toggle_small(&mut cc.quick.borrow_mut().tiles, "dim");
            cc.show_quick_tiles();
            cc.recompute_layout(true);
            let start = Instant::now();
            while start.elapsed() < Duration::from_millis(900) {
                update_timers_and_animations();
                let _ = cc.render_software_if_needed();
                std::thread::sleep(Duration::from_millis(15));
            }
            cc.force_redraw();
            let f = cc.render_software_if_needed().expect("a picture");
            if let Some(dir) = std::env::var_os("FAVOR_PREVIEW_DIR") {
                image::RgbaImage::from_raw(f.width, f.height, f.rgba.to_vec()).unwrap().save(PathBuf::from(dir).join("setting-tiles.png")).unwrap();
            }
        }
    }

    /// `FAVOR_PREVIEW_DIR=… cargo test … -- --ignored quick_tiles_frames`: the menu, its list of
    /// modes and editing, to look at.
    #[test]
    #[ignore]
    fn quick_tiles_frames() {
        let dir = PathBuf::from(std::env::var("FAVOR_PREVIEW_DIR").expect("FAVOR_PREVIEW_DIR"));
        for dark in [true, false] {
            let mut settings = Settings::default();
            settings.appearance.dark = dark;
            settings.locale.language = "ru".into();
            let mut cc = ControlCenterLayer::new_software(1280, 1100, 2.0, &settings).expect("cc");
            (cc.can_rotate, cc.can_sense_light, cc.mixes_colours) = (true, true, true);
            cc.apply_system_status(&status_of_a_laptop());
            cc.open();
            let step = |cc: &mut ControlCenterLayer, name: &str, times: &[u64]| {
                let start = Instant::now();
                for &t in times {
                    while start.elapsed() < Duration::from_millis(t) {
                        update_timers_and_animations();
                        let _ = cc.render_software_if_needed();
                        std::thread::sleep(Duration::from_millis(8));
                    }
                    cc.force_redraw();
                    let Some(f) = cc.render_software_if_needed() else { continue };
                    let mut img = image::RgbaImage::from_raw(f.width, f.height, f.rgba.to_vec()).unwrap();
                    let bg = if dark { [40u32, 60, 100] } else { [150, 180, 220] };
                    for p in img.pixels_mut() {
                        let a = u32::from(p.0[3]);
                        for c in 0..3 {
                            p.0[c] = (u32::from(p.0[c]) + bg[c] * (255 - a) / 255).min(255) as u8;
                        }
                        p.0[3] = 255;
                    }
                    img.save(dir.join(format!("{}-{name}-{t:03}.png", if dark { "dark" } else { "light" }))).unwrap();
                }
            };
            step(&mut cc, "a-menu", &[300]);
            cc.set_expanded_drawer(3);
            step(&mut cc, "b-modes", &[80, 500]);
            cc.set_expanded_drawer(0);
            step(&mut cc, "c-back", &[400]);
            cc.component.set_editing(true);
            step(&mut cc, "d-edit", &[100, 500]);
            cc.component.invoke_tile_hidden("night".into());
            cc.component.invoke_tile_hidden("record".into());
            step(&mut cc, "e-hidden", &[100, 500]);
            let at = |x: f32, y: f32| (POPOVER_PAD_X + 14.0 + x, POPOVER_PAD_TOP + 14.0 + y);
            let (x, y) = at(40.0, 30.0);
            cc.on_pointer_motion(x, y);
            cc.on_pointer_button(0x110, true);
            for (x, y) in [at(60.0, 50.0), at(120.0, 100.0), at(240.0, 120.0)] {
                cc.on_pointer_motion(x, y);
                update_timers_and_animations();
            }
            step(&mut cc, "f-carried", &[90, 400]);
            cc.on_pointer_button(0x110, false);
            step(&mut cc, "g-put", &[90, 500]);
        }
    }

    fn hotspot(state: i32, guests: usize) -> Option<HotspotStatus> {
        Some(HotspotStatus { state, name: "FavorOS-PC".into(), password: "k7mq-2pwx-9hdt".into(), guests, cannot: None })
    }

    #[test]
    fn the_hotspot_tile_switches_and_shows_how_to_join() {
        let mut settings = Settings::default();
        settings.appearance.animations = false;
        settings.panel.quick_tiles = vec!["hotspot".into(), "dnd".into()];
        let mut cc = ControlCenterLayer::new_software(1280, 1000, 1.0, &settings).expect("cc");
        let mut status = status_of_a_laptop();
        cc.apply_system_status(&status);
        assert!(cc.quick.borrow().missing.contains(&"hotspot"), "no card, no tile");
        status.hotspot = hotspot(2, 1);
        assert!(cc.apply_system_status(&status));
        assert!(!cc.quick.borrow().missing.contains(&"hotspot"));
        cc.open();
        update_timers_and_animations();
        let _ = cc.render_software_if_needed();
        let h = cc.panel_rect().h;
        click_control(&cc, 14.0 + 40.0, 14.0 + 30.0);
        assert_eq!(cc.take_actions(), vec![ControlAction::ToggleHotspot]);
        // The arrow at the right end of the tile.
        click_control(&cc, 14.0 + 177.0 - 17.0, 14.0 + 30.0);
        assert_eq!(cc.take_actions(), vec![ControlAction::HotspotDrawerOpened]);
        assert_eq!(cc.expanded_drawer(), HOTSPOT_DRAWER);
        let _ = cc.render_software_if_needed();
        assert!(cc.panel_rect().h > h + 120.0, "the code has room");
        assert!(cc.component.global::<ShellState>().get_hotspot_code().size().width > 100);
        assert!(!format!("{status:?}").contains("k7mq"), "the password stays out of logs");
    }

    /// Pictures of the hotspot tile and its list, on a wide and on a narrow screen.
    #[test]
    #[ignore = "writes pictures for a person to look at"]
    fn preview_hotspot() {
        let dir = PathBuf::from(std::env::var("FAVOR_PREVIEW_DIR").expect("FAVOR_PREVIEW_DIR"));
        std::fs::create_dir_all(&dir).unwrap();
        for (dark, width) in [(true, 1280), (false, 1280), (true, 432), (false, 432)] {
            let mut settings = Settings::default();
            settings.appearance.animations = false;
            settings.appearance.dark = dark;
            settings.locale.language = "ru".into();
            settings.panel.quick_tiles = ["wifi", "bluetooth", "hotspot", "dnd"].map(String::from).to_vec();
            let mut cc = ControlCenterLayer::new_software(width, 1000, 1.0, &settings).expect("cc");
            cc.apply_settings(&settings);
            for (name, h) in [("off", hotspot(0, 0)), ("starting", hotspot(1, 0)), ("on", hotspot(2, 2))] {
                cc.apply_system_status(&SystemStatus { hotspot: h, ..status_of_a_laptop() });
                cc.open();
                cc.set_expanded_drawer(HOTSPOT_DRAWER);
                update_timers_and_animations();
                let _ = cc.render_software_if_needed();
                cc.force_redraw();
                let f = cc.render_software_if_needed().expect("frame");
                let mut img = image::RgbaImage::from_raw(f.width, f.height, f.rgba.to_vec()).unwrap();
                let bg = if dark { [40u32, 60, 100] } else { [150, 180, 220] };
                for p in img.pixels_mut() {
                    let a = u32::from(p.0[3]);
                    for c in 0..3 {
                        p.0[c] = (u32::from(p.0[c]) + bg[c] * (255 - a) / 255).min(255) as u8;
                    }
                    p.0[3] = 255;
                }
                img.save(dir.join(format!("hotspot-{name}-{width}-{}.png", if dark { "dark" } else { "light" }))).unwrap();
            }
        }
    }

    fn click_control(cc: &ControlCenterLayer, panel_x: f32, panel_y: f32) {
        let lx = POPOVER_PAD_X + panel_x;
        let ly = POPOVER_PAD_TOP + panel_y;
        cc.on_pointer_motion(lx, ly);
        cc.on_pointer_button(0x110, true);
        cc.on_pointer_button(0x110, false);
        update_timers_and_animations();
    }

    /// Under a finger a tile with a list opens it and its sign switches it, as in Android; with a
    /// mouse the tile switches and only the chevron opens.
    #[test]
    fn a_tile_with_a_list_opens_it_and_its_sign_switches_it_under_a_finger() {
        for touch in [true, false] {
            let mut settings = Settings::default();
            settings.appearance.animations = false;
            settings.desktop.tablet_mode = touch;
            let mut cc = ControlCenterLayer::new_software(1280, 900, 1.0, &settings).expect("cc");
            cc.open();
            let status = SystemStatus { has_wifi: true, wifi_on: true, wifi_ssid: "Home-5G".into(), ..SystemStatus::default() };
            cc.apply_system_status(&status);
            let _ = cc.render_software_if_needed();
            assert_eq!(cc.component.global::<Theme>().get_touch(), touch);
            cc.take_actions();
            let (x, y) = cc.list_button("wifi");
            click_control(&cc, x - 60.0, y);
            let toggled = |cc: &mut ControlCenterLayer| cc.take_actions().iter().any(|a| matches!(a, ControlAction::ToggleWifi));
            assert_eq!((cc.expanded_drawer() == 1, toggled(&mut cc)), (touch, !touch), "the name, touch {touch}");
            cc.set_expanded_drawer(0);
            click_control(&cc, 34.0, y);
            assert_eq!((cc.expanded_drawer(), toggled(&mut cc)), (0, true), "the sign, touch {touch}");
        }
    }

    /// `FlashlightTileUserActionInteractor`: the name lights it and opens the slider, the sign only
    /// switches it; a lamp without levels, and a mouse, just switch.
    #[test]
    fn the_flashlight_has_a_slider_under_a_finger() {
        for (touch, levels) in [(true, true), (true, false), (false, true)] {
            let mut settings = Settings::default();
            settings.appearance.animations = false;
            settings.desktop.tablet_mode = touch;
            settings.panel.quick_tiles = vec!["torch".into(), "wifi".into()];
            let mut cc = ControlCenterLayer::new_software(1280, 900, 1.0, &settings).expect("cc");
            cc.open();
            let mut status = SystemStatus { torch: Some(false), torch_level: levels.then_some((100, 100)), ..SystemStatus::default() };
            cc.apply_system_status(&status);
            let _ = cc.render_software_if_needed();
            cc.take_actions();
            let (x, y) = cc.list_button("torch");
            click_control(&cc, x - 60.0, y);
            assert!(cc.take_actions().iter().any(|a| matches!(a, ControlAction::ToggleTorch)));
            assert_eq!(cc.component.get_torch_open(), touch && levels, "touch {touch}, levels {levels}");
            if !cc.component.get_torch_open() {
                continue;
            }
            status.torch = Some(true);
            cc.apply_system_status(&status);
            let _ = cc.render_software_if_needed();
            let r = cc.panel_rect();
            // Somewhere on the beam, then its lower end: the light goes out.
            let set = |cc: &mut ControlCenterLayer, y: f32| {
                click_control(cc, r.w / 2.0, y);
                cc.take_actions().iter().filter_map(|a| if let ControlAction::SetTorch(l, last) = a { Some((*l, *last)) } else { None }).collect::<Vec<_>>()
            };
            let mid = set(&mut cc, r.h / 2.0);
            assert!(mid.len() == 2 && !mid[0].1 && mid[1].1 && (20..80).contains(&mid[1].0), "{mid:?}");
            assert!(cc.collapse_on_escape() && !cc.component.get_torch_open());
        }
    }

    #[test]
    fn the_right_button_does_what_holding_a_tile_does() {
        let mut settings = Settings::default();
        settings.appearance.animations = false;
        settings.panel.quick_tiles = vec!["record".into(), "dnd".into()];
        let mut cc = ControlCenterLayer::new_software(1280, 900, 1.0, &settings).expect("cc");
        cc.open();
        cc.apply_system_status(&SystemStatus::default());
        let _ = cc.render_software_if_needed();
        cc.take_actions();
        let mut right = |id: &str| {
            let (x, y) = cc.list_button(id);
            cc.on_pointer_motion(POPOVER_PAD_X + x - 60.0, POPOVER_PAD_TOP + y);
            cc.on_pointer_button(0x111, true);
            cc.on_pointer_button(0x111, false);
            cc.take_actions()
        };
        assert_eq!(right("record"), [ControlAction::ChooseRecord]);
        assert_eq!(right("dnd"), [ControlAction::OpenSettingsPage("notifications".into())]);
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
            ..NotifyNote::default()
        }
    }

    #[test]
    fn notices_of_one_app_are_grouped_at_the_newest() {
        let app = |id: u32, name: &str| NotifyNote { app: name.to_string(), ..sample_calendar_note(id) };
        // Newest first: Mail, Chat, Mail, Solo, Chat, "" (no app), "" (no app).
        let notes = vec![app(7, "Mail"), app(6, "Chat"), app(5, "Mail"), app(4, "Solo"), app(3, "Chat"), app(2, ""), app(1, "")];
        let closed = group_notices(&notes, &HashSet::new());
        let ids: Vec<u32> = closed.iter().map(|r| r.note.id).collect();
        assert_eq!(ids, vec![7, 6, 4, 2, 1]);
        assert_eq!((closed[0].stack, closed[0].folded.clone()), (2, vec![5]));
        assert_eq!((closed[1].stack, closed[1].folded.clone()), (2, vec![3]));
        assert_eq!(closed[2].stack, 1);
        assert!(closed[3].stack == 1 && closed[4].stack == 1, "notes without an app stay apart");

        let open = group_notices(&notes, &HashSet::from(["Chat".to_string()]));
        let ids: Vec<u32> = open.iter().map(|r| r.note.id).collect();
        assert_eq!(ids, vec![7, 6, 3, 4, 2, 1]);
        assert!(open[1].expanded && open[1].folded.is_empty());
        assert!(open[2].member && open[2].stack == 0);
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
    fn the_card_held_on_the_locked_screen_opens() {
        let mut settings = Settings::default();
        settings.desktop.tablet_mode = true;
        settings.locale.language = "en".into();
        let mut cal = CalendarLayer::new_software(432, 940, 2.0, &std::env::temp_dir(), &settings).expect("cal");
        cal.apply_settings(&settings);
        let notes: Vec<_> = (1..=3).map(|i| NotifyNote { app: format!("App {i}"), ..sample_calendar_note(i) }).collect();
        cal.set_notices(&notes);
        cal.open();
        cal.open_card_of(2);
        let start = Instant::now();
        while start.elapsed() < Duration::from_millis(900) {
            update_timers_and_animations();
            let _ = cal.render_software_if_needed();
            std::thread::sleep(Duration::from_millis(10));
        }
        // The card has taken it.
        assert_eq!(cal.component.get_guts_wanted(), -1);
        cal.force_redraw();
        let f = cal.render_software_if_needed().expect("a picture");
        if let Some(dir) = std::env::var_os("FAVOR_PREVIEW_DIR") {
            image::RgbaImage::from_raw(f.width, f.height, f.rgba.to_vec()).unwrap().save(PathBuf::from(dir).join("card-from-lock.png")).unwrap();
        }
    }

    /// Touch mode: what makes no sound stands last, under its heading with a button of its own.
    #[test]
    fn notes_without_a_sound_stand_last_in_touch_mode() {
        for touch in [true, false] {
            let mut settings = Settings::default();
            settings.appearance.animations = false;
            settings.desktop.tablet_mode = touch;
            let mut cal = CalendarLayer::new_software(1280, 900, 1.0, &std::env::temp_dir(), &settings).expect("calendar");
            let note = |id: u32, app: &str, urgency: u8| NotifyNote { app: app.into(), urgency, ..sample_calendar_note(id) };
            let notes = [note(5, "Weather", 0), note(4, "Chat", 1), note(3, "Radio", 0), note(2, "Chat", 0), note(1, "Mail", 1)];
            cal.set_notices(&notes);
            cal.open();
            update_timers_and_animations();
            let _ = cal.render_software_if_needed().expect("frame");
            let shown = cal.notice_state.borrow().displayed_ids.clone();
            let heads: Vec<bool> = cal.component.get_notices().iter().map(|n| n.quiet_head).collect();
            if !touch {
                assert_eq!((shown, heads.contains(&true)), (vec![5, 4, 3, 1], false));
                continue;
            }
            assert_eq!((shown, heads), (vec![4, 1, 5, 3], vec![false, false, true, false]));
            cal.component.invoke_clear_quiet();
            assert_eq!(cal.take_actions(), vec![CalendarAction::ClearQuiet(vec![5, 3])]);
            cal.set_notices(&[notes[1].clone(), notes[3].clone(), notes[4].clone()]);
            assert!(cal.component.get_notices().iter().all(|n| !n.quiet_head));
        }
    }

    #[test]
    fn closing_a_group_folds_its_cards_away() {
        let mut settings = Settings::default();
        settings.appearance.animations = true;
        let root = std::env::temp_dir();
        let mut cal =
            CalendarLayer::new_software(1280, 900, 1.0, &root, &settings).expect("calendar");
        // Six notes of one app: one card with the others folded under it.
        let notes: Vec<NotifyNote> = (1..=6)
            .rev()
            .map(|id| NotifyNote { app: "Chat".into(), ..sample_calendar_note(id) })
            .collect();
        cal.set_notices(&notes);
        cal.open();
        update_timers_and_animations();
        let _ = cal.render_software_if_needed().expect("initial frame");
        step_calendar_frames(&mut cal, 64, 16);
        assert_eq!(cal.displayed_notice_count(), 1);
        let h_closed = cal.panel_rect().h;

        // Open the group: the two older cards slide in.
        cal.notice_state.borrow_mut().group_toggle = Some("Chat".into());
        cal.apply_group_toggle();
        step_calendar_frames(&mut cal, 400, 40);
        assert_eq!(cal.displayed_notice_count(), 6);
        let h_open = cal.panel_rect().h;
        assert!(h_open > h_closed + 80.0, "{h_open} vs {h_closed}");

        // Close it: the cards stay while they fold away, and the panel shrinks gradually.
        let closed_at = Instant::now();
        cal.notice_state.borrow_mut().group_toggle = Some("Chat".into());
        cal.apply_group_toggle();
        assert_eq!(cal.displayed_notice_count(), 6, "cards fold away before they leave");
        assert!(cal.has_active_animations());
        {
            let st = cal.notice_state.borrow();
            let folding = (0..st.model.row_count()).filter(|&i| st.model.row_data(i).is_some_and(|n| n.folding)).count();
            assert_eq!(folding, 5, "the five older cards fold into the newest one");
        }
        step_calendar_frames(&mut cal, 120, 40);
        let shown = cal.displayed_notice_count();
        // A busy computer may take longer over these frames than the fold itself does.
        if closed_at.elapsed() < Duration::from_millis(NOTICE_FOLD_DURATION_MS) {
            assert_eq!(shown, 6, "still folding at 120 ms");
        }
        step_calendar_frames(&mut cal, 60, 20);
        assert!(cal.panel_rect().h < h_open - 2.0, "the panel shrinks while the cards fold");
        step_calendar_frames(&mut cal, 400, 40);
        assert_eq!(cal.displayed_notice_count(), 1);
        assert!((cal.panel_rect().h - h_closed).abs() < 2.0, "{} vs {h_closed}", cal.panel_rect().h);
    }

    #[test]
    fn panel_height_moves_one_way_while_a_group_opens_and_closes() {
        let mut settings = Settings::default();
        settings.appearance.animations = true;
        let root = std::env::temp_dir();
        let mut cal =
            CalendarLayer::new_software(1280, 900, 1.0, &root, &settings).expect("calendar");
        // A group of seven above four single cards: more rows than the five in view.
        let mut notes: Vec<NotifyNote> = (11..=17)
            .rev()
            .map(|id| NotifyNote { app: "Chat".into(), ..sample_calendar_note(id) })
            .collect();
        notes.extend((1..=4).rev().map(|id| NotifyNote { app: format!("App {id}"), ..sample_calendar_note(id) }));
        cal.set_notices(&notes);
        cal.open();
        update_timers_and_animations();
        let _ = cal.render_software_if_needed().expect("initial frame");
        step_calendar_frames(&mut cal, 64, 16);
        assert_eq!(cal.displayed_notice_count(), 5);

        for phase in ["open", "close"] {
            let start = cal.panel_rect().h;
            cal.notice_state.borrow_mut().group_toggle = Some("Chat".into());
            cal.apply_group_toggle();
            let mut heights = vec![start];
            for _ in 0..32 {
                step_calendar_frames(&mut cal, 16, 16);
                cal.sync_content_size();
                heights.push(cal.panel_rect().h);
            }
            let end = *heights.last().unwrap();
            let (lo, hi) = (start.min(end), start.max(end));
            // Neither a dip below nor a jump above the two resting heights (the 12 px of cards
            // peeking out under a closed group go first).
            assert!(
                heights.iter().all(|h| *h >= lo - 12.0 && *h <= hi + 2.0),
                "{phase}: {heights:?}"
            );
        }
        assert_eq!(cal.displayed_notice_count(), 5);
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

/// Top-left corner of the layout pill (`w` × `h`) for a text cursor whose centre is at `cx` and
/// which spans `top..bottom`, on a monitor of `out_w` × `out_h`: centred above the cursor, below
/// it when there is no room above, always inside the monitor.
fn layout_pill_origin(cx: f32, top: f32, bottom: f32, w: f32, h: f32, out_w: f32, out_h: f32) -> (f32, f32) {
    const GAP: f32 = 10.0;
    const EDGE: f32 = 8.0;
    let ox = (cx - w * 0.5).clamp(EDGE, (out_w - w - EDGE).max(EDGE));
    let above = top - GAP - h;
    let oy = if above >= EDGE { above } else { bottom + GAP };
    (ox, oy.clamp(EDGE, (out_h - h - EDGE).max(EDGE)))
}

#[cfg(test)]
mod layout_pill_tests {
    use super::layout_pill_origin;

    #[test]
    fn the_pill_sits_above_the_text_cursor_and_stays_on_the_monitor() {
        // In the middle: centred, 10 px above the cursor.
        assert_eq!(layout_pill_origin(960.0, 500.0, 520.0, 114.0, 44.0, 1920.0, 1080.0), (903.0, 446.0));
        // First line of a window at the very top: no room above, so below the cursor.
        assert_eq!(layout_pill_origin(960.0, 20.0, 40.0, 114.0, 44.0, 1920.0, 1080.0).1, 50.0);
        // At the edges it is pushed inside.
        assert_eq!(layout_pill_origin(5.0, 500.0, 520.0, 114.0, 44.0, 1920.0, 1080.0).0, 8.0);
        assert_eq!(layout_pill_origin(1915.0, 500.0, 520.0, 114.0, 44.0, 1920.0, 1080.0).0, 1798.0);
    }
}
