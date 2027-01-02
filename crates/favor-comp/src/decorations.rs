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
const BTN_RIGHT: u32 = 0x111;
const DOUBLE_CLICK_MS: u32 = 350;
const DOUBLE_CLICK_DIST_SQ: f64 = 36.0;
/// Two taps of a finger land further apart than two clicks.
const DOUBLE_TAP_DIST_SQ: f64 = 28.0 * 28.0;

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
    one_size: bool,
    /// Sizes of the elements and of the text, in hundredths.
    sizes: [u32; 2],
    hovered: Option<HeaderButton>,
    pressed: Option<HeaderButton>,
    theme: DecorationTheme,
    /// Background opacity in 1/255 (255 = opaque; less for frosted-glass windows).
    bg_alpha: u8,
}

/// Interactive FavorOS server-side headerbar rendered via Slint (`WindowTitleBar`) into a cached buffer.
#[derive(Debug, Clone, Default)]
pub struct FavorHeaderBar {
    pub pointer_loc: Option<Point<f64, Logical>>,
    pub width: u32,
    pub hovered: Option<HeaderButton>,
    pub pressed: Option<HeaderButton>,
    /// The window has one size: there is no maximize button.
    pub one_size: bool,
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
    fn button_center_x(width: u32, one_size: bool, btn: HeaderButton) -> f32 {
        let from_right = match btn {
            HeaderButton::Close => BUTTON_RIGHT_MARGIN,
            HeaderButton::Maximize => BUTTON_RIGHT_MARGIN + BUTTON_SPACING,
            HeaderButton::Minimize if one_size => BUTTON_RIGHT_MARGIN + BUTTON_SPACING,
            HeaderButton::Minimize => BUTTON_RIGHT_MARGIN + BUTTON_SPACING * 2.0,
        };
        width as f32 - from_right * favor_shell::elements()
    }

    pub fn hit_test_button(&self, loc: Point<f64, Logical>) -> Option<HeaderButton> {
        if self.width < 120 || loc.y < 0.0 || loc.y > HEADER_BAR_HEIGHT as f64 {
            return None;
        }
        for btn in [HeaderButton::Close, HeaderButton::Maximize, HeaderButton::Minimize] {
            if self.one_size && btn == HeaderButton::Maximize {
                continue;
            }
            let cx = Self::button_center_x(self.width, self.one_size, btn) as f64;
            let cy = BUTTON_CENTER_Y as f64;
            let dx = loc.x - cx;
            let dy = loc.y - cy;
            let radius = BUTTON_HIT_RADIUS * f64::from(favor_shell::elements());
            if dx * dx + dy * dy <= radius * radius {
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

    fn is_double(&self, loc: Point<f64, Logical>, time: u32, dist_sq: f64) -> bool {
        self.last_click_ms.is_some_and(|prev| {
            let d = loc - self.last_click_pos;
            time.wrapping_sub(prev) <= DOUBLE_CLICK_MS && d.x * d.x + d.y * d.y <= dist_sq
        })
    }

    /// Handle pointer button press/release on the SSD headerbar.
    pub fn pointer_button<BackendData: Backend + 'static>(
        &mut self,
        seat: &Seat<FavorState<BackendData>>,
        state: &mut FavorState<BackendData>,
        window: &WindowElement,
        event: &ButtonEvent,
    ) {
        if event.button == BTN_RIGHT && event.state == ButtonState::Pressed {
            let id = window.id();
            // Asked for after the click: the pointer is locked while it is being delivered, and
            // `current_location()` here would wait for itself for ever.
            state.handle.insert_idle(move |data| {
                let at = data.pointer.current_location();
                data.open_window_menu(id, Some(at));
            });
        }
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
                    let is_double = self.is_double(loc, event.time, DOUBLE_CLICK_DIST_SQ);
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
        time: u32,
    ) {
        let loc = self.pointer_loc.unwrap_or_default();
        if let Some(btn) = self.hit_test_button(loc) {
            self.pressed = Some(btn);
            self.last_click_ms = None;
        } else if self.is_double(loc, time, DOUBLE_TAP_DIST_SQ) {
            self.pressed = None;
            self.last_click_ms = None;
            let id = window.id();
            state.handle.insert_idle(move |data| {
                let _ = data.wm_toggle_maximize(id);
            });
        } else {
            self.pressed = None;
            self.last_click_ms = Some(time);
            self.last_click_pos = loc;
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
        bg_alpha: f32,
    ) {
        self.width = width;
        let bg_alpha = (bg_alpha.clamp(0.0, 1.0) * 255.0).round() as u8;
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
            one_size: self.one_size,
            sizes: [favor_shell::elements(), favor_shell::text()].map(|v| (v * 100.0).round() as u32),
            hovered: self.hovered,
            pressed: self.pressed,
            theme,
            bg_alpha,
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
            one_size: self.one_size,
            hovered: HeaderButton::to_slint(self.hovered),
            pressed: HeaderButton::to_slint(self.pressed),
            dark: theme.dark,
            accent_rgb: theme.accent_rgb,
        };

        let (phys_w, phys_h, mut pixels) = match render_titlebar_rgba(&params) {
            Ok(rendered) => rendered,
            Err(err) => {
                warn!("Failed to render Slint SSD titlebar: {err}");
                return;
            }
        };

        let glass = bg_alpha < 255;
        if glass {
            let ref_x = ((13.0 * clamped_scale).round() as u32).min(phys_w.saturating_sub(1));
            make_background_translucent(&mut pixels, phys_w, phys_h, ref_x, f32::from(bg_alpha) / 255.0);
        }

        let buf_size = Size::from((phys_w as i32, phys_h as i32));
        // Only the part outside the rounded top corners is opaque. Marking the whole buffer
        // opaque made the renderer skip blending there: the transparent corner pixels showed
        // as white wedges above every window.
        let opaque = if glass {
            Vec::new()
        } else if rounded && !maximized {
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

    /// The headerbar's colour where it meets the client (RGBA, 0..1).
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

/// Makes the titlebar's background translucent (`bg_alpha`) while the title, buttons and accent
/// line stay opaque: each row's background is the pixel at `ref_x` (left of the title, inside the
/// rounded corner's straight part); a pixel's distance from it decides how much of it is
/// foreground. Works on premultiplied RGBA.
pub fn make_background_translucent(px: &mut [u8], w: u32, h: u32, ref_x: u32, bg_alpha: f32) {
    const FG_THRESHOLD: f32 = 0.12;
    let (w, h) = (w as usize, h as usize);
    if w == 0 || px.len() < w * h * 4 {
        return;
    }
    let fade = 1.0 - bg_alpha.clamp(0.0, 1.0);
    for y in 0..h {
        let row = &mut px[y * w * 4..(y + 1) * w * 4];
        let r = ref_x as usize * 4;
        let ra = f32::from(row[r + 3]) / 255.0;
        if ra <= 0.0 {
            continue;
        }
        // Background colour of this row, un-premultiplied.
        let bg = [
            f32::from(row[r]) / 255.0 / ra,
            f32::from(row[r + 1]) / 255.0 / ra,
            f32::from(row[r + 2]) / 255.0 / ra,
        ];
        for p in row.chunks_exact_mut(4) {
            let a = f32::from(p[3]) / 255.0;
            if a <= 0.0 {
                continue;
            }
            let c = [f32::from(p[0]) / 255.0, f32::from(p[1]) / 255.0, f32::from(p[2]) / 255.0];
            let diff = (0..3).map(|i| (c[i] - bg[i] * a).abs()).fold(0.0_f32, f32::max);
            let fg = (diff / FG_THRESHOLD).clamp(0.0, 1.0);
            // Remove the background share that should let the glass through.
            let cut = (1.0 - fg) * fade;
            for i in 0..3 {
                p[i] = ((c[i] - cut * bg[i] * a).max(0.0) * 255.0).round() as u8;
            }
            p[3] = ((a * (1.0 - cut)) * 255.0).round() as u8;
        }
    }
}

#[cfg(test)]
mod tests {
    use super::make_background_translucent;

    #[test]
    fn glass_titlebar_keeps_text_opaque_and_background_translucent() {
        // One row: background, white title pixel, background, transparent corner.
        let bg = [30u8, 41, 67, 255];
        let mut px: Vec<u8> = [bg, [255, 255, 255, 255], bg, [0, 0, 0, 0]].concat();
        make_background_translucent(&mut px, 4, 1, 0, 0.8);
        // Background: premultiplied at 80 %.
        assert_eq!(&px[0..4], &[24, 33, 54, 204]);
        assert_eq!(&px[8..12], &[24, 33, 54, 204]);
        // Title stays fully opaque and unchanged.
        assert_eq!(&px[4..8], &[255, 255, 255, 255]);
        // Transparent pixels stay transparent.
        assert_eq!(&px[12..16], &[0, 0, 0, 0]);

        // Opaque request: nothing changes.
        let mut same: Vec<u8> = [bg, [255, 255, 255, 255]].concat();
        let orig = same.clone();
        make_background_translucent(&mut same, 2, 1, 0, 1.0);
        assert_eq!(same, orig);
    }
}
