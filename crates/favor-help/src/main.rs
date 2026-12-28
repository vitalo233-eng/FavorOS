//! FavorOS Help / Welcome tour. `favor-help --first-run` shows a festive release intro once per
//! release (marker `system/release-intro-seen`, written once it has played) and the welcome tour until the user turns
//! «Show at start» off (marker `system/welcome-hidden`). `--screenshots <dir>` renders intro
//! frames and tour pages.

mod intro;

use intro::{IntroFrame, IntroSpec, StartupPlan};
use slint::{ComponentHandle, Model, ModelRc, VecModel};
use std::path::{Path, PathBuf};
use std::rc::Rc;
use std::time::{Duration, Instant};

slint::include_modules!();

fn marker(root: &Path) -> PathBuf {
    root.join("system").join("welcome-hidden")
}

fn build_letter_model(frame: &IntroFrame) -> Rc<VecModel<IntroLetter>> {
    let rows: Vec<IntroLetter> = frame
        .letters
        .iter()
        .map(|l| IntroLetter {
            ch: l.ch.as_str().into(),
            grad: l.grad,
            opacity: l.opacity,
            offset_y: l.offset_y,
            softness: l.softness,
            scale: l.scale,
        })
        .collect();
    Rc::new(VecModel::from(rows))
}

fn apply_intro_frame(ui: &HelpWindow, letters: &Rc<VecModel<IntroLetter>>, frame: &IntroFrame) {
    ui.set_intro_digit_opacity(frame.digit_opacity);
    ui.set_intro_digit_scale(frame.digit_scale);
    ui.set_intro_digit_squeeze_x(frame.digit_squeeze_x);
    ui.set_intro_digit_offset_x(frame.digit_offset_x);
    ui.set_intro_digit_offset_y(frame.digit_offset_y);
    ui.set_intro_digit_glow(frame.digit_glow);
    ui.set_intro_ring_alpha(frame.ring_alpha);
    ui.set_intro_ring_scale(frame.ring_scale);
    ui.set_intro_morph_beam_alpha(frame.morph_beam_alpha);
    ui.set_intro_morph_beam_x(frame.morph_beam_x);
    ui.set_intro_halo_alpha(frame.halo_alpha);
    ui.set_intro_halo_scale(frame.halo_scale);
    ui.set_intro_letter_spacing(frame.letter_spacing);
    ui.set_intro_word_offset_y(frame.word_offset_y);
    ui.set_intro_word_opacity(frame.word_opacity);
    ui.set_intro_rule_width(frame.rule_width);
    ui.set_intro_rule_opacity(frame.rule_opacity);
    ui.set_intro_subtitle_opacity(frame.subtitle_opacity);
    ui.set_intro_subtitle_offset_y(frame.subtitle_offset_y);
    ui.set_tour_opacity(frame.tour_opacity);
    ui.set_tour_offset_y(frame.tour_offset_y);

    if letters.row_count() == frame.letters.len() {
        for (i, l) in frame.letters.iter().enumerate() {
            letters.set_row_data(
                i,
                IntroLetter {
                    ch: l.ch.as_str().into(),
                    grad: l.grad,
                    opacity: l.opacity,
                    offset_y: l.offset_y,
                    softness: l.softness,
                    scale: l.scale,
                },
            );
        }
    }
}

/// Plays the release intro. The «seen» marker is written only when it has played to the end on
/// screen (or was skipped by the person): written at start, an intro that ran behind the lock
/// screen or in a window closed at once counted as seen and never came back.
fn setup_intro(ui: &HelpWindow, spec: IntroSpec, intro_only: bool, root: PathBuf) -> Rc<slint::Timer> {
    let seen = {
        let name = spec.release_name.clone();
        Rc::new(move || intro::write_intro_marker(&root, &name))
    };
    let animations = ui.global::<Theme>().get_animations();
    let initial = IntroFrame::sample(&spec, 0.0, animations, intro_only);
    let letters = build_letter_model(&initial);

    ui.set_intro_digit(spec.digit.as_deref().unwrap_or("").into());
    ui.set_intro_subtitle(spec.subtitle.as_str().into());
    ui.set_intro_letters(ModelRc::from(letters.clone()));
    ui.set_intro_active(true);
    apply_intro_frame(ui, &letters, &initial);

    let timer = Rc::new(slint::Timer::default());

    {
        let weak = ui.as_weak();
        let timer = timer.clone();
        let seen = seen.clone();
        ui.on_skip_intro(move || {
            timer.stop();
            seen();
            if let Some(ui) = weak.upgrade() {
                ui.set_intro_active(false);
                ui.set_tour_opacity(1.0);
                ui.set_tour_offset_y(0.0);
                if intro_only {
                    let _ = ui.hide();
                }
            }
        });
    }

    {
        let weak = ui.as_weak();
        let timer_ref = timer.clone();
        // The clock starts once the window is on screen (the first tick runs inside the event
        // loop) and the compositor's open animation is over — not at process start, which would
        // spend the «1» before anyone sees it.
        let start: std::cell::Cell<Option<Instant>> = std::cell::Cell::new(None);
        timer.start(slint::TimerMode::Repeated, Duration::from_millis(16), move || {
            let Some(ui) = weak.upgrade() else {
                timer_ref.stop();
                return;
            };
            if !ui.get_intro_active() {
                timer_ref.stop();
                return;
            }
            let anim = ui.global::<Theme>().get_animations();
            let begin = match start.get() {
                Some(b) => b,
                None => {
                    let b = Instant::now() + Duration::from_millis(450);
                    start.set(Some(b));
                    b
                }
            };
            let t = Instant::now().saturating_duration_since(begin).as_secs_f32();
            let frame = IntroFrame::sample(&spec, t, anim, intro_only);
            apply_intro_frame(&ui, &letters, &frame);
            if frame.done {
                timer_ref.stop();
                seen();
                ui.set_intro_active(false);
                ui.set_tour_opacity(1.0);
                ui.set_tour_offset_y(0.0);
                if intro_only {
                    let _ = ui.hide();
                }
            }
        });
    }

    // Grab keyboard focus once the window is mapped so Enter/Esc/Space skip immediately.
    let weak = ui.as_weak();
    slint::Timer::single_shot(Duration::ZERO, move || {
        if let Some(ui) = weak.upgrade() {
            if ui.get_intro_active() {
                ui.invoke_focus_intro();
            }
        }
    });

    timer
}

/// The layout-switch shortcut of Settings as keys for the shortcut list (`"Ctrl+Shift"` →
/// Ctrl, Shift); none when switching by shortcut is turned off.
fn layout_keys(shortcut: &str) -> slint::ModelRc<slint::SharedString> {
    let s = shortcut.trim();
    let keys: Vec<slint::SharedString> = if s.is_empty() || s.eq_ignore_ascii_case("none") {
        Vec::new()
    } else {
        s.split('+').map(str::trim).filter(|k| !k.is_empty()).map(slint::SharedString::from).collect()
    };
    slint::ModelRc::new(slint::VecModel::from(keys))
}

fn main() -> Result<(), Box<dyn std::error::Error>> {
    favor_ui::prefer_software_renderer();
    let args: Vec<String> = std::env::args().collect();
    if let Some(i) = args.iter().position(|a| a == "--screenshots") {
        return shots(Path::new(args.get(i + 1).map(String::as_str).unwrap_or(".")));
    }

    let root = favor_config::favor_root();
    let first_run = args.iter().any(|a| a == "--first-run");
    let tour_hidden = marker(&root).exists();
    let release_name = favor_sys::updater::read_release_name();
    let shown_marker = intro::read_intro_marker(&root);
    let installed_version = favor_sys::updater::read_installed_version();

    let plan = intro::plan_startup(
        first_run,
        tour_hidden,
        release_name.as_deref(),
        shown_marker.as_deref(),
        &installed_version,
    );
    if plan == StartupPlan::Exit {
        return Ok(());
    }

    let settings = favor_config::Settings::load(&root);
    let ui = HelpWindow::new()?;
    favor_ui::init_app("favor-help", &settings.locale.language);
    let weak = ui.as_weak();
    favor_ui::on_back(move || {
        weak.upgrade().is_some_and(|ui| {
            let page = ui.get_page();
            ui.set_page((page - 1).max(0));
            page > 0
        })
    });
    ui.set_dark(settings.appearance.dark);
    ui.global::<Theme>().set_animations(settings.appearance.animations);
    favor_ui::apply_accessibility!(ui.global::<Theme>(), &settings);
    favor_ui::follow_settings!(ui, Theme);
    ui.set_accent_color(favor_ui::accent_color(settings.appearance.accent));
    ui.set_user_name(settings.session.user_name.as_str().into());
    ui.set_layout_keys(layout_keys(&settings.keyboard.layout_switch_shortcut));
    ui.set_show_on_start(!tour_hidden);
    ui.on_open_app(|app| {
        let _ = std::process::Command::new(app.as_str()).spawn();
    });
    {
        let weak = ui.as_weak();
        let root = root.clone();
        ui.on_finished(move || {
            if let Some(ui) = weak.upgrade() {
                let m = marker(&root);
                if ui.get_show_on_start() {
                    let _ = std::fs::remove_file(&m);
                } else {
                    let _ = std::fs::create_dir_all(m.parent().unwrap_or(Path::new("/")));
                    let _ = std::fs::write(&m, b"");
                }
                let _ = ui.hide();
            }
        });
    }

    let _intro_timer = match plan {
        StartupPlan::IntroThenTour(spec) => Some(setup_intro(&ui, spec, false, root.clone())),
        StartupPlan::IntroOnly(spec) => Some(setup_intro(&ui, spec, true, root.clone())),
        StartupPlan::TourOnly | StartupPlan::Exit => None,
    };

    ui.run()?;

    // Closing the window also records the choice.
    let m = marker(&root);
    if !ui.get_show_on_start() {
        let _ = std::fs::create_dir_all(m.parent().unwrap_or(Path::new("/")));
        let _ = std::fs::write(&m, b"");
    }
    Ok(())
}

fn render_png(
    window: &slint::platform::software_renderer::MinimalSoftwareWindow,
    w: u32,
    h: u32,
    path: &Path,
) -> Result<(), Box<dyn std::error::Error>> {
    use slint::platform::software_renderer::PremultipliedRgbaColor;
    slint::platform::update_timers_and_animations();
    let mut buf = vec![PremultipliedRgbaColor::default(); (w * h) as usize];
    window.request_redraw();
    window.draw_if_needed(|r| {
        r.render(&mut buf, w as usize);
    });
    let mut out = image::RgbaImage::new(w, h);
    for (px, c) in out.pixels_mut().zip(buf.iter()) {
        *px = image::Rgba([c.red, c.green, c.blue, 255]);
    }
    out.save(path)?;
    Ok(())
}

fn shots(dir: &Path) -> Result<(), Box<dyn std::error::Error>> {
    use slint::platform::software_renderer::{MinimalSoftwareWindow, RepaintBufferType};
    use slint::platform::{Platform, WindowAdapter};
    struct Offscreen(Rc<MinimalSoftwareWindow>);
    impl Platform for Offscreen {
        fn create_window_adapter(&self) -> Result<Rc<dyn WindowAdapter>, slint::PlatformError> {
            Ok(self.0.clone())
        }
    }
    std::fs::create_dir_all(dir)?;
    let window = MinimalSoftwareWindow::new(RepaintBufferType::NewBuffer);
    slint::platform::set_platform(Box::new(Offscreen(window.clone()))).map_err(|e| format!("{e}"))?;
    let ui = HelpWindow::new()?;
    favor_ui::apply_language("ru");
    ui.set_user_name("Alex".into());
    let (w, h) = favor_ui::shot_size(900, 640);
    window.set_size(slint::PhysicalSize::new(w, h));
    if std::env::var_os("FAVOR_TOUCH").is_some() {
        ui.global::<Theme>().set_touch(true);
        ui.global::<Theme>().set_finger(1.0);
    }
    ui.show()?;

    // 4 choreographed release intro frames (`release-intro-1..4.png`).
    let version = favor_sys::updater::read_installed_version();
    let spec = IntroSpec::from_release("Uno", &version);
    ui.global::<Theme>().set_animations(true);
    ui.set_intro_digit(spec.digit.as_deref().unwrap_or("").into());
    ui.set_intro_subtitle(spec.subtitle.as_str().into());
    ui.set_intro_active(true);
    let initial = IntroFrame::sample(&spec, intro::SCREENSHOT_TIMES[0], true, false);
    let letters = build_letter_model(&initial);
    ui.set_intro_letters(ModelRc::from(letters.clone()));

    for (idx, &t) in intro::SCREENSHOT_TIMES.iter().enumerate() {
        let frame = IntroFrame::sample(&spec, t, true, false);
        apply_intro_frame(&ui, &letters, &frame);
        render_png(&window, w, h, &dir.join(format!("release-intro-{}.png", idx + 1)))?;
    }

    // 4 welcome tour pages (`help-0..3.png`).
    ui.set_intro_active(false);
    ui.set_tour_opacity(1.0);
    ui.set_tour_offset_y(0.0);
    ui.global::<Theme>().set_animations(false);
    for page in 0..4 {
        ui.set_page(page);
        render_png(&window, w, h, &dir.join(format!("help-{page}.png")))?;
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn screenshots_render_intro_and_tour() {
        let dir = std::env::temp_dir().join(format!("favor-help-shots-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        shots(&dir).expect("render screenshots");
        let mut frames = Vec::new();
        for i in 1..=4 {
            let p = dir.join(format!("release-intro-{i}.png"));
            let bytes = std::fs::read(&p).expect("intro png exists");
            assert!(bytes.len() > 2048, "intro frame {i} is unexpectedly tiny");
            frames.push(bytes);
        }
        // Each of the 4 intro moments must produce a distinct visual frame.
        for i in 0..frames.len() {
            for j in (i + 1)..frames.len() {
                assert_ne!(frames[i], frames[j], "intro frames {} and {} are identical", i + 1, j + 1);
            }
        }
        for page in 0..4 {
            let p = dir.join(format!("help-{page}.png"));
            assert!(std::fs::metadata(&p).map(|m| m.len() > 2048).unwrap_or(false));
        }
        let _ = std::fs::remove_dir_all(&dir);
    }
}
