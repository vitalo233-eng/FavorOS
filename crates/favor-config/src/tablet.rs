//! Graphics tablets and pen displays configuration: per-device profiles, custom active area,
//! rotation, relative (mouse) mode, cubic Bézier pressure curve + tip threshold, stylus button
//! remapping, and TabletPad (ExpressKeys / ring / touch-strip) shortcut bindings.

use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;

/// Linux evdev button codes used by mouse actions.
pub const BTN_LEFT: u32 = 0x110;
pub const BTN_RIGHT: u32 = 0x111;
pub const BTN_MIDDLE: u32 = 0x112;
pub const BTN_SIDE: u32 = 0x113;
pub const BTN_EXTRA: u32 = 0x114;

/// Action executed when a stylus button, ExpressKey pad button, ring, or strip is triggered.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum TabletAction {
    /// Default behavior (passthrough to tablet-aware client, or Right/Middle mouse in fallback).
    Default,
    /// Ignore the button completely.
    Disabled,
    /// Emit a pointer button press/release (Linux evdev code: `BTN_LEFT`, `BTN_RIGHT`, etc.).
    MouseButton(u32),
    /// Emit a keyboard key + optional modifiers (Linux evdev codes).
    /// Supports hold-and-release for modifier-only or single-key actions (e.g. `Space`, `Alt`).
    KeyCombo { code: u32, mods: Vec<u32> },
    /// Cycle which output/monitor this tablet is bound to.
    SwitchOutput,
    /// Toggle between absolute pen mapping and relative (mouse/trackpad) mode.
    ToggleRelative,
    /// Cycle the active touch-ring / dial mode (e.g. Zoom → Brush size → Undo/Redo).
    CycleRingMode,
    /// Open the quick action / radial menu under the pen cursor.
    QuickMenu,
}

/// Identity 2D affine calibration matrix `[a, b, tx, c, d, ty]` (`x' = a*x + b*y + tx`, `y' = c*x + d*y + ty`).
pub const IDENTITY_CALIBRATION: [f64; 6] = [1.0, 0.0, 0.0, 0.0, 1.0, 0.0];

/// One selectable mode for a tablet's touch ring / dial (cycled by `cycle_ring_mode`).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct TabletRingMode {
    pub name: String,
    pub cw: String,
    pub ccw: String,
}

/// Default touch-ring modes (Zoom, Brush size, History).
pub fn default_ring_modes() -> Vec<TabletRingMode> {
    vec![
        TabletRingMode {
            name: "Zoom".into(),
            cw: "key:Ctrl+=".into(),
            ccw: "key:Ctrl+-".into(),
        },
        TabletRingMode {
            name: "Brush size".into(),
            cw: "key:]".into(),
            ccw: "key:[".into(),
        },
        TabletRingMode {
            name: "Undo / Redo".into(),
            cw: "key:Ctrl+Shift+Z".into(),
            ccw: "key:Ctrl+Z".into(),
        },
    ]
}

/// The built-in ring modes and quick menu entries in the user's language; a name the user gave
/// stays as it is.
pub fn tablet_label(lang: &str, label: &str) -> String {
    // i18n: table en,ru,uk
    const NAMES: &[(&str, &str, &str)] = &[
        ("Default", "По умолчанию", "Типово"),
        ("Zoom", "Масштаб", "Масштаб"),
        ("Brush size", "Размер кисти", "Розмір пензля"),
        ("Undo / Redo", "Отмена / Повтор", "Скасування / Повтор"),
        ("Undo (Ctrl+Z)", "Отменить (Ctrl+Z)", "Скасувати (Ctrl+Z)"),
        ("Redo (Ctrl+Shift+Z)", "Повторить (Ctrl+Shift+Z)", "Повторити (Ctrl+Shift+Z)"),
        ("Save (Ctrl+S)", "Сохранить (Ctrl+S)", "Зберегти (Ctrl+S)"),
        ("Brush larger (])", "Увеличить кисть (])", "Збільшити пензель (])"),
        ("Brush smaller ([)", "Уменьшить кисть ([)", "Зменшити пензель ([)"),
        ("Switch screen", "Переключить экран", "Перемкнути екран"),
        ("Toggle mouse mode", "Режим мыши", "Режим миші"),
        ("Next dial mode", "Следующий режим кольца", "Наступний режим кільця"),
    ];
    match NAMES.iter().find(|(en, _, _)| *en == label) {
        Some((en, ru, uk)) => crate::i18n::pick_in(lang, ru, en, uk).to_string(),
        None => label.to_string(),
    }
}

/// One entry in the quick action menu triggered under the pen (`quick_menu`).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct TabletQuickItem {
    pub label: String,
    pub action: String,
}

/// Default entries for the pen quick menu.
pub fn default_quick_menu_items() -> Vec<TabletQuickItem> {
    vec![
        TabletQuickItem { label: "Undo (Ctrl+Z)".into(), action: "key:Ctrl+Z".into() },
        TabletQuickItem { label: "Redo (Ctrl+Shift+Z)".into(), action: "key:Ctrl+Shift+Z".into() },
        TabletQuickItem { label: "Save (Ctrl+S)".into(), action: "key:Ctrl+S".into() },
        TabletQuickItem { label: "Brush larger (])".into(), action: "key:]".into() },
        TabletQuickItem { label: "Brush smaller ([)".into(), action: "key:[".into() },
        TabletQuickItem { label: "Switch screen".into(), action: "switch_output".into() },
        TabletQuickItem { label: "Toggle mouse mode".into(), action: "toggle_relative".into() },
        TabletQuickItem { label: "Next dial mode".into(), action: "cycle_ring_mode".into() },
    ]
}

/// Per-application override layered onto a [`TabletProfile`] when a window with a matching
/// `app_id` (case-insensitive substring) is focused.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct TabletAppOverride {
    pub stylus_buttons: BTreeMap<String, String>,
    pub pad_buttons: BTreeMap<String, String>,
    pub pad_ring_cw: Option<String>,
    pub pad_ring_ccw: Option<String>,
    pub smoothing: Option<f64>,
}

/// Normalizes a tablet input device name by stripping trailing sub-device suffixes (`Pen`,
/// `Stylus`, `Pad`, `Touch`, `Finger`, `Consumer Control`, `Keyboard`) so the pen, pad, and
/// touch interfaces of one physical tablet map to the same profile key.
pub fn normalize_tablet_name(raw: &str) -> String {
    let mut name = raw.trim().to_string();
    loop {
        let mut stripped = false;
        for suffix in [
            " Consumer Control",
            " Pen",
            " Stylus",
            " Pad",
            " Touch",
            " Finger",
            " Keyboard",
            " Mouse",
        ] {
            if let Some(base) = name.strip_suffix(suffix) {
                name = base.trim_end().to_string();
                stripped = true;
                break;
            }
        }
        if !stripped {
            break;
        }
    }
    name
}

/// The pen called `name` writes on the screen itself: a built-in one or a pen display. A tablet on
/// the desk does not. The kernel tells it for every input device.
pub fn pen_is_on_screen(name: &str) -> bool {
    const INPUT_PROP_DIRECT: u64 = 1 << 1;
    let read = |p: std::path::PathBuf| std::fs::read_to_string(p).unwrap_or_default();
    let wanted = normalize_tablet_name(name);
    let Ok(dir) = std::fs::read_dir("/sys/class/input") else { return false };
    dir.flatten().map(|e| e.path().join("device")).any(|dev| {
        normalize_tablet_name(&read(dev.join("name"))) == wanted
            && read(dev.join("properties"))
                .split_whitespace()
                .last()
                .and_then(|w| u64::from_str_radix(w, 16).ok())
                .is_some_and(|bits| bits & INPUT_PROP_DIRECT != 0)
    })
}

/// Core settings shared between global `[tablet]` defaults and per-device overrides.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct TabletProfile {
    /// Connector of the screen the tablet's area covers (`HDMI-A-1`); empty: every screen.
    pub output: String,
    /// Keep the screen's proportions: a strip of the tablet is left unused, circles stay round.
    pub keep_aspect: bool,
    /// Turned upside down for the left hand (legacy alias for `rotation = 180`).
    pub left_handed: bool,
    /// Tablet orientation in degrees: 0, 90, 180, or 270.
    pub rotation: u16,
    /// Active sub-area on the physical tablet surface in normalized 0.0..=1.0 coordinates.
    pub area_x: f64,
    pub area_y: f64,
    pub area_w: f64,
    pub area_h: f64,
    /// Relative (mouse/trackpad) movement mode instead of absolute screen mapping.
    pub relative_mode: bool,
    /// Sensitivity multiplier in relative mode (0.2..=4.0, default 1.0).
    pub relative_speed: f64,
    /// Quick sensitivity preset: -2 (very soft) ..= 2 (very firm), 0 linear.
    pub pressure: i32,
    /// Tip activation deadzone in 0.0..=0.4 (pressures below this report 0.0).
    pub pressure_threshold: f64,
    /// Optional cubic Bézier control points `[x1, y1, x2, y2]` in 0.0..=1.0.
    /// When equal to `[0.0, 0.0, 1.0, 1.0]` (default), the `pressure` preset is used.
    pub pressure_curve_points: [f64; 4],
    /// Stylus button actions keyed by `"1"` (lower / BTN_STYLUS), `"2"` (upper / BTN_STYLUS2),
    /// `"3"` (BTN_STYLUS3).
    pub stylus_buttons: BTreeMap<String, String>,
    /// TabletPad ExpressKey actions keyed by 0-based button index (`"0"`, `"1"`, ...).
    pub pad_buttons: BTreeMap<String, String>,
    /// Touch ring / dial clockwise action spec (e.g. `"key:Ctrl+="` or `"key:]"`).
    pub pad_ring_cw: String,
    /// Touch ring / dial counter-clockwise action spec (e.g. `"key:Ctrl+-"` or `"key:["`).
    pub pad_ring_ccw: String,
    /// Touch strip slide-up action spec.
    pub pad_strip_up: String,
    /// Touch strip slide-down action spec.
    pub pad_strip_down: String,
    /// Anti-jitter EMA coordinate smoothing strength in `0.0..=1.0` (`0.0` = raw, no lag).
    pub smoothing: f64,
    /// In the shell and in programs that do not draw the pen acts as a finger (`true`) or as a
    /// mouse (`false`); not set: a pen that writes on the screen itself is a finger.
    pub finger: Option<bool>,
    /// Ignore touch input while the stylus is in proximity (palm rejection).
    pub palm_rejection: bool,
    /// Show a dedicated precision stylus / eraser cursor while the pen is in proximity
    /// (separate from the mouse arrow, unless the drawing app provides its own brush cursor).
    pub stylus_cursor: bool,
    /// 2D affine calibration matrix `[a, b, tx, c, d, ty]` for pen-display parallax correction.
    pub calibration: [f64; 6],
    /// Multi-mode touch ring / dial presets (cycled via `cycle_ring_mode`).
    pub ring_modes: Vec<TabletRingMode>,
    /// Quick menu items opened under the pen cursor via `quick_menu`.
    pub quick_menu_items: Vec<TabletQuickItem>,
    /// Per-application overrides keyed by app_id substring (e.g. `"krita"`, `"blender"`, `"gimp"`).
    pub app_profiles: BTreeMap<String, TabletAppOverride>,
}

impl Default for TabletProfile {
    fn default() -> Self {
        Self {
            output: String::new(),
            keep_aspect: true,
            left_handed: false,
            rotation: 0,
            area_x: 0.0,
            area_y: 0.0,
            area_w: 1.0,
            area_h: 1.0,
            relative_mode: false,
            relative_speed: 1.0,
            pressure: 0,
            pressure_threshold: 0.0,
            pressure_curve_points: [0.0, 0.0, 1.0, 1.0],
            stylus_buttons: BTreeMap::new(),
            pad_buttons: BTreeMap::new(),
            pad_ring_cw: "key:Ctrl+=".to_string(),
            pad_ring_ccw: "key:Ctrl+-".to_string(),
            pad_strip_up: "key:]".to_string(),
            pad_strip_down: "key:[".to_string(),
            smoothing: 0.0,
            finger: None,
            palm_rejection: true,
            stylus_cursor: true,
            calibration: IDENTITY_CALIBRATION,
            ring_modes: default_ring_modes(),
            quick_menu_items: default_quick_menu_items(),
            app_profiles: BTreeMap::new(),
        }
    }
}

/// Top-level `[tablet]` section in `favor.toml`: backward-compatible global defaults plus
/// optional per-device profiles keyed by normalized tablet name (`[tablet.devices."Wacom Intuos S"]`).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct Tablet {
    /// Connector of the screen the tablet's area covers (`HDMI-A-1`); empty: every screen.
    pub output: String,
    /// Keep the screen's proportions: a strip of the tablet is left unused, circles stay round.
    pub keep_aspect: bool,
    /// Turned upside down for the left hand.
    pub left_handed: bool,
    /// How hard to press for a full stroke: -2 (soft) ..= 2 (firm), 0 as the pen reports.
    pub pressure: i32,
    /// Tablet orientation in degrees: 0, 90, 180, or 270.
    pub rotation: u16,
    /// Active sub-area on the physical tablet surface in normalized 0.0..=1.0 coordinates.
    pub area_x: f64,
    pub area_y: f64,
    pub area_w: f64,
    pub area_h: f64,
    /// Relative (mouse/trackpad) movement mode instead of absolute screen mapping.
    pub relative_mode: bool,
    /// Sensitivity multiplier in relative mode (0.2..=4.0, default 1.0).
    pub relative_speed: f64,
    /// Tip activation deadzone in 0.0..=0.4.
    pub pressure_threshold: f64,
    /// Optional cubic Bézier control points `[x1, y1, x2, y2]` in 0.0..=1.0.
    pub pressure_curve_points: [f64; 4],
    /// Stylus button actions keyed by `"1"`, `"2"`, `"3"`.
    pub stylus_buttons: BTreeMap<String, String>,
    /// TabletPad ExpressKey actions keyed by 0-based button index (`"0"`, `"1"`, ...).
    pub pad_buttons: BTreeMap<String, String>,
    /// Touch ring / dial clockwise action spec.
    pub pad_ring_cw: String,
    /// Touch ring / dial counter-clockwise action spec.
    pub pad_ring_ccw: String,
    /// Touch strip slide-up action spec.
    pub pad_strip_up: String,
    /// Touch strip slide-down action spec.
    pub pad_strip_down: String,
    /// Anti-jitter EMA coordinate smoothing strength in `0.0..=1.0`.
    pub smoothing: f64,
    /// In the shell and in programs that do not draw the pen acts as a finger (`true`) or as a
    /// mouse (`false`); not set: a pen that writes on the screen itself is a finger.
    pub finger: Option<bool>,
    /// Ignore touch input while the stylus is in proximity (palm rejection).
    pub palm_rejection: bool,
    /// Show a dedicated precision stylus / eraser cursor while the pen is in proximity
    /// (separate from the mouse arrow, unless the drawing app provides its own brush cursor).
    pub stylus_cursor: bool,
    /// 2D affine calibration matrix `[a, b, tx, c, d, ty]` for pen-display parallax correction.
    pub calibration: [f64; 6],
    /// Multi-mode touch ring / dial presets.
    pub ring_modes: Vec<TabletRingMode>,
    /// Quick menu items opened under the pen cursor.
    pub quick_menu_items: Vec<TabletQuickItem>,
    /// Per-application overrides keyed by app_id substring.
    pub app_profiles: BTreeMap<String, TabletAppOverride>,
    /// Per-device profiles keyed by [`normalize_tablet_name`].
    pub devices: BTreeMap<String, TabletProfile>,
}

impl Default for Tablet {
    fn default() -> Self {
        let p = TabletProfile::default();
        Self {
            output: p.output,
            keep_aspect: p.keep_aspect,
            left_handed: p.left_handed,
            pressure: p.pressure,
            rotation: p.rotation,
            area_x: p.area_x,
            area_y: p.area_y,
            area_w: p.area_w,
            area_h: p.area_h,
            relative_mode: p.relative_mode,
            relative_speed: p.relative_speed,
            pressure_threshold: p.pressure_threshold,
            pressure_curve_points: p.pressure_curve_points,
            stylus_buttons: p.stylus_buttons,
            pad_buttons: p.pad_buttons,
            pad_ring_cw: p.pad_ring_cw,
            pad_ring_ccw: p.pad_ring_ccw,
            pad_strip_up: p.pad_strip_up,
            pad_strip_down: p.pad_strip_down,
            smoothing: p.smoothing,
            finger: p.finger,
            palm_rejection: p.palm_rejection,
            stylus_cursor: p.stylus_cursor,
            calibration: p.calibration,
            ring_modes: p.ring_modes,
            quick_menu_items: p.quick_menu_items,
            app_profiles: p.app_profiles,
            devices: BTreeMap::new(),
        }
    }
}

impl Tablet {
    /// Returns the global fields packaged as a [`TabletProfile`].
    pub fn as_profile(&self) -> TabletProfile {
        TabletProfile {
            output: self.output.clone(),
            keep_aspect: self.keep_aspect,
            left_handed: self.left_handed,
            rotation: self.rotation,
            area_x: self.area_x,
            area_y: self.area_y,
            area_w: self.area_w,
            area_h: self.area_h,
            relative_mode: self.relative_mode,
            relative_speed: self.relative_speed,
            pressure: self.pressure,
            pressure_threshold: self.pressure_threshold,
            pressure_curve_points: self.pressure_curve_points,
            stylus_buttons: self.stylus_buttons.clone(),
            pad_buttons: self.pad_buttons.clone(),
            pad_ring_cw: self.pad_ring_cw.clone(),
            pad_ring_ccw: self.pad_ring_ccw.clone(),
            pad_strip_up: self.pad_strip_up.clone(),
            pad_strip_down: self.pad_strip_down.clone(),
            smoothing: self.smoothing,
            finger: self.finger,
            palm_rejection: self.palm_rejection,
            stylus_cursor: self.stylus_cursor,
            calibration: self.calibration,
            ring_modes: self.ring_modes.clone(),
            quick_menu_items: self.quick_menu_items.clone(),
            app_profiles: self.app_profiles.clone(),
        }
    }

    /// Replaces the global default fields from a [`TabletProfile`].
    pub fn apply_global_profile(&mut self, p: &TabletProfile) {
        self.output = p.output.clone();
        self.keep_aspect = p.keep_aspect;
        self.left_handed = p.left_handed;
        self.rotation = p.rotation;
        self.area_x = p.area_x;
        self.area_y = p.area_y;
        self.area_w = p.area_w;
        self.area_h = p.area_h;
        self.relative_mode = p.relative_mode;
        self.relative_speed = p.relative_speed;
        self.pressure = p.pressure;
        self.pressure_threshold = p.pressure_threshold;
        self.pressure_curve_points = p.pressure_curve_points;
        self.stylus_buttons = p.stylus_buttons.clone();
        self.pad_buttons = p.pad_buttons.clone();
        self.pad_ring_cw = p.pad_ring_cw.clone();
        self.pad_ring_ccw = p.pad_ring_ccw.clone();
        self.pad_strip_up = p.pad_strip_up.clone();
        self.pad_strip_down = p.pad_strip_down.clone();
        self.smoothing = p.smoothing;
        self.finger = p.finger;
        self.palm_rejection = p.palm_rejection;
        self.stylus_cursor = p.stylus_cursor;
        self.calibration = p.calibration;
        self.ring_modes = p.ring_modes.clone();
        self.quick_menu_items = p.quick_menu_items.clone();
        self.app_profiles = p.app_profiles.clone();
    }

    /// Returns the effective profile for `device_name` (normalized device override if present,
    /// otherwise global defaults).
    pub fn profile_for(&self, device_name: Option<&str>) -> TabletProfile {
        if let Some(raw) = device_name {
            let key = normalize_tablet_name(raw);
            if let Some(dev) = self.devices.get(&key) {
                return dev.clone();
            }
        }
        self.as_profile()
    }

    /// Mutable access to a device's profile (creating it seeded from global defaults if absent).
    pub fn profile_mut_for(&mut self, device_name: &str) -> &mut TabletProfile {
        let key = normalize_tablet_name(device_name);
        if !self.devices.contains_key(&key) {
            let seed = self.as_profile();
            self.devices.insert(key.clone(), seed);
        }
        self.devices.get_mut(&key).unwrap()
    }

    /// Backward-compatible pressure curve helper on the global profile.
    pub fn pressure_curve(&self, p: f64) -> f64 {
        self.as_profile().pressure_curve(p)
    }

    /// Backward-compatible coordinate mapping helper on the global profile.
    pub fn map(&self, x: f64, y: f64, tablet_aspect: Option<f64>, area_aspect: f64) -> (f64, f64) {
        self.as_profile().map(x, y, tablet_aspect, area_aspect)
    }

    /// Serializes the entire `[tablet]` configuration (global defaults + all per-device and
    /// per-app profiles) into a portable human-readable TOML document.
    pub fn to_toml_string(&self) -> Result<String, String> {
        toml::to_string_pretty(self).map_err(|e| e.to_string())
    }

    /// Deserializes a portable tablet profile backup from TOML (accepts either a standalone
    /// tablet backup file or a full `favor.toml` containing a `[tablet]` section), sanitizing
    /// all numeric fields against NaN/Inf/out-of-range values.
    pub fn from_toml_str(text: &str) -> Result<Self, String> {
        let mut parsed = if let Ok(val) = text.parse::<toml::Value>() {
            if let Some(sub) = val.get("tablet") {
                sub.clone()
                    .try_into::<Self>()
                    .map_err(|e| e.to_string())?
            } else {
                toml::from_str::<Self>(text).map_err(|e| e.to_string())?
            }
        } else {
            toml::from_str::<Self>(text).map_err(|e| e.to_string())?
        };
        parsed.sanitize();
        Ok(parsed)
    }

    /// Clamps and sanitizes global and per-device tablet settings against NaN/Inf/out-of-range values.
    pub fn sanitize(&mut self) {
        let mut global = self.as_profile();
        global.sanitize();
        self.apply_global_profile(&global);
        for prof in self.devices.values_mut() {
            prof.sanitize();
        }
    }
}

impl TabletProfile {
    /// Clamps and sanitizes all numeric fields against NaN, Infinity, or out-of-range values.
    pub fn sanitize(&mut self) {
        let clean = |v: f64, lo: f64, hi: f64, fallback: f64| -> f64 {
            if v.is_finite() { v.clamp(lo, hi) } else { fallback }
        };
        self.rotation = ((self.rotation + 45) / 90 % 4) * 90;
        self.area_w = clean(self.area_w, 0.05, 1.0, 1.0);
        self.area_h = clean(self.area_h, 0.05, 1.0, 1.0);
        self.area_x = clean(self.area_x, 0.0, 1.0 - self.area_w, 0.0);
        self.area_y = clean(self.area_y, 0.0, 1.0 - self.area_h, 0.0);
        self.relative_speed = clean(self.relative_speed, 0.2, 4.0, 1.0);
        self.pressure = self.pressure.clamp(-2, 2);
        self.pressure_threshold = clean(self.pressure_threshold, 0.0, 0.4, 0.0);
        for c in &mut self.pressure_curve_points {
            *c = clean(*c, 0.0, 1.0, 0.0);
        }
        self.smoothing = clean(self.smoothing, 0.0, 1.0, 0.0);
        if !self.calibration.iter().all(|v| v.is_finite() && v.abs() < 10.0) {
            self.calibration = IDENTITY_CALIBRATION;
        }
        for ov in self.app_profiles.values_mut() {
            if let Some(ref mut sm) = ov.smoothing {
                *sm = clean(*sm, 0.0, 1.0, 0.0);
            }
        }
    }
}

impl TabletProfile {
    /// Effective rotation in quarter-turns clockwise (0, 1, 2, or 3).
    pub fn rotation_quarters(&self) -> u8 {
        let deg = if self.rotation == 0 && self.left_handed {
            180
        } else {
            self.rotation
        };
        match ((deg + 45) / 90) % 4 {
            1 => 1,
            2 => 2,
            3 => 3,
            _ => 0,
        }
    }

    /// Clamped active area `(x, y, w, h)` in `0.0..=1.0`, guaranteed non-degenerate (`w, h >= 0.05`).
    pub fn clamped_area(&self) -> (f64, f64, f64, f64) {
        if ![self.area_x, self.area_y, self.area_w, self.area_h].iter().all(|v| v.is_finite()) {
            return (0.0, 0.0, 1.0, 1.0);
        }
        let w = self.area_w.clamp(0.05, 1.0);
        let h = self.area_h.clamp(0.05, 1.0);
        let x = self.area_x.clamp(0.0, 1.0 - w);
        let y = self.area_y.clamp(0.0, 1.0 - h);
        (x, y, w, h)
    }

    /// True when custom cubic Bézier control points are active instead of the `-2..=2` preset.
    pub fn uses_custom_curve(&self) -> bool {
        let [x1, y1, x2, y2] = self.pressure_curve_points;
        (x1 - 0.0).abs() > 1e-4
            || (y1 - 0.0).abs() > 1e-4
            || (x2 - 1.0).abs() > 1e-4
            || (y2 - 1.0).abs() > 1e-4
    }

    /// Maps raw pressure `0.0..=1.0` through tip threshold and either the custom cubic Bézier
    /// curve or the `-2..=2` gamma feel preset.
    pub fn pressure_curve(&self, p: f64) -> f64 {
        let p = p.clamp(0.0, 1.0);
        let thresh = self.pressure_threshold.clamp(0.0, 0.4);
        if p <= thresh {
            return 0.0;
        }
        let norm = if thresh > 0.0 {
            ((p - thresh) / (1.0 - thresh)).clamp(0.0, 1.0)
        } else {
            p
        };
        if self.uses_custom_curve() {
            let [x1, y1, x2, y2] = self.pressure_curve_points;
            eval_cubic_bezier(
                norm,
                x1.clamp(0.0, 1.0),
                y1.clamp(0.0, 1.0),
                x2.clamp(0.0, 1.0),
                y2.clamp(0.0, 1.0),
            )
        } else {
            let gamma = 2f64.powf(self.pressure.clamp(-2, 2) as f64 * 0.5);
            norm.powf(gamma)
        }
    }

    /// Maps normalized physical tablet coordinates `(x, y)` in `0.0..=1.0` to normalized target
    /// display coordinates `(0.0..=1.0, 0.0..=1.0)`, applying active area, user rotation,
    /// aspect-ratio preservation, and target output rotation (`output_transform_quarters`: 0..=3).
    pub fn map_with_transform(
        &self,
        x: f64,
        y: f64,
        tablet_aspect: Option<f64>,
        area_aspect: f64,
        output_transform_quarters: u8,
    ) -> (f64, f64) {
        // 0. Apply 4-point affine pen-display parallax calibration if non-identity.
        let (cx, cy) = self.apply_calibration(x.clamp(0.0, 1.0), y.clamp(0.0, 1.0));

        // 1. Apply user tablet rotation (0 / 90 / 180 / 270) in physical tablet space.
        let user_q = self.rotation_quarters();
        let (mut nx, mut ny) = rotate_unit(cx, cy, user_q);
        let mut eff_aspect = tablet_aspect.map(|a| if user_q % 2 == 1 { 1.0 / a } else { a });

        // 2. Map through the user-selected custom active sub-area on the tablet surface.
        let (ax, ay, aw, ah) = self.clamped_area();
        nx = ((nx - ax) / aw).clamp(0.0, 1.0);
        ny = ((ny - ay) / ah).clamp(0.0, 1.0);
        eff_aspect = eff_aspect.map(|a| a * (aw / ah));

        // 3. Apply display orientation transform (e.g. vertical monitor rotated 90°/270°).
        let out_q = output_transform_quarters % 4;
        if out_q != 0 {
            let (rx, ry) = rotate_unit(nx, ny, out_q);
            nx = rx;
            ny = ry;
            eff_aspect = eff_aspect.map(|a| if out_q % 2 == 1 { 1.0 / a } else { a });
        }

        // 4. Preserve screen proportions inside the active area so circles stay round.
        if let (true, Some(t)) = (self.keep_aspect, eff_aspect) {
            if t > 0.0 && area_aspect > 0.0 {
                if t > area_aspect {
                    let used = area_aspect / t;
                    nx = (nx - (1.0 - used) / 2.0) / used;
                } else {
                    let used = t / area_aspect;
                    ny = (ny - (1.0 - used) / 2.0) / used;
                }
            }
        }
        (nx.clamp(0.0, 1.0), ny.clamp(0.0, 1.0))
    }

    /// Maps normalized physical tablet coordinates onto an unrotated target area.
    pub fn map(&self, x: f64, y: f64, tablet_aspect: Option<f64>, area_aspect: f64) -> (f64, f64) {
        self.map_with_transform(x, y, tablet_aspect, area_aspect, 0)
    }

    /// The place on the tablet, in `0.0..=1.0` before calibration, that [`Self::map`] puts at
    /// `(x, y)` of the target area.
    pub fn unmap(&self, x: f64, y: f64, tablet_aspect: Option<f64>, area_aspect: f64) -> (f64, f64) {
        let user_q = self.rotation_quarters();
        let (ax, ay, aw, ah) = self.clamped_area();
        let aspect = tablet_aspect.map(|a| if user_q % 2 == 1 { 1.0 / a } else { a } * (aw / ah));
        let (mut nx, mut ny) = (x, y);
        if let (true, Some(t)) = (self.keep_aspect, aspect) {
            if t > 0.0 && area_aspect > 0.0 {
                if t > area_aspect {
                    let used = area_aspect / t;
                    nx = nx * used + (1.0 - used) / 2.0;
                } else {
                    let used = t / area_aspect;
                    ny = ny * used + (1.0 - used) / 2.0;
                }
            }
        }
        rotate_unit(ax + nx * aw, ay + ny * ah, (4 - user_q) % 4)
    }

    /// Rotates pen tilt `(tx, ty)` to match user tablet rotation + output transform.
    pub fn rotate_tilt(&self, tx: f64, ty: f64, output_transform_quarters: u8) -> (f64, f64) {
        let total = (self.rotation_quarters() + (output_transform_quarters % 4)) % 4;
        match total {
            1 => (-ty, tx),
            2 => (-tx, -ty),
            3 => (ty, -tx),
            _ => (tx, ty),
        }
    }

    /// Looks up the configured action for a stylus button (`1`, `2`, or `3`).
    pub fn stylus_button_action(&self, index: u32) -> TabletAction {
        self.stylus_buttons
            .get(&index.to_string())
            .map(|s| parse_tablet_action(s))
            .unwrap_or(TabletAction::Default)
    }

    /// Looks up the configured action for a 0-based TabletPad ExpressKey button.
    pub fn pad_button_action(&self, button: u32) -> TabletAction {
        self.pad_buttons
            .get(&button.to_string())
            .map(|s| parse_tablet_action(s))
            .unwrap_or(TabletAction::Default)
    }

    /// Action for touch ring / dial clockwise step.
    pub fn ring_cw_action(&self) -> TabletAction {
        parse_tablet_action(&self.pad_ring_cw)
    }

    /// Action for touch ring / dial counter-clockwise step.
    pub fn ring_ccw_action(&self) -> TabletAction {
        parse_tablet_action(&self.pad_ring_ccw)
    }

    /// Action for touch strip up step.
    pub fn strip_up_action(&self) -> TabletAction {
        parse_tablet_action(&self.pad_strip_up)
    }

    /// Touch strip down step.
    pub fn strip_down_action(&self) -> TabletAction {
        parse_tablet_action(&self.pad_strip_down)
    }

    /// True if a non-identity 4-point parallax calibration matrix is active.
    pub fn is_calibrated(&self) -> bool {
        self.calibration
            .iter()
            .zip(IDENTITY_CALIBRATION.iter())
            .any(|(a, b)| (a - b).abs() > 1e-4)
    }

    /// Applies the 2D affine calibration matrix to raw normalized `(x, y)` coordinates.
    pub fn apply_calibration(&self, x: f64, y: f64) -> (f64, f64) {
        if !self.is_calibrated() {
            return (x, y);
        }
        let [a, b, tx, c, d, ty] = self.calibration;
        let nx = (a * x + b * y + tx).clamp(0.0, 1.0);
        let ny = (c * x + d * y + ty).clamp(0.0, 1.0);
        (nx, ny)
    }

    /// The program has pen settings of its own: it draws, and the pen stays a pen there.
    pub fn knows_app(&self, app_id: &str) -> bool {
        let app = app_id.trim().to_ascii_lowercase();
        self.app_profiles.keys().map(|k| k.trim().to_ascii_lowercase()).any(|k| !k.is_empty() && app.contains(&k))
    }

    /// Layers a matching per-application override (case-insensitive substring match against
    /// `focused_app_id`, preferring the longest matching key) onto a clone of this profile.
    pub fn resolve_for_app(&self, focused_app_id: Option<&str>) -> Self {
        let Some(app) = focused_app_id.map(|s| s.trim().to_ascii_lowercase()).filter(|s| !s.is_empty()) else {
            return self.clone();
        };
        let best = self
            .app_profiles
            .iter()
            .filter(|(k, _)| {
                let pat = k.trim().to_ascii_lowercase();
                !pat.is_empty() && app.contains(&pat)
            })
            .max_by_key(|(k, _)| k.len());
        let Some((_, ov)) = best else {
            return self.clone();
        };
        let mut out = self.clone();
        for (k, v) in &ov.stylus_buttons {
            out.stylus_buttons.insert(k.clone(), v.clone());
        }
        for (k, v) in &ov.pad_buttons {
            out.pad_buttons.insert(k.clone(), v.clone());
        }
        if let Some(ref cw) = ov.pad_ring_cw {
            out.pad_ring_cw = cw.clone();
        }
        if let Some(ref ccw) = ov.pad_ring_ccw {
            out.pad_ring_ccw = ccw.clone();
        }
        if let Some(sm) = ov.smoothing {
            out.smoothing = sm.clamp(0.0, 1.0);
        }
        out
    }

    /// The modes of the touch ring in the order its button goes through them: the ring's own
    /// clockwise / counter-clockwise settings first, then the presets that do something else.
    pub fn ring_cycle(&self) -> Vec<TabletRingMode> {
        let own = |m: &&TabletRingMode| m.cw == self.pad_ring_cw && m.ccw == self.pad_ring_ccw;
        let name = self.ring_modes.iter().find(own).map_or("Default", |m| m.name.as_str());
        let mut modes = vec![TabletRingMode {
            name: name.to_string(),
            cw: self.pad_ring_cw.clone(),
            ccw: self.pad_ring_ccw.clone(),
        }];
        modes.extend(self.ring_modes.iter().filter(|m| !own(m)).cloned());
        modes
    }

    /// Name and actions of the ring mode number `mode_idx` (see [`Self::ring_cycle`]).
    pub fn ring_mode_actions(&self, mode_idx: usize) -> (String, TabletAction, TabletAction) {
        let mut modes = self.ring_cycle();
        let m = modes.swap_remove(mode_idx % modes.len());
        (m.name, parse_tablet_action(&m.cw), parse_tablet_action(&m.ccw))
    }

    /// The pen's place on the tablet as the user holds it (the active area is set in these terms).
    pub fn oriented(&self, x: f64, y: f64) -> (f64, f64) {
        rotate_unit(x.clamp(0.0, 1.0), y.clamp(0.0, 1.0), self.rotation_quarters())
    }
}

/// Computes a least-squares 2D affine calibration matrix `[a, b, tx, c, d, ty]` mapping 4
/// measured raw tablet touches `(mx_i, my_i)` to 4 known target screen coordinates `(tx_i, ty_i)`.
/// Returns `None` if the measured points are collinear / degenerate.
pub fn compute_calibration_from_4_points(
    measured: [(f64, f64); 4],
    targets: [(f64, f64); 4],
) -> Option<[f64; 6]> {
    // Normal equations: (A^T A) * p = A^T * y where row_i = [mx_i, my_i, 1.0]
    let mut ata = [[0.0f64; 3]; 3];
    let mut atx = [0.0f64; 3];
    let mut aty = [0.0f64; 3];
    for i in 0..4 {
        let r = [measured[i].0, measured[i].1, 1.0];
        for j in 0..3 {
            for k in 0..3 {
                ata[j][k] += r[j] * r[k];
            }
            atx[j] += r[j] * targets[i].0;
            aty[j] += r[j] * targets[i].1;
        }
    }
    let px = solve_3x3(ata, atx)?;
    let py = solve_3x3(ata, aty)?;
    let out = [px[0], px[1], px[2], py[0], py[1], py[2]];
    if out.iter().all(|v| v.is_finite() && v.abs() < 10.0) {
        Some(out)
    } else {
        None
    }
}

fn solve_3x3(mut m: [[f64; 3]; 3], mut rhs: [f64; 3]) -> Option<[f64; 3]> {
    for col in 0..3 {
        let mut pivot = col;
        for row in (col + 1)..3 {
            if m[row][col].abs() > m[pivot][col].abs() {
                pivot = row;
            }
        }
        if m[pivot][col].abs() < 1e-9 {
            return None;
        }
        m.swap(col, pivot);
        rhs.swap(col, pivot);
        let div = m[col][col];
        for item in m[col].iter_mut().skip(col) {
            *item /= div;
        }
        rhs[col] /= div;
        for row in 0..3 {
            if row == col {
                continue;
            }
            let f = m[row][col];
            for k in col..3 {
                m[row][k] -= f * m[col][k];
            }
            rhs[row] -= f * rhs[col];
        }
    }
    Some(rhs)
}

fn rotate_unit(x: f64, y: f64, quarters_cw: u8) -> (f64, f64) {
    match quarters_cw % 4 {
        1 => (1.0 - y, x),
        2 => (1.0 - x, 1.0 - y),
        3 => (y, 1.0 - x),
        _ => (x, y),
    }
}

/// Evaluates `y(x)` for a monotonic cubic Bézier curve from `(0, 0)` to `(1, 1)` with control
/// points `(x1, y1)` and `(x2, y2)` via Newton-Raphson + bisection fallback.
fn eval_cubic_bezier(x: f64, x1: f64, y1: f64, x2: f64, y2: f64) -> f64 {
    if x <= 0.0 {
        return 0.0;
    }
    if x >= 1.0 {
        return 1.0;
    }
    let bez = |t: f64, p1: f64, p2: f64| -> f64 {
        let u = 1.0 - t;
        3.0 * u * u * t * p1 + 3.0 * u * t * t * p2 + t * t * t
    };
    let mut lo = 0.0f64;
    let mut hi = 1.0f64;
    let mut t = x;
    for _ in 0..16 {
        let bx = bez(t, x1, x2);
        if (bx - x).abs() < 1e-6 {
            break;
        }
        if bx < x {
            lo = t;
        } else {
            hi = t;
        }
        t = 0.5 * (lo + hi);
    }
    bez(t, y1, y2).clamp(0.0, 1.0)
}

/// Parses an action string stored in `favor.toml` into a [`TabletAction`].
///
/// Supported formats:
/// - `""` / `"default"` -> [`TabletAction::Default`]
/// - `"disabled"` / `"none"` -> [`TabletAction::Disabled`]
/// - `"mouse:left"` | `"mouse:right"` | `"mouse:middle"` | `"mouse:back"` | `"mouse:forward"`
/// - `"key:Ctrl+Z"`, `"key:Ctrl+Shift+Z"`, `"key:Space"`, `"key:["`, `"key:]"`, `"key:Alt"`, etc.
/// - `"switch_output"` -> [`TabletAction::SwitchOutput`]
/// - `"toggle_relative"` -> [`TabletAction::ToggleRelative`]
pub fn parse_tablet_action(raw: &str) -> TabletAction {
    let s = raw.trim();
    if s.is_empty() || s.eq_ignore_ascii_case("default") {
        return TabletAction::Default;
    }
    if s.eq_ignore_ascii_case("disabled") || s.eq_ignore_ascii_case("none") {
        return TabletAction::Disabled;
    }
    if s.eq_ignore_ascii_case("switch_output") || s.eq_ignore_ascii_case("switch-output") {
        return TabletAction::SwitchOutput;
    }
    if s.eq_ignore_ascii_case("toggle_relative") || s.eq_ignore_ascii_case("toggle-relative") {
        return TabletAction::ToggleRelative;
    }
    if s.eq_ignore_ascii_case("cycle_ring_mode") || s.eq_ignore_ascii_case("cycle-ring-mode") {
        return TabletAction::CycleRingMode;
    }
    if s.eq_ignore_ascii_case("quick_menu")
        || s.eq_ignore_ascii_case("quick-menu")
        || s.eq_ignore_ascii_case("radial_menu")
        || s.eq_ignore_ascii_case("radial-menu")
    {
        return TabletAction::QuickMenu;
    }
    if let Some(btn) = s.strip_prefix("mouse:").or_else(|| s.strip_prefix("MOUSE:")) {
        return match btn.trim().to_ascii_lowercase().as_str() {
            "left" | "1" => TabletAction::MouseButton(BTN_LEFT),
            "right" | "2" => TabletAction::MouseButton(BTN_RIGHT),
            "middle" | "3" => TabletAction::MouseButton(BTN_MIDDLE),
            "back" | "side" | "4" => TabletAction::MouseButton(BTN_SIDE),
            "forward" | "extra" | "5" => TabletAction::MouseButton(BTN_EXTRA),
            _ => TabletAction::Default,
        };
    }
    let combo = s
        .strip_prefix("key:")
        .or_else(|| s.strip_prefix("KEY:"))
        .unwrap_or(s);
    if let Some((code, mods)) = parse_key_combo_evdev(combo) {
        return TabletAction::KeyCombo { code, mods };
    }
    TabletAction::Default
}

/// Parses a human-readable key combination (`"Ctrl+Z"`, `"Ctrl+Shift+Z"`, `"Space"`, `"["`,
/// `"Ctrl+="`, `"Alt"`) into `(evdev_key_code, modifier_evdev_codes)`.
pub fn parse_key_combo_evdev(combo: &str) -> Option<(u32, Vec<u32>)> {
    let trimmed = combo.trim();
    if trimmed.is_empty() {
        return None;
    }
    // Split on `+`, while preserving a literal trailing `+` (e.g. `Ctrl++` or `+`).
    let mut tokens: Vec<&str> = Vec::new();
    let mut rest = trimmed;
    while !rest.is_empty() {
        if rest == "+" {
            tokens.push("+");
            break;
        }
        if let Some(idx) = rest.find('+') {
            if idx == 0 {
                tokens.push("+");
                rest = &rest[1..];
            } else {
                tokens.push(rest[..idx].trim());
                rest = rest[idx + 1..].trim_start();
            }
        } else {
            tokens.push(rest.trim());
            break;
        }
    }
    if tokens.is_empty() {
        return None;
    }
    let mut mods = Vec::new();
    for &tok in &tokens[..tokens.len() - 1] {
        let m = modifier_evdev(tok)?;
        if !mods.contains(&m) {
            mods.push(m);
        }
    }
    let last = tokens[tokens.len() - 1];
    let code = key_name_to_evdev(last).or_else(|| modifier_evdev(last))?;
    Some((code, mods))
}

fn modifier_evdev(name: &str) -> Option<u32> {
    match name.trim().to_ascii_lowercase().as_str() {
        "ctrl" | "control" | "lctrl" => Some(29),       // KEY_LEFTCTRL
        "shift" | "lshift" => Some(42),                 // KEY_LEFTSHIFT
        "alt" | "lalt" => Some(56),                     // KEY_LEFTALT
        "super" | "meta" | "win" | "lsuper" => Some(125), // KEY_LEFTMETA
        "altgr" | "ralt" => Some(100),                  // KEY_RIGHTALT
        _ => None,
    }
}

fn key_name_to_evdev(name: &str) -> Option<u32> {
    match name.trim().to_ascii_lowercase().as_str() {
        "esc" | "escape" => Some(1),
        "1" => Some(2),
        "2" => Some(3),
        "3" => Some(4),
        "4" => Some(5),
        "5" => Some(6),
        "6" => Some(7),
        "7" => Some(8),
        "8" => Some(9),
        "9" => Some(10),
        "0" => Some(11),
        "-" | "minus" => Some(12),
        "=" | "+" | "equal" | "plus" => Some(13),
        "backspace" | "bs" => Some(14),
        "tab" => Some(15),
        "q" => Some(16),
        "w" => Some(17),
        "e" => Some(18),
        "r" => Some(19),
        "t" => Some(20),
        "y" => Some(21),
        "u" => Some(22),
        "i" => Some(23),
        "o" => Some(24),
        "p" => Some(25),
        "[" | "leftbrace" => Some(26),
        "]" | "rightbrace" => Some(27),
        "enter" | "return" => Some(28),
        "a" => Some(30),
        "s" => Some(31),
        "d" => Some(32),
        "f" => Some(33),
        "g" => Some(34),
        "h" => Some(35),
        "j" => Some(36),
        "k" => Some(37),
        "l" => Some(38),
        ";" | "semicolon" => Some(39),
        "'" | "apostrophe" => Some(40),
        "`" | "grave" => Some(41),
        "\\" | "backslash" => Some(43),
        "z" => Some(44),
        "x" => Some(45),
        "c" => Some(46),
        "v" => Some(47),
        "b" => Some(48),
        "n" => Some(49),
        "m" => Some(50),
        "," | "comma" => Some(51),
        "." | "dot" | "period" => Some(52),
        "/" | "slash" => Some(53),
        "space" => Some(57),
        "f1" => Some(59),
        "f2" => Some(60),
        "f3" => Some(61),
        "f4" => Some(62),
        "f5" => Some(63),
        "f6" => Some(64),
        "f7" => Some(65),
        "f8" => Some(66),
        "f9" => Some(67),
        "f10" => Some(68),
        "f11" => Some(87),
        "f12" => Some(88),
        "home" => Some(102),
        "up" => Some(103),
        "pageup" | "pgup" => Some(104),
        "left" => Some(105),
        "right" => Some(106),
        "end" => Some(107),
        "down" => Some(108),
        "pagedown" | "pgdn" => Some(109),
        "insert" | "ins" => Some(110),
        "delete" | "del" => Some(111),
        _ => None,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn normalize_strips_pen_pad_touch_suffixes() {
        assert_eq!(normalize_tablet_name("Wacom Intuos S Pen"), "Wacom Intuos S");
        assert_eq!(normalize_tablet_name("Wacom Intuos S Pad"), "Wacom Intuos S");
        assert_eq!(normalize_tablet_name("UGTABLET 21.5 inch PenDisplay Stylus"), "UGTABLET 21.5 inch PenDisplay");
        assert_eq!(normalize_tablet_name("XP-PEN Artist 15.6 Pro Consumer Control"), "XP-PEN Artist 15.6 Pro");
    }

    #[test]
    fn custom_area_and_rotations_and_output_transform() {
        let mut p = TabletProfile::default();
        p.keep_aspect = false;
        p.area_x = 0.25;
        p.area_y = 0.25;
        p.area_w = 0.5;
        p.area_h = 0.5;
        // Center of the sub-area maps to center of screen; edges clamp cleanly.
        assert_eq!(p.map(0.5, 0.5, None, 1.0), (0.5, 0.5));
        assert_eq!(p.map(0.25, 0.25, None, 1.0), (0.0, 0.0));
        assert_eq!(p.map(0.75, 0.75, None, 1.0), (1.0, 1.0));
        assert_eq!(p.map(0.1, 0.9, None, 1.0), (0.0, 1.0));

        // 90° clockwise user rotation
        let mut r = TabletProfile::default();
        r.keep_aspect = false;
        r.rotation = 90;
        let (x, y) = r.map(0.0, 0.0, None, 1.0);
        assert!((x - 1.0).abs() < 1e-9 && y.abs() < 1e-9);

        // Output rotated 270° (vertical monitor)
        let mut v = TabletProfile::default();
        v.keep_aspect = false;
        let (vx, vy) = v.map_with_transform(0.0, 0.0, None, 1.0, 3);
        assert!(vx.abs() < 1e-9 && (vy - 1.0).abs() < 1e-9);
        assert_eq!(v.rotate_tilt(10.0, 0.0, 3), (0.0, -10.0));
    }

    #[test]
    fn pressure_threshold_and_bezier_curve() {
        let mut p = TabletProfile::default();
        p.pressure_threshold = 0.2;
        assert_eq!(p.pressure_curve(0.0), 0.0);
        assert_eq!(p.pressure_curve(0.2), 0.0);
        assert!((p.pressure_curve(0.6) - 0.5).abs() < 1e-6);
        assert!((p.pressure_curve(1.0) - 1.0).abs() < 1e-6);

        // Soft custom cubic Bézier pushes mid-pressure above linear 0.5
        p.pressure_threshold = 0.0;
        p.pressure_curve_points = [0.2, 0.8, 0.5, 0.95];
        assert!(p.uses_custom_curve());
        assert!(p.pressure_curve(0.5) > 0.7);
    }

    #[test]
    fn action_parsing_covers_mouse_combos_and_specials() {
        assert_eq!(parse_tablet_action(""), TabletAction::Default);
        assert_eq!(parse_tablet_action("disabled"), TabletAction::Disabled);
        assert_eq!(parse_tablet_action("mouse:right"), TabletAction::MouseButton(BTN_RIGHT));
        assert_eq!(parse_tablet_action("switch_output"), TabletAction::SwitchOutput);
        assert_eq!(parse_tablet_action("toggle_relative"), TabletAction::ToggleRelative);
        assert_eq!(
            parse_tablet_action("key:Ctrl+Shift+Z"),
            TabletAction::KeyCombo { code: 44, mods: vec![29, 42] }
        );
        assert_eq!(
            parse_tablet_action("key:Space"),
            TabletAction::KeyCombo { code: 57, mods: vec![] }
        );
        assert_eq!(
            parse_tablet_action("key:Ctrl+="),
            TabletAction::KeyCombo { code: 13, mods: vec![29] }
        );
        assert_eq!(
            parse_tablet_action("key:Alt"),
            TabletAction::KeyCombo { code: 56, mods: vec![] }
        );
    }

    #[test]
    fn per_device_profiles_override_globals_cleanly() {
        let mut t = Tablet::default();
        t.output = "DP-1".into();
        let dev = t.profile_mut_for("XP-PEN Artist 15.6 Pro Pen");
        dev.output = "HDMI-A-1".into();
        dev.rotation = 180;
        assert_eq!(t.profile_for(Some("XP-PEN Artist 15.6 Pro Pad")).output, "HDMI-A-1");
        assert_eq!(t.profile_for(Some("XP-PEN Artist 15.6 Pro Stylus")).rotation_quarters(), 2);
        assert_eq!(t.profile_for(Some("Wacom Intuos S Pen")).output, "DP-1");
    }

    #[test]
    fn four_point_calibration_recovers_affine_offset_and_scale() {
        let targets = [(0.1, 0.1), (0.9, 0.1), (0.9, 0.9), (0.1, 0.9)];
        // Simulate a pen display with +0.02 X / -0.015 Y parallax offset and slight 0.98 scale.
        let measured = targets.map(|(x, y)| ((x - 0.02) / 0.98, (y + 0.015) / 1.02));
        let cal = compute_calibration_from_4_points(measured, targets).expect("valid affine matrix");
        let mut p = TabletProfile::default();
        p.calibration = cal;
        assert!(p.is_calibrated());
        for (m, t) in measured.iter().zip(targets.iter()) {
            let (ox, oy) = p.apply_calibration(m.0, m.1);
            assert!((ox - t.0).abs() < 1e-6 && (oy - t.1).abs() < 1e-6);
        }
        // Collinear points must return None cleanly.
        assert!(compute_calibration_from_4_points(
            [(0.1, 0.1), (0.2, 0.2), (0.3, 0.3), (0.4, 0.4)],
            targets
        )
        .is_none());
    }

    #[test]
    fn app_profiles_and_ring_modes_and_quick_menu_parse() {
        assert_eq!(parse_tablet_action("cycle_ring_mode"), TabletAction::CycleRingMode);
        assert_eq!(parse_tablet_action("quick_menu"), TabletAction::QuickMenu);
        assert_eq!(parse_tablet_action("radial_menu"), TabletAction::QuickMenu);

        let mut p = TabletProfile::default();
        p.stylus_buttons.insert("1".into(), "mouse:right".into());
        let mut krita = TabletAppOverride::default();
        krita.stylus_buttons.insert("1".into(), "key:Alt".into());
        krita.smoothing = Some(0.4);
        p.app_profiles.insert("krita".into(), krita);

        let resolved = p.resolve_for_app(Some("org.kde.krita"));
        assert_eq!(resolved.stylus_button_action(1), TabletAction::KeyCombo { code: 56, mods: vec![] });
        assert!((resolved.smoothing - 0.4).abs() < 1e-6);

        let fallback = p.resolve_for_app(Some("firefox"));
        assert_eq!(fallback.stylus_button_action(1), TabletAction::MouseButton(BTN_RIGHT));

        let (m0, cw0, _) = p.ring_mode_actions(0);
        let (m1, cw1, _) = p.ring_mode_actions(1);
        assert_eq!(m0, "Zoom");
        assert_eq!(m1, "Brush size");
        assert_ne!(cw0, cw1);
    }

    #[test]
    fn sanitize_clamps_nan_inf_and_invalid_calibration() {
        let mut t = Tablet::default();
        t.area_x = f64::NAN;
        t.area_w = 0.0;
        t.area_h = f64::INFINITY;
        t.relative_speed = -10.0;
        t.smoothing = 99.0;
        t.pressure = 99;
        t.pressure_threshold = 0.95;
        t.calibration = [f64::NAN, 0.0, 0.0, 0.0, 1.0, 0.0];
        t.sanitize();
        assert_eq!(t.area_x, 0.0);
        assert!((t.area_w - 0.05).abs() < 1e-9);
        assert_eq!(t.area_h, 1.0);
        assert!((t.relative_speed - 0.2).abs() < 1e-9);
        assert_eq!(t.smoothing, 1.0);
        assert_eq!(t.pressure, 2);
        assert!((t.pressure_threshold - 0.4).abs() < 1e-9);
        assert_eq!(t.calibration, IDENTITY_CALIBRATION);
    }
}
