//! FavorOS print dialog: `favor-print FILE`. Lists CUPS printers, previews the first page of PDFs
//! (pdftocairo) and images, and submits the job with `lp`.

use std::path::{Path, PathBuf};
use std::process::Command;

use slint::{ComponentHandle, ModelRc, SharedString, VecModel};
use favor_sys::printers;

slint::include_modules!();

fn preview(path: &Path) -> Option<(slint::Image, bool, i32)> {
    let ext = path.extension().and_then(|e| e.to_str()).unwrap_or("").to_ascii_lowercase();
    let (png, pages) = if ext == "pdf" {
        let out = Command::new("pdftocairo").args(["-png", "-singlefile", "-scale-to", "420", "-f", "1", "-l", "1"]).arg(path).arg("-").output().ok()?;
        let info = Command::new("pdfinfo").arg(path).output().ok();
        let pages = info
            .and_then(|o| String::from_utf8_lossy(&o.stdout).lines().find_map(|l| l.strip_prefix("Pages:").and_then(|v| v.trim().parse().ok())))
            .unwrap_or(0);
        (out.stdout, pages)
    } else if ["png", "jpg", "jpeg", "webp", "bmp", "gif"].contains(&ext.as_str()) {
        (std::fs::read(path).ok()?, 1)
    } else {
        return None;
    };
    let img = image::load_from_memory(&png).ok()?.thumbnail(420, 600).to_rgba8();
    let landscape = img.width() > img.height();
    let buf = slint::SharedPixelBuffer::<slint::Rgba8Pixel>::clone_from_slice(img.as_raw(), img.width(), img.height());
    Some((slint::Image::from_rgba8(buf), landscape, pages))
}

fn main() -> Result<(), Box<dyn std::error::Error>> {
    favor_ui::prefer_software_renderer();
    let settings = favor_config::Settings::load(&favor_config::favor_root());
    let ui = PrintWindow::new()?;
    favor_ui::init_app("favor-print", &settings.locale.language);
    let theme = ui.global::<Theme>();
    theme.set_dark(settings.appearance.dark);
    theme.set_accent(favor_ui::accent_color(settings.appearance.accent));
    theme.set_animations(settings.appearance.animations);
    favor_ui::apply_accessibility!(ui.global::<Theme>(), &settings);
    favor_ui::follow_settings!(ui, Theme);

    // `--answer`: a program waits to hear whether it was printed (exit 1 = not).
    let mut args: Vec<String> = std::env::args().skip(1).collect();
    let answer = args.first().is_some_and(|a| a == "--answer");
    args.retain(|a| a != "--answer");
    let file: PathBuf = args.first().map(PathBuf::from).ok_or("usage: favor-print FILE")?;
    ui.set_file_name(file.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default().into());
    if let Some((img, landscape, pages)) = preview(&file) {
        ui.set_preview(img);
        ui.set_has_preview(true);
        ui.set_landscape_preview(landscape);
        ui.set_orientation(i32::from(landscape));
        ui.set_page_count(pages);
    }
    let list = printers::list();
    let names: Vec<SharedString> = list
        .iter()
        .map(|p| (if p.info.is_empty() { &p.name } else { &p.info }).as_str().into())
        .collect();
    ui.set_printers(ModelRc::new(VecModel::from(names)));
    ui.set_printer(list.iter().position(|p| p.is_default).unwrap_or(0) as i32);

    {
        let (weak, file) = (ui.as_weak(), file.clone());
        ui.on_print(move || {
            let Some(ui) = weak.upgrade() else { return };
            let Some(p) = list.get(ui.get_printer().max(0) as usize) else { return };
            let job = printers::PrintJob {
                printer: p.name.clone(),
                copies: ui.get_copies().max(1) as u32,
                pages: if ui.get_range_mode() == 1 { ui.get_pages().to_string() } else { String::new() },
                duplex: ui.get_duplex(),
                landscape: ui.get_orientation() == 1,
                grayscale: ui.get_color_mode() == 1,
            };
            ui.set_busy(true);
            let (weak, file) = (ui.as_weak(), file.to_string_lossy().into_owned());
            std::thread::spawn(move || {
                let r = printers::print(&job, &file);
                let _ = weak.upgrade_in_event_loop(move |ui| {
                    ui.set_busy(false);
                    match r {
                        Ok(_) => {
                            ui.set_done(true);
                            ui.set_status(ui.get_t_sent());
                            // Close shortly after a successful submit.
                            slint::Timer::single_shot(std::time::Duration::from_millis(1400), || {
                                let _ = slint::quit_event_loop();
                            });
                        }
                        Err(e) => ui.set_status(e.into()),
                    }
                });
            });
        });
    }
    ui.on_cancel(|| {
        let _ = slint::quit_event_loop();
    });
    ui.on_manage_printers(|| {
        let _ = Command::new("favor-settings").args(["--page", "printers"]).spawn();
        let _ = slint::quit_event_loop();
    });
    ui.run()?;
    if answer && !ui.get_done() {
        std::process::exit(1);
    }
    Ok(())
}
