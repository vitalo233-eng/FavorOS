//! FavorOS Help / Welcome tour. `favor-help --first-run` shows it only until the user turns
//! «Show at start» off (marker `system/welcome-hidden`). `--screenshots <dir>` renders pages.

use slint::ComponentHandle;
use std::path::{Path, PathBuf};
use std::rc::Rc;

slint::include_modules!();

fn marker(root: &Path) -> PathBuf {
    root.join("system").join("welcome-hidden")
}

fn main() -> Result<(), Box<dyn std::error::Error>> {
    favor_ui::prefer_software_renderer();
    let args: Vec<String> = std::env::args().collect();
    if let Some(i) = args.iter().position(|a| a == "--screenshots") {
        return shots(Path::new(args.get(i + 1).map(String::as_str).unwrap_or(".")));
    }
    let root = favor_config::favor_root();
    if args.iter().any(|a| a == "--first-run") && marker(&root).exists() {
        return Ok(());
    }
    let settings = favor_config::Settings::load(&root);
    let ui = HelpWindow::new()?;
    favor_ui::init_app("favor-help", &settings.locale.language);
    ui.set_dark(settings.appearance.dark);
    favor_ui::apply_accessibility!(ui.global::<Theme>(), &settings);
    favor_ui::follow_settings!(ui, Theme);
    ui.set_accent_color(favor_ui::accent_color(settings.appearance.accent));
    ui.set_user_name(settings.session.user_name.as_str().into());
    ui.set_show_on_start(!marker(&root).exists());
    ui.on_open_app(|app| {
        let _ = std::process::Command::new(app.as_str()).spawn();
    });
    {
        let weak = ui.as_weak();
        let root = root.clone();
        ui.on_finished(move || {
            if let Some(ui) = weak.upgrade() {
                let m = marker(&root);
                if ui.get_show_on_start() {
                    let _ = std::fs::remove_file(&m);
                } else {
                    let _ = std::fs::create_dir_all(m.parent().unwrap_or(Path::new("/")));
                    let _ = std::fs::write(&m, b"");
                }
                let _ = ui.hide();
            }
        });
    }
    ui.run()?;
    // Closing the window also records the choice.
    let m = marker(&root);
    if !ui.get_show_on_start() {
        let _ = std::fs::create_dir_all(m.parent().unwrap_or(Path::new("/")));
        let _ = std::fs::write(&m, b"");
    }
    Ok(())
}

fn shots(dir: &Path) -> Result<(), Box<dyn std::error::Error>> {
    use slint::platform::software_renderer::{MinimalSoftwareWindow, PremultipliedRgbaColor, RepaintBufferType};
    use slint::platform::{Platform, WindowAdapter};
    struct Offscreen(Rc<MinimalSoftwareWindow>);
    impl Platform for Offscreen {
        fn create_window_adapter(&self) -> Result<Rc<dyn WindowAdapter>, slint::PlatformError> {
            Ok(self.0.clone())
        }
    }
    std::fs::create_dir_all(dir)?;
    let window = MinimalSoftwareWindow::new(RepaintBufferType::NewBuffer);
    slint::platform::set_platform(Box::new(Offscreen(window.clone()))).map_err(|e| format!("{e}"))?;
    let ui = HelpWindow::new()?;
    favor_ui::apply_language("ru");
    ui.global::<Theme>().set_animations(false);
    ui.set_user_name("Alex".into());
    let (w, h) = (900u32, 640u32);
    window.set_size(slint::PhysicalSize::new(w, h));
    ui.show()?;
    for page in 0..4 {
        ui.set_page(page);
        slint::platform::update_timers_and_animations();
        let mut buf = vec![PremultipliedRgbaColor::default(); (w * h) as usize];
        window.request_redraw();
        window.draw_if_needed(|r| {
            r.render(&mut buf, w as usize);
        });
        let mut out = image::RgbaImage::new(w, h);
        for (px, c) in out.pixels_mut().zip(buf.iter()) {
            *px = image::Rgba([c.red, c.green, c.blue, 255]);
        }
        out.save(dir.join(format!("help-{page}.png")))?;
    }
    Ok(())
}
