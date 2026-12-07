//! Shared Slint `ContextMenu` overlay layer used by both the desktop and the dock.

use std::cell::{Cell, RefCell};
use std::rc::Rc;

use slint::platform::software_renderer::{PremultipliedRgbaColor, RepaintBufferType};
use slint::platform::WindowEvent;
use slint::{ComponentHandle, LogicalPosition, ModelRc, VecModel};
use smithay::backend::egl::{EGLContext, EGLDisplay};
use wili_config::Settings;

use crate::desktop::RectF;
use crate::gl_layer::GlLayer;
use crate::platform::{
    evdev_button_to_slint, init_platform, with_prepared_adapter, LayerWindowAdapter,
};
use crate::topbar::{SoftwareFrame, TOP_BAR_HEIGHT};
use crate::ui::{ContextMenuWindow, MenuItem, Theme};

/// Padding around `ContextMenu` inside `ContextMenuWindow` so its drop shadow is never clipped.
pub const MENU_PAD_X: f32 = 24.0;
pub const MENU_PAD_TOP: f32 = 18.0;
pub const MENU_PAD_BOTTOM: f32 = 36.0;
const MENU_EDGE_MARGIN: f32 = 8.0;

/// Computes the clamped menu top-left `(x, y)` in output-local logical coordinates so the menu
/// stays fully inside the output (flipping upward/leftward near screen edges).
pub fn clamp_menu_origin(
    anchor_x: f32,
    anchor_y: f32,
    menu_w: f32,
    menu_h: f32,
    output_w: f32,
    output_h: f32,
) -> (f32, f32) {
    let min_x = MENU_EDGE_MARGIN;
    let max_x = (output_w - menu_w - MENU_EDGE_MARGIN).max(min_x);
    let x = if anchor_x + menu_w > output_w - MENU_EDGE_MARGIN {
        (anchor_x - menu_w).clamp(min_x, max_x)
    } else {
        anchor_x.clamp(min_x, max_x)
    };

    let min_y = TOP_BAR_HEIGHT as f32 + 4.0;
    let max_y = (output_h - menu_h - MENU_EDGE_MARGIN).max(min_y);
    let y = if anchor_y + menu_h > output_h - MENU_EDGE_MARGIN {
        (anchor_y - menu_h).clamp(min_y, max_y)
    } else {
        anchor_y.clamp(min_y, max_y)
    };

    (x, y)
}

/// Embedded Slint `ContextMenuWindow` layer supporting GPU (FemtoVG) and software rendering.
pub struct ContextMenuLayer {
    component: ContextMenuWindow,
    adapter: Rc<LayerWindowAdapter>,
    activated: Rc<RefCell<Option<usize>>>,
    open: bool,
    menu_rect: RectF,
    window_rect: RectF,
    scale: f32,
    last_pointer: Cell<LogicalPosition>,
    pointer_inside: Cell<bool>,
    sw_buf: Vec<PremultipliedRgbaColor>,
    sw_rgba: Vec<u8>,
}

impl ContextMenuLayer {
    pub fn new_gl(
        display: &EGLDisplay,
        share: &EGLContext,
        scale: f32,
        settings: &Settings,
    ) -> Result<Self, String> {
        init_platform()?;
        let scale = sanitize_scale(scale);
        let init_w = (240.0 + 2.0 * MENU_PAD_X) as u32;
        let init_h = (200.0 + MENU_PAD_TOP + MENU_PAD_BOTTOM) as u32;
        let pw = ((init_w as f32) * scale).round().max(1.0) as u32;
        let ph = ((init_h as f32) * scale).round().max(1.0) as u32;
        let gl = GlLayer::new(display, share, pw, ph)?;
        let adapter = LayerWindowAdapter::new_gl(gl, scale)?;
        Self::finish_init(adapter, init_w, init_h, scale, settings)
    }

    pub fn new_software(scale: f32, settings: &Settings) -> Result<Self, String> {
        init_platform()?;
        let scale = sanitize_scale(scale);
        let init_w = (240.0 + 2.0 * MENU_PAD_X) as u32;
        let init_h = (200.0 + MENU_PAD_TOP + MENU_PAD_BOTTOM) as u32;
        let adapter =
            LayerWindowAdapter::new_software(init_w, init_h, scale, RepaintBufferType::ReusedBuffer);
        Self::finish_init(adapter, init_w, init_h, scale, settings)
    }

    fn finish_init(
        adapter: Rc<LayerWindowAdapter>,
        init_w: u32,
        init_h: u32,
        scale: f32,
        settings: &Settings,
    ) -> Result<Self, String> {
        let component = with_prepared_adapter(adapter.clone(), ContextMenuWindow::new)
            .map_err(|e| format!("ContextMenuWindow::new failed: {e}"))?;
        let activated = Rc::new(RefCell::new(None));
        {
            let slot = activated.clone();
            component.on_activated(move |idx| {
                if idx >= 0 {
                    *slot.borrow_mut() = Some(idx as usize);
                }
            });
        }
        component
            .show()
            .map_err(|e| format!("ContextMenuWindow::show failed: {e}"))?;
        adapter.sync_initial_geometry(init_w, init_h, scale);

        let mut layer = Self {
            component,
            adapter,
            activated,
            open: false,
            menu_rect: RectF::new(0.0, 0.0, 0.0, 0.0),
            window_rect: RectF::new(0.0, 0.0, init_w as f32, init_h as f32),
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

    /// Visible menu rectangle in output-local logical coordinates (for hit-testing).
    pub fn menu_rect(&self) -> RectF {
        self.menu_rect
    }

    /// Shadow-padded layer texture rectangle in output-local logical coordinates (for rendering).
    pub fn window_rect(&self) -> RectF {
        self.window_rect
    }

    pub fn physical_size(&self) -> (u32, u32) {
        self.adapter.physical_size()
    }

    /// Applies dark mode, accent colour, and animation settings through the shared helper.
    pub fn apply_theme(&mut self, theme: crate::ShellTheme) -> bool {
        let changed = crate::apply_theme_to_global(&self.component.global::<Theme>(), theme);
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
        wili_ui::apply_language(&settings.locale.language);
        let _ = crate::apply_theme_to_global(
            &self.component.global::<Theme>(),
            crate::ShellTheme::from_settings(settings),
        );
        if self.open {
            self.adapter.request_redraw_now();
        }
    }

    /// Opens the menu with `items` anchored at `(anchor_x, anchor_y)` inside `(output_w, output_h)`.
    pub fn open(
        &mut self,
        items: Vec<MenuItem>,
        anchor_x: f32,
        anchor_y: f32,
        output_w: f32,
        output_h: f32,
        scale: f32,
    ) {
        self.scale = sanitize_scale(scale);
        *self.activated.borrow_mut() = None;

        // Compute exact expected height so sizing works even before the first Slint layout pass.
        let est_h: f32 = 12.0
            + items
                .iter()
                .enumerate()
                .map(|(i, it)| {
                    32.0 + if it.separator_before { 9.0 } else { 0.0 } + if i > 0 { 1.0 } else { 0.0 }
                })
                .sum::<f32>();

        self.component.set_items(ModelRc::new(VecModel::from(items)));
        let menu_w = 240.0_f32;
        let menu_h = est_h.max(44.0);

        let (mx, my) = clamp_menu_origin(anchor_x, anchor_y, menu_w, menu_h, output_w, output_h);
        let win_w = (menu_w + 2.0 * MENU_PAD_X).ceil();
        let win_h = (menu_h + MENU_PAD_TOP + MENU_PAD_BOTTOM).ceil();

        self.menu_rect = RectF::new(mx, my, menu_w, menu_h);
        self.window_rect = RectF::new(mx - MENU_PAD_X, my - MENU_PAD_TOP, win_w, win_h);
        self.open = true;

        self.adapter
            .set_logical_size_and_scale(win_w as u32, win_h as u32, self.scale);
        self.adapter.request_redraw_now();
    }

    pub fn close(&mut self) {
        if self.open {
            self.open = false;
            self.on_pointer_leave();
            *self.activated.borrow_mut() = None;
        }
    }

    /// Delivers pointer motion in `ContextMenuWindow`-local coordinates.
    pub fn on_pointer_motion(&self, local_x: f32, local_y: f32) {
        if !self.open {
            return;
        }
        let pos = LogicalPosition::new(local_x, local_y);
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
        if !self.open {
            return;
        }
        let position = self.last_pointer.get();
        let button = evdev_button_to_slint(evdev_button);
        let event = if pressed {
            WindowEvent::PointerPressed { position, button }
        } else {
            WindowEvent::PointerReleased { position, button }
        };
        let _ = self.adapter.dispatch_event(event);
    }

    pub fn take_activated(&self) -> Option<usize> {
        self.activated.borrow_mut().take()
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
    use slint::{Image, SharedString};

    #[test]
    fn clamps_and_flips_menu_inside_output_edges() {
        // Near bottom-right corner -> flips left and upward.
        let (x, y) = clamp_menu_origin(1260.0, 710.0, 240.0, 180.0, 1280.0, 720.0);
        assert!(x >= 8.0 && x + 240.0 <= 1272.0);
        assert!(y >= 38.0 && y + 180.0 <= 712.0);
        assert!(x < 1260.0);
        assert!(y < 710.0);
    }

    #[test]
    fn software_context_menu_activates_clicked_item() {
        let mut settings = Settings::default();
        settings.appearance.animations = false;
        let mut menu = ContextMenuLayer::new_software(1.0, &settings).expect("create menu");
        assert!(!menu.is_open());

        let items = vec![
            MenuItem {
                title: SharedString::from("One"),
                icon: Image::default(),
                danger: false,
                separator_before: false,
                enabled: true,
            },
            MenuItem {
                title: SharedString::from("Two"),
                icon: Image::default(),
                danger: false,
                separator_before: false,
                enabled: true,
            },
        ];
        menu.open(items, 200.0, 200.0, 1280.0, 720.0, 1.0);
        assert!(menu.is_open());
        update_timers_and_animations();
        assert!(menu.render_software_if_needed().is_some());

        // Click the second menu item (pad_x=24 + 40, pad_top=18 + 6 + 32 + 16).
        menu.on_pointer_motion(MENU_PAD_X + 40.0, MENU_PAD_TOP + 54.0);
        menu.on_pointer_button(0x110, true);
        menu.on_pointer_button(0x110, false);
        assert_eq!(menu.take_activated(), Some(1));
    }
}
