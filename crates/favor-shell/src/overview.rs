//! Overview (Super): window arrangement (`arrange`), workspace strip, live search over
//! installed `.desktop` applications (`apps::search`), window-card drag-to-workspace,
//! and embedded GPU/software Slint layer (`OverviewLayer`).

use std::cell::{Cell, RefCell};
use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::rc::Rc;

use slint::platform::software_renderer::{PremultipliedRgbaColor, RepaintBufferType};
use slint::platform::WindowEvent;
use slint::{
    Color, ComponentHandle, Image, LogicalPosition, ModelRc, Rgba8Pixel, SharedPixelBuffer,
    SharedString, VecModel,
};
use smithay::backend::egl::{EGLContext, EGLDisplay};
use favor_config::Settings;

use crate::app_grid::{self, GridItem};
use crate::apps::{self, App};
use crate::desktop::RectF;
use crate::gl_layer::GlLayer;
use crate::platform::{
    evdev_button_to_slint, init_platform, with_prepared_adapter, xkb_keysym_to_slint_text,
    LayerWindowAdapter,
};
use crate::topbar::SoftwareFrame;
use crate::ui::{
    AppIcons, FileResult, Icons, LauncherApp, MenuItem, OverviewWindow, OverviewWindowLayer, Theme,
    WorkspaceThumb,
};

/// Maximum number of virtual workspaces allowed by the "+" button in Overview.
pub const MAX_WORKSPACES: u32 = 9;
/// Gap between arranged window cards in Overview (leaves room for title pills & close buttons).
pub const OVERVIEW_WINDOW_GAP: f32 = 48.0;

const WS_STRIP_Y: f32 = 110.0;
const WS_THUMB_W: f32 = 152.0;
const WS_THUMB_H: f32 = 96.0;
const WS_ADD_W: f32 = 52.0;
const WS_STRIP_GAP: f32 = 14.0;
const DRAG_THRESHOLD_PX: f32 = 6.0;

// Applications grid geometry (mirrors `ui/overview.slint`).
const GRID_TOP: f32 = 120.0;
const CELL_W: f32 = 132.0;
const CELL_H: f32 = 140.0;
const ITEM_W: f32 = 116.0;
const ITEM_H: f32 = 126.0;
/// Dropping inside a tile (minus this margin on its sides and bottom) makes a folder with it;
/// the strips between tiles reorder.
const MERGE_INSET: f32 = 20.0;
/// The grid opens a gap for a reorder only after the pointer rests between tiles this long.
const REFLOW_DWELL: std::time::Duration = std::time::Duration::from_millis(200);

#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Rect {
    pub x: f32,
    pub y: f32,
    pub w: f32,
    pub h: f32,
}

impl Rect {
    pub const fn new(x: f32, y: f32, w: f32, h: f32) -> Self {
        Self { x, y, w, h }
    }

    pub fn contains(self, px: f32, py: f32) -> bool {
        px >= self.x && px < self.x + self.w && py >= self.y && py < self.y + self.h
    }
}

/// Splits `sizes` (in order) into `rows` consecutive rows with roughly equal total width.
fn split_rows(sizes: &[(f32, f32)], rows: usize) -> Vec<std::ops::Range<usize>> {
    let total: f32 = sizes.iter().map(|s| s.0).sum();
    let target = total / rows as f32;
    let mut out = Vec::with_capacity(rows);
    let mut start = 0;
    let mut acc = 0.0;
    for (i, s) in sizes.iter().enumerate() {
        let remaining_rows = rows - out.len();
        let remaining_items = sizes.len() - i;
        // Close the row when it is full enough, but leave at least one item per later row.
        if i > start
            && (acc + s.0 / 2.0 > target || remaining_items < remaining_rows)
            && out.len() + 1 < rows
        {
            out.push(start..i);
            start = i;
            acc = 0.0;
        }
        acc += s.0;
    }
    out.push(start..sizes.len());
    out
}

/// Arranges windows of the given sizes inside `area` with `gap` between them.
/// Returns one rectangle per window, in the same order.
pub fn arrange(sizes: &[(f32, f32)], area: Rect, gap: f32) -> Vec<Rect> {
    if sizes.is_empty() || area.w <= 0.0 || area.h <= 0.0 {
        return Vec::new();
    }
    let sizes: Vec<(f32, f32)> = sizes
        .iter()
        .map(|&(w, h)| (w.max(1.0), h.max(1.0)))
        .collect();
    let mut best: Option<(f32, Vec<std::ops::Range<usize>>)> = None;
    for rows in 1..=sizes.len() {
        let ranges = split_rows(&sizes, rows);
        // Scale limited by the widest row and by the sum of row heights.
        let mut scale = 1.0f32;
        let mut height_sum = 0.0;
        for r in &ranges {
            let width: f32 = sizes[r.clone()].iter().map(|s| s.0).sum();
            let gaps = gap * (r.len() as f32 - 1.0);
            scale = scale.min((area.w - gaps).max(1.0) / width);
            height_sum += sizes[r.clone()].iter().map(|s| s.1).fold(0.0, f32::max);
        }
        let vgaps = gap * (ranges.len() as f32 - 1.0);
        scale = scale.min((area.h - vgaps).max(1.0) / height_sum);
        if best.as_ref().is_none_or(|(s, _)| scale > *s * 1.001) {
            best = Some((scale, ranges));
        }
    }
    let (scale, ranges) = best.expect("at least one row");
    let row_heights: Vec<f32> = ranges
        .iter()
        .map(|r| sizes[r.clone()].iter().map(|s| s.1).fold(0.0, f32::max) * scale)
        .collect();
    let total_h: f32 = row_heights.iter().sum::<f32>() + gap * (ranges.len() as f32 - 1.0);
    let mut y = area.y + (area.h - total_h) / 2.0;
    let mut out = vec![Rect::new(0.0, 0.0, 0.0, 0.0); sizes.len()];
    for (r, rh) in ranges.iter().zip(&row_heights) {
        let row_w: f32 =
            sizes[r.clone()].iter().map(|s| s.0 * scale).sum::<f32>() + gap * (r.len() as f32 - 1.0);
        let mut x = area.x + (area.w - row_w) / 2.0;
        for i in r.clone() {
            let (w, h) = (sizes[i].0 * scale, sizes[i].1 * scale);
            out[i] = Rect::new(x, y + (rh - h) / 2.0, w, h);
            x += w + gap;
        }
        y += rh + gap;
    }
    out
}

/// Computes the free logical rectangle reserved for arranged window cards in Overview,
/// avoiding the top bar, search bar, workspace strip, mode switcher, and dock.
pub fn overview_windows_area(output_w: f32, output_h: f32) -> Rect {
    let side_margin = (output_w * 0.055).clamp(40.0, 96.0);
    let top = 236.0_f32.min((output_h * 0.30).max(120.0));
    let bottom = (output_h - 196.0).max(top + 80.0);
    Rect::new(
        side_margin,
        top,
        (output_w - 2.0 * side_margin).max(80.0),
        (bottom - top).max(80.0),
    )
}

/// Premultiplied RGBA8 thumbnail pixels produced by the compositor's offscreen renderer.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RgbaThumb {
    pub width: u32,
    pub height: u32,
    pub rgba: Vec<u8>,
}

impl RgbaThumb {
    pub fn to_slint_image(&self) -> Image {
        let needed = (self.width as usize)
            .saturating_mul(self.height as usize)
            .saturating_mul(4);
        if self.width == 0 || self.height == 0 || self.rgba.len() < needed {
            return Image::default();
        }
        let buf = SharedPixelBuffer::<Rgba8Pixel>::clone_from_slice(
            &self.rgba[..needed],
            self.width,
            self.height,
        );
        Image::from_rgba8_premultiplied(buf)
    }
}

/// Snapshot of one active-workspace window passed into `OverviewLayer::sync_windows`.
#[derive(Debug, Clone, PartialEq)]
pub struct OverviewWindowInput {
    pub id: u64,
    pub app_id: String,
    pub title: String,
    /// Frame size `(w, h)` in logical pixels (used by `arrange()` to preserve aspect ratio).
    pub size: (f32, f32),
}

/// Snapshot of one workspace entry for the overview workspace strip.
#[derive(Debug, Clone)]
pub struct WorkspaceStripEntry {
    /// 1-based workspace number.
    pub workspace: u32,
    pub window_count: usize,
    pub thumb: Option<RgbaThumb>,
}

/// Hit-test result against the horizontal workspace strip in Overview.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum WorkspaceStripHit {
    None,
    /// 1-based workspace number.
    Workspace(u32),
    AddWorkspace,
}

/// Computes the exact rectangle of each workspace thumbnail and optional "+" button in Overview
/// (matching `ui/overview.slint`).
pub fn workspace_strip_rects(output_w: f32, ws_count: usize) -> (Vec<RectF>, Option<RectF>) {
    let n = ws_count.clamp(1, MAX_WORKSPACES as usize);
    let has_add = n < MAX_WORKSPACES as usize;
    let total_items = n + usize::from(has_add);
    let gaps = total_items.saturating_sub(1) as f32 * WS_STRIP_GAP;
    let strip_w = n as f32 * WS_THUMB_W + if has_add { WS_ADD_W } else { 0.0 } + gaps;
    let start_x = (output_w - strip_w) * 0.5;

    let mut thumbs = Vec::with_capacity(n);
    for i in 0..n {
        let x = start_x + i as f32 * (WS_THUMB_W + WS_STRIP_GAP);
        thumbs.push(RectF::new(x, WS_STRIP_Y, WS_THUMB_W, WS_THUMB_H));
    }
    let add = has_add.then(|| {
        let x = start_x + n as f32 * (WS_THUMB_W + WS_STRIP_GAP);
        RectF::new(x, WS_STRIP_Y, WS_ADD_W, WS_THUMB_H)
    });
    (thumbs, add)
}

/// Hit-tests `(x, y)` in output-local logical coordinates against the workspace strip.
pub fn hit_test_workspace_strip(output_w: f32, ws_count: usize, x: f32, y: f32) -> WorkspaceStripHit {
    let (thumbs, add) = workspace_strip_rects(output_w, ws_count);
    for (i, r) in thumbs.iter().enumerate() {
        if r.contains(x, y) {
            return WorkspaceStripHit::Workspace((i + 1) as u32);
        }
    }
    if let Some(add_rect) = add {
        if add_rect.contains(x, y) {
            return WorkspaceStripHit::AddWorkspace;
        }
    }
    WorkspaceStripHit::None
}

/// Visual rectangle of a window currently being dragged across Overview toward the workspace strip.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct OverviewDragVisual {
    pub window_id: u64,
    pub rect: Rect,
    pub alpha: f32,
}

/// Actions emitted by user interactions with the Overview layer.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum OverviewAction {
    ActivateWindow(u64),
    CloseWindow(u64),
    SwitchWorkspace(u32),
    AddWorkspace,
    MoveWindowToWorkspace { window_id: u64, workspace: u32 },
    MoveWindowToNewWorkspace { window_id: u64 },
    LaunchApp {
        id: String,
        exec: Vec<String>,
        terminal: bool,
    },
    ModeChanged(i32),
    Dismiss,
    /// An app tile is being dragged at output-local logical `(x, y)` (the compositor shows the
    /// dock drop slot); `None` when the drag ends.
    AppDragHover(Option<(i32, i32)>),
    /// An app was dropped outside the grid (dock → pin, desktop → shortcut).
    AppDroppedOutside { id: String, x: i32, y: i32 },
    /// Right click on a grid tile (`key`: app id or `folder:<name>`).
    AppContextMenu { key: String, x: i32, y: i32 },
    /// The grid layout (order, folders, seen apps) changed and must be saved.
    SaveAppsLayout(favor_config::Apps),
}

/// What an app-grid context menu entry asks the compositor to do.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum AppMenuEffect {
    Launch { id: String, exec: Vec<String>, terminal: bool },
    TogglePin(String),
    AddToDesktop(String),
    ShowInStore(String),
    /// Settings → Apps with this app's removal to confirm.
    Uninstall(String),
}

/// Apps the user installed (Flatpak, distro boxes, Windows programs) — they can be removed;
/// FavorOS's own and the system's cannot.
fn removable_app(app: &crate::apps::App) -> bool {
    app.id.starts_with("favorbox-")
        || app.exec.iter().any(|e| {
            let base = e.rsplit('/').next().unwrap_or(e);
            matches!(base, "flatpak" | "favor-box" | "favor-win" | "wine" | "wine64")
        })
}

#[derive(Debug, Clone, PartialEq)]
enum AppSrc {
    Grid,
    Folder(String),
}

#[derive(Debug, Clone, Copy, PartialEq)]
enum AppDrop {
    None,
    /// Insert at this slot (counted without the dragged tile).
    Slot(usize),
    /// Onto the item with this index in `grid_items` (folder making / joining).
    Merge(usize),
    Outside,
}

#[derive(Debug, Clone, PartialEq)]
enum AppDrag {
    None,
    Pending { key: String, src: AppSrc, index: usize, sx: f32, sy: f32, right: bool },
    Dragging { key: String, src: AppSrc, index: usize, x: f32, y: f32, drop: AppDrop },
}

#[derive(Debug, Clone)]
struct CardEntry {
    window_id: u64,
    slint_id: i32,
    app_id: String,
    title: String,
    rect: Rect,
}

#[derive(Debug, Clone, Copy)]
enum CardDragState {
    None,
    Pending {
        window_id: u64,
        slint_id: i32,
        start_x: f32,
        start_y: f32,
        base_rect: Rect,
    },
    Dragging {
        window_id: u64,
        start_x: f32,
        start_y: f32,
        cur_x: f32,
        cur_y: f32,
        base_rect: Rect,
        drop_target_ws: Option<u32>,
    },
}

/// Monochrome glyph and gradient pair for an `AppTile` given an app id, icon name, and categories.
pub fn app_tile_style(
    icons: &Icons<'_>,
    id: &str,
    icon_name: &str,
    categories: &[String],
) -> (Image, Color, Color) {
    let rgb = |hex: u32| Color::from_rgb_u8((hex >> 16) as u8, (hex >> 8) as u8, hex as u8);

    for key in [id, icon_name] {
        match key.to_ascii_lowercase().as_str() {
            "favor-files" | "files" => return (icons.get_folder(), rgb(0x38BDF8), rgb(0x2563EB)),
            "favor-store" | "store" => return (icons.get_store(), rgb(0x22D3EE), rgb(0x6366F1)),
            "favor-terminal" | "org.wezfurlong.wezterm" | "wezterm" | "terminal" => {
                return (icons.get_terminal(), rgb(0x334155), rgb(0x0F172A));
            }
            "favor-monitor" | "monitor" => {
                return (icons.get_activity(), rgb(0x34D399), rgb(0x0D9488));
            }
            "favor-firewall" | "firewall" => {
                return (icons.get_shield(), rgb(0x10B981), rgb(0x0EA5E9));
            }
            "favor-settings" | "settings" => {
                return (icons.get_settings(), rgb(0x94A3B8), rgb(0x475569));
            }
            "favor-text" | "text-editor" => {
                return (icons.get_file_text(), rgb(0x60A5FA), rgb(0x2563EB));
            }
            "favor-viewer" | "image-viewer" => {
                return (icons.get_file_image(), rgb(0xF472B6), rgb(0xDB2777));
            }
            "favor-calc" | "calculator" | "org.gnome.calculator" => {
                return (icons.get_grid(), rgb(0xFB923C), rgb(0xEA580C));
            }
            "favor-help" | "help" => return (icons.get_question(), rgb(0xA78BFA), rgb(0x7C3AED)),
            "favor-media" | "media-player" => return (icons.get_music(), rgb(0xA855F7), rgb(0x6D28D9)),
            "favor-pdf" | "pdf-viewer" => return (icons.get_file_pdf(), rgb(0xFB7185), rgb(0xBE123C)),
            "favor-install" | "installer" => {
                return (icons.get_download(), rgb(0x6366F1), rgb(0x4F46E5));
            }
            _ => {}
        }
    }

    let glyph = if categories
        .iter()
        .any(|c| c.eq_ignore_ascii_case("TerminalEmulator"))
        || id.to_ascii_lowercase().contains("term")
    {
        icons.get_terminal()
    } else if categories
        .iter()
        .any(|c| c.eq_ignore_ascii_case("FileManager"))
    {
        icons.get_folder()
    } else if categories
        .iter()
        .any(|c| c.eq_ignore_ascii_case("WebBrowser") || c.eq_ignore_ascii_case("Network"))
    {
        icons.get_globe()
    } else if categories
        .iter()
        .any(|c| c.eq_ignore_ascii_case("AudioVideo") || c.eq_ignore_ascii_case("Audio"))
    {
        icons.get_music()
    } else if categories.iter().any(|c| c.eq_ignore_ascii_case("Game")) {
        icons.get_gamepad()
    } else if categories
        .iter()
        .any(|c| c.eq_ignore_ascii_case("Development"))
    {
        icons.get_file_code()
    } else if categories
        .iter()
        .any(|c| c.eq_ignore_ascii_case("Graphics"))
    {
        icons.get_palette()
    } else if categories
        .iter()
        .any(|c| c.eq_ignore_ascii_case("Office") || c.eq_ignore_ascii_case("TextEditor"))
    {
        icons.get_file_text()
    } else if categories
        .iter()
        .any(|c| c.eq_ignore_ascii_case("Settings") || c.eq_ignore_ascii_case("System"))
    {
        icons.get_settings()
    } else {
        icons.get_apps()
    };

    const PALETTE: [(u32, u32); 8] = [
        (0x6366F1, 0x4F46E5),
        (0x38BDF8, 0x2563EB),
        (0x34D399, 0x059669),
        (0xF59E0B, 0xD97706),
        (0xF472B6, 0xDB2777),
        (0xA78BFA, 0x7C3AED),
        (0x22D3EE, 0x0891B2),
        (0xFB7185, 0xE11D48),
    ];
    let mut hash = 2166136261u32;
    for b in id.as_bytes() {
        hash ^= u32::from(*b);
        hash = hash.wrapping_mul(16777619);
    }
    let (a, b) = PALETTE[(hash as usize) % PALETTE.len()];
    (glyph, rgb(a), rgb(b))
}

#[derive(Debug, Clone)]
enum SlintCallbackEvent {
    Search(String),
    ActivateWindow(i32),
    CloseWindow(i32),
    SwitchWorkspace(i32),
    AddWorkspace,
    Launch(String),
    Dismiss,
    ModeChanged(i32),
    FolderRenamed(String),
    FolderClose,
    OpenFile(i32),
}

/// Embedded Slint `OverviewWindowLayer` supporting GPU (FemtoVG) and software rendering.
pub struct OverviewLayer {
    component: OverviewWindowLayer,
    adapter: Rc<LayerWindowAdapter>,
    slint_events: Rc<RefCell<Vec<SlintCallbackEvent>>>,
    actions: Vec<OverviewAction>,
    logical_size: (u32, u32),
    scale: f32,
    language: String,
    data_dirs: Vec<PathBuf>,
    catalog: Vec<App>,
    filtered_apps: Vec<App>,
    cards: Vec<CardEntry>,
    arranged: Vec<(u64, Rect)>,
    ws_count: usize,
    current_workspace: u32,
    ws_thumbs: HashMap<u32, Image>,
    mode: i32,
    query: String,
    files: crate::file_search::FileSearch,
    file_hits: Vec<crate::file_search::FileHit>,
    favor_root: PathBuf,
    selected_app: usize,
    show_selection: bool,
    progress: f32,
    apps_progress: f32,
    workspace_offset: f32,
    drag: CardDragState,
    apps_cfg: favor_config::Apps,
    grid_items: Vec<GridItem>,
    app_drag: AppDrag,
    open_folder: Option<String>,
    /// Slot the pointer rests over between tiles, and since when (see `REFLOW_DWELL`).
    pending_slot: Option<(usize, std::time::Instant)>,
    /// Window cards and workspace thumbnails, updated row by row: replacing the models on
    /// every thumbnail refresh recreated the items, so hover and clicks jumped off them.
    windows_model: Rc<VecModel<OverviewWindow>>,
    workspaces_model: Rc<VecModel<WorkspaceThumb>>,
    grid_scroll: f32,
    last_pointer: Cell<LogicalPosition>,
    pointer_inside: Cell<bool>,
    sw_buf: Vec<PremultipliedRgbaColor>,
    sw_rgba: Vec<u8>,
}

impl OverviewLayer {
    /// Creates a GPU-accelerated `OverviewWindowLayer` sharing the compositor's EGL context.
    pub fn new_gl(
        display: &EGLDisplay,
        share: &EGLContext,
        logical_w: u32,
        logical_h: u32,
        scale: f32,
        favor_root: &Path,
        settings: &Settings,
    ) -> Result<Self, String> {
        init_platform()?;
        let logical_w = logical_w.max(1);
        let logical_h = logical_h.max(1);
        let scale = sanitize_scale(scale);
        let phys_w = ((logical_w as f32) * scale).round().max(1.0) as u32;
        let phys_h = ((logical_h as f32) * scale).round().max(1.0) as u32;
        let gl = GlLayer::new(display, share, phys_w, phys_h)?;
        let adapter = LayerWindowAdapter::new_gl(gl, scale)?;
        let dirs = apps::data_dirs(&favor_root.join("flatpak"));
        Self::finish_init(adapter, logical_w, logical_h, scale, dirs, settings)
    }

    /// Creates a software-rendered `OverviewWindowLayer` (Pixman fallback and headless tests).
    pub fn new_software(
        logical_w: u32,
        logical_h: u32,
        scale: f32,
        favor_root: &Path,
        settings: &Settings,
    ) -> Result<Self, String> {
        let dirs = apps::data_dirs(&favor_root.join("flatpak"));
        Self::new_software_with_dirs(logical_w, logical_h, scale, dirs, settings)
    }

    /// Creates a software-rendered `OverviewWindowLayer` using explicit application data dirs.
    pub fn new_software_with_dirs(
        logical_w: u32,
        logical_h: u32,
        scale: f32,
        data_dirs: Vec<PathBuf>,
        settings: &Settings,
    ) -> Result<Self, String> {
        init_platform()?;
        let logical_w = logical_w.max(1);
        let logical_h = logical_h.max(1);
        let scale = sanitize_scale(scale);
        let adapter = LayerWindowAdapter::new_software(
            logical_w,
            logical_h,
            scale,
            RepaintBufferType::ReusedBuffer,
        );
        Self::finish_init(adapter, logical_w, logical_h, scale, data_dirs, settings)
    }

    fn finish_init(
        adapter: Rc<LayerWindowAdapter>,
        logical_w: u32,
        logical_h: u32,
        scale: f32,
        data_dirs: Vec<PathBuf>,
        settings: &Settings,
    ) -> Result<Self, String> {
        let component = with_prepared_adapter(adapter.clone(), OverviewWindowLayer::new)
            .map_err(|e| format!("OverviewWindowLayer::new failed: {e}"))?;

        let slint_events = Rc::new(RefCell::new(Vec::new()));
        {
            let q = slint_events.clone();
            component.on_search(move |text| {
                q.borrow_mut().push(SlintCallbackEvent::Search(text.into()));
            });
        }
        {
            let q = slint_events.clone();
            component.on_open_file(move |i| {
                q.borrow_mut().push(SlintCallbackEvent::OpenFile(i));
            });
        }
        {
            let q = slint_events.clone();
            component.on_activate_window(move |id| {
                q.borrow_mut().push(SlintCallbackEvent::ActivateWindow(id));
            });
        }
        {
            let q = slint_events.clone();
            component.on_close_window(move |id| {
                q.borrow_mut().push(SlintCallbackEvent::CloseWindow(id));
            });
        }
        {
            let q = slint_events.clone();
            component.on_switch_workspace(move |idx| {
                q.borrow_mut().push(SlintCallbackEvent::SwitchWorkspace(idx));
            });
        }
        {
            let q = slint_events.clone();
            component.on_add_workspace(move || {
                q.borrow_mut().push(SlintCallbackEvent::AddWorkspace);
            });
        }
        {
            let q = slint_events.clone();
            component.on_launch(move |id| {
                q.borrow_mut().push(SlintCallbackEvent::Launch(id.into()));
            });
        }
        {
            let q = slint_events.clone();
            component.on_dismiss(move || {
                q.borrow_mut().push(SlintCallbackEvent::Dismiss);
            });
        }
        {
            let q = slint_events.clone();
            component.on_mode_changed(move |m| {
                q.borrow_mut().push(SlintCallbackEvent::ModeChanged(m));
            });
        }
        {
            let q = slint_events.clone();
            component.on_folder_renamed(move |n| {
                q.borrow_mut().push(SlintCallbackEvent::FolderRenamed(n.into()));
            });
        }
        {
            let q = slint_events.clone();
            component.on_folder_close(move || {
                q.borrow_mut().push(SlintCallbackEvent::FolderClose);
            });
        }

        component
            .show()
            .map_err(|e| format!("OverviewWindowLayer::show failed: {e}"))?;
        adapter.sync_initial_geometry(logical_w, logical_h, scale);

        let catalog = apps::scan(&data_dirs, &settings.locale.language);
        let mut layer = Self {
            component,
            adapter,
            slint_events,
            actions: Vec::new(),
            logical_size: (logical_w, logical_h),
            scale,
            language: settings.locale.language.clone(),
            data_dirs,
            filtered_apps: catalog.clone(),
            catalog,
            cards: Vec::new(),
            arranged: Vec::new(),
            ws_count: 1,
            current_workspace: 1,
            ws_thumbs: HashMap::new(),
            mode: 0,
            query: String::new(),
            files: crate::file_search::FileSearch::new(crate::file_search::FileSearch::default_roots(
                &favor_config::favor_root(),
                &settings.session.user_name,
            )),
            file_hits: Vec::new(),
            favor_root: favor_config::favor_root(),
            selected_app: 0,
            show_selection: false,
            progress: 0.0,
            apps_progress: 0.0,
            workspace_offset: 0.0,
            drag: CardDragState::None,
            apps_cfg: settings.apps.clone(),
            grid_items: Vec::new(),
            app_drag: AppDrag::None,
            open_folder: None,
            pending_slot: None,
            windows_model: Rc::new(VecModel::default()),
            workspaces_model: Rc::new(VecModel::default()),
            grid_scroll: 0.0,
            last_pointer: Cell::new(LogicalPosition::new(0.0, 0.0)),
            pointer_inside: Cell::new(false),
            sw_buf: Vec::new(),
            sw_rgba: Vec::new(),
        };
        layer.component.set_windows(ModelRc::from(layer.windows_model.clone()));
        layer.component.set_workspaces(ModelRc::from(layer.workspaces_model.clone()));
        layer.apply_settings(settings);
        layer.push_apps_to_slint();
        Ok(layer)
    }

    pub fn logical_size(&self) -> (u32, u32) {
        self.logical_size
    }

    pub fn physical_size(&self) -> (u32, u32) {
        self.adapter.physical_size()
    }

    pub fn mode(&self) -> i32 {
        self.mode
    }

    pub fn query(&self) -> &str {
        &self.query
    }

    pub fn selected_app(&self) -> usize {
        self.selected_app
    }

    pub fn data_dirs(&self) -> &[PathBuf] {
        &self.data_dirs
    }

    pub fn filtered_apps(&self) -> &[App] {
        &self.filtered_apps
    }

    pub fn is_dragging(&self) -> bool {
        matches!(self.drag, CardDragState::Dragging { .. } | CardDragState::Pending { .. })
    }

    pub fn is_actively_dragging(&self) -> bool {
        matches!(self.drag, CardDragState::Dragging { .. })
    }

    /// Arranged target rectangles `(window_id, rect)` in output-local logical coordinates.
    pub fn arranged_windows(&self) -> &[(u64, Rect)] {
        &self.arranged
    }

    /// Returns the arranged target rectangle for `window_id`, if present on the current workspace.
    pub fn window_rect_for(&self, window_id: u64) -> Option<Rect> {
        self.arranged
            .iter()
            .find_map(|&(id, r)| (id == window_id).then_some(r))
    }

    /// Returns visual transform info for the window currently being dragged onto the workspace strip.
    pub fn active_drag_visual(&self) -> Option<OverviewDragVisual> {
        let CardDragState::Dragging {
            window_id,
            start_x,
            start_y,
            cur_x,
            cur_y,
            base_rect,
            ..
        } = self.drag
        else {
            return None;
        };

        // Shrink smoothly as the dragged window approaches the workspace strip.
        let strip_proximity = ((cur_y - 160.0) / 140.0).clamp(0.0, 1.0);
        let drag_scale = 0.36 + 0.52 * strip_proximity;
        let w = (base_rect.w * drag_scale).max(48.0);
        let h = (base_rect.h * drag_scale).max(32.0);
        // Keep the grab point under the pointer while smoothly centering as it shrinks.
        let rel_x = ((start_x - base_rect.x) / base_rect.w.max(1.0)).clamp(0.0, 1.0);
        let rel_y = ((start_y - base_rect.y) / base_rect.h.max(1.0)).clamp(0.0, 1.0);
        let x = cur_x - rel_x * w;
        let y = cur_y - rel_y * h;
        Some(OverviewDragVisual {
            window_id,
            rect: Rect::new(x, y, w, h),
            alpha: 0.92,
        })
    }

    pub fn resize(&mut self, logical_w: u32, logical_h: u32, scale: f32) -> bool {
        let logical_w = logical_w.max(1);
        let logical_h = logical_h.max(1);
        let changed = self
            .adapter
            .set_logical_size_and_scale(logical_w, logical_h, scale);
        self.logical_size = (logical_w, logical_h);
        self.scale = self.adapter.scale_factor();
        if changed {
            self.recompute_card_rects();
        }
        changed
    }

    /// Applies dark mode, accent colour, and animation settings through the shared helper.
    pub fn apply_theme(&mut self, theme: crate::ShellTheme) -> bool {
        let changed = crate::apply_theme_to_global(&self.component.global::<Theme>(), theme);
        if changed {
            self.adapter.request_redraw_now();
        }
        changed
    }

    /// Current `Theme.accent` colour applied to this layer as `[r, g, b]`.
    pub fn theme_accent_rgb(&self) -> [u8; 3] {
        crate::theme_accent_rgb(&self.component.global::<Theme>())
    }

    /// Applies theme, accent, animations, and language from `Settings`.
    pub fn apply_settings(&mut self, settings: &Settings) {
        if self.apps_cfg != settings.apps && matches!(self.app_drag, AppDrag::None) {
            self.apps_cfg = settings.apps.clone();
            self.apply_search_filter();
        }
        favor_ui::apply_language(&settings.locale.language);
        let lang_changed = self.language != settings.locale.language;
        if lang_changed {
            self.language = settings.locale.language.clone();
            self.refresh_catalog();
        }

        let _ = crate::apply_theme_to_global(
            &self.component.global::<Theme>(),
            crate::ShellTheme::from_settings(settings),
        );
        self.adapter.request_redraw_now();
    }

    /// Re-scans installed `.desktop` entries and refreshes the current search query.
    pub fn refresh_catalog(&mut self) {
        self.catalog = apps::scan(&self.data_dirs, &self.language);
        let before = self.apps_cfg.clone();
        app_grid::normalize(&mut self.apps_cfg, &self.catalog);
        app_grid::update_seen(&mut self.apps_cfg, &self.catalog);
        if before != self.apps_cfg {
            self.actions.push(OverviewAction::SaveAppsLayout(self.apps_cfg.clone()));
        }
        self.apply_search_filter();
    }

    /// Resets Overview state when opening in `initial_mode` (`0` = Windows, `1` = Applications).
    pub fn prepare_open(&mut self, initial_mode: i32) {
        self.refresh_catalog();
        self.drag = CardDragState::None;
        self.app_drag = AppDrag::None;
        self.open_folder = None;
        self.grid_scroll = 0.0;
        self.component.set_grid_scroll(0.0);
        self.component.set_drag_active(false);
        self.component.set_folder_open(false);
        self.mode = if initial_mode == 1 { 1 } else { 0 };
        self.apps_progress = if self.mode == 1 { 1.0 } else { 0.0 };
        self.workspace_offset = 0.0;
        self.query.clear();
        self.selected_app = 0;
        self.show_selection = false;
        self.component.set_mode(self.mode);
        self.component.set_apps_progress(self.apps_progress);
        self.component.set_workspace_offset(0.0);
        self.component.set_query(SharedString::new());
        self.component.set_selected_app(0);
        self.component.set_show_selection(false);
        self.component.set_drop_target_workspace(-1);
        self.component.set_dragging_window_id(-1);
        self.files.refresh_if_stale();
        self.apply_search_filter();
        self.component.invoke_focus_search();
        self.adapter.request_redraw_now();
    }

    /// Releases keyboard focus from `SearchField` when Overview closes so Slint stops its cursor
    /// blink timer and the compositor stays at 0 frames in idle.
    pub fn prepare_close(&mut self) {
        self.cancel_drag();
        self.cancel_app_drag();
        self.open_folder = None;
        self.component.set_folder_open(false);
        self.component.invoke_clear_search_focus();
    }

    /// Switches between Windows (`0`) and Applications (`1`) mode programmatically.
    pub fn set_mode(&mut self, mode: i32) {
        let mode = if mode == 1 { 1 } else { 0 };
        if self.mode != mode {
            self.mode = mode;
            self.cancel_drag();
            self.component.set_mode(mode);
            self.adapter.request_redraw_now();
        }
    }

    /// Updates spring open/close progress (`0.0..=1.0`).
    pub fn set_progress(&mut self, progress: f32) {
        let p = progress.clamp(0.0, 1.0);
        if (self.progress - p).abs() > 1e-4 {
            self.progress = p;
            self.component.set_progress(p);
            self.adapter.request_redraw_now();
        }
    }

    /// Updates continuous transition progress between Windows (`0.0`) and Applications grid (`1.0`).
    pub fn set_apps_progress(&mut self, progress: f32) {
        let p = progress.clamp(0.0, 1.0);
        if (self.apps_progress - p).abs() > 1e-4 {
            self.apps_progress = p;
            self.component.set_apps_progress(p);
            self.adapter.request_redraw_now();
        }
    }

    /// Updates horizontal logical pixel offset of window cards during a workspace swipe in Overview.
    pub fn set_workspace_offset(&mut self, offset_px: f32) {
        if (self.workspace_offset - offset_px).abs() > 0.25 {
            self.workspace_offset = offset_px;
            self.component.set_workspace_offset(offset_px);
            self.adapter.request_redraw_now();
        }
    }

    /// Updates arranged window cards for the active workspace.
    pub fn sync_windows(&mut self, windows: &[OverviewWindowInput]) {
        let area = overview_windows_area(self.logical_size.0 as f32, self.logical_size.1 as f32);
        let sizes: Vec<(f32, f32)> = windows.iter().map(|w| w.size).collect();
        let rects = arrange(&sizes, area, OVERVIEW_WINDOW_GAP);

        self.cards.clear();
        self.arranged.clear();
        for (idx, (w, r)) in windows.iter().zip(rects).enumerate() {
            let slint_id = (idx as i32) + 1;
            self.cards.push(CardEntry {
                window_id: w.id,
                slint_id,
                app_id: w.app_id.clone(),
                title: w.title.clone(),
                rect: r,
            });
            self.arranged.push((w.id, r));
        }

        // Cancel drag if the dragged window closed or moved away.
        if let CardDragState::Pending { window_id, .. } | CardDragState::Dragging { window_id, .. } =
            self.drag
        {
            if !self.cards.iter().any(|c| c.window_id == window_id) {
                self.cancel_drag();
            }
        }

        self.push_windows_to_slint();
        self.adapter.request_redraw_now();
    }

    fn recompute_card_rects(&mut self) {
        if self.cards.is_empty() {
            return;
        }
        let area = overview_windows_area(self.logical_size.0 as f32, self.logical_size.1 as f32);
        let sizes: Vec<(f32, f32)> = self.cards.iter().map(|c| (c.rect.w, c.rect.h)).collect();
        let rects = arrange(&sizes, area, OVERVIEW_WINDOW_GAP);
        self.arranged.clear();
        for (card, r) in self.cards.iter_mut().zip(rects) {
            card.rect = r;
            self.arranged.push((card.window_id, r));
        }
        self.push_windows_to_slint();
    }

    fn push_windows_to_slint(&self) {
        let icons = self.component.global::<Icons>();
        let app_icons = self.component.global::<AppIcons>();
        let model: Vec<OverviewWindow> = self
            .cards
            .iter()
            .map(|c| {
                let matched = apps::for_window(&self.catalog, &c.app_id);
                let cats: &[String] = matched.map(|a| a.categories.as_slice()).unwrap_or(&[]);
                let icon_name = matched.map(|a| a.icon.as_str()).unwrap_or("");
                let (glyph, color_a, color_b) = app_tile_style(&icons, &c.app_id, icon_name, cats);
                let icon = crate::dock::real_app_icon(&app_icons, &self.data_dirs, &c.app_id, icon_name);
                let label = if c.title.is_empty() {
                    matched
                        .map(|a| a.name.as_str())
                        .unwrap_or(c.app_id.as_str())
                } else {
                    c.title.as_str()
                };
                OverviewWindow {
                    id: c.slint_id,
                    title: SharedString::from(label),
                    glyph,
                    icon,
                    color_a,
                    color_b,
                    x: c.rect.x,
                    y: c.rect.y,
                    w: c.rect.w,
                    h: c.rect.h,
                    thumb: Image::default(),
                }
            })
            .collect();
        update_model(&self.windows_model, model);
    }

    /// Updates workspace strip counts, thumbnails, and active workspace (`1`-based).
    pub fn sync_workspaces(&mut self, active_ws_1based: u32, entries: &[WorkspaceStripEntry]) {
        self.ws_count = entries.len().clamp(1, MAX_WORKSPACES as usize);
        self.current_workspace = active_ws_1based.clamp(1, self.ws_count as u32);

        for e in entries {
            if let Some(ref raw) = e.thumb {
                self.ws_thumbs.insert(e.workspace, raw.to_slint_image());
            }
        }
        self.ws_thumbs
            .retain(|&ws, _| ws >= 1 && ws <= self.ws_count as u32);

        let model: Vec<WorkspaceThumb> = entries
            .iter()
            .take(MAX_WORKSPACES as usize)
            .map(|e| WorkspaceThumb {
                windows: e.window_count as i32,
                thumb: self.ws_thumbs.get(&e.workspace).cloned().unwrap_or_default(),
            })
            .collect();
        update_model(&self.workspaces_model, model);
        self.component
            .set_current_workspace(self.current_workspace.saturating_sub(1) as i32);
        self.adapter.request_redraw_now();
    }

    /// Sets fallback wallpaper thumbnail image shown for workspaces without a rendered thumb yet.
    pub fn set_wallpaper_thumb(&mut self, thumb: &RgbaThumb) {
        self.component.set_wallpaper(thumb.to_slint_image());
        self.adapter.request_redraw_now();
    }

    fn apply_search_filter(&mut self) {
        if self.query.trim().is_empty() {
            self.grid_items = app_grid::build(&self.apps_cfg, &self.catalog);
            self.filtered_apps = self
                .grid_items
                .iter()
                .filter_map(|i| match i {
                    GridItem::App(a) => Some(a.clone()),
                    GridItem::Folder { .. } => None,
                })
                .collect();
        } else {
            let matches = apps::search(&self.catalog, &self.query);
            self.filtered_apps = matches.into_iter().cloned().collect();
            self.grid_items = self.filtered_apps.iter().cloned().map(GridItem::App).collect();
        }
        if self.grid_items.is_empty() {
            self.selected_app = 0;
        } else if self.selected_app >= self.grid_items.len() {
            self.selected_app = self.grid_items.len() - 1;
        }
        self.component.set_selected_app(self.selected_app as i32);
        self.component.set_show_selection(self.show_selection);
        self.push_apps_to_slint();
        self.push_folder_to_slint();
        self.push_files_to_slint();
    }

    fn push_files_to_slint(&mut self) {
        self.file_hits = if self.query.trim().is_empty() { Vec::new() } else { self.files.search(&self.query) };
        let rows: Vec<FileResult> = self
            .file_hits
            .iter()
            .map(|h| FileResult {
                name: h.name.as_str().into(),
                folder: crate::file_search::display_parent(h, &self.favor_root).into(),
                is_dir: h.is_dir,
                kind: file_kind(&h.path).into(),
            })
            .collect();
        // Without app matches, Enter opens the first file.
        self.component.set_selected_file(if self.grid_items.is_empty() && !rows.is_empty() { 0 } else { -1 });
        self.component.set_files(slint::ModelRc::new(slint::VecModel::from(rows)));
    }

    fn open_file(&mut self, index: usize) {
        let Some(hit) = self.file_hits.get(index) else { return };
        let (prog, args) = crate::file_search::open_command(hit);
        let mut exec = vec![prog];
        exec.extend(args);
        self.actions.push(OverviewAction::LaunchApp { id: String::new(), exec, terminal: false });
    }

    fn launcher_app(&self, item: &GridItem, slot: usize) -> LauncherApp {
        let icons = self.component.global::<Icons>();
        let app_icons = self.component.global::<AppIcons>();
        match item {
            GridItem::App(a) => {
                let (glyph, color_a, color_b) = app_tile_style(&icons, &a.id, &a.icon, &a.categories);
                LauncherApp {
                    id: SharedString::from(a.id.as_str()),
                    title: SharedString::from(a.name.as_str()),
                    glyph,
                    icon: crate::dock::real_app_icon(&app_icons, &self.data_dirs, &a.id, &a.icon),
                    color_a,
                    color_b,
                    kind: 0,
                    minis: ModelRc::default(),
                    is_new: app_grid::is_new(&self.apps_cfg, &a.id),
                    slot: slot as i32,
                    hidden: false,
                    drop_hover: false,
                }
            }
            GridItem::Folder { name, apps: members } => {
                let minis: Vec<Image> = members
                    .iter()
                    .take(4)
                    .map(|a| crate::dock::real_app_icon(&app_icons, &self.data_dirs, &a.id, &a.icon))
                    .collect();
                LauncherApp {
                    id: SharedString::from(item.key().as_str()),
                    title: SharedString::from(name.as_str()),
                    glyph: Image::default(),
                    icon: Image::default(),
                    color_a: Color::from_rgb_u8(0x33, 0x41, 0x55),
                    color_b: Color::from_rgb_u8(0x0F, 0x17, 0x2A),
                    kind: 1,
                    minis: ModelRc::new(VecModel::from(minis)),
                    is_new: members.iter().any(|a| app_grid::is_new(&self.apps_cfg, &a.id)),
                    slot: slot as i32,
                    hidden: false,
                    drop_hover: false,
                }
            }
        }
    }

    /// Display slots: the dragged tile leaves its cell; while hovering a gap the neighbours
    /// slide apart to open it.
    fn display_slots(&self) -> Vec<usize> {
        let n = self.grid_items.len();
        let (dragged, drop) = match &self.app_drag {
            AppDrag::Dragging { src: AppSrc::Grid, index, drop, .. } => (Some(*index), *drop),
            AppDrag::Dragging { src: AppSrc::Folder(_), drop, .. } if self.open_folder.is_none() => (None, *drop),
            _ => (None, AppDrop::None),
        };
        let mut slots = vec![0; n];
        let mut next = 0;
        for (i, slot) in slots.iter_mut().enumerate() {
            if Some(i) == dragged {
                *slot = i; // hidden anyway
                continue;
            }
            if let AppDrop::Slot(s) = drop {
                if next == s {
                    next += 1;
                }
            } else if let Some(d) = dragged {
                if next == d {
                    next += 1; // keep the hole where the tile was lifted from
                }
            }
            *slot = next;
            next += 1;
        }
        slots
    }

    fn push_apps_to_slint(&self) {
        let slots = self.display_slots();
        let (dragged, merge) = match &self.app_drag {
            AppDrag::Dragging { src: AppSrc::Grid, index, drop, .. } => {
                (Some(*index), if let AppDrop::Merge(m) = drop { Some(*m) } else { None })
            }
            AppDrag::Dragging { drop: AppDrop::Merge(m), .. } => (None, Some(*m)),
            _ => (None, None),
        };
        let model: Vec<LauncherApp> = self
            .grid_items
            .iter()
            .enumerate()
            .map(|(i, item)| {
                let mut a = self.launcher_app(item, slots[i]);
                a.hidden = Some(i) == dragged;
                a.drop_hover = Some(i) == merge;
                a
            })
            .collect();
        self.component.set_apps(ModelRc::new(VecModel::from(model)));
    }

    fn folder_members(&self) -> Vec<App> {
        let Some(name) = &self.open_folder else { return Vec::new() };
        self.grid_items
            .iter()
            .find_map(|i| match i {
                GridItem::Folder { name: n, apps } if n == name => Some(apps.clone()),
                _ => None,
            })
            .unwrap_or_default()
    }

    fn push_folder_to_slint(&self) {
        let Some(name) = self.open_folder.clone() else {
            self.component.set_folder_open(false);
            return;
        };
        let members = self.folder_members();
        if members.is_empty() {
            self.component.set_folder_open(false);
            return;
        }
        let (dragged, slot_drop) = match &self.app_drag {
            AppDrag::Dragging { src: AppSrc::Folder(_), index, drop, .. } => {
                (Some(*index), if let AppDrop::Slot(s) = drop { Some(*s) } else { None })
            }
            _ => (None, None),
        };
        let mut next = 0;
        let model: Vec<LauncherApp> = members
            .iter()
            .enumerate()
            .map(|(i, a)| {
                let slot = if Some(i) == dragged {
                    i
                } else {
                    if Some(next) == slot_drop || (slot_drop.is_none() && Some(next) == dragged) {
                        next += 1;
                    }
                    next += 1;
                    next - 1
                };
                let mut l = self.launcher_app(&GridItem::App(a.clone()), slot);
                l.hidden = Some(i) == dragged;
                l
            })
            .collect();
        self.component.set_folder_name(SharedString::from(name.as_str()));
        self.component.set_folder_apps(ModelRc::new(VecModel::from(model)));
        self.component.set_folder_open(true);
    }

    fn grid_rect(&self) -> Rect {
        let (w, h) = (self.logical_size.0 as f32, self.logical_size.1 as f32);
        let gw = (w - 120.0).min(7.0 * CELL_W).max(CELL_W);
        Rect::new((w - gw) / 2.0, GRID_TOP, gw, (h - 260.0).max(CELL_H))
    }

    fn slot_rect(&self, slot: usize) -> Rect {
        let g = self.grid_rect();
        let cols = self.app_grid_columns();
        Rect::new(
            g.x + (slot % cols) as f32 * CELL_W + 8.0,
            g.y + (slot / cols) as f32 * CELL_H - self.grid_scroll,
            ITEM_W,
            ITEM_H,
        )
    }

    /// Tile index under `(x, y)` in the grid (by displayed slot).
    fn grid_item_at(&self, x: f32, y: f32) -> Option<usize> {
        if !self.grid_rect().contains(x, y) {
            return None;
        }
        let slots = self.display_slots();
        (0..self.grid_items.len()).find(|i| self.slot_rect(slots[*i]).contains(x, y))
    }

    fn folder_panel(&self) -> Option<(Rect, usize)> {
        self.open_folder.as_ref()?;
        let n = self.folder_members().len().max(1);
        let cols = n.clamp(1, 4);
        let rows = n.div_ceil(cols);
        let (w, h) = (self.logical_size.0 as f32, self.logical_size.1 as f32);
        let pw = cols as f32 * CELL_W + 48.0;
        let ph = 70.0 + rows as f32 * CELL_H + 24.0;
        Some((Rect::new((w - pw) / 2.0, (h - ph) / 2.0 - 20.0, pw, ph), cols))
    }

    fn folder_slot_rect(&self, slot: usize) -> Option<Rect> {
        let (p, cols) = self.folder_panel()?;
        Some(Rect::new(p.x + 24.0 + (slot % cols) as f32 * CELL_W + 8.0, p.y + 70.0 + (slot / cols) as f32 * CELL_H, ITEM_W, ITEM_H))
    }

    fn folder_item_at(&self, x: f32, y: f32) -> Option<usize> {
        (0..self.folder_members().len()).find(|i| self.folder_slot_rect(*i).is_some_and(|r| r.contains(x, y)))
    }

    fn apps_grid_active(&self) -> bool {
        self.mode == 1 && self.apps_progress > 0.5 && matches!(self.drag, CardDragState::None)
    }

    /// True while a lifted app hovers outside the grid: the backdrop clears so the dock and the
    /// desktop underneath are visible.
    pub fn drag_reveals_desktop(&self) -> bool {
        matches!(self.app_drag, AppDrag::Dragging { drop: AppDrop::Outside, .. })
    }

    /// True while an app tile is lifted: the compositor routes all pointer input here.
    pub fn is_app_dragging(&self) -> bool {
        matches!(self.app_drag, AppDrag::Dragging { .. })
    }

    fn cancel_app_drag(&mut self) {
        if !matches!(self.app_drag, AppDrag::None) {
            let was = self.is_app_dragging();
            self.app_drag = AppDrag::None;
            self.component.set_drag_active(false);
            if was {
                self.actions.push(OverviewAction::AppDragHover(None));
            }
            self.push_apps_to_slint();
            self.push_folder_to_slint();
            self.adapter.request_redraw_now();
        }
    }

    fn save_layout(&mut self) {
        app_grid::normalize(&mut self.apps_cfg, &self.catalog);
        self.actions.push(OverviewAction::SaveAppsLayout(self.apps_cfg.clone()));
        self.apply_search_filter();
        if self.open_folder.as_ref().is_some_and(|n| !self.apps_cfg.folders.iter().any(|f| &f.name == n)) {
            self.open_folder = None;
            self.push_folder_to_slint();
        }
        self.adapter.request_redraw_now();
    }

    fn launch_app(&mut self, app: &App) {
        if app_grid::mark_seen(&mut self.apps_cfg, &app.id) {
            self.actions.push(OverviewAction::SaveAppsLayout(self.apps_cfg.clone()));
        }
        self.actions.push(OverviewAction::LaunchApp {
            id: app.id.clone(),
            exec: app.exec.clone(),
            terminal: app.terminal,
        });
    }

    fn open_folder_named(&mut self, name: &str) {
        self.open_folder = Some(name.to_string());
        self.push_folder_to_slint();
        self.adapter.request_redraw_now();
    }

    fn close_folder(&mut self) {
        if self.open_folder.take().is_some() {
            self.component.set_folder_open(false);
            self.adapter.request_redraw_now();
        }
    }

    fn activate_item(&mut self, index: usize) {
        match self.grid_items.get(index).cloned() {
            Some(GridItem::App(a)) => self.launch_app(&a),
            Some(GridItem::Folder { name, .. }) => self.open_folder_named(&name),
            None => {}
        }
    }

    /// Drag key → app id (`None` for folders).
    fn dragged_app_id(key: &str) -> Option<String> {
        (!key.starts_with(app_grid::FOLDER_PREFIX)).then(|| key.to_string())
    }

    fn update_app_drag(&mut self, x: f32, y: f32) {
        let AppDrag::Dragging { key, src, index, .. } = self.app_drag.clone() else { return };
        let searching = !self.query.trim().is_empty();
        // Leaving the open folder panel closes it (GNOME): the app can then go anywhere.
        if let AppSrc::Folder(_) = src {
            if let Some((panel, _)) = self.folder_panel() {
                if !panel.contains(x, y) {
                    self.close_folder();
                }
            }
        }
        let drop = if let (AppSrc::Folder(_), Some(_)) = (&src, &self.open_folder) {
            // Reordering inside the open folder.
            match self.folder_item_at(x, y) {
                Some(i) => AppDrop::Slot(i),
                None => AppDrop::None,
            }
        } else if self.grid_rect().contains(x, y) && !searching {
            // Hit-testing uses the resting layout (tile i in slot i, the lifted tile's hole kept),
            // not the reflowed one: a tile that slid aside to make room would otherwise run away
            // from the pointer and never take a drop.
            let over = (0..self.grid_items.len()).find(|i| {
                let from_grid = matches!(src, AppSrc::Grid) && *i == index;
                if from_grid {
                    return false;
                }
                let r = self.slot_rect(*i);
                x >= r.x + MERGE_INSET && x <= r.x + r.w - MERGE_INSET && y >= r.y && y <= r.y + r.h - MERGE_INSET
            });
            let is_app = Self::dragged_app_id(&key).is_some();
            match over {
                // Over a tile: a folder with it (or into that folder); the grid stays put.
                Some(i) if is_app => {
                    self.pending_slot = None;
                    AppDrop::Merge(i)
                }
                _ => {
                    let g = self.grid_rect();
                    let cols = self.app_grid_columns();
                    let col = (((x - g.x) / CELL_W).floor().max(0.0) as usize).min(cols - 1);
                    let row = ((y - g.y + self.grid_scroll) / CELL_H).floor().max(0.0) as usize;
                    let others = self.grid_items.len() - usize::from(matches!(src, AppSrc::Grid));
                    let s = (row * cols + col).min(others);
                    let current = match &self.app_drag {
                        AppDrag::Dragging { drop, .. } => *drop,
                        _ => AppDrop::None,
                    };
                    // Between tiles: the grid opens a gap once the pointer rests there briefly.
                    match self.pending_slot {
                        _ if current == AppDrop::Slot(s) => AppDrop::Slot(s),
                        Some((ps, t)) if ps == s && t.elapsed() >= REFLOW_DWELL => {
                            self.pending_slot = None;
                            AppDrop::Slot(s)
                        }
                        Some((ps, _)) if ps == s => match current {
                            AppDrop::Slot(_) => current,
                            _ => AppDrop::None,
                        },
                        _ => {
                            self.pending_slot = Some((s, std::time::Instant::now()));
                            match current {
                                AppDrop::Slot(_) => current,
                                _ => AppDrop::None,
                            }
                        }
                    }
                }
            }
        } else if self.grid_rect().contains(x, y) {
            AppDrop::None
        } else {
            AppDrop::Outside
        };
        if let AppDrag::Dragging { x: dx, y: dy, drop: d, .. } = &mut self.app_drag {
            *dx = x;
            *dy = y;
            *d = drop;
        }
        self.component.set_drag_x(x);
        self.component.set_drag_y(y);
        self.component.set_drag_outside(drop == AppDrop::Outside);
        self.actions.push(OverviewAction::AppDragHover(Some((x.round() as i32, y.round() as i32))));
        self.push_apps_to_slint();
        if self.open_folder.is_some() {
            self.push_folder_to_slint();
        }
        self.adapter.request_redraw_now();
    }

    fn finish_app_drag(&mut self) {
        let AppDrag::Dragging { key, src, index, x, y, mut drop } = self.app_drag.clone() else { return };
        // Released while a gap was about to open: that slot is where the user meant.
        if let Some((s, _)) = self.pending_slot.take() {
            if matches!(drop, AppDrop::None | AppDrop::Slot(_)) && self.grid_rect().contains(x, y) {
                drop = AppDrop::Slot(s);
            }
        }
        self.app_drag = AppDrag::None;
        self.component.set_drag_active(false);
        self.actions.push(OverviewAction::AppDragHover(None));
        let app_id = Self::dragged_app_id(&key);
        let folder_name = self.component.get_tr_folder().to_string();
        let mut changed = true;
        match (&src, drop) {
            (_, AppDrop::Outside) => {
                if let Some(id) = app_id {
                    self.actions.push(OverviewAction::AppDroppedOutside { id, x: x.round() as i32, y: y.round() as i32 });
                }
                changed = false;
            }
            (AppSrc::Folder(name), AppDrop::Slot(s)) if self.open_folder.is_some() => {
                app_grid::reorder_in_folder(&mut self.apps_cfg, name, index, s);
            }
            (AppSrc::Grid, AppDrop::Slot(s)) => app_grid::reorder(&mut self.apps_cfg, &self.catalog, index, s),
            (AppSrc::Folder(_), AppDrop::Slot(s)) => {
                if let Some(id) = &app_id {
                    app_grid::remove_from_folder(&mut self.apps_cfg, &self.catalog, id, Some(s));
                }
            }
            (_, AppDrop::Merge(t)) => match (app_id, self.grid_items.get(t).cloned()) {
                (Some(id), Some(GridItem::App(target))) if target.id != id => {
                    let name = app_grid::make_folder(&mut self.apps_cfg, &self.catalog, &id, &target.id, &folder_name);
                    let _ = name;
                }
                (Some(id), Some(GridItem::Folder { name, .. })) => {
                    app_grid::add_to_folder(&mut self.apps_cfg, &self.catalog, &id, &name);
                }
                _ => changed = false,
            },
            _ => changed = false,
        }
        if changed {
            self.save_layout();
        } else {
            self.push_apps_to_slint();
            self.push_folder_to_slint();
            self.adapter.request_redraw_now();
        }
    }

    /// Context menu entries for grid tile `key`; `pinned` says whether the app is in the dock.
    pub fn app_context_menu_items(&self, key: &str, pinned: bool) -> Vec<MenuItem> {
        let icons = self.component.global::<Icons>();
        let c = &self.component;
        let item = |title: SharedString, icon: Image, danger: bool, sep: bool| MenuItem {
            title,
            icon,
            danger,
            separator_before: sep,
            enabled: true,
            ..Default::default()
        };
        if let Some(name) = key.strip_prefix(app_grid::FOLDER_PREFIX) {
            let _ = name;
            return vec![
                item(c.get_tr_open(), icons.get_folder_open(), false, false),
                item(c.get_tr_rename_folder(), icons.get_edit(), false, false),
                item(c.get_tr_dissolve(), icons.get_close(), true, true),
            ];
        }
        let mut v = vec![
            item(c.get_tr_open(), icons.get_external(), false, false),
            if pinned {
                item(c.get_tr_unpin(), icons.get_unpin(), false, false)
            } else {
                item(c.get_tr_pin(), icons.get_pin(), false, false)
            },
            item(c.get_tr_add_desktop(), icons.get_desktop(), false, false),
        ];
        // Folders are made by dropping one app onto another; existing ones are offered here.
        let current = app_grid::folder_of(&self.apps_cfg, key).map(str::to_string);
        for f in self.apps_cfg.folders.iter().filter(|f| Some(&f.name) != current.as_ref()).take(6) {
            v.push(item(c.get_tr_move_to().replace("%1", &f.name).into(), icons.get_folder(), false, false));
        }
        if current.is_some() {
            v.push(item(c.get_tr_remove_folder(), icons.get_minus(), false, false));
        }
        if self.catalog.iter().any(|a| a.id == key && a.exec.iter().any(|e| e.contains("flatpak"))) {
            v.push(item(c.get_tr_show_store(), icons.get_store(), false, true));
        }
        if self.catalog.iter().any(|a| a.id == key && removable_app(a)) {
            v.push(item(c.get_tr_uninstall(), icons.get_trash(), true, true));
        }
        if self.apps_cfg.custom_order {
            v.push(item(c.get_tr_sort_alpha(), icons.get_sort(), false, true));
        }
        v
    }

    /// Applies context menu entry `idx` (same order as `app_context_menu_items`).
    pub fn apply_app_menu(&mut self, key: &str, idx: usize) -> Option<AppMenuEffect> {
        if let Some(name) = key.strip_prefix(app_grid::FOLDER_PREFIX) {
            let name = name.to_string();
            match idx {
                0 => self.open_folder_named(&name),
                1 => {
                    self.component.set_rename_on_open(true);
                    self.open_folder_named(&name);
                }
                2 => {
                    let members: Vec<String> =
                        self.apps_cfg.folders.iter().find(|f| f.name == name).map(|f| f.apps.clone()).unwrap_or_default();
                    for id in members {
                        app_grid::remove_from_folder(&mut self.apps_cfg, &self.catalog, &id, None);
                    }
                    self.save_layout();
                }
                _ => {}
            }
            return None;
        }
        let app = self.catalog.iter().find(|a| a.id == key).cloned()?;
        match idx {
            0 => {
                let _ = app_grid::mark_seen(&mut self.apps_cfg, &app.id);
                return Some(AppMenuEffect::Launch { id: app.id, exec: app.exec, terminal: app.terminal });
            }
            1 => return Some(AppMenuEffect::TogglePin(app.id)),
            2 => return Some(AppMenuEffect::AddToDesktop(app.id)),
            _ => {}
        }
        let current = app_grid::folder_of(&self.apps_cfg, key).map(str::to_string);
        let targets: Vec<String> =
            self.apps_cfg.folders.iter().filter(|f| Some(&f.name) != current.as_ref()).take(6).map(|f| f.name.clone()).collect();
        let mut i = 3;
        if idx < i + targets.len() {
            app_grid::add_to_folder(&mut self.apps_cfg, &self.catalog, &app.id, &targets[idx - i]);
            self.save_layout();
            return None;
        }
        i += targets.len();
        if current.is_some() {
            if idx == i {
                app_grid::remove_from_folder(&mut self.apps_cfg, &self.catalog, &app.id, None);
                self.save_layout();
                return None;
            }
            i += 1;
        }
        if app.exec.iter().any(|e| e.contains("flatpak")) {
            if idx == i {
                return Some(AppMenuEffect::ShowInStore(app.id));
            }
            i += 1;
        }
        if removable_app(&app) {
            if idx == i {
                return Some(AppMenuEffect::Uninstall(app.id));
            }
            i += 1;
        }
        if self.apps_cfg.custom_order && idx == i {
            self.apps_cfg.custom_order = false;
            self.save_layout();
        }
        None
    }

    /// Scrolls the applications grid (wheel / touchpad).
    pub fn on_scroll(&mut self, dy: f32) {
        if !self.apps_grid_active() || self.open_folder.is_some() {
            return;
        }
        let rows = self.grid_items.len().div_ceil(self.app_grid_columns());
        let content = rows as f32 * CELL_H;
        let max = (content - self.grid_rect().h + 20.0).max(0.0);
        let next = (self.grid_scroll - dy).clamp(0.0, max);
        if (next - self.grid_scroll).abs() > 0.1 {
            self.grid_scroll = next;
            self.component.set_grid_scroll(next);
            self.adapter.request_redraw_now();
        }
    }

    fn app_grid_columns(&self) -> usize {
        let grid_w = (self.logical_size.0 as f32 - 120.0).min(7.0 * 132.0);
        ((grid_w / 132.0).floor() as i32).max(1) as usize
    }

    fn cancel_drag(&mut self) {
        if !matches!(self.drag, CardDragState::None) {
            self.drag = CardDragState::None;
            self.component.set_drop_target_workspace(-1);
            self.component.set_dragging_window_id(-1);
            self.adapter.request_redraw_now();
        }
    }

    fn card_close_rect(card: &CardEntry) -> Rect {
        // Matches `WindowCard` close button in `ui/overview.slint` (x: w - 16, y: -12, 28x28).
        Rect::new(card.rect.x + card.rect.w - 16.0, card.rect.y - 12.0, 28.0, 28.0)
    }

    fn card_at(&self, x: f32, y: f32) -> Option<(&CardEntry, bool)> {
        if self.mode != 0 {
            return None;
        }
        for card in self.cards.iter().rev() {
            if Self::card_close_rect(card).contains(x, y) {
                return Some((card, true));
            }
            if card.rect.contains(x, y) {
                return Some((card, false));
            }
        }
        None
    }

    /// Delivers pointer motion in output-local logical coordinates.
    pub fn on_pointer_motion(&mut self, local_x: f32, local_y: f32) {
        let pos = LogicalPosition::new(local_x, local_y);
        self.last_pointer.set(pos);
        self.pointer_inside.set(true);

        // Applications grid: lift a tile after a short move, then follow the pointer.
        match self.app_drag.clone() {
            AppDrag::Pending { key, src, index, sx, sy, right: false } => {
                if ((local_x - sx).powi(2) + (local_y - sy).powi(2)).sqrt() >= DRAG_THRESHOLD_PX {
                    let item = match &src {
                        AppSrc::Grid => self.grid_items.get(index).cloned(),
                        AppSrc::Folder(_) => self.folder_members().get(index).cloned().map(GridItem::App),
                    };
                    if let Some(item) = item {
                        let visual = self.launcher_app(&item, 0);
                        self.component.set_drag_app(visual);
                        self.component.set_drag_active(true);
                        self.app_drag = AppDrag::Dragging { key, src, index, x: local_x, y: local_y, drop: AppDrop::None };
                        self.update_app_drag(local_x, local_y);
                    } else {
                        self.app_drag = AppDrag::None;
                    }
                }
                return;
            }
            AppDrag::Dragging { .. } => {
                self.update_app_drag(local_x, local_y);
                return;
            }
            _ => {}
        }

        match self.drag {
            CardDragState::Pending {
                window_id,
                slint_id,
                start_x,
                start_y,
                base_rect,
            } => {
                let dist = ((local_x - start_x).powi(2) + (local_y - start_y).powi(2)).sqrt();
                if dist >= DRAG_THRESHOLD_PX {
                    let drop_target_ws = match hit_test_workspace_strip(
                        self.logical_size.0 as f32,
                        self.ws_count,
                        local_x,
                        local_y,
                    ) {
                        WorkspaceStripHit::Workspace(ws) => Some(ws),
                        _ => None,
                    };
                    self.drag = CardDragState::Dragging {
                        window_id,
                        start_x,
                        start_y,
                        cur_x: local_x,
                        cur_y: local_y,
                        base_rect,
                        drop_target_ws,
                    };
                    self.component.set_dragging_window_id(slint_id);
                    self.component.set_drop_target_workspace(
                        drop_target_ws.map(|w| w as i32 - 1).unwrap_or(-1),
                    );
                    self.adapter.request_redraw_now();
                }
            }
            CardDragState::Dragging {
                ref mut cur_x,
                ref mut cur_y,
                ref mut drop_target_ws,
                ..
            } => {
                *cur_x = local_x;
                *cur_y = local_y;
                let next_target = match hit_test_workspace_strip(
                    self.logical_size.0 as f32,
                    self.ws_count,
                    local_x,
                    local_y,
                ) {
                    WorkspaceStripHit::Workspace(ws) => Some(ws),
                    _ => None,
                };
                if *drop_target_ws != next_target {
                    *drop_target_ws = next_target;
                    self.component.set_drop_target_workspace(
                        next_target.map(|w| w as i32 - 1).unwrap_or(-1),
                    );
                }
                self.adapter.request_redraw_now();
            }
            CardDragState::None => {}
        }

        let _ = self
            .adapter
            .dispatch_event(WindowEvent::PointerMoved { position: pos });
        self.process_slint_events();
    }

    /// Delivers pointer exit from the overview layer.
    pub fn on_pointer_leave(&mut self) {
        if self.pointer_inside.replace(false) {
            let _ = self.adapter.dispatch_event(WindowEvent::PointerExited);
            self.process_slint_events();
        }
    }

    /// Delivers pointer button press/release (Linux evdev code) at the last pointer position.
    pub fn on_pointer_button(&mut self, evdev_button: u32, pressed: bool) {
        let position = self.last_pointer.get();
        let (x, y) = (position.x, position.y);

        if self.apps_grid_active() && (evdev_button == 0x110 || evdev_button == 0x111) {
            let right = evdev_button == 0x111;
            if pressed {
                if let Some(name) = self.open_folder.clone() {
                    let (panel, _) = self.folder_panel().unwrap_or((Rect::new(0.0, 0.0, 0.0, 0.0), 1));
                    if !panel.contains(x, y) {
                        self.close_folder();
                        return;
                    }
                    if let Some(i) = self.folder_item_at(x, y) {
                        let id = self.folder_members().get(i).map(|a| a.id.clone()).unwrap_or_default();
                        if right {
                            self.actions.push(OverviewAction::AppContextMenu { key: id, x: x as i32, y: y as i32 });
                        } else {
                            self.app_drag = AppDrag::Pending { key: id, src: AppSrc::Folder(name), index: i, sx: x, sy: y, right };
                        }
                        return;
                    }
                } else if let Some(i) = self.grid_item_at(x, y) {
                    let key = self.grid_items[i].key();
                    if right {
                        self.actions.push(OverviewAction::AppContextMenu { key, x: x as i32, y: y as i32 });
                    } else {
                        self.app_drag = AppDrag::Pending { key, src: AppSrc::Grid, index: i, sx: x, sy: y, right };
                    }
                    return;
                }
            } else {
                match self.app_drag.clone() {
                    AppDrag::Pending { src, index, .. } => {
                        self.app_drag = AppDrag::None;
                        match src {
                            AppSrc::Grid => self.activate_item(index),
                            AppSrc::Folder(_) => {
                                if let Some(a) = self.folder_members().get(index).cloned() {
                                    self.launch_app(&a);
                                }
                            }
                        }
                        return;
                    }
                    AppDrag::Dragging { .. } => {
                        self.finish_app_drag();
                        return;
                    }
                    AppDrag::None => {}
                }
            }
        }

        if evdev_button == 0x110 {
            if pressed {
                if let Some((card, is_close)) = self.card_at(x, y) {
                    if !is_close {
                        self.drag = CardDragState::Pending {
                            window_id: card.window_id,
                            slint_id: card.slint_id,
                            start_x: x,
                            start_y: y,
                            base_rect: card.rect,
                        };
                        return;
                    }
                }
            } else {
                match self.drag {
                    CardDragState::Pending { window_id, .. } => {
                        self.drag = CardDragState::None;
                        self.actions.push(OverviewAction::ActivateWindow(window_id));
                        return;
                    }
                    CardDragState::Dragging { window_id, .. } => {
                        let hit = hit_test_workspace_strip(
                            self.logical_size.0 as f32,
                            self.ws_count,
                            x,
                            y,
                        );
                        self.cancel_drag();
                        match hit {
                            WorkspaceStripHit::Workspace(ws) if ws != self.current_workspace => {
                                self.actions.push(OverviewAction::MoveWindowToWorkspace {
                                    window_id,
                                    workspace: ws,
                                });
                            }
                            WorkspaceStripHit::AddWorkspace
                                if (self.ws_count as u32) < MAX_WORKSPACES =>
                            {
                                self.actions
                                    .push(OverviewAction::MoveWindowToNewWorkspace { window_id });
                            }
                            _ => {}
                        }
                        return;
                    }
                    CardDragState::None => {}
                }
            }
        }

        let button = evdev_button_to_slint(evdev_button);
        let event = if pressed {
            WindowEvent::PointerPressed { position, button }
        } else {
            WindowEvent::PointerReleased { position, button }
        };
        let _ = self.adapter.dispatch_event(event);
        self.process_slint_events();
    }

    /// Delivers keyboard input to Overview: immediate typing search, arrow selection, Enter launch,
    /// and Escape dismissal.
    pub fn on_key(
        &mut self,
        keysym: u32,
        utf8: Option<&str>,
        pressed: bool,
        ctrl: bool,
        alt: bool,
        logo: bool,
    ) {
        if !pressed {
            if let Some(text) = xkb_keysym_to_slint_text(keysym, utf8) {
                let _ = self
                    .adapter
                    .dispatch_event(WindowEvent::KeyReleased { text });
                self.process_slint_events();
            }
            return;
        }

        // Renaming a folder: every key goes to its name field (Enter saves, Escape cancels),
        // not to the search or the grid.
        if self.open_folder.is_some() && self.component.get_renaming() {
            if keysym == 0xff1b {
                if let Some(name) = self.open_folder.clone() {
                    self.component.set_folder_name(name.as_str().into());
                }
                self.component.invoke_clear_search_focus();
                self.component.set_renaming(false);
            } else if let Some(text) = xkb_keysym_to_slint_text(keysym, utf8) {
                let _ = self
                    .adapter
                    .dispatch_event(WindowEvent::KeyPressed { text });
            }
            self.process_slint_events();
            self.adapter.request_redraw_now();
            return;
        }

        match keysym {
            // Escape
            0xff1b => {
                if self.is_app_dragging() {
                    self.cancel_app_drag();
                } else if self.open_folder.is_some() {
                    self.close_folder();
                } else if self.is_dragging() {
                    self.cancel_drag();
                } else {
                    self.actions.push(OverviewAction::Dismiss);
                }
                return;
            }
            // Return / KP_Enter
            0xff0d | 0xff8d => {
                if self.grid_items.is_empty() && !self.file_hits.is_empty() {
                    self.open_file(0);
                } else if self.mode == 1 || !self.query.is_empty() {
                    self.activate_item(self.selected_app);
                }
                return;
            }
            // Arrow keys navigate app grid in Applications mode.
            0xff51 | 0xff96 if self.mode == 1 && !self.grid_items.is_empty() => {
                self.selected_app = self.selected_app.saturating_sub(1);
                self.show_selection = true;
                self.component.set_selected_app(self.selected_app as i32);
                self.component.set_show_selection(true);
                self.adapter.request_redraw_now();
                return;
            }
            0xff53 | 0xff98 if self.mode == 1 && !self.grid_items.is_empty() => {
                self.selected_app = (self.selected_app + 1).min(self.grid_items.len() - 1);
                self.show_selection = true;
                self.component.set_selected_app(self.selected_app as i32);
                self.component.set_show_selection(true);
                self.adapter.request_redraw_now();
                return;
            }
            0xff52 | 0xff97 if self.mode == 1 && !self.grid_items.is_empty() => {
                let cols = self.app_grid_columns();
                self.selected_app = self.selected_app.saturating_sub(cols);
                self.show_selection = true;
                self.component.set_selected_app(self.selected_app as i32);
                self.component.set_show_selection(true);
                self.adapter.request_redraw_now();
                return;
            }
            0xff54 | 0xff99 if self.mode == 1 && !self.grid_items.is_empty() => {
                let cols = self.app_grid_columns();
                self.selected_app = (self.selected_app + cols).min(self.grid_items.len() - 1);
                self.show_selection = true;
                self.component.set_selected_app(self.selected_app as i32);
                self.component.set_show_selection(true);
                self.adapter.request_redraw_now();
                return;
            }
            _ => {}
        }

        // Ignore shortcut chords with Alt/Super; allow plain text & Backspace/Delete into search.
        if alt || logo {
            return;
        }
        if ctrl {
            // Allow Ctrl+A / Ctrl+Backspace / Ctrl+U / Ctrl+V etc. into SearchField.
            if let Some(text) = xkb_keysym_to_slint_text(keysym, utf8) {
                self.component.invoke_focus_search();
                let _ = self
                    .adapter
                    .dispatch_event(WindowEvent::KeyPressed { text });
                self.process_slint_events();
            }
            return;
        }

        let Some(text) = xkb_keysym_to_slint_text(keysym, utf8) else {
            return;
        };
        // Ignore pure modifier key presses so holding Shift doesn't trigger anything.
        if matches!(
            keysym,
            0xffe1 | 0xffe2 | 0xffe3 | 0xffe4 | 0xffe9 | 0xffea | 0xfe03 | 0xffeb | 0xffec
        ) {
            return;
        }
        self.component.invoke_focus_search();
        let _ = self
            .adapter
            .dispatch_event(WindowEvent::KeyPressed { text });
        self.process_slint_events();
    }

    fn process_slint_events(&mut self) {
        let events: Vec<SlintCallbackEvent> =
            std::mem::take(&mut *self.slint_events.borrow_mut());
        for ev in events {
            match ev {
                SlintCallbackEvent::Search(new_query) => {
                    self.query = new_query;
                    if !self.query.is_empty() && self.mode != 1 {
                        self.mode = 1;
                        self.component.set_mode(1);
                        self.actions.push(OverviewAction::ModeChanged(1));
                    }
                    self.selected_app = 0;
                    self.show_selection = !self.query.is_empty();
                    self.apply_search_filter();
                    self.adapter.request_redraw_now();
                }
                SlintCallbackEvent::ActivateWindow(slint_id) => {
                    if let Some(card) = self.cards.iter().find(|c| c.slint_id == slint_id) {
                        self.actions.push(OverviewAction::ActivateWindow(card.window_id));
                    }
                }
                SlintCallbackEvent::CloseWindow(slint_id) => {
                    if let Some(card) = self.cards.iter().find(|c| c.slint_id == slint_id) {
                        self.actions.push(OverviewAction::CloseWindow(card.window_id));
                    }
                }
                SlintCallbackEvent::SwitchWorkspace(idx) => {
                    if idx >= 0 {
                        self.actions
                            .push(OverviewAction::SwitchWorkspace(idx as u32 + 1));
                    }
                }
                SlintCallbackEvent::AddWorkspace => {
                    if (self.ws_count as u32) < MAX_WORKSPACES {
                        self.actions.push(OverviewAction::AddWorkspace);
                    }
                }
                SlintCallbackEvent::OpenFile(i) => {
                    self.open_file(i.max(0) as usize);
                }
                SlintCallbackEvent::Launch(app_id) => {
                    if let Some(app) = self
                        .filtered_apps
                        .iter()
                        .chain(self.catalog.iter())
                        .find(|a| a.id == app_id)
                        .cloned()
                    {
                        self.launch_app(&app);
                    }
                }
                SlintCallbackEvent::Dismiss => {
                    self.actions.push(OverviewAction::Dismiss);
                }
                SlintCallbackEvent::FolderRenamed(new) => {
                    if let Some(old) = self.open_folder.clone() {
                        if app_grid::rename_folder(&mut self.apps_cfg, &old, &new) {
                            self.open_folder = Some(new.trim().to_string());
                            self.save_layout();
                        }
                    }
                }
                SlintCallbackEvent::FolderClose => self.close_folder(),
                SlintCallbackEvent::ModeChanged(m) => {
                    let m = if m == 1 { 1 } else { 0 };
                    if self.mode != m {
                        self.mode = m;
                        self.cancel_drag();
                        self.actions.push(OverviewAction::ModeChanged(m));
                        self.adapter.request_redraw_now();
                    }
                }
            }
        }
    }

    /// Drains queued actions produced by pointer/keyboard interaction.
    pub fn take_actions(&mut self) -> Vec<OverviewAction> {
        self.process_slint_events();
        std::mem::take(&mut self.actions)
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

/// Puts `rows` into `model` keeping existing rows (and the Slint items bound to them) where the
/// count is unchanged; only rows that differ are touched.
fn update_model<T: Clone + PartialEq + 'static>(model: &VecModel<T>, rows: Vec<T>) {
    use slint::Model;
    if model.row_count() != rows.len() {
        model.set_vec(rows);
        return;
    }
    for (i, r) in rows.into_iter().enumerate() {
        if model.row_data(i).as_ref() != Some(&r) {
            model.set_row_data(i, r);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::platform::update_timers_and_animations;

    fn inside(r: &Rect, a: &Rect) -> bool {
        r.x >= a.x - 0.01
            && r.y >= a.y - 0.01
            && r.x + r.w <= a.x + a.w + 0.01
            && r.y + r.h <= a.y + a.h + 0.01
    }

    fn overlap(a: &Rect, b: &Rect) -> bool {
        a.x < b.x + b.w - 0.01
            && b.x < a.x + a.w - 0.01
            && a.y < b.y + b.h - 0.01
            && b.y < a.y + a.h - 0.01
    }

    #[test]
    fn single_small_window_is_not_enlarged_and_centred() {
        let area = Rect::new(0.0, 100.0, 1600.0, 700.0);
        let r = arrange(&[(800.0, 500.0)], area, 32.0);
        assert_eq!(r[0].w, 800.0);
        assert_eq!(r[0].h, 500.0);
        assert!((r[0].x - 400.0).abs() < 0.01 && (r[0].y - 200.0).abs() < 0.01);
    }

    #[test]
    fn many_windows_fit_without_overlap_and_keep_aspect() {
        let area = Rect::new(40.0, 160.0, 1840.0, 760.0);
        let sizes: Vec<(f32, f32)> = (0..7)
            .map(|i| (900.0 + 120.0 * i as f32, 600.0 + 40.0 * (i % 3) as f32))
            .collect();
        let r = arrange(&sizes, area, 32.0);
        assert_eq!(r.len(), 7);
        for (i, a) in r.iter().enumerate() {
            assert!(inside(a, &area), "{a:?}");
            assert!(((a.w / a.h) - sizes[i].0 / sizes[i].1).abs() < 0.01);
            for b in &r[i + 1..] {
                assert!(!overlap(a, b), "{a:?} {b:?}");
            }
        }
        // More than one row for seven large windows on a wide screen.
        assert!(r.iter().any(|x| (x.y - r[0].y).abs() > 1.0));
    }

    #[test]
    fn order_is_kept_left_to_right_top_to_bottom() {
        let area = Rect::new(0.0, 0.0, 1000.0, 1000.0);
        let r = arrange(&[(500.0, 500.0); 4], area, 20.0);
        assert!(r[0].x < r[1].x);
        assert!(r[2].y > r[0].y);
    }

    #[test]
    fn empty_input() {
        assert!(arrange(&[], Rect::new(0.0, 0.0, 10.0, 10.0), 4.0).is_empty());
    }

    #[test]
    fn workspace_strip_hit_test_matches_layout_and_caps_at_9() {
        let (thumbs, add) = workspace_strip_rects(1440.0, 4);
        assert_eq!(thumbs.len(), 4);
        let add_r = add.expect("+ button present below 9 workspaces");
        assert_eq!(
            hit_test_workspace_strip(1440.0, 4, thumbs[0].x + 20.0, thumbs[0].y + 20.0),
            WorkspaceStripHit::Workspace(1)
        );
        assert_eq!(
            hit_test_workspace_strip(1440.0, 4, thumbs[2].x + 20.0, thumbs[2].y + 20.0),
            WorkspaceStripHit::Workspace(3)
        );
        assert_eq!(
            hit_test_workspace_strip(1440.0, 4, add_r.x + 10.0, add_r.y + 10.0),
            WorkspaceStripHit::AddWorkspace
        );

        let (thumbs9, add9) = workspace_strip_rects(1920.0, 9);
        assert_eq!(thumbs9.len(), 9);
        assert!(add9.is_none(), "+ button hidden at 9 workspaces");
    }

    #[test]
    fn overview_layer_typing_searches_apps_arrows_select_enter_launches_and_drag_moves_window() {
        let tmp = std::env::temp_dir().join(format!("favor-overview-test-{}", std::process::id()));
        let apps_dir = tmp.join("applications");
        std::fs::create_dir_all(&apps_dir).unwrap();
        std::fs::write(
            apps_dir.join("org.gnome.Calculator.desktop"),
            "[Desktop Entry]\nType=Application\nName=Calculator\nExec=gnome-calculator\n",
        )
        .unwrap();
        std::fs::write(
            apps_dir.join("org.wezfurlong.wezterm.desktop"),
            "[Desktop Entry]\nType=Application\nName=WezTerm\nGenericName=Terminal\nExec=wezterm-gui start\n",
        )
        .unwrap();

        let mut settings = Settings::default();
        settings.appearance.animations = false;
        settings.locale.language = "en".into();

        let mut ov = OverviewLayer::new_software_with_dirs(1280, 800, 1.0, vec![tmp.clone()], &settings)
            .expect("create OverviewLayer");
        ov.prepare_open(0);
        ov.set_progress(1.0);
        ov.sync_workspaces(
            1,
            &[
                WorkspaceStripEntry { workspace: 1, window_count: 2, thumb: None },
                WorkspaceStripEntry { workspace: 2, window_count: 0, thumb: None },
            ],
        );
        ov.sync_windows(&[
            OverviewWindowInput {
                id: 10,
                app_id: "favor-files".into(),
                title: "Files".into(),
                size: (800.0, 500.0),
            },
            OverviewWindowInput {
                id: 20,
                app_id: "wezterm".into(),
                title: "Terminal".into(),
                size: (700.0, 450.0),
            },
        ]);
        update_timers_and_animations();
        assert!(ov.render_software_if_needed().is_some());
        // Idle check: second pass renders 0 frames.
        update_timers_and_animations();
        assert!(ov.render_software_if_needed().is_none());

        // Drag window 10 onto workspace 2 thumbnail.
        let r10 = ov.window_rect_for(10).expect("window 10 rect");
        let (ws_rects, _) = workspace_strip_rects(1280.0, 2);
        ov.on_pointer_motion(r10.x + r10.w * 0.5, r10.y + r10.h * 0.5);
        ov.on_pointer_button(0x110, true);
        ov.on_pointer_motion(ws_rects[1].x + 30.0, ws_rects[1].y + 30.0);
        assert!(ov.is_actively_dragging());
        assert_eq!(ov.active_drag_visual().map(|v| v.window_id), Some(10));
        ov.on_pointer_button(0x110, false);
        let acts: Vec<OverviewAction> =
            ov.take_actions().into_iter().filter(|a| !matches!(a, OverviewAction::SaveAppsLayout(_))).collect();
        assert_eq!(
            acts,
            vec![OverviewAction::MoveWindowToWorkspace {
                window_id: 10,
                workspace: 2,
            }]
        );

        // Typing immediately switches to Applications mode and filters via apps::search.
        ov.on_key(0x0063, Some("c"), true, false, false, false);
        ov.on_key(0x0063, Some("c"), false, false, false, false);
        ov.on_key(0x0061, Some("a"), true, false, false, false);
        ov.on_key(0x0061, Some("a"), false, false, false, false);
        assert_eq!(ov.mode(), 1);
        assert_eq!(ov.query(), "ca");
        assert_eq!(ov.filtered_apps().len(), 1);
        assert_eq!(ov.filtered_apps()[0].id, "org.gnome.Calculator");

        // Enter launches the first matched app.
        let _ = ov.take_actions();
        ov.on_key(0xff0d, None, true, false, false, false);
        assert_eq!(
            ov.take_actions(),
            vec![OverviewAction::LaunchApp {
                id: "org.gnome.Calculator".into(),
                exec: vec!["gnome-calculator".into()],
                terminal: false,
            }]
        );

        // Clear query and verify arrow navigation across apps.
        ov.prepare_open(1);
        assert_eq!(ov.filtered_apps().len(), 2);
        assert_eq!(ov.selected_app(), 0);
        ov.on_key(0xff53, None, true, false, false, false); // RightArrow
        assert_eq!(ov.selected_app(), 1);
        ov.on_key(0xff51, None, true, false, false, false); // LeftArrow
        assert_eq!(ov.selected_app(), 0);

        let _ = std::fs::remove_dir_all(&tmp);
    }

    fn icon_center(ov: &OverviewLayer, index: usize) -> (f32, f32) {
        let r = ov.slot_rect(ov.display_slots()[index]);
        (r.x + r.w / 2.0, r.y + 46.0)
    }

    fn only(ov: &mut OverviewLayer, f: impl Fn(&OverviewAction) -> bool) -> Vec<OverviewAction> {
        ov.take_actions().into_iter().filter(|a| f(a)).collect()
    }

    #[test]
    fn app_grid_click_drag_into_folder_reorder_and_drop_outside() {
        let tmp = std::env::temp_dir().join(format!("favor-grid-test-{}", std::process::id()));
        let apps_dir = tmp.join("applications");
        std::fs::create_dir_all(&apps_dir).unwrap();
        for (id, name) in [("a.calc", "Calculator"), ("b.files", "Files"), ("c.term", "Terminal"), ("d.zoom", "Zoom")] {
            std::fs::write(apps_dir.join(format!("{id}.desktop")), format!("[Desktop Entry]\nType=Application\nName={name}\nExec={id}\n")).unwrap();
        }
        let mut settings = Settings::default();
        settings.appearance.animations = false;
        settings.locale.language = "en".into();
        let mut ov = OverviewLayer::new_software_with_dirs(1280, 800, 1.0, vec![tmp.clone()], &settings).unwrap();
        ov.prepare_open(1);
        ov.set_progress(1.0);
        ov.set_apps_progress(1.0);
        let _ = ov.take_actions();
        let keys = |ov: &OverviewLayer| ov.grid_items.iter().map(GridItem::key).collect::<Vec<_>>();
        assert_eq!(keys(&ov), vec!["a.calc", "b.files", "c.term", "d.zoom"]);

        // Click launches.
        let (x, y) = icon_center(&ov, 2);
        ov.on_pointer_motion(x, y);
        ov.on_pointer_button(0x110, true);
        ov.on_pointer_button(0x110, false);
        assert!(matches!(only(&mut ov, |a| matches!(a, OverviewAction::LaunchApp { .. }))[..], [OverviewAction::LaunchApp { ref id, .. }] if id == "c.term"));

        // Drag Zoom onto Files' icon → folder in Files' place.
        let (zx, zy) = icon_center(&ov, 3);
        let (fx, fy) = icon_center(&ov, 1);
        ov.on_pointer_motion(zx, zy);
        ov.on_pointer_button(0x110, true);
        ov.on_pointer_motion(zx - 20.0, zy);
        assert!(ov.is_app_dragging());
        ov.on_pointer_motion(fx, fy);
        ov.on_pointer_button(0x110, false);
        assert!(!ov.is_app_dragging());
        let saved = only(&mut ov, |a| matches!(a, OverviewAction::SaveAppsLayout(_)));
        let Some(OverviewAction::SaveAppsLayout(cfg)) = saved.last() else { panic!("layout saved") };
        assert_eq!(cfg.folders.len(), 1);
        assert_eq!(cfg.folders[0].apps, vec!["b.files", "d.zoom"]);
        assert_eq!(keys(&ov), vec!["a.calc", "folder:Folder", "c.term"]);

        // Click on the folder opens it; Escape closes it.
        let (ffx, ffy) = icon_center(&ov, 1);
        ov.on_pointer_motion(ffx, ffy);
        ov.on_pointer_button(0x110, true);
        ov.on_pointer_button(0x110, false);
        assert_eq!(ov.open_folder.as_deref(), Some("Folder"));
        ov.on_key(0xff1b, None, true, false, false, false);
        assert!(ov.open_folder.is_none());

        // Reorder: Calculator to the end (gap after Terminal).
        let (cx, cy) = icon_center(&ov, 0);
        ov.on_pointer_motion(cx, cy);
        ov.on_pointer_button(0x110, true);
        let r = ov.slot_rect(2);
        ov.on_pointer_motion(r.x + r.w - 4.0, r.y + 110.0);
        ov.on_pointer_button(0x110, false);
        assert_eq!(keys(&ov), vec!["folder:Folder", "c.term", "a.calc"]);

        // Dropping outside the grid hands the app to the compositor (dock / desktop).
        let (tx, ty) = icon_center(&ov, 1);
        ov.on_pointer_motion(tx, ty);
        ov.on_pointer_button(0x110, true);
        ov.on_pointer_motion(640.0, 790.0);
        assert!(only(&mut ov, |a| matches!(a, OverviewAction::AppDragHover(Some(_)))).len() >= 1);
        ov.on_pointer_button(0x110, false);
        let out = only(&mut ov, |a| matches!(a, OverviewAction::AppDroppedOutside { .. }));
        assert_eq!(out, vec![OverviewAction::AppDroppedOutside { id: "c.term".into(), x: 640, y: 790 }]);

        // Context menu: «Ungroup folder» puts the apps back.
        let fkey = "folder:Folder";
        assert_eq!(ov.app_context_menu_items(fkey, false).len(), 3);
        assert_eq!(ov.apply_app_menu(fkey, 2), None);
        assert!(ov.apps_cfg.folders.is_empty());
        assert_eq!(ov.apply_app_menu("a.calc", 2), Some(AppMenuEffect::AddToDesktop("a.calc".into())));

        let _ = std::fs::remove_dir_all(&tmp);
    }
}

/// Icon family for an overview file result.
fn file_kind(path: &std::path::Path) -> &'static str {
    let ext = path.extension().and_then(|e| e.to_str()).unwrap_or("").to_ascii_lowercase();
    match ext.as_str() {
        "png" | "jpg" | "jpeg" | "webp" | "gif" | "bmp" | "svg" | "tiff" | "heic" | "avif" => "image",
        "mp4" | "mkv" | "webm" | "avi" | "mov" | "m4v" => "video",
        "mp3" | "flac" | "ogg" | "wav" | "m4a" | "opus" | "aac" => "audio",
        "zip" | "7z" | "rar" | "tar" | "gz" | "xz" | "zst" | "bz2" => "archive",
        "rs" | "py" | "js" | "ts" | "c" | "cpp" | "h" | "sh" | "json" | "toml" | "yaml" | "yml" | "html" | "css" => "code",
        "exe" | "msi" | "bat" | "cmd" => "exe",
        "pdf" => "pdf",
        _ => "doc",
    }
}
