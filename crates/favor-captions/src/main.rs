//! `favor-captions --toggle` turns the captions on or off (the keys and the mark in the panel),
//! `--strip` is what runs while they are on, `--bridge` works for the page in Settings, where all
//! the choices are. `--screenshots DIR` draws the strip without a screen.

mod bridge;
mod strip;

use std::path::Path;
use std::rc::Rc;

use favor_captions::{engine, models, prefs, service};
use favor_config::Settings;
use slint::ComponentHandle;

slint::include_modules!();

fn main() -> Result<(), Box<dyn std::error::Error>> {
    favor_config::i18n::init_from_settings();
    let args: Vec<String> = std::env::args().skip(1).collect();
    match args.first().map(String::as_str) {
        Some("--strip") => return strip::run(),
        Some("--bridge") => return bridge::run(),
        Some("--screenshots") => return shots(Path::new(args.get(1).map_or(".", String::as_str))),
        Some("--toggle") => {
            let dir = service::runtime_dir()?;
            if service::status(&dir).is_some() {
                service::stop(&dir);
                return Ok(());
            }
            let home = favor_config::user_home();
            let c = prefs::load(&home, &Settings::load(&favor_config::favor_root()).captions);
            // What is missing is explained in Settings.
            if engine::find().is_some() && models::current(&home, &c.model_path).is_some() && bridge::start(&dir) {
                return Ok(());
            }
        }
        _ => {}
    }
    Err(favor_config::open_request::settings_page("captions").into())
}

fn shots(dir: &Path) -> Result<(), Box<dyn std::error::Error>> {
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
    let picture = |name: &str, (w, h): (u32, u32)| -> Result<(), Box<dyn std::error::Error>> {
        window.set_size(slint::PhysicalSize::new(w, h));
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
    let strip = CaptionStrip::new()?;
    strip.global::<Theme>().set_animations(false);
    strip.show()?;
    strip.set_shown(true);
    strip.set_letters(26.0);
    strip.set_text("Сьогодні говоримо про нову версію системи. Вона виходить уже цього тижня.".into());
    picture("strip", (1100, 126))?;
    strip.set_lines(2);
    strip.set_text("Ein sehr langer Satz, der nicht in zwei Zeilen passt, damit man sieht, was mit dem Anfang geschieht, wenn immer noch mehr dazukommt und niemand eine Pause macht, bis zum allerletzten Wort.".into());
    picture("strip-long", (700, 89))?;
    Ok(())
}

