//! What was just copied, in the corner of tablet mode (`ClipCardWindow`), after
//! `ClipboardOverlayView` of SystemUI (Android Open Source Project, Apache License 2.0).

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
use crate::ui::{ClipCardWindow, Theme};

/// Room for the shadow above and to the right.
const AROUND: f32 = 24.0;
const WIDTH: f32 = 208.0;
/// From the lower edge of the screen (the sign of the gestures is there), and from the keyboard.
const BELOW: f32 = 32.0;
const OVER_KEYS: f32 = 6.0;
/// As far as a finger may miss (`SWIPE_PADDING_DP`).
const MISS: f32 = 12.0;

/// What was copied.
#[derive(Debug, Clone, PartialEq)]
pub enum Copied {
    Text(String),
    /// A small picture of it, its colours multiplied by the alpha.
    Image { width: u32, height: u32, rgba: Vec<u8> },
    /// Something that is only told of.
    Else,
    /// A secret of a password manager.
    Hidden,
}

impl Copied {
    fn height(&self) -> f32 {
        match self {
            Copied::Image { width, height, .. } => (80.0 * *height as f32 / (*width).max(1) as f32).clamp(24.0, 240.0).round(),
            _ => 80.0,
        }
    }
}

fn place(out_w: f32, out_h: f32, keys: f32, pic: f32) -> RectF {
    let bottom = out_h - if keys > 0.0 { keys + OVER_KEYS } else { BELOW };
    let h = (pic + 16.0 + AROUND).min(bottom.max(64.0));
    // The shadow and the movement below the card are seen as well.
    RectF::new(0.0, (bottom - h).max(0.0).floor(), out_w.min(WIDTH), h + 16.0)
}

pub struct ClipCardLayer {
    component: ClipCardWindow,
    adapter: Rc<LayerWindowAdapter>,
    actions: Rc<RefCell<Vec<String>>>,
    gone: Rc<Cell<bool>>,
    rect: RectF,
    pic: f32,
    at: Cell<LogicalPosition>,
    sw_buf: Vec<PremultipliedRgbaColor>,
    sw_rgba: Vec<u8>,
}

impl ClipCardLayer {
    /// `keys`: how much of the screen the keyboard takes, in its pixels.
    pub fn new_gl(display: &EGLDisplay, share: &EGLContext, out: (u32, u32, f32), keys: f32, settings: &Settings, what: &Copied) -> Result<Self, String> {
        init_platform()?;
        let (w, h, scale) = crate::inner_output(out.0, out.1, sanitize_scale(out.2));
        let at = place(w as f32, h as f32, keys / crate::elements(), what.height());
        let px = |v: f32| (v * scale).round().max(1.0) as u32;
        let gl = GlLayer::new(display, share, px(at.w), px(at.h))?;
        Self::finish_init(LayerWindowAdapter::new_gl(gl, scale)?, scale, settings, at, keys > 0.0, what)
    }

    pub fn new_software(out: (u32, u32, f32), keys: f32, settings: &Settings, what: &Copied) -> Result<Self, String> {
        init_platform()?;
        let (w, h, scale) = crate::inner_output(out.0, out.1, sanitize_scale(out.2));
        let at = place(w as f32, h as f32, keys / crate::elements(), what.height());
        let adapter = LayerWindowAdapter::new_software(at.w as u32, at.h as u32, scale, RepaintBufferType::ReusedBuffer);
        Self::finish_init(adapter, scale, settings, at, keys > 0.0, what)
    }

    fn finish_init(adapter: Rc<LayerWindowAdapter>, scale: f32, settings: &Settings, rect: RectF, small: bool, what: &Copied) -> Result<Self, String> {
        let component = with_prepared_adapter(adapter.clone(), ClipCardWindow::new).map_err(|e| format!("ClipCardWindow::new failed: {e}"))?;
        component.show().map_err(|e| format!("ClipCardWindow::show failed: {e}"))?;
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
        component.set_small(small);
        let layer = Self { component, adapter, actions, gone, rect, pic: what.height(), at: Default::default(), sw_buf: Vec::new(), sw_rgba: Vec::new() };
        layer.component.set_bottom(rect.h - 16.0);
        layer.apply_theme(crate::ShellTheme::from_settings(settings));
        layer.say(what);
        Ok(layer)
    }

    fn say(&self, what: &Copied) {
        let c = &self.component;
        c.set_pic_h(what.height());
        c.set_can_share(!matches!(what, Copied::Hidden));
        c.set_can_edit(matches!(what, Copied::Text(_) | Copied::Image { .. }));
        let (kind, text) = match what {
            Copied::Text(t) => ("text", t.trim().chars().take(500).collect()),
            Copied::Image { width, height, rgba } => {
                c.set_picture(slint::Image::from_rgba8_premultiplied(slint::SharedPixelBuffer::clone_from_slice(rgba, *width, *height)));
                ("image", String::new())
            }
            Copied::Else => ("text", favor_config::tr!("Скопировано", "Copied", "Скопійовано").to_string()),
            Copied::Hidden => ("hidden", "\u{2022}".repeat(6)),
        };
        c.set_kind(kind.into());
        c.set_one_word(!text.contains(char::is_whitespace));
        c.set_text(text.into());
    }

    /// The screen, its scale or the keyboard changed. `true`: the layer has another size.
    pub fn resize_output(&mut self, w: u32, h: u32, scale: f32, keys: f32) -> bool {
        let (w, h, scale) = crate::inner_output(w, h, sanitize_scale(scale));
        self.rect = place(w as f32, h as f32, keys / crate::elements(), self.pic);
        self.component.set_bottom(self.rect.h - 16.0);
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

    /// The sign over the keyboard becomes the card.
    pub fn open(&self) {
        self.component.set_small(false);
        self.adapter.request_redraw_now();
    }

    pub fn leave(&self) {
        if !self.is_leaving() {
            self.component.invoke_leave(0.0);
            self.adapter.request_redraw_now();
        }
    }

    pub fn is_leaving(&self) -> bool {
        self.component.get_leaving() || self.component.get_fading()
    }

    pub fn is_gone(&self) -> bool {
        self.gone.get()
    }

    pub fn is_held(&self) -> bool {
        self.component.get_held()
    }

    pub fn is_small(&self) -> bool {
        self.component.get_small()
    }

    pub fn take_actions(&self) -> Vec<String> {
        std::mem::take(&mut *self.actions.borrow_mut())
    }

    /// The layer on the screen, in its pixels.
    pub fn window_rect(&self) -> RectF {
        self.rect.times(crate::elements())
    }

    /// Whether `(x, y)` of the screen is on it, or a finger's miss away.
    pub fn contains(&self, x: f32, y: f32) -> bool {
        let (x, y) = (x / crate::elements(), y / crate::elements());
        let bottom = self.rect.y + self.rect.h - 16.0;
        let near = |r: RectF| RectF::new(r.x - MISS, r.y - MISS, r.w + 2.0 * MISS, r.h + 2.0 * MISS).contains(x, y);
        !self.is_leaving()
            && if self.is_small() {
                near(RectF::new(8.0, bottom - 54.0, 68.0, 48.0))
            } else {
                (self.component.get_can_share() && near(RectF::new(12.0, bottom - 64.0, self.component.get_row_width(), 64.0)))
                    || near(RectF::new(20.0, bottom - 16.0 - self.pic, 88.0, self.pic + 8.0))
            }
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

    fn settings() -> Settings {
        let mut s = Settings::default();
        s.desktop.tablet_mode = true;
        s
    }

    fn wait(ms: u64) {
        std::thread::sleep(std::time::Duration::from_millis(ms));
        crate::platform::update_timers_and_animations();
    }

    #[test]
    fn the_card_is_shared_edited_and_goes() {
        let card = ClipCardLayer::new_software((411, 915, 1.0), 0.0, &settings(), &Copied::Text("hello there".into())).unwrap();
        card.show();
        wait(450);
        let at = card.window_rect();
        let tap = |x: f32, y: f32| {
            assert!(card.contains(x, y));
            card.on_pointer_motion(x - at.x, y - at.y);
            card.on_pointer_button(0x110, true);
            card.on_pointer_button(0x110, false);
        };
        tap(144.0, 851.0);
        tap(64.0, 830.0);
        assert_eq!(card.take_actions(), ["share", "edit"]);
        assert!(!card.contains(300.0, 851.0) && !card.contains(64.0, 700.0));
        card.leave();
        assert!(card.is_leaving() && !card.contains(64.0, 830.0));
        // The time begins with the first look at it.
        wait(20);
        wait(450);
        assert!(card.is_gone());
    }

    #[test]
    fn over_the_keyboard_it_is_a_sign_that_opens() {
        let card = ClipCardLayer::new_software((411, 915, 1.0), 300.0, &settings(), &Copied::Hidden).unwrap();
        card.show();
        wait(450);
        let at = card.window_rect();
        assert!(card.is_small() && card.contains(40.0, 580.0) && !card.contains(64.0, 540.0));
        card.on_pointer_motion(40.0, 580.0 - at.y);
        card.on_pointer_button(0x110, true);
        card.on_pointer_button(0x110, false);
        assert_eq!(card.take_actions(), ["open"]);
        card.open();
        assert!(card.contains(64.0, 540.0));
        // A secret is neither shared nor shown.
        assert!(!card.component.get_can_share() && !card.component.get_can_edit());
    }
}
