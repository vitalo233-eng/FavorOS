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
pub const SUBMENU_WIDTH: f32 = 284.0;
const SUBMENU_GAP: f32 = 6.0;
const MENU_EDGE_MARGIN: f32 = 8.0;

/// Result emitted when the user clicks an item or tag dot in `ContextMenuLayer`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum MenuActivation {
    Primary(usize),
    Submenu { parent: usize, index: usize },
    Tag(usize),
}

/// A key that walks through an open menu.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum MenuKey {
    Up,
    Down,
    Home,
    End,
    /// Into a submenu and back out of it.
    Right,
    Left,
    Enter,
}

/// The next row the keyboard can stand on.
fn step_row(items: &[MenuItem], from: Option<usize>, key: MenuKey) -> Option<usize> {
    let usable = |i: &usize| items[*i].enabled && !items[*i].is_tag_row;
    let n = items.len();
    match key {
        MenuKey::Home => (0..n).find(usable),
        MenuKey::End => (0..n).rev().find(usable),
        MenuKey::Up => {
            let from = from.unwrap_or(0);
            (1..=n).map(|d| (from + n - d) % n).find(usable)
        }
        _ => {
            let from = from.unwrap_or(n.saturating_sub(1));
            (1..=n).map(|d| (from + d) % n).find(usable)
        }
    }
}

/// The "Run on graphics card ›" row of a program's menu with its list of cards.
pub struct GpuMenu {
    pub item: MenuItem,
    pub sub: Vec<MenuItem>,
    /// What each submenu row stands for: `auto` or a card (`vvvv:dddd`).
    pub ids: Vec<String>,
}

/// Builds [`GpuMenu`] for the program known by `keys` (menu entry, file path). `None` on a
/// computer with one graphics card. The card the program would use anyway is ticked.
pub fn gpu_menu(
    title: slint::SharedString,
    auto: slint::SharedString,
    icon: slint::Image,
    separator_before: bool,
    keys: &[&str],
) -> Option<GpuMenu> {
    let gpus = favor_config::gpu::list();
    let rows = favor_config::gpu::choices(&gpus);
    if rows.is_empty() {
        return None;
    }
    let graphics = Settings::load(&favor_config::favor_root()).graphics;
    let current = favor_config::gpu::resolve(&graphics, None, keys, &gpus).map(|g| g.id()).unwrap_or_else(|| "auto".into());
    let sub = rows
        .iter()
        .map(|(id, name)| MenuItem {
            title: if name.is_empty() { auto.clone() } else { name.as_str().into() },
            enabled: true,
            checked: *id == current,
            ..Default::default()
        })
        .collect();
    Some(GpuMenu {
        item: MenuItem { title, icon, enabled: true, has_submenu: true, separator_before, ..Default::default() },
        sub,
        ids: rows.into_iter().map(|(id, _)| id).collect(),
    })
}

/// The "Show another device ›" row of an Android program (`keys` as in [`gpu_menu`]), with the
/// processors, video cards and phones it can be shown. The one it is shown now is ticked.
pub fn device_menu(
    title: slint::SharedString,
    auto: slint::SharedString,
    real: slint::SharedString,
    icon: slint::Image,
    separator_before: bool,
    keys: &[&str],
) -> Option<GpuMenu> {
    use favor_config::devices;
    let package = keys.iter().find_map(|k| devices::package_of(k))?;
    let rows = devices::Choices::load(&favor_config::favor_root()).rows(package);
    let sub = rows
        .iter()
        .enumerate()
        .map(|(i, (id, name, chosen))| MenuItem {
            title: match id.as_str() {
                devices::AUTO => auto.clone(),
                devices::REAL => real.clone(),
                _ => name.as_str().into(),
            },
            enabled: true,
            checked: *chosen,
            separator_before: i == 2,
            ..Default::default()
        })
        .collect();
    Some(GpuMenu {
        item: MenuItem { title, icon, enabled: true, has_submenu: true, separator_before, ..Default::default() },
        sub,
        ids: rows.into_iter().map(|(id, ..)| format!("{}{id}", devices::CHOICE_PREFIX)).collect(),
    })
}

/// The "Processor cores ›" row of an Android program (`keys` as in [`gpu_menu`]): how many it sees.
/// `None` where there is nothing to choose.
pub fn cores_menu(
    title: slint::SharedString,
    all: slint::SharedString,
    icon: slint::Image,
    separator_before: bool,
    keys: &[&str],
) -> Option<GpuMenu> {
    use favor_config::devices;
    let package = keys.iter().find_map(|k| devices::package_of(k))?;
    let total = devices::computer_cores();
    let rows = devices::Choices::load(&favor_config::favor_root()).core_rows(package, total);
    if rows.is_empty() {
        return None;
    }
    let sub = rows
        .iter()
        .map(|(n, chosen)| MenuItem {
            title: if *n == 0 { format!("{all} ({total})").into() } else { n.to_string().into() },
            enabled: true,
            checked: *chosen,
            ..Default::default()
        })
        .collect();
    Some(GpuMenu {
        item: MenuItem { title, icon, enabled: true, has_submenu: true, separator_before, ..Default::default() },
        sub,
        ids: rows.into_iter().map(|(n, _)| format!("{}{n}", devices::CORES_PREFIX)).collect(),
    })
}

/// The "Version ›" row of a program that is in several places: FavorOS, Flathub, containers.
/// Picking one keeps it for the next starts too.
pub fn version_menu(title: slint::SharedString, icon: slint::Image, separator_before: bool, app: &crate::apps::App) -> Option<GpuMenu> {
    use favor_config::versions;
    if app.program.is_empty() || app.versions.len() < 2 {
        return None;
    }
    let sub = app
        .versions
        .iter()
        .map(|p| MenuItem { title: versions::place_name(p).into(), enabled: true, checked: *p == app.version, ..Default::default() })
        .collect();
    Some(GpuMenu {
        item: MenuItem { title, icon, enabled: true, has_submenu: true, separator_before, ..Default::default() },
        sub,
        ids: app.versions.iter().map(|p| format!("{}{}:{p}", versions::CHOICE_PREFIX, app.program)).collect(),
    })
}

/// The "Run as administrator" row, for a program whose command is `argv`; `None` where it is
/// not offered (Windows programs, Flatpak).
pub fn admin_item(title: slint::SharedString, icon: slint::Image, separator_before: bool, argv: &[String]) -> Option<MenuItem> {
    favor_config::admin::offered_for(argv).then(|| MenuItem { title, icon, enabled: true, separator_before, ..Default::default() })
}

/// Height of a row for the mouse and for a finger.
const ROW_H: f32 = 32.0;
const TOUCH_ROW_H: f32 = 48.0;
/// Closer than this the rows do not move together for a finger: the menu scrolls.
const TOUCH_ROW_LEAST: f32 = 40.0;

fn row_height(it: &MenuItem, row_h: f32) -> f32 {
    if it.is_tag_row { row_h.max(36.0) } else { row_h }
}

/// The height of the rows: as large as a finger in tablet mode, less where the menu would not
/// fit into `room`.
fn fitting_row(items: &[MenuItem], touch: bool, room: f32) -> f32 {
    if !touch {
        return ROW_H;
    }
    let extra = menu_height(items, TOUCH_ROW_H) - room;
    (TOUCH_ROW_H - (extra / items.len().max(1) as f32).max(0.0)).floor().max(TOUCH_ROW_LEAST)
}

/// Exact logical height of a `ContextMenu` with `items`.
fn menu_height(items: &[MenuItem], row_h: f32) -> f32 {
    let h: f32 = 12.0
        + items
            .iter()
            .enumerate()
            .map(|(i, it)| {
                row_height(it, row_h) + if it.separator_before { 9.0 } else { 0.0 } + if i > 0 { 1.0 } else { 0.0 }
            })
            .sum::<f32>();
    h.max(44.0)
}

/// Computes the vertical offset of row `target_idx` inside a `ContextMenu`.
fn item_y_offset(items: &[MenuItem], target_idx: usize, row_h: f32) -> f32 {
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
        y += row_height(it, row_h);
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

/// The place of a menu of an icon (`ArrowPopup.orientAboutObject`): over it, from its left side or
/// its right one, wherever there is room; else under it; else beside it. The icon stays in sight.
fn place_by_icon(icon: RectF, w: f32, h: f32, out: (f32, f32)) -> (f32, f32) {
    const GAP: f32 = 10.0;
    let (top, bottom) = (TOP_BAR_HEIGHT as f32 + 4.0, out.1 - MENU_EDGE_MARGIN);
    let max_x = (out.0 - w - MENU_EDGE_MARGIN).max(MENU_EDGE_MARGIN);
    let x = if icon.x <= max_x { icon.x } else { icon.right() - w }.clamp(MENU_EDGE_MARGIN, max_x);
    if icon.y - GAP - h >= top {
        return (x, icon.y - GAP - h);
    }
    if icon.bottom() + GAP + h <= bottom {
        return (x, icon.bottom() + GAP);
    }
    let beside = if icon.right() + GAP <= max_x { icon.right() + GAP } else { icon.x - GAP - w };
    let y = (top + (bottom - top - h) / 2.0).max(top);
    (beside.clamp(MENU_EDGE_MARGIN, max_x), y)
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
    touch: bool,
    /// Where the open menu was asked for.
    asked: (f32, f32),
    /// Height of the rows of the open menu.
    row_h: f32,
    last_pointer: Cell<LogicalPosition>,
    pointer_inside: Cell<bool>,
    key_row: Option<usize>,
    sub_key_row: Option<usize>,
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
            touch: settings.desktop.tablet_mode,
            asked: (0.0, 0.0),
            row_h: ROW_H,
            last_pointer: Cell::new(LogicalPosition::new(0.0, 0.0)),
            pointer_inside: Cell::new(false),
            key_row: None,
            sub_key_row: None,
            sw_buf: Vec::new(),
            sw_rgba: Vec::new(),
        };
        layer.apply_settings(settings);
        Ok(layer)
    }

    pub fn is_open(&self) -> bool {
        self.open
    }

    pub fn icons(&self) -> crate::ui::Icons<'_> {
        self.component.global::<crate::ui::Icons>()
    }

    /// Visible primary menu rectangle in output-local logical coordinates.
    pub fn menu_rect(&self) -> RectF {
        self.menu_rect.times(crate::elements())
    }

    /// The point of the menu it grows from: the nearest to where it was asked for.
    pub fn grows_from(&self) -> (f32, f32) {
        let r = self.menu_rect();
        (self.asked.0.clamp(r.x, r.x + r.w), self.asked.1.clamp(r.y, r.y + r.h))
    }

    /// Visible submenu rectangle (when open) in output-local logical coordinates.
    pub fn submenu_rect(&self) -> Option<RectF> {
        self.submenu_rect.map(|r| r.times(crate::elements()))
    }

    /// True if `(output_x, output_y)` hits either the primary menu or the open submenu.
    pub fn hit_contains(&self, output_x: f32, output_y: f32) -> bool {
        if !self.open {
            return false;
        }
        let (output_x, output_y) = (output_x / crate::elements(), output_y / crate::elements());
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
        self.window_rect.times(crate::elements())
    }

    pub fn physical_size(&self) -> (u32, u32) {
        self.adapter.physical_size()
    }

    /// Applies dark mode, accent colour, and animation settings through the shared helper.
    pub fn apply_theme(&mut self, theme: crate::ShellTheme) -> bool {
        self.touch = theme.touch;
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
        self.touch = settings.desktop.tablet_mode;
        favor_ui::apply_language(&settings.locale.language);
        let _ = crate::apply_theme_to_global(
            &self.component.global::<Theme>(),
            crate::ShellTheme::from_settings(settings).scaled_whole(),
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
        let k = crate::elements();
        let (anchor_x, anchor_y, output_w, output_h) = (anchor_x / k, anchor_y / k, output_w / k, output_h / k);
        self.scale = sanitize_scale(scale * k);
        self.output_size = (output_w.max(1.0), output_h.max(1.0));
        *self.activation.borrow_mut() = None;
        *self.pending_hover.borrow_mut() = None;
        self.open_submenu_parent = None;
        self.submenu_rect = None;

        let menu_w = self.width_of(PRIMARY_MENU_WIDTH, &items);
        let room = self.room();
        self.asked = (anchor_x * k, anchor_y * k);
        self.row_h = fitting_row(&items, self.touch, room);
        self.component.set_row_h(self.row_h);
        self.component.set_max_h(room);
        let menu_h = menu_height(&items, self.row_h).min(room);
        let (mx, my) = clamp_menu_origin(anchor_x, anchor_y, menu_w, menu_h, output_w, output_h);

        self.primary_items = items.clone();
        self.submenus = submenus;
        self.set_key_rows(None, None);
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

    /// The menu just opened belongs to the icon at `icon`.
    pub fn stand_by(&mut self, icon: RectF) {
        let icon = icon.times(1.0 / crate::elements());
        let (x, y) = place_by_icon(icon, self.menu_rect.w, self.menu_rect.h, self.output_size);
        (self.menu_rect.x, self.menu_rect.y) = (x, y);
        self.sync_window_geometry();
    }

    /// A menu is wider for a finger, for large text and for long names of its rows, but not wider
    /// than the screen.
    fn width_of(&self, usual: f32, items: &[MenuItem]) -> f32 {
        let text = self.component.global::<Theme>().get_text_scale();
        let w = (usual + if self.touch { 36.0 } else { 0.0 }) * (1.0 + 0.7 * (text - 1.0).max(0.0));
        let (letter, sides) = if self.touch { (8.6, 100.0) } else { (7.4, 80.0) };
        let named = items
            .iter()
            .map(|it| {
                let keys = if self.touch { 0 } else { it.shortcut.chars().count() };
                (it.title.chars().count() + keys) as f32 * letter * text + sides
            })
            .fold(0.0, f32::max);
        w.max(named.min(1.3 * w)).min(self.output_size.0 - 2.0 * MENU_EDGE_MARGIN).round()
    }

    /// The height a menu may take, under the top bar.
    fn room(&self) -> f32 {
        (self.output_size.1 - TOP_BAR_HEIGHT as f32 - 4.0 - MENU_EDGE_MARGIN).max(80.0)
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
        let row_y = item_y_offset(&self.primary_items, parent_idx, self.row_h) + self.component.get_menu_offset();
        let room = self.room();
        let sub_row_h = fitting_row(&sub_items, self.touch, room);
        self.component.set_submenu_row_h(sub_row_h);
        let sub_h = menu_height(&sub_items, sub_row_h).min(room);
        let sub_w = self.width_of(SUBMENU_WIDTH, &sub_items);
        let sub_rect = place_submenu_rect(
            self.menu_rect,
            row_y,
            sub_w,
            sub_h,
            self.output_size.0,
            self.output_size.1,
        );
        self.open_submenu_parent = Some(parent_idx);
        self.submenu_rect = Some(sub_rect);
        self.component
            .set_submenu_items(ModelRc::new(VecModel::from(sub_items)));
        self.component.set_submenu_w(sub_w);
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

    fn set_key_rows(&mut self, row: Option<usize>, sub: Option<usize>) {
        let index = |r: Option<usize>| r.map_or(-1, |i| i as i32);
        self.key_row = row;
        self.sub_key_row = sub;
        self.component.set_key_index(index(row));
        if let Some(i) = row {
            let y = item_y_offset(&self.primary_items, i, self.row_h);
            self.component.invoke_show_row((y - 6.0).max(0.0), self.row_h + 12.0);
        }
        self.component.set_submenu_key_index(index(sub));
    }

    /// Walks through the menu with the keyboard. A chosen row is taken with `take_activation`.
    pub fn on_menu_key(&mut self, key: MenuKey) {
        if !self.open {
            return;
        }
        let in_sub = self.open_submenu_parent.filter(|_| self.sub_key_row.is_some());
        match key {
            MenuKey::Right | MenuKey::Enter if in_sub.is_none() => {
                let Some(row) = self.key_row else { return };
                if self.submenus.contains_key(&row) {
                    self.open_submenu(row);
                    let first = step_row(&self.submenus[&row], None, MenuKey::Home);
                    self.set_key_rows(Some(row), first);
                } else if key == MenuKey::Enter {
                    *self.activation.borrow_mut() = Some(MenuActivation::Primary(row));
                }
            }
            MenuKey::Enter => {
                if let (Some(parent), Some(index)) = (in_sub, self.sub_key_row) {
                    *self.activation.borrow_mut() = Some(MenuActivation::Submenu { parent, index });
                }
            }
            MenuKey::Right => {}
            MenuKey::Left => {
                if self.open_submenu_parent.is_some() {
                    self.close_submenu();
                    self.set_key_rows(self.key_row, None);
                }
            }
            _ => match in_sub {
                Some(parent) => {
                    let row = step_row(&self.submenus[&parent], self.sub_key_row, key);
                    self.set_key_rows(self.key_row, row);
                }
                None => {
                    self.close_submenu();
                    let row = step_row(&self.primary_items, self.key_row, key);
                    self.set_key_rows(row, None);
                }
            },
        }
    }

    /// Delivers pointer motion in `ContextMenuWindow`-local coordinates.
    pub fn on_pointer_motion(&mut self, local_x: f32, local_y: f32) {
        if !self.open {
            return;
        }
        let (local_x, local_y) = (local_x / crate::elements(), local_y / crate::elements());
        if self.key_row.is_some() {
            let last = self.last_pointer.get();
            if (last.x - local_x).abs() + (last.y - local_y).abs() >= 1.0 {
                self.set_key_rows(None, None);
            }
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

    /// The wheel moves a menu that is taller than the screen.
    pub fn on_pointer_scroll(&mut self, delta_x: f32, delta_y: f32) {
        if self.open {
            let position = self.last_pointer.get();
            let _ = self.adapter.dispatch_event(WindowEvent::PointerScrolled { position, delta_x, delta_y });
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
    fn a_menu_leaves_its_icon_in_sight() {
        let icon = |x, y| RectF::new(x, y, 60.0, 60.0);
        let phone = (430.0, 930.0);
        assert_eq!(place_by_icon(icon(20.0, 600.0), 350.0, 320.0, phone), (20.0, 270.0), "over it");
        assert_eq!(place_by_icon(icon(340.0, 600.0), 350.0, 320.0, phone).0, 50.0, "from its right side");
        assert_eq!(place_by_icon(icon(20.0, 150.0), 350.0, 320.0, phone).1, 220.0, "under it");
        let (x, y) = place_by_icon(icon(100.0, 200.0), 300.0, 320.0, (900.0, 430.0));
        assert!(x >= 160.0 && y >= TOP_BAR_HEIGHT as f32 && y + 320.0 <= 430.0, "beside it: {x} {y}");
    }

    #[test]
    fn clamps_and_flips_menu_inside_output_edges() {
        let (x, y) = clamp_menu_origin(1260.0, 710.0, 240.0, 180.0, 1280.0, 720.0);
        assert!(x >= 8.0 && x + 240.0 <= 1272.0);
        assert!(y >= 38.0 && y + 180.0 <= 712.0);
        assert!(x < 1260.0);
        assert!(y < 710.0);
    }

    #[test]
    fn rows_are_for_a_finger_in_tablet_mode_and_always_fit() {
        let items = |n: usize| -> Vec<MenuItem> {
            (0..n).map(|i| MenuItem { enabled: true, separator_before: i % 5 == 4, is_tag_row: i == 2, ..Default::default() }).collect()
        };
        assert_eq!(fitting_row(&items(9), false, 1000.0), ROW_H);
        assert_eq!(fitting_row(&items(9), true, 1000.0), TOUCH_ROW_H);
        let many = items(17);
        let row = fitting_row(&many, true, 768.0);
        assert!(row > ROW_H && row < TOUCH_ROW_H && menu_height(&many, row) <= 768.0, "{row}");
        assert_eq!(fitting_row(&many, true, 320.0), TOUCH_ROW_LEAST);
        // What Slint lays out is what was reckoned.
        let mut settings = Settings::default();
        settings.desktop.tablet_mode = true;
        for (n, h) in [(9, 1000.0), (17, 768.0), (5, 600.0), (17, 432.0)] {
            let mut menu = ContextMenuLayer::new_software(1.0, &settings).expect("create menu");
            menu.open(items(n), 300.0, 60.0, 1280.0, h, 1.0);
            update_timers_and_animations();
            let _ = menu.render_software_if_needed();
            assert!((menu.component.get_menu_height() - menu.menu_rect.h).abs() < 0.6, "{} {:?}", menu.component.get_menu_height(), menu.menu_rect);
            assert!(menu.menu_rect.y + menu.menu_rect.h <= h);
        }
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
    fn keys_skip_disabled_rows_and_enter_submenus() {
        let mut settings = Settings::default();
        settings.appearance.animations = false;
        let mut menu = ContextMenuLayer::new_software(1.0, &settings).expect("create menu");
        let item = |enabled| MenuItem { enabled, ..Default::default() };
        let subs = HashMap::from([(2, vec![item(false), item(true)])]);
        menu.open_with_submenus(vec![item(true), item(false), item(true)], subs, 0.0, 0.0, 800.0, 600.0, 1.0);
        menu.on_menu_key(MenuKey::Enter);
        assert_eq!(menu.take_activation(), None);
        menu.on_menu_key(MenuKey::Down);
        menu.on_menu_key(MenuKey::Down);
        menu.on_menu_key(MenuKey::Enter);
        assert_eq!(menu.take_activation(), None);
        menu.on_menu_key(MenuKey::Enter);
        assert_eq!(menu.take_activation(), Some(MenuActivation::Submenu { parent: 2, index: 1 }));
        menu.on_menu_key(MenuKey::Left);
        menu.on_menu_key(MenuKey::Down);
        menu.on_menu_key(MenuKey::Enter);
        assert_eq!(menu.take_activation(), Some(MenuActivation::Primary(0)));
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
