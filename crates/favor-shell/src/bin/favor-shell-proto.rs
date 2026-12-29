//! Proof that a Slint layer renders on the GPU into a texture shared with the compositor:
//! `favor-shell-proto <out.png> [/dev/dri/renderD128]`.
//!
//! `favor-shell-proto --sheet [/dev/dri/renderD128] [out.png]` measures the program sheet of a
//! phone while it scrolls: the time of the processor and the whole time of a frame.
//!
//! `favor-shell-proto --shadows [/dev/dri/renderD128] [out.png]` compares shadows stretched from a
//! small texture with shadows of the full size, and measures a frame of a growing box with each.
//!
//! `favor-shell-proto --text [/dev/dri/renderD128] [out.png]` draws text under a finger.
//! `favor-shell-proto --ends [/dev/dri/renderD128] [out.png]` pulls a list past its ends.
//!
//! `favor-shell-proto --media [/dev/dri/renderD128] [out.png]` draws the shade with a song that
//! plays, that stands and that is being moved, and measures a frame of it.

use slint::platform::femtovg_renderer::FemtoVGRenderer;
use slint::platform::{Platform, WindowAdapter};
use slint::{ComponentHandle, PhysicalSize};
use smithay::backend::allocator::gbm::GbmDevice;
use smithay::backend::drm::DrmDeviceFd;
use smithay::backend::egl::{EGLContext, EGLDisplay};
use smithay::utils::DeviceFd;
use std::cell::{Cell, RefCell};
use std::os::fd::OwnedFd;
use std::rc::{Rc, Weak};
use favor_shell::gl_layer::GlLayer;

use favor_shell::ui::TopBar;

struct LayerWindow {
    window: slint::Window,
    renderer: FemtoVGRenderer,
    size: Cell<PhysicalSize>,
}

impl WindowAdapter for LayerWindow {
    fn window(&self) -> &slint::Window {
        &self.window
    }
    fn size(&self) -> PhysicalSize {
        self.size.get()
    }
    fn renderer(&self) -> &dyn slint::platform::Renderer {
        &self.renderer
    }
}

struct ShellPlatform {
    next: RefCell<Option<Rc<LayerWindow>>>,
}

impl Platform for ShellPlatform {
    fn create_window_adapter(&self) -> Result<Rc<dyn WindowAdapter>, slint::PlatformError> {
        let w = self.next.borrow_mut().take().ok_or("no prepared layer")?;
        Ok(w)
    }
}

slint::slint! {
    // A gradient of one colour looks like a plain box, but its shadow is not made compact.
    export component Shadows inherits Window {
        in property <bool> whole;
        in property <length> grown;
        background: #d0d4dc;
        for b[i] in [
            { x: 60px, y: 50px, w: 520px, h: 70px, r: 22px, blur: 24px, dy: 6px, border: 0px, c: #000000a0 },
            { x: 60.3px, y: 190.7px, w: 333.4px, h: 260.2px, r: 30px, blur: 18px, dy: 0px, border: 1px, c: #102040ff },
            { x: 470px, y: 200px, w: 90px, h: 250px, r: 45px, blur: 30px, dy: 10px, border: 0px, c: #000000c0 },
            { x: 60px, y: 530px, w: 40px, h: 40px, r: 8px, blur: 12px, dy: 2px, border: 0px, c: #000000ff },
            { x: 160px, y: 530px, w: 400px, h: 3px, r: 0px, blur: 9px, dy: 2px, border: 0px, c: #000000ff },
        ]: Rectangle {
            x: b.x;
            y: b.y;
            width: b.w + (i == 0 ? root.grown : 0px);
            height: b.h;
            border-radius: b.r;
            border-width: b.border;
            border-color: #ffffff;
            background: root.whole ? @linear-gradient(0deg, #f0f0f0 0%, #f0f0f0 100%) : #f0f0f0;
            drop-shadow-blur: b.blur;
            drop-shadow-offset-y: b.dy;
            drop-shadow-color: b.c;
        }
    }
}

fn shadows(node: &str, out: Option<String>) -> Result<(), Box<dyn std::error::Error>> {
    let file = std::fs::OpenOptions::new().read(true).write(true).open(node)?;
    let gbm = GbmDevice::new(DrmDeviceFd::new(DeviceFd::from(OwnedFd::from(file))))?;
    // SAFETY: gbm outlives the display (both live until the end of the function).
    let display = unsafe { EGLDisplay::new(gbm.clone())? };
    let base = EGLContext::new(&display)?;
    let (w, h) = (900u32, 640u32);
    let layer = GlLayer::new(&display, &base, w, h)?;
    let renderer = FemtoVGRenderer::new(layer.slint_interface())?;
    let adapter = Rc::new_cyclic(|weak: &Weak<LayerWindow>| LayerWindow {
        window: slint::Window::new(weak.clone() as Weak<dyn WindowAdapter>),
        renderer,
        size: Cell::new(PhysicalSize::new(w, h)),
    });
    slint::platform::set_platform(Box::new(ShellPlatform { next: RefCell::new(Some(adapter.clone())) }))
        .map_err(|e| format!("{e}"))?;
    let ui = Shadows::new()?;
    ui.show()?;
    adapter.window.dispatch_event(slint::platform::WindowEvent::Resized { size: slint::LogicalSize::new(w as f32, h as f32) });
    let mut pictures = Vec::new();
    for whole in [true, false] {
        ui.set_whole(whole);
        ui.set_grown(0.0);
        layer.render(&adapter.renderer)?;
        layer.finish();
        const FRAMES: usize = 120;
        let (mut own, mut worst) = (0.0f64, 0.0f64);
        for i in 0..FRAMES {
            ui.set_grown(i as f32 * 1.7);
            let t = std::time::Instant::now();
            layer.render(&adapter.renderer)?;
            let ms = t.elapsed().as_secs_f64() * 1000.0;
            layer.finish();
            own += ms;
            worst = worst.max(ms);
        }
        println!("{}: {:.2} ms a frame, longest {worst:.2} ms", if whole { "full" } else { "compact" }, own / FRAMES as f64);
        pictures.push(layer.read_rgba()?);
    }
    let differs = |least: u8| pictures[0].iter().zip(&pictures[1]).filter(|(a, b)| a.abs_diff(**b) >= least).count();
    let most = pictures[0].iter().zip(&pictures[1]).map(|(a, b)| a.abs_diff(*b)).max().unwrap_or(0);
    println!("largest difference {most} of 255; bytes that differ by 3 or more: {} of {}", differs(3), pictures[0].len());
    if let Some(out) = out {
        let both = pictures.concat();
        image::RgbaImage::from_raw(w, h * 2, both).ok_or("buffer")?.save(&out)?;
        println!("{out}");
    }
    Ok(())
}

slint::slint! {
    export component Field inherits Window {
        background: #202127;
        TextInput {
            x: 24px;
            y: 130px;
            width: 352px;
            height: 40px;
            text: "Pack my box with five dozen";
            font-size: 18px;
            color: #e4e2e9;
            selection-background-color: #3b82f6;
            vertical-alignment: center;
            single-line: true;
        }
    }

    export component Ends inherits Window {
        in-out property <length> at <=> fl.content-y;
        background: #101828;
        fl := Flickable {
            x: 20px;
            y: 20px;
            width: 360px;
            height: 560px;
            content-width: 360px;
            content-height: 20 * 60px;
            mouse-drag-pan-enabled: true;
            for i in 20: Rectangle {
                y: i * 60px;
                height: 58px;
                border-radius: 12px;
                background: Math.mod(i, 2) == 0 ? #2060d0 : #0f766a;
                Text { x: 16px; text: "Row " + i; color: white; font-size: 18px; }
            }
        }
    }
}

/// An icon carried over the desktop with a finger: the pages are smaller, the icon is not.
fn carry(node: &str, out: Option<String>) -> Result<(), Box<dyn std::error::Error>> {
    use favor_shell::desktop::{desktop_dir, DesktopLayer};
    let file = std::fs::OpenOptions::new().read(true).write(true).open(node)?;
    let gbm = GbmDevice::new(DrmDeviceFd::new(DeviceFd::from(OwnedFd::from(file))))?;
    // SAFETY: gbm outlives the display (both live until the end of the function).
    let display = unsafe { EGLDisplay::new(gbm.clone())? };
    let base = EGLContext::new(&display)?;
    let root = std::env::temp_dir().join(format!("favor-carry-{}", std::process::id()));
    let mut settings = favor_config::Settings::default();
    settings.session.user_name = "Anna".into();
    settings.desktop.tablet_mode = true;
    settings.appearance.dark = true;
    let desk = desktop_dir(&root, &settings.session.user_name);
    std::fs::create_dir_all(&desk)?;
    for name in ["a.txt", "b.pdf", "c.zip", "d.mp3", "e.png", "f.txt"] {
        std::fs::write(desk.join(name), "")?;
    }
    let mut layer = DesktopLayer::new_gl(&display, &base, 430, 930, 2.0, &root, &settings)?;
    layer.apply_settings(&settings, &root);
    layer.set_dock_insets((96.0, 0.0, 0.0));
    layer.refresh_icons();
    let at = |l: &DesktopLayer, i: usize| l.placed().get(i).map(|p| (p.x + 40.0, p.y + 30.0)).unwrap_or_default();
    let (from, to) = (at(&layer, 0), (330.0, 560.0));
    let mut pictures = Vec::new();
    let gl = layer.gl_layer().ok_or("no GPU layer")?.clone();
    let mut frame = |l: &mut DesktopLayer, ms: u64, keep: bool| -> Result<(), Box<dyn std::error::Error>> {
        for _ in 0..ms / 10 {
            std::thread::sleep(std::time::Duration::from_millis(10));
            slint::platform::update_timers_and_animations();
            l.tick_animations(std::time::Instant::now());
        }
        l.render_gl_if_needed()?;
        gl.finish();
        if keep {
            pictures.push(gl.read_rgba()?);
        }
        Ok(())
    };
    frame(&mut layer, 400, false)?;
    layer.on_pointer_motion(from.0, from.1);
    layer.on_pointer_button(0x110, true, false);
    layer.on_pointer_motion(from.0 + 20.0, from.1);
    layer.on_pointer_motion(to.0, to.1);
    frame(&mut layer, 500, true)?;
    layer.on_pointer_button(0x110, false, false);
    frame(&mut layer, 80, true)?;
    frame(&mut layer, 700, true)?;
    println!("the finger is at {to:?}, the icon lies at {:?}", at(&layer, 0));
    std::fs::remove_dir_all(&root)?;
    if let Some(out) = out {
        let (w, h) = gl.size();
        let mut all = image::RgbaImage::from_pixel(w * 3, h, image::Rgba([20, 30, 60, 255]));
        for (i, p) in pictures.into_iter().enumerate() {
            let one = image::RgbaImage::from_raw(w, h, p).ok_or("buffer")?;
            // The colours are multiplied by the opacity already.
            for (x, y, c) in one.enumerate_pixels() {
                let under = all.get_pixel_mut(x + w * i as u32, y);
                for n in 0..3 {
                    under[n] = c[n].saturating_add((u16::from(under[n]) * u16::from(255 - c[3]) / 255) as u8);
                }
            }
        }
        all.save(&out)?;
    }
    Ok(())
}

/// A list pulled past its ends, drawn by the GPU: side by side at rest and pulled down and up. What
/// was redrawn in part on the way must be the same as drawn anew.
fn ends(node: &str, out: Option<String>) -> Result<(), Box<dyn std::error::Error>> {
    let file = std::fs::OpenOptions::new().read(true).write(true).open(node)?;
    let gbm = GbmDevice::new(DrmDeviceFd::new(DeviceFd::from(OwnedFd::from(file))))?;
    // SAFETY: gbm outlives the display (both live until the end of the function).
    let display = unsafe { EGLDisplay::new(gbm.clone())? };
    let base = EGLContext::new(&display)?;
    let (w, h) = (400u32, 600u32);
    let layer = GlLayer::new(&display, &base, w, h)?;
    let renderer = FemtoVGRenderer::new(layer.slint_interface())?;
    let adapter = Rc::new_cyclic(|weak: &Weak<LayerWindow>| LayerWindow {
        window: slint::Window::new(weak.clone() as Weak<dyn WindowAdapter>),
        renderer,
        size: Cell::new(PhysicalSize::new(w, h)),
    });
    slint::platform::set_platform(Box::new(ShellPlatform { next: RefCell::new(Some(adapter.clone())) }))
        .map_err(|e| format!("{e}"))?;
    let ui = Ends::new()?;
    ui.show()?;
    adapter.window.dispatch_event(slint::platform::WindowEvent::Resized { size: slint::LogicalSize::new(w as f32, h as f32) });
    let mut picture = || -> Result<Vec<u8>, Box<dyn std::error::Error>> {
        layer.render(&adapter.renderer)?;
        layer.finish();
        Ok(layer.read_rgba()?)
    };
    let wait = |ms: u64| {
        for _ in 0..ms / 10 {
            std::thread::sleep(std::time::Duration::from_millis(10));
            slint::platform::update_timers_and_animations();
        }
    };
    // The finger goes from the middle by `by` and stays there.
    let window = &adapter.window;
    let pull = |by: f32| {
        let at = |y: f32| slint::LogicalPosition::new(200.0, y);
        let button = slint::platform::PointerEventButton::Left;
        window.dispatch_event(slint::platform::WindowEvent::PointerPressed { position: at(300.0), button });
        for i in 1..=10 {
            wait(10);
            window.dispatch_event(slint::platform::WindowEvent::PointerMoved { position: at(300.0 + by * i as f32 / 10.0) });
        }
        move || window.dispatch_event(slint::platform::WindowEvent::PointerReleased { position: at(300.0 + by), button })
    };
    let rest = picture()?;
    let release = pull(250.0);
    let down = picture()?;
    println!("pulled down the list is at {}", ui.get_at());
    release();
    // The spring comes back drawn in part, frame by frame.
    for _ in 0..60 {
        wait(10);
        picture()?;
    }
    let back = picture()?;
    ui.set_at(560.0 - 1200.0);
    picture()?;
    let release = pull(-250.0);
    let up = picture()?;
    println!("pulled up it is at {}", ui.get_at());
    release();
    println!("back at rest the same: {}", back == rest);
    // The first row starts where it did and is longer; the last ends where the list does.
    let lit = |p: &[u8], y: u32| p[((y * w + 200) * 4 + 2) as usize] > 0x60;
    let first = |p: &[u8]| (0..h).find(|&y| lit(p, y));
    let last = |p: &[u8]| (0..h).rev().find(|&y| lit(p, y));
    println!("first row at {:?}, pulled down {:?}; last row ends at {:?} pulled up", first(&rest), first(&down), last(&up));
    if let Some(out) = out {
        let mut both = image::RgbaImage::new(w * 3, h);
        for (i, p) in [rest, down, up].into_iter().enumerate() {
            let one = image::RgbaImage::from_raw(w, h, p).ok_or("buffer")?;
            image::imageops::replace(&mut both, &one, i as i64 * w as i64, 0);
        }
        both.save(&out)?;
        println!("{out}");
    }
    Ok(())
}

fn sheet(node: &str, out: Option<String>) -> Result<(), Box<dyn std::error::Error>> {
    use favor_shell::overview::OverviewLayer;
    let file = std::fs::OpenOptions::new().read(true).write(true).open(node)?;
    let gbm = GbmDevice::new(DrmDeviceFd::new(DeviceFd::from(OwnedFd::from(file))))?;
    // SAFETY: gbm outlives the display (both live until the end of the function).
    let display = unsafe { EGLDisplay::new(gbm.clone())? };
    let base = EGLContext::new(&display)?;
    let mut settings = favor_config::Settings::load(std::path::Path::new("/var/lib/favoros"));
    settings.desktop.tablet_mode = true;
    settings.appearance.dark = true;
    let mut ov = OverviewLayer::new_gl(&display, &base, 540, 1200, 2.0, std::path::Path::new("/var/lib/favoros"), &settings)?;
    ov.apply_settings(&settings);
    ov.set_sheet(true);
    ov.prepare_open(1);
    ov.set_progress(1.0);
    ov.set_apps_progress(1.0);
    let end = ov.grid_scroll_end();
    let gl = ov.gl_layer().ok_or("no GPU layer")?.clone();
    const FRAMES: usize = 60;
    let pace = std::env::var("PACE_MS").ok().and_then(|v| v.parse().ok()).map(std::time::Duration::from_millis);
    let (mut cpu, mut all) = (f64::MAX, f64::MAX);
    for _ in 0..8 {
        let (mut drawing, start) = (0.0, std::time::Instant::now());
        for i in 0..FRAMES {
            let t = i as f32 / FRAMES as f32;
            slint::platform::update_timers_and_animations();
            ov.set_grid_scroll(end.max(1.0) * (1.0 - (2.0 * t - 1.0).abs()));
            ov.force_redraw();
            let own = std::time::Instant::now();
            ov.render_gl_if_needed()?;
            drawing += own.elapsed().as_secs_f64();
            gl.finish();
            // As on a screen: the GPU rests between the frames.
            if let Some(pace) = pace {
                std::thread::sleep(pace.saturating_sub(own.elapsed()));
            }
        }
        cpu = cpu.min(drawing * 1000.0 / FRAMES as f64);
        all = all.min(start.elapsed().as_secs_f64() * 1000.0 / FRAMES as f64);
    }
    println!("sheet of {} programs, {} px to scroll: processor {cpu:.2} ms, frame {all:.2} ms", ov.filtered_apps().len(), end);
    if let Some(out) = out {
        let (w, h) = gl.size();
        image::RgbaImage::from_raw(w, h, gl.read_rgba()?).ok_or("buffer")?.save(&out)?;
        println!("{out}");
    }
    Ok(())
}

/// The shade with the card of the player, drawn by the GPU: only there the wave is seen.
fn media(node: &str, out: Option<String>) -> Result<(), Box<dyn std::error::Error>> {
    use favor_shell::control::CalendarLayer;
    let file = std::fs::OpenOptions::new().read(true).write(true).open(node)?;
    let gbm = GbmDevice::new(DrmDeviceFd::new(DeviceFd::from(OwnedFd::from(file))))?;
    // SAFETY: gbm outlives the display (both live until the end of the function).
    let display = unsafe { EGLDisplay::new(gbm.clone())? };
    let base = EGLContext::new(&display)?;
    let mut settings = favor_config::Settings::default();
    settings.desktop.tablet_mode = true;
    let mut cal = CalendarLayer::new_gl(&display, &base, 411, 915, 2.0, std::path::Path::new("/"), &settings)?;
    let mut song = favor_shell::tray::Player::sample();
    cal.set_player(Some(&song));
    cal.open();
    let mut pictures = Vec::new();
    for what in ["plays", "stands", "moves"] {
        if what != "plays" {
            song.playing = what == "moves";
            song.position = song.position_now();
            cal.set_player(Some(&song));
        }
        if what == "moves" {
            let (p, w) = (cal.panel_rect(), cal.window_rect());
            let (x, y) = (p.x - w.x, p.y - w.y);
            cal.on_pointer_motion(x + 120.0, y + 192.0);
            cal.on_pointer_button(0x110, true);
            cal.on_pointer_motion(x + 230.0, y + 192.0);
        }
        let (mut frames, mut took) = (0u32, std::time::Duration::ZERO);
        for _ in 0..90 {
            std::thread::sleep(std::time::Duration::from_millis(11));
            slint::platform::update_timers_and_animations();
            let t = std::time::Instant::now();
            if cal.render_gl_if_needed()?.is_some() {
                frames += 1;
                took += t.elapsed();
            }
            cal.sync_content_size();
        }
        println!("{what}: {frames} frames in a second, {:?} each", took / frames.max(1));
        let layer = cal.gl_layer().ok_or("no layer")?;
        let (w, h) = layer.size();
        pictures.push(image::RgbaImage::from_raw(w, h, layer.read_rgba()?).ok_or("buffer")?);
    }
    if let Some(out) = out {
        let (w, h) = pictures[0].dimensions();
        let mut all = image::RgbaImage::new(w * 3, h);
        for (i, p) in pictures.iter().enumerate() {
            image::imageops::replace(&mut all, p, i as i64 * w as i64, 0);
        }
        all.save(&out)?;
        println!("{out}");
    }
    Ok(())
}

/// Text under a finger, drawn by the GPU: the handle of the cursor, a selected word with its toolbar,
/// and the lens over a handle that is dragged.
fn text(node: &str, out: Option<String>) -> Result<(), Box<dyn std::error::Error>> {
    use i_slint_core::input::TouchPhase;
    use i_slint_core::platform::InternalEvent;
    let file = std::fs::OpenOptions::new().read(true).write(true).open(node)?;
    let gbm = GbmDevice::new(DrmDeviceFd::new(DeviceFd::from(OwnedFd::from(file))))?;
    // SAFETY: gbm outlives the display (both live until the end of the function).
    let display = unsafe { EGLDisplay::new(gbm.clone())? };
    let base = EGLContext::new(&display)?;
    let (w, h) = (400u32, 300u32);
    let layer = GlLayer::new(&display, &base, w, h)?;
    let renderer = FemtoVGRenderer::new(layer.slint_interface())?;
    let adapter = Rc::new_cyclic(|weak: &Weak<LayerWindow>| LayerWindow {
        window: slint::Window::new(weak.clone() as Weak<dyn WindowAdapter>),
        renderer,
        size: Cell::new(PhysicalSize::new(w, h)),
    });
    slint::platform::set_platform(Box::new(ShellPlatform { next: RefCell::new(Some(adapter.clone())) }))
        .map_err(|e| format!("{e}"))?;
    let ui = Field::new()?;
    ui.show()?;
    let window = &adapter.window;
    window.dispatch_event(slint::platform::WindowEvent::Resized { size: slint::LogicalSize::new(w as f32, h as f32) });
    window.dispatch_event(slint::platform::WindowEvent::WindowActiveChanged(true));
    let picture = || -> Result<Vec<u8>, Box<dyn std::error::Error>> {
        layer.render(&adapter.renderer)?;
        layer.finish();
        Ok(layer.read_rgba()?)
    };
    let wait = |ms: u64| -> Result<Vec<u8>, Box<dyn std::error::Error>> {
        for _ in 0..ms / 10 {
            std::thread::sleep(std::time::Duration::from_millis(10));
            slint::platform::update_timers_and_animations();
            picture()?;
        }
        picture()
    };
    let touch = |x: f32, y: f32, phase| {
        let position = i_slint_core::lengths::LogicalPoint::new(x, y);
        window.dispatch_event(slint::platform::WindowEvent::internal(InternalEvent::Touch { id: 1, position, phase, event_time: None, history: Default::default() }));
    };
    wait(20)?;
    touch(150.0, 150.0, TouchPhase::Started);
    touch(150.0, 150.0, TouchPhase::Ended);
    let cursor = wait(400)?;
    touch(170.0, 150.0, TouchPhase::Started);
    wait(400)?;
    i_slint_core::window::WindowInner::from_pub(window).text_hold();
    touch(170.0, 150.0, TouchPhase::Ended);
    let word = wait(400)?;
    // The right end of the word is somewhere here; what is under it is found by its colour.
    let blue = |x: u32| word[((178 * w + x) * 4 + 2) as usize] > 0xb0 && word[((178 * w + x) * 4) as usize] < 0x60;
    let right = (0..w).rev().find(|x| blue(*x)).ok_or("no handle at the end")? as f32 - 8.0;
    touch(right, 180.0, TouchPhase::Started);
    for i in 1..=10 {
        touch(right + 4.0 * i as f32, 180.0, TouchPhase::Moved);
        wait(10)?;
    }
    let lens = wait(300)?;
    touch(right + 40.0, 180.0, TouchPhase::Ended);
    if let Some(out) = out {
        let mut all = image::RgbaImage::new(w * 3, h);
        for (i, p) in [cursor, word, lens].into_iter().enumerate() {
            let one = image::RgbaImage::from_raw(w, h, p).ok_or("buffer")?;
            image::imageops::replace(&mut all, &one, i as i64 * w as i64, 0);
        }
        all.save(&out)?;
        println!("{out}");
    }
    Ok(())
}

fn main() -> Result<(), Box<dyn std::error::Error>> {
    let mut args = std::env::args().skip(1);
    let out = args.next().unwrap_or_else(|| "topbar.png".into());
    if out == "--sheet" {
        return sheet(&args.next().unwrap_or_else(|| "/dev/dri/renderD128".into()), args.next());
    }
    if out == "--carry" {
        return carry(&args.next().unwrap_or_else(|| "/dev/dri/renderD128".into()), args.next());
    }
    if out == "--text" {
        return text(&args.next().unwrap_or_else(|| "/dev/dri/renderD128".into()), args.next());
    }
    if out == "--ends" {
        return ends(&args.next().unwrap_or_else(|| "/dev/dri/renderD128".into()), args.next());
    }
    if out == "--media" {
        return media(&args.next().unwrap_or_else(|| "/dev/dri/renderD128".into()), args.next());
    }
    if out == "--shadows" {
        return shadows(&args.next().unwrap_or_else(|| "/dev/dri/renderD128".into()), args.next());
    }
    let node = args.next().unwrap_or_else(|| "/dev/dri/renderD128".into());
    let file = std::fs::OpenOptions::new().read(true).write(true).open(&node)?;
    let gbm = GbmDevice::new(DrmDeviceFd::new(DeviceFd::from(OwnedFd::from(file))))?;
    // SAFETY: gbm outlives the display (both live until the end of main).
    let display = unsafe { EGLDisplay::new(gbm.clone())? };
    let base = EGLContext::new(&display)?; // stands in for the compositor's GLES context

    let (w, h) = (1920u32, 34u32);
    let layer = GlLayer::new(&display, &base, w, h)?;
    let renderer = FemtoVGRenderer::new(layer.slint_interface())?;
    let adapter = Rc::new_cyclic(|weak: &Weak<LayerWindow>| LayerWindow {
        window: slint::Window::new(weak.clone() as Weak<dyn WindowAdapter>),
        renderer,
        size: Cell::new(PhysicalSize::new(w, h)),
    });
    slint::platform::set_platform(Box::new(ShellPlatform { next: RefCell::new(Some(adapter.clone())) }))
        .map_err(|e| format!("{e}"))?;

    let bar = TopBar::new()?;
    bar.show()?;
    adapter.window.dispatch_event(slint::platform::WindowEvent::Resized { size: slint::LogicalSize::new(w as f32, h as f32) });
    slint::platform::update_timers_and_animations();
    let t = std::time::Instant::now();
    layer.render(&adapter.renderer)?;
    let first = t.elapsed();
    let t = std::time::Instant::now();
    layer.render(&adapter.renderer)?;
    println!("render: first {:?}, second {:?}", first, t.elapsed());
    let px = layer.read_rgba()?;
    image::RgbaImage::from_raw(w, h, px).ok_or("buffer")?.save(&out)?;
    println!("{out}");
    Ok(())
}
