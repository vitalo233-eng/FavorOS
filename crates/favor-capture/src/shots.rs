//! `--screenshots DIR`: the window drawn without a desktop, with a made-up screenshot.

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

fn sample() -> image::RgbaImage {
    let blank = image::RgbaImage::from_fn(1600, 900, |x, y| image::Rgba([40 + (x / 16) as u8, 60 + (y / 12) as u8, 150 + (x / 40) as u8, 255]));
    let mut c = Canvas::new(&blank).expect("size");
    let mut paper = |rect: draw::Area, color: [u8; 3]| {
        let mid = rect.1 + rect.3 / 2.0;
        c.apply(&Op::Pen { points: vec![(rect.0, mid), (rect.0 + rect.2, mid)], style: Style { color, width: rect.3 } });
    };
    paper((420.0, 120.0, 760.0, 640.0), [250, 250, 252]);
    paper((360.0, 330.0, 880.0, 60.0), [232, 236, 244]);
    for (y, t, w) in [(170.0, "Настройки счёта", 7.0), (340.0, "Логин: anna", 4.6), (440.0, "Пароль: qwerty-12345", 4.6), (560.0, "Продолжить", 5.0)] {
        c.apply(&Op::Text { at: (400.0, y), text: t.into(), style: Style { color: [30, 34, 44], width: w } });
    }
    c.picture()
}

/// Windows of this thread are drawn into memory.
pub fn without_a_desktop() -> Result<Rc<MinimalSoftwareWindow>, Box<dyn std::error::Error>> {
    let window = MinimalSoftwareWindow::new(RepaintBufferType::NewBuffer);
    slint::platform::set_platform(Box::new(Offscreen(window.clone()))).map_err(|e| format!("{e:?}"))?;
    Ok(window)
}

pub fn render(dir: &str) -> Result<(), Box<dyn std::error::Error>> {
    std::fs::create_dir_all(dir)?;
    let window = without_a_desktop()?;
    long_ones(&window, dir)?;
    let ui = CaptureWindow::new()?;
    favor_ui::apply_language("ru");
    ui.set_tones(tones());
    ui.show()?;
    let out = |n: String| PathBuf::from(dir).join(n);
    let mut c = Canvas::new(&sample()).ok_or("size")?;
    let s = Style { color: TONES[0], width: 7.0 };
    c.apply(&Op::Hide { rect: (560.0, 440.0, 420.0, 50.0), seed: 11 });
    c.apply(&Op::Arrow { from: (1050.0, 720.0), to: (720.0, 595.0), style: s });
    c.apply(&Op::Frame { rect: (375.0, 545.0, 330.0, 70.0), style: s });
    c.apply(&Op::Marker { points: vec![(400.0, 370.0), (560.0, 368.0), (790.0, 372.0)], style: Style { color: TONES[2], width: 9.0 } });
    c.apply(&Op::Pen { points: (0..60).map(|i| (1000.0 + i as f32 * 3.0, 220.0 + (i as f32 / 5.0).sin() * 24.0)).collect(), style: Style { color: TONES[4], width: 7.0 } });
    c.apply(&Op::Text { at: (1060.0, 690.0), text: "Нажмите сюда".into(), style: s });
    for dark in [true, false] {
        let t = ui.global::<Theme>();
        t.set_dark(dark);
        let tone = if dark { "dark" } else { "light" };
        ui.set_loaded(false);
        ui.set_file_name("".into());
        save(&window, 1040, 720, out(format!("capture-empty-{tone}.png")))?;
        ui.set_loaded(true);
        ui.set_file_name("Снимок экрана 2026-12-23 14.05.png".into());
        ui.set_pic_w(1600);
        ui.set_pic_h(900);
        ui.set_picture(slint::Image::from_rgba8_premultiplied(work::pixels(&c)));
        widths(&ui);
        ui.set_can_undo(true);
        ui.set_can_replace(true);
        ui.set_can_share(true);
        ui.set_tool(Tool::Arrow);
        save(&window, 1040, 720, out(format!("capture-arrow-{tone}.png")))?;
        ui.set_tool(Tool::Crop);
        ui.set_x0(330.0);
        ui.set_y0(90.0);
        ui.set_x1(1300.0);
        ui.set_y1(790.0);
        ui.set_cropping(true);
        save(&window, 1040, 720, out(format!("capture-crop-{tone}.png")))?;
        ui.invoke_forget_shape();
        ui.set_asking_replace(true);
        save(&window, 1040, 720, out(format!("capture-ask-{tone}.png")))?;
        ui.set_asking_replace(false);
        t.set_touch(true);
        t.set_finger(1.0);
        ui.set_tool(Tool::Hide);
        say(&ui, Ok(saved_as(Path::new("/home/user/Изображения/Снимок экрана — с пометками.png"))));
        save(&window, 420, 780, out(format!("capture-narrow-{tone}.png")))?;
        say(&ui, Ok(String::new()));
        ui.set_tool(Tool::Text);
        ui.set_x0(420.0);
        ui.set_y0(640.0);
        ui.set_words("Это видно всем".into());
        ui.set_writing(true);
        save(&window, 1200, 760, out(format!("capture-touch-{tone}.png")))?;
        ui.invoke_forget_shape();
        t.set_touch(false);
        t.set_finger(0.0);
    }
    Ok(())
}

/// The cropping of a long screenshot, on a phone and on a tablet.
fn long_ones(window: &Rc<MinimalSoftwareWindow>, dir: &str) -> Result<(), Box<dyn std::error::Error>> {
    let page = sample();
    let img = image::RgbaImage::from_fn(1080, 5200, |x, y| *page.get_pixel(260 + x.min(1079), y % 900));
    let ui = LongWindow::new()?;
    favor_ui::apply_language("ru");
    long::wire(&ui, std::sync::Arc::new(img), None);
    let t = ui.global::<Theme>();
    t.set_touch(true);
    t.set_finger(1.0);
    ui.set_top(0.2);
    ui.set_bottom(0.62);
    ui.show()?;
    ui.set_loaded(true);
    for (name, w, h) in [("phone", 432, 960), ("tablet", 1280, 800)] {
        save(window, w, h, PathBuf::from(dir).join(format!("long-{name}.png")))?;
    }
    // The lower line under a finger.
    window.set_size(slint::PhysicalSize::new(432, 960));
    let position = slint::LogicalPosition::new(150.0, 52.0 + 8.0 + 0.62 * (960.0 - 52.0 - 50.0));
    window.dispatch_event(slint::platform::WindowEvent::PointerPressed { position, button: slint::platform::PointerEventButton::Left });
    window.dispatch_event(slint::platform::WindowEvent::PointerMoved { position: slint::LogicalPosition::new(150.0, position.y - 40.0) });
    save(window, 432, 960, PathBuf::from(dir).join("long-lens.png"))?;
    ui.hide()?;
    Ok(())
}
