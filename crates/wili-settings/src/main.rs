//! WiLi Settings. Reads and writes `wili_config::Settings`; the compositor and shell pick the
//! changes up from the file. `wili-settings --screenshots <dir>` renders every page off-screen
//! (for reviews and tests).

mod about;
mod net;
mod system;
mod keyboard;
mod xkbcat;
mod account;
mod display;
mod updates;
mod pictures;

use slint::{ComponentHandle, Image, ModelRc, SharedString, VecModel};
use std::rc::Rc;
use wili_config::{
    Accent, DockPosition, DockVisibility, GestureFingers, LiveWallpaper, Settings, WallpaperFps,
};

slint::include_modules!();

const WALLPAPERS: [(LiveWallpaper, &str); 10] = [
    (LiveWallpaper::Aurora, "aurora"),
    (LiveWallpaper::Waves, "waves"),
    (LiveWallpaper::Particles, "particles"),
    (LiveWallpaper::Folds, "folds"),
    (LiveWallpaper::Hills, "hills"),
    (LiveWallpaper::Petals, "petals"),
    (LiveWallpaper::Prism, "prism"),
    (LiveWallpaper::Bloom, "bloom"),
    (LiveWallpaper::Dunes, "dunes"),
    (LiveWallpaper::Horizon, "horizon"),
];

/// IANA zone and its label (city, offset) — the common zones for WiLi users first.
const TIMEZONES: &[(&str, &str)] = &[
    ("Europe/Kyiv", "Kyiv (UTC+2)"),
    ("Europe/Warsaw", "Warsaw (UTC+1)"),
    ("Europe/Berlin", "Berlin (UTC+1)"),
    ("Europe/London", "London (UTC+0)"),
    ("Europe/Moscow", "Moscow (UTC+3)"),
    ("Europe/Minsk", "Minsk (UTC+3)"),
    ("Asia/Almaty", "Almaty (UTC+5)"),
    ("Asia/Tbilisi", "Tbilisi (UTC+4)"),
    ("America/New_York", "New York (UTC−5)"),
    ("UTC", "UTC"),
];

fn thumb(bytes: &[u8]) -> Image {
    let img = image::load_from_memory(bytes).map(|i| i.to_rgba8()).unwrap_or_default();
    let (w, h) = img.dimensions();
    let buf = slint::SharedPixelBuffer::<slint::Rgba8Pixel>::clone_from_slice(img.as_raw(), w, h);
    Image::from_rgba8(buf)
}

macro_rules! thumbs {
    ($($k:literal),*) => {
        [$((include_bytes!(concat!("../ui/thumbs/", $k, "-dark.png")).as_slice(),
            include_bytes!(concat!("../ui/thumbs/", $k, "-light.png")).as_slice())),*]
    };
}

fn wallpaper_model() -> ModelRc<WallpaperItem> {
    let t = thumbs!("aurora", "waves", "particles", "folds", "hills", "petals", "prism", "bloom", "dunes", "horizon");
    let items: Vec<WallpaperItem> = WALLPAPERS
        .iter()
        .zip(t.iter())
        .map(|((_, key), (d, l))| WallpaperItem {
            key: (*key).into(),
            title: SharedString::new(),
            thumb_dark: thumb(d),
            thumb_light: thumb(l),
        })
        .collect();
    ModelRc::new(VecModel::from(items))
}

fn load_into(ui: &SettingsWindow, s: &Settings) {
    ui.set_dark(s.appearance.dark);
    ui.set_accent(Accent::ALL.iter().position(|a| *a == s.appearance.accent).unwrap_or(0) as i32);
    ui.set_accent_color(wili_ui::accent_color(s.appearance.accent));
    ui.set_wallpaper(WALLPAPERS.iter().position(|(w, _)| *w == s.appearance.wallpaper).unwrap_or(0) as i32);
    ui.set_animate_wallpaper(s.appearance.animate_wallpaper);
    ui.set_wallpaper_fps(match s.appearance.wallpaper_fps {
        WallpaperFps::Eco => 0,
        WallpaperFps::Smooth => 1,
    });
    ui.set_animations(s.appearance.animations);
    ui.global::<Theme>().set_animations(s.appearance.animations);
    ui.set_blur(s.appearance.blur);
    ui.set_greeting(s.desktop.greeting);
    ui.set_desktop_icons(s.desktop.icons);
    ui.set_workspaces(s.desktop.workspaces as i32);
    ui.set_dock_position(match s.dock.position {
        DockPosition::Bottom => 0,
        DockPosition::Left => 1,
        DockPosition::Right => 2,
    });
    ui.set_dock_visibility(match s.dock.visibility {
        DockVisibility::Always => 0,
        DockVisibility::Intelligent => 1,
        DockVisibility::AutoHide => 2,
    });
    ui.set_dock_size(s.dock.icon_size as f32);
    ui.set_magnification(s.dock.magnification);
    ui.set_show_seconds(s.panel.show_seconds);
    ui.set_clock_24h(s.panel.clock_24h);
    ui.set_battery_percent(s.panel.show_battery_percent);
    ui.set_language(wili_ui::LANGUAGES.iter().position(|(c, _)| *c == s.locale.language).unwrap_or(0) as i32);
    ui.set_timezone(TIMEZONES.iter().position(|(z, _)| *z == s.locale.timezone).unwrap_or(0) as i32);
    ui.set_touchpad_speed(s.pointer.touchpad_speed.clamp(-1.0, 1.0) as f32);
    ui.set_touchpad_natural_scroll(s.pointer.touchpad_natural_scroll);
    ui.set_tap_to_click(s.pointer.tap_to_click);
    ui.set_disable_while_typing(s.pointer.disable_while_typing);
    ui.set_touchpad_gestures(s.pointer.touchpad_gestures);
    ui.set_gesture_fingers(match s.pointer.gesture_fingers {
        GestureFingers::Three => 0,
        GestureFingers::Four => 1,
        GestureFingers::Both => 2,
    });
    ui.set_mouse_speed(s.pointer.mouse_speed.clamp(-1.0, 1.0) as f32);
    ui.set_mouse_natural_scroll(s.pointer.mouse_natural_scroll);
}

fn store_from(ui: &SettingsWindow, s: &mut Settings) {
    s.appearance.dark = ui.get_dark();
    s.appearance.accent = Accent::ALL[ui.get_accent().clamp(0, 5) as usize];
    s.appearance.wallpaper = WALLPAPERS[ui.get_wallpaper().clamp(0, 9) as usize].0;
    s.appearance.animate_wallpaper = ui.get_animate_wallpaper();
    s.appearance.wallpaper_fps = if ui.get_wallpaper_fps() == 1 {
        WallpaperFps::Smooth
    } else {
        WallpaperFps::Eco
    };
    s.appearance.animations = ui.get_animations();
    s.appearance.blur = ui.get_blur();
    s.desktop.greeting = ui.get_greeting();
    s.desktop.icons = ui.get_desktop_icons();
    s.desktop.workspaces = ui.get_workspaces().clamp(1, 9) as u32;
    s.dock.position = [DockPosition::Bottom, DockPosition::Left, DockPosition::Right][ui.get_dock_position().clamp(0, 2) as usize];
    s.dock.visibility =
        [DockVisibility::Always, DockVisibility::Intelligent, DockVisibility::AutoHide][ui.get_dock_visibility().clamp(0, 2) as usize];
    s.dock.icon_size = ui.get_dock_size().round().clamp(32.0, 72.0) as u32;
    s.dock.magnification = ui.get_magnification();
    s.panel.show_seconds = ui.get_show_seconds();
    s.panel.clock_24h = ui.get_clock_24h();
    s.panel.show_battery_percent = ui.get_battery_percent();
    s.locale.language = wili_ui::LANGUAGES[ui.get_language().clamp(0, 2) as usize].0.to_string();
    s.locale.timezone = TIMEZONES[ui.get_timezone().clamp(0, TIMEZONES.len() as i32 - 1) as usize].0.to_string();
    s.pointer.touchpad_speed = f64::from(ui.get_touchpad_speed()).clamp(-1.0, 1.0);
    s.pointer.touchpad_natural_scroll = ui.get_touchpad_natural_scroll();
    s.pointer.tap_to_click = ui.get_tap_to_click();
    s.pointer.disable_while_typing = ui.get_disable_while_typing();
    s.pointer.touchpad_gestures = ui.get_touchpad_gestures();
    s.pointer.gesture_fingers = match ui.get_gesture_fingers() {
        0 => GestureFingers::Three,
        1 => GestureFingers::Four,
        _ => GestureFingers::Both,
    };
    s.pointer.mouse_speed = f64::from(ui.get_mouse_speed()).clamp(-1.0, 1.0);
    s.pointer.mouse_natural_scroll = ui.get_mouse_natural_scroll();
    account::store(ui, s);
    s.appearance.wallpaper_image = pictures::selected_path(ui);
}

/// Firewall summary for its page; the full editor is the separate «Firewall» app.
fn load_firewall(ui: &SettingsWindow, root: &std::path::Path) {
    let cfg = winos_firewall::FirewallConfig::load(root);
    ui.set_fw_enabled(cfg.enabled);
    ui.set_fw_profile(cfg.profile.as_key().into());
    ui.set_fw_rules(cfg.rules.iter().filter(|r| r.enabled).count() as i32);
}

/// Applies the zone system-wide at once (winos-init does the same at boot).
fn link_timezone(zone: &str) {
    let file = std::path::Path::new("/usr/share/zoneinfo").join(zone);
    if zone.contains("..") || !file.is_file() {
        return;
    }
    if std::fs::read_link("/etc/localtime").ok().as_deref() == Some(file.as_path()) {
        return;
    }
    let _ = std::fs::remove_file("/etc/localtime");
    let _ = std::os::unix::fs::symlink(&file, "/etc/localtime");
    let _ = std::fs::write("/etc/timezone", format!("{zone}\n"));
}

/// City names of `TIMEZONES` in ru/uk (same order).
const ZONES_RU: [&str; 10] = ["Киев", "Варшава", "Берлин", "Лондон", "Москва", "Минск", "Алматы", "Тбилиси", "Нью-Йорк", "UTC"];
const ZONES_UK: [&str; 10] = ["Київ", "Варшава", "Берлін", "Лондон", "Москва", "Мінськ", "Алмати", "Тбілісі", "Нью-Йорк", "UTC"];

fn set_zone_names(ui: &SettingsWindow, lang: &str) {
    let zones: Vec<SharedString> = TIMEZONES
        .iter()
        .enumerate()
        .map(|(i, (_, l))| {
            let local = match lang {
                "ru" => ZONES_RU.get(i),
                "uk" => ZONES_UK.get(i),
                _ => None,
            };
            match (local, l.split_once(" (")) {
                (Some(city), Some((_, off))) => format!("{city} ({off}").into(),
                _ => (*l).into(),
            }
        })
        .collect();
    ui.set_timezones(ModelRc::new(VecModel::from(zones)));
}

fn build_ui(settings: &Settings) -> Result<SettingsWindow, slint::PlatformError> {
    let ui = SettingsWindow::new()?;
    wili_ui::init_app("wili-settings", &settings.locale.language);
    ui.set_wallpapers(wallpaper_model());
    let langs: Vec<SharedString> = wili_ui::LANGUAGES.iter().map(|(_, n)| (*n).into()).collect();
    ui.set_languages(ModelRc::new(VecModel::from(langs)));
    set_zone_names(&ui, &settings.locale.language);
    ui.set_about(about::collect());
    ui.on_matches(|title, query| title.to_lowercase().contains(query.to_lowercase().trim()));
    load_into(&ui, settings);
    Ok(ui)
}

fn main() -> Result<(), Box<dyn std::error::Error>> {
    wili_ui::prefer_software_renderer();
    let args: Vec<String> = std::env::args().collect();
    if let Some(i) = args.iter().position(|a| a == "--screenshots") {
        let dir = args.get(i + 1).cloned().unwrap_or_else(|| ".".into());
        return shots::render_all(std::path::Path::new(&dir));
    }

    let root = wili_config::winos_root();
    let settings = Rc::new(std::cell::RefCell::new(Settings::load(&root)));
    let ui = build_ui(&settings.borrow())?;

    let weak = ui.as_weak();
    let s2 = settings.clone();
    let root2 = root.clone();
    ui.on_changed(move || {
        let Some(ui) = weak.upgrade() else { return };
        let mut s = s2.borrow_mut();
        store_from(&ui, &mut s);
        ui.set_accent_color(wili_ui::accent_color(s.appearance.accent));
        link_timezone(&s.locale.timezone);
        if let Err(e) = s.save(&root2) {
            eprintln!("wili-settings: cannot save settings: {e}");
        }
    });
    net::wire(&ui);
    system::wire(&ui);
    keyboard::wire(&ui, &root);
    account::load(&ui, &root, &settings.borrow());
    account::wire(&ui, &root);
    display::wire(&ui);
    updates::wire(&ui, &root);
    load_firewall(&ui, &root);
    pictures::load(&ui, settings.borrow().appearance.wallpaper_image.clone());
    ui.on_open_firewall(|| {
        let _ = std::process::Command::new("wili-firewall").spawn();
    });
    {
        let weak = ui.as_weak();
        let root = root.clone();
        ui.on_language_changed(move |i| {
            let code = wili_ui::LANGUAGES[i.clamp(0, 2) as usize].0;
            wili_ui::apply_language(code);
            if let Some(ui) = weak.upgrade() {
                set_zone_names(&ui, code);
                keyboard::relabel(&ui, &root);
            }
        });
    }
    if let Some(page) = args.iter().position(|a| a == "--page").and_then(|i| args.get(i + 1)).and_then(|p| page_index(p)) {
        ui.set_section(page);
    }
    ui.run()?;
    Ok(())
}

/// `wili-settings --page <name>`: opens a page directly (desktop menu, dock, panel).
fn page_index(name: &str) -> Option<i32> {
    Some(match name {
        "appearance" | "wallpaper" => 0,
        "desktop" | "dock" => 1,
        "language" | "region" => 2,
        "keyboard" => 3,
        "network" | "wifi" => 4,
        "bluetooth" => 5,
        "sound" | "power" => 6,
        "remote" => 7,
        "about" => 8,
        "display" => 9,
        "users" => 10,
        "updates" => 11,
        "firewall" => 12,
        "mouse" | "touchpad" | "pointer" => 13,
        _ => return None,
    })
}

/// Off-screen page renders with the software renderer.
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

    pub fn render_all(dir: &std::path::Path) -> Result<(), Box<dyn std::error::Error>> {
        std::fs::create_dir_all(dir)?;
        let window = MinimalSoftwareWindow::new(RepaintBufferType::NewBuffer);
        slint::platform::set_platform(Box::new(Offscreen(window.clone()))).map_err(|e| format!("{e}"))?;
        let settings = Settings::default();
        let ui = build_ui(&settings)?;
        ui.set_animations(false);
        ui.global::<Theme>().set_animations(false);
        let (w, h) = (1080u32, 820u32);
        window.set_size(slint::PhysicalSize::new(w, h));
        ui.show()?;
        net::demo_data(&ui);
        system::demo_data(&ui);
        keyboard::wire(&ui, std::path::Path::new("/nonexistent"));
        display::demo_data(&ui);
        pictures::load_now(&ui, 12);
        ui.set_picture(1);
        updates::demo_data(&ui);
        account::load(&ui, std::path::Path::new("/nonexistent"), &settings);
        ui.set_user_name("Alex".into());
        ui.set_hostname("WiLi-PC".into());
        ui.set_has_password(true);
        ui.set_fw_enabled(true);
        ui.set_fw_profile("home".into());
        ui.set_fw_rules(2);
        // Keyboard dialogs (rendered once, Russian, after the page loop below).
        for (li, (lang, _)) in wili_ui::LANGUAGES.iter().enumerate() {
            wili_ui::apply_language(lang);
            ui.set_language(li as i32);
            set_zone_names(&ui, lang);
            keyboard::relabel(&ui, std::path::Path::new("/nonexistent"));
            for section in 0..14 {
                for dark in [true, false] {
                    ui.set_section(section);
                    ui.set_dark(dark);
                    slint::platform::update_timers_and_animations();
                    let mut buf = vec![PremultipliedRgbaColor::default(); (w * h) as usize];
                    window.request_redraw();
                    window.draw_if_needed(|r| {
                        r.render(&mut buf, w as usize);
                    });
                    let mut img = image::RgbaImage::new(w, h);
                    for (px, c) in img.pixels_mut().zip(buf.iter()) {
                        *px = image::Rgba([c.red, c.green, c.blue, 255]);
                    }
                    let name = dir.join(format!("settings-{lang}-{section}-{}.png", if dark { "dark" } else { "light" }));
                    img.save(&name)?;
                    if *lang == "ru" && section == 3 && dark {
                        for (n, step) in [("kb-add", 1), ("kb-variants", 2), ("kb-preview", 3)] {
                            match step {
                                1 => ui.invoke_kb_search("".into()),
                                2 => {
                                    ui.set_kb_dialog(1);
                                    ui.set_kb_query("рус".into());
                                    ui.invoke_kb_search("рус".into());
                                    ui.invoke_kb_open(0);
                                    ui.set_kb_selected(1);
                                }
                                _ => {
                                    ui.set_kb_dialog(0);
                                    ui.invoke_kb_preview(1);
                                }
                            }
                            if step == 1 {
                                ui.set_kb_dialog(1);
                            }
                            slint::platform::update_timers_and_animations();
                            let mut buf = vec![PremultipliedRgbaColor::default(); (w * h) as usize];
                            window.request_redraw();
                            window.draw_if_needed(|r| { r.render(&mut buf, w as usize); });
                            let mut img = image::RgbaImage::new(w, h);
                            for (px, c) in img.pixels_mut().zip(buf.iter()) {
                                *px = image::Rgba([c.red, c.green, c.blue, 255]);
                            }
                            img.save(dir.join(format!("settings-{n}.png")))?;
                        }
                        ui.set_kb_preview_open(false);
                        ui.set_kb_dialog(0);
                    }
                }
            }
        }
        Ok(())
    }
}
