//! `favor-oobe --first-run`: started by the compositor at every sign-in; a new account sees the
//! window once, then the welcome tour follows. Without arguments the window just opens.
//! `--screenshots DIR [LANG]` draws it without a screen.

use std::cell::RefCell;
use std::path::Path;
use std::rc::Rc;

use favor_config::{tr, Accent, Settings};
use favor_oobe::{choose, my_mark, Choice, WALLPAPERS};
use slint::{ComponentHandle, ModelRc, SharedString, VecModel};

slint::include_modules!();

/// "Deutsch — German", and which language each row is.
fn languages(query: &str) -> (Vec<SharedString>, Vec<usize>) {
    let q = query.trim().to_lowercase();
    favor_ui::languages()
        .iter()
        .enumerate()
        .filter(|(_, l)| q.is_empty() || l.native.to_lowercase().contains(&q) || l.english.to_lowercase().contains(&q))
        .map(|(i, l)| {
            let row = if l.native == l.english { l.native.to_string() } else { format!("{} — {}", l.native, l.english) };
            (SharedString::from(row), i)
        })
        .unzip()
}

fn show_languages(ui: &WelcomeWindow, query: &str, shown: &RefCell<Vec<usize>>) {
    let (rows, at) = languages(query);
    *shown.borrow_mut() = at;
    ui.set_language_items(ModelRc::new(VecModel::from(rows)));
}

fn fill(ui: &WelcomeWindow, s: &Settings) {
    let accents: Vec<slint::Color> = Accent::ALL.iter().map(|a| favor_ui::accent_color(*a)).collect();
    ui.set_accents(ModelRc::new(VecModel::from(accents)));
    ui.set_accent(Accent::ALL.iter().position(|a| *a == s.appearance.accent).map_or(-1, |i| i as i32));
    let picture = !s.appearance.wallpaper_image.trim().is_empty();
    ui.set_wallpaper(WALLPAPERS.iter().position(|w| *w == s.appearance.wallpaper && !picture).map_or(-1, |i| i as i32));
    ui.set_name(s.session.user_name.trim().into());
    let i = favor_ui::language_index(&s.locale.language).max(0) as usize;
    ui.set_language_label(favor_ui::languages().get(i).map_or("English", |l| l.native).into());
}

/// The next window of the first sign-in. It decides itself whether there is something to show.
fn tour() {
    let _ = std::process::Command::new("favor-help").arg("--first-run").spawn();
}

fn main() -> Result<(), Box<dyn std::error::Error>> {
    let args: Vec<String> = std::env::args().skip(1).collect();
    if args.first().map(String::as_str) == Some("--screenshots") {
        return shots(Path::new(args.get(1).map_or(".", String::as_str)), args.get(2).map_or("en", String::as_str));
    }
    let root = favor_config::favor_root();
    let first = args.iter().any(|a| a == "--first-run");
    let mark = my_mark(&root);
    if first && !mark.is_file() {
        tour();
        return Ok(());
    }

    favor_ui::prefer_software_renderer();
    let settings = Settings::load(&root);
    let ui = WelcomeWindow::new()?;
    favor_ui::init_app("favor-oobe", &settings.locale.language);
    let theme = ui.global::<Theme>();
    theme.set_dark(settings.appearance.dark);
    theme.set_accent(favor_ui::accent_color(settings.appearance.accent));
    theme.set_animations(settings.appearance.animations);
    favor_ui::apply_accessibility!(ui.global::<Theme>(), &settings);
    favor_ui::follow_settings!(ui, Theme);
    // The first steps are not left half way.
    favor_ui::on_back(|| true);
    fill(&ui, &settings);

    let weak = ui.as_weak();
    let apply = Rc::new(move |c: Choice| {
        let Some(ui) = weak.upgrade() else { return };
        let root = favor_config::favor_root();
        match choose(&root, &c) {
            Ok(()) => ui.set_message(Default::default()),
            Err(_) => ui.set_message(
                tr!(
                    "Не удалось сохранить: диск заполнен или недоступен для записи.",
                    "This could not be saved: the disk is full or cannot be written.",
                    "Не вдалося зберегти: диск заповнений або недоступний для запису."
                )
                .into(),
            ),
        }
        // What is really set now.
        let s = Settings::load(&root);
        ui.global::<Theme>().set_accent(favor_ui::accent_color(s.appearance.accent));
        favor_ui::apply_language(&s.locale.language);
        fill(&ui, &s);
    });
    let a = apply.clone();
    ui.on_accent_chosen(move |i| {
        if let Some(c) = Accent::ALL.get(i as usize) {
            a(Choice::Accent(*c));
        }
    });
    let a = apply.clone();
    ui.on_wallpaper_chosen(move |i| {
        if let Some(w) = WALLPAPERS.get(i as usize) {
            a(Choice::Wallpaper(*w));
        }
    });
    let shown = Rc::new(RefCell::new(Vec::new()));
    show_languages(&ui, "", &shown);
    let (weak, s) = (ui.as_weak(), shown.clone());
    ui.on_language_query(move |q| {
        if let Some(ui) = weak.upgrade() {
            show_languages(&ui, &q, &s);
        }
    });
    ui.on_language_picked(move |row| {
        let Some(i) = shown.borrow().get(row as usize).copied() else { return };
        apply(Choice::Language(favor_ui::language_code(i as i32).to_string()));
    });

    let weak = ui.as_weak();
    ui.on_open_program(move |what| {
        let program = match what {
            0 => "favor-migrate",
            1 => "favor-link",
            _ => "favor-store",
        };
        // This window runs as the system; what it opens is the person's.
        let started = favor_fileops::apps::user_command(&[program]).spawn();
        let Some(ui) = weak.upgrade() else { return };
        match started {
            Ok(mut child) => {
                std::thread::spawn(move || child.wait());
                ui.set_message(Default::default());
            }
            Err(_) => ui.set_message(tr!("Не удалось открыть эту программу.", "That program could not be opened.", "Не вдалося відкрити цю програму.").into()),
        }
    });
    ui.on_finish(|| {
        let _ = slint::quit_event_loop();
    });
    ui.run()?;
    // Closed in whatever way: seen, and never again. A window lost in a crash or a power cut
    // comes back at the next sign-in.
    if first {
        let _ = std::fs::remove_file(mark);
        tour();
    }
    Ok(())
}

fn shots(dir: &Path, lang: &str) -> Result<(), Box<dyn std::error::Error>> {
    use slint::platform::software_renderer::{MinimalSoftwareWindow, PremultipliedRgbaColor, RepaintBufferType};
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
    let ui = WelcomeWindow::new()?;
    favor_ui::apply_language(lang);
    ui.global::<Theme>().set_animations(false);
    ui.show()?;
    let mut s = Settings::default();
    s.session.user_name = "Olena".into();
    s.locale.language = lang.into();
    let draw = |name: &str, accent: Accent, dark: bool, touch: bool, (w, h): (u32, u32)| -> Result<(), Box<dyn std::error::Error>> {
        let theme = ui.global::<Theme>();
        theme.set_dark(dark);
        theme.set_touch(touch);
        theme.set_finger(f32::from(u8::from(touch)));
        theme.set_accent(favor_ui::accent_color(accent));
        window.set_size(slint::PhysicalSize::new(w, h));
        if std::env::var_os("FAVOR_TOUCH").is_some() {
            ui.global::<Theme>().set_touch(true);
            ui.global::<Theme>().set_finger(1.0);
        }
        slint::platform::update_timers_and_animations();
        let mut buf = vec![PremultipliedRgbaColor::default(); (w * h) as usize];
        window.request_redraw();
        window.draw_if_needed(|r| {
            r.render(&mut buf, w as usize);
        });
        let mut enc = png::Encoder::new(std::fs::File::create(dir.join(format!("{name}.png")))?, w, h);
        enc.set_color(png::ColorType::Rgba);
        enc.set_depth(png::BitDepth::Eight);
        let bytes: Vec<u8> = buf.iter().flat_map(|p| [p.red, p.green, p.blue, p.alpha]).collect();
        enc.write_header()?.write_image_data(&bytes)?;
        Ok(())
    };
    fill(&ui, &s);
    draw("welcome-dark", s.appearance.accent, true, false, (760, 800))?;
    s.appearance.accent = Accent::Violet;
    s.appearance.wallpaper = favor_config::LiveWallpaper::Hills;
    s.session.user_name.clear();
    fill(&ui, &s);
    ui.set_message(tr!("Не удалось открыть эту программу.", "That program could not be opened.", "Не вдалося відкрити цю програму.").into());
    draw("welcome-light", s.appearance.accent, false, false, (760, 800))?;
    draw("welcome-narrow", s.appearance.accent, false, false, (440, 900))?;
    ui.set_message(Default::default());
    draw("welcome-touch", s.appearance.accent, true, true, (1000, 1100))?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_language_is_found_by_either_name() {
        assert_eq!(languages("").0.len(), favor_ui::languages().len());
        for q in ["Deutsch", "german"] {
            let (_, at) = languages(q);
            assert!(at.iter().any(|i| favor_ui::language_code(*i as i32) == "de"));
        }
        assert!(languages("no such language").0.is_empty());
    }
}
