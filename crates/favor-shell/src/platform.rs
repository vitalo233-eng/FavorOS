//! Custom Slint `Platform` and per-layer `WindowAdapter` for embedding UI layers in `favor-comp`.

use std::cell::{Cell, RefCell};
use std::rc::{Rc, Weak};
use std::time::Duration;

use i_slint_core::window::{InputMethodRequest, WindowAdapterInternal};
use slint::platform::femtovg_renderer::FemtoVGRenderer;
use slint::platform::software_renderer::{PremultipliedRgbaColor, RepaintBufferType, SoftwareRenderer};
use slint::platform::{
    Clipboard, Key, Platform, PointerEventButton, SetPlatformError, WindowAdapter, WindowEvent,
    WindowEventDispatchResult,
};
use slint::{LogicalPosition, LogicalSize, PhysicalSize, SharedString, WindowSize};

use crate::gl_layer::GlLayer;

thread_local! {
    static NEXT_ADAPTER: RefCell<Option<Rc<dyn WindowAdapter>>> = const { RefCell::new(None) };
    static ANY_REDRAW: Cell<bool> = const { Cell::new(false) };
    /// The layer whose text field has the keys, and the text cursor there: x, y, height.
    static TEXT_FIELD: Cell<Option<(usize, [f32; 3])>> = const { Cell::new(None) };
}

/// The text cursor of the shell's field that has the keys (x, y, height in its layer).
pub fn text_field() -> Option<[f32; 3]> {
    TEXT_FIELD.get().map(|(_, caret)| caret)
}

/// Where the text of the clipboard comes from.
type ClipboardSource = Box<dyn Fn() -> Option<String>>;

thread_local! {
    static CLIPBOARD: RefCell<Option<ClipboardSource>> = const { RefCell::new(None) };
    /// Nothing is pasted or copied while a layer that keeps to itself is served.
    static CLIPBOARD_SHUT: Cell<bool> = const { Cell::new(false) };
    static COPIED: RefCell<Option<String>> = const { RefCell::new(None) };
    static FELT: RefCell<Vec<String>> = const { RefCell::new(Vec::new()) };
}

/// The fields of the shell paste what `source` says.
pub fn set_clipboard_source(source: impl Fn() -> Option<String> + 'static) {
    CLIPBOARD.with(|c| *c.borrow_mut() = Some(Box::new(source)));
}

/// What was copied in a field of the shell since the last call.
pub fn take_copied() -> Option<String> {
    COPIED.take()
}

/// What a finger on text should feel since the last call.
pub fn take_felt() -> Vec<String> {
    FELT.take()
}

/// While it lives, the pointer events of the shell are done by a finger: text fields then behave as
/// in Android.
pub struct ByFinger(bool);

impl ByFinger {
    #[allow(clippy::new_without_default)]
    pub fn new() -> Self {
        Self(i_slint_core::touch_text::set_by_finger(true))
    }

    /// Its press was held back this long.
    pub fn after(waited: Duration) -> Self {
        i_slint_core::touch_text::set_waited(waited);
        Self::new()
    }
}

impl Drop for ByFinger {
    fn drop(&mut self) {
        i_slint_core::touch_text::set_by_finger(self.0);
        if !self.0 {
            i_slint_core::touch_text::set_waited(Duration::ZERO);
        }
    }
}

/// A finger that rests now means text, not a menu.
pub fn finger_is_on_text() -> bool {
    i_slint_core::touch_text::finger_is_on_text()
}

struct ShellPlatform;

impl Platform for ShellPlatform {
    fn create_window_adapter(&self) -> Result<Rc<dyn WindowAdapter>, slint::PlatformError> {
        NEXT_ADAPTER
            .with(|slot| slot.borrow_mut().take())
            .ok_or_else(|| slint::PlatformError::Other("no prepared Slint layer adapter".into()))
    }

    fn clipboard_text(&self, clipboard: Clipboard) -> Option<String> {
        if CLIPBOARD_SHUT.get() || !matches!(clipboard, Clipboard::DefaultClipboard) {
            return None;
        }
        CLIPBOARD.with(|c| c.borrow().as_ref().and_then(|source| source()))
    }

    fn set_clipboard_text(&self, text: &str, clipboard: Clipboard) {
        if !CLIPBOARD_SHUT.get() && matches!(clipboard, Clipboard::DefaultClipboard) {
            COPIED.set(Some(text.to_string()));
        }
    }
}

/// Installs the FavorOS Slint platform once per thread. Safe to call multiple times.
pub fn init_platform() -> Result<(), String> {
    i_slint_core::touch_text::set_feel(|what| FELT.with(|f| f.borrow_mut().push(what.to_string())));
    match slint::platform::set_platform(Box::new(ShellPlatform)) {
        Ok(()) | Err(SetPlatformError::AlreadySet) => Ok(()),
        Err(err) => Err(format!("set_platform failed: {err}")),
    }
}

/// Runs `f` with `adapter` queued for the next Slint component instantiation.
pub fn with_prepared_adapter<T>(
    adapter: Rc<dyn WindowAdapter>,
    f: impl FnOnce() -> Result<T, slint::PlatformError>,
) -> Result<T, slint::PlatformError> {
    NEXT_ADAPTER.with(|slot| {
        *slot.borrow_mut() = Some(adapter);
    });
    let res = f();
    NEXT_ADAPTER.with(|slot| {
        let _ = slot.borrow_mut().take();
    });
    res
}

/// Advances Slint timers and animations (call once per frame or timer wakeup).
pub fn update_timers_and_animations() {
    slint::platform::update_timers_and_animations();
}

/// Returns how long calloop may sleep before the next Slint timer needs to fire.
pub fn duration_until_next_timer_update() -> Option<Duration> {
    slint::platform::duration_until_next_timer_update()
}

/// Returns `true` if any shell layer requested a redraw since the last check, resetting the flag.
pub fn take_any_redraw() -> bool {
    ANY_REDRAW.with(|flag| flag.replace(false))
}

/// Concrete rendering backend owned by a [`LayerWindowAdapter`].
pub enum LayerRenderer {
    FemtoVG {
        renderer: FemtoVGRenderer,
        gl: Rc<GlLayer>,
    },
    Software {
        renderer: SoftwareRenderer,
    },
}

/// Per-layer Slint `WindowAdapter` supporting both GPU (FemtoVG) and CPU (Software) backends.
pub struct LayerWindowAdapter {
    window: slint::Window,
    renderer: LayerRenderer,
    size: Cell<PhysicalSize>,
    scale: Cell<f32>,
    needs_redraw: Cell<bool>,
    /// Drawn at `crate::elements` over the scale of the output; pointer positions follow.
    whole: Cell<bool>,
    /// The scale Slint knows.
    shown_scale: Cell<f32>,
    /// See `keep_clipboard_out`.
    private: Cell<bool>,
}

impl LayerWindowAdapter {
    /// Creates a GPU-backed Slint window adapter bound to `gl`.
    pub fn new_gl(gl: Rc<GlLayer>, scale: f32) -> Result<Rc<Self>, String> {
        let renderer = FemtoVGRenderer::new(gl.slint_interface())
            .map_err(|e| format!("FemtoVGRenderer init failed: {e}"))?;
        let (w, h) = gl.size();
        let scale = sanitize_scale(scale);
        let adapter = Rc::new_cyclic(|weak: &Weak<Self>| Self {
            window: slint::Window::new(weak.clone() as Weak<dyn WindowAdapter>),
            renderer: LayerRenderer::FemtoVG { renderer, gl },
            size: Cell::new(PhysicalSize::new(w.max(1), h.max(1))),
            scale: Cell::new(scale),
            needs_redraw: Cell::new(true),
            whole: Cell::new(false),
            shown_scale: Cell::new(scale),
            private: Cell::new(false),
        });
        Ok(adapter)
    }

    /// Creates a CPU software-rendered Slint window adapter (Pixman fallback and SSD titlebars).
    pub fn new_software(
        logical_w: u32,
        logical_h: u32,
        scale: f32,
        repaint_type: RepaintBufferType,
    ) -> Rc<Self> {
        let scale = sanitize_scale(scale);
        let phys_w = ((logical_w.max(1) as f32) * scale).round().max(1.0) as u32;
        let phys_h = ((logical_h.max(1) as f32) * scale).round().max(1.0) as u32;
        Rc::new_cyclic(|weak: &Weak<Self>| Self {
            window: slint::Window::new(weak.clone() as Weak<dyn WindowAdapter>),
            renderer: LayerRenderer::Software {
                renderer: SoftwareRenderer::new_with_repaint_buffer_type(repaint_type),
            },
            size: Cell::new(PhysicalSize::new(phys_w, phys_h)),
            scale: Cell::new(scale),
            needs_redraw: Cell::new(true),
            whole: Cell::new(false),
            shown_scale: Cell::new(scale),
            private: Cell::new(false),
        })
    }

    /// The layer fills its place on the screen, and what is on it is drawn larger or smaller with
    /// [`crate::elements`]. Set before the first geometry.
    pub fn scale_with_elements(&self) {
        self.whole.set(true);
    }

    fn zoom(&self) -> f32 {
        if self.whole.get() { crate::elements() } else { 1.0 }
    }

    /// Updates logical size and scale factor, resizing the GPU FBO when applicable.
    /// Returns `true` if physical dimensions or scale changed.
    pub fn set_logical_size_and_scale(&self, logical_w: u32, logical_h: u32, scale: f32) -> bool {
        let logical_w = logical_w.max(1);
        let logical_h = logical_h.max(1);
        let scale = sanitize_scale(scale);
        let phys_w = ((logical_w as f32) * scale).round().max(1.0) as u32;
        let phys_h = ((logical_h as f32) * scale).round().max(1.0) as u32;
        let new_phys = PhysicalSize::new(phys_w, phys_h);

        let zoom = self.zoom();
        let shown = scale * zoom;
        let scale_changed = (self.shown_scale.get() - shown).abs() > 1e-4;
        let size_changed = self.size.get() != new_phys;

        if scale_changed {
            self.scale.set(scale);
            self.shown_scale.set(shown);
            self.window
                .dispatch_event(WindowEvent::ScaleFactorChanged { scale_factor: shown });
        }

        if size_changed {
            self.size.set(new_phys);
            if let LayerRenderer::FemtoVG { gl, .. } = &self.renderer {
                gl.resize(phys_w, phys_h);
            }
        }

        if scale_changed || size_changed {
            self.window.dispatch_event(WindowEvent::Resized {
                size: LogicalSize::new(logical_w as f32 / zoom, logical_h as f32 / zoom),
            });
            self.request_redraw_now();
            true
        } else {
            false
        }
    }

    /// Sends initial `ScaleFactorChanged` + `Resized` events after `component.show()`.
    pub fn sync_initial_geometry(&self, logical_w: u32, logical_h: u32, scale: f32) {
        let logical_w = logical_w.max(1);
        let logical_h = logical_h.max(1);
        let scale = sanitize_scale(scale);
        let phys_w = ((logical_w as f32) * scale).round().max(1.0) as u32;
        let phys_h = ((logical_h as f32) * scale).round().max(1.0) as u32;
        let zoom = self.zoom();
        self.scale.set(scale);
        self.shown_scale.set(scale * zoom);
        self.size.set(PhysicalSize::new(phys_w, phys_h));
        if let LayerRenderer::FemtoVG { gl, .. } = &self.renderer {
            gl.resize(phys_w, phys_h);
        }
        self.window
            .dispatch_event(WindowEvent::ScaleFactorChanged { scale_factor: scale * zoom });
        self.window.dispatch_event(WindowEvent::Resized {
            size: LogicalSize::new(logical_w as f32 / zoom, logical_h as f32 / zoom),
        });
        self.request_redraw_now();
    }

    /// Physical pixel size `(width, height)`.
    pub fn physical_size(&self) -> (u32, u32) {
        let s = self.size.get();
        (s.width, s.height)
    }

    /// Current UI scale factor.
    pub fn scale_factor(&self) -> f32 {
        self.scale.get()
    }

    /// Returns `true` if a redraw has been requested and not yet rendered.
    pub fn needs_redraw(&self) -> bool {
        self.needs_redraw.get()
    }

    /// Marks this layer as needing a redraw.
    pub fn request_redraw_now(&self) {
        self.needs_redraw.set(true);
        ANY_REDRAW.with(|flag| flag.set(true));
    }

    /// Returns `true` while Slint animations are actively running on this layer.
    pub fn has_active_animations(&self) -> bool {
        self.window.has_active_animations()
    }

    /// The lock screen: nobody may read the clipboard in its field, or leave something in it.
    pub fn keep_clipboard_out(&self) {
        self.private.set(true);
    }

    /// Whether a press here is for a handle or the toolbar of text.
    pub fn text_is_at(&self, x: f32, y: f32) -> bool {
        let k = self.zoom();
        let at = i_slint_core::lengths::LogicalPoint::new(x / k, y / k);
        i_slint_core::window::WindowInner::from_pub(&self.window).text_is_at(at)
    }

    /// Delivers a Slint `WindowEvent` to this layer.
    pub fn dispatch_event(&self, event: WindowEvent) -> WindowEventDispatchResult {
        let k = self.zoom();
        let inner = |p: LogicalPosition| LogicalPosition::new(p.x / k, p.y / k);
        let event = match event {
            _ if k == 1.0 => event,
            WindowEvent::PointerMoved { position } => WindowEvent::PointerMoved { position: inner(position) },
            WindowEvent::PointerPressed { position, button } => WindowEvent::PointerPressed { position: inner(position), button },
            WindowEvent::PointerReleased { position, button } => WindowEvent::PointerReleased { position: inner(position), button },
            WindowEvent::PointerScrolled { position, delta_x, delta_y } => {
                WindowEvent::PointerScrolled { position: inner(position), delta_x, delta_y }
            }
            other => other,
        };
        let was = CLIPBOARD_SHUT.replace(self.private.get());
        let done = self.window.dispatch_event_with_result(event);
        CLIPBOARD_SHUT.set(was);
        done.unwrap_or(WindowEventDispatchResult::Rejected)
    }

    /// Returns the underlying `GlLayer` if this adapter uses FemtoVG.
    pub fn gl_layer(&self) -> Option<&Rc<GlLayer>> {
        match &self.renderer {
            LayerRenderer::FemtoVG { gl, .. } => Some(gl),
            LayerRenderer::Software { .. } => None,
        }
    }

    /// Renders with FemtoVG if dirty (or animating). Returns `Ok(Some(gl_generation))` when drawn.
    pub fn render_gl_if_needed(&self) -> Result<Option<u64>, String> {
        let should_draw = self.needs_redraw.replace(false) || self.has_active_animations();
        if !should_draw {
            return Ok(None);
        }
        match &self.renderer {
            LayerRenderer::FemtoVG { renderer, gl } => {
                gl.render(renderer)?;
                Ok(Some(gl.generation()))
            }
            LayerRenderer::Software { .. } => Err("render_gl_if_needed called on software layer".into()),
        }
    }

    /// Renders with `SoftwareRenderer` into `buf` if dirty (or animating).
    /// Returns `Some(damage_rects)` as `(x, y, width, height)` in physical pixels when drawn.
    pub fn render_software_if_needed(
        &self,
        buf: &mut [PremultipliedRgbaColor],
        pixel_stride: usize,
    ) -> Option<Vec<(i32, i32, i32, i32)>> {
        let should_draw = self.needs_redraw.replace(false) || self.has_active_animations();
        if !should_draw {
            return None;
        }
        match &self.renderer {
            LayerRenderer::Software { renderer } => {
                let region = renderer.render(buf, pixel_stride);
                let rects: Vec<(i32, i32, i32, i32)> = region
                    .iter()
                    .filter(|(_, sz)| sz.width > 0 && sz.height > 0)
                    .map(|(pos, sz)| (pos.x, pos.y, sz.width as i32, sz.height as i32))
                    .collect();
                Some(rects)
            }
            LayerRenderer::FemtoVG { .. } => None,
        }
    }
}

impl WindowAdapter for LayerWindowAdapter {
    fn window(&self) -> &slint::Window {
        &self.window
    }

    fn size(&self) -> PhysicalSize {
        self.size.get()
    }

    fn set_size(&self, size: WindowSize) {
        let sf = self.shown_scale.get();
        let phys = size.to_physical(sf);
        self.size
            .set(PhysicalSize::new(phys.width.max(1), phys.height.max(1)));
        let logical = size.to_logical(sf);
        self.window
            .dispatch_event(WindowEvent::Resized { size: logical });
        self.request_redraw_now();
    }

    fn request_redraw(&self) {
        self.needs_redraw.set(true);
        ANY_REDRAW.with(|flag| flag.set(true));
    }

    fn renderer(&self) -> &dyn slint::platform::Renderer {
        match &self.renderer {
            LayerRenderer::FemtoVG { renderer, .. } => renderer,
            LayerRenderer::Software { renderer } => renderer,
        }
    }

    fn internal(&self, _: i_slint_core::InternalToken) -> Option<&dyn WindowAdapterInternal> {
        Some(self)
    }
}

impl WindowAdapterInternal for LayerWindowAdapter {
    fn input_method_request(&self, request: InputMethodRequest) {
        let me = std::ptr::from_ref(self) as usize;
        match request {
            InputMethodRequest::Enable(p) | InputMethodRequest::Update(p) => {
                let at = p.cursor_rect_origin;
                // In pixels of the screen, whoever scales the layer.
                let k = self.zoom();
                TEXT_FIELD.set(Some((me, [at.x * k, at.y * k, p.cursor_rect_size.height * k])));
            }
            InputMethodRequest::Disable if TEXT_FIELD.get().is_some_and(|(who, _)| who == me) => TEXT_FIELD.set(None),
            _ => {}
        }
    }
}

impl Drop for LayerWindowAdapter {
    fn drop(&mut self) {
        let me = std::ptr::from_ref(self) as usize;
        if TEXT_FIELD.get().is_some_and(|(who, _)| who == me) {
            TEXT_FIELD.set(None);
        }
    }
}

fn sanitize_scale(scale: f32) -> f32 {
    if scale.is_finite() && scale > 0.1 {
        scale.clamp(0.5, 4.0)
    } else {
        1.0
    }
}

/// Maps Linux evdev pointer button codes (`BTN_LEFT`, etc.) to Slint `PointerEventButton`.
pub fn evdev_button_to_slint(code: u32) -> PointerEventButton {
    match code {
        0x110 => PointerEventButton::Left,
        0x111 => PointerEventButton::Right,
        0x112 => PointerEventButton::Middle,
        0x113 => PointerEventButton::Back,
        0x114 => PointerEventButton::Forward,
        _ => PointerEventButton::Other,
    }
}

/// Maps an XKB keysym and optional UTF-8 string to the `SharedString` expected by Slint's
/// `WindowEvent::KeyPressed` / `WindowEvent::KeyReleased`.
pub fn xkb_keysym_to_slint_text(keysym: u32, utf8: Option<&str>) -> Option<SharedString> {
    let special = match keysym {
        0xff08 => Some(Key::Backspace),
        0xff09 => Some(Key::Tab),
        0xfe20 => Some(Key::Backtab),
        0xff0d | 0xff8d => Some(Key::Return),
        0xff1b => Some(Key::Escape),
        0xffff => Some(Key::Delete),
        0xff50 | 0xff95 => Some(Key::Home),
        0xff51 | 0xff96 => Some(Key::LeftArrow),
        0xff52 | 0xff97 => Some(Key::UpArrow),
        0xff53 | 0xff98 => Some(Key::RightArrow),
        0xff54 | 0xff99 => Some(Key::DownArrow),
        0xff55 | 0xff9a => Some(Key::PageUp),
        0xff56 | 0xff9b => Some(Key::PageDown),
        0xff57 | 0xff9c => Some(Key::End),
        0xff63 | 0xff9e => Some(Key::Insert),
        0xffe1 | 0xffe2 => Some(Key::Shift),
        0xffe3 | 0xffe4 => Some(Key::Control),
        0xffe9 => Some(Key::Alt),
        0xffea | 0xfe03 => Some(Key::AltGr),
        0xffeb | 0xffec => Some(Key::Meta),
        0xffbe => Some(Key::F1),
        0xffbf => Some(Key::F2),
        0xffc0 => Some(Key::F3),
        0xffc1 => Some(Key::F4),
        0xffc2 => Some(Key::F5),
        0xffc3 => Some(Key::F6),
        0xffc4 => Some(Key::F7),
        0xffc5 => Some(Key::F8),
        0xffc6 => Some(Key::F9),
        0xffc7 => Some(Key::F10),
        0xffc8 => Some(Key::F11),
        0xffc9 => Some(Key::F12),
        _ => None,
    };
    if let Some(key) = special {
        return Some(key.into());
    }
    if let Some(text) = utf8 {
        if !text.is_empty() && !text.chars().all(|c| c == '\0') {
            return Some(SharedString::from(text));
        }
    }
    None
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn evdev_and_xkb_mappings_cover_standard_inputs() {
        assert_eq!(evdev_button_to_slint(0x110), PointerEventButton::Left);
        assert_eq!(evdev_button_to_slint(0x111), PointerEventButton::Right);
        assert_eq!(evdev_button_to_slint(0x112), PointerEventButton::Middle);
        assert_eq!(evdev_button_to_slint(0x113), PointerEventButton::Back);
        assert_eq!(evdev_button_to_slint(0x114), PointerEventButton::Forward);

        assert_eq!(xkb_keysym_to_slint_text(0xff0d, None), Some(Key::Return.into()));
        assert_eq!(xkb_keysym_to_slint_text(0xff1b, None), Some(Key::Escape.into()));
        assert_eq!(xkb_keysym_to_slint_text(0xff51, None), Some(Key::LeftArrow.into()));
        assert_eq!(xkb_keysym_to_slint_text(0x0061, Some("a")), Some(SharedString::from("a")));
        assert_eq!(xkb_keysym_to_slint_text(0x06c1, Some("а")), Some(SharedString::from("а")));
        assert_eq!(xkb_keysym_to_slint_text(0x0000, Some("")), None);
    }
}
