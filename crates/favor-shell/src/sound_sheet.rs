//! The sound of a touch device (`SoundSheetWindow`): a sheet from the bottom edge with the output
//! and the volumes, after `VolumePanelRoot` of Android 17 (Copyright The Android Open Source
//! Project, Apache License 2.0).

use std::cell::{Cell, RefCell};
use std::rc::Rc;

use favor_config::Settings;
use slint::platform::software_renderer::{PremultipliedRgbaColor, RepaintBufferType};
use slint::platform::WindowEvent;
use slint::{ComponentHandle, LogicalPosition, ModelRc, SharedString, VecModel};
use smithay::backend::egl::{EGLContext, EGLDisplay};

use crate::desktop::RectF;
use crate::gl_layer::GlLayer;
use crate::platform::{evdev_button_to_slint, init_platform, with_prepared_adapter, LayerWindowAdapter};
use crate::topbar::SoftwareFrame;
use crate::ui::{SoundSheetWindow, Theme};

/// The sheet is not wider than this (`BottomSheet`).
const WIDEST: f32 = 640.0;
const TALLEST: f32 = 660.0;
/// A lower screen has less room between the parts.
const LOW: f32 = 480.0;

/// What the sheet shows.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct SoundChoice {
    /// The program that plays now.
    pub player: Option<String>,
    pub outputs: Vec<String>,
    pub output: Option<usize>,
    pub media: f32,
    pub media_muted: bool,
    pub notes: f32,
    pub notes_off: bool,
}

#[derive(Debug, Clone, PartialEq)]
pub enum SoundAction {
    Close,
    Settings,
    Output(usize),
    Media(f32),
    MuteMedia,
    /// `true`: the finger left the slider.
    Notes(f32, bool),
    MuteNotes,
}

fn place(out_w: f32, out_h: f32) -> RectF {
    let (w, h) = (out_w.min(WIDEST), out_h.min(TALLEST));
    RectF::new(((out_w - w) / 2.0).floor(), out_h - h, w, h)
}

pub struct SoundSheetLayer {
    component: SoundSheetWindow,
    adapter: Rc<LayerWindowAdapter>,
    actions: Rc<RefCell<Vec<SoundAction>>>,
    gone: Rc<Cell<bool>>,
    said: RefCell<Option<SoundChoice>>,
    /// The finger is on a slider: it leads.
    held: Cell<bool>,
    rect: RectF,
    low: bool,
    at: Cell<LogicalPosition>,
    sw_buf: Vec<PremultipliedRgbaColor>,
    sw_rgba: Vec<u8>,
}

impl SoundSheetLayer {
    pub fn new_gl(display: &EGLDisplay, share: &EGLContext, out: (u32, u32, f32), settings: &Settings, choice: &SoundChoice) -> Result<Self, String> {
        init_platform()?;
        let (w, h, scale) = crate::inner_output(out.0, out.1, sanitize_scale(out.2));
        let at = place(w as f32, h as f32);
        let px = |v: f32| (v * scale).round().max(1.0) as u32;
        let gl = GlLayer::new(display, share, px(at.w), px(at.h))?;
        Self::finish_init(LayerWindowAdapter::new_gl(gl, scale)?, scale, settings, at, choice)
    }

    pub fn new_software(out: (u32, u32, f32), settings: &Settings, choice: &SoundChoice) -> Result<Self, String> {
        init_platform()?;
        let (w, h, scale) = crate::inner_output(out.0, out.1, sanitize_scale(out.2));
        let at = place(w as f32, h as f32);
        let adapter = LayerWindowAdapter::new_software(at.w as u32, at.h as u32, scale, RepaintBufferType::ReusedBuffer);
        Self::finish_init(adapter, scale, settings, at, choice)
    }

    fn finish_init(adapter: Rc<LayerWindowAdapter>, scale: f32, settings: &Settings, rect: RectF, choice: &SoundChoice) -> Result<Self, String> {
        let component = with_prepared_adapter(adapter.clone(), SoundSheetWindow::new).map_err(|e| format!("SoundSheetWindow::new failed: {e}"))?;
        component.show().map_err(|e| format!("SoundSheetWindow::show failed: {e}"))?;
        adapter.sync_initial_geometry(rect.w as u32, rect.h as u32, scale);
        let actions = Rc::new(RefCell::new(Vec::new()));
        let push = {
            let q = actions.clone();
            move |a| q.borrow_mut().push(a)
        };
        component.on_act({
            let push = push.clone();
            move |what| {
                push(match what.as_str() {
                    "mute" => SoundAction::MuteMedia,
                    "notes" => SoundAction::MuteNotes,
                    "settings" => SoundAction::Settings,
                    _ => SoundAction::Close,
                })
            }
        });
        component.on_picked({
            let push = push.clone();
            move |i| push(SoundAction::Output(i.max(0) as usize))
        });
        component.on_media_changed({
            let push = push.clone();
            move |v| push(SoundAction::Media(v))
        });
        component.on_notes_changed(move |v, last| push(SoundAction::Notes(v, last)));
        let gone = Rc::new(Cell::new(false));
        component.on_gone({
            let gone = gone.clone();
            move || gone.set(true)
        });
        let layer = Self {
            component,
            adapter,
            actions,
            gone,
            said: RefCell::default(),
            held: Cell::new(false),
            low: rect.h < LOW,
            rect,
            at: Default::default(),
            sw_buf: Vec::new(),
            sw_rgba: Vec::new(),
        };
        layer.component.set_wide(layer.low);
        layer.apply_theme(crate::ShellTheme::from_settings(settings));
        layer.say(choice);
        Ok(layer)
    }

    /// `true`: something of it is new.
    pub fn say(&self, c: &SoundChoice) -> bool {
        if self.held.get() || self.said.borrow().as_ref() == Some(c) {
            return false;
        }
        crate::platform::update_timers_and_animations();
        let ui = &self.component;
        let old = self.said.replace(Some(c.clone()));
        ui.set_player(c.player.as_deref().unwrap_or_default().into());
        // `mutableIsExpanded`: folded while something plays.
        if old.as_ref().is_none_or(|o| o.player.is_some() != c.player.is_some()) {
            ui.set_expanded(c.player.is_none());
        }
        if old.as_ref().is_none_or(|o| o.outputs != c.outputs) {
            ui.set_outputs(ModelRc::new(VecModel::from(c.outputs.iter().map(SharedString::from).collect::<Vec<_>>())));
        }
        ui.set_output(c.output.map_or(-1, |i| i as i32));
        ui.set_media(if c.media_muted { 0.0 } else { c.media });
        ui.set_media_muted(c.media_muted);
        ui.set_notes(if c.notes_off { 0.0 } else { c.notes });
        ui.set_notes_off(c.notes_off);
        self.adapter.request_redraw_now();
        true
    }

    /// For pictures.
    pub fn show_part(&self, part: &str) {
        match part {
            "-outputs" => self.component.set_choosing(true),
            "-all" => self.component.set_expanded(true),
            _ => {}
        }
        self.adapter.request_redraw_now();
    }

    /// The screen or its scale changed. `true`: the layer has another size.
    pub fn resize_output(&mut self, w: u32, h: u32, scale: f32) -> bool {
        let (w, h, scale) = crate::inner_output(w, h, sanitize_scale(scale));
        self.rect = place(w as f32, h as f32);
        if self.low != (self.rect.h < LOW) {
            self.low = !self.low;
            self.component.set_wide(self.low);
        }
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

    pub fn take_actions(&self) -> Vec<SoundAction> {
        std::mem::take(&mut *self.actions.borrow_mut())
    }

    /// The layer on the screen, in its pixels.
    pub fn window_rect(&self) -> RectF {
        self.rect.times(crate::elements())
    }

    /// The glass of the sheet on the screen, where it is now; it goes on below the edge.
    pub fn glass_rect(&self) -> RectF {
        let c = &self.component;
        let r = &self.rect;
        RectF { x: r.x + c.get_card_x(), y: r.y + c.get_card_top(), w: c.get_card_w(), h: (r.h - c.get_card_top()).max(0.0) + 28.0 }.times(crate::elements())
    }

    /// Whether `(x, y)` of the screen is on the sheet.
    pub fn contains(&self, x: f32, y: f32) -> bool {
        let (x, y) = (x / crate::elements(), y / crate::elements());
        !self.is_leaving() && x >= self.rect.x && x < self.rect.x + self.rect.w && y - self.rect.y >= self.component.get_card_top()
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
        self.held.set(pressed);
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
        for _ in 0..ms / 10 {
            std::thread::sleep(std::time::Duration::from_millis(10));
            crate::platform::update_timers_and_animations();
        }
    }

    fn sheet(c: &SoundChoice) -> SoundSheetLayer {
        let mut settings = Settings::default();
        settings.desktop.tablet_mode = true;
        let s = SoundSheetLayer::new_software((411, 915, 1.0), &settings, c).unwrap();
        s.show();
        wait(600);
        // Without a frame the parts that come and go are made by the first event.
        press(&s, 205.0, s.top() + 4.0);
        s
    }

    fn press(s: &SoundSheetLayer, x: f32, y: f32) {
        assert!(s.contains(x, y), "{x} {y}");
        let r = s.window_rect();
        s.on_pointer_motion(x - r.x, y - r.y);
        s.on_pointer_button(0x110, true);
        s.on_pointer_button(0x110, false);
        wait(20);
    }

    impl SoundSheetLayer {
        fn top(&self) -> f32 {
            self.rect.y + self.component.get_card_top()
        }
    }

    fn quiet() -> SoundChoice {
        SoundChoice { outputs: vec!["Speakers".into(), "Headphones".into()], output: Some(0), media: 60.0, notes: 70.0, ..Default::default() }
    }

    #[test]
    fn the_output_and_the_volumes_are_changed() {
        let s = sheet(&quiet());
        press(&s, 100.0, s.top() + 24.0 + 28.0);
        wait(400);
        press(&s, 100.0, s.top() + 24.0 + 56.0 + 12.0 + 56.0 + 28.0);
        assert_eq!(s.take_actions(), [SoundAction::Output(1)]);
        wait(400);
        // The middle of the first slider.
        press(&s, 205.0, s.top() + 24.0 + 56.0 + 20.0 + 24.0 + 6.0 + 26.0);
        let a = s.take_actions();
        assert!(matches!(a[0], SoundAction::Media(v) if (45.0..55.0).contains(&v)), "{a:?}");
        press(&s, 205.0, s.top() + 24.0 + 56.0 + 20.0 + 88.0 + 4.0 + 24.0 + 6.0 + 26.0);
        let a = s.take_actions();
        assert!(matches!(a.last(), Some(SoundAction::Notes(v, true)) if (45.0..55.0).contains(v)), "{a:?}");
        press(&s, 340.0, 915.0 - 44.0);
        press(&s, 60.0, 915.0 - 44.0);
        assert_eq!(s.take_actions(), [SoundAction::Close, SoundAction::Settings]);
        assert!(!s.contains(205.0, s.top() - 10.0));
        s.leave();
        wait(300);
        assert!(s.is_gone());
    }

    #[test]
    fn while_something_plays_the_rest_waits_behind_the_arrow() {
        let all = sheet(&quiet()).top();
        let s = sheet(&SoundChoice { player: Some("Music".into()), ..quiet() });
        assert!(s.top() > all + 60.0, "{} {all}", s.top());
        press(&s, 411.0 - 24.0 - 20.0, s.top() + 24.0 + 56.0 + 20.0 + 24.0 + 6.0 + 20.0);
        wait(600);
        assert!((s.top() - all).abs() < 1.0, "{} {all}", s.top());
    }
}
