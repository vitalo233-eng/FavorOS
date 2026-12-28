//! Wayland side of Favor Game Bar.
//!
//! * The overlay is a `wlr-layer-shell` surface on the Overlay layer that covers the whole
//!   output (above fullscreen games, no dock or taskbar entry). It exists only while the bar is
//!   open: closing destroys the surface, so nothing invisible is left to catch clicks or keep
//!   the keyboard, and the compositor gives the focus back to the game.
//! * The pinned performance HUD is a second, small Overlay surface with an empty input region
//!   (clicks go through to the game) and no keyboard.
//! * Screenshots and Instant Replay frames come from `wlr-screencopy` into shared memory.
//!
//! Slint renders both surfaces with its software renderer, as `favor-osk` does.

use std::cell::RefCell;
use std::collections::VecDeque;
use std::rc::Rc;
use std::time::{Duration, Instant};

use slint::platform::software_renderer::{MinimalSoftwareWindow, PremultipliedRgbaColor, RepaintBufferType};
use slint::platform::{Key, Platform, PointerEventButton, WindowAdapter, WindowEvent};
use slint::LogicalPosition;
use smithay_client_toolkit::{
    compositor::{CompositorHandler, CompositorState, Region},
    delegate_compositor, delegate_keyboard, delegate_layer, delegate_output, delegate_pointer, delegate_registry,
    delegate_seat, delegate_shm, delegate_touch,
    output::{OutputHandler, OutputState},
    registry::{ProvidesRegistryState, RegistryState},
    registry_handlers,
    seat::{
        keyboard::{KeyEvent, KeyboardHandler, Keysym, Modifiers},
        pointer::{PointerEvent, PointerEventKind, PointerHandler},
        touch::TouchHandler,
        Capability, SeatHandler, SeatState,
    },
    shell::{
        wlr_layer::{Anchor, KeyboardInteractivity, Layer, LayerShell, LayerShellHandler, LayerSurface, LayerSurfaceConfigure},
        WaylandSurface,
    },
    shm::{
        slot::{Buffer, SlotPool},
        Shm, ShmHandler,
    },
};
use wayland_client::{
    globals::GlobalList,
    protocol::{wl_keyboard, wl_output, wl_pointer, wl_seat, wl_shm, wl_surface, wl_touch},
    Connection, Dispatch, Proxy, QueueHandle,
};
use wayland_protocols_wlr::screencopy::v1::client::{
    zwlr_screencopy_frame_v1::{self, ZwlrScreencopyFrameV1},
    zwlr_screencopy_manager_v1::ZwlrScreencopyManagerV1,
};

/// Slint platform handing out the windows created by [`Host::new`] in order.
pub struct BarPlatform {
    pending: Rc<RefCell<VecDeque<Rc<MinimalSoftwareWindow>>>>,
    start: Instant,
}

impl Platform for BarPlatform {
    fn create_window_adapter(&self) -> Result<Rc<dyn WindowAdapter>, slint::PlatformError> {
        match self.pending.borrow_mut().pop_front() {
            Some(w) => Ok(w),
            None => Err(slint::PlatformError::Other("favor-gamebar: no free window".into())),
        }
    }
    fn duration_since_start(&self) -> Duration {
        self.start.elapsed()
    }
}

/// Installs the platform; components must then be created in the order overlay, HUD.
pub fn install_platform() -> Result<(Rc<MinimalSoftwareWindow>, Rc<MinimalSoftwareWindow>), String> {
    let overlay = MinimalSoftwareWindow::new(RepaintBufferType::ReusedBuffer);
    let hud = MinimalSoftwareWindow::new(RepaintBufferType::ReusedBuffer);
    let pending = Rc::new(RefCell::new(VecDeque::from([overlay.clone(), hud.clone()])));
    slint::platform::set_platform(Box::new(BarPlatform { pending, start: Instant::now() }))
        .map_err(|e| format!("{e:?}"))?;
    Ok((overlay, hud))
}

/// Corner of the output the HUD is anchored to.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Corner {
    TopLeft,
    TopRight,
    BottomLeft,
    BottomRight,
}

/// Which of the two surfaces an input event belongs to.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Which {
    Overlay,
    Hud,
}

/// One layer surface backed by a Slint software window.
pub struct Slot {
    pub window: Rc<MinimalSoftwareWindow>,
    layer: Option<LayerSurface>,
    width: u32,
    height: u32,
    scale: i32,
    configured: bool,
    frame_pending: bool,
    pixels: Vec<PremultipliedRgbaColor>,
}

impl Slot {
    fn new(window: Rc<MinimalSoftwareWindow>) -> Self {
        Self { window, layer: None, width: 0, height: 0, scale: 1, configured: false, frame_pending: false, pixels: Vec::new() }
    }

    pub fn is_mapped(&self) -> bool {
        self.layer.is_some()
    }

    fn surface(&self) -> Option<&wl_surface::WlSurface> {
        self.layer.as_ref().map(|l| l.wl_surface())
    }

    fn resize(&mut self) {
        let (w, h) = (self.width * self.scale as u32, self.height * self.scale as u32);
        self.window.dispatch_event(WindowEvent::ScaleFactorChanged { scale_factor: self.scale as f32 });
        self.window.set_size(slint::PhysicalSize::new(w, h));
        self.pixels = vec![PremultipliedRgbaColor::default(); (w * h) as usize];
        self.window.request_redraw();
    }

    fn unmap(&mut self) {
        // Dropping the LayerSurface destroys the role and the wl_surface: the compositor unmaps
        // it and moves the keyboard focus back to the window below.
        self.layer = None;
        self.configured = false;
        self.frame_pending = false;
    }

    /// Renders (when Slint has changes) into a new shm buffer and commits it.
    fn draw(&mut self, pool: &mut SlotPool, qh: &QueueHandle<Host>) {
        if !self.configured || self.frame_pending {
            return;
        }
        let Some(layer) = self.layer.as_ref() else { return };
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
        let Ok((buffer, canvas)) = pool.create_buffer(w as i32, h as i32, w as i32 * 4, wl_shm::Format::Argb8888) else {
            return;
        };
        for (dst, src) in canvas.chunks_exact_mut(4).zip(self.pixels.iter()) {
            dst.copy_from_slice(&[src.blue, src.green, src.red, src.alpha]);
        }
        let surface = layer.wl_surface();
        surface.set_buffer_scale(self.scale);
        surface.damage_buffer(0, 0, w as i32, h as i32);
        surface.frame(qh, surface.clone());
        if buffer.attach_to(surface).is_ok() {
            layer.commit();
            self.frame_pending = true;
        }
    }
}

/// What a screencopy frame is for.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CapturePurpose {
    Screenshot,
    Replay,
}

/// A captured output frame, tightly packed RGBA8.
pub struct CapturedFrame {
    pub purpose: CapturePurpose,
    pub width: u32,
    pub height: u32,
    pub rgba: Vec<u8>,
}

/// State of one in-flight screencopy request.
struct PendingCapture {
    purpose: CapturePurpose,
    frame: ZwlrScreencopyFrameV1,
    buffer: Option<(Buffer, u32, u32, u32, wl_shm::Format)>,
    y_invert: bool,
}

/// Wayland connection state for the bar.
pub struct Host {
    registry_state: RegistryState,
    seat_state: SeatState,
    output_state: OutputState,
    compositor: CompositorState,
    layer_shell: LayerShell,
    shm: Shm,
    pool: SlotPool,
    capture_pool: Option<SlotPool>,
    screencopy: Option<ZwlrScreencopyManagerV1>,
    captures: Vec<PendingCapture>,
    /// Frames that finished copying; drained by the main loop.
    pub captured: Vec<CapturedFrame>,
    /// Failed screencopy requests (purpose), drained by the main loop.
    pub capture_failed: Vec<CapturePurpose>,
    pub overlay: Slot,
    pub hud: Slot,
    pointer: Option<wl_pointer::WlPointer>,
    touch: Option<wl_touch::WlTouch>,
    /// The finger that acts as the pointer, and where it is.
    finger: Option<(i32, LogicalPosition)>,
    keyboard: Option<wl_keyboard::WlKeyboard>,
    /// Set when the compositor closed the overlay surface (output gone): the bar treats it as
    /// a close request.
    pub overlay_closed_by_compositor: bool,
    /// Esc pressed on the overlay (the UI may also handle it).
    pub escape_pressed: bool,
    /// A key of a layout is being chosen: the next one pressed is only noted in `chosen`.
    pub choosing: bool,
    pub chosen: Vec<u16>,
    /// The mouse button just chosen: its release means nothing.
    swallow: Option<u32>,
    /// Where the overlay's screen lies on the desktop.
    pub origin: (i32, i32),
    modifiers: Modifiers,
    hud_corner: Corner,
    hud_size: (u32, u32),
}

impl Host {
    pub fn new(
        globals: &GlobalList,
        qh: &QueueHandle<Self>,
        overlay: Rc<MinimalSoftwareWindow>,
        hud: Rc<MinimalSoftwareWindow>,
    ) -> Result<Self, String> {
        let compositor = CompositorState::bind(globals, qh).map_err(|e| format!("wl_compositor: {e}"))?;
        let layer_shell = LayerShell::bind(globals, qh).map_err(|e| format!("wlr-layer-shell: {e}"))?;
        let shm = Shm::bind(globals, qh).map_err(|e| format!("wl_shm: {e}"))?;
        let screencopy = globals.bind::<ZwlrScreencopyManagerV1, _, _>(qh, 1..=1, ()).ok();
        let pool = SlotPool::new(1920 * 1080 * 4, &shm).map_err(|e| format!("shm pool: {e}"))?;
        Ok(Self {
            registry_state: RegistryState::new(globals),
            seat_state: SeatState::new(globals, qh),
            output_state: OutputState::new(globals, qh),
            compositor,
            layer_shell,
            shm,
            pool,
            capture_pool: None,
            screencopy,
            captures: Vec::new(),
            captured: Vec::new(),
            capture_failed: Vec::new(),
            overlay: Slot::new(overlay),
            hud: Slot::new(hud),
            pointer: None,
            touch: None,
            finger: None,
            keyboard: None,
            overlay_closed_by_compositor: false,
            escape_pressed: false,
            choosing: false,
            chosen: Vec::new(),
            swallow: None,
            origin: (0, 0),
            modifiers: Modifiers::default(),
            hud_corner: Corner::TopLeft,
            hud_size: (220, 140),
        })
    }

    /// Maps or unmaps the full-screen overlay surface.
    pub fn set_overlay_mapped(&mut self, mapped: bool, qh: &QueueHandle<Self>) {
        if mapped == self.overlay.is_mapped() {
            return;
        }
        if !mapped {
            self.lift_finger();
            self.overlay.unmap();
            return;
        }
        let surface = self.compositor.create_surface(qh);
        let layer = self.layer_shell.create_layer_surface(qh, surface, Layer::Overlay, Some("favor-gamebar"), None);
        layer.set_anchor(Anchor::TOP | Anchor::BOTTOM | Anchor::LEFT | Anchor::RIGHT);
        layer.set_exclusive_zone(-1);
        layer.set_keyboard_interactivity(KeyboardInteractivity::Exclusive);
        layer.set_size(0, 0);
        layer.commit();
        self.overlay.layer = Some(layer);
        self.overlay.configured = false;
        self.overlay.frame_pending = false;
        self.overlay.window.request_redraw();
    }

    /// Maps, moves or unmaps the click-through HUD.
    pub fn set_hud(&mut self, shown: bool, corner: Corner, size: (u32, u32), qh: &QueueHandle<Self>) {
        let changed = corner != self.hud_corner || size != self.hud_size;
        self.hud_corner = corner;
        self.hud_size = size;
        if !shown {
            self.hud.unmap();
            return;
        }
        if self.hud.is_mapped() && !changed {
            return;
        }
        if let Some(layer) = self.hud.layer.as_ref() {
            Self::place_hud(layer, corner, size);
            layer.commit();
            return;
        }
        let surface = self.compositor.create_surface(qh);
        // Empty input region: every click goes to the game underneath.
        if let Ok(region) = Region::new(&self.compositor) {
            surface.set_input_region(Some(region.wl_region()));
        }
        let layer = self.layer_shell.create_layer_surface(qh, surface, Layer::Overlay, Some("favor-gamebar-hud"), None);
        Self::place_hud(&layer, corner, size);
        // 0: placed clear of panels that reserve space (the dock), unlike the full-screen overlay.
        layer.set_exclusive_zone(0);
        layer.set_keyboard_interactivity(KeyboardInteractivity::None);
        layer.commit();
        self.hud.layer = Some(layer);
        self.hud.configured = false;
        self.hud.frame_pending = false;
        self.hud.window.request_redraw();
    }

    fn place_hud(layer: &LayerSurface, corner: Corner, size: (u32, u32)) {
        let anchor = match corner {
            Corner::TopLeft => Anchor::TOP | Anchor::LEFT,
            Corner::TopRight => Anchor::TOP | Anchor::RIGHT,
            Corner::BottomLeft => Anchor::BOTTOM | Anchor::LEFT,
            Corner::BottomRight => Anchor::BOTTOM | Anchor::RIGHT,
        };
        layer.set_anchor(anchor);
        layer.set_size(size.0, size.1);
        // The built-in top panel (~32 px) reserves no zone: keep top corners below it.
        layer.set_margin(44, 16, 16, 16);
    }

    pub fn draw(&mut self, qh: &QueueHandle<Self>) {
        self.overlay.draw(&mut self.pool, qh);
        self.hud.draw(&mut self.pool, qh);
    }

    pub fn has_active_animations(&self) -> bool {
        (self.overlay.is_mapped() && self.overlay.window.has_active_animations())
            || (self.hud.is_mapped() && self.hud.window.has_active_animations())
    }

    pub fn screencopy_available(&self) -> bool {
        self.screencopy.is_some()
    }

    pub fn capture_in_flight(&self, purpose: CapturePurpose) -> bool {
        self.captures.iter().any(|c| c.purpose == purpose)
    }

    /// Starts copying the first output (the overlay itself is not included while it is
    /// unmapped). The result lands in [`Host::captured`] or [`Host::capture_failed`].
    pub fn request_capture(&mut self, purpose: CapturePurpose, qh: &QueueHandle<Self>) -> bool {
        let Some(manager) = self.screencopy.as_ref() else { return false };
        let Some(output) = self.output_state.outputs().next() else { return false };
        let frame = manager.capture_output(0, &output, qh, ());
        self.captures.push(PendingCapture { purpose, frame, buffer: None, y_invert: false });
        true
    }

    fn take_capture(&mut self, frame: &ZwlrScreencopyFrameV1) -> Option<PendingCapture> {
        let pos = self.captures.iter().position(|c| &c.frame == frame)?;
        Some(self.captures.remove(pos))
    }

    fn slot_for(&self, surface: &wl_surface::WlSurface) -> Option<Which> {
        if self.overlay.surface() == Some(surface) {
            Some(Which::Overlay)
        } else if self.hud.surface() == Some(surface) {
            Some(Which::Hud)
        } else {
            None
        }
    }

    fn slot_mut(&mut self, which: Which) -> &mut Slot {
        match which {
            Which::Overlay => &mut self.overlay,
            Which::Hud => &mut self.hud,
        }
    }
}

impl CompositorHandler for Host {
    fn scale_factor_changed(&mut self, _: &Connection, _: &QueueHandle<Self>, surface: &wl_surface::WlSurface, f: i32) {
        if let Some(which) = self.slot_for(surface) {
            let slot = self.slot_mut(which);
            if f != slot.scale && f > 0 {
                slot.scale = f;
                slot.resize();
            }
        }
    }
    fn transform_changed(&mut self, _: &Connection, _: &QueueHandle<Self>, _: &wl_surface::WlSurface, _: wl_output::Transform) {}
    fn frame(&mut self, _: &Connection, qh: &QueueHandle<Self>, surface: &wl_surface::WlSurface, _: u32) {
        if let Some(which) = self.slot_for(surface) {
            self.slot_mut(which).frame_pending = false;
            self.draw(qh);
        }
    }
    fn surface_enter(&mut self, _: &Connection, _: &QueueHandle<Self>, surface: &wl_surface::WlSurface, output: &wl_output::WlOutput) {
        if self.slot_for(surface) == Some(Which::Overlay) {
            self.origin = self.output_state.info(output).and_then(|i| i.logical_position).unwrap_or((0, 0));
        }
    }
    fn surface_leave(&mut self, _: &Connection, _: &QueueHandle<Self>, _: &wl_surface::WlSurface, _: &wl_output::WlOutput) {}
}

impl OutputHandler for Host {
    fn output_state(&mut self) -> &mut OutputState {
        &mut self.output_state
    }
    fn new_output(&mut self, _: &Connection, _: &QueueHandle<Self>, _: wl_output::WlOutput) {}
    fn update_output(&mut self, _: &Connection, _: &QueueHandle<Self>, _: wl_output::WlOutput) {}
    fn output_destroyed(&mut self, _: &Connection, _: &QueueHandle<Self>, _: wl_output::WlOutput) {}
}

impl LayerShellHandler for Host {
    fn closed(&mut self, _: &Connection, _: &QueueHandle<Self>, layer: &LayerSurface) {
        if self.overlay.layer.as_ref() == Some(layer) {
            self.lift_finger();
            self.overlay.unmap();
            self.overlay_closed_by_compositor = true;
        } else if self.hud.layer.as_ref() == Some(layer) {
            self.hud.unmap();
        }
    }
    fn configure(&mut self, _: &Connection, qh: &QueueHandle<Self>, layer: &LayerSurface, c: LayerSurfaceConfigure, _: u32) {
        let Some(which) = self.slot_for(layer.wl_surface()) else { return };
        let fallback = if which == Which::Hud { self.hud_size } else { (1280, 720) };
        let slot = self.slot_mut(which);
        let w = if c.new_size.0 == 0 { fallback.0 } else { c.new_size.0 };
        let h = if c.new_size.1 == 0 { fallback.1 } else { c.new_size.1 };
        let changed = (w, h) != (slot.width, slot.height) || !slot.configured || slot.pixels.is_empty();
        slot.width = w;
        slot.height = h;
        slot.configured = true;
        if changed {
            slot.resize();
        } else {
            slot.window.request_redraw();
        }
        slot.frame_pending = false;
        self.draw(qh);
    }
}

impl SeatHandler for Host {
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
        if cap == Capability::Keyboard && self.keyboard.is_none() {
            self.keyboard = self.seat_state.get_keyboard(qh, &seat, None).ok();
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
            self.lift_finger();
        }
        if cap == Capability::Keyboard {
            if let Some(k) = self.keyboard.take() {
                k.release();
            }
        }
    }
    fn remove_seat(&mut self, _: &Connection, _: &QueueHandle<Self>, _: wl_seat::WlSeat) {}
}

impl PointerHandler for Host {
    fn pointer_frame(&mut self, _: &Connection, _: &QueueHandle<Self>, _: &wl_pointer::WlPointer, events: &[PointerEvent]) {
        for e in events {
            // The HUD takes no input (empty input region), so only the overlay gets events.
            if self.slot_for(&e.surface) != Some(Which::Overlay) {
                continue;
            }
            if self.choosing {
                if let PointerEventKind::Press { button, .. } = e.kind {
                    self.chosen.push(button as u16);
                    self.choosing = false;
                    self.swallow = Some(button);
                }
                continue;
            }
            if let PointerEventKind::Release { button, .. } = e.kind {
                if self.swallow.take_if(|b| *b == button).is_some() {
                    continue;
                }
            }
            let position = LogicalPosition::new(e.position.0 as f32, e.position.1 as f32);
            let button = |b: u32| match b {
                0x110 => Some(PointerEventButton::Left),
                0x111 => Some(PointerEventButton::Right),
                0x112 => Some(PointerEventButton::Middle),
                _ => None,
            };
            let ev = match e.kind {
                PointerEventKind::Enter { .. } | PointerEventKind::Motion { .. } => WindowEvent::PointerMoved { position },
                PointerEventKind::Leave { .. } => WindowEvent::PointerExited,
                PointerEventKind::Press { button: b, .. } => match button(b) {
                    Some(button) => WindowEvent::PointerPressed { position, button },
                    None => continue,
                },
                PointerEventKind::Release { button: b, .. } => match button(b) {
                    Some(button) => WindowEvent::PointerReleased { position, button },
                    None => continue,
                },
                PointerEventKind::Axis { horizontal, vertical, .. } => {
                    let step = |a: smithay_client_toolkit::seat::pointer::AxisScroll| {
                        if a.discrete != 0 {
                            a.discrete as f32 * -40.0
                        } else {
                            -a.absolute as f32
                        }
                    };
                    WindowEvent::PointerScrolled { position, delta_x: step(horizontal), delta_y: step(vertical) }
                }
            };
            self.overlay.window.dispatch_event(ev);
        }
    }
}

impl Host {
    /// Ends the press of the finger, wherever it is.
    fn lift_finger(&mut self) {
        if let Some((_, position)) = self.finger.take() {
            self.overlay.window.dispatch_event(WindowEvent::PointerReleased { position, button: PointerEventButton::Left });
            self.overlay.window.dispatch_event(WindowEvent::PointerExited);
        }
    }
}

/// The first finger acts as the left button; more fingers have nothing to do here.
impl TouchHandler for Host {
    fn down(
        &mut self,
        _: &Connection,
        _: &QueueHandle<Self>,
        _: &wl_touch::WlTouch,
        _: u32,
        _: u32,
        surface: wl_surface::WlSurface,
        id: i32,
        position: (f64, f64),
    ) {
        if self.finger.is_some() || self.slot_for(&surface) != Some(Which::Overlay) {
            return;
        }
        let position = LogicalPosition::new(position.0 as f32, position.1 as f32);
        self.finger = Some((id, position));
        self.overlay.window.dispatch_event(WindowEvent::PointerMoved { position });
        self.overlay.window.dispatch_event(WindowEvent::PointerPressed { position, button: PointerEventButton::Left });
    }
    fn up(&mut self, _: &Connection, _: &QueueHandle<Self>, _: &wl_touch::WlTouch, _: u32, _: u32, id: i32) {
        if self.finger.is_some_and(|f| f.0 == id) {
            self.lift_finger();
        }
    }
    fn motion(&mut self, _: &Connection, _: &QueueHandle<Self>, _: &wl_touch::WlTouch, _: u32, id: i32, position: (f64, f64)) {
        if self.finger.is_some_and(|f| f.0 == id) {
            let position = LogicalPosition::new(position.0 as f32, position.1 as f32);
            self.finger = Some((id, position));
            self.overlay.window.dispatch_event(WindowEvent::PointerMoved { position });
        }
    }
    fn shape(&mut self, _: &Connection, _: &QueueHandle<Self>, _: &wl_touch::WlTouch, _: i32, _: f64, _: f64) {}
    fn orientation(&mut self, _: &Connection, _: &QueueHandle<Self>, _: &wl_touch::WlTouch, _: i32, _: f64) {}
    fn cancel(&mut self, _: &Connection, _: &QueueHandle<Self>, _: &wl_touch::WlTouch) {
        // The compositor took the finger for a gesture of its own: nothing here was pressed.
        if self.finger.take().is_some() {
            self.overlay.window.dispatch_event(WindowEvent::PointerExited);
        }
    }
}

/// evdev code of G, the same in every layout.
const KEY_G: u32 = 34;

/// Slint text for a key that is not plain text.
fn special_key(sym: Keysym) -> Option<Key> {
    Some(match sym {
        Keysym::Escape => Key::Escape,
        Keysym::Return | Keysym::KP_Enter => Key::Return,
        Keysym::BackSpace => Key::Backspace,
        Keysym::Delete | Keysym::KP_Delete => Key::Delete,
        Keysym::Tab => Key::Tab,
        Keysym::ISO_Left_Tab => Key::Backtab,
        Keysym::Left | Keysym::KP_Left => Key::LeftArrow,
        Keysym::Right | Keysym::KP_Right => Key::RightArrow,
        Keysym::Up | Keysym::KP_Up => Key::UpArrow,
        Keysym::Down | Keysym::KP_Down => Key::DownArrow,
        Keysym::Home | Keysym::KP_Home => Key::Home,
        Keysym::End | Keysym::KP_End => Key::End,
        Keysym::Shift_L | Keysym::Shift_R => Key::Shift,
        Keysym::Control_L | Keysym::Control_R => Key::Control,
        Keysym::Alt_L | Keysym::Alt_R => Key::Alt,
        _ => return None,
    })
}

fn key_text(event: &KeyEvent) -> Option<slint::SharedString> {
    if let Some(k) = special_key(event.keysym) {
        return Some(k.into());
    }
    event.utf8.as_ref().filter(|s| !s.is_empty() && !s.chars().any(char::is_control)).map(|s| s.as_str().into())
}

impl KeyboardHandler for Host {
    fn enter(&mut self, _: &Connection, _: &QueueHandle<Self>, _: &wl_keyboard::WlKeyboard, _: &wl_surface::WlSurface, _: u32, _: &[u32], _: &[Keysym]) {
        self.overlay.window.dispatch_event(WindowEvent::WindowActiveChanged(true));
    }
    fn leave(&mut self, _: &Connection, _: &QueueHandle<Self>, _: &wl_keyboard::WlKeyboard, _: &wl_surface::WlSurface, _: u32) {
        self.overlay.window.dispatch_event(WindowEvent::WindowActiveChanged(false));
    }
    fn press_key(&mut self, _: &Connection, _: &QueueHandle<Self>, _: &wl_keyboard::WlKeyboard, _: u32, event: KeyEvent) {
        if !self.overlay.is_mapped() {
            return;
        }
        if self.choosing {
            self.choosing = false;
            self.chosen.push(event.raw_code as u16);
            return;
        }
        // While the bar is open it gets every key, its own shortcut and Alt+F4 included: without
        // this neither closed it, and Alt+F4 never reached the game below.
        let closes = match event.keysym {
            Keysym::Escape => true,
            Keysym::F4 => self.modifiers.alt,
            _ => self.modifiers.logo && event.raw_code == KEY_G,
        };
        if closes {
            self.escape_pressed = true;
            return;
        }
        if let Some(text) = key_text(&event) {
            self.overlay.window.dispatch_event(WindowEvent::KeyPressed { text });
        }
    }
    fn release_key(&mut self, _: &Connection, _: &QueueHandle<Self>, _: &wl_keyboard::WlKeyboard, _: u32, event: KeyEvent) {
        if !self.overlay.is_mapped() {
            return;
        }
        if let Some(text) = key_text(&event) {
            self.overlay.window.dispatch_event(WindowEvent::KeyReleased { text });
        }
    }
    fn update_modifiers(&mut self, _: &Connection, _: &QueueHandle<Self>, _: &wl_keyboard::WlKeyboard, _: u32, modifiers: Modifiers, _: u32) {
        self.modifiers = modifiers;
    }
}

impl ShmHandler for Host {
    fn shm_state(&mut self) -> &mut Shm {
        &mut self.shm
    }
}

impl ProvidesRegistryState for Host {
    fn registry(&mut self) -> &mut RegistryState {
        &mut self.registry_state
    }
    registry_handlers![OutputState, SeatState];
}

impl Dispatch<ZwlrScreencopyManagerV1, ()> for Host {
    fn event(_: &mut Self, _: &ZwlrScreencopyManagerV1, _: <ZwlrScreencopyManagerV1 as Proxy>::Event, _: &(), _: &Connection, _: &QueueHandle<Self>) {}
}

impl Dispatch<ZwlrScreencopyFrameV1, ()> for Host {
    fn event(
        state: &mut Self,
        frame: &ZwlrScreencopyFrameV1,
        event: zwlr_screencopy_frame_v1::Event,
        _: &(),
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
        match event {
            zwlr_screencopy_frame_v1::Event::Buffer { format, width, height, stride } => {
                let Ok(format) = format.into_result() else {
                    state.fail_capture(frame);
                    return;
                };
                if !matches!(format, wl_shm::Format::Xrgb8888 | wl_shm::Format::Argb8888) {
                    state.fail_capture(frame);
                    return;
                }
                let need = (stride * height) as usize;
                if state.capture_pool.is_none() {
                    state.capture_pool = SlotPool::new(need.max(1), &state.shm).ok();
                }
                let Some(pool) = state.capture_pool.as_mut() else {
                    state.fail_capture(frame);
                    return;
                };
                let Ok((buffer, _)) = pool.create_buffer(width as i32, height as i32, stride as i32, format) else {
                    state.fail_capture(frame);
                    return;
                };
                frame.copy(buffer.wl_buffer());
                if let Some(c) = state.captures.iter_mut().find(|c| &c.frame == frame) {
                    c.buffer = Some((buffer, width, height, stride, format));
                }
            }
            zwlr_screencopy_frame_v1::Event::Flags { flags } => {
                if let Some(c) = state.captures.iter_mut().find(|c| &c.frame == frame) {
                    c.y_invert = flags
                        .into_result()
                        .is_ok_and(|f| f.contains(zwlr_screencopy_frame_v1::Flags::YInvert));
                }
            }
            zwlr_screencopy_frame_v1::Event::Ready { .. } => {
                let Some(capture) = state.take_capture(frame) else { return };
                frame.destroy();
                let Some((buffer, width, height, stride, _)) = capture.buffer else {
                    state.capture_failed.push(capture.purpose);
                    return;
                };
                let Some(pool) = state.capture_pool.as_mut() else { return };
                let Some(canvas) = buffer.canvas(pool) else {
                    state.capture_failed.push(capture.purpose);
                    return;
                };
                // Replay frames are scaled down right here (nearest pixel), so a full-size copy
                // is never made 30-60 times a second.
                let (dw, dh) = match capture.purpose {
                    CapturePurpose::Replay => crate::capture::replay_size(width, height),
                    CapturePurpose::Screenshot => (width, height),
                };
                let xs: Vec<usize> = (0..dw as usize).map(|x| (x * width as usize / dw as usize).min(width as usize - 1) * 4).collect();
                let mut rgba = vec![0u8; (dw * dh * 4) as usize];
                for (y, dst) in rgba.chunks_exact_mut(dw as usize * 4).enumerate() {
                    let sy = (y * height as usize / dh as usize).min(height as usize - 1);
                    let src_y = if capture.y_invert { height as usize - 1 - sy } else { sy };
                    let src = &canvas[src_y * stride as usize..src_y * stride as usize + width as usize * 4];
                    for (d, &sx) in dst.chunks_exact_mut(4).zip(xs.iter()) {
                        d.copy_from_slice(&[src[sx + 2], src[sx + 1], src[sx], 255]);
                    }
                }
                state.captured.push(CapturedFrame { purpose: capture.purpose, width: dw, height: dh, rgba });
            }
            zwlr_screencopy_frame_v1::Event::Failed => {
                state.fail_capture(frame);
            }
            _ => {}
        }
    }
}

impl Host {
    fn fail_capture(&mut self, frame: &ZwlrScreencopyFrameV1) {
        if let Some(c) = self.take_capture(frame) {
            self.capture_failed.push(c.purpose);
        }
        frame.destroy();
    }
}

delegate_compositor!(Host);
delegate_output!(Host);
delegate_shm!(Host);
delegate_seat!(Host);
delegate_pointer!(Host);
delegate_touch!(Host);
delegate_keyboard!(Host);
delegate_layer!(Host);
delegate_registry!(Host);
