//! Desktop shell layer: greeting (top-left, reserved zone) and desktop icons from
//! `C:\Users\<user>\Desktop` on a 96×104 grid with drag-select, icon drag-repositioning
//! persisted in `.wili-layout.toml`, double-click launch, and desktop context menu.

use std::cell::RefCell;
use std::collections::{HashMap, HashSet};
use std::fs;
use std::io;
use std::path::{Path, PathBuf};
use std::rc::Rc;
use std::time::{Duration, Instant, SystemTime};

use slint::platform::software_renderer::{PremultipliedRgbaColor, RepaintBufferType};
use slint::platform::WindowEvent;
use slint::{ComponentHandle, Image, LogicalPosition, ModelRc, SharedString, VecModel};
use smithay::backend::egl::{EGLContext, EGLDisplay};
use wili_config::Settings;

use crate::clock;
use crate::gl_layer::GlLayer;
use crate::platform::{init_platform, with_prepared_adapter, LayerWindowAdapter};
use crate::topbar::{SoftwareFrame, TOP_BAR_HEIGHT};
use crate::ui::{DesktopItem, DesktopWindow, Greeting, Icons, MenuItem, Theme};

/// Desktop icon cell dimensions in logical pixels (matches `DesktopIcons` in `desktop.slint`).
pub const ICON_CELL_W: f32 = 96.0;
pub const ICON_CELL_H: f32 = 104.0;
pub const ICON_GAP_X: f32 = 8.0;
pub const ICON_GAP_Y: f32 = 4.0;
pub const DESKTOP_MARGIN_X: f32 = 24.0;
pub const DESKTOP_MARGIN_Y: f32 = 16.0;

const LAYOUT_FILE_NAME: &str = ".wili-layout.toml";
const DRAG_THRESHOLD_PX: f32 = 6.0;
const BAND_THRESHOLD_PX: f32 = 4.0;
const DOUBLE_CLICK_MAX_MS: u64 = 400;
const DOUBLE_CLICK_MAX_DIST: f32 = 8.0;
const THUMB_MAX_BYTES: u64 = 4 * 1024 * 1024;

/// Floating-point logical rectangle.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct RectF {
    pub x: f32,
    pub y: f32,
    pub w: f32,
    pub h: f32,
}

impl RectF {
    pub const fn new(x: f32, y: f32, w: f32, h: f32) -> Self {
        Self { x, y, w, h }
    }

    pub fn right(self) -> f32 {
        self.x + self.w
    }

    pub fn bottom(self) -> f32 {
        self.y + self.h
    }

    pub fn contains(self, px: f32, py: f32) -> bool {
        px >= self.x && px < self.right() && py >= self.y && py < self.bottom()
    }

    pub fn intersects(self, other: RectF) -> bool {
        self.w > 0.0
            && self.h > 0.0
            && other.w > 0.0
            && other.h > 0.0
            && self.x < other.right()
            && self.right() > other.x
            && self.y < other.bottom()
            && self.bottom() > other.y
    }
}

/// File category mapped to `DeskKinds` in `desktop.slint` and double-click opener.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum FileKind {
    Folder,
    Image,
    Video,
    Audio,
    Text,
    Code,
    Archive,
    Program,
    Document,
    Other,
}

impl FileKind {
    pub fn key(self) -> &'static str {
        match self {
            FileKind::Folder => "folder",
            FileKind::Image => "image",
            FileKind::Video => "video",
            FileKind::Audio => "audio",
            FileKind::Text => "text",
            FileKind::Code => "code",
            FileKind::Archive => "archive",
            FileKind::Program => "program",
            FileKind::Document => "document",
            FileKind::Other => "file",
        }
    }

    pub fn classify(path: &Path, is_dir: bool) -> Self {
        if is_dir {
            return FileKind::Folder;
        }
        let ext = path
            .extension()
            .and_then(|e| e.to_str())
            .unwrap_or("")
            .to_ascii_lowercase();
        match ext.as_str() {
            "png" | "jpg" | "jpeg" | "gif" | "webp" | "bmp" | "svg" | "ico" | "tif" | "tiff"
            | "avif" | "heic" => FileKind::Image,
            "mp4" | "mkv" | "webm" | "avi" | "mov" | "wmv" | "m4v" => FileKind::Video,
            "mp3" | "flac" | "ogg" | "opus" | "wav" | "m4a" | "aac" | "wma" => FileKind::Audio,
            "txt" | "md" | "log" | "ini" | "cfg" | "conf" | "toml" | "yaml" | "yml" | "csv" => {
                FileKind::Text
            }
            "rs" | "c" | "h" | "cpp" | "hpp" | "py" | "js" | "ts" | "sh" | "json" | "xml"
            | "html" | "css" | "slint" | "java" | "go" => FileKind::Code,
            "zip" | "7z" | "rar" | "tar" | "gz" | "xz" | "bz2" | "zst" | "iso" => FileKind::Archive,
            "exe" | "msi" | "bat" | "cmd" | "lnk" | "appimage" | "flatpakref" => FileKind::Program,
            "pdf" | "doc" | "docx" | "odt" | "xls" | "xlsx" | "ods" | "ppt" | "pptx" | "odp"
            | "rtf" | "epub" => FileKind::Document,
            _ => FileKind::Other,
        }
    }
}

/// One scanned file or folder on the Desktop.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DesktopEntry {
    pub name: String,
    pub path: PathBuf,
    pub is_dir: bool,
    pub kind: FileKind,
    pub size: u64,
    pub modified: Option<SystemTime>,
}

/// Resolves `C:\Users\<user_name>\Desktop` under `winos_root`.
pub fn desktop_dir(winos_root: &Path, user_name: &str) -> PathBuf {
    let trimmed = user_name.trim();
    let user = if trimmed.is_empty() { "User" } else { trimmed };
    winos_root
        .join("drive_c")
        .join("Users")
        .join(user)
        .join("Desktop")
}

/// Returns the launch command `(program, args)` for double-clicking `entry`.
pub fn open_command_for_entry(entry: &DesktopEntry) -> (String, Vec<String>) {
    let path_str = entry.path.to_string_lossy().into_owned();
    if entry.is_dir {
        return ("wili-files".into(), vec![path_str]);
    }
    let ext = entry
        .path
        .extension()
        .and_then(|e| e.to_str())
        .unwrap_or("")
        .to_ascii_lowercase();
    if ext == "exe" {
        return ("winos".into(), vec![path_str]);
    }
    match entry.kind {
        FileKind::Image => ("wili-viewer".into(), vec![path_str]),
        FileKind::Text | FileKind::Code => ("wili-text".into(), vec![path_str]),
        _ => ("xdg-open".into(), vec![path_str]),
    }
}

/// Lists non-hidden entries in `dir`, folders first then case-insensitive natural sort.
pub fn scan_desktop_dir(dir: &Path) -> Vec<DesktopEntry> {
    let Ok(rd) = fs::read_dir(dir) else {
        return Vec::new();
    };
    let mut entries = Vec::new();
    for item in rd.flatten() {
        let name = item.file_name().to_string_lossy().into_owned();
        if name.starts_with('.') || name.ends_with(".winos_meta") {
            continue;
        }
        let path = item.path();
        let meta = fs::metadata(&path).or_else(|_| item.metadata());
        let (is_dir, size, modified) = match meta {
            Ok(m) => (m.is_dir(), if m.is_dir() { 0 } else { m.len() }, m.modified().ok()),
            Err(_) => (false, 0, None),
        };
        let kind = FileKind::classify(&path, is_dir);
        entries.push(DesktopEntry {
            name,
            path,
            is_dir,
            kind,
            size,
            modified,
        });
    }
    entries.sort_by(|a, b| {
        b.is_dir
            .cmp(&a.is_dir)
            .then_with(|| a.name.to_lowercase().cmp(&b.name.to_lowercase()))
            .then_with(|| a.name.cmp(&b.name))
    });
    entries
}

/// Picks the first unused folder path `base`, `base (2)`, `base (3)`… inside `dir`.
pub fn unique_folder_path(dir: &Path, base: &str) -> PathBuf {
    let base = if base.trim().is_empty() { "New folder" } else { base.trim() };
    let first = dir.join(base);
    if !first.exists() {
        return first;
    }
    for n in 2..=9999 {
        let candidate = dir.join(format!("{base} ({n})"));
        if !candidate.exists() {
            return candidate;
        }
    }
    dir.join(format!("{base}-{}", std::process::id()))
}

/// Grid cell coordinates: `col = 0` is the rightmost column, `row = 0` is the top row.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct GridCell {
    pub col: u32,
    pub row: u32,
}

/// Usable desktop bounds and optional greeting exclusion rectangle.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct GridBounds {
    pub area: RectF,
    pub greeting_exclusion: Option<RectF>,
}

impl GridBounds {
    /// Computes usable desktop icon area from output size, dock exclusive insets, and greeting box.
    pub fn from_output(
        width: f32,
        height: f32,
        dock_insets: (f32, f32, f32), // (bottom, left, right)
        greeting_exclusion: Option<RectF>,
    ) -> Self {
        let (dock_bottom, dock_left, dock_right) = dock_insets;
        let left = DESKTOP_MARGIN_X + dock_left.max(0.0);
        let top = TOP_BAR_HEIGHT as f32 + DESKTOP_MARGIN_Y;
        let right = (width - DESKTOP_MARGIN_X - dock_right.max(0.0)).max(left + ICON_CELL_W);
        let bottom = (height - DESKTOP_MARGIN_Y - dock_bottom.max(0.0)).max(top + ICON_CELL_H);
        Self {
            area: RectF::new(left, top, right - left, bottom - top),
            greeting_exclusion,
        }
    }

    pub fn cols(&self) -> u32 {
        let step_x = ICON_CELL_W + ICON_GAP_X;
        (((self.area.w + ICON_GAP_X) / step_x).floor() as i32).max(1) as u32
    }

    pub fn rows(&self) -> u32 {
        let step_y = ICON_CELL_H + ICON_GAP_Y;
        (((self.area.h + ICON_GAP_Y) / step_y).floor() as i32).max(1) as u32
    }

    /// Pixel rectangle for `cell` (right-to-left columns, top-to-bottom rows).
    pub fn cell_rect(&self, cell: GridCell) -> RectF {
        let step_x = ICON_CELL_W + ICON_GAP_X;
        let step_y = ICON_CELL_H + ICON_GAP_Y;
        let x = self.area.right() - ICON_CELL_W - (cell.col as f32) * step_x;
        let y = self.area.y + (cell.row as f32) * step_y;
        RectF::new(x, y, ICON_CELL_W, ICON_CELL_H)
    }

    /// True if `cell` lies within the grid bounds and does not overlap the greeting zone.
    pub fn is_valid_cell(&self, cell: GridCell) -> bool {
        if cell.col >= self.cols() || cell.row >= self.rows() {
            return false;
        }
        let rect = self.cell_rect(cell);
        if rect.x < self.area.x - 0.5 || rect.bottom() > self.area.bottom() + 0.5 {
            return false;
        }
        if let Some(excl) = self.greeting_exclusion {
            if rect.intersects(excl) {
                return false;
            }
        }
        true
    }

    /// Returns all valid cells in macOS column-major order (right-to-left, top-to-bottom).
    pub fn valid_cells_in_order(&self) -> Vec<GridCell> {
        let cols = self.cols();
        let rows = self.rows();
        let mut out = Vec::with_capacity((cols * rows) as usize);
        for col in 0..cols {
            for row in 0..rows {
                let cell = GridCell { col, row };
                if self.is_valid_cell(cell) {
                    out.push(cell);
                }
            }
        }
        out
    }

    /// Finds the closest valid unoccupied cell to the top-left icon coordinate `(x, y)`.
    pub fn nearest_free_cell(
        &self,
        x: f32,
        y: f32,
        occupied: &HashSet<GridCell>,
    ) -> Option<GridCell> {
        let target_cx = x + ICON_CELL_W * 0.5;
        let target_cy = y + ICON_CELL_H * 0.5;
        let mut best: Option<(GridCell, f32)> = None;
        for cell in self.valid_cells_in_order() {
            if occupied.contains(&cell) {
                continue;
            }
            let r = self.cell_rect(cell);
            let dx = (r.x + ICON_CELL_W * 0.5) - target_cx;
            let dy = (r.y + ICON_CELL_H * 0.5) - target_cy;
            let dist2 = dx * dx + dy * dy;
            if best.is_none_or(|(_, b)| dist2 < b) {
                best = Some((cell, dist2));
            }
        }
        best.map(|(c, _)| c)
    }
}

/// Persisted icon positions (`filename -> GridCell`) from `.wili-layout.toml`.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct SavedLayout {
    pub positions: HashMap<String, GridCell>,
}

impl SavedLayout {
    pub fn load(desktop_dir: &Path) -> Self {
        let path = desktop_dir.join(LAYOUT_FILE_NAME);
        fs::read_to_string(path)
            .map(|raw| Self::parse_toml(&raw))
            .unwrap_or_default()
    }

    /// Saves atomically to `<desktop_dir>/.wili-layout.toml`.
    pub fn save(&self, desktop_dir: &Path) -> io::Result<()> {
        fs::create_dir_all(desktop_dir)?;
        let path = desktop_dir.join(LAYOUT_FILE_NAME);
        let tmp = desktop_dir.join(format!("{LAYOUT_FILE_NAME}.tmp"));
        fs::write(&tmp, self.to_toml())?;
        fs::rename(&tmp, &path)
    }

    pub fn to_toml(&self) -> String {
        let mut keys: Vec<&String> = self.positions.keys().collect();
        keys.sort();
        let mut out = String::from("# WiLi Desktop icon positions (column from right, row from top)\n[positions]\n");
        for k in keys {
            if let Some(cell) = self.positions.get(k) {
                out.push('"');
                out.push_str(&escape_toml_key(k));
                out.push_str(&format!("\" = [{}, {}]\n", cell.col, cell.row));
            }
        }
        out
    }

    pub fn parse_toml(raw: &str) -> Self {
        let mut positions = HashMap::new();
        let mut in_positions = false;
        for line in raw.lines() {
            let trimmed = line.trim();
            if trimmed.is_empty() || trimmed.starts_with('#') {
                continue;
            }
            if trimmed.starts_with('[') && trimmed.ends_with(']') {
                in_positions = trimmed == "[positions]";
                continue;
            }
            if !in_positions {
                continue;
            }
            if let Some((key, val)) = split_toml_kv(trimmed) {
                if let Some((col, row)) = parse_cell_pair(val) {
                    positions.insert(key, GridCell { col, row });
                }
            }
        }
        Self { positions }
    }
}

fn escape_toml_key(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    for ch in s.chars() {
        match ch {
            '\\' => out.push_str("\\\\"),
            '"' => out.push_str("\\\""),
            '\n' => out.push_str("\\n"),
            '\r' => out.push_str("\\r"),
            '\t' => out.push_str("\\t"),
            c => out.push(c),
        }
    }
    out
}

fn split_toml_kv(line: &str) -> Option<(String, &str)> {
    let bytes = line.as_bytes();
    if bytes.first() == Some(&b'"') {
        let mut key = String::new();
        let mut chars = line[1..].char_indices();
        while let Some((idx, ch)) = chars.next() {
            match ch {
                '\\' => {
                    let (_, esc) = chars.next()?;
                    match esc {
                        '\\' => key.push('\\'),
                        '"' => key.push('"'),
                        'n' => key.push('\n'),
                        'r' => key.push('\r'),
                        't' => key.push('\t'),
                        other => key.push(other),
                    }
                }
                '"' => {
                    let rest = line[1 + idx + 1..].trim_start();
                    let val = rest.strip_prefix('=')?.trim();
                    return Some((key, val));
                }
                other => key.push(other),
            }
        }
        None
    } else {
        let (k, v) = line.split_once('=')?;
        Some((k.trim().to_string(), v.trim()))
    }
}

fn parse_cell_pair(val: &str) -> Option<(u32, u32)> {
    let val = val.split('#').next().unwrap_or(val).trim();
    let inner = val.strip_prefix('[')?.strip_suffix(']')?;
    let mut parts = inner.split(',');
    let col = parts.next()?.trim().parse::<u32>().ok()?;
    let row = parts.next()?.trim().parse::<u32>().ok()?;
    if parts.next().is_some() {
        return None;
    }
    Some((col, row))
}

/// Computed desktop icon placement.
#[derive(Debug, Clone, PartialEq)]
pub struct PlacedIcon {
    pub name: String,
    pub cell: GridCell,
    pub x: f32,
    pub y: f32,
}

/// Computes non-overlapping grid placements for `names`, honouring `saved` positions while
/// excluding `bounds.greeting_exclusion` and handling overflow gracefully.
pub fn layout_desktop_icons(
    names: &[String],
    saved: &SavedLayout,
    bounds: &GridBounds,
) -> Vec<PlacedIcon> {
    let valid_cells = bounds.valid_cells_in_order();
    let mut occupied: HashSet<GridCell> = HashSet::new();
    let mut assigned: Vec<Option<GridCell>> = vec![None; names.len()];

    // Pass 1: honor saved positions that are valid, inside bounds, outside greeting, and unique.
    for (idx, name) in names.iter().enumerate() {
        if let Some(&cell) = saved.positions.get(name) {
            if bounds.is_valid_cell(cell) && occupied.insert(cell) {
                assigned[idx] = Some(cell);
            }
        }
    }

    // Pass 2: assign remaining entries to the first free valid cells (right-to-left, top-to-bottom).
    let mut next_valid = valid_cells.iter().copied();
    let mut overflow_idx: u32 = 0;
    let fallback_rows = bounds.rows().max(1);
    let fallback_cols = bounds.cols().max(1);

    let mut result = Vec::with_capacity(names.len());
    for (idx, name) in names.iter().enumerate() {
        if let Some(cell) = assigned[idx] {
            let r = bounds.cell_rect(cell);
            result.push(PlacedIcon {
                name: name.clone(),
                cell,
                x: r.x,
                y: r.y,
            });
            continue;
        }
        let free = next_valid.by_ref().find(|c| occupied.insert(*c));
        if let Some(cell) = free {
            let r = bounds.cell_rect(cell);
            result.push(PlacedIcon {
                name: name.clone(),
                cell,
                x: r.x,
                y: r.y,
            });
        } else {
            // Grid overflow: cascade neatly within usable area, never overlapping greeting if possible.
            let cell = valid_cells
                .last()
                .copied()
                .unwrap_or(GridCell {
                    col: overflow_idx / fallback_rows,
                    row: overflow_idx % fallback_rows,
                });
            let base = if valid_cells.is_empty() {
                let col = (overflow_idx / fallback_rows) % fallback_cols;
                let row = overflow_idx % fallback_rows;
                bounds.cell_rect(GridCell { col, row })
            } else {
                bounds.cell_rect(cell)
            };
            let cascade = ((overflow_idx % 8) as f32) * 8.0;
            let x = (base.x - cascade).clamp(bounds.area.x, (bounds.area.right() - ICON_CELL_W).max(bounds.area.x));
            let y = (base.y + cascade).clamp(bounds.area.y, (bounds.area.bottom() - ICON_CELL_H).max(bounds.area.y));
            overflow_idx += 1;
            result.push(PlacedIcon {
                name: name.clone(),
                cell,
                x,
                y,
            });
        }
    }

    result
}

/// Actions emitted by user interaction on the desktop layer.
#[derive(Debug, Clone, PartialEq)]
pub enum DesktopAction {
    Open(DesktopEntry),
    OpenContextMenu { x: f32, y: f32 },
}

/// Context menu items for the desktop background/icons.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum DesktopMenuAction {
    CreateFolder,
    Paste,
    Refresh,
    ChangeWallpaper,
    DesktopSettings,
}

impl DesktopMenuAction {
    pub fn from_index(idx: usize) -> Option<Self> {
        match idx {
            0 => Some(Self::CreateFolder),
            1 => Some(Self::Paste),
            2 => Some(Self::Refresh),
            3 => Some(Self::ChangeWallpaper),
            4 => Some(Self::DesktopSettings),
            _ => None,
        }
    }
}

#[derive(Debug, Clone)]
enum DragState {
    None,
    PendingIcon {
        idx: usize,
        start_x: f32,
        start_y: f32,
        ctrl: bool,
        was_selected: bool,
    },
    DraggingIcons {
        indices: Vec<usize>,
        origins: Vec<(f32, f32)>,
        start_x: f32,
        start_y: f32,
        dx: f32,
        dy: f32,
    },
    RubberBand {
        anchor_x: f32,
        anchor_y: f32,
        cur_x: f32,
        cur_y: f32,
        initial_selected: HashSet<usize>,
        active: bool,
    },
}

/// Embedded Slint `DesktopWindow` layer (greeting + icons), supporting GPU and software rendering.
pub struct DesktopLayer {
    component: DesktopWindow,
    adapter: Rc<LayerWindowAdapter>,
    actions: RefCell<Vec<DesktopAction>>,
    logical_size: (u32, u32),
    scale: f32,
    dock_insets: (f32, f32, f32),
    desktop_path: PathBuf,
    entries: Vec<DesktopEntry>,
    placed: Vec<PlacedIcon>,
    saved_layout: SavedLayout,
    selected: HashSet<usize>,
    thumbs: HashMap<PathBuf, (Option<SystemTime>, Image)>,
    drag: DragState,
    last_pointer: (f32, f32),
    pointer_inside: bool,
    last_click: Option<(usize, Instant, f32, f32)>,
    sw_buf: Vec<PremultipliedRgbaColor>,
    sw_rgba: Vec<u8>,
}

impl DesktopLayer {
    /// Creates a GPU-accelerated `DesktopWindow` layer sharing the compositor's EGL context.
    pub fn new_gl(
        display: &EGLDisplay,
        share: &EGLContext,
        logical_w: u32,
        logical_h: u32,
        scale: f32,
        winos_root: &Path,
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
        Self::finish_init(adapter, logical_w, logical_h, scale, winos_root, settings)
    }

    /// Creates a software-rendered `DesktopWindow` layer (Pixman fallback and tests).
    pub fn new_software(
        logical_w: u32,
        logical_h: u32,
        scale: f32,
        winos_root: &Path,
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
        Self::finish_init(adapter, logical_w, logical_h, scale, winos_root, settings)
    }

    fn finish_init(
        adapter: Rc<LayerWindowAdapter>,
        logical_w: u32,
        logical_h: u32,
        scale: f32,
        winos_root: &Path,
        settings: &Settings,
    ) -> Result<Self, String> {
        let component = with_prepared_adapter(adapter.clone(), DesktopWindow::new)
            .map_err(|e| format!("DesktopWindow::new failed: {e}"))?;
        component
            .show()
            .map_err(|e| format!("DesktopWindow::show failed: {e}"))?;
        adapter.sync_initial_geometry(logical_w, logical_h, scale);

        let path = desktop_dir(winos_root, &settings.session.user_name);
        let mut layer = Self {
            component,
            adapter,
            actions: RefCell::new(Vec::new()),
            logical_size: (logical_w, logical_h),
            scale,
            dock_insets: (0.0, 0.0, 0.0),
            desktop_path: path,
            entries: Vec::new(),
            placed: Vec::new(),
            saved_layout: SavedLayout::default(),
            selected: HashSet::new(),
            thumbs: HashMap::new(),
            drag: DragState::None,
            last_pointer: (0.0, 0.0),
            pointer_inside: false,
            last_click: None,
            sw_buf: Vec::new(),
            sw_rgba: Vec::new(),
        };
        layer.apply_settings(settings, winos_root);
        layer.refresh_icons();
        Ok(layer)
    }

    pub fn logical_size(&self) -> (u32, u32) {
        self.logical_size
    }

    pub fn physical_size(&self) -> (u32, u32) {
        self.adapter.physical_size()
    }

    pub fn desktop_path(&self) -> &Path {
        &self.desktop_path
    }

    /// True while the user is actively dragging desktop icons or a rubber-band selection box.
    pub fn is_dragging(&self) -> bool {
        !matches!(self.drag, DragState::None)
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
            self.recompute_layout();
        }
        changed
    }

    /// Updates dock exclusive insets `(bottom, left, right)` so desktop icons avoid the dock.
    pub fn set_dock_insets(&mut self, insets: (f32, f32, f32)) {
        if (self.dock_insets.0 - insets.0).abs() > 0.5
            || (self.dock_insets.1 - insets.1).abs() > 0.5
            || (self.dock_insets.2 - insets.2).abs() > 0.5
        {
            self.dock_insets = insets;
            self.recompute_layout();
            self.adapter.request_redraw_now();
        }
    }

    /// Applies dark mode, accent colour, and animation settings through the shared helper.
    pub fn apply_theme(&mut self, theme: crate::ShellTheme) -> bool {
        let changed = crate::apply_theme_to_global(&self.component.global::<Theme>(), theme);
        let light_wp = !theme.dark;
        let wp_changed = self.component.get_light_wallpaper() != light_wp;
        if wp_changed {
            self.component.set_light_wallpaper(light_wp);
        }
        if changed || wp_changed {
            self.adapter.request_redraw_now();
        }
        changed || wp_changed
    }

    /// Current `Theme.accent` colour applied to this layer as `[r, g, b]`.
    pub fn theme_accent_rgb(&self) -> [u8; 3] {
        crate::theme_accent_rgb(&self.component.global::<Theme>())
    }

    /// Applies theme, language, greeting visibility, user name, and icon visibility from `Settings`.
    pub fn apply_settings(&mut self, settings: &Settings, winos_root: &Path) {
        wili_ui::apply_language(&settings.locale.language);
        let _ = crate::apply_theme_to_global(
            &self.component.global::<Theme>(),
            crate::ShellTheme::from_settings(settings),
        );

        let light_wp = !settings.appearance.dark;
        if self.component.get_light_wallpaper() != light_wp {
            self.component.set_light_wallpaper(light_wp);
        }
        let greeting_toggled = self.component.get_show_greeting() != settings.desktop.greeting;
        if greeting_toggled {
            self.component.set_show_greeting(settings.desktop.greeting);
        }
        let icons_toggled = self.component.get_show_icons() != settings.desktop.icons;
        if icons_toggled {
            self.component.set_show_icons(settings.desktop.icons);
        }

        let new_path = desktop_dir(winos_root, &settings.session.user_name);
        let path_changed = new_path != self.desktop_path;
        if path_changed {
            self.desktop_path = new_path;
            self.selected.clear();
            self.thumbs.clear();
        }

        self.update_greeting(settings);
        if path_changed || icons_toggled {
            self.refresh_icons();
        } else if greeting_toggled {
            self.recompute_layout();
        }
        self.adapter.request_redraw_now();
    }

    /// Updates `Greeting` global (`part_of_day`, `user_name`, `long_date`).
    /// Returns `true` only if any displayed greeting field actually changed.
    pub fn update_greeting(&mut self, settings: &Settings) -> bool {
        let dt = clock::now(&settings.locale.timezone);
        let part = clock::part_of_day(dt.hour);
        let user = settings.session.user_name.trim();
        let user = if user.is_empty() { "User" } else { user };
        let date_str = clock::long_date(&dt, &settings.locale.language);

        let g = self.component.global::<Greeting>();
        let mut changed = false;
        if g.get_part_of_day() != part {
            g.set_part_of_day(part);
            changed = true;
        }
        if g.get_user_name().as_str() != user {
            g.set_user_name(SharedString::from(user));
            changed = true;
        }
        if g.get_long_date().as_str() != date_str {
            g.set_long_date(SharedString::from(date_str));
            changed = true;
        }
        if changed && self.component.get_show_greeting() {
            self.recompute_layout();
        }
        changed
    }

    /// Returns the greeting exclusion rectangle in desktop layer coordinates (if greeting is shown).
    pub fn greeting_exclusion_rect(&self) -> Option<RectF> {
        if !self.component.get_show_greeting() {
            return None;
        }
        let rw = self.component.get_greeting_reserved_width().max(260.0);
        let rh = self.component.get_greeting_reserved_height().max(120.0);
        Some(RectF::new(0.0, TOP_BAR_HEIGHT as f32, rw, rh))
    }

    /// Computes current grid bounds accounting for output size, dock insets, and greeting zone.
    pub fn grid_bounds(&self) -> GridBounds {
        GridBounds::from_output(
            self.logical_size.0 as f32,
            self.logical_size.1 as f32,
            self.dock_insets,
            self.greeting_exclusion_rect(),
        )
    }

    /// Re-scans the Desktop folder and reloads `.wili-layout.toml`, refreshing the Slint model.
    pub fn refresh_icons(&mut self) {
        if !self.component.get_show_icons() {
            self.entries.clear();
            self.placed.clear();
            self.selected.clear();
            self.component
                .set_items(ModelRc::new(VecModel::from(Vec::<DesktopItem>::new())));
            self.adapter.request_redraw_now();
            return;
        }
        let prev_selected_names: HashSet<String> = self
            .selected
            .iter()
            .filter_map(|&i| self.entries.get(i).map(|e| e.name.clone()))
            .collect();

        self.entries = scan_desktop_dir(&self.desktop_path);
        self.saved_layout = SavedLayout::load(&self.desktop_path);
        self.selected = self
            .entries
            .iter()
            .enumerate()
            .filter_map(|(i, e)| prev_selected_names.contains(&e.name).then_some(i))
            .collect();
        self.recompute_layout();
        self.adapter.request_redraw_now();
    }

    /// Creates a new uniquely named folder on Desktop near `(near_x, near_y)`, persists its cell,
    /// and refreshes the desktop icons.
    pub fn create_new_folder_near(&mut self, near_x: f32, near_y: f32) -> io::Result<PathBuf> {
        fs::create_dir_all(&self.desktop_path)?;
        let base = self.component.get_tr_new_folder();
        let target = unique_folder_path(&self.desktop_path, base.as_str());
        fs::create_dir(&target)?;
        if let Some(name) = target.file_name().map(|n| n.to_string_lossy().into_owned()) {
            let bounds = self.grid_bounds();
            let occupied: HashSet<GridCell> = self.placed.iter().map(|p| p.cell).collect();
            if let Some(cell) =
                bounds.nearest_free_cell(near_x - ICON_CELL_W * 0.5, near_y - ICON_CELL_H * 0.5, &occupied)
            {
                self.saved_layout.positions.insert(name, cell);
                let _ = self.saved_layout.save(&self.desktop_path);
            }
        }
        self.refresh_icons();
        Ok(target)
    }

    /// Copies the app's `.desktop` file onto the desktop as a launcher shortcut, placed in the
    /// free cell nearest to output-local `(near_x, near_y)`.
    pub fn add_app_shortcut_near(&mut self, desktop_file: &Path, near_x: f32, near_y: f32) -> io::Result<PathBuf> {
        use std::os::unix::fs::PermissionsExt;
        fs::create_dir_all(&self.desktop_path)?;
        let file_name = desktop_file.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_else(|| "app.desktop".into());
        let mut target = self.desktop_path.join(&file_name);
        let stem = file_name.trim_end_matches(".desktop").to_string();
        let mut n = 2;
        while target.exists() {
            target = self.desktop_path.join(format!("{stem} ({n}).desktop"));
            n += 1;
        }
        let mut text = fs::read_to_string(desktop_file)?;
        if !text.contains("X-WiLi-Trusted") {
            text = text.replacen("[Desktop Entry]", "[Desktop Entry]\nX-WiLi-Trusted=true", 1);
        }
        fs::write(&target, text)?;
        let _ = fs::set_permissions(&target, fs::Permissions::from_mode(0o755));
        if let Some(name) = target.file_name().map(|n| n.to_string_lossy().into_owned()) {
            let bounds = self.grid_bounds();
            let occupied: HashSet<GridCell> = self.placed.iter().map(|p| p.cell).collect();
            if let Some(cell) =
                bounds.nearest_free_cell(near_x - ICON_CELL_W * 0.5, near_y - ICON_CELL_H * 0.5, &occupied)
            {
                self.saved_layout.positions.insert(name, cell);
                let _ = self.saved_layout.save(&self.desktop_path);
            }
        }
        self.refresh_icons();
        Ok(target)
    }

    /// Builds localized `MenuItem` entries for the desktop context menu (`ContextMenu`).
    pub fn context_menu_items(&self, can_paste: bool) -> Vec<MenuItem> {
        let icons = self.component.global::<Icons>();
        vec![
            MenuItem {
                title: self.component.get_tr_create_folder(),
                icon: icons.get_folder(),
                danger: false,
                separator_before: false,
                enabled: true,
            },
            MenuItem {
                title: self.component.get_tr_paste(),
                icon: icons.get_paste(),
                danger: false,
                separator_before: false,
                enabled: can_paste,
            },
            MenuItem {
                title: self.component.get_tr_refresh(),
                icon: icons.get_refresh(),
                danger: false,
                separator_before: false,
                enabled: true,
            },
            MenuItem {
                title: self.component.get_tr_change_wallpaper(),
                icon: icons.get_palette(),
                danger: false,
                separator_before: true,
                enabled: true,
            },
            MenuItem {
                title: self.component.get_tr_desktop_settings(),
                icon: icons.get_settings(),
                danger: false,
                separator_before: false,
                enabled: true,
            },
        ]
    }

    fn recompute_layout(&mut self) {
        let bounds = self.grid_bounds();
        let names: Vec<String> = self.entries.iter().map(|e| e.name.clone()).collect();
        self.placed = layout_desktop_icons(&names, &self.saved_layout, &bounds);
        self.push_items_to_slint();
    }

    fn thumbnail_for(&mut self, entry: &DesktopEntry) -> Image {
        if entry.kind != FileKind::Image || entry.size == 0 || entry.size > THUMB_MAX_BYTES {
            return Image::default();
        }
        let ext = entry
            .path
            .extension()
            .and_then(|e| e.to_str())
            .unwrap_or("")
            .to_ascii_lowercase();
        if !matches!(ext.as_str(), "png" | "jpg" | "jpeg" | "svg") {
            return Image::default();
        }
        if let Some((mtime, img)) = self.thumbs.get(&entry.path) {
            if *mtime == entry.modified {
                return img.clone();
            }
        }
        let img = Image::load_from_path(&entry.path).unwrap_or_default();
        self.thumbs
            .insert(entry.path.clone(), (entry.modified, img.clone()));
        img
    }

    fn push_items_to_slint(&mut self) {
        let entries = self.entries.clone();
        let placed = self.placed.clone();
        let selected = self.selected.clone();
        let drag_offsets: HashMap<usize, (f32, f32)> = match &self.drag {
            DragState::DraggingIcons {
                indices,
                origins,
                dx,
                dy,
                ..
            } => indices
                .iter()
                .zip(origins.iter())
                .map(|(&idx, &(ox, oy))| (idx, (ox + dx, oy + dy)))
                .collect(),
            _ => HashMap::new(),
        };

        let mut items = Vec::with_capacity(entries.len());
        for (i, entry) in entries.iter().enumerate() {
            let (x, y) = drag_offsets
                .get(&i)
                .copied()
                .or_else(|| placed.get(i).map(|p| (p.x, p.y)))
                .unwrap_or((0.0, 0.0));
            let thumb = self.thumbnail_for(entry);
            items.push(DesktopItem {
                name: SharedString::from(entry.name.as_str()),
                kind: SharedString::from(entry.kind.key()),
                thumb,
                x,
                y,
                selected: selected.contains(&i),
            });
        }
        self.component.set_items(ModelRc::new(VecModel::from(items)));
    }

    fn icon_at(&self, x: f32, y: f32) -> Option<usize> {
        if !self.component.get_show_icons() {
            return None;
        }
        for i in (0..self.placed.len()).rev() {
            let p = &self.placed[i];
            if RectF::new(p.x, p.y, ICON_CELL_W, ICON_CELL_H).contains(x, y) {
                return Some(i);
            }
        }
        None
    }

    /// Delivers pointer motion in desktop-layer logical coordinates.
    pub fn on_pointer_motion(&mut self, x: f32, y: f32) {
        self.last_pointer = (x, y);
        self.pointer_inside = true;

        match &mut self.drag {
            DragState::None => {
                let _ = self.adapter.dispatch_event(WindowEvent::PointerMoved {
                    position: LogicalPosition::new(x, y),
                });
            }
            DragState::PendingIcon {
                idx,
                start_x,
                start_y,
                ..
            } => {
                let dx = x - *start_x;
                let dy = y - *start_y;
                if dx * dx + dy * dy >= DRAG_THRESHOLD_PX * DRAG_THRESHOLD_PX {
                    let clicked_idx = *idx;
                    let sx = *start_x;
                    let sy = *start_y;
                    let mut indices: Vec<usize> = if self.selected.contains(&clicked_idx) {
                        self.selected.iter().copied().collect()
                    } else {
                        self.selected.clear();
                        self.selected.insert(clicked_idx);
                        vec![clicked_idx]
                    };
                    indices.sort();
                    let origins: Vec<(f32, f32)> = indices
                        .iter()
                        .map(|&i| self.placed.get(i).map(|p| (p.x, p.y)).unwrap_or((0.0, 0.0)))
                        .collect();
                    self.drag = DragState::DraggingIcons {
                        indices,
                        origins,
                        start_x: sx,
                        start_y: sy,
                        dx,
                        dy,
                    };
                    self.push_items_to_slint();
                    self.adapter.request_redraw_now();
                }
            }
            DragState::DraggingIcons {
                start_x,
                start_y,
                dx,
                dy,
                ..
            } => {
                *dx = x - *start_x;
                *dy = y - *start_y;
                self.push_items_to_slint();
                self.adapter.request_redraw_now();
            }
            DragState::RubberBand {
                anchor_x,
                anchor_y,
                cur_x,
                cur_y,
                initial_selected,
                active,
            } => {
                *cur_x = x;
                *cur_y = y;
                let bx = anchor_x.min(*cur_x);
                let by = anchor_y.min(*cur_y);
                let bw = (anchor_x.max(*cur_x) - bx).max(0.0);
                let bh = (anchor_y.max(*cur_y) - by).max(0.0);
                if bw >= BAND_THRESHOLD_PX || bh >= BAND_THRESHOLD_PX {
                    *active = true;
                }
                if *active {
                    let band_rect = RectF::new(bx, by, bw, bh);
                    self.component.set_band(true);
                    self.component.set_band_x(bx);
                    self.component.set_band_y(by);
                    self.component.set_band_w(bw);
                    self.component.set_band_h(bh);
                    let mut next_sel = initial_selected.clone();
                    for (i, p) in self.placed.iter().enumerate() {
                        if RectF::new(p.x, p.y, ICON_CELL_W, ICON_CELL_H).intersects(band_rect) {
                            next_sel.insert(i);
                        }
                    }
                    if next_sel != self.selected {
                        self.selected = next_sel;
                        self.push_items_to_slint();
                    }
                    self.adapter.request_redraw_now();
                }
            }
        }
    }

    /// Delivers pointer exit from the desktop layer.
    pub fn on_pointer_leave(&mut self) {
        if self.pointer_inside {
            self.pointer_inside = false;
            let _ = self.adapter.dispatch_event(WindowEvent::PointerExited);
        }
    }

    /// Delivers a pointer button press/release (Linux evdev code) with `ctrl_held`.
    pub fn on_pointer_button(&mut self, evdev_button: u32, pressed: bool, ctrl_held: bool) {
        let (x, y) = self.last_pointer;
        const BTN_LEFT: u32 = 0x110;
        const BTN_RIGHT: u32 = 0x111;

        if evdev_button == BTN_RIGHT && pressed {
            if let Some(idx) = self.icon_at(x, y) {
                if !self.selected.contains(&idx) {
                    self.selected.clear();
                    self.selected.insert(idx);
                    self.push_items_to_slint();
                    self.adapter.request_redraw_now();
                }
            }
            self.drag = DragState::None;
            self.component.set_band(false);
            self.actions
                .borrow_mut()
                .push(DesktopAction::OpenContextMenu { x, y });
            return;
        }

        if evdev_button != BTN_LEFT {
            return;
        }

        if pressed {
            if let Some(idx) = self.icon_at(x, y) {
                let was_selected = self.selected.contains(&idx);
                if !ctrl_held && !was_selected {
                    self.selected.clear();
                    self.selected.insert(idx);
                    self.push_items_to_slint();
                    self.adapter.request_redraw_now();
                }
                self.drag = DragState::PendingIcon {
                    idx,
                    start_x: x,
                    start_y: y,
                    ctrl: ctrl_held,
                    was_selected,
                };
            } else {
                let initial_selected = if ctrl_held {
                    self.selected.clone()
                } else {
                    if !self.selected.is_empty() {
                        self.selected.clear();
                        self.push_items_to_slint();
                        self.adapter.request_redraw_now();
                    }
                    HashSet::new()
                };
                self.drag = DragState::RubberBand {
                    anchor_x: x,
                    anchor_y: y,
                    cur_x: x,
                    cur_y: y,
                    initial_selected,
                    active: false,
                };
            }
            return;
        }

        // Left button released.
        let prev = std::mem::replace(&mut self.drag, DragState::None);
        match prev {
            DragState::None => {}
            DragState::PendingIcon {
                idx,
                start_x,
                start_y,
                ctrl,
                was_selected,
            } => {
                if ctrl {
                    if was_selected {
                        self.selected.remove(&idx);
                    } else {
                        self.selected.insert(idx);
                    }
                    self.push_items_to_slint();
                    self.adapter.request_redraw_now();
                    self.last_click = None;
                } else {
                    let now = Instant::now();
                    let is_double = self.last_click.is_some_and(|(prev_idx, prev_t, px, py)| {
                        prev_idx == idx
                            && now.duration_since(prev_t)
                                <= Duration::from_millis(DOUBLE_CLICK_MAX_MS)
                            && (start_x - px).hypot(start_y - py) <= DOUBLE_CLICK_MAX_DIST
                    });
                    if is_double {
                        self.last_click = None;
                        if let Some(entry) = self.entries.get(idx).cloned() {
                            self.actions.borrow_mut().push(DesktopAction::Open(entry));
                        }
                    } else {
                        self.last_click = Some((idx, now, start_x, start_y));
                        if self.selected.len() != 1 || !self.selected.contains(&idx) {
                            self.selected.clear();
                            self.selected.insert(idx);
                            self.push_items_to_slint();
                            self.adapter.request_redraw_now();
                        }
                    }
                }
            }
            DragState::DraggingIcons {
                indices,
                origins,
                dx,
                dy,
                ..
            } => {
                self.last_click = None;
                self.commit_icon_drag(&indices, &origins, dx, dy);
            }
            DragState::RubberBand { active, .. } => {
                if active {
                    self.component.set_band(false);
                    self.adapter.request_redraw_now();
                }
            }
        }
    }

    fn commit_icon_drag(&mut self, indices: &[usize], origins: &[(f32, f32)], dx: f32, dy: f32) {
        let bounds = self.grid_bounds();
        let dragged_set: HashSet<usize> = indices.iter().copied().collect();
        let mut occupied: HashSet<GridCell> = self
            .placed
            .iter()
            .enumerate()
            .filter(|(i, _)| !dragged_set.contains(i))
            .map(|(_, p)| p.cell)
            .collect();

        // Snapshot current non-dragged cells so they stay put if they were auto-placed.
        for (i, p) in self.placed.iter().enumerate() {
            if !dragged_set.contains(&i) {
                self.saved_layout
                    .positions
                    .entry(p.name.clone())
                    .or_insert(p.cell);
            }
        }

        for (&idx, &(ox, oy)) in indices.iter().zip(origins.iter()) {
            let Some(entry) = self.entries.get(idx) else {
                continue;
            };
            if let Some(cell) = bounds.nearest_free_cell(ox + dx, oy + dy, &occupied) {
                occupied.insert(cell);
                self.saved_layout.positions.insert(entry.name.clone(), cell);
            }
        }
        let _ = self.saved_layout.save(&self.desktop_path);
        self.recompute_layout();
        self.adapter.request_redraw_now();
    }

    /// Handles keyboard keys when the desktop layer has keyboard focus (`Enter`, `Escape`, `F5`).
    pub fn on_key(&mut self, keysym: u32, pressed: bool) {
        if !pressed {
            return;
        }
        match keysym {
            0xff0d | 0xff8d => {
                let mut sel: Vec<usize> = self.selected.iter().copied().collect();
                sel.sort();
                for idx in sel {
                    if let Some(entry) = self.entries.get(idx).cloned() {
                        self.actions.borrow_mut().push(DesktopAction::Open(entry));
                    }
                }
            }
            0xff1b => {
                if !self.selected.is_empty() {
                    self.selected.clear();
                    self.push_items_to_slint();
                    self.adapter.request_redraw_now();
                }
            }
            0xffc2 => {
                // F5
                self.refresh_icons();
            }
            _ => {}
        }
    }

    pub fn take_actions(&self) -> Vec<DesktopAction> {
        std::mem::take(&mut *self.actions.borrow_mut())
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

#[cfg(test)]
mod tests {
    use super::*;
    use crate::platform::update_timers_and_animations;
    use std::sync::atomic::{AtomicU64, Ordering};

    static TEST_SEQ: AtomicU64 = AtomicU64::new(0);

    struct TempDir(PathBuf);
    impl TempDir {
        fn new(tag: &str) -> Self {
            let n = TEST_SEQ.fetch_add(1, Ordering::Relaxed);
            let p = std::env::temp_dir().join(format!("wili-desk-{tag}-{}-{n}", std::process::id()));
            let _ = fs::remove_dir_all(&p);
            fs::create_dir_all(&p).expect("create temp dir");
            Self(p)
        }
    }
    impl Drop for TempDir {
        fn drop(&mut self) {
            let _ = fs::remove_dir_all(&self.0);
        }
    }

    #[test]
    fn icon_layout_avoids_greeting_zone_and_handles_overflow() {
        // Small desktop where the left half of top rows is occupied by the greeting.
        let excl = RectF::new(0.0, 34.0, 420.0, 220.0);
        let bounds = GridBounds::from_output(640.0, 480.0, (80.0, 0.0, 0.0), Some(excl));

        let names: Vec<String> = (0..40).map(|i| format!("item-{i:02}.txt")).collect();
        let placed = layout_desktop_icons(&names, &SavedLayout::default(), &bounds);
        assert_eq!(placed.len(), names.len());

        // Every valid-grid placed item must NOT intersect the greeting exclusion box.
        let valid_count = bounds.valid_cells_in_order().len();
        assert!(valid_count > 0 && valid_count < names.len(), "test should exercise overflow");
        for p in &placed[..valid_count] {
            let r = RectF::new(p.x, p.y, ICON_CELL_W, ICON_CELL_H);
            assert!(
                !r.intersects(excl),
                "icon {} at ({}, {}) intersected greeting zone {excl:?}",
                p.name,
                p.x,
                p.y
            );
        }

        // First two items go top-to-bottom in the rightmost column (col 0).
        assert_eq!(placed[0].cell, GridCell { col: 0, row: 0 });
        assert_eq!(placed[1].cell, GridCell { col: 0, row: 1 });
        assert!(placed[0].x > excl.right());

        // Overflow items still stay within usable desktop bounds without panicking.
        for p in &placed[valid_count..] {
            assert!(p.x >= bounds.area.x - 0.5 && p.x + ICON_CELL_W <= bounds.area.right() + 0.5);
            assert!(p.y >= bounds.area.y - 0.5 && p.y + ICON_CELL_H <= bounds.area.bottom() + 0.5);
        }
    }

    #[test]
    fn saved_layout_roundtrip_and_greeting_relocation() {
        let dir = TempDir::new("layout");
        let mut saved = SavedLayout::default();
        saved
            .positions
            .insert("Notes \"1\".txt".into(), GridCell { col: 2, row: 1 });
        saved
            .positions
            .insert("Проекты".into(), GridCell { col: 0, row: 3 });
        saved
            .positions
            .insert("InGreeting.txt".into(), GridCell { col: 5, row: 0 });
        saved.save(&dir.0).expect("save layout");

        let reloaded = SavedLayout::load(&dir.0);
        assert_eq!(reloaded, saved);

        // Greeting occupies top-left (col 5 on an ~800px desktop).
        let excl = RectF::new(0.0, 34.0, 420.0, 220.0);
        let bounds = GridBounds::from_output(800.0, 600.0, (80.0, 0.0, 0.0), Some(excl));
        let names = vec![
            "Notes \"1\".txt".to_string(),
            "Проекты".to_string(),
            "InGreeting.txt".to_string(),
        ];
        let placed = layout_desktop_icons(&names, &reloaded, &bounds);
        assert_eq!(placed[0].cell, GridCell { col: 2, row: 1 });
        assert_eq!(placed[1].cell, GridCell { col: 0, row: 3 });
        // Item saved inside greeting zone must be relocated outside greeting.
        let r = RectF::new(placed[2].x, placed[2].y, ICON_CELL_W, ICON_CELL_H);
        assert!(!r.intersects(excl), "relocated icon must not intersect greeting");
    }

    #[test]
    fn open_command_dispatch_matches_file_types() {
        let mk = |name: &str, is_dir: bool| {
            let p = PathBuf::from(format!("/tmp/{name}"));
            DesktopEntry {
                name: name.into(),
                kind: FileKind::classify(&p, is_dir),
                path: p,
                is_dir,
                size: 10,
                modified: None,
            }
        };
        assert_eq!(open_command_for_entry(&mk("Docs", true)).0, "wili-files");
        assert_eq!(open_command_for_entry(&mk("Setup.EXE", false)).0, "winos");
        assert_eq!(open_command_for_entry(&mk("photo.png", false)).0, "wili-viewer");
        assert_eq!(open_command_for_entry(&mk("notes.md", false)).0, "wili-text");
        assert_eq!(open_command_for_entry(&mk("main.rs", false)).0, "wili-text");
        assert_eq!(open_command_for_entry(&mk("archive.zip", false)).0, "xdg-open");
    }

    #[test]
    fn software_desktop_layer_renders_selects_drags_and_sleeps_idle() {
        let dir = TempDir::new("layer");
        let mut settings = Settings::default();
        settings.session.user_name = "Tester".into();
        settings.appearance.animations = false;
        let desk = desktop_dir(&dir.0, &settings.session.user_name);
        fs::create_dir_all(&desk).expect("create desktop dir");
        fs::create_dir(desk.join("Projects")).expect("create folder");
        fs::write(desk.join("readme.txt"), "hello").expect("write file");

        let mut layer = DesktopLayer::new_software(1280, 720, 1.0, &dir.0, &settings)
            .expect("create software desktop layer");
        update_timers_and_animations();
        assert!(layer.needs_redraw());
        let frame = layer
            .render_software_if_needed()
            .expect("initial desktop render");
        assert_eq!((frame.width, frame.height), (1280, 720));

        // Idle: zero redraws.
        update_timers_and_animations();
        assert!(!layer.needs_redraw());
        assert!(!layer.has_active_animations());
        assert!(layer.render_software_if_needed().is_none());

        // Drag icon 0 to a new position and verify layout is persisted.
        let p0 = layer.placed[0].clone();
        layer.on_pointer_motion(p0.x + 20.0, p0.y + 20.0);
        layer.on_pointer_button(0x110, true, false);
        layer.on_pointer_motion(p0.x - 120.0, p0.y + 110.0);
        assert!(layer.is_dragging());
        layer.on_pointer_button(0x110, false, false);
        assert!(!layer.is_dragging());
        let persisted = SavedLayout::load(&desk);
        assert!(persisted.positions.contains_key(&p0.name));
        assert_ne!(persisted.positions[&p0.name], p0.cell);
    }
}
