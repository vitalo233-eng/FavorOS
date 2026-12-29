//! Screen recording in touch mode (`RecordPanelWindow`): the bar at the top edge with its choices,
//! after `SmallScreenCaptureRecordContent` of Android 17 (Copyright The Android Open Source
//! Project, Apache License 2.0).

use std::cell::{Cell, RefCell};
use std::path::PathBuf;
use std::rc::Rc;

use favor_config::Settings;
use slint::platform::software_renderer::{PremultipliedRgbaColor, RepaintBufferType};
use slint::platform::WindowEvent;
use slint::{ComponentHandle, LogicalPosition, ModelRc, VecModel};
use smithay::backend::egl::{EGLContext, EGLDisplay};

use crate::desktop::RectF;
use crate::gl_layer::GlLayer;
use crate::platform::{evdev_button_to_slint, init_platform, with_prepared_adapter, LayerWindowAdapter};
use crate::topbar::SoftwareFrame;
use crate::ui::{Icons, RecordApp as AppRow, RecordPage, RecordPanelWindow, Theme};

/// Room for the shadow, on every side.
const AROUND: f32 = 32.0;
/// Below the top bar of the system.
const TOP: f32 = 42.0;
/// `HEIGHT_DP_MEDIUM_LOWER_BOUND`: on a lower screen the choices stand in two columns.
const LOW: f32 = 480.0;

/// What the panel shows.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct RecordChoice {
    pub recording: bool,
    /// Only one program, by its window.
    pub app: Option<u64>,
    pub device_audio: bool,
    pub microphone: bool,
    pub touches: bool,
    /// There is a camera, and the face of the person is shown over the recording.
    pub has_camera: bool,
    pub selfie: bool,
    /// Windows that can be chosen, the last used first.
    pub apps: Vec<RecordApp>,
}

#[derive(Debug, Clone, Default, PartialEq)]
pub struct RecordApp {
    pub id: u64,
    pub app: String,
    pub name: String,
    pub icon: Option<PathBuf>,
}

fn place(out_w: f32, out_h: f32) -> RectF {
    let w = (out_w - 32.0).min(if out_h < LOW { 550.0 } else { 352.0 }) + 2.0 * AROUND;
    RectF::new(((out_w - w) / 2.0).floor(), 0.0, w, out_h.min(660.0))
}

pub struct RecordPanelLayer {
    component: RecordPanelWindow,
    adapter: Rc<LayerWindowAdapter>,
    actions: Rc<RefCell<Vec<String>>>,
    picked: Rc<Cell<Option<u64>>>,
    gone: Rc<Cell<bool>>,
    rect: RectF,
    at: Cell<LogicalPosition>,
    sw_buf: Vec<PremultipliedRgbaColor>,
    sw_rgba: Vec<u8>,
}

impl RecordPanelLayer {
    pub fn new_gl(display: &EGLDisplay, share: &EGLContext, out: (u32, u32, f32), settings: &Settings, choice: &RecordChoice) -> Result<Self, String> {
        init_platform()?;
        let (w, h, scale) = crate::inner_output(out.0, out.1, sanitize_scale(out.2));
        let at = place(w as f32, h as f32);
        let px = |v: f32| (v * scale).round().max(1.0) as u32;
        let gl = GlLayer::new(display, share, px(at.w), px(at.h))?;
        Self::finish_init(LayerWindowAdapter::new_gl(gl, scale)?, scale, settings, at, choice)
    }

    pub fn new_software(out: (u32, u32, f32), settings: &Settings, choice: &RecordChoice) -> Result<Self, String> {
        init_platform()?;
        let (w, h, scale) = crate::inner_output(out.0, out.1, sanitize_scale(out.2));
        let at = place(w as f32, h as f32);
        let adapter = LayerWindowAdapter::new_software(at.w as u32, at.h as u32, scale, RepaintBufferType::ReusedBuffer);
        Self::finish_init(adapter, scale, settings, at, choice)
    }

    fn finish_init(adapter: Rc<LayerWindowAdapter>, scale: f32, settings: &Settings, rect: RectF, choice: &RecordChoice) -> Result<Self, String> {
        let component = with_prepared_adapter(adapter.clone(), RecordPanelWindow::new).map_err(|e| format!("RecordPanelWindow::new failed: {e}"))?;
        component.show().map_err(|e| format!("RecordPanelWindow::show failed: {e}"))?;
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
        let picked = Rc::new(Cell::new(None));
        component.on_picked({
            let picked = picked.clone();
            move |id| picked.set(Some(id as u64))
        });
        component.set_page(if choice.recording { RecordPage::None } else { RecordPage::Settings });
        let layer = Self { component, adapter, actions, picked, gone, rect, at: Default::default(), sw_buf: Vec::new(), sw_rgba: Vec::new() };
        layer.apply_theme(crate::ShellTheme::from_settings(settings));
        layer.place_inside();
        layer.say(choice);
        Ok(layer)
    }

    fn place_inside(&self) {
        self.component.set_top(TOP);
        self.component.set_lowest(self.rect.h - 16.0);
        self.component.set_wide(self.rect.w > 352.0 + 2.0 * AROUND);
    }

    pub fn selfie_hint(&self) -> String {
        self.component.get_tr_selfie_hint().into()
    }

    pub fn say(&self, c: &RecordChoice) {
        crate::platform::update_timers_and_animations();
        let ui = &self.component;
        ui.set_recording(c.recording);
        ui.set_single(c.app.is_some());
        ui.set_device_audio(c.device_audio);
        ui.set_microphone(c.microphone);
        ui.set_touches(c.touches);
        ui.set_has_camera(c.has_camera);
        ui.set_selfie(c.selfie);
        ui.set_app_name(c.app.and_then(|id| c.apps.iter().find(|a| a.id == id)).map(|a| a.name.as_str()).unwrap_or_default().into());
        let icons = ui.global::<Icons>();
        let apps: Vec<AppRow> = c
            .apps
            .iter()
            .map(|a| {
                let icon = a.icon.as_ref().and_then(|p| slint::Image::load_from_path(p).ok()).unwrap_or_default();
                let (glyph, color_a, color_b) = crate::screenshot::window_fallback_style(&a.app, &icons);
                AppRow { id: a.id as i32, name: a.name.as_str().into(), glyph, icon, color_a, color_b }
            })
            .collect();
        ui.set_apps(ModelRc::new(VecModel::from(apps)));
        self.adapter.request_redraw_now();
    }

    pub fn to_settings(&self) {
        crate::platform::update_timers_and_animations();
        self.component.set_page(RecordPage::Settings);
        self.adapter.request_redraw_now();
    }

    /// For pictures.
    pub fn show_part(&self, part: &str) {
        match part {
            "-apps" => self.component.set_page(RecordPage::Apps),
            "-choice" => self.component.set_choosing(true),
            _ => {}
        }
        self.adapter.request_redraw_now();
    }

    pub fn take_picked(&self) -> Option<u64> {
        self.picked.take()
    }

    /// The screen or its scale changed. `true`: the layer has another size.
    pub fn resize_output(&mut self, w: u32, h: u32, scale: f32) -> bool {
        let (w, h, scale) = crate::inner_output(w, h, sanitize_scale(scale));
        self.rect = place(w as f32, h as f32);
        self.place_inside();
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

    /// Whether `(x, y)` of the screen is on the bar or on the choices.
    pub fn contains(&self, x: f32, y: f32) -> bool {
        let (r, ui) = (self.rect, &self.component);
        let (x, y) = (x / crate::elements() - r.x, y / crate::elements() - r.y);
        let bar = RectF::new(ui.get_bar_x(), TOP, ui.get_bar_w(), 64.0).contains(x, y);
        let card = x >= AROUND && x < r.w - AROUND && y >= TOP + 68.0 && y < ui.get_card_bottom();
        !self.is_leaving() && (bar || card)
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
        for _ in 0..ms / 10 {
            std::thread::sleep(std::time::Duration::from_millis(10));
            crate::platform::update_timers_and_animations();
        }
    }

    fn panel(out: (u32, u32), c: &RecordChoice) -> RecordPanelLayer {
        let mut settings = Settings::default();
        settings.desktop.tablet_mode = true;
        let p = RecordPanelLayer::new_software((out.0, out.1, 1.0), &settings, c).unwrap();
        p.show();
        wait(500);
        // Without a frame the parts that come and go are made by the first event.
        p.on_pointer_motion(1.0, 1.0);
        p.on_pointer_button(0x110, true);
        p.on_pointer_button(0x110, false);
        wait(20);
        p
    }

    fn tap(p: &RecordPanelLayer, x: f32, y: f32) {
        let r = p.window_rect();
        assert!(p.contains(x, y), "{x} {y}");
        p.on_pointer_motion(x - r.x, y - r.y);
        p.on_pointer_button(0x110, true);
        p.on_pointer_button(0x110, false);
        wait(20);
    }

    /// A place on the bar, from its left end or from the right one.
    fn on_bar(p: &RecordPanelLayer, x: f32) -> f32 {
        p.window_rect().x + p.component.get_bar_x() + if x < 0.0 { p.component.get_bar_w() + x } else { x }
    }

    #[test]
    fn what_is_recorded_is_chosen_and_begins() {
        let apps = [(7, "favor-files", "Files"), (9, "favor-term", "Terminal")].map(|(id, app, name)| RecordApp { id, app: app.into(), name: name.into(), icon: None }).to_vec();
        let mut c = RecordChoice { apps, ..Default::default() };
        let p = panel((411, 915), &c);
        // The switches: sound of the device, the microphone, touches.
        for i in 0..3 {
            tap(&p, 200.0, TOP + 68.0 + 12.0 + 80.0 + 64.0 * i as f32 + 32.0);
        }
        assert_eq!(p.take_actions(), ["device", "microphone", "touches"]);
        // With a camera there is one more before the touches.
        p.say(&RecordChoice { has_camera: true, ..c.clone() });
        wait(300);
        for i in 2..4 {
            tap(&p, 200.0, TOP + 68.0 + 12.0 + 80.0 + 64.0 * i as f32 + 32.0);
        }
        assert_eq!(p.take_actions(), ["selfie", "touches"]);
        p.say(&c);
        wait(300);
        // The field opens, its second line is one program.
        tap(&p, 200.0, TOP + 68.0 + 52.0);
        wait(200);
        tap(&p, 200.0, TOP + 68.0 + 23.0 + 57.0 + 28.0);
        assert_eq!(p.take_actions(), ["app"]);
        c.app = Some(7);
        p.say(&c);
        wait(300);
        // Its row leads to the list of programs.
        tap(&p, 200.0, TOP + 68.0 + 12.0 + 80.0 + 32.0);
        wait(300);
        tap(&p, 200.0, TOP + 68.0 + 64.0 + 64.0 + 32.0);
        assert_eq!(p.take_picked(), Some(9));
        // Beside the bar there is nothing of it.
        assert!(!p.contains(20.0, TOP + 30.0) && !p.contains(200.0, 10.0));
        tap(&p, on_bar(&p, -40.0), TOP + 32.0);
        tap(&p, on_bar(&p, 36.0), TOP + 32.0);
        assert_eq!(p.take_actions(), ["go", "close"]);
        p.leave();
        wait(300);
        assert!(p.is_gone() && !p.contains(240.0, TOP + 32.0));
    }

    #[test]
    fn while_it_records_the_sound_stays_as_it_is() {
        let p = panel((411, 915), &RecordChoice { recording: true, ..Default::default() });
        // Only the bar is there until the settings are asked for.
        assert!(!p.contains(200.0, TOP + 120.0));
        tap(&p, on_bar(&p, 84.0), TOP + 32.0);
        wait(300);
        tap(&p, 200.0, TOP + 68.0 + 12.0 + 32.0);
        tap(&p, 200.0, TOP + 68.0 + 12.0 + 128.0 + 32.0);
        assert_eq!(p.take_actions(), ["locked", "touches"]);
    }

    #[test]
    fn on_a_low_screen_it_stands_in_two_columns() {
        let r = place(915.0, 411.0);
        assert!(r.w == 550.0 + 2.0 * AROUND && r.h == 411.0);
        let r = place(360.0, 700.0);
        assert!(r.x + AROUND == 16.0 && r.w - 2.0 * AROUND == 328.0);
    }
}
