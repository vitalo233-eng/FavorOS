//! Circular Radial Pie Menu overlay for graphics tablets (`quick_menu` / `radial_menu`).
//! Opens centered on the stylus tip and supports both flick-and-release gestures and direct taps.

use std::f32::consts::TAU;
use std::rc::Rc;

use favor_config::Settings;
use slint::platform::software_renderer::{PremultipliedRgbaColor, RepaintBufferType};
use slint::{ComponentHandle, ModelRc, VecModel};
use smithay::backend::egl::{EGLContext, EGLDisplay};

use crate::desktop::RectF;
use crate::gl_layer::GlLayer;
use crate::platform::{init_platform, with_prepared_adapter, LayerWindowAdapter};
use crate::topbar::SoftwareFrame;
use crate::ui::{RadialMenuWindow, RadialSliceItem, Theme};

pub const RADIAL_SIZE: f32 = 340.0;
const CANCEL_RADIUS: f32 = 34.0;

pub struct RadialMenuLayer {
    component: RadialMenuWindow,
    adapter: Rc<LayerWindowAdapter>,
    visible: bool,
    scale: f32,
    window_rect: RectF,
    center_x: f32,
    center_y: f32,
    labels: Vec<String>,
    hovered: i32,
    sw_buf: Vec<PremultipliedRgbaColor>,
    sw_rgba: Vec<u8>,
}

impl RadialMenuLayer {
    pub fn new_gl(
        display: &EGLDisplay,
        share: &EGLContext,
        scale: f32,
        settings: &Settings,
    ) -> Result<Self, String> {
        init_platform()?;
        let sc = sanitize_scale(scale);
        let p = (RADIAL_SIZE * sc).round().max(1.0) as u32;
        let gl = GlLayer::new(display, share, p, p)?;
        let adapter = LayerWindowAdapter::new_gl(gl, sc)?;
        Self::finish_init(adapter, sc, settings)
    }

    pub fn new_software(scale: f32, settings: &Settings) -> Result<Self, String> {
        init_platform()?;
        let sc = sanitize_scale(scale);
        let adapter = LayerWindowAdapter::new_software(
            RADIAL_SIZE as u32,
            RADIAL_SIZE as u32,
            sc,
            RepaintBufferType::ReusedBuffer,
        );
        Self::finish_init(adapter, sc, settings)
    }

    fn finish_init(
        adapter: Rc<LayerWindowAdapter>,
        scale: f32,
        settings: &Settings,
    ) -> Result<Self, String> {
        let component = with_prepared_adapter(adapter.clone(), RadialMenuWindow::new)
            .map_err(|e| format!("RadialMenuWindow::new: {e}"))?;
        let _ = crate::apply_theme_to_global(
            &component.global::<Theme>(),
            crate::ShellTheme::from_settings(settings).scaled_whole(),
        );
        adapter.sync_initial_geometry(RADIAL_SIZE as u32, RADIAL_SIZE as u32, scale);
        Ok(Self {
            component,
            adapter,
            visible: false,
            scale,
            window_rect: RectF::new(0.0, 0.0, RADIAL_SIZE, RADIAL_SIZE),
            center_x: RADIAL_SIZE * 0.5,
            center_y: RADIAL_SIZE * 0.5,
            labels: Vec::new(),
            hovered: -1,
            sw_buf: Vec::new(),
            sw_rgba: Vec::new(),
        })
    }

    pub fn apply_settings(&mut self, settings: &Settings) {
        self.apply_theme(crate::ShellTheme::from_settings(settings).scaled_whole());
    }

    pub fn apply_theme(&mut self, theme: crate::ShellTheme) -> bool {
        let changed = crate::apply_theme_to_global(&self.component.global::<Theme>(), theme.scaled_whole());
        if changed && self.visible {
            self.adapter.request_redraw_now();
        }
        changed
    }

    pub fn open(
        &mut self,
        labels: &[String],
        pen_x: f32,
        pen_y: f32,
        output_w: f32,
        output_h: f32,
        scale: f32,
    ) {
        let sc = sanitize_scale(scale);
        if (self.scale - sc).abs() > 1e-4 {
            self.scale = sc;
            self.adapter.set_logical_size_and_scale(RADIAL_SIZE as u32, RADIAL_SIZE as u32, sc);
        }
        let half = RADIAL_SIZE * 0.5;
        let max_cx = (output_w - half - 8.0).max(half + 8.0);
        let max_cy = (output_h - half - 8.0).max(half + 8.0);
        self.center_x = pen_x.clamp(half + 8.0, max_cx);
        self.center_y = pen_y.clamp(half + 8.0, max_cy);
        self.window_rect = RectF::new(self.center_x - half, self.center_y - half, RADIAL_SIZE, RADIAL_SIZE);
        self.labels = labels.iter().take(8).cloned().collect();
        self.hovered = -1;
        self.sync_slices();
        self.component.set_shown(true);
        self.visible = true;
        self.adapter.request_redraw_now();
    }

    pub fn close(&mut self) {
        self.component.set_shown(false);
        self.visible = false;
        self.hovered = -1;
    }

    pub fn is_visible(&self) -> bool {
        self.visible
    }

    pub fn hovered(&self) -> i32 {
        self.hovered
    }

    pub fn window_rect(&self) -> RectF {
        self.window_rect
    }

    pub fn needs_redraw(&self) -> bool {
        self.visible && self.adapter.needs_redraw()
    }

    pub fn has_active_animations(&self) -> bool {
        self.visible && self.adapter.has_active_animations()
    }

    /// Updates hovered slice from output-local coordinates (flick-gesture sector selection).
    pub fn update_pointer(&mut self, output_local_x: f32, output_local_y: f32) -> i32 {
        let n = self.labels.len();
        if !self.visible || n == 0 {
            return -1;
        }
        let dx = output_local_x - self.center_x;
        let dy = output_local_y - self.center_y;
        let dist = dx.hypot(dy);
        let next = if dist < CANCEL_RADIUS {
            -1
        } else {
            // Slice 0 sits at top (-90° = -PI/2) and proceeds clockwise.
            let mut angle = dy.atan2(dx) + std::f32::consts::FRAC_PI_2;
            if angle < 0.0 {
                angle += TAU;
            }
            let step = TAU / (n as f32);
            let idx = ((angle + step * 0.5) / step).floor() as usize % n;
            idx as i32
        };
        if next != self.hovered {
            self.hovered = next;
            self.sync_slices();
            self.adapter.request_redraw_now();
        }
        self.hovered
    }

    fn sync_slices(&self) {
        let n = self.labels.len().max(1);
        let step = TAU / (n as f32);
        let items: Vec<RadialSliceItem> = self
            .labels
            .iter()
            .enumerate()
            .map(|(i, lbl)| {
                let angle = -std::f32::consts::FRAC_PI_2 + (i as f32) * step;
                RadialSliceItem {
                    label: lbl.as_str().into(),
                    cx: angle.cos(),
                    cy: angle.sin(),
                    active: self.hovered == i as i32,
                }
            })
            .collect();
        self.component.set_slices(ModelRc::new(VecModel::from(items)));
        let active_lbl = if self.hovered >= 0 {
            self.labels.get(self.hovered as usize).map(String::as_str).unwrap_or("")
        } else {
            ""
        };
        self.component.set_active_label(active_lbl.into());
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
        if !self.visible {
            return Ok(None);
        }
        self.adapter.render_gl_if_needed()
    }

    pub fn render_software_if_needed(&mut self) -> Option<SoftwareFrame<'_>> {
        if !self.visible {
            return None;
        }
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
    fn radial_angle_picks_top_right_bottom_left_slices() {
        let mut layer = RadialMenuLayer::new_software(1.0, &Settings::default()).unwrap();
        let labels: Vec<String> = ["Top", "Right", "Bottom", "Left"].iter().map(|s| s.to_string()).collect();
        layer.open(&labels, 500.0, 400.0, 1920.0, 1080.0, 1.0);
        // Center stays cancel (-1)
        assert_eq!(layer.update_pointer(500.0, 400.0), -1);
        // Up -> slice 0 ("Top")
        assert_eq!(layer.update_pointer(500.0, 320.0), 0);
        // Right -> slice 1 ("Right")
        assert_eq!(layer.update_pointer(580.0, 400.0), 1);
        // Down -> slice 2 ("Bottom")
        assert_eq!(layer.update_pointer(500.0, 480.0), 2);
        // Left -> slice 3 ("Left")
        assert_eq!(layer.update_pointer(420.0, 400.0), 3);
    }
}
