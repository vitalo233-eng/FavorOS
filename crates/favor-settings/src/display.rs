//! «Display» page. Talks to the compositor through `favor-ctl`:
//! `favor-ctl outputs` returns JSON, `favor-ctl output <name> ...` changes one setting.
//! Resolution / rate / rotation changes use trial mode (`--try 15`) with a «Keep?» countdown.
//! Backlight brightness lives on this page as well.

use crate::{OutputItem, SettingsWindow};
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
    match lang {
        "ru" => "рекомендуемое",
        "uk" => "рекомендовано",
        _ => "recommended",
    }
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
fn layout_rects(outputs: &[Output]) -> Vec<(f32, f32, f32, f32)> {
    if outputs.is_empty() {
        return Vec::new();
    }
    let raw: Vec<(f64, f64, f64, f64)> = outputs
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
            let x = if o.position == (0, 0) && idx > 0 {
                idx as f64 * lw
            } else {
                o.position.0 as f64
            };
            let y = o.position.1 as f64;
            (x, y, lw, lh)
        })
        .collect();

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
    let title = format!("{} {}", o.make, o.model).trim().to_string();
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
        scale: SCALES.iter().position(|s| (s - o.scale).abs() < 0.01).unwrap_or(0) as i32,
        transform: TRANSFORMS.iter().position(|t| *t == o.transform).unwrap_or(0) as i32,
        primary: o.primary,
        enabled: o.enabled,
        rect_x: rect.0,
        rect_y: rect.1,
        rect_w: rect.2,
        rect_h: rect.3,
    }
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
}

fn ui_lang(ui: &SettingsWindow) -> &'static str {
    favor_ui::LANGUAGES[ui.get_language().clamp(0, 2) as usize].0
}

fn push_outputs(ui: &SettingsWindow, outputs: &[Output], lang: &str) {
    let untitled = match lang {
        "ru" => "Экран",
        "uk" => "Екран",
        _ => "Display",
    };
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

fn reload(ui: &SettingsWindow, st: &mut State) {
    match ctl(&["outputs"]).and_then(|j| parse(&j)) {
        Ok(list) if !list.is_empty() => {
            // If any active output uses a fractional scale, reflect that in the toggle.
            if list.iter().any(|o| (o.scale - o.scale.round()).abs() > 0.05) {
                ui.set_fractional_scaling(true);
            }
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

    let st = Rc::new(RefCell::new(State {
        outputs: Vec::new(),
        countdown: 0,
        timer: slint::Timer::default(),
    }));
    reload(ui, &mut st.borrow_mut());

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
        let what = if v { "enable" } else { "disable" };
        run(&ui, &st, vec!["output".into(), name, what.into()], false);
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
    fn parses_compositor_json_and_formats_resolutions() {
        let o = parse(DEMO_JSON).unwrap();
        assert_eq!(o.len(), 2);
        let rects = layout_rects(&o);
        assert_eq!(rects.len(), 2);
        let item = to_item(&o[0], "Display", "ru", rects[0]);
        assert_eq!(item.resolution, 0);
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
