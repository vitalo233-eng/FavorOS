//! Shared Slint `ContextMenu` overlay layer used by both the desktop and the dock.
//! Supports primary menu items, keyboard shortcut hints, checkmarks, inline Finder tag dots,
//! and hovering/clicking submenus with automatic screen-edge flipping.

use std::cell::{Cell, RefCell};
use std::collections::HashMap;
use std::rc::Rc;

use slint::platform::software_renderer::{PremultipliedRgbaColor, RepaintBufferType};
use slint::platform::WindowEvent;
use slint::{ComponentHandle, LogicalPosition, ModelRc, VecModel};
use smithay::backend::egl::{EGLContext, EGLDisplay};
use favor_config::Settings;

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
pub const PRIMARY_MENU_WIDTH: f32 = 324.0;
pub const SUBMENU_WIDTH: f32 = 232.0;
const SUBMENU_GAP: f32 = 6.0;
const MENU_EDGE_MARGIN: f32 = 8.0;

/// Result emitted when the user clicks an item or tag dot in `ContextMenuLayer`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum MenuActivation {
    Primary(usize),
    Submenu { parent: usize, index: usize },
    Tag(usize),
}

/// Estimates exact logical height of a `ContextMenu` for `items`.
pub fn estimate_menu_height(items: &[MenuItem]) -> f32 {
    let h: f32 = 12.0
        + items
            .iter()
            .enumerate()
            .map(|(i, it)| {
                let row_h = if it.is_tag_row { 36.0 } else { 32.0 };
                row_h + if it.separator_before { 9.0 } else { 0.0 } + if i > 0 { 1.0 } else { 0.0 }
            })
            .sum::<f32>();
    h.max(44.0)
}

/// Computes the vertical offset of row `target_idx` inside a `ContextMenu`.
fn item_y_offset(items: &[MenuItem], target_idx: usize) -> f32 {
    let mut y = 6.0;
    for (i, it) in items.iter().enumerate() {
        if i > 0 {
            y += 1.0;
        }
        if it.separator_before {
            y += 9.0;
        }
        if i == target_idx {
            return y;
        }
        y += if it.is_tag_row { 36.0 } else { 32.0 };
    }
    y
}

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

/// Computes the submenu rectangle adjacent to `parent_rect` aligned with `row_y`, flipping left
/// if there is insufficient horizontal room on the right.
pub fn place_submenu_rect(
    parent_rect: RectF,
    row_y: f32,
    sub_w: f32,
    sub_h: f32,
    output_w: f32,
    output_h: f32,
) -> RectF {
    let right_x = parent_rect.right() + SUBMENU_GAP;
    let left_x = parent_rect.x - sub_w - SUBMENU_GAP;
    let x = if right_x + sub_w <= output_w - MENU_EDGE_MARGIN {
        right_x
    } else if left_x >= MENU_EDGE_MARGIN {
        left_x
    } else {
        (output_w - sub_w - MENU_EDGE_MARGIN).max(MENU_EDGE_MARGIN)
    };

    let min_y = TOP_BAR_HEIGHT as f32 + 4.0;
    let max_y = (output_h - sub_h - MENU_EDGE_MARGIN).max(min_y);
    let y = (parent_rect.y + row_y - 6.0).clamp(min_y, max_y);
    RectF::new(x, y, sub_w, sub_h)
}

/// Embedded Slint `ContextMenuWindow` layer supporting GPU (FemtoVG) and software rendering.
pub struct ContextMenuLayer {
    component: ContextMenuWindow,
    adapter: Rc<LayerWindowAdapter>,
    activation: Rc<RefCell<Option<MenuActivation>>>,
    pending_hover: Rc<RefCell<Option<usize>>>,
    primary_items: Vec<MenuItem>,
    submenus: HashMap<usize, Vec<MenuItem>>,
    open_submenu_parent: Option<usize>,
    open: bool,
    menu_rect: RectF,
    submenu_rect: Option<RectF>,
    window_rect: RectF,
    output_size: (f32, f32),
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
        let init_w = (PRIMARY_MENU_WIDTH + 2.0 * MENU_PAD_X) as u32;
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
        let init_w = (PRIMARY_MENU_WIDTH + 2.0 * MENU_PAD_X) as u32;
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
        let activation = Rc::new(RefCell::new(None));
        let pending_hover = Rc::new(RefCell::new(None));
        {
            let slot = activation.clone();
            component.on_activated(move |idx| {
                if idx >= 0 {
                    *slot.borrow_mut() = Some(MenuActivation::Primary(idx as usize));
                }
            });
        }
        {
            let slot = pending_hover.clone();
            component.on_hovered(move |idx| {
                if idx >= 0 {
                    *slot.borrow_mut() = Some(idx as usize);
                }
            });
        }
        {
            let slot = activation.clone();
            let weak = component.as_weak();
            component.on_submenu_activated(move |sub_idx| {
                if sub_idx >= 0 {
                    let parent = weak
                        .upgrade()
                        .map(|w| w.get_open_submenu_parent())
                        .unwrap_or(-1);
                    if parent >= 0 {
                        *slot.borrow_mut() = Some(MenuActivation::Submenu {
                            parent: parent as usize,
                            index: sub_idx as usize,
                        });
                    }
                }
            });
        }
        {
            let slot = activation.clone();
            component.on_tag_clicked(move |ti| {
                if ti >= 0 {
                    *slot.borrow_mut() = Some(MenuActivation::Tag(ti as usize));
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
            activation,
            pending_hover,
            primary_items: Vec::new(),
            submenus: HashMap::new(),
            open_submenu_parent: None,
            open: false,
            menu_rect: RectF::new(0.0, 0.0, 0.0, 0.0),
            submenu_rect: None,
            window_rect: RectF::new(0.0, 0.0, init_w as f32, init_h as f32),
            output_size: (1280.0, 800.0),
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

    /// Visible primary menu rectangle in output-local logical coordinates.
    pub fn menu_rect(&self) -> RectF {
        self.menu_rect
    }

    /// Visible submenu rectangle (when open) in output-local logical coordinates.
    pub fn submenu_rect(&self) -> Option<RectF> {
        self.submenu_rect
    }

    /// True if `(output_x, output_y)` hits either the primary menu or the open submenu.
    pub fn hit_contains(&self, output_x: f32, output_y: f32) -> bool {
        if !self.open {
            return false;
        }
        if self.menu_rect.contains(output_x, output_y) {
            return true;
        }
        if let Some(sub) = self.submenu_rect {
            if sub.contains(output_x, output_y) {
                return true;
            }
            // Bridge the small gap between primary menu and submenu so moving diagonally stays inside.
            let gap_x0 = self.menu_rect.right().min(sub.right());
            let gap_x1 = self.menu_rect.x.max(sub.x);
            let gap_y0 = self.menu_rect.y.min(sub.y);
            let gap_y1 = self.menu_rect.bottom().max(sub.bottom());
            if output_x >= gap_x0 && output_x <= gap_x1 && output_y >= gap_y0 && output_y <= gap_y1
            {
                return true;
            }
        }
        false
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
        favor_ui::apply_language(&settings.locale.language);
        let _ = crate::apply_theme_to_global(
            &self.component.global::<Theme>(),
            crate::ShellTheme::from_settings(settings),
        );
        if self.open {
            self.adapter.request_redraw_now();
        }
    }

    /// Opens a single-level menu anchored at `(anchor_x, anchor_y)` inside `(output_w, output_h)`.
    pub fn open(
        &mut self,
        items: Vec<MenuItem>,
        anchor_x: f32,
        anchor_y: f32,
        output_w: f32,
        output_h: f32,
        scale: f32,
    ) {
        self.open_with_submenus(items, HashMap::new(), anchor_x, anchor_y, output_w, output_h, scale);
    }

    /// Opens a menu with optional submenus keyed by parent item index.
    #[allow(clippy::too_many_arguments)]
    pub fn open_with_submenus(
        &mut self,
        items: Vec<MenuItem>,
        submenus: HashMap<usize, Vec<MenuItem>>,
        anchor_x: f32,
        anchor_y: f32,
        output_w: f32,
        output_h: f32,
        scale: f32,
    ) {
        self.scale = sanitize_scale(scale);
        self.output_size = (output_w.max(1.0), output_h.max(1.0));
        *self.activation.borrow_mut() = None;
        *self.pending_hover.borrow_mut() = None;
        self.open_submenu_parent = None;
        self.submenu_rect = None;

        let menu_w = PRIMARY_MENU_WIDTH;
        let menu_h = estimate_menu_height(&items);
        let (mx, my) = clamp_menu_origin(anchor_x, anchor_y, menu_w, menu_h, output_w, output_h);

        self.primary_items = items.clone();
        self.submenus = submenus;
        self.menu_rect = RectF::new(mx, my, menu_w, menu_h);
        self.open = true;

        self.component.set_items(ModelRc::new(VecModel::from(items)));
        self.component.set_primary_w(menu_w);
        self.component.set_submenu_open(false);
        self.component.set_open_submenu_parent(-1);
        self.component
            .set_submenu_items(ModelRc::new(VecModel::from(Vec::<MenuItem>::new())));

        self.sync_window_geometry();
    }

    /// Opens (or switches to) the submenu attached to `parent_idx`.
    pub fn open_submenu(&mut self, parent_idx: usize) {
        if !self.open {
            return;
        }
        let Some(sub_items) = self.submenus.get(&parent_idx).cloned() else {
            self.close_submenu();
            return;
        };
        if sub_items.is_empty() {
            self.close_submenu();
            return;
        }
        let row_y = item_y_offset(&self.primary_items, parent_idx);
        let sub_h = estimate_menu_height(&sub_items);
        let sub_rect = place_submenu_rect(
            self.menu_rect,
            row_y,
            SUBMENU_WIDTH,
            sub_h,
            self.output_size.0,
            self.output_size.1,
        );
        self.open_submenu_parent = Some(parent_idx);
        self.submenu_rect = Some(sub_rect);
        self.component
            .set_submenu_items(ModelRc::new(VecModel::from(sub_items)));
        self.component.set_submenu_w(SUBMENU_WIDTH);
        self.component.set_open_submenu_parent(parent_idx as i32);
        self.component.set_submenu_open(true);
        self.sync_window_geometry();
    }

    pub fn close_submenu(&mut self) {
        if self.open_submenu_parent.take().is_some() || self.submenu_rect.take().is_some() {
            self.component.set_submenu_open(false);
            self.component.set_open_submenu_parent(-1);
            self.sync_window_geometry();
        }
    }

    fn sync_window_geometry(&mut self) {
        let mut min_x = self.menu_rect.x;
        let mut min_y = self.menu_rect.y;
        let mut max_x = self.menu_rect.right();
        let mut max_y = self.menu_rect.bottom();

        if let Some(sub) = self.submenu_rect {
            min_x = min_x.min(sub.x);
            min_y = min_y.min(sub.y);
            max_x = max_x.max(sub.right());
            max_y = max_y.max(sub.bottom());
        }

        let wx = min_x - MENU_PAD_X;
        let wy = min_y - MENU_PAD_TOP;
        let ww = ((max_x - min_x) + 2.0 * MENU_PAD_X).ceil().max(1.0);
        let wh = ((max_y - min_y) + MENU_PAD_TOP + MENU_PAD_BOTTOM)
            .ceil()
            .max(1.0);
        self.window_rect = RectF::new(wx, wy, ww, wh);

        self.component.set_primary_x(self.menu_rect.x - wx);
        self.component.set_primary_y(self.menu_rect.y - wy);
        if let Some(sub) = self.submenu_rect {
            self.component.set_submenu_x(sub.x - wx);
            self.component.set_submenu_y(sub.y - wy);
        }

        self.adapter
            .set_logical_size_and_scale(ww as u32, wh as u32, self.scale);
        self.adapter.request_redraw_now();
    }

    pub fn close(&mut self) {
        if self.open {
            self.open = false;
            self.open_submenu_parent = None;
            self.submenu_rect = None;
            self.submenus.clear();
            self.primary_items.clear();
            self.component.set_submenu_open(false);
            self.component.set_open_submenu_parent(-1);
            self.on_pointer_leave();
            *self.activation.borrow_mut() = None;
            *self.pending_hover.borrow_mut() = None;
        }
    }

    /// Delivers pointer motion in `ContextMenuWindow`-local coordinates.
    pub fn on_pointer_motion(&mut self, local_x: f32, local_y: f32) {
        if !self.open {
            return;
        }
        let pos = LogicalPosition::new(local_x, local_y);
        self.last_pointer.set(pos);
        self.pointer_inside.set(true);
        let _ = self
            .adapter
            .dispatch_event(WindowEvent::PointerMoved { position: pos });

        let hovered = self.pending_hover.borrow_mut().take();
        if let Some(idx) = hovered {
            if self.submenus.contains_key(&idx) {
                if self.open_submenu_parent != Some(idx) {
                    self.open_submenu(idx);
                }
            } else if self.open_submenu_parent.is_some() {
                self.close_submenu();
            }
        }
    }

    pub fn on_pointer_leave(&self) {
        if self.pointer_inside.replace(false) {
            let _ = self.adapter.dispatch_event(WindowEvent::PointerExited);
        }
    }

    pub fn on_pointer_button(&mut self, evdev_button: u32, pressed: bool) {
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

        // Clicking a parent item that owns a submenu opens its submenu instead of dismissing.
        let intercept_parent = match *self.activation.borrow() {
            Some(MenuActivation::Primary(idx)) if self.submenus.contains_key(&idx) => Some(idx),
            _ => None,
        };
        if let Some(idx) = intercept_parent {
            *self.activation.borrow_mut() = None;
            self.open_submenu(idx);
        }
    }

    /// Takes any menu activation (primary item, submenu item, or tag dot).
    pub fn take_activation(&self) -> Option<MenuActivation> {
        self.activation.borrow_mut().take()
    }

    /// Convenience helper for single-level menus (returns `Some(idx)` for primary activations).
    pub fn take_activated(&self) -> Option<usize> {
        let act = self.activation.borrow_mut().take()?;
        match act {
            MenuActivation::Primary(i) => Some(i),
            _ => None,
        }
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
                enabled: true,
                ..Default::default()
            },
            MenuItem {
                title: SharedString::from("Two"),
                icon: Image::default(),
                enabled: true,
                ..Default::default()
            },
        ];
        menu.open(items, 200.0, 200.0, 1280.0, 720.0, 1.0);
        assert!(menu.is_open());
        update_timers_and_animations();
        assert!(menu.render_software_if_needed().is_some());

        menu.on_pointer_motion(MENU_PAD_X + 40.0, MENU_PAD_TOP + 54.0);
        menu.on_pointer_button(0x110, true);
        menu.on_pointer_button(0x110, false);
        assert_eq!(menu.take_activated(), Some(1));
    }

    #[test]
    fn submenu_flips_left_near_right_edge_and_activates() {
        let mut settings = Settings::default();
        settings.appearance.animations = false;
        let mut menu = ContextMenuLayer::new_software(1.0, &settings).expect("create menu");

        let items = vec![MenuItem {
            title: SharedString::from("Create"),
            enabled: true,
            has_submenu: true,
            ..Default::default()
        }];
        let mut subs = HashMap::new();
        subs.insert(
            0,
            vec![MenuItem {
                title: SharedString::from("Folder"),
                enabled: true,
                ..Default::default()
            }],
        );
        // Anchor near right edge -> submenu must flip left.
        menu.open_with_submenus(items, subs, 1100.0, 120.0, 1280.0, 720.0, 1.0);
        menu.open_submenu(0);
        let sub = menu.submenu_rect().expect("submenu open");
        assert!(sub.right() <= menu.menu_rect().x);
        assert!(menu.hit_contains(sub.x + 10.0, sub.y + 10.0));
    }
}
