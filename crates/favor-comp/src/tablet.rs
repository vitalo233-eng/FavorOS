//! Graphics tablet & pen display runtime engine for `favor-comp`:
//! - Per-device normalized name & physical dimensions tracking
//! - Custom active area, 0°/90°/180°/270° rotation, output transform awareness, relative (mouse) mode
//! - Cubic Bézier pressure curve + tip activation threshold + tilt rotation
//! - Stylus button remapping (`BTN_STYLUS`, `BTN_STYLUS2`, `BTN_STYLUS3`) with hold-and-release chords
//! - TabletPad ExpressKeys, touch rings (degrees -> discrete CW/CCW steps), touch strips, and pad keys
//! - Live telemetry snapshot for `favor-settings` Pen Test Pad & button capture (`tablet-state`, `tablet-list`)

use std::collections::HashMap;

use favor_config::{normalize_tablet_name, tablet_label, TabletAction, TabletProfile};
use smithay::wayland::seat::WaylandFocus;
use smithay::{
    backend::input::{ButtonState, KeyState, TabletToolDescriptor, TabletToolType},
    input::pointer::CursorImageStatus,
    reexports::wayland_server::protocol::{wl_pointer, wl_surface::WlSurface},
    utils::{Logical, Point, Rectangle, Size, Transform},
};
use smithay::utils::IsAlive;
use tracing::info;

use crate::state::{Backend, FavorState};

/// Step size in degrees before a continuous TabletPad touch ring emits one CW/CCW action.
const RING_STEP_DEG: f64 = 15.0;
/// Step size in normalized `[0, 1]` units before a TabletPad touch strip emits one Up/Down action.
const STRIP_STEP: f64 = 0.08;
/// Base pixels per millimeter in relative (mouse/trackpad) pen mode at `relative_speed = 1.0`.
const RELATIVE_PX_PER_MM: f64 = 6.0;

/// Live tablet telemetry exposed over IPC (`tablet-state`) for the Settings Pen Test Pad.
#[derive(Debug, Clone, Default)]
pub struct TabletLiveSnapshot {
    pub in_proximity: bool,
    pub tip_down: bool,
    pub tool_type: &'static str,
    pub device_name: String,
    pub x: f64,
    pub y: f64,
    pub pressure: f64,
    pub raw_pressure: f64,
    pub tilt_x: f64,
    pub tilt_y: f64,
    pub relative: bool,
    /// The calibration of a pen display is on the screen.
    pub calibrating: bool,
    /// Last pad button pressed (0-based) & monotonic sequence counter.
    pub last_pad_button: Option<u32>,
    pub last_pad_seq: u64,
    /// Active touch-ring mode index & human-readable name.
    pub ring_mode_index: usize,
    pub ring_mode_name: String,
    /// Active focused app_id (if a per-app tablet override matched).
    pub active_app: String,
}

impl TabletLiveSnapshot {
    pub fn to_json_line(&self) -> String {
        let esc = |s: &str| s.replace('\\', "\\\\").replace('"', "\\\"");
        let dev = esc(&self.device_name);
        let ring = esc(&self.ring_mode_name);
        let app = esc(&self.active_app);
        let pad_btn = match self.last_pad_button {
            Some(b) => b.to_string(),
            None => "null".to_string(),
        };
        format!(
            "{{\"in_proximity\":{},\"tip_down\":{},\"tool\":\"{}\",\"device\":\"{}\",\"x\":{:.4},\"y\":{:.4},\"pressure\":{:.4},\"raw_pressure\":{:.4},\"tilt_x\":{:.2},\"tilt_y\":{:.2},\"relative\":{},\"last_pad_button\":{},\"last_pad_seq\":{},\"ring_mode_index\":{},\"ring_mode_name\":\"{}\",\"active_app\":\"{}\",\"calibrating\":{}}}",
            self.in_proximity,
            self.tip_down,
            if self.tool_type.is_empty() { "pen" } else { self.tool_type },
            dev,
            self.x,
            self.y,
            self.pressure,
            self.raw_pressure,
            self.tilt_x,
            self.tilt_y,
            self.relative,
            pad_btn,
            self.last_pad_seq,
            self.ring_mode_index,
            ring,
            app,
            self.calibrating,
        )
    }
}

/// Runtime state for all connected graphics tablets and pads.
#[derive(Debug, Default)]
pub struct TabletRuntimeState {
    /// Device id -> normalized tablet name (`"Wacom Intuos S"`).
    pub device_names: HashMap<String, String>,
    /// Device id -> physical dimensions in millimeters `(width_mm, height_mm)`.
    pub device_sizes_mm: HashMap<String, (f64, f64)>,
    /// Last raw `(x_mm, y_mm)` or `(x, y)` per device while in proximity (for relative mode).
    pub relative_last: HashMap<String, (f64, f64)>,
    /// Runtime per-device override when user triggers `ToggleRelative`.
    pub relative_override: HashMap<String, bool>,
    /// Runtime per-device output override when user triggers `SwitchOutput`.
    pub output_override: HashMap<String, String>,
    /// Active touch-ring mode index per normalized tablet name (cycled by `CycleRingMode`).
    pub ring_mode_index: HashMap<String, usize>,
    /// Last EMA-smoothed normalized `(fx, fy)` per device id (reset on proximity change).
    pub smoothed_pos: HashMap<String, (f64, f64)>,
    /// True while a stylus is actively driving the pointer (switches visual cursor to stylus/eraser
    /// reticle, separate from the mouse arrow). Cleared on mouse motion or stylus proximity out.
    pub stylus_cursor_active: bool,
    /// Separate cursor image set by a tablet-aware client via `zwp_tablet_tool_v2::set_cursor`
    /// so drawing app brush reticles never overwrite the mouse pointer's cursor state.
    pub tool_cursor_status: Option<CursorImageStatus>,
    /// Surface the pen is over: a cursor set by one program ends when the pen leaves it.
    pub tool_focus: Option<WlSurface>,
    /// True when the current tip-down event was consumed by a compositor overlay (e.g. RadialMenu)
    /// so the matching tip-up event is also cleanly swallowed instead of leaking to a client.
    pub tip_swallowed: bool,
    /// The tip is down as a finger.
    pub tip_is_finger: bool,
    /// The pen at the screen: the id of its tablet and what it is.
    pub tool_near: Option<(String, TabletToolDescriptor)>,
    /// Pens that write on the screen itself, by normalized name.
    pub on_screen: HashMap<String, bool>,
    /// The program the pen was over last, and whether it draws.
    pub draws: Option<(String, bool)>,
    /// Held remapped key combos keyed by binding slot (`"stylus:1"`, `"pad:dev:0"`).
    pub held_chords: HashMap<String, (u32, Vec<u32>)>,
    /// Held remapped mouse buttons keyed by binding slot.
    pub held_mouse_buttons: HashMap<String, u32>,
    /// Last ring angle in degrees per `(device_id, ring_number)` for wrap-around delta tracking.
    pub ring_last_deg: HashMap<(String, u32), f64>,
    /// Accumulated ring angle delta in degrees per `(device_id, ring_number)`.
    pub ring_accum_deg: HashMap<(String, u32), f64>,
    /// Last touch strip position in `0.0..=1.0` per `(device_id, strip_number)`.
    pub strip_last_pos: HashMap<(String, u32), f64>,
    /// Accumulated strip delta per `(device_id, strip_number)`.
    pub strip_accum: HashMap<(String, u32), f64>,
    /// Latest live telemetry snapshot for Settings UI.
    pub live: TabletLiveSnapshot,
}

impl TabletRuntimeState {
    pub fn register_device(&mut self, id: String, raw_name: &str, size_mm: Option<(f64, f64)>) {
        let norm = normalize_tablet_name(raw_name);
        if !norm.is_empty() {
            self.device_names.insert(id.clone(), norm);
        }
        if let Some((w, h)) = size_mm.filter(|(w, h)| *w > 0.0 && *h > 0.0) {
            self.device_sizes_mm.insert(id, (w, h));
        }
    }

    pub fn unregister_device(&mut self, id: &str) {
        self.device_names.remove(id);
        self.tool_near.take_if(|(d, _)| d == id);
        self.device_sizes_mm.remove(id);
        self.relative_last.remove(id);
        self.smoothed_pos.remove(id);
        self.ring_last_deg.retain(|(d, _), _| d != id);
        self.ring_accum_deg.retain(|(d, _), _| d != id);
        self.strip_last_pos.retain(|(d, _), _| d != id);
        self.strip_accum.retain(|(d, _), _| d != id);
    }

    pub fn normalized_name(&self, id: &str) -> Option<&str> {
        self.device_names.get(id).map(String::as_str)
    }

    /// Consumes a continuous ring angle in degrees (`0..360`, or `< 0.0` on finger lift) and
    /// returns signed discrete steps (`+n` clockwise, `-n` counter-clockwise).
    pub fn advance_ring(&mut self, device_id: &str, ring: u32, pos_deg: f64) -> i32 {
        let key = (device_id.to_string(), ring);
        if pos_deg < 0.0 {
            self.ring_last_deg.remove(&key);
            self.ring_accum_deg.remove(&key);
            return 0;
        }
        let Some(&prev) = self.ring_last_deg.get(&key) else {
            self.ring_last_deg.insert(key, pos_deg);
            return 0;
        };
        self.ring_last_deg.insert(key.clone(), pos_deg);
        // Shortest angular delta across the 0°/360° wrap seam.
        // libinput reports ring position counterclockwise, so negative delta = clockwise.
        let mut diff = prev - pos_deg;
        if diff > 180.0 {
            diff -= 360.0;
        } else if diff < -180.0 {
            diff += 360.0;
        }
        let acc = self.ring_accum_deg.entry(key).or_insert(0.0);
        *acc += diff;
        let steps = (*acc / RING_STEP_DEG).trunc() as i32;
        if steps != 0 {
            *acc -= (steps as f64) * RING_STEP_DEG;
        }
        steps
    }

    /// Consumes a touch strip position (`0.0..=1.0`, or `< 0.0` on finger lift) and returns
    /// signed discrete steps (`+n` up toward 0.0, `-n` down toward 1.0).
    pub fn advance_strip(&mut self, device_id: &str, strip: u32, pos: f64) -> i32 {
        let key = (device_id.to_string(), strip);
        if pos < 0.0 {
            self.strip_last_pos.remove(&key);
            self.strip_accum.remove(&key);
            return 0;
        }
        let Some(&prev) = self.strip_last_pos.get(&key) else {
            self.strip_last_pos.insert(key, pos);
            return 0;
        };
        self.strip_last_pos.insert(key.clone(), pos);
        // 0.0 is top of strip -> moving upward yields positive (prev - pos).
        let acc = self.strip_accum.entry(key).or_insert(0.0);
        *acc += prev - pos;
        let steps = (*acc / STRIP_STEP).trunc() as i32;
        if steps != 0 {
            *acc -= (steps as f64) * STRIP_STEP;
        }
        steps
    }
}

pub fn tool_type_label(ty: TabletToolType) -> &'static str {
    match ty {
        TabletToolType::Pen => "pen",
        TabletToolType::Eraser => "eraser",
        TabletToolType::Brush => "brush",
        TabletToolType::Pencil => "pencil",
        TabletToolType::Airbrush => "airbrush",
        TabletToolType::Mouse => "mouse",
        TabletToolType::Lens => "lens",
        TabletToolType::Totem => "totem",
        TabletToolType::Unknown => "pen",
    }
}

/// Converts a Smithay output [`Transform`] to clockwise quarter-turns (`0..=3`) for tilt rotation.
pub fn transform_quarters_cw(t: Transform) -> u8 {
    match t {
        Transform::_90 | Transform::Flipped90 => 1,
        Transform::_180 | Transform::Flipped180 => 2,
        Transform::_270 | Transform::Flipped270 => 3,
        _ => 0,
    }
}

impl<BackendData: Backend + 'static> FavorState<BackendData> {
    /// Returns the `app_id` of the currently focused window (used for per-app tablet profiles).
    pub fn focused_tablet_app_id(&self) -> Option<String> {
        let win = self.wm.active_window()?;
        let (app_id, _) = win.window.app_id_and_title();
        (!app_id.is_empty()).then_some(app_id)
    }

    /// Returns true if the compositor should draw the dedicated stylus/eraser reticle cursor
    /// right now (pen active, `stylus_cursor` enabled, and no app-provided custom brush surface).
    pub fn should_draw_stylus_cursor(&self) -> bool {
        if !self.tablet_rt.stylus_cursor_active || self.wm.cursor_override.is_some() {
            return false;
        }
        let dev = self.tablet_rt.live.device_name.as_str();
        let prof = self.wm.settings.tablet.profile_for((!dev.is_empty()).then_some(dev));
        if !prof.stylus_cursor {
            return false;
        }
        !matches!(
            self.tablet_rt.tool_cursor_status,
            Some(CursorImageStatus::Hidden | CursorImageStatus::Named(_))
        ) && !matches!(
            &self.tablet_rt.tool_cursor_status,
            Some(CursorImageStatus::Surface(s)) if s.alive()
        )
    }

    /// Returns true if palm rejection should suppress touch input right now (pen in proximity
    /// and palm rejection enabled in the active tablet profile).
    pub fn should_reject_palm_touch(&self) -> bool {
        if !self.tablet_rt.live.in_proximity {
            return false;
        }
        let dev = self.tablet_rt.live.device_name.as_str();
        let prof = self.wm.settings.tablet.profile_for((!dev.is_empty()).then_some(dev));
        prof.palm_rejection && self.over_touch_screen(self.pointer.current_location())
    }

    /// The screen the touch panel belongs to: the built-in one, else the first.
    pub(crate) fn touch_output(&self) -> Option<&smithay::output::Output> {
        self.space
            .outputs()
            .find(|output| output.name().starts_with("eDP"))
            .or_else(|| self.space.outputs().next())
    }

    /// Whether `loc` is on the touch screen. A hand resting on a tablet on the desk does not
    /// touch the laptop's own screen, so fingers there keep working while the pen draws elsewhere.
    pub fn over_touch_screen(&self, loc: Point<f64, Logical>) -> bool {
        self.touch_output()
            .and_then(|o| self.space.output_geometry(o))
            .is_some_and(|g| g.to_f64().contains(loc))
    }

    /// The pen moved onto `surface`: the cursor another program asked for is dropped.
    pub fn set_tool_focus(&mut self, surface: Option<WlSurface>) {
        if self.tablet_rt.tool_focus != surface {
            self.tablet_rt.tool_focus = surface;
            self.tablet_rt.tool_cursor_status = None;
        }
    }

    /// Returns the effective [`TabletProfile`] for `device_id`, including any runtime overrides
    /// toggled by `SwitchOutput` or `ToggleRelative` and any per-app override matching the
    /// currently focused window.
    pub fn effective_tablet_profile(&self, device_id: &str) -> TabletProfile {
        let name = self.tablet_rt.normalized_name(device_id);
        let mut prof = self.wm.settings.tablet.profile_for(name);
        if let Some(key) = name {
            if let Some(out) = self.tablet_rt.output_override.get(key) {
                prof.output = out.clone();
            }
            if let Some(&rel) = self.tablet_rt.relative_override.get(key) {
                prof.relative_mode = rel;
            }
        }
        let app = self.focused_tablet_app_id();
        prof.resolve_for_app(app.as_deref())
    }

    /// The pen acts as a finger at `loc`. Programs that draw always get the pen itself.
    pub fn pen_is_finger(&mut self, device_id: &str, loc: Point<f64, Logical>) -> bool {
        let prof = self.effective_tablet_profile(device_id);
        if prof.relative_mode {
            return false;
        }
        let finger = prof.finger.unwrap_or_else(|| {
            let name = self.tablet_rt.normalized_name(device_id).unwrap_or_default().to_string();
            *self.tablet_rt.on_screen.entry(name).or_insert_with_key(|n| favor_config::tablet::pen_is_on_screen(n))
        });
        finger && (self.nav_wants_pen(loc) || !self.pen_stays_pen(&prof, loc))
    }

    /// The window under the pen draws with it: by the kind of its program, by settings of its own
    /// for the pen, or it is an X11 or Windows program, which understands pens itself.
    fn pen_stays_pen(&mut self, prof: &TabletProfile, loc: Point<f64, Logical>) -> bool {
        let Some(mut surface) = self.surface_under(loc).and_then(|(f, _)| f.wl_surface().map(|s| s.into_owned())) else {
            return false;
        };
        while let Some(parent) = smithay::wayland::compositor::get_parent(&surface) {
            surface = parent;
        }
        let Some(window) = self.window_for_surface(&surface) else { return false };
        if window.0.x11_surface().is_some() {
            return true;
        }
        let (app, _) = window.app_id_and_title();
        if let Some((_, draws)) = self.tablet_rt.draws.as_ref().filter(|(a, _)| *a == app) {
            return *draws || prof.knows_app(&app);
        }
        let draws = self
            .builtin_shell
            .dock()
            .and_then(|d| favor_shell::apps::for_window(d.catalog(), &app))
            .is_some_and(|a| kind_draws(&a.categories));
        self.tablet_rt.draws = Some((app.clone(), draws));
        draws || prof.knows_app(&app)
    }

    /// The part of the desktop the pen moves on: its monitor, or all of them.
    pub(crate) fn tablet_target_area(&self, profile: &TabletProfile) -> Option<(Rectangle<i32, Logical>, Transform)> {
        let chosen_output = (!profile.output.is_empty())
            .then(|| self.space.outputs().find(|o| o.name() == profile.output).cloned())
            .flatten();
        if let Some(out) = chosen_output {
            return Some((self.space.output_geometry(&out)?, out.current_transform()));
        }
        let outputs: Vec<_> = self.space.outputs().cloned().collect();
        let transform = if outputs.len() == 1 { outputs[0].current_transform() } else { Transform::Normal };
        let bbox = outputs
            .iter()
            .filter_map(|o| self.space.output_geometry(o))
            .reduce(|a, b| a.merge(b))?;
        Some((bbox, transform))
    }

    /// Maps normalized tablet coordinates `(fx, fy)` in `0.0..=1.0` (or relative motion when
    /// `relative_mode` is active) to a logical compositor position and the target output transform.
    pub fn map_tablet_coords(
        &mut self,
        device_id: &str,
        fx: f64,
        fy: f64,
        raw_x: f64,
        raw_y: f64,
    ) -> Option<(Point<f64, Logical>, Transform)> {
        let profile = self.effective_tablet_profile(device_id);
        let (area, transform) = self.tablet_target_area(&profile)?;

        if profile.relative_mode {
            let speed = profile.relative_speed.clamp(0.2, 4.0) * RELATIVE_PX_PER_MM;
            let cur = self.pointer.current_location();
            let next = if let Some((px, py)) = self.tablet_rt.relative_last.insert(device_id.to_string(), (raw_x, raw_y)) {
                let (mut dx, mut dy) = ((raw_x - px) * speed, (raw_y - py) * speed);
                // Rotate relative deltas to match user tablet rotation.
                (dx, dy) = match profile.rotation_quarters() {
                    1 => (-dy, dx),
                    2 => (-dx, -dy),
                    3 => (dy, -dx),
                    _ => (dx, dy),
                };
                self.clamp_coords(Point::from((cur.x + dx, cur.y + dy)))
            } else {
                cur
            };
            self.one_hand_pen_at(next);
            return Some((next, transform));
        }

        // Optional Anti-jitter EMA coordinate smoothing (strength 0.0..=1.0).
        let (sfx, sfy) = if profile.smoothing > 1e-3 {
            let alpha = (1.0 - 0.85 * profile.smoothing.clamp(0.0, 1.0)).clamp(0.15, 1.0);
            let next = match self.tablet_rt.smoothed_pos.get(device_id).copied() {
                Some((px, py)) => (px + alpha * (fx - px), py + alpha * (fy - py)),
                None => (fx, fy),
            };
            self.tablet_rt.smoothed_pos.insert(device_id.to_string(), next);
            next
        } else {
            self.tablet_rt.smoothed_pos.remove(device_id);
            (fx, fy)
        };

        // Apply 4-point calibration + user rotation + active area + aspect preservation in the
        // output's unrotated coordinate frame, then apply Smithay's output transform (matching
        // `touch_location_transformed` so rotated pen displays map 1:1 without aspect distortion).
        let aspect = self.tablet_aspects.get(device_id).copied();
        let local = place_on_area(&profile, sfx, sfy, aspect, area.size, transform);
        let loc = self.one_hand_pen(area.loc.to_f64() + local);
        Some((self.clamp_coords(loc), transform))
    }

    /// Executes a configured [`TabletAction`] for a press/release event (stylus button or pad ExpressKey).
    /// Returns `true` if handled (so default passthrough should be skipped).
    pub fn execute_tablet_action(
        &mut self,
        slot_key: &str,
        device_id: &str,
        action: TabletAction,
        pressed: bool,
        time: u32,
    ) -> bool {
        // Always release whatever was held on this slot before checking the current action
        // (so editing settings while holding a button never leaves a stuck key/button).
        if !pressed {
            if let Some((code, mods)) = self.tablet_rt.held_chords.remove(slot_key) {
                self.inject_chord_release(code, &mods);
                return true;
            }
            if let Some(btn) = self.tablet_rt.held_mouse_buttons.remove(slot_key) {
                self.pointer_button_input(btn, wl_pointer::ButtonState::Released, time);
                return true;
            }
        }

        match action {
            TabletAction::Default => false,
            TabletAction::Disabled => true,
            TabletAction::MouseButton(btn) => {
                if pressed {
                    self.tablet_rt.held_mouse_buttons.insert(slot_key.to_string(), btn);
                    self.pointer_button_input(btn, wl_pointer::ButtonState::Pressed, time);
                }
                true
            }
            TabletAction::KeyCombo { code, mods } => {
                if pressed {
                    self.inject_chord_press(code, &mods);
                    self.tablet_rt.held_chords.insert(slot_key.to_string(), (code, mods));
                }
                true
            }
            TabletAction::SwitchOutput => {
                if pressed {
                    self.cycle_tablet_output(device_id);
                }
                true
            }
            TabletAction::ToggleRelative => {
                if pressed {
                    self.toggle_tablet_relative(device_id);
                }
                true
            }
            TabletAction::CycleRingMode => {
                if pressed {
                    self.cycle_tablet_ring_mode(device_id);
                }
                true
            }
            TabletAction::QuickMenu => {
                if pressed {
                    self.trigger_tablet_quick_menu(device_id);
                } else if self.builtin_shell.is_radial_menu_open() {
                    // Flick-and-release: if pen moved into a slice, trigger it immediately;
                    // if still in the center hub, keep the menu open for tap selection.
                    self.confirm_tablet_radial_menu(false);
                }
                true
            }
        }
    }

    /// Fires a one-shot action (for discrete ring / strip ticks).
    pub fn fire_tablet_pulse(&mut self, device_id: &str, action: TabletAction, time: u32) {
        match action {
            TabletAction::Default | TabletAction::Disabled => {}
            TabletAction::KeyCombo { code, mods } => {
                self.inject_chord(code, &mods);
            }
            TabletAction::MouseButton(btn) => {
                self.pointer_button_input(btn, wl_pointer::ButtonState::Pressed, time);
                self.pointer_button_input(btn, wl_pointer::ButtonState::Released, time);
            }
            TabletAction::SwitchOutput => self.cycle_tablet_output(device_id),
            TabletAction::ToggleRelative => self.toggle_tablet_relative(device_id),
            TabletAction::CycleRingMode => self.cycle_tablet_ring_mode(device_id),
            TabletAction::QuickMenu => self.trigger_tablet_quick_menu(device_id),
        }
    }

    /// Releases every held remapped chord / mouse button for `prefix` (e.g. on proximity out or unplug).
    pub fn release_tablet_held_prefix(&mut self, prefix: &str, time: u32) {
        let chord_keys: Vec<String> = self
            .tablet_rt
            .held_chords
            .keys()
            .filter(|k| k.starts_with(prefix))
            .cloned()
            .collect();
        for k in chord_keys {
            if let Some((code, mods)) = self.tablet_rt.held_chords.remove(&k) {
                self.inject_chord_release(code, &mods);
            }
        }
        let btn_keys: Vec<String> = self
            .tablet_rt
            .held_mouse_buttons
            .keys()
            .filter(|k| k.starts_with(prefix))
            .cloned()
            .collect();
        for k in btn_keys {
            if let Some(btn) = self.tablet_rt.held_mouse_buttons.remove(&k) {
                self.pointer_button_input(btn, wl_pointer::ButtonState::Released, time);
            }
        }
    }

    /// Cycles the target display for a tablet: `All screens -> Output 1 -> Output 2 -> ... -> All`.
    pub fn cycle_tablet_output(&mut self, device_id: &str) {
        let mut choices: Vec<String> = vec![String::new()];
        choices.extend(self.space.outputs().map(|o| o.name()));
        if choices.len() <= 1 {
            return;
        }
        let cur = self.effective_tablet_profile(device_id).output;
        let idx = choices.iter().position(|c| c == &cur).unwrap_or(0);
        let next = choices[(idx + 1) % choices.len()].clone();
        let toast_label = if next.is_empty() {
            favor_config::i18n::pick_in(&self.wm.settings.locale.language, "Планшет: все экраны", "Tablet: all screens", "Планшет: усі екрани").to_string()
        } else {
            format!(
                "{}: {next}",
                favor_config::i18n::pick_in(&self.wm.settings.locale.language, "Экран", "Screen", "Екран")
            )
        };
        if let Some(name) = self.tablet_rt.normalized_name(device_id).map(str::to_string) {
            info!(tablet = %name, output = %next, "Switched tablet output binding");
            self.tablet_rt.output_override.insert(name, next);
        } else {
            self.wm.settings.tablet.output = next;
        }
        self.show_osd_toast(&toast_label);
    }

    /// Toggles absolute ↔ relative (mouse) mode for a tablet at runtime.
    pub fn toggle_tablet_relative(&mut self, device_id: &str) {
        let cur = self.effective_tablet_profile(device_id).relative_mode;
        let next = !cur;
        self.tablet_rt.relative_last.remove(device_id);
        self.tablet_rt.smoothed_pos.remove(device_id);
        if let Some(name) = self.tablet_rt.normalized_name(device_id).map(str::to_string) {
            info!(tablet = %name, relative = next, "Toggled tablet relative mode");
            self.tablet_rt.relative_override.insert(name, next);
        } else {
            self.wm.settings.tablet.relative_mode = next;
        }
        self.tablet_rt.live.relative = next;
        let lang = &self.wm.settings.locale.language;
        let msg = if next {
            favor_config::i18n::pick_in(lang, "Перо: режим мыши", "Pen: relative mode", "Перо: режим миші")
        } else {
            favor_config::i18n::pick_in(lang, "Перо: абсолютный режим", "Pen: absolute mode", "Перо: абсолютний режим")
        };
        self.show_osd_toast(msg);
    }

    /// Cycles the active touch-ring / dial mode (`Zoom → Brush size → Undo/Redo`) with OSD toast.
    pub fn cycle_tablet_ring_mode(&mut self, device_id: &str) {
        let profile = self.effective_tablet_profile(device_id);
        let count = profile.ring_cycle().len();
        let key = self
            .tablet_rt
            .normalized_name(device_id)
            .unwrap_or(device_id)
            .to_string();
        let next = (self.tablet_rt.ring_mode_index.get(&key).copied().unwrap_or(0) + 1) % count;
        self.tablet_rt.ring_mode_index.insert(key, next);
        let (mode_name, _, _) = profile.ring_mode_actions(next);
        self.tablet_rt.live.ring_mode_index = next;
        self.tablet_rt.live.ring_mode_name = mode_name.clone();
        let prefix = favor_config::i18n::pick_in(&self.wm.settings.locale.language, "Кольцо", "Dial", "Кільце");
        let shown = tablet_label(&self.wm.settings.locale.language, &mode_name);
        self.show_osd_toast(&format!("{prefix}: {shown}"));
    }

    /// Opens the quick action menu under the pen cursor.
    pub fn trigger_tablet_quick_menu(&mut self, device_id: &str) {
        let profile = self.effective_tablet_profile(device_id);
        let entries: Vec<(String, String)> = profile
            .quick_menu_items
            .iter()
            .map(|it| (tablet_label(&self.wm.settings.locale.language, &it.label), it.action.clone()))
            .collect();
        self.open_tablet_quick_menu(device_id, &entries);
    }

    /// Handles a TabletPad ExpressKey button press or release.
    pub fn handle_tablet_pad_button(
        &mut self,
        device_id: &str,
        device_name: &str,
        button: u32,
        state: ButtonState,
        time: u32,
    ) {
        if !self.tablet_rt.device_names.contains_key(device_id) {
            self.tablet_rt.register_device(device_id.to_string(), device_name, None);
        }
        let pressed = state == ButtonState::Pressed;
        if pressed {
            self.tablet_rt.live.last_pad_button = Some(button);
            self.tablet_rt.live.last_pad_seq = self.tablet_rt.live.last_pad_seq.wrapping_add(1);
            self.tablet_rt.live.device_name = normalize_tablet_name(device_name);
        }
        let profile = self.effective_tablet_profile(device_id);
        let action = profile.pad_button_action(button);
        let slot = format!("pad:{device_id}:{button}");
        self.execute_tablet_action(&slot, device_id, action, pressed, time);
        self.mark_dirty();
    }

    /// Handles a TabletPad touch ring movement (`position` in degrees 0..360, `< 0.0` on lift).
    pub fn handle_tablet_pad_ring(
        &mut self,
        device_id: &str,
        device_name: &str,
        ring: u32,
        position: f64,
        time: u32,
    ) {
        if !self.tablet_rt.device_names.contains_key(device_id) {
            self.tablet_rt.register_device(device_id.to_string(), device_name, None);
        }
        let steps = self.tablet_rt.advance_ring(device_id, ring, position);
        if steps == 0 {
            return;
        }
        let profile = self.effective_tablet_profile(device_id);
        let key = self.tablet_rt.normalized_name(device_id).unwrap_or(device_id);
        let mode_idx = self.tablet_rt.ring_mode_index.get(key).copied();
        let action = if let Some(idx) = mode_idx {
            let (name, cw, ccw) = profile.ring_mode_actions(idx);
            self.tablet_rt.live.ring_mode_index = idx;
            self.tablet_rt.live.ring_mode_name = name;
            if steps > 0 { cw } else { ccw }
        } else if steps > 0 {
            profile.ring_cw_action()
        } else {
            profile.ring_ccw_action()
        };
        for _ in 0..steps.unsigned_abs().min(8) {
            self.fire_tablet_pulse(device_id, action.clone(), time);
        }
        self.mark_dirty();
    }

    /// Handles a TabletPad touch strip movement (`position` in `0.0..=1.0`, `< 0.0` on lift).
    pub fn handle_tablet_pad_strip(
        &mut self,
        device_id: &str,
        device_name: &str,
        strip: u32,
        position: f64,
        time: u32,
    ) {
        if !self.tablet_rt.device_names.contains_key(device_id) {
            self.tablet_rt.register_device(device_id.to_string(), device_name, None);
        }
        let steps = self.tablet_rt.advance_strip(device_id, strip, position);
        if steps == 0 {
            return;
        }
        let profile = self.effective_tablet_profile(device_id);
        let action = if steps > 0 {
            profile.strip_up_action()
        } else {
            profile.strip_down_action()
        };
        for _ in 0..steps.unsigned_abs().min(8) {
            self.fire_tablet_pulse(device_id, action.clone(), time);
        }
        self.mark_dirty();
    }

    /// Handles a TabletPad semantic key event (forwards directly to focused client).
    pub fn handle_tablet_pad_key(&mut self, key: u32, state: KeyState) {
        if key == 0 {
            return;
        }
        match state {
            KeyState::Pressed => self.inject_chord_press(key, &[]),
            KeyState::Released => self.inject_chord_release(key, &[]),
        }
        self.mark_dirty();
    }

    /// Formats connected tablets for IPC `tablet-list` as a JSON array.
    pub fn format_tablet_list(&self) -> String {
        let mut by_name: HashMap<String, (f64, f64, String, bool)> = HashMap::new();
        for (id, name) in &self.tablet_rt.device_names {
            let (w, h) = self.tablet_rt.device_sizes_mm.get(id).copied().unwrap_or((0.0, 0.0));
            let prof = self.effective_tablet_profile(id);
            let entry = by_name.entry(name.clone()).or_insert((w, h, prof.output.clone(), prof.relative_mode));
            if entry.0 == 0.0 && w > 0.0 {
                entry.0 = w;
                entry.1 = h;
            }
        }
        let mut names: Vec<_> = by_name.keys().cloned().collect();
        names.sort();
        let items: Vec<String> = names
            .into_iter()
            .map(|n| {
                let (w, h, out, rel) = &by_name[&n];
                let esc = |s: &str| s.replace('\\', "\\\\").replace('"', "\\\"");
                let bat = read_tablet_battery_percent(&n)
                    .map(|p| p.to_string())
                    .unwrap_or_else(|| "null".to_string());
                format!(
                    r#"{{"name":"{}","width_mm":{:.1},"height_mm":{:.1},"output":"{}","relative":{},"battery":{}}}"#,
                    esc(&n),
                    w,
                    h,
                    esc(out),
                    rel,
                    bat,
                )
            })
            .collect();
        format!("[{}]", items.join(","))
    }
}

/// Reads Bluetooth/wireless graphics tablet battery percentage from `/sys/class/power_supply/*`
/// (matches `scope == "Device"` supplies whose `model_name` overlaps the normalized tablet name).
pub fn read_tablet_battery_percent(tablet_name: &str) -> Option<u8> {
    let entries = std::fs::read_dir("/sys/class/power_supply").ok()?;
    let needle = tablet_name.to_ascii_lowercase();
    let tokens: Vec<&str> = needle.split_whitespace().filter(|t| t.len() >= 3).collect();
    for entry in entries.flatten() {
        let dir = entry.path();
        let scope = std::fs::read_to_string(dir.join("scope")).unwrap_or_default();
        if !scope.trim().eq_ignore_ascii_case("device") {
            continue;
        }
        let model = std::fs::read_to_string(dir.join("model_name"))
            .unwrap_or_default()
            .trim()
            .to_ascii_lowercase();
        let name_str = entry.file_name().to_string_lossy().to_ascii_lowercase();
        let matches_model = !model.is_empty()
            && (model.contains(&needle)
                || needle.contains(&model)
                || tokens.iter().any(|t| model.contains(t)));
        let matches_wacom = name_str.contains("wacom") && needle.contains("wacom");
        if matches_model || matches_wacom {
            if let Ok(cap) = std::fs::read_to_string(dir.join("capacity")) {
                if let Ok(val) = cap.trim().parse::<u8>() {
                    return Some(val.min(100));
                }
            }
        }
    }
    None
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn ring_handles_wraparound_and_lift_reset() {
        let mut rt = TabletRuntimeState::default();
        // Initial touch establishes baseline
        assert_eq!(rt.advance_ring("pad0", 0, 10.0), 0);
        // Move clockwise across 0°/360° seam: 10° -> 350° = +20° CW -> 1 step
        assert_eq!(rt.advance_ring("pad0", 0, 350.0), 1);
        // Move CCW back to 15° = -25° CCW (+5° leftover -> -20°) -> -1 step
        assert_eq!(rt.advance_ring("pad0", 0, 15.0), -1);
        // Lift finger resets accumulator cleanly
        assert_eq!(rt.advance_ring("pad0", 0, -1.0), 0);
        assert_eq!(rt.advance_ring("pad0", 0, 180.0), 0);
    }

    #[test]
    fn strip_emits_up_and_down_steps() {
        let mut rt = TabletRuntimeState::default();
        assert_eq!(rt.advance_strip("pad0", 0, 0.50), 0);
        assert_eq!(rt.advance_strip("pad0", 0, 0.30), 2); // moved up 0.20 / 0.08 = 2
        assert_eq!(rt.advance_strip("pad0", 0, 0.48), -1); // moved down 0.18 (+0.04 leftover = -0.14) -> -1
        assert_eq!(rt.advance_strip("pad0", 0, -1.0), 0);
    }
}

/// Where on an area of `size` (its loc left out) the pen at `(x, y)` of the tablet lands.
pub(crate) fn place_on_area(
    profile: &TabletProfile,
    x: f64,
    y: f64,
    aspect: Option<f64>,
    size: Size<i32, Logical>,
    transform: Transform,
) -> Point<f64, Logical> {
    let unrot = transform.invert().transform_size(size);
    let (uw, uh) = (unrot.w.max(1) as f64, unrot.h.max(1) as f64);
    let (mx, my) = profile.map(x, y, aspect, uw / uh);
    if transform == Transform::Normal {
        Point::from((mx * uw, my * uh))
    } else {
        transform.transform_point_in(Point::from((mx * uw, my * uh)), &unrot.to_f64())
    }
}

/// The opposite of [`place_on_area`] for an uncalibrated pen.
pub(crate) fn tablet_point_for(
    profile: &TabletProfile,
    local: Point<f64, Logical>,
    aspect: Option<f64>,
    size: Size<i32, Logical>,
    transform: Transform,
) -> (f64, f64) {
    let unrot = transform.invert().transform_size(size);
    let (uw, uh) = (unrot.w.max(1) as f64, unrot.h.max(1) as f64);
    let p = if transform == Transform::Normal {
        local
    } else {
        transform.invert().transform_point_in(local, &size.to_f64())
    };
    profile.unmap(p.x / uw, p.y / uh, aspect, uw / uh)
}

/// Categories of a program in which one draws or writes by hand; showing pictures is not that.
fn kind_draws(categories: &[String]) -> bool {
    let has = |c: &str| categories.iter().any(|x| x.eq_ignore_ascii_case(c));
    has("2DGraphics") || has("3DGraphics") || has("RasterGraphics") || has("VectorGraphics") || has("Art")
        || (has("Graphics") && !has("Viewer") && !has("Photography") && !has("Scanning") && !has("OCR"))
}

#[cfg(test)]
mod kind_tests {
    #[test]
    fn a_program_that_draws_is_known_by_its_kind() {
        let kind = |c: &str| super::kind_draws(&c.split(';').map(str::to_string).collect::<Vec<_>>());
        assert!(kind("Qt;KDE;Graphics;2DGraphics;RasterGraphics"));
        assert!(kind("Graphics;Office"));
        assert!(!kind("Graphics;Viewer"), "looking at pictures");
        assert!(!kind("Network;WebBrowser"));
    }
}
