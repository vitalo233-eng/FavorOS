//! The gestures of tablet mode shown one after another (`TourWindow`): a card over the live
//! screen, the person repeats each movement and the card goes on.

use std::rc::Rc;

use slint::platform::software_renderer::{PremultipliedRgbaColor, RepaintBufferType};
use slint::platform::WindowEvent;
use slint::{ComponentHandle, LogicalPosition};
use smithay::backend::egl::{EGLContext, EGLDisplay};
use favor_config::Settings;

use crate::gl_layer::GlLayer;
use crate::platform::{evdev_button_to_slint, init_platform, with_prepared_adapter, LayerWindowAdapter};
use crate::topbar::SoftwareFrame;
pub use crate::ui::TourStep;
use crate::ui::{Theme, TourWindow};

/// Logical size of the layer, the shadow included.
pub const TOUR_W: u32 = 540;
pub const TOUR_H: u32 = 292;
/// The card inside the layer.
const CARD: (f32, f32, f32, f32) = (30.0, 24.0, 480.0, 232.0);

pub struct TourLayer {
    component: TourWindow,
    adapter: Rc<LayerWindowAdapter>,
    visible: bool,
    skipped: Rc<std::cell::Cell<bool>>,
    declined: Rc<std::cell::Cell<bool>>,
    at: std::cell::Cell<LogicalPosition>,
    sw_buf: Vec<PremultipliedRgbaColor>,
    sw_rgba: Vec<u8>,
}

impl TourLayer {
    pub fn new_gl(display: &EGLDisplay, share: &EGLContext, scale: f32, settings: &Settings) -> Result<Self, String> {
        init_platform()?;
        let scale = sanitize_scale(scale);
        let pw = ((TOUR_W as f32) * scale).round().max(1.0) as u32;
        let ph = ((TOUR_H as f32) * scale).round().max(1.0) as u32;
        let gl = GlLayer::new(display, share, pw, ph)?;
        let adapter = LayerWindowAdapter::new_gl(gl, scale)?;
        Self::finish_init(adapter, scale, settings)
    }

    pub fn new_software(scale: f32, settings: &Settings) -> Result<Self, String> {
        init_platform()?;
        let scale = sanitize_scale(scale);
        let adapter = LayerWindowAdapter::new_software(TOUR_W, TOUR_H, scale, RepaintBufferType::ReusedBuffer);
        Self::finish_init(adapter, scale, settings)
    }

    fn finish_init(adapter: Rc<LayerWindowAdapter>, scale: f32, settings: &Settings) -> Result<Self, String> {
        let component = with_prepared_adapter(adapter.clone(), TourWindow::new)
            .map_err(|e| format!("TourWindow::new failed: {e}"))?;
        component.show().map_err(|e| format!("TourWindow::show failed: {e}"))?;
        adapter.sync_initial_geometry(TOUR_W, TOUR_H, scale);
        let skipped = Rc::new(std::cell::Cell::new(false));
        component.on_skip({
            let skipped = skipped.clone();
            move || skipped.set(true)
        });
        let declined = Rc::new(std::cell::Cell::new(false));
        component.on_decline({
            let declined = declined.clone();
            move || declined.set(true)
        });
        let layer = Self { component, adapter, visible: false, skipped, declined, at: Default::default(), sw_buf: Vec::new(), sw_rgba: Vec::new() };
        layer.apply_settings(settings);
        Ok(layer)
    }

    pub fn apply_settings(&self, settings: &Settings) {
        let _ = crate::apply_theme_to_global(
            &self.component.global::<Theme>(),
            crate::ShellTheme::from_settings(settings).scaled_whole(),
        );
        if self.visible {
            self.adapter.request_redraw_now();
        }
    }

    pub fn apply_theme(&mut self, theme: crate::ShellTheme) -> bool {
        let changed = crate::apply_theme_to_global(&self.component.global::<Theme>(), theme.scaled_whole());
        if changed && self.visible {
            self.adapter.request_redraw_now();
        }
        changed
    }

    pub fn resize(&mut self, scale: f32) -> bool {
        self.adapter.set_logical_size_and_scale(TOUR_W, TOUR_H, sanitize_scale(scale))
    }

    /// Width of the screen the card is shown on.
    pub fn set_room(&mut self, w: i32) {
        if self.component.get_room() != w as f32 {
            self.component.set_room(w as f32);
            self.adapter.request_redraw_now();
        }
    }

    pub fn show(&mut self) {
        self.component.set_shown(false);
        crate::platform::update_timers_and_animations();
        self.component.set_shown(true);
        self.visible = true;
        self.adapter.request_redraw_now();
    }

    pub fn set_step(&mut self, step: TourStep, index: i32, count: i32, right: bool, turning: bool) {
        self.component.set_step(step);
        self.component.set_index(index);
        self.component.set_count(count);
        self.component.set_right(right);
        self.component.set_turning(turning);
    }

    /// "Skip" or "Done" was pressed since the last call.
    pub fn take_skipped(&self) -> bool {
        self.skipped.take()
    }

    /// "No thanks" was pressed since the last call.
    pub fn take_declined(&self) -> bool {
        self.declined.take()
    }

    /// Whether `(x, y)` of the layer is on the card.
    pub fn card_contains(&self, x: f32, y: f32) -> bool {
        let (cx, cy, w, h) = CARD;
        self.visible && x >= cx && y >= cy && x < cx + w && y < cy + h
    }

    pub fn on_pointer_motion(&self, x: f32, y: f32) {
        let position = LogicalPosition::new(x, y);
        self.at.set(position);
        let _ = self.adapter.dispatch_event(WindowEvent::PointerMoved { position });
    }

    pub fn on_pointer_leave(&self) {
        let _ = self.adapter.dispatch_event(WindowEvent::PointerExited);
    }

    pub fn on_pointer_button(&self, button: u32, pressed: bool) {
        let (position, button) = (self.at.get(), evdev_button_to_slint(button));
        let _ = self.adapter.dispatch_event(if pressed {
            WindowEvent::PointerPressed { position, button }
        } else {
            WindowEvent::PointerReleased { position, button }
        });
    }

    /// Starts shrinking away; [`Self::finish_hide`] takes the layer down.
    pub fn begin_hide(&mut self) {
        if self.visible {
            self.component.set_shown(false);
            self.adapter.request_redraw_now();
        }
    }

    pub fn finish_hide(&mut self) {
        self.visible = false;
    }

    pub fn is_visible(&self) -> bool {
        self.visible
    }

    pub fn physical_size(&self) -> (u32, u32) {
        self.adapter.physical_size()
    }

    pub fn needs_redraw(&self) -> bool {
        self.visible && self.adapter.needs_redraw()
    }

    pub fn has_active_animations(&self) -> bool {
        self.visible && self.adapter.has_active_animations()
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
        let pixel_count = (phys_w as usize).saturating_mul(phys_h as usize);
        if self.sw_buf.len() != pixel_count {
            self.sw_buf.clear();
            self.sw_buf.resize(pixel_count, PremultipliedRgbaColor::default());
        }
        let damage = self.adapter.render_software_if_needed(&mut self.sw_buf, phys_w as usize)?;
        self.sw_rgba.clear();
        self.sw_rgba.reserve(pixel_count * 4);
        for px in &self.sw_buf {
            self.sw_rgba.extend_from_slice(&[px.red, px.green, px.blue, px.alpha]);
        }
        Some(SoftwareFrame { width: phys_w, height: phys_h, rgba: &self.sw_rgba, damage })
    }
}

/// The icon a file gets on the desktop and in Files.
fn kind_key(path: &std::path::Path) -> &'static str {
    favor_fileops::fsops::kind_of(path, path.is_dir()).key()
}

fn sanitize_scale(scale: f32) -> f32 {
    if scale.is_finite() && scale > 0.1 {
        scale.clamp(0.5, 4.0)
    } else {
        1.0
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn every_step_is_drawn_and_skip_is_heard() {
        let mut settings = Settings::default();
        settings.appearance.animations = false;
        let mut g = TourLayer::new_software(1.0, &settings).expect("create the card");
        assert!(!g.is_visible());
        g.show();
        let steps = [TourStep::Home, TourStep::Menu, TourStep::Recents, TourStep::Back, TourStep::Switch, TourStep::Shade, TourStep::Hold, TourStep::Done, TourStep::Pin];
        let mut last = Vec::new();
        for (i, step) in steps.into_iter().enumerate() {
            g.set_step(step, i as i32, 7, false, false);
            crate::platform::update_timers_and_animations();
            let frame = g.render_software_if_needed().expect("frame");
            assert_eq!((frame.width, frame.height), (TOUR_W, TOUR_H));
            assert_ne!(frame.rgba, &last[..], "{step:?} looks like the step before");
            last = frame.rgba.to_vec();
            if let Ok(dir) = std::env::var("FAVOR_PREVIEW_DIR") {
                let _ = std::fs::write(format!("{dir}/tour-{i}.rgba"), &last);
            }
        }
        assert!(g.card_contains(100.0, 100.0) && !g.card_contains(4.0, 4.0));
        assert!(!g.take_skipped());
        g.on_pointer_motion(440.0, 220.0);
        g.on_pointer_button(0x110, true);
        g.on_pointer_button(0x110, false);
        assert!(g.take_skipped() && !g.take_skipped() && !g.take_declined());
        // The question about pinning is shown last: it has a second button.
        g.on_pointer_motion(310.0, 220.0);
        g.on_pointer_button(0x110, true);
        g.on_pointer_button(0x110, false);
        assert!(g.take_declined() && !g.take_skipped());
        g.begin_hide();
        g.finish_hide();
        assert!(!g.is_visible());
    }
}
