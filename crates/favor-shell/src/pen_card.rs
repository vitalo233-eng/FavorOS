//! The card that connects a pen over Bluetooth (`PenCardWindow`), at the lower edge of the screen.

use std::cell::{Cell, RefCell};
use std::rc::Rc;

use favor_config::Settings;
use slint::platform::software_renderer::{PremultipliedRgbaColor, RepaintBufferType};
use slint::platform::WindowEvent;
use slint::{ComponentHandle, LogicalPosition};
use smithay::backend::egl::{EGLContext, EGLDisplay};

use crate::desktop::RectF;
use crate::gl_layer::GlLayer;
use crate::platform::{evdev_button_to_slint, init_platform, with_prepared_adapter, LayerWindowAdapter};
use crate::topbar::SoftwareFrame;
use crate::ui::{PenCardWindow, PenStage, Theme};

/// Room for the shadow, on every side.
const AROUND: f32 = 32.0;
const CARD: (f32, f32) = (400.0, 344.0);
/// The card is lower where there is nothing to explain.
const LOW: f32 = 280.0;
/// From the lower edge of the screen: the dock is seen below it.
const BELOW: f32 = 84.0;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Stage {
    /// Not heard right here yet: bring it nearer, for ten seconds.
    Coming,
    /// Then: hold its button.
    Searching,
    /// The search is over.
    Missing,
    Found,
    Pairing,
    /// With the charge, where the pen tells it.
    Done(Option<u8>),
    Failed,
}

fn place(out_w: f32, out_h: f32) -> RectF {
    let w = (out_w - 24.0).min(CARD.0) + 2.0 * AROUND;
    let h = CARD.1 + 2.0 * AROUND;
    RectF::new(((out_w - w) / 2.0).floor(), (out_h - BELOW.min(out_h / 10.0) - CARD.1 - AROUND).floor(), w, h)
}

pub struct PenCardLayer {
    component: PenCardWindow,
    adapter: Rc<LayerWindowAdapter>,
    actions: Rc<RefCell<Vec<String>>>,
    gone: Rc<Cell<bool>>,
    rect: RectF,
    at: Cell<LogicalPosition>,
    stage: Cell<Stage>,
    sw_buf: Vec<PremultipliedRgbaColor>,
    sw_rgba: Vec<u8>,
}

impl PenCardLayer {
    pub fn new_gl(display: &EGLDisplay, share: &EGLContext, out: (u32, u32, f32), settings: &Settings, name: &str, stage: Stage) -> Result<Self, String> {
        init_platform()?;
        let (w, h, scale) = crate::inner_output(out.0, out.1, sanitize_scale(out.2));
        let at = place(w as f32, h as f32);
        let px = |v: f32| (v * scale).round().max(1.0) as u32;
        let gl = GlLayer::new(display, share, px(at.w), px(at.h))?;
        Self::finish_init(LayerWindowAdapter::new_gl(gl, scale)?, scale, settings, at, name, stage)
    }

    pub fn new_software(out: (u32, u32, f32), settings: &Settings, name: &str, stage: Stage) -> Result<Self, String> {
        init_platform()?;
        let (w, h, scale) = crate::inner_output(out.0, out.1, sanitize_scale(out.2));
        let at = place(w as f32, h as f32);
        let adapter = LayerWindowAdapter::new_software(at.w as u32, at.h as u32, scale, RepaintBufferType::ReusedBuffer);
        Self::finish_init(adapter, scale, settings, at, name, stage)
    }

    fn finish_init(adapter: Rc<LayerWindowAdapter>, scale: f32, settings: &Settings, rect: RectF, name: &str, stage: Stage) -> Result<Self, String> {
        let component = with_prepared_adapter(adapter.clone(), PenCardWindow::new).map_err(|e| format!("PenCardWindow::new failed: {e}"))?;
        component.show().map_err(|e| format!("PenCardWindow::show failed: {e}"))?;
        adapter.sync_initial_geometry(rect.w as u32, rect.h as u32, scale);
        let actions = Rc::new(RefCell::new(Vec::new()));
        component.on_act({
            let q = actions.clone();
            move |what| q.borrow_mut().push(what.to_string())
        });
        let gone = Rc::new(Cell::new(false));
        component.on_gone({
            let gone = gone.clone();
            move || gone.set(true)
        });
        component.set_name(name.into());
        let layer = Self { component, adapter, actions, gone, rect, at: Default::default(), stage: Cell::new(stage), sw_buf: Vec::new(), sw_rgba: Vec::new() };
        layer.apply_theme(crate::ShellTheme::from_settings(settings));
        layer.say(stage);
        Ok(layer)
    }

    pub fn set_name(&self, name: &str) {
        self.component.set_name(name.into());
    }

    pub fn say(&self, stage: Stage) {
        crate::platform::update_timers_and_animations();
        self.stage.set(stage);
        if let Stage::Done(charge) = stage {
            self.component.set_battery(charge.map_or(-1, |c| i32::from(c.min(100))));
        }
        self.component.set_stage(match stage {
            Stage::Coming => PenStage::Coming,
            Stage::Searching => PenStage::Searching,
            Stage::Missing => PenStage::Missing,
            Stage::Found => PenStage::Found,
            Stage::Pairing => PenStage::Pairing,
            Stage::Done(_) => PenStage::Done,
            Stage::Failed => PenStage::Failed,
        });
        self.adapter.request_redraw_now();
    }

    /// The screen or its scale changed. `true`: the layer has another size.
    pub fn resize_output(&mut self, w: u32, h: u32, scale: f32) -> bool {
        let (w, h, scale) = crate::inner_output(w, h, sanitize_scale(scale));
        self.rect = place(w as f32, h as f32);
        self.adapter.set_logical_size_and_scale(self.rect.w as u32, self.rect.h as u32, scale)
    }

    pub fn apply_theme(&self, theme: crate::ShellTheme) -> bool {
        let changed = crate::apply_theme_to_global(&self.component.global::<Theme>(), theme.scaled_whole());
        if changed {
            self.adapter.request_redraw_now();
        }
        changed
    }

    pub fn show(&self) {
        crate::platform::update_timers_and_animations();
        self.component.set_shown(true);
        self.adapter.request_redraw_now();
    }

    pub fn leave(&self) {
        crate::platform::update_timers_and_animations();
        self.component.set_leaving(true);
        self.adapter.request_redraw_now();
    }

    pub fn is_leaving(&self) -> bool {
        self.component.get_leaving()
    }

    pub fn is_gone(&self) -> bool {
        self.gone.get()
    }

    pub fn take_actions(&self) -> Vec<String> {
        std::mem::take(&mut *self.actions.borrow_mut())
    }

    /// The layer on the screen, in its pixels.
    pub fn window_rect(&self) -> RectF {
        self.rect.times(crate::elements())
    }

    /// Whether `(x, y)` of the screen is on the card.
    pub fn contains(&self, x: f32, y: f32) -> bool {
        let r = self.rect;
        let above = if matches!(self.stage.get(), Stage::Coming | Stage::Searching | Stage::Missing) { 0.0 } else { CARD.1 - LOW };
        !self.is_leaving() && RectF::new(r.x + AROUND, r.y + AROUND + above, r.w - 2.0 * AROUND, r.h - 2.0 * AROUND - above).contains(x / crate::elements(), y / crate::elements())
    }

    pub fn on_pointer_motion(&self, x: f32, y: f32) {
        let position = LogicalPosition::new(x / crate::elements(), y / crate::elements());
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

    pub fn physical_size(&self) -> (u32, u32) {
        self.adapter.physical_size()
    }

    pub fn needs_redraw(&self) -> bool {
        self.adapter.needs_redraw()
    }

    pub fn has_active_animations(&self) -> bool {
        self.adapter.has_active_animations()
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

    fn wait(ms: u64) {
        std::thread::sleep(std::time::Duration::from_millis(ms));
        crate::platform::update_timers_and_animations();
    }

    #[test]
    fn the_pen_is_connected_or_sent_away() {
        let card = PenCardLayer::new_software((1280, 800, 1.0), &Settings::default(), "Pen", Stage::Found).unwrap();
        card.show();
        wait(1700);
        let r = card.window_rect();
        let tap = |x: f32| {
            let y = r.y + r.h - AROUND - 44.0;
            assert!(card.contains(x, y));
            card.on_pointer_motion(x - r.x, y - r.y);
            card.on_pointer_button(0x110, true);
            card.on_pointer_button(0x110, false);
        };
        tap(700.0);
        tap(560.0);
        assert_eq!(card.take_actions(), ["connect", "no"]);
        // While it connects there is nothing to press.
        card.say(Stage::Pairing);
        wait(20);
        tap(700.0);
        assert!(card.take_actions().is_empty());
        assert!(!card.contains(640.0, 100.0));
        card.leave();
        wait(20);
        wait(350);
        assert!(card.is_gone() && !card.contains(640.0, 600.0));
    }

    #[test]
    fn it_fits_a_narrow_screen() {
        let r = place(360.0, 700.0);
        assert!(r.x + AROUND >= 12.0 && r.x + r.w - AROUND <= 348.0 && r.y + r.h - AROUND < 700.0);
    }
}
