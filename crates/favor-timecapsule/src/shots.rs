//! `favor-timecapsule --screenshots DIR`: the window drawn off-screen over a made-up home folder.

use crate::*;
use slint::platform::software_renderer::{MinimalSoftwareWindow, PremultipliedRgbaColor, RepaintBufferType};
use slint::platform::{Platform, WindowAdapter};
use std::rc::Rc;

struct Offscreen(Rc<MinimalSoftwareWindow>);

impl Platform for Offscreen {
    fn create_window_adapter(&self) -> Result<Rc<dyn WindowAdapter>, slint::PlatformError> {
        Ok(self.0.clone())
    }
}

/// Files and copies to look at, made in the folder of the pictures.
fn demo(home: &Path) -> Result<(), Box<dyn std::error::Error>> {
    let _ = std::fs::remove_dir_all(home);
    for d in ["Documents/Letters", "Documents/Garden", "Pictures/Summer", "Desktop"] {
        std::fs::create_dir_all(home.join(d))?;
    }
    for (f, n) in [("Documents/Budget.ods", 48_000), ("Documents/Notes.txt", 1_800), ("Documents/Recipe.pdf", 310_000), ("Pictures/Summer/lake.jpg", 2_400_000)] {
        std::fs::write(home.join(f), vec![b'x'; n])?;
    }
    let c = Config::load(home);
    let capsule = c.open(home).map_err(|e| e.message())?;
    for (kind, text) in [(Kind::Auto, "one"), (Kind::Auto, "two"), (Kind::Hand, "three"), (Kind::Before, "four")] {
        std::fs::write(home.join("Documents/Notes.txt"), text)?;
        capsule.save(&c.roots(home), kind, &capsule.lock().map_err(|e| e.message())?, &Progress::default()).map_err(|e| e.message())?;
    }
    Ok(())
}

pub fn render(dir: &Path) -> Result<(), Box<dyn std::error::Error>> {
    std::fs::create_dir_all(dir)?;
    let window = MinimalSoftwareWindow::new(RepaintBufferType::NewBuffer);
    slint::platform::set_platform(Box::new(Offscreen(window.clone()))).map_err(|e| format!("{e}"))?;
    let ui = TimeCapsuleWindow::new()?;
    favor_ui::apply_language(&std::env::var("FAVOR_LANG").unwrap_or_else(|_| "en".into()));
    let theme = ui.global::<Theme>();
    theme.set_animations(false);
    if std::env::var_os("FAVOR_TOUCH").is_some() {
        theme.set_touch(true);
        theme.set_finger(1.0);
    }
    let (w, h) = favor_ui::shot_size(940, 640);
    window.set_size(slint::PhysicalSize::new(w, h));
    ui.show()?;
    let home = std::fs::canonicalize(dir)?.join("home");
    let empty = home.join("empty");
    std::fs::create_dir_all(&empty)?;
    start(&ui, empty);
    for name in ["empty", "copy", "saving", "settings", "ask"] {
        match name {
            "copy" => {
                demo(&home)?;
                start(&ui, home.clone());
                with(|app, ui| {
                    let Some(h) = app.copies.first().cloned() else { return };
                    ui.set_copy(h.id.as_str().into());
                    ui.set_copy_title(when(h.created, favor_timecapsule::now()).into());
                    ui.set_copy_note(copy_note(&h).into());
                    app.list = app.config.open(&app.home).and_then(|c| c.read(&h.id)).ok().map(Arc::new);
                    app.at = app.list.as_ref().and_then(|l| l.head.folders.iter().position(|f| f.ends_with("Documents"))).map(|r| (r, String::new()));
                    app.show_items(ui);
                    ui.set_item(3);
                    tell(ui, DONE, tr!("Файлов возвращено: {}.", "Files put back: {}.", "Файлів повернуто: {}.", 12));
                });
            }
            "saving" => {
                ui.set_message("".into());
                ui.set_work("save".into());
                ui.set_progress(0.42);
                ui.set_progress_text(tr!("{} из {} · {}", "{} of {} · {}", "{} із {} · {}", 420, 1000, "1.2 GB").into());
            }
            "settings" => {
                ui.set_work("".into());
                ui.set_dialog("settings".into());
            }
            "ask" => {
                ui.set_dialog_title(tr!("Вернуть файлы?", "Put the files back?", "Повернути файли?").into());
                ui.set_dialog_text(tr!("Будут заменены старыми: {}. Нынешние сначала сохраним отдельной копией.", "Replaced by the older ones: {}. The present ones are kept as a copy first.", "Буде замінено старими: {}. Нинішні спочатку збережемо окремою копією.", 3).into());
                ui.set_dialog("restore".into());
            }
            _ => {}
        }
        for dark in [true, false] {
            theme.set_dark(dark);
            slint::platform::update_timers_and_animations();
            let mut buf = vec![PremultipliedRgbaColor::default(); (w * h) as usize];
            window.request_redraw();
            window.draw_if_needed(|r| {
                r.render(&mut buf, w as usize);
            });
            let mut img = image::RgbaImage::new(w, h);
            for (px, c) in img.pixels_mut().zip(&buf) {
                *px = image::Rgba([c.red, c.green, c.blue, 255]);
            }
            img.save(dir.join(format!("timecapsule-{name}-{}.png", if dark { "dark" } else { "light" })))?;
        }
    }
    let _ = std::fs::remove_dir_all(&home);
    Ok(())
}
