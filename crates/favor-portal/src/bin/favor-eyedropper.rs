//! `favor-eyedropper --print`: takes a colour from the screen, prints it as `#rrggbb`; exit 1
//! when cancelled. `--picture FILE` looks at a file instead of the screen.

use slint::{ComponentHandle, Image, Rgba8Pixel, SharedPixelBuffer};
use std::cell::Cell;
use std::rc::Rc;

slint::include_modules!();

fn main() -> Result<(), Box<dyn std::error::Error>> {
    let args: Vec<String> = std::env::args().skip(1).collect();
    let file = match args.iter().position(|a| a == "--picture").and_then(|i| args.get(i + 1)) {
        Some(f) => f.into(),
        None => match favor_config::open_request::screenshot("here").into_iter().next() {
            Some(p) => p.path,
            None => std::process::exit(1),
        },
    };
    let picture = image::ImageReader::open(&file)?.decode()?.into_rgba8();
    favor_ui::prefer_software_renderer();
    let settings = favor_config::Settings::load(&favor_config::favor_root());
    let ui = EyedropperWindow::new()?;
    favor_ui::init_app("favor-eyedropper", &settings.locale.language);
    let theme = ui.global::<Theme>();
    theme.set_dark(settings.appearance.dark);
    theme.set_accent(favor_ui::accent_color(settings.appearance.accent));
    theme.set_animations(settings.appearance.animations);
    let (w, h) = picture.dimensions();
    ui.set_picture(Image::from_rgba8(SharedPixelBuffer::<Rgba8Pixel>::clone_from_slice(picture.as_raw(), w, h)));
    let found = Rc::new(Cell::new(None::<[u8; 3]>));
    let now = Rc::new(Cell::new([0u8; 3]));
    {
        let (ui_, now) = (ui.as_weak(), now.clone());
        ui.on_moved(move |x, y| {
            let (Some(ui), Some(p)) = (ui_.upgrade(), picture.get_pixel_checked(x.max(0) as u32, y.max(0) as u32)) else { return };
            let [r, g, b, _] = p.0;
            now.set([r, g, b]);
            ui.set_found(slint::Color::from_rgb_u8(r, g, b));
            ui.set_hex(format!("#{r:02X}{g:02X}{b:02X}").into());
            ui.set_rgb(format!("{r}, {g}, {b}").into());
        });
    }
    let (w, f) = (ui.as_weak(), found.clone());
    ui.on_picked(move || {
        f.set(Some(now.get()));
        if let Some(ui) = w.upgrade() {
            let _ = ui.hide();
        }
    });
    let w = ui.as_weak();
    ui.on_cancel(move || {
        if let Some(ui) = w.upgrade() {
            let _ = ui.hide();
        }
    });
    ui.window().set_fullscreen(true);
    let w = ui.as_weak();
    slint::Timer::single_shot(std::time::Duration::from_millis(60), move || {
        if let Some(ui) = w.upgrade() {
            ui.invoke_start();
        }
    });
    ui.run()?;
    match found.get() {
        Some([r, g, b]) => println!("#{r:02x}{g:02x}{b:02x}"),
        None => std::process::exit(1),
    }
    Ok(())
}
