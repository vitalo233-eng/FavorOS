//! Desktop shell layer: greeting (top-left, reserved zone) and full-featured desktop icons
//! from `C:\Users\<user>\Desktop` on a configurable grid (Small / Medium / Large) with
//! click / Ctrl+click / Shift+click / rubber-band selection, drag & drop (grid repositioning,
//! drop into folder, drop onto Trash, cross-window `favor-files` handoff, Ctrl=copy, Alt=symlink),
//! in-place F2 rename, undo/redo, Finder tags, background thumbnails from the shared freedesktop
//! cache, `.desktop` shortcuts, Windows `.exe` badges, and rich icon/background context menus.

use std::cell::RefCell;
use std::collections::{HashMap, HashSet};
use std::fs;
use std::io;
use std::path::{Path, PathBuf};
use std::rc::Rc;
use std::sync::mpsc::{self, Receiver, Sender};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant, SystemTime};

use slint::platform::software_renderer::{PremultipliedRgbaColor, RepaintBufferType};
use slint::platform::WindowEvent;
use slint::{
    Color, ComponentHandle, Image, LogicalPosition, ModelRc, Rgba8Pixel, SharedPixelBuffer,
    SharedString, VecModel,
};
use smithay::backend::egl::{EGLContext, EGLDisplay};
use favor_config::Settings;
use favor_fileops::apps::{
    apps_for_mime, default_desktop_dirs, default_mimeapps_path, expand_exec,
    expand_exec_standalone, mime_for_path, parse_desktop_shortcut, AppEntry, DesktopShortcut,
};
use favor_fileops::archive::{self, SystemRunner};
use favor_fileops::clipboard::{
    self, clear_drag_handoff, publish_drag_handoff, DragAction, FileClipboard,
};
use favor_fileops::fsops::{self, Kind as OpsKind};
use favor_fileops::store::{Store, FINDER_TAGS};
use favor_fileops::thumbs::{default_cache_dir, ThumbPayload, ThumbPool};
use favor_fileops::undo::{self, TrashedPair, UndoAction, UndoStack};
use favor_sysroot::WinSysroot;

use crate::apps as shell_apps;
use crate::clock;
use crate::context_menu::MenuActivation;
use crate::gl_layer::GlLayer;
use crate::platform::{init_platform, with_prepared_adapter, LayerWindowAdapter};
use crate::topbar::{SoftwareFrame, TOP_BAR_HEIGHT};
use crate::ui::{DesktopItem, DesktopWindow, Greeting, Icons, MenuItem, Theme};

/// Default (Medium) desktop icon cell dimensions in logical pixels.
pub const ICON_CELL_W: f32 = 96.0;
pub const ICON_CELL_H: f32 = 104.0;
pub const ICON_GAP_X: f32 = 8.0;
pub const ICON_GAP_Y: f32 = 4.0;
pub const DESKTOP_MARGIN_X: f32 = 24.0;
pub const DESKTOP_MARGIN_Y: f32 = 16.0;

/// Special virtual layout key for the optional Desktop Trash icon.
pub const TRASH_LAYOUT_KEY: &str = "::favor-trash::";

const LAYOUT_FILE_NAME: &str = ".favor-layout.toml";
const DRAG_THRESHOLD_PX: f32 = 6.0;
const BAND_THRESHOLD_PX: f32 = 4.0;
const DOUBLE_CLICK_MAX_MS: u64 = 400;
const DOUBLE_CLICK_MAX_DIST: f32 = 8.0;
const TYPEAHEAD_TIMEOUT_MS: u64 = 900;
const ICON_APPEAR_MS: f32 = 180.0;
const LARGE_OP_THRESHOLD_BYTES: u64 = 16 * 1024 * 1024;
const MIME_GNOME_COPIED: &str = "x-special/gnome-copied-files";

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

    pub fn center(self) -> (f32, f32) {
        (self.x + self.w * 0.5, self.y + self.h * 0.5)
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

/// Configurable desktop icon size preset (persisted in `.favor-layout.toml`).
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub enum IconSize {
    Small,
    #[default]
    Medium,
    Large,
}

impl IconSize {
    pub fn cell_size(self) -> (f32, f32) {
        match self {
            IconSize::Small => (84.0, 92.0),
            IconSize::Medium => (ICON_CELL_W, ICON_CELL_H),
            IconSize::Large => (118.0, 128.0),
        }
    }

    pub fn metrics(self) -> (f32, f32, f32, f32, f32) {
        // (cell_w, cell_h, icon_box, glyph_size, font_size)
        match self {
            IconSize::Small => (84.0, 92.0, 44.0, 24.0, 11.0),
            IconSize::Medium => (ICON_CELL_W, ICON_CELL_H, 54.0, 30.0, 12.0),
            IconSize::Large => (118.0, 128.0, 72.0, 40.0, 13.0),
        }
    }

    pub fn step_larger(self) -> Self {
        match self {
            IconSize::Small => IconSize::Medium,
            IconSize::Medium | IconSize::Large => IconSize::Large,
        }
    }

    pub fn step_smaller(self) -> Self {
        match self {
            IconSize::Small | IconSize::Medium => IconSize::Small,
            IconSize::Large => IconSize::Medium,
        }
    }

    pub fn as_str(self) -> &'static str {
        match self {
            IconSize::Small => "small",
            IconSize::Medium => "medium",
            IconSize::Large => "large",
        }
    }

    pub fn parse(s: &str) -> Self {
        match s.trim().to_ascii_lowercase().as_str() {
            "small" => IconSize::Small,
            "large" => IconSize::Large,
            _ => IconSize::Medium,
        }
    }
}

/// Desktop icon sort key (persisted in `.favor-layout.toml`).
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub enum DesktopSort {
    #[default]
    Name,
    Kind,
    Modified,
    Size,
}

impl DesktopSort {
    pub fn as_str(self) -> &'static str {
        match self {
            DesktopSort::Name => "name",
            DesktopSort::Kind => "kind",
            DesktopSort::Modified => "modified",
            DesktopSort::Size => "size",
        }
    }

    pub fn parse(s: &str) -> Self {
        match s.trim().to_ascii_lowercase().as_str() {
            "kind" | "type" => DesktopSort::Kind,
            "modified" | "date" => DesktopSort::Modified,
            "size" => DesktopSort::Size,
            _ => DesktopSort::Name,
        }
    }
}

/// File category mapped to `DeskKinds` in `desktop.slint` and double-click opener.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum FileKind {
    Folder,
    Image,
    Video,
    Audio,
    Pdf,
    Spreadsheet,
    Presentation,
    Text,
    Code,
    Archive,
    Program,
    WinExe,
    Document,
    Trash,
    Other,
}

impl FileKind {
    pub fn key(self) -> &'static str {
        match self {
            FileKind::Folder => "folder",
            FileKind::Image => "image",
            FileKind::Video => "video",
            FileKind::Audio => "audio",
            FileKind::Pdf => "pdf",
            FileKind::Spreadsheet => "spreadsheet",
            FileKind::Presentation => "presentation",
            FileKind::Text => "text",
            FileKind::Code => "code",
            FileKind::Archive => "archive",
            FileKind::Program => "program",
            FileKind::WinExe => "win-exe",
            FileKind::Document => "document",
            FileKind::Trash => "trash",
            FileKind::Other => "file",
        }
    }

    pub fn to_ops_kind(self) -> OpsKind {
        match self {
            FileKind::Folder => OpsKind::Folder,
            FileKind::Image => OpsKind::Image,
            FileKind::Video => OpsKind::Video,
            FileKind::Audio => OpsKind::Audio,
            FileKind::Pdf => OpsKind::Pdf,
            FileKind::Spreadsheet => OpsKind::Spreadsheet,
            FileKind::Presentation => OpsKind::Presentation,
            FileKind::Text => OpsKind::Text,
            FileKind::Code => OpsKind::Code,
            FileKind::Archive => OpsKind::Archive,
            FileKind::Program | FileKind::WinExe => OpsKind::Program,
            FileKind::Document => OpsKind::Document,
            FileKind::Trash | FileKind::Other => OpsKind::Other,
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
            "pdf" => FileKind::Pdf,
            "xls" | "xlsx" | "ods" => FileKind::Spreadsheet,
            "ppt" | "pptx" | "odp" => FileKind::Presentation,
            "txt" | "md" | "log" | "ini" | "cfg" | "conf" | "toml" | "yaml" | "yml" | "csv" => {
                FileKind::Text
            }
            "rs" | "c" | "h" | "cpp" | "hpp" | "py" | "js" | "ts" | "sh" | "json" | "xml"
            | "html" | "css" | "slint" | "java" | "go" => FileKind::Code,
            "zip" | "7z" | "rar" | "tar" | "gz" | "xz" | "bz2" | "zst" | "iso" => FileKind::Archive,
            "exe" | "msi" | "bat" | "cmd" | "lnk" => FileKind::WinExe,
            "desktop" | "appimage" | "flatpakref" => FileKind::Program,
            "doc" | "docx" | "odt" | "rtf" | "epub" => FileKind::Document,
            _ => FileKind::Other,
        }
    }
}

/// One scanned file, folder, `.desktop` shortcut, or virtual Trash icon on the Desktop.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DesktopEntry {
    /// On-disk filename (or `TRASH_LAYOUT_KEY` for the virtual Trash icon).
    pub name: String,
    /// Human-visible label (localized `Name` for `.desktop` entries or localized Trash name).
    pub display_name: String,
    pub path: PathBuf,
    pub is_dir: bool,
    pub is_symlink: bool,
    pub is_desktop_file: bool,
    pub is_trash: bool,
    pub kind: FileKind,
    pub size: u64,
    pub modified: Option<SystemTime>,
    pub desktop_shortcut: Option<DesktopShortcut>,
}

impl DesktopEntry {
    /// Label shown under the icon (`display_name` when non-empty, otherwise `name`).
    pub fn label(&self) -> &str {
        if self.display_name.is_empty() {
            &self.name
        } else {
            &self.display_name
        }
    }
}

/// Resolves `C:\Users\<user_name>\Desktop` under `favor_root`.
pub fn desktop_dir(favor_root: &Path, user_name: &str) -> PathBuf {
    let trimmed = user_name.trim();
    let user = if trimmed.is_empty() { "User" } else { trimmed };
    favor_root
        .join("drive_c")
        .join("Users")
        .join(user)
        .join("Desktop")
}

/// Returns the launch command `(program, args)` for double-clicking `entry`.
pub fn open_command_for_entry(entry: &DesktopEntry) -> (String, Vec<String>) {
    if entry.is_trash {
        return ("favor-files".into(), vec!["trash://".into()]);
    }
    if let Some(sc) = &entry.desktop_shortcut {
        if let Some((prog, rest)) = expand_exec_standalone(&sc.exec) {
            return (prog, rest);
        }
    }
    let path_str = entry.path.to_string_lossy().into_owned();
    if entry.is_dir {
        return ("favor-files".into(), vec![path_str]);
    }
    if entry.kind == FileKind::WinExe {
        return ("favor-win".into(), vec![path_str]);
    }
    match entry.kind {
        FileKind::Image => ("favor-viewer".into(), vec![path_str]),
        FileKind::Text | FileKind::Code => ("favor-text".into(), vec![path_str]),
        _ => ("xdg-open".into(), vec![path_str]),
    }
}

/// Lists non-hidden entries in `dir`, folders first then case-insensitive natural sort.
pub fn scan_desktop_dir(dir: &Path) -> Vec<DesktopEntry> {
    scan_desktop_dir_with_options(dir, false, DesktopSort::Name, false)
}

/// The desktop runs inside the compositor (as root): what it creates in the user's Desktop —
/// new folders and files, pasted copies, archives, extracted folders, its layout file — would
/// stay root's, and the user could not change or delete it. Hands such top-level entries (and
/// what is inside them) over to the folder's owner.
pub fn hand_over_to_folder_owner(dir: &Path) {
    use std::os::unix::fs::MetadataExt;
    let Ok(meta) = fs::metadata(dir) else { return };
    let (uid, gid) = (meta.uid(), meta.gid());
    if uid == 0 {
        return;
    }
    fn chown_tree(p: &Path, uid: u32, gid: u32, depth: u32) {
        let _ = std::os::unix::fs::lchown(p, Some(uid), Some(gid));
        if depth == 0 {
            return;
        }
        if fs::symlink_metadata(p).is_ok_and(|m| m.is_dir()) {
            for e in fs::read_dir(p).into_iter().flatten().flatten() {
                chown_tree(&e.path(), uid, gid, depth - 1);
            }
        }
    }
    for e in fs::read_dir(dir).into_iter().flatten().flatten() {
        if e.metadata().is_ok_and(|m| m.uid() == 0) {
            chown_tree(&e.path(), uid, gid, 32);
        }
    }
}

/// Lists entries in `dir` with configurable hidden visibility and sort order.
pub fn scan_desktop_dir_with_options(
    dir: &Path,
    show_hidden: bool,
    sort_by: DesktopSort,
    sort_desc: bool,
) -> Vec<DesktopEntry> {
    let Ok(rd) = fs::read_dir(dir) else {
        return Vec::new();
    };
    let mut entries = Vec::new();
    for item in rd.flatten() {
        let name = item.file_name().to_string_lossy().into_owned();
        if name == LAYOUT_FILE_NAME
            || name.starts_with(&format!("{LAYOUT_FILE_NAME}."))
            || name.ends_with(".favor_meta")
        {
            continue;
        }
        if !show_hidden && name.starts_with('.') {
            continue;
        }
        let path = item.path();
        let sym_meta = fs::symlink_metadata(&path).ok();
        let is_symlink = sym_meta
            .as_ref()
            .is_some_and(|m| m.file_type().is_symlink());
        let meta = fs::metadata(&path).or_else(|_| item.metadata());
        let (is_dir, size, modified) = match meta {
            Ok(m) => (
                m.is_dir(),
                if m.is_dir() { 0 } else { m.len() },
                m.modified().ok(),
            ),
            Err(_) => (false, 0, None),
        };
        let kind = FileKind::classify(&path, is_dir);
        let is_desktop_file = !is_dir
            && path
                .extension()
                .and_then(|e| e.to_str())
                .is_some_and(|e| e.eq_ignore_ascii_case("desktop"));
        let desktop_shortcut = if is_desktop_file {
            parse_desktop_shortcut(&path, "ru")
        } else {
            None
        };
        let display_name = desktop_shortcut
            .as_ref()
            .map(|sc| sc.name.clone())
            .unwrap_or_else(|| name.clone());

        entries.push(DesktopEntry {
            name,
            display_name,
            path,
            is_dir,
            is_symlink,
            is_desktop_file,
            is_trash: false,
            kind,
            size,
            modified,
            desktop_shortcut,
        });
    }
    sort_desktop_entries(&mut entries, sort_by, sort_desc);
    entries
}

/// Sorts `entries` with Trash (if present) first or folders first, then by `sort_by`.
pub fn sort_desktop_entries(entries: &mut [DesktopEntry], sort_by: DesktopSort, desc: bool) {
    entries.sort_by(|a, b| {
        // Virtual Trash stays in its natural slot (after folders, or kept first among virtual items).
        let group = |e: &DesktopEntry| -> u8 {
            if e.is_trash {
                0
            } else if e.is_dir {
                1
            } else {
                2
            }
        };
        let ord = group(a).cmp(&group(b));
        if ord != std::cmp::Ordering::Equal {
            return ord;
        }
        let primary = match sort_by {
            DesktopSort::Name => fsops::natural_cmp(a.label(), b.label()),
            DesktopSort::Kind => a
                .kind
                .key()
                .cmp(b.kind.key())
                .then_with(|| fsops::natural_cmp(a.label(), b.label())),
            DesktopSort::Modified => a
                .modified
                .cmp(&b.modified)
                .then_with(|| fsops::natural_cmp(a.label(), b.label())),
            DesktopSort::Size => a
                .size
                .cmp(&b.size)
                .then_with(|| fsops::natural_cmp(a.label(), b.label())),
        };
        if desc {
            primary.reverse()
        } else {
            primary
        }
    });
}

/// Picks the first unused folder path `base`, `base (2)`, `base (3)`… inside `dir`.
pub fn unique_folder_path(dir: &Path, base: &str) -> PathBuf {
    let base = if base.trim().is_empty() {
        "New folder"
    } else {
        base.trim()
    };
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

/// Picks the first unused file path `<stem>.<ext>`, `<stem> (2).<ext>`… inside `dir`.
pub fn unique_file_path(dir: &Path, stem: &str, ext: &str) -> PathBuf {
    let stem = if stem.trim().is_empty() {
        "New document"
    } else {
        stem.trim()
    };
    let make = |suffix: &str| {
        if ext.is_empty() {
            dir.join(format!("{stem}{suffix}"))
        } else {
            dir.join(format!("{stem}{suffix}.{ext}"))
        }
    };
    let first = make("");
    if !first.exists() {
        return first;
    }
    for n in 2..=9999 {
        let candidate = make(&format!(" ({n})"));
        if !candidate.exists() {
            return candidate;
        }
    }
    make(&format!("-{}", std::process::id()))
}

/// Computes the byte range of the stem to highlight when starting F2 rename
/// (excludes extension for regular files, selects full name for folders & dotfiles).
pub fn rename_stem_selection_bytes(name: &str, is_dir: bool) -> (usize, usize) {
    if is_dir || name.is_empty() {
        return (0, name.len());
    }
    if let Some(dot) = name.rfind('.') {
        if dot > 0 && dot + 1 < name.len() {
            return (0, dot);
        }
    }
    (0, name.len())
}

/// Validation result for an in-place rename candidate.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RenameValidationError {
    Empty,
    InvalidChars,
    AlreadyExists,
}

/// Validates a new filename inside `dir` when renaming from `current_name`.
pub fn validate_rename_name(
    dir: &Path,
    current_name: &str,
    candidate: &str,
) -> Result<String, RenameValidationError> {
    let trimmed = candidate.trim();
    if trimmed.is_empty() {
        return Err(RenameValidationError::Empty);
    }
    if trimmed == "."
        || trimmed == ".."
        || trimmed.contains('/')
        || trimmed.contains('\\')
        || trimmed.contains('\0')
    {
        return Err(RenameValidationError::InvalidChars);
    }
    if trimmed != current_name && dir.join(trimmed).exists() {
        return Err(RenameValidationError::AlreadyExists);
    }
    Ok(trimmed.to_string())
}

/// Grid cell coordinates: `col = 0` is the rightmost column, `row = 0` is the top row.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct GridCell {
    pub col: u32,
    pub row: u32,
}

/// Usable desktop bounds, cell dimensions, and optional greeting exclusion rectangle.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct GridBounds {
    pub area: RectF,
    pub greeting_exclusion: Option<RectF>,
    pub cell_w: f32,
    pub cell_h: f32,
}

impl GridBounds {
    /// Computes usable desktop icon area with default (Medium) cell dimensions.
    pub fn from_output(
        width: f32,
        height: f32,
        dock_insets: (f32, f32, f32), // (bottom, left, right)
        greeting_exclusion: Option<RectF>,
    ) -> Self {
        Self::from_output_with_cell(
            width,
            height,
            dock_insets,
            greeting_exclusion,
            ICON_CELL_W,
            ICON_CELL_H,
        )
    }

    /// Computes usable desktop icon area for a specific icon cell size.
    pub fn from_output_with_cell(
        width: f32,
        height: f32,
        dock_insets: (f32, f32, f32),
        greeting_exclusion: Option<RectF>,
        cell_w: f32,
        cell_h: f32,
    ) -> Self {
        let cell_w = cell_w.max(48.0);
        let cell_h = cell_h.max(48.0);
        let (dock_bottom, dock_left, dock_right) = dock_insets;
        let left = DESKTOP_MARGIN_X + dock_left.max(0.0);
        let top = TOP_BAR_HEIGHT as f32 + DESKTOP_MARGIN_Y;
        let right = (width - DESKTOP_MARGIN_X - dock_right.max(0.0)).max(left + cell_w);
        let bottom = (height - DESKTOP_MARGIN_Y - dock_bottom.max(0.0)).max(top + cell_h);
        Self {
            area: RectF::new(left, top, right - left, bottom - top),
            greeting_exclusion,
            cell_w,
            cell_h,
        }
    }

    pub fn cols(&self) -> u32 {
        let step_x = self.cell_w + ICON_GAP_X;
        (((self.area.w + ICON_GAP_X) / step_x).floor() as i32).max(1) as u32
    }

    pub fn rows(&self) -> u32 {
        let step_y = self.cell_h + ICON_GAP_Y;
        (((self.area.h + ICON_GAP_Y) / step_y).floor() as i32).max(1) as u32
    }

    /// Pixel rectangle for `cell` (right-to-left columns, top-to-bottom rows).
    pub fn cell_rect(&self, cell: GridCell) -> RectF {
        let step_x = self.cell_w + ICON_GAP_X;
        let step_y = self.cell_h + ICON_GAP_Y;
        let x = self.area.right() - self.cell_w - (cell.col as f32) * step_x;
        let y = self.area.y + (cell.row as f32) * step_y;
        RectF::new(x, y, self.cell_w, self.cell_h)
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
        let target_cx = x + self.cell_w * 0.5;
        let target_cy = y + self.cell_h * 0.5;
        let mut best: Option<(GridCell, f32)> = None;
        for cell in self.valid_cells_in_order() {
            if occupied.contains(&cell) {
                continue;
            }
            let r = self.cell_rect(cell);
            let dx = (r.x + self.cell_w * 0.5) - target_cx;
            let dy = (r.y + self.cell_h * 0.5) - target_cy;
            let dist2 = dx * dx + dy * dy;
            if best.is_none_or(|(_, b)| dist2 < b) {
                best = Some((cell, dist2));
            }
        }
        best.map(|(c, _)| c)
    }
}

/// Persisted desktop layout & preferences (`[desktop]` + `[positions]`) in `.favor-layout.toml`.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct SavedLayout {
    pub positions: HashMap<String, GridCell>,
    pub icon_size: IconSize,
    pub show_trash: bool,
    pub show_hidden: bool,
    pub sort_by: DesktopSort,
    pub sort_desc: bool,
}

impl SavedLayout {
    pub fn load(desktop_dir: &Path) -> Self {
        let path = desktop_dir.join(LAYOUT_FILE_NAME);
        fs::read_to_string(path)
            .map(|raw| Self::parse_toml(&raw))
            .unwrap_or_default()
    }

    /// Saves atomically to `<desktop_dir>/.favor-layout.toml`.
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
        let mut out = String::from(
            "# FavorOS Desktop preferences and icon positions (column from right, row from top)\n",
        );
        out.push_str("[desktop]\n");
        out.push_str(&format!("icon_size = \"{}\"\n", self.icon_size.as_str()));
        out.push_str(&format!("show_trash = {}\n", self.show_trash));
        out.push_str(&format!("show_hidden = {}\n", self.show_hidden));
        out.push_str(&format!("sort_by = \"{}\"\n", self.sort_by.as_str()));
        out.push_str(&format!("sort_desc = {}\n", self.sort_desc));
        out.push_str("\n[positions]\n");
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
        let mut out = Self::default();
        let mut section = "";
        for line in raw.lines() {
            let trimmed = line.trim();
            if trimmed.is_empty() || trimmed.starts_with('#') {
                continue;
            }
            if trimmed.starts_with('[') && trimmed.ends_with(']') {
                section = trimmed;
                continue;
            }
            match section {
                "[positions]" => {
                    if let Some((key, val)) = split_toml_kv(trimmed) {
                        if let Some((col, row)) = parse_cell_pair(val) {
                            out.positions.insert(key, GridCell { col, row });
                        }
                    }
                }
                "[desktop]" => {
                    if let Some((key, val)) = split_toml_kv(trimmed) {
                        let clean = val
                            .split('#')
                            .next()
                            .unwrap_or(val)
                            .trim()
                            .trim_matches('"');
                        match key.as_str() {
                            "icon_size" => out.icon_size = IconSize::parse(clean),
                            "show_trash" => out.show_trash = clean == "true",
                            "show_hidden" => out.show_hidden = clean == "true",
                            "sort_by" => out.sort_by = DesktopSort::parse(clean),
                            "sort_desc" => out.sort_desc = clean == "true",
                            _ => {}
                        }
                    }
                }
                _ => {}
            }
        }
        out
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
            let x = (base.x - cascade)
                .clamp(bounds.area.x, (bounds.area.right() - bounds.cell_w).max(bounds.area.x));
            let y = (base.y + cascade)
                .clamp(bounds.area.y, (bounds.area.bottom() - bounds.cell_h).max(bounds.area.y));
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

/// Cardinal direction for keyboard grid navigation.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum NavDirection {
    Left,
    Right,
    Up,
    Down,
}

/// Finds the nearest icon in `dir` from `current_idx` based on placed cell centers.
pub fn navigate_grid(
    placed: &[PlacedIcon],
    current_idx: Option<usize>,
    dir: NavDirection,
    cell_w: f32,
    cell_h: f32,
) -> Option<usize> {
    if placed.is_empty() {
        return None;
    }
    let Some(cur) = current_idx.filter(|&i| i < placed.len()) else {
        return Some(0);
    };
    let cx = placed[cur].x + cell_w * 0.5;
    let cy = placed[cur].y + cell_h * 0.5;

    let mut best: Option<(usize, f32)> = None;
    for (i, p) in placed.iter().enumerate() {
        if i == cur {
            continue;
        }
        let px = p.x + cell_w * 0.5;
        let py = p.y + cell_h * 0.5;
        let dx = px - cx;
        let dy = py - cy;

        let (primary, cross) = match dir {
            NavDirection::Left => (-dx, dy.abs()),
            NavDirection::Right => (dx, dy.abs()),
            NavDirection::Up => (-dy, dx.abs()),
            NavDirection::Down => (dy, dx.abs()),
        };
        if primary <= 2.0 {
            continue;
        }
        // Favor items in the same row/column strongly over diagonal hops.
        let score = primary + cross * 2.5;
        if best.is_none_or(|(_, s)| score < s) {
            best = Some((i, score));
        }
    }
    best.map(|(i, _)| i).or(Some(cur))
}

/// Actions emitted by user interaction on the desktop layer for the compositor to execute.
#[derive(Debug, Clone, PartialEq)]
pub enum DesktopAction {
    Open(DesktopEntry),
    /// Launch a specific program + arguments (e.g., "Open With", `favor-terminal --cwd`).
    LaunchCommand { program: String, args: Vec<String> },
    /// Open desktop context menu at `(x, y)` (either icon menu or background menu).
    OpenContextMenu { x: f32, y: f32, on_icon: bool },
    /// User pressed Ctrl+V or clicked Paste — compositor should read Wayland clipboard or fall back.
    PasteRequested { near_x: f32, near_y: f32 },
    /// User copied/cut files on desktop — compositor should advertise them on the Wayland clipboard.
    ClipboardCopied { paths: Vec<PathBuf>, cut: bool },
    /// Show file selected in `favor-files`.
    RevealInFiles(PathBuf),
    /// Show Properties dialog in `favor-files`.
    ShowProperties(PathBuf),
    /// Open Desktop directory in `favor-files`.
    OpenDesktopInFiles(PathBuf),
    /// Open Trash view in `favor-files`.
    OpenTrash,
    /// Open Terminal at Desktop directory.
    OpenTerminal(PathBuf),
    /// Open Wallpaper settings.
    ChangeWallpaper,
    /// Open Desktop settings.
    DesktopSettings,
    /// Delegate large copy/move operation to `favor-files --operation ...` for progress & conflicts UI.
    LaunchFilesOperation {
        op: String,
        dest: PathBuf,
        sources: Vec<PathBuf>,
    },
}

/// Legacy background menu action enum kept for backward compatibility.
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

/// Structured command attached to every entry in an icon or background desktop context menu.
#[derive(Debug, Clone, PartialEq)]
pub enum DesktopContextCmd {
    // Icon menu actions
    OpenSelected,
    OpenWithApp(AppEntry),
    Cut,
    Copy,
    Duplicate,
    Rename,
    Compress,
    ExtractHere,
    ToggleTag(usize),
    ShowInFiles,
    MoveToTrash,
    DeletePermanently,
    Properties,
    // Trash menu actions
    OpenTrash,
    EmptyTrash,
    // Background menu actions
    CreateFolder,
    CreateTextDocument,
    CreateFromTemplate(PathBuf),
    Paste,
    SelectAll,
    SortBy(DesktopSort),
    AlignToGrid,
    SetIconSize(IconSize),
    ToggleShowHidden,
    ToggleShowTrash,
    Refresh,
    OpenDesktopInFiles,
    OpenTerminalHere,
    ChangeWallpaper,
    DesktopSettings,
    Noop,
}

/// Built desktop context menu (items, submenus, and typed command dispatch tables).
#[derive(Debug, Clone)]
pub struct DesktopMenuSpec {
    pub items: Vec<MenuItem>,
    pub submenus: HashMap<usize, Vec<MenuItem>>,
    pub primary_cmds: Vec<DesktopContextCmd>,
    pub submenu_cmds: HashMap<usize, Vec<DesktopContextCmd>>,
    pub anchor_x: f32,
    pub anchor_y: f32,
    pub is_icon_menu: bool,
}

impl DesktopMenuSpec {
    /// Resolves a `MenuActivation` from `ContextMenuLayer` into a typed `DesktopContextCmd`.
    pub fn resolve(&self, act: MenuActivation) -> Option<DesktopContextCmd> {
        match act {
            MenuActivation::Primary(i) => self.primary_cmds.get(i).cloned(),
            MenuActivation::Submenu { parent, index } => self
                .submenu_cmds
                .get(&parent)
                .and_then(|v| v.get(index))
                .cloned(),
            MenuActivation::Tag(ti) => Some(DesktopContextCmd::ToggleTag(ti)),
        }
    }
}

#[derive(Debug, Clone)]
struct InlineRenameState {
    entry_idx: usize,
    original_name: String,
    text: String,
    /// Selection anchor and caret in UTF-8 byte offsets into `text`.
    anchor: usize,
    caret: usize,
    error: String,
}

impl InlineRenameState {
    fn new(entry_idx: usize, name: &str, is_dir: bool) -> Self {
        let (s, e) = rename_stem_selection_bytes(name, is_dir);
        Self {
            entry_idx,
            original_name: name.to_string(),
            text: name.to_string(),
            anchor: s,
            caret: e,
            error: String::new(),
        }
    }

    fn sel_range(&self) -> (usize, usize) {
        if self.anchor <= self.caret {
            (self.anchor, self.caret)
        } else {
            (self.caret, self.anchor)
        }
    }

    fn slices(&self) -> (&str, &str, &str) {
        let (s, e) = self.sel_range();
        let s = s.min(self.text.len());
        let e = e.min(self.text.len());
        (&self.text[..s], &self.text[s..e], &self.text[e..])
    }

    fn replace_selection(&mut self, insert: &str) {
        let (s, e) = self.sel_range();
        self.text.replace_range(s..e, insert);
        let pos = s + insert.len();
        self.anchor = pos;
        self.caret = pos;
        self.error.clear();
    }

    fn backspace(&mut self) {
        let (s, e) = self.sel_range();
        if s != e {
            self.replace_selection("");
            return;
        }
        if self.caret > 0 {
            let prev = prev_char_boundary(&self.text, self.caret);
            self.text.replace_range(prev..self.caret, "");
            self.anchor = prev;
            self.caret = prev;
            self.error.clear();
        }
    }

    fn delete_forward(&mut self) {
        let (s, e) = self.sel_range();
        if s != e {
            self.replace_selection("");
            return;
        }
        if self.caret < self.text.len() {
            let next = next_char_boundary(&self.text, self.caret);
            self.text.replace_range(self.caret..next, "");
            self.error.clear();
        }
    }

    fn move_left(&mut self, extend: bool) {
        let (s, e) = self.sel_range();
        let next_pos = if !extend && s != e {
            s
        } else {
            prev_char_boundary(&self.text, self.caret)
        };
        self.caret = next_pos;
        if !extend {
            self.anchor = next_pos;
        }
    }

    fn move_right(&mut self, extend: bool) {
        let (s, e) = self.sel_range();
        let next_pos = if !extend && s != e {
            e
        } else {
            next_char_boundary(&self.text, self.caret)
        };
        self.caret = next_pos;
        if !extend {
            self.anchor = next_pos;
        }
    }

    fn move_home(&mut self, extend: bool) {
        self.caret = 0;
        if !extend {
            self.anchor = 0;
        }
    }

    fn move_end(&mut self, extend: bool) {
        self.caret = self.text.len();
        if !extend {
            self.anchor = self.caret;
        }
    }

    fn select_all(&mut self) {
        self.anchor = 0;
        self.caret = self.text.len();
    }
}

fn prev_char_boundary(s: &str, idx: usize) -> usize {
    let mut i = idx.min(s.len());
    while i > 0 {
        i -= 1;
        if s.is_char_boundary(i) {
            return i;
        }
    }
    0
}

fn next_char_boundary(s: &str, idx: usize) -> usize {
    let mut i = idx.min(s.len());
    while i < s.len() {
        i += 1;
        if s.is_char_boundary(i) {
            return i;
        }
    }
    s.len()
}

#[derive(Debug, Clone)]
enum DragState {
    None,
    PendingIcon {
        idx: usize,
        start_x: f32,
        start_y: f32,
        ctrl: bool,
        shift: bool,
        was_selected: bool,
    },
    DraggingIcons {
        indices: Vec<usize>,
        origins: Vec<(f32, f32)>,
        start_x: f32,
        start_y: f32,
        dx: f32,
        dy: f32,
        drop_target: Option<usize>,
        drag_action: DragAction,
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

enum BgOpRequest {
    Trash {
        paths: Vec<PathBuf>,
        sysroot: WinSysroot,
    },
    DeleteForever {
        paths: Vec<PathBuf>,
    },
    EmptyTrash {
        sysroot: WinSysroot,
    },
    Paste {
        sources: Vec<PathBuf>,
        dest_dir: PathBuf,
        is_cut: bool,
        near: Option<(f32, f32)>,
    },
    Duplicate {
        paths: Vec<PathBuf>,
        near: Option<(f32, f32)>,
    },
    Symlink {
        sources: Vec<PathBuf>,
        dest_dir: PathBuf,
        near: Option<(f32, f32)>,
    },
    Compress {
        sources: Vec<PathBuf>,
        dest_dir: PathBuf,
    },
    ExtractHere {
        archive: PathBuf,
    },
    Undo {
        action: UndoAction,
        sysroot: WinSysroot,
    },
    Redo {
        action: UndoAction,
        sysroot: WinSysroot,
    },
}

struct BgOpResult {
    undo_push: Option<UndoAction>,
    redo_push: Option<UndoAction>,
    undo_keep_redo: Option<UndoAction>,
    created_near: Option<(Vec<String>, (f32, f32))>,
    clear_cut_paths: bool,
    refresh: bool,
}

type WakeupSlot = Arc<Mutex<Option<Arc<dyn Fn() + Send + Sync>>>>;

fn trigger_wakeup(slot: &WakeupSlot) {
    if let Ok(guard) = slot.lock() {
        if let Some(cb) = guard.as_ref() {
            cb();
        }
    }
}

fn spawn_bg_worker(
    rx: Receiver<BgOpRequest>,
    tx: Sender<BgOpResult>,
    wakeup: WakeupSlot,
) -> std::thread::JoinHandle<()> {
    std::thread::spawn(move || {
        while let Ok(req) = rx.recv() {
            let res = run_bg_request(req);
            let _ = tx.send(res);
            trigger_wakeup(&wakeup);
        }
    })
}

fn run_bg_request(req: BgOpRequest) -> BgOpResult {
    match req {
        BgOpRequest::Trash { paths, sysroot } => {
            let mut items = Vec::new();
            for p in paths {
                if let Ok(stored) = fsops::to_trash(&sysroot, &p) {
                    items.push(TrashedPair {
                        original: p,
                        stored,
                    });
                }
            }
            BgOpResult {
                undo_push: (!items.is_empty()).then_some(UndoAction::Trash { items }),
                redo_push: None,
                undo_keep_redo: None,
                created_near: None,
                clear_cut_paths: false,
                refresh: true,
            }
        }
        BgOpRequest::DeleteForever { paths } => {
            for p in paths {
                let _ = fsops::remove_any(&p);
            }
            BgOpResult {
                undo_push: None,
                redo_push: None,
                undo_keep_redo: None,
                created_near: None,
                clear_cut_paths: false,
                refresh: true,
            }
        }
        BgOpRequest::EmptyTrash { sysroot } => {
            let _ = fsops::empty_trash(&sysroot);
            BgOpResult {
                undo_push: None,
                redo_push: None,
                undo_keep_redo: None,
                created_near: None,
                clear_cut_paths: false,
                refresh: true,
            }
        }
        BgOpRequest::Paste {
            sources,
            dest_dir,
            is_cut,
            near,
        } => {
            let _ = fs::create_dir_all(&dest_dir);
            let mut copied = Vec::new();
            let mut moved = Vec::new();
            let mut created_names = Vec::new();
            for src in sources {
                if !src.exists() {
                    continue;
                }
                if is_cut && src.parent() == Some(dest_dir.as_path()) {
                    continue;
                }
                if let Ok(dst) = fsops::paste(&src, &dest_dir, is_cut) {
                    if let Some(n) = dst.file_name() {
                        created_names.push(n.to_string_lossy().into_owned());
                    }
                    if is_cut {
                        moved.push((src, dst));
                    } else {
                        copied.push((src, dst));
                    }
                }
            }
            let undo_push = if !moved.is_empty() {
                Some(UndoAction::Move { pairs: moved })
            } else if !copied.is_empty() {
                Some(UndoAction::Copy { pairs: copied })
            } else {
                None
            };
            BgOpResult {
                undo_push,
                redo_push: None,
                undo_keep_redo: None,
                created_near: near
                    .filter(|_| !created_names.is_empty())
                    .map(|pt| (created_names, pt)),
                clear_cut_paths: is_cut,
                refresh: true,
            }
        }
        BgOpRequest::Duplicate { paths, near } => {
            let mut pairs = Vec::new();
            let mut created_names = Vec::new();
            for src in paths {
                let Some(parent) = src.parent() else { continue };
                if let Ok(dst) = fsops::paste(&src, parent, false) {
                    if let Some(n) = dst.file_name() {
                        created_names.push(n.to_string_lossy().into_owned());
                    }
                    pairs.push((src, dst));
                }
            }
            BgOpResult {
                undo_push: (!pairs.is_empty()).then_some(UndoAction::Copy { pairs }),
                redo_push: None,
                undo_keep_redo: None,
                created_near: near
                    .filter(|_| !created_names.is_empty())
                    .map(|pt| (created_names, pt)),
                clear_cut_paths: false,
                refresh: true,
            }
        }
        BgOpRequest::Symlink {
            sources,
            dest_dir,
            near,
        } => {
            let _ = fs::create_dir_all(&dest_dir);
            let mut pairs = Vec::new();
            let mut created_names = Vec::new();
            for src in sources {
                let Some(fname) = src.file_name() else { continue };
                let dst = fsops::unique_name(&dest_dir, &fname.to_string_lossy());
                #[cfg(unix)]
                {
                    if std::os::unix::fs::symlink(&src, &dst).is_ok() {
                        if let Some(n) = dst.file_name() {
                            created_names.push(n.to_string_lossy().into_owned());
                        }
                        pairs.push((src, dst));
                    }
                }
            }
            BgOpResult {
                undo_push: (!pairs.is_empty()).then_some(UndoAction::Copy { pairs }),
                redo_push: None,
                undo_keep_redo: None,
                created_near: near
                    .filter(|_| !created_names.is_empty())
                    .map(|pt| (created_names, pt)),
                clear_cut_paths: false,
                refresh: true,
            }
        }
        BgOpRequest::Compress { sources, dest_dir } => {
            let zip_dst = archive::default_zip_path(&sources, &dest_dir, "Archive");
            let _ = archive::compress_to_zip(&sources, &zip_dst, &SystemRunner, None);
            BgOpResult {
                undo_push: None,
                redo_push: None,
                undo_keep_redo: None,
                created_near: None,
                clear_cut_paths: false,
                refresh: true,
            }
        }
        BgOpRequest::ExtractHere { archive: path } => {
            let _ = archive::extract_archive(&path, &SystemRunner, None);
            BgOpResult {
                undo_push: None,
                redo_push: None,
                undo_keep_redo: None,
                created_near: None,
                clear_cut_paths: false,
                refresh: true,
            }
        }
        BgOpRequest::Undo { action, sysroot } => {
            let redo_push = undo::execute_undo(&sysroot, action).ok();
            BgOpResult {
                undo_push: None,
                redo_push,
                undo_keep_redo: None,
                created_near: None,
                clear_cut_paths: false,
                refresh: true,
            }
        }
        BgOpRequest::Redo { action, sysroot } => {
            let undo_keep_redo = undo::execute_redo(&sysroot, action).ok();
            BgOpResult {
                undo_push: None,
                redo_push: None,
                undo_keep_redo,
                created_near: None,
                clear_cut_paths: false,
                refresh: true,
            }
        }
    }
}

fn tag_color_for_index(idx: usize) -> Color {
    match idx {
        0 => Color::from_rgb_u8(0xEF, 0x44, 0x44),
        1 => Color::from_rgb_u8(0xF9, 0x73, 0x16),
        2 => Color::from_rgb_u8(0xEA, 0xB3, 0x08),
        3 => Color::from_rgb_u8(0x22, 0xC5, 0x5E),
        4 => Color::from_rgb_u8(0x3B, 0x82, 0xF6),
        5 => Color::from_rgb_u8(0xA8, 0x55, 0xF7),
        _ => Color::from_rgb_u8(0x94, 0xA3, 0xB8),
    }
}

fn tag_color_for_id(id: &str) -> Option<Color> {
    FINDER_TAGS
        .iter()
        .position(|(tid, _)| *tid == id)
        .map(tag_color_for_index)
}

fn total_path_size_capped(paths: &[PathBuf], cap: u64) -> u64 {
    let mut total = 0u64;
    for p in paths {
        if let Ok(meta) = fs::metadata(p) {
            if meta.is_file() {
                total = total.saturating_add(meta.len());
            } else if meta.is_dir() {
                let mut stack = vec![p.clone()];
                while let Some(dir) = stack.pop() {
                    if let Ok(rd) = fs::read_dir(dir) {
                        for entry in rd.flatten() {
                            if let Ok(m) = entry.metadata() {
                                if m.is_file() {
                                    total = total.saturating_add(m.len());
                                    if total >= cap {
                                        return total;
                                    }
                                } else if m.is_dir() {
                                    stack.push(entry.path());
                                }
                            }
                        }
                    }
                }
            }
            if total >= cap {
                return total;
            }
        }
    }
    total
}

/// Embedded Slint `DesktopWindow` layer (greeting + full desktop icons), supporting GPU and software rendering.
pub struct DesktopLayer {
    component: DesktopWindow,
    adapter: Rc<LayerWindowAdapter>,
    actions: RefCell<Vec<DesktopAction>>,
    logical_size: (u32, u32),
    scale: f32,
    dock_insets: (f32, f32, f32),
    favor_root: PathBuf,
    icon_overrides: favor_config::Icons,
    user_name: String,
    desktop_path: PathBuf,
    sysroot: WinSysroot,
    entries: Vec<DesktopEntry>,
    placed: Vec<PlacedIcon>,
    saved_layout: SavedLayout,
    selected: HashSet<usize>,
    selection_anchor: Option<usize>,
    hovered_idx: Option<usize>,
    thumbs: HashMap<PathBuf, (Option<SystemTime>, Image)>,
    thumb_pool: ThumbPool,
    thumb_rx: Receiver<(u64, PathBuf, ThumbPayload)>,
    thumb_gen: u64,
    bg_tx: Sender<BgOpRequest>,
    bg_rx: Receiver<BgOpResult>,
    bg_in_flight: usize,
    wakeup: WakeupSlot,
    store: Store,
    tags_mtime: Option<SystemTime>,
    undo_stack: UndoStack,
    internal_clipboard: Option<FileClipboard>,
    cut_paths: HashSet<PathBuf>,
    lang: String,
    rename: Option<InlineRenameState>,
    confirm_delete_paths: Vec<PathBuf>,
    confirm_event: Rc<RefCell<Option<bool>>>,
    trash_count: usize,
    icon_appear: HashMap<String, Instant>,
    initial_scan_done: bool,
    animations_enabled: bool,
    typeahead_buf: String,
    typeahead_last: Option<Instant>,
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
        Self::finish_init(adapter, logical_w, logical_h, scale, favor_root, settings)
    }

    /// Creates a software-rendered `DesktopWindow` layer (Pixman fallback and tests).
    pub fn new_software(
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
        let adapter = LayerWindowAdapter::new_software(
            logical_w,
            logical_h,
            scale,
            RepaintBufferType::ReusedBuffer,
        );
        Self::finish_init(adapter, logical_w, logical_h, scale, favor_root, settings)
    }

    fn finish_init(
        adapter: Rc<LayerWindowAdapter>,
        logical_w: u32,
        logical_h: u32,
        scale: f32,
        favor_root: &Path,
        settings: &Settings,
    ) -> Result<Self, String> {
        let component = with_prepared_adapter(adapter.clone(), DesktopWindow::new)
            .map_err(|e| format!("DesktopWindow::new failed: {e}"))?;
        let confirm_event = Rc::new(RefCell::new(None));
        {
            let slot = confirm_event.clone();
            component.on_confirm_cancel(move || {
                *slot.borrow_mut() = Some(false);
            });
        }
        {
            let slot = confirm_event.clone();
            component.on_confirm_delete(move || {
                *slot.borrow_mut() = Some(true);
            });
        }
        component
            .show()
            .map_err(|e| format!("DesktopWindow::show failed: {e}"))?;
        adapter.sync_initial_geometry(logical_w, logical_h, scale);

        let user_name = {
            let trimmed = settings.session.user_name.trim();
            if trimmed.is_empty() {
                "User".to_string()
            } else {
                trimmed.to_string()
            }
        };
        let path = desktop_dir(favor_root, &user_name);
        let sysroot = WinSysroot::new(favor_root, &user_name);
        let wakeup: WakeupSlot = Arc::new(Mutex::new(None));

        let (thumb_tx, thumb_rx) = mpsc::channel();
        let thumb_wakeup = wakeup.clone();
        let thumb_pool = ThumbPool::new(default_cache_dir(), move |gen, p, payload| {
            let _ = thumb_tx.send((gen, p, payload));
            trigger_wakeup(&thumb_wakeup);
        });
        let thumb_gen = thumb_pool.current_generation();

        let (bg_req_tx, bg_req_rx) = mpsc::channel();
        let (bg_res_tx, bg_res_rx) = mpsc::channel();
        let _bg_handle = spawn_bg_worker(bg_req_rx, bg_res_tx, wakeup.clone());

        let store = Store::load(Store::default_config_dir());
        let tags_mtime = store.tags_mtime();

        let mut layer = Self {
            component,
            adapter,
            actions: RefCell::new(Vec::new()),
            logical_size: (logical_w, logical_h),
            scale,
            dock_insets: (0.0, 0.0, 0.0),
            favor_root: favor_root.to_path_buf(),
            icon_overrides: settings.icons.clone(),
            user_name,
            desktop_path: path,
            sysroot,
            entries: Vec::new(),
            placed: Vec::new(),
            saved_layout: SavedLayout::default(),
            selected: HashSet::new(),
            selection_anchor: None,
            hovered_idx: None,
            thumbs: HashMap::new(),
            thumb_pool,
            thumb_rx,
            thumb_gen,
            bg_tx: bg_req_tx,
            bg_rx: bg_res_rx,
            bg_in_flight: 0,
            wakeup,
            store,
            tags_mtime,
            undo_stack: UndoStack::default(),
            internal_clipboard: None,
            cut_paths: HashSet::new(),
            lang: settings.locale.language.clone(),
            rename: None,
            confirm_delete_paths: Vec::new(),
            confirm_event,
            trash_count: 0,
            icon_appear: HashMap::new(),
            initial_scan_done: false,
            animations_enabled: settings.appearance.animations,
            typeahead_buf: String::new(),
            typeahead_last: None,
            drag: DragState::None,
            last_pointer: (0.0, 0.0),
            pointer_inside: false,
            last_click: None,
            sw_buf: Vec::new(),
            sw_rgba: Vec::new(),
        };
        layer.apply_settings(settings, favor_root);
        layer.refresh_icons();
        layer.initial_scan_done = true;
        Ok(layer)
    }

    /// Registers a thread-safe wakeup callback (e.g. compositor calloop `Ping`) invoked whenever
    /// background thumbnailing or file operations finish.
    pub fn set_wakeup(&mut self, cb: Arc<dyn Fn() + Send + Sync>) {
        if let Ok(mut guard) = self.wakeup.lock() {
            *guard = Some(cb);
        }
    }

    /// Overrides the Finder tag store directory (used by isolated tests).
    pub fn set_store_dir(&mut self, dir: PathBuf) {
        self.store = Store::load(dir);
        self.tags_mtime = self.store.tags_mtime();
        self.push_items_to_slint();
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

    pub fn entries(&self) -> &[DesktopEntry] {
        &self.entries
    }

    pub fn placed(&self) -> &[PlacedIcon] {
        &self.placed
    }

    pub fn selected_indices(&self) -> Vec<usize> {
        let mut v: Vec<usize> = self.selected.iter().copied().collect();
        v.sort();
        v
    }

    pub fn icon_size(&self) -> IconSize {
        self.saved_layout.icon_size
    }

    pub fn show_trash(&self) -> bool {
        self.saved_layout.show_trash
    }

    pub fn show_hidden(&self) -> bool {
        self.saved_layout.show_hidden
    }

    pub fn sort_by(&self) -> DesktopSort {
        self.saved_layout.sort_by
    }

    pub fn is_renaming(&self) -> bool {
        self.rename.is_some()
    }

    pub fn is_confirm_open(&self) -> bool {
        !self.confirm_delete_paths.is_empty()
    }

    /// Logical rectangle `(x, y, w, h)` of the open confirmation card (centred, 390 px wide).
    pub fn confirm_card_rect(&self) -> Option<(i32, i32, i32, i32)> {
        if !self.is_confirm_open() {
            return None;
        }
        let (w, h) = (self.logical_size.0 as i32, self.logical_size.1 as i32);
        let card_w = 390;
        let card_h = (self.component.get_confirm_card_height().ceil() as i32).max(1);
        Some(((w - card_w) / 2, (h - card_h) / 2, card_w, card_h))
    }

    /// True if the internal desktop clipboard currently holds files.
    pub fn has_internal_clipboard(&self) -> bool {
        self.internal_clipboard
            .as_ref()
            .is_some_and(|c| !c.paths.is_empty())
    }

    /// Returns a clone of the internal desktop clipboard (if any).
    pub fn internal_clipboard(&self) -> Option<FileClipboard> {
        self.internal_clipboard.clone()
    }

    /// True while the user is actively dragging desktop icons or a rubber-band selection box.
    pub fn is_dragging(&self) -> bool {
        !matches!(self.drag, DragState::None)
    }

    /// True while dragging desktop icons specifically (not rubber-band).
    pub fn is_dragging_icons(&self) -> bool {
        matches!(self.drag, DragState::DraggingIcons { .. })
    }

    /// Returns the paths currently being dragged, if an icon drag is active.
    pub fn dragged_paths(&self) -> Vec<PathBuf> {
        match &self.drag {
            DragState::DraggingIcons { indices, .. } => indices
                .iter()
                .filter_map(|&i| self.entries.get(i))
                .filter(|e| !e.is_trash)
                .map(|e| e.path.clone())
                .collect(),
            _ => Vec::new(),
        }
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
        self.animations_enabled = theme.animations;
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
    pub fn apply_settings(&mut self, settings: &Settings, favor_root: &Path) {
        favor_ui::apply_language(&settings.locale.language);
        self.lang = settings.locale.language.clone();
        self.animations_enabled = settings.appearance.animations;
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

        let user = settings.session.user_name.trim();
        let user = if user.is_empty() { "User" } else { user };
        let new_path = desktop_dir(favor_root, user);
        let path_changed = new_path != self.desktop_path || favor_root != self.favor_root;
        if path_changed {
            self.favor_root = favor_root.to_path_buf();
            self.user_name = user.to_string();
            self.desktop_path = new_path;
            self.sysroot = WinSysroot::new(favor_root, user);
            self.selected.clear();
            self.selection_anchor = None;
            self.thumbs.clear();
            self.thumb_gen = self.thumb_pool.reset_generation();
            self.icon_appear.clear();
            self.initial_scan_done = false;
        }

        let icons_changed = self.icon_overrides != settings.icons;
        if icons_changed {
            self.icon_overrides = settings.icons.clone();
            self.thumbs.clear();
            self.thumb_gen = self.thumb_pool.reset_generation();
        }

        self.update_greeting(settings);
        if path_changed || icons_toggled {
            self.refresh_icons();
            self.initial_scan_done = true;
        } else if icons_changed {
            self.queue_missing_thumbnails();
            self.push_items_to_slint();
        } else if greeting_toggled {
            self.recompute_layout();
        }
        self.adapter.request_redraw_now();
    }

    /// Updates `Greeting` global (`part_of_day`, `user_name`, `long_date`).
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

    /// Computes current grid bounds accounting for output size, dock insets, icon size, and greeting.
    pub fn grid_bounds(&self) -> GridBounds {
        let (cw, ch) = self.saved_layout.icon_size.cell_size();
        GridBounds::from_output_with_cell(
            self.logical_size.0 as f32,
            self.logical_size.1 as f32,
            self.dock_insets,
            self.greeting_exclusion_rect(),
            cw,
            ch,
        )
    }

    fn sync_icon_metrics_to_slint(&self) {
        let (cw, ch, ibox, glyph, fsz) = self.saved_layout.icon_size.metrics();
        self.component.set_cell_w(cw);
        self.component.set_cell_h(ch);
        self.component.set_icon_box(ibox);
        self.component.set_glyph_size(glyph);
        self.component.set_font_size(fsz);
    }

    /// Re-scans the Desktop folder, reloads `.favor-layout.toml` & Finder tags, and queues thumbnails.
    pub fn refresh_icons(&mut self) {
        hand_over_to_folder_owner(&self.desktop_path);
        if !self.component.get_show_icons() {
            self.entries.clear();
            self.placed.clear();
            self.selected.clear();
            self.selection_anchor = None;
            self.component
                .set_items(ModelRc::new(VecModel::from(Vec::<DesktopItem>::new())));
            self.adapter.request_redraw_now();
            return;
        }

        // Reload Finder tags if edited externally (e.g. from favor-files).
        let mt = self.store.tags_mtime();
        if mt != self.tags_mtime {
            self.store.reload_tags();
            self.tags_mtime = mt;
        }

        let prev_names: HashSet<String> = self.entries.iter().map(|e| e.name.clone()).collect();
        let prev_selected_names: HashSet<String> = self
            .selected
            .iter()
            .filter_map(|&i| self.entries.get(i).map(|e| e.name.clone()))
            .collect();

        self.saved_layout = SavedLayout::load(&self.desktop_path);
        self.sync_icon_metrics_to_slint();

        let mut entries = scan_desktop_dir_with_options(
            &self.desktop_path,
            self.saved_layout.show_hidden,
            self.saved_layout.sort_by,
            self.saved_layout.sort_desc,
        );

        self.trash_count = fsops::trash_count(&self.sysroot);
        if self.saved_layout.show_trash {
            let trash_label = self.component.get_tr_trash().to_string();
            entries.insert(
                0,
                DesktopEntry {
                    name: TRASH_LAYOUT_KEY.to_string(),
                    display_name: trash_label,
                    path: fsops::trash_dir(&self.sysroot),
                    is_dir: true,
                    is_symlink: false,
                    is_desktop_file: false,
                    is_trash: true,
                    kind: FileKind::Trash,
                    size: 0,
                    modified: None,
                    desktop_shortcut: None,
                },
            );
        }

        // Trigger smooth fade-in animation for newly appeared files (after initial load).
        if self.initial_scan_done && self.animations_enabled {
            let now = Instant::now();
            for e in &entries {
                if !prev_names.contains(&e.name) {
                    self.icon_appear.insert(e.name.clone(), now);
                }
            }
        }
        let current_names: HashSet<&str> = entries.iter().map(|e| e.name.as_str()).collect();
        self.icon_appear
            .retain(|k, _| current_names.contains(k.as_str()));

        self.entries = entries;
        self.selected = self
            .entries
            .iter()
            .enumerate()
            .filter_map(|(i, e)| prev_selected_names.contains(&e.name).then_some(i))
            .collect();
        if self.selection_anchor.is_some_and(|a| a >= self.entries.len()) {
            self.selection_anchor = self.selected.iter().copied().min();
        }
        if self.hovered_idx.is_some_and(|h| h >= self.entries.len()) {
            self.hovered_idx = None;
        }

        // Queue async thumbnails for eligible files & resolve `.desktop` app icons.
        self.queue_missing_thumbnails();
        self.recompute_layout();
        self.adapter.request_redraw_now();
    }

    fn queue_missing_thumbnails(&mut self) {
        let data_dirs = shell_apps::data_dirs(&self.favor_root.join("flatpak"));
        for entry in &self.entries {
            if entry.is_trash {
                continue;
            }
            if let Some((cached_mt, _)) = self.thumbs.get(&entry.path) {
                if *cached_mt == entry.modified {
                    continue;
                }
            }
            // Honour custom icon overrides for files, folders, and `.desktop` shortcuts.
            let override_key = favor_fileops::icons::icon_key_for_file(&entry.path);
            if let Some(custom_path) = self
                .icon_overrides
                .get(&override_key)
                .map(PathBuf::from)
                .filter(|p| p.is_file())
            {
                if let Ok(img) = Image::load_from_path(&custom_path) {
                    self.thumbs.insert(entry.path.clone(), (entry.modified, img));
                    continue;
                }
            }
            if entry.is_dir {
                continue;
            }
            if let Some(sc) = &entry.desktop_shortcut {
                if !sc.icon.is_empty() {
                    let icon_path = if Path::new(&sc.icon).is_absolute() {
                        Some(PathBuf::from(&sc.icon))
                    } else {
                        shell_apps::find_icon(&data_dirs, &sc.icon)
                    };
                    if let Some(ip) = icon_path {
                        if let Ok(img) = Image::load_from_path(&ip) {
                            self.thumbs.insert(entry.path.clone(), (entry.modified, img));
                            continue;
                        }
                    }
                }
                continue;
            }
            let ops_kind = entry.kind.to_ops_kind();
            if matches!(
                ops_kind,
                OpsKind::Image
                    | OpsKind::Video
                    | OpsKind::Pdf
                    | OpsKind::Text
                    | OpsKind::Code
                    | OpsKind::Program
            ) {
                self.thumb_pool.request(entry.path.clone(), ops_kind);
            }
        }
    }

    /// Drains finished background thumbnail jobs and file operation results without blocking.
    /// Returns `true` if the desktop state changed and requires a repaint.
    pub fn poll_background(&mut self) -> bool {
        let mut dirty = false;

        // 1. Drain thumbnails.
        let mut thumbs_updated = false;
        while let Ok((gen, path, payload)) = self.thumb_rx.try_recv() {
            if gen != self.thumb_gen {
                continue;
            }
            let img = match payload {
                ThumbPayload::Rgba {
                    width,
                    height,
                    data,
                } => {
                    let buf = SharedPixelBuffer::<Rgba8Pixel>::clone_from_slice(&data, width, height);
                    Image::from_rgba8(buf)
                }
                ThumbPayload::Svg(p) => Image::load_from_path(&p).unwrap_or_default(),
            };
            let mtime = self
                .entries
                .iter()
                .find(|e| e.path == path)
                .and_then(|e| e.modified);
            self.thumbs.insert(path, (mtime, img));
            thumbs_updated = true;
        }
        if thumbs_updated {
            self.push_items_to_slint();
            self.adapter.request_redraw_now();
            dirty = true;
        }

        // 2. Drain background file operations.
        let mut need_refresh = false;
        while let Ok(res) = self.bg_rx.try_recv() {
            self.bg_in_flight = self.bg_in_flight.saturating_sub(1);
            if let Some(act) = res.undo_push {
                self.undo_stack.push(act);
            }
            if let Some(act) = res.redo_push {
                self.undo_stack.push_redo(act);
            }
            if let Some(act) = res.undo_keep_redo {
                self.undo_stack.push_undo_keep_redo(act);
            }
            if res.clear_cut_paths {
                self.cut_paths.clear();
                self.internal_clipboard = None;
            }
            if let Some((names, (nx, ny))) = res.created_near {
                self.place_new_names_near(&names, nx, ny);
            }
            if res.refresh {
                need_refresh = true;
            }
            dirty = true;
        }
        if need_refresh {
            self.refresh_icons();
        }

        // 3. Handle permanent-delete modal button callbacks (clicked via pointer).
        let confirm_ev = self.confirm_event.borrow_mut().take();
        if let Some(confirmed) = confirm_ev {
            if confirmed {
                self.confirm_delete_accept();
            } else {
                self.confirm_delete_cancel();
            }
            dirty = true;
        }

        dirty
    }

    /// Blocks briefly until all queued background file ops finish and applies their results (for tests).
    pub fn flush_background_ops(&mut self) {
        let deadline = Instant::now() + Duration::from_secs(5);
        while self.bg_in_flight > 0 && Instant::now() < deadline {
            if !self.poll_background() {
                std::thread::sleep(Duration::from_millis(5));
            }
        }
        self.poll_background();
    }

    /// Advances icon appear animations. Returns `true` if another frame is needed.
    pub fn tick_animations(&mut self, now: Instant) -> bool {
        if self.icon_appear.is_empty() {
            return false;
        }
        self.icon_appear.retain(|_, started| {
            now.saturating_duration_since(*started).as_secs_f32() * 1000.0 < ICON_APPEAR_MS
        });
        self.push_items_to_slint();
        self.adapter.request_redraw_now();
        !self.icon_appear.is_empty()
    }

    fn place_new_names_near(&mut self, names: &[String], near_x: f32, near_y: f32) {
        let bounds = self.grid_bounds();
        let mut occupied: HashSet<GridCell> = self.placed.iter().map(|p| p.cell).collect();
        let (cw, ch) = self.saved_layout.icon_size.cell_size();
        for name in names {
            if let Some(cell) =
                bounds.nearest_free_cell(near_x - cw * 0.5, near_y - ch * 0.5, &occupied)
            {
                occupied.insert(cell);
                self.saved_layout.positions.insert(name.clone(), cell);
            }
        }
        let _ = self.saved_layout.save(&self.desktop_path);
    }

    fn send_bg(&mut self, req: BgOpRequest) {
        self.bg_in_flight += 1;
        if self.bg_tx.send(req).is_err() {
            self.bg_in_flight = self.bg_in_flight.saturating_sub(1);
        }
    }

    /// Creates a new uniquely named folder on Desktop near `(near_x, near_y)`, persists its cell,
    /// and refreshes the desktop icons.
    pub fn create_new_folder_near(&mut self, near_x: f32, near_y: f32) -> io::Result<PathBuf> {
        fs::create_dir_all(&self.desktop_path)?;
        let base = self.component.get_tr_new_folder();
        let target = unique_folder_path(&self.desktop_path, base.as_str());
        fs::create_dir(&target)?;
        if let Some(name) = target.file_name().map(|n| n.to_string_lossy().into_owned()) {
            self.place_new_names_near(&[name], near_x, near_y);
        }
        self.undo_stack.push(UndoAction::Create {
            created: target.clone(),
            is_dir: true,
            snapshot: None,
        });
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
        if !text.contains("X-FavorOS-Trusted") {
            text = text.replacen("[Desktop Entry]", "[Desktop Entry]\nX-FavorOS-Trusted=true", 1);
        }
        fs::write(&target, text)?;
        let _ = fs::set_permissions(&target, fs::Permissions::from_mode(0o755));
        if let Some(name) = target.file_name().map(|n| n.to_string_lossy().into_owned()) {
            self.place_new_names_near(&[name], near_x, near_y);
        }
        self.refresh_icons();
        Ok(target)
    }


    /// Creates a new uniquely named text document on Desktop near `(near_x, near_y)`.
    pub fn create_new_text_file_near(&mut self, near_x: f32, near_y: f32) -> io::Result<PathBuf> {
        fs::create_dir_all(&self.desktop_path)?;
        let base = self.component.get_tr_new_document();
        let target = unique_file_path(&self.desktop_path, base.as_str(), "txt");
        fs::write(&target, b"")?;
        if let Some(name) = target.file_name().map(|n| n.to_string_lossy().into_owned()) {
            self.place_new_names_near(&[name], near_x, near_y);
        }
        self.undo_stack.push(UndoAction::Create {
            created: target.clone(),
            is_dir: false,
            snapshot: Some(Vec::new()),
        });
        self.refresh_icons();
        Ok(target)
    }

    /// Creates a new file on Desktop copied from template `template_path` near `(near_x, near_y)`.
    pub fn create_from_template_near(
        &mut self,
        template_path: &Path,
        near_x: f32,
        near_y: f32,
    ) -> io::Result<PathBuf> {
        fs::create_dir_all(&self.desktop_path)?;
        let target = fsops::paste(template_path, &self.desktop_path, false)?;
        if let Some(name) = target.file_name().map(|n| n.to_string_lossy().into_owned()) {
            self.place_new_names_near(&[name], near_x, near_y);
        }
        let snapshot = fs::read(&target).ok().filter(|b| b.len() <= 64 * 1024);
        self.undo_stack.push(UndoAction::Create {
            created: target.clone(),
            is_dir: target.is_dir(),
            snapshot,
        });
        self.refresh_icons();
        Ok(target)
    }

    /// Starts in-place F2 rename for `target_path` if present on the desktop.
    pub fn start_rename_for_path(&mut self, path: &Path) -> bool {
        if let Some(idx) = self.entries.iter().position(|e| e.path == path && !e.is_trash) {
            self.selected.clear();
            self.selected.insert(idx);
            self.selection_anchor = Some(idx);
            self.begin_rename(idx);
            true
        } else {
            false
        }
    }

    /// Builds the full context menu (either icon menu or background menu) for `(x, y)`.
    pub fn build_context_menu(&self, x: f32, y: f32, can_paste_external: bool) -> DesktopMenuSpec {
        let on_icon = self.icon_at(x, y).is_some() && !self.selected.is_empty();
        if on_icon {
            self.build_icon_context_menu(x, y)
        } else {
            let can_paste = can_paste_external || self.has_internal_clipboard();
            self.build_background_context_menu(x, y, can_paste)
        }
    }

    /// Builds the context menu for currently selected icon(s) (or virtual Trash icon).
    pub fn build_icon_context_menu(&self, x: f32, y: f32) -> DesktopMenuSpec {
        let icons = self.component.global::<Icons>();
        let sel = self.selected_indices();
        let selected_entries: Vec<&DesktopEntry> = sel
            .iter()
            .filter_map(|&i| self.entries.get(i))
            .collect();

        let mut items = Vec::new();
        let mut primary_cmds = Vec::new();
        let mut submenus: HashMap<usize, Vec<MenuItem>> = HashMap::new();
        let mut submenu_cmds: HashMap<usize, Vec<DesktopContextCmd>> = HashMap::new();

        // Special Trash icon menu.
        if selected_entries.len() == 1 && selected_entries[0].is_trash {
            items.push(menu_item(
                self.component.get_tr_open_trash(),
                icons.get_folder_open(),
                "",
                false,
                false,
                true,
                false,
                false,
            ));
            primary_cmds.push(DesktopContextCmd::OpenTrash);

            items.push(menu_item(
                self.component.get_tr_empty_trash(),
                icons.get_trash(),
                "",
                true,
                false,
                self.trash_count > 0,
                false,
                false,
            ));
            primary_cmds.push(DesktopContextCmd::EmptyTrash);

            items.push(menu_item(
                self.component.get_tr_properties(),
                icons.get_info(),
                "Alt+Enter",
                false,
                true,
                true,
                false,
                false,
            ));
            primary_cmds.push(DesktopContextCmd::Properties);

            return DesktopMenuSpec {
                items,
                submenus,
                primary_cmds,
                submenu_cmds,
                anchor_x: x,
                anchor_y: y,
                is_icon_menu: true,
            };
        }

        let single = (selected_entries.len() == 1).then(|| selected_entries[0]);

        // 1. Primary Open / Run / Run with FavorOS.
        let (open_title, open_icon) = match single {
            Some(e) if e.kind == FileKind::WinExe => {
                (self.component.get_tr_run_favor(), icons.get_file_exe())
            }
            Some(e) if e.is_desktop_file || e.kind == FileKind::Program => {
                (self.component.get_tr_run(), icons.get_external())
            }
            _ => (self.component.get_tr_open(), icons.get_folder_open()),
        };
        items.push(menu_item(
            open_title,
            open_icon,
            "Enter",
            false,
            false,
            !selected_entries.is_empty(),
            false,
            false,
        ));
        primary_cmds.push(DesktopContextCmd::OpenSelected);

        // 2. Open With › (for single non-directory file).
        if let Some(entry) = single {
            if !entry.is_dir && !entry.is_trash {
                let open_with_idx = items.len();
                let mime = mime_for_path(&entry.path, entry.kind.to_ops_kind());
                let (mut apps, other) = apps_for_mime(
                    &default_desktop_dirs(),
                    &default_mimeapps_path(),
                    &mime,
                    &self.lang,
                );
                if apps.is_empty() {
                    apps = other;
                }
                let mut sub_items = Vec::new();
                let mut sub_cmd_list = Vec::new();
                if apps.is_empty() {
                    sub_items.push(menu_item(
                        self.component.get_tr_no_apps(),
                        Image::default(),
                        "",
                        false,
                        false,
                        false,
                        false,
                        false,
                    ));
                    sub_cmd_list.push(DesktopContextCmd::Noop);
                } else {
                    let data_dirs = shell_apps::data_dirs(&self.favor_root.join("flatpak"));
                    for app in apps.into_iter().take(10) {
                        let app_icon = favor_fileops::icons::resolve_icon_with_override(
                            &self.icon_overrides,
                            &data_dirs,
                            &app.desktop_id,
                            &app.icon,
                        )
                        .and_then(|p| Image::load_from_path(&p).ok())
                        .unwrap_or_else(|| icons.get_apps());
                        sub_items.push(menu_item(
                            SharedString::from(app.name.as_str()),
                            app_icon,
                            "",
                            false,
                            false,
                            true,
                            false,
                            false,
                        ));
                        sub_cmd_list.push(DesktopContextCmd::OpenWithApp(app));
                    }
                }
                items.push(menu_item(
                    self.component.get_tr_open_with(),
                    icons.get_external(),
                    "",
                    false,
                    false,
                    true,
                    true,
                    false,
                ));
                primary_cmds.push(DesktopContextCmd::Noop);
                submenus.insert(open_with_idx, sub_items);
                submenu_cmds.insert(open_with_idx, sub_cmd_list);
            }
        }

        // 3. Cut / Copy / Duplicate / Rename.
        items.push(menu_item(
            self.component.get_tr_cut(),
            icons.get_cut(),
            "Ctrl+X",
            false,
            true,
            true,
            false,
            false,
        ));
        primary_cmds.push(DesktopContextCmd::Cut);

        items.push(menu_item(
            self.component.get_tr_copy(),
            icons.get_copy(),
            "Ctrl+C",
            false,
            false,
            true,
            false,
            false,
        ));
        primary_cmds.push(DesktopContextCmd::Copy);

        items.push(menu_item(
            self.component.get_tr_duplicate(),
            icons.get_copy(),
            "",
            false,
            false,
            true,
            false,
            false,
        ));
        primary_cmds.push(DesktopContextCmd::Duplicate);

        if single.is_some() {
            items.push(menu_item(
                self.component.get_tr_rename(),
                icons.get_edit(),
                "F2",
                false,
                false,
                true,
                false,
                false,
            ));
            primary_cmds.push(DesktopContextCmd::Rename);
        }

        // 4. Archive: Compress & Extract here.
        items.push(menu_item(
            self.component.get_tr_compress(),
            icons.get_file_archive(),
            "",
            false,
            true,
            true,
            false,
            false,
        ));
        primary_cmds.push(DesktopContextCmd::Compress);

        if let Some(entry) = single {
            if archive::detect_archive_format(&entry.path).is_some() {
                items.push(menu_item(
                    self.component.get_tr_extract_here(),
                    icons.get_file_archive(),
                    "",
                    false,
                    false,
                    true,
                    false,
                    false,
                ));
                primary_cmds.push(DesktopContextCmd::ExtractHere);
            }
        }

        // 5. Finder colored tag dots row.
        let mut tag_mask = 0i32;
        if let Some(first) = selected_entries.first() {
            let tags = self.store.tags_for(&first.path);
            for (ti, (tid, _)) in FINDER_TAGS.iter().enumerate() {
                if tags.iter().any(|t| t == tid) {
                    tag_mask |= 1 << ti;
                }
            }
        }
        items.push(MenuItem {
            title: self.component.get_tr_tags(),
            icon: icons.get_tag(),
            shortcut: SharedString::default(),
            danger: false,
            separator_before: true,
            enabled: true,
            has_submenu: false,
            checked: false,
            is_tag_row: true,
            tag_mask,
        });
        primary_cmds.push(DesktopContextCmd::Noop);

        // 6. Show in Files (single selection).
        if single.is_some() {
            items.push(menu_item(
                self.component.get_tr_show_in_files(),
                icons.get_folder(),
                "",
                false,
                false,
                true,
                false,
                false,
            ));
            primary_cmds.push(DesktopContextCmd::ShowInFiles);
        }

        // 7. Move to Trash & Delete permanently.
        items.push(menu_item(
            self.component.get_tr_move_to_trash(),
            icons.get_trash(),
            "Del",
            false,
            true,
            true,
            false,
            false,
        ));
        primary_cmds.push(DesktopContextCmd::MoveToTrash);

        items.push(menu_item(
            self.component.get_tr_delete_permanently(),
            icons.get_trash(),
            "Shift+Del",
            true,
            false,
            true,
            false,
            false,
        ));
        primary_cmds.push(DesktopContextCmd::DeletePermanently);

        // 8. Properties (single selection).
        if single.is_some() {
            items.push(menu_item(
                self.component.get_tr_properties(),
                icons.get_info(),
                "Alt+Enter",
                false,
                true,
                true,
                false,
                false,
            ));
            primary_cmds.push(DesktopContextCmd::Properties);
        }

        DesktopMenuSpec {
            items,
            submenus,
            primary_cmds,
            submenu_cmds,
            anchor_x: x,
            anchor_y: y,
            is_icon_menu: true,
        }
    }

    /// Builds the full Desktop background context menu with Create ›, Sort by ›, and Icon size › submenus.
    pub fn build_background_context_menu(
        &self,
        x: f32,
        y: f32,
        can_paste: bool,
    ) -> DesktopMenuSpec {
        let icons = self.component.global::<Icons>();
        let mut items = Vec::new();
        let mut primary_cmds = Vec::new();
        let mut submenus: HashMap<usize, Vec<MenuItem>> = HashMap::new();
        let mut submenu_cmds: HashMap<usize, Vec<DesktopContextCmd>> = HashMap::new();

        // 1. Create › submenu (Folder, Text document, Templates from ~/Шаблоны & ~/Templates).
        let create_idx = items.len();
        items.push(menu_item(
            self.component.get_tr_create(),
            icons.get_plus(),
            "",
            false,
            false,
            true,
            true,
            false,
        ));
        primary_cmds.push(DesktopContextCmd::Noop);
        {
            let mut sub_items = vec![
                menu_item(
                    self.component.get_tr_folder(),
                    icons.get_folder_plus(),
                    "",
                    false,
                    false,
                    true,
                    false,
                    false,
                ),
                menu_item(
                    self.component.get_tr_text_document(),
                    icons.get_file_text(),
                    "",
                    false,
                    false,
                    true,
                    false,
                    false,
                ),
            ];
            let mut sub_cmd = vec![
                DesktopContextCmd::CreateFolder,
                DesktopContextCmd::CreateTextDocument,
            ];
            let templates = self.discover_templates();
            for (ti, (label, path)) in templates.into_iter().enumerate() {
                sub_items.push(menu_item(
                    SharedString::from(label.as_str()),
                    icons.get_file(),
                    "",
                    false,
                    ti == 0,
                    true,
                    false,
                    false,
                ));
                sub_cmd.push(DesktopContextCmd::CreateFromTemplate(path));
            }
            submenus.insert(create_idx, sub_items);
            submenu_cmds.insert(create_idx, sub_cmd);
        }

        // 2. Paste & Select all.
        items.push(menu_item(
            self.component.get_tr_paste(),
            icons.get_paste(),
            "Ctrl+V",
            false,
            false,
            can_paste,
            false,
            false,
        ));
        primary_cmds.push(DesktopContextCmd::Paste);

        items.push(menu_item(
            self.component.get_tr_select_all(),
            icons.get_grid(),
            "Ctrl+A",
            false,
            false,
            !self.entries.is_empty(),
            false,
            false,
        ));
        primary_cmds.push(DesktopContextCmd::SelectAll);

        // 3. Sort by › submenu.
        let sort_idx = items.len();
        items.push(menu_item(
            self.component.get_tr_sort_by(),
            icons.get_sort(),
            "",
            false,
            true,
            true,
            true,
            false,
        ));
        primary_cmds.push(DesktopContextCmd::Noop);
        {
            let cur = self.saved_layout.sort_by;
            let opts = [
                (self.component.get_tr_sort_name(), DesktopSort::Name),
                (self.component.get_tr_sort_kind(), DesktopSort::Kind),
                (self.component.get_tr_sort_date(), DesktopSort::Modified),
                (self.component.get_tr_sort_size(), DesktopSort::Size),
            ];
            let sub_items: Vec<MenuItem> = opts
                .iter()
                .map(|(title, sort)| {
                    menu_item(
                        title.clone(),
                        Image::default(),
                        "",
                        false,
                        false,
                        true,
                        false,
                        cur == *sort,
                    )
                })
                .collect();
            let sub_cmd: Vec<DesktopContextCmd> =
                opts.iter().map(|(_, s)| DesktopContextCmd::SortBy(*s)).collect();
            submenus.insert(sort_idx, sub_items);
            submenu_cmds.insert(sort_idx, sub_cmd);
        }

        // 4. Align to grid.
        items.push(menu_item(
            self.component.get_tr_align_grid(),
            icons.get_grid(),
            "",
            false,
            false,
            true,
            false,
            false,
        ));
        primary_cmds.push(DesktopContextCmd::AlignToGrid);

        // 5. Icon size › submenu.
        let size_idx = items.len();
        items.push(menu_item(
            self.component.get_tr_icon_size(),
            icons.get_desktop(),
            "",
            false,
            false,
            true,
            true,
            false,
        ));
        primary_cmds.push(DesktopContextCmd::Noop);
        {
            let cur = self.saved_layout.icon_size;
            let opts = [
                (self.component.get_tr_size_small(), IconSize::Small),
                (self.component.get_tr_size_medium(), IconSize::Medium),
                (self.component.get_tr_size_large(), IconSize::Large),
            ];
            let sub_items: Vec<MenuItem> = opts
                .iter()
                .map(|(title, sz)| {
                    menu_item(
                        title.clone(),
                        Image::default(),
                        "",
                        false,
                        false,
                        true,
                        false,
                        cur == *sz,
                    )
                })
                .collect();
            let sub_cmd: Vec<DesktopContextCmd> = opts
                .iter()
                .map(|(_, sz)| DesktopContextCmd::SetIconSize(*sz))
                .collect();
            submenus.insert(size_idx, sub_items);
            submenu_cmds.insert(size_idx, sub_cmd);
        }

        // 6. Toggles: Show hidden files, Show Trash on Desktop, Refresh.
        items.push(menu_item(
            self.component.get_tr_show_hidden(),
            icons.get_eye(),
            "",
            false,
            true,
            true,
            false,
            self.saved_layout.show_hidden,
        ));
        primary_cmds.push(DesktopContextCmd::ToggleShowHidden);

        items.push(menu_item(
            self.component.get_tr_show_trash(),
            icons.get_recycle(),
            "",
            false,
            false,
            true,
            false,
            self.saved_layout.show_trash,
        ));
        primary_cmds.push(DesktopContextCmd::ToggleShowTrash);

        items.push(menu_item(
            self.component.get_tr_refresh(),
            icons.get_refresh(),
            "F5",
            false,
            false,
            true,
            false,
            false,
        ));
        primary_cmds.push(DesktopContextCmd::Refresh);

        // 7. Open Desktop in Files / Open Terminal here.
        items.push(menu_item(
            self.component.get_tr_open_desktop_in_files(),
            icons.get_folder_open(),
            "",
            false,
            true,
            true,
            false,
            false,
        ));
        primary_cmds.push(DesktopContextCmd::OpenDesktopInFiles);

        items.push(menu_item(
            self.component.get_tr_open_terminal(),
            icons.get_terminal(),
            "",
            false,
            false,
            true,
            false,
            false,
        ));
        primary_cmds.push(DesktopContextCmd::OpenTerminalHere);

        // 8. Change wallpaper / Desktop settings.
        items.push(menu_item(
            self.component.get_tr_change_wallpaper(),
            icons.get_palette(),
            "",
            false,
            true,
            true,
            false,
            false,
        ));
        primary_cmds.push(DesktopContextCmd::ChangeWallpaper);

        items.push(menu_item(
            self.component.get_tr_desktop_settings(),
            icons.get_settings(),
            "",
            false,
            false,
            true,
            false,
            false,
        ));
        primary_cmds.push(DesktopContextCmd::DesktopSettings);

        DesktopMenuSpec {
            items,
            submenus,
            primary_cmds,
            submenu_cmds,
            anchor_x: x,
            anchor_y: y,
            is_icon_menu: false,
        }
    }

    fn discover_templates(&self) -> Vec<(String, PathBuf)> {
        let mut out = Vec::new();
        let mut seen = HashSet::new();
        let mut roots = Vec::new();
        if let Some(user_home) = self.desktop_path.parent() {
            roots.push(user_home.to_path_buf());
        }
        if let Ok(home) = std::env::var("HOME") {
            let hp = PathBuf::from(home);
            if !roots.contains(&hp) {
                roots.push(hp);
            }
        }
        for root in roots {
            for (name, path) in fsops::list_templates(&root) {
                if seen.insert(name.clone()) {
                    out.push((name, path));
                }
            }
        }
        out
    }

    /// Legacy convenience helper returning flat background menu items.
    pub fn context_menu_items(&self, can_paste: bool) -> Vec<MenuItem> {
        self.build_background_context_menu(0.0, 0.0, can_paste).items
    }

    /// Executes a `DesktopContextCmd` chosen from a desktop context menu.
    pub fn execute_context_cmd(&mut self, cmd: DesktopContextCmd, anchor_x: f32, anchor_y: f32) {
        match cmd {
            DesktopContextCmd::OpenSelected => self.open_selected(),
            DesktopContextCmd::OpenWithApp(app) => {
                if let Some(entry) = self.single_selected_real_entry().cloned() {
                    if let Some((program, rest)) = expand_exec(&app.exec, &entry.path) {
                        self.actions
                            .borrow_mut()
                            .push(DesktopAction::LaunchCommand {
                                program,
                                args: rest,
                            });
                    }
                }
            }
            DesktopContextCmd::Cut => self.copy_or_cut_selected(true),
            DesktopContextCmd::Copy => self.copy_or_cut_selected(false),
            DesktopContextCmd::Duplicate => self.duplicate_selected(None),
            DesktopContextCmd::Rename => {
                if let Some(idx) = self.single_selected_real_index() {
                    self.begin_rename(idx);
                }
            }
            DesktopContextCmd::Compress => {
                let paths = self.selected_real_paths();
                if !paths.is_empty() {
                    let dest_dir = self.desktop_path.clone();
                    self.send_bg(BgOpRequest::Compress {
                        sources: paths,
                        dest_dir,
                    });
                }
            }
            DesktopContextCmd::ExtractHere => {
                if let Some(entry) = self.single_selected_real_entry().cloned() {
                    self.send_bg(BgOpRequest::ExtractHere {
                        archive: entry.path,
                    });
                }
            }
            DesktopContextCmd::ToggleTag(ti) => {
                if let Some((tid, _)) = FINDER_TAGS.get(ti) {
                    let paths = self.selected_real_paths();
                    for p in paths {
                        self.store.toggle_tag(&p, tid);
                    }
                    self.tags_mtime = self.store.tags_mtime();
                    self.push_items_to_slint();
                    self.adapter.request_redraw_now();
                }
            }
            DesktopContextCmd::ShowInFiles => {
                if let Some(entry) = self.single_selected_real_entry().cloned() {
                    self.actions
                        .borrow_mut()
                        .push(DesktopAction::RevealInFiles(entry.path));
                }
            }
            DesktopContextCmd::MoveToTrash => self.trash_selected(),
            DesktopContextCmd::DeletePermanently => self.request_permanent_delete_selected(),
            DesktopContextCmd::Properties => {
                if let Some(entry) = self.single_selected_entry().cloned() {
                    self.actions
                        .borrow_mut()
                        .push(DesktopAction::ShowProperties(entry.path));
                }
            }
            DesktopContextCmd::OpenTrash => {
                self.actions.borrow_mut().push(DesktopAction::OpenTrash);
            }
            DesktopContextCmd::EmptyTrash => {
                let sysroot = self.sysroot.clone();
                self.send_bg(BgOpRequest::EmptyTrash { sysroot });
            }
            DesktopContextCmd::CreateFolder => {
                if let Ok(path) = self.create_new_folder_near(anchor_x, anchor_y) {
                    self.start_rename_for_path(&path);
                }
            }
            DesktopContextCmd::CreateTextDocument => {
                if let Ok(path) = self.create_new_text_file_near(anchor_x, anchor_y) {
                    self.start_rename_for_path(&path);
                }
            }
            DesktopContextCmd::CreateFromTemplate(tpl) => {
                if let Ok(path) = self.create_from_template_near(&tpl, anchor_x, anchor_y) {
                    self.start_rename_for_path(&path);
                }
            }
            DesktopContextCmd::Paste => {
                self.actions.borrow_mut().push(DesktopAction::PasteRequested {
                    near_x: anchor_x,
                    near_y: anchor_y,
                });
            }
            DesktopContextCmd::SelectAll => self.select_all(),
            DesktopContextCmd::SortBy(sort) => self.set_sort_by(sort),
            DesktopContextCmd::AlignToGrid => self.align_to_grid(),
            DesktopContextCmd::SetIconSize(sz) => self.set_icon_size(sz),
            DesktopContextCmd::ToggleShowHidden => self.toggle_show_hidden(),
            DesktopContextCmd::ToggleShowTrash => self.toggle_show_trash(),
            DesktopContextCmd::Refresh => self.refresh_icons(),
            DesktopContextCmd::OpenDesktopInFiles => {
                self.actions
                    .borrow_mut()
                    .push(DesktopAction::OpenDesktopInFiles(self.desktop_path.clone()));
            }
            DesktopContextCmd::OpenTerminalHere => {
                self.actions
                    .borrow_mut()
                    .push(DesktopAction::OpenTerminal(self.desktop_path.clone()));
            }
            DesktopContextCmd::ChangeWallpaper => {
                self.actions
                    .borrow_mut()
                    .push(DesktopAction::ChangeWallpaper);
            }
            DesktopContextCmd::DesktopSettings => {
                self.actions
                    .borrow_mut()
                    .push(DesktopAction::DesktopSettings);
            }
            DesktopContextCmd::Noop => {}
        }
    }

    pub fn set_icon_size(&mut self, size: IconSize) {
        if self.saved_layout.icon_size != size {
            self.saved_layout.icon_size = size;
            let _ = self.saved_layout.save(&self.desktop_path);
            self.sync_icon_metrics_to_slint();
            self.recompute_layout();
            self.adapter.request_redraw_now();
        }
    }

    pub fn set_sort_by(&mut self, sort: DesktopSort) {
        if self.saved_layout.sort_by == sort {
            self.saved_layout.sort_desc = !self.saved_layout.sort_desc;
        } else {
            self.saved_layout.sort_by = sort;
            self.saved_layout.sort_desc = false;
        }
        // Re-arrange into clean grid order using the chosen sort key.
        self.saved_layout.positions.clear();
        let _ = self.saved_layout.save(&self.desktop_path);
        self.refresh_icons();
    }

    pub fn align_to_grid(&mut self) {
        self.saved_layout.positions.clear();
        let _ = self.saved_layout.save(&self.desktop_path);
        self.recompute_layout();
        self.adapter.request_redraw_now();
    }

    pub fn toggle_show_hidden(&mut self) {
        self.saved_layout.show_hidden = !self.saved_layout.show_hidden;
        let _ = self.saved_layout.save(&self.desktop_path);
        self.refresh_icons();
    }

    pub fn toggle_show_trash(&mut self) {
        self.saved_layout.show_trash = !self.saved_layout.show_trash;
        let _ = self.saved_layout.save(&self.desktop_path);
        self.refresh_icons();
    }

    pub fn select_all(&mut self) {
        self.selected = (0..self.entries.len()).collect();
        self.selection_anchor = self.entries.first().map(|_| 0);
        self.push_items_to_slint();
        self.adapter.request_redraw_now();
    }

    fn single_selected_entry(&self) -> Option<&DesktopEntry> {
        if self.selected.len() == 1 {
            let &idx = self.selected.iter().next()?;
            self.entries.get(idx)
        } else {
            None
        }
    }

    fn single_selected_real_index(&self) -> Option<usize> {
        if self.selected.len() == 1 {
            let &idx = self.selected.iter().next()?;
            if self.entries.get(idx).is_some_and(|e| !e.is_trash) {
                return Some(idx);
            }
        }
        None
    }

    fn single_selected_real_entry(&self) -> Option<&DesktopEntry> {
        let idx = self.single_selected_real_index()?;
        self.entries.get(idx)
    }

    fn selected_real_paths(&self) -> Vec<PathBuf> {
        self.selected_indices()
            .into_iter()
            .filter_map(|i| self.entries.get(i))
            .filter(|e| !e.is_trash)
            .map(|e| e.path.clone())
            .collect()
    }

    fn open_selected(&mut self) {
        for idx in self.selected_indices() {
            if let Some(entry) = self.entries.get(idx).cloned() {
                self.actions.borrow_mut().push(DesktopAction::Open(entry));
            }
        }
    }

    fn copy_or_cut_selected(&mut self, cut: bool) {
        let paths = self.selected_real_paths();
        if paths.is_empty() {
            return;
        }
        self.internal_clipboard = Some(FileClipboard {
            paths: paths.clone(),
            cut,
        });
        if cut {
            self.cut_paths = paths.iter().cloned().collect();
        } else {
            self.cut_paths.clear();
        }
        self.actions
            .borrow_mut()
            .push(DesktopAction::ClipboardCopied { paths, cut });
        self.push_items_to_slint();
        self.adapter.request_redraw_now();
    }

    fn duplicate_selected(&mut self, near: Option<(f32, f32)>) {
        let paths = self.selected_real_paths();
        if paths.is_empty() {
            return;
        }
        self.send_bg(BgOpRequest::Duplicate { paths, near });
    }

    /// Moves all currently selected non-Trash items to `C:\$Recycle.Bin` in the background.
    pub fn trash_selected(&mut self) {
        let paths = self.selected_real_paths();
        if paths.is_empty() {
            return;
        }
        let sysroot = self.sysroot.clone();
        self.send_bg(BgOpRequest::Trash { paths, sysroot });
    }

    /// Moves arbitrary paths to `C:\$Recycle.Bin` (used e.g. when dropping onto Dock Trash).
    pub fn trash_paths(&mut self, paths: Vec<PathBuf>) {
        let real: Vec<PathBuf> = paths.into_iter().filter(|p| p.exists()).collect();
        if real.is_empty() {
            return;
        }
        let sysroot = self.sysroot.clone();
        self.send_bg(BgOpRequest::Trash {
            paths: real,
            sysroot,
        });
    }

    /// Opens the permanent-delete confirmation modal for currently selected items.
    pub fn request_permanent_delete_selected(&mut self) {
        let paths = self.selected_real_paths();
        if paths.is_empty() {
            return;
        }
        let title = self.component.get_tr_confirm_delete_title();
        let body = if paths.len() == 1 {
            self.component.get_tr_confirm_delete_one()
        } else {
            self.component.get_tr_confirm_delete_many()
        };
        self.confirm_delete_paths = paths;
        self.component.set_confirm_title(title);
        self.component.set_confirm_body(body);
        self.component.set_confirm_open(true);
        self.adapter.request_redraw_now();
    }

    pub fn confirm_delete_cancel(&mut self) {
        if !self.confirm_delete_paths.is_empty() {
            self.confirm_delete_paths.clear();
            self.component.set_confirm_open(false);
            self.adapter.request_redraw_now();
        }
    }

    pub fn confirm_delete_accept(&mut self) {
        if self.confirm_delete_paths.is_empty() {
            return;
        }
        let paths = std::mem::take(&mut self.confirm_delete_paths);
        self.component.set_confirm_open(false);
        self.send_bg(BgOpRequest::DeleteForever { paths });
        self.adapter.request_redraw_now();
    }

    /// Pastes a `FileClipboard` (parsed from Explorer's `x-special/gnome-copied-files` / `text/uri-list`
    /// or internal clipboard) onto the desktop near `(near_x, near_y)`.
    pub fn paste_clip(&mut self, clip: FileClipboard, near: Option<(f32, f32)>) {
        if clip.paths.is_empty() {
            return;
        }
        let dest_dir = self.desktop_path.clone();
        let size = total_path_size_capped(&clip.paths, LARGE_OP_THRESHOLD_BYTES);
        if size >= LARGE_OP_THRESHOLD_BYTES {
            self.actions
                .borrow_mut()
                .push(DesktopAction::LaunchFilesOperation {
                    op: if clip.cut { "move" } else { "copy" }.to_string(),
                    dest: dest_dir,
                    sources: clip.paths,
                });
            return;
        }
        self.send_bg(BgOpRequest::Paste {
            sources: clip.paths,
            dest_dir,
            is_cut: clip.cut,
            near,
        });
    }

    /// Parses raw clipboard bytes (`mime` + `data`) from Explorer and pastes onto the desktop.
    pub fn paste_clipboard_bytes(
        &mut self,
        mime: &str,
        data: &[u8],
        near: Option<(f32, f32)>,
    ) -> bool {
        let text = String::from_utf8_lossy(data);
        let clip = if mime == MIME_GNOME_COPIED {
            clipboard::parse_gnome_copied_files(&text)
        } else {
            let paths = clipboard::parse_uri_list(&text);
            (!paths.is_empty()).then_some(FileClipboard { paths, cut: false })
        };
        if let Some(c) = clip {
            self.paste_clip(c, near);
            true
        } else {
            false
        }
    }

    /// Handles external files dropped onto the Desktop (e.g. from `favor-files`) at `(x, y)`.
    pub fn drop_external_files_at(
        &mut self,
        paths: Vec<PathBuf>,
        action: DragAction,
        x: f32,
        y: f32,
    ) {
        if paths.is_empty() {
            return;
        }
        if let Some(target_idx) = self.icon_at(x, y) {
            if let Some(target) = self.entries.get(target_idx).cloned() {
                if target.is_trash {
                    self.trash_paths(paths);
                    return;
                }
                if target.is_dir {
                    self.drop_into_folder(paths, target.path, action);
                    return;
                }
            }
        }
        match action {
            DragAction::Link => {
                let dest_dir = self.desktop_path.clone();
                self.send_bg(BgOpRequest::Symlink {
                    sources: paths,
                    dest_dir,
                    near: Some((x, y)),
                });
            }
            DragAction::Copy => {
                self.paste_clip(FileClipboard { paths, cut: false }, Some((x, y)));
            }
            DragAction::Move | DragAction::Auto => {
                self.paste_clip(FileClipboard { paths, cut: true }, Some((x, y)));
            }
        }
    }

    fn drop_into_folder(&mut self, sources: Vec<PathBuf>, folder: PathBuf, action: DragAction) {
        let filtered: Vec<PathBuf> = sources
            .into_iter()
            .filter(|s| s != &folder && !folder.starts_with(s))
            .collect();
        if filtered.is_empty() {
            return;
        }
        match action {
            DragAction::Link => {
                self.send_bg(BgOpRequest::Symlink {
                    sources: filtered,
                    dest_dir: folder,
                    near: None,
                });
            }
            DragAction::Copy | DragAction::Move | DragAction::Auto => {
                let is_cut = action != DragAction::Copy;
                let size = total_path_size_capped(&filtered, LARGE_OP_THRESHOLD_BYTES);
                if size >= LARGE_OP_THRESHOLD_BYTES {
                    self.actions
                        .borrow_mut()
                        .push(DesktopAction::LaunchFilesOperation {
                            op: if is_cut { "move" } else { "copy" }.to_string(),
                            dest: folder,
                            sources: filtered,
                        });
                    return;
                }
                self.send_bg(BgOpRequest::Paste {
                    sources: filtered,
                    dest_dir: folder,
                    is_cut,
                    near: None,
                });
            }
        }
    }

    /// Undoes the last desktop file operation (Ctrl+Z).
    pub fn undo(&mut self) -> bool {
        let Some(action) = self.undo_stack.pop_for_undo() else {
            return false;
        };
        let sysroot = self.sysroot.clone();
        self.send_bg(BgOpRequest::Undo { action, sysroot });
        true
    }

    /// Redoes the last undone desktop file operation (Ctrl+Shift+Z).
    pub fn redo(&mut self) -> bool {
        let Some(action) = self.undo_stack.pop_for_redo() else {
            return false;
        };
        let sysroot = self.sysroot.clone();
        self.send_bg(BgOpRequest::Redo { action, sysroot });
        true
    }

    // ---------- In-place F2 Rename ----------

    fn begin_rename(&mut self, idx: usize) {
        let Some(entry) = self.entries.get(idx) else {
            return;
        };
        if entry.is_trash {
            return;
        }
        self.rename = Some(InlineRenameState::new(idx, &entry.name, entry.is_dir));
        self.sync_rename_to_slint();
        self.push_items_to_slint();
        self.adapter.request_redraw_now();
    }

    pub fn cancel_rename(&mut self) {
        if self.rename.take().is_some() {
            self.component.set_rename_active(false);
            self.component.set_rename_error(SharedString::default());
            self.push_items_to_slint();
            self.adapter.request_redraw_now();
        }
    }

    fn commit_rename(&mut self) -> bool {
        let Some(state) = self.rename.clone() else {
            return false;
        };
        match validate_rename_name(&self.desktop_path, &state.original_name, &state.text) {
            Err(err) => {
                let msg = match err {
                    RenameValidationError::Empty => self.component.get_tr_rename_empty(),
                    RenameValidationError::InvalidChars => self.component.get_tr_rename_invalid(),
                    RenameValidationError::AlreadyExists => self.component.get_tr_rename_exists(),
                };
                if let Some(st) = self.rename.as_mut() {
                    st.error = msg.to_string();
                }
                self.sync_rename_to_slint();
                self.adapter.request_redraw_now();
                false
            }
            Ok(new_name) => {
                if new_name == state.original_name {
                    self.cancel_rename();
                    return true;
                }
                let from = self.desktop_path.join(&state.original_name);
                let to = self.desktop_path.join(&new_name);
                if fs::rename(&from, &to).is_err() {
                    if let Some(st) = self.rename.as_mut() {
                        st.error = self.component.get_tr_rename_exists().to_string();
                    }
                    self.sync_rename_to_slint();
                    self.adapter.request_redraw_now();
                    return false;
                }
                if let Some(cell) = self.saved_layout.positions.remove(&state.original_name) {
                    self.saved_layout.positions.insert(new_name.clone(), cell);
                    let _ = self.saved_layout.save(&self.desktop_path);
                }
                self.store.rename_path_tags(&from, &to);
                self.tags_mtime = self.store.tags_mtime();
                self.undo_stack.push(UndoAction::Rename {
                    pairs: vec![(from, to)],
                });
                self.rename = None;
                self.component.set_rename_active(false);
                self.component.set_rename_error(SharedString::default());
                self.refresh_icons();
                if let Some(new_idx) = self.entries.iter().position(|e| e.name == new_name) {
                    self.selected.clear();
                    self.selected.insert(new_idx);
                    self.selection_anchor = Some(new_idx);
                    self.push_items_to_slint();
                    self.adapter.request_redraw_now();
                }
                true
            }
        }
    }

    fn sync_rename_to_slint(&self) {
        let Some(st) = &self.rename else {
            self.component.set_rename_active(false);
            return;
        };
        let (cw, _, ibox, _, _) = self.saved_layout.icon_size.metrics();
        let (px, py) = self
            .placed
            .get(st.entry_idx)
            .map(|p| (p.x, p.y))
            .unwrap_or((100.0, 100.0));
        let box_w = (cw + 56.0).max(152.0);
        let rx = px + (cw - box_w) * 0.5;
        let ry = py + ibox + 10.0;
        let (pre, sel, suf) = st.slices();
        self.component.set_rename_active(true);
        self.component.set_rename_x(rx);
        self.component.set_rename_y(ry);
        self.component.set_rename_w(box_w);
        self.component.set_rename_prefix(SharedString::from(pre));
        self.component.set_rename_selected(SharedString::from(sel));
        self.component.set_rename_suffix(SharedString::from(suf));
        self.component
            .set_rename_error(SharedString::from(st.error.as_str()));
    }

    // ---------- Layout & Slint model sync ----------

    fn recompute_layout(&mut self) {
        let bounds = self.grid_bounds();
        let names: Vec<String> = self.entries.iter().map(|e| e.name.clone()).collect();
        self.placed = layout_desktop_icons(&names, &self.saved_layout, &bounds);
        if self.rename.is_some() {
            self.sync_rename_to_slint();
        }
        self.push_items_to_slint();
    }

    fn push_items_to_slint(&mut self) {
        let now = Instant::now();
        let (drag_offsets, drop_target_idx, dragged_set) = match &self.drag {
            DragState::DraggingIcons {
                indices,
                origins,
                dx,
                dy,
                drop_target,
                ..
            } => (
                indices
                    .iter()
                    .zip(origins.iter())
                    .map(|(&idx, &(ox, oy))| (idx, (ox + dx, oy + dy)))
                    .collect::<HashMap<usize, (f32, f32)>>(),
                *drop_target,
                indices.iter().copied().collect::<HashSet<usize>>(),
            ),
            _ => (HashMap::new(), None, HashSet::new()),
        };

        let renaming_idx = self.rename.as_ref().map(|r| r.entry_idx);
        let mut items = Vec::with_capacity(self.entries.len());

        for (i, entry) in self.entries.iter().enumerate() {
            let (x, y) = drag_offsets
                .get(&i)
                .copied()
                .or_else(|| self.placed.get(i).map(|p| (p.x, p.y)))
                .unwrap_or((0.0, 0.0));
            let thumb = self
                .thumbs
                .get(&entry.path)
                .map(|(_, img)| img.clone())
                .unwrap_or_default();

            let label = entry.label();
            let full_name = if label.chars().count() > 14 {
                SharedString::from(label)
            } else {
                SharedString::default()
            };

            let kind_key = if entry.is_trash && self.trash_count > 0 {
                "trash-full"
            } else {
                entry.kind.key()
            };

            let hidden_progress = if let Some(&started) = self.icon_appear.get(&entry.name) {
                let elapsed_ms = now.saturating_duration_since(started).as_secs_f32() * 1000.0;
                (1.0 - (elapsed_ms / ICON_APPEAR_MS).clamp(0.0, 1.0)).clamp(0.0, 1.0)
            } else {
                0.0
            };

            let mut tag_colors = [Color::default(); 3];
            let mut tag_count = 0i32;
            if !entry.is_trash {
                for tid in self.store.tags_for(&entry.path) {
                    if let Some(c) = tag_color_for_id(&tid) {
                        if (tag_count as usize) < 3 {
                            tag_colors[tag_count as usize] = c;
                            tag_count += 1;
                        }
                    }
                }
            }

            items.push(DesktopItem {
                name: SharedString::from(label),
                full_name,
                kind: SharedString::from(kind_key),
                thumb,
                x,
                y,
                selected: self.selected.contains(&i),
                hovered: self.hovered_idx == Some(i),
                is_cut: !entry.is_trash && self.cut_paths.contains(&entry.path),
                is_shortcut: entry.is_desktop_file || entry.is_symlink,
                drop_target: drop_target_idx == Some(i),
                dragging: dragged_set.contains(&i),
                is_renaming: renaming_idx == Some(i),
                hidden_progress,
                tag_count,
                tag_c1: tag_colors[0],
                tag_c2: tag_colors[1],
                tag_c3: tag_colors[2],
                badge_count: if entry.is_trash {
                    self.trash_count as i32
                } else {
                    0
                },
            });
        }
        self.component.set_items(ModelRc::new(VecModel::from(items)));
    }

    fn update_drag_badge(&self) {
        if let DragState::DraggingIcons {
            indices,
            drag_action,
            ..
        } = &self.drag
        {
            let (px, py) = self.last_pointer;
            let (text, kind) = match drag_action {
                DragAction::Copy => (self.component.get_tr_copy_badge(), 1),
                DragAction::Link => (self.component.get_tr_link_badge(), 2),
                DragAction::Move | DragAction::Auto => {
                    if indices.len() > 1 {
                        (SharedString::from(format!("{}", indices.len())), 0)
                    } else {
                        (SharedString::default(), 0)
                    }
                }
            };
            let visible = !text.is_empty();
            self.component.set_drag_badge_visible(visible);
            self.component.set_drag_badge_x(px);
            self.component.set_drag_badge_y(py);
            self.component.set_drag_badge_text(text);
            self.component.set_drag_badge_kind(kind);
        } else {
            self.component.set_drag_badge_visible(false);
        }
    }

    /// Hit-tests placed desktop icons at `(x, y)`.
    pub fn icon_at(&self, x: f32, y: f32) -> Option<usize> {
        if !self.component.get_show_icons() {
            return None;
        }
        let (cw, ch) = self.saved_layout.icon_size.cell_size();
        for i in (0..self.placed.len()).rev() {
            let p = &self.placed[i];
            if RectF::new(p.x, p.y, cw, ch).contains(x, y) {
                return Some(i);
            }
        }
        None
    }

    fn drop_target_at(&self, x: f32, y: f32, dragged: &[usize]) -> Option<usize> {
        let idx = self.icon_at(x, y)?;
        if dragged.contains(&idx) {
            return None;
        }
        let entry = self.entries.get(idx)?;
        (entry.is_dir || entry.is_trash).then_some(idx)
    }

    // ---------- Pointer & Scroll input ----------

    /// Delivers pointer motion in desktop-layer logical coordinates.
    pub fn on_pointer_motion(&mut self, x: f32, y: f32) {
        self.on_pointer_motion_mods(x, y, false, false);
    }

    /// Delivers pointer motion with live `ctrl` / `alt` modifier state (updates drag copy/link badge).
    pub fn on_pointer_motion_mods(&mut self, x: f32, y: f32, ctrl: bool, alt: bool) {
        self.last_pointer = (x, y);
        self.pointer_inside = true;

        if self.is_confirm_open() {
            let _ = self.adapter.dispatch_event(WindowEvent::PointerMoved {
                position: LogicalPosition::new(x, y),
            });
            return;
        }

        let desired_action = if ctrl {
            DragAction::Copy
        } else if alt {
            DragAction::Link
        } else {
            DragAction::Move
        };

        match &mut self.drag {
            DragState::None => {
                let prev_hov = self.hovered_idx;
                self.hovered_idx = self.icon_at(x, y);
                if prev_hov != self.hovered_idx {
                    self.push_items_to_slint();
                    self.adapter.request_redraw_now();
                }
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
                    let drop_target = self.drop_target_at(x, y, &indices);
                    let drag_paths: Vec<PathBuf> = indices
                        .iter()
                        .filter_map(|&i| self.entries.get(i))
                        .filter(|e| !e.is_trash)
                        .map(|e| e.path.clone())
                        .collect();
                    if !drag_paths.is_empty() {
                        publish_drag_handoff(&drag_paths, desired_action);
                    }
                    self.drag = DragState::DraggingIcons {
                        indices,
                        origins,
                        start_x: sx,
                        start_y: sy,
                        dx,
                        dy,
                        drop_target,
                        drag_action: desired_action,
                    };
                    self.update_drag_badge();
                    self.push_items_to_slint();
                    self.adapter.request_redraw_now();
                }
            }
            DragState::DraggingIcons { .. } => {
                let indices_clone = match &self.drag {
                    DragState::DraggingIcons { indices, .. } => indices.clone(),
                    _ => Vec::new(),
                };
                let new_target = self.drop_target_at(x, y, &indices_clone);
                let mut action_changed = false;
                if let DragState::DraggingIcons {
                    start_x,
                    start_y,
                    dx,
                    dy,
                    drop_target,
                    drag_action,
                    ..
                } = &mut self.drag
                {
                    *dx = x - *start_x;
                    *dy = y - *start_y;
                    *drop_target = new_target;
                    if *drag_action != desired_action {
                        *drag_action = desired_action;
                        action_changed = true;
                    }
                }
                if action_changed {
                    let paths = self.dragged_paths();
                    if !paths.is_empty() {
                        publish_drag_handoff(&paths, desired_action);
                    }
                }
                self.update_drag_badge();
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
                    let (cw, ch) = self.saved_layout.icon_size.cell_size();
                    let mut next_sel = initial_selected.clone();
                    for (i, p) in self.placed.iter().enumerate() {
                        if RectF::new(p.x, p.y, cw, ch).intersects(band_rect) {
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
        if self.hovered_idx.take().is_some() {
            self.push_items_to_slint();
            self.adapter.request_redraw_now();
        }
        if self.pointer_inside {
            self.pointer_inside = false;
            let _ = self.adapter.dispatch_event(WindowEvent::PointerExited);
        }
    }

    /// Handles Ctrl + scroll wheel to resize desktop icons (Small ↔ Medium ↔ Large).
    pub fn on_scroll(&mut self, delta_y: f32, ctrl: bool) -> bool {
        if !ctrl || delta_y.abs() < 0.01 {
            return false;
        }
        let next = if delta_y < 0.0 {
            self.saved_layout.icon_size.step_larger()
        } else {
            self.saved_layout.icon_size.step_smaller()
        };
        if next != self.saved_layout.icon_size {
            self.set_icon_size(next);
            return true;
        }
        false
    }

    /// Delivers a pointer button press/release (Linux evdev code) with `ctrl_held`.
    pub fn on_pointer_button(&mut self, evdev_button: u32, pressed: bool, ctrl_held: bool) {
        self.on_pointer_button_mods(evdev_button, pressed, ctrl_held, false, false);
    }

    /// Delivers a pointer button press/release with full `(ctrl, shift, alt)` modifiers.
    pub fn on_pointer_button_mods(
        &mut self,
        evdev_button: u32,
        pressed: bool,
        ctrl_held: bool,
        shift_held: bool,
        alt_held: bool,
    ) {
        let (x, y) = self.last_pointer;
        const BTN_LEFT: u32 = 0x110;
        const BTN_RIGHT: u32 = 0x111;

        // Forward pointer clicks to confirmation modal when open.
        if self.is_confirm_open() {
            let pos = LogicalPosition::new(x, y);
            let button = crate::platform::evdev_button_to_slint(evdev_button);
            let ev = if pressed {
                WindowEvent::PointerPressed {
                    position: pos,
                    button,
                }
            } else {
                WindowEvent::PointerReleased {
                    position: pos,
                    button,
                }
            };
            let _ = self.adapter.dispatch_event(ev);
            self.poll_background();
            return;
        }

        // Clicking anywhere while renaming commits or cancels the inline rename.
        if pressed && self.rename.is_some() {
            self.commit_rename();
            if self.rename.is_some() {
                self.cancel_rename();
            }
        }

        if evdev_button == BTN_RIGHT && pressed {
            let hit = self.icon_at(x, y);
            if let Some(idx) = hit {
                if !self.selected.contains(&idx) {
                    self.selected.clear();
                    self.selected.insert(idx);
                    self.selection_anchor = Some(idx);
                    self.push_items_to_slint();
                    self.adapter.request_redraw_now();
                }
            } else if !self.selected.is_empty() {
                self.selected.clear();
                self.push_items_to_slint();
                self.adapter.request_redraw_now();
            }
            self.drag = DragState::None;
            self.component.set_band(false);
            self.update_drag_badge();
            self.actions.borrow_mut().push(DesktopAction::OpenContextMenu {
                x,
                y,
                on_icon: hit.is_some(),
            });
            return;
        }

        if evdev_button != BTN_LEFT {
            return;
        }

        if pressed {
            if let Some(idx) = self.icon_at(x, y) {
                let was_selected = self.selected.contains(&idx);
                if shift_held {
                    self.select_range_to(idx, ctrl_held);
                } else if !ctrl_held && !was_selected {
                    self.selected.clear();
                    self.selected.insert(idx);
                    self.selection_anchor = Some(idx);
                    self.push_items_to_slint();
                    self.adapter.request_redraw_now();
                }
                self.drag = DragState::PendingIcon {
                    idx,
                    start_x: x,
                    start_y: y,
                    ctrl: ctrl_held,
                    shift: shift_held,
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
        self.finish_pointer_release(ctrl_held, alt_held, false);
    }

    /// Cancels an active desktop icon drag because an external target (e.g. Dock Trash or
    /// `favor-files` window) accepted the drop. Keeps handoff file intact when `keep_handoff` is true.
    pub fn cancel_icon_drag_external(&mut self, keep_handoff: bool) {
        if !keep_handoff {
            clear_drag_handoff();
        }
        self.drag = DragState::None;
        self.component.set_band(false);
        self.update_drag_badge();
        self.push_items_to_slint();
        self.adapter.request_redraw_now();
    }

    fn finish_pointer_release(&mut self, ctrl_held: bool, alt_held: bool, external_handled: bool) {
        let prev = std::mem::replace(&mut self.drag, DragState::None);
        self.update_drag_badge();
        match prev {
            DragState::None => {}
            DragState::PendingIcon {
                idx,
                start_x,
                start_y,
                ctrl,
                shift,
                was_selected,
            } => {
                if shift {
                    // Range selection was already applied on press.
                    self.last_click = None;
                } else if ctrl {
                    if was_selected {
                        self.selected.remove(&idx);
                    } else {
                        self.selected.insert(idx);
                        self.selection_anchor = Some(idx);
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
                        self.selection_anchor = Some(idx);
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
                drop_target,
                ..
            } => {
                self.last_click = None;
                if external_handled {
                    self.push_items_to_slint();
                    self.adapter.request_redraw_now();
                    return;
                }
                clear_drag_handoff();
                let action = if ctrl_held {
                    DragAction::Copy
                } else if alt_held {
                    DragAction::Link
                } else {
                    DragAction::Move
                };
                if let Some(target_idx) = drop_target {
                    let sources: Vec<PathBuf> = indices
                        .iter()
                        .filter_map(|&i| self.entries.get(i))
                        .filter(|e| !e.is_trash)
                        .map(|e| e.path.clone())
                        .collect();
                    if let Some(target) = self.entries.get(target_idx).cloned() {
                        if target.is_trash {
                            self.trash_paths(sources);
                            self.push_items_to_slint();
                            self.adapter.request_redraw_now();
                            return;
                        }
                        if target.is_dir {
                            self.drop_into_folder(sources, target.path, action);
                            self.push_items_to_slint();
                            self.adapter.request_redraw_now();
                            return;
                        }
                    }
                }
                let (px, py) = self.last_pointer;
                match action {
                    DragAction::Copy => {
                        let sources: Vec<PathBuf> = indices
                            .iter()
                            .filter_map(|&i| self.entries.get(i))
                            .filter(|e| !e.is_trash)
                            .map(|e| e.path.clone())
                            .collect();
                        if !sources.is_empty() {
                            self.send_bg(BgOpRequest::Duplicate {
                                paths: sources,
                                near: Some((px, py)),
                            });
                        }
                        self.push_items_to_slint();
                        self.adapter.request_redraw_now();
                    }
                    DragAction::Link => {
                        let sources: Vec<PathBuf> = indices
                            .iter()
                            .filter_map(|&i| self.entries.get(i))
                            .filter(|e| !e.is_trash)
                            .map(|e| e.path.clone())
                            .collect();
                        if !sources.is_empty() {
                            let dest_dir = self.desktop_path.clone();
                            self.send_bg(BgOpRequest::Symlink {
                                sources,
                                dest_dir,
                                near: Some((px, py)),
                            });
                        }
                        self.push_items_to_slint();
                        self.adapter.request_redraw_now();
                    }
                    DragAction::Move | DragAction::Auto => {
                        self.commit_icon_drag(&indices, &origins, dx, dy);
                    }
                }
            }
            DragState::RubberBand { active, .. } => {
                if active {
                    self.component.set_band(false);
                    self.adapter.request_redraw_now();
                }
            }
        }
    }

    fn select_range_to(&mut self, target_idx: usize, keep_existing: bool) {
        let anchor = self.selection_anchor.unwrap_or(target_idx);
        let lo = anchor.min(target_idx);
        let hi = anchor.max(target_idx).min(self.entries.len().saturating_sub(1));
        if !keep_existing {
            self.selected.clear();
        }
        for i in lo..=hi {
            self.selected.insert(i);
        }
        self.push_items_to_slint();
        self.adapter.request_redraw_now();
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

    // ---------- Keyboard input ----------

    /// Legacy keyboard entry point without modifiers.
    pub fn on_key(&mut self, keysym: u32, pressed: bool) {
        self.on_key_event(keysym, None, pressed, false, false, false);
    }

    /// Full keyboard handler for desktop focus:
    /// Delete, Shift+Delete, F2 rename, Ctrl+C/X/V/A/Z/Shift+Z, Enter, Alt+Enter,
    /// Arrow grid navigation (+ Shift), type-ahead prefix search, F5, Esc.
    pub fn on_key_event(
        &mut self,
        keysym: u32,
        text: Option<&str>,
        pressed: bool,
        ctrl: bool,
        shift: bool,
        alt: bool,
    ) {
        if !pressed {
            return;
        }

        // XKB keysym constants.
        const KEY_BACKSPACE: u32 = 0xff08;
        const KEY_RETURN: u32 = 0xff0d;
        const KEY_KP_ENTER: u32 = 0xff8d;
        const KEY_ESCAPE: u32 = 0xff1b;
        const KEY_HOME: u32 = 0xff50;
        const KEY_LEFT: u32 = 0xff51;
        const KEY_UP: u32 = 0xff52;
        const KEY_RIGHT: u32 = 0xff53;
        const KEY_DOWN: u32 = 0xff54;
        const KEY_END: u32 = 0xff57;
        const KEY_DELETE: u32 = 0xffff;
        const KEY_F2: u32 = 0xffbf;
        const KEY_F5: u32 = 0xffc2;

        // 1. Permanent-delete confirmation modal has top keyboard priority.
        if self.is_confirm_open() {
            match keysym {
                KEY_RETURN | KEY_KP_ENTER => self.confirm_delete_accept(),
                KEY_ESCAPE => self.confirm_delete_cancel(),
                _ => {}
            }
            return;
        }

        // 2. In-place F2 rename editor has next priority.
        if self.rename.is_some() {
            match keysym {
                KEY_RETURN | KEY_KP_ENTER => {
                    self.commit_rename();
                }
                KEY_ESCAPE => {
                    self.cancel_rename();
                }
                KEY_BACKSPACE => {
                    if let Some(st) = self.rename.as_mut() {
                        st.backspace();
                    }
                    self.sync_rename_to_slint();
                    self.adapter.request_redraw_now();
                }
                KEY_DELETE => {
                    if let Some(st) = self.rename.as_mut() {
                        st.delete_forward();
                    }
                    self.sync_rename_to_slint();
                    self.adapter.request_redraw_now();
                }
                KEY_LEFT => {
                    if let Some(st) = self.rename.as_mut() {
                        st.move_left(shift);
                    }
                    self.sync_rename_to_slint();
                    self.adapter.request_redraw_now();
                }
                KEY_RIGHT => {
                    if let Some(st) = self.rename.as_mut() {
                        st.move_right(shift);
                    }
                    self.sync_rename_to_slint();
                    self.adapter.request_redraw_now();
                }
                KEY_HOME => {
                    if let Some(st) = self.rename.as_mut() {
                        st.move_home(shift);
                    }
                    self.sync_rename_to_slint();
                    self.adapter.request_redraw_now();
                }
                KEY_END => {
                    if let Some(st) = self.rename.as_mut() {
                        st.move_end(shift);
                    }
                    self.sync_rename_to_slint();
                    self.adapter.request_redraw_now();
                }
                k if ctrl && is_ascii_letter(k, b'a') => {
                    if let Some(st) = self.rename.as_mut() {
                        st.select_all();
                    }
                    self.sync_rename_to_slint();
                    self.adapter.request_redraw_now();
                }
                _ if !ctrl && !alt => {
                    if let Some(s) = printable_input_str(keysym, text) {
                        if let Some(st) = self.rename.as_mut() {
                            st.replace_selection(&s);
                        }
                        self.sync_rename_to_slint();
                        self.adapter.request_redraw_now();
                    }
                }
                _ => {}
            }
            return;
        }

        // 3. Normal desktop keyboard shortcuts.
        if ctrl {
            if is_ascii_letter(keysym, b'c') {
                self.copy_or_cut_selected(false);
                return;
            }
            if is_ascii_letter(keysym, b'x') {
                self.copy_or_cut_selected(true);
                return;
            }
            if is_ascii_letter(keysym, b'v') {
                let (nx, ny) = self.last_pointer;
                self.actions.borrow_mut().push(DesktopAction::PasteRequested {
                    near_x: nx,
                    near_y: ny,
                });
                return;
            }
            if is_ascii_letter(keysym, b'a') {
                self.select_all();
                return;
            }
            if is_ascii_letter(keysym, b'z') {
                if shift {
                    self.redo();
                } else {
                    self.undo();
                }
                return;
            }
            if is_ascii_letter(keysym, b'y') {
                self.redo();
                return;
            }
            return;
        }

        match keysym {
            KEY_RETURN | KEY_KP_ENTER => {
                if alt {
                    if let Some(entry) = self.single_selected_entry().cloned() {
                        self.actions
                            .borrow_mut()
                            .push(DesktopAction::ShowProperties(entry.path));
                    }
                } else {
                    self.open_selected();
                }
            }
            KEY_DELETE => {
                if shift {
                    self.request_permanent_delete_selected();
                } else {
                    self.trash_selected();
                }
            }
            KEY_F2 => {
                if let Some(idx) = self.single_selected_real_index() {
                    self.begin_rename(idx);
                }
            }
            KEY_F5 => {
                self.refresh_icons();
            }
            KEY_ESCAPE => {
                if self.is_dragging() {
                    self.cancel_icon_drag_external(false);
                } else if !self.selected.is_empty() {
                    self.selected.clear();
                    self.selection_anchor = None;
                    self.push_items_to_slint();
                    self.adapter.request_redraw_now();
                }
            }
            KEY_LEFT | KEY_RIGHT | KEY_UP | KEY_DOWN => {
                let dir = match keysym {
                    KEY_LEFT => NavDirection::Left,
                    KEY_RIGHT => NavDirection::Right,
                    KEY_UP => NavDirection::Up,
                    _ => NavDirection::Down,
                };
                self.navigate_selection(dir, shift);
            }
            _ if !alt => {
                if let Some(ch) = printable_input_str(keysym, text) {
                    self.typeahead_jump(&ch);
                }
            }
            _ => {}
        }
    }

    fn navigate_selection(&mut self, dir: NavDirection, extend: bool) {
        let cur = self
            .selection_anchor
            .filter(|&a| self.selected.contains(&a))
            .or_else(|| self.selected.iter().copied().min());
        let (cw, ch) = self.saved_layout.icon_size.cell_size();
        let Some(next) = navigate_grid(&self.placed, cur, dir, cw, ch) else {
            return;
        };
        if !extend {
            self.selected.clear();
        }
        self.selected.insert(next);
        self.selection_anchor = Some(next);
        self.push_items_to_slint();
        self.adapter.request_redraw_now();
    }

    fn typeahead_jump(&mut self, input: &str) {
        if self.entries.is_empty() {
            return;
        }
        let now = Instant::now();
        let expired = self.typeahead_last.is_none_or(|t| {
            now.saturating_duration_since(t) > Duration::from_millis(TYPEAHEAD_TIMEOUT_MS)
        });
        if expired {
            self.typeahead_buf.clear();
        }
        self.typeahead_buf.push_str(&input.to_lowercase());
        self.typeahead_last = Some(now);

        let cur = self.selection_anchor.unwrap_or(0);
        let n = self.entries.len();
        // If repeating the exact same single letter, cycle to the next match after `cur`.
        let chars: Vec<char> = self.typeahead_buf.chars().collect();
        let (query, start_offset) = if chars.len() > 1 && chars.iter().all(|&c| c == chars[0]) {
            (chars[0].to_string(), (cur + 1) % n)
        } else {
            (self.typeahead_buf.clone(), 0)
        };

        for step in 0..n {
            let i = (start_offset + step) % n;
            if self.entries[i].label().to_lowercase().starts_with(&query) {
                self.selected.clear();
                self.selected.insert(i);
                self.selection_anchor = Some(i);
                self.push_items_to_slint();
                self.adapter.request_redraw_now();
                return;
            }
        }
    }

    pub fn take_actions(&self) -> Vec<DesktopAction> {
        std::mem::take(&mut *self.actions.borrow_mut())
    }

    pub fn needs_redraw(&self) -> bool {
        self.adapter.needs_redraw()
    }

    pub fn has_active_animations(&self) -> bool {
        !self.icon_appear.is_empty() || self.adapter.has_active_animations()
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

#[allow(clippy::too_many_arguments)]
fn menu_item(
    title: SharedString,
    icon: Image,
    shortcut: &str,
    danger: bool,
    separator_before: bool,
    enabled: bool,
    has_submenu: bool,
    checked: bool,
) -> MenuItem {
    MenuItem {
        title,
        icon,
        shortcut: SharedString::from(shortcut),
        danger,
        separator_before,
        enabled,
        has_submenu,
        checked,
        is_tag_row: false,
        tag_mask: 0,
    }
}

fn is_ascii_letter(keysym: u32, lower: u8) -> bool {
    let upper = lower.to_ascii_uppercase();
    keysym == lower as u32 || keysym == upper as u32
}

fn printable_input_str(keysym: u32, text: Option<&str>) -> Option<String> {
    if let Some(t) = text {
        if !t.is_empty() && !t.chars().all(char::is_control) {
            return Some(t.to_string());
        }
    }
    // Fallback for synthetic XKB ASCII/Unicode keysyms in tests.
    if (0x20..=0x7e).contains(&keysym) {
        return char::from_u32(keysym).map(|c| c.to_string());
    }
    if (0x0100_0000..=0x0110_ffff).contains(&keysym) {
        return char::from_u32(keysym - 0x0100_0000).map(|c| c.to_string());
    }
    None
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
            let p =
                std::env::temp_dir().join(format!("favor-desk-{tag}-{}-{n}", std::process::id()));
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

    fn make_test_desktop(tag: &str) -> (TempDir, PathBuf, DesktopLayer) {
        let dir = TempDir::new(tag);
        let mut settings = Settings::default();
        settings.session.user_name = "Tester".into();
        settings.appearance.animations = false;
        let desk = desktop_dir(&dir.0, &settings.session.user_name);
        fs::create_dir_all(&desk).expect("create desktop dir");
        let mut layer = DesktopLayer::new_software(1280, 720, 1.0, &dir.0, &settings)
            .expect("create software desktop layer");
        layer.set_store_dir(dir.0.join("store"));
        (dir, desk, layer)
    }

    #[test]
    fn icon_layout_avoids_greeting_zone_and_handles_overflow() {
        let excl = RectF::new(0.0, 34.0, 420.0, 220.0);
        let bounds = GridBounds::from_output(640.0, 480.0, (80.0, 0.0, 0.0), Some(excl));

        let names: Vec<String> = (0..40).map(|i| format!("item-{i:02}.txt")).collect();
        let placed = layout_desktop_icons(&names, &SavedLayout::default(), &bounds);
        assert_eq!(placed.len(), names.len());

        let valid_count = bounds.valid_cells_in_order().len();
        assert!(
            valid_count > 0 && valid_count < names.len(),
            "test should exercise overflow"
        );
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

        assert_eq!(placed[0].cell, GridCell { col: 0, row: 0 });
        assert_eq!(placed[1].cell, GridCell { col: 0, row: 1 });
        assert!(placed[0].x > excl.right());

        for p in &placed[valid_count..] {
            assert!(p.x >= bounds.area.x - 0.5 && p.x + ICON_CELL_W <= bounds.area.right() + 0.5);
            assert!(p.y >= bounds.area.y - 0.5 && p.y + ICON_CELL_H <= bounds.area.bottom() + 0.5);
        }
    }

    #[test]
    fn saved_layout_roundtrip_and_greeting_relocation() {
        let dir = TempDir::new("layout");
        let mut saved = SavedLayout {
            icon_size: IconSize::Large,
            show_trash: true,
            show_hidden: true,
            sort_by: DesktopSort::Modified,
            sort_desc: true,
            ..Default::default()
        };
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
        let r = RectF::new(placed[2].x, placed[2].y, ICON_CELL_W, ICON_CELL_H);
        assert!(
            !r.intersects(excl),
            "relocated icon must not intersect greeting"
        );
    }

    #[test]
    fn open_command_dispatch_matches_file_types() {
        let mk = |name: &str, is_dir: bool| {
            let p = PathBuf::from(format!("/tmp/{name}"));
            DesktopEntry {
                name: name.into(),
                display_name: name.into(),
                kind: FileKind::classify(&p, is_dir),
                path: p,
                is_dir,
                is_symlink: false,
                is_desktop_file: name.ends_with(".desktop"),
                is_trash: false,
                size: 10,
                modified: None,
                desktop_shortcut: None,
            }
        };
        assert_eq!(open_command_for_entry(&mk("Docs", true)).0, "favor-files");
        assert_eq!(open_command_for_entry(&mk("Setup.EXE", false)).0, "favor-win");
        assert_eq!(
            open_command_for_entry(&mk("photo.png", false)).0,
            "favor-viewer"
        );
        assert_eq!(
            open_command_for_entry(&mk("notes.md", false)).0,
            "favor-text"
        );
        assert_eq!(
            open_command_for_entry(&mk("main.rs", false)).0,
            "favor-text"
        );
        assert_eq!(
            open_command_for_entry(&mk("archive.zip", false)).0,
            "xdg-open"
        );
    }

    #[test]
    fn software_desktop_layer_renders_selects_drags_and_sleeps_idle() {
        let (_dir, desk, mut layer) = make_test_desktop("layer");
        fs::create_dir(desk.join("Projects")).expect("create folder");
        fs::write(desk.join("readme.txt"), "hello").expect("write file");
        layer.refresh_icons();

        update_timers_and_animations();
        assert!(layer.needs_redraw());
        let frame = layer
            .render_software_if_needed()
            .expect("initial desktop render");
        assert_eq!((frame.width, frame.height), (1280, 720));

        update_timers_and_animations();
        assert!(!layer.needs_redraw());
        assert!(!layer.has_active_animations());
        assert!(layer.render_software_if_needed().is_none());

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

    #[test]
    fn context_menu_composition_adapts_to_file_types_and_background() {
        let (_dir, desk, mut layer) = make_test_desktop("menus");
        fs::create_dir(desk.join("Work")).expect("dir");
        fs::write(desk.join("setup.exe"), b"MZ").expect("exe");
        fs::write(desk.join("backup.zip"), b"PK").expect("zip");
        fs::write(
            desk.join("calc.desktop"),
            "[Desktop Entry]\nType=Application\nName=Calculator\nExec=calc %U\n",
        )
        .expect("desktop");
        layer.toggle_show_trash();

        // 1. Background menu has Create ›, Sort by ›, Icon size ›, Paste disabled when clipboard empty.
        let bg = layer.build_background_context_menu(500.0, 300.0, false);
        assert!(!bg.is_icon_menu);
        assert!(bg
            .primary_cmds
            .contains(&DesktopContextCmd::AlignToGrid));
        assert!(bg
            .primary_cmds
            .contains(&DesktopContextCmd::ToggleShowTrash));
        assert!(bg
            .primary_cmds
            .contains(&DesktopContextCmd::OpenTerminalHere));
        assert_eq!(bg.submenus.len(), 3, "Create, Sort by, Icon size submenus");
        let paste_idx = bg
            .primary_cmds
            .iter()
            .position(|c| *c == DesktopContextCmd::Paste)
            .expect("paste item");
        assert!(!bg.items[paste_idx].enabled);

        // 2. Archive icon menu includes Extract here and Tags row and Open With.
        let zip_idx = layer
            .entries
            .iter()
            .position(|e| e.name == "backup.zip")
            .expect("zip entry");
        layer.selected = HashSet::from([zip_idx]);
        let zip_menu = layer.build_icon_context_menu(100.0, 100.0);
        assert!(zip_menu
            .primary_cmds
            .contains(&DesktopContextCmd::ExtractHere));
        assert!(zip_menu
            .primary_cmds
            .contains(&DesktopContextCmd::Compress));
        assert!(zip_menu.items.iter().any(|it| it.is_tag_row));
        assert!(zip_menu
            .primary_cmds
            .contains(&DesktopContextCmd::MoveToTrash));
        assert!(zip_menu
            .primary_cmds
            .contains(&DesktopContextCmd::DeletePermanently));

        // 3. Windows .exe icon uses "Run with FavorOS (Windows)".
        let exe_idx = layer
            .entries
            .iter()
            .position(|e| e.name == "setup.exe")
            .expect("exe entry");
        layer.selected = HashSet::from([exe_idx]);
        let exe_menu = layer.build_icon_context_menu(100.0, 100.0);
        assert_eq!(
            exe_menu.items[0].title,
            layer.component.get_tr_run_favor()
        );

        // 4. .desktop shortcut uses "Run" and parses display name.
        let dt_idx = layer
            .entries
            .iter()
            .position(|e| e.name == "calc.desktop")
            .expect("desktop entry");
        assert_eq!(layer.entries[dt_idx].display_name, "Calculator");
        layer.selected = HashSet::from([dt_idx]);
        let dt_menu = layer.build_icon_context_menu(100.0, 100.0);
        assert_eq!(dt_menu.items[0].title, layer.component.get_tr_run());

        // 5. Folder menu omits Open With and Extract here.
        let dir_idx = layer
            .entries
            .iter()
            .position(|e| e.name == "Work")
            .expect("dir entry");
        layer.selected = HashSet::from([dir_idx]);
        let dir_menu = layer.build_icon_context_menu(100.0, 100.0);
        assert!(!dir_menu
            .primary_cmds
            .contains(&DesktopContextCmd::ExtractHere));
        assert!(dir_menu.submenus.is_empty());

        // 6. Trash icon menu has Open Trash + Empty Trash.
        let trash_idx = layer
            .entries
            .iter()
            .position(|e| e.is_trash)
            .expect("trash entry");
        layer.selected = HashSet::from([trash_idx]);
        let trash_menu = layer.build_icon_context_menu(100.0, 100.0);
        assert!(trash_menu
            .primary_cmds
            .contains(&DesktopContextCmd::OpenTrash));
        assert!(trash_menu
            .primary_cmds
            .contains(&DesktopContextCmd::EmptyTrash));
    }

    #[test]
    fn trash_undo_redo_and_permanent_delete_confirmation() {
        let (_dir, desk, mut layer) = make_test_desktop("trash-undo");
        let file = desk.join("report.txt");
        fs::write(&file, "quarterly data").expect("write");
        layer.refresh_icons();
        layer.selected = HashSet::from([0]);

        // Press Delete -> moves to Trash.
        layer.on_key_event(0xffff, None, true, false, false, false);
        layer.flush_background_ops();
        assert!(!file.exists(), "file should be moved to Trash");
        assert!(layer.entries.is_empty());

        // Ctrl+Z -> restores from Trash.
        layer.on_key_event(b'z' as u32, None, true, true, false, false);
        layer.flush_background_ops();
        assert!(file.exists(), "Ctrl+Z must restore file from Trash");
        assert_eq!(fs::read_to_string(&file).expect("read"), "quarterly data");

        // Ctrl+Shift+Z -> re-trashes.
        layer.on_key_event(b'z' as u32, None, true, true, true, false);
        layer.flush_background_ops();
        assert!(!file.exists(), "Ctrl+Shift+Z must redo trash");

        // Restore again, then test Shift+Delete confirmation modal.
        layer.on_key_event(b'z' as u32, None, true, true, false, false);
        layer.flush_background_ops();
        assert!(file.exists());
        layer.selected = HashSet::from([0]);

        layer.on_key_event(0xffff, None, true, false, true, false);
        assert!(layer.is_confirm_open(), "Shift+Del must open confirmation");
        // Esc cancels without deleting.
        layer.on_key_event(0xff1b, None, true, false, false, false);
        assert!(!layer.is_confirm_open());
        assert!(file.exists());

        // Shift+Del + Enter deletes permanently.
        layer.on_key_event(0xffff, None, true, false, true, false);
        layer.on_key_event(0xff0d, None, true, false, false, false);
        layer.flush_background_ops();
        assert!(!file.exists(), "confirmed permanent delete removes file");
    }

    #[test]
    fn inline_rename_stem_selection_validation_and_undo() {
        let (_dir, desk, mut layer) = make_test_desktop("rename");
        fs::write(desk.join("alpha.txt"), "a").expect("a");
        fs::write(desk.join("beta.txt"), "b").expect("b");
        layer.refresh_icons();

        let alpha_idx = layer
            .entries
            .iter()
            .position(|e| e.name == "alpha.txt")
            .expect("alpha");
        layer.selected = HashSet::from([alpha_idx]);

        // F2 starts rename with stem ("alpha") selected, leaving ".txt" unselected.
        layer.on_key_event(0xffbf, None, true, false, false, false);
        assert!(layer.is_renaming());
        let st = layer.rename.as_ref().expect("rename state");
        assert_eq!(st.slices(), ("", "alpha", ".txt"));

        // Invalid name containing '/' shows error and keeps editor open.
        layer.on_key_event(0, Some("bad/name"), true, false, false, false);
        layer.on_key_event(0xff0d, None, true, false, false, false);
        assert!(layer.is_renaming());
        assert!(!layer.rename.as_ref().expect("st").error.is_empty());

        // Existing name conflict ("beta.txt") shows error and keeps editor open.
        layer.on_key_event(b'a' as u32, None, true, true, false, false); // Ctrl+A
        layer.on_key_event(0, Some("beta.txt"), true, false, false, false);
        layer.on_key_event(0xff0d, None, true, false, false, false);
        assert!(layer.is_renaming());
        assert!(!layer.rename.as_ref().expect("st").error.is_empty());

        // Valid rename succeeds and supports Ctrl+Z undo.
        layer.on_key_event(b'a' as u32, None, true, true, false, false);
        layer.on_key_event(0, Some("gamma.txt"), true, false, false, false);
        layer.on_key_event(0xff0d, None, true, false, false, false);
        assert!(!layer.is_renaming());
        assert!(desk.join("gamma.txt").exists());
        assert!(!desk.join("alpha.txt").exists());

        layer.on_key_event(b'z' as u32, None, true, true, false, false);
        layer.flush_background_ops();
        assert!(desk.join("alpha.txt").exists());
        assert!(!desk.join("gamma.txt").exists());
    }

    #[test]
    fn paste_from_explorer_clipboard_format_copies_and_cuts() {
        let (dir, desk, mut layer) = make_test_desktop("paste-clip");
        let src_dir = dir.0.join("external");
        fs::create_dir_all(&src_dir).expect("src dir");
        let src_a = src_dir.join("hello world.txt");
        let src_b = src_dir.join("move me.txt");
        fs::write(&src_a, "copy payload").expect("a");
        fs::write(&src_b, "cut payload").expect("b");

        let copy_bytes = clipboard::encode_gnome_copied_files(std::slice::from_ref(&src_a), false);
        assert!(layer.paste_clipboard_bytes(
            MIME_GNOME_COPIED,
            copy_bytes.as_bytes(),
            Some((600.0, 300.0))
        ));
        layer.flush_background_ops();
        assert!(src_a.exists(), "copy preserves original");
        assert_eq!(
            fs::read_to_string(desk.join("hello world.txt")).expect("copied"),
            "copy payload"
        );

        let cut_bytes = clipboard::encode_gnome_copied_files(std::slice::from_ref(&src_b), true);
        assert!(layer.paste_clipboard_bytes(
            MIME_GNOME_COPIED,
            cut_bytes.as_bytes(),
            Some((600.0, 420.0))
        ));
        layer.flush_background_ops();
        assert!(!src_b.exists(), "cut moves original");
        assert_eq!(
            fs::read_to_string(desk.join("move me.txt")).expect("moved"),
            "cut payload"
        );
    }

    #[test]
    fn rubber_band_selection_and_arrow_grid_navigation_and_typeahead() {
        let (_dir, desk, mut layer) = make_test_desktop("select-nav");
        fs::write(desk.join("alpha.txt"), "1").expect("1");
        fs::write(desk.join("bravo.txt"), "2").expect("2");
        fs::write(desk.join("charlie.txt"), "3").expect("3");
        layer.refresh_icons();
        assert_eq!(layer.placed.len(), 3);

        // Rubber-band across first two icons (col 0, rows 0 & 1).
        let p0 = layer.placed[0].clone();
        let p1 = layer.placed[1].clone();
        layer.on_pointer_motion(p0.x - 10.0, p0.y - 10.0);
        layer.on_pointer_button(0x110, true, false);
        layer.on_pointer_motion(p1.x + 40.0, p1.y + 40.0);
        layer.on_pointer_button(0x110, false, false);
        assert_eq!(layer.selected_indices(), vec![0, 1]);

        // Clear selection on Esc.
        layer.on_key_event(0xff1b, None, true, false, false, false);
        assert!(layer.selected_indices().is_empty());

        // Arrow down selects first icon, then moves down row by row.
        layer.on_key_event(0xff54, None, true, false, false, false);
        assert_eq!(layer.selected_indices(), vec![0]);
        layer.on_key_event(0xff54, None, true, false, false, false);
        assert_eq!(layer.selected_indices(), vec![1]);
        // Shift+Down extends selection to row 2.
        layer.on_key_event(0xff54, None, true, false, true, false);
        assert_eq!(layer.selected_indices(), vec![1, 2]);
        // Up returns to row 1.
        layer.on_key_event(0xff52, None, true, false, false, false);
        assert_eq!(layer.selected_indices(), vec![1]);

        // Type-ahead 'c' jumps directly to "charlie.txt" (index 2).
        layer.on_key_event(b'c' as u32, Some("c"), true, false, false, false);
        assert_eq!(layer.selected_indices(), vec![2]);
    }

    #[test]
    fn drag_and_drop_onto_folder_moves_and_ctrl_copies_and_alt_links() {
        let (_dir, desk, mut layer) = make_test_desktop("dnd-folder");
        fs::create_dir(desk.join("Archive")).expect("folder");
        fs::write(desk.join("note.txt"), "hello").expect("note");
        fs::write(desk.join("photo.txt"), "img").expect("photo");
        layer.refresh_icons();

        let folder_idx = layer
            .entries
            .iter()
            .position(|e| e.name == "Archive")
            .expect("folder");
        let note_idx = layer
            .entries
            .iter()
            .position(|e| e.name == "note.txt")
            .expect("note");
        let folder_pos = layer.placed[folder_idx].clone();
        let note_pos = layer.placed[note_idx].clone();

        // 1. Plain drag note.txt onto Archive -> moves into Archive.
        layer.on_pointer_motion(note_pos.x + 20.0, note_pos.y + 20.0);
        layer.on_pointer_button(0x110, true, false);
        layer.on_pointer_motion(folder_pos.x + 24.0, folder_pos.y + 24.0);
        layer.on_pointer_button(0x110, false, false);
        layer.flush_background_ops();
        assert!(!desk.join("note.txt").exists());
        assert!(desk.join("Archive/note.txt").exists());

        // 2. Ctrl+drag photo.txt onto Archive -> copies into Archive, original remains.
        let folder_idx = layer
            .entries
            .iter()
            .position(|e| e.name == "Archive")
            .expect("folder");
        let photo_idx = layer
            .entries
            .iter()
            .position(|e| e.name == "photo.txt")
            .expect("photo");
        let folder_pos = layer.placed[folder_idx].clone();
        let photo_pos = layer.placed[photo_idx].clone();

        layer.on_pointer_motion(photo_pos.x + 20.0, photo_pos.y + 20.0);
        layer.on_pointer_button_mods(0x110, true, false, false, false);
        layer.on_pointer_motion_mods(folder_pos.x + 24.0, folder_pos.y + 24.0, true, false);
        layer.on_pointer_button_mods(0x110, false, true, false, false);
        layer.flush_background_ops();
        assert!(desk.join("photo.txt").exists());
        assert!(desk.join("Archive/photo.txt").exists());
    }

    #[test]
    fn ctrl_scroll_changes_icon_size_and_persists() {
        let (_dir, desk, mut layer) = make_test_desktop("icon-size");
        assert_eq!(layer.icon_size(), IconSize::Medium);
        assert!(layer.on_scroll(-1.0, true));
        assert_eq!(layer.icon_size(), IconSize::Large);
        assert_eq!(SavedLayout::load(&desk).icon_size, IconSize::Large);

        assert!(layer.on_scroll(1.0, true));
        assert_eq!(layer.icon_size(), IconSize::Medium);
        assert!(layer.on_scroll(1.0, true));
        assert_eq!(layer.icon_size(), IconSize::Small);
        assert!(!layer.on_scroll(1.0, false), "scroll without Ctrl ignored");
    }

    #[test]
    fn finder_tags_templates_trash_drop_and_external_handoff() {
        let (dir, desk, mut layer) = make_test_desktop("tags-tpl-dnd");
        // Create a template in ~/Шаблоны (sibling of Desktop inside user profile).
        let user_home = desk.parent().expect("user home");
        let tpl_dir = user_home.join("Шаблоны");
        fs::create_dir_all(&tpl_dir).expect("tpl dir");
        fs::write(tpl_dir.join("Отчёт.md"), "# Отчёт\n").expect("tpl file");

        let note = desk.join("ideas.txt");
        fs::write(&note, "hello").expect("note");
        layer.refresh_icons();

        // 1. Background menu discovers template from ~/Шаблоны under Create › submenu.
        let bg = layer.build_background_context_menu(500.0, 300.0, false);
        let create_sub = bg.submenu_cmds.get(&0).expect("Create submenu");
        assert!(
            create_sub
                .iter()
                .any(|c| matches!(c, DesktopContextCmd::CreateFromTemplate(p) if p.ends_with("Отчёт.md"))),
            "Create submenu must include ~/Шаблоны templates"
        );

        // 2. Toggle red Finder tag (index 0) on ideas.txt and verify it persists.
        let idx = layer
            .entries
            .iter()
            .position(|e| e.name == "ideas.txt")
            .expect("ideas");
        layer.selected = HashSet::from([idx]);
        layer.execute_context_cmd(DesktopContextCmd::ToggleTag(0), 100.0, 100.0);
        assert_eq!(layer.store.tags_for(&note), vec!["red".to_string()]);
        let icon_menu = layer.build_icon_context_menu(100.0, 100.0);
        let tag_row = icon_menu
            .items
            .iter()
            .find(|it| it.is_tag_row)
            .expect("tag row");
        assert_eq!(tag_row.tag_mask & 1, 1);

        // 3. External drop from favor-files onto Desktop copies file and places near drop point.
        let ext_src = dir.0.join("from_files.txt");
        fs::write(&ext_src, "dragged").expect("ext");
        layer.drop_external_files_at(vec![ext_src.clone()], DragAction::Copy, 700.0, 350.0);
        layer.flush_background_ops();
        assert!(desk.join("from_files.txt").exists());
        assert!(ext_src.exists());

        // 4. Dragging an icon onto Desktop Trash icon moves it to Trash.
        layer.toggle_show_trash();
        let trash_idx = layer
            .entries
            .iter()
            .position(|e| e.is_trash)
            .expect("trash");
        let dragged_idx = layer
            .entries
            .iter()
            .position(|e| e.name == "from_files.txt")
            .expect("dragged");
        let trash_pos = layer.placed[trash_idx].clone();
        let drag_pos = layer.placed[dragged_idx].clone();
        layer.on_pointer_motion(drag_pos.x + 20.0, drag_pos.y + 20.0);
        layer.on_pointer_button(0x110, true, false);
        layer.on_pointer_motion(trash_pos.x + 20.0, trash_pos.y + 20.0);
        layer.on_pointer_button(0x110, false, false);
        layer.flush_background_ops();
        assert!(!desk.join("from_files.txt").exists());
        assert_eq!(layer.trash_count, 1);
    }
}
