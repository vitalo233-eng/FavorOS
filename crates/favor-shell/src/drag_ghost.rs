//! Files dragged out of a window (`DragGhostWindow`): a small fanned stack of their icons, a
//! count and a name, drawn by the compositor at the pointer for the whole drag. It pops up when
//! the drag leaves the window it started in and shrinks away when the files are let go.

use std::path::PathBuf;
use std::rc::Rc;
use std::time::Duration;

use slint::platform::software_renderer::{PremultipliedRgbaColor, RepaintBufferType};
use slint::{ComponentHandle, ModelRc, SharedString, VecModel};
use smithay::backend::egl::{EGLContext, EGLDisplay};
use favor_config::Settings;

use crate::gl_layer::GlLayer;
use crate::platform::{init_platform, with_prepared_adapter, LayerWindowAdapter};
use crate::topbar::SoftwareFrame;
use crate::ui::{DragGhostItem, DragGhostWindow, Theme};

/// Logical size of the layer (room for the fan, the badge, the name and their shadows).
pub const GHOST_W: u32 = 240;
pub const GHOST_H: u32 = 180;
/// Where the pointer is in the layer: the stack hangs just below and right of it.
pub const GHOST_HOTSPOT: (f32, f32) = (14.0, 8.0);
/// The same for a program's icon: it is held by its lower half, a finger does not hide it.
pub const APP_HOTSPOT: (f32, f32) = (74.0, 84.0);
/// How long the ghost takes to shrink away after the files were let go.
pub const GHOST_LEAVE: Duration = Duration::from_millis(200);

/// Picture of a program for [`DragGhostLayer::show_app`].
pub type AppPicture = slint::Image;

pub struct DragGhostLayer {
    component: DragGhostWindow,
    adapter: Rc<LayerWindowAdapter>,
    visible: bool,
    sw_buf: Vec<PremultipliedRgbaColor>,
    sw_rgba: Vec<u8>,
}

impl DragGhostLayer {
    pub fn new_gl(display: &EGLDisplay, share: &EGLContext, scale: f32, settings: &Settings) -> Result<Self, String> {
        init_platform()?;
        let scale = sanitize_scale(scale);
        let pw = ((GHOST_W as f32) * scale).round().max(1.0) as u32;
        let ph = ((GHOST_H as f32) * scale).round().max(1.0) as u32;
        let gl = GlLayer::new(display, share, pw, ph)?;
        let adapter = LayerWindowAdapter::new_gl(gl, scale)?;
        Self::finish_init(adapter, scale, settings)
    }

    pub fn new_software(scale: f32, settings: &Settings) -> Result<Self, String> {
        init_platform()?;
        let scale = sanitize_scale(scale);
        let adapter = LayerWindowAdapter::new_software(GHOST_W, GHOST_H, scale, RepaintBufferType::ReusedBuffer);
        Self::finish_init(adapter, scale, settings)
    }

    fn finish_init(adapter: Rc<LayerWindowAdapter>, scale: f32, settings: &Settings) -> Result<Self, String> {
        let component = with_prepared_adapter(adapter.clone(), DragGhostWindow::new)
            .map_err(|e| format!("DragGhostWindow::new failed: {e}"))?;
        component.show().map_err(|e| format!("DragGhostWindow::show failed: {e}"))?;
        adapter.sync_initial_geometry(GHOST_W, GHOST_H, scale);
        let layer = Self { component, adapter, visible: false, sw_buf: Vec::new(), sw_rgba: Vec::new() };
        layer.apply_settings(settings);
        Ok(layer)
    }

    pub fn apply_settings(&self, settings: &Settings) {
        let _ = crate::apply_theme_to_global(
            &self.component.global::<Theme>(),
            crate::ShellTheme::from_settings(settings),
        );
        if self.visible {
            self.adapter.request_redraw_now();
        }
    }

    pub fn apply_theme(&mut self, theme: crate::ShellTheme) -> bool {
        let changed = crate::apply_theme_to_global(&self.component.global::<Theme>(), theme);
        if changed && self.visible {
            self.adapter.request_redraw_now();
        }
        changed
    }

    pub fn resize(&mut self, scale: f32) -> bool {
        self.adapter.set_logical_size_and_scale(GHOST_W, GHOST_H, sanitize_scale(scale))
    }

    /// Shows the ghost of `paths` (the first three make the fan).
    pub fn show(&mut self, paths: &[PathBuf]) {
        let items: Vec<DragGhostItem> = paths
            .iter()
            .take(3)
            .map(|p| DragGhostItem { kind: kind_key(p).into() })
            .collect();
        let label = match paths {
            [one] => one
                .file_name()
                .map(|n| n.to_string_lossy().into_owned())
                .unwrap_or_default(),
            _ => String::new(),
        };
        self.component.set_items(ModelRc::new(VecModel::from(items)));
        self.component.set_app(false);
        self.component.set_count(paths.len() as i32);
        self.component.set_label(SharedString::from(label));
        self.appear();
    }

    /// Shows the icon of a program carried out of the dock.
    pub fn show_app(&mut self, icon: slint::Image) {
        self.component.set_items(ModelRc::default());
        self.component.set_count(0);
        self.component.set_label(SharedString::default());
        self.component.set_app_icon(icon);
        self.component.set_app(true);
        self.component.set_alone(false);
        self.appear();
    }

    /// Only the icon, over the left square of the layer: the compositor moves and scales it.
    pub fn show_icon(&mut self, icon: slint::Image) {
        self.component.set_items(ModelRc::default());
        self.component.set_count(0);
        self.component.set_label(SharedString::default());
        self.component.set_app_icon(icon);
        self.component.set_app(true);
        self.component.set_alone(true);
        self.visible = true;
        self.adapter.request_redraw_now();
    }

    /// Where the pointer is in the layer.
    pub fn hotspot(&self) -> (f32, f32) {
        if self.component.get_app() { APP_HOTSPOT } else { GHOST_HOTSPOT }
    }

    fn appear(&mut self) {
        // Start from nothing so it pops up.
        self.component.set_shown(false);
        crate::platform::update_timers_and_animations();
        self.component.set_shown(true);
        self.visible = true;
        self.adapter.request_redraw_now();
    }

    /// Starts shrinking away; [`Self::finish_hide`] takes the layer down after [`GHOST_LEAVE`].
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
    fn ghost_shows_files_and_renders() {
        let mut settings = Settings::default();
        settings.appearance.animations = false;
        let mut g = DragGhostLayer::new_software(1.0, &settings).expect("create ghost");
        assert!(!g.is_visible());
        g.show(&[PathBuf::from("/tmp/a.pdf"), PathBuf::from("/tmp/b.png"), PathBuf::from("/tmp/c")]);
        crate::platform::update_timers_and_animations();
        let frame = g.render_software_if_needed().expect("frame");
        assert_eq!((frame.width, frame.height), (GHOST_W, GHOST_H));
        assert!(frame.rgba.chunks(4).any(|p| p[3] > 200), "something drawn");
        g.begin_hide();
        g.finish_hide();
        assert!(!g.is_visible());
        assert_eq!(kind_key(std::path::Path::new("/x/y.pdf")), "pdf");
    }
}
