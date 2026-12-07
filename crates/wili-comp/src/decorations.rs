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
use wili_config::Appearance;

use crate::{shell::WindowElement, state::Backend, WiliState};

/// Height of the server-side WiLi titlebar in logical pixels.
pub const HEADER_BAR_HEIGHT: i32 = 38;
/// Corner radius of floating/snapped windows and top SSD headerbar corners in logical pixels.
pub const WINDOW_CORNER_RADIUS: f32 = 12.0;

const BTN_LEFT: u32 = 0x110;
const DOUBLE_CLICK_MS: u32 = 350;
const DOUBLE_CLICK_DIST_SQ: f64 = 36.0;

const BUTTON_RADIUS: f32 = 11.5;
const BUTTON_HIT_RADIUS: f64 = 14.5;
const BUTTON_SPACING: f32 = 32.0;
const BUTTON_RIGHT_MARGIN: f32 = 22.0;
const BUTTON_CENTER_Y: f32 = HEADER_BAR_HEIGHT as f32 * 0.5;

/// Right-aligned circular headerbar buttons in WiLi order: Minimize, Maximize, Close.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum HeaderButton {
    Minimize,
    Maximize,
    Close,
}

/// Color palette for server-side window decorations derived from `wili_config::Appearance`.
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
    scale_step: u32,
    title: String,
    active: bool,
    maximized: bool,
    rounded: bool,
    hovered: Option<HeaderButton>,
    pressed: Option<HeaderButton>,
    theme: DecorationTheme,
}

/// Interactive WiLi server-side headerbar rendered into a cached RGBA buffer.
#[derive(Debug, Clone, Default)]
pub struct WiliHeaderBar {
    pub pointer_loc: Option<Point<f64, Logical>>,
    pub width: u32,
    pub hovered: Option<HeaderButton>,
    pub pressed: Option<HeaderButton>,
    last_click_ms: Option<u32>,
    last_click_pos: Point<f64, Logical>,
    buffer: Option<MemoryRenderBuffer>,
    cache_key: Option<HeaderCacheKey>,
}

impl WiliHeaderBar {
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
        seat: &Seat<WiliState<BackendData>>,
        state: &mut WiliState<BackendData>,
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
        seat: &Seat<WiliState<BackendData>>,
        state: &mut WiliState<BackendData>,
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
            }
        }
    }

    pub fn touch_up<BackendData: Backend + 'static>(
        &mut self,
        state: &mut WiliState<BackendData>,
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

    /// Ensure the rasterized RGBA headerbar buffer is up-to-date for the given window parameters.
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

        let scale_step = (scale.clamp(1.0, 3.0).ceil() as u32).max(1);
        let key = HeaderCacheKey {
            width,
            scale_step,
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

        let buf_w = (width * scale_step) as i32;
        let buf_h = HEADER_BAR_HEIGHT * scale_step as i32;
        let pixels = rasterize_headerbar(
            width,
            HEADER_BAR_HEIGHT as u32,
            scale_step,
            title,
            active,
            maximized,
            rounded,
            self.hovered,
            self.pressed,
            theme,
        );

        let size = Size::from((buf_w, buf_h));
        let buffer = MemoryRenderBuffer::from_slice(
            &pixels,
            Fourcc::Abgr8888,
            size,
            scale_step as i32,
            Transform::Normal,
            Some(vec![Rectangle::from_size(size)]),
        );

        self.buffer = Some(buffer);
        self.cache_key = Some(key);
    }

    /// Create a render element for the headerbar at `dst_rect` in physical coordinates.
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
        match MemoryRenderBufferRenderElement::from_buffer(
            renderer,
            location,
            buffer,
            Some(alpha),
            None,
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

#[allow(clippy::too_many_arguments)]
fn rasterize_headerbar(
    logical_w: u32,
    logical_h: u32,
    scale: u32,
    title: &str,
    active: bool,
    maximized: bool,
    rounded: bool,
    hovered: Option<HeaderButton>,
    pressed: Option<HeaderButton>,
    theme: DecorationTheme,
) -> Vec<u8> {
    let w = (logical_w * scale) as usize;
    let h = (logical_h * scale) as usize;
    let s = scale as f32;
    let wf = logical_w as f32;
    let hf = logical_h as f32;
    let radius = if rounded && !maximized {
        WINDOW_CORNER_RADIUS
    } else {
        0.0
    };

    let [ar, ag, ab] = theme.accent_rgb;

    // Theme-aware active/inactive headerbar colors (top -> bottom subtle gradient).
    let (bg_top, bg_bot, top_hl, bot_border, title_rgba) = if theme.dark {
        if active {
            // Subtle accent tint blended into active deep-navy header so focused window stands out.
            let top = [
                mix_u8(0x1E, ar, 0.08),
                mix_u8(0x29, ag, 0.08),
                mix_u8(0x43, ab, 0.08),
                255u8,
            ];
            let bot = [
                mix_u8(0x16, ar, 0.05),
                mix_u8(0x1F, ag, 0.05),
                mix_u8(0x35, ab, 0.05),
                255u8,
            ];
            (top, bot, [255, 255, 255, 34], [255, 255, 255, 22], [0xF4, 0xF7, 0xFC, 255])
        } else {
            (
                [0x11, 0x17, 0x26, 255],
                [0x0F, 0x15, 0x22, 255],
                [255, 255, 255, 14],
                [255, 255, 255, 14],
                [0x82, 0x90, 0xA8, 255],
            )
        }
    } else if active {
        let top = [
            mix_u8(0xFA, ar, 0.05),
            mix_u8(0xFC, ag, 0.05),
            mix_u8(0xFF, ab, 0.05),
            255u8,
        ];
        let bot = [0xEE, 0xF3, 0xFB, 255];
        (top, bot, [255, 255, 255, 190], [0x0F, 0x17, 0x2A, 28], [0x0F, 0x17, 0x2A, 255])
    } else {
        (
            [0xE4, 0xEA, 0xF4, 255],
            [0xDE, 0xE5, 0xF0, 255],
            [255, 255, 255, 110],
            [0x0F, 0x17, 0x2A, 18],
            [0x64, 0x74, 0x8B, 255],
        )
    };

    let mut pixels = vec![0u8; w * h * 4];

    for py in 0..h {
        let ly = (py as f32 + 0.5) / s;
        let grad_t = (ly / hf).clamp(0.0, 1.0);
        let base_r = lerp_f32(bg_top[0] as f32, bg_bot[0] as f32, grad_t);
        let base_g = lerp_f32(bg_top[1] as f32, bg_bot[1] as f32, grad_t);
        let base_b = lerp_f32(bg_top[2] as f32, bg_bot[2] as f32, grad_t);

        for px in 0..w {
            let lx = (px as f32 + 0.5) / s;

            // Top-left and top-right rounded corner mask (bottom edge connects flush to client).
            let corner_cov = top_rounded_coverage(lx, ly, wf, radius, s);
            if corner_cov <= 0.0 {
                continue;
            }

            let mut col = [base_r, base_g, base_b, 255.0];

            // Subtle 1 px top highlight inside rounded border.
            if ly < 1.2 {
                let k = (1.2 - ly).clamp(0.0, 1.0) * (top_hl[3] as f32 / 255.0);
                col = blend_over_f(col, [top_hl[0] as f32, top_hl[1] as f32, top_hl[2] as f32, k * 255.0]);
            }

            // Subtle 1 px bottom separator between titlebar and window client surface.
            if ly >= hf - 1.0 {
                let k = (bot_border[3] as f32 / 255.0).clamp(0.0, 1.0);
                col = blend_over_f(
                    col,
                    [bot_border[0] as f32, bot_border[1] as f32, bot_border[2] as f32, k * 255.0],
                );
            }

            // Active accent bar at top center (subtle 2 px indicator strip).
            if active && ly < 2.0 && lx > radius + 12.0 && lx < wf - radius - 12.0 {
                let edge_fade = ((lx - (radius + 12.0)) / 24.0)
                    .min(((wf - radius - 12.0) - lx) / 24.0)
                    .clamp(0.0, 1.0);
                let a = edge_fade * if theme.dark { 0.35 } else { 0.45 };
                col = blend_over_f(col, [ar as f32, ag as f32, ab as f32, a * 255.0]);
            }

            // Premultiply by rounded corner coverage for clean alpha compositing.
            let out_a = (corner_cov * 255.0).round().clamp(0.0, 255.0) as u8;
            let idx = (py * w + px) * 4;
            pixels[idx] = (col[0] * corner_cov).round().clamp(0.0, 255.0) as u8;
            pixels[idx + 1] = (col[1] * corner_cov).round().clamp(0.0, 255.0) as u8;
            pixels[idx + 2] = (col[2] * corner_cov).round().clamp(0.0, 255.0) as u8;
            pixels[idx + 3] = out_a;
        }
    }

    // Draw the three right-aligned circular buttons (Minimize, Maximize, Close).
    if logical_w >= 120 {
        for btn in [HeaderButton::Minimize, HeaderButton::Maximize, HeaderButton::Close] {
            let cx = WiliHeaderBar::button_center_x(logical_w, btn);
            let is_hover = hovered == Some(btn);
            let is_press = pressed == Some(btn);
            draw_header_button(
                &mut pixels,
                w,
                h,
                s,
                cx,
                BUTTON_CENTER_Y,
                btn,
                active,
                maximized,
                is_hover,
                is_press,
                theme,
            );
        }
    }

    // Draw centered title text, keeping clear of left margin and right buttons.
    if !title.is_empty() && logical_w >= 140 {
        let right_reserved = 112.0_f32;
        let left_margin = 16.0_f32;
        let max_text_w = (wf - right_reserved - left_margin).max(0.0);
        if max_text_w >= 24.0 {
            // Prefer true visual centering across the full titlebar when it fits without colliding
            // with the button cluster; otherwise center in the remaining available band.
            let full_text_w = measure_text(title);
            let display_title = truncate_text(title, max_text_w);
            let text_w = measure_text(&display_title);

            let centered_x = (wf - text_w) * 0.5;
            let x = if full_text_w <= max_text_w
                && centered_x >= left_margin
                && centered_x + text_w <= wf - right_reserved
            {
                centered_x
            } else {
                left_margin + ((max_text_w - text_w) * 0.5).max(0.0)
            };
            let y = (hf - GLYPH_DRAW_H) * 0.5;
            draw_text(&mut pixels, w, h, s, x, y, &display_title, title_rgba);
        }
    }

    pixels
}

fn top_rounded_coverage(lx: f32, ly: f32, wf: f32, radius: f32, scale: f32) -> f32 {
    if radius <= 0.0 || ly >= radius {
        return 1.0;
    }
    let aa = 0.75 / scale.max(1.0);
    if lx < radius {
        let dx = radius - lx;
        let dy = radius - ly;
        let dist = (dx * dx + dy * dy).sqrt() - radius;
        ((aa - dist) / (2.0 * aa)).clamp(0.0, 1.0)
    } else if lx > wf - radius {
        let dx = lx - (wf - radius);
        let dy = radius - ly;
        let dist = (dx * dx + dy * dy).sqrt() - radius;
        ((aa - dist) / (2.0 * aa)).clamp(0.0, 1.0)
    } else {
        1.0
    }
}

#[allow(clippy::too_many_arguments)]
fn draw_header_button(
    pixels: &mut [u8],
    w: usize,
    h: usize,
    scale: f32,
    cx: f32,
    cy: f32,
    btn: HeaderButton,
    active: bool,
    maximized: bool,
    hovered: bool,
    pressed: bool,
    theme: DecorationTheme,
) {
    let [ar, ag, ab] = theme.accent_rgb;

    let (circle_rgba, glyph_rgba) = match btn {
        HeaderButton::Minimize => {
            if pressed {
                ([0xD9, 0x9B, 0x0C, 245], [0x09, 0x10, 0x1D, 255])
            } else if hovered {
                ([0xFB, 0xBF, 0x24, 235], [0x09, 0x10, 0x1D, 255])
            } else if theme.dark {
                let a = if active { 28 } else { 15 };
                let g: u8 = if active { 0xD8 } else { 0x7A };
                ([255, 255, 255, a], [g, g, g.saturating_add(12), 235])
            } else {
                let a = if active { 22 } else { 12 };
                let g: u8 = if active { 0x33 } else { 0x78 };
                ([0x0F, 0x17, 0x2A, a], [g, g.saturating_add(12), g.saturating_add(24), 235])
            }
        }
        HeaderButton::Maximize => {
            if pressed {
                (
                    [mix_u8(ar, 0, 0.2), mix_u8(ag, 0, 0.2), mix_u8(ab, 0, 0.2), 245],
                    [0x04, 0x11, 0x1F, 255],
                )
            } else if hovered {
                ([ar, ag, ab, 235], [0x04, 0x11, 0x1F, 255])
            } else if theme.dark {
                let a = if active { 28 } else { 15 };
                let g: u8 = if active { 0xD8 } else { 0x7A };
                ([255, 255, 255, a], [g, g, g.saturating_add(12), 235])
            } else {
                let a = if active { 22 } else { 12 };
                let g: u8 = if active { 0x33 } else { 0x78 };
                ([0x0F, 0x17, 0x2A, a], [g, g.saturating_add(12), g.saturating_add(24), 235])
            }
        }
        HeaderButton::Close => {
            if pressed {
                ([0xD6, 0x38, 0x54, 255], [255, 255, 255, 255])
            } else if hovered {
                ([0xFB, 0x5B, 0x74, 245], [255, 255, 255, 255])
            } else if theme.dark {
                let a = if active { 56 } else { 22 };
                let g = if active { [0xFD, 0xA4, 0xAF, 245] } else { [0x94, 0x86, 0x90, 210] };
                ([0xFB, 0x71, 0x85, a], g)
            } else {
                let a = if active { 34 } else { 16 };
                let g = if active { [0xBE, 0x12, 0x3C, 235] } else { [0x88, 0x6A, 0x74, 210] };
                ([0xE1, 0x1D, 0x48, a], g)
            }
        }
    };

    let min_x = ((cx - BUTTON_RADIUS - 2.0) * scale).floor().max(0.0) as usize;
    let max_x = ((cx + BUTTON_RADIUS + 2.0) * scale).ceil().min(w as f32) as usize;
    let min_y = ((cy - BUTTON_RADIUS - 2.0) * scale).floor().max(0.0) as usize;
    let max_y = ((cy + BUTTON_RADIUS + 2.0) * scale).ceil().min(h as f32) as usize;
    let aa = 0.75 / scale.max(1.0);

    for py in min_y..max_y {
        let ly = (py as f32 + 0.5) / scale;
        for px in min_x..max_x {
            let lx = (px as f32 + 0.5) / scale;
            let dx = lx - cx;
            let dy = ly - cy;

            // Circular badge fill.
            let dist = (dx * dx + dy * dy).sqrt() - BUTTON_RADIUS;
            let cov = ((aa - dist) / (2.0 * aa)).clamp(0.0, 1.0);
            if cov > 0.0 {
                blend_pixel_premul(pixels, w, px, py, circle_rgba, cov);
            }

            // Crisp icon glyph inside the circular badge.
            let glyph_cov = match btn {
                HeaderButton::Minimize => {
                    let sd = sd_segment(dx, dy, -4.0, 0.5, 4.0, 0.5) - 0.85;
                    ((aa - sd) / (2.0 * aa)).clamp(0.0, 1.0)
                }
                HeaderButton::Maximize => {
                    if maximized {
                        // Overlapping double-square restore icon.
                        let front = sd_box_outline(dx + 1.0, dy - 1.0, 3.0, 3.0, 0.75);
                        let back_full = sd_box_outline(dx - 1.2, dy + 1.2, 3.0, 3.0, 0.75);
                        // Clip back square where front square covers it.
                        let in_front = (dx + 1.0).abs() < 2.6 && (dy - 1.0).abs() < 2.6;
                        let sd = if in_front { front } else { front.min(back_full) };
                        ((aa - sd) / (2.0 * aa)).clamp(0.0, 1.0)
                    } else {
                        let sd = sd_box_outline(dx, dy, 3.8, 3.8, 0.8);
                        ((aa - sd) / (2.0 * aa)).clamp(0.0, 1.0)
                    }
                }
                HeaderButton::Close => {
                    let d1 = sd_segment(dx, dy, -3.5, -3.5, 3.5, 3.5) - 0.85;
                    let d2 = sd_segment(dx, dy, -3.5, 3.5, 3.5, -3.5) - 0.85;
                    let sd = d1.min(d2);
                    ((aa - sd) / (2.0 * aa)).clamp(0.0, 1.0)
                }
            };
            if glyph_cov > 0.0 {
                blend_pixel_premul(pixels, w, px, py, glyph_rgba, glyph_cov);
            }
        }
    }
}

fn sd_segment(px: f32, py: f32, ax: f32, ay: f32, bx: f32, by: f32) -> f32 {
    let pax = px - ax;
    let pay = py - ay;
    let bax = bx - ax;
    let bay = by - ay;
    let h = ((pax * bax + pay * bay) / (bax * bax + bay * bay)).clamp(0.0, 1.0);
    let dx = pax - bax * h;
    let dy = pay - bay * h;
    (dx * dx + dy * dy).sqrt()
}

fn sd_box_outline(px: f32, py: f32, half_w: f32, half_h: f32, half_stroke: f32) -> f32 {
    let qx = px.abs() - half_w;
    let qy = py.abs() - half_h;
    let outside = (qx.max(0.0).powi(2) + qy.max(0.0).powi(2)).sqrt();
    let inside = qx.max(qy).min(0.0);
    (outside + inside).abs() - half_stroke
}

fn blend_pixel_premul(pixels: &mut [u8], w: usize, px: usize, py: usize, rgba: [u8; 4], cov: f32) {
    let idx = (py * w + px) * 4;
    let dst_a = pixels[idx + 3] as f32 / 255.0;
    if dst_a <= 0.001 {
        return;
    }
    let src_a = (rgba[3] as f32 / 255.0) * cov;
    let inv = 1.0 - src_a;
    // Keep the outer rounded mask alpha (`dst_a`) intact while blending over premultiplied color.
    let r = (rgba[0] as f32 * src_a * dst_a) + (pixels[idx] as f32 * inv);
    let g = (rgba[1] as f32 * src_a * dst_a) + (pixels[idx + 1] as f32 * inv);
    let b = (rgba[2] as f32 * src_a * dst_a) + (pixels[idx + 2] as f32 * inv);
    pixels[idx] = r.round().clamp(0.0, 255.0) as u8;
    pixels[idx + 1] = g.round().clamp(0.0, 255.0) as u8;
    pixels[idx + 2] = b.round().clamp(0.0, 255.0) as u8;
}

fn blend_over_f(dst: [f32; 4], src: [f32; 4]) -> [f32; 4] {
    let a = (src[3] / 255.0).clamp(0.0, 1.0);
    let inv = 1.0 - a;
    [
        src[0] * a + dst[0] * inv,
        src[1] * a + dst[1] * inv,
        src[2] * a + dst[2] * inv,
        dst[3],
    ]
}

fn lerp_f32(a: f32, b: f32, t: f32) -> f32 {
    a + (b - a) * t
}

fn mix_u8(a: u8, b: u8, t: f32) -> u8 {
    lerp_f32(a as f32, b as f32, t).round().clamp(0.0, 255.0) as u8
}

// ---------------------------------------------------------------------------
// Crisp embedded proportional 5x7 sans-serif font (ASCII + Russian/Ukrainian Cyrillic)
// Scaled cleanly to ~14 px logical height for centered window titles.
// ---------------------------------------------------------------------------

const GLYPH_SCALE: f32 = 1.85;
const GLYPH_DRAW_H: f32 = 7.0 * GLYPH_SCALE;
const GLYPH_GAP: f32 = 1.6;

fn glyph_advance(ch: char) -> f32 {
    if ch == ' ' {
        return 4.5 * GLYPH_SCALE;
    }
    let bitmap = glyph_bitmap(ch);
    let mut max_col = 2u8;
    for &row in &bitmap {
        for col in 0..5 {
            if (row & (1 << (4 - col))) != 0 {
                max_col = max_col.max(col + 1);
            }
        }
    }
    (max_col as f32) * GLYPH_SCALE + GLYPH_GAP
}

fn measure_text(text: &str) -> f32 {
    let mut w = 0.0_f32;
    for ch in text.chars() {
        w += glyph_advance(ch);
    }
    (w - GLYPH_GAP).max(0.0)
}

fn truncate_text(text: &str, max_width: f32) -> String {
    if measure_text(text) <= max_width {
        return text.to_string();
    }
    let ellipsis_w = measure_text("...");
    let budget = (max_width - ellipsis_w).max(0.0);
    let mut out = String::new();
    let mut used = 0.0_f32;
    for ch in text.chars() {
        let adv = glyph_advance(ch);
        if used + adv > budget {
            break;
        }
        out.push(ch);
        used += adv;
    }
    out.push_str("...");
    out
}

#[allow(clippy::too_many_arguments)]
fn draw_text(
    pixels: &mut [u8],
    w: usize,
    h: usize,
    scale: f32,
    start_x: f32,
    start_y: f32,
    text: &str,
    rgba: [u8; 4],
) {
    let mut cursor_x = start_x;
    for ch in text.chars() {
        if ch != ' ' {
            let bitmap = glyph_bitmap(ch);
            draw_glyph(pixels, w, h, scale, cursor_x, start_y, &bitmap, rgba);
        }
        cursor_x += glyph_advance(ch);
    }
}

#[allow(clippy::too_many_arguments)]
fn draw_glyph(
    pixels: &mut [u8],
    w: usize,
    h: usize,
    scale: f32,
    gx: f32,
    gy: f32,
    bitmap: &[u8; 7],
    rgba: [u8; 4],
) {
    let cell = GLYPH_SCALE;
    let x0 = (gx * scale).floor().max(0.0) as usize;
    let y0 = (gy * scale).floor().max(0.0) as usize;
    let x1 = ((gx + 5.0 * cell) * scale).ceil().min(w as f32) as usize;
    let y1 = ((gy + 7.0 * cell) * scale).ceil().min(h as f32) as usize;

    for py in y0..y1 {
        let ly = (py as f32 + 0.5) / scale - gy;
        let fy = ly / cell;
        let row = fy.floor() as i32;
        if !(0..7).contains(&row) {
            continue;
        }
        let bits = bitmap[row as usize];
        if bits == 0 {
            continue;
        }
        for px in x0..x1 {
            let lx = (px as f32 + 0.5) / scale - gx;
            let fx = lx / cell;
            let col = fx.floor() as i32;
            if !(0..5).contains(&col) {
                continue;
            }
            if (bits & (1 << (4 - col))) != 0 {
                // Slight soft edge smoothing inside each glyph cell.
                let edge_x = ((fx - col as f32).min(1.0 - (fx - col as f32)) * 3.0).clamp(0.45, 1.0);
                let edge_y = ((fy - row as f32).min(1.0 - (fy - row as f32)) * 3.0).clamp(0.45, 1.0);
                let cov = (edge_x * edge_y).clamp(0.0, 1.0);
                blend_pixel_premul(pixels, w, px, py, rgba, cov);
            }
        }
    }
}

fn glyph_bitmap(ch: char) -> [u8; 7] {
    match ch {
        '!' => [0b00100, 0b00100, 0b00100, 0b00100, 0b00100, 0b00000, 0b00100],
        '"' => [0b01010, 0b01010, 0b00000, 0b00000, 0b00000, 0b00000, 0b00000],
        '#' => [0b01010, 0b11111, 0b01010, 0b01010, 0b11111, 0b01010, 0b00000],
        '$' => [0b00100, 0b01111, 0b10100, 0b01110, 0b00101, 0b11110, 0b00100],
        '%' => [0b11001, 0b11010, 0b00100, 0b01000, 0b10110, 0b00110, 0b00000],
        '&' => [0b01100, 0b10010, 0b10100, 0b01000, 0b10101, 0b10010, 0b01101],
        '\'' => [0b00100, 0b00100, 0b00000, 0b00000, 0b00000, 0b00000, 0b00000],
        '(' => [0b00010, 0b00100, 0b01000, 0b01000, 0b01000, 0b00100, 0b00010],
        ')' => [0b01000, 0b00100, 0b00010, 0b00010, 0b00010, 0b00100, 0b01000],
        '*' => [0b00000, 0b01010, 0b00100, 0b11111, 0b00100, 0b01010, 0b00000],
        '+' => [0b00000, 0b00100, 0b00100, 0b11111, 0b00100, 0b00100, 0b00000],
        ',' => [0b00000, 0b00000, 0b00000, 0b00000, 0b00100, 0b00100, 0b01000],
        '-' | '—' | '–' => [0b00000, 0b00000, 0b00000, 0b11111, 0b00000, 0b00000, 0b00000],
        '.' => [0b00000, 0b00000, 0b00000, 0b00000, 0b00000, 0b00100, 0b00100],
        '/' => [0b00001, 0b00010, 0b00100, 0b00100, 0b01000, 0b10000, 0b00000],
        '0' => [0b01110, 0b10001, 0b10011, 0b10101, 0b11001, 0b10001, 0b01110],
        '1' => [0b00100, 0b01100, 0b00100, 0b00100, 0b00100, 0b00100, 0b01110],
        '2' => [0b01110, 0b10001, 0b00001, 0b00110, 0b01000, 0b10000, 0b11111],
        '3' => [0b01110, 0b10001, 0b00001, 0b00110, 0b00001, 0b10001, 0b01110],
        '4' => [0b00010, 0b00110, 0b01010, 0b10010, 0b11111, 0b00010, 0b00010],
        '5' => [0b11111, 0b10000, 0b11110, 0b00001, 0b00001, 0b10001, 0b01110],
        '6' => [0b01110, 0b10000, 0b11110, 0b10001, 0b10001, 0b10001, 0b01110],
        '7' => [0b11111, 0b00001, 0b00010, 0b00100, 0b01000, 0b01000, 0b01000],
        '8' => [0b01110, 0b10001, 0b10001, 0b01110, 0b10001, 0b10001, 0b01110],
        '9' => [0b01110, 0b10001, 0b10001, 0b01111, 0b00001, 0b00010, 0b01100],
        ':' => [0b00000, 0b00100, 0b00100, 0b00000, 0b00100, 0b00100, 0b00000],
        ';' => [0b00000, 0b00100, 0b00100, 0b00000, 0b00100, 0b00100, 0b01000],
        '<' => [0b00010, 0b00100, 0b01000, 0b10000, 0b01000, 0b00100, 0b00010],
        '=' => [0b00000, 0b00000, 0b11111, 0b00000, 0b11111, 0b00000, 0b00000],
        '>' => [0b01000, 0b00100, 0b00010, 0b00001, 0b00010, 0b00100, 0b01000],
        '?' => [0b01110, 0b10001, 0b00001, 0b00110, 0b00100, 0b00000, 0b00100],
        '@' => [0b01110, 0b10001, 0b10111, 0b10101, 0b10110, 0b10000, 0b01110],
        'A' | 'А' => [0b01110, 0b10001, 0b10001, 0b11111, 0b10001, 0b10001, 0b10001],
        'B' | 'В' => [0b11110, 0b10001, 0b10001, 0b11110, 0b10001, 0b10001, 0b11110],
        'C' | 'С' => [0b01110, 0b10001, 0b10000, 0b10000, 0b10000, 0b10001, 0b01110],
        'D' => [0b11110, 0b10001, 0b10001, 0b10001, 0b10001, 0b10001, 0b11110],
        'E' | 'Е' => [0b11111, 0b10000, 0b10000, 0b11110, 0b10000, 0b10000, 0b11111],
        'F' => [0b11111, 0b10000, 0b10000, 0b11110, 0b10000, 0b10000, 0b10000],
        'G' => [0b01110, 0b10001, 0b10000, 0b10111, 0b10001, 0b10001, 0b01110],
        'H' | 'Н' => [0b10001, 0b10001, 0b10001, 0b11111, 0b10001, 0b10001, 0b10001],
        'I' | 'І' => [0b01110, 0b00100, 0b00100, 0b00100, 0b00100, 0b00100, 0b01110],
        'J' => [0b00111, 0b00010, 0b00010, 0b00010, 0b10010, 0b10010, 0b01100],
        'K' | 'К' => [0b10001, 0b10010, 0b10100, 0b11000, 0b10100, 0b10010, 0b10001],
        'L' => [0b10000, 0b10000, 0b10000, 0b10000, 0b10000, 0b10000, 0b11111],
        'M' | 'М' => [0b10001, 0b11011, 0b10101, 0b10101, 0b10001, 0b10001, 0b10001],
        'N' => [0b10001, 0b11001, 0b10101, 0b10011, 0b10001, 0b10001, 0b10001],
        'O' | 'О' => [0b01110, 0b10001, 0b10001, 0b10001, 0b10001, 0b10001, 0b01110],
        'P' | 'Р' => [0b11110, 0b10001, 0b10001, 0b11110, 0b10000, 0b10000, 0b10000],
        'Q' => [0b01110, 0b10001, 0b10001, 0b10001, 0b10101, 0b10010, 0b01101],
        'R' => [0b11110, 0b10001, 0b10001, 0b11110, 0b10100, 0b10010, 0b10001],
        'S' => [0b01111, 0b10000, 0b10000, 0b01110, 0b00001, 0b00001, 0b11110],
        'T' | 'Т' => [0b11111, 0b00100, 0b00100, 0b00100, 0b00100, 0b00100, 0b00100],
        'U' => [0b10001, 0b10001, 0b10001, 0b10001, 0b10001, 0b10001, 0b01110],
        'V' => [0b10001, 0b10001, 0b10001, 0b10001, 0b01010, 0b01010, 0b00100],
        'W' => [0b10001, 0b10001, 0b10001, 0b10101, 0b10101, 0b11011, 0b10001],
        'X' | 'Х' => [0b10001, 0b10001, 0b01010, 0b00100, 0b01010, 0b10001, 0b10001],
        'Y' => [0b10001, 0b10001, 0b01010, 0b00100, 0b00100, 0b00100, 0b00100],
        'Z' => [0b11111, 0b00001, 0b00010, 0b00100, 0b01000, 0b10000, 0b11111],
        '[' => [0b01110, 0b01000, 0b01000, 0b01000, 0b01000, 0b01000, 0b01110],
        '\\' => [0b10000, 0b01000, 0b00100, 0b00100, 0b00010, 0b00001, 0b00000],
        ']' => [0b01110, 0b00010, 0b00010, 0b00010, 0b00010, 0b00010, 0b01110],
        '^' => [0b00100, 0b01010, 0b10001, 0b00000, 0b00000, 0b00000, 0b00000],
        '_' => [0b00000, 0b00000, 0b00000, 0b00000, 0b00000, 0b00000, 0b11111],
        '`' => [0b01000, 0b00100, 0b00000, 0b00000, 0b00000, 0b00000, 0b00000],
        'a' | 'а' => [0b00000, 0b00000, 0b01110, 0b00001, 0b01111, 0b10001, 0b01111],
        'b' => [0b10000, 0b10000, 0b11110, 0b10001, 0b10001, 0b10001, 0b11110],
        'c' | 'с' => [0b00000, 0b00000, 0b01110, 0b10000, 0b10000, 0b10001, 0b01110],
        'd' => [0b00001, 0b00001, 0b01111, 0b10001, 0b10001, 0b10001, 0b01111],
        'e' | 'е' => [0b00000, 0b00000, 0b01110, 0b10001, 0b11111, 0b10000, 0b01110],
        'f' => [0b00110, 0b01000, 0b11100, 0b01000, 0b01000, 0b01000, 0b01000],
        'g' => [0b00000, 0b01111, 0b10001, 0b10001, 0b01111, 0b00001, 0b01110],
        'h' => [0b10000, 0b10000, 0b11110, 0b10001, 0b10001, 0b10001, 0b10001],
        'i' | 'і' => [0b00100, 0b00000, 0b01100, 0b00100, 0b00100, 0b00100, 0b01110],
        'j' => [0b00010, 0b00000, 0b00110, 0b00010, 0b00010, 0b10010, 0b01100],
        'k' | 'к' => [0b10000, 0b10000, 0b10010, 0b10100, 0b11000, 0b10100, 0b10010],
        'l' => [0b01100, 0b00100, 0b00100, 0b00100, 0b00100, 0b00100, 0b01110],
        'm' => [0b00000, 0b00000, 0b11010, 0b10101, 0b10101, 0b10101, 0b10001],
        'n' => [0b00000, 0b00000, 0b11110, 0b10001, 0b10001, 0b10001, 0b10001],
        'o' | 'о' => [0b00000, 0b00000, 0b01110, 0b10001, 0b10001, 0b10001, 0b01110],
        'p' | 'р' => [0b00000, 0b11110, 0b10001, 0b10001, 0b11110, 0b10000, 0b10000],
        'q' => [0b00000, 0b01111, 0b10001, 0b10001, 0b01111, 0b00001, 0b00001],
        'r' => [0b00000, 0b00000, 0b10110, 0b11001, 0b10000, 0b10000, 0b10000],
        's' => [0b00000, 0b00000, 0b01111, 0b10000, 0b01110, 0b00001, 0b11110],
        't' => [0b01000, 0b01000, 0b11100, 0b01000, 0b01000, 0b01001, 0b00110],
        'u' => [0b00000, 0b00000, 0b10001, 0b10001, 0b10001, 0b10011, 0b01101],
        'v' => [0b00000, 0b00000, 0b10001, 0b10001, 0b10001, 0b01010, 0b00100],
        'w' => [0b00000, 0b00000, 0b10001, 0b10101, 0b10101, 0b11011, 0b10001],
        'x' | 'х' => [0b00000, 0b00000, 0b10001, 0b01010, 0b00100, 0b01010, 0b10001],
        'y' | 'у' => [0b00000, 0b10001, 0b10001, 0b10001, 0b01111, 0b00001, 0b01110],
        'z' => [0b00000, 0b00000, 0b11111, 0b00010, 0b00100, 0b01000, 0b11111],
        '{' => [0b00010, 0b00100, 0b00100, 0b01000, 0b00100, 0b00100, 0b00010],
        '|' => [0b00100, 0b00100, 0b00100, 0b00100, 0b00100, 0b00100, 0b00100],
        '}' => [0b01000, 0b00100, 0b00100, 0b00010, 0b00100, 0b00100, 0b01000],
        '~' => [0b00000, 0b01000, 0b10101, 0b00010, 0b00000, 0b00000, 0b00000],
        // Cyrillic uppercase (non-homoglyphs)
        'Б' => [0b11111, 0b10000, 0b10000, 0b11110, 0b10001, 0b10001, 0b11110],
        'Г' | 'Ґ' => [0b11111, 0b10000, 0b10000, 0b10000, 0b10000, 0b10000, 0b10000],
        'Д' => [0b00110, 0b01010, 0b01010, 0b01010, 0b01010, 0b11111, 0b10001],
        'Ё' => [0b01010, 0b11111, 0b10000, 0b11110, 0b10000, 0b10000, 0b11111],
        'Ж' => [0b10101, 0b10101, 0b01110, 0b00100, 0b01110, 0b10101, 0b10101],
        'З' => [0b01110, 0b10001, 0b00001, 0b00110, 0b00001, 0b10001, 0b01110],
        'И' => [0b10001, 0b10001, 0b10011, 0b10101, 0b11001, 0b10001, 0b10001],
        'Й' => [0b01110, 0b10001, 0b10011, 0b10101, 0b11001, 0b10001, 0b10001],
        'Л' => [0b00111, 0b01001, 0b01001, 0b01001, 0b01001, 0b10001, 0b10001],
        'П' => [0b11111, 0b10001, 0b10001, 0b10001, 0b10001, 0b10001, 0b10001],
        'У' => [0b10001, 0b10001, 0b10001, 0b01111, 0b00001, 0b00010, 0b01100],
        'Ф' => [0b00100, 0b01110, 0b10101, 0b10101, 0b01110, 0b00100, 0b00100],
        'Ц' => [0b10010, 0b10010, 0b10010, 0b10010, 0b10010, 0b11111, 0b00001],
        'Ч' => [0b10001, 0b10001, 0b10001, 0b01111, 0b00001, 0b00001, 0b00001],
        'Ш' => [0b10101, 0b10101, 0b10101, 0b10101, 0b10101, 0b10101, 0b11111],
        'Щ' => [0b10101, 0b10101, 0b10101, 0b10101, 0b10101, 0b11111, 0b00001],
        'Ъ' => [0b11000, 0b01000, 0b01000, 0b01110, 0b01001, 0b01001, 0b01110],
        'Ы' => [0b10001, 0b10001, 0b10001, 0b11101, 0b10101, 0b10101, 0b11101],
        'Ь' => [0b10000, 0b10000, 0b10000, 0b11110, 0b10001, 0b10001, 0b11110],
        'Э' => [0b01110, 0b10001, 0b00001, 0b01111, 0b00001, 0b10001, 0b01110],
        'Ю' => [0b10010, 0b10101, 0b10101, 0b11101, 0b10101, 0b10101, 0b10010],
        'Я' => [0b01111, 0b10001, 0b10001, 0b01111, 0b00101, 0b01001, 0b10001],
        'Ї' => [0b01010, 0b00000, 0b01110, 0b00100, 0b00100, 0b00100, 0b01110],
        'Є' => [0b01110, 0b10001, 0b10000, 0b11110, 0b10000, 0b10001, 0b01110],
        // Cyrillic lowercase (non-homoglyphs)
        'б' => [0b00111, 0b01000, 0b11110, 0b10001, 0b10001, 0b10001, 0b01110],
        'в' => [0b00000, 0b00000, 0b11110, 0b10001, 0b11110, 0b10001, 0b11110],
        'г' | 'ґ' => [0b00000, 0b00000, 0b11111, 0b10000, 0b10000, 0b10000, 0b10000],
        'д' => [0b00000, 0b00110, 0b01010, 0b01010, 0b01010, 0b11111, 0b10001],
        'ё' => [0b01010, 0b00000, 0b01110, 0b10001, 0b11111, 0b10000, 0b01110],
        'ж' => [0b00000, 0b00000, 0b10101, 0b01110, 0b00100, 0b01110, 0b10101],
        'з' => [0b00000, 0b00000, 0b01110, 0b00001, 0b00110, 0b00001, 0b01110],
        'и' => [0b00000, 0b00000, 0b10001, 0b10011, 0b10101, 0b11001, 0b10001],
        'й' => [0b01110, 0b00000, 0b10001, 0b10011, 0b10101, 0b11001, 0b10001],
        'л' => [0b00000, 0b00000, 0b00111, 0b01001, 0b01001, 0b01001, 0b10001],
        'м' => [0b00000, 0b00000, 0b10001, 0b11011, 0b10101, 0b10001, 0b10001],
        'н' => [0b00000, 0b00000, 0b10001, 0b10001, 0b11111, 0b10001, 0b10001],
        'п' => [0b00000, 0b00000, 0b11111, 0b10001, 0b10001, 0b10001, 0b10001],
        'т' => [0b00000, 0b00000, 0b11111, 0b00100, 0b00100, 0b00100, 0b00100],
        'ф' => [0b00100, 0b00100, 0b01110, 0b10101, 0b01110, 0b00100, 0b00100],
        'ц' => [0b00000, 0b00000, 0b10010, 0b10010, 0b10010, 0b11111, 0b00001],
        'ч' => [0b00000, 0b00000, 0b10001, 0b10001, 0b01111, 0b00001, 0b00001],
        'ш' => [0b00000, 0b00000, 0b10101, 0b10101, 0b10101, 0b10101, 0b11111],
        'щ' => [0b00000, 0b00000, 0b10101, 0b10101, 0b10101, 0b11111, 0b00001],
        'ъ' => [0b00000, 0b00000, 0b11000, 0b01000, 0b01110, 0b01001, 0b01110],
        'ы' => [0b00000, 0b00000, 0b10001, 0b10001, 0b11101, 0b10101, 0b11101],
        'ь' => [0b00000, 0b00000, 0b10000, 0b10000, 0b11110, 0b10001, 0b11110],
        'э' => [0b00000, 0b00000, 0b01110, 0b00001, 0b01111, 0b00001, 0b01110],
        'ю' => [0b00000, 0b00000, 0b10010, 0b10101, 0b11101, 0b10101, 0b10010],
        'я' => [0b00000, 0b00000, 0b01111, 0b10001, 0b01111, 0b01001, 0b10001],
        'ї' => [0b01010, 0b00000, 0b01100, 0b00100, 0b00100, 0b00100, 0b01110],
        'є' => [0b00000, 0b00000, 0b01110, 0b10000, 0b11110, 0b10000, 0b01110],
        _ => [0b01110, 0b10001, 0b10001, 0b10001, 0b10001, 0b10001, 0b01110],
    }
}
