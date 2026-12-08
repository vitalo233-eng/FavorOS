//! FavorOS on-screen keyboard.
//!
//! A wlr-layer-shell surface docked to the bottom edge (exclusive zone: windows shrink above
//! it) with no keyboard interactivity, so clicking it never moves focus away from the window
//! being typed into. Keys are typed by the compositor: `key <evdev> [mods]` on the favor-comp
//! control socket. Slint renders in software into a shared-memory buffer.

mod layouts;

use std::cell::RefCell;
use std::io::{BufRead, BufReader, Write};
use std::os::fd::AsRawFd;
use std::os::unix::net::UnixStream;
use std::rc::Rc;
use std::time::{Duration, Instant};

use slint::platform::software_renderer::{MinimalSoftwareWindow, PremultipliedRgbaColor, RepaintBufferType};
use slint::platform::{Platform, PointerEventButton, WindowAdapter, WindowEvent};
use slint::{ComponentHandle, LogicalPosition, ModelRc, VecModel};
use smithay_client_toolkit::{
    compositor::{CompositorHandler, CompositorState},
    delegate_compositor, delegate_layer, delegate_output, delegate_pointer, delegate_registry, delegate_seat,
    delegate_shm, delegate_touch,
    output::{OutputHandler, OutputState},
    registry::{ProvidesRegistryState, RegistryState},
    registry_handlers,
    seat::{
        pointer::{PointerEvent, PointerEventKind, PointerHandler},
        touch::TouchHandler,
        Capability, SeatHandler, SeatState,
    },
    shell::{
        wlr_layer::{Anchor, KeyboardInteractivity, Layer, LayerShell, LayerShellHandler, LayerSurface, LayerSurfaceConfigure},
        WaylandSurface,
    },
    shm::{slot::SlotPool, Shm, ShmHandler},
};
use wayland_client::{
    globals::registry_queue_init,
    protocol::{wl_output, wl_pointer, wl_seat, wl_shm, wl_surface, wl_touch},
    Connection, QueueHandle,
};

slint::include_modules!();

/// Logical height of the keyboard panel.
const PANEL_H: u32 = 300;

struct OskPlatform {
    window: Rc<MinimalSoftwareWindow>,
    start: Instant,
}

impl Platform for OskPlatform {
    fn create_window_adapter(&self) -> Result<Rc<dyn WindowAdapter>, slint::PlatformError> {
        Ok(self.window.clone())
    }
    fn duration_since_start(&self) -> Duration {
        self.start.elapsed()
    }
}

fn socket_path() -> std::path::PathBuf {
    match std::env::var("XDG_RUNTIME_DIR") {
        Ok(d) if !d.trim().is_empty() => std::path::PathBuf::from(d).join("favor-comp.sock"),
        _ => std::path::PathBuf::from("/run/favor-comp.sock"),
    }
}

/// Control connection to favor-comp (replies are drained and ignored).
struct Comp {
    stream: Option<UnixStream>,
}

impl Comp {
    fn send(&mut self, line: &str) {
        if self.stream.is_none() {
            self.stream = UnixStream::connect(socket_path()).ok();
            if let Some(s) = &self.stream {
                let _ = s.set_nonblocking(true);
            }
        }
        let ok = self.stream.as_mut().is_some_and(|s| s.write_all(format!("{line}\n").as_bytes()).is_ok());
        if !ok {
            self.stream = None;
        }
        // Drain «ok» replies so the socket buffer never fills.
        if let Some(s) = self.stream.as_mut() {
            let mut buf = [0u8; 512];
            while let Ok(n) = std::io::Read::read(s, &mut buf) {
                if n == 0 {
                    break;
                }
            }
        }
    }
}

struct App {
    registry_state: RegistryState,
    seat_state: SeatState,
    output_state: OutputState,
    shm: Shm,
    layer: LayerSurface,
    pool: SlotPool,
    width: u32,
    height: u32,
    scale: i32,
    configured: bool,
    frame_pending: bool,
    exit: bool,
    pointer: Option<wl_pointer::WlPointer>,
    touch: Option<wl_touch::WlTouch>,
    window: Rc<MinimalSoftwareWindow>,
    pixels: Vec<PremultipliedRgbaColor>,
}

impl App {
    fn logical(&self, pos: (f64, f64)) -> LogicalPosition {
        LogicalPosition::new(pos.0 as f32, pos.1 as f32)
    }

    fn resize(&mut self) {
        let (w, h) = (self.width * self.scale as u32, self.height * self.scale as u32);
        self.window.dispatch_event(WindowEvent::ScaleFactorChanged { scale_factor: self.scale as f32 });
        self.window.set_size(slint::PhysicalSize::new(w, h));
        self.pixels = vec![PremultipliedRgbaColor::default(); (w * h) as usize];
        self.window.request_redraw();
    }

    /// Renders (when Slint has changes) into a new shm buffer and commits it.
    fn draw(&mut self, qh: &QueueHandle<Self>) {
        if !self.configured || self.frame_pending {
            return;
        }
        let (w, h) = (self.width * self.scale as u32, self.height * self.scale as u32);
        if w == 0 || h == 0 || self.pixels.len() != (w * h) as usize {
            return;
        }
        let pixels = &mut self.pixels;
        let drawn = self.window.draw_if_needed(|renderer| {
            renderer.render(pixels, w as usize);
        });
        if !drawn {
            return;
        }
        let Ok((buffer, canvas)) = self.pool.create_buffer(w as i32, h as i32, w as i32 * 4, wl_shm::Format::Argb8888) else {
            return;
        };
        for (dst, src) in canvas.chunks_exact_mut(4).zip(self.pixels.iter()) {
            dst.copy_from_slice(&[src.blue, src.green, src.red, src.alpha]);
        }
        let surface = self.layer.wl_surface();
        surface.set_buffer_scale(self.scale);
        surface.damage_buffer(0, 0, w as i32, h as i32);
        surface.frame(qh, surface.clone());
        if buffer.attach_to(surface).is_ok() {
            self.layer.commit();
            self.frame_pending = true;
        }
    }
}

impl CompositorHandler for App {
    fn scale_factor_changed(&mut self, _: &Connection, _: &QueueHandle<Self>, _: &wl_surface::WlSurface, f: i32) {
        if f != self.scale && f > 0 {
            self.scale = f;
            self.resize();
        }
    }
    fn transform_changed(&mut self, _: &Connection, _: &QueueHandle<Self>, _: &wl_surface::WlSurface, _: wl_output::Transform) {}
    fn frame(&mut self, _: &Connection, qh: &QueueHandle<Self>, _: &wl_surface::WlSurface, _: u32) {
        self.frame_pending = false;
        self.draw(qh);
    }
    fn surface_enter(&mut self, _: &Connection, _: &QueueHandle<Self>, _: &wl_surface::WlSurface, _: &wl_output::WlOutput) {}
    fn surface_leave(&mut self, _: &Connection, _: &QueueHandle<Self>, _: &wl_surface::WlSurface, _: &wl_output::WlOutput) {}
}

impl OutputHandler for App {
    fn output_state(&mut self) -> &mut OutputState {
        &mut self.output_state
    }
    fn new_output(&mut self, _: &Connection, _: &QueueHandle<Self>, _: wl_output::WlOutput) {}
    fn update_output(&mut self, _: &Connection, _: &QueueHandle<Self>, _: wl_output::WlOutput) {}
    fn output_destroyed(&mut self, _: &Connection, _: &QueueHandle<Self>, _: wl_output::WlOutput) {}
}

impl LayerShellHandler for App {
    fn closed(&mut self, _: &Connection, _: &QueueHandle<Self>, _: &LayerSurface) {
        self.exit = true;
    }
    fn configure(&mut self, _: &Connection, qh: &QueueHandle<Self>, _: &LayerSurface, c: LayerSurfaceConfigure, _: u32) {
        let (w, h) = (c.new_size.0.max(320), if c.new_size.1 == 0 { PANEL_H } else { c.new_size.1 });
        let changed = (w, h) != (self.width, self.height) || !self.configured;
        self.width = w;
        self.height = h;
        self.configured = true;
        if changed {
            self.resize();
        }
        self.frame_pending = false;
        self.draw(qh);
    }
}

impl SeatHandler for App {
    fn seat_state(&mut self) -> &mut SeatState {
        &mut self.seat_state
    }
    fn new_seat(&mut self, _: &Connection, _: &QueueHandle<Self>, _: wl_seat::WlSeat) {}
    fn new_capability(&mut self, _: &Connection, qh: &QueueHandle<Self>, seat: wl_seat::WlSeat, cap: Capability) {
        if cap == Capability::Pointer && self.pointer.is_none() {
            self.pointer = self.seat_state.get_pointer(qh, &seat).ok();
        }
        if cap == Capability::Touch && self.touch.is_none() {
            self.touch = self.seat_state.get_touch(qh, &seat).ok();
        }
    }
    fn remove_capability(&mut self, _: &Connection, _: &QueueHandle<Self>, _: wl_seat::WlSeat, cap: Capability) {
        if cap == Capability::Pointer {
            if let Some(p) = self.pointer.take() {
                p.release();
            }
        }
        if cap == Capability::Touch {
            if let Some(t) = self.touch.take() {
                t.release();
            }
        }
    }
    fn remove_seat(&mut self, _: &Connection, _: &QueueHandle<Self>, _: wl_seat::WlSeat) {}
}

impl PointerHandler for App {
    fn pointer_frame(&mut self, _: &Connection, _: &QueueHandle<Self>, _: &wl_pointer::WlPointer, events: &[PointerEvent]) {
        for e in events {
            if &e.surface != self.layer.wl_surface() {
                continue;
            }
            let position = self.logical(e.position);
            let ev = match e.kind {
                PointerEventKind::Enter { .. } | PointerEventKind::Motion { .. } => WindowEvent::PointerMoved { position },
                PointerEventKind::Leave { .. } => WindowEvent::PointerExited,
                PointerEventKind::Press { button, .. } if button == 0x110 => {
                    WindowEvent::PointerPressed { position, button: PointerEventButton::Left }
                }
                PointerEventKind::Release { button, .. } if button == 0x110 => {
                    WindowEvent::PointerReleased { position, button: PointerEventButton::Left }
                }
                _ => continue,
            };
            self.window.dispatch_event(ev);
        }
    }
}

thread_local! {
    static TOUCH_POS: RefCell<LogicalPosition> = RefCell::new(LogicalPosition::new(0.0, 0.0));
}

impl TouchHandler for App {
    fn down(&mut self, _: &Connection, _: &QueueHandle<Self>, _: &wl_touch::WlTouch, _: u32, _: u32, surface: wl_surface::WlSurface, _: i32, pos: (f64, f64)) {
        if &surface != self.layer.wl_surface() {
            return;
        }
        let position = self.logical(pos);
        TOUCH_POS.with(|p| *p.borrow_mut() = position);
        self.window.dispatch_event(WindowEvent::PointerMoved { position });
        self.window.dispatch_event(WindowEvent::PointerPressed { position, button: PointerEventButton::Left });
    }
    fn up(&mut self, _: &Connection, _: &QueueHandle<Self>, _: &wl_touch::WlTouch, _: u32, _: u32, _: i32) {
        let position = TOUCH_POS.with(|p| *p.borrow());
        self.window.dispatch_event(WindowEvent::PointerReleased { position, button: PointerEventButton::Left });
        self.window.dispatch_event(WindowEvent::PointerExited);
    }
    fn motion(&mut self, _: &Connection, _: &QueueHandle<Self>, _: &wl_touch::WlTouch, _: u32, _: i32, pos: (f64, f64)) {
        let position = self.logical(pos);
        TOUCH_POS.with(|p| *p.borrow_mut() = position);
        self.window.dispatch_event(WindowEvent::PointerMoved { position });
    }
    fn shape(&mut self, _: &Connection, _: &QueueHandle<Self>, _: &wl_touch::WlTouch, _: i32, _: f64, _: f64) {}
    fn orientation(&mut self, _: &Connection, _: &QueueHandle<Self>, _: &wl_touch::WlTouch, _: i32, _: f64) {}
    fn cancel(&mut self, _: &Connection, _: &QueueHandle<Self>, _: &wl_touch::WlTouch) {
        self.window.dispatch_event(WindowEvent::PointerExited);
    }
}

impl ShmHandler for App {
    fn shm_state(&mut self) -> &mut Shm {
        &mut self.shm
    }
}

impl ProvidesRegistryState for App {
    fn registry(&mut self) -> &mut RegistryState {
        &mut self.registry_state
    }
    registry_handlers![OutputState, SeatState];
}

delegate_compositor!(App);
delegate_output!(App);
delegate_shm!(App);
delegate_seat!(App);
delegate_pointer!(App);
delegate_touch!(App);
delegate_layer!(App);
delegate_registry!(App);

/// Key behaviour: modifiers latch in the UI, everything else is typed through the compositor
/// (with auto-repeat while held).
fn wire(ui: &Osk, comp: Rc<RefCell<Comp>>, exit: Rc<RefCell<bool>>) {
    let repeat = Rc::new(slint::Timer::default());
    let send = {
        let comp = comp.clone();
        let weak = ui.as_weak();
        move |code: i32| {
            let Some(ui) = weak.upgrade() else { return };
            let mut line = format!("key {code}");
            if ui.get_shift_state() > 0 {
                line.push_str(" shift");
            }
            if ui.get_ctrl() {
                line.push_str(" ctrl");
            }
            if ui.get_alt() {
                line.push_str(" alt");
            }
            if ui.get_super() {
                line.push_str(" super");
            }
            comp.borrow_mut().send(&line);
            if ui.get_shift_state() == 1 {
                ui.set_shift_state(0);
            }
            ui.set_ctrl(false);
            ui.set_alt(false);
            ui.set_super(false);
        }
    };
    let send = Rc::new(send);
    {
        let (weak, repeat, send, comp) = (ui.as_weak(), repeat.clone(), send.clone(), comp.clone());
        ui.on_key_down(move |k| {
            let Some(ui) = weak.upgrade() else { return };
            match k.kind {
                1 => match k.code {
                    42 | 54 => ui.set_shift_state((ui.get_shift_state() + 1) % 3),
                    29 | 97 => ui.set_ctrl(!ui.get_ctrl()),
                    56 | 100 => ui.set_alt(!ui.get_alt()),
                    _ => ui.set_super(!ui.get_super()),
                },
                4 => comp.borrow_mut().send("layout next"),
                5 => *exit.borrow_mut() = true,
                _ => {
                    send(k.code);
                    // Auto-repeat after a pause, like a hardware key.
                    let (send, code, repeat2) = (send.clone(), k.code, repeat.clone());
                    repeat.start(slint::TimerMode::SingleShot, Duration::from_millis(450), move || {
                        let send = send.clone();
                        repeat2.start(slint::TimerMode::Repeated, Duration::from_millis(55), move || send(code));
                    });
                }
            }
        });
    }
    ui.on_key_up(move |_| repeat.stop());
}

fn set_layout(ui: &Osk, short: &str) {
    let (keys, units, rows) = layouts::build(short);
    ui.set_keys(ModelRc::new(VecModel::from(keys)));
    ui.set_units_wide(units);
    ui.set_rows(rows);
    ui.set_layout_name(layouts::display_name(short).into());
}

/// Turns the setting off when the user hides the keyboard, so it stays hidden.
fn remember_hidden() {
    let root = favor_config::favor_root();
    let mut s = favor_config::Settings::load(&root);
    if s.accessibility.screen_keyboard {
        s.accessibility.screen_keyboard = false;
        let _ = s.save(&root);
    }
}

fn main() -> Result<(), Box<dyn std::error::Error>> {
    let conn = Connection::connect_to_env()?;
    let (globals, mut queue) = registry_queue_init(&conn)?;
    let qh = queue.handle();
    let compositor = CompositorState::bind(&globals, &qh)?;
    let layer_shell = LayerShell::bind(&globals, &qh)?;
    let shm = Shm::bind(&globals, &qh)?;

    let surface = compositor.create_surface(&qh);
    let layer = layer_shell.create_layer_surface(&qh, surface, Layer::Overlay, Some("favor-osk"), None);
    layer.set_anchor(Anchor::BOTTOM | Anchor::LEFT | Anchor::RIGHT);
    layer.set_keyboard_interactivity(KeyboardInteractivity::None);
    layer.set_size(0, PANEL_H);
    layer.set_exclusive_zone(PANEL_H as i32);
    layer.commit();

    let window = MinimalSoftwareWindow::new(RepaintBufferType::ReusedBuffer);
    slint::platform::set_platform(Box::new(OskPlatform { window: window.clone(), start: Instant::now() }))
        .map_err(|e| format!("{e:?}"))?;

    let settings = favor_config::Settings::load(&favor_config::favor_root());
    let ui = Osk::new()?;
    favor_ui::init_app("favor-osk", &settings.locale.language);
    let theme = ui.global::<Theme>();
    theme.set_dark(settings.appearance.dark);
    theme.set_accent(favor_ui::accent_color(settings.appearance.accent));
    theme.set_animations(settings.appearance.animations);
    favor_ui::apply_accessibility!(ui.global::<Theme>(), &settings);
    favor_ui::follow_settings!(ui, Theme);
    set_layout(&ui, "us");
    let comp = Rc::new(RefCell::new(Comp { stream: None }));
    let exit = Rc::new(RefCell::new(false));
    wire(&ui, comp.clone(), exit.clone());
    ui.show()?;

    // Layout changes come from the compositor's event stream.
    let events = UnixStream::connect(socket_path()).ok().and_then(|mut s| {
        s.write_all(b"subscribe\n").ok()?;
        s.set_nonblocking(true).ok()?;
        Some(BufReader::new(s))
    });
    let mut events = events;

    let mut app = App {
        registry_state: RegistryState::new(&globals),
        seat_state: SeatState::new(&globals, &qh),
        output_state: OutputState::new(&globals, &qh),
        pool: SlotPool::new((1920 * PANEL_H * 4) as usize, &shm)?,
        shm,
        layer,
        width: 0,
        height: 0,
        scale: 1,
        configured: false,
        frame_pending: false,
        exit: false,
        pointer: None,
        touch: None,
        window,
        pixels: Vec::new(),
    };

    let wl_fd = conn.backend().poll_fd().as_raw_fd();
    loop {
        queue.dispatch_pending(&mut app)?;
        slint::platform::update_timers_and_animations();
        app.draw(&qh);
        conn.flush()?;
        if app.exit || *exit.borrow() {
            break;
        }

        let timeout_ms: i32 = if app.window.has_active_animations() {
            16
        } else {
            slint::platform::duration_until_next_timer_update().map(|d| d.as_millis().min(1000) as i32).unwrap_or(1000)
        };
        let ev_fd = events.as_ref().map(|r| r.get_ref().as_raw_fd()).unwrap_or(-1);
        let mut fds = [
            libc::pollfd { fd: wl_fd, events: libc::POLLIN, revents: 0 },
            libc::pollfd { fd: ev_fd, events: libc::POLLIN, revents: 0 },
        ];
        let Some(guard) = queue.prepare_read() else { continue };
        // SAFETY: plain poll(2) on two valid (or -1, ignored) descriptors.
        let n = unsafe { libc::poll(fds.as_mut_ptr(), if ev_fd >= 0 { 2 } else { 1 }, timeout_ms) };
        if n > 0 && fds[0].revents & libc::POLLIN != 0 {
            let _ = guard.read();
        } else {
            drop(guard);
        }
        if ev_fd >= 0 && fds[1].revents != 0 {
            let mut gone = fds[1].revents & (libc::POLLHUP | libc::POLLERR) != 0;
            if let Some(r) = events.as_mut() {
                let mut line = String::new();
                loop {
                    line.clear();
                    match r.read_line(&mut line) {
                        Ok(0) => {
                            gone = true;
                            break;
                        }
                        Ok(_) => {
                            let f: Vec<&str> = line.split_whitespace().collect();
                            if f.first() == Some(&"layout") {
                                if let Some(short) = f.get(2) {
                                    set_layout(&ui, short);
                                }
                            }
                        }
                        Err(_) => break,
                    }
                }
            }
            if gone {
                events = None;
            }
        }
    }
    if *exit.borrow() {
        remember_hidden();
    }
    Ok(())
}
