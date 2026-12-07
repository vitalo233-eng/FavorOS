//! Off-screen screenshots of the shell layers over a wallpaper (software renderer).
//! `wili-shell-preview <out-dir> <wallpaper.png> [light-wallpaper.png]`

use std::rc::Rc;

use slint::platform::software_renderer::{MinimalSoftwareWindow, PremultipliedRgbaColor, RepaintBufferType};
use slint::platform::{Platform, WindowAdapter};
use slint::{ComponentHandle, Image, ModelRc, SharedString, VecModel};
use wili_shell::ui::{DayCell, DockApp, Greeting, Icons, Notice, ShellPreview, ShellState};

struct Offscreen(Rc<MinimalSoftwareWindow>);
impl Platform for Offscreen {
    fn create_window_adapter(&self) -> Result<Rc<dyn WindowAdapter>, slint::PlatformError> {
        Ok(self.0.clone())
    }
}

fn rgb(hex: u32) -> slint::Color {
    slint::Color::from_rgb_u8((hex >> 16) as u8, (hex >> 8) as u8, hex as u8)
}

fn main() -> Result<(), Box<dyn std::error::Error>> {
    let args: Vec<String> = std::env::args().collect();
    let out = std::path::PathBuf::from(args.get(1).cloned().unwrap_or_else(|| ".".into()));
    let wp_dark = args.get(2).cloned().unwrap_or_default();
    let wp_light = args.get(3).cloned().unwrap_or_else(|| wp_dark.clone());
    std::fs::create_dir_all(&out)?;
    wili_ui::apply_language("ru");

    let window = MinimalSoftwareWindow::new(RepaintBufferType::NewBuffer);
    slint::platform::set_platform(Box::new(Offscreen(window.clone()))).map_err(|e| format!("{e}"))?;
    let ui = ShellPreview::new()?;
    ui.global::<wili_shell::ui::Theme>().set_animations(false);
    let icons = ui.global::<Icons>();

    let app = |id: &str, title: &str, glyph: Image, a: u32, b: u32, running: bool, focused: bool| DockApp {
        id: id.into(),
        title: title.into(),
        glyph,
        color_a: rgb(a),
        color_b: rgb(b),
        running,
        focused,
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

    // December 2026 starts on Tuesday.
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

    let (w, h) = (1440u32, 900u32);
    window.set_size(slint::PhysicalSize::new(w, h));
    ui.show()?;

    let shots: [(&str, bool, bool, bool, bool); 5] = [
        ("desktop-dark", true, false, false, false),
        ("control-dark", true, true, false, false),
        ("calendar-dark", true, false, true, false),
        ("power-dark", true, false, false, true),
        ("control-light", false, true, false, false),
    ];
    for (name, dark, control, calendar, power) in shots {
        let wp = if dark { &wp_dark } else { &wp_light };
        ui.set_wallpaper(Image::load_from_path(std::path::Path::new(wp)).unwrap_or_default());
        ui.set_light_wallpaper(!dark);
        ui.set_dark(dark);
        ui.set_control_open(control);
        ui.set_calendar_open(calendar);
        ui.set_power_open(power);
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
        img.save(out.join(format!("shell-{name}.png")))?;
    }
    Ok(())
}
