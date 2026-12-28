//! «Display» page. Talks to the compositor through `favor-ctl`:
//! `favor-ctl outputs` returns JSON, `favor-ctl output <name> ...` changes one setting.
//! Resolution / rate / rotation changes use trial mode (`--try 15`) with a «Keep?» countdown.
//! Backlight brightness lives on this page as well.

use crate::{MonitorLight, OutputItem, SettingsWindow};
use serde::Deserialize;
use slint::{ComponentHandle, ModelRc, SharedString, VecModel};
use std::cell::RefCell;
use std::path::PathBuf;
use std::process::Command;
use std::rc::Rc;
use favor_sys::hardware;

#[derive(Debug, Clone, Deserialize, PartialEq)]
pub struct Current {
    pub width: u32,
    pub height: u32,
    pub refresh_mhz: u32,
}

#[derive(Debug, Clone, Deserialize, PartialEq)]
pub struct Mode {
    pub width: u32,
    pub height: u32,
    pub refresh_mhz: Vec<u32>,
    #[serde(default)]
    pub preferred: bool,
}

#[derive(Debug, Clone, Deserialize, PartialEq)]
pub struct Output {
    pub name: String,
    #[serde(default)]
    pub make: String,
    #[serde(default)]
    pub model: String,
    #[serde(default)]
    pub physical_mm: (u32, u32),
    #[serde(default = "yes")]
    pub enabled: bool,
    #[serde(default)]
    pub primary: bool,
    pub current: Option<Current>,
    #[serde(default)]
    pub modes: Vec<Mode>,
    #[serde(default = "one")]
    pub scale: f64,
    #[serde(default)]
    pub transform: String,
    #[serde(default)]
    pub position: (i32, i32),
}

fn yes() -> bool {
    true
}
fn one() -> f64 {
    1.0
}

pub const SCALES: [f64; 5] = [1.0, 1.25, 1.5, 1.75, 2.0];
const TRANSFORMS: [&str; 4] = ["normal", "90", "180", "270"];

pub fn parse(json: &str) -> Result<Vec<Output>, String> {
    serde_json::from_str(json.trim()).map_err(|e| e.to_string())
}

fn gcd(mut a: u32, mut b: u32) -> u32 {
    while b != 0 {
        let r = a % b;
        a = b;
        b = r;
    }
    a.max(1)
}

/// Human-readable aspect ratio like `"16:10"`, `"16:9"`, `"21:9"`, `"4:3"`.
pub fn aspect_ratio(w: u32, h: u32) -> String {
    if w == 0 || h == 0 {
        return String::new();
    }
    match (w, h) {
        (1366, 768) | (1360, 768) => "16:9".into(),
        (2560, 1080) | (3440, 1440) | (5120, 2160) => "21:9".into(),
        _ => {
            let g = gcd(w, h);
            let rw = w / g;
            let rh = h / g;
            if rw == 8 && rh == 5 {
                "16:10".into()
            } else {
                format!("{rw}:{rh}")
            }
        }
    }
}

pub fn recommended_word(lang: &str) -> &'static str {
    favor_config::i18n::pick_in(lang, "рекомендуемое", "recommended", "рекомендовано")
}

pub fn format_resolution(m: &Mode, lang: &str) -> String {
    let ar = aspect_ratio(m.width, m.height);
    if m.preferred {
        format!("{} × {} ({ar}) · {}", m.width, m.height, recommended_word(lang))
    } else {
        format!("{} × {} ({ar})", m.width, m.height)
    }
}

fn hz(mhz: u32) -> String {
    let v = mhz as f64 / 1000.0;
    if (v - v.round()).abs() < 0.05 {
        format!("{} Hz", v.round() as u32)
    } else {
        format!("{v:.2} Hz")
    }
}

fn diagonal_inches(mm: (u32, u32)) -> Option<f64> {
    (mm.0 > 0 && mm.1 > 0).then(|| ((mm.0 * mm.0 + mm.1 * mm.1) as f64).sqrt() / 25.4)
}

/// Index of the mode matching the current resolution (or the preferred one).
fn current_mode(o: &Output) -> usize {
    o.current
        .as_ref()
        .and_then(|c| o.modes.iter().position(|m| m.width == c.width && m.height == c.height))
        .or_else(|| o.modes.iter().position(|m| m.preferred))
        .unwrap_or(0)
}

/// Computes normalized `[0..1]` preview rectangles for all outputs (for the arrangement map).
/// Logical rectangles `(x, y, w, h)` of the displays as the compositor places them.
fn logical_rects(outputs: &[Output]) -> Vec<(f64, f64, f64, f64)> {
    let mirror = MIRROR.with(|m| m.get());
    // Several displays at the origin have not been placed yet: they are shown side by side.
    // One display there is simply the left one, wherever it stands in the list.
    let unplaced = outputs.iter().filter(|o| o.position == (0, 0)).count() > 1;
    outputs
        .iter()
        .enumerate()
        .map(|(idx, o)| {
            let (w, h) = o
                .current
                .as_ref()
                .map(|c| (c.width as f64, c.height as f64))
                .or_else(|| o.modes.first().map(|m| (m.width as f64, m.height as f64)))
                .unwrap_or((1920.0, 1080.0));
            let s = o.scale.max(0.5);
            let (lw, lh) = if o.transform == "90" || o.transform == "270" {
                (h / s, w / s)
            } else {
                (w / s, h / s)
            };
            let x = if unplaced && o.position == (0, 0) && idx > 0 && !mirror {
                idx as f64 * lw
            } else {
                o.position.0 as f64
            };
            let y = o.position.1 as f64;
            (x, y, lw, lh)
        })
        .collect()
}

thread_local! {
    /// The compositor mirrors every display.
    static MIRROR: std::cell::Cell<bool> = const { std::cell::Cell::new(false) };
}

/// Bounds of the arrangement box in logical pixels: `(min_x, min_y, span_x, span_y)`.
fn layout_bounds(raw: &[(f64, f64, f64, f64)]) -> (f64, f64, f64, f64) {
    let min_x = raw.iter().map(|r| r.0).fold(f64::INFINITY, f64::min);
    let min_y = raw.iter().map(|r| r.1).fold(f64::INFINITY, f64::min);
    let max_x = raw.iter().map(|r| r.0 + r.2).fold(f64::NEG_INFINITY, f64::max);
    let max_y = raw.iter().map(|r| r.1 + r.3).fold(f64::NEG_INFINITY, f64::max);
    (min_x, min_y, (max_x - min_x).max(1.0), (max_y - min_y).max(1.0))
}

/// Where display `idx` goes when dropped with its top-left at `(fx, fy)` (fractions of the
/// arrangement box): the nearest place touching another display, edges lined up when close.
/// Returns the positions of every display, the main one kept at `(0, 0)`.
pub fn drop_positions(outputs: &[Output], idx: usize, fx: f32, fy: f32) -> Vec<(String, i32, i32)> {
    let raw = logical_rects(outputs);
    if idx >= raw.len() || raw.len() < 2 {
        return Vec::new();
    }
    let (min_x, min_y, span_x, span_y) = layout_bounds(&raw);
    let (_, _, w, h) = raw[idx];
    let (px, py) = (min_x + fx as f64 * span_x, min_y + fy as f64 * span_y);
    const STICK: f64 = 120.0;
    let mut best: Option<(f64, f64, f64)> = None;
    for (j, &(rx, ry, rw, rh)) in raw.iter().enumerate() {
        if j == idx {
            continue;
        }
        let align = |v: f64, lo: f64, len: f64, size: f64| {
            let v = v.clamp(lo - size + 1.0, lo + len - 1.0);
            [lo, lo + len - size, lo + (len - size) / 2.0]
                .into_iter()
                .find(|c| (v - c).abs() < STICK)
                .unwrap_or(v)
        };
        let cands = [
            (rx + rw, align(py, ry, rh, h)),
            (rx - w, align(py, ry, rh, h)),
            (align(px, rx, rw, w), ry - h),
            (align(px, rx, rw, w), ry + rh),
        ];
        for (cx, cy) in cands {
            let overlaps = raw.iter().enumerate().any(|(k, &(ox, oy, ow, oh))| {
                k != idx && cx < ox + ow - 0.5 && cx + w > ox + 0.5 && cy < oy + oh - 0.5 && cy + h > oy + 0.5
            });
            if overlaps {
                continue;
            }
            let d = (cx - px).powi(2) + (cy - py).powi(2);
            if best.is_none_or(|b| d < b.2) {
                best = Some((cx, cy, d));
            }
        }
    }
    let Some((nx, ny, _)) = best else { return Vec::new() };
    let mut placed: Vec<(f64, f64)> = raw.iter().map(|r| (r.0, r.1)).collect();
    placed[idx] = (nx, ny);
    let main = outputs.iter().position(|o| o.primary).unwrap_or(0);
    let (ox, oy) = placed[main];
    outputs
        .iter()
        .zip(placed)
        .map(|(o, (x, y))| (o.name.clone(), (x - ox).round() as i32, (y - oy).round() as i32))
        .collect()
}

fn layout_rects(outputs: &[Output]) -> Vec<(f32, f32, f32, f32)> {
    if outputs.is_empty() {
        return Vec::new();
    }
    let raw = logical_rects(outputs);

    let min_x = raw.iter().map(|r| r.0).fold(f64::INFINITY, f64::min);
    let min_y = raw.iter().map(|r| r.1).fold(f64::INFINITY, f64::min);
    let max_x = raw.iter().map(|r| r.0 + r.2).fold(f64::NEG_INFINITY, f64::max);
    let max_y = raw.iter().map(|r| r.1 + r.3).fold(f64::NEG_INFINITY, f64::max);
    let span_x = (max_x - min_x).max(1.0);
    let span_y = (max_y - min_y).max(1.0);

    raw.into_iter()
        .map(|(x, y, w, h)| {
            (
                ((x - min_x) / span_x) as f32,
                ((y - min_y) / span_y) as f32,
                (w / span_x) as f32,
                (h / span_y) as f32,
            )
        })
        .collect()
}

pub fn to_item(o: &Output, untitled: &str, lang: &str, rect: (f32, f32, f32, f32)) -> OutputItem {
    let mi = current_mode(o);
    let rates: Vec<SharedString> = o
        .modes
        .get(mi)
        .map(|m| m.refresh_mhz.iter().map(|r| hz(*r).into()).collect())
        .unwrap_or_default();
    let rate = o
        .current
        .as_ref()
        .and_then(|c| o.modes.get(mi)?.refresh_mhz.iter().position(|r| r.abs_diff(c.refresh_mhz) < 500))
        .unwrap_or(0);
    let resolutions: Vec<SharedString> = o
        .modes
        .iter()
        .map(|m| format_resolution(m, lang).into())
        .collect();
    // "PHL PHL27E1N1100A": the model often already starts with the maker's code.
    let title = if !o.make.is_empty() && o.model.to_lowercase().starts_with(&o.make.to_lowercase()) {
        o.model.trim().to_string()
    } else {
        format!("{} {}", o.make, o.model).trim().to_string()
    };
    let mut detail = o.name.clone();
    if let Some(d) = diagonal_inches(o.physical_mm) {
        detail.push_str(&format!(" · {d:.1}\""));
    }
    if let Some(c) = &o.current {
        detail.push_str(&format!(" · {}×{} @ {}", c.width, c.height, hz(c.refresh_mhz)));
    }
    OutputItem {
        name: o.name.as_str().into(),
        title: if title.is_empty() { untitled.into() } else { title.into() },
        detail: detail.into(),
        resolutions: ModelRc::new(VecModel::from(resolutions)),
        resolution: mi as i32,
        rates: ModelRc::new(VecModel::from(rates)),
        rate: rate as i32,
        pen_hz: favor_config::board::pen_max_hz_of(&o.name).unwrap_or(0) as i32,
        scale: SCALES.iter().position(|s| (s - o.scale).abs() < 0.01).unwrap_or(0) as i32,
        upright: o.current.as_ref().is_some_and(|c| c.height > c.width),
        transform: TRANSFORMS.iter().position(|t| *t == o.transform).unwrap_or(0) as i32,
        primary: o.primary,
        enabled: o.enabled,
        rect_x: rect.0,
        rect_y: rect.1,
        rect_w: rect.2,
        rect_h: rect.3,
    }
}

/// Brightness of every display the compositor can dim (built-in panel and DDC/CI monitors).
fn read_monitor_lights() -> Vec<(String, f32)> {
    let Ok(text) = ctl(&["brightness"]) else { return Vec::new() };
    parse_monitor_lights(&text)
}

fn parse_monitor_lights(text: &str) -> Vec<(String, f32)> {
    let Ok(serde_json::Value::Array(list)) = serde_json::from_str::<serde_json::Value>(text) else {
        return Vec::new();
    };
    list.iter()
        .filter_map(|v| Some((v.get("name")?.as_str()?.to_string(), v.get("value")?.as_f64()? as f32)))
        .collect()
}

fn show_monitor_lights(ui: &SettingsWindow, lights: Vec<(String, f32)>) {
    use slint::Model;
    let Some(model) = LIGHTS.with(|l| l.borrow().clone()) else { return };
    let same = model.row_count() == lights.len()
        && lights.iter().enumerate().all(|(i, (n, _))| model.row_data(i).is_some_and(|r| r.name == n.as_str()));
    if same {
        // Changed elsewhere (control center, keys): follow it.
        for (i, (_, v)) in lights.iter().enumerate() {
            if let Some(mut row) = model.row_data(i) {
                if (row.value - v).abs() >= 1.0 {
                    row.value = *v;
                    model.set_row_data(i, row);
                }
            }
        }
        return;
    }
    model.set_vec(lights.into_iter().map(|(name, value)| MonitorLight { name: name.into(), value }).collect::<Vec<_>>());
    ui.set_monitor_lights(slint::ModelRc::from(model));
}

fn wire_monitor_brightness(ui: &SettingsWindow) {
    let model = Rc::new(slint::VecModel::<MonitorLight>::default());
    ui.set_monitor_lights(slint::ModelRc::from(model.clone()));
    LIGHTS.with(|l| *l.borrow_mut() = Some(model.clone()));
    // The compositor is asked aside: the window does not wait for it.
    let fill = {
        let weak = ui.as_weak();
        move || {
            let weak = weak.clone();
            std::thread::spawn(move || {
                let lights = read_monitor_lights();
                let _ = weak.upgrade_in_event_loop(move |ui| show_monitor_lights(&ui, lights));
            });
        }
    };
    fill();
    // Monitors answer DDC/CI a few seconds after start: look again a little later.
    let timer = Rc::new(slint::Timer::default());
    let tries = Rc::new(std::cell::Cell::new(0));
    {
        let t2 = timer.clone();
        let fill = fill.clone();
        timer.start(slint::TimerMode::Repeated, std::time::Duration::from_secs(3), move || {
            fill();
            tries.set(tries.get() + 1);
            if tries.get() >= 10 {
                t2.stop();
            }
        });
    }
    // Sliders send at most every 80 ms (a DDC write takes ~50 ms).
    let pending: Rc<RefCell<std::collections::BTreeMap<usize, f32>>> = Rc::default();
    let flush = Rc::new(slint::Timer::default());
    ui.on_monitor_light_changed(move |i, v| {
        let _keep = &timer;
        if let Some(mut row) = slint::Model::row_data(&*model, i as usize) {
            row.value = v;
            slint::Model::set_row_data(&*model, i as usize, row);
        }
        pending.borrow_mut().insert(i.max(0) as usize, v);
        if !flush.running() {
            let pending = pending.clone();
            flush.start(slint::TimerMode::SingleShot, std::time::Duration::from_millis(80), move || {
                let jobs: Vec<(usize, f32)> = std::mem::take(&mut *pending.borrow_mut()).into_iter().collect();
                std::thread::spawn(move || {
                    for (i, v) in jobs {
                        let _ = ctl(&["brightness", &i.to_string(), &format!("{}", v.round() as i32)]);
                    }
                });
            });
        }
    });
}

fn ctl(args: &[&str]) -> Result<String, String> {
    let out = Command::new("favor-ctl").args(args).output().map_err(|e| e.to_string())?;
    let text = String::from_utf8_lossy(&out.stdout).trim().to_string();
    if !out.status.success() || text.starts_with("error") {
        let err = String::from_utf8_lossy(&out.stderr).trim().to_string();
        return Err(if text.is_empty() { err } else { text });
    }
    Ok(text)
}

struct State {
    outputs: Vec<Output>,
    countdown: i32,
    timer: slint::Timer,
}

thread_local! {
    static LAST_OUTPUTS: RefCell<Vec<Output>> = const { RefCell::new(Vec::new()) };
    static FIRST: RefCell<Option<Rc<RefCell<State>>>> = const { RefCell::new(None) };
    static LIGHTS: RefCell<Option<Rc<slint::VecModel<MonitorLight>>>> = const { RefCell::new(None) };
}

fn ui_lang(ui: &SettingsWindow) -> &'static str {
    favor_ui::language_code(ui.get_language())
}

fn push_outputs(ui: &SettingsWindow, outputs: &[Output], lang: &str) {
    let untitled = favor_config::i18n::pick_in(lang, "Экран", "Display", "Екран");
    let rects = layout_rects(outputs);
    let items: Vec<OutputItem> = outputs
        .iter()
        .zip(rects)
        .map(|(o, r)| to_item(o, untitled, lang, r))
        .collect();
    let max_idx = (items.len() as i32 - 1).max(0);
    if ui.get_display_selected() > max_idx {
        ui.set_display_selected(0);
    }
    ui.set_outputs(ModelRc::new(VecModel::from(items)));
    LAST_OUTPUTS.with(|c| *c.borrow_mut() = outputs.to_vec());
}

/// Updates localized resolution labels when the interface language changes.
pub fn relabel(ui: &SettingsWindow, lang: &str) {
    let cached = LAST_OUTPUTS.with(|c| c.borrow().clone());
    if !cached.is_empty() {
        push_outputs(ui, &cached, lang);
    }
}

/// What the compositor says: how the screens are joined, and the screens.
type Asked = (Result<String, String>, Result<Vec<Output>, String>);

fn ask() -> Asked {
    (ctl(&["screens"]), ctl(&["outputs"]).and_then(|j| parse(&j)))
}

fn reload(ui: &SettingsWindow, st: &mut State) {
    take(ui, st, ask());
}

fn take(ui: &SettingsWindow, st: &mut State, (screens, outputs): Asked) {
    if let Ok(mode) = screens {
        let mirror = mode.trim().ends_with("mirror");
        MIRROR.with(|m| m.set(mirror));
        ui.set_display_screens_mode(i32::from(mirror));
    }
    match outputs {
        Ok(list) if !list.is_empty() => {
            // If any active output uses a fractional scale, reflect that in the toggle.
            if list.iter().any(|o| (o.scale - o.scale.round()).abs() > 0.05) {
                ui.set_fractional_scaling(true);
            }
            let names: Vec<&str> = list.iter().filter(|o| o.enabled).map(|o| o.name.as_str()).collect();
            ui.set_display_mirror_names(names.join(" + ").into());
            st.outputs = list;
            ui.set_display_available(true);
            let lang = ui_lang(ui);
            push_outputs(ui, &st.outputs, lang);
        }
        _ => {
            ui.set_display_available(false);
        }
    }
}

fn run(ui: &SettingsWindow, st: &Rc<RefCell<State>>, args: Vec<String>, trial: bool) {
    let refs: Vec<&str> = args.iter().map(String::as_str).collect();
    match ctl(&refs) {
        Ok(_) => {
            ui.set_display_message("".into());
            if trial {
                start_countdown(ui, st);
            }
        }
        Err(e) => ui.set_display_message(e.into()),
    }
    reload(ui, &mut st.borrow_mut());
}

fn start_countdown(ui: &SettingsWindow, st: &Rc<RefCell<State>>) {
    let mut s = st.borrow_mut();
    s.countdown = 15;
    ui.set_display_confirm(15);
    let weak = ui.as_weak();
    let st2 = st.clone();
    s.timer.start(slint::TimerMode::Repeated, std::time::Duration::from_secs(1), move || {
        let Some(ui) = weak.upgrade() else { return };
        let Ok(mut s) = st2.try_borrow_mut() else { return };
        s.countdown -= 1;
        ui.set_display_confirm(s.countdown.max(0));
        if s.countdown <= 0 {
            s.timer.stop();
            // The compositor reverts by itself; just re-read the state.
            reload(&ui, &mut s);
        }
    });
}

pub fn wire(ui: &SettingsWindow) {
    // Brightness control lives on the Display page.
    let backlight: Option<PathBuf> = match hardware::read_backlight() {
        Some((pct, path)) => {
            ui.set_has_backlight(path.is_some());
            ui.set_brightness(pct);
            path
        }
        None => {
            ui.set_has_backlight(false);
            None
        }
    };
    ui.on_brightness_changed(move |v| {
        hardware::write_backlight(backlight.as_deref(), v);
    });

    wire_monitor_brightness(ui);

    let st = Rc::new(RefCell::new(State {
        outputs: Vec::new(),
        countdown: 0,
        timer: slint::Timer::default(),
    }));
    // At the start aside: the window does not wait for the compositor.
    ui.set_display_available(true);
    FIRST.with(|f| *f.borrow_mut() = Some(st.clone()));
    std::thread::spawn({
        let weak = ui.as_weak();
        move || {
            let asked = ask();
            let _ = weak.upgrade_in_event_loop(move |ui| {
                if let Some(st) = FIRST.with(|f| f.borrow_mut().take()) {
                    take(&ui, &mut st.borrow_mut(), asked);
                }
            });
        }
    });

    let name_of = |st: &Rc<RefCell<State>>, i: i32| st.borrow().outputs.get(i as usize).map(|o| o.name.clone());

    macro_rules! handler {
        ($setter:ident, |$ui:ident, $st:ident, $o:ident, $v:ident| $body:block) => {{
            let weak = ui.as_weak();
            let $st = st.clone();
            ui.$setter(move |$o, $v| {
                let Some($ui) = weak.upgrade() else { return };
                $body
            });
        }};
    }

    handler!(on_display_resolution, |ui, st, o, v| {
        let Some(name) = name_of(&st, o) else { return };
        let mode = st.borrow().outputs[o as usize].modes.get(v as usize).cloned();
        if let Some(m) = mode {
            let rate = m.refresh_mhz.first().copied().unwrap_or(60000);
            let spec = format!("{}x{}@{}", m.width, m.height, rate as f64 / 1000.0);
            run(&ui, &st, vec!["output".into(), name, "mode".into(), spec, "--try".into(), "15".into()], true);
        }
    });
    handler!(on_display_rate, |ui, st, o, v| {
        let Some(name) = name_of(&st, o) else { return };
        let spec = {
            let s = st.borrow();
            let out = &s.outputs[o as usize];
            let m = out.modes.get(current_mode(out)).cloned();
            m.and_then(|m| {
                m.refresh_mhz
                    .get(v as usize)
                    .map(|r| format!("{}x{}@{}", m.width, m.height, *r as f64 / 1000.0))
            })
        };
        if let Some(spec) = spec {
            run(&ui, &st, vec!["output".into(), name, "mode".into(), spec, "--try".into(), "15".into()], true);
        }
    });
    handler!(on_display_scale, |ui, st, o, v| {
        let Some(name) = name_of(&st, o) else { return };
        let scale = SCALES[v.clamp(0, 4) as usize].to_string();
        run(&ui, &st, vec!["output".into(), name, "scale".into(), scale], false);
    });
    handler!(on_display_transform, |ui, st, o, v| {
        let Some(name) = name_of(&st, o) else { return };
        let t = TRANSFORMS[v.clamp(0, 3) as usize].to_string();
        run(&ui, &st, vec!["output".into(), name, "transform".into(), t, "--try".into(), "15".into()], true);
    });
    handler!(on_display_enabled, |ui, st, o, v| {
        let Some(name) = name_of(&st, o) else { return };
        if v {
            run(&ui, &st, vec!["output".into(), name, "enable".into()], false);
        } else {
            // Turning a screen off may leave the user with none they can see: like a mode
            // change, it comes back by itself unless kept.
            run(&ui, &st, vec!["output".into(), name, "disable".into(), "--try".into(), "15".into()], true);
        }
    });
    {
        let weak = ui.as_weak();
        let st = st.clone();
        ui.on_display_primary(move |o| {
            let Some(ui) = weak.upgrade() else { return };
            let Some(name) = name_of(&st, o) else { return };
            run(&ui, &st, vec!["output".into(), name, "primary".into()], false);
        });
    }
    {
        let weak = ui.as_weak();
        let st = st.clone();
        ui.on_display_fractional_changed(move |enabled| {
            let Some(ui) = weak.upgrade() else { return };
            ui.invoke_changed();
            if !enabled {
                // Snap any fractional scale to nearest integer (100% or 200%).
                let sel = ui.get_display_selected() as usize;
                let snap = st.borrow().outputs.get(sel).and_then(|o| {
                    if (o.scale - o.scale.round()).abs() > 0.05 {
                        let target = if o.scale >= 1.5 { "2" } else { "1" };
                        Some((o.name.clone(), target.to_string()))
                    } else {
                        None
                    }
                });
                if let Some((name, target)) = snap {
                    run(&ui, &st, vec!["output".into(), name, "scale".into(), target], false);
                }
            }
        });
    }
    {
        let weak = ui.as_weak();
        let st = st.clone();
        ui.on_display_screens_mode_changed(move |m| {
            let Some(ui) = weak.upgrade() else { return };
            let mode = if m == 1 { "mirror" } else { "extend" };
            run(&ui, &st, vec!["screens".into(), mode.into()], false);
        });
    }
    {
        let weak = ui.as_weak();
        let st = st.clone();
        ui.on_display_moved(move |o, fx, fy| {
            let Some(ui) = weak.upgrade() else { return };
            let moves = drop_positions(&st.borrow().outputs, o.max(0) as usize, fx, fy);
            if moves.is_empty() {
                reload(&ui, &mut st.borrow_mut());
                return;
            }
            for (name, x, y) in moves {
                if let Err(e) = ctl(&["output", &name, "position", &x.to_string(), &y.to_string()]) {
                    ui.set_display_message(e.into());
                }
            }
            reload(&ui, &mut st.borrow_mut());
        });
    }
    for (keep, cmd) in [(true, "output-confirm"), (false, "output-revert")] {
        let weak = ui.as_weak();
        let st = st.clone();
        let f = move || {
            let Some(ui) = weak.upgrade() else { return };
            st.borrow_mut().timer.stop();
            ui.set_display_confirm(0);
            if let Err(e) = ctl(&[cmd]) {
                ui.set_display_message(e.into());
            }
            reload(&ui, &mut st.borrow_mut());
        };
        if keep {
            ui.on_display_keep(f);
        } else {
            ui.on_display_revert(f);
        }
    }
}

pub const DEMO_JSON: &str = r#"[
 {"name":"eDP-1","make":"BOE","model":"NE160QDM","physical_mm":[344,215],
  "enabled":true,"primary":true,"current":{"width":2560,"height":1600,"refresh_mhz":165000},
  "modes":[{"width":2560,"height":1600,"refresh_mhz":[165000,120000,60000],"preferred":true},
           {"width":1920,"height":1200,"refresh_mhz":[165000,60000]},
           {"width":1680,"height":1050,"refresh_mhz":[60000]},
           {"width":1280,"height":800,"refresh_mhz":[60000]}],
  "scale":1.5,"transform":"normal","position":[0,0]},
 {"name":"HDMI-A-1","make":"Dell","model":"U2723QE","physical_mm":[597,336],
  "enabled":true,"primary":false,"current":{"width":3840,"height":2160,"refresh_mhz":60000},
  "modes":[{"width":3840,"height":2160,"refresh_mhz":[60000],"preferred":true},
           {"width":2560,"height":1440,"refresh_mhz":[60000]},
           {"width":1920,"height":1080,"refresh_mhz":[60000]}],
  "scale":1.5,"transform":"normal","position":[1706,0]}
]"#;

pub fn demo_data(ui: &SettingsWindow) {
    let outs = parse(DEMO_JSON).unwrap_or_default();
    let lang = ui_lang(ui);
    push_outputs(ui, &outs, lang);
    ui.set_display_selected(0);
    ui.set_display_available(true);
    ui.set_fractional_scaling(true);
    ui.set_has_backlight(true);
    ui.set_brightness(80.0);
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_left_display_may_come_second_in_the_list() {
        // As the compositor reported them on a PC: the right display first, the left one second.
        let json = r#"[{"name":"HDMI-A-1","current":{"width":1920,"height":1080,"refresh_mhz":100000},"position":[1920,0]},
            {"name":"DP-1","current":{"width":1920,"height":1080,"refresh_mhz":165002},"position":[0,0]}]"#;
        let r = layout_rects(&parse(json).unwrap());
        assert_eq!((r[0].0, r[0].2), (0.5, 0.5));
        assert_eq!((r[1].0, r[1].2), (0.0, 0.5));
        // Not placed yet (both at the origin): side by side.
        let json = json.replace("[1920,0]", "[0,0]");
        let r = layout_rects(&parse(&json).unwrap());
        assert_eq!((r[0].0, r[1].0), (0.0, 0.5));
    }

    #[test]
    fn parses_compositor_json_and_formats_resolutions() {
        let o = parse(DEMO_JSON).unwrap();
        assert_eq!(o.len(), 2);
        let rects = layout_rects(&o);
        assert_eq!(rects.len(), 2);
        let item = to_item(&o[0], "Display", "ru", rects[0]);
        assert_eq!(item.resolution, 0);
        assert!(!item.upright);
        let mut tablet = o[0].clone();
        if let Some(c) = tablet.current.as_mut() {
            (c.width, c.height) = (1904, 3040);
        }
        assert!(to_item(&tablet, "Display", "ru", rects[0]).upright);
        assert_eq!(item.rate, 0);
        assert_eq!(item.scale, 2);
        assert_eq!(item.title.as_str(), "BOE NE160QDM");
        assert!(item.detail.contains("16.0\""), "{}", item.detail);

        let res0 = format_resolution(&o[0].modes[0], "ru");
        assert_eq!(res0, "2560 × 1600 (16:10) · рекомендуемое");
        let res1 = format_resolution(&o[0].modes[1], "ru");
        assert_eq!(res1, "1920 × 1200 (16:10)");
        assert_eq!(aspect_ratio(1920, 1080), "16:9");
        assert_eq!(aspect_ratio(1366, 768), "16:9");
        assert_eq!(aspect_ratio(3440, 1440), "21:9");
    }

    #[test]
    fn rates_are_readable() {
        assert_eq!(hz(60000), "60 Hz");
        assert_eq!(hz(59940), "59.94 Hz");
        assert_eq!(hz(143981), "144 Hz");
        assert_eq!(hz(74600), "74.60 Hz");
    }
}
