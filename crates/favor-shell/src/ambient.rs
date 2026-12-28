//! The always-on screen as a layer: the clock and news of `AmbientScene` on black, drawn again
//! only when something on it changes.

use std::collections::HashMap;
use std::path::Path;
use std::rc::Rc;

use slint::platform::software_renderer::{PremultipliedRgbaColor, RepaintBufferType};
use slint::{ComponentHandle, Image, ModelRc, VecModel};
use smithay::backend::egl::{EGLContext, EGLDisplay};

use crate::gl_layer::GlLayer;
use crate::notify::NotifyNote;
use crate::platform::{init_platform, with_prepared_adapter, LayerWindowAdapter};
use crate::topbar::SoftwareFrame;
use crate::ui::{AmbientNote, AmbientWindow, Theme};

/// Programs with news that fit in one row.
pub const MAX_PROGRAMS: usize = 6;

/// Everything on the screen.
#[derive(Debug, Clone, PartialEq, Default)]
pub struct AmbientView {
    pub face: i32,
    pub hh: String,
    pub mm: String,
    pub suffix: String,
    /// After midnight.
    pub minutes: i32,
    pub tinted: bool,
    pub date: String,
    /// As `AmbientScene.weather`; -1 = none.
    pub weather: i32,
    pub temperature: String,
    pub battery: i32,
    pub charging: bool,
    /// The newest note of every program and how many it has.
    pub programs: Vec<(NotifyNote, i32)>,
    pub title: String,
    pub body: String,
    /// Changes when something new comes: a light runs around the edge.
    pub flash: i32,
}

impl AmbientView {
    /// Where the picture stands this minute, as a share of its room (-1 … 1): it wanders over a
    /// small area, so that no pixel is lit for hours.
    pub fn drift(&self) -> (f32, f32) {
        let t = self.minutes as f32;
        ((t * 0.37).sin(), (t * 0.23).cos())
    }

    /// The time in parts: hours, minutes, AM/PM.
    pub fn set_time(&mut self, text: &str, minutes: u32) {
        let (time, suffix) = text.split_once(' ').unwrap_or((text, ""));
        let (hh, mm) = time.split_once(':').unwrap_or((time, ""));
        (self.hh, self.mm, self.suffix) = (hh.into(), mm.into(), suffix.into());
        self.minutes = minutes as i32;
    }
}

pub struct AmbientLayer {
    component: AmbientWindow,
    adapter: Rc<LayerWindowAdapter>,
    view: Option<AmbientView>,
    output: (u32, u32),
    sw_buf: Vec<PremultipliedRgbaColor>,
    sw_rgba: Vec<u8>,
}

impl AmbientLayer {
    pub fn new_gl(display: &EGLDisplay, share: &EGLContext, w: u32, h: u32, scale: f32) -> Result<Self, String> {
        init_platform()?;
        let px = |v: u32| ((v.max(1) as f32) * scale).round().max(1.0) as u32;
        let gl = GlLayer::new(display, share, px(w), px(h))?;
        Self::finish(LayerWindowAdapter::new_gl(gl, scale)?, w, h, scale)
    }

    pub fn new_software(w: u32, h: u32, scale: f32) -> Result<Self, String> {
        init_platform()?;
        Self::finish(LayerWindowAdapter::new_software(w.max(1), h.max(1), scale, RepaintBufferType::ReusedBuffer), w, h, scale)
    }

    fn finish(adapter: Rc<LayerWindowAdapter>, w: u32, h: u32, scale: f32) -> Result<Self, String> {
        let component = with_prepared_adapter(adapter.clone(), AmbientWindow::new).map_err(|e| format!("AmbientWindow::new failed: {e}"))?;
        component.show().map_err(|e| format!("AmbientWindow::show failed: {e}"))?;
        adapter.sync_initial_geometry(w.max(1), h.max(1), scale);
        Ok(Self { component, adapter, view: None, output: (w, h), sw_buf: Vec::new(), sw_rgba: Vec::new() })
    }

    pub fn resize(&mut self, w: u32, h: u32, scale: f32) -> bool {
        let changed = self.adapter.set_logical_size_and_scale(w.max(1), h.max(1), scale);
        if changed || self.output != (w, h) {
            self.output = (w, h);
            self.place();
        }
        changed
    }

    pub fn physical_size(&self) -> (u32, u32) {
        self.adapter.physical_size()
    }

    pub fn apply_theme(&mut self, theme: crate::ShellTheme) -> bool {
        crate::apply_theme_to_global(&self.component.global::<Theme>(), theme)
    }

    fn place(&self) {
        if let Some(v) = &self.view {
            let (dx, dy) = v.drift();
            let short = self.output.0.min(self.output.1) as f32;
            self.component.set_drift_x(dx * short * 0.03);
            self.component.set_drift_y(dy * short * 0.07);
        }
    }

    /// Shows `view`.
    pub fn apply(&mut self, view: &AmbientView, favor_root: &Path) {
        if self.view.as_ref() == Some(view) {
            return;
        }
        let c = &self.component;
        c.set_face(view.face);
        c.set_hh(view.hh.as_str().into());
        c.set_mm(view.mm.as_str().into());
        c.set_suffix(view.suffix.as_str().into());
        c.set_minutes(view.minutes);
        c.set_tinted(view.tinted);
        c.set_date(view.date.as_str().into());
        c.set_weather(view.weather);
        c.set_temperature(view.temperature.as_str().into());
        c.set_battery(view.battery);
        c.set_charging(view.charging);
        c.set_note_title(view.title.as_str().into());
        c.set_note_body(view.body.as_str().into());
        if self.view.as_ref().map(|v| &v.programs) != Some(&view.programs) {
            let dirs = if view.programs.is_empty() { Vec::new() } else { crate::apps::data_dirs(&favor_root.join("flatpak")) };
            let mut cache = HashMap::new();
            let icons = c.global::<crate::ui::Icons>();
            let rows: Vec<AmbientNote> = view
                .programs
                .iter()
                .map(|(n, count)| {
                    // Its own picture (a face) stays off a screen anyone can see.
                    let plain = NotifyNote { image: String::new(), ..n.clone() };
                    let icon: Image = crate::control::build_slint_notice(&plain, &dirs, &mut cache, &icons, true).icon;
                    let letter = n.app.trim().chars().next().map(|l| l.to_uppercase().collect::<String>()).unwrap_or_default();
                    AmbientNote { icon, letter: letter.into(), count: *count }
                })
                .collect();
            c.set_notes(ModelRc::new(VecModel::from(rows)));
        }
        c.set_flash(view.flash);
        c.set_glides(self.view.is_some());
        self.view = Some(view.clone());
        self.place();
        self.adapter.request_redraw_now();
    }

    pub fn view(&self) -> Option<&AmbientView> {
        self.view.as_ref()
    }

    /// The middle of the clock from above and the height of its digits.
    pub fn clock_place(&self) -> (f32, f32) {
        (self.component.get_clock_y(), self.component.get_clock_size())
    }

    pub fn needs_frame(&self) -> bool {
        self.adapter.needs_redraw() || self.adapter.has_active_animations()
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
        let (w, h) = self.adapter.physical_size();
        let count = (w as usize).saturating_mul(h as usize);
        if self.sw_buf.len() != count {
            self.sw_buf = vec![PremultipliedRgbaColor::default(); count];
        }
        let damage = self.adapter.render_software_if_needed(&mut self.sw_buf, w as usize)?;
        self.sw_rgba.clear();
        self.sw_rgba.extend(self.sw_buf.iter().flat_map(|p| [p.red, p.green, p.blue, p.alpha]));
        Some(SoftwareFrame { width: w, height: h, rgba: &self.sw_rgba, damage })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn time_in_parts() {
        let mut v = AmbientView::default();
        v.set_time("9:05 PM", 21 * 60 + 5);
        assert_eq!((v.hh.as_str(), v.mm.as_str(), v.suffix.as_str(), v.minutes), ("9", "05", "PM", 1265));
        v.set_time("21:05", 1265);
        assert_eq!((v.hh.as_str(), v.mm.as_str(), v.suffix.as_str()), ("21", "05", ""));
    }

    #[test]
    fn the_picture_wanders() {
        let at = |m: i32| AmbientView { minutes: m, ..Default::default() }.drift();
        let spots: std::collections::HashSet<(i32, i32)> = (0..240).map(at).map(|(x, y)| ((x * 5.0) as i32, (y * 5.0) as i32)).collect();
        assert!(spots.len() > 60, "{}", spots.len());
        assert!((0..1440).map(at).all(|(x, y)| x.abs() <= 1.0 && y.abs() <= 1.0));
    }
}
