//! Proof that a Slint layer renders on the GPU into a texture shared with the compositor:
//! `favor-shell-proto <out.png> [/dev/dri/renderD128]`.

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

fn main() -> Result<(), Box<dyn std::error::Error>> {
    let mut args = std::env::args().skip(1);
    let out = args.next().unwrap_or_else(|| "topbar.png".into());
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
