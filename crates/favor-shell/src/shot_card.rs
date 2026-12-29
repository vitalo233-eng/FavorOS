//! A taken screenshot in the corner of tablet mode (`ShotCardWindow`): the compositor flies the
//! picture there, the card offers what to do with it.

use std::cell::{Cell, RefCell};
use std::rc::Rc;

use slint::platform::software_renderer::{PremultipliedRgbaColor, RepaintBufferType};
use slint::platform::WindowEvent;
use slint::{ComponentHandle, LogicalPosition};
use smithay::backend::egl::{EGLContext, EGLDisplay};
use favor_config::Settings;

use crate::gl_layer::GlLayer;
use crate::platform::{evdev_button_to_slint, init_platform, with_prepared_adapter, LayerWindowAdapter};
use crate::desktop::RectF;
use crate::topbar::SoftwareFrame;
use crate::ui::{ShotCardWindow, Theme};

/// Room above the picture for its shadow.
const ABOVE: f32 = 24.0;
/// The buttons with their background, and between them and the picture.
const ROW: f32 = 64.0;
const BETWEEN: f32 = 8.0;
const BORDER: f32 = 4.0;
/// From the lower edge of the screen: the sign of the gestures is there.
const BELOW: f32 = 32.0;

/// Everything about the places: the layer and the picture on the screen, both in pixels of the
/// shell (`screenshot_shelf.xml`: 80 wide on a phone, 192 by 107 on a large screen).
#[derive(Debug, Clone, Copy, PartialEq)]
struct Places {
    layer: RectF,
    picture: RectF,
    large: bool,
}

fn places(out_w: f32, out_h: f32, (pw, ph): (u32, u32)) -> Places {
    let large = out_w.min(out_h) >= 600.0;
    let ratio = ph.max(1) as f32 / pw.max(1) as f32;
    let mut w = if large { 192.0 } else { 80.0 };
    let mut h = w * ratio;
    // A long picture, or a phone on its side: what is there above the buttons.
    let most = (out_h - BELOW - ROW - BETWEEN - 2.0 * BORDER - ABOVE).clamp(48.0, 240.0);
    if h > most {
        (w, h) = (most / ratio, most);
    }
    let (w, h) = (w.max(24.0).round(), h.max(24.0).round());
    let y = out_h - BELOW - ROW - BETWEEN - BORDER - h;
    let picture = RectF::new(12.0 + BORDER, y, w, h);
    let top = (y - BORDER - ABOVE).max(0.0).floor();
    Places { layer: RectF::new(0.0, top, out_w.min(1100.0), out_h - top), picture, large }
}

/// A picture with round corners, as round as those of the card when it is as small.
pub fn rounded(rgba: &mut [u8], w: u32, h: u32, out: (f32, f32)) {
    let at = places(out.0, out.1, (w, h)).picture;
    let r = 12.0 * w as f32 / at.w.max(1.0);
    let n = (r.ceil() as u32).min(w / 2).min(h / 2);
    for y in 0..n {
        for x in 0..n {
            let (dx, dy) = (r - x as f32 - 0.5, r - y as f32 - 0.5);
            let k = (r - dx.hypot(dy) + 0.5).clamp(0.0, 1.0);
            if k >= 1.0 {
                continue;
            }
            for (px, py) in [(x, y), (w - 1 - x, y), (x, h - 1 - y), (w - 1 - x, h - 1 - y)] {
                // Counted into the colours too: the renderer takes them so.
                for c in &mut rgba[((py * w + px) * 4) as usize..][..4] {
                    *c = (f32::from(*c) * k) as u8;
                }
            }
        }
    }
}

pub struct ShotCardLayer {
    component: ShotCardWindow,
    adapter: Rc<LayerWindowAdapter>,
    actions: Rc<RefCell<Vec<String>>>,
    gone: Rc<Cell<bool>>,
    places: Places,
    picture: (u32, u32),
    at: Cell<LogicalPosition>,
    sw_buf: Vec<PremultipliedRgbaColor>,
    sw_rgba: Vec<u8>,
}

impl ShotCardLayer {
    /// `rgba`: the picture, its colours multiplied by the alpha.
    pub fn new_gl(display: &EGLDisplay, share: &EGLContext, out: (u32, u32, f32), settings: &Settings, picture: (u32, u32, &[u8])) -> Result<Self, String> {
        init_platform()?;
        let (w, h, scale) = crate::inner_output(out.0, out.1, sanitize_scale(out.2));
        let at = places(w as f32, h as f32, (picture.0, picture.1));
        let px = |v: f32| (v * scale).round().max(1.0) as u32;
        let gl = GlLayer::new(display, share, px(at.layer.w), px(at.layer.h))?;
        let adapter = LayerWindowAdapter::new_gl(gl, scale)?;
        Self::finish_init(adapter, scale, settings, at, picture)
    }

    pub fn new_software(out: (u32, u32, f32), settings: &Settings, picture: (u32, u32, &[u8])) -> Result<Self, String> {
        init_platform()?;
        let (w, h, scale) = crate::inner_output(out.0, out.1, sanitize_scale(out.2));
        let at = places(w as f32, h as f32, (picture.0, picture.1));
        let adapter = LayerWindowAdapter::new_software(at.layer.w as u32, at.layer.h as u32, scale, RepaintBufferType::ReusedBuffer);
        Self::finish_init(adapter, scale, settings, at, picture)
    }

    fn finish_init(adapter: Rc<LayerWindowAdapter>, scale: f32, settings: &Settings, at: Places, (pw, ph, rgba): (u32, u32, &[u8])) -> Result<Self, String> {
        let component = with_prepared_adapter(adapter.clone(), ShotCardWindow::new)
            .map_err(|e| format!("ShotCardWindow::new failed: {e}"))?;
        component.show().map_err(|e| format!("ShotCardWindow::show failed: {e}"))?;
        adapter.sync_initial_geometry(at.layer.w as u32, at.layer.h as u32, scale);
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
        component.set_picture(slint::Image::from_rgba8_premultiplied(slint::SharedPixelBuffer::clone_from_slice(rgba, pw, ph)));
        let layer = Self { component, adapter, actions, gone, places: at, picture: (pw, ph), at: Default::default(), sw_buf: Vec::new(), sw_rgba: Vec::new() };
        layer.place();
        layer.apply_theme(crate::ShellTheme::from_settings(settings));
        Ok(layer)
    }

    fn place(&self) {
        let (c, p) = (&self.component, &self.places);
        c.set_pic_x(p.picture.x);
        c.set_pic_y(p.picture.y - p.layer.y);
        c.set_pic_w(p.picture.w);
        c.set_pic_h(p.picture.h);
        c.set_row_bottom(p.layer.h - BELOW);
        c.set_large(p.large);
    }

    /// The screen turned or changed its scale. `true`: the layer has another size.
    pub fn resize_output(&mut self, w: u32, h: u32, scale: f32) -> bool {
        let (w, h, scale) = crate::inner_output(w, h, sanitize_scale(scale));
        let at = places(w as f32, h as f32, self.picture);
        if at != self.places {
            self.places = at;
            self.place();
        }
        self.adapter.set_logical_size_and_scale(at.layer.w as u32, at.layer.h as u32, scale)
    }

    pub fn apply_theme(&self, theme: crate::ShellTheme) -> bool {
        let changed = crate::apply_theme_to_global(&self.component.global::<Theme>(), theme.scaled_whole());
        if changed {
            self.adapter.request_redraw_now();
        }
        changed
    }

    /// The buttons come up from the edge.
    /// `more`: the program can be scrolled for a longer picture.
    pub fn show(&self, more: bool) {
        self.component.set_more(more);
        crate::platform::update_timers_and_animations();
        self.component.set_shown(true);
        self.adapter.request_redraw_now();
    }

    /// The picture has come to its place.
    pub fn land(&self) {
        if !self.component.get_landed() {
            self.component.set_landed(true);
            self.adapter.request_redraw_now();
        }
    }

    /// To the side it is at, and away.
    pub fn leave(&self) {
        self.component.invoke_leave(0.0);
        self.adapter.request_redraw_now();
    }

    pub fn is_leaving(&self) -> bool {
        self.component.get_leaving()
    }

    pub fn is_gone(&self) -> bool {
        self.gone.get()
    }

    pub fn is_held(&self) -> bool {
        self.component.get_held()
    }

    pub fn take_actions(&self) -> Vec<String> {
        std::mem::take(&mut *self.actions.borrow_mut())
    }

    /// The layer on the screen, in its pixels.
    pub fn window_rect(&self) -> RectF {
        self.places.layer.times(crate::elements())
    }

    /// The picture on the screen, in its pixels.
    pub fn picture_rect(&self) -> RectF {
        self.places.picture.times(crate::elements())
    }

    /// Whether `(x, y)` of the screen is on the picture or the buttons.
    pub fn contains(&self, x: f32, y: f32) -> bool {
        let (x, y, at) = (x / crate::elements(), y / crate::elements(), &self.places);
        let row = RectF::new(12.0, at.layer.y + at.layer.h - BELOW - ROW, self.component.get_row_width(), ROW);
        !self.is_leaving() && (row.contains(x, y) || at.picture.contains(x, y))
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
    fn the_picture_is_as_wide_as_on_android_and_fits() {
        let phone = places(411.0, 915.0, (1080, 2400));
        assert_eq!((phone.picture.x, phone.picture.w, phone.picture.h), (16.0, 80.0, 178.0));
        assert_eq!(phone.picture.y + phone.picture.h, 915.0 - BELOW - ROW - BETWEEN - BORDER);
        assert!(!phone.large);
        let tablet = places(1280.0, 800.0, (2560, 1600));
        assert_eq!((tablet.picture.w, tablet.picture.h, tablet.large), (192.0, 120.0, true));
        for (w, h, pic) in [(915.0, 411.0, (2400, 1080)), (411.0, 915.0, (200, 4000)), (411.0, 915.0, (4000, 20))] {
            let p = places(w, h, pic);
            assert!(p.layer.y >= 0.0 && p.picture.y >= p.layer.y && p.picture.w <= 192.0, "{p:?}");
        }
    }

    #[test]
    fn corners_are_cut_and_the_middle_stays() {
        let (w, h) = (160, 355);
        let mut px = vec![200u8; (w * h * 4) as usize];
        rounded(&mut px, w, h, (411.0, 915.0));
        assert_eq!(px[..4], [0; 4]);
        assert_eq!(px[(w * h * 4 - 4) as usize..], [0; 4]);
        assert_eq!(px[((h / 2 * w) * 4) as usize..][..4], [200; 4]);
    }

    #[test]
    fn a_press_on_a_button_acts_and_a_swipe_sends_it_away() {
        let mut settings = Settings::default();
        settings.desktop.tablet_mode = true;
        let px = vec![255u8; 80 * 178 * 4];
        let mut card = ShotCardLayer::new_software((411, 915, 1.0), &settings, (80, 178, &px)).unwrap();
        card.show(true);
        card.land();
        let wait = |ms: u64| {
            std::thread::sleep(std::time::Duration::from_millis(ms));
            crate::platform::update_timers_and_animations();
        };
        wait(600);
        assert!(card.render_software_if_needed().is_some());
        let top = card.window_rect().y;
        assert!(card.contains(40.0, 851.0) && card.contains(40.0, 700.0) && !card.contains(300.0, 700.0));
        let press = |x: f32, y: f32, down: bool| {
            card.on_pointer_motion(x, y - top);
            card.on_pointer_button(0x110, down);
        };
        press(40.0, 851.0, true);
        press(40.0, 851.0, false);
        assert_eq!(card.take_actions(), ["share"]);
        press(40.0, 700.0, true);
        press(40.0, 700.0, false);
        assert_eq!(card.take_actions(), ["edit"]);
        // A little way and back: it stays, and no button is pressed.
        for (to, goes) in [(80.0, false), (170.0, true)] {
            press(40.0, 851.0, true);
            for i in 1..=10 {
                wait(12);
                card.on_pointer_motion(40.0 + (to - 40.0) * i as f32 / 10.0, 851.0 - top);
            }
            wait(100);
            press(to, 851.0, false);
            assert_eq!(card.is_leaving(), goes, "to {to}");
            assert!(card.take_actions().is_empty());
            wait(350);
        }
        wait(150);
        assert!(card.is_gone());
    }
}
