//! The strip with the text: a layer surface over everything, full-screen video included, that
//! takes no clicks and no keys. It exists only while there is something to read.

use std::cell::RefCell;
use std::os::fd::{AsRawFd, FromRawFd, OwnedFd};
use std::rc::Rc;
use std::sync::atomic::Ordering;
use std::sync::mpsc::{channel, Receiver};
use std::sync::Arc;
use std::time::{Duration, Instant};

use favor_captions::prefs::{self, CaptionsConfig};
use favor_captions::service::{self, Line, Shared};
use favor_config::Settings;
use slint::platform::software_renderer::{MinimalSoftwareWindow, PremultipliedRgbaColor, RepaintBufferType};
use slint::platform::{Platform, WindowAdapter, WindowEvent};
use slint::ComponentHandle;
use smithay_client_toolkit::{
    compositor::{CompositorHandler, CompositorState, Region},
    delegate_compositor, delegate_layer, delegate_output, delegate_registry, delegate_shm,
    output::{OutputHandler, OutputState},
    registry::{ProvidesRegistryState, RegistryState},
    registry_handlers,
    shell::{
        wlr_layer::{Anchor, KeyboardInteractivity, Layer, LayerShell, LayerShellHandler, LayerSurface, LayerSurfaceConfigure},
        WaylandSurface,
    },
    shm::{slot::SlotPool, Shm, ShmHandler},
};
use wayland_client::{
    globals::registry_queue_init,
    protocol::{wl_output, wl_shm, wl_surface},
    Connection, QueueHandle,
};

use crate::{CaptionStrip, Theme};

/// Text stays this long after it was said.
const READ: Duration = Duration::from_secs(7);
/// Longer than the fading.
const FADE: Duration = Duration::from_millis(600);

struct Screen {
    window: Rc<MinimalSoftwareWindow>,
    start: Instant,
}

impl Platform for Screen {
    fn create_window_adapter(&self) -> Result<Rc<dyn WindowAdapter>, slint::PlatformError> {
        Ok(self.window.clone())
    }
    fn duration_since_start(&self) -> Duration {
        self.start.elapsed()
    }
}

struct Host {
    registry: RegistryState,
    outputs: OutputState,
    compositor: CompositorState,
    layers: LayerShell,
    shm: Shm,
    pool: SlotPool,
    window: Rc<MinimalSoftwareWindow>,
    layer: Option<LayerSurface>,
    size: (u32, u32),
    scale: i32,
    configured: bool,
    waiting: bool,
    pixels: Vec<PremultipliedRgbaColor>,
}

fn height(c: &CaptionsConfig) -> u32 {
    (f32::from(c.font_size) * 1.32 * f32::from(c.max_lines)).ceil() as u32 + 20
}

impl Host {
    fn map(&mut self, c: &CaptionsConfig, qh: &QueueHandle<Self>) {
        let top = c.position == "top";
        let fresh = self.layer.is_none();
        if fresh {
            let surface = self.compositor.create_surface(qh);
            // No input region: every click goes to what is below.
            if let Ok(r) = Region::new(&self.compositor) {
                surface.set_input_region(Some(r.wl_region()));
            }
            let layer = self.layers.create_layer_surface(qh, surface, Layer::Overlay, Some("favor-captions"), None);
            layer.set_keyboard_interactivity(KeyboardInteractivity::None);
            // Beside the dock, not under it.
            layer.set_exclusive_zone(0);
            self.configured = false;
            self.waiting = false;
            self.layer = Some(layer);
        }
        let Some(layer) = &self.layer else { return };
        layer.set_anchor(Anchor::LEFT | Anchor::RIGHT | if top { Anchor::TOP } else { Anchor::BOTTOM });
        // The panel at the top reserves no place.
        layer.set_margin(if top { 48 } else { 0 }, 40, 32, 40);
        layer.set_size(0, height(c));
        layer.commit();
        self.window.request_redraw();
    }

    fn unmap(&mut self) {
        self.layer = None;
        self.configured = false;
    }

    fn resize(&mut self) {
        let (w, h) = (self.size.0 * self.scale as u32, self.size.1 * self.scale as u32);
        self.window.dispatch_event(WindowEvent::ScaleFactorChanged { scale_factor: self.scale as f32 });
        self.window.set_size(slint::PhysicalSize::new(w, h));
        self.pixels = vec![PremultipliedRgbaColor::default(); (w * h) as usize];
        self.window.request_redraw();
    }

    fn draw(&mut self, qh: &QueueHandle<Self>) {
        let Some(layer) = self.layer.as_ref().filter(|_| self.configured && !self.waiting) else { return };
        let (w, h) = (self.size.0 * self.scale as u32, self.size.1 * self.scale as u32);
        if w == 0 || h == 0 || self.pixels.len() != (w * h) as usize {
            return;
        }
        let pixels = &mut self.pixels;
        if !self.window.draw_if_needed(|r| {
            r.render(pixels, w as usize);
        }) {
            return;
        }
        let Ok((buffer, canvas)) = self.pool.create_buffer(w as i32, h as i32, w as i32 * 4, wl_shm::Format::Argb8888) else { return };
        for (to, p) in canvas.chunks_exact_mut(4).zip(&self.pixels) {
            to.copy_from_slice(&[p.blue, p.green, p.red, p.alpha]);
        }
        let surface = layer.wl_surface();
        surface.set_buffer_scale(self.scale);
        surface.damage_buffer(0, 0, w as i32, h as i32);
        surface.frame(qh, surface.clone());
        if buffer.attach_to(surface).is_ok() {
            layer.commit();
            self.waiting = true;
        }
    }
}

impl CompositorHandler for Host {
    fn scale_factor_changed(&mut self, _: &Connection, _: &QueueHandle<Self>, _: &wl_surface::WlSurface, f: i32) {
        if f > 0 && f != self.scale {
            self.scale = f;
            self.resize();
        }
    }
    fn transform_changed(&mut self, _: &Connection, _: &QueueHandle<Self>, _: &wl_surface::WlSurface, _: wl_output::Transform) {}
    fn frame(&mut self, _: &Connection, qh: &QueueHandle<Self>, _: &wl_surface::WlSurface, _: u32) {
        self.waiting = false;
        self.draw(qh);
    }
    fn surface_enter(&mut self, _: &Connection, _: &QueueHandle<Self>, _: &wl_surface::WlSurface, _: &wl_output::WlOutput) {}
    fn surface_leave(&mut self, _: &Connection, _: &QueueHandle<Self>, _: &wl_surface::WlSurface, _: &wl_output::WlOutput) {}
}

impl OutputHandler for Host {
    fn output_state(&mut self) -> &mut OutputState {
        &mut self.outputs
    }
    fn new_output(&mut self, _: &Connection, _: &QueueHandle<Self>, _: wl_output::WlOutput) {}
    fn update_output(&mut self, _: &Connection, _: &QueueHandle<Self>, _: wl_output::WlOutput) {}
    fn output_destroyed(&mut self, _: &Connection, _: &QueueHandle<Self>, _: wl_output::WlOutput) {}
}

impl LayerShellHandler for Host {
    fn closed(&mut self, _: &Connection, _: &QueueHandle<Self>, _: &LayerSurface) {
        // Its screen went away; the next line makes a new one.
        self.unmap();
    }
    fn configure(&mut self, _: &Connection, qh: &QueueHandle<Self>, _: &LayerSurface, c: LayerSurfaceConfigure, _: u32) {
        let size = (if c.new_size.0 == 0 { 900 } else { c.new_size.0 }, if c.new_size.1 == 0 { 100 } else { c.new_size.1 });
        let first = !self.configured;
        self.configured = true;
        self.waiting = false;
        if first || size != self.size {
            self.size = size;
            self.resize();
        }
        self.draw(qh);
    }
}

impl ShmHandler for Host {
    fn shm_state(&mut self) -> &mut Shm {
        &mut self.shm
    }
}

impl ProvidesRegistryState for Host {
    fn registry(&mut self) -> &mut RegistryState {
        &mut self.registry
    }
    registry_handlers![OutputState];
}

delegate_compositor!(Host);
delegate_output!(Host);
delegate_shm!(Host);
delegate_layer!(Host);
delegate_registry!(Host);

/// The last pieces, as long as they are fresh; one after another they read as one text.
pub fn on_screen(recent: &[(Instant, String)], now: Instant) -> String {
    let fresh: Vec<&str> = recent.iter().filter(|(at, _)| now.duration_since(*at) < READ * 3).map(|(_, t)| t.as_str()).collect();
    fresh[fresh.len().saturating_sub(5)..].join(" ")
}

pub fn run() -> Result<(), Box<dyn std::error::Error>> {
    let dir = service::runtime_dir()?;
    let home = favor_config::user_home();
    let root = favor_config::favor_root();
    // SAFETY: eventfd returns a new descriptor or -1.
    let wake = unsafe { OwnedFd::from_raw_fd(checked(libc::eventfd(0, libc::EFD_CLOEXEC | libc::EFD_NONBLOCK))?) };
    let poke = {
        let fd = Arc::new(wake.try_clone()?);
        move || {
            let one = 1u64.to_ne_bytes();
            // SAFETY: eight bytes to an eventfd.
            unsafe { libc::write(fd.as_raw_fd(), one.as_ptr().cast(), 8) };
        }
    };

    // The screen first: without it there is nothing to show, and nobody should be listening.
    let conn = Connection::connect_to_env()?;
    let (globals, mut queue) = registry_queue_init::<Host>(&conn)?;
    let qh = queue.handle();
    let shm = Shm::bind(&globals, &qh)?;
    let window = MinimalSoftwareWindow::new(RepaintBufferType::ReusedBuffer);
    let mut host = Host {
        registry: RegistryState::new(&globals),
        outputs: OutputState::new(&globals, &qh),
        compositor: CompositorState::bind(&globals, &qh)?,
        layers: LayerShell::bind(&globals, &qh)?,
        pool: SlotPool::new(1920 * 200 * 4, &shm)?,
        shm,
        window: window.clone(),
        layer: None,
        size: (0, 0),
        scale: 1,
        configured: false,
        waiting: false,
        pixels: vec![],
    };
    slint::platform::set_platform(Box::new(Screen { window, start: Instant::now() })).map_err(|e| format!("{e}"))?;
    let ui = CaptionStrip::new()?;
    ui.global::<Theme>().set_animations(Settings::load(&root).appearance.animations);
    ui.show()?;

    let shared = Arc::new(Shared::default());
    service::listen(&dir, shared.clone(), poke.clone())?;
    let (tx, rx): (_, Receiver<Line>) = channel();
    let read = {
        let (home, root) = (home.clone(), root.clone());
        move || prefs::load(&home, &Settings::load(&root).captions)
    };
    let again = read.clone();
    service::run(shared.clone(), home, dir.clone(), read, move |l| {
        let _ = tx.send(l.clone());
        poke();
    });

    let recent: RefCell<Vec<(Instant, String)>> = Default::default();
    let mut said: Option<Instant> = None;
    while !shared.stop.load(Ordering::Relaxed) {
        queue.dispatch_pending(&mut host)?;
        let mut buf = [0u8; 8];
        // SAFETY: eight bytes from an eventfd that does not block.
        unsafe { libc::read(wake.as_raw_fd(), buf.as_mut_ptr().cast(), 8) };
        let mut new = false;
        for l in rx.try_iter() {
            recent.borrow_mut().push((Instant::now(), l.text));
            new = true;
        }
        if new {
            let c = again();
            let mut r = recent.borrow_mut();
            let extra = r.len().saturating_sub(8);
            r.drain(..extra);
            ui.set_letters(f32::from(c.font_size));
            ui.set_density(f32::from(c.opacity_pct) / 100.0);
            ui.set_lines(c.max_lines.into());
            ui.set_at_top(c.position == "top");
            ui.set_text(on_screen(&r, Instant::now()).into());
            ui.set_shown(true);
            host.map(&c, &qh);
            said = Some(Instant::now());
        }
        let quiet = said.map(|s| s.elapsed());
        match quiet {
            Some(q) if q > READ + FADE => {
                host.unmap();
                recent.borrow_mut().clear();
                said = None;
            }
            Some(q) if q > READ => ui.set_shown(false),
            _ => {}
        }
        slint::platform::update_timers_and_animations();
        host.draw(&qh);
        conn.flush()?;

        let timeout = if host.window.has_active_animations() {
            16
        } else {
            match said.map(|s| s.elapsed()) {
                None => -1,
                Some(q) if q <= READ => (READ - q).as_millis() as i32 + 5,
                Some(q) => (READ + FADE).saturating_sub(q).as_millis() as i32 + 5,
            }
        };
        let Some(guard) = queue.prepare_read() else { continue };
        let mut fds = [
            libc::pollfd { fd: guard.connection_fd().as_raw_fd(), events: libc::POLLIN, revents: 0 },
            libc::pollfd { fd: wake.as_raw_fd(), events: libc::POLLIN, revents: 0 },
        ];
        // SAFETY: two valid descriptors.
        let n = unsafe { libc::poll(fds.as_mut_ptr(), 2, timeout) };
        if n > 0 && fds[0].revents & libc::POLLIN != 0 {
            guard.read()?;
        } else {
            drop(guard);
        }
        // The session ended.
        if fds[0].revents & (libc::POLLHUP | libc::POLLERR) != 0 {
            break;
        }
    }
    shared.stop.store(true, Ordering::Relaxed);
    let _ = std::fs::remove_file(dir.join("socket"));
    Ok(())
}

fn checked(fd: i32) -> std::io::Result<i32> {
    if fd < 0 {
        Err(std::io::Error::last_os_error())
    } else {
        Ok(fd)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn old_words_leave_the_screen() {
        let now = Instant::now() + READ * 10;
        let r: Vec<_> = [40, 12, 5, 1].iter().map(|s| (now - Duration::from_secs(*s), format!("s{s}"))).collect();
        assert_eq!(on_screen(&r, now), "s12 s5 s1");
        assert_eq!(on_screen(&[], now), "");
    }
}
