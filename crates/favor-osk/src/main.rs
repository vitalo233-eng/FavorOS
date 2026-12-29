//! FavorOS on-screen keyboard.
//!
//! A wlr-layer-shell surface docked to the bottom edge with no keyboard interactivity, so clicking
//! it never moves focus away from the window being typed into. When it is seen, and what makes room
//! for it, is decided by the compositor (`favor-comp/src/osk.rs`). Keys are typed by it as well:
//! `key <evdev> [mods]` on the favor-comp control socket. Slint renders in software into a shared-memory buffer.

mod board;
mod emoji;
mod glide;
mod layouts;
mod typing;
mod words;

use std::cell::RefCell;
use std::io::{BufRead, BufReader, Write};
use std::os::fd::AsRawFd;
use std::os::unix::net::UnixStream;
use std::rc::Rc;
use std::time::{Duration, Instant};

use board::{Board, Field};
use layouts::Labels;
use slint::platform::software_renderer::{MinimalSoftwareWindow, PremultipliedRgbaColor, RepaintBufferType, TargetPixel};
use slint::platform::{Platform, PointerEventButton, WindowAdapter, WindowEvent};
use slint::{ComponentHandle, LogicalPosition};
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
    globals::{registry_queue_init, GlobalList},
    protocol::{wl_keyboard, wl_output, wl_pointer, wl_seat, wl_shm, wl_surface, wl_touch},
    Connection, Dispatch, QueueHandle, WEnum,
};
use xkbcommon::xkb;

slint::include_modules!();

/// Logical height of the keyboard panel.
const PANEL_H: u32 = favor_config::SCREEN_KEYBOARD_HEIGHT as u32;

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

/// A pixel as shared memory wants it (ARGB8888): the picture is copied there as it is.
#[repr(transparent)]
#[derive(Clone, Copy, Default)]
struct Argb(u32);

impl TargetPixel for Argb {
    fn blend(&mut self, c: PremultipliedRgbaColor) {
        let mut under = PremultipliedRgbaColor {
            red: (self.0 >> 16) as u8,
            green: (self.0 >> 8) as u8,
            blue: self.0 as u8,
            alpha: (self.0 >> 24) as u8,
        };
        under.blend(c);
        self.0 = u32::from_be_bytes([under.alpha, under.red, under.green, under.blue]);
    }
    fn from_rgb(r: u8, g: u8, b: u8) -> Self {
        Self(u32::from_be_bytes([255, r, g, b]))
    }
    fn background() -> Self {
        Self(0)
    }
}

/// The key map of the system and the layout in use.
#[derive(Default)]
struct Keys {
    map: Option<xkb::Keymap>,
    group: u32,
    short: String,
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
    /// The finger that holds a key.
    finger: Option<i32>,
    window: Rc<MinimalSoftwareWindow>,
    pixels: Vec<Argb>,
    /// The next picture is a whole one.
    whole: bool,
    keyboard: Option<wl_keyboard::WlKeyboard>,
    keys: Keys,
    board: Rc<RefCell<Board>>,
    settings: favor_config::Watcher,
}

impl App {
    fn logical(&self, pos: (f64, f64)) -> LogicalPosition {
        LogicalPosition::new(pos.0 as f32, pos.1 as f32)
    }

    fn resize(&mut self) {
        let (w, h) = (self.width * self.scale as u32, self.height * self.scale as u32);
        self.window.dispatch_event(WindowEvent::ScaleFactorChanged { scale_factor: self.scale as f32 });
        self.window.set_size(slint::PhysicalSize::new(w, h));
        self.pixels = vec![Argb::default(); (w * h) as usize];
        self.whole = true;
        self.board.borrow_mut().resize(self.width as f32);
        self.window.request_redraw();
    }

    fn show_layout(&mut self) {
        let Some(map) = &self.keys.map else { return };
        let group = if self.keys.group < map.num_layouts() { self.keys.group } else { 0 };
        self.board.borrow_mut().set_layout(Labels::read(map, group), &self.keys.short, map.num_layouts() > 1);
    }

    /// A line of the compositor's event stream.
    fn heard(&mut self, line: &str) {
        let f: Vec<&str> = line.split_whitespace().collect();
        match f[..] {
            ["layout", group, short, ..] => {
                self.keys.group = group.parse().unwrap_or(0);
                self.keys.short = short.to_string();
                self.show_layout();
            }
            ["cursor"] => self.board.borrow_mut().cursor_moved(),
            ["field", kind, sentence] => {
                if self.settings.changed() {
                    let a = favor_config::Settings::load(&favor_config::favor_root()).accessibility;
                    self.board.borrow_mut().set_words(a.keyboard_suggestions, a.keyboard_correction, a.keyboard_glide);
                }
                let field = match kind {
                    "text" => Field::Text,
                    "number" => Field::Number,
                    "password" => Field::Password,
                    "terminal" => Field::Terminal,
                    _ => Field::Plain,
                };
                self.board.borrow_mut().set_field(field, sentence == "1");
            }
            _ => {}
        }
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
        let whole = std::mem::take(&mut self.whole);
        let mut changed = None;
        let drawn = self.window.draw_if_needed(|renderer| {
            renderer.set_repaint_buffer_type(if whole { RepaintBufferType::NewBuffer } else { RepaintBufferType::ReusedBuffer });
            let region = renderer.render(pixels, w as usize);
            changed = Some((region.bounding_box_origin(), region.bounding_box_size()));
        });
        if !drawn {
            return;
        }
        let Ok((buffer, canvas)) = self.pool.create_buffer(w as i32, h as i32, w as i32 * 4, wl_shm::Format::Argb8888) else {
            return;
        };
        for (dst, src) in canvas.chunks_exact_mut(4).zip(self.pixels.iter()) {
            dst.copy_from_slice(&src.0.to_le_bytes());
        }
        let surface = self.layer.wl_surface();
        surface.set_buffer_scale(self.scale);
        match changed.filter(|_| !whole) {
            Some((at, size)) => surface.damage_buffer(at.x, at.y, size.width as i32, size.height as i32),
            None => surface.damage_buffer(0, 0, w as i32, h as i32),
        }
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
        if cap == Capability::Keyboard && self.keyboard.is_none() {
            // Never in focus: only the key map is wanted.
            self.keyboard = Some(seat.get_keyboard(qh, ()));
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
        if cap == Capability::Keyboard {
            if let Some(k) = self.keyboard.take() {
                k.release();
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

impl Dispatch<wl_keyboard::WlKeyboard, ()> for App {
    fn event(app: &mut Self, _: &wl_keyboard::WlKeyboard, event: wl_keyboard::Event, _: &(), _: &Connection, _: &QueueHandle<Self>) {
        let wl_keyboard::Event::Keymap { format: WEnum::Value(wl_keyboard::KeymapFormat::XkbV1), fd, size } = event else { return };
        let mut text = vec![0u8; size as usize];
        // Shared by all programs: read from its beginning whatever others have read.
        if std::os::unix::fs::FileExt::read_exact_at(&std::fs::File::from(fd), &mut text, 0).is_err() {
            return;
        }
        let text = String::from_utf8_lossy(&text).trim_end_matches('\0').to_string();
        let context = xkb::Context::new(xkb::CONTEXT_NO_FLAGS);
        app.keys.map = xkb::Keymap::new_from_string(&context, text, xkb::KEYMAP_FORMAT_TEXT_V1, xkb::KEYMAP_COMPILE_NO_FLAGS);
        app.show_layout();
    }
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
    fn down(&mut self, _: &Connection, _: &QueueHandle<Self>, _: &wl_touch::WlTouch, _: u32, _: u32, surface: wl_surface::WlSurface, id: i32, pos: (f64, f64)) {
        if &surface != self.layer.wl_surface() {
            return;
        }
        // Two thumbs overlap in quick typing: the next key lets the one before it go.
        if self.finger.replace(id).is_some() {
            let position = TOUCH_POS.with(|p| *p.borrow());
            self.window.dispatch_event(WindowEvent::PointerReleased { position, button: PointerEventButton::Left });
        }
        let position = self.logical(pos);
        TOUCH_POS.with(|p| *p.borrow_mut() = position);
        self.window.dispatch_event(WindowEvent::PointerMoved { position });
        self.window.dispatch_event(WindowEvent::PointerPressed { position, button: PointerEventButton::Left });
    }
    fn up(&mut self, _: &Connection, _: &QueueHandle<Self>, _: &wl_touch::WlTouch, _: u32, _: u32, id: i32) {
        if self.finger != Some(id) {
            return;
        }
        self.finger = None;
        let position = TOUCH_POS.with(|p| *p.borrow());
        self.window.dispatch_event(WindowEvent::PointerReleased { position, button: PointerEventButton::Left });
        self.window.dispatch_event(WindowEvent::PointerExited);
    }
    fn motion(&mut self, _: &Connection, _: &QueueHandle<Self>, _: &wl_touch::WlTouch, _: u32, id: i32, pos: (f64, f64)) {
        if self.finger != Some(id) {
            return;
        }
        let position = self.logical(pos);
        TOUCH_POS.with(|p| *p.borrow_mut() = position);
        self.window.dispatch_event(WindowEvent::PointerMoved { position });
    }
    fn shape(&mut self, _: &Connection, _: &QueueHandle<Self>, _: &wl_touch::WlTouch, _: i32, _: f64, _: f64) {}
    fn orientation(&mut self, _: &Connection, _: &QueueHandle<Self>, _: &wl_touch::WlTouch, _: i32, _: f64) {}
    fn cancel(&mut self, _: &Connection, _: &QueueHandle<Self>, _: &wl_touch::WlTouch) {
        self.finger = None;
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

/// The names of the monitors are known one round trip after they are bound.
struct Outputs {
    registry_state: RegistryState,
    output_state: OutputState,
}

impl OutputHandler for Outputs {
    fn output_state(&mut self) -> &mut OutputState {
        &mut self.output_state
    }
    fn new_output(&mut self, _: &Connection, _: &QueueHandle<Self>, _: wl_output::WlOutput) {}
    fn update_output(&mut self, _: &Connection, _: &QueueHandle<Self>, _: wl_output::WlOutput) {}
    fn output_destroyed(&mut self, _: &Connection, _: &QueueHandle<Self>, _: wl_output::WlOutput) {}
}

impl ProvidesRegistryState for Outputs {
    fn registry(&mut self) -> &mut RegistryState {
        &mut self.registry_state
    }
    registry_handlers![OutputState];
}

delegate_output!(Outputs);
delegate_registry!(Outputs);

fn find_output(globals: &GlobalList, conn: &Connection, name: &str) -> Option<wl_output::WlOutput> {
    let mut queue = conn.new_event_queue();
    let qh = queue.handle();
    let mut found = Outputs { registry_state: RegistryState::new(globals), output_state: OutputState::new(globals, &qh) };
    queue.roundtrip(&mut found).ok()?;
    let state = &found.output_state;
    let output = state.outputs().find(|o| state.info(o).and_then(|i| i.name).as_deref() == Some(name));
    output
}

fn main() -> Result<(), Box<dyn std::error::Error>> {
    let conn = Connection::connect_to_env()?;
    let (globals, mut queue) = registry_queue_init(&conn)?;
    let qh = queue.handle();
    let compositor = CompositorState::bind(&globals, &qh)?;
    let layer_shell = LayerShell::bind(&globals, &qh)?;
    let shm = Shm::bind(&globals, &qh)?;

    let wanted = std::env::args().skip_while(|a| a != "--output").nth(1);
    let output = wanted.and_then(|name| find_output(&globals, &conn, &name));
    let surface = compositor.create_surface(&qh);
    let layer = layer_shell.create_layer_surface(&qh, surface, Layer::Overlay, Some("favor-osk"), output.as_ref());
    layer.set_anchor(Anchor::BOTTOM | Anchor::LEFT | Anchor::RIGHT);
    layer.set_keyboard_interactivity(KeyboardInteractivity::None);
    layer.set_size(0, PANEL_H);
    // To the very edge, over the dock; what it takes from the windows is the compositor's matter.
    layer.set_exclusive_zone(-1);
    layer.commit();

    // Only what changed is painted again: the panel is as wide as the screen.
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
    let mut comp = Comp { stream: None };
    let board = Board::new(&ui, Box::new(move |line| comp.send(line)));
    let a = &settings.accessibility;
    board.borrow_mut().set_words(a.keyboard_suggestions, a.keyboard_correction, a.keyboard_glide);
    ui.show()?;

    // Layout changes come from the compositor's event stream.
    // Reconnected when it drops (or the compositor was not listening yet).
    let subscribe = || {
        UnixStream::connect(socket_path()).ok().and_then(|mut s| {
            s.write_all(b"subscribe\n").ok()?;
            s.set_nonblocking(true).ok()?;
            Some(BufReader::new(s))
        })
    };
    let mut events = subscribe();
    let mut last_try = std::time::Instant::now();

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
        finger: None,
        window,
        pixels: Vec::new(),
        whole: true,
        keyboard: None,
        keys: Keys::default(),
        board,
        settings: favor_config::Watcher::new(&favor_config::favor_root()),
    };

    let wl_fd = conn.backend().poll_fd().as_raw_fd();
    loop {
        if events.is_none() && last_try.elapsed() >= std::time::Duration::from_secs(2) {
            last_try = std::time::Instant::now();
            events = subscribe();
        }
        queue.dispatch_pending(&mut app)?;
        slint::platform::update_timers_and_animations();
        app.draw(&qh);
        conn.flush()?;
        if app.exit {
            break;
        }

        let timeout_ms: i32 = if app.window.has_active_animations() {
            16
        } else {
            // At rest it sleeps until something happens.
            let next = slint::platform::duration_until_next_timer_update().map(|d| d.as_millis().min(60_000) as i32);
            if events.is_none() { next.unwrap_or(2000).min(2000) } else { next.unwrap_or(-1) }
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
                        Ok(_) => app.heard(&line),
                        Err(_) => break,
                    }
                }
            }
            if gone {
                events = None;
            }
        }
    }
    Ok(())
}
