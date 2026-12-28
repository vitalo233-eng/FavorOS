//! Full-screen layer for calibrating a pen display: four marks to touch, then a check of the
//! result. What the touches mean is decided by the compositor; this only shows it.

use std::fmt::Write as _;
use std::rc::Rc;
use std::time::{Duration, Instant};

use favor_config::Settings;
use slint::platform::software_renderer::{PremultipliedRgbaColor, RepaintBufferType};
use slint::{ComponentHandle, ModelRc, VecModel};
use smithay::backend::egl::{EGLContext, EGLDisplay};

use crate::desktop::RectF;
use crate::gl_layer::GlLayer;
use crate::platform::{init_platform, with_prepared_adapter, LayerWindowAdapter};
use crate::topbar::SoftwareFrame;
use crate::ui::{CalButton, CalMark, PenCalibrationWindow, Theme};

const CARD_H: f32 = 236.0;
const BUTTON: (f32, f32) = (132.0, 46.0);
const BUTTON_GAP: f32 = 12.0;
const FADE: Duration = Duration::from_millis(240);
/// Points of the test drawing kept on screen.
const MAX_POINTS: usize = 1500;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Button {
    Cancel,
    Again,
    Save,
}

/// The four marks on a screen of this size, clockwise from the top left.
pub fn mark_points(w: f32, h: f32) -> [(f32, f32); 4] {
    let (dx, dy) = (w * 0.12, h * 0.14);
    [(dx, dy), (w - dx, dy), (w - dx, h - dy), (dx, h - dy)]
}

/// The buttons under the text of the card.
pub fn button_rects(w: f32, h: f32, checking: bool) -> Vec<(Button, RectF)> {
    let kinds: &[Button] = if checking { &[Button::Cancel, Button::Again, Button::Save] } else { &[Button::Cancel] };
    let n = kinds.len() as f32;
    let left = (w - n * BUTTON.0 - (n - 1.0) * BUTTON_GAP) / 2.0;
    let y = (h - CARD_H) / 2.0 + CARD_H - BUTTON.1 - 24.0;
    kinds
        .iter()
        .enumerate()
        .map(|(i, k)| (*k, RectF::new(left + i as f32 * (BUTTON.0 + BUTTON_GAP), y, BUTTON.0, BUTTON.1)))
        .collect()
}

pub struct PenCalibrationLayer {
    component: PenCalibrationWindow,
    adapter: Rc<LayerWindowAdapter>,
    size: (f32, f32),
    checking: bool,
    strokes: Vec<Vec<(f32, f32)>>,
    closing: Option<Instant>,
    sw_buf: Vec<PremultipliedRgbaColor>,
    sw_rgba: Vec<u8>,
}

impl PenCalibrationLayer {
    pub fn new_gl(
        display: &EGLDisplay,
        share: &EGLContext,
        w: f32,
        h: f32,
        scale: f32,
        settings: &Settings,
    ) -> Result<Self, String> {
        init_platform()?;
        let sc = sanitize_scale(scale);
        let gl = GlLayer::new(display, share, (w * sc).round().max(1.0) as u32, (h * sc).round().max(1.0) as u32)?;
        Self::finish_init(LayerWindowAdapter::new_gl(gl, sc)?, w, h, sc, settings)
    }

    pub fn new_software(w: f32, h: f32, scale: f32, settings: &Settings) -> Result<Self, String> {
        init_platform()?;
        let sc = sanitize_scale(scale);
        let adapter = LayerWindowAdapter::new_software(w as u32, h as u32, sc, RepaintBufferType::ReusedBuffer);
        Self::finish_init(adapter, w, h, sc, settings)
    }

    fn finish_init(adapter: Rc<LayerWindowAdapter>, w: f32, h: f32, scale: f32, settings: &Settings) -> Result<Self, String> {
        let component = with_prepared_adapter(adapter.clone(), PenCalibrationWindow::new)
            .map_err(|e| format!("PenCalibrationWindow::new: {e}"))?;
        let _ = crate::apply_theme_to_global(&component.global::<Theme>(), crate::ShellTheme::from_settings(settings).scaled_whole());
        adapter.sync_initial_geometry(w as u32, h as u32, scale);
        let layer = Self {
            component,
            adapter,
            size: (w, h),
            checking: false,
            strokes: Vec::new(),
            closing: None,
            sw_buf: Vec::new(),
            sw_rgba: Vec::new(),
        };
        layer.component.set_card_y((h - CARD_H) / 2.0);
        layer.show_marks(0, 0);
        layer.component.set_shown(true);
        layer.adapter.request_redraw_now();
        Ok(layer)
    }

    /// Asks for the mark `index`; the ones before it are done. `hint` says why a touch was refused.
    pub fn ask(&mut self, index: usize, hint: i32) {
        self.checking = false;
        self.strokes.clear();
        self.show_marks(index, hint);
    }

    /// All four are done: the user tries the result.
    pub fn check(&mut self) {
        self.checking = true;
        self.show_marks(4, 0);
        self.component.set_strokes("".into());
    }

    fn show_marks(&self, index: usize, hint: i32) {
        let marks: Vec<CalMark> = mark_points(self.size.0, self.size.1)
            .iter()
            .enumerate()
            .map(|(i, (x, y))| CalMark { x: *x, y: *y, done: i < index })
            .collect();
        let buttons: Vec<CalButton> = button_rects(self.size.0, self.size.1, self.checking)
            .into_iter()
            .map(|(k, r)| CalButton { kind: k as i32, x: r.x, y: r.y, w: r.w, h: r.h })
            .collect();
        self.component.set_marks(ModelRc::new(VecModel::from(marks)));
        self.component.set_buttons(ModelRc::new(VecModel::from(buttons)));
        self.component.set_index(index.min(3) as i32);
        self.component.set_hint(hint);
        self.component.set_checking(self.checking);
        self.component.set_pressed(false);
        self.component.set_hover(-1);
        self.adapter.request_redraw_now();
    }

    /// The button at this place of the screen.
    pub fn button_at(&self, x: f32, y: f32) -> Option<Button> {
        button_rects(self.size.0, self.size.1, self.checking).into_iter().find(|(_, r)| r.contains(x, y)).map(|(k, _)| k)
    }

    pub fn set_hover(&self, x: f32, y: f32) {
        self.component.set_hover(self.button_at(x, y).map_or(-1, |b| b as i32));
        self.adapter.request_redraw_now();
    }

    pub fn set_pressed(&self, pressed: bool) {
        self.component.set_pressed(pressed);
        self.adapter.request_redraw_now();
    }

    /// The corrected pen during the check; with `draw` it leaves a line.
    pub fn pen(&mut self, x: f32, y: f32, draw: bool, new_stroke: bool) {
        self.component.set_pen_shown(true);
        self.component.set_pen_x(x);
        self.component.set_pen_y(y);
        if draw && self.checking {
            if new_stroke || self.strokes.is_empty() {
                self.strokes.push(Vec::new());
            }
            if let Some(s) = self.strokes.last_mut() {
                s.push((x, y));
            }
            while self.strokes.iter().map(Vec::len).sum::<usize>() > MAX_POINTS && self.strokes.len() > 1 {
                self.strokes.remove(0);
            }
            if self.strokes[0].len() > MAX_POINTS {
                self.strokes[0].remove(0);
            }
            let mut cmd = String::new();
            for s in &self.strokes {
                for (i, (x, y)) in s.iter().enumerate() {
                    let _ = write!(cmd, "{} {x:.1} {y:.1} ", if i == 0 { 'M' } else { 'L' });
                }
            }
            self.component.set_strokes(cmd.as_str().into());
        }
        self.adapter.request_redraw_now();
    }

    pub fn hide_pen(&self) {
        self.component.set_pen_shown(false);
        self.component.set_pressed(false);
        self.adapter.request_redraw_now();
    }

    /// Starts fading out.
    pub fn close(&mut self) {
        if self.closing.is_none() {
            self.closing = Some(Instant::now());
            self.component.set_shown(false);
            self.adapter.request_redraw_now();
        }
    }

    pub fn is_open(&self) -> bool {
        self.closing.is_none()
    }

    /// Faded out: the layer can be dropped.
    pub fn is_finished(&self) -> bool {
        self.closing.is_some_and(|t| t.elapsed() >= FADE)
    }

    pub fn window_rect(&self) -> RectF {
        RectF::new(0.0, 0.0, self.size.0, self.size.1)
    }

    pub fn needs_redraw(&self) -> bool {
        self.adapter.needs_redraw()
    }

    /// Frames are wanted while it fades out as well, so that it gets dropped at the end.
    pub fn has_active_animations(&self) -> bool {
        self.closing.is_some() || self.adapter.has_active_animations()
    }

    pub fn apply_theme(&mut self, theme: crate::ShellTheme) -> bool {
        crate::apply_theme_to_global(&self.component.global::<Theme>(), theme.scaled_whole())
    }

    pub fn physical_size(&self) -> (u32, u32) {
        self.adapter.physical_size()
    }

    pub fn force_redraw(&self) {
        self.adapter.request_redraw_now();
    }

    pub fn gl_layer(&self) -> Option<&Rc<GlLayer>> {
        self.adapter.gl_layer()
    }

    pub fn render_gl_if_needed(&self) -> Result<Option<u64>, String> {
        self.adapter.render_gl_if_needed()
    }

    pub fn render_software_if_needed(&mut self) -> Option<SoftwareFrame<'_>> {
        let (phys_w, phys_h) = self.adapter.physical_size();
        let len = (phys_w as usize).saturating_mul(phys_h as usize);
        if self.sw_buf.len() != len {
            self.sw_buf.resize(len, PremultipliedRgbaColor::default());
        }
        let damage = self.adapter.render_software_if_needed(&mut self.sw_buf, phys_w as usize)?;
        self.sw_rgba.resize(len * 4, 0);
        for (px, dst) in self.sw_buf.iter().zip(self.sw_rgba.chunks_exact_mut(4)) {
            dst[0] = px.red;
            dst[1] = px.green;
            dst[2] = px.blue;
            dst[3] = px.alpha;
        }
        Some(SoftwareFrame {
            width: phys_w,
            height: phys_h,
            rgba: &self.sw_rgba,
            damage,
        })
    }
}

fn sanitize_scale(s: f32) -> f32 {
    if s.is_finite() && s > 0.25 { s } else { 1.0 }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn marks_and_buttons_stay_apart_on_every_screen() {
        for (w, h) in [(1280.0, 800.0), (800.0, 1280.0), (2560.0, 1440.0), (1024.0, 600.0)] {
            for checking in [false, true] {
                for (_, r) in button_rects(w, h, checking) {
                    assert!(r.x >= 0.0 && r.right() <= w && r.y >= 0.0 && r.bottom() <= h);
                    for (x, y) in mark_points(w, h) {
                        assert!(!RectF::new(r.x - 30.0, r.y - 30.0, r.w + 60.0, r.h + 60.0).contains(x, y));
                    }
                }
            }
        }
    }
}
