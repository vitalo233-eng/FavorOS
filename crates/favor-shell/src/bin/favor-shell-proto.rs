//! Proof that a Slint layer renders on the GPU into a texture shared with the compositor:
//! `favor-shell-proto <out.png> [/dev/dri/renderD128]`.
//!
//! `favor-shell-proto --sheet [/dev/dri/renderD128] [out.png]` measures the program sheet of a
//! phone while it scrolls: the time of the processor and the whole time of a frame.
//!
//! `favor-shell-proto --shadows [/dev/dri/renderD128] [out.png]` compares shadows stretched from a
//! small texture with shadows of the full size, and measures a frame of a growing box with each.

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

fn main() -> Result<(), Box<dyn std::error::Error>> {
    let mut args = std::env::args().skip(1);
    let out = args.next().unwrap_or_else(|| "topbar.png".into());
    if out == "--sheet" {
        return sheet(&args.next().unwrap_or_else(|| "/dev/dri/renderD128".into()), args.next());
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
