//! Settings → Graphics tablet (dedicated top-level section 25):
//! discovers connected external graphics tablets & pen displays via `favor-comp` IPC (`tablet-list`)
//! with `/proc/bus/input/devices` fallback, manages per-device & per-app profiles, interactive
//! active area, 4-point parallax calibration, live Bezier pressure curve graph & sketch canvas,
//! custom key-combo recording for stylus buttons & ExpressKeys, anti-jitter smoothing, palm
//! rejection, Bluetooth battery readout, and live pen telemetry (`tablet-state`).

use std::{
    cell::RefCell,
    io::{BufRead, BufReader, Write},
    os::unix::net::UnixStream,
    path::PathBuf,
    process::Command,
    rc::Rc,
    time::Duration,
};

use favor_config::{
    normalize_tablet_name, parse_key_combo_evdev, Settings,
    Tablet, TabletAppOverride, TabletProfile, IDENTITY_CALIBRATION,
};
use slint::{ComponentHandle, ModelRc, SharedString, Timer, TimerMode, VecModel};

use crate::{PickerEntry, SettingsWindow, TabletAppProfileRow, TabletPadBtnRow, TabletStrokeDot};

const PAD_BUTTON_SLOTS: usize = 12;
const MAX_CANVAS_DOTS: usize = 240;
const APP_PRESETS: &[(&str, &str, &str, f64)] = &[
    ("krita", "key:Alt", "key:Space", 0.25),
    ("blender", "mouse:middle", "mouse:right", 0.0),
    ("gimp", "key:Alt", "key:Space", 0.2),
    ("inkscape", "key:Space", "mouse:right", 0.15),
    ("photoshop", "key:Space", "key:Alt", 0.25),
];

/// Preset action choices for stylus barrel buttons & TabletPad ExpressKeys.
/// Format: `(config_value, ru, en, uk)`.
// i18n: table -,ru,en,uk
const BUTTON_ACTIONS: &[(&str, &str, &str, &str)] = &[
    ("default", "По умолчанию", "Default", "Типово"),
    ("mouse:right", "Правая кнопка мыши", "Right click", "Права кнопка миші"),
    ("mouse:middle", "Средняя кнопка мыши", "Middle click", "Середня кнопка миші"),
    ("mouse:left", "Левая кнопка мыши", "Left click", "Ліва кнопка миші"),
    ("quick_menu", "Быстрое меню под пером", "Quick menu under pen", "Швидке меню під пером"),
    ("cycle_ring_mode", "Сменить режим кольца", "Cycle dial mode", "Змінити режим кільця"),
    ("key:Ctrl+Z", "Отменить (Ctrl+Z)", "Undo (Ctrl+Z)", "Скасувати (Ctrl+Z)"),
    ("key:Ctrl+Shift+Z", "Повторить (Ctrl+Shift+Z)", "Redo (Ctrl+Shift+Z)", "Повторити (Ctrl+Shift+Z)"),
    ("key:Space", "Перемещение холста (Space)", "Pan canvas (Space)", "Переміщення полотна (Space)"),
    ("key:Alt", "Пипетка (Alt)", "Eyedropper (Alt)", "Піпетка (Alt)"),
    ("key:[", "Уменьшить кисть ([)", "Brush smaller ([)", "Зменшити пензель ([)"),
    ("key:]", "Увеличить кисть (])", "Brush larger (])", "Збільшити пензель (])"),
    ("key:Ctrl+=", "Приблизить (Ctrl+=)", "Zoom in (Ctrl+=)", "Наблизити (Ctrl+=)"),
    ("key:Ctrl+-", "Отдалить (Ctrl+-)", "Zoom out (Ctrl+-)", "Віддалити (Ctrl+-)"),
    ("key:Shift", "Удерживать Shift", "Hold Shift", "Утримувати Shift"),
    ("key:Ctrl", "Удерживать Ctrl", "Hold Ctrl", "Утримувати Ctrl"),
    ("switch_output", "Переключить экран", "Switch screen", "Перемкнути екран"),
    ("toggle_relative", "Режим мыши / планшета", "Toggle relative mode", "Режим миші / планшета"),
    ("disabled", "Отключено", "Disabled", "Вимкнено"),
];

/// Preset actions for touch rings / dials / touch strips.
// i18n: table -,ru,en,uk
const PULSE_ACTIONS: &[(&str, &str, &str, &str)] = &[
    ("disabled", "Отключено", "Disabled", "Вимкнено"),
    ("key:Ctrl+=", "Приблизить (Ctrl+=)", "Zoom in (Ctrl+=)", "Наблизити (Ctrl+=)"),
    ("key:Ctrl+-", "Отдалить (Ctrl+-)", "Zoom out (Ctrl+-)", "Віддалити (Ctrl+-)"),
    ("key:]", "Увеличить кисть (])", "Brush larger (])", "Збільшити пензель (])"),
    ("key:[", "Уменьшить кисть ([)", "Brush smaller ([)", "Зменшити пензель ([)"),
    ("key:Ctrl+Z", "Отменить (Ctrl+Z)", "Undo (Ctrl+Z)", "Скасувати (Ctrl+Z)"),
    ("key:Ctrl+Shift+Z", "Повторить (Ctrl+Shift+Z)", "Redo (Ctrl+Shift+Z)", "Повторити (Ctrl+Shift+Z)"),
    ("switch_output", "Переключить экран", "Switch screen", "Перемкнути екран"),
];

#[derive(Clone, Debug, Default)]
struct TabletUiState {
    screens: Vec<String>,
    device_keys: Vec<Option<String>>,
    selected_device: Option<String>,
    stylus_custom: [Option<String>; 2],
    pad_actions: [i32; PAD_BUTTON_SLOTS],
    pad_custom: [Option<String>; PAD_BUTTON_SLOTS],
    visible_pad_buttons: usize,
    /// The pen writes on the screen itself.
    pen_on_screen: bool,
    last_pad_btn: i32,
    canvas_dots: Vec<TabletStrokeDot>,
    calibrating: bool,
}

thread_local! {
    static STATE: RefCell<TabletUiState> = RefCell::new(TabletUiState::default());
    static POLL_TIMER: RefCell<Option<Timer>> = const { RefCell::new(None) };
    static TPK: RefCell<(PathBuf, Vec<favor_ui::picker::Entry>)> = const { RefCell::new((PathBuf::new(), Vec::new())) };
}

fn tpk_show(ui: &SettingsWindow, dir: &std::path::Path) {
    let entries = favor_ui::picker::list(dir, &["toml", "json"]);
    let model: Vec<PickerEntry> = entries
        .iter()
        .map(|e| PickerEntry {
            name: e.name.as_str().into(),
            is_dir: e.is_dir,
            detail: if e.is_dir {
                SharedString::new()
            } else {
                favor_ui::picker::human(e.size).into()
            },
        })
        .collect();
    ui.set_tpk_entries(ModelRc::new(VecModel::from(model)));
    ui.set_tpk_current(dir.to_string_lossy().as_ref().into());
    ui.set_tpk_can_up(dir.parent().is_some());
    ui.set_tpk_selected(-1);
    TPK.with(|s| *s.borrow_mut() = (dir.to_path_buf(), entries));
}

/// Exports all tablet profiles to a portable `.toml` (or `.json` if extension is `.json`) file.
pub fn export_profiles_to_path(tablet: &Tablet, path: &std::path::Path) -> Result<(), String> {
    let content = if path.extension().and_then(|e| e.to_str()).is_some_and(|e| e.eq_ignore_ascii_case("json")) {
        serde_json::to_string_pretty(tablet).map_err(|e| e.to_string())?
    } else {
        tablet.to_toml_string()?
    };
    std::fs::write(path, content).map_err(|e| e.to_string())
}

/// Imports tablet profiles from a `.toml` or `.json` backup file (sanitized).
pub fn import_profiles_from_path(path: &std::path::Path) -> Result<Tablet, String> {
    let raw = std::fs::read_to_string(path).map_err(|e| e.to_string())?;
    let trimmed = raw.trim_start();
    let mut t = if trimmed.starts_with('{') {
        serde_json::from_str::<Tablet>(trimmed).map_err(|e| e.to_string())?
    } else {
        Tablet::from_toml_str(&raw)?
    };
    t.sanitize();
    Ok(t)
}

/// What the pen of this page does before anything was chosen.
fn pen_starts_as_finger() -> bool {
    STATE.with(|st| st.borrow().pen_on_screen)
}

fn apply_hw_metadata(ui: &SettingsWindow, device_name: Option<&str>) {
    let hw = device_name
        .and_then(crate::libwacom::lookup_by_name)
        .unwrap_or_default();
    ui.set_tablet_hw_has_ring(hw.has_ring);
    ui.set_tablet_hw_has_strip(hw.has_strip);
    ui.set_tablet_hw_is_display(hw.is_display);
    STATE.with(|st| {
        let mut st = st.borrow_mut();
        st.visible_pad_buttons = hw.buttons.min(PAD_BUTTON_SLOTS);
        let first = st.device_keys.iter().flatten().next().cloned();
        st.pen_on_screen = device_name.or(first.as_deref()).is_some_and(favor_config::tablet::pen_is_on_screen);
    });
}

#[derive(Debug, Clone, serde::Deserialize)]
struct LiveTabletInfo {
    name: String,
    #[serde(default)]
    width_mm: f64,
    #[serde(default)]
    height_mm: f64,
    #[serde(default)]
    battery: Option<u8>,
}

#[derive(Debug, Clone, serde::Deserialize)]
struct LiveTabletState {
    #[serde(default)]
    in_proximity: bool,
    #[serde(default)]
    tip_down: bool,
    #[serde(default)]
    tool: String,
    #[serde(default)]
    x: f64,
    #[serde(default)]
    y: f64,
    #[serde(default)]
    pressure: f64,
    #[serde(default)]
    raw_pressure: f64,
    #[serde(default)]
    calibrating: bool,
    #[serde(default)]
    tilt_x: f64,
    #[serde(default)]
    tilt_y: f64,
    #[serde(default)]
    last_pad_button: Option<u32>,
    #[serde(default)]
    ring_mode_name: String,
}

/// Names of the pen devices among `/proc/bus/input/devices`; the pad and touch parts of one tablet
/// (same name with « Pad», « Touch», « Pen») count once.
pub fn tablets_in_proc(text: &str) -> Vec<String> {
    const EV_ABS: usize = 0x03;
    const BTN_TOOL_PEN: usize = 0x140;
    let mut res: Vec<String> = Vec::new();
    for block in text.split("\n\n") {
        let mut name = String::new();
        let (mut abs, mut pen) = (false, false);
        for line in block.lines().map(str::trim) {
            if let Some(n) = line.strip_prefix("N: Name=") {
                name = n.trim_matches('"').to_string();
            } else if let Some(b) = line.strip_prefix("B: EV=") {
                abs = crate::proc_bitmap_has_bit(b, EV_ABS);
            } else if let Some(b) = line.strip_prefix("B: KEY=") {
                pen = crate::proc_bitmap_has_bit(b, BTN_TOOL_PEN);
            }
        }
        if abs && pen && !name.is_empty() {
            let base = normalize_tablet_name(&name);
            if !res.contains(&base) {
                res.push(base);
            }
        }
    }
    res
}

fn compositor_socket_path() -> PathBuf {
    if let Ok(dir) = std::env::var("XDG_RUNTIME_DIR") {
        if !dir.trim().is_empty() {
            return PathBuf::from(dir).join("favor-comp.sock");
        }
    }
    PathBuf::from("/run/favor-comp.sock")
}

/// Fast single-line IPC query to `favor-comp` (40 ms timeout, zero fork/exec).
fn ipc_query(cmd: &str) -> Option<String> {
    let mut stream = UnixStream::connect(compositor_socket_path()).ok()?;
    let _ = stream.set_write_timeout(Some(Duration::from_millis(40)));
    let _ = stream.set_read_timeout(Some(Duration::from_millis(40)));
    stream.write_all(cmd.as_bytes()).ok()?;
    stream.write_all(b"\n").ok()?;
    let mut line = String::new();
    let mut reader = BufReader::new(stream);
    reader.read_line(&mut line).ok()?;
    let trimmed = line.trim();
    if trimmed.is_empty() || trimmed.starts_with("err ") {
        None
    } else {
        Some(trimmed.to_string())
    }
}

fn connected_tablets() -> Vec<LiveTabletInfo> {
    if let Some(raw) = ipc_query("tablet-list") {
        if let Ok(list) = serde_json::from_str::<Vec<LiveTabletInfo>>(&raw) {
            if !list.is_empty() {
                return list;
            }
        }
    }
    std::fs::read_to_string("/proc/bus/input/devices")
        .map(|t| {
            tablets_in_proc(&t)
                .into_iter()
                .map(|name| LiveTabletInfo { name, width_mm: 0.0, height_mm: 0.0, battery: None })
                .collect()
        })
        .unwrap_or_default()
}

fn screens() -> Vec<(String, String)> {
    let Ok(out) = Command::new("favor-ctl").arg("outputs").output() else { return Vec::new() };
    crate::display::parse(&String::from_utf8_lossy(&out.stdout))
        .unwrap_or_default()
        .into_iter()
        .filter(|o| o.enabled)
        .map(|o| {
            let model = format!("{} {}", o.make, o.model).trim().to_string();
            let label = if model.is_empty() { o.name.clone() } else { format!("{model} ({})", o.name) };
            (o.name, label)
        })
        .collect()
}

fn action_index_exact(table: &[(&str, &str, &str, &str)], value: &str) -> Option<i32> {
    let v = value.trim();
    if v.is_empty() {
        return Some(0);
    }
    table
        .iter()
        .position(|(key, _, _, _)| key.eq_ignore_ascii_case(v))
        .map(|i| i as i32)
}

fn action_index(table: &[(&str, &str, &str, &str)], value: &str) -> i32 {
    action_index_exact(table, value).unwrap_or(0)
}

fn action_labels(table: &[(&str, &str, &str, &str)], lang: &str) -> ModelRc<SharedString> {
    let items: Vec<SharedString> = table
        .iter()
        .map(|(_, ru, en, uk)| favor_config::i18n::pick_in(lang, ru, en, uk).into())
        .collect();
    ModelRc::new(VecModel::from(items))
}

fn format_custom_badge(spec: &str, lang: &str) -> String {
    let clean = spec.strip_prefix("key:").or_else(|| spec.strip_prefix("KEY:")).unwrap_or(spec);
    let prefix = favor_config::i18n::pick_in(lang, "Клавиша", "Shortcut", "Клавіша");
    format!("{prefix}: {clean}")
}

fn rebuild_curve_samples(ui: &SettingsWindow, prof: &TabletProfile) {
    let samples: Vec<f32> = (0..=16)
        .map(|i| prof.pressure_curve(i as f64 / 16.0) as f32)
        .collect();
    ui.set_tablet_curve_samples(ModelRc::new(VecModel::from(samples)));
}

fn rebuild_pad_model(ui: &SettingsWindow, lang: &str) {
    let rows: Vec<TabletPadBtnRow> = STATE.with(|st| {
        let st = st.borrow();
        let count = st.visible_pad_buttons.clamp(0, PAD_BUTTON_SLOTS);
        let prefix = favor_config::i18n::pick_in(lang, "Кнопка", "Button", "Кнопка");
        (0..count)
            .map(|i| TabletPadBtnRow {
                index: i as i32,
                title: format!("{prefix} {}", i + 1).into(),
                action: st.pad_actions[i],
                custom_label: st.pad_custom[i]
                    .as_deref()
                    .map(|c| format_custom_badge(c, lang))
                    .unwrap_or_default()
                    .into(),
                active: st.last_pad_btn == i as i32,
            })
            .collect()
    });
    ui.set_tablet_pad_buttons(ModelRc::new(VecModel::from(rows)));
}

fn rebuild_app_profiles_model(ui: &SettingsWindow, prof: &TabletProfile) {
    let rows: Vec<TabletAppProfileRow> = prof
        .app_profiles
        .iter()
        .map(|(app, ov)| {
            let b1 = ov.stylus_buttons.get("1").map(String::as_str).unwrap_or("default");
            let b2 = ov.stylus_buttons.get("2").map(String::as_str).unwrap_or("default");
            TabletAppProfileRow {
                app_id: app.as_str().into(),
                btn1: action_index(BUTTON_ACTIONS, b1),
                btn2: action_index(BUTTON_ACTIONS, b2),
                smoothing: ov.smoothing.unwrap_or(prof.smoothing).clamp(0.0, 1.0) as f32,
            }
        })
        .collect();
    ui.set_tablet_app_profiles(ModelRc::new(VecModel::from(rows)));
}

fn apply_profile_to_ui(ui: &SettingsWindow, prof: &TabletProfile, lang: &str) {
    let current_screen = STATE.with(|st| {
        st.borrow()
            .screens
            .iter()
            .position(|n| *n == prof.output)
            .map(|i| i as i32 + 1)
            .unwrap_or(0)
    });
    ui.set_tablet_screen(current_screen);
    ui.set_tablet_relative_mode(prof.relative_mode);
    ui.set_tablet_relative_speed(prof.relative_speed.clamp(0.25, 3.0) as f32);
    ui.set_tablet_rotation_idx(prof.rotation_quarters() as i32);
    ui.set_tablet_aspect(prof.keep_aspect);
    ui.set_tablet_palm_rejection(prof.palm_rejection);
    ui.set_tablet_finger(prof.finger.unwrap_or_else(pen_starts_as_finger));
    ui.set_tablet_stylus_cursor(prof.stylus_cursor);
    ui.set_tablet_smoothing(prof.smoothing.clamp(0.0, 1.0) as f32);
    let (ax, ay, aw, ah) = prof.clamped_area();
    ui.set_tablet_area_x(ax as f32);
    ui.set_tablet_area_y(ay as f32);
    ui.set_tablet_area_w(aw as f32);
    ui.set_tablet_area_h(ah as f32);
    ui.set_tablet_is_calibrated(prof.is_calibrated());

    ui.set_tablet_pressure(prof.pressure.clamp(-2, 2) as f32);
    ui.set_tablet_pressure_threshold(prof.pressure_threshold.clamp(0.0, 0.4) as f32);
    let custom = prof.uses_custom_curve();
    ui.set_tablet_custom_curve(custom);
    let [_, y1, _, y2] = prof.pressure_curve_points;
    ui.set_tablet_curve_softness(if custom { y1.clamp(0.0, 1.0) as f32 } else { 0.25 });
    ui.set_tablet_curve_firmness(if custom { y2.clamp(0.0, 1.0) as f32 } else { 0.75 });
    rebuild_curve_samples(ui, prof);

    let b1 = prof.stylus_buttons.get("1").map(String::as_str).unwrap_or("default");
    let b2 = prof.stylus_buttons.get("2").map(String::as_str).unwrap_or("default");
    match action_index_exact(BUTTON_ACTIONS, b1) {
        Some(i) => {
            ui.set_tablet_stylus_btn1(i);
            ui.set_tablet_stylus_btn1_custom("".into());
            STATE.with(|st| st.borrow_mut().stylus_custom[0] = None);
        }
        None => {
            ui.set_tablet_stylus_btn1(0);
            ui.set_tablet_stylus_btn1_custom(format_custom_badge(b1, lang).into());
            STATE.with(|st| st.borrow_mut().stylus_custom[0] = Some(b1.to_string()));
        }
    }
    match action_index_exact(BUTTON_ACTIONS, b2) {
        Some(i) => {
            ui.set_tablet_stylus_btn2(i);
            ui.set_tablet_stylus_btn2_custom("".into());
            STATE.with(|st| st.borrow_mut().stylus_custom[1] = None);
        }
        None => {
            ui.set_tablet_stylus_btn2(0);
            ui.set_tablet_stylus_btn2_custom(format_custom_badge(b2, lang).into());
            STATE.with(|st| st.borrow_mut().stylus_custom[1] = Some(b2.to_string()));
        }
    }

    STATE.with(|st| {
        let mut st = st.borrow_mut();
        for i in 0..PAD_BUTTON_SLOTS {
            let v = prof.pad_buttons.get(&i.to_string()).map(String::as_str).unwrap_or("default");
            match action_index_exact(BUTTON_ACTIONS, v) {
                Some(idx) => {
                    st.pad_actions[i] = idx;
                    st.pad_custom[i] = None;
                }
                None => {
                    st.pad_actions[i] = 0;
                    st.pad_custom[i] = Some(v.to_string());
                }
            }
        }
    });
    rebuild_pad_model(ui, lang);
    rebuild_app_profiles_model(ui, prof);

    ui.set_tablet_ring_cw(action_index(PULSE_ACTIONS, &prof.pad_ring_cw));
    ui.set_tablet_ring_ccw(action_index(PULSE_ACTIONS, &prof.pad_ring_ccw));
    ui.set_tablet_strip_up(action_index(PULSE_ACTIONS, &prof.pad_strip_up));
    ui.set_tablet_strip_down(action_index(PULSE_ACTIONS, &prof.pad_strip_down));
}

fn read_profile_from_ui(ui: &SettingsWindow, target: &mut TabletProfile) {
    let i = ui.get_tablet_screen();
    if i == 0 {
        // A screen that is unplugged right now shows as "All screens"; the choice is kept.
        if STATE.with(|st| st.borrow().screens.contains(&target.output)) {
            target.output.clear();
        }
    } else if let Some(n) = STATE.with(|st| st.borrow().screens.get(i as usize - 1).cloned()) {
        target.output = n;
    }
    target.relative_mode = ui.get_tablet_relative_mode();
    target.relative_speed = f64::from(ui.get_tablet_relative_speed()).clamp(0.25, 3.0);
    let rot_q = ui.get_tablet_rotation_idx().clamp(0, 3) as u16;
    target.rotation = rot_q * 90;
    target.left_handed = target.rotation == 180;
    target.keep_aspect = ui.get_tablet_aspect();
    target.palm_rejection = ui.get_tablet_palm_rejection();
    // Not chosen yet: other settings of the page leave it so.
    let finger = ui.get_tablet_finger();
    if target.finger.is_some() || finger != pen_starts_as_finger() {
        target.finger = Some(finger);
    }
    target.stylus_cursor = ui.get_tablet_stylus_cursor();
    target.smoothing = f64::from(ui.get_tablet_smoothing()).clamp(0.0, 1.0);

    let aw = f64::from(ui.get_tablet_area_w()).clamp(0.1, 1.0);
    let ah = f64::from(ui.get_tablet_area_h()).clamp(0.1, 1.0);
    target.area_w = aw;
    target.area_h = ah;
    target.area_x = f64::from(ui.get_tablet_area_x()).clamp(0.0, 1.0 - aw);
    target.area_y = f64::from(ui.get_tablet_area_y()).clamp(0.0, 1.0 - ah);

    target.pressure = (ui.get_tablet_pressure().round() as i32).clamp(-2, 2);
    target.pressure_threshold = f64::from(ui.get_tablet_pressure_threshold()).clamp(0.0, 0.4);
    if ui.get_tablet_custom_curve() {
        let y1 = f64::from(ui.get_tablet_curve_softness()).clamp(0.0, 1.0);
        let y2 = f64::from(ui.get_tablet_curve_firmness()).clamp(0.0, 1.0);
        let [x1, _, x2, _] = if target.uses_custom_curve() { target.pressure_curve_points } else { [0.25, 0.0, 0.75, 0.0] };
        target.pressure_curve_points = [x1, y1, x2, y2];
    } else {
        target.pressure_curve_points = [0.0, 0.0, 1.0, 1.0];
    }
    rebuild_curve_samples(ui, target);

    let pick_btn = |idx: i32| -> &'static str {
        BUTTON_ACTIONS
            .get(idx.clamp(0, BUTTON_ACTIONS.len() as i32 - 1) as usize)
            .map(|x| x.0)
            .unwrap_or("default")
    };
    let set_opt = |map: &mut std::collections::BTreeMap<String, String>, key: &str, val: &str| {
        if val == "default" {
            map.remove(key);
        } else {
            map.insert(key.to_string(), val.to_string());
        }
    };

    STATE.with(|st| {
        let mut st = st.borrow_mut();
        let b1_idx = ui.get_tablet_stylus_btn1();
        if b1_idx != 0 {
            st.stylus_custom[0] = None;
            ui.set_tablet_stylus_btn1_custom("".into());
            set_opt(&mut target.stylus_buttons, "1", pick_btn(b1_idx));
        } else if let Some(ref c) = st.stylus_custom[0] {
            set_opt(&mut target.stylus_buttons, "1", c);
        } else {
            set_opt(&mut target.stylus_buttons, "1", "default");
        }

        let b2_idx = ui.get_tablet_stylus_btn2();
        if b2_idx != 0 {
            st.stylus_custom[1] = None;
            ui.set_tablet_stylus_btn2_custom("".into());
            set_opt(&mut target.stylus_buttons, "2", pick_btn(b2_idx));
        } else if let Some(ref c) = st.stylus_custom[1] {
            set_opt(&mut target.stylus_buttons, "2", c);
        } else {
            set_opt(&mut target.stylus_buttons, "2", "default");
        }

        for idx in 0..PAD_BUTTON_SLOTS {
            if st.pad_actions[idx] != 0 {
                st.pad_custom[idx] = None;
                set_opt(&mut target.pad_buttons, &idx.to_string(), pick_btn(st.pad_actions[idx]));
            } else if let Some(ref c) = st.pad_custom[idx] {
                set_opt(&mut target.pad_buttons, &idx.to_string(), c);
            } else {
                set_opt(&mut target.pad_buttons, &idx.to_string(), "default");
            }
        }
    });

    // An action the lists do not know (written by hand) stays until another one is chosen.
    let pulse = |value: &mut String, idx: i32| {
        if action_index(PULSE_ACTIONS, value) != idx {
            let last = PULSE_ACTIONS.len() as i32 - 1;
            *value = PULSE_ACTIONS[idx.clamp(0, last) as usize].0.to_string();
        }
    };
    pulse(&mut target.pad_ring_cw, ui.get_tablet_ring_cw());
    pulse(&mut target.pad_ring_ccw, ui.get_tablet_ring_ccw());
    pulse(&mut target.pad_strip_up, ui.get_tablet_strip_up());
    pulse(&mut target.pad_strip_down, ui.get_tablet_strip_down());
}

fn mutate_active_profile<F: FnOnce(&mut TabletProfile)>(s: &mut Settings, f: F) {
    let active_key = STATE.with(|st| st.borrow().selected_device.clone());
    if let Some(dev) = active_key {
        let prof = s.tablet.profile_mut_for(&dev);
        f(prof);
    } else {
        let mut prof = s.tablet.as_profile();
        f(&mut prof);
        s.tablet.apply_global_profile(&prof);
    }
}

/// Converts a Slint `KeyEvent` into a normalized `key:<Combo>` string accepted by `favor-config`.
pub fn format_recorded_combo(text: &str, ctrl: bool, alt: bool, shift: bool, meta: bool) -> Option<String> {
    let key = match text {
        " " => "Space".to_string(),
        "\t" => "Tab".to_string(),
        "\n" | "\r" => "Enter".to_string(),
        "\u{0008}" => "Backspace".to_string(),
        "\u{007f}" => "Delete".to_string(),
        s if crate::keyboard::key_from_text(s).is_some_and(|n| n.len() > 1) && !s.is_ascii() && s.starts_with(|c| c >= '\u{f700}') => {
            crate::keyboard::key_from_text(s)?.to_string()
        }
        s if s.chars().count() == 1 => {
            // The key's place, not its letter: Ctrl+Z on a Cyrillic layout is still Ctrl+Z.
            let ch = crate::keyboard::latin_char(s.chars().next()?)?;
            if ch.is_ascii_control() {
                return None;
            }
            if ch.is_ascii_alphabetic() {
                ch.to_ascii_uppercase().to_string()
            } else {
                ch.to_string()
            }
        }
        other => other.trim().to_string(),
    };
    let mut parts: Vec<String> = Vec::new();
    if ctrl { parts.push("Ctrl".into()); }
    if alt { parts.push("Alt".into()); }
    if shift { parts.push("Shift".into()); }
    if meta { parts.push("Super".into()); }
    if !key.is_empty() {
        parts.push(key);
    }
    if parts.is_empty() {
        return None;
    }
    let combo = parts.join("+");
    parse_key_combo_evdev(&combo)?;
    Some(format!("key:{combo}"))
}

pub const SECTION: i32 = 25;

/// Fills the page. It asks the compositor and lists the screens, so only while it is shown: the
/// page itself calls it when it opens.
pub fn load(ui: &SettingsWindow, s: &Settings) {
    if ui.get_section() != SECTION {
        return;
    }
    let lang = s.locale.language.as_str();
    let tablets = connected_tablets();
    let connected = !tablets.is_empty();
    ui.set_tablet_connected(connected);

    let battery = tablets.iter().find_map(|t| t.battery).map(i32::from).unwrap_or(-1);
    ui.set_tablet_battery_percent(battery);

    if connected {
        let titles: Vec<String> = tablets.iter().map(|t| t.name.clone()).collect();
        ui.set_tablet_status_title(titles.join(", ").into());
        let dims: Vec<String> = tablets
            .iter()
            .filter(|t| t.width_mm > 1.0 && t.height_mm > 1.0)
            .map(|t| format!("{:.0} × {:.0} mm", t.width_mm, t.height_mm))
            .collect();
        let sub = if dims.is_empty() {
            favor_config::i18n::pick_in(
                lang,
                "Планшет подключён и готов к работе",
                "Tablet connected and ready",
                "Планшет підключено й готово до роботи",
            )
            .to_string()
        } else {
            format!(
                "{} · {}",
                favor_config::i18n::pick_in(lang, "Подключён", "Connected", "Підключено"),
                dims.join(", ")
            )
        };
        ui.set_tablet_status_subtitle(sub.into());
    } else {
        ui.set_tablet_status_title(
            favor_config::i18n::pick_in(
                lang,
                "Графический планшет не подключён",
                "No graphics tablet connected",
                "Графічний планшет не підключено",
            )
            .into(),
        );
        ui.set_tablet_status_subtitle(
            favor_config::i18n::pick_in(
                lang,
                "Подключите планшет по USB или Bluetooth; параметры сохранятся как профиль по умолчанию",
                "Connect a tablet via USB or Bluetooth; settings are saved as the default profile",
                "Підключіть планшет через USB або Bluetooth; параметри збережуться як типовий профіль",
            )
            .into(),
        );
    }

    let mut keys: Vec<Option<String>> = vec![None];
    let mut labels: Vec<SharedString> = vec![favor_config::i18n::pick_in(
        lang,
        "По умолчанию (все планшеты)",
        "Default (all tablets)",
        "Типово (усі планшети)",
    )
    .into()];
    for t in &tablets {
        if !keys.iter().any(|k| k.as_deref() == Some(t.name.as_str())) {
            keys.push(Some(t.name.clone()));
            labels.push(t.name.as_str().into());
        }
    }
    for saved in s.tablet.devices.keys() {
        if !keys.iter().any(|k| k.as_deref() == Some(saved.as_str())) {
            keys.push(Some(saved.clone()));
            labels.push(saved.as_str().into());
        }
    }

    let selected_idx = STATE.with(|st| {
        let mut st = st.borrow_mut();
        st.device_keys = keys.clone();
        if let Some(ref cur) = st.selected_device {
            if let Some(pos) = keys.iter().position(|k| k.as_deref() == Some(cur.as_str())) {
                return pos as i32;
            }
        }
        if tablets.len() == 1 && s.tablet.devices.contains_key(&tablets[0].name) {
            st.selected_device = Some(tablets[0].name.clone());
            1
        } else {
            st.selected_device = None;
            0
        }
    });
    ui.set_tablet_devices(ModelRc::new(VecModel::from(labels)));
    ui.set_tablet_device_idx(selected_idx);

    let sc = screens();
    let mut screen_items: Vec<SharedString> = vec![favor_config::i18n::pick_in(
        lang,
        "Все экраны",
        "All screens",
        "Усі екрани",
    )
    .into()];
    screen_items.extend(sc.iter().map(|(_, l)| SharedString::from(l.as_str())));
    ui.set_tablet_screens(ModelRc::new(VecModel::from(screen_items)));
    STATE.with(|st| st.borrow_mut().screens = sc.into_iter().map(|(n, _)| n).collect());

    ui.set_tablet_action_labels(action_labels(BUTTON_ACTIONS, lang));
    ui.set_tablet_pulse_labels(action_labels(PULSE_ACTIONS, lang));

    let active_key = STATE.with(|st| st.borrow().selected_device.clone());
    // Auto-detect ExpressKey count, ring/strip presence, and pen display status via libwacom.
    let hw_name = active_key
        .as_deref()
        .or_else(|| tablets.first().map(|t| t.name.as_str()));
    apply_hw_metadata(ui, hw_name);

    let prof = s.tablet.profile_for(active_key.as_deref());
    apply_profile_to_ui(ui, &prof, lang);
}

/// Takes the page's values, only while it is the page being changed: another page's change must not
/// write tablet settings that were never shown here.
pub fn store(ui: &SettingsWindow, s: &mut Settings) {
    if ui.get_section() != SECTION {
        return;
    }
    mutate_active_profile(s, |prof| read_profile_from_ui(ui, prof));
}

pub fn relabel(ui: &SettingsWindow, s: &Settings, lang: &str) {
    let mut copy = s.clone();
    copy.locale.language = lang.to_string();
    load(ui, &copy);
}

pub fn wire(ui: &SettingsWindow, settings: Rc<RefCell<Settings>>, root: PathBuf) {
    // Device profile selection changed
    {
        let weak = ui.as_weak();
        let s = settings.clone();
        ui.on_tablet_device_selected(move |idx| {
            let Some(ui) = weak.upgrade() else { return };
            let key = STATE.with(|st| {
                let mut st = st.borrow_mut();
                let k = st.device_keys.get(idx.max(0) as usize).cloned().flatten();
                st.selected_device = k.clone();
                k
            });
            apply_hw_metadata(&ui, key.as_deref());
            let s = s.borrow();
            let prof = s.tablet.profile_for(key.as_deref());
            apply_profile_to_ui(&ui, &prof, &s.locale.language);
        });
    }

    // Refresh connected tablets, battery & monitors
    {
        let weak = ui.as_weak();
        let s = settings.clone();
        ui.on_tablet_refresh(move || {
            let Some(ui) = weak.upgrade() else { return };
            load(&ui, &s.borrow());
            POLL_TIMER.with(|t| {
                if let Some(t) = t.borrow().as_ref() {
                    t.restart();
                }
            });
        });
    }

    // Export / import tablet profiles via native FilePicker
    {
        let weak = ui.as_weak();
        ui.on_tablet_export_profiles(move || {
            let Some(ui) = weak.upgrade() else { return };
            ui.set_pk_places(ModelRc::new(VecModel::from(crate::vpn::places(&ui))));
            ui.set_tablet_pick_save(true);
            ui.set_tpk_name("favor-tablet-profiles.toml".into());
            let dir = favor_config::user_home();
            tpk_show(&ui, &dir);
            ui.set_tablet_picking(true);
        });
    }
    {
        let weak = ui.as_weak();
        ui.on_tablet_import_profiles(move || {
            let Some(ui) = weak.upgrade() else { return };
            ui.set_pk_places(ModelRc::new(VecModel::from(crate::vpn::places(&ui))));
            ui.set_tablet_pick_save(false);
            ui.set_tpk_name("".into());
            let dir = favor_config::user_home();
            tpk_show(&ui, &dir);
            ui.set_tablet_picking(true);
        });
    }
    {
        let weak = ui.as_weak();
        ui.on_tpk_go(move |p| {
            if let Some(ui) = weak.upgrade() {
                tpk_show(&ui, std::path::Path::new(p.as_str()));
            }
        });
    }
    {
        let weak = ui.as_weak();
        ui.on_tpk_up(move || {
            let Some(ui) = weak.upgrade() else { return };
            let parent = TPK.with(|c| c.borrow().0.parent().map(std::path::Path::to_path_buf));
            if let Some(p) = parent {
                tpk_show(&ui, &p);
            }
        });
    }
    {
        let weak = ui.as_weak();
        ui.on_tpk_open(move |i| {
            let Some(ui) = weak.upgrade() else { return };
            let entry = TPK.with(|c| {
                let b = c.borrow();
                b.1.get(i.max(0) as usize).map(|e| (b.0.join(&e.name), e.is_dir, e.name.clone()))
            });
            if let Some((path, is_dir, name)) = entry {
                if is_dir {
                    tpk_show(&ui, &path);
                } else {
                    ui.set_tpk_name(name.into());
                    ui.invoke_tpk_accept();
                }
            }
        });
    }
    {
        let weak = ui.as_weak();
        let s = settings.clone();
        let root = root.clone();
        ui.on_tpk_accept(move || {
            let Some(ui) = weak.upgrade() else { return };
            let save_mode = ui.get_tablet_pick_save();
            let dir = TPK.with(|c| c.borrow().0.clone());
            let chosen_path = if save_mode {
                let mut name = ui.get_tpk_name().trim().to_string();
                if name.is_empty() {
                    name = "favor-tablet-profiles.toml".to_string();
                }
                if !name.ends_with(".toml") && !name.ends_with(".json") {
                    name.push_str(".toml");
                }
                dir.join(name)
            } else {
                let sel = ui.get_tpk_selected();
                let from_sel = TPK.with(|c| {
                    let b = c.borrow();
                    b.1.get(sel.max(0) as usize)
                        .filter(|e| !e.is_dir)
                        .map(|e| b.0.join(&e.name))
                });
                let typed = ui.get_tpk_name().trim().to_string();
                match from_sel {
                    Some(p) => p,
                    None if !typed.is_empty() => dir.join(typed),
                    None => return,
                }
            };
            ui.set_tablet_picking(false);

            let lang = s.borrow().locale.language.clone();
            if save_mode {
                let mut s_mut = s.borrow_mut();
                store(&ui, &mut s_mut);
                let res = export_profiles_to_path(&s_mut.tablet, &chosen_path);
                drop(s_mut);
                match res {
                    Ok(()) => {
                        let fname = chosen_path.file_name().and_then(|n| n.to_str()).unwrap_or("file");
                        let msg = format!(
                            "{}: {fname}",
                            favor_config::i18n::pick_in(&lang, "Сохранено", "Exported", "Збережено")
                        );
                        ui.set_tablet_backup_status(msg.into());
                    }
                    Err(e) => ui.set_tablet_backup_status(format!("Error: {e}").into()),
                }
            } else {
                match import_profiles_from_path(&chosen_path) {
                    Ok(imported) => {
                        let count = imported.devices.len() + 1;
                        let mut s_mut = s.borrow_mut();
                        s_mut.tablet = imported;
                        let _ = s_mut.save(&root);
                        let copy = s_mut.clone();
                        drop(s_mut);
                        load(&ui, &copy);
                        let msg = format!(
                            "{} ({count})",
                            favor_config::i18n::pick_in(&lang, "Профили импортированы", "Profiles imported", "Профілі імпортовано")
                        );
                        ui.set_tablet_backup_status(msg.into());
                    }
                    Err(e) => ui.set_tablet_backup_status(format!("Error: {e}").into()),
                }
            }
        });
    }

    // Reset active area / apply area presets (0=100%, 1=75%, 2=50%, 3=1:1 centered)
    {
        let weak = ui.as_weak();
        ui.on_tablet_reset_area(move || {
            let Some(ui) = weak.upgrade() else { return };
            ui.set_tablet_area_x(0.0);
            ui.set_tablet_area_y(0.0);
            ui.set_tablet_area_w(1.0);
            ui.set_tablet_area_h(1.0);
            ui.invoke_changed();
        });
    }
    {
        let weak = ui.as_weak();
        ui.on_tablet_apply_area_preset(move |preset| {
            let Some(ui) = weak.upgrade() else { return };
            let (ax, ay, aw, ah) = match preset {
                1 => (0.125, 0.125, 0.75, 0.75),
                2 => (0.25, 0.25, 0.5, 0.5),
                3 => (0.18, 0.0, 0.64, 1.0),
                _ => (0.0, 0.0, 1.0, 1.0),
            };
            ui.set_tablet_area_x(ax);
            ui.set_tablet_area_y(ay);
            ui.set_tablet_area_w(aw);
            ui.set_tablet_area_h(ah);
            ui.invoke_changed();
        });
    }

    {
        let weak = ui.as_weak();
        let s = settings.clone();
        let root = root.clone();
        ui.on_tablet_reset_calibration(move || {
            let Some(ui) = weak.upgrade() else { return };
            let mut s_mut = s.borrow_mut();
            mutate_active_profile(&mut s_mut, |p| p.calibration = IDENTITY_CALIBRATION);
            let _ = s_mut.save(&root);
            ui.set_tablet_is_calibrated(false);
        });
    }

    ui.on_show_gestures(|| {
        let _ = ipc_query("tablet-gestures");
    });

    ui.on_tablet_connect_pen(|| {
        let _ = ipc_query("pen-connect");
    });

    // The compositor shows the calibration over the whole screen of the pen.
    {
        let weak = ui.as_weak();
        ui.on_tablet_calibrate(move || {
            let Some(ui) = weak.upgrade() else { return };
            let device = STATE.with(|st| st.borrow().selected_device.clone()).unwrap_or_default();
            let ok = ipc_query(&format!("tablet-calibrate {device}")).is_some();
            ui.set_tablet_calibration_error(!ok);
            STATE.with(|st| st.borrow_mut().calibrating = ok);
        });
    }

    // Interactive sketch test canvas
    {
        let weak = ui.as_weak();
        ui.on_tablet_canvas_draw(move |x, y, pressure| {
            let Some(ui) = weak.upgrade() else { return };
            let radius = 1.5 + pressure.clamp(0.0, 1.0) * 7.5;
            let model = STATE.with(|st| {
                let mut st = st.borrow_mut();
                if let Some(last) = st.canvas_dots.last() {
                    if (last.x - x).hypot(last.y - y) < 0.008 {
                        return None;
                    }
                }
                if st.canvas_dots.len() >= MAX_CANVAS_DOTS {
                    st.canvas_dots.remove(0);
                }
                st.canvas_dots.push(TabletStrokeDot { x, y, radius });
                Some(ModelRc::new(VecModel::from(st.canvas_dots.clone())))
            });
            if let Some(m) = model {
                ui.set_tablet_test_dots(m);
            }
        });
    }
    {
        let weak = ui.as_weak();
        ui.on_tablet_canvas_clear(move || {
            let Some(ui) = weak.upgrade() else { return };
            STATE.with(|st| st.borrow_mut().canvas_dots.clear());
            ui.set_tablet_test_dots(ModelRc::new(VecModel::from(Vec::<TabletStrokeDot>::new())));
        });
    }

    // ExpressKey pad button combo changed
    {
        let weak = ui.as_weak();
        let s = settings.clone();
        let root = root.clone();
        ui.on_tablet_pad_button_changed(move |btn_idx, act_idx| {
            let Some(ui) = weak.upgrade() else { return };
            STATE.with(|st| {
                let mut st = st.borrow_mut();
                if let Some(slot) = st.pad_actions.get_mut(btn_idx.max(0) as usize) {
                    *slot = act_idx;
                }
                if let Some(cust) = st.pad_custom.get_mut(btn_idx.max(0) as usize) {
                    *cust = None;
                }
            });
            let mut s_mut = s.borrow_mut();
            store(&ui, &mut s_mut);
            let lang = s_mut.locale.language.clone();
            if let Err(e) = s_mut.save(&root) {
                eprintln!("favor-settings: cannot save tablet pad binding: {e}");
            }
            drop(s_mut);
            rebuild_pad_model(&ui, &lang);
        });
    }

    // Custom key combination recorder for stylus buttons & ExpressKeys
    {
        let weak = ui.as_weak();
        ui.on_tablet_start_record_slot(move |slot| {
            let Some(ui) = weak.upgrade() else { return };
            let cur = ui.get_tablet_recording_slot();
            if cur == slot {
                ui.set_tablet_recording_slot("".into());
            } else {
                ui.set_tablet_recording_slot(slot);
            }
        });
    }
    {
        let weak = ui.as_weak();
        let s = settings.clone();
        let root = root.clone();
        ui.on_tablet_key_recorded(move |slot, text, ctrl, alt, shift, meta| {
            let Some(ui) = weak.upgrade() else { return };
            let Some(spec) = format_recorded_combo(&text, ctrl, alt, shift, meta) else {
                return;
            };
            ui.set_tablet_recording_slot("".into());
            let mut s_mut = s.borrow_mut();
            let lang = s_mut.locale.language.clone();
            if slot == "stylus:1" {
                mutate_active_profile(&mut s_mut, |p| {
                    p.stylus_buttons.insert("1".into(), spec.clone());
                });
            } else if slot == "stylus:2" {
                mutate_active_profile(&mut s_mut, |p| {
                    p.stylus_buttons.insert("2".into(), spec.clone());
                });
            } else if let Some(idx_s) = slot.strip_prefix("pad:") {
                mutate_active_profile(&mut s_mut, |p| {
                    p.pad_buttons.insert(idx_s.to_string(), spec.clone());
                });
            }
            if let Err(e) = s_mut.save(&root) {
                eprintln!("favor-settings: cannot save recorded tablet shortcut: {e}");
            }
            let active_key = STATE.with(|st| st.borrow().selected_device.clone());
            let prof = s_mut.tablet.profile_for(active_key.as_deref());
            drop(s_mut);
            apply_profile_to_ui(&ui, &prof, &lang);
        });
    }

    // Per-application profiles (add / update / remove)
    {
        let weak = ui.as_weak();
        let s = settings.clone();
        let root = root.clone();
        ui.on_tablet_add_app_profile(move |preset_idx| {
            let Some(ui) = weak.upgrade() else { return };
            let (app, b1, b2, sm) = APP_PRESETS
                .get(preset_idx.clamp(0, APP_PRESETS.len() as i32 - 1) as usize)
                .copied()
                .unwrap_or(APP_PRESETS[0]);
            let mut s_mut = s.borrow_mut();
            mutate_active_profile(&mut s_mut, |p| {
                p.app_profiles.entry(app.to_string()).or_insert_with(|| {
                    let mut ov = TabletAppOverride::default();
                    ov.stylus_buttons.insert("1".into(), b1.into());
                    ov.stylus_buttons.insert("2".into(), b2.into());
                    ov.smoothing = Some(sm);
                    ov
                });
            });
            let _ = s_mut.save(&root);
            let active_key = STATE.with(|st| st.borrow().selected_device.clone());
            let prof = s_mut.tablet.profile_for(active_key.as_deref());
            drop(s_mut);
            rebuild_app_profiles_model(&ui, &prof);
        });
    }
    {
        let weak = ui.as_weak();
        let s = settings.clone();
        let root = root.clone();
        ui.on_tablet_add_custom_app_profile(move |raw_id| {
            let Some(ui) = weak.upgrade() else { return };
            let app = raw_id.trim().to_ascii_lowercase();
            if app.is_empty() {
                return;
            }
            let mut s_mut = s.borrow_mut();
            mutate_active_profile(&mut s_mut, |p| {
                p.app_profiles.entry(app).or_default();
            });
            let _ = s_mut.save(&root);
            let active_key = STATE.with(|st| st.borrow().selected_device.clone());
            let prof = s_mut.tablet.profile_for(active_key.as_deref());
            drop(s_mut);
            rebuild_app_profiles_model(&ui, &prof);
        });
    }
    {
        let weak = ui.as_weak();
        let s = settings.clone();
        let root = root.clone();
        ui.on_tablet_update_app_profile(move |app, b1, b2, sm| {
            let Some(ui) = weak.upgrade() else { return };
            let mut s_mut = s.borrow_mut();
            mutate_active_profile(&mut s_mut, |p| {
                let ov = p.app_profiles.entry(app.to_string()).or_default();
                for (slot, idx) in [("1", b1), ("2", b2)] {
                    let now = ov.stylus_buttons.get(slot).map(String::as_str).unwrap_or("default");
                    if action_index(BUTTON_ACTIONS, now) == idx {
                        continue;
                    }
                    // Without an entry the button does what the tablet's own profile says.
                    match BUTTON_ACTIONS.get(idx.max(0) as usize).map(|x| x.0) {
                        Some(a) if a != "default" => ov.stylus_buttons.insert(slot.into(), a.into()),
                        _ => ov.stylus_buttons.remove(slot),
                    };
                }
                ov.smoothing = Some(f64::from(sm).clamp(0.0, 1.0));
            });
            let _ = s_mut.save(&root);
            let active_key = STATE.with(|st| st.borrow().selected_device.clone());
            let prof = s_mut.tablet.profile_for(active_key.as_deref());
            drop(s_mut);
            rebuild_app_profiles_model(&ui, &prof);
        });
    }
    {
        let weak = ui.as_weak();
        let s = settings.clone();
        let root = root.clone();
        ui.on_tablet_remove_app_profile(move |app| {
            let Some(ui) = weak.upgrade() else { return };
            let mut s_mut = s.borrow_mut();
            mutate_active_profile(&mut s_mut, |p| {
                p.app_profiles.remove(app.as_str());
            });
            let _ = s_mut.save(&root);
            let active_key = STATE.with(|st| st.borrow().selected_device.clone());
            let prof = s_mut.tablet.profile_for(active_key.as_deref());
            drop(s_mut);
            rebuild_app_profiles_model(&ui, &prof);
        });
    }

    // Lightweight live telemetry timer: ONLY queries compositor IPC when section 25 is active!
    let timer = Timer::default();
    let weak = ui.as_weak();
    let s_poll = settings;
    let root_poll = root;
    let own_pen = favor_config::board::has_bluetooth_pen();
    let asked = std::cell::Cell::new(None::<std::time::Instant>);
    timer.start(TimerMode::Repeated, Duration::from_millis(50), move || {
        let Some(ui) = weak.upgrade() else { return };
        if ui.get_section() != SECTION && !STATE.with(|st| st.borrow().calibrating) {
            // Opening the page starts it again.
            POLL_TIMER.with(|t| {
                if let Some(t) = t.borrow().as_ref() {
                    t.stop();
                }
            });
            return;
        }
        if own_pen && asked.get().is_none_or(|t| t.elapsed() >= Duration::from_secs(3)) {
            asked.set(Some(std::time::Instant::now()));
            let weak = ui.as_weak();
            std::thread::spawn(move || {
                let wanted = !favor_sys::pen_link::is_paired();
                let _ = weak.upgrade_in_event_loop(move |ui| ui.set_tablet_pen_wanted(wanted));
            });
        }
        let Some(raw) = ipc_query("tablet-state") else { return };
        let Ok(st) = serde_json::from_str::<LiveTabletState>(&raw) else { return };
        // The calibration ended: the compositor may have saved a new correction.
        if STATE.with(|c| std::mem::replace(&mut c.borrow_mut().calibrating, st.calibrating)) && !st.calibrating {
            s_poll.borrow_mut().tablet = Settings::load(&root_poll).tablet;
            load(&ui, &s_poll.borrow());
        }
        ui.set_tablet_live_proximity(st.in_proximity);
        ui.set_tablet_live_tip_down(st.tip_down);
        ui.set_tablet_live_tool(st.tool.into());
        ui.set_tablet_live_x(st.x.clamp(0.0, 1.0) as f32);
        ui.set_tablet_live_y(st.y.clamp(0.0, 1.0) as f32);
        ui.set_tablet_live_pressure(st.pressure.clamp(0.0, 1.0) as f32);
        ui.set_tablet_live_raw_pressure(st.raw_pressure.clamp(0.0, 1.0) as f32);
        ui.set_tablet_live_tilt_x(st.tilt_x as f32);
        ui.set_tablet_live_tilt_y(st.tilt_y as f32);
        ui.set_tablet_live_ring_mode(
            favor_config::tablet_label(&s_poll.borrow().locale.language, &st.ring_mode_name).into(),
        );

        let new_pad = st.last_pad_button.map(|b| b as i32).unwrap_or(-1);
        let pad_changed = STATE.with(|cell| {
            let mut c = cell.borrow_mut();
            if c.last_pad_btn != new_pad {
                c.last_pad_btn = new_pad;
                true
            } else {
                false
            }
        });
        ui.set_tablet_live_last_pad_button(new_pad);
        if pad_changed {
            let lang = s_poll.borrow().locale.language.clone();
            rebuild_pad_model(&ui, &lang);
        }
    });
    POLL_TIMER.with(|cell| *cell.borrow_mut() = Some(timer));
}

pub fn demo_data(ui: &SettingsWindow, lang: &str) {
    ui.set_tablet_connected(true);
    ui.set_tablet_pen_wanted(true);
    ui.set_tablet_battery_percent(86);
    ui.set_tablet_status_title("XP-PEN Artist 22R Pro".into());
    ui.set_tablet_status_subtitle("Подключён · 476 × 268 mm".into());
    ui.set_tablet_devices(ModelRc::new(VecModel::from(vec![
        SharedString::from(favor_config::i18n::pick_in(
            lang,
            "По умолчанию (все планшеты)",
            "Default (all tablets)",
            "Типово (усі планшети)",
        )),
        "XP-PEN Artist 22R Pro".into(),
    ])));
    ui.set_tablet_device_idx(1);
    ui.set_tablet_screens(ModelRc::new(VecModel::from(vec![
        SharedString::from("Все экраны"),
        "LG ULTRAGEAR (DP-1)".into(),
        "XP-PEN Artist 22R (HDMI-A-1)".into(),
    ])));
    ui.set_tablet_screen(2);
    ui.set_tablet_pressure(1.0);
    ui.set_tablet_smoothing(0.25);
    ui.set_tablet_area_x(0.05);
    ui.set_tablet_area_y(0.05);
    ui.set_tablet_area_w(0.9);
    ui.set_tablet_area_h(0.9);
    ui.set_tablet_live_proximity(true);
    ui.set_tablet_live_tip_down(true);
    ui.set_tablet_live_tool("pen".into());
    ui.set_tablet_live_x(0.62);
    ui.set_tablet_live_y(0.44);
    ui.set_tablet_live_pressure(0.68);
    ui.set_tablet_live_raw_pressure(0.55);
    ui.set_tablet_live_tilt_x(14.0);
    ui.set_tablet_live_tilt_y(-8.0);
    ui.set_tablet_live_ring_mode("Brush size".into());
    ui.set_tablet_action_labels(action_labels(BUTTON_ACTIONS, lang));
    ui.set_tablet_pulse_labels(action_labels(PULSE_ACTIONS, lang));
    STATE.with(|st| st.borrow_mut().visible_pad_buttons = 6);
    rebuild_curve_samples(ui, &TabletProfile::default());
    rebuild_pad_model(ui, lang);
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn pen_devices_once_per_tablet() {
        let text = "I: Bus=0003 Vendor=28bd Product=0913 Version=0100\n\
N: Name=\"UGTABLET 21.5 inch PenDisplay Pen\"\n\
B: PROP=2\n\
B: EV=1b\n\
B: KEY=1c03 0 0 0 0 0\n\
B: ABS=1000003\n\
\n\
I: Bus=0003 Vendor=28bd Product=0913 Version=0100\n\
N: Name=\"UGTABLET 21.5 inch PenDisplay Pad\"\n\
B: EV=1b\n\
B: KEY=3f 0 0 0 0 0 0\n\
\n\
I: Bus=0003 Vendor=046d Product=c52b Version=0111\n\
N: Name=\"Logitech USB Receiver\"\n\
B: EV=17\n\
B: KEY=ffff0000 0 0 0 0\n";
        assert_eq!(tablets_in_proc(text), vec!["UGTABLET 21.5 inch PenDisplay".to_string()]);
    }

    #[test]
    fn recorded_shortcut_combos_format_and_validate() {
        assert_eq!(
            format_recorded_combo("z", true, true, false, false).as_deref(),
            Some("key:Ctrl+Alt+Z")
        );
        assert_eq!(
            format_recorded_combo(" ", false, false, false, false).as_deref(),
            Some("key:Space")
        );
        assert_eq!(
            format_recorded_combo("b", false, false, false, false).as_deref(),
            Some("key:B")
        );
    }

    #[test]
    fn export_and_import_tablet_profiles_roundtrip() {
        let dir = tempfile::tempdir().unwrap();
        let mut t = Tablet {
            smoothing: 0.35,
            stylus_cursor: true,
            ..Tablet::default()
        };
        let dev = t.profile_mut_for("XP-PEN Artist 22R Pro Pen");
        dev.output = "HDMI-A-1".into();
        dev.rotation = 90;
        dev.pad_buttons.insert("0".into(), "quick_menu".into());

        // TOML roundtrip
        let toml_path = dir.path().join("backup.toml");
        export_profiles_to_path(&t, &toml_path).unwrap();
        let restored = import_profiles_from_path(&toml_path).unwrap();
        assert_eq!(restored, t);

        // JSON roundtrip
        let json_path = dir.path().join("backup.json");
        export_profiles_to_path(&t, &json_path).unwrap();
        let restored_json = import_profiles_from_path(&json_path).unwrap();
        assert_eq!(restored_json, t);
    }
}
