//! Alt+Tab window switcher (`WindowSwitcherWindow`) embedded Slint layer:
//! shows windows from all workspaces in most-recently-used order with compositor-rendered
//! window thumbnails, keyboard stepping, and direct card click (`picked`).

use std::cell::{Cell, RefCell};
use std::path::PathBuf;
use std::rc::Rc;
use std::time::SystemTime;

use slint::platform::software_renderer::{PremultipliedRgbaColor, RepaintBufferType};
use slint::platform::WindowEvent;
use slint::{ComponentHandle, Image, LogicalPosition, ModelRc, SharedString, VecModel};
use smithay::backend::egl::{EGLContext, EGLDisplay};
use favor_config::Settings;

use crate::desktop::RectF;
use crate::gl_layer::GlLayer;
use crate::overview::{app_tile_style, RgbaThumb};
use crate::platform::{
    evdev_button_to_slint, init_platform, with_prepared_adapter, LayerWindowAdapter,
};
use crate::topbar::SoftwareFrame;
use crate::ui::{AppIcons, Icons, SwitcherItem, Theme, WindowSwitcherWindow};

const CARD_W: f32 = 200.0;
const CARD_GAP: f32 = 14.0;
const ROW_PAD_X: f32 = 40.0;
const SWITCHER_H: f32 = 236.0;
const SHADOW_PAD_X: f32 = 48.0;
const SHADOW_PAD_TOP: f32 = 36.0;
const SHADOW_PAD_BOTTOM: f32 = 60.0;
const MAX_SWITCHER_W: f32 = 1400.0;

/// Snapshot of one window entry for the Alt+Tab switcher (MRU order, across all workspaces).
#[derive(Debug, Clone)]
pub struct SwitcherWindowInput {
    pub window_id: u64,
    pub app_id: String,
    pub title: String,
    pub workspace: u32,
    pub thumb: Option<RgbaThumb>,
}

/// Embedded Slint `WindowSwitcherWindow` supporting GPU (FemtoVG) and software rendering.
pub struct WindowSwitcherLayer {
    component: WindowSwitcherWindow,
    adapter: Rc<LayerWindowAdapter>,
    picked_slice_idx: Rc<RefCell<Option<usize>>>,
    output_size: (u32, u32),
    scale: f32,
    language: String,
    data_dirs: Vec<PathBuf>,
    catalog: Vec<crate::apps::App>,
    catalog_stamp: Vec<Option<SystemTime>>,
    icon_overrides: favor_config::Icons,
    open: bool,
    items: Vec<SwitcherWindowInput>,
    thumbs: Vec<Image>,
    current: usize,
    slice_offset: usize,
    slice_len: usize,
    window_rect: RectF,
    card_rect: RectF,
    last_pointer: Cell<LogicalPosition>,
    pointer_inside: Cell<bool>,
    sw_buf: Vec<PremultipliedRgbaColor>,
    sw_rgba: Vec<u8>,
}

impl WindowSwitcherLayer {
    /// Creates a GPU-accelerated `WindowSwitcherWindow` layer sharing the compositor's EGL context.
    pub fn new_gl(
        display: &EGLDisplay,
        share: &EGLContext,
        output_w: u32,
        output_h: u32,
        scale: f32,
        settings: &Settings,
    ) -> Result<Self, String> {
        init_platform()?;
        let scale = sanitize_scale(scale);
        let init_w = 340u32;
        let init_h = (SWITCHER_H + SHADOW_PAD_TOP + SHADOW_PAD_BOTTOM) as u32;
        let phys_w = ((init_w as f32) * scale).round().max(1.0) as u32;
        let phys_h = ((init_h as f32) * scale).round().max(1.0) as u32;
        let gl = GlLayer::new(display, share, phys_w, phys_h)?;
        let adapter = LayerWindowAdapter::new_gl(gl, scale)?;
        Self::finish_init(
            adapter,
            (output_w.max(1), output_h.max(1)),
            init_w,
            init_h,
            scale,
            settings,
        )
    }

    /// Creates a software-rendered `WindowSwitcherWindow` layer (Pixman fallback and tests).
    pub fn new_software(
        output_w: u32,
        output_h: u32,
        scale: f32,
        settings: &Settings,
    ) -> Result<Self, String> {
        init_platform()?;
        let scale = sanitize_scale(scale);
        let init_w = 340u32;
        let init_h = (SWITCHER_H + SHADOW_PAD_TOP + SHADOW_PAD_BOTTOM) as u32;
        let adapter = LayerWindowAdapter::new_software(
            init_w,
            init_h,
            scale,
            RepaintBufferType::ReusedBuffer,
        );
        Self::finish_init(
            adapter,
            (output_w.max(1), output_h.max(1)),
            init_w,
            init_h,
            scale,
            settings,
        )
    }

    fn finish_init(
        adapter: Rc<LayerWindowAdapter>,
        output_size: (u32, u32),
        init_w: u32,
        init_h: u32,
        scale: f32,
        settings: &Settings,
    ) -> Result<Self, String> {
        let component = with_prepared_adapter(adapter.clone(), WindowSwitcherWindow::new)
            .map_err(|e| format!("WindowSwitcherWindow::new failed: {e}"))?;

        let picked_slice_idx = Rc::new(RefCell::new(None));
        {
            let slot = picked_slice_idx.clone();
            component.on_picked(move |idx| {
                if idx >= 0 {
                    *slot.borrow_mut() = Some(idx as usize);
                }
            });
        }

        component
            .show()
            .map_err(|e| format!("WindowSwitcherWindow::show failed: {e}"))?;
        adapter.sync_initial_geometry(init_w, init_h, scale);

        let data_dirs = crate::apps::data_dirs(&favor_config::favor_root().join("flatpak"));
        let catalog = crate::apps::scan(&data_dirs, &settings.locale.language);
        let catalog_stamp = dirs_apps_stamp(&data_dirs);

        let mut layer = Self {
            component,
            adapter,
            picked_slice_idx,
            output_size,
            scale,
            language: settings.locale.language.clone(),
            data_dirs,
            catalog,
            catalog_stamp,
            icon_overrides: settings.icons.clone(),
            open: false,
            items: Vec::new(),
            thumbs: Vec::new(),
            current: 0,
            slice_offset: 0,
            slice_len: 0,
            window_rect: RectF::new(0.0, 0.0, init_w as f32, init_h as f32),
            card_rect: RectF::new(SHADOW_PAD_X, SHADOW_PAD_TOP, 240.0, SWITCHER_H),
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

    pub fn current(&self) -> usize {
        self.current
    }

    pub fn item_count(&self) -> usize {
        self.items.len()
    }

    pub fn items(&self) -> &[SwitcherWindowInput] {
        &self.items
    }

    pub fn selected_window_id(&self) -> Option<u64> {
        self.items.get(self.current).map(|it| it.window_id)
    }

    /// Outer padded Slint window rectangle in output-local logical coordinates.
    pub fn window_rect(&self) -> RectF {
        self.window_rect.times(crate::elements())
    }

    /// Visible rounded switcher card rectangle in output-local logical coordinates.
    pub fn card_rect(&self) -> RectF {
        self.card_rect.times(crate::elements())
    }

    pub fn physical_size(&self) -> (u32, u32) {
        self.adapter.physical_size()
    }

    pub fn resize_output(&mut self, output_w: u32, output_h: u32, scale: f32) -> bool {
        let (output_w, output_h, scale) = crate::inner_output(output_w, output_h, scale);
        let output_w = output_w.max(1);
        let output_h = output_h.max(1);
        let scale = sanitize_scale(scale);
        let changed = self.output_size != (output_w, output_h) || (self.scale - scale).abs() > 1e-4;
        self.output_size = (output_w, output_h);
        self.scale = scale;
        if changed && self.open {
            self.recompute_slice_and_push();
        }
        changed
    }

    /// Applies dark mode, accent colour, and animation settings through the shared helper.
    pub fn apply_theme(&mut self, theme: crate::ShellTheme) -> bool {
        let changed = crate::apply_theme_to_global(&self.component.global::<Theme>(), theme.scaled_whole());
        if changed && self.open {
            self.adapter.request_redraw_now();
        }
        changed
    }

    /// Current `Theme.accent` colour applied to this layer as `[r, g, b]`.
    pub fn theme_accent_rgb(&self) -> [u8; 3] {
        crate::theme_accent_rgb(&self.component.global::<Theme>())
    }

    pub fn apply_settings(&mut self, settings: &Settings) {
        if self.language != settings.locale.language {
            self.language = settings.locale.language.clone();
            self.catalog = crate::apps::scan(&self.data_dirs, &self.language);
            self.catalog_stamp = dirs_apps_stamp(&self.data_dirs);
        }
        if self.icon_overrides != settings.icons {
            self.icon_overrides = settings.icons.clone();
            crate::dock::clear_real_icons_cache();
        }
        let _ = crate::apply_theme_to_global(
            &self.component.global::<Theme>(),
            crate::ShellTheme::from_settings(settings).scaled_whole(),
        );
        if self.open {
            self.recompute_slice_and_push();
        }
        self.adapter.request_redraw_now();
    }

    /// Opens the Alt+Tab switcher with `items` in MRU order and steps once forward or backward.
    pub fn open(&mut self, items: Vec<SwitcherWindowInput>, backward: bool) -> bool {
        if items.is_empty() {
            self.close();
            return false;
        }
        self.thumbs = items
            .iter()
            .map(|it| it.thumb.as_ref().map(RgbaThumb::to_slint_image).unwrap_or_default())
            .collect();
        self.items = items;
        self.current = if self.items.len() <= 1 {
            0
        } else if backward {
            self.items.len() - 1
        } else {
            1
        };
        self.open = true;
        *self.picked_slice_idx.borrow_mut() = None;
        self.recompute_slice_and_push();
        true
    }

    /// Steps selection forward (`+1`) or backward (`-1`), wrapping around.
    pub fn step(&mut self, delta: i32) {
        if !self.open || self.items.is_empty() {
            return;
        }
        let len = self.items.len() as isize;
        self.current = (self.current as isize + delta as isize).rem_euclid(len) as usize;
        self.recompute_slice_and_push();
    }

    /// Updates compositor-rendered thumbnails for currently displayed switcher items.
    pub fn update_thumbs(&mut self, rendered: &[(u64, RgbaThumb)]) {
        if !self.open || rendered.is_empty() {
            return;
        }
        let mut changed = false;
        for (idx, item) in self.items.iter().enumerate() {
            if let Some((_, raw)) = rendered.iter().find(|(id, _)| *id == item.window_id) {
                if let Some(slot) = self.thumbs.get_mut(idx) {
                    *slot = raw.to_slint_image();
                    changed = true;
                }
            }
        }
        if changed {
            self.recompute_slice_and_push();
        }
    }

    /// Closes the switcher and clears its items.
    pub fn close(&mut self) {
        if self.open {
            self.open = false;
            self.items.clear();
            self.thumbs.clear();
            self.current = 0;
            self.slice_offset = 0;
            self.slice_len = 0;
            *self.picked_slice_idx.borrow_mut() = None;
            self.component
                .set_items(ModelRc::new(VecModel::<SwitcherItem>::default()));
        }
    }

    fn max_visible_cards(&self) -> usize {
        let max_card_box_w = (self.output_size.0 as f32 - 2.0 * SHADOW_PAD_X).clamp(240.0, MAX_SWITCHER_W);
        let avail = (max_card_box_w - ROW_PAD_X + CARD_GAP).max(CARD_W + CARD_GAP);
        ((avail / (CARD_W + CARD_GAP)).floor() as usize).max(1)
    }

    fn recompute_slice_and_push(&mut self) {
        let total = self.items.len();
        if total == 0 {
            return;
        }
        let max_vis = self.max_visible_cards();
        let vis = total.min(max_vis);

        // Keep `current` inside the visible slice window.
        let mut offset = self.slice_offset.min(total.saturating_sub(vis));
        if self.current < offset {
            offset = self.current;
        } else if self.current >= offset + vis {
            offset = self.current + 1 - vis;
        }
        self.slice_offset = offset;
        self.slice_len = vis;

        let card_box_w = (vis as f32 * CARD_W + (vis.saturating_sub(1) as f32) * CARD_GAP + ROW_PAD_X)
            .min(MAX_SWITCHER_W);
        let win_w = (card_box_w + 2.0 * SHADOW_PAD_X).ceil().max(1.0);
        let win_h = (SWITCHER_H + SHADOW_PAD_TOP + SHADOW_PAD_BOTTOM).ceil().max(1.0);
        let win_x = ((self.output_size.0 as f32 - win_w) * 0.5).round();
        let win_y = ((self.output_size.1 as f32 - win_h) * 0.5).round();

        self.window_rect = RectF::new(win_x, win_y, win_w, win_h);
        self.card_rect = RectF::new(
            win_x + SHADOW_PAD_X,
            win_y + SHADOW_PAD_TOP,
            card_box_w,
            SWITCHER_H,
        );

        self.adapter
            .set_logical_size_and_scale(win_w as u32, win_h as u32, self.scale);

        let icons = self.component.global::<Icons>();
        let app_icons = self.component.global::<AppIcons>();
        let stamp = dirs_apps_stamp(&self.data_dirs);
        if stamp != self.catalog_stamp {
            self.catalog = crate::apps::scan(&self.data_dirs, &self.language);
            self.catalog_stamp = stamp;
        }
        let model: Vec<SwitcherItem> = self.items[offset..offset + vis]
            .iter()
            .enumerate()
            .map(|(i, item)| {
                let thumb = self.thumbs.get(offset + i).cloned().unwrap_or_default();
                let matched = crate::apps::for_window(&self.catalog, &item.app_id);
                let resolved_id = matched.map(|a| a.id.as_str()).unwrap_or(item.app_id.as_str());
                let icon_name = matched.map(|a| a.icon.as_str()).unwrap_or(item.app_id.as_str());
                let cats: &[String] = matched.map(|a| a.categories.as_slice()).unwrap_or(&[]);
                let (glyph, color_a, color_b) = app_tile_style(&icons, resolved_id, icon_name, cats);
                let icon = crate::dock::real_app_icon_with_overrides(
                    &app_icons,
                    &self.data_dirs,
                    &self.icon_overrides,
                    resolved_id,
                    icon_name,
                );
                let title = if item.title.is_empty() {
                    matched
                        .map(|a| a.name.as_str())
                        .unwrap_or(item.app_id.as_str())
                } else {
                    item.title.as_str()
                };
                SwitcherItem {
                    title: SharedString::from(title),
                    glyph,
                    icon,
                    color_a,
                    color_b,
                    thumb,
                }
            })
            .collect();
        self.component.set_items(ModelRc::new(VecModel::from(model)));
        self.component
            .set_current((self.current - offset) as i32);
        self.adapter.request_redraw_now();
    }

    pub fn on_pointer_motion(&self, local_x: f32, local_y: f32) {
        let pos = LogicalPosition::new(local_x / crate::elements(), local_y / crate::elements());
        self.last_pointer.set(pos);
        self.pointer_inside.set(true);
        let _ = self
            .adapter
            .dispatch_event(WindowEvent::PointerMoved { position: pos });
    }

    pub fn on_pointer_leave(&self) {
        if self.pointer_inside.replace(false) {
            let _ = self.adapter.dispatch_event(WindowEvent::PointerExited);
        }
    }

    pub fn on_pointer_button(&self, evdev_button: u32, pressed: bool) {
        let position = self.last_pointer.get();
        let button = evdev_button_to_slint(evdev_button);
        let event = if pressed {
            WindowEvent::PointerPressed { position, button }
        } else {
            WindowEvent::PointerReleased { position, button }
        };
        let _ = self.adapter.dispatch_event(event);
    }

    /// Returns the window ID clicked via `picked(i)`, if any.
    pub fn take_picked_window_id(&self) -> Option<u64> {
        let slice_idx = self.picked_slice_idx.borrow_mut().take()?;
        self.items
            .get(self.slice_offset + slice_idx)
            .map(|it| it.window_id)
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
        self.adapter.render_gl_if_needed()
    }

    pub fn render_software_if_needed(&mut self) -> Option<SoftwareFrame<'_>> {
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

fn dirs_apps_stamp(dirs: &[PathBuf]) -> Vec<Option<SystemTime>> {
    dirs.iter()
        .map(|d| d.join("applications"))
        .chain([favor_config::board::FOUND.into()])
        .map(|p| std::fs::metadata(p).and_then(|m| m.modified()).ok())
        .collect()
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

    fn item(id: u64, title: &str, ws: u32) -> SwitcherWindowInput {
        SwitcherWindowInput {
            window_id: id,
            app_id: "favor-files".into(),
            title: title.into(),
            workspace: ws,
            thumb: None,
        }
    }

    #[test]
    fn switcher_steps_wraps_clicks_and_sleeps_when_idle() {
        let mut settings = Settings::default();
        settings.appearance.animations = false;
        let mut sw = WindowSwitcherLayer::new_software(1280, 800, 1.0, &settings)
            .expect("create WindowSwitcherLayer");

        assert!(sw.open(
            vec![item(10, "A", 1), item(20, "B", 2), item(30, "C", 1)],
            false
        ));
        assert_eq!(sw.current(), 1);
        assert_eq!(sw.selected_window_id(), Some(20));

        sw.step(1);
        assert_eq!(sw.selected_window_id(), Some(30));
        sw.step(1);
        assert_eq!(sw.selected_window_id(), Some(10));
        sw.step(-1);
        assert_eq!(sw.selected_window_id(), Some(30));

        update_timers_and_animations();
        assert!(sw.render_software_if_needed().is_some());
        update_timers_and_animations();
        assert!(sw.render_software_if_needed().is_none());

        // Click the second card (window 20): inside card 1 (x = 48 + 20 + 200 + 14 + 50, y = 36 + 100).
        sw.on_pointer_motion(48.0 + 20.0 + 214.0 + 50.0, 36.0 + 100.0);
        sw.on_pointer_button(0x110, true);
        sw.on_pointer_button(0x110, false);
        assert_eq!(sw.take_picked_window_id(), Some(20));
    }
}
