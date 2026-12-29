//! `favor-capture --long PICTURE FROM TO [SCREENSHOT]`: a long screenshot is cropped and saved
//! instead of the usual one, as in `LongScreenshotActivity` of Android. FROM and TO: what of it
//! was on the screen, 0 to 1.

use super::*;
use image::{imageops, RgbaImage};
use slint::{Rgba8Pixel, SharedPixelBuffer};
use std::sync::Arc;

/// The lens, as many pixels wide; the ring around it.
const LENS: u32 = 400;
const RING: f32 = 8.0;

pub fn window(settings: &Settings, args: &[OsString]) -> Result<(), Box<dyn std::error::Error>> {
    let part = |n: usize, or: f32| args.get(n).and_then(|a| a.to_str()?.parse::<f32>().ok()).filter(|v| (0.0..=1.0).contains(v)).unwrap_or(or);
    let path = full_path(args.first().ok_or("which picture?")?);
    let (from, to, original) = (part(1, 0.0), part(2, 1.0), args.get(3).map(full_path));
    favor_ui::prefer_software_renderer();
    let ui = LongWindow::new()?;
    favor_ui::init_app("favor-capture", &settings.locale.language);
    let t = ui.global::<Theme>();
    t.set_dark(settings.appearance.dark);
    t.set_accent(favor_ui::accent_color(settings.appearance.accent));
    t.set_animations(settings.appearance.animations);
    favor_ui::apply_accessibility!(t, settings);
    favor_ui::follow_settings!(ui, Theme);
    let img = Arc::new(files::load(&path)?);
    let _ = std::fs::remove_file(&path);
    wire(&ui, img, original);
    ui.set_top(from.min(to));
    ui.set_bottom(to.max(from));
    ui.show()?;
    let weak = ui.as_weak();
    // Seen first as it was on the screen, then the rest of it comes.
    slint::Timer::single_shot(std::time::Duration::from_millis(120), move || {
        if let Some(ui) = weak.upgrade() {
            ui.set_loaded(true);
        }
    });
    slint::run_event_loop()?;
    Ok(())
}

fn buffer(img: &RgbaImage) -> slint::Image {
    slint::Image::from_rgba8(SharedPixelBuffer::<Rgba8Pixel>::clone_from_slice(img.as_raw(), img.width(), img.height()))
}

pub fn wire(ui: &LongWindow, img: Arc<RgbaImage>, original: Option<PathBuf>) {
    // Small already: the window would leave out rows of a picture that is much higher than it.
    let most = 2000;
    let small = if img.height() > most {
        buffer(&imageops::thumbnail(&*img, (img.width() * most / img.height()).max(1), most))
    } else {
        buffer(&img)
    };
    ui.set_picture(small);
    ui.set_pic_w(img.width() as i32);
    ui.set_pic_h(img.height() as i32);
    let (weak, whole) = (ui.as_weak(), img.clone());
    ui.on_look(move |at, lower| {
        if let Some(ui) = weak.upgrade() {
            let t = ui.global::<Theme>();
            let rgb = |c: slint::Color| [c.red(), c.green(), c.blue()];
            let colors = (rgb(t.get_accent()), rgb(t.get_window_solid()));
            ui.set_lens(buffer(&lens(&whole, (ui.get_left() + ui.get_right()) / 2.0, at, lower, colors)));
        }
    });
    let weak = ui.as_weak();
    ui.on_act(move |what| {
        let Some(ui) = weak.upgrade() else { return };
        if what == "cancel" {
            let _ = slint::quit_event_loop();
            return;
        }
        ui.set_busy(true);
        ui.set_note("".into());
        let sides = [ui.get_left(), ui.get_top(), ui.get_right(), ui.get_bottom()];
        let (weak, img, original, what) = (ui.as_weak(), img.clone(), original.clone(), what.to_string());
        std::thread::spawn(move || {
            let done = save(&img, sides, original.as_deref()).and_then(|p| go_on(&what, &p).map_err(|e| e.to_string()));
            let _ = weak.upgrade_in_event_loop(move |ui| match done {
                Ok(()) => {
                    let _ = slint::quit_event_loop();
                }
                Err(e) => {
                    ui.set_busy(false);
                    ui.set_note(e.into());
                }
            });
        });
    });
}

fn go_on(what: &str, path: &Path) -> std::io::Result<()> {
    let program = match what {
        "edit" => std::env::current_exe()?,
        "share" => share_program().unwrap_or_else(|| "favor-share".into()),
        _ => return Ok(()),
    };
    std::process::Command::new(program).arg(path).spawn().map(|_| ())
}

/// Left, top, right and lower side in pixels.
fn cropped([l, t, r, b]: [f32; 4], w: u32, h: u32) -> (u32, u32, u32, u32) {
    let at = |v: f32, of: u32| ((v.clamp(0.0, 1.0) * of as f32).round() as u32).min(of);
    let (x, y) = (at(l, w).min(w - 1), at(t, h).min(h - 1));
    (x, y, at(r, w).saturating_sub(x).max(1), at(b, h).saturating_sub(y).max(1))
}

/// Saves what is left of the picture, and the screenshot it was made from goes.
fn save(img: &RgbaImage, sides: [f32; 4], original: Option<&Path>) -> Result<PathBuf, String> {
    let (x, y, w, h) = cropped(sides, img.width(), img.height());
    let part = imageops::crop_imm(img, x, y, w, h).to_image();
    let body = files::encode(&part, image::ImageFormat::Png)?;
    let own = files::pictures_dir(&favor_config::user_home());
    let name = original.map_or_else(|| "screenshot.png".into(), files::copy_name);
    let beside = original.and_then(Path::parent).unwrap_or(&own);
    let saved = files::save_new(beside, &name, &body)
        .or_else(|e| if own == beside { Err(e) } else { files::save_new(&own, &name, &body) })
        .map_err(|e| tr!("Не сохранено: {}", "Not saved: {}", "Не збережено: {}", e))?;
    if let Some(o) = original.filter(|o| **o != *saved) {
        let _ = std::fs::remove_file(o);
        // The long one takes its name.
        if favor_place(&saved, o) {
            return Ok(o.to_path_buf());
        }
    }
    Ok(saved)
}

/// `false`: the place is taken again, the file stays where it is.
fn favor_place(from: &Path, to: &Path) -> bool {
    !to.exists() && std::fs::rename(from, to).is_ok()
}

/// A round glass over the line at `at`, in the picture's own pixels: what is beyond the line is
/// paler, squares are beyond the picture.
fn lens(img: &RgbaImage, middle: f32, at: f32, lower: bool, (line, pale): ([u8; 3], [u8; 3])) -> RgbaImage {
    let r = LENS as f32 / 2.0;
    let (cx, cy) = ((middle * img.width() as f32) as i32, (at * img.height() as f32) as i32);
    RgbaImage::from_fn(LENS, LENS, |x, y| {
        let far = (x as f32 + 0.5 - r).hypot(y as f32 + 0.5 - r);
        let alpha = ((r - far).clamp(0.0, 1.0) * 255.0) as u8;
        let (px, py) = (cx + x as i32 - LENS as i32 / 2, cy + y as i32 - LENS as i32 / 2);
        let inside = px >= 0 && py >= 0 && (px as u32) < img.width() && (py as u32) < img.height();
        let mut c = if inside {
            let p = img.get_pixel(px as u32, py as u32).0;
            [p[0], p[1], p[2]]
        } else if (x / 40 + y / 40) % 2 == 0 {
            [136; 3]
        } else {
            pale
        };
        let from_line = y as i32 - LENS as i32 / 2;
        if (from_line >= 0) == lower {
            c = std::array::from_fn(|i| ((u16::from(c[i]) + u16::from(pale[i])) / 2) as u8);
        }
        if from_line.abs() <= 2 {
            c = line;
        }
        if far > r - RING {
            c = pale;
        }
        image::Rgba([c[0], c[1], c[2], alpha])
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn what_is_left_is_saved_instead_of_the_screenshot() {
        let dir = tempfile::tempdir().unwrap();
        let img = RgbaImage::from_fn(100, 1000, |x, y| image::Rgba([x as u8, (y / 4) as u8, 7, 255]));
        let shot = dir.path().join("Screenshot 1.png");
        std::fs::write(&shot, b"the short one").unwrap();
        let saved = save(&img, [0.1, 0.25, 1.0, 0.75], Some(&shot)).unwrap();
        assert_eq!(saved, shot);
        assert_eq!(std::fs::read_dir(dir.path()).unwrap().count(), 1);
        let got = files::load(&saved).unwrap();
        assert_eq!((got.dimensions(), got.get_pixel(0, 0).0), ((90, 500), [10, 62, 7, 255]));
        assert_eq!(cropped([1.0, 1.0, 1.0, 1.0], 100, 1000), (99, 999, 1, 1));
    }

    #[test]
    fn the_lens_shows_the_line_in_the_middle() {
        let img = RgbaImage::from_pixel(1000, 3000, image::Rgba([10, 200, 10, 255]));
        let l = lens(&img, 0.5, 0.5, false, ([255, 0, 0], [0, 0, 0]));
        assert_eq!(l.get_pixel(200, 200).0, [255, 0, 0, 255]);
        assert_eq!(l.get_pixel(200, 300).0, [10, 200, 10, 255]);
        assert_eq!(l.get_pixel(200, 100).0, [5, 100, 5, 255], "above the upper line it goes");
        assert_eq!(l.get_pixel(0, 0).0[3], 0);
        // At the very top there are squares above.
        let l = lens(&img, 0.5, 0.0, false, ([255, 0, 0], [0, 0, 0]));
        assert_ne!(l.get_pixel(190, 100).0, l.get_pixel(230, 100).0);
    }
}
