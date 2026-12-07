//! Off-screen screenshots of the shell layers over a wallpaper (software renderer).
//! `wili-shell-preview <out-dir> <wallpaper.png> [light-wallpaper.png]`
//! `wili-shell-preview --accents [out-dir]`

use std::path::{Path, PathBuf};
use std::rc::Rc;

use slint::platform::software_renderer::{MinimalSoftwareWindow, PremultipliedRgbaColor, RepaintBufferType};
use slint::platform::{Platform, WindowAdapter};
use slint::{ComponentHandle, Image, ModelRc, SharedString, VecModel};
use wili_config::Accent;
use wili_shell::overview::{arrange, Rect};
use wili_shell::ui::{
    DayCell, DesktopItem, DockApp, Greeting, Icons, LauncherApp, MenuItem, Notice, OverviewWindow,
    ShellPreview, ShellState, SwitcherItem, Theme, WorkspaceThumb,
};

struct Offscreen(Rc<MinimalSoftwareWindow>);
impl Platform for Offscreen {
    fn create_window_adapter(&self) -> Result<Rc<dyn WindowAdapter>, slint::PlatformError> {
        Ok(self.0.clone())
    }
}

fn rgb(hex: u32) -> slint::Color {
    slint::Color::from_rgb_u8((hex >> 16) as u8, (hex >> 8) as u8, hex as u8)
}

const ACCENTS: &[(&str, Accent)] = &[
    ("ocean", Accent::Ocean),
    ("violet", Accent::Violet),
    ("emerald", Accent::Emerald),
    ("coral", Accent::Coral),
    ("amber", Accent::Amber),
    ("graphite", Accent::Graphite),
];

fn default_accent_out_dir() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../../docs/wallpapers/accent")
}

fn populate_preview_ui(ui: &ShellPreview) {
    ui.global::<Theme>().set_animations(false);
    let icons = ui.global::<Icons>();

    let app = |id: &str, title: &str, glyph: Image, a: u32, b: u32, running: bool, focused: bool| DockApp {
        id: id.into(),
        title: title.into(),
        glyph,
        icon: Image::default(),
        color_a: rgb(a),
        color_b: rgb(b),
        running,
        focused,
        bounce: 0.0,
    };
    let apps = vec![
        app("launcher", "Программы", icons.get_grid(), 0x8B5CF6, 0x6366F1, false, false),
        app("files", "Проводник", icons.get_folder(), 0x38BDF8, 0x2563EB, true, true),
        app("store", "Магазин", icons.get_store(), 0x22D3EE, 0x6366F1, false, false),
        app("terminal", "Терминал", icons.get_terminal(), 0x334155, 0x0F172A, true, false),
        app("monitor", "Диспетчер задач", icons.get_activity(), 0x34D399, 0x0D9488, false, false),
        app("firewall", "Брандмауэр", icons.get_shield(), 0x10B981, 0x0EA5E9, false, false),
        app("settings", "Параметры", icons.get_settings(), 0x94A3B8, 0x475569, false, false),
    ];
    ui.set_apps(ModelRc::new(VecModel::from(apps)));

    let notice = |app: &str, glyph: Image, a: u32, b: u32, title: &str, body: &str, time: &str| Notice {
        app: app.into(),
        glyph,
        icon: Image::default(),
        color_a: rgb(a),
        color_b: rgb(b),
        title: title.into(),
        body: body.into(),
        time: time.into(),
    };
    ui.set_notices(ModelRc::new(VecModel::from(vec![
        notice("Обновления", icons.get_update(), 0x6366F1, 0x8B5CF6, "Доступно обновление 0.1.15", "Новая оболочка, брандмауэр и установщик. Перезагрузка займёт меньше минуты.", "04:12"),
        notice("Брандмауэр", icons.get_shield(), 0x10B981, 0x0EA5E9, "Заблокировано подключение", "192.168.1.77 пытался подключиться к порту 445 (SMB).", "03:58"),
    ])));

    let mut days = Vec::new();
    days.push(DayCell { day: 30, current_month: false, today: false });
    for d in 1..=31 {
        days.push(DayCell { day: d, current_month: true, today: d == 7 });
    }
    let mut d = 1;
    while days.len() < 42 {
        days.push(DayCell { day: d, current_month: false, today: false });
        d += 1;
    }
    ui.set_days(ModelRc::new(VecModel::from(days)));
    ui.set_month_title("Декабрь 2026".into());
    let wd: Vec<SharedString> = ["Пн", "Вт", "Ср", "Чт", "Пт", "Сб", "Вс"].iter().map(|s| (*s).into()).collect();
    ui.set_weekdays(ModelRc::new(VecModel::from(wd)));

    let st = ui.global::<ShellState>();
    st.set_active_app("Проводник".into());
    st.set_bt_device("WH-1000XM5".into());
    let g = ui.global::<Greeting>();
    g.set_user_name("Alex".into());

    let wins = [
        ("Проводник — Документы", icons.get_folder(), 0x38BDF8, 0x2563EB, (1100.0, 720.0)),
        ("Терминал — ~", icons.get_terminal(), 0x334155, 0x0F172A, (900.0, 560.0)),
        ("Параметры", icons.get_settings(), 0x94A3B8, 0x475569, (1080.0, 720.0)),
        ("Брандмауэр", icons.get_shield(), 0x10B981, 0x0EA5E9, (1000.0, 700.0)),
    ];
    let sizes: Vec<(f32, f32)> = wins.iter().map(|w| w.4).collect();
    let rects = arrange(&sizes, Rect::new(80.0, 236.0, 1280.0, 440.0), 48.0);
    let ow: Vec<OverviewWindow> = wins
        .iter()
        .zip(rects)
        .enumerate()
        .map(|(i, (w, r))| OverviewWindow {
            id: i as i32,
            title: w.0.into(),
            glyph: w.1.clone(),
            icon: Image::default(),
            color_a: rgb(w.2),
            color_b: rgb(w.3),
            x: r.x,
            y: r.y,
            w: r.w,
            h: r.h,
            thumb: Image::default(),
        })
        .collect();
    ui.set_overview_windows(ModelRc::new(VecModel::from(ow)));
    let thumbs: Vec<WorkspaceThumb> = [4, 1, 0, 0].iter().map(|n| WorkspaceThumb { windows: *n, thumb: Image::default() }).collect();
    ui.set_workspace_thumbs(ModelRc::new(VecModel::from(thumbs)));
    let la = |id: &str, title: &str, glyph: Image, a: u32, b: u32| LauncherApp { id: id.into(), title: title.into(), glyph, icon: Image::default(), color_a: rgb(a), color_b: rgb(b) };
    ui.set_launcher_apps(ModelRc::new(VecModel::from(vec![
        la("files", "Проводник", icons.get_folder(), 0x38BDF8, 0x2563EB),
        la("terminal", "Терминал", icons.get_terminal(), 0x334155, 0x0F172A),
        la("settings", "Параметры", icons.get_settings(), 0x94A3B8, 0x475569),
        la("store", "Магазин приложений", icons.get_store(), 0x22D3EE, 0x6366F1),
        la("monitor", "Диспетчер задач", icons.get_activity(), 0x34D399, 0x0D9488),
        la("firewall", "Брандмауэр", icons.get_shield(), 0x10B981, 0x0EA5E9),
        la("browser", "Браузер", icons.get_globe(), 0xF97316, 0xDB2777),
        la("camera", "Снимок экрана", icons.get_camera(), 0xF43F5E, 0xA855F7),
        la("calendar", "Календарь", icons.get_calendar(), 0xFB7185, 0xF59E0B),
        la("disks", "Диски", icons.get_storage(), 0x64748B, 0x334155),
        la("updates", "Обновления", icons.get_update(), 0x6366F1, 0x8B5CF6),
        la("remote", "Удалённый доступ", icons.get_remote(), 0x0EA5E9, 0x6366F1),
        la("keyboard", "Раскладки", icons.get_keyboard(), 0xA3A3A3, 0x525252),
        la("help", "Справка", icons.get_info(), 0x38BDF8, 0x0EA5E9),
    ])));
    let items = [("Проекты", "folder"), ("Документы", "folder"), ("План.md", "text"), ("Setup.exe", "program"), ("фото.zip", "archive")];
    let desk: Vec<DesktopItem> = items
        .iter()
        .enumerate()
        .map(|(i, (n, k))| DesktopItem { name: (*n).into(), kind: (*k).into(), thumb: Image::default(), x: 1440.0 - 24.0 - 96.0, y: 50.0 + i as f32 * 108.0, selected: i == 2 })
        .collect();
    ui.set_desktop_items(ModelRc::new(VecModel::from(desk)));
    let sw = |t: &str, g: Image, a: u32, b: u32| SwitcherItem { title: t.into(), glyph: g, icon: Image::default(), color_a: rgb(a), color_b: rgb(b), thumb: Image::default() };
    ui.set_switcher_items(ModelRc::new(VecModel::from(vec![
        sw("Проводник — Документы", icons.get_folder(), 0x38BDF8, 0x2563EB),
        sw("Терминал — ~", icons.get_terminal(), 0x334155, 0x0F172A),
        sw("Параметры", icons.get_settings(), 0x94A3B8, 0x475569),
        sw("Брандмауэр", icons.get_shield(), 0x10B981, 0x0EA5E9),
    ])));
    ui.set_switcher_current(1);
    let mi = |t: &str, i: Image, danger: bool, sep: bool| MenuItem { title: t.into(), icon: i, danger, separator_before: sep, enabled: true };
    ui.set_menu_items(ModelRc::new(VecModel::from(vec![
        mi("Создать папку", icons.get_folder(), false, false),
        mi("Вставить", icons.get_paste(), false, false),
        mi("Обновить", icons.get_refresh(), false, false),
        mi("Сменить обои", icons.get_palette(), false, true),
        mi("Параметры рабочего стола", icons.get_settings(), false, false),
    ])));
    ui.set_menu_x(1040.0);
    ui.set_menu_y(330.0);
}

fn save_frame(
    window: &MinimalSoftwareWindow,
    w: u32,
    h: u32,
    path: &Path,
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

fn render_accent_previews(out: &Path) -> Result<usize, Box<dyn std::error::Error>> {
    std::fs::create_dir_all(out)?;
    wili_ui::apply_language("ru");

    let window = MinimalSoftwareWindow::new(RepaintBufferType::NewBuffer);
    slint::platform::set_platform(Box::new(Offscreen(window.clone()))).map_err(|e| format!("{e}"))?;
    let ui = ShellPreview::new()?;
    populate_preview_ui(&ui);

    let (w, h) = (1440u32, 900u32);
    window.set_size(slint::PhysicalSize::new(w, h));
    ui.show()?;

    let mut written = 0usize;
    for &(key, accent) in ACCENTS {
        let wp_path = out.join(format!("aurora-{key}.png"));
        ui.set_wallpaper(Image::load_from_path(&wp_path).unwrap_or_default());
        ui.set_light_wallpaper(false);
        let theme = wili_shell::ShellTheme {
            dark: true,
            accent_rgb: wili_shell::accent_rgb(accent),
            animations: false,
        };
        let _ = wili_shell::apply_theme_to_global(&ui.global::<Theme>(), theme);

        // Main shell accent screenshot: TopBar + Dock + ControlCenter + OSD + Desktop selection.
        ui.set_overview_open(false);
        ui.set_lock_open(false);
        ui.set_power_open(false);
        ui.set_calendar_open(false);
        ui.set_menu_open(false);
        ui.set_switcher_open(false);
        ui.set_banner_open(false);
        ui.set_control_open(true);
        ui.set_osd_open(true);
        save_frame(&window, w, h, &out.join(format!("shell-{key}.png")))?;
        written += 1;
    }

    // Additional accent showcase shots (Overview, Banner + Calendar, LockScreen) using Coral & Violet.
    let coral = wili_shell::ShellTheme {
        dark: true,
        accent_rgb: wili_shell::accent_rgb(Accent::Coral),
        animations: false,
    };
    let _ = wili_shell::apply_theme_to_global(&ui.global::<Theme>(), coral);
    ui.set_wallpaper(Image::load_from_path(&out.join("aurora-coral.png")).unwrap_or_default());
    ui.set_control_open(false);
    ui.set_osd_open(false);
    ui.set_calendar_open(true);
    ui.set_banner_open(true);
    save_frame(&window, w, h, &out.join("shell-calendar-banner-coral.png"))?;
    written += 1;

    ui.set_calendar_open(false);
    ui.set_banner_open(false);
    ui.set_overview_open(true);
    ui.set_overview_mode(0);
    save_frame(&window, w, h, &out.join("shell-overview-coral.png"))?;
    written += 1;

    let violet = wili_shell::ShellTheme {
        dark: true,
        accent_rgb: wili_shell::accent_rgb(Accent::Violet),
        animations: false,
    };
    let _ = wili_shell::apply_theme_to_global(&ui.global::<Theme>(), violet);
    ui.set_overview_open(false);
    let folds_locked = out.parent().unwrap_or(out).join("folds-locked.png");
    ui.set_lock_wallpaper(Image::load_from_path(&folds_locked).unwrap_or_default());
    ui.set_lock_open(true);
    ui.set_lock_stage(1.0);
    ui.set_lock_wrong(false);
    save_frame(&window, w, h, &out.join("shell-lock-violet.png"))?;
    written += 1;

    Ok(written)
}

fn main() -> Result<(), Box<dyn std::error::Error>> {
    let args: Vec<String> = std::env::args().collect();
    if args.get(1).map(String::as_str) == Some("--accents") {
        let out = args
            .get(2)
            .map(PathBuf::from)
            .unwrap_or_else(default_accent_out_dir);
        render_accent_previews(&out)?;
        return Ok(());
    }

    let out = PathBuf::from(args.get(1).cloned().unwrap_or_else(|| ".".into()));
    let wp_dark = args.get(2).cloned().unwrap_or_default();
    let wp_light = args.get(3).cloned().unwrap_or_else(|| wp_dark.clone());
    std::fs::create_dir_all(&out)?;
    wili_ui::apply_language("ru");

    let window = MinimalSoftwareWindow::new(RepaintBufferType::NewBuffer);
    slint::platform::set_platform(Box::new(Offscreen(window.clone()))).map_err(|e| format!("{e}"))?;
    let ui = ShellPreview::new()?;
    populate_preview_ui(&ui);

    let lock_wp = wp_dark.replace("-dark.png", "-dark-lock.png");
    ui.set_lock_wallpaper(Image::load_from_path(Path::new(&lock_wp)).unwrap_or_default());

    let (w, h) = (1440u32, 900u32);
    window.set_size(slint::PhysicalSize::new(w, h));
    ui.show()?;

    let shots: [(&str, bool, bool, bool, bool, u8); 12] = [
        ("desktop-menu-dark", true, false, false, false, 6),
        ("alt-tab-dark", true, false, false, false, 7),
        ("desktop-dark", true, false, false, false, 0),
        ("control-dark", true, true, false, false, 0),
        ("calendar-dark", true, false, true, false, 0),
        ("power-dark", true, false, false, true, 0),
        ("control-light", false, true, false, false, 0),
        ("overview-dark", true, false, false, false, 1),
        ("apps-dark", true, false, false, false, 2),
        ("lock-dark", true, false, false, false, 3),
        ("lock-login-dark", true, false, false, false, 4),
        ("osd-banner-dark", true, false, false, false, 5),
    ];
    for (name, dark, control, calendar, power, extra) in shots {
        ui.set_overview_open(extra == 1 || extra == 2);
        ui.set_overview_mode(if extra == 2 { 1 } else { 0 });
        ui.set_lock_open(extra == 3 || extra == 4);
        ui.set_lock_stage(if extra == 4 { 1.0 } else { 0.0 });
        ui.set_lock_wrong(extra == 4);
        ui.set_osd_open(extra == 5);
        ui.set_banner_open(extra == 5);
        ui.set_menu_open(extra == 6);
        ui.set_switcher_open(extra == 7);
        let wp = if dark { &wp_dark } else { &wp_light };
        ui.set_wallpaper(Image::load_from_path(Path::new(wp)).unwrap_or_default());
        ui.set_light_wallpaper(!dark);
        ui.set_dark(dark);
        ui.set_control_open(control);
        ui.set_calendar_open(calendar);
        ui.set_power_open(power);
        save_frame(&window, w, h, &out.join(format!("shell-{name}.png")))?;
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Generates shell screenshots for all 6 accents + accent showcase overlays into `docs/wallpapers/accent/`.
    #[test]
    #[ignore]
    fn generate_docs_shell_accent_previews() {
        let out = default_accent_out_dir();
        let written = render_accent_previews(&out).expect("render shell accent previews");
        assert_eq!(written, ACCENTS.len() + 3);
    }
}
