//! What is seen above the lowered screen of one-handed mode (`OneHandWindow`).

use std::rc::Rc;

use favor_config::Settings;
use slint::platform::software_renderer::{PremultipliedRgbaColor, RepaintBufferType};
use slint::ComponentHandle;
use smithay::backend::egl::{EGLContext, EGLDisplay};

use crate::gl_layer::GlLayer;
use crate::platform::{init_platform, with_prepared_adapter, LayerWindowAdapter};
use crate::topbar::SoftwareFrame;
use crate::ui::{OneHandWindow, Theme};

/// Below the way of the screen: its round corners.
pub const ROUND: u32 = 24;

pub struct OneHandLayer {
    component: OneHandWindow,
    adapter: Rc<LayerWindowAdapter>,
    sw_buf: Vec<PremultipliedRgbaColor>,
    sw_rgba: Vec<u8>,
}

impl OneHandLayer {
    pub fn new_gl(display: &EGLDisplay, share: &EGLContext, (w, h): (u32, u32), scale: f32, settings: &Settings) -> Result<Self, String> {
        init_platform()?;
        let px = |v: u32| (v as f32 * scale).round().max(1.0) as u32;
        let gl = GlLayer::new(display, share, px(w), px(h))?;
        Self::finish_init(LayerWindowAdapter::new_gl(gl, scale)?, (w, h), scale, settings)
    }

    pub fn new_software((w, h): (u32, u32), scale: f32, settings: &Settings) -> Result<Self, String> {
        init_platform()?;
        Self::finish_init(LayerWindowAdapter::new_software(w, h, scale, RepaintBufferType::ReusedBuffer), (w, h), scale, settings)
    }

    fn finish_init(adapter: Rc<LayerWindowAdapter>, (w, h): (u32, u32), scale: f32, settings: &Settings) -> Result<Self, String> {
        let component = with_prepared_adapter(adapter.clone(), OneHandWindow::new).map_err(|e| format!("OneHandWindow::new failed: {e}"))?;
        component.show().map_err(|e| format!("OneHandWindow::show failed: {e}"))?;
        adapter.sync_initial_geometry(w, h, scale);
        let _ = crate::apply_theme_to_global(&component.global::<Theme>(), crate::ShellTheme::from_settings(settings).scaled_whole());
        Ok(Self { component, adapter, sw_buf: Vec::new(), sw_rgba: Vec::new() })
    }

    /// The screen is `down` lower, on its way to `way`.
    pub fn set(&mut self, down: f32, way: f32) {
        if self.component.get_down() != down || self.component.get_way() != way {
            self.component.set_down(down);
            self.component.set_way(way);
            self.adapter.request_redraw_now();
        }
    }

    pub fn physical_size(&self) -> (u32, u32) {
        self.adapter.physical_size()
    }

    pub fn needs_redraw(&self) -> bool {
        self.adapter.needs_redraw()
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
        let (width, height) = self.adapter.physical_size();
        self.sw_buf.resize(width as usize * height as usize, PremultipliedRgbaColor::default());
        let damage = self.adapter.render_software_if_needed(&mut self.sw_buf, width as usize)?;
        self.sw_rgba.clear();
        self.sw_rgba.extend(self.sw_buf.iter().flat_map(|p| [p.red, p.green, p.blue, p.alpha]));
        Some(SoftwareFrame { width, height, rgba: &self.sw_rgba, damage })
    }
}
