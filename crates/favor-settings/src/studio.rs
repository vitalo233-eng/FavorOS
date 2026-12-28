//! Settings → Sound, tabs Equalizer, Effects, Microphone and Programs: the interface of
//! `favor_sound::studio` (sound effects applied by favor-soundd and set live).

use std::cell::RefCell;
use std::rc::Rc;
use std::time::Duration;

use favor_sound::studio::{on_scale, Studio, Update, View};
use slint::{ComponentHandle, Image, Model, ModelRc, SharedString, VecModel};

use crate::{Band, MicLive, OutLive, SettingsWindow, SoundFxUi, SoundStream};

const SECTION_SOUND: i32 = 6;

fn floats(v: &[f32]) -> ModelRc<f32> {
    ModelRc::new(VecModel::from(v.to_vec()))
}

fn strings<I: IntoIterator<Item = S>, S: Into<SharedString>>(v: I) -> ModelRc<SharedString> {
    ModelRc::new(VecModel::from(v.into_iter().map(Into::into).collect::<Vec<_>>()))
}

fn set_presets(ui: &SettingsWindow) {
    let ids: Vec<&str> = favor_dsp::presets::OUTPUT_PRESETS.iter().map(|p| p.id).collect();
    // Chips in rows: two on a wide page, three in a narrow window.
    let rows = |n: usize| {
        let per = ids.len().div_ceil(n).max(1);
        let rows: Vec<ModelRc<SharedString>> = ids.chunks(per).map(|c| strings(c.iter().copied())).collect();
        ModelRc::new(VecModel::from(rows))
    };
    ui.set_fx_preset_rows(rows(2));
    ui.set_fx_preset_rows_narrow(rows(3));
    ui.set_fx_mic_presets(strings(favor_dsp::presets::MIC_PRESETS.iter().map(|p| p.id)));
}

fn show_view(ui: &SettingsWindow, v: &View) {
    ui.set_fx_out_enabled(v.out_enabled);
    ui.set_fx_out(floats(&v.out));
    let bands: Vec<Band> = v.bands.iter().map(|b| Band { x: b.x, gain: b.gain, label: b.label.as_str().into(), width: b.width }).collect();
    ui.set_fx_bands(ModelRc::new(VecModel::from(bands)));
    ui.set_fx_curve(v.curve.as_str().into());
    ui.set_fx_curve_fill(v.curve_fill.as_str().into());
    ui.set_fx_preset(v.preset.as_str().into());
    ui.set_fx_per_device(v.per_device);
    ui.set_fx_device_name(v.device_name.as_str().into());
    ui.set_fx_mic_enabled(v.mic_enabled);
    ui.set_fx_mic(floats(&v.mic));
    ui.set_fx_mic_preset(v.mic_preset.as_str().into());
    ui.set_fx_mic_name(v.mic_name.as_str().into());
    ui.global::<SoundFxUi>().set_echo(v.echo);
    ui.global::<SoundFxUi>().set_strong(v.strong);
    ui.global::<SoundFxUi>().set_strong_there(v.strong_there);
}

fn out_live(m: Option<favor_dsp::output::Meters>) -> OutLive {
    let sounding = m.is_some();
    let m = m.unwrap_or(favor_dsp::output::Meters { loudness: -120.0, ..Default::default() });
    let top = m.detail.iter().copied().fold(0.05, f32::max);
    OutLive {
        sounding,
        input: on_scale(m.input[0].max(m.input[1])),
        output: on_scale(m.output[0].max(m.output[1])),
        loudness: m.loudness,
        gain: m.level_gain,
        limiter: m.limiter,
        night: floats(&m.bands),
        detail: floats(&m.detail.map(|d| (d / top).clamp(0.0, 1.0))),
        // The movement itself is small numbers: seen on the scale of the ear.
        bass: (on_scale(m.bass) * 2.0 - 1.0).max(0.0),
        air: (on_scale(m.air) * 1.6 - 0.6).max(0.0),
        width: m.width,
    }
}

fn mic_live(m: Option<favor_dsp::voice::Meters>) -> MicLive {
    let sounding = m.is_some();
    let m = m.unwrap_or_default();
    MicLive { sounding, voice: m.voice, noise: m.noise, gate: m.gate, agc: m.agc, deess: m.deess, limiter: m.limiter }
}

/// Changes a model in place: the bars stay the same items and only move.
fn set_floats(model: ModelRc<f32>, v: &[f32], replace: impl FnOnce(ModelRc<f32>)) {
    if model.row_count() == v.len() {
        for (i, x) in v.iter().enumerate() {
            if model.row_data(i) != Some(*x) {
                model.set_row_data(i, *x);
            }
        }
    } else {
        replace(floats(v));
    }
}

fn show(ui: &SettingsWindow, up: Update) {
    if let Some(v) = &up.view {
        show_view(ui, v);
    }
    if let Some(d) = up.devices {
        let old = ui.get_fx_devices();
        if old.row_count() != d.len() || d.iter().enumerate().any(|(i, n)| old.row_data(i).as_deref() != Some(n.as_str())) {
            ui.set_fx_devices(strings(d));
        }
    }
    if let Some(rows) = up.streams {
        let rows: Vec<SoundStream> = rows
            .into_iter()
            .map(|r| SoundStream {
                id: r.id as i32,
                name: r.name.into(),
                icon: r.icon.and_then(|p| Image::load_from_path(&p).ok()).unwrap_or_default(),
                volume: r.volume,
                muted: r.muted,
                device: r.device as i32,
            })
            .collect();
        // Rows change in place, so an open device menu or a slider being dragged stays.
        let model = ui.get_fx_streams();
        let same_ids = model.row_count() == rows.len() && rows.iter().enumerate().all(|(i, r)| model.row_data(i).is_some_and(|m| m.id == r.id));
        if same_ids {
            for (i, r) in rows.into_iter().enumerate() {
                if model.row_data(i).is_some_and(|m| m.volume != r.volume || m.muted != r.muted || m.device != r.device || m.name != r.name) {
                    model.set_row_data(i, r);
                }
            }
        } else {
            ui.set_fx_streams(ModelRc::new(VecModel::from(rows)));
        }
    }
    let g = ui.global::<SoundFxUi>();
    if let Some(s) = up.spectrum {
        set_floats(ui.get_fx_spectrum(), &s, |m| ui.set_fx_spectrum(m));
    }
    if let Some(s) = up.before {
        set_floats(g.get_before(), &s, |m| g.set_before(m));
    }
    if let Some(m) = up.out_live {
        if m.is_some() || g.get_live().sounding {
            g.set_live(out_live(m));
        }
    }
    if let Some(m) = up.mic_live {
        if m.is_some() || g.get_mic().sounding {
            g.set_mic(mic_live(m));
        }
    }
    if let Some((before, after)) = up.wave {
        set_floats(g.get_wave_before(), &before, |m| g.set_wave_before(m));
        set_floats(g.get_wave_after(), &after, |m| g.set_wave_after(m));
    }
    if let Some((level, peak)) = up.level {
        ui.set_fx_mic_level(level);
        ui.set_fx_mic_peak(peak);
    }
    if let Some(m) = up.monitoring {
        ui.set_fx_monitoring(m);
    }
}

/// The equalizer and the effects switches also show on the Devices tab (its dots), so the
/// settings are read at start; the engine runs only while a studio tab is open.
pub fn wire(ui: &SettingsWindow) {
    set_presets(ui);
    ui.global::<SoundFxUi>().set_live(out_live(None));
    let studio: Rc<RefCell<Option<Studio>>> = Rc::new(RefCell::new(None));
    let root = favor_config::favor_root();
    {
        let fx = favor_config::Settings::load(&root).audio.fx;
        ui.set_fx_mic_enabled(fx.mic.enabled);
        // Asking the sound server takes a moment.
        let weak = ui.as_weak();
        std::thread::spawn(move || {
            let on = fx.output_for(&favor_sound::engine::default_sink().unwrap_or_default()).enabled;
            let _ = weak.upgrade_in_event_loop(move |ui| ui.set_fx_out_enabled(on));
        });
    }

    macro_rules! on {
        ($setter:ident, |$s:ident, $ui:ident $(, $a:ident : $t:ty)*| $body:block) => {{
            let st = studio.clone();
            let w = ui.as_weak();
            ui.$setter(move |$($a),*| {
                let Some($ui) = w.upgrade() else { return };
                let mut g = st.borrow_mut();
                let Some($s) = g.as_mut() else { return };
                $body
                let v = $s.view();
                show_view(&$ui, &v);
            });
        }};
    }
    on!(on_fx_set_out_enabled, |s, ui, on: bool| { s.set_out_enabled(on); });
    on!(on_fx_set_out, |s, ui, i: i32, v: f32| { s.set_out(i as usize, v); });
    on!(on_fx_set_preset, |s, ui, id: SharedString| { s.set_preset(&id); });
    on!(on_fx_reset_eq, |s, ui| { s.reset_eq(); });
    on!(on_fx_set_per_device, |s, ui, on: bool| { s.set_per_device(on); });
    on!(on_fx_set_mic_enabled, |s, ui, on: bool| { s.set_mic_enabled(on); });
    on!(on_fx_set_mic, |s, ui, i: i32, v: f32| { s.set_mic(i as usize, v); });
    on!(on_fx_set_mic_preset, |s, ui, id: SharedString| { s.set_mic_preset(&id); });
    on!(on_fx_set_monitoring, |s, ui, on: bool| {
        let running = s.set_monitoring(on);
        ui.set_fx_monitoring(running);
    });
    on!(on_fx_stream_volume, |s, ui, id: i32, v: f32| { s.stream_volume(id as u32, v); });
    on!(on_fx_stream_mute, |s, ui, id: i32, m: bool| { s.stream_mute(id as u32, m); });
    on!(on_fx_stream_device, |s, ui, id: i32, d: i32| { s.stream_device(id as u32, d.max(0) as usize); });

    macro_rules! on_global {
        ($setter:ident, |$s:ident $(, $a:ident : $t:ty)*| $body:block) => {{
            let st = studio.clone();
            let w = ui.as_weak();
            ui.global::<SoundFxUi>().$setter(move |$($a),*| {
                let Some(ui) = w.upgrade() else { return };
                let mut g = st.borrow_mut();
                let Some($s) = g.as_mut() else { return };
                $body
                show_view(&ui, &$s.view());
            });
        }};
    }
    on_global!(on_set_band, |s, i: i32, x: f32, gain: f32| { s.set_band(i as usize, x, gain); });
    on_global!(on_set_band_width, |s, i: i32, w: f32| { s.set_band_width(i as usize, w); });
    on_global!(on_reset_band, |s, i: i32| { s.reset_band(i as usize); });
    on_global!(on_set_echo, |s, on: bool| { s.set_echo(on); });
    on_global!(on_set_strong, |s, on: bool| { s.set_strong(on); });
    on_global!(on_compare, |s, on: bool| { s.compare(on); });

    // One clock for the live parts; the engine starts with a studio tab and stops after it.
    let w = ui.as_weak();
    let timer = slint::Timer::default();
    timer.start(slint::TimerMode::Repeated, Duration::from_millis(33), move || {
        let Some(ui) = w.upgrade() else { return };
        let tab = ui.get_sound_tab();
        let shown = ui.get_section() == SECTION_SOUND && tab > 0 && ui.window().is_visible();
        let mut g = studio.borrow_mut();
        if !shown {
            if let Some(s) = g.as_mut() {
                s.pause();
            }
            return;
        }
        // Page width from the window's size: sidebar 264 px, margins 56 px, page 440…740 px.
        let win = ui.window();
        let width = win.size().width as f32 / win.scale_factor().max(0.1);
        let page = (width - 264.0 - 56.0).clamp(440.0, 740.0);
        if (ui.get_fx_page_width() - page).abs() > 0.5 {
            ui.set_fx_page_width(page);
        }
        let s = g.get_or_insert_with(|| Studio::new(root.clone()));
        s.set_aspect(ui.get_fx_eq_aspect());
        let up = s.tick(tab - 1);
        show(&ui, up);
    });
    std::mem::forget(timer);
}

/// Example data for screenshots.
pub fn demo_data(ui: &SettingsWindow) {
    use favor_dsp::{mic, out};
    set_presets(ui);
    let mut outv = favor_dsp::presets::output_preset("music").unwrap_or([0.0; out::COUNT]).to_vec();
    outv[out::BASS_ON] = 1.0;
    outv[out::SURROUND_ON] = 1.0;
    outv[out::COMP_ON] = 1.0;
    let micv = favor_dsp::presets::mic_preset("voice").unwrap_or([0.0; mic::COUNT]).to_vec();
    let (curve, curve_fill) = favor_sound::eq_curve(&outv, favor_sound::studio::CURVE_RANGE, ui.get_fx_eq_aspect());
    show_view(
        ui,
        &View {
            out_enabled: true,
            bands: favor_sound::studio::bands(&outv),
            out: outv,
            curve,
            curve_fill,
            preset: "music".into(),
            per_device: false,
            device_name: "Встроенное аудио".into(),
            mic_enabled: true,
            mic: micv,
            mic_preset: "voice".into(),
            mic_name: "Микрофон ноутбука".into(),
            echo: true,
            strong: true,
            strong_there: true,
        },
    );
    let n = favor_sound::studio::BARS;
    let spec: Vec<f32> = (0..n)
        .map(|i| {
            let x = i as f32 / n as f32;
            (0.78 - (x - 0.2).abs() * 0.8 + (((i * 7919) % 13) as f32 - 6.0) * 0.02).clamp(0.04, 0.9)
        })
        .collect();
    let before: Vec<f32> = spec.iter().enumerate().map(|(i, v)| (v * 0.8 - 0.14 * (i as f32 / n as f32 - 0.5).abs()).max(0.03)).collect();
    ui.set_fx_spectrum(floats(&spec));
    let g = ui.global::<SoundFxUi>();
    g.set_before(floats(&before));
    let wave: Vec<f32> = (0..favor_sound::studio::WAVE)
        .map(|i| {
            let t = i as f32 / 6.0;
            let phrase = ((t * 0.9).sin() * 1.6).clamp(0.0, 1.0);
            0.18 + phrase * (0.42 + 0.22 * (t * 9.0).sin().abs())
        })
        .collect();
    g.set_wave_after(floats(&wave));
    g.set_wave_before(floats(&wave.iter().enumerate().map(|(i, v)| (v * 0.86).max(0.34 + 0.05 * ((i * 7) % 5) as f32 / 5.0)).collect::<Vec<_>>()));
    g.set_live(out_live(Some(favor_dsp::output::Meters {
        input: [0.3, 0.28],
        output: [0.5, 0.48],
        loudness: -23.5,
        level_gain: 5.5,
        limiter: -1.8,
        bands: [-9.0, -5.5, -3.0, -1.5],
        bass: 0.2,
        air: 0.06,
        detail: [0.3, 0.25, 0.25, 0.2],
        width: 0.55,
    })));
    g.set_mic(mic_live(Some(favor_dsp::voice::Meters { input: 0.3, output: 0.5, voice: 0.9, noise: -21.0, gate: -4.0, agc: 6.0, deess: -5.0, limiter: 0.0 })));
    ui.set_fx_mic_level(0.62);
    ui.set_fx_mic_peak(0.74);
    ui.set_fx_devices(strings(["", "Встроенное аудио", "USB-гарнитура"]));
    ui.set_fx_streams(ModelRc::new(VecModel::from(vec![
        SoundStream { id: 1, name: "Firefox".into(), icon: Image::default(), volume: 100.0, muted: false, device: 0 },
        SoundStream { id: 2, name: "Discord".into(), icon: Image::default(), volume: 72.0, muted: false, device: 2 },
        SoundStream { id: 3, name: "Steam".into(), icon: Image::default(), volume: 45.0, muted: true, device: 0 },
    ])));
}
