//! Overview (Super): window arrangement (`arrange`), workspace strip, live search over
//! installed `.desktop` applications (`apps::search`), window-card drag-to-workspace,
//! and embedded GPU/software Slint layer (`OverviewLayer`).

use crate::split_select::{Look, Place, Staged};
use crate::ui::StagedCard;
use crate::card_row::{CardMotions, Release};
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
/// Upper edge of the sheet of tablet mode, and of the programs on it.
/// `fastscroll_thumb_height`, and how far from the edge a finger reaches it.
const FAST_THUMB: f32 = 52.0;
const FAST_TOUCH: f32 = 32.0;
const SHEET_TOP: f32 = 46.0;
const SHEET_HEAD: f32 = 92.0;
/// Room above the first row of the sheet and below the last one.
const SHEET_PAD: f32 = 14.0;
const SHEET_END: f32 = 44.0;
/// A program carried this near to the lower edge is over the dock, not over the sheet.
const SHEET_DOCK: f32 = 104.0;
/// Dropping inside a tile (minus this margin on its sides and bottom) makes a folder with it;
/// the strips between tiles reorder.
const MERGE_INSET: f32 = 20.0;
/// The grid opens a gap for a reorder only after the pointer rests between tiles this long.
const REFLOW_DWELL: std::time::Duration = std::time::Duration::from_millis(200);

/// Narrower than this the screen is that of a phone.
const NARROW: f32 = 600.0;

/// The cells of the grid of programs: `k` is the size of what is in them (1: an icon of 64),
/// `label` the height of two lines of a name.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Cells {
    pub k: f32,
    pub w: f32,
    pub h: f32,
    pub label: f32,
    pub columns: usize,
}

/// Room for the icon in a cell; it grows under the pointer.
const ICON_ROOM: f32 = 80.0;
/// Width of a cell for the mouse, and the least one for a finger (names of 14 sp).
const CELL_W: f32 = 132.0;
const TOUCH_CELL_W: f32 = 96.0;

impl Cells {
    /// `room`: the width of the grid; `font`: the size of a name; `elements`: the size chosen in
    /// Settings. A phone has icons of 60 dp, four to six in a row (three when the largest text needs the room), a tablet of 64.
    fn new(room: f32, narrow: bool, compact: bool, touch: bool, elements: f32, font: f32) -> Self {
        let k = elements * if compact { 0.68 } else if narrow { 60.0 / 64.0 } else { 1.0 };
        let least = if narrow { TOUCH_CELL_W * elements } else { CELL_W * k }.max(font * 6.4);
        let columns = (((room + 0.5) / least).floor() as usize).max(1);
        // A sheet and a phone share the whole width; elsewhere the grid stands in the middle.
        let fewest = if room >= 16.0 * font { 4 } else { 3 };
        let columns = if narrow { columns.clamp(fewest, 6) } else { columns };
        let w = if narrow || touch { room / columns as f32 } else { least };
        let label = (font * 2.5).max(28.0 * k).ceil();
        Self { k, w, h: (ICON_ROOM * k + label + 14.0 * k).round(), label, columns }
    }

    /// The tile inside its cell.
    fn item(self) -> (f32, f32) {
        (self.w - 2.0 * self.inset(), ICON_ROOM * self.k + self.label)
    }

    fn inset(self) -> f32 {
        (self.w * 0.06).min(8.0)
    }
}

/// Columns of an open folder with `n` programs.
pub fn folder_columns(w: f32, n: usize) -> usize {
    n.clamp(1, if w < NARROW { 3 } else { 4 })
}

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

/// Share of its own size a window has in the row of tablet mode.
pub const ROW_SCALE: f32 = 0.64;
const ROW_GAP: f32 = 30.0;
/// From the edge of the screen to the button at the end of the row.
const CLEAR_EDGE: f32 = 24.0;

/// The windows of tablet mode in a row, as pages of a book: the first in the middle of the
/// screen, each next one to the left of it. All keep the same scale, so a window is as large
/// beside its neighbour as it was on the screen.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct CardRow {
    pub rects: Vec<Rect>,
    /// How far the row moves to the right to bring each card into the middle.
    pub stops: Vec<f32>,
    /// Lower edge of the tallest card.
    pub bottom: f32,
}

/// `strip`: the desktops are shown above the row.
pub fn arrange_row(sizes: &[(f32, f32)], output: (f32, f32), strip: bool) -> CardRow {
    arrange_row_beside(sizes, output, strip, None)
}

/// `beside`: a program waits at the edge for its partner, the row keeps off it.
fn arrange_row_beside(sizes: &[(f32, f32)], output: (f32, f32), strip: bool, beside: Option<Place>) -> CardRow {
    let (w, h) = output;
    // The name above the card; below it the button and the dock. They grow with the sizes chosen
    // in Settings.
    let elements = crate::elements();
    let words = elements * (1.0 + (crate::text() - 1.0).max(0.0) * 0.6);
    let top = if strip { 192.0 } else { 30.0 } + 64.0 * words;
    let top = top.max(beside.filter(|p| p.upright).map_or(0.0, |p| p.seen + 64.0 * words)).min(h * 0.4);
    let side = beside.filter(|p| !p.upright).map_or(0.0, |p| if p.first { p.seen } else { -p.seen });
    let bottom = (h - 64.0 - 64.0 * elements - 44.0 * words).max(top + 80.0);
    let tallest = sizes.iter().map(|s| s.1).fold(1.0, f32::max);
    let widest = sizes.iter().map(|s| s.0).fold(1.0, f32::max);
    let k = ROW_SCALE.min((bottom - top) / tallest).min(0.78 * (w - side.abs()) / widest);
    let middle = (top + bottom) / 2.0;
    let mut row = CardRow { bottom: middle + tallest * k / 2.0, ..Default::default() };
    let mut center = (w + side) / 2.0;
    for (i, &(cw, ch)) in sizes.iter().enumerate() {
        let (cw, ch) = ((cw * k).max(1.0), (ch * k).max(1.0));
        if let Some(prev) = i.checked_sub(1) {
            center -= sizes[prev].0 * k / 2.0 + ROW_GAP + cw / 2.0;
        }
        row.rects.push(Rect::new(center - cw / 2.0, middle - ch / 2.0, cw, ch));
        row.stops.push((w + side) / 2.0 - center);
    }
    row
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
#[derive(Debug, Clone, PartialEq)]
pub enum OverviewAction {
    /// The program that waits for its partner goes back into the row.
    CancelSplit,
    ActivateWindow(u64),
    CloseWindow(u64),
    /// Tablet mode: a screenshot of the program in the middle, whose card is at `card`.
    ShotWindow { window_id: u64, card: Rect },
    /// Tablet mode: the chip above a card was touched, or the card was held; the menu goes to `(x, y)`.
    CardMenu { window_id: u64, x: i32, y: i32 },
    SwitchWorkspace(u32),
    AddWorkspace,
    MoveWindowToWorkspace { window_id: u64, workspace: u32 },
    MoveWindowToNewWorkspace { window_id: u64 },
    /// Tablet mode: the card was dropped at a side, the program takes that half.
    SplitWindow { window_id: u64, first: bool },
    LaunchApp {
        id: String,
        exec: Vec<String>,
        terminal: bool,
        /// Its icon as it is seen (output-local), when it has one.
        from: Option<RectF>,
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
    /// The power button of the «Компакт» menu.
    PowerMenu,
}

/// What an app-grid context menu entry asks the compositor to do.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum AppMenuEffect {
    Launch { id: String, exec: Vec<String>, terminal: bool },
    TogglePin(String),
    AddToDesktop(String),
    ShowInStore(String),
    /// Its page in Settings.
    Info(String),
    /// Settings → Apps with this app's removal to confirm.
    Uninstall(String),
}

/// Apps the user installed (Flatpak, distro boxes, Windows programs) — they can be removed;
/// FavorOS's own and the system's cannot.
fn removable_app(app: &crate::apps::App) -> bool {
    removable(&app.id, &app.exec)
}

/// A program the person installed can be taken off again; those of the system stay.
pub fn removable(id: &str, exec: &[String]) -> bool {
    id.starts_with("favorbox-")
        || exec.iter().any(|e| {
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
    /// Of the window itself.
    size: (f32, f32),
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
        at: std::time::Instant,
    },
    /// Tablet mode: the card follows the finger up (closes) or a little down (opens).
    Swipe {
        window_id: u64,
        start_y: f32,
        base: Rect,
        speed: SwipeSpeed,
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

/// Vertical speed of a swipe over its last moments, px per ms (up is negative).
#[derive(Debug, Clone, Copy)]
struct SwipeSpeed {
    y: f32,
    at: std::time::Instant,
    v: f32,
}

impl SwipeSpeed {
    fn new(y: f32, at: std::time::Instant) -> Self {
        Self { y, at, v: 0.0 }
    }

    fn follow(&mut self, y: f32, now: std::time::Instant) {
        let ms = now.duration_since(self.at).as_secs_f32() * 1000.0;
        if ms < 1.0 {
            return;
        }
        let k = 1.0 - (-ms / 25.0).exp();
        self.v += ((y - self.y) / ms - self.v) * k;
        (self.y, self.at) = (y, now);
    }

    /// Speed at release: nothing is left of it when the finger rested first.
    fn at_release(&self, now: std::time::Instant) -> f32 {
        if now.duration_since(self.at).as_millis() > 80 { 0.0 } else { self.v }
    }
}

/// A card thrown off the screen; its window is asked to close once the card is gone.
#[derive(Debug, Clone, Copy)]
struct LeavingCard {
    /// It starts this much later (seconds): a wave when all of them leave.
    wait: f32,
    asked: Option<std::time::Instant>,
}

/// How far up a card is out of sight, also when the row is at its smallest.
fn way_out(place: Rect) -> f32 {
    (place.y + place.h) / 0.975 + 40.0
}

/// A window that is still there after this long has a question of its own: its card returns.
const LEAVING_PATIENCE: std::time::Duration = std::time::Duration::from_millis(900);
/// A press this long lifts the card for the desktops instead of swiping it.
const CARD_LIFT: std::time::Duration = std::time::Duration::from_millis(350);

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
            "favor-terminal" | "terminal" => {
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
            "favor-support" => return (icons.get_question(), rgb(0x2DD4BF), rgb(0x0F4C81)),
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
    SplitCancelled,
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
    PowerMenu,
    CloseAll,
    ShotCard,
}

/// Embedded Slint `OverviewWindowLayer` supporting GPU (FemtoVG) and software rendering.
pub struct OverviewLayer {
    component: OverviewWindowLayer,
    adapter: Rc<LayerWindowAdapter>,
    slint_events: Rc<RefCell<Vec<SlintCallbackEvent>>>,
    actions: Vec<OverviewAction>,
    logical_size: (u32, u32),
    /// «Компакт» menu: the bottom edge of its card (above the dock).
    compact: Option<f32>,
    /// Tablet mode: the programs on a sheet pulled up from the bottom edge.
    sheet: bool,
    /// Height of the keyboard on the screen, which lies over the lower part.
    covered: f32,
    /// Tablet mode: where the cards of the row stop, how far it is moved.
    row_stops: Vec<f32>,
    row_scroll: f32,
    scale: f32,
    language: String,
    data_dirs: Vec<PathBuf>,
    catalog: Vec<App>,
    filtered_apps: Vec<App>,
    cards: Vec<CardEntry>,
    arranged: Vec<(u64, Rect)>,
    /// Card rectangles and opacity as shown: they glide to `arranged` when windows come and go.
    shown: HashMap<u64, (Rect, f32)>,
    /// The next window sync places the cards at once (the overview is just opening).
    snap_cards: bool,
    cards_anim_at: Option<std::time::Instant>,
    /// Tablet mode: cards are swiped away.
    swipe_cards: bool,
    leaving: HashMap<u64, LeavingCard>,
    /// The first program of a pair to be, and one that goes back into the row to its place.
    staged: Option<Staged>,
    returning: Option<(u64, usize)>,
    staged_down: bool,
    /// How far the overview is open, also while it is drawn as a sheet.
    open: f32,
    motions: CardMotions,
    /// The chip under the finger, and where it was touched.
    chip_down: Option<(u64, f32, f32)>,
    ws_count: usize,
    current_workspace: u32,
    ws_thumbs: HashMap<u32, Image>,
    mode: i32,
    query: String,
    files: crate::file_search::FileSearch,
    file_hits: Vec<crate::file_search::FileHit>,
    favor_root: PathBuf,
    icon_overrides: favor_config::Icons,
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
    /// Previous pointer sample during an app drag for velocity-based subtle tilt.
    drag_last_motion: Option<(f32, f32, std::time::Instant)>,
    drag_tilt: f32,
    /// Models updated in place so Slint keeps item instances alive across hover, drag, and reorder.
    windows_model: Rc<VecModel<OverviewWindow>>,
    workspaces_model: Rc<VecModel<WorkspaceThumb>>,
    apps_model: Rc<VecModel<LauncherApp>>,
    folder_apps_model: Rc<VecModel<LauncherApp>>,
    grid_scroll: f32,
    /// A finger holds the thumb of the bar beside the programs, so far below its upper end.
    fast_held: Option<f32>,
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
            component.on_power_menu(move || {
                q.borrow_mut().push(SlintCallbackEvent::PowerMenu);
            });
        }
        {
            let q = slint_events.clone();
            component.on_split_cancelled(move || {
                q.borrow_mut().push(SlintCallbackEvent::SplitCancelled);
            });
        }
        {
            let q = slint_events.clone();
            component.on_close_all(move || {
                q.borrow_mut().push(SlintCallbackEvent::CloseAll);
            });
        }
        {
            let q = slint_events.clone();
            component.on_shot_card(move || {
                q.borrow_mut().push(SlintCallbackEvent::ShotCard);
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
            compact: None,
            sheet: false,
            covered: 0.0,
            row_stops: Vec::new(),
            row_scroll: 0.0,
            scale,
            language: settings.locale.language.clone(),
            data_dirs,
            filtered_apps: catalog.clone(),
            catalog,
            cards: Vec::new(),
            arranged: Vec::new(),
            shown: HashMap::new(),
            snap_cards: true,
            cards_anim_at: None,
            swipe_cards: false,
            leaving: HashMap::new(),
            staged: None,
            returning: None,
            staged_down: false,
            open: 0.0,
            motions: CardMotions::default(),
            chip_down: None,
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
            icon_overrides: settings.icons.clone(),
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
            drag_last_motion: None,
            drag_tilt: 0.0,
            windows_model: Rc::new(VecModel::default()),
            workspaces_model: Rc::new(VecModel::default()),
            apps_model: Rc::new(VecModel::default()),
            folder_apps_model: Rc::new(VecModel::default()),
            grid_scroll: 0.0,
            fast_held: None,
            last_pointer: Cell::new(LogicalPosition::new(0.0, 0.0)),
            pointer_inside: Cell::new(false),
            sw_buf: Vec::new(),
            sw_rgba: Vec::new(),
        };
        layer.component.set_windows(ModelRc::from(layer.windows_model.clone()));
        layer.component.set_workspaces(ModelRc::from(layer.workspaces_model.clone()));
        layer.component.set_apps(ModelRc::from(layer.apps_model.clone()));
        layer.component.set_folder_apps(ModelRc::from(layer.folder_apps_model.clone()));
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
        !matches!(self.drag, CardDragState::None)
    }

    /// Ends a window card drag that the compositor finishes itself (dropped on another
    /// monitor), returning the dragged window.
    pub fn take_window_drag(&mut self) -> Option<u64> {
        let CardDragState::Dragging { window_id, .. } = self.drag else { return None };
        self.cancel_drag();
        self.adapter.request_redraw_now();
        Some(window_id)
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
        if let Some((s, look)) = self.staged_look().filter(|(s, _)| s.id == window_id) {
            // The picture keeps its shape in the middle of the cover.
            let r = look.rect;
            let h = r.w * s.from.h / s.from.w.max(1.0);
            let h = h + (r.h - h) * (1.0 - self.open);
            return Some(Rect::new(r.x, r.y + (r.h - h) / 2.0, r.w, h));
        }
        if let Some((r, _)) = self.shown.get(&window_id) {
            return Some(self.shrunk(*r));
        }
        self.arranged
            .iter()
            .find_map(|&(id, r)| (id == window_id).then_some(r))
    }

    /// Opacity of a window's card (a new window fades in).
    pub fn card_alpha(&self, window_id: u64) -> f32 {
        if let Some((_, look)) = self.staged_look().filter(|(s, _)| s.id == window_id) {
            return look.picture;
        }
        self.shown.get(&window_id).map_or(1.0, |(_, a)| *a)
    }

    fn split_place(&self) -> Place {
        let (w, h) = self.logical_size;
        crate::split_select::place((w as f32, h as f32), crate::topbar::TOP_BAR_HEIGHT as f32 * crate::elements())
    }

    fn staged_look(&self) -> Option<(&Staged, Look)> {
        let s = self.staged.as_ref()?;
        let ms = if self.component.get_animations() { s.since.elapsed().as_secs_f32() * 1000.0 } else { f32::MAX };
        Some((s, s.look(self.split_place(), ms, self.open)))
    }

    /// The program that waits for its partner, and its side (`true`: left, upper).
    pub fn staged(&self) -> Option<(u64, bool)> {
        self.staged.as_ref().filter(|s| s.to.is_none()).map(|s| (s.id, self.split_place().first))
    }

    /// The card goes to the edge of the screen and waits there for the second program. The windows
    /// are to be synced after it.
    pub fn stage(&mut self, window_id: u64) -> bool {
        let Some(index) = self.cards.iter().position(|c| c.window_id == window_id).filter(|_| self.swipe_cards) else {
            return false;
        };
        let Some(from) = self.window_rect_for(window_id) else { return false };
        self.cancel_drag();
        self.chip_down = None;
        self.staged = Some(Staged { id: window_id, index, from, since: std::time::Instant::now(), to: None });
        self.cards_anim_at = None;
        self.push_staged();
        true
    }

    /// Back into the row with it. The windows are to be synced after it.
    pub fn unstage(&mut self) -> bool {
        let Some(at) = self.staged.as_ref().filter(|s| s.to.is_none()).and_then(|s| self.window_rect_for(s.id)) else {
            return false;
        };
        if let Some(s) = self.staged.take() {
            self.returning = Some((s.id, s.index));
            self.shown.insert(s.id, (at, 0.0));
            self.arranged.push((s.id, at));
        }
        self.cards_anim_at = None;
        self.push_staged();
        true
    }

    /// The pair is made: the first one goes to `half` as the overview closes.
    pub fn confirm_staged(&mut self, half: Rect) {
        if let Some(s) = self.staged.as_mut() {
            s.to = Some(half);
        }
        self.push_staged();
    }

    fn push_staged(&self) {
        let Some((s, look)) = self.staged_look() else {
            self.component.set_staged(StagedCard::default());
            self.adapter.request_redraw_now();
            return;
        };
        let place = self.split_place();
        let shown = Rect::new(
            look.rect.x.max(0.0),
            look.rect.y.max(0.0),
            (look.rect.x + look.rect.w).min(self.logical_size.0 as f32) - look.rect.x.max(0.0),
            look.rect.y + look.rect.h - look.rect.y.max(0.0),
        );
        // On an upright screen the bar on top lies over it.
        let bar = if place.upright { (crate::topbar::TOP_BAR_HEIGHT as f32 * crate::elements() - shown.y).clamp(0.0, shown.h / 2.0) } else { 0.0 };
        let was = self.component.get_staged();
        let (icon, glyph, color_a, color_b) = if was.on {
            (was.icon, was.glyph, was.color_a, was.color_b)
        } else {
            self.cards.iter().find(|c| c.window_id == s.id).map(|c| self.card_icon(&c.app_id)).unwrap_or_default()
        };
        self.component.set_staged(StagedCard {
            on: true,
            x: look.rect.x,
            y: look.rect.y,
            w: look.rect.w,
            h: look.rect.h,
            icon_x: shown.x + shown.w / 2.0,
            icon_y: shown.y + bar + (shown.h - bar) / 2.0,
            cover: 1.0 - look.picture,
            icon_alpha: look.icon,
            words: look.words,
            unfold: look.unfold,
            icon,
            glyph,
            color_a,
            color_b,
        });
        self.adapter.request_redraw_now();
    }

    /// Glides the cards to their places after windows came or went; `true` while moving.
    pub fn tick_cards(&mut self) -> bool {
        let now = std::time::Instant::now();
        let dt = self
            .cards_anim_at
            .map(|t| now.duration_since(t).as_secs_f32())
            .unwrap_or(1.0 / 60.0)
            .clamp(0.0, 0.1);
        self.cards_anim_at = Some(now);
        // Critically damped feel: ~90% of the way in 0.25 s.
        let k = 1.0 - (-dt / 0.11).exp();
        let mut moving = false;
        if self.swipe_cards {
            moving = self.tick_row(dt, k, now);
        }
        if let Some((_, look)) = self.staged_look() {
            self.push_staged();
            moving |= !look.done;
        }
        for &(id, t) in self.arranged.iter().filter(|_| !self.swipe_cards) {
            let e = self.shown.entry(id).or_insert((t, 1.0));
            let (r, a) = e;
            let d = (t.x - r.x).abs() + (t.y - r.y).abs() + (t.w - r.w).abs() + (t.h - r.h).abs();
            if d > 0.3 || *a < 0.995 {
                r.x += (t.x - r.x) * k;
                r.y += (t.y - r.y) * k;
                r.w += (t.w - r.w) * k;
                r.h += (t.h - r.h) * k;
                *a += (1.0 - *a) * k;
                moving = true;
            } else {
                *r = t;
                *a = 1.0;
            }
        }
        if moving {
            self.push_card_rects();
            self.adapter.request_redraw_now();
        } else {
            self.cards_anim_at = None;
        }
        moving
    }

    /// The row of tablet mode: every card by its own springs.
    fn tick_row(&mut self, dt: f32, k: f32, now: std::time::Instant) -> bool {
        let patient = |l: &LeavingCard| l.asked.is_none_or(|t| now.duration_since(t) < LEAVING_PATIENCE);
        self.leaving.retain(|id, l| self.arranged.iter().any(|(a, _)| a == id) && patient(l));
        let row: Vec<u64> = self.arranged.iter().map(|(id, _)| *id).collect();
        let leaving = &self.leaving;
        let mut moving = self.motions.advance(&row, |id| leaving.contains_key(&id), dt);
        for &(id, t) in &self.arranged {
            let (r, a) = self.shown.entry(id).or_insert((t, 1.0));
            if let Some(l) = self.leaving.get_mut(&id) {
                moving = true;
                l.wait -= dt;
                if l.wait <= 0.0 && l.asked.is_none() && self.motions.fly(id, way_out(t), dt) {
                    *a = 0.0;
                    l.asked = Some(now);
                    self.actions.push(OverviewAction::CloseWindow(id));
                }
                continue;
            }
            // A new window grows into its place.
            if (t.w - r.w).abs() > 0.3 || (t.h - r.h).abs() > 0.3 || *a < 0.995 {
                r.w += (t.w - r.w) * k;
                r.h += (t.h - r.h) * k;
                *a += (1.0 - *a) * k;
                moving = true;
            } else {
                (r.w, r.h, *a) = (t.w, t.h, 1.0);
            }
        }
        self.place_shown();
        moving
    }

    /// Puts the cards of the row where their springs have them.
    fn place_shown(&mut self) {
        for &(id, t) in &self.arranged {
            let (r, _) = self.shown.entry(id).or_insert((t, 1.0));
            let (dx, dy) = self.motions.offset(id);
            r.x = t.x + t.w / 2.0 + dx - r.w / 2.0;
            r.y = t.y + t.h / 2.0 + dy - r.h / 2.0;
        }
    }

    /// The whole row is a little smaller while a card is pulled out of it.
    fn shrunk(&self, r: Rect) -> Rect {
        let k = if self.swipe_cards { self.motions.scale() } else { 1.0 };
        let (cx, cy) = (self.logical_size.0 as f32 / 2.0, self.arranged.first().map_or(0.0, |(_, t)| t.y + t.h / 2.0));
        let r = Rect::new(cx + (r.x - cx) * k, cy + (r.y - cy) * k, r.w * k, r.h * k);
        // Around the card that is pulled down the row comes nearer, until that card fills the screen.
        let Some((id, near)) = self.growing() else { return r };
        let Some((card, (_, from))) = self.cards.iter().find(|c| c.window_id == id).zip(self.arranged.iter().find(|(a, _)| *a == id)) else {
            return r;
        };
        let whole = (card.size.0 / from.w.max(1.0)).max(1.0);
        let k = 1.0 + (whole - 1.0) * near;
        let (fx, fy) = (from.x + from.w / 2.0, from.y + from.h / 2.0);
        let (sw, sh) = (self.logical_size.0 as f32, self.logical_size.1 as f32);
        let (tx, ty) = (fx + (sw / 2.0 - fx) * near, fy + (sh - card.size.1 / 2.0 - fy) * near);
        Rect::new(tx + (r.x - fx) * k, ty + (r.y - fy) * k, r.w * k, r.h * k)
    }

    fn names_seen(&self) -> f32 {
        self.growing().map_or(1.0, |(_, near)| (1.0 - near * 2.5).max(0.0))
    }

    /// The card that is pulled down to the whole screen, `0..=1`.
    fn growing(&self) -> Option<(u64, f32)> {
        self.motions.growing().filter(|_| self.swipe_cards)
    }

    /// Under the finger: a card will go now, or will not any more.
    pub fn take_felt(&mut self) -> bool {
        self.motions.take_felt()
    }

    /// The places have changed from `before`: the cards go to the new ones from where they are.
    fn go_from(&mut self, before: &[(u64, Rect)]) {
        if !self.swipe_cards {
            return;
        }
        for &(id, t) in &self.arranged {
            if let Some((_, b)) = before.iter().find(|(old, _)| *old == id) {
                self.motions.moved(id, b.x + b.w / 2.0 - t.x - t.w / 2.0, b.y + b.h / 2.0 - t.y - t.h / 2.0);
            }
        }
        if let Some(hole) = before.iter().position(|(id, _)| self.arranged.iter().all(|(a, _)| a != id)) {
            self.motions.closed(hole);
        }
        let there = &self.arranged;
        self.motions.retain(|id| there.iter().any(|(a, _)| *a == id));
        self.place_shown();
    }

    /// Moves the Slint cards (titles, close buttons) with the shown rectangles.
    fn push_card_rects(&self) {
        use slint::Model;
        self.component.set_row_near(self.growing().map_or(0.0, |(_, near)| near));
        self.place_row_buttons();
        for (i, c) in self.cards.iter().enumerate() {
            let (r, alpha) = self.shown.get(&c.window_id).copied().unwrap_or((c.rect, 1.0));
            let r = self.shrunk(r);
            // The names go as the row comes nearer.
            let alpha = alpha * self.names_seen();
            let held = self.swipe_cards
                || self.leaving.contains_key(&c.window_id)
                || matches!(self.drag, CardDragState::Swipe { window_id, .. } if window_id == c.window_id);
            if let Some(mut row) = self.windows_model.row_data(i) {
                if row.x != r.x || row.y != r.y || row.w != r.w || row.h != r.h || row.alpha != alpha || row.held != held {
                    row.alpha = alpha;
                    row.held = held;
                    row.x = r.x;
                    row.y = r.y;
                    row.w = r.w;
                    row.h = r.h;
                    self.windows_model.set_row_data(i, row);
                }
            }
        }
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
            self.show_cells();
            self.recompute_card_rects();
            self.sync_folder_origin_rect();
            self.push_fast_bar();
        }
        changed
    }

    /// Applies dark mode, accent colour, and animation settings through the shared helper.
    pub fn apply_theme(&mut self, theme: crate::ShellTheme) -> bool {
        let changed = crate::apply_theme_to_global(&self.component.global::<Theme>(), theme);
        if changed {
            self.show_cells();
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
        self.swipe_cards = settings.desktop.tablet_mode;
        self.component.set_can_close_all(self.swipe_cards);
        self.component.set_tablet(self.swipe_cards);
        let lang_changed = self.language != settings.locale.language;
        if lang_changed {
            self.language = settings.locale.language.clone();
            self.refresh_catalog();
        }
        if self.icon_overrides != settings.icons {
            self.icon_overrides = settings.icons.clone();
            crate::dock::clear_real_icons_cache();
            self.push_apps_to_slint();
            self.push_folder_to_slint();
            self.push_windows_to_slint();
        }

        let _ = crate::apply_theme_to_global(
            &self.component.global::<Theme>(),
            crate::ShellTheme::from_settings(settings),
        );
        self.show_cells();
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
        self.show_cells();
        self.refresh_catalog();
        self.snap_cards = true;
        self.shown.clear();
        self.cards_anim_at = None;
        self.drag = CardDragState::None;
        self.leaving.clear();
        self.staged = None;
        self.returning = None;
        self.push_staged();
        self.motions.clear();
        self.app_drag = AppDrag::None;
        self.pending_slot = None;
        self.drag_last_motion = None;
        self.drag_tilt = 0.0;
        self.open_folder = None;
        self.grid_scroll = 0.0;
        self.component.set_grid_scroll(0.0);
        self.fast_end();
        self.component.set_drag_active(false);
        self.component.set_drag_tilt(0.0);
        self.clear_settle();
        self.component.set_folder_open(false);
        self.component.set_folder_origin_id(SharedString::new());
        self.component.set_renaming(false);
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
        // Under a finger the field waits for a tap; keys find it by themselves (`on_key`).
        if !self.swipe_cards {
            self.component.invoke_focus_search();
        }
        self.adapter.request_redraw_now();
    }

    /// Releases keyboard focus from `SearchField` when Overview closes so Slint stops its cursor
    /// blink timer and the compositor stays at 0 frames in idle.
    pub fn prepare_close(&mut self) {
        self.cancel_drag();
        self.cancel_app_drag(false);
        self.clear_settle();
        self.open_folder = None;
        self.component.set_folder_open(false);
        self.component.set_renaming(false);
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
        self.open = progress.clamp(0.0, 1.0);
        if self.staged.is_some() {
            if self.open <= 0.001 {
                self.staged = None;
            }
            self.push_staged();
        }
        // The sheet is moved as a picture: it is always drawn as it stands open.
        let p = if self.sheet { 1.0 } else { progress.clamp(0.0, 1.0) };
        if (self.progress - p).abs() > 1e-4 {
            self.progress = p;
            self.component.set_progress(p);
            self.adapter.request_redraw_now();
        }
    }

    /// Updates continuous transition progress between Windows (`0.0`) and Applications grid (`1.0`).
    pub fn set_apps_progress(&mut self, progress: f32) {
        let p = if self.sheet { 1.0 } else { progress.clamp(0.0, 1.0) };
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
        let mut windows: Vec<&OverviewWindowInput> = windows.iter().collect();
        if let Some(id) = self.staged.as_ref().map(|s| s.id) {
            let there = windows.len();
            windows.retain(|w| w.id != id);
            if windows.len() == there {
                // It closed itself meanwhile.
                self.staged = None;
                self.push_staged();
            }
        }
        if self.swipe_cards && !self.snap_cards {
            // The row keeps its order while it is open; new windows come first.
            windows.sort_by_key(|w| self.cards.iter().position(|c| c.window_id == w.id).map_or(0, |i| i + 1));
            if let Some((id, to)) = self.returning.take() {
                if let Some(at) = windows.iter().position(|w| w.id == id) {
                    let w = windows.remove(at);
                    windows.insert(to.min(windows.len()), w);
                }
            }
        }
        if self.snap_cards {
            self.row_scroll = 0.0;
        }
        let sizes: Vec<(f32, f32)> = windows.iter().map(|w| w.size).collect();
        let rects = self.place_cards(&sizes);

        self.cards.clear();
        let before = std::mem::take(&mut self.arranged);
        for (idx, (w, r)) in windows.into_iter().zip(rects).enumerate() {
            let slint_id = (idx as i32) + 1;
            self.cards.push(CardEntry {
                window_id: w.id,
                slint_id,
                app_id: w.app_id.clone(),
                title: w.title.clone(),
                size: w.size,
                rect: r,
            });
            self.arranged.push((w.id, r));
        }
        if self.snap_cards {
            self.snap_cards = false;
            self.shown = self.arranged.iter().map(|&(id, r)| (id, (r, 1.0))).collect();
        } else {
            // New windows grow in from a smaller card; the rest glide (`tick_cards`).
            let ids: std::collections::HashSet<u64> = self.arranged.iter().map(|(id, _)| *id).collect();
            self.shown.retain(|id, _| ids.contains(id));
            for &(id, r) in &self.arranged {
                self.shown.entry(id).or_insert_with(|| {
                    let (w, h) = (r.w * 0.82, r.h * 0.82);
                    (Rect::new(r.x + (r.w - w) / 2.0, r.y + (r.h - h) / 2.0, w, h), 0.0)
                });
            }
            self.go_from(&before);
        }

        // Cancel drag if the dragged window closed or moved away.
        if let CardDragState::Pending { window_id, .. }
        | CardDragState::Swipe { window_id, .. }
        | CardDragState::Dragging { window_id, .. } = self.drag
        {
            if !self.cards.iter().any(|c| c.window_id == window_id) {
                self.cancel_drag();
            }
        }

        self.push_windows_to_slint();
        self.adapter.request_redraw_now();
    }

    /// Places of the cards: over the screen, in tablet mode in a row.
    fn place_cards(&mut self, sizes: &[(f32, f32)]) -> Vec<Rect> {
        let (w, h) = (self.logical_size.0 as f32, self.logical_size.1 as f32);
        if !self.swipe_cards {
            return arrange(sizes, overview_windows_area(w, h), OVERVIEW_WINDOW_GAP);
        }
        let beside = self.staged.is_some().then(|| self.split_place());
        let row = arrange_row_beside(sizes, (w, h), self.ws_count > 1 && beside.is_none(), beside);
        self.component.set_row_bottom(row.bottom);
        self.row_stops = row.stops;
        // Beyond the last card there is the button that closes them all: one more place to stop
        // where it would not fit beside the card.
        if let (Some(r), Some(&stop), None) = (row.rects.last(), self.row_stops.last(), beside) {
            let hidden = CLEAR_EDGE + self.component.get_clear_w() + ROW_GAP - (r.x + stop);
            if hidden > 1.0 {
                self.row_stops.push(stop + hidden);
            }
        }
        let dx = self.row_scroll;
        row.rects.into_iter().map(|r| Rect::new(r.x + dx, r.y, r.w, r.h)).collect()
    }

    /// Tablet mode: how far the row of windows is moved to the right.
    pub fn row_scroll(&self) -> f32 {
        self.row_scroll
    }

    /// Where each card of the row is in the middle.
    pub fn row_stops(&self) -> &[f32] {
        &self.row_stops
    }

    pub fn row_stop_of(&self, window_id: u64) -> Option<f32> {
        let i = self.cards.iter().position(|c| c.window_id == window_id)?;
        self.row_stops.get(i).copied()
    }

    /// The card that is in the middle of the row.
    fn middle_card(&self) -> Option<&CardEntry> {
        let far = |stop: &f32| (stop - self.row_scroll).abs();
        let (i, _) = self.row_stops.iter().enumerate().min_by(|a, b| far(a.1).total_cmp(&far(b.1)))?;
        self.cards.get(i)
    }

    /// The button at the end of the row goes with the last card, the one under the row leaves
    /// when no card is in the middle.
    fn place_row_buttons(&self) {
        let Some(last) = self.cards.last().filter(|_| self.swipe_cards) else { return };
        let shown = self.shrunk(self.shown.get(&last.window_id).map_or(last.rect, |(r, _)| *r));
        let c = &self.component;
        c.set_clear_x(shown.x - ROW_GAP - c.get_clear_w());
        c.set_clear_y(last.rect.y + last.rect.h / 2.0);
        let near = match (self.row_stops.get(self.cards.len() - 1), self.row_stops.get(self.cards.len())) {
            (Some(card), Some(end)) => 1.0 - ((self.row_scroll - card) / (end - card).max(1.0)).clamp(0.0, 1.0),
            _ => 1.0,
        };
        c.set_card_near(near);
    }

    /// Moves the row, every card at once.
    pub fn set_row_scroll(&mut self, scroll: f32) {
        let dx = scroll - self.row_scroll;
        if !self.swipe_cards || dx.abs() < 0.01 {
            return;
        }
        self.row_scroll = scroll;
        for c in &mut self.cards {
            c.rect.x += dx;
        }
        for (_, r) in &mut self.arranged {
            r.x += dx;
        }
        for (r, _) in self.shown.values_mut() {
            r.x += dx;
        }
        self.push_card_rects();
        self.adapter.request_redraw_now();
    }

    fn recompute_card_rects(&mut self) {
        if self.cards.is_empty() {
            return;
        }
        let sizes: Vec<(f32, f32)> = self.cards.iter().map(|c| c.size).collect();
        let rects = self.place_cards(&sizes);
        let before = std::mem::take(&mut self.arranged);
        for (card, r) in self.cards.iter_mut().zip(rects) {
            card.rect = r;
            self.arranged.push((card.window_id, r));
        }
        self.go_from(&before);
        self.push_windows_to_slint();
    }

    /// The program of the menu whose window calls itself `name`.
    pub fn app_of(&self, name: &str) -> Option<String> {
        apps::for_window(&self.catalog, name).map(|a| a.id.clone())
    }

    fn card_icon(&self, app_id: &str) -> (Image, Image, slint::Color, slint::Color) {
        let matched = apps::for_window(&self.catalog, app_id);
        let cats: &[String] = matched.map(|a| a.categories.as_slice()).unwrap_or(&[]);
        let id = matched.map(|a| a.id.as_str()).unwrap_or(app_id);
        let name = matched.map(|a| a.icon.as_str()).unwrap_or("");
        let (glyph, a, b) = app_tile_style(&self.component.global::<Icons>(), id, name, cats);
        let icon = crate::dock::real_app_icon_with_overrides(&self.component.global::<AppIcons>(), &self.data_dirs, &self.icon_overrides, id, name);
        (icon, glyph, a, b)
    }

    fn push_windows_to_slint(&self) {
        let model: Vec<OverviewWindow> = self
            .cards
            .iter()
            .map(|c| {
                let r = self.shrunk(self.shown.get(&c.window_id).map_or(c.rect, |(r, _)| *r));
                let matched = apps::for_window(&self.catalog, &c.app_id);
                let (icon, glyph, color_a, color_b) = self.card_icon(&c.app_id);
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
                    x: r.x,
                    y: r.y,
                    w: r.w,
                    h: r.h,
                    thumb: Image::default(),
                    alpha: self.shown.get(&c.window_id).map_or(1.0, |(_, a)| *a) * self.names_seen(),
                    held: self.swipe_cards || self.leaving.contains_key(&c.window_id),
                }
            })
            .collect();
        update_model(&self.windows_model, model);
        self.place_row_buttons();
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
            if self.open_folder.is_some() {
                self.close_folder();
            }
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
        self.push_fast_bar();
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
        self.actions.push(OverviewAction::LaunchApp { id: String::new(), exec, terminal: false, from: None });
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
                    icon: crate::dock::real_app_icon_with_overrides(
                        &app_icons,
                        &self.data_dirs,
                        &self.icon_overrides,
                        &a.id,
                        &a.icon,
                    ),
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
                    .map(|a| {
                        crate::dock::real_app_icon_with_overrides(
                            &app_icons,
                            &self.data_dirs,
                            &self.icon_overrides,
                            &a.id,
                            &a.icon,
                        )
                    })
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
        let (dragged, drop_slot) = match &self.app_drag {
            AppDrag::Dragging { src: AppSrc::Grid, index, drop, .. } => {
                (Some(*index), if let AppDrop::Slot(s) = drop { Some(*s) } else { None })
            }
            AppDrag::Dragging { src: AppSrc::Folder(_), drop: AppDrop::Slot(s), .. }
                if self.open_folder.is_none() =>
            {
                (None, Some(*s))
            }
            _ => (None, None),
        };
        app_grid::display_slots(self.grid_items.len(), dragged, drop_slot)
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
        sync_launcher_model(&self.apps_model, model);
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
        let slots = app_grid::display_slots(members.len(), dragged, slot_drop);
        let model: Vec<LauncherApp> = members
            .iter()
            .enumerate()
            .map(|(i, a)| {
                let mut l = self.launcher_app(&GridItem::App(a.clone()), slots[i]);
                l.hidden = Some(i) == dragged;
                l
            })
            .collect();
        self.sync_folder_origin_rect();
        self.component.set_folder_name(SharedString::from(name.as_str()));
        sync_launcher_model(&self.folder_apps_model, model);
        self.component.set_folder_open(true);
    }

    /// Visual rectangle of the `FolderTile` square for `name` in output-local coordinates.
    pub fn folder_tile_rect(&self, name: &str) -> Option<Rect> {
        const TILE_SIZE: f32 = 66.0;
        let idx = self.grid_items.iter().position(|item| {
            matches!(item, GridItem::Folder { name: n, .. } if n == name)
        })?;
        Some(self.tile_rect(idx, TILE_SIZE))
    }

    /// The picture of a tile (`key`: a program or `folder:NAME`) that a menu stands by.
    pub fn menu_icon(&self, key: &str) -> Option<RectF> {
        if let Some(i) = self.open_folder.as_ref().and_then(|_| self.folder_members().iter().position(|a| a.id == key)) {
            let (r, k) = (self.folder_slot_rect(i)?, self.cells().k);
            let side = 60.0 * k;
            return Some(RectF::new(r.x + (r.w - side) * 0.5, r.y + (ICON_ROOM * k - side) * 0.5, side, side));
        }
        let idx = self.grid_items.iter().position(|item| item.key() == key)?;
        let r = self.tile_rect(idx, 66.0);
        Some(RectF::new(r.x, r.y, r.w, r.h))
    }

    fn tile_rect(&self, idx: usize, size: f32) -> Rect {
        let slots = self.display_slots();
        let slot = slots.get(idx).copied().unwrap_or(idx);
        let r = self.slot_rect(slot);
        let g = self.grid_rect();
        let tile = size * self.cells().k;
        let tx = r.x + (self.item_w() - tile) * 0.5;
        let ty = (r.y + (ICON_ROOM * self.cells().k - tile) * 0.5).clamp(g.y, (g.y + g.h - tile).max(g.y));
        Rect::new(tx, ty, tile, tile)
    }

    fn sync_folder_origin_rect(&self) {
        let Some(name) = self.open_folder.as_deref() else { return };
        if let Some(r) = self.folder_tile_rect(name) {
            self.component.set_folder_from_x(r.x);
            self.component.set_folder_from_y(r.y);
            self.component.set_folder_from_w(r.w);
            self.component.set_folder_from_h(r.h);
        }
        self.component.set_folder_origin_id(SharedString::from(format!(
            "{}{name}",
            app_grid::FOLDER_PREFIX
        )));
    }

    /// «Компакт»: the programs in a card above the dock (its bottom edge); `None`: full screen.
    pub fn set_compact(&mut self, bottom: Option<f32>) {
        if self.compact != bottom {
            self.compact = bottom;
            self.component.set_compact(bottom.is_some());
            self.show_cells();
            if let Some(b) = bottom {
                self.component.set_compact_bottom(b);
            }
            self.grid_scroll = 0.0;
            self.component.set_grid_scroll(0.0);
            self.adapter.request_redraw_now();
        }
    }

    /// The programs lie over the windows, on a card or a sheet, and not over the whole screen.
    pub fn is_compact(&self) -> bool {
        self.compact.is_some() || self.sheet
    }

    /// Tablet mode: all programs on a sheet that comes up from the bottom edge.
    pub fn set_sheet(&mut self, sheet: bool) {
        if self.sheet != sheet {
            self.sheet = sheet;
            self.component.set_sheet(sheet);
            self.show_cells();
            if sheet {
                self.set_compact(None);
                self.set_progress(1.0);
                self.set_apps_progress(1.0);
            }
            self.set_grid_scroll(0.0);
            self.adapter.request_redraw_now();
        }
    }

    pub fn is_sheet(&self) -> bool {
        self.sheet
    }

    /// Share of the sheet that is seen: it makes room while a program is carried to the dock or
    /// the desktop.
    pub fn sheet_shown(&self) -> f32 {
        self.component.get_sheet_shown().clamp(0.0, 1.0)
    }

    /// The windows stand in a row, as in tablet mode.
    pub fn is_row(&self) -> bool {
        self.swipe_cards && !self.sheet
    }

    /// The sheet as it stands open (the same numbers as in overview.slint). It goes on below the
    /// edge of the screen.
    pub fn sheet_rect(&self) -> Rect {
        let (w, h) = (self.logical_size.0 as f32, self.logical_size.1 as f32);
        let sw = if w >= 900.0 { (w - 72.0).min(1180.0) } else { w };
        Rect::new((w - sw) / 2.0, SHEET_TOP, sw, h - SHEET_TOP)
    }

    /// The cells now: by the screen, the style of the menu, the mode and the sizes of Settings.
    fn cells(&self) -> Cells {
        let w = self.logical_size.0 as f32;
        let theme = self.component.global::<Theme>();
        let (narrow, touch, compact) = (w < NARROW, theme.get_touch(), self.compact.is_some());
        let font = if compact { theme.get_font_xs() } else { theme.get_font_s() };
        let room = if compact {
            (w - 80.0).min(6.0 * (CELL_W * 0.68 * theme.get_elements()).max(font * 6.4))
        } else if narrow {
            w - 16.0
        } else if self.sheet {
            self.sheet_rect().w - 40.0
        } else {
            (w - 120.0).min(7.0 * CELL_W * theme.get_elements())
        };
        Cells::new(room, narrow && !compact, compact, touch && self.sheet, theme.get_elements(), font)
    }

    /// The interface draws the programs in the same cells.
    fn show_cells(&self) {
        let c = self.cells();
        let same = |a: f32, b: f32| (a - b).abs() < 0.01;
        let ui = &self.component;
        if !(same(ui.get_cs(), c.k) && same(ui.get_cell_w(), c.w) && same(ui.get_cell_h(), c.h) && same(ui.get_label_h(), c.label) && ui.get_columns() == c.columns as i32) {
            ui.set_cs(c.k);
            ui.set_cell_w(c.w);
            ui.set_cell_h(c.h);
            ui.set_label_h(c.label);
            ui.set_cell_inset(c.inset());
            ui.set_columns(c.columns as i32);
            self.adapter.request_redraw_now();
        }
    }

    fn cell_w(&self) -> f32 {
        self.cells().w
    }
    fn cell_h(&self) -> f32 {
        self.cells().h
    }
    fn item_w(&self) -> f32 {
        self.cells().item().0
    }
    fn item_h(&self) -> f32 {
        self.cells().item().1
    }

    fn compact_card(&self, bottom: f32) -> Rect {
        let (w, _) = (self.logical_size.0 as f32, self.logical_size.1 as f32);
        let c = self.cells();
        let cw = c.columns as f32 * c.w + 40.0;
        // Whole rows only (up to five): a half-hidden row would lose its names under the footer.
        let rows = ((bottom - 40.0 - 148.0) / self.cell_h()).floor().clamp(1.0, 5.0);
        let ch = rows * self.cell_h() + 148.0;
        Rect::new((w - cw) / 2.0, bottom - ch, cw, ch)
    }

    fn grid_rect(&self) -> Rect {
        let (w, h) = (self.logical_size.0 as f32, self.logical_size.1 as f32);
        if let Some(b) = self.compact {
            let c = self.compact_card(b);
            return Rect::new(c.x + 20.0, c.y + 84.0, c.w - 40.0, (c.h - 84.0 - 64.0).max(self.cell_h()));
        }
        if self.sheet {
            let s = self.sheet_rect();
            let gw = self.app_grid_columns() as f32 * self.cell_w();
            return Rect::new((w - gw) / 2.0, s.y + SHEET_HEAD, gw, (s.h - SHEET_HEAD).max(self.cell_h()));
        }
        let gw = self.app_grid_columns() as f32 * self.cell_w();
        Rect::new((w - gw) / 2.0, GRID_TOP, gw, (h - 260.0).max(self.cell_h()))
    }

    fn grid_pad(&self) -> f32 {
        if self.sheet { SHEET_PAD } else { 0.0 }
    }

    /// Where a carried program finds its place among the others. The sheet that has made room for
    /// the desktop stays away until the program is put down.
    fn drop_rect(&self) -> Rect {
        if !self.sheet {
            return self.grid_rect();
        }
        let s = self.sheet_rect();
        let h = if self.drag_reveals_desktop() { 0.0 } else { s.h - SHEET_DOCK };
        Rect::new(s.x, s.y, s.w, h)
    }

    fn slot_rect(&self, slot: usize) -> Rect {
        let g = self.grid_rect();
        let cols = self.app_grid_columns();
        Rect::new(
            g.x + (slot % cols) as f32 * self.cell_w() + self.cells().inset(),
            g.y + self.grid_pad() + (slot / cols) as f32 * self.cell_h() - self.grid_scroll,
            self.item_w(),
            self.item_h(),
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
        let (w, h) = (self.logical_size.0 as f32, self.logical_size.1 as f32);
        let cols = folder_columns(w, n);
        let rows = n.div_ceil(cols);
        let pw = cols as f32 * self.cell_w() + 48.0;
        let ph = 70.0 + rows as f32 * self.cell_h() + 24.0;
        Some((Rect::new((w - pw) / 2.0, (h - ph) / 2.0 - 20.0, pw, ph), cols))
    }

    fn folder_slot_rect(&self, slot: usize) -> Option<Rect> {
        let (p, cols) = self.folder_panel()?;
        Some(Rect::new(p.x + 24.0 + (slot % cols) as f32 * self.cell_w() + self.cells().inset(), p.y + 70.0 + (slot / cols) as f32 * self.cell_h(), self.item_w(), self.item_h()))
    }

    fn folder_item_at(&self, x: f32, y: f32) -> Option<usize> {
        (0..self.folder_members().len()).find(|i| self.folder_slot_rect(*i).is_some_and(|r| r.contains(x, y)))
    }

    /// The program of the open folder under a point: `None` outside the panel, `Some(None)` on the
    /// panel between the programs.
    pub fn folder_entry_at(&self, x: f32, y: f32) -> Option<Option<String>> {
        let (panel, _) = self.folder_panel()?;
        panel.contains(x, y).then(|| self.folder_item_at(x, y).and_then(|i| self.folder_members().get(i).map(|a| a.id.clone())))
    }

    /// Nearest reorder slot inside the open folder panel (covers gutters between columns/rows so
    /// neighbours do not jump back while crossing tile gaps).
    fn folder_drop_slot_at(&self, x: f32, y: f32) -> Option<usize> {
        let (panel, cols) = self.folder_panel()?;
        let n = self.folder_members().len();
        if n == 0 || !panel.contains(x, y) || y < panel.y + 56.0 {
            return None;
        }
        let col = (((x - (panel.x + 24.0)) / self.cell_w()).floor().max(0.0) as usize).min(cols - 1);
        let row = ((y - (panel.y + 70.0)) / self.cell_h()).floor().max(0.0) as usize;
        Some((row * cols + col).min(n - 1))
    }

    /// The picture of program `id` in the list or the open folder.
    pub fn app_icon(&self, id: &str) -> Option<RectF> {
        let (x, y) = if self.open_folder.is_some() { self.folder_icon_center_for_id(id)? } else { self.grid_icon_center_for_key(id)? };
        let side = 56.0 * self.cells().k;
        Some(RectF::new(x - side / 2.0, y - side / 2.0, side, side))
    }

    fn grid_icon_center_for_key(&self, key: &str) -> Option<(f32, f32)> {
        let idx = self.grid_items.iter().position(|item| item.key() == key)?;
        let r = self.slot_rect(idx);
        Some((r.x + self.item_w() * 0.5, r.y + ICON_ROOM / 2.0 * self.cells().k))
    }

    fn folder_icon_center_for_id(&self, id: &str) -> Option<(f32, f32)> {
        let idx = self.folder_members().iter().position(|a| a.id == id)?;
        let r = self.folder_slot_rect(idx)?;
        Some((r.x + self.item_w() * 0.5, r.y + ICON_ROOM * 0.5 * self.cells().k))
    }

    fn folder_tile_center(&self, name: &str) -> Option<(f32, f32)> {
        let r = self.folder_tile_rect(name)?;
        Some((r.x + r.w * 0.5, r.y + r.h * 0.5))
    }

    fn start_settle(
        &self,
        from: (f32, f32),
        to: (f32, f32),
        tilt: f32,
        id: &str,
        in_folder: bool,
        merge: bool,
    ) {
        self.component.set_settle_from_x(from.0);
        self.component.set_settle_from_y(from.1);
        self.component.set_settle_to_x(to.0);
        self.component.set_settle_to_y(to.1);
        self.component.set_settle_from_tilt(tilt);
        self.component.set_settle_id(SharedString::from(id));
        self.component.set_settle_in_folder(in_folder);
        self.component.set_settle_merge(merge);
        self.component.set_settle_scroll(self.grid_scroll);
        self.component.set_settle_active(true);
        self.component.invoke_trigger_settle();
    }

    fn clear_settle(&self) {
        self.component.set_settle_active(false);
        self.component.set_settle_id(SharedString::new());
        self.component.invoke_reset_settle();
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

    fn cancel_app_drag(&mut self, animate_return: bool) {
        if !matches!(self.app_drag, AppDrag::None) {
            let prev = std::mem::replace(&mut self.app_drag, AppDrag::None);
            let tilt = self.component.get_drag_tilt();
            self.pending_slot = None;
            self.drag_last_motion = None;
            self.drag_tilt = 0.0;
            self.component.set_drag_tilt(0.0);
            self.component.set_drag_active(false);
            let was = matches!(prev, AppDrag::Dragging { .. });
            if was {
                self.actions.push(OverviewAction::AppDragHover(None));
            }
            self.push_apps_to_slint();
            self.push_folder_to_slint();
            if animate_return {
                if let AppDrag::Dragging { key, src, x, y, .. } = prev {
                    self.start_settle_to_origin((x, y), tilt, &key, &src);
                }
            } else {
                self.clear_settle();
            }
            self.adapter.request_redraw_now();
        }
    }

    fn start_settle_to_origin(&self, from: (f32, f32), tilt: f32, key: &str, src: &AppSrc) {
        match src {
            AppSrc::Folder(_) if self.open_folder.is_some() => {
                if let Some(to) = self.folder_icon_center_for_id(key) {
                    self.start_settle(from, to, tilt, key, true, false);
                    return;
                }
            }
            AppSrc::Folder(name) => {
                if let Some(to) = self.folder_tile_center(name) {
                    self.start_settle(from, to, tilt, "", false, true);
                    return;
                }
            }
            AppSrc::Grid => {
                if let Some(to) = self.grid_icon_center_for_key(key) {
                    self.start_settle(from, to, tilt, key, false, false);
                    return;
                }
            }
        }
        self.clear_settle();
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
            from: self.app_icon(&app.id),
        });
    }

    fn open_folder_named(&mut self, name: &str) {
        self.clear_settle();
        self.open_folder = Some(name.to_string());
        self.push_folder_to_slint();
        self.adapter.request_redraw_now();
    }

    fn close_folder(&mut self) {
        if let Some(name) = self.open_folder.take() {
            // Refresh the origin tile rectangle before shrinking back into it.
            if let Some(r) = self.folder_tile_rect(&name) {
                self.component.set_folder_from_x(r.x);
                self.component.set_folder_from_y(r.y);
                self.component.set_folder_from_w(r.w);
                self.component.set_folder_from_h(r.h);
            }
            if self.component.get_renaming() {
                self.component.invoke_clear_search_focus();
                self.component.set_renaming(false);
            }
            self.component.set_folder_open(false);
            self.adapter.request_redraw_now();
        }
    }

    fn activate_item(&mut self, index: usize) {
        match self.grid_items.get(index).cloned() {
            Some(GridItem::App(a)) => self.launch_app(&a),
            Some(GridItem::Folder { name, .. }) => {
                if self.open_folder.as_deref() == Some(name.as_str()) {
                    self.close_folder();
                } else {
                    self.open_folder_named(&name);
                }
            }
            None => {}
        }
    }

    /// Drag key → app id (`None` for folders).
    fn dragged_app_id(key: &str) -> Option<String> {
        (!key.starts_with(app_grid::FOLDER_PREFIX)).then(|| key.to_string())
    }

    fn update_app_drag(&mut self, x: f32, y: f32) {
        let AppDrag::Dragging { key, src, index, .. } = self.app_drag.clone() else { return };
        let now = std::time::Instant::now();
        if let Some((px, _py, pt)) = self.drag_last_motion {
            let dt = now.duration_since(pt).as_secs_f32();
            self.drag_tilt = compute_drag_tilt(self.drag_tilt, x - px, dt);
        }
        self.drag_last_motion = Some((x, y, now));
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
            match self.folder_drop_slot_at(x, y) {
                Some(i) => AppDrop::Slot(i),
                None => AppDrop::None,
            }
        } else if self.drop_rect().contains(x, y) && !searching {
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
                    let col = (((x - g.x) / self.cell_w()).floor().max(0.0) as usize).min(cols - 1);
                    let row = ((y - g.y - self.grid_pad() + self.grid_scroll) / self.cell_h()).floor().max(0.0) as usize;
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
        } else if self.drop_rect().contains(x, y) {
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
        self.component.set_drag_tilt(self.drag_tilt);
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
        let release = (x, y);
        let tilt = self.component.get_drag_tilt();
        // Released while a gap was about to open: that slot is where the user meant.
        if let Some((s, _)) = self.pending_slot.take() {
            if matches!(drop, AppDrop::None | AppDrop::Slot(_)) && self.grid_rect().contains(x, y) {
                drop = AppDrop::Slot(s);
            }
        }
        self.app_drag = AppDrag::None;
        self.drag_last_motion = None;
        self.drag_tilt = 0.0;
        self.component.set_drag_tilt(0.0);
        self.component.set_drag_active(false);
        self.actions.push(OverviewAction::AppDragHover(None));
        let app_id = Self::dragged_app_id(&key);
        let folder_name = self.component.get_tr_folder().to_string();
        let mut changed = true;
        let mut merged_folder: Option<String> = None;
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
                    merged_folder = Some(name);
                }
                (Some(id), Some(GridItem::Folder { name, .. })) => {
                    app_grid::add_to_folder(&mut self.apps_cfg, &self.catalog, &id, &name);
                    merged_folder = Some(name);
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
        }
        if let Some(fname) = merged_folder {
            if let Some(to) = self.folder_tile_center(&fname) {
                self.start_settle(release, to, tilt, "", false, true);
            } else {
                self.clear_settle();
            }
        } else if matches!(&src, AppSrc::Folder(_)) && self.open_folder.is_some() {
            if let Some(to) = self.folder_icon_center_for_id(&key) {
                self.start_settle(release, to, tilt, &key, true, false);
            } else {
                self.clear_settle();
            }
        } else if let Some(to) = self.grid_icon_center_for_key(&key) {
            self.start_settle(release, to, tilt, &key, false, false);
        } else if let AppSrc::Folder(fname) = &src {
            if let Some(to) = self.folder_tile_center(fname) {
                self.start_settle(release, to, tilt, "", false, true);
            } else {
                self.clear_settle();
            }
        } else {
            self.clear_settle();
        }
        self.adapter.request_redraw_now();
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
        v.push(item(c.get_tr_change_icon(), icons.get_palette(), false, true));
        if self.icon_overrides.has_override(key) {
            v.push(item(c.get_tr_reset_icon(), icons.get_refresh(), false, false));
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
        if self.swipe_cards {
            v.push(item(c.get_tr_app_info(), icons.get_info(), false, true));
        }
        v
    }

    /// What the program itself offers, for the top of its menu under a finger
    /// (`PopupPopulator.MAX_SHORTCUTS`).
    pub fn action_items(&self, key: &str) -> Vec<(MenuItem, Vec<String>)> {
        const MOST: usize = 4;
        if !self.catalog.iter().any(|a| a.id == key) {
            return Vec::new();
        }
        let text = apps::desktop_file_path(&self.data_dirs, key).and_then(|p| std::fs::read_to_string(p).ok()).unwrap_or_default();
        let icons = self.component.global::<Icons>();
        apps::parse_actions(&text, &self.language)
            .into_iter()
            .take(MOST)
            .map(|a| {
                let document = a.exec.get(2).is_some_and(|x| x.starts_with('/'));
                let icon = if document { icons.get_file_text() } else { icons.get_external() };
                (MenuItem { title: a.name.into(), icon, enabled: true, ..Default::default() }, a.exec)
            })
            .collect()
    }

    /// "Split the screen" for a program.
    pub fn split_item(&self, key: &str) -> Option<MenuItem> {
        self.catalog.iter().any(|a| a.id == key).then(|| MenuItem {
            title: self.component.get_tr_split(),
            icon: self.component.global::<Icons>().get_columns(),
            enabled: true,
            ..Default::default()
        })
    }

    /// The program goes into a circle at the edge.
    pub fn bubble_item(&self, key: &str, title: &str) -> Option<MenuItem> {
        self.catalog.iter().any(|a| a.id == key).then(|| MenuItem {
            title: title.into(),
            icon: self.component.global::<Icons>().get_bubble(),
            enabled: true,
            ..Default::default()
        })
    }

    /// "Run as administrator" for an application tile (not for folders).
    pub fn admin_item(&self, key: &str, separator_before: bool) -> Option<MenuItem> {
        let app = self.catalog.iter().find(|a| a.id == key)?;
        crate::context_menu::admin_item(
            self.component.get_tr_run_as_admin(),
            self.component.global::<Icons>().get_shield(),
            separator_before,
            &app.exec,
        )
    }

    /// "Run on graphics card ›" for an application tile (not for folders).
    pub fn gpu_menu(&self, key: &str) -> Option<crate::context_menu::GpuMenu> {
        if key.starts_with(app_grid::FOLDER_PREFIX) || !self.catalog.iter().any(|a| a.id == key) {
            return None;
        }
        crate::context_menu::gpu_menu(
            self.component.get_tr_run_on_gpu(),
            self.component.get_tr_gpu_auto(),
            self.component.global::<Icons>().get_gpu(),
            true,
            &[key],
        )
    }

    /// "Show another device ›" for an Android program.
    pub fn device_menu(&self, key: &str, separator_before: bool) -> Option<crate::context_menu::GpuMenu> {
        crate::context_menu::device_menu(
            self.component.get_tr_show_device(),
            self.component.get_tr_gpu_auto(),
            self.component.get_tr_device_real(),
            self.component.global::<Icons>().get_phone(),
            separator_before,
            &[key],
        )
    }

    /// "Version ›" for a program that is in several places.
    pub fn version_menu(&self, key: &str, separator_before: bool) -> Option<crate::context_menu::GpuMenu> {
        crate::context_menu::version_menu(
            self.component.get_tr_version(),
            self.component.global::<Icons>().get_layers(),
            separator_before,
            self.catalog.iter().find(|a| a.id == key)?,
        )
    }

    /// "Processor cores ›" for an Android program.
    pub fn cores_menu(&self, key: &str) -> Option<crate::context_menu::GpuMenu> {
        crate::context_menu::cores_menu(
            self.component.get_tr_cores(),
            self.component.get_tr_cores_all(),
            self.component.global::<Icons>().get_cpu(),
            false,
            &[key],
        )
    }

    /// The app behind tile `key`, to start it from its menu.
    pub fn launch_effect(&mut self, key: &str) -> Option<AppMenuEffect> {
        let app = self.catalog.iter().find(|a| a.id == key).cloned()?;
        let _ = app_grid::mark_seen(&mut self.apps_cfg, &app.id);
        Some(AppMenuEffect::Launch { id: app.id, exec: app.exec, terminal: app.terminal })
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
        if idx == i {
            crate::dock::spawn_icon_picker_for_app(
                self.favor_root.clone(),
                app.id.clone(),
                self.component.get_tr_pick_icon_title().to_string(),
            );
            return None;
        }
        i += 1;
        if self.icon_overrides.has_override(key) {
            if idx == i {
                let custom_dir = favor_config::custom_icons_dir();
                let _ = favor_fileops::icons::reset_custom_icon(&self.favor_root, &custom_dir, &app.id);
                self.icon_overrides.remove(&app.id);
                crate::dock::clear_real_icons_cache();
                self.push_apps_to_slint();
                self.push_folder_to_slint();
                self.push_windows_to_slint();
                self.adapter.request_redraw_now();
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
        if self.apps_cfg.custom_order {
            if idx == i {
                self.apps_cfg.custom_order = false;
                self.save_layout();
                return None;
            }
            i += 1;
        }
        (self.swipe_cards && idx == i).then_some(AppMenuEffect::Info(app.id))
    }

    /// Scrolls the applications grid (wheel / touchpad).
    pub fn on_scroll(&mut self, dy: f32) {
        if !self.apps_grid_active() || self.open_folder.is_some() {
            return;
        }
        self.set_grid_scroll(self.grid_scroll - dy);
    }

    pub fn grid_scroll(&self) -> f32 {
        self.grid_scroll
    }

    /// Other places to look for programs (tests).
    #[doc(hidden)]
    pub fn set_data_dirs(&mut self, dirs: Vec<PathBuf>) {
        self.data_dirs = dirs;
        self.refresh_catalog();
    }

    /// The program of the grid at this place, or the name of the folder.
    pub fn grid_entry_at(&self, x: f32, y: f32) -> Option<Result<String, String>> {
        match self.grid_items.get(self.grid_item_at(x, y)?)? {
            GridItem::App(app) => Some(Ok(app.id.clone())),
            GridItem::Folder { name, .. } => Some(Err(name.clone())),
        }
    }

    /// The finger had rested for so long before its press was told.
    pub fn press_has_waited(&mut self, waited: std::time::Duration) {
        if let CardDragState::Pending { at, .. } = &mut self.drag {
            *at = at.checked_sub(waited).unwrap_or(*at);
        }
    }

    /// Upper edge of the programs on the sheet: above it the finger takes the sheet itself.
    pub fn sheet_head(&self) -> f32 {
        SHEET_TOP + SHEET_HEAD
    }

    /// How far the programs can be scrolled.
    pub fn grid_scroll_end(&self) -> f32 {
        let rows = self.grid_items.len().div_ceil(self.app_grid_columns());
        let content = rows as f32 * self.cell_h();
        let room = if self.sheet { SHEET_PAD + SHEET_END } else { 20.0 };
        let grid = self.grid_rect();
        let below = self.logical_size.1 as f32 - grid.y - grid.h;
        (content - grid.h + (self.covered - below).max(0.0) + room).max(0.0)
    }

    /// The keyboard on the screen covers this much from below.
    pub fn set_covered(&mut self, height: f32) {
        if (self.covered - height).abs() > 0.5 {
            self.covered = height;
            self.set_grid_scroll(self.grid_scroll);
        }
    }

    pub fn set_grid_scroll(&mut self, scroll: f32) {
        let next = scroll.clamp(0.0, self.grid_scroll_end());
        if (next - self.grid_scroll).abs() > 0.1 {
            self.grid_scroll = next;
            self.component.set_grid_scroll(next);
            self.adapter.request_redraw_now();
        }
        self.push_fast_bar();
    }

    /// The bar beside the programs in touch mode: upper end, length and place of its thumb. None
    /// where everything is seen at once or something is searched for.
    fn fast_bar(&self) -> Option<(f32, f32, f32)> {
        let end = self.grid_scroll_end();
        if !self.sheet || self.mode != 1 || end < 1.0 || !self.query.trim().is_empty() {
            return None;
        }
        let g = self.grid_rect();
        let below = self.logical_size.1 as f32 - g.y - g.h;
        let long = g.h - SHEET_PAD - SHEET_END - (self.covered - below).max(0.0);
        (long > FAST_THUMB * 2.0).then(|| (g.y + SHEET_PAD, long, (self.grid_scroll / end).clamp(0.0, 1.0) * (long - FAST_THUMB)))
    }

    fn push_fast_bar(&self) {
        let Some((top, long, thumb)) = self.fast_bar() else { return self.component.set_fast_thumb(-1.0) };
        self.component.set_fast_top(top);
        self.component.set_fast_height(long);
        self.component.set_fast_thumb(thumb);
    }

    /// Whether a finger at this place is on the thumb.
    pub fn on_fast_thumb(&self, x: f32, y: f32) -> bool {
        let s = self.sheet_rect();
        self.grid_is_free()
            && self.fast_bar().is_some_and(|(top, _, thumb)| {
                (s.x + s.w - FAST_TOUCH..=s.x + s.w).contains(&x) && (0.0..=FAST_THUMB).contains(&(y - top - thumb))
            })
    }

    /// The finger takes the thumb.
    pub fn fast_begin(&mut self, y: f32) {
        let Some((top, _, thumb)) = self.fast_bar() else { return };
        self.fast_held = Some((y - top - thumb).clamp(0.0, FAST_THUMB));
        self.component.set_fast_letter(SharedString::new());
        self.component.set_fast_held(true);
        self.adapter.request_redraw_now();
    }

    /// The finger with the thumb is at `y`. Returns true when it has come to another letter.
    pub fn fast_to(&mut self, y: f32) -> bool {
        let (Some(held), Some((top, long, _))) = (self.fast_held, self.fast_bar()) else { return false };
        let part = ((y - top - held) / (long - FAST_THUMB)).clamp(0.0, 1.0);
        self.set_grid_scroll(part * self.grid_scroll_end());
        let letter = self.letter_at(part);
        let other = self.component.get_fast_letter() != letter;
        if other {
            self.component.set_fast_letter(letter);
            self.adapter.request_redraw_now();
        }
        other
    }

    pub fn fast_end(&mut self) {
        if self.fast_held.take().is_some() {
            self.component.set_fast_held(false);
            self.adapter.request_redraw_now();
        }
    }

    /// The first letter of the programs so far down the list; empty where the person has put them
    /// in an order of their own.
    fn letter_at(&self, part: f32) -> SharedString {
        if self.apps_cfg.custom_order || self.grid_items.is_empty() {
            return SharedString::new();
        }
        let i = (part * (self.grid_items.len() - 1) as f32).round() as usize;
        match self.grid_items[i].title().chars().next() {
            Some(c) if c.is_alphabetic() => c.to_uppercase().collect::<String>().into(),
            _ => "#".into(),
        }
    }

    /// The finger may scroll the programs: nothing lies over them and none is carried.
    pub fn grid_is_free(&self) -> bool {
        self.apps_grid_active() && self.open_folder.is_none() && !self.is_app_dragging()
    }

    fn app_grid_columns(&self) -> usize {
        self.cells().columns
    }

    fn cancel_drag(&mut self) {
        if !matches!(self.drag, CardDragState::None) {
            self.drag = CardDragState::None;
            self.component.set_drop_target_workspace(-1);
            self.component.set_dragging_window_id(-1);
            self.adapter.request_redraw_now();
        }
    }

    /// The swiped card under the finger: up with it, down it grows.
    fn swipe_to(&mut self, y: f32, now: std::time::Instant) {
        let CardDragState::Swipe { start_y, ref mut speed, .. } = self.drag else { return };
        speed.follow(y, now);
        self.motions.pull(y - start_y);
        self.place_shown();
        self.push_card_rects();
        self.adapter.request_redraw_now();
    }

    fn end_swipe(&mut self, window_id: u64, base: Rect, v: f32) {
        // Flicked, or carried far enough and not on its way back.
        match self.motions.let_go(v, base.h) {
            Release::Away => self.throw_card(window_id, 0.0),
            Release::Open => self.actions.push(OverviewAction::ActivateWindow(window_id)),
            Release::Back => {}
        }
        self.cards_anim_at = None;
        self.adapter.request_redraw_now();
    }

    fn throw_card(&mut self, window_id: u64, wait: f32) {
        self.leaving.entry(window_id).or_insert(LeavingCard { wait, asked: None });
    }

    /// Every card leaves, one after another; each window is asked to close.
    pub fn close_all(&mut self) {
        let ids: Vec<u64> = self.cards.iter().map(|c| c.window_id).collect();
        for (i, id) in ids.into_iter().enumerate() {
            self.throw_card(id, (i as f32 * 0.045).min(0.4));
        }
        self.cards_anim_at = None;
        self.adapter.request_redraw_now();
    }

    /// Tablet mode: the side of the screen a carried card is held at (`true`: left, upper).
    pub fn card_side(&self) -> Option<bool> {
        let CardDragState::Dragging { cur_x, cur_y, .. } = self.drag else { return None };
        let w = self.logical_size.0 as f32;
        if !self.swipe_cards || cur_y < 215.0 {
            return None;
        }
        (cur_x < 0.2 * w).then_some(true).or((cur_x > 0.8 * w).then_some(false))
    }

    pub fn has_actions(&self) -> bool {
        !self.actions.is_empty()
    }

    fn card_close_at(&self, card: &CardEntry, x: f32, y: f32) -> bool {
        // In tablet mode there is no button: a card is swiped away.
        !self.swipe_cards && Self::card_close_rect(card).contains(x, y)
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
            if self.card_close_at(card, x, y) {
                return Some((card, true));
            }
            if card.rect.contains(x, y) {
                return Some((card, false));
            }
        }
        None
    }

    /// The chip above a card of tablet mode: as wide as a finger needs.
    fn chip_at(&self, x: f32, y: f32) -> Option<(u64, Rect)> {
        if self.mode != 0 || !self.swipe_cards {
            return None;
        }
        let high = 54.0 * crate::elements();
        self.cards
            .iter()
            .map(|c| (c.window_id, c.rect))
            .find(|(_, r)| Rect::new(r.x, r.y - high, r.w, high).contains(x, y) && (x - r.x - r.w / 2.0).abs() < (r.w / 2.0).min(150.0))
    }

    /// The card goes the way it goes under a finger; its window is asked to close.
    pub fn dismiss_card(&mut self, window_id: u64) {
        self.throw_card(window_id, 0.0);
        self.cards_anim_at = None;
        self.adapter.request_redraw_now();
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
                        self.clear_settle();
                        self.drag_last_motion = Some((sx, sy, std::time::Instant::now()));
                        self.drag_tilt = 0.0;
                        self.component.set_drag_tilt(0.0);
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
                at,
            } => {
                let (dx, dy) = (local_x - start_x, local_y - start_y);
                let dist = (dx.powi(2) + dy.powi(2)).sqrt();
                if dist >= DRAG_THRESHOLD_PX && self.swipe_cards && dy.abs() > dx.abs() && at.elapsed() < CARD_LIFT {
                    let now = std::time::Instant::now();
                    self.leaving.remove(&window_id);
                    self.motions.take(window_id, way_out(base_rect), self.logical_size.1 as f32 - base_rect.y - base_rect.h);
                    self.drag = CardDragState::Swipe { window_id, start_y, base: base_rect, speed: SwipeSpeed::new(start_y, at) };
                    self.swipe_to(local_y, now);
                    return;
                }
                if dist >= DRAG_THRESHOLD_PX && self.staged.is_some() {
                    self.drag = CardDragState::None;
                    return;
                }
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
            CardDragState::Swipe { .. } => {
                self.swipe_to(local_y, std::time::Instant::now());
                return;
            }
            CardDragState::None => {}
        }

        let _ = self
            .adapter
            .dispatch_event(WindowEvent::PointerMoved { position: pos });
        self.process_slint_events();
    }

    /// Whether a press here is for a handle or the toolbar of the text in the search.
    pub fn text_is_at(&self, x: f32, y: f32) -> bool {
        self.adapter.text_is_at(x, y)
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

        // The handles and the toolbar of the search lie over the programs.
        let on_text = pressed && evdev_button == 0x110 && self.adapter.text_is_at(x, y);
        if !on_text && self.apps_grid_active() && (evdev_button == 0x110 || evdev_button == 0x111) {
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

        if let Some((id, _)) = self.staged().filter(|_| evdev_button == 0x110) {
            let on = |r: Rect| r.contains(x, y);
            if pressed && self.staged_look().is_some_and(|(_, l)| on(l.rect)) {
                self.staged_down = true;
                return;
            }
            if !pressed && std::mem::take(&mut self.staged_down) {
                // A touch of the one that waits: it opens alone.
                if self.staged_look().is_some_and(|(_, l)| on(l.rect)) {
                    self.actions.push(OverviewAction::ActivateWindow(id));
                }
                return;
            }
        }

        if evdev_button == 0x110 {
            if pressed {
                self.chip_down = self.chip_at(x, y).map(|(id, _)| (id, x, y));
                if self.chip_down.is_some() {
                    return;
                }
                if let Some((card, is_close)) = self.card_at(x, y) {
                    if !is_close {
                        self.drag = CardDragState::Pending {
                            window_id: card.window_id,
                            slint_id: card.slint_id,
                            start_x: x,
                            start_y: y,
                            base_rect: card.rect,
                            at: std::time::Instant::now(),
                        };
                        self.motions.hasten();
                        return;
                    }
                }
            } else {
                if let Some((id, sx, sy)) = self.chip_down.take() {
                    let still = (x - sx).hypot(y - sy) < DRAG_THRESHOLD_PX;
                    if let Some((_, r)) = self.chip_at(x, y).filter(|(at, _)| still && *at == id) {
                        if self.staged().is_some() {
                            self.actions.push(OverviewAction::ActivateWindow(id));
                            return;
                        }
                        self.actions.push(OverviewAction::CardMenu { window_id: id, x: (r.x + (r.w / 2.0 - 180.0).max(0.0)) as i32, y: r.y as i32 });
                    }
                    return;
                }
                match self.drag {
                    // Held and let go in its place: the menu, as of the chip.
                    CardDragState::Pending { window_id, at, .. } if self.swipe_cards && self.staged().is_none() && at.elapsed() >= CARD_LIFT => {
                        self.drag = CardDragState::None;
                        self.actions.push(OverviewAction::CardMenu { window_id, x: x as i32, y: y as i32 });
                        return;
                    }
                    CardDragState::Pending { window_id, .. } => {
                        self.drag = CardDragState::None;
                        self.actions.push(OverviewAction::ActivateWindow(window_id));
                        return;
                    }
                    CardDragState::Swipe { window_id, base, speed, .. } => {
                        self.drag = CardDragState::None;
                        self.end_swipe(window_id, base, speed.at_release(std::time::Instant::now()));
                        return;
                    }
                    CardDragState::Dragging { window_id, .. } if self.card_side().is_some() => {
                        let first = self.card_side() == Some(true);
                        self.cancel_drag();
                        self.actions.push(OverviewAction::SplitWindow { window_id, first });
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
                    self.cancel_app_drag(true);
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
                    self.clear_settle();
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
                SlintCallbackEvent::CloseAll => self.close_all(),
                SlintCallbackEvent::ShotCard => {
                    if let Some(c) = self.middle_card() {
                        self.actions.push(OverviewAction::ShotWindow { window_id: c.window_id, card: c.rect });
                    }
                }
                SlintCallbackEvent::SplitCancelled => self.actions.push(OverviewAction::CancelSplit),
                SlintCallbackEvent::PowerMenu => {
                    self.actions.push(OverviewAction::PowerMenu);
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

/// Computes smoothed horizontal tilt angle (degrees, clamped to ±7°) from drag velocity.
fn compute_drag_tilt(prev_tilt: f32, dx: f32, dt_secs: f32) -> f32 {
    let dt = dt_secs.clamp(0.008, 0.1);
    let vx = dx / dt;
    let target = (vx / 180.0).clamp(-7.0, 7.0);
    let alpha = (dt / 0.055).clamp(0.18, 0.55);
    prev_tilt + (target - prev_tilt) * alpha
}

fn same_minis(a: &ModelRc<Image>, b: &ModelRc<Image>) -> bool {
    use slint::Model;
    let n = a.row_count();
    if n != b.row_count() {
        return false;
    }
    (0..n).all(|i| a.row_data(i) == b.row_data(i))
}

fn same_launcher_app(a: &LauncherApp, b: &LauncherApp) -> bool {
    a.id == b.id
        && a.title == b.title
        && a.glyph == b.glyph
        && a.icon == b.icon
        && a.color_a == b.color_a
        && a.color_b == b.color_b
        && a.kind == b.kind
        && a.is_new == b.is_new
        && a.slot == b.slot
        && a.hidden == b.hidden
        && a.drop_hover == b.drop_hover
        && same_minis(&a.minis, &b.minis)
}

/// Reconciles `model` in place keyed by `LauncherApp::id` so surviving tiles keep their exact
/// row and Slint component instance (allowing `animate slot-x, slot-y` to run smoothly across
/// drags, reorders, folder merges, and sorts without recreating items).
fn sync_launcher_model(model: &VecModel<LauncherApp>, desired: Vec<LauncherApp>) {
    use slint::Model;

    let mut by_id: HashMap<SharedString, LauncherApp> = HashMap::with_capacity(desired.len());
    let mut order: Vec<SharedString> = Vec::with_capacity(desired.len());
    for item in desired {
        if !by_id.contains_key(&item.id) {
            order.push(item.id.clone());
            by_id.insert(item.id.clone(), item);
        }
    }

    // 1. Remove rows whose key disappeared (back-to-front to keep remaining indices stable).
    for i in (0..model.row_count()).rev() {
        let keep = model
            .row_data(i)
            .is_some_and(|row| by_id.contains_key(&row.id));
        if !keep {
            model.remove(i);
        }
    }

    // 2. Update surviving rows in place only when their visual fields changed.
    for i in 0..model.row_count() {
        let Some(old) = model.row_data(i) else {
            continue;
        };
        if let Some(mut next) = by_id.remove(&old.id) {
            if same_minis(&old.minis, &next.minis) {
                next.minis = old.minis.clone();
            }
            if !same_launcher_app(&old, &next) {
                model.set_row_data(i, next);
            }
        }
    }

    // 3. Push newly added items in their desired order.
    for id in order {
        if let Some(item) = by_id.remove(&id) {
            model.push(item);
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
                from: ov.app_icon("org.gnome.Calculator"),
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

    #[test]
    fn windows_of_tablet_mode_stand_in_a_row() {
        let full = (1280.0, 766.0);
        let row = arrange_row(&[full, full, (632.0, 766.0)], (1280.0, 800.0), false);
        assert_eq!(row.stops[0], 0.0);
        assert!((row.rects[0].x + row.rects[0].w / 2.0 - 640.0).abs() < 0.01, "the latest is in the middle");
        for (i, r) in row.rects.iter().enumerate() {
            assert!((r.x + row.stops[i] + r.w / 2.0 - 640.0).abs() < 0.01, "its stop brings it there");
            assert!(r.y >= 90.0 && r.y + r.h <= 630.0, "room for the name, the button and the dock: {r:?}");
        }
        assert!((row.rects[0].x - (row.rects[1].x + row.rects[1].w) - ROW_GAP).abs() < 0.01, "the older one is to the left");
        // Upright, and with the desktops above it.
        for strip in [false, true] {
            let row = arrange_row(&[(800.0, 1246.0)], (800.0, 1280.0), strip);
            let r = row.rects[0];
            assert!(r.x >= 0.0 && r.w <= 0.79 * 800.0 && r.y + r.h <= 1280.0 - 170.0, "{r:?}");
            assert!((r.w / r.h - 800.0 / 1246.0).abs() < 0.01);
        }
        assert_eq!(arrange_row(&[], (1280.0, 800.0), false).stops, Vec::<f32>::new());
    }

    /// Under the card of the middle: its screenshot. Beyond the last one: the button that closes all.
    #[test]
    fn the_buttons_of_the_row() {
        let mut settings = Settings::default();
        settings.locale.language = "en".into();
        settings.desktop.tablet_mode = true;
        for (w, h) in [(432u32, 960u32), (1280, 800)] {
            let mut ov = OverviewLayer::new_software_with_dirs(w, h, 1.0, vec![], &settings).unwrap();
            ov.apply_settings(&settings);
            ov.prepare_open(0);
            ov.set_progress(1.0);
            let win = |id: u64| OverviewWindowInput { id, app_id: "a".into(), title: "A".into(), size: (w as f32, h as f32 - 34.0) };
            ov.sync_windows(&[win(1), win(2)]);
            let tap = |ov: &mut OverviewLayer, x: f32, y: f32| {
                let _ = ov.render_software_if_needed();
                ov.on_pointer_motion(x, y);
                ov.on_pointer_button(0x110, true);
                ov.on_pointer_button(0x110, false);
                ov.take_actions()
            };
            let bottom = ov.component.get_row_bottom() + 42.0;
            let shot = |a: &[OverviewAction]| match a {
                [OverviewAction::ShotWindow { window_id, .. }] => Some(*window_id),
                _ => None,
            };
            let middle = w as f32 / 2.0;
            assert_eq!(shot(&tap(&mut ov, middle, bottom)), Some(1));
            let stops = ov.row_stops().to_vec();
            assert_eq!(stops.len(), if w < 600 { 3 } else { 2 }, "a wide screen has room beside the card");
            ov.set_row_scroll(stops[1]);
            assert_eq!(shot(&tap(&mut ov, middle, bottom)), Some(2));
            ov.set_row_scroll(*stops.last().unwrap());
            if w < 600 {
                assert_eq!(shot(&tap(&mut ov, middle, bottom)), None, "no card is in the middle");
                ov.take_actions();
                assert!((ov.component.get_clear_x() - CLEAR_EDGE).abs() < 0.5);
            }
            let (x, y) = (ov.component.get_clear_x() + 30.0, ov.component.get_clear_y());
            assert!(x > 30.0);
            tap(&mut ov, x, y);
            for _ in 0..90 {
                ov.tick_cards();
                std::thread::sleep(std::time::Duration::from_millis(8));
            }
            let closed = ov.take_actions();
            assert!(closed.contains(&OverviewAction::CloseWindow(1)) && closed.contains(&OverviewAction::CloseWindow(2)), "{closed:?}");
        }
    }

    #[test]
    fn the_sheet_holds_all_programs_and_scrolls() {
        let tmp = std::env::temp_dir().join(format!("favor-sheet-test-{}", std::process::id()));
        let apps_dir = tmp.join("applications");
        std::fs::create_dir_all(&apps_dir).unwrap();
        for i in 0..60 {
            let entry = format!("[Desktop Entry]\nType=Application\nName=Program {i:02}\nExec=p{i}\n");
            std::fs::write(apps_dir.join(format!("p{i:02}.desktop")), entry).unwrap();
        }
        let mut settings = Settings::default();
        settings.locale.language = "en".into();
        settings.desktop.tablet_mode = true;
        for (w, h, dark) in [(1280u32, 800u32, false), (800, 1280, true)] {
            settings.appearance.dark = dark;
            let mut ov = OverviewLayer::new_software_with_dirs(w, h, 1.0, vec![tmp.clone()], &settings).unwrap();
            ov.apply_settings(&settings);
            ov.set_sheet(true);
            ov.prepare_open(1);
            ov.set_progress(0.0);
            assert!(ov.is_compact() && ov.is_sheet() && ov.grid_is_free());
            let first = ov.slot_rect(0);
            assert!(ov.sheet_rect().contains(first.x, first.y) && first.y > ov.sheet_head());
            assert_eq!(ov.grid_entry_at(first.x + 20.0, first.y + 20.0), Some(Ok("p00".into())));
            // The last row can be brought clear of the edge.
            ov.set_grid_scroll(1.0e6);
            assert_eq!(ov.grid_scroll(), ov.grid_scroll_end());
            let last = ov.slot_rect(59);
            assert!(last.y + last.h < h as f32 && last.y + last.h > h as f32 - 80.0, "{last:?}");
            assert_eq!(ov.grid_entry_at(last.x + 20.0, last.y + 20.0), Some(Ok("p59".into())));
            // The bar at the edge: its thumb brings any place at once and tells the letter.
            let (top, long, thumb) = ov.fast_bar().unwrap();
            assert_eq!(thumb, long - FAST_THUMB, "at the end");
            let x = ov.sheet_rect().x + ov.sheet_rect().w - 10.0;
            assert!(ov.on_fast_thumb(x, top + thumb + 20.0) && !ov.on_fast_thumb(x, top + 20.0) && !ov.on_fast_thumb(x - 60.0, top + thumb + 20.0));
            ov.fast_begin(top + thumb + 20.0);
            assert!(ov.fast_to(top + 20.0), "a letter");
            assert_eq!((ov.grid_scroll(), ov.component.get_fast_letter().as_str()), (0.0, "P"));
            assert!(!ov.fast_to(top + 20.0 + (long - FAST_THUMB) / 2.0));
            assert!((ov.grid_scroll() - ov.grid_scroll_end() / 2.0).abs() < 1.0);
            ov.fast_end();
            assert!(!ov.fast_to(top) && ov.grid_scroll() > 1.0);
            ov.set_grid_scroll(1.0e6);
            // Also of the keyboard on the screen; without it the grid lies as before.
            ov.set_covered(300.0);
            ov.set_grid_scroll(1.0e6);
            let last = ov.slot_rect(59);
            assert!(last.y + last.h < h as f32 - 300.0 && last.y + last.h > h as f32 - 380.0, "{last:?}");
            ov.set_covered(0.0);
            assert_eq!(ov.grid_scroll(), ov.grid_scroll_end());
            ov.set_grid_scroll(60.0);
            update_timers_and_animations();
            let f = ov.render_software_if_needed().expect("it is drawn before it is seen");
            // Glass in the middle, nothing above it.
            let at = |x: u32, y: u32| f.rgba[((y * f.width + x) * 4 + 3) as usize];
            assert!(at(w / 2, h - 4) > 180 && at(w / 2, 6) < 24);
            if let Some(dir) = std::env::var_os("FAVOR_PREVIEW_DIR") {
                let mut img = image::RgbaImage::from_raw(f.width, f.height, f.rgba.to_vec()).unwrap();
                for p in img.pixels_mut() {
                    let k = 1.0 - f32::from(p.0[3]) / 255.0;
                    for (c, b) in p.0.iter_mut().zip([38.0, 52.0, 84.0]) {
                        *c = (f32::from(*c) + b * k) as u8;
                    }
                    p.0[3] = 255;
                }
                img.save(std::path::PathBuf::from(dir).join(format!("sheet-{w}.png"))).unwrap();
            }
        }
        let _ = std::fs::remove_dir_all(&tmp);
    }

    #[test]
    fn cards_of_tablet_mode_are_swiped_away() {
        let tmp = std::env::temp_dir().join(format!("favor-overview-swipe-{}", std::process::id()));
        let mut settings = Settings::default();
        settings.locale.language = "en".into();
        settings.desktop.tablet_mode = true;
        let mut ov = OverviewLayer::new_software_with_dirs(1280, 800, 1.0, vec![tmp], &settings).unwrap();
        ov.apply_settings(&settings);
        ov.prepare_open(0);
        ov.set_progress(1.0);
        let wins: Vec<_> = [10u64, 20, 30]
            .map(|id| OverviewWindowInput { id, app_id: "favor-files".into(), title: "Files".into(), size: (800.0, 500.0) })
            .into();
        ov.sync_windows(&wins);
        let settle = |ov: &mut OverviewLayer, ms: u64| {
            for _ in 0..ms / 8 {
                ov.tick_cards();
                std::thread::sleep(std::time::Duration::from_millis(8));
            }
        };
        let swipe = |ov: &mut OverviewLayer, id: u64, steps: &[f32]| {
            let r = ov.window_rect_for(id).unwrap();
            let (x, y) = (r.x + r.w * 0.5, r.y + r.h * 0.5);
            ov.on_pointer_motion(x, y);
            ov.on_pointer_button(0x110, true);
            for d in steps {
                std::thread::sleep(std::time::Duration::from_millis(8));
                ov.on_pointer_motion(x, y + d);
            }
            r
        };

        // A little up and let go slowly: it comes back, nothing closes.
        let home = swipe(&mut ov, 10, &[-12.0, -20.0, -24.0, -25.0, -25.0]);
        let y = ov.window_rect_for(10).unwrap().y;
        assert!(y < home.y - 6.0 && y > home.y - 14.0, "it holds on to its place: {y} {}", home.y);
        std::thread::sleep(std::time::Duration::from_millis(100));
        ov.on_pointer_button(0x110, false);
        settle(&mut ov, 700);
        assert_eq!(ov.window_rect_for(10), Some(home));
        assert_eq!(ov.take_actions(), vec![]);

        // Flicked: it flies on, is asked to close once out of sight, and only once.
        swipe(&mut ov, 10, &[-14.0, -28.0, -42.0]);
        ov.on_pointer_button(0x110, false);
        assert_eq!(ov.take_actions(), vec![]);
        settle(&mut ov, 400);
        assert_eq!(ov.take_actions(), vec![OverviewAction::CloseWindow(10)]);
        assert_eq!(ov.card_alpha(10), 0.0);
        // It asks something and stays: the card returns.
        settle(&mut ov, 1700);
        assert_eq!((ov.window_rect_for(10), ov.card_alpha(10)), (Some(home), 1.0));
        assert!(!ov.tick_cards(), "at rest");

        // The chip above it opens its menu; so does holding the card.
        ov.on_pointer_motion(home.x + home.w * 0.5, home.y - 25.0);
        ov.on_pointer_button(0x110, true);
        ov.on_pointer_button(0x110, false);
        assert!(matches!(ov.take_actions()[..], [OverviewAction::CardMenu { window_id: 10, .. }]));
        swipe(&mut ov, 20, &[]);
        std::thread::sleep(CARD_LIFT + std::time::Duration::from_millis(20));
        ov.on_pointer_button(0x110, false);
        assert!(matches!(ov.take_actions()[..], [OverviewAction::CardMenu { window_id: 20, .. }]));

        // Far enough down: the window opens. A tap as well.
        let r = ov.window_rect_for(20).unwrap();
        swipe(&mut ov, 20, &[14.0, 28.0, 0.7 * (800.0 - r.y - r.h)]);
        ov.on_pointer_button(0x110, false);
        assert_eq!(ov.take_actions(), vec![OverviewAction::ActivateWindow(20)]);
        settle(&mut ov, 700);
        // It closed on the open window and is called again.
        ov.prepare_close();
        ov.prepare_open(0);
        ov.set_progress(1.0);
        ov.sync_windows(&wins);
        settle(&mut ov, 700);
        swipe(&mut ov, 20, &[]);
        ov.on_pointer_button(0x110, false);
        assert_eq!(ov.take_actions(), vec![OverviewAction::ActivateWindow(20)]);

        // Held first, it goes to the desktops as before.
        let r = ov.window_rect_for(20).unwrap();
        ov.on_pointer_motion(r.x + 50.0, r.y + 50.0);
        ov.on_pointer_button(0x110, true);
        std::thread::sleep(CARD_LIFT + std::time::Duration::from_millis(20));
        ov.on_pointer_motion(r.x + 50.0, r.y);
        assert!(ov.is_actively_dragging());
        ov.on_pointer_button(0x110, false);

        ov.close_all();
        settle(&mut ov, 700);
        let mut gone = ov.take_actions();
        gone.sort_by_key(|a| match a {
            OverviewAction::CloseWindow(id) => *id,
            _ => 0,
        });
        assert_eq!(gone, [10, 20, 30].map(OverviewAction::CloseWindow).to_vec());

        if let Some(dir) = std::env::var_os("FAVOR_PREVIEW_DIR") {
            ov.prepare_open(0);
            ov.set_progress(1.0);
            ov.sync_windows(&wins);
            swipe(&mut ov, 20, &[-40.0, -80.0, -110.0]);
            update_timers_and_animations();
            let f = ov.render_software_if_needed().unwrap();
            let mut img = image::RgbaImage::from_raw(f.width, f.height, f.rgba.to_vec()).unwrap();
            for p in img.pixels_mut() {
                let k = 1.0 - f32::from(p.0[3]) / 255.0;
                for (c, b) in p.0.iter_mut().zip([38.0, 52.0, 84.0]) {
                    *c = (f32::from(*c) + b * k) as u8;
                }
                p.0[3] = 255;
            }
            img.save(std::path::PathBuf::from(dir).join("recents.png")).unwrap();
        }
    }

    fn icon_center(ov: &OverviewLayer, index: usize) -> (f32, f32) {
        let r = ov.slot_rect(ov.display_slots()[index]);
        (r.x + r.w / 2.0, r.y + ICON_ROOM / 2.0)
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
        // A menu stands by the picture of its tile.
        for (key, i) in [(fkey, 0), ("a.calc", 2)] {
            let (r, (x, y)) = (ov.menu_icon(key).unwrap(), icon_center(&ov, i));
            assert!((r.x + r.w / 2.0 - x).abs() < 1.0 && r.contains(x, y), "{key}: {r:?} {x} {y}");
        }
        assert!(ov.menu_icon("no.such").is_none());
        assert!(ov.split_item("a.calc").is_some() && ov.split_item(fkey).is_none() && ov.action_items(fkey).is_empty());
        assert_eq!(ov.apply_app_menu(fkey, 2), None);
        assert!(ov.apps_cfg.folders.is_empty());
        assert_eq!(ov.apply_app_menu("a.calc", 2), Some(AppMenuEffect::AddToDesktop("a.calc".into())));

        let _ = std::fs::remove_dir_all(&tmp);
    }

    #[test]
    fn cells_of_the_grid_follow_the_screen_and_the_sizes() {
        // A phone: four in a row over the whole width, icons of 60 dp.
        let phone = Cells::new(416.0, true, false, true, 1.0, 14.0);
        assert_eq!((phone.columns, phone.k * 64.0), (4, 60.0));
        assert!((phone.w * 4.0 - 416.0).abs() < 0.01);
        // Two lines of a name fit, at any size of the text.
        for (elements, text) in [(0.8, 0.8), (1.0, 1.0), (1.3, 1.5)] {
            for (room, narrow) in [(416.0, true), (1140.0, false)] {
                let font = 14.0 * elements * text;
                let c = Cells::new(room, narrow, false, true, elements, font);
                assert!(c.label >= 2.4 * font && c.w >= 4.0 * font && c.columns >= 3, "{c:?}");
                assert!(c.w * c.columns as f32 <= room + 0.01);
            }
        }
        // Larger elements: fewer in a row.
        assert!(Cells::new(1140.0, false, false, true, 1.3, 18.2).columns < Cells::new(1140.0, false, false, true, 1.0, 14.0).columns);
    }

    #[test]
    fn folder_open_animation_origin_rect_closing_modes_and_renaming() {
        let tmp = std::env::temp_dir().join(format!("favor-folder-anim-test-{}", std::process::id()));
        let apps_dir = tmp.join("applications");
        std::fs::create_dir_all(&apps_dir).unwrap();
        for (id, name) in [
            ("a.calc", "Calculator"),
            ("b.files", "Files"),
            ("c.term", "Terminal"),
            ("d.zoom", "Zoom"),
        ] {
            std::fs::write(
                apps_dir.join(format!("{id}.desktop")),
                format!("[Desktop Entry]\nType=Application\nName={name}\nExec={id}\n"),
            )
            .unwrap();
        }
        let mut settings = Settings::default();
        settings.appearance.animations = true;
        settings.locale.language = "en".into();
        settings.apps.folders.push(favor_config::AppFolder {
            name: "Tools".into(),
            apps: vec!["b.files".into(), "d.zoom".into()],
        });
        settings.apps.order = vec!["a.calc".into(), "folder:Tools".into(), "c.term".into()];
        settings.apps.custom_order = true;

        let mut ov = OverviewLayer::new_software_with_dirs(1280, 800, 1.0, vec![tmp.clone()], &settings).unwrap();
        ov.prepare_open(1);
        ov.set_progress(1.0);
        ov.set_apps_progress(1.0);
        update_timers_and_animations();
        let _ = ov.render_software_if_needed();

        // Origin tile rect matches the FolderTile inside slot 1.
        let tile = ov.folder_tile_rect("Tools").expect("Tools folder tile rect");
        let slot1 = ov.slot_rect(1);
        assert!((tile.x - (slot1.x + (slot1.w - 66.0) * 0.5)).abs() < 0.01);
        assert!((tile.y - (slot1.y + (ICON_ROOM - 66.0) * 0.5)).abs() < 0.01);
        assert_eq!((tile.w, tile.h), (66.0, 66.0));

        // Opening transfers folder-from-x/y/w/h to Slint and starts the open animation.
        ov.open_folder_named("Tools");
        assert!((ov.component.get_folder_from_x() - tile.x).abs() < 0.01);
        assert!((ov.component.get_folder_from_y() - tile.y).abs() < 0.01);
        assert_eq!(ov.component.get_folder_from_w(), 66.0);
        assert_eq!(ov.component.get_folder_from_h(), 66.0);
        assert_eq!(ov.component.get_folder_origin_id().as_str(), "folder:Tools");
        assert!(ov.component.get_folder_open());
        assert!(ov.needs_redraw(), "opening folder should request a redraw");
        update_timers_and_animations();
        assert!(ov.render_software_if_needed().is_some());
        assert!(ov.has_active_animations(), "opening folder should animate when animations are enabled");

        // Clicking an app inside the panel while it is still opening launches it normally.
        let first_slot = ov.folder_slot_rect(0).expect("first folder slot");
        ov.on_pointer_motion(first_slot.x + 58.0, first_slot.y + 40.0);
        ov.on_pointer_button(0x110, true);
        ov.on_pointer_button(0x110, false);
        assert!(matches!(
            only(&mut ov, |a| matches!(a, OverviewAction::LaunchApp { .. }))[..],
            [OverviewAction::LaunchApp { ref id, .. }] if id == "b.files"
        ));

        // Closing by clicking outside starts the reverse animation and unlocks grid clicks immediately.
        ov.on_pointer_motion(20.0, 20.0);
        ov.on_pointer_button(0x110, true);
        assert!(ov.open_folder.is_none());
        assert!(!ov.component.get_folder_open());
        update_timers_and_animations();
        assert!(ov.render_software_if_needed().is_some());
        assert!(ov.has_active_animations(), "closing folder should animate back into tile");

        // Clicking a grid app while the folder is closing works without being blocked.
        let (cx, cy) = icon_center(&ov, 0);
        ov.on_pointer_motion(cx, cy);
        ov.on_pointer_button(0x110, true);
        ov.on_pointer_button(0x110, false);
        assert!(matches!(
            only(&mut ov, |a| matches!(a, OverviewAction::LaunchApp { .. }))[..],
            [OverviewAction::LaunchApp { ref id, .. }] if id == "a.calc"
        ));

        // Repeat activation (Enter on selected folder) toggles open -> closed identically.
        ov.selected_app = 1;
        ov.on_key(0xff0d, None, true, false, false, false);
        assert_eq!(ov.open_folder.as_deref(), Some("Tools"));
        ov.on_key(0xff0d, None, true, false, false, false);
        assert!(ov.open_folder.is_none());
        assert!(!ov.component.get_folder_open());

        // Rename-on-open still focuses the folder name input and Escape cancels rename without closing.
        let _ = ov.apply_app_menu("folder:Tools", 1);
        update_timers_and_animations();
        let _ = ov.render_software_if_needed();
        assert_eq!(ov.open_folder.as_deref(), Some("Tools"));
        assert!(ov.component.get_renaming(), "rename-on-open should focus name field");
        ov.on_key(0xff1b, None, true, false, false, false);
        assert!(!ov.component.get_renaming(), "Escape cancels rename");
        assert_eq!(ov.open_folder.as_deref(), Some("Tools"), "folder stays open after cancelling rename");
        ov.on_key(0xff1b, None, true, false, false, false);
        assert!(ov.open_folder.is_none(), "second Escape closes folder");

        // With animations disabled, opening and closing complete instantaneously (0 extra frames).
        drop(ov);
        settings.appearance.animations = false;
        let mut ov_instant =
            OverviewLayer::new_software_with_dirs(1280, 800, 1.0, vec![tmp.clone()], &settings).unwrap();
        ov_instant.prepare_open(1);
        ov_instant.component.invoke_clear_search_focus();
        ov_instant.set_progress(1.0);
        ov_instant.set_apps_progress(1.0);
        update_timers_and_animations();
        let _ = ov_instant.render_software_if_needed();
        ov_instant.open_folder_named("Tools");
        update_timers_and_animations();
        assert!(ov_instant.render_software_if_needed().is_some());
        update_timers_and_animations();
        assert!(!ov_instant.has_active_animations(), "animations disabled: open should be instant");
        assert!(ov_instant.render_software_if_needed().is_none(), "animations disabled: idle after open");
        ov_instant.close_folder();
        update_timers_and_animations();
        assert!(ov_instant.render_software_if_needed().is_some());
        update_timers_and_animations();
        assert!(!ov_instant.has_active_animations(), "animations disabled: close should be instant");
        assert!(ov_instant.render_software_if_needed().is_none(), "animations disabled: idle after close");

        let _ = std::fs::remove_dir_all(&tmp);
    }

    #[test]
    fn sync_launcher_model_updates_in_place_and_preserves_row_identity() {
        use slint::Model;

        let mk = |id: &str, slot: i32, kind: i32, minis: ModelRc<Image>| LauncherApp {
            id: SharedString::from(id),
            title: SharedString::from(id),
            glyph: Image::default(),
            icon: Image::default(),
            color_a: Color::from_rgb_u8(10, 20, 30),
            color_b: Color::from_rgb_u8(40, 50, 60),
            kind,
            minis,
            is_new: false,
            slot,
            hidden: false,
            drop_hover: false,
        };

        let model = Rc::new(VecModel::<LauncherApp>::default());
        let folder_minis = ModelRc::new(VecModel::from(vec![Image::default(), Image::default()]));
        sync_launcher_model(
            &model,
            vec![
                mk("a", 0, 0, ModelRc::default()),
                mk("b", 1, 0, ModelRc::default()),
                mk("folder:Tools", 2, 1, folder_minis.clone()),
                mk("c", 3, 0, ModelRc::default()),
            ],
        );
        assert_eq!(model.row_count(), 4);

        // Reorder "a" to slot 2: row indices stay stable so Slint animates x/y in place,
        // and the folder row reuses its existing `minis` ModelRc when contents match.
        let fresh_minis = ModelRc::new(VecModel::from(vec![Image::default(), Image::default()]));
        sync_launcher_model(
            &model,
            vec![
                mk("b", 0, 0, ModelRc::default()),
                mk("folder:Tools", 1, 1, fresh_minis),
                mk("a", 2, 0, ModelRc::default()),
                mk("c", 3, 0, ModelRc::default()),
            ],
        );
        assert_eq!(model.row_count(), 4);
        assert_eq!(model.row_data(0).unwrap().id.as_str(), "a");
        assert_eq!(model.row_data(0).unwrap().slot, 2);
        assert_eq!(model.row_data(1).unwrap().id.as_str(), "b");
        assert_eq!(model.row_data(1).unwrap().slot, 0);
        let folder_row = model.row_data(2).unwrap();
        assert_eq!(folder_row.id.as_str(), "folder:Tools");
        assert_eq!(folder_row.slot, 1);
        assert_eq!(
            folder_row.minis, folder_minis,
            "unchanged folder minis ModelRc should be reused in place"
        );
        assert_eq!(model.row_data(3).unwrap().id.as_str(), "c");
        assert_eq!(model.row_data(3).unwrap().slot, 3);

        // Merging "a" and "b" into "folder:New" removes only those two rows and shifts survivors.
        sync_launcher_model(
            &model,
            vec![
                mk("folder:New", 0, 1, ModelRc::default()),
                mk("folder:Tools", 1, 1, ModelRc::default()),
                mk("c", 2, 0, ModelRc::default()),
            ],
        );
        assert_eq!(model.row_count(), 3);
        assert_eq!(model.row_data(0).unwrap().id.as_str(), "folder:Tools");
        assert_eq!(model.row_data(0).unwrap().slot, 1);
        assert_eq!(model.row_data(1).unwrap().id.as_str(), "c");
        assert_eq!(model.row_data(1).unwrap().slot, 2);
        assert_eq!(model.row_data(2).unwrap().id.as_str(), "folder:New");
        assert_eq!(model.row_data(2).unwrap().slot, 0);
    }

    #[test]
    fn app_grid_reorder_settle_cancel_merge_folder_and_instant_mode() {
        use slint::Model;

        let tmp = std::env::temp_dir().join(format!("favor-reorder-anim-test-{}", std::process::id()));
        let apps_dir = tmp.join("applications");
        std::fs::create_dir_all(&apps_dir).unwrap();
        for (id, name) in [
            ("a.calc", "Calculator"),
            ("b.files", "Files"),
            ("c.term", "Terminal"),
            ("d.zoom", "Zoom"),
        ] {
            std::fs::write(
                apps_dir.join(format!("{id}.desktop")),
                format!("[Desktop Entry]\nType=Application\nName={name}\nExec={id}\n"),
            )
            .unwrap();
        }

        // Tilt helper responds proportionally to horizontal motion and stays clamped within ±7°.
        let right_tilt = compute_drag_tilt(0.0, 40.0, 0.016);
        assert!((0.5..=7.0).contains(&right_tilt), "right_tilt={right_tilt}");
        let left_tilt = compute_drag_tilt(0.0, -40.0, 0.016);
        assert!((-7.0..=-0.5).contains(&left_tilt), "left_tilt={left_tilt}");

        // 1. With animations enabled: in-place model updates, smooth reorder, drop-settle,
        //    Esc cancel-return, drop-outside return, merge hover, and folder reorder.
        let mut settings = Settings::default();
        settings.appearance.animations = true;
        settings.locale.language = "en".into();
        let mut ov = OverviewLayer::new_software_with_dirs(1280, 800, 1.0, vec![tmp.clone()], &settings).unwrap();
        ov.prepare_open(1);
        ov.component.invoke_clear_search_focus();
        ov.set_progress(1.0);
        ov.set_apps_progress(1.0);
        update_timers_and_animations();
        let _ = ov.render_software_if_needed();

        let initial_apps_model = ov.component.get_apps();
        let initial_folder_model = ov.component.get_folder_apps();

        // Pick up Calculator (index 0) and drag to the gap after Terminal (slot 2).
        let (cx, cy) = icon_center(&ov, 0);
        ov.on_pointer_motion(cx, cy);
        ov.on_pointer_button(0x110, true);
        let r2 = ov.slot_rect(2);
        let release_x = r2.x + r2.w - 4.0;
        let release_y = r2.y + 110.0;
        ov.on_pointer_motion(release_x, release_y);
        assert!(ov.is_app_dragging());
        assert!(ov.component.get_drag_tilt() > 0.0, "dragging right should apply positive tilt");
        assert_eq!(
            ov.component.get_apps(),
            initial_apps_model,
            "apps VecModel must be updated in place, not replaced"
        );

        // Release: Calculator moves to slot 2 and starts a smooth drop-settle animation.
        ov.on_pointer_button(0x110, false);
        assert!(!ov.is_app_dragging());
        assert!(ov.component.get_settle_active());
        assert_eq!(ov.component.get_settle_id().as_str(), "a.calc");
        assert!(!ov.component.get_settle_in_folder());
        assert!(!ov.component.get_settle_merge());
        assert!((ov.component.get_settle_from_x() - release_x).abs() < 0.01);
        assert!((ov.component.get_settle_from_y() - release_y).abs() < 0.01);
        let expected_to = ov.grid_icon_center_for_key("a.calc").expect("a.calc center");
        assert!((ov.component.get_settle_to_x() - expected_to.0).abs() < 0.01);
        assert!((ov.component.get_settle_to_y() - expected_to.1).abs() < 0.01);
        assert_eq!(
            ov.component.get_apps(),
            initial_apps_model,
            "apps VecModel pointer must stay identical across reorder"
        );
        // Row 0 in the model is still "a.calc", now at slot 2.
        assert_eq!(ov.apps_model.row_data(0).unwrap().id.as_str(), "a.calc");
        assert_eq!(ov.apps_model.row_data(0).unwrap().slot, 2);
        update_timers_and_animations();
        let _ = ov.render_software_if_needed();
        assert!(ov.has_active_animations(), "drop-settle and slot slide should animate");

        // Cancel with Escape: dragged tile smoothly returns to its original cell.
        let (fx, fy) = icon_center(&ov, 0); // Files is now at slot 0
        ov.on_pointer_motion(fx, fy);
        ov.on_pointer_button(0x110, true);
        ov.on_pointer_motion(fx + 180.0, fy + 40.0);
        assert!(ov.is_app_dragging());
        ov.on_key(0xff1b, None, true, false, false, false);
        assert!(!ov.is_app_dragging());
        assert!(ov.component.get_settle_active());
        assert_eq!(ov.component.get_settle_id().as_str(), "b.files");
        assert!((ov.component.get_settle_to_x() - fx).abs() < 0.01);
        assert!((ov.component.get_settle_to_y() - fy).abs() < 0.01);

        // Drop outside the grid: emits AppDroppedOutside and smoothly returns to origin cell.
        ov.on_pointer_motion(fx, fy);
        ov.on_pointer_button(0x110, true);
        ov.on_pointer_motion(640.0, 790.0);
        ov.on_pointer_button(0x110, false);
        assert!(ov.component.get_settle_active());
        assert_eq!(ov.component.get_settle_id().as_str(), "b.files");
        assert!((ov.component.get_settle_to_x() - fx).abs() < 0.01);
        assert!((ov.component.get_settle_to_y() - fy).abs() < 0.01);

        // Hover over another app (MERGE_INSET) sets drop_hover in place and merging triggers settle-merge.
        let (zx, zy) = icon_center(&ov, 3); // Zoom
        let (tx, ty) = icon_center(&ov, 1); // Terminal
        ov.on_pointer_motion(zx, zy);
        ov.on_pointer_button(0x110, true);
        ov.on_pointer_motion(tx, ty);
        let term_row = (0..ov.apps_model.row_count())
            .find_map(|i| ov.apps_model.row_data(i).filter(|r| r.id.as_str() == "c.term"))
            .expect("c.term row");
        assert!(term_row.drop_hover, "merge target should have drop_hover = true");
        ov.on_pointer_button(0x110, false);
        assert!(ov.component.get_settle_active());
        assert!(ov.component.get_settle_merge(), "dropping to merge should use merge settle");

        // Open the newly created folder and reorder inside it in place.
        ov.open_folder_named("Folder");
        assert_eq!(ov.component.get_folder_apps(), initial_folder_model);
        let f0 = ov.folder_slot_rect(0).expect("folder slot 0");
        let f1 = ov.folder_slot_rect(1).expect("folder slot 1");
        ov.on_pointer_motion(f0.x + 58.0, f0.y + 46.0);
        ov.on_pointer_button(0x110, true);
        ov.on_pointer_motion(f1.x + 58.0, f1.y + 46.0);
        assert!(ov.is_app_dragging());
        assert_eq!(ov.component.get_folder_apps(), initial_folder_model);
        ov.on_pointer_button(0x110, false);
        assert!(ov.component.get_settle_active());
        assert!(ov.component.get_settle_in_folder());
        assert_eq!(ov.folder_members().iter().map(|a| a.id.as_str()).collect::<Vec<_>>(), vec!["d.zoom", "c.term"]);

        // 2. With animations disabled: reorder & settle complete instantaneously with 0 idle redraws.
        drop(ov);
        settings.appearance.animations = false;
        let mut ov_off = OverviewLayer::new_software_with_dirs(1280, 800, 1.0, vec![tmp.clone()], &settings).unwrap();
        ov_off.prepare_open(1);
        ov_off.component.invoke_clear_search_focus();
        ov_off.set_progress(1.0);
        ov_off.set_apps_progress(1.0);
        update_timers_and_animations();
        let _ = ov_off.render_software_if_needed();

        let (x0, y0) = icon_center(&ov_off, 0);
        let r2 = ov_off.slot_rect(2);
        ov_off.on_pointer_motion(x0, y0);
        ov_off.on_pointer_button(0x110, true);
        ov_off.on_pointer_motion(r2.x + r2.w - 4.0, r2.y + 110.0);
        ov_off.on_pointer_button(0x110, false);
        update_timers_and_animations();
        assert!(ov_off.render_software_if_needed().is_some());
        update_timers_and_animations();
        assert!(!ov_off.has_active_animations(), "animations disabled: reorder/settle must be instant");
        assert!(ov_off.render_software_if_needed().is_none(), "animations disabled: 0 frames in idle");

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
