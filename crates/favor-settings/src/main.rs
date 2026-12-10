//! FavorOS Settings. Reads and writes `favor_config::Settings`; the compositor and shell pick the
//! changes up from the file. `favor-settings --screenshots <dir>` renders every page off-screen
//! (for reviews and tests).

mod about;
mod account;
mod audio;
mod clock;
mod defaultapps;
mod display;
mod extras;
mod installed;
mod users;
mod keyboard;
mod net;
mod netconf;
mod pictures;
mod power;
mod printers;
mod system;
mod updates;
mod usb;
mod vpn;
mod xkbcat;

use slint::{ComponentHandle, Image, ModelRc, SharedString, VecModel};
use std::rc::Rc;
use favor_config::{
    Accent, ClickMethod, DockPosition, DockVisibility, GestureFingers, LiveWallpaper,
    MinimizeStyle, Settings, WallpaperFps,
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

fn thumb(bytes: &[u8]) -> Image {
    let img = image::load_from_memory(bytes)
        .map(|i| i.to_rgba8())
        .unwrap_or_default();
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
    let t = thumbs!(
        "aurora",
        "waves",
        "particles",
        "folds",
        "hills",
        "petals",
        "prism",
        "bloom",
        "dunes",
        "horizon"
    );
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

/// Checks bit `bit` in a `/proc/bus/input/devices` bitmap line (MSB-first hex `unsigned long` words).
fn proc_bitmap_has_bit(hex_words: &str, bit: usize) -> bool {
    let bits_per_word = usize::BITS as usize;
    let word_idx = bit / bits_per_word;
    let bit_idx = bit % bits_per_word;
    hex_words
        .split_whitespace()
        .rev()
        .nth(word_idx)
        .and_then(|w| usize::from_str_radix(w, 16).ok())
        .is_some_and(|word| (word >> bit_idx) & 1 != 0)
}

/// Returns true if `/proc/bus/input/devices` contents list at least one touchpad device.
fn detect_touchpad_in_proc(proc_devices: &str) -> bool {
    // Linux input-event-codes.h constants.
    const EV_KEY: usize = 0x01;
    const EV_ABS: usize = 0x03;
    const ABS_X: usize = 0x00;
    const ABS_Y: usize = 0x01;
    const BTN_TOOL_PEN: usize = 0x140;
    const BTN_TOOL_FINGER: usize = 0x145;
    const INPUT_PROP_DIRECT: usize = 0x01;

    let mut is_name_match = false;
    let mut has_ev_key = false;
    let mut has_ev_abs = false;
    let mut has_abs_xy = false;
    let mut has_finger = false;
    let mut has_pen = false;
    let mut has_direct = false;

    let is_block_touchpad = |name_match: bool,
                             ev_key: bool,
                             ev_abs: bool,
                             abs_xy: bool,
                             finger: bool,
                             pen: bool,
                             direct: bool| {
        name_match || (ev_key && ev_abs && abs_xy && finger && !pen && !direct)
    };

    for line in proc_devices.lines() {
        let trimmed = line.trim();
        if trimmed.is_empty() {
            if is_block_touchpad(
                is_name_match,
                has_ev_key,
                has_ev_abs,
                has_abs_xy,
                has_finger,
                has_pen,
                has_direct,
            ) {
                return true;
            }
            is_name_match = false;
            has_ev_key = false;
            has_ev_abs = false;
            has_abs_xy = false;
            has_finger = false;
            has_pen = false;
            has_direct = false;
            continue;
        }
        if let Some(name) = trimmed.strip_prefix("N: Name=") {
            let lower = name.to_ascii_lowercase();
            if lower.contains("touchpad") || lower.contains("trackpad") {
                is_name_match = true;
            }
        } else if let Some(bits) = trimmed.strip_prefix("B: EV=") {
            has_ev_key = proc_bitmap_has_bit(bits, EV_KEY);
            has_ev_abs = proc_bitmap_has_bit(bits, EV_ABS);
        } else if let Some(bits) = trimmed.strip_prefix("B: ABS=") {
            has_abs_xy = proc_bitmap_has_bit(bits, ABS_X) && proc_bitmap_has_bit(bits, ABS_Y);
        } else if let Some(bits) = trimmed.strip_prefix("B: KEY=") {
            has_finger = proc_bitmap_has_bit(bits, BTN_TOOL_FINGER);
            has_pen = proc_bitmap_has_bit(bits, BTN_TOOL_PEN);
        } else if let Some(bits) = trimmed.strip_prefix("B: PROP=") {
            has_direct = proc_bitmap_has_bit(bits, INPUT_PROP_DIRECT);
        }
    }

    is_block_touchpad(
        is_name_match,
        has_ev_key,
        has_ev_abs,
        has_abs_xy,
        has_finger,
        has_pen,
        has_direct,
    )
}

fn has_touchpad() -> bool {
    std::fs::read_to_string("/proc/bus/input/devices")
        .is_ok_and(|d| detect_touchpad_in_proc(&d))
}

fn load_into(ui: &SettingsWindow, s: &Settings) {
    ui.set_dark(s.appearance.dark);
    ui.set_auto_theme(s.appearance.auto_theme);
    ui.set_keep_file_cache(s.memory.keep_file_cache);
    ui.set_live_avatar(s.session.live_avatar);
    favor_ui::apply_accessibility!(ui.global::<Theme>(), &s);
    ui.set_accent(
        Accent::ALL
            .iter()
            .position(|a| *a == s.appearance.accent)
            .unwrap_or(0) as i32,
    );
    ui.set_accent_color(favor_ui::accent_color(s.appearance.accent));
    ui.set_wallpaper(
        WALLPAPERS
            .iter()
            .position(|(w, _)| *w == s.appearance.wallpaper)
            .unwrap_or(0) as i32,
    );
    ui.set_animate_wallpaper(s.appearance.animate_wallpaper);
    ui.set_wallpaper_fps(match s.appearance.wallpaper_fps {
        WallpaperFps::Eco => 0,
        WallpaperFps::Smooth => 1,
    });
    ui.set_wallpaper_audio_reactive(s.appearance.wallpaper_audio_reactive);
    ui.set_animations(s.appearance.animations);
    ui.global::<Theme>().set_animations(s.appearance.animations);
    ui.set_minimize_style(match s.appearance.minimize_style {
        MinimizeStyle::Genie => 0,
        MinimizeStyle::Scale => 1,
    });
    ui.set_blur(s.appearance.blur);
    ui.set_window_transparency(i32::from(s.appearance.window_transparency.min(favor_config::WINDOW_TRANSPARENCY_MAX)));
    ui.set_greeting(s.desktop.greeting);
    ui.set_desktop_icons(s.desktop.icons);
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
    ui.set_dock_window_previews(s.dock.window_previews);
    ui.set_show_seconds(s.panel.show_seconds);
    ui.set_show_date(s.panel.show_date);
    ui.set_auto_time(s.locale.auto_time);
    ui.set_auto_timezone(s.locale.auto_timezone);
    ui.set_clock_24h(s.panel.clock_24h);
    ui.set_battery_percent(s.panel.show_battery_percent);
    ui.set_language(favor_ui::language_index(&s.locale.language));
    ui.set_timezone_id(favor_ui::zones::canonical(&s.locale.timezone).into());
    ui.set_touchpad_speed(s.pointer.touchpad_speed.clamp(-1.0, 1.0) as f32);
    // Only show touchpad settings (and default to the touchpad tab) when a touchpad is present.
    let touchpad = has_touchpad();
    ui.set_has_touchpad(touchpad);
    ui.set_pointer_tab(i32::from(touchpad));
    ui.set_touchpad_natural_scroll(s.pointer.touchpad_natural_scroll);
    ui.set_tap_to_click(s.pointer.tap_to_click);
    ui.set_disable_while_typing(s.pointer.disable_while_typing);
    ui.set_touchpad_gestures(s.pointer.touchpad_gestures);
    ui.set_gesture_fingers(match s.pointer.gesture_fingers {
        GestureFingers::Three => 0,
        GestureFingers::Four => 1,
        GestureFingers::Both => 2,
    });
    ui.set_click_method(match s.pointer.click_method {
        ClickMethod::Clickfinger => 0,
        ClickMethod::ButtonAreas => 1,
    });
    ui.set_mouse_speed(s.pointer.mouse_speed.clamp(-1.0, 1.0) as f32);
    ui.set_mouse_natural_scroll(s.pointer.mouse_natural_scroll);
    ui.set_kb_repeat_delay(s.keyboard.repeat_delay.clamp(150, 1000) as f32);
    ui.set_kb_repeat_rate(s.keyboard.repeat_rate.clamp(5, 60) as f32);
    ui.set_kb_numlock(s.keyboard.numlock_on_start);
    ui.set_mouse_accel(s.pointer.mouse_accel_profile == favor_config::AccelProfile::Adaptive);
    ui.set_touchpad_accel(s.pointer.touchpad_accel_profile == favor_config::AccelProfile::Adaptive);
    ui.set_left_handed(s.pointer.left_handed);
    ui.set_middle_emulation(s.pointer.middle_click_emulation);
    ui.set_mouse_scroll(s.pointer.mouse_scroll_speed.clamp(0.25, 3.0) as f32);
    ui.set_touchpad_scroll(s.pointer.touchpad_scroll_speed.clamp(0.25, 3.0) as f32);
    ui.set_cursor_size(match s.pointer.cursor_size { 0..=27 => 0, 28..=39 => 1, 40..=55 => 2, _ => 3 });
    extras::load(ui, s);
    ui.set_fractional_scaling(s.display.fractional_scaling);
    ui.set_night_light(s.display.night_light);
    ui.set_night_temperature(s.display.night_light_temperature as f32);
    ui.set_night_scheduled(s.display.night_light_scheduled);
    ui.set_night_from(s.display.night_light_from.as_str().into());
    ui.set_night_to(s.display.night_light_to.as_str().into());
    ui.set_system_sounds_enabled(s.audio.system_sounds_enabled);
    ui.set_system_sounds_volume(s.audio.system_sounds_volume.min(100) as f32);
    ui.set_update_auto_check(s.updates.auto_check);
    ui.set_update_auto_install(s.updates.auto_install);
    power::load_config(ui, s);
}

fn store_from(ui: &SettingsWindow, s: &mut Settings) {
    s.appearance.dark = ui.get_dark();
    s.appearance.auto_theme = ui.get_auto_theme();
    s.memory.keep_file_cache = ui.get_keep_file_cache();
    s.session.live_avatar = ui.get_live_avatar().clamp(-1, 9);
    s.appearance.accent = Accent::ALL[ui.get_accent().clamp(0, 5) as usize];
    s.appearance.wallpaper = WALLPAPERS[ui.get_wallpaper().clamp(0, 9) as usize].0;
    s.appearance.animate_wallpaper = ui.get_animate_wallpaper();
    s.appearance.wallpaper_fps = if ui.get_wallpaper_fps() == 1 {
        WallpaperFps::Smooth
    } else {
        WallpaperFps::Eco
    };
    s.appearance.wallpaper_audio_reactive = ui.get_wallpaper_audio_reactive();
    s.appearance.animations = ui.get_animations();
    s.appearance.minimize_style = if ui.get_minimize_style() == 1 {
        MinimizeStyle::Scale
    } else {
        MinimizeStyle::Genie
    };
    s.appearance.blur = ui.get_blur();
    s.appearance.window_transparency = ui.get_window_transparency().clamp(0, i32::from(favor_config::WINDOW_TRANSPARENCY_MAX)) as u8;
    s.desktop.greeting = ui.get_greeting();
    s.desktop.icons = ui.get_desktop_icons();
    s.dock.position = [DockPosition::Bottom, DockPosition::Left, DockPosition::Right]
        [ui.get_dock_position().clamp(0, 2) as usize];
    s.dock.visibility = [
        DockVisibility::Always,
        DockVisibility::Intelligent,
        DockVisibility::AutoHide,
    ][ui.get_dock_visibility().clamp(0, 2) as usize];
    s.dock.icon_size = ui.get_dock_size().round().clamp(32.0, 72.0) as u32;
    s.dock.magnification = ui.get_magnification();
    s.dock.window_previews = ui.get_dock_window_previews();
    s.panel.show_seconds = ui.get_show_seconds();
    s.panel.show_date = ui.get_show_date();
    s.locale.auto_time = ui.get_auto_time();
    s.locale.auto_timezone = ui.get_auto_timezone();
    s.panel.clock_24h = ui.get_clock_24h();
    s.panel.show_battery_percent = ui.get_battery_percent();
    s.locale.language = favor_ui::language_code(ui.get_language())
        .to_string();
    let zone = ui.get_timezone_id();
    if !zone.is_empty() {
        s.locale.timezone = zone.to_string();
    }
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
    s.pointer.click_method = if ui.get_click_method() == 1 {
        ClickMethod::ButtonAreas
    } else {
        ClickMethod::Clickfinger
    };
    s.pointer.mouse_speed = f64::from(ui.get_mouse_speed()).clamp(-1.0, 1.0);
    s.pointer.mouse_natural_scroll = ui.get_mouse_natural_scroll();
    s.keyboard.repeat_delay = (ui.get_kb_repeat_delay().round() as i32).clamp(150, 1000);
    s.keyboard.repeat_rate = (ui.get_kb_repeat_rate().round() as i32).clamp(5, 60);
    s.keyboard.numlock_on_start = ui.get_kb_numlock();
    let accel = |on: bool| if on { favor_config::AccelProfile::Adaptive } else { favor_config::AccelProfile::Flat };
    s.pointer.mouse_accel_profile = accel(ui.get_mouse_accel());
    s.pointer.touchpad_accel_profile = accel(ui.get_touchpad_accel());
    s.pointer.left_handed = ui.get_left_handed();
    s.pointer.middle_click_emulation = ui.get_middle_emulation();
    s.pointer.mouse_scroll_speed = f64::from(ui.get_mouse_scroll()).clamp(0.25, 3.0);
    s.pointer.touchpad_scroll_speed = f64::from(ui.get_touchpad_scroll()).clamp(0.25, 3.0);
    s.pointer.cursor_size = [24, 32, 48, 64][ui.get_cursor_size().clamp(0, 3) as usize];
    extras::store(ui, s);
    s.display.fractional_scaling = ui.get_fractional_scaling();
    s.display.night_light = ui.get_night_light();
    s.display.night_light_temperature = (ui.get_night_temperature().round() as u32).clamp(2500, 6000);
    s.display.night_light_scheduled = ui.get_night_scheduled();
    let hhmm = |t: &str, fallback: &str| {
        let ok = t.trim().split_once(':').is_some_and(|(h, m)| {
            h.parse::<u32>().is_ok_and(|h| h < 24) && m.len() == 2 && m.parse::<u32>().is_ok_and(|m| m < 60)
        });
        if ok { t.trim().to_string() } else { fallback.to_string() }
    };
    s.display.night_light_from = hhmm(&ui.get_night_from(), &s.display.night_light_from.clone());
    s.display.night_light_to = hhmm(&ui.get_night_to(), &s.display.night_light_to.clone());
    s.audio.system_sounds_enabled = ui.get_system_sounds_enabled();
    s.audio.system_sounds_volume = ui.get_system_sounds_volume().round().clamp(0.0, 100.0) as u32;
    s.updates.auto_check = ui.get_update_auto_check();
    s.updates.auto_install = ui.get_update_auto_install();
    account::store(ui, s);
    power::store_config(ui, s);
    s.appearance.wallpaper_image = pictures::selected_path(ui);
}

/// Firewall summary for its page; the full editor is the separate «Firewall» app.
fn load_firewall(ui: &SettingsWindow, root: &std::path::Path) {
    let cfg = favor_fwcore::FirewallConfig::load(root);
    ui.set_fw_enabled(cfg.enabled);
    ui.set_fw_profile(cfg.profile.as_key().into());
    ui.set_fw_rules(cfg.rules.iter().filter(|r| r.enabled).count() as i32);
}

/// Applies the zone system-wide at once (favor-init does the same at boot).
fn link_timezone(zone: &str) {
    favor_sys::timesync::link_timezone(zone);
}

/// "Deutsch — German" rows of the language picker matching `query`; also returns their indices.
fn language_rows(query: &str) -> (Vec<SharedString>, Vec<i32>) {
    let q = query.trim().to_lowercase();
    favor_ui::languages()
        .iter()
        .enumerate()
        .filter(|(_, l)| q.is_empty() || l.native.to_lowercase().contains(&q) || l.english.to_lowercase().contains(&q))
        .map(|(i, l)| {
            let row = if l.native == l.english { l.native.to_string() } else { format!("{} — {}", l.native, l.english) };
            (SharedString::from(row), i as i32)
        })
        .unzip()
}

fn wire_languages(ui: &SettingsWindow) {
    let shown = Rc::new(std::cell::RefCell::new(Vec::<i32>::new()));
    let set = {
        let shown = shown.clone();
        move |ui: &SettingsWindow, q: &str| {
            let (rows, idx) = language_rows(q);
            *shown.borrow_mut() = idx;
            ui.set_language_items(ModelRc::new(VecModel::from(rows)));
            ui.set_language_label(favor_ui::languages().get(ui.get_language() as usize).map(|l| l.native).unwrap_or("English").into());
        }
    };
    set(ui, "");
    let weak = ui.as_weak();
    let s2 = set.clone();
    ui.on_language_query(move |q| {
        if let Some(ui) = weak.upgrade() {
            s2(&ui, &q);
        }
    });
    let weak = ui.as_weak();
    ui.on_language_picked(move |row| {
        let Some(ui) = weak.upgrade() else { return };
        let Some(i) = shown.borrow().get(row as usize).copied() else { return };
        ui.set_language(i);
        set(&ui, "");
        ui.invoke_language_changed(i);
        ui.invoke_changed();
    });
}

/// The zone list of the language page in `lang`.
fn set_zone_names(ui: &SettingsWindow, zones: &favor_ui::zones::Picker, lang: &str) {
    zones.set_lang(lang);
    ui.set_timezone_label(zones.label_of(&ui.get_timezone_id()).into());
    ui.set_timezone_items(zones.query(""));
}

fn wire_zones(ui: &SettingsWindow, zones: &Rc<favor_ui::zones::Picker>) {
    let weak = ui.as_weak();
    let z = zones.clone();
    ui.on_timezone_query(move |q| {
        if let Some(ui) = weak.upgrade() {
            ui.set_timezone_items(z.query(&q));
        }
    });
    let weak = ui.as_weak();
    let z = zones.clone();
    ui.on_timezone_picked(move |row| {
        let (Some(ui), Some(zone)) = (weak.upgrade(), z.picked(row)) else { return };
        ui.set_timezone_id(zone.id.into());
        ui.set_timezone_label(z.label_of(zone.id).into());
        ui.invoke_changed();
    });
    let weak = ui.as_weak();
    ui.on_detect_timezone(move || {
        let Some(ui) = weak.upgrade() else { return };
        if ui.get_tz_detecting() {
            return;
        }
        ui.set_tz_detecting(true);
        let weak = ui.as_weak();
        std::thread::spawn(move || {
            let found = favor_sys::timesync::detect_timezone().map(|zone| {
                let label = favor_ui::zones::Picker::new(favor_config::i18n::lang()).label_of(&zone);
                (zone, label)
            });
            let _ = slint::invoke_from_event_loop(move || {
                let Some(ui) = weak.upgrade() else { return };
                ui.set_tz_detecting(false);
                if let Some((zone, label)) = found {
                    if ui.get_auto_timezone() && zone != ui.get_timezone_id().as_str() {
                        ui.set_timezone_label(label.into());
                        ui.set_timezone_id(zone.into());
                        ui.invoke_changed();
                    }
                }
            });
        });
    });
}

fn build_ui(settings: &Settings) -> Result<SettingsWindow, slint::PlatformError> {
    let ui = SettingsWindow::new()?;
    favor_ui::init_app("favor-settings", &settings.locale.language);
    ui.set_wallpapers(wallpaper_model());
    ui.set_languages(favor_ui::language_names());
    ui.set_about(about::collect());
    ui.on_matches(|title, query| title.to_lowercase().contains(query.to_lowercase().trim()));
    load_into(&ui, settings);
    Ok(ui)
}

fn main() -> Result<(), Box<dyn std::error::Error>> {
    favor_ui::prefer_software_renderer();
    let args: Vec<String> = std::env::args().collect();
    if let Some(i) = args.iter().position(|a| a == "--screenshots") {
        let dir = args.get(i + 1).cloned().unwrap_or_else(|| ".".into());
        return shots::render_all(std::path::Path::new(&dir));
    }

    let root = favor_config::favor_root();
    let settings = Rc::new(std::cell::RefCell::new(Settings::load(&root)));
    let ui = build_ui(&settings.borrow())?;
    favor_ui::follow_settings!(ui, Theme);
    let zones = favor_ui::zones::Picker::new(&settings.borrow().locale.language);
    set_zone_names(&ui, &zones, &settings.borrow().locale.language);
    wire_zones(&ui, &zones);
    wire_languages(&ui);

    let weak = ui.as_weak();
    let s2 = settings.clone();
    let root2 = root.clone();
    ui.on_changed(move || {
        let Some(ui) = weak.upgrade() else { return };
        let mut s = s2.borrow_mut();
        let audio_before = s.audio.clone();
        let live_before = s.session.live_avatar;
        store_from(&ui, &mut s);
        if s.session.live_avatar != live_before {
            account::sync_live_avatar(&root2, &s);
        }
        // Preview: system sounds switched on or their volume moved.
        if s.audio != audio_before && s.audio.system_sounds_enabled {
            favor_config::sound::play_at(favor_config::sound::event::BELL, s.audio.system_sounds_volume);
        }
        ui.set_accent_color(favor_ui::accent_color(s.appearance.accent));
        favor_ui::apply_accessibility!(ui.global::<Theme>(), &*s);
        link_timezone(&s.locale.timezone);
        if let Err(e) = s.save(&root2) {
            eprintln!("favor-settings: cannot save settings: {e}");
        }
    });
    extras::wire(&ui, settings.clone(), root.clone());
    // Settings → Sound → Event sounds: one switch per event, and a preview.
    {
        let push = |ui: &SettingsWindow, s: &Settings| {
            let on: Vec<bool> = favor_config::sound::ALL.iter().map(|e| !s.audio.muted_sounds.iter().any(|m| m == e)).collect();
            ui.set_event_sounds(ModelRc::new(VecModel::from(on)));
        };
        push(&ui, &settings.borrow());
        let weak = ui.as_weak();
        let s3 = settings.clone();
        let root3 = root.clone();
        ui.on_event_sound_toggled(move |i, on| {
            let Some(ui) = weak.upgrade() else { return };
            let Some(ev) = favor_config::sound::ALL.get(i as usize) else { return };
            let mut s = s3.borrow_mut();
            s.audio.muted_sounds.retain(|m| m != ev);
            if !on {
                s.audio.muted_sounds.push(ev.to_string());
            } else {
                favor_config::sound::play_at(ev, s.audio.system_sounds_volume);
            }
            if let Err(e) = s.save(&root3) {
                eprintln!("favor-settings: cannot save settings: {e}");
            }
            push(&ui, &s);
        });
        let s4 = settings.clone();
        ui.on_event_sound_preview(move |i| {
            if let Some(ev) = favor_config::sound::ALL.get(i as usize) {
                favor_config::sound::play_at(ev, s4.borrow().audio.system_sounds_volume.max(40));
            }
        });
    }
    installed::wire(&ui);
    users::wire(&ui, &root);
    net::wire(&ui);
    vpn::wire(&ui);
    netconf::wire(&ui);
    printers::wire(&ui);
    usb::wire(&ui);
    clock::wire(&ui, settings.clone());
    system::wire(&ui);
    audio::wire(&ui);
    power::wire(&ui);
    keyboard::wire(&ui, &root, settings.clone());
    account::load(&ui, &root, &settings.borrow());
    account::wire(&ui, &root, settings.clone());
    display::wire(&ui);
    updates::wire(&ui, &root, settings.clone());
    about::wire(&ui);
    load_firewall(&ui, &root);
    pictures::load(&ui, settings.borrow().appearance.wallpaper_image.clone());
    ui.on_open_licenses(|| {
        let _ = std::process::Command::new("favor-files").arg("/usr/share/licenses").spawn();
    });
    ui.on_open_firewall(|| {
        let _ = std::process::Command::new("favor-firewall").spawn();
    });
    {
        let weak = ui.as_weak();
        let root = root.clone();
        let zones = zones.clone();
        let s_lang = settings.clone();
        ui.on_language_changed(move |i| {
            let code = favor_ui::language_code(i);
            favor_ui::apply_language(code);
            if let Some(ui) = weak.upgrade() {
                set_zone_names(&ui, &zones, code);
                clock::relabel(&ui, code);
                keyboard::relabel(&ui, &root);
                display::relabel(&ui, code);
                account::relabel(&ui, code);
                users::relabel(&ui, code);
                updates::relabel(&ui, &s_lang.borrow(), code);
            }
        });
    }
    if let Some(page) = args
        .iter()
        .position(|a| a == "--page")
        .and_then(|i| args.get(i + 1))
        .and_then(|p| page_index(p))
    {
        ui.set_section(page);
    }
    // `--remove <desktop id>` (app menu → Uninstall): Apps page with that app's removal asked.
    if let Some(id) = args.iter().position(|a| a == "--remove").and_then(|i| args.get(i + 1)) {
        if let Some(i) = installed::index_of(id) {
            ui.set_section(16);
            ui.set_app_confirm(i);
        }
    }
    ui.run()?;
    Ok(())
}

/// `favor-settings --page <name>`: opens a page directly (desktop menu, dock, panel).
pub fn page_index(name: &str) -> Option<i32> {
    Some(match name {
        "appearance" | "wallpaper" => 0,
        "desktop" | "dock" => 1,
        "language" | "region" | "time" | "date" | "clock" | "timezone" => 2,
        "keyboard" => 3,
        "network" | "wifi" => 4,
        "bluetooth" => 5,
        "sound" | "audio" => 6,
        "remote" => 7,
        "about" | "system" | "gpu" => 8,
        "display" | "screen" => 9,
        "users" => 10,
        "updates" => 11,
        "firewall" => 12,
        "mouse" | "touchpad" | "pointer" => 13,
        "power" | "battery" => 14,
        "notifications" => 15,
        "apps" | "default-apps" => 16,
        "multitasking" => 17,
        "accessibility" | "a11y" => 18,
        "printers" | "printer" => 19,
        "usb" | "usb-devices" => 20,
        _ => return None,
    })
}

/// Off-screen page renders with the software renderer.
pub mod shots {
    use super::*;
    use slint::platform::software_renderer::{
        MinimalSoftwareWindow, PremultipliedRgbaColor, RepaintBufferType,
    };
    use slint::platform::{Platform, WindowAdapter};

    struct Offscreen(Rc<MinimalSoftwareWindow>);
    impl Platform for Offscreen {
        fn create_window_adapter(&self) -> Result<Rc<dyn WindowAdapter>, slint::PlatformError> {
            Ok(self.0.clone())
        }
    }

    const PAGES: [(i32, &str); 18] = [
        (4, "01-network"),
        (5, "02-bluetooth"),
        (9, "03-display"),
        (6, "04-sound"),
        (14, "05-power"),
        (0, "06-appearance"),
        (1, "07-desktop"),
        (13, "08-pointer"),
        (3, "09-keyboard"),
        (2, "10-language"),
        (10, "11-users"),
        (7, "12-remote"),
        (12, "13-firewall"),
        (11, "14-updates"),
        (8, "15-about"),
        (16, "16-apps"),
        (20, "17-usb"),
        (17, "18-multitasking"),
    ];

    fn render_frame(
        window: &MinimalSoftwareWindow,
        w: u32,
        h: u32,
        path: &std::path::Path,
    ) -> Result<(), Box<dyn std::error::Error>> {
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
        img.save(path)?;
        Ok(())
    }

    /// Renders a frame keeping its alpha (frosted-glass windows) and saves it as RGBA; with a
    /// `backdrop` also saves `<name>-over.png`: the frame over that picture blurred the way the
    /// compositor does it (1/5 scale, gaussian σ≈32 px, saturation ×1.2), to judge readability.
    fn render_glass_frame(
        window: &MinimalSoftwareWindow,
        w: u32,
        h: u32,
        path: &std::path::Path,
        backdrop: Option<&image::RgbaImage>,
    ) -> Result<(), Box<dyn std::error::Error>> {
        slint::platform::update_timers_and_animations();
        let mut buf = vec![PremultipliedRgbaColor::default(); (w * h) as usize];
        window.request_redraw();
        window.draw_if_needed(|r| {
            r.render(&mut buf, w as usize);
        });
        let mut img = image::RgbaImage::new(w, h);
        for (px, c) in img.pixels_mut().zip(buf.iter()) {
            let a = u32::from(c.alpha);
            let un = |v: u8| if a == 0 { 0 } else { (u32::from(v) * 255 / a).min(255) as u8 };
            *px = image::Rgba([un(c.red), un(c.green), un(c.blue), c.alpha]);
        }
        img.save(path)?;
        if let Some(bg) = backdrop {
            let mut over = bg.clone();
            for (o, c) in over.pixels_mut().zip(buf.iter()) {
                let k = 255 - u32::from(c.alpha);
                let mix = |b: u8, f: u8| ((u32::from(b) * k) / 255 + u32::from(f)).min(255) as u8;
                *o = image::Rgba([mix(o[0], c.red), mix(o[1], c.green), mix(o[2], c.blue), 255]);
            }
            let stem = path.file_stem().and_then(|s| s.to_str()).unwrap_or("glass");
            over.save(path.with_file_name(format!("{stem}-over.png")))?;
        }
        Ok(())
    }

    /// The picture from `FAVOR_SHOTS_BACKDROP`, cropped to `w`×`h` and blurred like the glass.
    fn glass_backdrop(w: u32, h: u32) -> Option<image::RgbaImage> {
        let path = std::env::var("FAVOR_SHOTS_BACKDROP").ok()?;
        let src = image::open(path).ok()?.to_rgba8();
        let (sw, sh) = (w / 5, h / 5);
        let small = image::imageops::resize(
            &image::DynamicImage::ImageRgba8(src).resize_to_fill(sw, sh, image::imageops::FilterType::Triangle).to_rgba8(),
            sw,
            sh,
            image::imageops::FilterType::Triangle,
        );
        let mut small = image::imageops::blur(&small, 6.4);
        for p in small.pixels_mut() {
            let l = 0.2126 * f32::from(p[0]) + 0.7152 * f32::from(p[1]) + 0.0722 * f32::from(p[2]);
            for i in 0..3 {
                p[i] = (l + (f32::from(p[i]) - l) * 1.2).clamp(0.0, 255.0) as u8;
            }
        }
        Some(image::imageops::resize(&small, w, h, image::imageops::FilterType::Triangle))
    }

    pub fn render_all(dir: &std::path::Path) -> Result<(), Box<dyn std::error::Error>> {
        std::fs::create_dir_all(dir)?;
        let window = MinimalSoftwareWindow::new(RepaintBufferType::NewBuffer);
        slint::platform::set_platform(Box::new(Offscreen(window.clone())))
            .map_err(|e| format!("{e}"))?;
        let settings = Settings::default();
        let ui = build_ui(&settings)?;
        ui.set_animations(false);
        ui.global::<Theme>().set_animations(false);
        let (w, h) = (1120u32, 820u32);
        window.set_size(slint::PhysicalSize::new(w, h));
        ui.show()?;
        net::demo_data(&ui);
        system::demo_data(&ui);
        audio::demo_data(&ui);
        power::demo_data(&ui);
        keyboard::wire(&ui, std::path::Path::new("/nonexistent"), Rc::new(std::cell::RefCell::new(settings.clone())));
        display::demo_data(&ui);
        pictures::load_now(&ui, 12);
        ui.set_picture(-1);
        updates::demo_data(&ui);
        about::demo_data(&ui);
        usb::demo_data(&ui);
        ui.set_has_touchpad(true);
        ui.set_pointer_tab(1);
        account::load(&ui, std::path::Path::new("/nonexistent"), &settings);
        ui.set_user_name("Alex".into());
        ui.set_hostname("FavorOS-PC".into());
        ui.set_has_password(true);
        ui.set_fw_enabled(true);
        ui.set_fw_profile("home".into());
        ui.set_fw_rules(2);
        ui.set_installed_apps(ModelRc::new(VecModel::from(vec![
            InstalledApp { index: 0, name: "Firefox".into(), source: "Flathub".into(), icon: Default::default(), kind: 1, removable: true },
            InstalledApp { index: 1, name: "GIMP".into(), source: "Fedora".into(), icon: Default::default(), kind: 2, removable: true },
            InstalledApp { index: 2, name: "WinBox".into(), source: "Windows".into(), icon: Default::default(), kind: 3, removable: true },
            InstalledApp { index: 3, name: "Проводник".into(), source: "FavorOS".into(), icon: Default::default(), kind: 0, removable: false },
        ])));

        // Render all pages in Russian (dark + light); FAVOR_SHOTS_LANG picks another language.
        let lang = std::env::var("FAVOR_SHOTS_LANG").unwrap_or_else(|_| "ru".into());
        let lang = favor_config::i18n::language(&lang).code;
        favor_ui::apply_language(lang);
        ui.set_language(favor_ui::language_index(lang));
        set_zone_names(&ui, &favor_ui::zones::Picker::new(lang), lang);
        clock::relabel(&ui, lang);
        keyboard::relabel(&ui, std::path::Path::new("/nonexistent"));
        display::relabel(&ui, lang);
        users::demo_data(&ui, lang);

        for (section, slug) in PAGES {
            for dark in [true, false] {
                ui.set_section(section);
                ui.set_dark(dark);
                let suffix = if dark { "dark" } else { "light" };
                render_frame(&window, w, h, &dir.join(format!("{slug}-{suffix}.png")))?;
            }
        }

        // Frosted-glass windows (Window transparency 1 and 2): RGBA frames, and with
        // FAVOR_SHOTS_BACKDROP=<picture> the same frames over that picture blurred.
        let backdrop = glass_backdrop(w, h);
        for (section, slug) in [(0, "06-appearance"), (4, "01-network")] {
            for level in [1, 2] {
                for dark in [true, false] {
                    ui.set_section(section);
                    ui.set_dark(dark);
                    ui.global::<Theme>().set_window_transparency(level);
                    let suffix = if dark { "dark" } else { "light" };
                    let path = dir.join(format!("{slug}-glass{level}-{suffix}.png"));
                    render_glass_frame(&window, w, h, &path, backdrop.as_ref())?;
                }
            }
        }
        // The whole Appearance page (down to Effects → Window transparency), opaque and glass.
        let tall = 1560u32;
        let tall_backdrop = glass_backdrop(w, tall);
        window.set_size(slint::PhysicalSize::new(w, tall));
        ui.set_section(0);
        for level in [0, 1] {
            for dark in [true, false] {
                ui.set_dark(dark);
                ui.global::<Theme>().set_window_transparency(level);
                let suffix = if dark { "dark" } else { "light" };
                let path = dir.join(format!("06-appearance-full-glass{level}-{suffix}.png"));
                render_glass_frame(&window, w, tall, &path, tall_backdrop.as_ref())?;
            }
        }
        window.set_size(slint::PhysicalSize::new(w, h));
        ui.global::<Theme>().set_window_transparency(0);

        // Extra screenshot of the Bluetooth pairing confirmation dialog.
        ui.set_section(5);
        ui.set_dark(true);
        ui.set_bt_pair_device("Keychron K2 Pro".into());
        ui.set_bt_pair_code("482 910".into());
        ui.set_bt_pair_mode(1);
        render_frame(&window, w, h, &dir.join("02-bluetooth-pair-dialog-dark.png"))?;
        ui.set_bt_pair_mode(0);

        // Extra screenshots of the Users removal confirmation dialog (dark + light).
        ui.set_section(10);
        users::demo_delete_dialog(&ui, lang);
        for dark in [true, false] {
            ui.set_dark(dark);
            let suffix = if dark { "dark" } else { "light" };
            render_frame(&window, w, h, &dir.join(format!("11-users-delete-dialog-{suffix}.png")))?;
        }
        ui.set_del_user_open(false);

        // Extra screenshots of Keyboard custom layout shortcut + conflict warning (dark + light).
        ui.set_section(3);
        ui.set_kb_switch(5);
        ui.set_kb_layout_combo("Super + L".into());
        ui.set_kb_layout_conflict(
            favor_config::tr!(
                "Конфликт с системным сочетанием «{}» ({}). Измените сочетание или освободите его в списке ниже.",
                "Conflicts with system shortcut «{}» ({}). Choose another shortcut or unbind it below.",
                "Конфлікт із системним поєднанням «{}» ({}). Змініть поєднання або звільніть його в списку нижче.",
                favor_config::i18n::pick("Заблокировать экран", "Lock screen", "Заблокувати екран"),
                "Super + L"
            )
            .into(),
        );
        for dark in [true, false] {
            ui.set_dark(dark);
            let suffix = if dark { "dark" } else { "light" };
            render_frame(&window, w, h, &dir.join(format!("09-keyboard-custom-{suffix}.png")))?;
        }
        ui.set_kb_layout_conflict(SharedString::new());

        // Extra screenshots of Updates in downloading (40%), verifying (64%), and ready states (dark + light).
        render_updates_on(&ui, &window, w, h, lang, dir)?;

        Ok(())
    }

    fn render_updates_on(
        ui: &SettingsWindow,
        window: &MinimalSoftwareWindow,
        w: u32,
        h: u32,
        lang: &str,
        dir: &std::path::Path,
    ) -> Result<(), Box<dyn std::error::Error>> {
        ui.set_section(11);
        for (slug, setup) in [
            ("14-updates-downloading", updates::demo_downloading as fn(&SettingsWindow, &str)),
            ("14-updates-verifying", updates::demo_verifying as fn(&SettingsWindow, &str)),
            ("14-updates-ready", updates::demo_ready as fn(&SettingsWindow, &str)),
        ] {
            setup(ui, lang);
            for dark in [true, false] {
                ui.set_dark(dark);
                let suffix = if dark { "dark" } else { "light" };
                render_frame(window, w, h, &dir.join(format!("{slug}-{suffix}.png")))?;
            }
        }
        Ok(())
    }

    /// Standalone off-screen render of only the 6 Updates states (downloading 40%, verifying, ready × dark/light).
    pub fn render_updates_states(dir: &std::path::Path) -> Result<(), Box<dyn std::error::Error>> {
        std::fs::create_dir_all(dir)?;
        let window = MinimalSoftwareWindow::new(RepaintBufferType::NewBuffer);
        slint::platform::set_platform(Box::new(Offscreen(window.clone())))
            .map_err(|e| format!("{e}"))?;
        let settings = Settings::default();
        let ui = build_ui(&settings)?;
        ui.set_animations(false);
        ui.global::<Theme>().set_animations(false);
        let (w, h) = (1120u32, 820u32);
        window.set_size(slint::PhysicalSize::new(w, h));
        ui.show()?;
        let lang = std::env::var("FAVOR_SHOTS_LANG").unwrap_or_else(|_| "ru".into());
        let lang = favor_config::i18n::language(&lang).code;
        favor_ui::apply_language(lang);
        ui.set_language(favor_ui::language_index(lang));
        render_updates_on(&ui, &window, w, h, lang, dir)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::collections::HashSet;

    #[test]
    fn page_index_covers_all_sections() {
        for (name, expected) in [
            ("network", 4),
            ("bluetooth", 5),
            ("display", 9),
            ("sound", 6),
            ("power", 14),
            ("appearance", 0),
            ("desktop", 1),
            ("touchpad", 13),
            ("keyboard", 3),
            ("language", 2),
            ("users", 10),
            ("remote", 7),
            ("firewall", 12),
            ("updates", 11),
            ("about", 8),
            ("system", 8),
            ("gpu", 8),
        ] {
            assert_eq!(page_index(name), Some(expected));
        }
    }

    #[test]
    fn touchpad_detection_handles_mice_tablets_touchscreens_and_touchpads() {
        let mouse_and_kb = "\
I: Bus=0003 Vendor=046d Product=c077 Version=0111
N: Name=\"Logitech USB Optical Mouse\"
B: PROP=0
B: EV=17
B: KEY=70000 0 0 0 0
B: REL=903

I: Bus=0011 Vendor=0001 Product=0001 Version=ab41
N: Name=\"AT Translated Set 2 keyboard\"
B: PROP=0
B: EV=120013
B: KEY=402000000 3803078f800d001 feffffdfffefffff fffffffffffffffe
";
        assert!(!detect_touchpad_in_proc(mouse_and_kb));

        let qemu_tablet = "\
I: Bus=0003 Vendor=0627 Product=0001 Version=0000
N: Name=\"QEMU QEMU USB Tablet\"
B: PROP=0
B: EV=1f
B: KEY=70000 0 0 0 0
B: ABS=3
";
        assert!(!detect_touchpad_in_proc(qemu_tablet));

        let touchscreen = "\
I: Bus=0018 Vendor=04f3 Product=2a10 Version=0100
N: Name=\"ELAN9008:00 04F3:2A10\"
B: PROP=2
B: EV=1b
B: KEY=400 0 0 0 0 0
B: ABS=2e0800000000003
";
        assert!(!detect_touchpad_in_proc(touchscreen));

        let wacom_pen = "\
I: Bus=0003 Vendor=056a Product=0374 Version=0110
N: Name=\"Wacom Intuos S Pen\"
B: PROP=1
B: EV=1b
B: KEY=1c03 0 0 0 0 0
B: ABS=1000f000103
";
        assert!(!detect_touchpad_in_proc(wacom_pen));

        // Unnamed I2C-HID touchpad detected via evdev capabilities (EV_ABS + ABS_X/Y + BTN_TOOL_FINGER).
        let unnamed_i2c_touchpad = "\
I: Bus=0018 Vendor=04f3 Product=311c Version=0100
N: Name=\"ELAN050A:01 04F3:311C\"
B: PROP=5
B: EV=1b
B: KEY=e520 10000 0 0 0 0
B: ABS=2e0800000000003
";
        assert!(detect_touchpad_in_proc(unnamed_i2c_touchpad));

        // Apple Trackpad detected by name.
        let apple_trackpad = "\
I: Bus=0005 Vendor=004c Product=0265 Version=0100
N: Name=\"Apple Magic Trackpad\"
B: PROP=0
B: EV=17
";
        assert!(detect_touchpad_in_proc(apple_trackpad));
    }

    /// Ensures every `@tr("...")` string in `ui/settings.slint` has ru+uk entries in
    /// `po/translations.tsv` and in the generated `po/{ru,uk}/LC_MESSAGES/favor-settings.po`.
    #[test]
    fn translations_match_slint_ui() {
        let base = std::path::Path::new(env!("CARGO_MANIFEST_DIR"));
        let slint_src = std::fs::read_to_string(base.join("ui/settings.slint")).unwrap();
        let tsv = std::fs::read_to_string(base.join("../../i18n/ru.tsv")).unwrap();

        let mut ids: Vec<String> = Vec::new();
        let bytes = slint_src.as_bytes();
        let mut i = 0;
        while i + 5 < bytes.len() {
            if &bytes[i..i + 5] == b"@tr(\"" {
                i += 5;
                let start = i;
                while i < bytes.len() {
                    if bytes[i] == b'\\' && i + 1 < bytes.len() {
                        i += 2;
                        continue;
                    }
                    if bytes[i] == b'"' {
                        let s = &slint_src[start..i];
                        if !ids.iter().any(|x| x == s) {
                            ids.push(s.to_string());
                        }
                        break;
                    }
                    i += 1;
                }
            }
            i += 1;
        }

        let mut tsv_keys = HashSet::new();
        for line in tsv.lines() {
            if line.is_empty() || line.starts_with('#') {
                continue;
            }
            let parts: Vec<&str> = line.split('\t').collect();
            assert!(parts.len() >= 2, "bad i18n/ru.tsv line: {line:?}");
            tsv_keys.insert(parts[0].to_string());
        }

        let missing_tsv: Vec<&String> = ids.iter().filter(|id| !tsv_keys.contains(*id)).collect();
        assert!(missing_tsv.is_empty(), "missing in i18n/ru.tsv: {missing_tsv:?}");

        for lang in ["ru", "uk"] {
            let po = std::fs::read_to_string(
                base.join(format!("po/{lang}/LC_MESSAGES/favor-settings.po")),
            )
            .unwrap();
            for id in &ids {
                let needle = format!("msgid \"{id}\"");
                assert!(po.contains(&needle), "missing {needle} in {lang} .po");
            }
        }
    }

    /// Generates acceptance screenshots into `<repo>/docs/settings/` when run with `--ignored`.
    #[test]
    #[ignore]
    fn render_docs_screenshots() {
        let out = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../../docs/settings");
        shots::render_all(&out).expect("render screenshots into docs/settings");
    }
}
