//! The screen of a call (`CallWindow`): full, over the lock too, or a small sign at the top.

use std::cell::{Cell, RefCell};
use std::rc::Rc;

use favor_config::Settings;
use slint::platform::software_renderer::{PremultipliedRgbaColor, RepaintBufferType};
use slint::platform::WindowEvent;
use slint::{ComponentHandle, LogicalPosition};
use smithay::backend::egl::{EGLContext, EGLDisplay};

use crate::gl_layer::GlLayer;
use crate::platform::{evdev_button_to_slint, init_platform, with_prepared_adapter, LayerWindowAdapter};
use crate::topbar::SoftwareFrame;
pub use crate::ui::CallStage;
use crate::ui::{CallWindow, Theme};

/// The small sign, and how far from the top it hangs.
pub const MINI: (u32, u32) = (260, 44);
pub const MINI_TOP: i32 = 46;
/// Under the clock of the lock screen, where that stands at the top.
const UNDER_CLOCK: i32 = 240;

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum CallAction {
    Answer,
    HangUp,
    Mute,
    Louder,
    Tone(String),
    Hide,
    Show,
    TakeWaiting,
    RefuseWaiting,
}

/// What it shows.
#[derive(Debug, Clone, PartialEq, Default)]
pub struct CallView {
    pub stage: Option<CallStage>,
    pub name: String,
    pub line: String,
    pub letters: String,
    pub tone: [u8; 3],
    pub time: String,
    pub muted: bool,
    pub speaker: bool,
    pub has_speaker: bool,
    pub can_mute: bool,
    pub waiting: String,
}

pub struct CallLayer {
    component: CallWindow,
    adapter: Rc<LayerWindowAdapter>,
    actions: Rc<RefCell<Vec<CallAction>>>,
    open: bool,
    mini: bool,
    locked: bool,
    view: CallView,
    output: (u32, u32),
    scale: f32,
    last_pointer: Cell<LogicalPosition>,
    pointer_inside: Cell<bool>,
    sw_buf: Vec<PremultipliedRgbaColor>,
    sw_rgba: Vec<u8>,
}

impl CallLayer {
    pub fn new_gl(display: &EGLDisplay, share: &EGLContext, w: u32, h: u32, scale: f32, settings: &Settings) -> Result<Self, String> {
        init_platform()?;
        let (w, h, scale) = (w.max(1), h.max(1), sanitize_scale(scale));
        let px = |v: u32| (v as f32 * scale).round().max(1.0) as u32;
        let gl = GlLayer::new(display, share, px(w), px(h))?;
        Self::finish_init(LayerWindowAdapter::new_gl(gl, scale)?, w, h, scale, settings)
    }

    pub fn new_software(w: u32, h: u32, scale: f32, settings: &Settings) -> Result<Self, String> {
        init_platform()?;
        let (w, h, scale) = (w.max(1), h.max(1), sanitize_scale(scale));
        Self::finish_init(LayerWindowAdapter::new_software(w, h, scale, RepaintBufferType::ReusedBuffer), w, h, scale, settings)
    }

    fn finish_init(adapter: Rc<LayerWindowAdapter>, w: u32, h: u32, scale: f32, settings: &Settings) -> Result<Self, String> {
        let component = with_prepared_adapter(adapter.clone(), CallWindow::new).map_err(|e| format!("CallWindow::new failed: {e}"))?;
        let actions = Rc::new(RefCell::new(Vec::new()));
        macro_rules! bind {
            ($on:ident, $act:expr) => {{
                let q = actions.clone();
                component.$on(move || q.borrow_mut().push($act));
            }};
        }
        bind!(on_answer, CallAction::Answer);
        bind!(on_hang_up, CallAction::HangUp);
        bind!(on_mute, CallAction::Mute);
        bind!(on_louder, CallAction::Louder);
        bind!(on_hide_call, CallAction::Hide);
        bind!(on_show_call, CallAction::Show);
        bind!(on_take_waiting, CallAction::TakeWaiting);
        bind!(on_refuse_waiting, CallAction::RefuseWaiting);
        let q = actions.clone();
        component.on_tone_key(move |k| q.borrow_mut().push(CallAction::Tone(k.to_string())));
        component.show().map_err(|e| format!("CallWindow::show failed: {e}"))?;
        adapter.scale_with_elements();
        adapter.sync_initial_geometry(w, h, scale);
        let mut layer = Self {
            component,
            adapter,
            actions,
            open: false,
            mini: false,
            locked: false,
            view: CallView::default(),
            output: (w, h),
            scale,
            last_pointer: Cell::new(LogicalPosition::new(0.0, 0.0)),
            pointer_inside: Cell::new(false),
            sw_buf: Vec::new(),
            sw_rgba: Vec::new(),
        };
        layer.apply_settings(settings);
        Ok(layer)
    }

    pub fn is_open(&self) -> bool {
        self.open
    }

    pub fn is_mini(&self) -> bool {
        self.mini
    }

    pub fn physical_size(&self) -> (u32, u32) {
        self.adapter.physical_size()
    }

    /// Where it is on the output: x, y, width, height.
    pub fn rect(&self) -> (i32, i32, u32, u32) {
        let (w, h) = self.output;
        if self.mini {
            // As large as the size of the elements chosen in Settings.
            let k = crate::elements();
            let mw = ((MINI.0 as f32 * k) as u32).min(w);
            let top = if self.locked && h > w { UNDER_CLOCK } else { (MINI_TOP as f32 * k) as i32 };
            ((w - mw) as i32 / 2, top, mw, (MINI.1 as f32 * k) as u32)
        } else {
            (0, 0, w, h)
        }
    }

    fn fit(&mut self) -> bool {
        let (_, _, w, h) = self.rect();
        self.adapter.set_logical_size_and_scale(w, h, self.scale)
    }

    pub fn resize(&mut self, w: u32, h: u32, scale: f32) -> bool {
        (self.output, self.scale) = ((w.max(1), h.max(1)), sanitize_scale(scale));
        self.fit()
    }

    pub fn set_locked(&mut self, locked: bool) {
        self.locked = locked;
    }

    pub fn set_mini(&mut self, mini: bool) {
        if self.mini != mini {
            self.mini = mini;
            self.on_pointer_leave();
            self.component.set_mini(mini);
            self.fit();
            self.adapter.request_redraw_now();
        }
    }

    pub fn apply_theme(&mut self, theme: crate::ShellTheme) -> bool {
        let changed = crate::apply_theme_to_global(&self.component.global::<Theme>(), theme.scaled_whole());
        if changed && self.open {
            self.adapter.request_redraw_now();
        }
        changed
    }

    pub fn apply_settings(&mut self, settings: &Settings) {
        favor_ui::apply_language(&settings.locale.language);
        self.apply_theme(crate::ShellTheme::from_settings(settings));
    }

    /// Shows this; a call that was not on the screen begins with a clean keypad.
    pub fn show(&mut self, v: CallView) {
        if !self.open {
            self.open = true;
            self.actions.borrow_mut().clear();
            self.component.set_keypad(false);
            self.component.set_tones("".into());
        } else if v == self.view {
            return;
        }
        let c = &self.component;
        c.set_stage(v.stage.unwrap_or(CallStage::Over));
        c.set_name(v.name.as_str().into());
        c.set_line(v.line.as_str().into());
        c.set_letters(v.letters.as_str().into());
        c.set_tone(slint::Color::from_rgb_u8(v.tone[0], v.tone[1], v.tone[2]));
        c.set_time(v.time.as_str().into());
        c.set_muted(v.muted);
        c.set_speaker(v.speaker);
        c.set_has_speaker(v.has_speaker);
        c.set_can_mute(v.can_mute);
        c.set_waiting(v.waiting.as_str().into());
        self.view = v;
        self.adapter.request_redraw_now();
    }

    pub fn close(&mut self) {
        if self.open {
            self.on_pointer_leave();
            self.open = false;
            self.actions.borrow_mut().clear();
            self.set_mini(false);
        }
    }

    pub fn set_progress(&mut self, progress: f32) {
        let p = progress.clamp(0.0, 1.0);
        if (self.component.get_progress() - p).abs() > 0.002 {
            self.component.set_progress(p);
            if self.open {
                self.adapter.request_redraw_now();
            }
        }
    }

    pub fn on_pointer_motion(&self, x: f32, y: f32) {
        if !self.open {
            return;
        }
        let position = LogicalPosition::new(x, y);
        self.last_pointer.set(position);
        self.pointer_inside.set(true);
        let _ = self.adapter.dispatch_event(WindowEvent::PointerMoved { position });
    }

    pub fn on_pointer_leave(&self) {
        if self.pointer_inside.replace(false) {
            let _ = self.adapter.dispatch_event(WindowEvent::PointerExited);
        }
    }

    pub fn on_pointer_button(&self, evdev_button: u32, pressed: bool) {
        if !self.open {
            return;
        }
        let (position, button) = (self.last_pointer.get(), evdev_button_to_slint(evdev_button));
        let _ = self.adapter.dispatch_event(if pressed { WindowEvent::PointerPressed { position, button } } else { WindowEvent::PointerReleased { position, button } });
    }

    pub fn take_actions(&self) -> Vec<CallAction> {
        std::mem::take(&mut *self.actions.borrow_mut())
    }

    pub fn needs_redraw(&self) -> bool {
        self.open && self.adapter.needs_redraw()
    }

    pub fn has_active_animations(&self) -> bool {
        self.open && self.adapter.has_active_animations()
    }

    pub fn force_redraw(&self) {
        self.adapter.request_redraw_now();
    }

    pub fn gl_layer(&self) -> Option<&Rc<GlLayer>> {
        self.adapter.gl_layer()
    }

    pub fn render_gl_if_needed(&self) -> Result<Option<u64>, String> {
        if !self.open {
            return Ok(None);
        }
        self.adapter.render_gl_if_needed()
    }

    pub fn render_software_if_needed(&mut self) -> Option<SoftwareFrame<'_>> {
        if !self.open {
            return None;
        }
        let (phys_w, phys_h) = self.adapter.physical_size();
        let pixel_count = (phys_w as usize).saturating_mul(phys_h as usize);
        if self.sw_buf.len() != pixel_count {
            self.sw_buf.clear();
            self.sw_buf
                .resize(pixel_count, PremultipliedRgbaColor::default());
        }
        let damage = self
            .adapter
            .render_software_if_needed(&mut self.sw_buf, phys_w as usize)?;

        self.sw_rgba.clear();
        self.sw_rgba.reserve(pixel_count * 4);
        for px in &self.sw_buf {
            self.sw_rgba.push(px.red);
            self.sw_rgba.push(px.green);
            self.sw_rgba.push(px.blue);
            self.sw_rgba.push(px.alpha);
        }
        Some(SoftwareFrame {
            width: phys_w,
            height: phys_h,
            rgba: &self.sw_rgba,
            damage,
        })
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
    use crate::platform::update_timers_and_animations;

    fn pressed(l: &CallLayer, w: u32, h: u32) -> Vec<CallAction> {
        let mut all = Vec::new();
        for y in (0..h).step_by(12) {
            for x in (0..w).step_by(12) {
                l.on_pointer_motion(x as f32, y as f32);
                l.on_pointer_button(0x110, true);
                l.on_pointer_button(0x110, false);
                for a in l.take_actions() {
                    if !all.contains(&a) {
                        all.push(a);
                    }
                }
            }
        }
        all
    }

    #[test]
    fn each_stage_offers_what_fits_it() {
        let mut settings = Settings::default();
        settings.appearance.animations = false;
        let mut l = CallLayer::new_software(432, 900, 1.0, &settings).unwrap();
        let view = |stage| CallView { stage: Some(stage), name: "Ann".into(), tone: [56, 189, 248], has_speaker: true, can_mute: true, ..CallView::default() };
        l.show(view(CallStage::Incoming));
        update_timers_and_animations();
        assert!(l.render_software_if_needed().is_some());
        let a = pressed(&l, 432, 900);
        assert!(a.len() == 2 && a.contains(&CallAction::Answer) && a.contains(&CallAction::HangUp), "{a:?}");
        l.show(view(CallStage::Dialing));
        let a = pressed(&l, 432, 900);
        assert!(a.contains(&CallAction::HangUp) && a.contains(&CallAction::Hide) && a.contains(&CallAction::Mute) && !a.contains(&CallAction::Answer), "{a:?}");
        l.show(CallView { waiting: "Bob".into(), ..view(CallStage::Talking) });
        let a = pressed(&l, 432, 900);
        assert!(a.contains(&CallAction::TakeWaiting) && a.contains(&CallAction::RefuseWaiting), "{a:?}");
        l.set_mini(true);
        assert_eq!(l.rect(), (86, MINI_TOP, 260, MINI.1));
        l.set_locked(true);
        assert_eq!(l.rect().1, UNDER_CLOCK);
        l.set_locked(false);
        assert_eq!(pressed(&l, 260, MINI.1), [CallAction::Show]);
        l.show(view(CallStage::Over));
        l.close();
        assert!(!l.is_open() && !l.is_mini() && pressed(&l, 260, MINI.1).is_empty());
    }

    /// `CALL_PICTURES=dir cargo test -p favor-shell call::tests::pictures -- --ignored`
    #[test]
    #[ignore]
    fn pictures() {
        let Some(dir) = std::env::var_os("CALL_PICTURES").map(std::path::PathBuf::from) else { return };
        let settings = Settings::default();
        favor_ui::apply_language(&std::env::var("CALL_LANG").unwrap_or_else(|_| "en".into()));
        let v = |stage, name: &str, letters: &str, tone| CallView {
            stage: Some(stage),
            name: name.into(),
            letters: letters.into(),
            line: if letters.is_empty() { String::new() } else { "+380 44 000 00 01".into() },
            tone,
            time: "1:05".into(),
            ..CallView::default()
        };
        let all = [
            ("incoming", v(CallStage::Incoming, "Леся Українка", "ЛУ", [244, 114, 182]), false),
            ("dialing", v(CallStage::Dialing, "+380 44 000 00 02", "", [56, 189, 248]), false),
            ("talking", CallView { waiting: "Anna Smith".into(), has_speaker: true, can_mute: true, muted: true, ..v(CallStage::Talking, "Bank", "B", [74, 222, 128]) }, false),
            ("keypad", v(CallStage::Talking, "Bank", "B", [74, 222, 128]), false),
            ("over", v(CallStage::Over, "Bank", "B", [74, 222, 128]), false),
            ("small", v(CallStage::Talking, "Леся Українка", "ЛУ", [244, 114, 182]), true),
        ];
        for (w, h, s) in [(432u32, 960u32, 1.5f32), (900, 420, 1.0), (1280, 800, 1.0)] {
            for (name, view, mini) in &all {
                let mut l = CallLayer::new_software(w, h, s, &settings).unwrap();
                l.set_mini(*mini);
                l.show(view.clone());
                l.set_progress(1.0);
                l.component.set_keypad(*name == "keypad");
                for _ in 0..8 {
                    std::thread::sleep(std::time::Duration::from_millis(60));
                    update_timers_and_animations();
                    let _ = l.render_software_if_needed();
                }
                l.force_redraw();
                let f = l.render_software_if_needed().unwrap();
                image::RgbaImage::from_raw(f.width, f.height, f.rgba.to_vec()).unwrap().save(dir.join(format!("{name}-{w}.png"))).unwrap();
            }
        }
    }
}
