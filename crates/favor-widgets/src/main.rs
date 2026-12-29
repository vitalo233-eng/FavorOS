//! FavorOS Widgets. `--desktop` puts the cards on the desktop (bottom layer); `--cards` tells which
//! are chosen and `--card NAME on|off` changes that, for the page in Settings. `--screenshots DIR`
//! draws pictures without a display.

mod desktop;

use std::path::Path;
use std::rc::Rc;
use std::time::Duration;

use favor_widgets::cards::{Card, Sampler};
use favor_widgets::*;
use slint::{ComponentHandle, ModelRc, VecModel};

slint::include_modules!();

pub fn card_to_slint(c: &Card) -> DeskCard {
    DeskCard {
        kind: c.kind.into(),
        x: 0.0,
        y: 0.0,
        title: c.title.as_str().into(),
        big: c.big.as_str().into(),
        note: c.note.as_str().into(),
        bars: ModelRc::new(VecModel::from(c.bars.clone())),
        percent: c.percent,
        lines: ModelRc::new(VecModel::from(
            c.lines.iter().map(|l| LineRow { title: l.title.as_str().into(), detail: l.detail.as_str().into(), value: l.value.as_str().into(), percent: l.percent, tone: l.tone }).collect::<Vec<_>>(),
        )),
        empty: c.empty.as_str().into(),
    }
}

/// The names the page of Settings uses.
fn card<'a>(c: &'a mut WidgetsConfig, name: &str) -> Option<&'a mut bool> {
    Some(match name {
        "desktop" => &mut c.on_desktop,
        "clock" => &mut c.show_clock,
        "agenda" => &mut c.show_agenda,
        "system" => &mut c.show_system_pulse,
        "batteries" => &mut c.show_batteries,
        "notes" => &mut c.show_notes,
        _ => return None,
    })
}

const CARDS: [&str; 6] = ["desktop", "clock", "agenda", "system", "batteries", "notes"];

fn load() -> WidgetsConfig {
    WidgetsConfig::load(&WidgetsConfig::default_path(), Some(&WidgetsConfig::legacy_path(&favor_config::favor_root())))
}

/// Keeps the choice and brings the desktop in line with it.
fn choose(name: &str, on: bool) -> std::io::Result<()> {
    let mut c = load();
    *card(&mut c, name).ok_or_else(|| std::io::Error::other("no such card"))? = on;
    set_autostart(c.on_desktop)?;
    c.save(&WidgetsConfig::default_path())?;
    // The desktop part reads the choice when it starts: start it again.
    if let Some(pid) = running_desktop_pid() {
        stop_desktop();
        for _ in 0..100 {
            if !Path::new(&format!("/proc/{pid}")).exists() {
                break;
            }
            std::thread::sleep(Duration::from_millis(20));
        }
    }
    if c.on_desktop {
        start_desktop()?;
    }
    Ok(())
}

mod shots {
    use super::*;
    use slint::platform::software_renderer::{MinimalSoftwareWindow, PremultipliedRgbaColor, RepaintBufferType};
    use slint::platform::{Platform, WindowAdapter};

    struct Offscreen(Rc<MinimalSoftwareWindow>);
    impl Platform for Offscreen {
        fn create_window_adapter(&self) -> Result<Rc<dyn WindowAdapter>, slint::PlatformError> {
            Ok(self.0.clone())
        }
    }

    fn frame(window: &MinimalSoftwareWindow, w: u32, h: u32, path: &Path, under: [u8; 3]) -> Result<(), Box<dyn std::error::Error>> {
        slint::platform::update_timers_and_animations();
        let mut buf = vec![PremultipliedRgbaColor::default(); (w * h) as usize];
        window.request_redraw();
        window.draw_if_needed(|r| {
            r.render(&mut buf, w as usize);
        });
        let mut img = image::RgbaImage::new(w, h);
        for (px, c) in img.pixels_mut().zip(buf.iter()) {
            // Premultiplied over the picture's own "wallpaper".
            let a = 255 - c.alpha as u32;
            let mix = |over: u8, below: u8| (over as u32 + below as u32 * a / 255).min(255) as u8;
            *px = image::Rgba([mix(c.red, under[0]), mix(c.green, under[1]), mix(c.blue, under[2]), 255]);
        }
        img.save(path)?;
        Ok(())
    }

    pub fn render_all(out: &Path) -> Result<(), Box<dyn std::error::Error>> {
        std::fs::create_dir_all(out)?;
        let window = MinimalSoftwareWindow::new(RepaintBufferType::NewBuffer);
        slint::platform::set_platform(Box::new(Offscreen(window.clone()))).map_err(|e| format!("{e}"))?;
        favor_ui::apply_language("ru");
        let demo = std::env::temp_dir().join(format!("favor-widgets-shots-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&demo);
        let bat = demo.join("power/BAT0");
        std::fs::create_dir_all(&bat)?;
        for (f, c) in [("type", "Battery"), ("capacity", "82"), ("status", "Charging"), ("model_name", "Основная батарея")] {
            std::fs::write(bat.join(f), c)?;
        }
        let hw = demo.join("sys/class/hwmon/hwmon0");
        std::fs::create_dir_all(&hw)?;
        for (f, c) in [("name", "k10temp"), ("temp1_label", "Tctl"), ("temp1_input", "54250")] {
            std::fs::write(hw.join(f), c)?;
        }
        let stat = demo.join("stat");
        let mut s = Sampler::new(WidgetsConfig::default());
        s.power_dir = demo.join("power");
        s.sys_dir = demo.join("sys");
        s.stat = stat.clone();
        s.notes = vec![("Список покупок".into(), "Молоко, хлеб".into()), ("Идеи для проекта".into(), String::new())];
        let (mut busy, mut total) = (1000u64, 10_000u64);
        for p in [10u64, 25, 40, 35, 60, 80, 55, 30, 20, 45, 70, 65, 40, 30, 25, 35, 50, 75, 60, 42] {
            std::fs::write(&stat, format!("cpu  {busy} 0 0 {} 0 0 0 0\n", total - busy))?;
            s.sample_cpu();
            busy += p;
            total += 100;
        }
        std::fs::write(&stat, format!("cpu  {busy} 0 0 {} 0 0 0 0\n", total - busy))?;
        s.sample_cpu();
        let cards = s.build(favor_calendar::now_unix_secs());
        for (dark, name) in [(true, "dark"), (false, "light")] {
            let ui = DesktopSurface::new()?;
            ui.global::<Theme>().set_animations(false);
            ui.global::<Theme>().set_dark(dark);
            desktop::stacked(&ui, cards.clone());
            window.set_size(slint::PhysicalSize::new(1280, 720));
            ui.show()?;
            let wall = if dark { [40, 70, 110] } else { [150, 190, 230] };
            // The real heights are known after the first frame.
            for _ in 0..3 {
                frame(&window, 1280, 720, &out.join(format!("desktop-{name}.png")), wall)?;
            }
            ui.hide()?;
        }
        let _ = std::fs::remove_dir_all(&demo);
        Ok(())
    }
}

fn done(r: Result<(), Box<dyn std::error::Error>>) {
    if let Err(e) = r {
        eprintln!("favor-widgets: {e}");
        std::process::exit(1);
    }
}

fn main() {
    favor_ui::prefer_software_renderer();
    favor_config::i18n::init_from_settings();
    let args: Vec<String> = std::env::args().skip(1).collect();
    let args: Vec<&str> = args.iter().map(String::as_str).collect();
    match args[..] {
        ["--desktop"] => done(desktop::run().map_err(|e| e.to_string().into())),
        ["--cards"] => {
            let mut c = load();
            for name in CARDS {
                println!("{name}={}", if card(&mut c, name) == Some(&mut true) { "on" } else { "off" });
            }
        }
        // For the widgets of the home screen, which the shell draws itself.
        ["--say"] => {
            let mut s = Sampler::new(WidgetsConfig { show_clock: false, show_agenda: true, show_system_pulse: false, show_batteries: true, show_notes: true, on_desktop: false });
            s.notes = favor_widgets::cards::read_notes();
            print!("{}", favor_widgets::cards::said(&s.build(favor_calendar::now_unix_secs())));
        }
        ["--card", name, on @ ("on" | "off")] => done(choose(name, on == "on").map_err(Into::into)),
        ["--screenshots", dir] => done(shots::render_all(Path::new(dir))),
        // The cards are chosen in Settings.
        _ => done(Err(favor_config::open_request::settings_page("widgets").into())),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn every_name_is_a_card() {
        let mut c = WidgetsConfig::default();
        for name in CARDS {
            *card(&mut c, name).unwrap() = false;
        }
        assert_eq!(c, WidgetsConfig { show_clock: false, show_agenda: false, show_system_pulse: false, show_batteries: false, show_notes: false, on_desktop: false });
        assert!(card(&mut c, "weather").is_none());
    }
}
