//! `--screenshots DIR`: the window drawn without a desktop, with made-up files.

use super::*;
use slint::platform::software_renderer::{MinimalSoftwareWindow, PremultipliedRgbaColor, RepaintBufferType};
use slint::platform::{Platform, WindowAdapter};
use std::time::Duration;

struct Offscreen(Rc<MinimalSoftwareWindow>);

impl Platform for Offscreen {
    fn create_window_adapter(&self) -> Result<Rc<dyn WindowAdapter>, slint::PlatformError> {
        Ok(self.0.clone())
    }
    fn duration_since_start(&self) -> Duration {
        CLOCK.with(|c| c.get())
    }
}

thread_local! {
    static CLOCK: std::cell::Cell<Duration> = const { std::cell::Cell::new(Duration::ZERO) };
}

fn save(window: &MinimalSoftwareWindow, w: u32, h: u32, path: PathBuf) -> Result<(), Box<dyn std::error::Error>> {
    window.set_size(slint::PhysicalSize::new(w, h));
    let mut buf = vec![PremultipliedRgbaColor::default(); (w * h) as usize];
    for _ in 0..3 {
        CLOCK.with(|c| c.set(c.get() + Duration::from_millis(600)));
        slint::platform::update_timers_and_animations();
        window.request_redraw();
        window.draw_if_needed(|r| drop(r.render(&mut buf, w as usize)));
    }
    let raw: Vec<u8> = buf.iter().flat_map(|c| [c.red, c.green, c.blue]).collect();
    image::RgbImage::from_raw(w, h, raw).ok_or("size")?.save(path)?;
    Ok(())
}

pub fn render(dir: &str) -> Result<(), Box<dyn std::error::Error>> {
    std::fs::create_dir_all(dir)?;
    let window = MinimalSoftwareWindow::new(RepaintBufferType::NewBuffer);
    slint::platform::set_platform(Box::new(Offscreen(window.clone()))).map_err(|e| format!("{e:?}"))?;
    let ui = ShelfWindow::new()?;
    favor_ui::apply_language("ru");
    ui.show()?;
    let home = favor_config::user_home();
    let made = |p: &str, kind, size| Seen { path: home.join(p), kind, size };
    let seen = [
        made("Загрузки/Договор аренды 2026.pdf", Some(Kind::Pdf), 482_100),
        made("Изображения/Отпуск/Море на рассвете, снято с крыши гостиницы.jpg", Some(Kind::Image), 6_240_000),
        made("Документы/Смета.xlsx", Some(Kind::Spreadsheet), 38_400),
        made("Рабочий стол/старый отчёт.docx", None, 0),
        made("Видео/Ролик.mp4", Some(Kind::Video), 1_640_000_000),
    ];
    let out = |n: String| PathBuf::from(dir).join(n);
    for dark in [true, false] {
        let t = ui.global::<Theme>();
        t.set_dark(dark);
        let tone = if dark { "dark" } else { "light" };
        show(&ui, &[]);
        say(&ui, Ok(String::new()));
        save(&window, 380, 560, out(format!("shelf-empty-{tone}.png")))?;
        show(&ui, &seen);
        save(&window, 380, 560, out(format!("shelf-files-{tone}.png")))?;
        ui.set_busy(true);
        ui.set_percent(42);
        say(&ui, Ok(tr!("Упаковка", "Packing", "Пакування")));
        save(&window, 380, 560, out(format!("shelf-busy-{tone}.png")))?;
        ui.set_busy(false);
        say(&ui, outcome(Job::Pack, Path::new("/"), Ok(jobs::Done { made: vec!["/home/user/Загрузки/Файлы.zip".into()], problems: vec![] })));
        t.set_touch(true);
        t.set_finger(1.0);
        save(&window, 380, 560, out(format!("shelf-touch-{tone}.png")))?;
        t.set_touch(false);
        t.set_finger(0.0);
        ui.set_asking_clear(true);
        save(&window, 380, 560, out(format!("shelf-ask-{tone}.png")))?;
        ui.set_asking_clear(false);
    }
    Ok(())
}
