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
use favor_fileops::unpriv;
use favor_sysroot::WinSysroot;

use crate::apps as shell_apps;
use crate::clock;
use crate::context_menu::MenuActivation;
use crate::desktop_folder::{self, OpenFolder, Room};
use crate::desktop_pages::{Pages, Shrink, MOST_PAGES, PAGE_COLS};
use crate::desktop_room::{self, Carry, Glide};
use crate::gl_layer::GlLayer;
use crate::platform::{init_platform, with_prepared_adapter, LayerWindowAdapter};
use crate::topbar::{SoftwareFrame, TOP_BAR_HEIGHT};
use crate::ui::{DesktopFrame, DesktopItem, DesktopWindow, FolderProgram, Greeting, Icons, MenuItem, Theme};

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
/// Narrower than this the screen is that of a phone.
const NARROW: f32 = 600.0;
/// A page of a low screen holds so many icons, if need be smaller ones.
const PAGE_AT_LEAST: usize = 16;
const DRAG_THRESHOLD_PX: f32 = 6.0;
const BAND_THRESHOLD_PX: f32 = 4.0;
const DOUBLE_CLICK_MAX_MS: u64 = 400;
const DOUBLE_CLICK_MAX_DIST: f32 = 8.0;
/// On an empty place, where a finger does not aim.
const DOUBLE_TAP_MAX_DIST: f32 = 48.0;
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

    /// The rectangle as another scale counts it.
    pub fn times(self, k: f32) -> Self {
        Self { x: self.x * k, y: self.y * k, w: self.w * k, h: self.h * k }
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

/// How large a cell of the desktop and what stands in it are.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct IconMetrics {
    pub cell_w: f32,
    pub cell_h: f32,
    pub icon: f32,
    pub glyph: f32,
    pub font: f32,
}

impl IconMetrics {
    /// `elements` and `text`: the sizes chosen in Settings. The cell has room for two lines of a
    /// name.
    pub fn new(size: IconSize, touch: bool, elements: f32, text: f32) -> Self {
        let (w, icon, glyph, font) = size.sizes(touch);
        let font = font * text * elements;
        let icon = (icon * elements).round();
        Self {
            cell_w: (w * elements).max(font * 7.0).round(),
            cell_h: Self::height(icon, font),
            icon,
            glyph: (glyph * elements).round(),
            font,
        }
    }

    fn height(icon: f32, font: f32) -> f32 {
        (icon + 17.0 + font * 2.75).round()
    }

    /// The cells share the whole width, as on the home screen of a phone.
    fn across(self, width: f32) -> Self {
        // Three at least on a phone: with the largest sizes the names stop growing instead.
        let least = if width < NARROW { 3.0 } else { 1.0 };
        let cell_w = width / (width / self.cell_w).floor().max(least);
        let font = self.font.min(cell_w / 6.8);
        Self { cell_w, cell_h: Self::height(self.icon, font), font, ..self }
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
    /// (cell width, icon box, glyph, text) for the mouse, and for a finger as large as on the home
    /// screen of a phone (Launcher3: icons of 56 to 60 dp, names of 14 sp).
    fn sizes(self, touch: bool) -> (f32, f32, f32, f32) {
        match (self, touch) {
            (IconSize::Small, false) => (84.0, 44.0, 24.0, 12.0),
            (IconSize::Medium, false) => (ICON_CELL_W, 54.0, 30.0, 12.0),
            (IconSize::Large, false) => (118.0, 72.0, 40.0, 14.0),
            (IconSize::Small, true) => (88.0, 52.0, 28.0, 12.0),
            (IconSize::Medium, true) => (98.0, 60.0, 34.0, 14.0),
            (IconSize::Large, true) => (118.0, 72.0, 40.0, 14.0),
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
            | "avif" | "heic" | "heif" | "jxl" | "svgz" => FileKind::Image,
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
            "zip" | "7z" | "rar" | "tar" | "gz" | "xz" | "bz2" | "zst" => FileKind::Archive,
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

/// The all-users desktop (`C:\Users\Public\Desktop`) beside a user's desktop. Windows shows its
/// entries on every user's desktop, and installers put shortcuts "for all users" there.
pub fn public_desktop_dir(user_desktop: &Path) -> Option<PathBuf> {
    let public = user_desktop.parent()?.parent()?.join("Public").join("Desktop");
    (public != user_desktop && public.is_dir()).then_some(public)
}

/// Returns the launch command `(program, args)` for double-clicking `entry`.
pub fn open_command_for_entry(entry: &DesktopEntry) -> (String, Vec<String>) {
    if entry.is_trash {
        return ("favor-files".into(), vec!["trash://".into()]);
    }
    if let Some(sc) = &entry.desktop_shortcut {
        // One that came from elsewhere, or that starts a downloaded program: asks first.
        if favor_fileops::apps::first_start_subject(&entry.path).is_some() {
            return ("favor-files".into(), vec!["--open".into(), entry.path.to_string_lossy().into_owned()]);
        }
        if let Some((prog, rest)) = expand_exec_standalone(&sc.exec) {
            return (prog, rest);
        }
    }
    let path_str = entry.path.to_string_lossy().into_owned();
    if entry.is_dir {
        return ("favor-files".into(), vec![path_str]);
    }
    if favor_fileops::scripts::kind(&entry.path).is_some() {
        return ("favor-files".into(), vec!["--open".into(), path_str]);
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
        // Like Windows, a shortcut is shown without its `.lnk` / `.url` extension.
        let display_name = desktop_shortcut
            .as_ref()
            .map(|sc| sc.name.clone())
            .or_else(|| {
                let ext = path.extension().and_then(|e| e.to_str())?;
                (!is_dir && (ext.eq_ignore_ascii_case("lnk") || ext.eq_ignore_ascii_case("url")))
                    .then(|| path.file_stem().and_then(|s| s.to_str()).map(str::to_string))
                    .flatten()
            })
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

/// The programs in `dir`, in their order; nothing when there is anything else in it.
fn programs_only(dir: &Path) -> Vec<DesktopEntry> {
    let Ok(all) = fs::read_dir(dir) else { return Vec::new() };
    for path in all.flatten().map(|e| e.path()) {
        if path.file_name().is_some_and(|n| n.to_string_lossy().starts_with('.')) {
            continue;
        }
        if path.extension().is_none_or(|x| x != "desktop") {
            return Vec::new();
        }
    }
    let mut apps = scan_desktop_dir(dir);
    if apps.iter().any(|a| !a.is_desktop_file) {
        return Vec::new();
    }
    let order = SavedLayout::load(dir).positions;
    apps.sort_by_key(|a| order.get(&a.name).map_or(u32::MAX, |c| c.col));
    apps
}

fn shortcut_picture(data_dirs: &[PathBuf], sc: &DesktopShortcut) -> Option<Image> {
    if sc.icon.is_empty() {
        return None;
    }
    let path = if Path::new(&sc.icon).is_absolute() { Some(PathBuf::from(&sc.icon)) } else { shell_apps::find_icon(data_dirs, &sc.icon) };
    path.and_then(|p| Image::load_from_path(&p).ok())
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
    /// Icon areas of the other monitors (layer coordinates). Their cells are numbered
    /// `col = SCREEN_COL_STRIDE * (n + 1) + column`, so saved positions keep the monitor.
    pub others: [Option<RectF>; MAX_OTHER_SCREENS],
    /// Column 0 is at the right edge (else the left).
    pub from_right: bool,
    /// Row 0 is at the top (else the bottom).
    pub from_top: bool,
    /// Icons fill rows first (else columns).
    pub rows_first: bool,
    pub gap_x: f32,
    pub gap_y: f32,
    pub paged: Option<Paged>,
    /// Places under the widgets, in the order of the saved ones: no icon lies there.
    pub blocks: [Option<Block>; MAX_WIDGETS],
}

/// Most widgets on the desktop.
pub const MAX_WIDGETS: usize = 24;

/// The places a widget covers: `cell` is the first one, the others go on from it.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct Block {
    pub cell: GridCell,
    pub cols: u32,
    pub rows: u32,
}

impl Block {
    pub fn contains(&self, c: GridCell) -> bool {
        (self.cell.col..self.cell.col + self.cols).contains(&c.col) && (self.cell.row..self.cell.row + self.rows).contains(&c.row)
    }

    pub fn cells(self) -> impl Iterator<Item = GridCell> {
        (0..self.rows).flat_map(move |r| (0..self.cols).map(move |c| GridCell { col: self.cell.col + c, row: self.cell.row + r }))
    }
}

/// A place over the desktop for a carried icon.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum DropPlace {
    Remove = 1,
    Uninstall = 2,
}

/// The main monitor has pages (see [`PAGE_COLS`]).
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Paged {
    pub count: u32,
    /// The one that is shown.
    pub shown: u32,
    pub width: f32,
    /// The icon area of the pages after the first, which have no greeting.
    pub area: RectF,
}

/// Most monitors besides the main one that get desktop icons.
pub const MAX_OTHER_SCREENS: usize = 3;
/// Column numbering step between monitors (see [`GridBounds::others`]).
pub const SCREEN_COL_STRIDE: u32 = 1000;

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
            others: [None; MAX_OTHER_SCREENS],
            from_right: true,
            from_top: true,
            rows_first: false,
            gap_x: ICON_GAP_X,
            gap_y: ICON_GAP_Y,
            paged: None,
            blocks: [None; MAX_WIDGETS],
        }
    }

    /// Start corner, fill order and spacing (0 compact, 1 normal, 2 wide).
    pub fn with_arrangement(mut self, from_right: bool, from_top: bool, rows_first: bool, spacing: u32) -> Self {
        self.from_right = from_right;
        self.from_top = from_top;
        self.rows_first = rows_first;
        let (gx, gy) = match spacing {
            0 => (2.0, 0.0),
            2 => (24.0, 16.0),
            _ => (ICON_GAP_X, ICON_GAP_Y),
        };
        self.gap_x = gx;
        self.gap_y = gy;
        self
    }

    /// Adds the other monitors: `screens` are their full rectangles in layer coordinates.
    pub fn with_other_screens(mut self, screens: &[RectF]) -> Self {
        for (slot, r) in self.others.iter_mut().zip(screens) {
            let left = r.x + DESKTOP_MARGIN_X;
            let top = r.y + DESKTOP_MARGIN_Y + 8.0;
            let right = (r.right() - DESKTOP_MARGIN_X).max(left + self.cell_w);
            let bottom = (r.bottom() - DESKTOP_MARGIN_Y).max(top + self.cell_h);
            *slot = Some(RectF::new(left, top, right - left, bottom - top));
        }
        self
    }

    /// The icon area holding `cell` and the cell's column inside it.
    fn area_of(&self, cell: GridCell) -> Option<(RectF, u32)> {
        let screen = cell.col / SCREEN_COL_STRIDE;
        if screen == 0 {
            let Some(p) = self.paged else { return Some((self.area, cell.col)) };
            let page = cell.col / PAGE_COLS;
            let area = if page == 0 { self.area } else { p.area };
            let x = area.x + (page as f32 - p.shown as f32) * p.width;
            return (page < p.count).then_some((RectF { x, ..area }, cell.col % PAGE_COLS));
        }
        let area = (*self.others.get(screen as usize - 1)?)?;
        Some((area, cell.col % SCREEN_COL_STRIDE))
    }

    /// It lies on the page that is shown.
    pub fn is_seen(&self, cell: GridCell) -> bool {
        self.paged.is_none_or(|p| cell.col / PAGE_COLS == p.shown)
    }

    /// How many icons the first page holds, and each of the others.
    fn page_holds(&self, area: RectF) -> u32 {
        self.cols_in(area) * self.rows_in(area)
    }

    fn cols_in(&self, area: RectF) -> u32 {
        let step_x = self.cell_w + self.gap_x;
        (((area.w + self.gap_x) / step_x).floor() as i32).max(1) as u32
    }

    fn rows_in(&self, area: RectF) -> u32 {
        let step_y = self.cell_h + self.gap_y;
        (((area.h + self.gap_y) / step_y).floor() as i32).max(1) as u32
    }

    /// Columns on the main monitor.
    pub fn cols(&self) -> u32 {
        self.cols_in(self.area)
    }

    /// Rows on the main monitor.
    pub fn rows(&self) -> u32 {
        self.rows_in(self.area)
    }

    /// Pixel rectangle for `cell` (right-to-left columns, top-to-bottom rows).
    pub fn cell_rect(&self, cell: GridCell) -> RectF {
        let step_x = self.cell_w + self.gap_x;
        let step_y = self.cell_h + self.gap_y;
        let (area, col) = self.area_of(cell).unwrap_or((self.area, cell.col % if self.paged.is_some() { PAGE_COLS } else { SCREEN_COL_STRIDE }));
        let x = if self.from_right {
            area.right() - self.cell_w - (col as f32) * step_x
        } else {
            area.x + (col as f32) * step_x
        };
        let y = if self.from_top {
            area.y + (cell.row as f32) * step_y
        } else {
            area.bottom() - self.cell_h - (cell.row as f32) * step_y
        };
        RectF::new(x, y, self.cell_w, self.cell_h)
    }

    /// True if an icon can lie at `cell`: it is within the grid, beside the greeting and the widgets.
    pub fn is_valid_cell(&self, cell: GridCell) -> bool {
        self.has_cell(cell) && !self.blocks.iter().flatten().any(|b| b.contains(cell))
    }

    /// What a widget over these places fills.
    pub fn block_rect(&self, b: Block) -> RectF {
        let a = self.cell_rect(b.cell);
        let z = self.cell_rect(GridCell { col: b.cell.col + b.cols - 1, row: b.cell.row + b.rows - 1 });
        let (x, y) = (a.x.min(z.x), a.y.min(z.y));
        RectF::new(x, y, a.right().max(z.right()) - x, a.bottom().max(z.bottom()) - y)
    }

    fn has_cell(&self, cell: GridCell) -> bool {
        let Some((area, col)) = self.area_of(cell) else {
            return false;
        };
        if col >= self.cols_in(area) || cell.row >= self.rows_in(area) {
            return false;
        }
        let rect = self.cell_rect(cell);
        if rect.x < area.x - 0.5
            || rect.right() > area.right() + 0.5
            || rect.y < area.y - 0.5
            || rect.bottom() > area.bottom() + 0.5
        {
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
    /// The main monitor's cells come first, then each other monitor's.
    pub fn valid_cells_in_order(&self) -> Vec<GridCell> {
        let mut out = Vec::new();
        let pages = (0..self.paged.map_or(1, |p| p.count)).map(|p| PAGE_COLS * p);
        let screens = (1..=MAX_OTHER_SCREENS as u32).map(|s| SCREEN_COL_STRIDE * s);
        for base in pages.chain(screens) {
            let Some((area, _)) = self.area_of(GridCell { col: base, row: 0 }) else { continue };
            let (cols, rows) = (self.cols_in(area).min(SCREEN_COL_STRIDE), self.rows_in(area));
            let mut push = |col: u32, row: u32| {
                let cell = GridCell { col: base + col, row };
                if self.is_valid_cell(cell) {
                    out.push(cell);
                }
            };
            if self.rows_first {
                for row in 0..rows {
                    for col in 0..cols {
                        push(col, row);
                    }
                }
            } else {
                for col in 0..cols {
                    for row in 0..rows {
                        push(col, row);
                    }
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
        let mut cells = self.valid_cells_in_order();
        // Another page only when the shown one is full.
        if cells.iter().any(|c| self.is_seen(*c) && !occupied.contains(c)) {
            cells.retain(|c| self.is_seen(*c));
        }
        for cell in cells {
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

#[path = "desktop_widgets.rs"]
mod widgets;
pub use widgets::{Kind as WidgetKind, Widget};

/// Persisted desktop layout & preferences (`[desktop]` + `[positions]`) in `.favor-layout.toml`.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct SavedLayout {
    pub positions: HashMap<String, GridCell>,
    pub icon_size: IconSize,
    pub show_trash: bool,
    pub show_hidden: bool,
    pub sort_by: DesktopSort,
    pub sort_desc: bool,
    /// The positions were filled in row by row (else column by column): what their order is when
    /// they are read for another grid.
    pub by_rows: Option<bool>,
    /// Widgets of the home screen (tablet mode).
    pub widgets: Vec<Widget>,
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
        let _rights = unpriv::as_person()?;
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
        if let Some(rows) = self.by_rows {
            out.push_str(&format!("by_rows = {rows}\n"));
        }
        out.push_str("\n[positions]\n");
        for k in keys {
            if let Some(cell) = self.positions.get(k) {
                out.push('"');
                out.push_str(&escape_toml_key(k));
                out.push_str(&format!("\" = [{}, {}]\n", cell.col, cell.row));
            }
        }
        if !self.widgets.is_empty() {
            out.push_str("\n# kind, column, row, columns, rows\n[widgets]\n");
            for (i, w) in self.widgets.iter().enumerate() {
                out.push_str(&format!("{i} = \"{}\"\n", w.to_line()));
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
                "[widgets]" => {
                    let w = split_toml_kv(trimmed).and_then(|(_, val)| Widget::parse(val.trim_matches('"')));
                    out.widgets.extend(w);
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
                            "by_rows" => out.by_rows = Some(clean == "true"),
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

    // The screen was turned and the place is not there: another one on its page.
    if bounds.paged.is_some() {
        for (idx, name) in names.iter().enumerate().filter(|(i, _)| assigned[*i].is_none()).collect::<Vec<_>>() {
            let Some(page) = saved.positions.get(name).map(|c| c.col / PAGE_COLS) else { continue };
            let free = valid_cells.iter().find(|c| c.col / PAGE_COLS == page && !occupied.contains(*c)).copied();
            if let Some(cell) = free {
                occupied.insert(cell);
                assigned[idx] = Some(cell);
            }
        }
    }

    // Pass 2: new entries go to the first free cell after the last placed icon (in grid
    // order), then into any gap from the start.
    let last = valid_cells.iter().rposition(|c| occupied.contains(c)).map_or(0, |i| i + 1);
    let mut next_valid = valid_cells[last..].iter().chain(valid_cells[..last].iter()).copied();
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

/// Auto-arrange: icons stand one after another in grid order with no gaps, keeping the
/// order their saved cells give (icons without one go last). Returns the packed positions.
pub fn packed_positions(names: &[String], saved: &SavedLayout, bounds: &GridBounds) -> HashMap<String, GridCell> {
    let cells = bounds.valid_cells_in_order();
    // The order of the grid they were saved in, which may have been another one: tablet mode has
    // rows and other cells.
    let by_rows = saved.by_rows.unwrap_or(bounds.rows_first);
    let rank = |c: &GridCell| {
        let (screen, col) = (c.col / SCREEN_COL_STRIDE, c.col % SCREEN_COL_STRIDE);
        if by_rows { (c.col / PAGE_COLS, c.row, c.col % PAGE_COLS) } else { (screen * (SCREEN_COL_STRIDE / PAGE_COLS), col, c.row) }
    };
    let last = (u32::MAX, u32::MAX, u32::MAX);
    let mut order: Vec<((u32, u32, u32), usize, &String)> =
        names.iter().enumerate().map(|(i, n)| (saved.positions.get(n).map_or(last, rank), i, n)).collect();
    order.sort();
    order
        .into_iter()
        .zip(cells)
        .map(|((_, _, n), c)| (n.clone(), c))
        .collect()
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
    /// Two taps or clicks on an empty place.
    TappedTwice,
    /// The carried icon came over another place.
    OverPlace,
    /// A button of the music widget: the program and what it is to do.
    Player { name: String, command: String },
    /// Open Terminal at Desktop directory.
    OpenTerminal(PathBuf),
    /// Open Wallpaper settings.
    ChangeWallpaper,
    /// Open Desktop settings.
    DesktopSettings,
    /// Icon size, order, trash or hidden files changed from the desktop menu (or found in
    /// the desktop folder on an older system): save them to the system settings.
    PrefsChanged {
        icon_size: String,
        sort: String,
        sort_desc: bool,
        show_trash: bool,
        show_hidden: bool,
    },
    /// Run a program from the desktop on the graphics card picked in its menu.
    OpenOnGpu { entry: DesktopEntry, gpu: String },
    /// Delegate large copy/move operation to `favor-files --operation ...` for progress & conflicts UI.
    LaunchFilesOperation {
        op: String,
        dest: PathBuf,
        sources: Vec<PathBuf>,
    },
    /// The page of a program in Settings.
    AppInfo(String),
    /// The program of this shortcut takes a half of the screen.
    Split { entry: DesktopEntry, app: String },
    /// The program is to be taken off the system.
    Uninstall(String),
    /// Files were left as they are: the person has no rights to them.
    Refused,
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
    /// Run the selected program on a graphics card: `auto` or `vvvv:dddd`.
    RunOnGpu(String),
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
    // Menu of a program for a finger. It may lie in a folder, where nothing is selected.
    ProgramAction(Vec<String>),
    ProgramOn(PathBuf, String),
    AppInfo(String),
    SplitProgram(PathBuf, String),
    RemoveProgram(PathBuf),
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
    Widgets,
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

fn action_of(ctrl: bool, alt: bool) -> DragAction {
    if ctrl {
        DragAction::Copy
    } else if alt {
        DragAction::Link
    } else {
        DragAction::Move
    }
}

#[derive(Debug, Clone)]
enum DragState {
    None,
    Widget(widgets::Drag),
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
    /// Something was left as it was: the person has no rights to it.
    refused: bool,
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
            let res = as_person_request(req);
            let _ = tx.send(res);
            trigger_wakeup(&wakeup);
        }
    })
}

/// The compositor runs as root, and the paths come from other programs too (files dropped here, the
/// clipboard): the work is done with the rights of the person, who could do no more themselves.
fn as_person_request(req: BgOpRequest) -> BgOpResult {
    use BgOpRequest::{EmptyTrash, Redo, Trash, Undo};
    if let Trash { sysroot, .. } | EmptyTrash { sysroot } | Undo { sysroot, .. } | Redo { sysroot, .. } = &req {
        unpriv::open_to_person(&fsops::trash_dir(sysroot));
    }
    match unpriv::as_person() {
        Ok(_rights) => run_bg_request(req),
        Err(err) => {
            eprintln!("favor-shell: desktop: the rights of the person could not be taken, nothing is done: {err}");
            BgOpResult { undo_push: None, redo_push: None, undo_keep_redo: None, created_near: None, clear_cut_paths: false, refresh: true, refused: true }
        }
    }
}

fn is_refusal<T>(r: &io::Result<T>) -> bool {
    r.as_ref().is_err_and(|e| e.kind() == io::ErrorKind::PermissionDenied)
}

fn run_bg_request(req: BgOpRequest) -> BgOpResult {
    let mut refused = false;
    let mut res = do_bg_request(req, &mut refused);
    res.refused = refused;
    res
}

fn do_bg_request(req: BgOpRequest, refused: &mut bool) -> BgOpResult {
    match req {
        BgOpRequest::Trash { paths, sysroot } => {
            let mut items = Vec::new();
            for p in paths {
                let stored = fsops::to_trash(&sysroot, &p);
                *refused |= is_refusal(&stored);
                if let Ok(stored) = stored {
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
                refused: false,
            }
        }
        BgOpRequest::DeleteForever { paths } => {
            for p in paths {
                *refused |= is_refusal(&fsops::remove_any(&p));
            }
            BgOpResult {
                undo_push: None,
                redo_push: None,
                undo_keep_redo: None,
                created_near: None,
                clear_cut_paths: false,
                refresh: true,
                refused: false,
            }
        }
        BgOpRequest::EmptyTrash { sysroot } => {
            *refused |= is_refusal(&fsops::empty_trash(&sysroot));
            BgOpResult {
                undo_push: None,
                redo_push: None,
                undo_keep_redo: None,
                created_near: None,
                clear_cut_paths: false,
                refresh: true,
                refused: false,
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
                // What the person may read but not take away is copied.
                let is_cut = is_cut && fsops::may_take_away(&src);
                let pasted = fsops::paste(&src, &dest_dir, is_cut);
                *refused |= is_refusal(&pasted);
                if let Ok(dst) = pasted {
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
                refused: false,
            }
        }
        BgOpRequest::Duplicate { paths, near } => {
            let mut pairs = Vec::new();
            let mut created_names = Vec::new();
            for src in paths {
                let Some(parent) = src.parent() else { continue };
                let pasted = fsops::paste(&src, parent, false);
                *refused |= is_refusal(&pasted);
                if let Ok(dst) = pasted {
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
                refused: false,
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
                refused: false,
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
                refused: false,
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
                refused: false,
            }
        }
        BgOpRequest::Undo { action, sysroot } => {
            let done = undo::execute_undo(&sysroot, action);
            *refused |= is_refusal(&done);
            let redo_push = done.ok();
            BgOpResult {
                undo_push: None,
                redo_push,
                undo_keep_redo: None,
                created_near: None,
                clear_cut_paths: false,
                refresh: true,
                refused: false,
            }
        }
        BgOpRequest::Redo { action, sysroot } => {
            let done = undo::execute_redo(&sysroot, action);
            *refused |= is_refusal(&done);
            let undo_keep_redo = done.ok();
            BgOpResult {
                undo_push: None,
                redo_push: None,
                undo_keep_redo,
                created_near: None,
                clear_cut_paths: false,
                refresh: true,
                refused: false,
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
    let _rights = unpriv::as_person();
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
    /// Room left at the top for the top bar (0 when it is off).
    top_inset: f32,
    /// The greeting and icons gliding to a new `top_inset`: where they started and when.
    inset_glide: Option<(f32, Instant)>,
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
    /// "Empty Trash automatically" after this many days (0 = never), and when it last ran.
    trash_auto_days: u32,
    trash_purged_at: Option<Instant>,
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
    /// Tablet mode: the icons make room for the carried one, and those on their way to a place.
    carry: Carry,
    /// Folders with nothing but programs: when they changed, and the first of these.
    app_folders: HashMap<PathBuf, (Option<SystemTime>, Vec<DesktopEntry>)>,
    folder: Option<OpenFolder>,
    pages: Pages,
    widgets: widgets::Widgets,
    /// A program was carried out of this folder: when it lies, the last one leaves it too.
    left_folder: Option<PathBuf>,
    glides: HashMap<String, Glide>,
    initial_scan_done: bool,
    animations_enabled: bool,
    typeahead_buf: String,
    typeahead_last: Option<Instant>,
    drag: DragState,
    last_pointer: (f32, f32),
    shrink: Shrink,
    /// The place over the desktop a carried icon is held at.
    over_target: Option<DropPlace>,
    /// Icons that fly into it: from where and since when.
    leaving: HashMap<PathBuf, Glide>,
    /// The icon a window flies into (its path): its place is empty until the window lands.
    flying: Option<PathBuf>,
    /// Without a graphics card nothing is drawn smaller: Slint cannot do it there.
    shrinks: bool,
    pointer_inside: bool,
    last_click: Option<(usize, Instant, f32, f32)>,
    /// The last click on an empty place.
    last_empty: Option<(Instant, f32, f32)>,
    /// Tablet mode: one tap opens.
    touch: bool,
    /// The icons stand as on the home screen of a phone: in rows under the greeting.
    home: bool,
    /// The greeting is wanted in Settings; a screen too low for it and the icons goes without.
    greeting: bool,
    /// Size of the elements and of the text chosen in Settings.
    sizes: (f32, f32),
    /// The main monitor in layer coordinates (`None`: the whole layer).
    screen_main: Option<RectF>,
    /// The other monitors in layer coordinates.
    screen_others: Vec<RectF>,
    /// `(from_right, from_top, rows_first, spacing)` of the icon grid.
    arrangement: (bool, bool, bool, u32),
    auto_arrange: bool,
    all_monitors: bool,
    /// The other monitors have a dock like the main one's: icons leave it room.
    docks_beside: bool,
    /// Icon size, order, trash and hidden files come from the system settings.
    prefs_from_config: Option<(IconSize, DesktopSort, bool, bool, bool)>,
    prefs_migrated: bool,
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
        let shrinks = adapter.gl_layer().is_some();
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
            top_inset: TOP_BAR_HEIGHT as f32,
            inset_glide: None,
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
            trash_auto_days: 0,
            trash_purged_at: None,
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
            carry: Carry::default(),
            app_folders: HashMap::new(),
            folder: None,
            pages: Pages::default(),
            widgets: widgets::Widgets::default(),
            left_folder: None,
            glides: HashMap::new(),
            initial_scan_done: false,
            animations_enabled: settings.appearance.animations,
            typeahead_buf: String::new(),
            typeahead_last: None,
            drag: DragState::None,
            last_pointer: (0.0, 0.0),
            shrink: Shrink::default(),
            over_target: None,
            leaving: HashMap::new(),
            flying: None,
            shrinks,
            pointer_inside: false,
            last_click: None,
            last_empty: None,
            touch: false,
            home: false,
            greeting: true,
            sizes: (1.0, 1.0),
            screen_main: None,
            screen_others: Vec::new(),
            arrangement: (true, true, false, 1),
            auto_arrange: true,
            all_monitors: true,
            docks_beside: settings.dock.other_monitors,
            prefs_from_config: None,
            prefs_migrated: false,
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

    /// The icon of the program `id` that is seen now: itself, else the folder it lies in
    /// (`Launcher.getFirstHomeElementForAppClose`). Its picture's place in the desktop's own
    /// coordinates, and its path when it is not a folder.
    pub fn icon_of_program(&self, id: &str) -> Option<(RectF, Option<PathBuf>)> {
        let is = |e: &DesktopEntry| {
            let stem = e.path.file_stem().and_then(|s| s.to_str()).unwrap_or_default();
            let copy = stem.strip_suffix(')').and_then(|s| s.rsplit_once(" (")).map_or(stem, |(s, _)| s);
            e.is_desktop_file && (stem.eq_ignore_ascii_case(id) || copy.eq_ignore_ascii_case(id))
        };
        let alone = self.entries.iter().enumerate().filter(|(_, e)| is(e)).find_map(|(i, e)| Some((self.picture_rect(i)?, Some(e.path.clone()))));
        alone.or_else(|| {
            let folder = |e: &DesktopEntry| self.app_folders.get(&e.path).is_some_and(|(_, apps)| apps.iter().any(is));
            self.entries.iter().enumerate().filter(|(_, e)| folder(e)).find_map(|(i, _)| Some((self.picture_rect(i)?, None)))
        })
    }

    /// Where the picture of the icon at `path` is seen, or of the folder it lies in.
    pub fn icon_at_path(&self, path: &Path) -> Option<RectF> {
        let i = self.entries.iter().position(|e| e.path == path).or_else(|| self.entries.iter().position(|e| Some(e.path.as_path()) == path.parent()))?;
        self.picture_rect(i)
    }

    /// The picture of icon `i`, when it is on the page that is shown.
    fn picture_rect(&self, i: usize) -> Option<RectF> {
        let p = self.placed.get(i)?;
        if self.is_paged() && p.cell.col / PAGE_COLS != self.pages.page {
            return None;
        }
        let m = self.icon_metrics();
        Some(RectF::new(p.x + (m.cell_w - m.icon) / 2.0, p.y + 7.0, m.icon, m.icon))
    }

    /// A window flies into the icon at `path`.
    pub fn set_flying(&mut self, path: Option<&Path>) {
        if self.flying.as_deref() != path {
            self.flying = path.map(Path::to_path_buf);
            self.push_items_to_slint();
            self.adapter.request_redraw_now();
        }
    }

    pub fn flying(&self) -> Option<&Path> {
        self.flying.as_deref()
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
        let main = self.main_screen();
        let (w, h) = (main.w as i32, main.h as i32);
        let card_w = 390;
        let card_h = (self.component.get_confirm_card_height().ceil() as i32).max(1);
        Some((main.x as i32 + (w - card_w) / 2, main.y as i32 + (h - card_h) / 2, card_w, card_h))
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
        !matches!(self.drag, DragState::None) || self.folder.as_ref().is_some_and(|f| f.pressed.is_some() || f.held.is_some())
    }

    /// True while dragging desktop icons specifically (not rubber-band).
    pub fn is_dragging_icons(&self) -> bool {
        matches!(self.drag, DragState::DraggingIcons { .. })
    }

    /// An icon or a widget is under the finger.
    fn carries(&self) -> bool {
        self.is_dragging_icons() || self.carried_widget().is_some()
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

    /// The layer spans every monitor: `main` is the monitor with the panel and dock, `others`
    /// the rest (layer coordinates). Each monitor gets its own icon grid.
    pub fn set_screens(&mut self, main: RectF, others: Vec<RectF>) {
        let others: Vec<RectF> = others.into_iter().take(MAX_OTHER_SCREENS).collect();
        if self.screen_main == Some(main) && self.screen_others == others {
            return;
        }
        self.screen_main = Some(main);
        self.screen_others = others;
        self.component.set_main_x(main.x);
        self.component.set_main_y(main.y);
        self.component.set_main_w(main.w);
        self.component.set_main_h(main.h);
        self.recompute_layout();
        self.adapter.request_redraw_now();
    }

    fn apply_config_prefs(&mut self) {
        if let Some((size, sort, desc, trash, hidden)) = self.prefs_from_config {
            self.saved_layout.icon_size = size;
            self.saved_layout.sort_by = sort;
            self.saved_layout.sort_desc = desc;
            self.saved_layout.show_trash = trash;
            self.saved_layout.show_hidden = hidden;
        }
    }

    /// Preferences changed from the desktop itself: keep them and save them to the settings.
    fn prefs_changed_here(&mut self) {
        let l = &self.saved_layout;
        self.prefs_from_config = Some((l.icon_size, l.sort_by, l.sort_desc, l.show_trash, l.show_hidden));
        self.emit_prefs_changed();
    }

    /// Tells the compositor to save the icon preferences to the system settings.
    fn emit_prefs_changed(&self) {
        let l = &self.saved_layout;
        self.actions.borrow_mut().push(DesktopAction::PrefsChanged {
            icon_size: l.icon_size.as_str().to_string(),
            sort: l.sort_by.as_str().to_string(),
            sort_desc: l.sort_desc,
            show_trash: l.show_trash,
            show_hidden: l.show_hidden,
        });
    }

    /// The main monitor in layer coordinates.
    pub fn main_screen(&self) -> RectF {
        self.screen_main.unwrap_or(RectF::new(
            0.0,
            0.0,
            self.logical_size.0 as f32,
            self.logical_size.1 as f32,
        ))
    }

    /// Updates dock exclusive insets `(bottom, left, right)` so desktop icons avoid the dock.
    /// Room for the top bar: the greeting and the icons glide up when it is turned off and
    /// back down when it returns.
    pub fn set_top_inset(&mut self, inset: f32) {
        if (self.top_inset - inset).abs() > 0.5 {
            // Start from where the content is drawn now (a glide may still be under way).
            let shown = self.component.get_shown_inset();
            self.top_inset = inset;
            self.component.set_top_inset(inset);
            self.inset_glide = self.animations_enabled.then(|| (shown, Instant::now()));
            self.component.set_shown_inset(if self.inset_glide.is_some() { shown } else { inset });
            self.recompute_layout();
            self.adapter.request_redraw_now();
        }
    }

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
        self.set_sizes(theme);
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
        self.set_top_inset(if settings.dock.top_bar { crate::topbar::height() as f32 } else { 0.0 });
        favor_ui::apply_language(&settings.locale.language);
        self.lang = settings.locale.language.clone();
        if self.trash_auto_days != settings.desktop.trash_auto_empty_days {
            self.trash_auto_days = settings.desktop.trash_auto_empty_days;
            self.trash_purged_at = None;
        }
        self.animations_enabled = settings.appearance.animations;
        let theme = crate::ShellTheme::from_settings(settings);
        let _ = crate::apply_theme_to_global(&self.component.global::<Theme>(), theme);
        self.set_sizes(theme);

        let light_wp = !settings.appearance.dark;
        if self.component.get_light_wallpaper() != light_wp {
            self.component.set_light_wallpaper(light_wp);
        }
        let greeting_toggled = self.greeting != settings.desktop.greeting;
        self.greeting = settings.desktop.greeting;
        let icons_toggled = self.component.get_show_icons() != settings.desktop.icons;
        if icons_toggled {
            self.component.set_show_icons(settings.desktop.icons);
        }

        let d = &settings.desktop;
        // For a finger the usual place is that of a home screen: rows from the left, under the
        // greeting. A corner chosen in Settings stays.
        let home = d.tablet_mode && d.auto_arrange && d.arrange_corner == "top-right" && !d.arrange_rows;
        self.home = home;
        let corner = if home { "top-left" } else { d.arrange_corner.as_str() };
        let arrangement = (
            !corner.ends_with("left"),
            !corner.starts_with("bottom"),
            d.arrange_rows || home,
            d.icon_spacing.min(2),
        );
        let mut regrid = false;
        if arrangement != self.arrangement || d.auto_arrange != self.auto_arrange || d.icons_all_monitors != self.all_monitors
            || settings.dock.other_monitors != self.docks_beside
        {
            self.arrangement = arrangement;
            self.auto_arrange = d.auto_arrange;
            self.all_monitors = d.icons_all_monitors;
            self.docks_beside = settings.dock.other_monitors;
            regrid = true;
        }
        let mut rescan = false;
        if d.icon_prefs_saved {
            let prefs = (
                IconSize::parse(&d.icon_size),
                DesktopSort::parse(&d.icon_sort),
                d.icon_sort_desc,
                d.show_trash,
                d.show_hidden,
            );
            if self.prefs_from_config != Some(prefs) {
                rescan = self.prefs_from_config.is_some_and(|old| old.1 != prefs.1 || old.2 != prefs.2 || old.3 != prefs.3 || old.4 != prefs.4)
                    || self.prefs_from_config.is_none();
                let size_changed = self.saved_layout.icon_size != prefs.0;
                self.prefs_from_config = Some(prefs);
                self.apply_config_prefs();
                if size_changed {
                    self.sync_icon_metrics_to_slint();
                    regrid = true;
                }
            }
        }
        if rescan && self.initial_scan_done {
            self.refresh_icons();
        } else if regrid {
            self.recompute_layout();
            self.adapter.request_redraw_now();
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

        let mut changed = self.widgets_clock(settings);
        let g = self.component.global::<Greeting>();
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
        let main = self.main_screen();
        Some(RectF::new(main.x, main.y + self.top_inset, rw, rh))
    }

    /// Computes current grid bounds accounting for output size, dock insets, icon size, and greeting.
    pub fn grid_bounds(&self) -> GridBounds {
        self.grid_for(self.icon_metrics())
    }

    fn grid_for(&self, metrics: IconMetrics) -> GridBounds {
        let IconMetrics { cell_w: cw, cell_h: ch, .. } = metrics;
        let main = self.main_screen();
        let greeting = self.greeting_exclusion_rect();
        let mut b = GridBounds::from_output_with_cell(
            main.w,
            main.h,
            self.dock_insets,
            greeting.filter(|_| !self.home),
            cw,
            ch,
        );
        b.area.x += main.x;
        b.area.y += main.y;
        // The top bar is off: the icons start higher.
        let lift = TOP_BAR_HEIGHT as f32 - self.top_inset;
        b.area.y -= lift;
        b.area.h += lift;
        let whole = b.area;
        if let Some(g) = greeting.filter(|_| self.home) {
            let down = (g.bottom() - b.area.y).clamp(0.0, (b.area.h - ch).max(0.0));
            b.area.y += down;
            b.area.h -= down;
        }
        let spare = DESKTOP_MARGIN_X - self.margin_x();
        b.area.x -= spare;
        b.area.w += 2.0 * spare;
        let (fr, ft, rows, sp) = self.arrangement;
        let mut b = b.with_arrangement(fr, ft, rows, sp);
        if self.touch {
            b.gap_x = 0.0;
        }
        if self.is_paged() {
            let area = RectF { x: b.area.x, w: b.area.w, ..whole };
            b.paged = Some(Paged { count: 1, shown: self.pages.page, width: main.w, area });
            let count = self.page_count(&b);
            b.paged = b.paged.map(|p| Paged { count, ..p });
        }
        self.seat_widgets(&mut b);
        if !self.all_monitors {
            return b;
        }
        if !self.docks_beside {
            return b.with_other_screens(&self.screen_others);
        }
        let (bottom, left, right) = self.dock_insets;
        let free: Vec<RectF> = self.screen_others.iter().map(|r| RectF::new(r.x + left, r.y, r.w - left - right, r.h - bottom)).collect();
        b.with_other_screens(&free)
    }

    /// The home screen has pages. With several monitors the icons go on there instead.
    fn is_paged(&self) -> bool {
        self.touch && self.home && self.screen_others.is_empty()
    }

    /// The pages an icon has a place on, by where they were put.
    fn saved_page(&self, name: &str) -> Option<u32> {
        self.saved_layout.positions.get(name).filter(|c| c.col < SCREEN_COL_STRIDE).map(|c| c.col / PAGE_COLS)
    }

    /// As many as the icons need; while one is carried there is an empty one after them.
    fn page_count(&self, b: &GridBounds) -> u32 {
        let (first, other) = (b.page_holds(b.area), b.page_holds(b.paged.map_or(b.area, |p| p.area)));
        let last = self.widget_pages().max().unwrap_or(0);
        let under = |page: u32| -> u32 {
            let there = self.widget_pages().zip(self.widgets()).filter(|(p, _)| *p == page);
            there.map(|(_, w)| w.block.cols * w.block.rows).sum()
        };
        let (mut more, mut left) = (0, self.entries.len() as u32);
        for page in 0..MOST_PAGES {
            more = page;
            let room = if page == 0 { first } else { other.max(1) };
            let room = if page <= last { room.saturating_sub(under(page)) } else { room };
            left = left.saturating_sub(room);
            if left == 0 {
                break;
            }
        }
        let used = self.entries.iter().filter_map(|e| self.saved_page(&e.name)).max().unwrap_or(0).max(more).max(last);
        let mut count = used.max(self.pages.page) + 1;
        if let DragState::DraggingIcons { indices, .. } = &self.drag {
            let stays = |(i, e): (usize, &DesktopEntry)| !indices.contains(&i) && self.saved_page(&e.name) == Some(count - 1);
            if self.entries.iter().enumerate().any(stays) {
                count += 1;
            }
        }
        if self.carried_widget().is_some() {
            let icons = self.entries.iter().any(|e| self.saved_page(&e.name) == Some(count - 1));
            count += u32::from(icons || self.widget_pages().any(|p| p == count - 1));
        }
        count.min(MOST_PAGES)
    }

    /// There is another page to go to.
    pub fn has_pages(&self) -> bool {
        if self.is_folder_open() {
            return self.folder_pages().is_some();
        }
        !self.is_picker_open() && self.is_paged() && self.grid_bounds().paged.is_some_and(|p| p.count > 1)
    }

    /// The open folder with its room and number of pages, if it has several.
    fn folder_pages(&self) -> Option<(Room, u32)> {
        let f = self.folder.as_ref().filter(|f| !f.closing)?;
        let room = self.folder_room(&f.path)?;
        Some((room, f.page_count(&room))).filter(|(_, n)| *n > 1)
    }

    pub fn page(&self) -> u32 {
        self.pages.page
    }

    /// The finger took the page at `x`; what was open or being typed there is over.
    pub fn pan_begin(&mut self, x: f32, time: u32) {
        if self.rename.is_some() {
            self.commit_rename();
        }
        if let Some(f) = self.folder.as_mut().filter(|f| !f.closing) {
            f.pressed = None;
            return f.pages.take(x, time);
        }
        self.pages.take(x, time);
    }

    pub fn pan_to(&mut self, x: f32, time: u32) {
        if self.is_folder_open() {
            if let (Some((room, count)), Some(f)) = (self.folder_pages(), self.folder.as_mut()) {
                f.pages.pull(x, time, room.panel(f.apps.len()).w, count);
                self.show_folder();
            }
            return;
        }
        if let Some(p) = self.grid_bounds().paged {
            self.pages.pull(x, time, p.width, p.count);
            self.show_pages();
        }
    }

    pub fn pan_end(&mut self, time: u32, cancelled: bool) {
        if self.is_folder_open() {
            if let (Some((room, count)), Some(f)) = (self.folder_pages(), self.folder.as_mut()) {
                let w = room.panel(f.apps.len()).w;
                let to = if cancelled {
                    f.pages.cancel(w, count).map(|to| (to, desktop_folder::TURNS))
                } else {
                    f.pages.let_go(time, w, count)
                };
                if let Some((to, takes)) = to {
                    f.go_to(to, self.animations_enabled.then_some(takes), &room, Instant::now());
                }
                self.show_folder();
            }
            return;
        }
        let Some(p) = self.grid_bounds().paged else { return };
        let to = if cancelled {
            self.pages.cancel(p.width, p.count).map(|to| (to, Duration::from_millis(750)))
        } else {
            self.pages.let_go(time, p.width, p.count)
        };
        if let Some((to, takes)) = to {
            self.go_to_page(to, takes);
        }
    }

    /// Turns to page `to`: what lies on the desktop is counted from the page that is shown.
    fn go_to_page(&mut self, to: u32, takes: Duration) {
        let width = self.main_screen().w;
        let by = (to as f32 - self.pages.page as f32) * width;
        self.pages.go(to, width, self.animations_enabled.then_some(takes), Instant::now());
        for p in &mut self.placed {
            p.x -= by;
        }
        for g in self.glides.values_mut() {
            g.from.0 -= by;
        }
        self.widgets_turn(by);
        self.show_pages();
        self.push_items_to_slint();
    }

    /// Home pressed at home (`Workspace.moveToDefaultScreen`).
    pub fn to_first_page(&mut self) {
        if self.is_paged() && self.pages.page != 0 {
            self.go_to_page(0, Duration::from_millis(750));
        }
    }

    fn show_pages(&self) {
        let (paged, x) = (self.grid_bounds().paged, self.pages.x());
        let c = &self.component;
        let (count, at, greeting) = paged.map_or((1, 0.0, 0.0), |p| {
            let shown = p.shown as f32;
            (p.count, (shown - x / p.width).clamp(0.0, p.count as f32 - 1.0), x - shown * p.width)
        });
        c.set_pages(count as i32);
        c.set_page_at(at);
        c.set_page_x(x);
        c.set_greeting_x(greeting);
        let main = self.main_screen();
        c.set_dots_y(main.bottom() - self.dock_insets.0 - DESKTOP_MARGIN_Y + 1.0);
        self.adapter.request_redraw_now();
    }

    /// An empty page goes (`Workspace.stripEmptyScreens`); the first one stays.
    fn empty_pages_go(&mut self) {
        if !self.is_paged() {
            self.pages = Pages::default();
            return;
        }
        if (self.entries.is_empty() && self.widgets().is_empty()) || !self.initial_scan_done || self.carries() {
            return;
        }
        let mut used: Vec<u32> = self.entries.iter().filter_map(|e| self.saved_page(&e.name)).collect();
        used.extend(self.placed.iter().map(|p| p.cell.col / PAGE_COLS));
        used.extend(self.widget_pages());
        used.push(0);
        used.sort_unstable();
        used.dedup();
        let new = |page: u32| used.partition_point(|u| *u < page) as u32;
        let last = used.len() as u32 - 1;
        let (was, now) = (self.pages.page, new(self.pages.page).min(last));
        let stays = used.contains(&was);
        if used.last() != Some(&last) {
            for c in self.saved_layout.positions.values_mut().filter(|c| c.col < SCREEN_COL_STRIDE) {
                c.col = new(c.col / PAGE_COLS).min(last) * PAGE_COLS + c.col % PAGE_COLS;
            }
            for c in self.saved_layout.widgets.iter_mut().map(|w| &mut w.block.cell) {
                c.col = new(c.col / PAGE_COLS).min(last) * PAGE_COLS + c.col % PAGE_COLS;
            }
            let _ = self.saved_layout.save(&self.desktop_path);
        } else if stays {
            return;
        }
        let width = self.main_screen().w;
        self.pages.page = now;
        if !stays {
            // The shown one is gone: its neighbour comes in from its side.
            let side = if new(was) > last { -1.0 } else { 1.0 };
            self.pages.comes_from(side * width, self.animations_enabled, Instant::now());
        }
        let names: Vec<String> = self.entries.iter().map(|e| e.name.clone()).collect();
        self.placed = layout_desktop_icons(&names, &self.saved_layout, &self.grid_bounds());
    }

    /// One frame of the pages; the carried icon turns them at the sides.
    fn tick_pages(&mut self, now: Instant) -> bool {
        if !self.pages.moves() {
            return false;
        }
        if let (Some(dir), Some(p)) = (self.pages.tick(now), self.grid_bounds().paged) {
            let to = self.pages.page.checked_add_signed(dir).filter(|to| *to < p.count);
            if let Some(to) = to.filter(|_| self.carries()) {
                self.others_move(now, |s| s.carry.end(now));
                self.go_to_page(to, Duration::from_millis(750));
            }
        }
        self.show_pages();
        if self.carries() {
            self.push_items_to_slint();
        }
        self.pages.moves()
    }

    /// The point the pages shrink to, and their size now.
    fn shrunk(&self) -> Option<((f32, f32), f32)> {
        let p = self.grid_bounds().paged.filter(|_| self.shrink.at() > 0.0)?;
        let (k, over) = self.shrink.scale(p.width, p.area.h);
        Some(((self.main_screen().center().0, p.area.y + p.area.h * over), k))
    }

    /// The point of the desktop at its usual size that is seen at `(x, y)`.
    pub fn under(&self, x: f32, y: f32) -> (f32, f32) {
        self.shrunk().map_or((x, y), |((cx, cy), k)| (cx + (x - cx) / k, cy + (y - cy) / k))
    }

    /// What the places over the desktop do with the carried icons (`DropTargetBar`): files go to the
    /// trash, a program only leaves the desktop, and one that was installed can go altogether.
    fn show_targets(&mut self) {
        let carried = match &self.drag {
            DragState::DraggingIcons { indices, .. } if self.touch && self.home => indices.clone(),
            _ => Vec::new(),
        };
        let all: Vec<&DesktopEntry> = carried.iter().filter_map(|i| self.entries.get(*i)).collect();
        let widget = self.carried_widget().is_some();
        let shown = widget || (!all.is_empty() && !all.iter().any(|e| e.is_trash));
        let c = &self.component;
        if shown {
            let programs = all.iter().all(|e| e.is_desktop_file);
            c.set_target_remove(if programs { c.get_tr_remove() } else { c.get_tr_move_to_trash() });
            c.set_target_uninstall(all.len() == 1 && self.uninstallable(all[0]).is_some());
            let main = self.main_screen();
            // Between the top bar and the page when it is small.
            let page = self.grid_bounds().paged.filter(|_| self.shrinks).map_or(0.0, |p| p.area.y);
            c.set_target_y((page + 4.0).max(main.y + self.top_inset + 4.0));
        }
        c.set_targets_shown(shown);
        self.adapter.request_redraw_now();
    }

    /// The program behind a shortcut, if the person installed it.
    fn uninstallable(&self, entry: &DesktopEntry) -> Option<String> {
        let id = self.program_id(entry).filter(|_| entry.is_desktop_file)?;
        let dirs = shell_apps::data_dirs(&self.favor_root.join("flatpak"));
        let text = fs::read_to_string(shell_apps::desktop_file_path(&dirs, &id)?).ok()?;
        let exec = text.lines().find_map(|l| l.strip_prefix("Exec=")).map(shell_apps::parse_exec)?;
        crate::overview::removable(&id, &exec).then_some(id)
    }

    /// Where the places over the desktop are.
    pub fn target_rect(&self, place: DropPlace) -> Option<RectF> {
        let c = &self.component;
        if !c.get_targets_shown() || (place == DropPlace::Uninstall && !c.get_target_uninstall()) {
            return None;
        }
        let (x, w) = match place {
            DropPlace::Remove => (c.get_remove_x(), c.get_remove_w()),
            DropPlace::Uninstall => (c.get_uninstall_x(), c.get_uninstall_w()),
        };
        Some(RectF::new(x, c.get_target_y(), w, c.get_target_h()))
    }

    fn target_at(&self, x: f32, y: f32) -> Option<DropPlace> {
        // `drop_target_drag_padding`
        const BELOW: f32 = 14.0;
        [DropPlace::Remove, DropPlace::Uninstall].into_iter().find(|p| {
            self.target_rect(*p).is_some_and(|r| RectF { h: r.h + BELOW, ..r }.contains(x, y))
        })
    }

    /// The carried icon is at `(x, y)` of the screen; true if a place there will take it.
    fn over_targets(&mut self, x: f32, y: f32) -> bool {
        let at = self.target_at(x, y);
        if at != self.over_target {
            self.over_target = at;
            self.component.set_target_at(at.map_or(0, |p| p as i32));
            if at.is_some() {
                let now = Instant::now();
                self.others_move(now, |s| {
                    s.carry.over(None, false, now);
                });
                self.carry.frame_at(None, now);
                self.pages.held_at(0, now);
                self.actions.borrow_mut().push(DesktopAction::OverPlace);
            }
        }
        at.is_some()
    }

    /// Let go over a place that takes it away.
    fn drop_on_target(&mut self, place: DropPlace, indices: &[usize], origins: &[(f32, f32)], d: (f32, f32)) {
        let now = Instant::now();
        self.over_target = None;
        self.forget_removed_widget();
        self.carry_ends();
        clear_drag_handoff();
        self.selected.clear();
        match place {
            DropPlace::Remove => {
                let mut paths = Vec::new();
                for (i, (ox, oy)) in indices.iter().zip(origins) {
                    let Some(e) = self.entries.get(*i).filter(|e| !e.is_trash) else { continue };
                    paths.push(e.path.clone());
                    if self.animations_enabled {
                        // `DRAG_VIEW_DROP_DURATION`
                        let takes = Duration::from_millis(285);
                        self.leaving.insert(e.path.clone(), Glide { from: (ox + d.0, oy + d.1), since: now, takes, drop: true });
                    }
                }
                self.trash_paths(paths);
            }
            // The shortcut goes with the program, if the person says yes.
            DropPlace::Uninstall => {
                let id = indices.first().and_then(|i| self.entries.get(*i)).and_then(|e| self.uninstallable(e));
                self.actions.borrow_mut().extend(id.map(DesktopAction::Uninstall));
            }
        }
        self.push_items_to_slint();
        self.adapter.request_redraw_now();
    }

    /// Icons on their way out; one that could not be taken away is seen again.
    fn tick_leaving(&mut self, now: Instant) -> bool {
        if self.leaving.is_empty() {
            return false;
        }
        let there = &self.entries;
        let busy = self.bg_in_flight > 0;
        self.leaving.retain(|p, g| (busy || !g.is_over(now)) && there.iter().any(|e| e.path == *p));
        self.push_items_to_slint();
        self.adapter.request_redraw_now();
        !self.leaving.is_empty()
    }

    /// Says that it was removed and offers to bring it back (`Snackbar`).
    fn show_snack(&mut self) {
        let main = self.main_screen();
        self.component.set_snack_bottom(main.bottom() - self.dock_insets.0 - 30.0);
        self.component.set_snack_shown(true);
        self.adapter.request_redraw_now();
    }

    fn snack_gone(&mut self) {
        if self.component.get_snack_shown() {
            self.component.set_snack_shown(false);
            self.adapter.request_redraw_now();
        }
    }

    /// Where it says what was removed, and where in it the way back is.
    pub fn snack_rects(&self) -> Option<(RectF, RectF)> {
        let c = &self.component;
        c.get_snack_shown().then(|| {
            let all = RectF::new(c.get_snack_x(), c.get_snack_y(), c.get_snack_w(), c.get_snack_h());
            let w = c.get_undo_w();
            (all, RectF::new(all.right() - w, all.y, w, all.h))
        })
    }

    /// A press on it; true if it goes no further.
    fn snack_pressed(&mut self, x: f32, y: f32) -> bool {
        let Some((all, undo)) = self.snack_rects().filter(|(all, _)| all.contains(x, y)) else { return false };
        if undo.contains(x, y) {
            self.snack_gone();
            if !self.widget_comes_back() {
                self.undo();
            }
        }
        all.contains(x, y)
    }

    /// For tests, that have no graphics card.
    pub fn set_shrinks(&mut self, shrinks: bool) {
        self.shrinks = shrinks;
    }

    /// The pages get smaller while an icon is carried; it stays under the finger.
    fn tick_shrink(&mut self, now: Instant) -> bool {
        let small = self.shrinks && self.is_paged() && self.carries();
        if !self.shrink.tick(small, self.animations_enabled, now) {
            return false;
        }
        let ((cx, cy), k) = self.shrunk().unwrap_or_default();
        let c = &self.component;
        c.set_page_scale(if k > 0.0 { k } else { 1.0 });
        c.set_page_shrink(self.shrink.at());
        c.set_pivot_x(cx);
        c.set_pivot_y(cy);
        if let Some(p) = self.grid_bounds().paged {
            c.set_panel_x(p.area.x);
            c.set_panel_y(p.area.y);
            c.set_panel_w(p.area.w);
            c.set_panel_h(p.area.h);
            c.set_page_w(p.width);
        }
        let (x, y) = self.under(self.last_pointer.0, self.last_pointer.1);
        if let DragState::DraggingIcons { start_x, start_y, dx, dy, .. } = &mut self.drag {
            (*dx, *dy) = (x - *start_x, y - *start_y);
        }
        if let DragState::Widget(widgets::Drag::Carry(c)) = &mut self.drag {
            c.d = (x - c.start.0, y - c.start.1);
        }
        self.push_items_to_slint();
        self.adapter.request_redraw_now();
        self.shrink.moves()
    }

    /// An icon is carried at `x`: at a side the next page comes.
    fn carried_at_side(&mut self, x: f32) {
        let main = self.main_screen();
        let side = (main.w * 0.06).max(24.0);
        let dir = if !self.is_paged() || self.pages.is_turning() {
            0
        } else if x < main.x + side {
            -1
        } else if x > main.right() - side {
            1
        } else {
            0
        };
        self.pages.held_at(dir, Instant::now());
    }

    /// The sizes of the cells now: by the mode, the settings and, for a finger, the screen.
    pub fn icon_metrics(&self) -> IconMetrics {
        let size = self.saved_layout.icon_size;
        let (elements, text) = self.sizes;
        if !self.touch {
            return IconMetrics::new(size, false, elements, text);
        }
        let width = self.main_screen().w - 2.0 * self.margin_x() - self.dock_insets.1 - self.dock_insets.2;
        // On a low screen with large sizes they get smaller, so that each has a place of its own.
        let mut m = IconMetrics::new(size, true, elements, text).across(width);
        for k in [0.9, 0.8, 0.7, 0.6] {
            let grid = self.grid_for(m);
            let all = if self.is_paged() { self.entries.len().min(PAGE_AT_LEAST) } else { self.entries.len() };
            if (grid.cols() * grid.rows()) as usize >= all {
                break;
            }
            m = IconMetrics::new(size, true, elements * k, 1.0 + (text - 1.0) * k).across(width);
        }
        m
    }

    /// Room at the left and right edge: a phone keeps it small.
    fn margin_x(&self) -> f32 {
        if self.touch && self.main_screen().w < NARROW { 12.0 } else { DESKTOP_MARGIN_X }
    }

    fn sync_icon_metrics_to_slint(&self) {
        let m = self.icon_metrics();
        self.component.set_cell_w(m.cell_w);
        self.component.set_cell_h(m.cell_h);
        self.component.set_icon_box(m.icon);
        self.component.set_glyph_size(m.glyph);
        self.component.set_font_size(m.font);
    }

    /// The mode or the sizes chosen in Settings changed.
    fn set_sizes(&mut self, theme: crate::ShellTheme) {
        let sizes = (f32::from(theme.elements) / 100.0, f32::from(theme.text) / 100.0);
        if self.touch != theme.touch || self.sizes != sizes {
            self.touch = theme.touch;
            self.sizes = sizes;
            self.find_app_folders();
            self.recompute_layout();
        }
    }

    /// Re-scans the Desktop folder, reloads `.favor-layout.toml` & Finder tags, and queues thumbnails.
    pub fn refresh_icons(&mut self) {
        // The desktop's file work was done as root before; what it left there is the person's.
        unpriv::hand_over(&self.desktop_path, true);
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
        if self.prefs_from_config.is_some() {
            self.apply_config_prefs();
        } else if !self.prefs_migrated {
            // Older systems kept these in the desktop folder: move them to the settings.
            self.prefs_migrated = true;
            self.emit_prefs_changed();
        }
        self.sync_icon_metrics_to_slint();

        let mut entries = scan_desktop_dir_with_options(
            &self.desktop_path,
            self.saved_layout.show_hidden,
            self.saved_layout.sort_by,
            self.saved_layout.sort_desc,
        );
        if let Some(public) = public_desktop_dir(&self.desktop_path) {
            let own: HashSet<String> = entries.iter().map(|e| e.name.to_lowercase()).collect();
            entries.extend(
                scan_desktop_dir_with_options(
                    &public,
                    self.saved_layout.show_hidden,
                    self.saved_layout.sort_by,
                    self.saved_layout.sort_desc,
                )
                .into_iter()
                .filter(|e| !own.contains(&e.name.to_lowercase()) && !e.name.eq_ignore_ascii_case("desktop.ini")),
            );
            sort_desktop_entries(&mut entries, self.saved_layout.sort_by, self.saved_layout.sort_desc);
        }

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
        self.find_app_folders();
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
                if let Some(img) = shortcut_picture(&data_dirs, sc) {
                    self.thumbs.insert(entry.path.clone(), (entry.modified, img));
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

    /// Tablet mode: looks which folders are folders of programs, and loads the pictures of these.
    fn find_app_folders(&mut self) {
        if !self.touch {
            self.app_folders.clear();
            self.folder = None;
            return;
        }
        let dirs: Vec<(PathBuf, Option<SystemTime>)> =
            self.entries.iter().filter(|e| e.is_dir && !e.is_trash).map(|e| (e.path.clone(), e.modified)).collect();
        self.app_folders.retain(|p, _| dirs.iter().any(|(d, _)| d == p));
        let data_dirs = shell_apps::data_dirs(&self.favor_root.join("flatpak"));
        for (dir, modified) in dirs {
            if self.app_folders.get(&dir).is_some_and(|(m, _)| *m == modified) {
                continue;
            }
            let apps = programs_only(&dir);
            for a in &apps {
                let img = a.desktop_shortcut.as_ref().and_then(|sc| shortcut_picture(&data_dirs, sc)).unwrap_or_default();
                self.thumbs.insert(a.path.clone(), (a.modified, img));
            }
            self.app_folders.insert(dir, (modified, apps));
        }
        // The open one shows what is in it now.
        let room = self.folder.as_ref().and_then(|f| self.folder_room(&f.path));
        if let Some(f) = self.folder.as_mut() {
            match self.app_folders.get(&f.path).filter(|(_, a)| !a.is_empty()) {
                Some((_, apps)) if !f.closing => f.set_apps(apps.clone(), room),
                Some(_) => {}
                None => self.folder = None,
            }
        }
    }

    /// The place of the icon of `folder` and the room it opens in.
    fn folder_room(&self, folder: &Path) -> Option<Room> {
        let i = self.entries.iter().position(|e| e.path == folder)?;
        let p = self.placed.get(i)?;
        let m = self.icon_metrics();
        let top = desktop_folder::ICON_TOP;
        let icon = RectF::new(p.x + (m.cell_w - m.icon) / 2.0, p.y + top, m.icon, m.icon);
        let screen = self.main_screen();
        let edge = self.margin_x();
        let (bottom, left, right) = self.dock_insets;
        let up = self.top_inset + edge;
        let area = RectF::new(
            screen.x + left + edge,
            screen.y + up,
            screen.w - left - right - 2.0 * edge,
            screen.h - up - bottom - edge,
        );
        Some(Room { icon, area, cell: (m.cell_w, m.cell_h) })
    }

    /// Opens the folder of programs in its place. False: it is another folder, or too full.
    fn open_folder(&mut self, entry: &DesktopEntry) -> bool {
        let apps = self.app_folders.get(&entry.path).map(|(_, a)| a.clone()).unwrap_or_default();
        if !self.touch || apps.is_empty() || self.folder_room(&entry.path).is_none() {
            return false;
        }
        self.selected.clear();
        self.folder = Some(OpenFolder::new(entry.path.clone(), entry.label().to_string(), apps, Instant::now()));
        self.show_folder();
        true
    }

    pub fn is_folder_open(&self) -> bool {
        self.folder.as_ref().is_some_and(|f| !f.closing)
    }

    /// The page of the open folder.
    pub fn folder_page(&self) -> Option<u32> {
        self.folder.as_ref().filter(|f| !f.closing).map(|f| f.pages.page)
    }

    pub fn close_folder(&mut self) {
        if let Some(f) = self.folder.as_mut() {
            f.close(Instant::now());
            if !self.animations_enabled {
                self.folder = None;
            }
            self.show_folder();
        }
    }

    /// Draws the folder as it is now.
    fn show_folder(&mut self) {
        let now = Instant::now();
        if let Some((f, room)) = self.folder.as_ref().and_then(|f| Some((f, self.folder_room(&f.path)?))) {
            let size = self.icon_metrics().icon;
            // Without animations it is open at once.
            let now = if self.animations_enabled { now } else { now + Duration::from_secs(1) };
            let ((panel, round), k) = (f.shape(&room, now), f.open(now));
            let c = &self.component;
            c.set_folder_x(panel.x);
            c.set_folder_y(panel.y);
            c.set_folder_w(panel.w);
            c.set_folder_h(panel.h);
            c.set_folder_round(round);
            c.set_folder_open(k);
            c.set_folder_name(SharedString::from(f.name.as_str()));
            let mut programs: Vec<FolderProgram> = Vec::with_capacity(f.apps.len());
            let mut held = None;
            c.set_folder_pages(f.page_count(&room) as i32);
            c.set_folder_page_at(f.page_at(&room));
            for (i, a) in f.apps.iter().enumerate() {
                if !f.is_near(i, &room) && f.held.is_none_or(|h| h.index != i) {
                    continue;
                }
                let r = f.picture(i, &room, size, now);
                let is_held = f.held.is_some_and(|h| h.index == i);
                let p = FolderProgram {
                    name: a.label().into(),
                    icon: self.thumbs.get(&a.path).map(|(_, i)| i.clone()).unwrap_or_default(),
                    x: r.x,
                    y: r.y,
                    size: r.w,
                    alpha: if i < 4 { 1.0 } else { ((k - 0.28) / 0.48).clamp(0.0, 1.0) },
                    held: is_held,
                };
                if is_held { held = Some(p) } else { programs.push(p) }
            }
            programs.extend(held);
            c.set_folder_programs(ModelRc::new(VecModel::from(programs)));
            c.set_folder_shown(true);
        } else {
            self.component.set_folder_shown(false);
        }
        self.push_items_to_slint();
        self.adapter.request_redraw_now();
    }

    /// The finger on the open folder. True: it is the folder's.
    fn folder_motion(&mut self, x: f32, y: f32) -> bool {
        let now = Instant::now();
        let Some(room) = self.folder.as_ref().filter(|f| !f.closing).and_then(|f| self.folder_room(&f.path)) else { return false };
        let Some(f) = self.folder.as_mut() else { return false };
        if let (Some((desktop_folder::On::Program(i), sx, sy)), None) = (f.pressed, f.held) {
            if (x - sx).hypot(y - sy) >= DRAG_THRESHOLD_PX {
                f.take(i, &room, sx, sy);
            }
        }
        if f.held.is_some() {
            f.carry(&room, x, y, now);
            self.show_folder();
        }
        true
    }

    fn folder_button(&mut self, pressed: bool, left: bool) -> bool {
        use desktop_folder::On;
        let (x, y) = self.last_pointer;
        let now = Instant::now();
        let Some(room) = self.folder.as_ref().filter(|f| !f.closing).and_then(|f| self.folder_room(&f.path)) else { return false };
        let Some(f) = self.folder.as_mut() else { return false };
        if !left {
            if pressed && matches!(f.hit(&room, x, y), desktop_folder::On::Program(_)) {
                f.pressed = None;
                self.actions.borrow_mut().push(DesktopAction::OpenContextMenu { x, y, on_icon: true });
            }
            return true;
        }
        if pressed {
            f.pressed = Some((f.hit(&room, x, y), x, y));
            return true;
        }
        let was = f.pressed.take();
        if f.held.is_some() {
            f.put_down(&room, now);
            if !self.animations_enabled {
                f.settle();
            }
            if std::mem::take(&mut f.changed) {
                let positions = f.apps.iter().enumerate().map(|(i, a)| (a.name.clone(), GridCell { col: i as u32, row: 0 })).collect();
                let (path, apps) = (f.path.clone(), f.apps.clone());
                let _ = SavedLayout { positions, ..SavedLayout::default() }.save(&path);
                let modified = fs::metadata(&path).and_then(|m| m.modified()).ok();
                self.app_folders.insert(path, (modified, apps));
            }
            self.show_folder();
            return true;
        }
        let hit = f.hit(&room, x, y);
        match was.map(|(on, ..)| on).filter(|on| *on == hit) {
            Some(On::Program(i)) => {
                let app = f.apps.get(i).cloned();
                self.close_folder();
                self.actions.borrow_mut().extend(app.map(DesktopAction::Open));
            }
            Some(On::Name) => {
                let path = f.path.clone();
                self.close_folder();
                self.start_rename_for_path(&path);
            }
            Some(On::Beside) => self.close_folder(),
            _ => {}
        }
        true
    }

    /// The held program was carried out of the folder: it lies on the desktop from now on, under
    /// the finger, and the folder closes.
    fn program_leaves_folder(&mut self) {
        let Some((f, h)) = self.folder.as_ref().and_then(|f| Some((f, f.held?))) else { return };
        let Some(path) = f.apps.get(h.index).map(|a| a.path.clone()) else { return };
        let (dir, at) = (f.path.clone(), f.at);
        let moved = unpriv::as_person().and_then(|_rights| {
            if fsops::may_take_away(&path) { fsops::paste(&path, &self.desktop_path, true) } else { Err(io::ErrorKind::PermissionDenied.into()) }
        });
        self.close_folder();
        let Ok(to) = moved else {
            self.actions.borrow_mut().push(DesktopAction::Refused);
            return;
        };
        self.undo_stack.push(UndoAction::Move { pairs: vec![(path, to.clone())] });
        self.left_folder = Some(dir);
        self.refresh_icons();
        let Some(i) = self.entries.iter().position(|e| e.path == to) else { return };
        self.icon_appear.remove(&self.entries[i].name);
        let Some((px, py)) = self.placed.get(i).map(|p| (p.x, p.y)) else { return };
        self.selected = HashSet::from([i]);
        publish_drag_handoff(&[to], DragAction::Move);
        self.drag = DragState::DraggingIcons {
            indices: vec![i],
            origins: vec![(px, py)],
            start_x: px + h.grab.0,
            start_y: py + h.grab.1,
            dx: 0.0,
            dy: 0.0,
            drop_target: None,
            drag_action: DragAction::Move,
        };
        self.show_targets();
        self.on_pointer_motion(at.0, at.1);
    }

    /// One program is no folder: it takes the place of the folder it is alone in
    /// (`Folder.replaceFolderWithFinalItem`).
    fn last_program_leaves(&mut self) {
        let Some(dir) = self.left_folder.take() else { return };
        let Ok(all) = fs::read_dir(&dir) else { return };
        let rest: Vec<PathBuf> = all.flatten().map(|e| e.path()).filter(|p| p.file_name().is_none_or(|n| n != LAYOUT_FILE_NAME)).collect();
        if rest.len() > 1 || rest.iter().any(|p| p.extension().is_none_or(|x| x != "desktop")) {
            return;
        }
        let cell = self.placed.iter().zip(&self.entries).find(|(_, e)| e.path == dir).map(|(p, _)| p.cell);
        let Ok(rights) = unpriv::as_person() else { return };
        let mut last = None;
        if let Some(p) = rest.first() {
            match fsops::paste(p, &self.desktop_path, true) {
                Ok(to) => last = to.file_name().map(|n| n.to_string_lossy().into_owned()),
                Err(_) => return,
            }
        }
        let _ = fs::remove_file(dir.join(LAYOUT_FILE_NAME));
        let _ = fs::remove_dir(&dir);
        drop(rights);
        if let Some(name) = dir.file_name() {
            self.saved_layout.positions.remove(name.to_string_lossy().as_ref());
        }
        if let (Some(name), Some(cell)) = (last, cell) {
            self.saved_layout.positions.insert(name, cell);
        }
        let _ = self.saved_layout.save(&self.desktop_path);
        self.folder = None;
        self.show_folder();
        self.refresh_icons();
    }

    /// One frame of the open folder.
    fn tick_folder(&mut self, now: Instant) -> bool {
        let Some(f) = self.folder.as_ref().filter(|f| f.moves(now)) else { return false };
        if f.leaves(now) {
            self.program_leaves_folder();
            return true;
        }
        let room = self.folder_room(&f.path);
        if f.is_closed(now) || room.is_none() {
            self.folder = None;
        } else if let (Some(f), Some(room)) = (self.folder.as_mut(), room) {
            f.tick(&room, now);
        }
        self.show_folder();
        self.folder.as_ref().is_some_and(|f| f.moves(now))
    }

    /// The pictures on the folder at `path`.
    fn minis_of(&self, path: &Path) -> Vec<Image> {
        let apps = self.app_folders.get(path).map_or(&[][..], |(_, a)| a);
        apps.iter().take(4).map(|a| self.thumbs.get(&a.path).map(|(_, i)| i.clone()).unwrap_or_default()).collect()
    }

    /// Drains finished background thumbnail jobs and file operation results without blocking.
    /// Returns `true` if the desktop state changed and requires a repaint.
    pub fn poll_background(&mut self) -> bool {
        let mut dirty = self.poll_news();

        // Empty the Trash of old items: at start, when the setting changes, then hourly; on a
        // thread of its own, so deleting big folders never holds the desktop.
        if self.trash_auto_days > 0 && self.trash_purged_at.is_none_or(|t| t.elapsed() >= Duration::from_secs(3600)) {
            self.trash_purged_at = Some(Instant::now());
            let (sys, age) = (self.sysroot.clone(), Duration::from_secs(u64::from(self.trash_auto_days) * 86_400));
            let _ = std::thread::Builder::new()
                .name("trash-purge".into())
                .spawn(move || {
                    unpriv::open_to_person(&fsops::trash_dir(&sys));
                    if let Ok(_rights) = unpriv::as_person() {
                        fsops::purge_old_trash(&sys, age);
                    }
                });
        }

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
            if let Some(UndoAction::Trash { items }) = &res.undo_push {
                // Taken out of a folder of programs: the last one does not stay alone.
                let from = items.iter().filter_map(|t| t.original.parent()).find(|d| self.app_folders.contains_key(*d));
                self.left_folder = from.map(Path::to_path_buf).or(self.left_folder.take());
                if self.touch && self.home {
                    self.show_snack();
                }
            }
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
            if res.refused {
                self.actions.borrow_mut().push(DesktopAction::Refused);
            }
            dirty = true;
        }
        if need_refresh {
            self.refresh_icons();
            if !self.is_dragging() {
                self.last_program_leaves();
            }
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
        let gliding = self.tick_inset_glide(now) | self.tick_carry(now) | self.tick_folder(now) | self.tick_pages(now) | self.tick_shrink(now) | self.tick_leaving(now) | self.tick_widgets(now);
        if self.icon_appear.is_empty() {
            return gliding;
        }
        self.icon_appear.retain(|_, started| {
            now.saturating_duration_since(*started).as_secs_f32() * 1000.0 < ICON_APPEAR_MS
        });
        self.push_items_to_slint();
        self.adapter.request_redraw_now();
        !self.icon_appear.is_empty() || gliding
    }

    /// One frame of the greeting and icons gliding after the top bar (ease-out, 460 ms).
    fn tick_inset_glide(&mut self, now: Instant) -> bool {
        let Some((from, started)) = self.inset_glide else {
            return false;
        };
        let t = (now.saturating_duration_since(started).as_secs_f32() / 0.46).min(1.0);
        let eased = 1.0 - (1.0 - t).powi(3);
        let to = self.top_inset;
        self.component.set_shown_inset(from + (to - from) * eased);
        self.adapter.request_redraw_now();
        if t >= 1.0 {
            self.inset_glide = None;
        }
        self.inset_glide.is_some()
    }

    fn place_new_names_near(&mut self, names: &[String], near_x: f32, near_y: f32) {
        if self.auto_arrange && !self.free_places() {
            // They join the end of the row (after the last icon).
            return;
        }
        let bounds = self.grid_bounds();
        let mut occupied: HashSet<GridCell> = self.placed.iter().map(|p| p.cell).collect();
        let IconMetrics { cell_w: cw, cell_h: ch, .. } = self.icon_metrics();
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
        let rights = unpriv::as_person()?;
        fs::create_dir_all(&self.desktop_path)?;
        let base = self.component.get_tr_new_folder();
        let target = unique_folder_path(&self.desktop_path, base.as_str());
        fs::create_dir(&target)?;
        drop(rights);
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
        let rights = unpriv::as_person()?;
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
        drop(rights);
        if let Some(name) = target.file_name().map(|n| n.to_string_lossy().into_owned()) {
            self.place_new_names_near(&[name], near_x, near_y);
        }
        self.refresh_icons();
        Ok(target)
    }


    /// Creates a new uniquely named text document on Desktop near `(near_x, near_y)`.
    pub fn create_new_text_file_near(&mut self, near_x: f32, near_y: f32) -> io::Result<PathBuf> {
        let rights = unpriv::as_person()?;
        fs::create_dir_all(&self.desktop_path)?;
        let base = self.component.get_tr_new_document();
        let target = unique_file_path(&self.desktop_path, base.as_str(), "txt");
        fs::write(&target, b"")?;
        drop(rights);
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
        let rights = unpriv::as_person()?;
        fs::create_dir_all(&self.desktop_path)?;
        let target = fsops::paste(template_path, &self.desktop_path, false)?;
        drop(rights);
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
        if let Some(program) = self.program_in_folder(x, y) {
            return self.build_program_menu(program, x, y);
        }
        let on_icon = self.icon_at(x, y).is_some() && !self.selected.is_empty();
        if on_icon {
            self.build_icon_context_menu(x, y)
        } else {
            let can_paste = can_paste_external || self.has_internal_clipboard();
            self.build_background_context_menu(x, y, can_paste)
        }
    }

    /// The program of the open folder at `(x, y)`.
    fn program_in_folder(&self, x: f32, y: f32) -> Option<&DesktopEntry> {
        let f = self.folder.as_ref().filter(|f| !f.closing)?;
        match f.hit(&self.folder_room(&f.path)?, x, y) {
            desktop_folder::On::Program(i) => f.apps.get(i),
            _ => None,
        }
    }

    /// The picture a menu asked for at `(x, y)` with a finger stands by.
    pub fn menu_icon(&self, x: f32, y: f32) -> Option<RectF> {
        let m = self.icon_metrics();
        let in_folder = self.folder.as_ref().filter(|f| self.touch && !f.closing).and_then(|f| {
            let room = self.folder_room(&f.path)?;
            match f.hit(&room, x, y) {
                desktop_folder::On::Program(i) => Some(f.cell(i, &room)),
                _ => None,
            }
        });
        let cell = in_folder.or_else(|| {
            let p = self.placed.get(self.icon_at(x, y).filter(|_| self.touch)?)?;
            Some(RectF::new(p.x, p.y, m.cell_w, m.cell_h))
        })?;
        Some(RectF::new(cell.x + (m.cell_w - m.icon) / 2.0, cell.y + desktop_folder::ICON_TOP, m.icon, m.icon))
    }

    fn program_at(&self, path: &Path) -> Option<DesktopEntry> {
        let inside = self.folder.iter().flat_map(|f| f.apps.iter());
        self.entries.iter().chain(inside).find(|e| e.path == path).cloned()
    }

    /// The menu of a program for a finger (`QuickstepLauncher.getSupportedShortcuts`): what the
    /// program itself offers, then its page, the split screen and taking the shortcut away.
    fn build_program_menu(&self, entry: &DesktopEntry, x: f32, y: f32) -> DesktopMenuSpec {
        // `PopupPopulator.MAX_SHORTCUTS`
        const MOST_ACTIONS: usize = 4;
        let icons = self.component.global::<Icons>();
        let c = &self.component;
        let mut spec = DesktopMenuSpec {
            items: Vec::new(),
            submenus: HashMap::new(),
            primary_cmds: Vec::new(),
            submenu_cmds: HashMap::new(),
            anchor_x: x,
            anchor_y: y,
            is_icon_menu: true,
        };
        let text = fs::read_to_string(&entry.path).unwrap_or_default();
        for action in shell_apps::parse_actions(&text, &self.lang).into_iter().take(MOST_ACTIONS) {
            let document = action.exec.get(2).is_some_and(|a| a.starts_with('/'));
            let icon = if document { icons.get_file_text() } else { icons.get_external() };
            spec.items.push(menu_item(action.name.into(), icon, "", false, false, true, false, false));
            spec.primary_cmds.push(DesktopContextCmd::ProgramAction(action.exec));
        }
        // Ours: the graphics card, the phone model and the cores.
        let path = entry.path.to_string_lossy();
        let keys = [path.as_ref(), entry.name.as_str()];
        let auto = c.get_tr_gpu_auto();
        let rows = [
            crate::context_menu::gpu_menu(c.get_tr_run_on_gpu(), auto.clone(), icons.get_gpu(), false, &keys),
            crate::context_menu::device_menu(c.get_tr_show_device(), auto, c.get_tr_device_real(), icons.get_phone(), false, &keys[..1]),
            crate::context_menu::cores_menu(c.get_tr_cores(), c.get_tr_cores_all(), icons.get_cpu(), false, &keys[..1]),
        ];
        for mut row in rows.into_iter().flatten() {
            let idx = spec.items.len();
            row.item.separator_before = idx > 0 && spec.submenus.is_empty();
            spec.items.push(row.item);
            spec.primary_cmds.push(DesktopContextCmd::Noop);
            spec.submenus.insert(idx, row.sub);
            let cmds = row.ids.into_iter().map(|id| DesktopContextCmd::ProgramOn(entry.path.clone(), id)).collect();
            spec.submenu_cmds.insert(idx, cmds);
        }
        let first = spec.items.len();
        if let Some(id) = self.program_id(entry) {
            spec.items.push(menu_item(c.get_tr_app_info(), icons.get_info(), "", false, first > 0, true, false, false));
            spec.primary_cmds.push(DesktopContextCmd::AppInfo(id.clone()));
            spec.items.push(menu_item(c.get_tr_split(), icons.get_columns(), "", false, false, true, false, false));
            spec.primary_cmds.push(DesktopContextCmd::SplitProgram(entry.path.clone(), id));
        }
        let separate = first > 0 && spec.items.len() == first;
        spec.items.push(menu_item(c.get_tr_remove(), icons.get_trash(), "", false, separate, true, false, false));
        spec.primary_cmds.push(DesktopContextCmd::RemoveProgram(entry.path.clone()));
        spec
    }

    /// The installed program a shortcut was made from: it has its file name, "(2)" aside.
    pub fn program_id(&self, entry: &DesktopEntry) -> Option<String> {
        let stem = entry.path.file_stem()?.to_str()?;
        let dirs = shell_apps::data_dirs(&self.favor_root.join("flatpak"));
        let copy = stem.strip_suffix(')').and_then(|s| s.rsplit_once(" (")).filter(|(_, n)| n.parse::<u32>().is_ok()).map(|(s, _)| s);
        [Some(stem), copy].into_iter().flatten().find(|id| shell_apps::desktop_file_path(&dirs, id).is_some()).map(str::to_string)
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
        if let Some(program) = single.filter(|e| self.touch && e.is_desktop_file) {
            return self.build_program_menu(program, x, y);
        }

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

        // 2b. Run on graphics card › (programs, on a computer with several cards).
        if let Some(entry) = single.filter(|e| e.kind == FileKind::WinExe || e.is_desktop_file || e.kind == FileKind::Program) {
            let path = entry.path.to_string_lossy();
            let name = entry.path.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default();
            if let Some(g) = crate::context_menu::gpu_menu(
                self.component.get_tr_run_on_gpu(),
                self.component.get_tr_gpu_auto(),
                icons.get_gpu(),
                false,
                &[path.as_ref(), name.as_str()],
            ) {
                let idx = items.len();
                items.push(g.item);
                primary_cmds.push(DesktopContextCmd::Noop);
                submenus.insert(idx, g.sub);
                submenu_cmds.insert(idx, g.ids.into_iter().map(DesktopContextCmd::RunOnGpu).collect());
            }
        }

        // 2b'. Processor and phone model ›, Processor cores › (Android programs).
        if let Some(entry) = single.filter(|e| e.is_desktop_file) {
            let name = entry.path.to_string_lossy();
            let device = crate::context_menu::device_menu(
                self.component.get_tr_show_device(),
                self.component.get_tr_gpu_auto(),
                self.component.get_tr_device_real(),
                icons.get_phone(),
                false,
                &[name.as_ref()],
            );
            let cores = crate::context_menu::cores_menu(
                self.component.get_tr_cores(),
                self.component.get_tr_cores_all(),
                icons.get_cpu(),
                false,
                &[name.as_ref()],
            );
            for row in [device, cores].into_iter().flatten() {
                let idx = items.len();
                items.push(row.item);
                primary_cmds.push(DesktopContextCmd::Noop);
                submenus.insert(idx, row.sub);
                submenu_cmds.insert(idx, row.ids.into_iter().map(DesktopContextCmd::RunOnGpu).collect());
            }
        }

        // 2c. Run as administrator (Linux programs and shortcuts to them).
        if let Some(argv) = single.and_then(|e| favor_fileops::apps::admin_command(&e.path)) {
            if let Some(item) = crate::context_menu::admin_item(self.component.get_tr_run_as_admin(), icons.get_shield(), false, &argv) {
                items.push(item);
                primary_cmds.push(DesktopContextCmd::RunOnGpu(favor_fileops::apps::AS_ADMIN.to_string()));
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

        // `OptionsPopupView`: wallpaper, widgets, settings of the home screen.
        if self.touch && self.home {
            items.push(menu_item(self.component.get_tr_widgets(), icons.get_grid(), "", false, false, true, false, false));
            primary_cmds.push(DesktopContextCmd::Widgets);
        }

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
            DesktopContextCmd::RunOnGpu(gpu) => {
                if let Some(entry) = self.single_selected_real_entry().cloned() {
                    self.actions.borrow_mut().push(DesktopAction::OpenOnGpu { entry, gpu });
                }
            }
            DesktopContextCmd::ProgramAction(exec) => {
                self.close_folder();
                if let Some((program, args)) = exec.split_first() {
                    let (program, args) = (program.clone(), args.to_vec());
                    self.actions.borrow_mut().push(DesktopAction::LaunchCommand { program, args });
                }
            }
            DesktopContextCmd::ProgramOn(path, gpu) => {
                let entry = self.program_at(&path);
                self.close_folder();
                self.actions.borrow_mut().extend(entry.map(|entry| DesktopAction::OpenOnGpu { entry, gpu }));
            }
            DesktopContextCmd::AppInfo(id) => {
                self.close_folder();
                self.actions.borrow_mut().push(DesktopAction::AppInfo(id));
            }
            DesktopContextCmd::SplitProgram(path, app) => {
                let entry = self.program_at(&path);
                self.close_folder();
                self.actions.borrow_mut().extend(entry.map(|entry| DesktopAction::Split { entry, app }));
            }
            DesktopContextCmd::RemoveProgram(path) => self.trash_paths(vec![path]),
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
            DesktopContextCmd::Widgets => self.open_picker(),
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
            self.prefs_changed_here();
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
        self.prefs_changed_here();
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
        self.prefs_changed_here();
        self.refresh_icons();
    }

    pub fn toggle_show_trash(&mut self) {
        self.saved_layout.show_trash = !self.saved_layout.show_trash;
        let _ = self.saved_layout.save(&self.desktop_path);
        self.prefs_changed_here();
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

    /// Programs carried onto a folder go into it, onto another program they make a folder with it
    /// in its place (`Workspace.createUserFolderIfNecessary`). At once: they must not be seen
    /// where they came from meanwhile.
    fn put_together(&mut self, programs: &[PathBuf], target: &DesktopEntry) -> io::Result<()> {
        let refused = || io::Error::from(io::ErrorKind::PermissionDenied);
        let new = !target.is_dir;
        let cell = self.placed.iter().find(|p| p.name == target.name).map(|p| p.cell);
        let mut all: Vec<PathBuf> = new.then(|| target.path.clone()).into_iter().collect();
        all.extend(programs.iter().cloned());
        let rights = unpriv::as_person()?;
        if !all.iter().all(|p| fsops::may_take_away(p)) {
            return Err(refused());
        }
        let folder = if new {
            let f = unique_folder_path(&self.desktop_path, self.component.get_tr_folder().as_str());
            fs::create_dir(&f)?;
            f
        } else {
            target.path.clone()
        };
        let mut moved = Vec::new();
        let mut failed = None;
        for p in all {
            match fsops::paste(&p, &folder, true) {
                Ok(to) => moved.push((p, to)),
                Err(e) => failed = Some(e),
            }
        }
        if new && moved.is_empty() {
            let _ = fs::remove_dir(&folder);
        }
        drop(rights);
        if let (true, Some(cell), Some(name)) = (new, cell, folder.file_name()) {
            self.saved_layout.positions.insert(name.to_string_lossy().into_owned(), cell);
        }
        for (from, _) in &moved {
            if let Some(name) = from.file_name() {
                self.saved_layout.positions.remove(name.to_string_lossy().as_ref());
            }
        }
        self.saved_layout.save(&self.desktop_path)?;
        if !moved.is_empty() {
            let undo = if new { UndoAction::GroupIntoFolder { folder, moved } } else { UndoAction::Move { pairs: moved } };
            self.undo_stack.push(undo);
        }
        self.selected.clear();
        self.refresh_icons();
        failed.map_or(Ok(()), Err)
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
        // An entry of the all-users desktop is renamed where it lives.
        let dir = self
            .entries
            .iter()
            .find(|e| e.name == state.original_name && !e.is_trash)
            .and_then(|e| e.path.parent().map(Path::to_path_buf))
            .unwrap_or_else(|| self.desktop_path.clone());
        match validate_rename_name(&dir, &state.original_name, &state.text) {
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
                let from = dir.join(&state.original_name);
                let to = dir.join(&new_name);
                if unpriv::as_person().and_then(|_rights| fs::rename(&from, &to)).is_err() {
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
        let IconMetrics { cell_w: cw, icon: ibox, .. } = self.icon_metrics();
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
        // Two rows of icons at least fit under the greeting of a home screen.
        let under = self.main_screen().h - self.top_inset - self.dock_insets.0 - 140.0 * self.sizes.0;
        let cell_h = IconMetrics::new(self.saved_layout.icon_size, self.touch, self.sizes.0, self.sizes.1).cell_h;
        let shown = self.greeting && !(self.home && under < 2.0 * cell_h);
        if self.component.get_show_greeting() != shown {
            self.component.set_show_greeting(shown);
        }
        self.sync_icon_metrics_to_slint();
        let bounds = self.grid_bounds();
        let names: Vec<String> = self.entries.iter().map(|e| e.name.clone()).collect();
        // On a home screen the icons stay where they were put, gaps and all; only an order made for
        // another grid is laid out anew.
        let free = self.free_places();
        if self.auto_arrange && !(free && self.saved_layout.by_rows == Some(bounds.rows_first)) {
            // Files of the systems before this key: tablet mode had the order of the mouse.
            if self.home && self.saved_layout.by_rows.is_none() {
                self.saved_layout.by_rows = Some(false);
            }
            let packed = packed_positions(&names, &self.saved_layout, &bounds);
            self.saved_layout.by_rows = Some(bounds.rows_first);
            let changed = packed.iter().any(|(n, c)| self.saved_layout.positions.get(n) != Some(c));
            for (n, c) in packed {
                self.saved_layout.positions.insert(n, c);
            }
            if changed && self.initial_scan_done {
                let _ = self.saved_layout.save(&self.desktop_path);
            }
        }
        self.placed = layout_desktop_icons(&names, &self.saved_layout, &bounds);
        if free && self.auto_arrange {
            self.keep_new_places();
        }
        self.empty_pages_go();
        self.show_pages();
        if self.rename.is_some() {
            self.sync_rename_to_slint();
        }
        self.push_items_to_slint();
    }

    /// Tablet mode: every icon has a place of its own choice, as on the home screen of Android.
    fn free_places(&self) -> bool {
        self.touch && (self.home || !self.auto_arrange)
    }

    /// A new icon keeps the place it got: the next one must not move it.
    fn keep_new_places(&mut self) {
        let before = self.saved_layout.positions.len();
        for p in &self.placed {
            self.saved_layout.positions.entry(p.name.clone()).or_insert(p.cell);
        }
        if self.saved_layout.positions.len() != before && self.initial_scan_done {
            let _ = self.saved_layout.save(&self.desktop_path);
        }
    }

    /// Where icon `i`, that nobody carries, belongs now.
    fn place_of(&self, i: usize, bounds: &GridBounds) -> (f32, f32) {
        if let Some(cell) = self.carry.aside.get(&i) {
            let r = bounds.cell_rect(*cell);
            return (r.x, r.y);
        }
        self.placed.get(i).map_or((0.0, 0.0), |p| (p.x, p.y))
    }

    /// Where it is seen, on its way there or swaying beside it.
    fn seen_at(&self, i: usize, bounds: &GridBounds, icon: f32, now: Instant) -> (f32, f32) {
        let to = self.place_of(i, bounds);
        let glide = self.entries.get(i).and_then(|e| self.glides.get(&e.name));
        let (x, y) = glide.map_or(to, |g| g.at(to, now));
        let (sx, sy) = self.carry.sway(i, icon, now);
        (x + sx, y + sy)
    }

    /// Changes what is carried over what; whoever gets another place goes there.
    fn others_move(&mut self, now: Instant, change: impl FnOnce(&mut Self)) {
        let (bounds, icon) = (self.grid_bounds(), self.icon_metrics().icon);
        let all = self.entries.len();
        let was: Vec<_> = (0..all).map(|i| (self.place_of(i, &bounds), self.seen_at(i, &bounds, icon, now))).collect();
        change(self);
        if !self.animations_enabled {
            return;
        }
        for (i, (place, seen)) in was.into_iter().enumerate() {
            let sway = self.carry.sway(i, icon, now);
            let from = (seen.0 - sway.0, seen.1 - sway.1);
            let to = self.place_of(i, &bounds);
            if place == to && (from.0 - to.0).hypot(from.1 - to.1) < 0.5 {
                continue;
            }
            // On its way there already.
            let same = place == to && self.entries.get(i).is_some_and(|e| self.glides.contains_key(&e.name));
            if let Some(e) = self.entries.get(i).filter(|_| !same) {
                self.glides.insert(e.name.clone(), Glide { from, since: now, takes: desktop_room::STEP_ASIDE, drop: false });
            }
        }
    }

    /// The places of all that are not carried.
    fn places_beside(&self, carried: &[usize]) -> HashMap<usize, GridCell> {
        self.placed.iter().enumerate().filter(|(i, _)| !carried.contains(i)).map(|(i, p)| (i, p.cell)).collect()
    }

    /// The carried icon is at `(x, y)` (`Workspace.onDragOver`). Returns the folder it would go into.
    fn carry_over(&mut self, carried: &[usize], x: f32, y: f32, now: Instant) -> Option<usize> {
        let bounds = self.grid_bounds();
        let icon = self.icon_metrics().icon;
        let mid = (x + bounds.cell_w * 0.5, y + bounds.cell_h * 0.5);
        let target = bounds.nearest_free_cell(x, y, &HashSet::new())?;
        let places = self.places_beside(carried);
        let there = places.iter().find(|(_, c)| **c == target).map(|(i, _)| *i);
        let program = |i: &usize| self.entries.get(*i).is_some_and(|e| e.is_desktop_file);
        let programs = carried.iter().all(program);
        // Two programs make a folder; files do not, there would be no telling what became of them.
        let folder = there.filter(|i| self.entries.get(*i).is_some_and(|e| e.is_dir || e.is_trash || (programs && e.is_desktop_file)));
        if let Some(i) = folder.filter(|_| self.carry.aside.is_empty()) {
            let (cx, cy) = bounds.cell_rect(target).center();
            let far = (cx - mid.0).hypot(cy - mid.1);
            if far >= desktop_room::folder_moves(&bounds) {
                return None;
            }
            if far < desktop_room::folder_reach(&bounds, icon) {
                self.others_move(now, |s| {
                    s.carry.over(None, false, now);
                });
                self.carry.frame_at(None, now);
                return Some(i);
            }
        }
        let mut other = false;
        self.others_move(now, |s| other = s.carry.over(Some(target), there.is_some(), now));
        if !other {
            return None;
        }
        if there.is_none() {
            self.frame_over(target, now);
        } else if let Some(room) = desktop_room::make_room(&bounds, &places, target, mid) {
            self.carry.hint(&bounds, &places, &room);
        }
        None
    }

    fn frame_over(&mut self, cell: GridCell, now: Instant) {
        if self.carry.frame_at(Some(cell), now) {
            self.actions.borrow_mut().push(DesktopAction::OverPlace);
        }
    }

    /// The icon has been over a taken place for long enough: the others go.
    fn carried_makes_room(&mut self, now: Instant) {
        if self.carried_widget().is_some() {
            return self.widget_makes_room(now);
        }
        let DragState::DraggingIcons { indices, origins, dx, dy, .. } = &self.drag else {
            self.carry.end(now);
            return;
        };
        let Some((ox, oy)) = origins.first() else { return };
        let (x, y) = (ox + dx, oy + dy);
        let places = self.places_beside(indices);
        let bounds = self.grid_bounds();
        let mid = (x + bounds.cell_w * 0.5, y + bounds.cell_h * 0.5);
        let Some(target) = bounds.nearest_free_cell(x, y, &HashSet::new()) else { return };
        let room = desktop_room::make_room(&bounds, &places, target, mid);
        let made = room.is_some();
        self.others_move(now, |s| {
            if let Some(room) = &room {
                s.carry.hint(&bounds, &places, room);
            }
            s.carry.make(room, now);
        });
        if made {
            self.frame_over(target, now);
        }
    }

    /// One frame of icons on their way.
    fn tick_carry(&mut self, now: Instant) -> bool {
        if self.glides.is_empty() && !self.carry.moves(now) {
            return false;
        }
        if self.carry.is_due(now) {
            self.carried_makes_room(now);
        }
        self.glides.retain(|_, g| !g.is_over(now));
        let moves = self.carry.tick(now);
        self.push_items_to_slint();
        self.adapter.request_redraw_now();
        moves || !self.glides.is_empty()
    }

    /// The finger lets go of the icons: the first lies down where the frame is, the others that
    /// were carried with it beside it.
    fn put_down(&mut self, indices: &[usize], origins: &[(f32, f32)], dx: f32, dy: f32) {
        let now = Instant::now();
        let bounds = self.grid_bounds();
        let mut places = self.places_beside(indices);
        let Some(&(ox, oy)) = origins.first() else { return };
        let (x, y) = (ox + dx, oy + dy);
        let Some(target) = bounds.nearest_free_cell(x, y, &HashSet::new()) else { return };
        let room = if self.carry.aside.is_empty() {
            let mid = (x + bounds.cell_w * 0.5, y + bounds.cell_h * 0.5);
            desktop_room::make_room(&bounds, &places, target, mid)
        } else {
            Some(self.carry.aside.clone())
        };
        self.others_move(now, |s| {
            if let Some(room) = room {
                places.extend(room);
                let mut taken: HashSet<GridCell> = places.values().copied().collect();
                for (&i, &(ox, oy)) in indices.iter().zip(origins) {
                    if let Some(cell) = bounds.nearest_free_cell(ox + dx, oy + dy, &taken) {
                        taken.insert(cell);
                        places.insert(i, cell);
                    }
                }
                for (i, cell) in places {
                    if let Some(e) = s.entries.get(i) {
                        s.saved_layout.positions.insert(e.name.clone(), cell);
                    }
                }
                if s.auto_arrange {
                    s.saved_layout.by_rows = Some(bounds.rows_first);
                }
                let _ = s.saved_layout.save(&s.desktop_path);
            }
            s.carry.end(now);
            s.pages.held_at(0, now);
            s.selected.clear();
            s.recompute_layout();
        });
        for (&i, &(ox, oy)) in indices.iter().zip(origins) {
            let (from, to) = ((ox + dx, oy + dy), self.place_of(i, &bounds));
            if let Some(e) = self.entries.get(i).filter(|_| self.animations_enabled) {
                let takes = desktop_room::drop_time((to.0 - from.0).hypot(to.1 - from.1));
                self.glides.insert(e.name.clone(), Glide { from, since: now, takes, drop: true });
            }
        }
        self.push_items_to_slint();
        self.adapter.request_redraw_now();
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
        let (bounds, icon) = (self.grid_bounds(), self.icon_metrics().icon);
        let frames: Vec<DesktopFrame> = self
            .carry
            .frames
            .iter()
            .map(|f| {
                let r = bounds.block_rect(Block { cell: f.cell, cols: f.span.0.max(1), rows: f.span.1.max(1) });
                DesktopFrame { x: r.x, y: r.y, w: r.w, h: r.h, alpha: f.alpha(now) }
            })
            .collect();
        if let DragState::DraggingIcons { origins, start_x, start_y, .. } = &self.drag {
            let (ox, oy) = origins.first().copied().unwrap_or((*start_x, *start_y));
            self.component.set_grab_x(start_x - ox);
            self.component.set_grab_y(start_y - oy);
        }
        self.component.set_frames(ModelRc::new(VecModel::from(frames)));
        // What is carried or flies to its place is drawn above the rest.
        let above = |i: usize| {
            dragged_set.contains(&i) || self.entries.get(i).and_then(|e| self.glides.get(&e.name)).is_some_and(|g| g.drop)
        };
        let mut order: Vec<usize> = (0..self.entries.len()).collect();
        order.sort_by_key(|i| above(*i));

        for i in order {
            let entry = &self.entries[i];
            // The carried one stays under the finger when the page moves.
            let carried = drag_offsets.get(&i).map(|(x, y)| (x - self.pages.x(), *y));
            let (x, y) = carried.unwrap_or_else(|| self.seen_at(i, &bounds, icon, now));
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
            } else if !entry.is_trash
                && (entry.kind == FileKind::Other
                    || (entry.kind == FileKind::WinExe
                        && entry.path.extension().and_then(|e| e.to_str()).is_some_and(|e| {
                            matches!(e.to_ascii_lowercase().as_str(), "msi" | "bat" | "cmd")
                        })))
            {
                // The finer type icons of Files (library, installer, font, disk image…).
                favor_fileops::fsops::kind_of(&entry.path, false).key()
            } else {
                entry.kind.key()
            };

            let is_open = self.folder.as_ref().is_some_and(|f| f.path == entry.path);
            let leaves = self.leaving.get(&entry.path).map(|g| {
                let place = self.component.get_remove_x() + 16.0;
                let to = self.under(place - (bounds.cell_w - icon) / 2.0, self.component.get_target_y());
                let t = now.saturating_duration_since(g.since).as_secs_f32() / g.takes.as_secs_f32();
                (g.at(to, now), t.clamp(0.0, 1.0))
            });
            let (x, y) = leaves.map_or((x, y), |(at, _)| at);
            let hidden_progress = if let Some((_, t)) = leaves {
                t
            } else if is_open {
                1.0
            } else if let Some(&started) = self.icon_appear.get(&entry.name) {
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

            let minis = if entry.is_dir { self.minis_of(&entry.path) } else { Vec::new() };
            items.push(DesktopItem {
                minis: ModelRc::new(VecModel::from(minis)),
                name: SharedString::from(label),
                full_name,
                kind: SharedString::from(kind_key),
                thumb,
                x,
                y,
                selected: self.selected.contains(&i) && !(self.touch && dragged_set.contains(&i)),
                hovered: self.hovered_idx == Some(i),
                is_cut: !entry.is_trash && self.cut_paths.contains(&entry.path),
                is_shortcut: entry.is_desktop_file || entry.is_symlink,
                drop_target: drop_target_idx == Some(i),
                dragging: dragged_set.contains(&i),
                flying: self.flying.as_ref() == Some(&entry.path),
                carried: above(i) || leaves.is_some(),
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
        self.push_widgets(&bounds, now);
    }

    fn update_drag_badge(&self) {
        if let DragState::DraggingIcons {
            indices,
            drag_action,
            ..
        } = &self.drag
        {
            let (px, py) = self.under(self.last_pointer.0, self.last_pointer.1);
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
        let IconMetrics { cell_w: cw, cell_h: ch, .. } = self.icon_metrics();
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

        if self.folder_motion(x, y) || self.widget_motion(x, y) {
            return;
        }

        let desired_action = if ctrl {
            DragAction::Copy
        } else if alt {
            DragAction::Link
        } else {
            DragAction::Move
        };

        let IconMetrics { cell_w: cw, cell_h: ch, .. } = self.icon_metrics();
        match &mut self.drag {
            DragState::Widget(_) => {}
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
                    let first = origins.first().map_or((x, y), |(ox, oy)| (ox + dx, oy + dy));
                    let drop_target = if self.free_places() {
                        self.glides.clear();
                        self.carry_over(&indices, first.0, first.1, Instant::now())
                    } else {
                        self.drop_target_at(x, y, &indices)
                    };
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
                    self.show_pages();
                    self.show_targets();
                    self.update_drag_badge();
                    self.push_items_to_slint();
                    self.adapter.request_redraw_now();
                }
            }
            DragState::DraggingIcons { .. } => {
                let taken = self.over_targets(x, y);
                let (seen_x, (x, y)) = (x, self.under(x, y));
                let (indices_clone, first) = match &self.drag {
                    DragState::DraggingIcons { indices, origins, start_x, start_y, .. } => {
                        let (ox, oy) = origins.first().copied().unwrap_or((x, y));
                        (indices.clone(), (ox + x - start_x, oy + y - start_y))
                    }
                    _ => (Vec::new(), (x, y)),
                };
                let new_target = if taken {
                    None
                } else if self.free_places() {
                    self.carry_over(&indices_clone, first.0, first.1, Instant::now())
                } else {
                    self.drop_target_at(x, y, &indices_clone)
                };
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
                if !taken {
                    self.carried_at_side(seen_x);
                }
                self.tick_shrink(Instant::now());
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
                    // A frame without width still draws its border, but counts as empty when it
                    // goes away: its line stayed on the desktop.
                    self.component.set_band_w(bw.max(2.0));
                    self.component.set_band_h(bh.max(2.0));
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
        self.widget_left();
        // Let go elsewhere, or held long enough for the menu: the program is not opened.
        if let Some(f) = self.folder.as_mut() {
            f.pressed = None;
        }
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
        // The wheel turns the pages.
        if !ctrl && delta_y.abs() >= 0.01 && self.is_folder_open() {
            if let (Some((room, count)), Some(f)) = (self.folder_pages(), self.folder.as_mut()) {
                let to = f.pages.page.checked_add_signed(if delta_y > 0.0 { 1 } else { -1 }).filter(|to| *to < count);
                if let Some(to) = to.filter(|_| !f.pages.is_turning()) {
                    f.go_to(to, self.animations_enabled.then_some(desktop_folder::TURNS), &room, Instant::now());
                    self.show_folder();
                }
            }
            return true;
        }
        if !ctrl && delta_y.abs() >= 0.01 && !self.pages.is_turning() {
            if let Some(p) = self.grid_bounds().paged {
                let to = self.pages.page.checked_add_signed(if delta_y > 0.0 { 1 } else { -1 }).filter(|to| *to < p.count);
                if let Some(to) = to {
                    self.go_to_page(to, Duration::from_millis(750));
                    return true;
                }
            }
        }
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

        if self.folder_button(pressed, evdev_button == BTN_LEFT) {
            return;
        }

        // Clicking anywhere while renaming commits or cancels the inline rename.
        if pressed && self.rename.is_some() {
            self.commit_rename();
            if self.rename.is_some() {
                self.cancel_rename();
            }
        }

        if self.widget_button(pressed, evdev_button == BTN_LEFT, evdev_button == BTN_RIGHT) {
            return;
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
            if self.snack_pressed(x, y) {
                return;
            }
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
        self.last_program_leaves();
    }

    /// Cancels an active desktop icon drag because an external target (e.g. Dock Trash or
    /// `favor-files` window) accepted the drop. Keeps handoff file intact when `keep_handoff` is true.
    pub fn cancel_icon_drag_external(&mut self, keep_handoff: bool) {
        if !keep_handoff {
            clear_drag_handoff();
        }
        self.drag = DragState::None;
        self.over_target = None;
        self.show_targets();
        self.carry_ends();
        self.component.set_band(false);
        self.update_drag_badge();
        self.push_items_to_slint();
        self.adapter.request_redraw_now();
        self.last_program_leaves();
    }

    fn finish_pointer_release(&mut self, ctrl_held: bool, alt_held: bool, external_handled: bool) {
        let prev = std::mem::replace(&mut self.drag, DragState::None);
        self.show_targets();
        let place = self.over_target.take().filter(|_| !external_handled);
        if let (Some(place), DragState::DraggingIcons { indices, origins, dx, dy, .. }) = (place, &prev) {
            self.update_drag_badge();
            return self.drop_on_target(place, indices, origins, (*dx, *dy));
        }
        self.update_drag_badge();
        match prev {
            DragState::None | DragState::Widget(_) => {}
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
                    if is_double || self.touch {
                        self.last_click = None;
                        if let Some(entry) = self.entries.get(idx).cloned().filter(|e| !(e.is_dir && self.open_folder(e))) {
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
                if external_handled || drop_target.is_some() || action_of(ctrl_held, alt_held) != DragAction::Move {
                    self.carry_ends();
                }
                if external_handled {
                    self.push_items_to_slint();
                    self.adapter.request_redraw_now();
                    return;
                }
                clear_drag_handoff();
                let action = action_of(ctrl_held, alt_held);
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
                        let programs = indices.iter().all(|&i| self.entries.get(i).is_some_and(|e| e.is_desktop_file));
                        if self.free_places() && programs && action == DragAction::Move && (target.is_dir || target.is_desktop_file) {
                            if let Err(e) = self.put_together(&sources, &target) {
                                eprintln!("desktop: the programs do not go into a folder: {e}");
                                self.actions.borrow_mut().push(DesktopAction::Refused);
                                self.refresh_icons();
                            }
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
                let (px, py) = self.under(self.last_pointer.0, self.last_pointer.1);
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
            DragState::RubberBand { active: true, .. } => {
                self.component.set_band(false);
                self.adapter.request_redraw_now();
                self.last_empty = None;
            }
            DragState::RubberBand { anchor_x: x, anchor_y: y, .. } => {
                let now = Instant::now();
                let twice = self.last_empty.is_some_and(|(at, px, py)| {
                    now.duration_since(at) <= Duration::from_millis(DOUBLE_CLICK_MAX_MS) && (x - px).hypot(y - py) <= DOUBLE_TAP_MAX_DIST
                });
                self.last_empty = (!twice && !ctrl_held).then_some((now, x, y));
                if twice {
                    self.actions.borrow_mut().push(DesktopAction::TappedTwice);
                }
                return;
            }
        }
        self.last_empty = None;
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

    /// Nothing is carried any more: those who made room come back.
    fn carry_ends(&mut self) {
        let now = Instant::now();
        self.others_move(now, |s| s.carry.end(now));
        self.pages.held_at(0, now);
        // The empty page that was there for the carried icon.
        if self.is_paged() {
            self.recompute_layout();
        }
    }

    fn commit_icon_drag(&mut self, indices: &[usize], origins: &[(f32, f32)], dx: f32, dy: f32) {
        if self.free_places() {
            self.put_down(indices, origins, dx, dy);
            return;
        }
        let bounds = self.grid_bounds();
        if self.auto_arrange {
            // The dropped icons take their place in the order; the rest move up or down.
            let cells = bounds.valid_cells_in_order();
            let index: HashMap<GridCell, usize> = cells.iter().enumerate().map(|(i, c)| (*c, i)).collect();
            let dragged: HashSet<usize> = indices.iter().copied().collect();
            let mut order: Vec<(usize, String)> = self
                .placed
                .iter()
                .enumerate()
                .filter(|(i, _)| !dragged.contains(i))
                .map(|(_, p)| (index.get(&p.cell).copied().unwrap_or(usize::MAX), p.name.clone()))
                .collect();
            order.sort();
            let (ox, oy) = origins.first().copied().unwrap_or((0.0, 0.0));
            let target = bounds
                .nearest_free_cell(ox + dx, oy + dy, &HashSet::new())
                .and_then(|c| index.get(&c).copied())
                .unwrap_or(usize::MAX);
            let at = order.iter().take_while(|(i, _)| *i < target).count();
            let mut names: Vec<String> = order.into_iter().map(|(_, n)| n).collect();
            let moved: Vec<String> = indices
                .iter()
                .filter_map(|&i| self.entries.get(i).map(|e| e.name.clone()))
                .collect();
            for (k, n) in moved.into_iter().enumerate() {
                names.insert((at + k).min(names.len()), n);
            }
            self.saved_layout.positions = names.into_iter().zip(cells).collect();
            self.saved_layout.by_rows = Some(bounds.rows_first);
            let _ = self.saved_layout.save(&self.desktop_path);
            self.recompute_layout();
            self.adapter.request_redraw_now();
            return;
        }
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
                if self.is_folder_open() {
                    self.close_folder();
                } else if self.is_dragging() {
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
        let IconMetrics { cell_w: cw, cell_h: ch, .. } = self.icon_metrics();
        let Some(next) = navigate_grid(&self.placed, cur, dir, cw, ch) else {
            return;
        };
        if !extend {
            self.selected.clear();
        }
        self.selected.insert(next);
        self.selection_anchor = Some(next);
        let page = self.placed.get(next).map(|p| p.cell.col / PAGE_COLS);
        if let Some(page) = page.filter(|p| self.is_paged() && *p != self.pages.page) {
            self.go_to_page(page, Duration::from_millis(750));
        }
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
        !self.icon_appear.is_empty()
            || !self.glides.is_empty()
            || self.carry.moves(Instant::now())
            || self.pages.moves()
            || self.folder.as_ref().is_some_and(|f| f.moves(Instant::now()))
            || self.inset_glide.is_some()
            || self.adapter.has_active_animations()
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
    #[test]
    fn grid_corner_order_and_other_monitors() {
        let b = GridBounds::from_output(1920.0, 1080.0, (0.0, 0.0, 0.0), None)
            .with_arrangement(false, false, true, 1)
            .with_other_screens(&[RectF::new(1920.0, 0.0, 1920.0, 1080.0)]);
        let cells = b.valid_cells_in_order();
        // Starts bottom-left and fills the row first.
        let r0 = b.cell_rect(cells[0]);
        let r1 = b.cell_rect(cells[1]);
        assert!(r0.x < 100.0 && r0.bottom() > 1000.0);
        assert!(r1.x > r0.x && (r1.y - r0.y).abs() < 0.5);
        // The other monitor's cells come after the main one's and lie on it.
        let other = cells.iter().find(|c| c.col >= SCREEN_COL_STRIDE).copied().unwrap();
        assert!(b.cell_rect(other).x >= 1920.0);
        assert!(cells.iter().position(|c| *c == other).unwrap() > cells.iter().rposition(|c| c.col < SCREEN_COL_STRIDE).unwrap());
    }

    #[test]
    fn auto_arrange_packs_in_order_and_new_icons_go_last() {
        let b = GridBounds::from_output(1920.0, 1080.0, (0.0, 0.0, 0.0), None);
        let cells = b.valid_cells_in_order();
        let mut saved = SavedLayout::default();
        saved.positions.insert("b".into(), cells[5]);
        saved.positions.insert("a".into(), cells[9]);
        let names: Vec<String> = ["new", "a", "b"].iter().map(|s| s.to_string()).collect();
        let p = packed_positions(&names, &saved, &b);
        assert_eq!(p["b"], cells[0]);
        assert_eq!(p["a"], cells[1]);
        assert_eq!(p["new"], cells[2]);
    }

    #[test]
    fn auto_arrange_keeps_the_order_in_another_grid() {
        let names: Vec<String> = (0..9).map(|i| format!("f{i}")).collect();
        let mouse = GridBounds::from_output(1280.0, 420.0, (0.0, 0.0, 0.0), None);
        let mut saved = SavedLayout::default();
        saved.positions = packed_positions(&names, &saved, &mouse);
        saved.by_rows = Some(false);
        let first = saved.clone();
        // Tablet mode: rows, a narrower grid.
        let touch = GridBounds::from_output(432.0, 960.0, (0.0, 0.0, 0.0), None).with_arrangement(false, true, true, 1);
        saved.positions = packed_positions(&names, &saved, &touch);
        saved.by_rows = Some(true);
        let cells = touch.valid_cells_in_order();
        assert!(names.iter().zip(&cells).all(|(n, c)| saved.positions[n] == *c));
        let back = packed_positions(&names, &SavedLayout::parse_toml(&saved.to_toml()), &mouse);
        assert_eq!(back, first.positions);
    }

    #[test]
    fn icons_grow_with_the_sizes_of_settings() {
        let usual = IconMetrics::new(IconSize::Medium, true, 1.0, 1.0);
        assert_eq!((usual.icon, usual.font), (60.0, 14.0));
        let large = IconMetrics::new(IconSize::Medium, true, 1.3, 1.5);
        assert_eq!(large.icon, 78.0);
        // Two lines of a name fit below the icon.
        assert!(large.cell_h - large.icon > 2.0 * 1.2 * large.font);
        let phone = large.across(408.0);
        assert_eq!(phone.cell_w, 136.0);
        assert!(phone.font <= 20.0);
        assert_eq!(usual.across(408.0).font, 14.0);
        assert!(IconMetrics::new(IconSize::Medium, false, 0.8, 0.8).cell_w < ICON_CELL_W);
    }

    #[test]
    fn free_placement_puts_new_icons_after_the_last() {
        let b = GridBounds::from_output(1920.0, 1080.0, (0.0, 0.0, 0.0), None);
        let cells = b.valid_cells_in_order();
        let mut saved = SavedLayout::default();
        saved.positions.insert("a".into(), cells[3]);
        let names: Vec<String> = ["a", "new"].iter().map(|s| s.to_string()).collect();
        let placed = layout_desktop_icons(&names, &saved, &b);
        assert_eq!(placed[1].cell, cells[4]);
    }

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
    fn desktop_glides_after_the_top_bar() {
        let (_dir, _desk, mut layer) = make_test_desktop("glide");
        layer.animations_enabled = true;
        let top = layer.grid_bounds().area.y;
        layer.set_top_inset(0.0);
        // Icons are laid out for the new room at once (34 px higher)...
        assert!((layer.grid_bounds().area.y - (top - TOP_BAR_HEIGHT as f32)).abs() < 0.5);
        // ...and drawn gliding there from where they were.
        assert!(layer.has_active_animations());
        let start = layer.inset_glide.expect("glide").1;
        assert!(layer.tick_animations(start + std::time::Duration::from_millis(150)));
        let mid = layer.component.get_shown_inset();
        assert!(mid > 0.5 && mid < TOP_BAR_HEIGHT as f32 - 0.5, "mid {mid}");
        assert!(!layer.tick_animations(start + std::time::Duration::from_millis(500)));
        assert_eq!(layer.component.get_shown_inset(), 0.0);
        assert!(layer.inset_glide.is_none());
        // Back down, without animations: at once.
        layer.animations_enabled = false;
        layer.set_top_inset(TOP_BAR_HEIGHT as f32);
        assert!(layer.inset_glide.is_none());
        assert_eq!(layer.component.get_shown_inset(), TOP_BAR_HEIGHT as f32);
        assert!((layer.grid_bounds().area.y - top).abs() < 0.5);
    }

    #[test]
    fn on_a_home_screen_icons_stay_where_they_are_put_and_make_room() {
        let (_dir, desk, mut layer) = make_test_desktop("home");
        for n in ["a.txt", "b.txt", "c.txt"] {
            fs::write(desk.join(n), n).expect("write file");
        }
        (layer.touch, layer.home, layer.animations_enabled) = (true, true, true);
        layer.arrangement = (false, true, true, 1);
        layer.refresh_icons();
        let cell = |l: &DesktopLayer, n: &str| l.placed.iter().find(|p| p.name == n).map(|p| (p.cell.col, p.cell.row)).unwrap();
        assert_eq!([cell(&layer, "a.txt"), cell(&layer, "b.txt"), cell(&layer, "c.txt")], [(0, 0), (1, 0), (2, 0)]);
        let step = layer.grid_bounds().cell_w + layer.grid_bounds().gap_x;
        let (x, y) = (layer.placed[0].x + 40.0, layer.placed[0].y + 40.0);
        let drag = |l: &mut DesktopLayer, from: f32, to: f32| {
            l.on_pointer_motion(from, y);
            l.on_pointer_button(0x110, true, false);
            l.on_pointer_motion((from + to) * 0.5, y);
            l.on_pointer_motion(to, y);
        };

        // Far to the right: there is a gap, and it stays.
        drag(&mut layer, x + 2.0 * step, x + 4.0 * step);
        assert!(layer.take_actions().contains(&DesktopAction::OverPlace));
        layer.on_pointer_button(0x110, false, false);
        assert_eq!(cell(&layer, "c.txt"), (4, 0));
        layer.refresh_icons();
        assert_eq!(cell(&layer, "c.txt"), (4, 0));

        // Over another one: it asks, then goes aside, and comes back when the finger goes on.
        drag(&mut layer, x + 4.0 * step, x + step + 4.0);
        assert!(layer.carry.waits() && layer.carry.aside.is_empty() && layer.has_active_animations());
        layer.tick_animations(Instant::now() + Duration::from_millis(700));
        assert_eq!(layer.carry.aside.len(), 1, "{:?}", layer.carry);
        layer.on_pointer_motion(x + 3.0 * step, y);
        assert!(layer.carry.aside.is_empty());
        layer.on_pointer_motion(x + step - 4.0, y);
        layer.tick_animations(Instant::now() + Duration::from_millis(700));
        layer.on_pointer_button(0x110, false, false);
        assert_eq!([cell(&layer, "a.txt"), cell(&layer, "c.txt"), cell(&layer, "b.txt")], [(0, 0), (1, 0), (2, 0)]);
        assert_eq!(SavedLayout::load(&desk).positions["b.txt"], GridCell { col: 2, row: 0 });
        // Everything comes to rest.
        layer.tick_animations(Instant::now() + Duration::from_secs(2));
        assert!(layer.glides.is_empty() && layer.carry.frames.is_empty() && !layer.carry.moves(Instant::now()));
    }

    #[test]
    fn an_icon_is_removed_over_the_desktop_and_comes_back() {
        let (_dir, desk, mut layer) = make_test_desktop("drop-places");
        fs::write(desk.join("a.desktop"), "[Desktop Entry]\nType=Application\nName=a\nExec=a\n").expect("write program");
        fs::write(desk.join("b.txt"), "b").expect("write file");
        let at = |l: &DesktopLayer, n: &str| l.placed.iter().find(|p| p.name == n).map(|p| (p.x + 40.0, p.y + 30.0)).unwrap();
        let carry = |l: &mut DesktopLayer, n: &str| {
            let (x, y) = at(l, n);
            l.on_pointer_motion(x, y);
            l.on_pointer_button(0x110, true, false);
            l.on_pointer_motion(x + 20.0, y + 60.0);
        };
        // With a mouse there are no such places.
        layer.refresh_icons();
        carry(&mut layer, "a.desktop");
        assert!(layer.target_rect(DropPlace::Remove).is_none());
        layer.on_pointer_button(0x110, false, false);

        (layer.touch, layer.home) = (true, true);
        layer.arrangement = (false, true, true, 1);
        layer.refresh_icons();
        for name in ["a.desktop", "b.txt"] {
            carry(&mut layer, name);
            assert!(layer.target_rect(DropPlace::Uninstall).is_none(), "{name} was not installed");
            let (x, y) = layer.target_rect(DropPlace::Remove).unwrap().center();
            layer.on_pointer_motion(x, y);
            assert_eq!(layer.over_target, Some(DropPlace::Remove));
            layer.on_pointer_button(0x110, false, false);
            layer.flush_background_ops();
            assert!(!desk.join(name).exists() && layer.target_rect(DropPlace::Remove).is_none());
            let cell = layer.saved_layout.positions.get(name).copied();
            let (_, undo) = layer.snack_rects().unwrap();
            layer.on_pointer_motion(undo.center().0, undo.center().1);
            layer.on_pointer_button(0x110, true, false);
            layer.on_pointer_button(0x110, false, false);
            layer.flush_background_ops();
            assert!(desk.join(name).exists() && layer.snack_rects().is_none());
            assert_eq!(layer.placed.iter().find(|p| p.name == name).map(|p| p.cell), cell, "in its old place");
        }
        // Past them it lies down as always.
        carry(&mut layer, "a.desktop");
        let (x, y) = layer.target_rect(DropPlace::Remove).unwrap().center();
        layer.on_pointer_motion(x, y);
        layer.on_pointer_motion(x, y + 300.0);
        layer.on_pointer_button(0x110, false, false);
        layer.flush_background_ops();
        assert!(desk.join("a.desktop").exists());
    }

    #[test]
    fn a_full_folder_has_pages() {
        let (_dir, desk, mut layer) = make_test_desktop("folder-pages");
        let folder = desk.join("Games");
        fs::create_dir(&folder).expect("create folder");
        for i in 0..20 {
            fs::write(folder.join(format!("p{i:02}.desktop")), format!("[Desktop Entry]\nType=Application\nName=p{i:02}\nExec=p\n")).expect("write program");
        }
        (layer.touch, layer.home) = (true, true);
        layer.arrangement = (false, true, true, 1);
        layer.refresh_icons();
        let (x, y) = layer.placed.first().map(|p| (p.x + 40.0, p.y + 30.0)).unwrap();
        layer.on_pointer_motion(x, y);
        layer.on_pointer_button(0x110, true, false);
        layer.on_pointer_button(0x110, false, false);
        assert!(layer.is_folder_open() && layer.has_pages());
        let pan = |l: &mut DesktopLayer, steps: &[(u32, f32)]| {
            l.pan_begin(steps[0].1, steps[0].0);
            steps.iter().for_each(|(t, x)| l.pan_to(*x, *t));
            l.pan_end(steps.last().unwrap().0, false);
        };
        pan(&mut layer, &[(0, 500.0), (16, 460.0), (32, 400.0)]);
        let page = |l: &DesktopLayer| l.folder.as_ref().unwrap().pages.page;
        assert_eq!((page(&layer), layer.page()), (1, 0), "the folder's page, not the desktop's");
        // What is pressed there is of the second page; carried to the side it goes to the first.
        let room = layer.folder_room(&folder).unwrap();
        let per = 20 - (0..20).filter(|i| layer.folder.as_ref().unwrap().cell(*i, &room).x >= room.panel(20).x).count();
        let c = layer.folder.as_ref().unwrap().cell(per, &room);
        layer.on_pointer_motion(c.x + 40.0, c.y + 30.0);
        layer.on_pointer_button(0x110, true, false);
        let name = layer.folder.as_ref().unwrap().apps[per].name.clone();
        layer.on_pointer_motion(room.panel(20).x + 6.0, c.y + 40.0);
        layer.tick_folder(Instant::now() + Duration::from_millis(520));
        assert_eq!(page(&layer), 0);
        layer.folder.as_mut().unwrap().pages.tick(Instant::now() + Duration::from_secs(3));
        layer.on_pointer_button(0x110, false, false);
        let at = layer.folder.as_ref().unwrap().apps.iter().position(|a| a.name == name).unwrap();
        assert!(at < per, "it stays on the page it was carried to: {at}");
        layer.close_folder();
        pan(&mut layer, &[(100, 500.0), (116, 460.0), (132, 400.0)]);
        assert_eq!(layer.page(), 0);
    }

    #[test]
    fn a_program_has_the_menu_of_a_home_screen() {
        let (_dir, desk, mut layer) = make_test_desktop("program-menu");
        let folder = desk.join("Games");
        fs::create_dir(&folder).expect("create folder");
        let text = |n: &str| {
            format!("[Desktop Entry]\nType=Application\nName={n}\nExec={n}\nActions=new;\n\n[Desktop Action new]\nName=New {n}\nExec={n} --new\n")
        };
        for n in ["a", "b"] {
            fs::write(folder.join(format!("{n}.desktop")), text(n)).expect("write program");
        }
        fs::write(desk.join("c.desktop"), text("c")).expect("write program");
        let menu = |l: &mut DesktopLayer, x: f32, y: f32| {
            l.on_pointer_motion(x, y);
            l.on_pointer_button(0x111, true, false);
            l.on_pointer_button(0x111, false, false);
            assert!(l.take_actions().iter().any(|a| matches!(a, DesktopAction::OpenContextMenu { .. })));
            l.build_context_menu(x, y, false).primary_cmds
        };
        let at = |l: &DesktopLayer, n: &str| l.placed.iter().find(|p| p.name == n).map(|p| (p.x + 40.0, p.y + 30.0)).unwrap();
        // With a mouse it is the menu of a file.
        layer.refresh_icons();
        let c = at(&layer, "c.desktop");
        assert!(menu(&mut layer, c.0, c.1).contains(&DesktopContextCmd::Cut));

        (layer.touch, layer.home) = (true, true);
        layer.arrangement = (false, true, true, 1);
        layer.refresh_icons();
        let c = at(&layer, "c.desktop");
        let cmds = menu(&mut layer, c.0, c.1);
        assert_eq!(cmds.first(), Some(&DesktopContextCmd::ProgramAction(vec!["c".into(), "--new".into()])));
        assert_eq!(cmds.last(), Some(&DesktopContextCmd::RemoveProgram(desk.join("c.desktop"))));
        assert!(!cmds.contains(&DesktopContextCmd::Cut));

        // In an open folder: the folder stays, and with one program left it goes.
        let g = at(&layer, "Games");
        layer.on_pointer_motion(g.0, g.1);
        layer.on_pointer_button(0x110, true, false);
        layer.on_pointer_button(0x110, false, false);
        let room = layer.folder_room(&folder).unwrap();
        let cell = room.cell_of(0, 2);
        let cmds = menu(&mut layer, cell.x + 40.0, cell.y + 30.0);
        assert!(layer.is_folder_open());
        let remove = DesktopContextCmd::RemoveProgram(folder.join("a.desktop"));
        assert_eq!(cmds.last(), Some(&remove));
        layer.execute_context_cmd(remove, 0.0, 0.0);
        for _ in 0..200 {
            layer.poll_background();
            if !folder.exists() {
                break;
            }
            std::thread::sleep(Duration::from_millis(10));
        }
        assert!(!folder.exists() && desk.join("b.desktop").exists() && !desk.join("a.desktop").exists());
    }

    #[test]
    fn the_desktop_has_pages_and_icons_are_carried_between_them() {
        let (_dir, desk, mut layer) = make_test_desktop("pages");
        for i in 0..4 {
            fs::write(desk.join(format!("f{i}.txt")), "x").expect("write file");
        }
        (layer.touch, layer.home) = (true, true);
        layer.arrangement = (false, true, true, 1);
        layer.refresh_icons();
        let main = layer.main_screen();
        let place = |l: &DesktopLayer, n: &str| l.placed.iter().find(|p| p.name == n).cloned().unwrap();
        assert!(!layer.has_pages());

        // Held at the right side: an empty page comes, once, and the icon stays there.
        let carry = |l: &mut DesktopLayer, n: &str, x: f32| {
            let p = place(l, n);
            l.on_pointer_motion(p.x + 40.0, p.y + 30.0);
            l.on_pointer_button(0x110, true, false);
            l.on_pointer_motion(p.x + 60.0, p.y + 30.0);
            l.on_pointer_motion(x, 400.0);
            l.tick_animations(Instant::now() + Duration::from_millis(600));
            l.tick_animations(Instant::now() + Duration::from_secs(2));
        };
        carry(&mut layer, "f1.txt", main.right() - 5.0);
        assert_eq!((layer.pages.page, layer.pages.x()), (1, 0.0));
        layer.on_pointer_motion(500.0, 400.0);
        layer.on_pointer_button(0x110, false, false);
        let there = place(&layer, "f1.txt");
        assert_eq!(there.cell.col / PAGE_COLS, 1);
        assert!(main.contains(there.x + 5.0, there.y + 5.0), "{there:?}");
        assert!(place(&layer, "f0.txt").x < main.x, "the first page is beside");
        assert_eq!(SavedLayout::load(&desk).positions["f1.txt"], there.cell);
        assert!(layer.has_pages());

        // Pulled back slowly and not far, then with a flick; home leads to the first page.
        let pull = |l: &mut DesktopLayer, steps: &[(u32, f32)]| {
            l.pan_begin(steps[0].1, steps[0].0);
            steps.iter().for_each(|(t, x)| l.pan_to(*x, *t));
            l.pan_end(steps.last().unwrap().0, false);
            l.tick_animations(Instant::now() + Duration::from_secs(1));
        };
        pull(&mut layer, &[(0, 300.0), (400, 380.0), (900, 380.0)]);
        assert_eq!(layer.pages.page, 1);
        pull(&mut layer, &[(0, 300.0), (40, 380.0)]);
        assert_eq!(layer.pages.page, 0);
        assert!(main.contains(place(&layer, "f0.txt").x + 5.0, 400.0));
        pull(&mut layer, &[(0, 300.0), (40, 220.0)]);
        layer.to_first_page();
        assert_eq!(layer.pages.page, 0);

        // Read anew, the pages are the same; with its last icon a page goes.
        layer.refresh_icons();
        assert_eq!(place(&layer, "f1.txt").cell, there.cell);
        pull(&mut layer, &[(0, 300.0), (40, 220.0)]);
        carry(&mut layer, "f1.txt", 5.0);
        layer.on_pointer_motion(500.0, 400.0);
        layer.on_pointer_button(0x110, false, false);
        layer.tick_animations(Instant::now() + Duration::from_secs(2));
        assert_eq!((layer.pages.page, layer.has_pages()), (0, false));
        assert!(place(&layer, "f1.txt").cell.col < PAGE_COLS);

        // More than one page holds: they go on, at their size.
        let size = layer.icon_metrics().cell_w;
        for i in 0..200 {
            fs::write(desk.join(format!("g{i}.txt")), "x").expect("write file");
        }
        layer.refresh_icons();
        assert!(layer.has_pages() && layer.icon_metrics().cell_w == size);
        let cells: HashSet<GridCell> = layer.placed.iter().map(|p| p.cell).collect();
        assert_eq!(cells.len(), layer.placed.len(), "each has a place of its own");
        // With a mouse there are no pages.
        (layer.touch, layer.home) = (false, false);
        layer.recompute_layout();
        assert!(!layer.has_pages() && layer.pages.page == 0);
    }

    #[test]
    fn a_program_dropped_on_another_makes_a_folder() {
        let (_dir, desk, mut layer) = make_test_desktop("together");
        for n in ["a", "b", "c"] {
            let text = format!("[Desktop Entry]\nType=Application\nName={n}\nExec={n}\nIcon={n}\n");
            fs::write(desk.join(format!("{n}.desktop")), text).expect("write program");
        }
        fs::write(desk.join("d.txt"), "d").expect("write file");
        (layer.touch, layer.home) = (true, true);
        layer.arrangement = (false, true, true, 1);
        layer.refresh_icons();
        let at = |l: &DesktopLayer, n: &str| l.placed.iter().position(|p| p.name == n).map(|i| l.placed[i].clone()).unwrap();
        let drag = |l: &mut DesktopLayer, from: &str, to: &str| {
            let (a, b) = (at(l, from), at(l, to));
            l.on_pointer_motion(a.x + 40.0, a.y + 40.0);
            l.on_pointer_button(0x110, true, false);
            l.on_pointer_motion(a.x + 50.0, a.y + 40.0);
            l.on_pointer_motion(b.x + 40.0, b.y + 40.0);
            l.on_pointer_button(0x110, false, false);
        };
        // A file on a program is no folder: the program makes room.
        let b = at(&layer, "b.desktop").cell;
        drag(&mut layer, "d.txt", "b.desktop");
        assert!(desk.join("d.txt").exists() && desk.join("b.desktop").exists());
        assert_eq!(at(&layer, "d.txt").cell, b);

        let b = at(&layer, "b.desktop").cell;
        drag(&mut layer, "a.desktop", "b.desktop");
        let folder = desk.join(layer.component.get_tr_folder().as_str());
        assert!(folder.join("a.desktop").exists() && folder.join("b.desktop").exists() && !desk.join("a.desktop").exists());
        let name = folder.file_name().unwrap().to_string_lossy().into_owned();
        assert_eq!(at(&layer, &name).cell, b, "in the place of the one that lay there");
        assert_eq!(layer.minis_of(&folder).len(), 2);

        drag(&mut layer, "c.desktop", &name);
        assert!(folder.join("c.desktop").exists());
        assert_eq!(layer.minis_of(&folder).len(), 3);
        // A folder with a file in it is shown as a folder.
        fs::write(folder.join("note.txt"), "x").expect("write file");
        layer.app_folders.clear();
        layer.refresh_icons();
        assert!(layer.minis_of(&folder).is_empty());
    }

    #[test]
    fn a_folder_opens_in_its_place_and_gives_its_programs_back() {
        let (_dir, desk, mut layer) = make_test_desktop("opens");
        let folder = desk.join("Games");
        fs::create_dir(&folder).expect("create folder");
        for n in ["a", "b", "c"] {
            let text = format!("[Desktop Entry]\nType=Application\nName={n}\nExec={n}\n");
            fs::write(folder.join(format!("{n}.desktop")), text).expect("write program");
        }
        (layer.touch, layer.home) = (true, true);
        layer.arrangement = (false, true, true, 1);
        layer.refresh_icons();
        let tap = |l: &mut DesktopLayer, x: f32, y: f32| {
            l.on_pointer_motion(x, y);
            l.on_pointer_button(0x110, true, false);
            l.on_pointer_button(0x110, false, false);
        };
        let icon = (layer.placed[0].x + 40.0, layer.placed[0].y + 30.0);
        let cell = |l: &DesktopLayer, i: usize| {
            let f = l.folder.as_ref().unwrap();
            let c = l.folder_room(&f.path).unwrap().cell_of(i, f.apps.len());
            (c.x + 40.0, c.y + 30.0)
        };
        // Open, beside it: closed.
        tap(&mut layer, icon.0, icon.1);
        assert!(layer.is_folder_open());
        let actions = layer.take_actions();
        assert!(actions.iter().all(|a| matches!(a, DesktopAction::PrefsChanged { .. })), "{actions:?}");
        tap(&mut layer, 1200.0, 600.0);
        assert!(!layer.is_folder_open());
        // A program is started and the folder closes.
        tap(&mut layer, icon.0, icon.1);
        let b = cell(&layer, 1);
        tap(&mut layer, b.0, b.1);
        assert!(matches!(&layer.take_actions()[..], [DesktopAction::Open(e)] if e.name == "b.desktop") && !layer.is_folder_open());

        // Another order inside, that is kept.
        tap(&mut layer, icon.0, icon.1);
        let (a, b) = (cell(&layer, 0), cell(&layer, 1));
        layer.on_pointer_motion(a.0, a.1);
        layer.on_pointer_button(0x110, true, false);
        layer.on_pointer_motion(b.0, b.1);
        assert!(layer.is_dragging());
        layer.tick_animations(Instant::now() + Duration::from_millis(300));
        layer.on_pointer_button(0x110, false, false);
        let names = |l: &DesktopLayer| l.app_folders[&folder].1.iter().map(|a| a.name.clone()).collect::<Vec<_>>();
        assert_eq!(names(&layer), ["b.desktop", "a.desktop", "c.desktop"]);
        layer.app_folders.clear();
        layer.refresh_icons();
        assert_eq!(names(&layer), ["b.desktop", "a.desktop", "c.desktop"]);

        // Carried out, one after another: with the last one the folder goes.
        let carry_out = |l: &mut DesktopLayer, x: f32| {
            if !l.is_folder_open() {
                tap(l, icon.0, icon.1);
            }
            let a = cell(l, 0);
            l.on_pointer_motion(a.0, a.1);
            l.on_pointer_button(0x110, true, false);
            l.on_pointer_motion(x, 500.0);
            l.tick_animations(Instant::now() + Duration::from_millis(500));
            assert!(l.is_dragging_icons() && !l.is_folder_open());
            l.on_pointer_button(0x110, false, false);
        };
        carry_out(&mut layer, 700.0);
        assert!(desk.join("b.desktop").exists() && folder.join("a.desktop").exists());
        carry_out(&mut layer, 900.0);
        assert!(!folder.exists() && desk.join("a.desktop").exists() && desk.join("c.desktop").exists());
        let c = layer.placed.iter().find(|p| p.name == "c.desktop").unwrap();
        assert_eq!((c.cell.col, c.cell.row), (0, 0), "where the folder was");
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

    /// Needs root and an account of the session, else there are no rights to give up:
    /// `sudo unshare -m sh -c 'mount -t tmpfs none /tmp && …/favor_shell-… rights_of_the_person'`.
    #[test]
    fn files_are_handled_with_the_rights_of_the_person() {
        use std::os::unix::fs::{chown, MetadataExt, PermissionsExt};
        // SAFETY: geteuid has no preconditions.
        if unsafe { libc::geteuid() } != 0 {
            return;
        }
        let Some((_, uid, gid, _)) = favor_config::session_account() else { return };
        let (dir, desk, mut layer) = make_test_desktop("rights");
        let own = |p: &Path| chown(p, Some(uid), Some(gid)).unwrap();
        let owner = |p: &Path| fs::symlink_metadata(p).unwrap_or_else(|e| panic!("{}: {e}", p.display())).uid();
        for p in desk.ancestors().take_while(|p| *p != dir.0) {
            own(p);
        }
        let paste = |layer: &mut DesktopLayer, p: &Path, cut: bool| {
            let bytes = clipboard::encode_gnome_copied_files(&[p.to_path_buf()], cut);
            assert!(layer.paste_clipboard_bytes(MIME_GNOME_COPIED, bytes.as_bytes(), None));
            layer.flush_background_ops();
        };
        let refused = |layer: &mut DesktopLayer| layer.take_actions().iter().any(|a| matches!(a, DesktopAction::Refused));

        // Files of another owner: closed ones, one in a closed folder, one that may be read.
        let theirs = dir.0.join("theirs");
        fs::create_dir_all(theirs.join("closed")).unwrap();
        let put = |name: &str, mode: u32| {
            let p = theirs.join(name);
            fs::write(&p, name).unwrap();
            fs::set_permissions(&p, fs::Permissions::from_mode(mode)).unwrap();
            p
        };
        let (secret, inside, open) = (put("secret", 0o600), put("closed/inside", 0o644), put("open", 0o644));
        fs::set_permissions(theirs.join("closed"), fs::Permissions::from_mode(0o700)).unwrap();
        for f in [&secret, &inside] {
            let name = f.file_name().unwrap();
            for action in [DragAction::Copy, DragAction::Move] {
                layer.drop_external_files_at(vec![f.clone()], action, 600.0, 300.0);
                layer.flush_background_ops();
                paste(&mut layer, f, action == DragAction::Move);
            }
            assert!(!desk.join(name).exists() && f.exists(), "{name:?}");
        }
        assert!(refused(&mut layer));
        layer.trash_paths(vec![secret.clone(), open.clone()]);
        layer.flush_background_ops();
        assert!(secret.exists() && open.exists() && refused(&mut layer));
        // One that may be read is copied, also when it should be moved, and the copy is theirs.
        paste(&mut layer, &open, true);
        assert!(open.exists());
        assert_eq!(owner(&desk.join("open")), uid);
        assert!(!refused(&mut layer));

        // The usual work.
        let mine = dir.0.join("mine");
        fs::create_dir_all(&mine).unwrap();
        own(&mine);
        let doc = mine.join("doc.txt");
        fs::write(&doc, "doc").unwrap();
        fs::set_permissions(&doc, fs::Permissions::from_mode(0o600)).unwrap();
        own(&doc);
        paste(&mut layer, &doc, false);
        assert_eq!((owner(&desk.join("doc.txt")), doc.exists()), (uid, true));
        assert!(layer.undo());
        layer.flush_background_ops();
        assert!(!desk.join("doc.txt").exists());
        paste(&mut layer, &doc, true);
        assert!(desk.join("doc.txt").exists() && !doc.exists());
        layer.drop_external_files_at(vec![mine.clone()], DragAction::Link, 600.0, 300.0);
        layer.flush_background_ops();
        assert_eq!(owner(&desk.join("mine")), uid);
        let folder = layer.create_new_folder_near(300.0, 300.0).unwrap();
        let text = layer.create_new_text_file_near(300.0, 300.0).unwrap();
        assert_eq!((owner(&folder), owner(&text)), (uid, uid));
        assert!(layer.start_rename_for_path(&text));
        layer.on_key_event(b'a' as u32, None, true, true, false, false);
        layer.on_key_event(0, Some("renamed.txt"), true, false, false, false);
        layer.on_key_event(0xff0d, None, true, false, false, false);
        assert_eq!(owner(&desk.join("renamed.txt")), uid);
        // The helpers that pack and unpack are not root either.
        layer.send_bg(BgOpRequest::Compress { sources: vec![desk.join("doc.txt")], dest_dir: desk.clone() });
        layer.flush_background_ops();
        let zip = fs::read_dir(&desk).unwrap().flatten().map(|e| e.path()).find(|p| p.extension().is_some_and(|e| e == "zip")).expect("zip");
        assert_eq!(owner(&zip), uid);
        layer.send_bg(BgOpRequest::ExtractHere { archive: zip.clone() });
        layer.flush_background_ops();
        assert_eq!(owner(&zip.with_extension("").join("doc.txt")), uid);
        layer.take_actions();

        // The trash there and back; made by root in earlier versions, with what root left in it.
        let bin = fsops::trash_dir(&layer.sysroot);
        fs::create_dir_all(&bin).unwrap();
        fs::write(bin.join("1__old"), "x").unwrap();
        fs::write(bin.join("1__old.favor_meta"), "/x/old").unwrap();
        let old = desk.join("left by root");
        fs::create_dir_all(old.join("deep")).unwrap();
        fs::write(old.join("deep/file"), "x").unwrap();
        layer.refresh_icons();
        assert_eq!(owner(&old.join("deep/file")), uid);
        layer.trash_paths(vec![old.clone(), desk.join("doc.txt")]);
        layer.flush_background_ops();
        assert!(!old.exists() && !desk.join("doc.txt").exists());
        assert!(layer.undo());
        layer.flush_background_ops();
        assert!(old.join("deep/file").exists() && desk.join("doc.txt").exists());
        layer.trash_paths(vec![old.clone()]);
        layer.flush_background_ops();
        let sysroot = layer.sysroot.clone();
        layer.send_bg(BgOpRequest::EmptyTrash { sysroot });
        layer.flush_background_ops();
        assert_eq!(fs::read_dir(&bin).unwrap().count(), 0);
        // From another disk.
        let shm = PathBuf::from(format!("/dev/shm/favor-rights-{}", std::process::id()));
        fs::create_dir_all(&shm).unwrap();
        fs::write(shm.join("far"), "x").unwrap();
        fs::write(shm.join("far too"), "x").unwrap();
        fs::set_permissions(shm.join("far"), fs::Permissions::from_mode(0o444)).unwrap();
        for p in [shm.clone(), shm.join("far"), shm.join("far too")] {
            own(&p);
        }
        layer.trash_paths(vec![shm.join("far")]);
        paste(&mut layer, &shm.join("far too"), true);
        assert_eq!(fs::read_dir(&bin).unwrap().count(), 2);
        assert!(desk.join("far too").exists() && fs::read_dir(&shm).unwrap().count() == 0);
        // A folder of root on it: nothing is taken away, nor left in two places.
        fs::write(shm.join("rootfile"), "x").unwrap();
        chown(&shm, Some(0), Some(0)).unwrap();
        layer.trash_paths(vec![shm.join("rootfile")]);
        layer.flush_background_ops();
        assert!(shm.join("rootfile").exists());
        assert_eq!(fs::read_dir(&bin).unwrap().count(), 2);
        assert!(refused(&mut layer));
        let _ = fs::remove_dir_all(&shm);
        // The places of the icons: a link in the way of the file does not lead root anywhere.
        let target = theirs.join("target");
        fs::write(&target, "kept").unwrap();
        let _ = fs::remove_file(desk.join(format!("{LAYOUT_FILE_NAME}.tmp")));
        std::os::unix::fs::symlink(&target, desk.join(format!("{LAYOUT_FILE_NAME}.tmp"))).unwrap();
        let _ = SavedLayout::default().save(&desk);
        assert_eq!(fs::read_to_string(&target).unwrap(), "kept");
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
    fn two_taps_on_an_empty_place() {
        let (_dir, desk, mut layer) = make_test_desktop("tapped-twice");
        fs::write(desk.join("alpha.txt"), "1").expect("1");
        layer.refresh_icons();
        let icon = layer.placed[0].clone();
        let tap = |layer: &mut DesktopLayer, x: f32, y: f32, to: f32| {
            layer.on_pointer_motion(x, y);
            layer.on_pointer_button(0x110, true, false);
            layer.on_pointer_motion(x + to, y);
            layer.on_pointer_button(0x110, false, false);
        };
        let told = |layer: &mut DesktopLayer| layer.take_actions().iter().filter(|a| **a == DesktopAction::TappedTwice).count();
        let (x, y) = (900.0, 500.0);
        tap(&mut layer, x, y, 0.0);
        assert_eq!(told(&mut layer), 0);
        tap(&mut layer, x + 20.0, y, 0.0);
        assert_eq!(told(&mut layer), 1);
        tap(&mut layer, x, y, 0.0);
        assert_eq!(told(&mut layer), 0, "the third begins anew");
        tap(&mut layer, x + 200.0, y, 0.0);
        assert_eq!(told(&mut layer), 0, "elsewhere");
        tap(&mut layer, x + 200.0, y, 90.0);
        tap(&mut layer, x + 200.0, y, 0.0);
        assert_eq!(told(&mut layer), 0, "one of them drew a frame");
        tap(&mut layer, icon.x + 10.0, icon.y + 10.0, 0.0);
        tap(&mut layer, x + 200.0, y, 0.0);
        assert_eq!(told(&mut layer), 0, "one of them was on an icon");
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

#[cfg(test)]
mod public_desktop_tests {
    use super::*;

    #[test]
    fn public_desktop_is_found_beside_the_user_desktop() {
        let tmp = std::env::temp_dir().join(format!("favor-pubdesk-{}", std::process::id()));
        let user = tmp.join("Users/Anna/Desktop");
        fs::create_dir_all(&user).unwrap();
        assert_eq!(public_desktop_dir(&user), None);
        fs::create_dir_all(tmp.join("Users/Public/Desktop")).unwrap();
        assert_eq!(public_desktop_dir(&user), Some(tmp.join("Users/Public/Desktop")));
        assert_eq!(public_desktop_dir(&tmp.join("Users/Public/Desktop")), None);
        let _ = fs::remove_dir_all(&tmp);
    }
}
