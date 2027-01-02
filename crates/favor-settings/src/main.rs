//! FavorOS Settings. Reads and writes `favor_config::Settings`; the compositor and shell pick the
//! changes up from the file. `favor-settings --screenshots <dir>` renders every page off-screen
//! (for reviews and tests).

mod about;
mod account;
mod android;
mod audio;
mod battery;
mod captions;
mod fans;
mod memory;
mod studio;
mod clock;
mod defaultapps;
mod diskbench;
mod disks;
mod diskspage;
mod display;
mod extras;
mod gputuning;
mod graphics;
mod hotspot;
mod mobile;
mod installed;
mod users;
mod keyboard;
mod libwacom;
mod link;
mod privacy;
mod profile_edit;
mod profiles;
mod savednet;
mod sensors;
mod sizes;
mod sync;
mod usbcam;
mod watched;
mod widgets;
mod net;
mod netconf;
mod wifi_country;
mod pictures;
mod power;
mod processor;
mod ram;
mod always_on;
mod appfacts;
mod appinfo;
mod dock_parts;
mod notes_log;
mod vision;
mod wake;
mod face;
mod code;
mod fingerprint;
mod program_keys;
mod versions;
mod printers;
mod system;
mod systems;
mod tablet;
mod trust;
mod updates;
mod usb;
mod vpn;
mod xkbcat;

use slint::{ComponentHandle, Image, ModelRc, SharedString, VecModel};
use std::cell::RefCell;
use std::rc::Rc;
use favor_config::{
    Accent, ClickMethod, TabletAuto, DockPosition, DockStyle, MenuStyle, DockVisibility, GestureFingers, LiveWallpaper,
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
    ui.set_keep_file_cache(!s.memory.drop_file_cache);
    ui.set_live_avatar(s.session.live_avatar);
    favor_ui::apply_accessibility!(ui.global::<Theme>(), &s);
    sizes::show(ui, s);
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
    let d = &s.desktop;
    ui.set_desk_all_monitors(d.icons_all_monitors);
    ui.set_desk_icon_size(match d.icon_size.as_str() { "small" => 0, "large" => 2, _ => 1 });
    ui.set_desk_spacing(d.icon_spacing.min(2) as i32);
    ui.set_desk_sort(match d.icon_sort.as_str() { "kind" => 1, "modified" => 2, "size" => 3, _ => 0 });
    ui.set_desk_sort_desc(d.icon_sort_desc);
    ui.set_desk_auto_arrange(d.auto_arrange);
    ui.set_desk_corner(match d.arrange_corner.as_str() {
        "top-left" => 1,
        "bottom-right" => 2,
        "bottom-left" => 3,
        _ => 0,
    });
    ui.set_desk_fill(i32::from(d.arrange_rows));
    ui.set_desk_trash(d.show_trash);
    ui.set_desk_trash_auto(TRASH_AUTO_DAYS.iter().position(|&n| n == d.trash_auto_empty_days).unwrap_or(0) as i32);
    ui.set_desk_hidden(d.show_hidden);
    ui.set_dock_position(match s.dock.position {
        DockPosition::Bottom => 0,
        DockPosition::Left => 1,
        DockPosition::Right => 2,
    });
    ui.set_dock_tablet(i32::from(!s.dock.tablet_always));
    ui.set_dock_visibility(match s.dock.visibility {
        DockVisibility::Always => 0,
        DockVisibility::Intelligent => 1,
        DockVisibility::AutoHide => 2,
    });
    ui.set_dock_size(s.dock.icon_size as f32);
    ui.set_magnification(s.dock.magnification);
    ui.set_dock_style(i32::from(s.dock.style == DockStyle::Panel));
    ui.set_top_bar(s.dock.top_bar);
    ui.set_tablet_mode(s.desktop.tablet_mode);
    ui.set_tablet_auto(match s.desktop.tablet_auto {
        TabletAuto::Never => 0,
        TabletAuto::Ask => 1,
        TabletAuto::Always => 2,
    });
    ui.set_has_touch(favor_config::board::has_touch_screen());
    ui.set_gesture_hint(s.desktop.gesture_hint);
    ui.set_app_pinning(s.desktop.app_pinning);
    ui.set_power_camera(s.desktop.power_camera);
    ui.set_one_hand(s.desktop.one_hand);
    ui.set_one_hand_does(i32::from(s.desktop.one_hand_shade));
    ui.set_pin_locks(s.desktop.pin_locks);
    ui.set_lock_left(s.desktop.lock_left.index());
    ui.set_lock_right(s.desktop.lock_right.index());
    ui.set_lock_player(s.desktop.lock_player);
    ui.set_menu_style(i32::from(s.dock.menu == MenuStyle::Compact));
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
    ui.set_wheel_click(match s.pointer.middle_click {
        favor_config::MiddleClick::PasteSelected => 0,
        favor_config::MiddleClick::PasteClipboard => 1,
        favor_config::MiddleClick::Scroll => 2,
    });
    ui.set_mouse_scroll(s.pointer.mouse_scroll_speed.clamp(0.25, 3.0) as f32);
    ui.set_touchpad_scroll(s.pointer.touchpad_scroll_speed.clamp(0.25, 3.0) as f32);
    ui.set_cursor_size(match s.pointer.cursor_size { 0..=27 => 0, 28..=39 => 1, 40..=55 => 2, _ => 3 });
    tablet::load(ui, s);
    link::load(ui, s);
    privacy::load(ui, s);
    extras::load(ui, s);
    ui.set_fractional_scaling(s.display.fractional_scaling);
    ui.set_can_rotate(favor_config::board::can_rotate());
    ui.set_auto_rotate(s.display.rotates());
    ui.set_can_sense_light(favor_config::board::can_sense_light());
    ui.set_auto_light(s.display.auto_brightness);
    ui.set_night_light(s.display.night_light);
    ui.set_night_temperature(s.display.night_light_temperature as f32);
    ui.set_night_scheduled(s.display.night_light_scheduled);
    ui.set_night_from(s.display.night_light_from.as_str().into());
    ui.set_night_to(s.display.night_light_to.as_str().into());
    ui.set_system_sounds_enabled(s.audio.system_sounds_enabled);
    ui.set_system_sounds_volume(s.audio.system_sounds_volume.min(100) as f32);
    let l = &s.light;
    ui.set_has_light(!favor_config::case_lights().is_empty());
    ui.set_light_mode(l.mode as i32);
    ui.set_light_color(slint::Color::from_argb_encoded(0xff00_0000 | l.color));
    ui.set_light_brightness(l.brightness.clamp(5, 100) as f32);
    ui.set_light_charging(l.charging);
    ui.set_light_notifications(l.notifications);
    let f = &s.feedback;
    ui.set_has_motors(!favor_config::motors().is_empty());
    ui.set_touch_vibration(f.vibration);
    ui.set_touch_strength(f.strength.clamp(10, 100) as f32);
    ui.set_touch_vibrate_keys(f.vibrate_keys);
    ui.set_touch_vibrate_touch(f.vibrate_touch);
    ui.set_touch_key_sound(f.key_sound);
    ui.set_touch_sound(f.touch_sound);
    ui.set_touch_volume(f.volume.min(100) as f32);
    ui.set_update_auto_check(s.updates.auto_check);
    ui.set_update_auto_install(s.updates.auto_install);
    ui.set_gaming_gamebar_enabled(s.gaming.gamebar_enabled);
    ui.set_gaming_gamepad_guide(s.gaming.gamepad_guide_opens);
    ui.set_gaming_hud_pinned(s.gaming.hud_pinned);
    ui.set_gaming_hud_preset(match s.gaming.hud_preset {
        favor_config::HudPreset::Strip => 0,
        favor_config::HudPreset::Compact => 1,
        favor_config::HudPreset::Detailed => 2,
    });
    ui.set_gaming_replay_enabled(s.gaming.replay_enabled);
    ui.set_gaming_replay_seconds_idx(match s.gaming.replay_seconds {
        0..=20 => 0,
        21..=45 => 1,
        _ => 2,
    });
    ui.set_gaming_hud_corner(match s.gaming.hud_corner {
        favor_config::HudCorner::TopLeft => 0,
        favor_config::HudCorner::TopRight => 1,
        favor_config::HudCorner::BottomLeft => 2,
        favor_config::HudCorner::BottomRight => 3,
    });
    ui.set_gaming_replay_fps_idx(if s.gaming.replay_fps <= 30 { 0 } else { 1 });
    ui.set_gaming_xbox_enabled(s.gaming.xbox_enabled);
    ui.set_gaming_xbox_game_updates(xbox_game_updates(&favor_config::user_home()));
    ui.set_gaming_discord_enabled(s.gaming.discord_enabled);
    ui.set_gaming_steam_enabled(s.gaming.steam_enabled);
    power::load_config(ui, s);
    always_on::load_config(ui, s);
    wake::load_config(ui, s);
    vision::load_config(ui, s);
    dock_parts::load_config(ui, s);
}

fn store_from(ui: &SettingsWindow, s: &mut Settings) {
    s.appearance.dark = ui.get_dark();
    s.appearance.auto_theme = ui.get_auto_theme();
    s.memory.drop_file_cache = !ui.get_keep_file_cache();
    s.session.live_avatar = ui.get_live_avatar().clamp(-1, 9);
    s.appearance.accent = Accent::ALL[ui.get_accent().clamp(0, Accent::ALL.len() as i32 - 1) as usize];
    s.appearance.wallpaper = WALLPAPERS[(ui.get_wallpaper().max(0) as usize).min(WALLPAPERS.len() - 1)].0;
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
    {
        let d = &mut s.desktop;
        d.icons_all_monitors = ui.get_desk_all_monitors();
        d.icon_size = ["small", "medium", "large"][ui.get_desk_icon_size().clamp(0, 2) as usize].into();
        d.icon_spacing = ui.get_desk_spacing().clamp(0, 2) as u32;
        d.icon_sort = ["name", "kind", "modified", "size"][ui.get_desk_sort().clamp(0, 3) as usize].into();
        d.icon_sort_desc = ui.get_desk_sort_desc();
        d.auto_arrange = ui.get_desk_auto_arrange();
        d.arrange_corner =
            ["top-right", "top-left", "bottom-right", "bottom-left"][ui.get_desk_corner().clamp(0, 3) as usize].into();
        d.arrange_rows = ui.get_desk_fill() == 1;
        d.show_trash = ui.get_desk_trash();
        d.trash_auto_empty_days = TRASH_AUTO_DAYS[ui.get_desk_trash_auto().clamp(0, 3) as usize];
        d.show_hidden = ui.get_desk_hidden();
        d.icon_prefs_saved = true;
    }
    s.dock.position = [DockPosition::Bottom, DockPosition::Left, DockPosition::Right]
        [ui.get_dock_position().clamp(0, 2) as usize];
    s.dock.visibility = [
        DockVisibility::Always,
        DockVisibility::Intelligent,
        DockVisibility::AutoHide,
    ][ui.get_dock_visibility().clamp(0, 2) as usize];
    s.dock.icon_size = ui.get_dock_size().round().clamp(32.0, 72.0) as u32;
    s.dock.magnification = ui.get_magnification();
    s.dock.style = if ui.get_dock_style() == 1 { DockStyle::Panel } else { DockStyle::Floating };
    s.dock.top_bar = ui.get_top_bar();
    s.desktop.tablet_mode = ui.get_tablet_mode();
    s.dock.tablet_always = ui.get_dock_tablet() == 0;
    s.desktop.tablet_auto = [TabletAuto::Never, TabletAuto::Ask, TabletAuto::Always][ui.get_tablet_auto().clamp(0, 2) as usize];
    s.desktop.gesture_hint = ui.get_gesture_hint();
    s.desktop.app_pinning = ui.get_app_pinning();
    s.desktop.power_camera = ui.get_power_camera();
    s.desktop.one_hand = ui.get_one_hand();
    s.desktop.one_hand_shade = ui.get_one_hand_does() == 1;
    s.desktop.pin_locks = ui.get_pin_locks();
    s.desktop.lock_left = favor_config::LockShortcut::at(ui.get_lock_left());
    s.desktop.lock_right = favor_config::LockShortcut::at(ui.get_lock_right());
    s.desktop.lock_player = ui.get_lock_player();
    s.dock.menu = if ui.get_menu_style() == 1 { MenuStyle::Compact } else { MenuStyle::Spacious };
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
    s.pointer.middle_click = match ui.get_wheel_click() {
        1 => favor_config::MiddleClick::PasteClipboard,
        2 => favor_config::MiddleClick::Scroll,
        _ => favor_config::MiddleClick::PasteSelected,
    };
    s.pointer.mouse_scroll_speed = f64::from(ui.get_mouse_scroll()).clamp(0.25, 3.0);
    s.pointer.touchpad_scroll_speed = f64::from(ui.get_touchpad_scroll()).clamp(0.25, 3.0);
    s.pointer.cursor_size = [24, 32, 48, 64][ui.get_cursor_size().clamp(0, 3) as usize];
    tablet::store(ui, s);
    link::store(ui, s);
    privacy::store(ui, s);
    extras::store(ui, s);
    s.display.fractional_scaling = ui.get_fractional_scaling();
    // Left alone, the choice stays with the kind of device (keyboard taken off or put back).
    let default_rotate = s.display.rotates();
    if ui.get_can_rotate() && ui.get_auto_rotate() != default_rotate {
        s.display.auto_rotate = Some(ui.get_auto_rotate());
    }
    s.display.auto_brightness = ui.get_auto_light();
    s.display.night_light = ui.get_night_light();
    s.display.night_light_temperature = (ui.get_night_temperature().round() as u32).clamp(2500, 6000);
    s.display.night_light_scheduled = ui.get_night_scheduled();
    s.display.night_light_from = hhmm(&ui.get_night_from(), &s.display.night_light_from);
    s.display.night_light_to = hhmm(&ui.get_night_to(), &s.display.night_light_to);
    s.audio.system_sounds_enabled = ui.get_system_sounds_enabled();
    s.audio.system_sounds_volume = ui.get_system_sounds_volume().round().clamp(0.0, 100.0) as u32;
    s.light = favor_config::CaseLight {
        mode: match ui.get_light_mode() {
            1 => favor_config::LightMode::Steady,
            2 => favor_config::LightMode::Breathe,
            3 => favor_config::LightMode::Rainbow,
            _ => favor_config::LightMode::Off,
        },
        color: ui.get_light_color().as_argb_encoded() & 0xff_ffff,
        brightness: ui.get_light_brightness().round().clamp(5.0, 100.0) as u32,
        charging: ui.get_light_charging(),
        notifications: ui.get_light_notifications(),
    };
    s.feedback = favor_config::Feedback {
        vibration: ui.get_touch_vibration(),
        strength: ui.get_touch_strength().round().clamp(10.0, 100.0) as u32,
        vibrate_keys: ui.get_touch_vibrate_keys(),
        vibrate_touch: ui.get_touch_vibrate_touch(),
        key_sound: ui.get_touch_key_sound(),
        touch_sound: ui.get_touch_sound(),
        volume: ui.get_touch_volume().round().clamp(0.0, 100.0) as u32,
    };
    s.updates.auto_check = ui.get_update_auto_check();
    s.updates.auto_install = ui.get_update_auto_install();
    s.gaming.gamebar_enabled = ui.get_gaming_gamebar_enabled();
    s.gaming.gamepad_guide_opens = ui.get_gaming_gamepad_guide();
    s.gaming.hud_pinned = ui.get_gaming_hud_pinned();
    s.gaming.hud_preset = match ui.get_gaming_hud_preset() {
        0 => favor_config::HudPreset::Strip,
        2 => favor_config::HudPreset::Detailed,
        _ => favor_config::HudPreset::Compact,
    };
    s.gaming.replay_enabled = ui.get_gaming_replay_enabled();
    s.gaming.replay_seconds = match ui.get_gaming_replay_seconds_idx() {
        0 => 15,
        2 => 60,
        _ => 30,
    };
    s.gaming.hud_corner = match ui.get_gaming_hud_corner() {
        0 => favor_config::HudCorner::TopLeft,
        2 => favor_config::HudCorner::BottomLeft,
        3 => favor_config::HudCorner::BottomRight,
        _ => favor_config::HudCorner::TopRight,
    };
    s.gaming.replay_fps = if ui.get_gaming_replay_fps_idx() == 0 { 30 } else { 60 };
    s.gaming.xbox_enabled = ui.get_gaming_xbox_enabled();
    if let Err(e) = set_xbox_game_updates(&favor_config::user_home(), ui.get_gaming_xbox_game_updates()) {
        eprintln!("favor-settings: xbox game updates: {e}");
    }
    s.gaming.discord_enabled = ui.get_gaming_discord_enabled();
    s.gaming.steam_enabled = ui.get_gaming_steam_enabled();
    account::store(ui, s);
    power::store_config(ui, s);
    always_on::store_config(ui, s);
    wake::store_config(ui, s);
    vision::store_config(ui, s);
    dock_parts::store_config(ui, s);
    s.appearance.wallpaper_image = pictures::selected_path(ui);
}

/// "Empty the Trash automatically": never, after 1, 7 or 30 days.
const TRASH_AUTO_DAYS: [u32; 4] = [0, 1, 7, 30];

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
        wifi_country::relabel(&ui, favor_config::i18n::lang());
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
                        wifi_country::relabel(&ui, favor_config::i18n::lang());
                    }
                }
            });
        });
    });
}

fn build_ui(settings: &Settings) -> Result<SettingsWindow, slint::PlatformError> {
    let ui = SettingsWindow::new()?;
    favor_ui::init_app("favor-settings", &settings.locale.language);
    pages_go_back(&ui);
    ui.set_wallpapers(wallpaper_model());
    ui.set_languages(favor_ui::language_names());
    ui.set_about(about::collect());
    ui.on_matches(|title, query| title.to_lowercase().contains(query.to_lowercase().trim()));
    load_into(&ui, settings);
    Ok(ui)
}

/// xodus-service leaves the games alone while this file is there.
fn xbox_updates_off(home: &std::path::Path) -> std::path::PathBuf {
    home.join(".config/favor/xbox-updates-off")
}

fn xbox_game_updates(home: &std::path::Path) -> bool {
    !xbox_updates_off(home).exists()
}

fn set_xbox_game_updates(home: &std::path::Path, on: bool) -> std::io::Result<()> {
    if on == xbox_game_updates(home) {
        return Ok(());
    }
    let off = xbox_updates_off(home);
    if on {
        return std::fs::remove_file(off);
    }
    if let Some(dir) = off.parent() {
        std::fs::create_dir_all(dir)?;
    }
    std::fs::write(off, "")
}

/// A time as "HH:MM", or the one from before when it cannot be read.
fn hhmm(t: &str, fallback: &str) -> String {
    let ok = t.trim().split_once(':').is_some_and(|(h, m)| {
        h.parse::<u32>().is_ok_and(|h| h < 24) && m.len() == 2 && m.parse::<u32>().is_ok_and(|m| m < 60)
    });
    if ok { t.trim().to_string() } else { fallback.to_string() }
}

#[cfg(test)]
mod xbox_updates_tests {
    use super::*;

    #[test]
    fn the_switch_is_a_file_in_the_home_folder() {
        let home = std::env::temp_dir().join(format!("favor-xbox-upd-{}", std::process::id()));
        assert!(xbox_game_updates(&home));
        set_xbox_game_updates(&home, false).unwrap();
        assert!(!xbox_game_updates(&home));
        set_xbox_game_updates(&home, true).unwrap();
        set_xbox_game_updates(&home, true).unwrap();
        assert!(xbox_game_updates(&home));
        std::fs::remove_dir_all(&home).unwrap();
    }
}

/// The page was opened or left: what works only for one page starts and stops here.
fn shown(ui: &SettingsWindow, page: i32) {
    if shots::DRAWING.load(std::sync::atomic::Ordering::Relaxed) {
        return;
    }
    installed::shown(ui, page);
    appinfo::shown(ui, page);
    graphics::shown(ui, page);
    extras::shown(ui, page);
    link::shown(ui, page);
    usbcam::shown(ui, page);
    battery::shown(ui, page);
    fans::shown(ui, page);
    sensors::shown(ui, page);
    profiles::shown(ui, page);
    sync::shown(ui, page);
    trust::shown(ui, page);
    captions::shown(ui, page);
    widgets::shown(ui, page);
    processor::shown(ui, page);
    ram::shown(ui, page);
    gputuning::shown(ui, page);
}

/// "Back" returns to the page seen before.
fn pages_go_back(ui: &SettingsWindow) {
    let seen = Rc::new(RefCell::new(vec![ui.get_section()]));
    ui.on_section_shown({
        let (seen, weak) = (seen.clone(), ui.as_weak());
        move |page| {
            if let Some(ui) = weak.upgrade().filter(|_| page == 3) {
                program_keys::show(&ui);
            }
            if let Some(ui) = weak.upgrade().filter(|_| page == 26) {
                versions::show(&ui);
            }
            if let Some(ui) = weak.upgrade() {
                shown(&ui, page);
            }
            let mut seen = seen.borrow_mut();
            if seen.last() != Some(&page) {
                seen.push(page);
                if seen.len() > 50 {
                    seen.remove(0);
                }
            }
        }
    });
    // The page asked for at the start is the first one.
    slint::Timer::single_shot(std::time::Duration::ZERO, {
        let (seen, weak) = (seen.clone(), ui.as_weak());
        move || {
            if let Some(ui) = weak.upgrade() {
                *seen.borrow_mut() = vec![ui.get_section()];
            }
        }
    });
    ui.on_picked_from_list({
        let seen = seen.clone();
        move || seen.borrow_mut().clear()
    });
    let weak = ui.as_weak();
    favor_ui::on_back(move || {
        let Some(ui) = weak.upgrade() else { return false };
        if profiles::back(&ui) || sync::back(&ui) || trust::back(&ui) {
            return true;
        }
        // In a narrow window the first page came from the list and goes back to it.
        if ui.get_narrow() && seen.borrow().len() <= 1 {
            let inside = ui.get_paged();
            ui.set_paged(false);
            return inside;
        }
        let mut pages = seen.borrow_mut();
        if pages.len() <= 1 {
            return false;
        }
        pages.pop();
        let page = pages.last().copied().unwrap_or_default();
        drop(pages);
        ui.set_section(page);
        true
    });
}

fn main() -> Result<(), Box<dyn std::error::Error>> {
    // Started without rights (from the browser, say): the shell starts it again as the system.
    if favor_config::open_request::handed_over("favor-settings", &std::env::args().collect::<Vec<_>>()) {
        return Ok(());
    }
    favor_ui::prefer_software_renderer();
    let args: Vec<String> = std::env::args().collect();
    // Run by favor-init at startup, without a window.
    if args.iter().any(|a| a == "--automount-disks") {
        disks::mount_at_startup();
        return Ok(());
    }
    // Brings every USB device into the mode its rule names (Linux or Windows driver) and says
    // what changed: the same step the system makes after a change in Devices.
    if args.iter().any(|a| a == "--sync-usb-drivers") {
        let devices = favor_config::Settings::load(&favor_config::favor_root()).devices;
        for c in favor_sys::usb_mode::sync(&devices) {
            println!("{} -> {:?}", c.sys_name, c.to);
        }
        return Ok(());
    }
    if let Some(i) = args.iter().position(|a| a == "--screenshots") {
        let dir = args.get(i + 1).cloned().unwrap_or_else(|| ".".into());
        return shots::render_all(std::path::Path::new(&dir));
    }

    // A second start shows its page in the window that is open.
    use favor_ui::single;
    let first = match single::start(&favor_profiles::comp::runtime_dir(), "favor-settings", args.get(1..).unwrap_or_default().join("\0").as_bytes()) {
        single::Start::Handed => return Ok(()),
        single::Start::First(l, lock) => Some((l, lock)),
        single::Start::Unknown => None,
    };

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
    sizes::wire(&ui, settings.clone(), root.clone());
    // Settings → Sound → Vibration, Sounds of touches: the choice is felt and heard at once, that
    // is as soon as the shell has read it.
    {
        let weak = ui.as_weak();
        let sample = Rc::new(slint::Timer::default());
        ui.on_touch_changed(move |what| {
            let Some(ui) = weak.upgrade() else { return };
            ui.invoke_changed();
            sample.start(slint::TimerMode::SingleShot, std::time::Duration::from_millis(450), move || {
                favor_config::feel(&format!("sample {what}"));
            });
        });
    }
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
    appinfo::wire(&ui);
    android::wire(&ui);
    graphics::wire(&ui, settings.clone(), root.clone(), &args);
    users::wire(&ui, &root);
    net::wire(&ui);
    vpn::wire(&ui);
    netconf::wire(&ui);
    hotspot::wire(&ui);
    gputuning::wire(&ui);
    mobile::wire(&ui);
    wifi_country::wire(&ui);
    printers::wire(&ui);
    usb::wire(&ui);
    diskspage::wire(&ui);
    memory::wire(&ui);
    clock::wire(&ui, settings.clone());
    system::wire(&ui);
    systems::wire(&ui);
    audio::wire(&ui);
    studio::wire(&ui);
    power::wire(&ui);
    processor::wire(&ui);
    ram::wire(&ui);
    always_on::wire(&ui);
    wake::wire(&ui);
    notes_log::wire(&ui);
    dock_parts::wire(&ui);
    fingerprint::wire(&ui, &root);
    code::wire(&ui, &root);
    face::wire(&ui, &root);
    keyboard::wire(&ui, &root, settings.clone());
    program_keys::wire(&ui);
    versions::wire(&ui);
    tablet::wire(&ui, settings.clone(), root.clone());
    link::wire(&ui, settings.clone());
    privacy::wire(&ui);
    battery::wire(&ui);
    fans::wire(&ui);
    sensors::wire(&ui);
    captions::wire(&ui);
    widgets::wire(&ui);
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
    // Settings runs as root; the bar belongs to the desktop user's session.
    ui.on_open_gamebar(|| {
        let mut cmd = if unsafe { libc::getuid() } == 0 && std::path::Path::new("/usr/bin/favor-box").exists() {
            let mut c = std::process::Command::new("/usr/bin/favor-box");
            c.args(["as-user", "--", "favor-gamebar", "--show"]);
            c
        } else {
            let mut c = std::process::Command::new("favor-gamebar");
            c.arg("--show");
            c
        };
        let _ = cmd
            .stdin(std::process::Stdio::null())
            .stdout(std::process::Stdio::null())
            .stderr(std::process::Stdio::null())
            .spawn();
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
                wifi_country::relabel(&ui, code);
                captions::relabel(&ui);
                keyboard::relabel(&ui, &root);
                display::relabel(&ui, code);
                account::relabel(&ui, code);
                users::relabel(&ui, code);
                updates::relabel(&ui, &s_lang.borrow(), code);
                tablet::relabel(&ui, &s_lang.borrow(), code);
            }
        });
    }
    open_asked(&ui, &args);
    let _lock = first.map(|(l, lock)| {
        let weak = ui.as_weak();
        single::listen(l, move |m| {
            let args: Vec<String> = String::from_utf8_lossy(&m).split('\0').map(str::to_string).collect();
            let _ = weak.upgrade_in_event_loop(move |ui| {
                open_asked(&ui, &args);
                come_forward();
            });
        });
        lock
    });
    // Another window, a profile or settings brought from another device changed something.
    let follow = slint::Timer::default();
    {
        let (weak, settings, root) = (ui.as_weak(), settings.clone(), root.clone());
        let mut changed = favor_config::Watcher::new(&root);
        follow.start(slint::TimerMode::Repeated, std::time::Duration::from_millis(500), move || {
            if !changed.changed() {
                return;
            }
            let (Some(ui), now) = (weak.upgrade(), Settings::load(&root)) else { return };
            if now != *settings.borrow() {
                let tab = ui.get_pointer_tab();
                load_into(&ui, &now);
                ui.set_pointer_tab(tab);
                profiles::follow(&ui, &now);
                *settings.borrow_mut() = now;
            }
        });
    }
    ui.run()?;
    profiles::finish(&ui);
    Ok(())
}

/// What the command line names: a page, a drive to format, a program to remove, a file.
fn open_asked(ui: &SettingsWindow, args: &[String]) {
    let after = |option: &str| args.iter().position(|a| a == option).and_then(|i| args.get(i + 1));
    if ["--page", "--format", "--remove", "--app"].iter().any(|o| after(o).is_some()) {
        ui.set_paged(true);
    }
    if let Some(page) = after("--page").and_then(|p| page_index(p)) {
        ui.set_section(page);
    }
    // `--of NAME`: the program of the page of notifications.
    if let Some(name) = after("--of") {
        ui.set_notify_opened(name.into());
    }
    if after("--page").is_some_and(|p| p == "notification-history") {
        ui.global::<NotesLogUi>().set_open(true);
    }
    if let Some(tab) = after("--page").and_then(|p| sound_tab(p)) {
        ui.set_sound_tab(tab);
    }
    // `--format /dev/sdb1` (Files → a drive's menu → Format…): Disks, with that partition's
    // Format sheet open.
    if let Some(dev) = after("--format") {
        ui.set_section(23);
        diskspage::request_format(ui, dev);
    }
    // `--remove <desktop id>` (app menu → Uninstall): Apps page with that app's removal asked.
    if let Some(id) = after("--remove") {
        if let Some(i) = installed::index_of(id) {
            ui.set_section(16);
            ui.set_app_confirm(i);
        }
    }
    // `--app <desktop id> [name of its windows]` (menu of a card → App info).
    if let Some(at) = args.iter().position(|a| a == "--app") {
        if let Some(id) = args.get(at + 1) {
            appinfo::open(ui, id, args.get(at + 2).map(String::as_str));
        }
    }
    if let Some(file) = args.iter().map(std::path::PathBuf::from).find(|a| a.extension().is_some_and(|e| e == favor_sync::EXTENSION) && a.is_file()) {
        sync::open_file(ui, file);
    }
}

/// Brings the window to the person, wherever it is.
fn come_forward() {
    use favor_profiles::comp;
    let sock = comp::runtime_dir().join("favor-comp.sock");
    let me = comp::line(&sock, "windows").map(|w| comp::parse_windows(&w)).unwrap_or_default().into_iter().find(|w| w.app_id == "favor-settings");
    if let Some(w) = me {
        comp::line(&sock, &format!("focus {}", w.id));
    }
}

/// `favor-settings --page <name>`: opens a page directly (desktop menu, dock, panel).
pub fn page_index(name: &str) -> Option<i32> {
    Some(match name {
        "appearance" | "wallpaper" => 0,
        "desktop" | "icons" | "widgets" => 22,
        "dock" | "panel" | "top-bar" | "touch-mode" | "tablet-mode" => 1,
        "language" | "region" | "time" | "date" | "clock" | "timezone" => 2,
        "keyboard" => 3,
        "network" | "wifi" => 4,
        "bluetooth" => 5,
        "sound" | "audio" | "equalizer" | "eq" | "effects" | "sound-effects" | "microphone" | "mic" | "mixer" | "sound-apps" => 6,
        "remote" => 7,
        "about" | "system" => 8,
        "graphics" | "gpu" => 24,
        "display" | "screen" => 9,
        "users" => 10,
        "updates" => 11,
        "firewall" => 12,
        "mouse" | "touchpad" | "pointer" => 13,
        "tablet" | "graphics-tablet" | "pen" | "stylus" => 25,
        "power" | "battery" => 14,
        "processor" | "cpu" => 36,
        "ram" | "system-memory" => ram::PAGE,
        "always-on" => 32,
        "fans" | "cooling" => 34,
        "notifications" | "notification-history" => 15,
        "apps" | "default-apps" => 16,
        "multitasking" => 17,
        "accessibility" | "a11y" => 18,
        "printers" | "printer" => 19,
        "usb" | "usb-devices" => 20,
        "gaming" | "games" | "game-bar" | "gamebar" => 21,
        "memory" | "space" => 35,
        "disks" | "drives" | "raid" | "storage" => 23,
        "environments" | "program-environments" | "android" => 26,
        "link" | "device-link" | "devices" => 27,
        "privacy" | "camera" | "passwords" => 28,
        "profiles" | "modes" => 29,
        "sync" | "transfer" => 30,
        "captions" => 31,
        "trust" | "favor-trust" | "blocked" => 33,
        _ => return None,
    })
}

/// Tab of the Sound page a `--page` name opens.
pub fn sound_tab(name: &str) -> Option<i32> {
    Some(match name {
        "equalizer" | "eq" => 1,
        "effects" | "sound-effects" => 2,
        "microphone" | "mic" => 3,
        "mixer" | "sound-apps" => 4,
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

    /// Pictures show made-up data: nothing of this computer is asked.
    pub static DRAWING: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);

    struct Offscreen(Rc<MinimalSoftwareWindow>);
    impl Platform for Offscreen {
        fn create_window_adapter(&self) -> Result<Rc<dyn WindowAdapter>, slint::PlatformError> {
            Ok(self.0.clone())
        }
    }

    /// Asks the content how large it would like to be before it has a size, as a window of the
    /// desktop does.
    #[cfg(test)]
    struct Asking(slint::Window, slint::platform::software_renderer::SoftwareRenderer);
    #[cfg(test)]
    impl WindowAdapter for Asking {
        fn window(&self) -> &slint::Window {
            &self.0
        }
        fn size(&self) -> slint::PhysicalSize {
            slint::PhysicalSize::default()
        }
        fn renderer(&self) -> &dyn slint::platform::Renderer {
            &self.1
        }
        fn update_window_properties(&self, p: slint::platform::WindowProperties<'_>) {
            p.layout_constraints();
        }
    }
    #[cfg(test)]
    thread_local!(static DESKTOP: std::cell::RefCell<Option<Rc<Asking>>> = const { std::cell::RefCell::new(None) });
    #[cfg(test)]
    struct Desktop;
    #[cfg(test)]
    impl Platform for Desktop {
        fn create_window_adapter(&self) -> Result<Rc<dyn WindowAdapter>, slint::PlatformError> {
            let w = Rc::<Asking>::new_cyclic(|me| {
                let me: std::rc::Weak<Asking> = me.clone();
                Asking(slint::Window::new(me), Default::default())
            });
            DESKTOP.set(Some(w.clone()));
            Ok(w)
        }
    }

    #[cfg(test)]
    pub fn open_pages_first(pages: impl Iterator<Item = i32>) {
        DRAWING.store(true, std::sync::atomic::Ordering::Relaxed);
        let _ = slint::platform::set_platform(Box::new(Desktop));
        for page in pages {
            for w in [1000.0, 432.0] {
                println!("page {page}, {w} wide");
                let ui = SettingsWindow::new().unwrap();
                fingerprint::demo_data(&ui);
                face::demo_data(&ui);
                ui.set_paged(true);
                ui.set_section(page);
                ui.show().unwrap();
                // First without room for the page (its texts get less than nothing), then in full.
                for (w, h) in [(1.0, 1.0), (w, 720.0)] {
                    ui.window().dispatch_event(slint::platform::WindowEvent::Resized { size: slint::LogicalSize::new(w, h) });
                    let mut buf = vec![PremultipliedRgbaColor::default(); (w * h) as usize];
                    DESKTOP.with_borrow(|d| d.as_ref().unwrap().1.render(&mut buf, w as usize));
                }
                ui.hide().unwrap();
            }
        }
    }

    /// Settings → Fans: the wheels turn, the one that stands stands, and a point of the curve
    /// follows the pointer and keeps the curve rising.
    #[cfg(test)]
    pub fn move_a_point_of_the_fans() {
        use slint::{Model as _, platform::{PointerEventButton, WindowEvent}, LogicalPosition, LogicalSize};
        DRAWING.store(true, std::sync::atomic::Ordering::Relaxed);
        let _ = slint::platform::set_platform(Box::new(Desktop));
        let ui = SettingsWindow::new().unwrap();
        ui.set_animations(true);
        ui.global::<Theme>().set_animations(true);
        ui.set_section(34);
        fans::connect(&ui);
        fans::demo_data(&ui);
        ui.show().unwrap();
        let (w, h) = (1120.0, 1300.0);
        ui.window().dispatch_event(WindowEvent::Resized { size: LogicalSize::new(w, h) });
        let draw = |name: &str| {
            slint::platform::update_timers_and_animations();
            let mut buf = vec![PremultipliedRgbaColor::default(); (w * h) as usize];
            let start = std::time::Instant::now();
            DESKTOP.with_borrow(|d| d.as_ref().unwrap().1.render(&mut buf, w as usize));
            println!("{name}: {:?}", start.elapsed());
            if let Ok(dir) = std::env::var("FAVOR_PREVIEW_DIR") {
                let mut img = image::RgbaImage::new(w as u32, h as u32);
                img.pixels_mut().zip(&buf).for_each(|(px, c)| *px = image::Rgba([c.red, c.green, c.blue, 255]));
                img.save(format!("{dir}/fans-{name}.png")).unwrap();
            }
            buf
        };
        draw("0");
        std::thread::sleep(std::time::Duration::from_millis(1500));
        let (a, _) = (draw("1"), std::thread::sleep(std::time::Duration::from_millis(100)));
        let b = draw("2");
        let changed = |x0: usize, y0: usize| {
            let at = |b: &[PremultipliedRgbaColor], x: usize, y: usize| b[y * w as usize + x].green;
            (0..84).flat_map(|x| (0..110).map(move |y| (x0 + x, y0 + y))).filter(|&(x, y)| at(&a, x, y).abs_diff(at(&b, x, y)) > 12).count()
        };
        assert!(changed(338, 105) > 300, "the processor's fan turns: {}", changed(338, 105));
        assert_eq!(changed(714, 240), 0, "a fan that stands is drawn standing");

        let at = |x: f32, y: f32| LogicalPosition::new(x, y);
        let press = |x, y| ui.window().dispatch_event(WindowEvent::PointerPressed { position: at(x, y), button: PointerEventButton::Left });
        let let_go = |x, y| ui.window().dispatch_event(WindowEvent::PointerReleased { position: at(x, y), button: PointerEventButton::Left });
        let to = |x, y| ui.window().dispatch_event(WindowEvent::PointerMoved { position: at(x, y) });
        let g = ui.global::<FansUi>();
        // 80 degrees are 644 px wide; the second point is at 50.
        let x = 384.0 + 644.0 * 30.0 / 80.0;
        let y = (930..1240).step_by(4).map(|y| y as f32).find(|&y| {
            to(x, y);
            press(x, y);
            let held = g.get_holding();
            let_go(x, y);
            held
        });
        let y = y.expect("the point is there");
        std::thread::sleep(std::time::Duration::from_millis(600));
        // Two of the looking clicks may have been a double one.
        fans::demo_data(&ui);
        draw("found");
        std::thread::sleep(std::time::Duration::from_millis(600));
        press(x, y);
        for i in 1..=10 {
            to(x + 1.61 * i as f32, y - 11.9 * i as f32);
        }
        assert!(g.get_holding());
        draw("held");
        let_go(x + 16.1, y - 119.0);
        assert!(!g.get_holding());
        let p: Vec<_> = g.get_points().iter().map(|p| (p.t, p.duty)).collect();
        assert_eq!(p[1].0, 52.0, "{p:?}");
        assert!((p[1].1 - 90.0).abs() <= 1.0, "{p:?}");
        assert!(p.windows(2).all(|w| w[0].0 < w[1].0 && w[0].1 <= w[1].1), "{p:?}");
        assert_eq!(p[2].1, p[1].1, "the next one went up too");

        // The third fan has no name and may be a pump: "not a pump" is the last of the answers.
        assert_eq!(g.get_asked(), "board/fan3");
        let said = Rc::new(std::cell::Cell::new(-1));
        g.on_name_asked({
            let said = said.clone();
            move |role| said.set(role)
        });
        let found = (570..780).step_by(6).map(|y| y as f32).any(|y| {
            to(957.0, y);
            press(957.0, y);
            let_go(957.0, y);
            said.get() == 4
        });
        assert!(found, "{}", said.get());
        fans::demo_named(&ui);
        assert_eq!(g.get_asked(), "", "answered, the question is gone");
        draw("named");
    }

    /// Settings → Sound: a point of the equalizer follows the pointer both ways from where it
    /// was taken, and "hear the original" lasts as long as it is held.
    #[cfg(test)]
    pub fn move_a_point_of_the_equalizer() {
        use slint::{platform::{PointerEventButton, WindowEvent}, LogicalPosition, LogicalSize};
        type Moves = Rc<std::cell::RefCell<Vec<(i32, f32, f32)>>>;
        DRAWING.store(true, std::sync::atomic::Ordering::Relaxed);
        let _ = slint::platform::set_platform(Box::new(Desktop));
        let ui = SettingsWindow::new().unwrap();
        ui.set_animations(true);
        ui.global::<Theme>().set_animations(true);
        ui.set_section(6);
        ui.set_sound_tab(1);
        ui.set_fx_page_width(740.0);
        ui.show().unwrap();
        let (w, h) = (1120.0, 1500.0);
        ui.window().dispatch_event(WindowEvent::Resized { size: LogicalSize::new(w, h) });
        let draw = |name: &str| {
            slint::platform::update_timers_and_animations();
            let mut buf = vec![PremultipliedRgbaColor::default(); (w * h) as usize];
            let start = std::time::Instant::now();
            DESKTOP.with_borrow(|d| d.as_ref().unwrap().1.render(&mut buf, w as usize));
            let took = start.elapsed();
            if let Ok(dir) = std::env::var("FAVOR_PREVIEW_DIR") {
                let mut img = image::RgbaImage::new(w as u32, h as u32);
                img.pixels_mut().zip(&buf).for_each(|(px, c)| *px = image::Rgba([c.red, c.green, c.blue, 255]));
                img.save(format!("{dir}/sound-{name}.png")).unwrap();
            }
            took
        };
        draw("warm");
        studio::demo_data(&ui);
        draw("still");
        let moves: Moves = Default::default();
        let resets = Rc::new(std::cell::Cell::new(-1));
        let heard: Rc<std::cell::RefCell<Vec<bool>>> = Default::default();
        let g = ui.global::<SoundFxUi>();
        g.on_set_band({
            let m = moves.clone();
            move |i, x, gain| m.borrow_mut().push((i, x, gain))
        });
        g.on_reset_band({
            let r = resets.clone();
            move |i| r.set(i)
        });
        g.on_compare({
            let c = heard.clone();
            move |on| c.borrow_mut().push(on)
        });
        let at = |x: f32, y: f32| LogicalPosition::new(x, y);
        let press = |x, y| ui.window().dispatch_event(WindowEvent::PointerPressed { position: at(x, y), button: PointerEventButton::Left });
        let let_go = |x, y| ui.window().dispatch_event(WindowEvent::PointerReleased { position: at(x, y), button: PointerEventButton::Left });
        let to = |x, y| ui.window().dispatch_event(WindowEvent::PointerMoved { position: at(x, y) });
        // The plot is 680 px wide for three decades and 284 px high for 30 dB. Point 5: 1 kHz.
        let (x, y) = (366.0 + 680.0 * favor_sound::freq_x(1000.0) + 6.0, 400.0);
        to(x, y);
        press(x, y);
        let_go(x, y);
        assert!(moves.borrow().is_empty(), "a press without a move changes nothing");
        draw("chosen");
        std::thread::sleep(std::time::Duration::from_millis(500));
        press(x, y);
        for i in 1..=10 {
            to(x + 6.8 * i as f32, y - 5.7 * i as f32);
        }
        let last = *moves.borrow().last().expect("the point moves");
        let_go(x + 68.0, y - 57.0);
        assert_eq!(last.0, 5);
        assert!((last.1 - favor_sound::freq_x(1000.0) - 0.1).abs() < 0.003, "{last:?}");
        assert!((last.2 - 6.0).abs() < 0.6, "{last:?}");
        let n = moves.borrow().len();
        to(x, y);
        assert_eq!(moves.borrow().len(), n, "let go, it stays");
        std::thread::sleep(std::time::Duration::from_millis(600));
        press(x, y);
        let_go(x, y);
        press(x, y);
        let_go(x, y);
        assert_eq!(resets.get(), 5, "a double click levels the point");

        // The button under the plot, in the middle of the page.
        let (bx, by) = (692.0, (560..700).step_by(6).map(|y| y as f32).find(|&y| {
            to(692.0, y);
            press(692.0, y);
            let on = heard.borrow().last() == Some(&true);
            let_go(692.0, y);
            on
        }).expect("the button"));
        assert_eq!(*heard.borrow(), [true, false]);
        press(bx, by);
        to(bx, by - 200.0);
        let_go(bx, by - 200.0);
        assert_eq!(*heard.borrow(), [true, false, true, false], "let go anywhere, the effects are back");

        // Every picture moves; how long a whole window of them takes to draw.
        for (tab, name) in [(1, "equalizer"), (2, "effects"), (3, "microphone")] {
            ui.set_sound_tab(tab);
            draw(name);
            let mut all = std::time::Duration::ZERO;
            for i in 0..30 {
                std::thread::sleep(std::time::Duration::from_millis(16));
                let took = draw(&format!("{name}-{}", i % 3));
                all += took;
            }
            println!("{name}: {:.1} ms a frame", all.as_secs_f32() * 1000.0 / 30.0);
        }
    }

    /// Settings → Dock: a part of the dock carried by its handle, and switched off.
    #[cfg(test)]
    pub fn carry_a_dock_part() {
        use slint::{platform::{PointerEventButton, WindowEvent}, LogicalPosition, LogicalSize};
        DRAWING.store(true, std::sync::atomic::Ordering::Relaxed);
        let _ = slint::platform::set_platform(Box::new(Desktop));
        let ui = SettingsWindow::new().unwrap();
        dock_parts::wire(&ui);
        let mut s = Settings::default();
        s.dock.top_bar = false;
        load_into(&ui, &s);
        ui.set_section(1);
        ui.show().unwrap();
        let (w, h) = (1000.0, 1500.0);
        ui.window().dispatch_event(WindowEvent::Resized { size: LogicalSize::new(w, h) });
        let draw = |name: &str| {
            slint::platform::update_timers_and_animations();
            let mut buf = vec![PremultipliedRgbaColor::default(); (w * h) as usize];
            DESKTOP.with_borrow(|d| d.as_ref().unwrap().1.render(&mut buf, w as usize));
            if let Ok(dir) = std::env::var("FAVOR_PREVIEW_DIR") {
                let mut img = image::RgbaImage::new(w as u32, h as u32);
                img.pixels_mut().zip(&buf).for_each(|(px, c)| *px = image::Rgba([c.red, c.green, c.blue, 255]));
                img.save(format!("{dir}/dock-part-{name}.png")).unwrap();
            }
        };
        let names = |ui: &SettingsWindow| {
            let mut s = Settings::default();
            dock_parts::store_config(ui, &mut s);
            s.dock.parts
        };
        assert!(names(&ui).is_empty(), "nothing is written for a new system");
        draw("still");
        let at = |x: f32, y: f32| LogicalPosition::new(x, y);
        let press = |x, y| ui.window().dispatch_event(WindowEvent::PointerPressed { position: at(x, y), button: PointerEventButton::Left });
        let let_go = |x, y| ui.window().dispatch_event(WindowEvent::PointerReleased { position: at(x, y), button: PointerEventButton::Left });
        let to = |x, y| ui.window().dispatch_event(WindowEvent::PointerMoved { position: at(x, y) });
        // The handle of the first part: the topmost place in the left column that takes hold.
        let x = (0..60).map(|i| 264.0 + i as f32 * 4.0);
        let (x, y) = x
            .flat_map(|x| (0..70).map(move |i| (x, 400.0 + i as f32 * 14.0)))
            .find(|&(x, y)| {
                to(x, y);
                press(x, y);
                let held = ui.get_page_drag_lock();
                let_go(x, y);
                // What the search has switched on its way.
                load_into(&ui, &s);
                held
            })
            .expect("a handle");
        assert!(names(&ui).is_empty(), "a press without a move changes nothing");
        press(x, y);
        for i in 1..=26 {
            to(x, y + 5.0 * i as f32);
            draw("carried");
        }
        std::thread::sleep(std::time::Duration::from_millis(400));
        draw("carried");
        let_go(x, y + 130.0);
        draw("put");
        assert!(!ui.get_page_drag_lock());
        assert_eq!(names(&ui), ["tray", "layout", "player", "indicators", "clock", "power"]);
        // Far past the end: the last place.
        press(x, y);
        to(x, y + 60.0);
        to(x, y + 900.0);
        let_go(x, y + 900.0);
        assert_eq!(names(&ui), ["layout", "player", "indicators", "clock", "power", "tray"]);
        // The switch of the top bar is the same one.
        let p = ui.global::<DockPartsUi>();
        assert!(p.get_player());
        p.invoke_player_shown(false);
        assert_eq!(names(&ui), ["layout", "-player", "indicators", "clock", "power", "tray"]);
        p.invoke_shown(1, true);
        assert!(p.get_player());
        ui.hide().unwrap();
    }

    const PAGES: [(i32, &str); 31] = [
        (37, "37-app-info"),
        (15, "22-notifications"),
        (4, "01-network"),
        (5, "02-bluetooth"),
        (9, "03-display"),
        (6, "04-sound"),
        (14, "05-power"),
        (0, "06-appearance"),
        (1, "07-desktop"),
        (13, "08-pointer"),
        (25, "20-tablet"),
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
        (24, "19-graphics"),
        (26, "21-environments"),
        (27, "22-device-link"),
        (28, "28-privacy"),
        (29, "29-profiles"),
        (30, "30-sync"),
        (18, "23-accessibility"),
        (31, "31-captions"),
        (34, "34-fans"),
        (35, "35-storage"),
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

    /// A window without a screen, for tests.
    #[cfg(test)]
    pub fn offscreen_window() -> SettingsWindow {
        let window = MinimalSoftwareWindow::new(RepaintBufferType::NewBuffer);
        let _ = slint::platform::set_platform(Box::new(Offscreen(window)));
        build_ui(&Settings::default()).expect("the window of Settings")
    }

    /// The tabs of the Sound page.
    fn sound_pages(ui: &SettingsWindow, window: &Rc<MinimalSoftwareWindow>, dir: &std::path::Path, w: u32, h: u32) -> Result<(), Box<dyn std::error::Error>> {
        ui.set_section(6);
        for (tab, slug) in [(1, "equalizer"), (2, "effects"), (3, "microphone"), (4, "programs")] {
            ui.set_sound_tab(tab);
            // The equalizer reports its proportions once shown; the curve follows them.
            render_frame(window, w, h, &dir.join("sound-warmup.png"))?;
            let _ = std::fs::remove_file(dir.join("sound-warmup.png"));
            studio::demo_data(ui);
            for dark in [true, false] {
                ui.set_dark(dark);
                let suffix = if dark { "dark" } else { "light" };
                render_frame(window, w, h, &dir.join(format!("04-sound-{slug}-{suffix}.png")))?;
            }
        }
        // The same tabs in the narrowest window, and Programs with nothing playing.
        let narrow = 780u32;
        window.set_size(slint::PhysicalSize::new(narrow, h));
        ui.set_fx_page_width(460.0);
        ui.set_dark(true);
        for (tab, slug) in [(0, "devices"), (1, "equalizer"), (2, "effects"), (3, "microphone"), (4, "programs")] {
            ui.set_sound_tab(tab);
            render_frame(window, narrow, h, &dir.join("sound-warmup.png"))?;
            let _ = std::fs::remove_file(dir.join("sound-warmup.png"));
            studio::demo_data(ui);
            render_frame(window, narrow, h, &dir.join(format!("04-sound-{slug}-narrow-dark.png")))?;
        }
        ui.set_fx_streams(slint::ModelRc::new(slint::VecModel::default()));
        render_frame(window, narrow, h, &dir.join("04-sound-programs-empty-narrow-dark.png"))?;
        window.set_size(slint::PhysicalSize::new(w, h));
        ui.set_fx_page_width(740.0);
        ui.set_sound_tab(0);
        Ok(())
    }

    pub fn render_all(dir: &std::path::Path) -> Result<(), Box<dyn std::error::Error>> {
        std::fs::create_dir_all(dir)?;
        DRAWING.store(true, std::sync::atomic::Ordering::Relaxed);
        let window = MinimalSoftwareWindow::new(RepaintBufferType::NewBuffer);
        slint::platform::set_platform(Box::new(Offscreen(window.clone())))
            .map_err(|e| format!("{e}"))?;
        let settings = Settings::default();
        let ui = build_ui(&settings)?;
        ui.set_animations(false);
        ui.global::<Theme>().set_animations(false);
        // FAVOR_TOUCH=1: as in tablet mode.
        if std::env::var_os("FAVOR_TOUCH").is_some() {
            ui.global::<Theme>().set_touch(true);
            ui.global::<Theme>().set_finger(1.0);
            ui.set_tablet_mode(true);
        }
        // FAVOR_SHOTS_TEXT=1.5: with the largest text.
        if let Some(text) = std::env::var("FAVOR_SHOTS_TEXT").ok().and_then(|t| t.parse().ok()) {
            ui.global::<Theme>().set_text_scale(text);
        }
        // FAVOR_SHOTS_HEIGHT: taller pictures, to see long pages whole.
        let height = std::env::var("FAVOR_SHOTS_HEIGHT").ok().and_then(|h| h.parse().ok());
        // FAVOR_SHOTS_WIDTH: only the pages, as wide as that (432: a phone).
        let width: Option<u32> = std::env::var("FAVOR_SHOTS_WIDTH").ok().and_then(|w| w.parse().ok());
        ui.set_paged(true);
        let (w, h) = (width.unwrap_or(1120), height.unwrap_or(820u32));
        window.set_size(slint::PhysicalSize::new(w, h));
        ui.show()?;
        net::demo_data(&ui);
        system::demo_data(&ui);
        audio::demo_data(&ui);
        studio::demo_data(&ui);
        power::demo_data(&ui);
        extras::demo_data(&ui);
        program_keys::demo_data(&ui);
        versions::demo_data(&ui);
        keyboard::wire(&ui, std::path::Path::new("/nonexistent"), Rc::new(std::cell::RefCell::new(settings.clone())));
        display::demo_data(&ui);
        pictures::load_now(&ui, 12);
        ui.set_picture(-1);
        updates::demo_data(&ui);
        about::demo_data(&ui);
        usb::demo_data(&ui);
        memory::demo_data(&ui);
        ui.set_has_touchpad(true);
        ui.set_pointer_tab(1);
        // FAVOR_SHOTS_TABLET=1: populate demo tablet state for the dedicated Graphics tablet page.
        if std::env::var_os("FAVOR_SHOTS_TABLET").is_some() {
            tablet::demo_data(&ui, "ru");
        }
        link::demo_data(&ui);
        privacy::demo_data(&ui);
        account::load(&ui, std::path::Path::new("/nonexistent"), &settings);
        ui.set_user_name("Alex".into());
        ui.set_hostname("FavorOS-PC".into());
        ui.set_has_password(true);
        ui.set_fw_enabled(true);
        ui.set_fw_profile("home".into());
        ui.set_fw_rules(2);
        ui.set_installed_apps(ModelRc::new(VecModel::from(vec![
            InstalledApp { index: 0, name: "Firefox".into(), source: "Flathub".into(), icon: Default::default(), kind: 1, removable: true, compat: false, movable: 2 },
            InstalledApp { index: 1, name: "GIMP".into(), source: "Fedora".into(), icon: Default::default(), kind: 2, removable: true, compat: false, movable: 2 },
            InstalledApp { index: 2, name: "WinBox".into(), source: "Windows".into(), icon: Default::default(), kind: 3, removable: true, compat: true, movable: 1 },
            InstalledApp { index: 3, name: "Проводник".into(), source: "FavorOS".into(), icon: Default::default(), kind: 0, removable: false, compat: false, movable: 0 },
        ])));

        // FAVOR_SHOTS_INSTALLED=1: the programs of this computer instead of the examples.
        if std::env::var_os("FAVOR_SHOTS_INSTALLED").is_some() {
            installed::load_at_once(&ui);
        }

        // Render all pages in Russian (dark + light); FAVOR_SHOTS_LANG picks another language.
        let lang = std::env::var("FAVOR_SHOTS_LANG").unwrap_or_else(|_| "ru".into());
        let lang = favor_config::i18n::language(&lang).code;
        favor_ui::apply_language(lang);
        ui.set_language(favor_ui::language_index(lang));
        set_zone_names(&ui, &favor_ui::zones::Picker::new(lang), lang);
        wifi_country::relabel(&ui, lang);
        clock::relabel(&ui, lang);
        privacy::demo_data(&ui);
        battery::demo_data(&ui);
        fans::demo_data(&ui);
        sensors::demo_data(&ui);
        profiles::demo_data(&ui);
        sync::demo_data(&ui);
        captions::demo_data(&ui);
        widgets::demo_data(&ui);
        usbcam::demo_data(&ui);
        keyboard::relabel(&ui, std::path::Path::new("/nonexistent"));
        display::relabel(&ui, lang);
        users::demo_data(&ui, lang);
        graphics::demo_data(&ui);
        android::demo_data(&ui);
        always_on::demo_data(&ui, lang);
        wake::demo_data(&ui);
        notes_log::demo_data(&ui);
        dock_parts::demo_data(&ui);
        fingerprint::demo_data(&ui);
        face::demo_data(&ui);
        appinfo::demo_data(&ui);
        systems::demo_data(&ui);
        hotspot::demo_data(&ui);
        mobile::demo_data(&ui);

        for (section, slug) in PAGES {
            for dark in [true, false] {
                ui.set_section(section);
                ui.set_dark(dark);
                let suffix = if dark { "dark" } else { "light" };
                render_frame(&window, w, h, &dir.join(format!("{slug}-{suffix}.png")))?;
            }
        }
        ui.set_section(15);
        ui.global::<NotesLogUi>().set_open(true);
        for dark in [true, false] {
            ui.set_dark(dark);
            render_frame(&window, w, h, &dir.join(format!("22-notification-history-{}.png", if dark { "dark" } else { "light" })))?;
        }
        ui.global::<NotesLogUi>().set_open(false);
        // Favor Trust, each part in full.
        for (state, slug, tall) in [(0, "blocked", 760u32), (1, "allowed", 820), (2, "journal", 1200), (3, "add", 860), (4, "empty", 760)] {
            window.set_size(slint::PhysicalSize::new(w, tall));
            trust::demo_data(&ui, state);
            ui.set_section(33);
            for dark in [true, false] {
                ui.set_dark(dark);
                let suffix = if dark { "dark" } else { "light" };
                render_frame(&window, w, tall, &dir.join(format!("33-trust-{slug}-{suffix}.png")))?;
            }
        }
        trust::demo_data(&ui, 0);
        // The whole page of the fans; then as it is before a profile is chosen.
        ui.set_section(34);
        window.set_size(slint::PhysicalSize::new(w, 1900));
        for (state, show) in [("full", fans::demo_data as fn(&SettingsWindow)), ("unnamed", fans::demo_unnamed), ("auto", fans::demo_auto)] {
            show(&ui);
            for dark in [true, false] {
                ui.set_dark(dark);
                render_frame(&window, w, 1900, &dir.join(format!("34-fans-{state}-{}.png", if dark { "dark" } else { "light" })))?;
            }
            ui.global::<FansUi>().set_asking(0);
        }
        window.set_size(slint::PhysicalSize::new(w, h));
        // A cable that gives too little.
        ui.set_section(14);
        battery::demo_weak(&ui);
        for dark in [true, false] {
            ui.set_dark(dark);
            render_frame(&window, w, h, &dir.join(format!("05-power-weak-{}.png", if dark { "dark" } else { "light" })))?;
        }
        battery::demo_data(&ui);
        // FAVOR_SHOTS_VPN=1: only the form of a new OpenVPN connection.
        if std::env::var_os("FAVOR_SHOTS_VPN").is_some() {
            ui.set_section(4);
            ui.set_vpn_adding(true);
            ui.set_vpn_kind(1);
            ui.set_vpn_name("Office".into());
            ui.set_vpn_file("/home/user/Downloads/office.ovpn".into());
            let tall = height.unwrap_or(3000);
            window.set_size(slint::PhysicalSize::new(w, tall));
            return render_frame(&window, w, tall, &dir.join("01-network-vpn-form.png"));
        }
        // FAVOR_SHOTS_FANS=1: only the page of the fans.
        if std::env::var_os("FAVOR_SHOTS_FANS").is_some() {
            return Ok(());
        }
        // FAVOR_SHOTS_CPU=1: only the Processor page; "live": of this computer.
        if std::env::var_os("FAVOR_SHOTS_CPU").is_some() || width.is_none() {
            ui.set_section(processor::PAGE);
            for (what, slug) in processor::DEMOS.into_iter().enumerate() {
                if std::env::var("FAVOR_SHOTS_CPU").is_ok_and(|v| v == "live") {
                    processor::live_data(&ui);
                } else {
                    processor::demo_data(&ui, what);
                }
                for dark in [true, false] {
                    ui.set_dark(dark);
                    let tall = height.unwrap_or(1900);
                    window.set_size(slint::PhysicalSize::new(w, tall));
                    render_frame(&window, w, tall, &dir.join(format!("36-processor-{slug}-{}.png", if dark { "dark" } else { "light" })))?;
                }
            }
            ui.set_section(ram::PAGE);
            for (what, slug) in ram::DEMOS.into_iter().enumerate() {
                ram::demo_data(&ui, what);
                for dark in [true, false] {
                    ui.set_dark(dark);
                    window.set_size(slint::PhysicalSize::new(w, h));
                    render_frame(&window, w, h, &dir.join(format!("38-ram-{slug}-{}.png", if dark { "dark" } else { "light" })))?;
                }
            }
            window.set_size(slint::PhysicalSize::new(w, h));
            if std::env::var_os("FAVOR_SHOTS_CPU").is_some() {
                return Ok(());
            }
        }
        // The sheets of Storage.
        ui.set_section(35);
        for (state, slug) in memory::DEMO_STATES.into_iter().enumerate() {
            memory::demo_state(&ui, state);
            for dark in [true, false] {
                ui.set_dark(dark);
                render_frame(&window, w, h, &dir.join(format!("35-storage-{slug}-{}.png", if dark { "dark" } else { "light" })))?;
            }
        }
        memory::demo_state(&ui, 0);
        // One graphics card; FAVOR_SHOTS_GPU=1: only that.
        for state in ["radeon", "nvidia", "adreno", "starved", "trial", "held"] {
            ui.set_section(24);
            gputuning::demo(&ui, state);
            // The graphs are drawn for the shape they got at the first picture.
            for dark in [true, true, false] {
                ui.set_dark(dark);
                gputuning::laid_out(&ui);
                render_frame(&window, w, h, &dir.join(format!("24-card-{state}-{}.png", if dark { "dark" } else { "light" })))?;
            }
        }
        gputuning::demo(&ui, "closed");
        if std::env::var_os("FAVOR_SHOTS_GPU").is_some() {
            return Ok(());
        }
        // FAVOR_SHOTS_SOUND=1: only the tabs of the Sound page.
        if std::env::var_os("FAVOR_SHOTS_SOUND").is_some() {
            return sound_pages(&ui, &window, dir, w, h);
        }
        if width.is_some() {
            for section in [18, 19, 21, 22, 23, 32] {
                ui.set_section(section);
                ui.set_dark(true);
                render_frame(&window, w, h, &dir.join(format!("40-page-{section}-dark.png")))?;
            }
            ui.set_paged(false);
            return render_frame(&window, w, h, &dir.join("list.png"));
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
        // The whole page of Android.
        window.set_size(slint::PhysicalSize::new(w, 2100));
        ui.set_section(26);
        for dark in [true, false] {
            ui.set_dark(dark);
            let suffix = if dark { "dark" } else { "light" };
            render_frame(&window, w, 2100, &dir.join(format!("26-environments-full-{suffix}.png")))?;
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
        // The whole Graphics tablet page.
        ui.global::<Theme>().set_window_transparency(0);
        ui.set_section(25);
        for dark in [true, false] {
            ui.set_dark(dark);
            let suffix = if dark { "dark" } else { "light" };
            render_frame(&window, w, tall, &dir.join(format!("20-tablet-full-{suffix}.png")))?;
        }
        // The hotspot, on and off.
        window.set_size(slint::PhysicalSize::new(w, 2300));
        ui.set_section(4);
        window.set_size(slint::PhysicalSize::new(w, 3000));
        for (state, show) in [("on", hotspot::demo_data as fn(&SettingsWindow)), ("off", hotspot::demo_off), ("card", mobile::demo_locked)] {
            show(&ui);
            for dark in [true, false] {
                ui.set_dark(dark);
                let suffix = if dark { "dark" } else { "light" };
                render_frame(&window, w, 3000, &dir.join(format!("01-network-hotspot-{state}-{suffix}.png")))?;
            }
        }
        // Pages that came from programs of their own, whole.
        for (section, slug, tall) in [(14, "power", 1700u32), (28, "privacy", 1300), (27, "device-link", 1500), (31, "captions", 1500), (22, "desktop", 1300), (1, "dock", 1750), (30, "sync-save", 900), (32, "always-on", 1500)] {
            window.set_size(slint::PhysicalSize::new(w, tall));
            ui.set_section(section);
            if section == 30 {
                sync::demo_save(&ui);
            }
            for dark in [true, false] {
                ui.set_dark(dark);
                let suffix = if dark { "dark" } else { "light" };
                render_frame(&window, w, tall, &dir.join(format!("{section}-{slug}-full-{suffix}.png")))?;
            }
        }
        window.set_size(slint::PhysicalSize::new(w, tall));
        // The whole Gaming page.
        ui.global::<Theme>().set_window_transparency(0);
        ui.set_section(21);
        for dark in [true, false] {
            ui.set_dark(dark);
            let suffix = if dark { "dark" } else { "light" };
            render_frame(&window, w, tall, &dir.join(format!("21-gaming-{suffix}.png")))?;
        }
        window.set_size(slint::PhysicalSize::new(w, h));
        ui.global::<Theme>().set_window_transparency(0);

        sound_pages(&ui, &window, dir, w, h)?;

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

        // Adding a fingerprint, in the usual window and in the narrowest one.
        for (step, slug) in fingerprint::DEMO_STEPS.into_iter().enumerate() {
            fingerprint::demo_step(&ui, step);
            for (dark, w) in [(true, w), (false, w), (true, 432)] {
                window.set_size(slint::PhysicalSize::new(w, h));
                ui.set_dark(dark);
                let suffix = if w == 432 { "narrow" } else if dark { "dark" } else { "light" };
                render_frame(&window, w, h, &dir.join(format!("11-users-finger-{slug}-{suffix}.png")))?;
            }
        }
        fingerprint::demo_step(&ui, 0);
        for (step, slug) in code::DEMO_STEPS.into_iter().enumerate() {
            code::demo_step(&ui, step);
            for (dark, w) in [(true, w), (false, w), (true, 432)] {
                window.set_size(slint::PhysicalSize::new(w, h));
                ui.set_dark(dark);
                let suffix = if w == 432 { "narrow" } else if dark { "dark" } else { "light" };
                render_frame(&window, w, h, &dir.join(format!("11-users-code-{slug}-{suffix}.png")))?;
            }
        }
        code::demo_step(&ui, 0);
        for (step, slug) in face::DEMO_STEPS.into_iter().enumerate() {
            face::demo_step(&ui, step);
            // The group is far down the page.
            let h = if step == 0 { h + 420 } else { h };
            for (dark, w) in [(true, w), (false, w), (true, 432)] {
                window.set_size(slint::PhysicalSize::new(w, h));
                ui.set_dark(dark);
                let suffix = if w == 432 { "narrow" } else if dark { "dark" } else { "light" };
                render_frame(&window, w, h, &dir.join(format!("11-users-face-{slug}-{suffix}.png")))?;
            }
        }
        face::demo_step(&ui, 0);
        window.set_size(slint::PhysicalSize::new(w, h));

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

    /// A page asked for on the command line is laid out before the window has a size, in both
    /// widths. A text that needs its own width for its height stops the program then.
    #[test]
    fn every_page_can_be_the_first() {
        shots::open_pages_first(0..=38);
    }

    #[test]
    fn a_point_of_the_equalizer_follows_the_pointer() {
        shots::move_a_point_of_the_equalizer();
    }

    #[test]
    fn the_fans_turn_and_their_curve_is_dragged() {
        shots::move_a_point_of_the_fans();
    }

    #[test]
    fn a_part_of_the_dock_is_carried() {
        shots::carry_a_dock_part();
    }

    #[test]
    fn page_index_covers_all_sections() {
        for (name, expected) in [
            ("network", 4),
            ("bluetooth", 5),
            ("display", 9),
            ("sound", 6),
            ("power", 14),
            ("processor", 36),
            ("ram", 38),
            ("always-on", 32),
            ("appearance", 0),
            ("desktop", 22),
            ("disks", 23),
            ("raid", 23),
            ("memory", 35),
            ("touchpad", 13),
            ("keyboard", 3),
            ("language", 2),
            ("users", 10),
            ("remote", 7),
            ("firewall", 12),
            ("updates", 11),
            ("about", 8),
            ("system", 8),
            ("gpu", 24),
            ("graphics", 24),
            ("environments", 26),
            ("android", 26),
            ("tablet", 25),
            ("graphics-tablet", 25),
            ("pen", 25),
            ("stylus", 25),
            ("link", 27),
            ("device-link", 27),
            ("privacy", 28),
            ("profiles", 29),
            ("sync", 30),
            ("captions", 31),
            ("trust", 33),
            ("fans", 34),
            ("widgets", 22),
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
