//! Renders the component gallery off-screen (software renderer) for every language and theme:
//! `favor-ui-gallery <out-dir>` → `gallery-<lang>-<dark|light>.png`.

use slint::platform::software_renderer::{MinimalSoftwareWindow, PremultipliedRgbaColor, RepaintBufferType};
use slint::platform::{Platform, WindowAdapter};
use slint::ComponentHandle;
use std::rc::Rc;

slint::include_modules!();

struct Offscreen {
    window: Rc<MinimalSoftwareWindow>,
}

impl Platform for Offscreen {
    fn create_window_adapter(&self) -> Result<Rc<dyn WindowAdapter>, slint::PlatformError> {
        Ok(self.window.clone())
    }
}

fn main() -> Result<(), Box<dyn std::error::Error>> {
    let out = std::path::PathBuf::from(std::env::args().nth(1).unwrap_or_else(|| ".".into()));
    std::fs::create_dir_all(&out)?;
    let window = MinimalSoftwareWindow::new(RepaintBufferType::NewBuffer);
    slint::platform::set_platform(Box::new(Offscreen { window: window.clone() }))
        .map_err(|e| format!("platform: {e}"))?;

    let ui = Gallery::new()?;
    // Snapshots must not catch a colour transition half-way.
    ui.set_animations(false);
    let (w, h) = (760u32, 560u32);
    window.set_size(slint::PhysicalSize::new(w, h));
    ui.show()?;
    for (lang, _) in favor_ui::LANGUAGES {
        favor_ui::apply_language(lang);
        for dark in [true, false] {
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
            let name = out.join(format!("gallery-{lang}-{}.png", if dark { "dark" } else { "light" }));
            img.save(&name)?;
            println!("{}", name.display());
        }
    }
    // Live account pictures (a still frame: animations are off).
    let av = LiveAvatarGallery::new()?;
    av.set_animations(false);
    let (w, h) = (760u32, 360u32);
    window.set_size(slint::PhysicalSize::new(w, h));
    av.show()?;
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
    let name = out.join("live-avatars.png");
    img.save(&name)?;
    println!("{}", name.display());
    Ok(())
}
