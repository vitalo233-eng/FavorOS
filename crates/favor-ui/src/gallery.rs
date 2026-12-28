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
    for lang in ["ru", "en", "uk"] {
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

#[cfg(test)]
mod tests {
    use super::*;
    use slint::{Color, RgbaColor};

    type Rgb = [f32; 3];

    fn over(top: Color, below: Rgb) -> Rgb {
        let c: RgbaColor<f32> = top.into();
        let mix = |t: f32, b: f32| t * c.alpha + b * (1.0 - c.alpha);
        [mix(c.red, below[0]), mix(c.green, below[1]), mix(c.blue, below[2])]
    }

    /// WCAG 2 contrast.
    fn contrast(a: Rgb, b: Rgb) -> f32 {
        let light = |c: Rgb| {
            let l = c.map(|v| if v <= 0.03928 { v / 12.92 } else { ((v + 0.055) / 1.055).powf(2.4) });
            0.2126 * l[0] + 0.7152 * l[1] + 0.0722 * l[2]
        };
        let (a, b) = (light(a), light(b));
        (a.max(b) + 0.05) / (a.min(b) + 0.05)
    }

    #[test]
    fn quiet_text_is_read_on_every_surface() {
        let window = MinimalSoftwareWindow::new(RepaintBufferType::NewBuffer);
        slint::platform::set_platform(Box::new(Offscreen { window })).unwrap();
        let ui = Gallery::new().unwrap();
        let t = ui.global::<Theme>();
        t.set_animations(false);
        for accent in favor_config::Accent::ALL {
            t.set_accent(favor_ui::accent_color(accent));
            for (dark, strong) in [(true, false), (false, false), (true, true), (false, true)] {
                t.set_dark(dark);
                t.set_high_contrast(strong);
                let solid = over(t.get_window_solid(), [0.0; 3]);
                let places = [("window", solid, 4.5), ("card", over(t.get_surface(), solid), 4.5), ("field", over(t.get_surface_2(), solid), 4.5), ("hover", over(t.get_surface_hover(), solid), 4.0)];
                for (name, place, least) in places {
                    let at = |c: Color| contrast(over(c, place), place);
                    let (faint, dim, text) = (at(t.get_text_faint()), at(t.get_text_dim()), at(t.get_text()));
                    assert!(faint >= least, "{name}, {accent:?}, dark {dark}: {faint}");
                    assert!(faint < dim && dim < text, "{name}, {accent:?}, dark {dark}: {faint} {dim} {text}");
                }
            }
        }
    }
}
