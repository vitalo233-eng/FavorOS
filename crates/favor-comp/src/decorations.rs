use smithay::{
    backend::{
        allocator::Fourcc,
        input::ButtonState,
        renderer::{
            element::{
                memory::{MemoryRenderBuffer, MemoryRenderBufferRenderElement},
                Kind,
            },
            ImportMem, Renderer,
        },
    },
    desktop::WindowSurface,
    input::{pointer::ButtonEvent, Seat},
    utils::{Logical, Physical, Point, Rectangle, Serial, Size, Transform},
};
use tracing::warn;
use favor_config::Appearance;
use favor_shell::titlebar::{render_titlebar_rgba, TitleBarButton, TitleBarParams};

use crate::{shell::WindowElement, state::Backend, FavorState};

/// Height of the server-side FavorOS titlebar in logical pixels.
pub const HEADER_BAR_HEIGHT: i32 = 38;
/// Corner radius of floating/snapped windows and top SSD headerbar corners in logical pixels.
pub const WINDOW_CORNER_RADIUS: f32 = 12.0;

const BTN_LEFT: u32 = 0x110;
const DOUBLE_CLICK_MS: u32 = 350;
const DOUBLE_CLICK_DIST_SQ: f64 = 36.0;

const BUTTON_HIT_RADIUS: f64 = 14.5;
const BUTTON_SPACING: f32 = 32.0;
const BUTTON_RIGHT_MARGIN: f32 = 22.0;
const BUTTON_CENTER_Y: f32 = HEADER_BAR_HEIGHT as f32 * 0.5;

/// Right-aligned circular headerbar buttons in FavorOS order: Minimize, Maximize, Close.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum HeaderButton {
    Minimize,
    Maximize,
    Close,
}

impl HeaderButton {
    fn to_slint(btn: Option<Self>) -> TitleBarButton {
        match btn {
            None => TitleBarButton::None,
            Some(HeaderButton::Minimize) => TitleBarButton::Minimize,
            Some(HeaderButton::Maximize) => TitleBarButton::Maximize,
            Some(HeaderButton::Close) => TitleBarButton::Close,
        }
    }
}

/// Color palette for server-side window decorations derived from `favor_config::Appearance`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct DecorationTheme {
    pub dark: bool,
    pub accent_rgb: [u8; 3],
}

impl Default for DecorationTheme {
    fn default() -> Self {
        Self::from_appearance(&Appearance::default())
    }
}

impl DecorationTheme {
    pub fn from_appearance(appearance: &Appearance) -> Self {
        let rgb = appearance.accent.rgb();
        Self {
            dark: appearance.dark,
            accent_rgb: [
                ((rgb >> 16) & 0xFF) as u8,
                ((rgb >> 8) & 0xFF) as u8,
                (rgb & 0xFF) as u8,
            ],
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
struct HeaderCacheKey {
    width: u32,
    scale_centi: u32,
    title: String,
    active: bool,
    maximized: bool,
    rounded: bool,
    hovered: Option<HeaderButton>,
    pressed: Option<HeaderButton>,
    theme: DecorationTheme,
}

/// Interactive FavorOS server-side headerbar rendered via Slint (`WindowTitleBar`) into a cached buffer.
#[derive(Debug, Clone, Default)]
pub struct FavorHeaderBar {
    pub pointer_loc: Option<Point<f64, Logical>>,
    pub width: u32,
    pub hovered: Option<HeaderButton>,
    pub pressed: Option<HeaderButton>,
    last_click_ms: Option<u32>,
    last_click_pos: Point<f64, Logical>,
    buffer: Option<MemoryRenderBuffer>,
    buffer_phys_size: Size<i32, Logical>,
    cache_key: Option<HeaderCacheKey>,
    /// Colour of the headerbar's bottom row (straight RGBA, 0..1), for the strip under the
    /// client's top corners.
    base_color: [f32; 4],
    /// Cached solid buffer for that strip (same id across frames: no needless damage).
    strip: Option<smithay::backend::renderer::element::solid::SolidColorBuffer>,
}

impl FavorHeaderBar {
    fn button_center_x(width: u32, btn: HeaderButton) -> f32 {
        let w = width as f32;
        match btn {
            HeaderButton::Close => w - BUTTON_RIGHT_MARGIN,
            HeaderButton::Maximize => w - BUTTON_RIGHT_MARGIN - BUTTON_SPACING,
            HeaderButton::Minimize => w - BUTTON_RIGHT_MARGIN - BUTTON_SPACING * 2.0,
        }
    }

    pub fn hit_test_button(&self, loc: Point<f64, Logical>) -> Option<HeaderButton> {
        if self.width < 120 || loc.y < 0.0 || loc.y > HEADER_BAR_HEIGHT as f64 {
            return None;
        }
        for btn in [HeaderButton::Close, HeaderButton::Maximize, HeaderButton::Minimize] {
            let cx = Self::button_center_x(self.width, btn) as f64;
            let cy = BUTTON_CENTER_Y as f64;
            let dx = loc.x - cx;
            let dy = loc.y - cy;
            if dx * dx + dy * dy <= BUTTON_HIT_RADIUS * BUTTON_HIT_RADIUS {
                return Some(btn);
            }
        }
        None
    }

    /// Update hover state on pointer enter/motion. Returns `true` if visual state changed.
    pub fn pointer_motion(&mut self, loc: Point<f64, Logical>) -> bool {
        self.pointer_loc = Some(loc);
        let new_hover = self.hit_test_button(loc);
        if new_hover != self.hovered {
            self.hovered = new_hover;
            true
        } else {
            false
        }
    }

    /// Clear hover/press state on pointer leave. Returns `true` if visual state changed.
    pub fn pointer_leave(&mut self) -> bool {
        self.pointer_loc = None;
        let changed = self.hovered.is_some() || self.pressed.is_some();
        self.hovered = None;
        self.pressed = None;
        changed
    }

    /// Handle pointer button press/release on the SSD headerbar.
    pub fn pointer_button<BackendData: Backend + 'static>(
        &mut self,
        seat: &Seat<FavorState<BackendData>>,
        state: &mut FavorState<BackendData>,
        window: &WindowElement,
        event: &ButtonEvent,
    ) {
        if event.button != BTN_LEFT {
            return;
        }
        let loc = self.pointer_loc.unwrap_or_default();
        let hit = self.hit_test_button(loc);

        match event.state {
            ButtonState::Pressed => {
                if let Some(btn) = hit {
                    self.pressed = Some(btn);
                    self.last_click_ms = None;
                } else {
                    self.pressed = None;
                    let is_double = self.last_click_ms.is_some_and(|prev| {
                        let dt = event.time.wrapping_sub(prev);
                        let dx = loc.x - self.last_click_pos.x;
                        let dy = loc.y - self.last_click_pos.y;
                        dt <= DOUBLE_CLICK_MS && (dx * dx + dy * dy) <= DOUBLE_CLICK_DIST_SQ
                    });
                    if is_double {
                        self.last_click_ms = None;
                        let id = window.id();
                        state.handle.insert_idle(move |data| {
                            let _ = data.wm_toggle_maximize(id);
                        });
                    } else {
                        self.last_click_ms = Some(event.time);
                        self.last_click_pos = loc;
                        let serial = event.serial;
                        match window.0.underlying_surface() {
                            WindowSurface::Wayland(w) => {
                                let seat = seat.clone();
                                let toplevel = w.clone();
                                state.handle.insert_idle(move |data| {
                                    data.move_request_xdg(&toplevel, &seat, serial);
                                });
                            }
                            WindowSurface::X11(x) => {
                                let x = x.clone();
                                state.handle.insert_idle(move |data| data.move_request_x11(&x));
                            }
                        }
                    }
                }
            }
            ButtonState::Released => {
                let pressed = self.pressed.take();
                if let (Some(p), Some(h)) = (pressed, hit) {
                    if p == h {
                        let id = window.id();
                        match p {
                            HeaderButton::Minimize => {
                                state.handle.insert_idle(move |data| {
                                    let _ = data.wm_minimize_window(id);
                                });
                            }
                            HeaderButton::Maximize => {
                                state.handle.insert_idle(move |data| {
                                    let _ = data.wm_toggle_maximize(id);
                                });
                            }
                            HeaderButton::Close => {
                                state.handle.insert_idle(move |data| {
                                    let _ = data.wm_close_window(id);
                                });
                            }
                        }
                    }
                }
            }
        }
    }

    pub fn touch_down<BackendData: Backend + 'static>(
        &mut self,
        seat: &Seat<FavorState<BackendData>>,
        state: &mut FavorState<BackendData>,
        window: &WindowElement,
        serial: Serial,
    ) {
        let loc = self.pointer_loc.unwrap_or_default();
        if let Some(btn) = self.hit_test_button(loc) {
            self.pressed = Some(btn);
        } else {
            self.pressed = None;
            match window.0.underlying_surface() {
                WindowSurface::Wayland(w) => {
                    let seat = seat.clone();
                    let toplevel = w.clone();
                    state.handle.insert_idle(move |data| {
                        data.move_request_xdg(&toplevel, &seat, serial);
                    });
                }
                WindowSurface::X11(x) => {
                    let x = x.clone();
                    state.handle.insert_idle(move |data| data.move_request_x11(&x));
                }
            }
        }
    }

    pub fn touch_up<BackendData: Backend + 'static>(
        &mut self,
        state: &mut FavorState<BackendData>,
        window: &WindowElement,
    ) {
        let loc = self.pointer_loc.unwrap_or_default();
        let hit = self.hit_test_button(loc);
        if let (Some(p), Some(h)) = (self.pressed.take(), hit) {
            if p == h {
                let id = window.id();
                match p {
                    HeaderButton::Minimize => {
                        state.handle.insert_idle(move |data| {
                            let _ = data.wm_minimize_window(id);
                        });
                    }
                    HeaderButton::Maximize => {
                        state.handle.insert_idle(move |data| {
                            let _ = data.wm_toggle_maximize(id);
                        });
                    }
                    HeaderButton::Close => {
                        state.handle.insert_idle(move |data| {
                            let _ = data.wm_close_window(id);
                        });
                    }
                }
            }
        }
    }

    /// Ensure the Slint-rendered RGBA headerbar buffer is up-to-date for the given window parameters.
    #[allow(clippy::too_many_arguments)]
    pub fn ensure_buffer(
        &mut self,
        width: u32,
        scale: f64,
        title: &str,
        active: bool,
        maximized: bool,
        rounded: bool,
        theme: DecorationTheme,
    ) {
        self.width = width;
        if width == 0 {
            self.buffer = None;
            self.cache_key = None;
            return;
        }

        let clamped_scale = scale.clamp(1.0, 3.0);
        let scale_centi = (clamped_scale * 100.0).round() as u32;
        let key = HeaderCacheKey {
            width,
            scale_centi,
            title: title.to_string(),
            active,
            maximized,
            rounded,
            hovered: self.hovered,
            pressed: self.pressed,
            theme,
        };

        if self.cache_key.as_ref() == Some(&key) && self.buffer.is_some() {
            return;
        }

        let params = TitleBarParams {
            width,
            height: HEADER_BAR_HEIGHT as u32,
            scale: scale_centi as f32 / 100.0,
            title,
            active,
            maximized,
            rounded,
            hovered: HeaderButton::to_slint(self.hovered),
            pressed: HeaderButton::to_slint(self.pressed),
            dark: theme.dark,
            accent_rgb: theme.accent_rgb,
        };

        let (phys_w, phys_h, pixels) = match render_titlebar_rgba(&params) {
            Ok(rendered) => rendered,
            Err(err) => {
                warn!("Failed to render Slint SSD titlebar: {err}");
                return;
            }
        };

        let buf_size = Size::from((phys_w as i32, phys_h as i32));
        // Only the part outside the rounded top corners is opaque. Marking the whole buffer
        // opaque made the renderer skip blending there: the transparent corner pixels showed
        // as white wedges above every window.
        let opaque = if rounded && !maximized {
            let r = ((WINDOW_CORNER_RADIUS as f64) * clamped_scale).ceil() as i32;
            let (w, h) = (phys_w as i32, phys_h as i32);
            if w > 2 * r && h > r {
                vec![
                    Rectangle::new((r, 0).into(), (w - 2 * r, r).into()),
                    Rectangle::new((0, r).into(), (w, h - r).into()),
                ]
            } else {
                Vec::new()
            }
        } else {
            vec![Rectangle::from_size(buf_size)]
        };
        let buffer = MemoryRenderBuffer::from_slice(
            &pixels,
            Fourcc::Abgr8888,
            buf_size,
            1,
            Transform::Normal,
            Some(opaque),
        );

        // Bottom row, middle pixel (RGBA bytes).
        let (cx, cy) = (phys_w as usize / 2, (phys_h as usize).saturating_sub(1));
        let i = (cy * phys_w as usize + cx) * 4;
        if let Some(px) = pixels.get(i..i + 4) {
            self.base_color = [px[0] as f32 / 255.0, px[1] as f32 / 255.0, px[2] as f32 / 255.0, px[3] as f32 / 255.0];
        }
        self.buffer = Some(buffer);
        self.buffer_phys_size = Size::from((phys_w as i32, phys_h as i32));
        self.cache_key = Some(key);
    }

    /// The headerbar's colour where it meets the client (straight RGBA, 0..1).
    pub fn base_color(&self) -> [f32; 4] {
        self.base_color
    }

    /// The strip buffer (premultiplied `color`), reused while size and colour stay the same.
    pub fn strip_buffer(
        &mut self,
        size: Size<i32, Logical>,
        color: [f32; 4],
    ) -> smithay::backend::renderer::element::solid::SolidColorBuffer {
        match self.strip.as_mut() {
            Some(buf) => buf.update(size, color),
            None => {
                self.strip = Some(smithay::backend::renderer::element::solid::SolidColorBuffer::new(size, color))
            }
        }
        self.strip.clone().unwrap_or_else(|| smithay::backend::renderer::element::solid::SolidColorBuffer::new(size, color))
    }

    /// Create a render element for the headerbar at `location` in physical coordinates.
    pub fn render_element<R>(
        &self,
        renderer: &mut R,
        location: Point<f64, Physical>,
        dst_size: Size<i32, Logical>,
        alpha: f32,
    ) -> Option<MemoryRenderBufferRenderElement<R>>
    where
        R: Renderer + ImportMem,
        R::TextureId: Clone + Send + 'static,
    {
        let buffer = self.buffer.as_ref()?;
        let src = Rectangle::from_size(self.buffer_phys_size.to_f64());
        match MemoryRenderBufferRenderElement::from_buffer(
            renderer,
            location,
            buffer,
            Some(alpha),
            Some(src),
            Some(dst_size),
            Kind::Unspecified,
        ) {
            Ok(elem) => Some(elem),
            Err(err) => {
                warn!("Failed to create headerbar render element: {err}");
                None
            }
        }
    }
}
