//! The cards on the desktop: one wlr-layer-shell surface on the bottom layer (above the wallpaper,
//! below windows), as large as the screen and clear. Only the cards take input, by the surface's
//! input region, so the rest of the desktop stays clickable. Slint renders in software into shared
//! memory, as in the on-screen keyboard. Nothing is drawn while nothing changes.

use std::cell::RefCell;
use std::os::fd::AsRawFd;
use std::rc::Rc;
use std::time::{Duration, Instant};

use favor_widgets::cards::{read_notes, spawn_notes_read, Card, NotesSlot, Sampler};
use favor_widgets::{clamp_place, take_desktop_lock, Places, WidgetsConfig};
use slint::platform::software_renderer::{MinimalSoftwareWindow, PremultipliedRgbaColor, RepaintBufferType, TargetPixel};
use slint::platform::{Platform, PointerEventButton, WindowAdapter, WindowEvent};
use slint::{ComponentHandle, LogicalPosition, Model, ModelRc, VecModel};
use smithay_client_toolkit::{
    compositor::{CompositorHandler, CompositorState, Region},
    delegate_compositor, delegate_layer, delegate_output, delegate_pointer, delegate_registry, delegate_seat, delegate_shm,
    delegate_touch,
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
    protocol::{wl_output, wl_pointer, wl_seat, wl_shm, wl_surface, wl_touch},
    Connection, QueueHandle,
};

use crate::{DeskCard, DesktopSurface, LineRow};

const CARD_W: f32 = 300.0;
/// Guesses of the heights for the first stacking; the real ones come from the window.
fn first_height(kind: &str) -> f32 {
    match kind {
        "clock" => 130.0,
        "agenda" => 170.0,
        "system" => 230.0,
        "batteries" => 110.0,
        _ => 170.0,
    }
}

struct Platf {
    window: Rc<MinimalSoftwareWindow>,
    start: Instant,
}
impl Platform for Platf {
    fn create_window_adapter(&self) -> Result<Rc<dyn WindowAdapter>, slint::PlatformError> {
        Ok(self.window.clone())
    }
    fn duration_since_start(&self) -> Duration {
        self.start.elapsed()
    }
}

#[repr(transparent)]
#[derive(Clone, Copy, Default)]
struct Argb(u32);
impl TargetPixel for Argb {
    fn blend(&mut self, c: PremultipliedRgbaColor) {
        let mut under = PremultipliedRgbaColor { red: (self.0 >> 16) as u8, green: (self.0 >> 8) as u8, blue: self.0 as u8, alpha: (self.0 >> 24) as u8 };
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

/// What the cards are, where they stand and how big they are.
struct Desk {
    screen: String,
    places: Places,
    places_path: std::path::PathBuf,
    cards: Vec<Card>,
    pos: Vec<[i32; 2]>,
    size: Vec<[i32; 2]>,
    /// Put there by a person; the others stand one under another.
    by_hand: Vec<bool>,
    screen_size: [i32; 2],
    model: Rc<VecModel<DeskCard>>,
    /// The input region has to be built again.
    region_dirty: bool,
}

impl Desk {
    fn to_slint(c: &Card, at: [i32; 2]) -> DeskCard {
        DeskCard {
            kind: c.kind.into(),
            x: at[0] as f32,
            y: at[1] as f32,
            title: c.title.as_str().into(),
            big: c.big.as_str().into(),
            note: c.note.as_str().into(),
            bars: ModelRc::new(VecModel::from(c.bars.clone())),
            percent: c.percent,
            lines: ModelRc::new(VecModel::from(
                c.lines.iter().map(|l| LineRow { title: l.title.as_str().into(), detail: l.detail.as_str().into(), value: l.value.as_str().into(), percent: l.percent, tone: l.tone }).collect::<Vec<_>>(),
            )),
            empty: c.empty.as_str().into(),
        }
    }

    fn default_place(&self, index: usize, cards: &[Card]) -> [i32; 2] {
        let above: f32 = cards[..index].iter().map(|c| first_height(c.kind) + 14.0).sum();
        [(self.screen_size[0] as f32 - CARD_W - 24.0) as i32, 24 + above as i32]
    }

    /// The cards nobody has moved stand under each other, whatever their real heights are.
    /// What does not fit under the others begins a column to the left.
    fn stack(&mut self) {
        let (mut x, mut y) = (self.screen_size[0] - CARD_W as i32 - 24, 24);
        for i in 0..self.pos.len() {
            if y > 24 && y + self.size[i][1] > self.screen_size[1] - 12 && x > CARD_W as i32 + 38 {
                (x, y) = (x - CARD_W as i32 - 14, 24);
            }
            if !self.by_hand[i] {
                let at = clamp_place([x, y], self.size[i], self.screen_size);
                if at != self.pos[i] {
                    self.pos[i] = at;
                    self.region_dirty = true;
                    if let Some(mut row) = self.model.row_data(i) {
                        row.x = at[0] as f32;
                        row.y = at[1] as f32;
                        self.model.set_row_data(i, row);
                    }
                }
            }
            y += self.size[i][1] + 14;
        }
    }

    fn sized(&mut self, i: usize, size: [i32; 2]) {
        if self.size.get(i).is_some_and(|s| *s != size) {
            self.size[i] = size;
            self.region_dirty = true;
            self.stack();
        }
    }

    /// Shows new texts of the cards. Only what really differs is touched, so Slint redraws only that.
    fn update(&mut self, cards: Vec<Card>) {
        if cards == self.cards && self.model.row_count() == cards.len() {
            return;
        }
        let same_set = cards.len() == self.cards.len() && cards.iter().zip(&self.cards).all(|(a, b)| a.kind == b.kind);
        if !same_set {
            self.pos = (0..cards.len())
                .map(|i| self.places.get(&self.screen, cards[i].kind).unwrap_or_else(|| self.default_place(i, &cards)))
                .map(|p| clamp_place(p, [CARD_W as i32, 100], self.screen_size))
                .collect();
            // The same cards on a screen of another size keep their heights: they are not told again.
            if self.size.len() != cards.len() {
                self.size = cards.iter().map(|c| [CARD_W as i32, first_height(c.kind) as i32]).collect();
            }
            self.by_hand = cards.iter().map(|c| self.places.get(&self.screen, c.kind).is_some()).collect();
            self.model.set_vec(cards.iter().enumerate().map(|(i, c)| Self::to_slint(c, self.pos[i])).collect::<Vec<_>>());
            self.region_dirty = true;
            self.stack();
        } else {
            for (i, c) in cards.iter().enumerate() {
                if *c != self.cards[i] {
                    self.model.set_row_data(i, Self::to_slint(c, self.pos[i]));
                }
            }
        }
        self.cards = cards;
    }

    fn move_card(&mut self, i: usize, x: f32, y: f32) {
        if i >= self.pos.len() {
            return;
        }
        let at = clamp_place([x as i32, y as i32], self.size[i], self.screen_size);
        self.pos[i] = at;
        self.by_hand[i] = true;
        if let Some(mut row) = self.model.row_data(i) {
            row.x = at[0] as f32;
            row.y = at[1] as f32;
            self.model.set_row_data(i, row);
        }
    }

    fn drop_card(&mut self, i: usize) {
        if i >= self.pos.len() {
            return;
        }
        self.places.set(&self.screen, self.cards[i].kind, self.pos[i]);
        if let Err(e) = self.places.save(&self.places_path) {
            eprintln!("favor-widgets: could not remember the places: {e}");
        }
        self.region_dirty = true;
    }
}

struct App {
    registry_state: RegistryState,
    seat_state: SeatState,
    output_state: OutputState,
    shm: Shm,
    compositor: CompositorState,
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
    finger: Option<i32>,
    window: Rc<MinimalSoftwareWindow>,
    pixels: Vec<Argb>,
    whole: bool,
    desk: Rc<RefCell<Desk>>,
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
        self.window.request_redraw();
    }

    /// Input only on the cards: the rest of the surface lets clicks through to what is below.
    fn update_region(&mut self) {
        let mut desk = self.desk.borrow_mut();
        if !std::mem::take(&mut desk.region_dirty) {
            return;
        }
        let Ok(region) = Region::new(&self.compositor) else { return };
        for (at, size) in desk.pos.iter().zip(&desk.size) {
            region.add(at[0], at[1], size[0], size[1]);
        }
        self.layer.set_input_region(Some(region.wl_region()));
        self.layer.commit();
    }

    fn draw(&mut self, qh: &QueueHandle<Self>) {
        self.update_region();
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
        let Ok((buffer, canvas)) = self.pool.create_buffer(w as i32, h as i32, w as i32 * 4, wl_shm::Format::Argb8888) else { return };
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
        let (w, h) = (c.new_size.0.max(320), c.new_size.1.max(240));
        let changed = (w, h) != (self.width, self.height) || !self.configured;
        self.width = w;
        self.height = h;
        self.configured = true;
        if changed {
            {
                let mut d = self.desk.borrow_mut();
                d.screen_size = [w as i32, h as i32];
                // The places depend on the screen's size: put the cards again.
                let cards = std::mem::take(&mut d.cards);
                d.update(cards);
            }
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
                PointerEventKind::Press { button: 0x110, .. } => WindowEvent::PointerPressed { position, button: PointerEventButton::Left },
                PointerEventKind::Release { button: 0x110, .. } => WindowEvent::PointerReleased { position, button: PointerEventButton::Left },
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
        if &surface != self.layer.wl_surface() || self.finger.is_some() {
            return;
        }
        self.finger = Some(id);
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

/// The named screen, or the first one; with its name (the places are kept per name).
fn pick_output(globals: &GlobalList, conn: &Connection, wanted: Option<&str>) -> Option<(wl_output::WlOutput, String)> {
    let mut queue = conn.new_event_queue();
    let qh = queue.handle();
    let mut found = Outputs { registry_state: RegistryState::new(globals), output_state: OutputState::new(globals, &qh) };
    queue.roundtrip(&mut found).ok()?;
    let st = &found.output_state;
    let mut all: Vec<_> = st.outputs().filter_map(|o| st.info(&o).and_then(|i| i.name).map(|n| (o, n))).collect();
    all.sort_by(|a, b| a.1.cmp(&b.1));
    match wanted {
        Some(w) => all.into_iter().find(|(_, n)| n == w),
        None => all.into_iter().next(),
    }
}

pub fn run() -> Result<(), Box<dyn std::error::Error>> {
    let Some(_lock) = take_desktop_lock() else {
        // Already running.
        return Ok(());
    };
    let settings = favor_config::Settings::load(&favor_config::favor_root());
    let cfg = WidgetsConfig::load(&WidgetsConfig::default_path(), Some(&WidgetsConfig::legacy_path(&favor_config::favor_root())));
    favor_calendar::set_viewer_zone(&settings.locale.timezone);

    let conn = Connection::connect_to_env()?;
    let (globals, mut queue) = registry_queue_init(&conn)?;
    let qh = queue.handle();
    let compositor = CompositorState::bind(&globals, &qh)?;
    let layer_shell = LayerShell::bind(&globals, &qh).map_err(|_| "the compositor has no wlr-layer-shell")?;
    let shm = Shm::bind(&globals, &qh)?;

    let wanted = std::env::args().skip_while(|a| a != "--output").nth(1);
    let (output, screen) = match pick_output(&globals, &conn, wanted.as_deref()) {
        Some((o, n)) => (Some(o), n),
        None => (None, "default".to_string()),
    };
    let surface = compositor.create_surface(&qh);
    let layer = layer_shell.create_layer_surface(&qh, surface, Layer::Bottom, Some("favor-widgets"), output.as_ref());
    layer.set_anchor(Anchor::TOP | Anchor::BOTTOM | Anchor::LEFT | Anchor::RIGHT);
    layer.set_keyboard_interactivity(KeyboardInteractivity::None);
    layer.set_exclusive_zone(-1);
    // No input anywhere until the cards are placed.
    if let Ok(empty) = Region::new(&compositor) {
        layer.set_input_region(Some(empty.wl_region()));
    }
    layer.commit();

    let window = MinimalSoftwareWindow::new(RepaintBufferType::ReusedBuffer);
    slint::platform::set_platform(Box::new(Platf { window: window.clone(), start: Instant::now() })).map_err(|e| format!("{e:?}"))?;
    favor_ui::init_app("favor-widgets", &settings.locale.language);
    let ui = DesktopSurface::new()?;
    let theme = ui.global::<crate::Theme>();
    theme.set_dark(settings.appearance.dark);
    theme.set_accent(favor_ui::accent_color(settings.appearance.accent));
    theme.set_animations(settings.appearance.animations);
    favor_ui::apply_accessibility!(ui.global::<crate::Theme>(), &settings);
    favor_ui::follow_settings!(ui, crate::Theme);
    ui.set_card_width(CARD_W);

    let places_path = Places::default_path();
    let model = Rc::new(VecModel::<DeskCard>::default());
    ui.set_cards(ModelRc::from(model.clone()));
    let desk = Rc::new(RefCell::new(Desk {
        screen,
        places: Places::load(&places_path),
        places_path,
        cards: Vec::new(),
        pos: Vec::new(),
        size: Vec::new(),
        by_hand: Vec::new(),
        screen_size: [0, 0],
        model,
        region_dirty: false,
    }));
    {
        let d = desk.clone();
        ui.on_moved(move |i, x, y| d.borrow_mut().move_card(i as usize, x, y));
        let d = desk.clone();
        ui.on_dropped(move |i| d.borrow_mut().drop_card(i as usize));
        let d = desk.clone();
        ui.on_sized(move |i, w, h| {
            d.borrow_mut().sized(i as usize, [w as i32, h as i32]);
        });
        ui.on_open(move |kind| {
            let program = match kind.as_str() {
                "agenda" => "favor-calendar",
                "notes" => "favor-notes",
                "system" => "favor-monitor",
                "batteries" | "clock" => "favor-settings",
                _ => return,
            };
            let _ = std::process::Command::new(program).spawn();
        });
    }
    ui.show()?;

    let sampler = Rc::new(RefCell::new(Sampler::new(cfg.clone())));
    sampler.borrow_mut().notes = read_notes();
    let notes_slot: NotesSlot = Default::default();
    sampler.borrow_mut().sample_cpu();
    let refresh = {
        let (sampler, desk, slot) = (sampler.clone(), desk.clone(), notes_slot.clone());
        move |read_notes_again: bool| {
            let mut s = sampler.borrow_mut();
            if let Some(n) = slot.lock().ok().and_then(|mut g| g.take()) {
                s.notes = n;
            }
            if read_notes_again {
                spawn_notes_read(&slot);
            }
            s.sample_cpu();
            let cards = s.build(favor_calendar::now_unix_secs());
            drop(s);
            desk.borrow_mut().update(cards);
        }
    };
    // The processor every 2 s only when its card is shown; otherwise a look every 15 s is enough
    // for the minute of the clock. The notes are read again every minute.
    let fast = cfg.show_system_pulse;
    let ticks = std::cell::Cell::new(0u32);
    let every = if fast { 2 } else { 15 };
    let per_minute = 60 / every;
    let _timer = slint::Timer::default();
    {
        let refresh = refresh.clone();
        _timer.start(slint::TimerMode::Repeated, Duration::from_secs(every as u64), move || {
            ticks.set(ticks.get() + 1);
            refresh(ticks.get() % per_minute == 0);
        });
    }
    refresh(false);

    let mut app = App {
        registry_state: RegistryState::new(&globals),
        seat_state: SeatState::new(&globals, &qh),
        output_state: OutputState::new(&globals, &qh),
        pool: SlotPool::new(1920 * 1080 * 4, &shm)?,
        shm,
        compositor,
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
        desk,
    };

    let wl_fd = conn.backend().poll_fd().as_raw_fd();
    loop {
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
            // At rest it sleeps until a timer or the compositor wakes it.
            slint::platform::duration_until_next_timer_update().map(|d| d.as_millis().min(60_000) as i32).unwrap_or(-1)
        };
        let mut fds = [libc::pollfd { fd: wl_fd, events: libc::POLLIN, revents: 0 }];
        let Some(guard) = queue.prepare_read() else { continue };
        // SAFETY: plain poll(2) on one valid descriptor.
        let n = unsafe { libc::poll(fds.as_mut_ptr(), 1, timeout_ms) };
        if n > 0 && fds[0].revents & libc::POLLIN != 0 {
            let _ = guard.read();
        } else {
            drop(guard);
        }
    }
    Ok(())
}

/// The cards as they stand on a screen of 1280 x 720 with no places remembered (pictures).
pub fn stacked(ui: &DesktopSurface, cards: Vec<Card>) {
    let model = Rc::new(VecModel::default());
    ui.set_cards(ModelRc::from(model.clone()));
    let desk = Rc::new(RefCell::new(Desk {
        screen: String::new(),
        places: Places::default(),
        places_path: Default::default(),
        cards: Vec::new(),
        pos: Vec::new(),
        size: Vec::new(),
        by_hand: Vec::new(),
        screen_size: [1280, 720],
        model,
        region_dirty: false,
    }));
    let d = desk.clone();
    ui.on_sized(move |i, w, h| d.borrow_mut().sized(i as usize, [w as i32, h as i32]));
    desk.borrow_mut().update(cards);
}
