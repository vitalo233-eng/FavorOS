//! FavorOS Files: Finder + Nautilus inspired file manager in FavorOS style.
//! `favor-files [path]` opens a folder; `favor-files --screenshots <dir>` renders
//! acceptance screenshots (dark & light).

mod apps;
mod archive;
mod batch_rename;
mod clipboard;
mod disks;
mod fsops;
mod incoming;
mod netplaces;
mod ops;
mod phones;
mod quicklook;
mod search;
mod shots;
mod store;
mod thumbs;
mod undo;
mod watch;
mod winmenu;
mod xbel;

use apps::AppEntry;
use favor_fileops::scripts;
use batch_rename::{AddPosition, BatchMode, BatchPreview, BatchRenameSpec, FormatStyle};
use clipboard::DragAction;
use disks::{DiskItem, DiskWatcher};
use favor_sys::netplaces::{
    self as sys_net, Credentials as NetCredentials, MountError, Mounted as NetMounted, NetAddress,
    ParseError as NetParseError,
};
use fsops::{Entry, GroupBy, Kind, Sort, LOC_RECENT, LOC_TAG_PREFIX, LOC_TRASH};
use netplaces::{PasswordStore, RememberMode, StoredPassword, LOC_OTHER_LOCATIONS};
use ops::{ConflictChoice, ConflictInfo, JobControl, JobKind, JobStatus, TransferMode};
use quicklook::QuickLookContent;
use search::{DateFilter, SearchHit, SearchQuery, TypeFilter};
use slint::{Color, ComponentHandle, Image, ModelRc, SharedPixelBuffer, SharedString, VecModel};
use std::cell::RefCell;
use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::rc::Rc;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{mpsc, Arc};
use std::time::{Duration, Instant, SystemTime};
use store::{FolderView, Store, ViewMode, FINDER_TAGS};
use thumbs::{ThumbPayload, ThumbPool};
use favor_fileops::unpriv;
use undo::{TrashedPair, UndoAction, UndoStack};
use watch::DirWatcher;
use favor_sysroot::WinSysroot;

slint::include_modules!();

/// A single visual row in the flattened (optionally grouped & tree-expanded) display list.
#[derive(Clone)]
struct DisplayRow {
    is_group: bool,
    group_title: String,
    group_count: usize,
    entry: Option<Entry>,
    trashed_idx: Option<usize>,
    depth: i32,
    expanded: bool,
    match_prefix: String,
    match_part: String,
    match_suffix: String,
    rel_path: String,
    vx: f32,
    vy: f32,
    vw: f32,
    vh: f32,
    odd: bool,
}

#[derive(Clone)]
struct ClosedTab {
    index: usize,
    history: Vec<PathBuf>,
    pos: usize,
}

/// How many closed tabs can be brought back.
const CLOSED_TABS_MAX: usize = 25;

struct TabState {
    current: PathBuf,
    history: Vec<PathBuf>,
    pos: usize,
    view: FolderView,
    entries: Vec<Entry>,
    trashed: Vec<fsops::Trashed>,
    expanded: HashMap<PathBuf, Vec<Entry>>,
    display_rows: Vec<DisplayRow>,
    selected: HashSet<usize>,
    selection_anchor: Option<usize>,
    selection_focus: Option<usize>,
    grid_cols: usize,
    // Finder type-ahead
    type_ahead: String,
    type_ahead_at: Option<Instant>,
    // Search state per tab
    search_open: bool,
    search_text: String,
    search_type: TypeFilter,
    search_date: DateFilter,
    search_hits: Vec<SearchHit>,
    search_busy: bool,
    // Miller columns state
    miller_chain: Vec<PathBuf>,
    miller_entries: Vec<Vec<Entry>>,
    miller_selected: Vec<Option<usize>>,
    // Gallery active index
    gallery_row: Option<usize>,
    // Viewport metrics
    scroll_y: f32,
    viewport_h: f32,
    viewport_w: f32,
    content_height: f32,
    /// A file to select (and scroll to) once the folder listing arrives — `--select`
    /// ("Show in folder") opens before the background listing finishes.
    pending_select: Option<PathBuf>,
    /// Its folder changed while the tab was in the background: re-read when it is shown.
    stale: bool,
}

impl TabState {
    fn new(start: PathBuf, view: FolderView) -> Self {
        Self {
            history: vec![start.clone()],
            pos: 0,
            current: start,
            view,
            entries: Vec::new(),
            trashed: Vec::new(),
            expanded: HashMap::new(),
            display_rows: Vec::new(),
            selected: HashSet::new(),
            selection_anchor: None,
            selection_focus: None,
            pending_select: None,
            stale: false,
            grid_cols: 1,
            type_ahead: String::new(),
            type_ahead_at: None,
            search_open: false,
            search_text: String::new(),
            search_type: TypeFilter::All,
            search_date: DateFilter::Any,
            search_hits: Vec::new(),
            search_busy: false,
            miller_chain: Vec::new(),
            miller_entries: Vec::new(),
            miller_selected: Vec::new(),
            gallery_row: None,
            scroll_y: 0.0,
            viewport_h: 640.0,
            viewport_w: 960.0,
            content_height: 0.0,
        }
    }

    fn in_trash(&self) -> bool {
        self.current.as_os_str() == LOC_TRASH
    }

    fn in_recent(&self) -> bool {
        self.current.as_os_str() == LOC_RECENT
    }

    fn in_other_locations(&self) -> bool {
        self.current.as_os_str() == LOC_OTHER_LOCATIONS
    }

    fn active_tag(&self) -> Option<&str> {
        self.current
            .to_str()
            .and_then(|s| s.strip_prefix(LOC_TAG_PREFIX))
    }

    fn is_virtual(&self) -> bool {
        self.in_trash()
            || self.in_recent()
            || self.in_other_locations()
            || self.active_tag().is_some()
    }
}

enum NamingMode {
    NewFolder,
    RenameFile(PathBuf),
    RenameBookmark(PathBuf),
}

enum ConfirmAction {
    EmptyTrash,
    DeleteTrashSelected,
    DeleteForever(Vec<PathBuf>),
    TrashProtectedLinuxApps(Vec<PathBuf>),
}

struct PendingConflict {
    tx: mpsc::SyncSender<(ConflictChoice, bool)>,
}

pub(crate) struct AppState {
    /// Tablet mode: rows as large as a finger.
    for_finger: bool,
    sys: WinSysroot,
    home: PathBuf,
    lang: String,
    xbel_path: PathBuf,
    thumb_cache_dir: PathBuf,
    mimeapps_path: PathBuf,
    desktop_dirs: Vec<PathBuf>,
    store: Store,
    tabs: Vec<TabState>,
    /// Closed tabs, newest last: where each was, its history and place in the row (Ctrl+Shift+T).
    closed_tabs: Vec<ClosedTab>,
    /// The selection before "Select by pattern" opened (Cancel brings it back).
    pattern_prev: Option<HashSet<usize>>,
    /// What "Compress" was asked for, until its window is answered.
    pack_pending: Option<(Vec<PathBuf>, PathBuf)>,
    /// A locked archive waiting for its password: the archive and where it unpacks.
    unlock_pending: Option<(PathBuf, Option<PathBuf>)>,
    /// "Copy to…", "Move to…", "Extract to…": what goes, and the folder last chosen for each.
    dest_pick: Option<(DestPick, Vec<PathBuf>)>,
    dest_last: HashMap<DestPick, PathBuf>,
    dest_dir: PathBuf,
    active_tab: usize,
    clipboard: Vec<PathBuf>,
    clip_cut: bool,
    undo_stack: UndoStack,
    show_hidden: bool,
    naming_mode: Option<NamingMode>,
    confirm_action: Option<ConfirmAction>,
    thumbs: HashMap<PathBuf, Image>,
    thumb_pool: Option<ThumbPool>,
    watcher: Option<DirWatcher>,
    _disk_watcher: Option<DiskWatcher>,
    disks_cache: Vec<DiskItem>,
    extra_demo_disks: Vec<DiskItem>,
    // Network places (rclone mount)
    net_runtime_dir: PathBuf,
    net_data_dir: PathBuf,
    net_mounted: Vec<NetMounted>,
    extra_demo_net_mounted: Vec<NetMounted>,
    net_recent: Vec<String>,
    net_passwords: PasswordStore,
    net_pending_addr: Option<NetAddress>,
    net_connect_gen: Arc<AtomicU64>,
    // Background jobs & conflicts
    jobs: Vec<Arc<JobControl>>,
    next_job_id: u64,
    pending_conflict: Option<PendingConflict>,
    // Quick Look
    quicklook_paths: Vec<PathBuf>,
    quicklook_idx: usize,
    quicklook_gen: Arc<AtomicU64>,
    // Properties panel
    props_target: Option<PathBuf>,
    props_mode: u32,
    props_size_gen: Arc<AtomicU64>,
    // Batch rename
    batch_sources: Vec<PathBuf>,
    batch_preview: Option<BatchPreview>,
    // Open With
    open_with_target: Option<PathBuf>,
    open_with_mime: String,
    open_with_default_only: bool,
    open_with_apps: Vec<AppEntry>,
    // Drag & Drop
    drag_sources: Vec<PathBuf>,
    drag_action: DragAction,
    drag_hover: Option<String>,
    /// The files in the hand were named by another program, not chosen in a window of Files.
    drag_foreign: bool,
    /// Files named by other programs that were worked on here: undoing and redoing that has the
    /// rights of the person too.
    foreign: HashSet<PathBuf>,
    incoming: Rc<incoming::Incoming>,
    // Generations & mode
    load_gen: Arc<AtomicU64>,
    search_gen: Arc<AtomicU64>,
    sync_io: bool,
    // Action toast (e.g. "Pin to dock" after "Add to apps menu")
    toast_pin_app_id: Option<String>,
    /// The toast of a finished operation opens this (the folder, or the file to show).
    toast_open: Option<PathBuf>,
    /// An undo or redo is running in the background (the next one waits for it).
    undo_busy: bool,
}

type Shared = Rc<RefCell<AppState>>;

impl AppState {
    fn tab(&self) -> &TabState {
        &self.tabs[self.active_tab]
    }

    fn tab_mut(&mut self) -> &mut TabState {
        &mut self.tabs[self.active_tab]
    }

    fn selected_entries(&self) -> Vec<Entry> {
        let t = self.tab();
        let mut idxs: Vec<usize> = t.selected.iter().copied().collect();
        idxs.sort_unstable();
        idxs.into_iter()
            .filter_map(|i| t.display_rows.get(i).and_then(|r| r.entry.clone()))
            .collect()
    }

    fn selected_paths(&self) -> Vec<PathBuf> {
        let t = self.tab();
        let mut idxs: Vec<usize> = t.selected.iter().copied().collect();
        idxs.sort_unstable();
        idxs.into_iter()
            .filter_map(|i| {
                let row = t.display_rows.get(i)?;
                if let Some(ti) = row.trashed_idx {
                    t.trashed.get(ti).map(|tr| tr.stored.clone())
                } else {
                    row.entry.as_ref().map(|e| e.path.clone())
                }
            })
            .collect()
    }

    fn all_disks(&self) -> Vec<DiskItem> {
        let mut all = self.disks_cache.clone();
        all.extend(self.extra_demo_disks.iter().cloned());
        all
    }

    fn all_net_mounted(&self) -> Vec<NetMounted> {
        let mut all = self.net_mounted.clone();
        all.extend(self.extra_demo_net_mounted.iter().cloned());
        all
    }

    fn find_net_mount_for(&self, path: &Path) -> Option<NetMounted> {
        self.all_net_mounted()
            .into_iter()
            .filter(|m| path.starts_with(&m.mount_point))
            .max_by_key(|m| m.mount_point.as_os_str().len())
    }
}

fn color_from_rgb(rgb: u32) -> Color {
    Color::from_rgb_u8(
        ((rgb >> 16) & 0xFF) as u8,
        ((rgb >> 8) & 0xFF) as u8,
        (rgb & 0xFF) as u8,
    )
}

fn payload_to_image(payload: ThumbPayload) -> Option<Image> {
    match payload {
        ThumbPayload::Rgba {
            width,
            height,
            data,
        } => {
            if width == 0 || height == 0 || data.len() != (width * height * 4) as usize {
                return None;
            }
            Some(Image::from_rgba8(SharedPixelBuffer::clone_from_slice(
                &data, width, height,
            )))
        }
        ThumbPayload::Svg(path) => Image::load_from_path(&path).ok(),
    }
}

fn size_units(ui: &FilesWindow) -> ([String; 5], char) {
    let b = ui.get_t_unit_b().to_string();
    let decimal = if b != "B" { ',' } else { '.' };
    (
        [
            b,
            ui.get_t_unit_kb().to_string(),
            ui.get_t_unit_mb().to_string(),
            ui.get_t_unit_gb().to_string(),
            ui.get_t_unit_tb().to_string(),
        ],
        decimal,
    )
}

fn format_size_ui(ui: &FilesWindow, bytes: u64) -> String {
    let (u, dec) = size_units(ui);
    fsops::human_size_localized(bytes, &[&u[0], &u[1], &u[2], &u[3], &u[4]], dec)
}

fn localize_known_folder(ui: &FilesWindow, name: &str) -> Option<String> {
    match name {
        "Desktop" => Some(ui.get_t_desktop().to_string()),
        "Documents" => Some(ui.get_t_documents().to_string()),
        "Downloads" => Some(ui.get_t_downloads().to_string()),
        "Pictures" => Some(ui.get_t_pictures().to_string()),
        "Music" => Some(ui.get_t_music().to_string()),
        "Videos" => Some(ui.get_t_videos().to_string()),
        // The other folders of a Windows user profile, named as Windows shows them.
        "Contacts" => Some(ui.get_t_contacts().to_string()),
        "Favorites" => Some(ui.get_t_favorites().to_string()),
        "Links" => Some(ui.get_t_links().to_string()),
        "Saved Games" => Some(ui.get_t_saved_games().to_string()),
        "Searches" => Some(ui.get_t_searches().to_string()),
        "3D Objects" => Some(ui.get_t_3d_objects().to_string()),
        _ => None,
    }
}

/// Sorting by name in the home folder follows the names shown (Desktop as «Рабочий стол»), as
/// Explorer does; the loader sorted by the names on disk.
fn sort_home_by_shown_names(ui: &FilesWindow, entries: &mut [Entry], sort: Sort, descending: bool, folders_first: bool) {
    if sort != Sort::Name {
        return;
    }
    let shown = |e: &Entry| if e.is_dir { localize_known_folder(ui, &e.name) } else { None };
    if !entries.iter().any(|e| shown(e).is_some()) {
        return;
    }
    entries.sort_by(|a, b| {
        let dirs = if folders_first { b.is_dir.cmp(&a.is_dir) } else { std::cmp::Ordering::Equal };
        dirs.then_with(|| {
            let (an, bn) = (shown(a).unwrap_or_else(|| a.name.clone()), shown(b).unwrap_or_else(|| b.name.clone()));
            let o = fsops::natural_cmp(&an, &bn);
            if descending { o.reverse() } else { o }
        })
    });
}

fn tag_label(ui: &FilesWindow, id: &str) -> String {
    match id {
        "red" => ui.get_t_tag_red().to_string(),
        "orange" => ui.get_t_tag_orange().to_string(),
        "yellow" => ui.get_t_tag_yellow().to_string(),
        "green" => ui.get_t_tag_green().to_string(),
        "blue" => ui.get_t_tag_blue().to_string(),
        "purple" => ui.get_t_tag_purple().to_string(),
        "gray" => ui.get_t_tag_gray().to_string(),
        _ => ui.get_t_tag_untagged().to_string(),
    }
}

fn group_title(ui: &FilesWindow, key: &str) -> String {
    if let Some(k) = key.strip_prefix("kind:") {
        ui.invoke_kind_name(k.into()).to_string()
    } else if let Some(d) = key.strip_prefix("date:") {
        match d {
            "today" => ui.get_t_date_today().to_string(),
            "yesterday" => ui.get_t_date_yesterday().to_string(),
            "this_week" => ui.get_t_date_this_week().to_string(),
            "last_week" => ui.get_t_date_last_week().to_string(),
            "this_month" => ui.get_t_date_this_month().to_string(),
            "earlier_year" => ui.get_t_date_earlier_year().to_string(),
            "older" => ui.get_t_date_older().to_string(),
            _ => ui.get_t_date_unknown().to_string(),
        }
    } else if let Some(t) = key.strip_prefix("tag:") {
        tag_label(ui, t)
    } else {
        key.to_string()
    }
}

fn location_title(ui: &FilesWindow, st: &AppState, path: &Path) -> String {
    let raw = path.to_string_lossy();
    if raw == LOC_RECENT {
        return ui.get_t_recent().to_string();
    }
    if raw == LOC_TRASH {
        return ui.get_t_trash().to_string();
    }
    if raw == LOC_OTHER_LOCATIONS {
        return ui.get_t_other_locations().to_string();
    }
    if let Some(tag_id) = raw.strip_prefix(LOC_TAG_PREFIX) {
        return tag_label(ui, tag_id);
    }
    if let Some(m) = st.find_net_mount_for(path) {
        if m.mount_point == path {
            return m.title;
        }
    }
    if path == st.sys.drive_c() {
        return ui.get_t_system_drive().to_string();
    }
    if path == st.home {
        return ui.get_t_home().to_string();
    }
    if path.parent() == Some(st.home.as_path()) {
        if let Some(n) = path.file_name().and_then(|x| x.to_str()) {
            if let Some(loc) = localize_known_folder(ui, n) {
                return loc;
            }
        }
    }
    path.file_name()
        .map(|n| n.to_string_lossy().into_owned())
        .unwrap_or_else(|| fsops::display_path(&st.sys, path))
}

fn refresh_disks_cache(st: &mut AppState) {
    st.disks_cache = disks::list_disks(&st.sys);
    st.disks_cache.extend(phones::disk_items());
}

fn refresh_net_mounted(st: &mut AppState) {
    if !st.sync_io {
        st.net_mounted = netplaces::list_mounted_now(&st.net_runtime_dir);
    }
}

fn format_net_parse_error(ui: &FilesWindow, err: &NetParseError) -> String {
    match err {
        NetParseError::Empty => ui.get_t_net_err_empty().to_string(),
        NetParseError::UnsupportedScheme(_) => ui.get_t_net_err_scheme().to_string(),
        NetParseError::MissingHost => ui.get_t_net_err_host().to_string(),
        NetParseError::InvalidPort(_) => ui.get_t_net_err_port().to_string(),
        NetParseError::InvalidFormat(_) => ui.get_t_net_err_format().to_string(),
    }
}

fn format_net_mount_error(ui: &FilesWindow, err: &MountError) -> String {
    match err {
        MountError::AuthFailed(detail) => {
            let base = ui.get_t_net_err_auth().to_string();
            if detail.is_empty() {
                base
            } else {
                format!("{base}\n{detail}")
            }
        }
        MountError::HostUnreachable(detail) => {
            let base = ui.get_t_net_err_unreachable().to_string();
            if detail.is_empty() {
                base
            } else {
                format!("{base}\n{detail}")
            }
        }
        MountError::ShareNotFound(detail) => {
            let base = ui.get_t_net_err_share().to_string();
            if detail.is_empty() {
                base
            } else {
                format!("{base}\n{detail}")
            }
        }
        MountError::ToolMissing(tool) => ui
            .get_t_net_err_tool()
            .to_string()
            .replace("{}", tool),
        MountError::Timeout(detail) => {
            let base = ui.get_t_net_err_timeout().to_string();
            if detail.is_empty() {
                base
            } else {
                format!("{base}\n{detail}")
            }
        }
        MountError::Io(msg) | MountError::Failed(msg) => msg.clone(),
    }
}

fn push_sidebar(ui: &FilesWindow, st: &AppState) {
    let ic = ui.global::<Icons>();
    let favs = vec![
        Place {
            title: ui.get_t_recent(),
            icon: ic.get_time(),
            path: LOC_RECENT.into(),
            is_bookmark: false,
            badge: 0,
        },
        Place {
            title: ui.get_t_desktop(),
            icon: ic.get_desktop_folder(),
            path: st.home.join("Desktop").to_string_lossy().as_ref().into(),
            is_bookmark: false,
            badge: 0,
        },
        Place {
            title: ui.get_t_documents(),
            icon: ic.get_documents(),
            path: st.home.join("Documents").to_string_lossy().as_ref().into(),
            is_bookmark: false,
            badge: 0,
        },
        Place {
            title: ui.get_t_downloads(),
            icon: ic.get_downloads(),
            path: st.home.join("Downloads").to_string_lossy().as_ref().into(),
            is_bookmark: false,
            badge: 0,
        },
        Place {
            title: ui.get_t_pictures(),
            icon: ic.get_pictures(),
            path: st.home.join("Pictures").to_string_lossy().as_ref().into(),
            is_bookmark: false,
            badge: 0,
        },
        Place {
            title: ui.get_t_music(),
            icon: ic.get_music(),
            path: st.home.join("Music").to_string_lossy().as_ref().into(),
            is_bookmark: false,
            badge: 0,
        },
        Place {
            title: ui.get_t_videos(),
            icon: ic.get_videos(),
            path: st.home.join("Videos").to_string_lossy().as_ref().into(),
            is_bookmark: false,
            badge: 0,
        },
    ];
    ui.set_favorites(ModelRc::new(VecModel::from(favs)));

    let bookmarks: Vec<Place> = st
        .store
        .bookmarks
        .iter()
        .map(|b| Place {
            title: b.name.as_str().into(),
            icon: ic.get_bookmark(),
            path: b.path.to_string_lossy().as_ref().into(),
            is_bookmark: true,
            badge: 0,
        })
        .collect();
    ui.set_bookmarks(ModelRc::new(VecModel::from(bookmarks)));

    let drives: Vec<DriveInfo> = st
        .all_disks()
        .into_iter()
        .map(|d| {
            let detail = if d.is_mounted() {
                format!(
                    "{} / {}",
                    format_size_ui(ui, d.free),
                    format_size_ui(ui, d.total)
                )
            } else if d.total > 0 {
                if d.fs_type.is_empty() {
                    format!("{} · {}", format_size_ui(ui, d.total), ui.get_t_unmounted())
                } else {
                    format!("{} · {}", format_size_ui(ui, d.total), d.fs_type)
                }
            } else {
                ui.get_t_unmounted().to_string()
            };
            DriveInfo {
                id: d.id.as_str().into(),
                title: if d.is_system {
                    ui.get_t_system_drive()
                } else {
                    d.label.as_str().into()
                },
                path: d
                    .mount_point
                    .as_ref()
                    .map(|p| p.to_string_lossy().into_owned())
                    .unwrap_or_default()
                    .into(),
                device: d
                    .device
                    .as_ref()
                    .map(|p| p.to_string_lossy().into_owned())
                    .unwrap_or_default()
                    .into(),
                fs_type: d.fs_type.as_str().into(),
                usage: d.usage(),
                detail: detail.into(),
                removable: d.removable,
                mounted: d.is_mounted(),
                is_system: d.is_system,
            }
        })
        .collect();
    ui.set_drives(ModelRc::new(VecModel::from(drives)));

    let all_net = st.all_net_mounted();
    let net_places: Vec<NetPlaceInfo> = all_net
        .iter()
        .map(|m| NetPlaceInfo {
            address: m.address.as_str().into(),
            mount_point: m.mount_point.to_string_lossy().as_ref().into(),
            title: m.title.as_str().into(),
            scheme: netplaces::scheme_key(&m.address).into(),
            badge: netplaces::scheme_badge(&m.address).into(),
        })
        .collect();
    ui.set_net_places(ModelRc::new(VecModel::from(net_places)));

    let recent_servers: Vec<RecentServerInfo> = st
        .net_recent
        .iter()
        .map(|addr| {
            let connected = all_net.iter().any(|m| m.address == *addr);
            RecentServerInfo {
                address: addr.as_str().into(),
                title: netplaces::display_title_for_address(addr).into(),
                scheme: netplaces::scheme_key(addr).into(),
                badge: netplaces::scheme_badge(addr).into(),
                has_saved_creds: st.net_passwords.has_saved(addr),
                connected,
            }
        })
        .collect();
    ui.set_recent_servers(ModelRc::new(VecModel::from(recent_servers)));

    let active_tag = st.tab().active_tag().map(str::to_string);
    let tags: Vec<TagInfo> = FINDER_TAGS
        .iter()
        .map(|(id, rgb)| TagInfo {
            id: (*id).into(),
            label: tag_label(ui, id).into(),
            dot_color: color_from_rgb(*rgb),
            count: st.store.tag_count(id) as i32,
            active: active_tag.as_deref() == Some(*id),
        })
        .collect();
    ui.set_tags(ModelRc::new(VecModel::from(tags)));
    ui.set_trash_count(fsops::trash_count(&st.sys) as i32);

    // Templates from ~/Templates for context menu
    let tpls: Vec<TemplateItem> = fsops::list_templates(&st.home)
        .into_iter()
        .map(|(name, path)| TemplateItem {
            name: name.into(),
            path: path.to_string_lossy().as_ref().into(),
        })
        .collect();
    ui.set_templates(ModelRc::new(VecModel::from(tpls)));
}

fn push_tabs(ui: &FilesWindow, st: &AppState) {
    ui.set_can_reopen_tab(!st.closed_tabs.is_empty());
    let tabs: Vec<TabInfo> = st
        .tabs
        .iter()
        .enumerate()
        .map(|(i, t)| TabInfo {
            title: location_title(ui, st, &t.current).into(),
            path: t.current.to_string_lossy().as_ref().into(),
            active: i == st.active_tab,
        })
        .collect();
    ui.set_tabs(ModelRc::new(VecModel::from(tabs)));
}

fn push_breadcrumbs(ui: &FilesWindow, st: &AppState) {
    let cur = &st.tab().current;
    let raw = cur.to_string_lossy();
    let crumbs: Vec<Breadcrumb> = if raw == LOC_RECENT {
        vec![Breadcrumb {
            label: ui.get_t_recent(),
            path: LOC_RECENT.into(),
            display: LOC_RECENT.into(),
        }]
    } else if raw == LOC_TRASH {
        vec![Breadcrumb {
            label: ui.get_t_trash(),
            path: LOC_TRASH.into(),
            display: LOC_TRASH.into(),
        }]
    } else if raw == LOC_OTHER_LOCATIONS {
        vec![Breadcrumb {
            label: ui.get_t_other_locations(),
            path: LOC_OTHER_LOCATIONS.into(),
            display: LOC_OTHER_LOCATIONS.into(),
        }]
    } else if let Some(tag_id) = raw.strip_prefix(LOC_TAG_PREFIX) {
        vec![Breadcrumb {
            label: tag_label(ui, tag_id).into(),
            path: raw.as_ref().into(),
            display: raw.as_ref().into(),
        }]
    } else if let Some(m) = st.find_net_mount_for(cur) {
        let mut out = vec![Breadcrumb {
            label: m.title.as_str().into(),
            path: m.mount_point.to_string_lossy().as_ref().into(),
            display: m.address.as_str().into(),
        }];
        if let Ok(rel) = cur.strip_prefix(&m.mount_point) {
            let mut acc = m.mount_point.clone();
            for comp in rel.components() {
                let name = comp.as_os_str().to_string_lossy().into_owned();
                acc = acc.join(comp.as_os_str());
                let disp = format!("{}/{}", m.address.trim_end_matches('/'), rel.to_string_lossy());
                out.push(Breadcrumb {
                    label: name.into(),
                    path: acc.to_string_lossy().as_ref().into(),
                    display: disp.into(),
                });
            }
        }
        out
    } else {
        let sys_label = ui.get_t_system_drive().to_string();
        fsops::build_breadcrumbs(&st.sys, &st.home, cur, &sys_label, &|name| {
            localize_known_folder(ui, name)
        })
        .into_iter()
        .map(|b| Breadcrumb {
            label: b.label.into(),
            path: b.path.to_string_lossy().as_ref().into(),
            display: b.display.into(),
        })
        .collect()
    };
    ui.set_breadcrumbs(ModelRc::new(VecModel::from(crumbs)));
    ui.set_location_title(location_title(ui, st, cur).into());
    ui.set_current_place(cur.to_string_lossy().as_ref().into());
}

/// Registers a background operation: it shows in the operations list (and, once it lasts, at
/// the bottom of the sidebar) and its progress is redrawn while it runs.
fn start_job(
    ui: &FilesWindow,
    state: &Shared,
    title: String,
    total: u64,
    kind: JobKind,
    dest: Option<PathBuf>,
) -> std::sync::Arc<JobControl> {
    let ctrl = {
        let mut st = state.borrow_mut();
        st.next_job_id += 1;
        let c = JobControl::new(st.next_job_id, title, total);
        c.set_kind(kind);
        if let Some(d) = dest {
            c.set_dest(d);
        }
        st.jobs.push(c.clone());
        push_jobs(ui, &st);
        c
    };
    if !state.borrow().sync_io {
        let (weak, c) = (ui.as_weak(), ctrl.clone());
        std::thread::spawn(move || {
            let redraw = |weak: &slint::Weak<FilesWindow>| {
                let w = weak.clone();
                let _ = slint::invoke_from_event_loop(move || {
                    if let Some(ui) = w.upgrade() {
                        with_ui_state(|state| push_jobs(&ui, &state.borrow()));
                    }
                });
            };
            while matches!(c.snapshot().status, JobStatus::Running | JobStatus::Paused | JobStatus::WaitingConflict) {
                std::thread::sleep(Duration::from_millis(150));
                redraw(&weak);
            }
            // The finished operation leaves the sidebar after a moment (as in Nautilus).
            std::thread::sleep(JOB_LINGER + Duration::from_millis(100));
            redraw(&weak);
        });
    }
    ctrl
}

/// Slow work on files (to the Trash across drives, deleting big folders, emptying the Trash,
/// restoring, undoing) runs off the window's thread, so the window never waits for the disk; it
/// shows in the operations list, counted in items. `done` runs back on the window's thread.
fn run_file_work<R: Send + 'static>(
    ui: &FilesWindow,
    state: &Shared,
    title: String,
    items: usize,
    work: impl FnOnce(&JobControl) -> R + Send + 'static,
    done: impl FnOnce(&FilesWindow, &Shared, R) + Send + 'static,
) {
    let ctrl = start_job(ui, state, title, items.max(1) as u64, JobKind::Delete, None);
    if state.borrow().sync_io {
        let r = work(&ctrl);
        ctrl.set_status(JobStatus::Done, None);
        done(ui, state, r);
        push_jobs(ui, &state.borrow());
        return;
    }
    let weak = ui.as_weak();
    std::thread::spawn(move || {
        let r = work(&ctrl);
        let _ = slint::invoke_from_event_loop(move || {
            let Some(ui) = weak.upgrade() else { return };
            with_ui_state(|state| {
                ctrl.set_status(JobStatus::Done, None);
                done(&ui, state, r);
                push_jobs(&ui, &state.borrow());
            });
        });
    });
}

/// Undo or redo runs in the background too (undoing a big copy deletes it, a move moves back);
/// one at a time, in order.
fn undo_in_background(ui: &FilesWindow, state: &Shared, redo: bool) {
    let (action, sys) = {
        let mut st = state.borrow_mut();
        if st.undo_busy {
            return;
        }
        let a = if redo { st.undo_stack.pop_for_redo() } else { st.undo_stack.pop_for_undo() };
        let Some(a) = a else { return };
        st.undo_busy = true;
        push_undo_state(ui, &st);
        (a, st.sys.clone())
    };
    let as_person = action.touches(|p| state.borrow().foreign.contains(p));
    let title = if redo { ui.get_t_redoing() } else { ui.get_t_undoing() }.to_string();
    run_file_work(
        ui,
        state,
        title,
        1,
        move |ctrl| {
            if as_person {
                unpriv::open_to_person(&fsops::trash_dir(&sys));
            }
            let r = rights(as_person).and_then(|_rights| if redo { undo::execute_redo(&sys, action) } else { undo::execute_undo(&sys, action) });
            ctrl.add_bytes(1);
            r.map_err(|e| e.to_string())
        },
        move |ui, state, r| {
            {
                let mut st = state.borrow_mut();
                st.undo_busy = false;
                match r {
                    Ok(back) if redo => {
                        st.undo_stack.push_undo_keep_redo(back);
                        ui.set_toast(ui.get_t_redo_done());
                    }
                    Ok(back) => {
                        st.undo_stack.push_redo(back);
                        ui.set_toast(ui.get_t_undo_done());
                    }
                    Err(e) => ui.set_error(e.into()),
                }
                push_undo_state(ui, &st);
            }
            refresh_active_tab(ui, state, false);
        },
    );
}

/// Moves `paths` to the Trash in the background; what went there can be undone.
fn trash_in_background(ui: &FilesWindow, state: &Shared, paths: Vec<PathBuf>) {
    trash_in_background_as(ui, state, paths, false);
}

/// `as_person`: as for [`spawn_transfer_job_as`].
fn trash_in_background_as(ui: &FilesWindow, state: &Shared, paths: Vec<PathBuf>, as_person: bool) {
    if paths.is_empty() {
        return;
    }
    if as_person {
        state.borrow_mut().foreign.extend(paths.iter().cloned());
    }
    let sys = state.borrow().sys.clone();
    let title = ui.get_t_trashing().to_string();
    run_file_work(
        ui,
        state,
        title,
        paths.len(),
        move |ctrl| {
            let mut pairs = Vec::new();
            let mut err = None;
            if as_person {
                unpriv::open_to_person(&fsops::trash_dir(&sys));
            }
            let _rights = match rights(as_person) {
                Ok(rights) => rights,
                Err(e) => return (pairs, Some(e.to_string())),
            };
            for p in paths {
                ctrl.set_detail(p.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default());
                match fsops::to_trash(&sys, &p) {
                    Ok(stored) => pairs.push(TrashedPair { original: p, stored }),
                    Err(e) => err = Some(e.to_string()),
                }
                ctrl.add_bytes(1);
            }
            (pairs, err)
        },
        |ui, state, (pairs, err): (Vec<TrashedPair>, Option<String>)| {
            if !pairs.is_empty() {
                favor_config::sound::play(favor_config::sound::event::DELETED);
                let mut st = state.borrow_mut();
                st.undo_stack.push(UndoAction::Trash { items: pairs });
                push_undo_state(ui, &st);
            }
            refresh_active_tab(ui, state, false);
            if let Some(e) = err {
                ui.set_error(e.into());
            }
        },
    );
}

/// Deletes for good in the background (Shift+Delete, the Trash's own items, emptying it).
fn delete_in_background(ui: &FilesWindow, state: &Shared, what: DeleteWork) {
    let sys = state.borrow().sys.clone();
    let items = match &what {
        DeleteWork::Paths(p) => p.len(),
        DeleteWork::Trashed(t) => t.len(),
        DeleteWork::EmptyTrash => 1,
    };
    let title = ui.get_t_deleting().to_string();
    run_file_work(
        ui,
        state,
        title,
        items,
        move |ctrl| -> Result<(), String> {
            let mut res = Ok(());
            match what {
                DeleteWork::Paths(paths) => {
                    for p in paths {
                        ctrl.set_detail(p.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default());
                        if let Err(e) = fsops::remove_any(&p) {
                            res = Err(e.to_string());
                        }
                        ctrl.add_bytes(1);
                    }
                }
                DeleteWork::Trashed(items) => {
                    for t in items {
                        if let Err(e) = fsops::delete_forever(&t) {
                            res = Err(e.to_string());
                        }
                        ctrl.add_bytes(1);
                    }
                }
                DeleteWork::EmptyTrash => res = fsops::empty_trash(&sys).map_err(|e| e.to_string()),
            }
            res
        },
        |ui, state, res| {
            refresh_active_tab(ui, state, false);
            if let Err(e) = res {
                ui.set_error(e.into());
            }
        },
    );
}

enum DeleteWork {
    Paths(Vec<PathBuf>),
    Trashed(Vec<fsops::Trashed>),
    EmptyTrash,
}

/// How long an operation must run to get a place in the sidebar, and how long it stays there
/// once finished (Nautilus: 2 s / 3 s).
const JOB_SHOW_AFTER: Duration = Duration::from_millis(800);
const JOB_LINGER: Duration = Duration::from_secs(3);

/// A finished operation that took a while (or ended somewhere else than the folder shown) says
/// so, with a button to open the result — Nautilus's toast after a copy.
fn job_done_toast(ui: &FilesWindow, state: &Shared, ctrl: &JobControl) {
    let snap = ctrl.snapshot();
    let Some(dest) = snap.dest.clone() else { return };
    let here = state.borrow().tab().current.clone();
    let dest_dir = if dest.is_dir() { dest.clone() } else { dest.parent().map(Path::to_path_buf).unwrap_or_default() };
    let elsewhere = dest_dir != here;
    if snap.elapsed < JOB_SHOW_AFTER && !elsewhere {
        return;
    }
    let name = dest.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default();
    let tpl = match snap.kind {
        JobKind::Copy => ui.get_t_done_copy(),
        JobKind::Move => ui.get_t_done_move(),
        JobKind::Extract => ui.get_t_done_extract(),
        JobKind::Compress => ui.get_t_done_compress(),
        JobKind::Delete => return,
    };
    ui.set_toast(tpl.replace("{}", &name).into());
    let open = elsewhere || snap.kind == JobKind::Extract;
    if open {
        state.borrow_mut().toast_open = Some(dest);
        ui.set_toast_action_label(ui.get_t_open());
    } else {
        ui.set_toast_action_label(SharedString::new());
    }
    // It goes away by itself unless something else was said since.
    let (weak, text) = (ui.as_weak(), ui.get_toast());
    slint::Timer::single_shot(Duration::from_secs(8), move || {
        if let Some(ui) = weak.upgrade() {
            if ui.get_toast() == text {
                ui.set_toast(SharedString::new());
                ui.set_toast_action_label(SharedString::new());
            }
        }
    });
}

fn push_jobs(ui: &FilesWindow, st: &AppState) {
    let (u, dec) = size_units(ui);
    let u_ref: [&str; 5] = [&u[0], &u[1], &u[2], &u[3], &u[4]];
    let per_sec = ui.get_t_per_sec().to_string();
    let s_u = ui.get_t_sec_short().to_string();
    let m_u = ui.get_t_min_short().to_string();
    let h_u = ui.get_t_hour_short().to_string();
    let eta_tpl = ui.get_t_eta_left().to_string();

    let mut active_count = 0usize;
    let mut sum_done = 0u64;
    let mut sum_total = 0u64;
    let mut ui_jobs = Vec::with_capacity(st.jobs.len());
    let mut sidebar_ids: Vec<usize> = Vec::new();

    for j in &st.jobs {
        let snap = j.snapshot();
        let active = matches!(
            snap.status,
            JobStatus::Running | JobStatus::Paused | JobStatus::WaitingConflict
        );
        if active {
            active_count += 1;
            sum_done = sum_done.saturating_add(snap.done_bytes);
            sum_total = sum_total.saturating_add(snap.total_bytes);
        }
        let speed = ops::format_speed(snap.speed_bps, &u_ref, &per_sec, dec);
        let eta = snap
            .eta_secs
            .map(|s| eta_tpl.replace("{}", &ops::format_eta(s, &s_u, &m_u, &h_u)))
            .unwrap_or_default();
        // Deleting, restoring and undoing count items, not bytes, and have no speed.
        let counted = snap.kind == JobKind::Delete;
        let (speed, eta) = if counted { (String::new(), String::new()) } else { (speed, eta) };
        let size_progress = if counted {
            if snap.total_bytes > 1 { format!("{} / {}", snap.done_bytes, snap.total_bytes) } else { String::new() }
        } else {
            format!(
                "{} / {}",
                fsops::human_size_localized(snap.done_bytes, &u_ref, dec),
                fsops::human_size_localized(snap.total_bytes, &u_ref, dec)
            )
        };
        let kind = match snap.kind {
            JobKind::Copy => 0,
            JobKind::Move => 1,
            JobKind::Extract => 2,
            JobKind::Compress => 3,
            JobKind::Delete => 4,
        };
        let failed = matches!(snap.status, JobStatus::Failed);
        let in_sidebar = snap.elapsed >= JOB_SHOW_AFTER
            && snap.finished_ago.is_none_or(|t| t < if failed { JOB_LINGER * 3 } else { JOB_LINGER })
            && snap.status != JobStatus::Cancelled;
        if in_sidebar {
            sidebar_ids.push(ui_jobs.len());
        }
        ui_jobs.push(JobUi {
            kind,
            indeterminate: active && snap.done_bytes == 0,
            id: snap.id as i32,
            title: snap.title.into(),
            detail: snap.detail.into(),
            progress: snap.progress,
            speed: speed.into(),
            eta: eta.into(),
            size_progress: size_progress.into(),
            paused: snap.status == JobStatus::Paused,
            done: snap.status == JobStatus::Done,
            failed: matches!(snap.status, JobStatus::Failed | JobStatus::Cancelled),
            error: snap.error.unwrap_or_default().into(),
        });
    }

    let overall = if active_count > 0 && sum_total > 0 {
        (sum_done as f64 / sum_total as f64).clamp(0.0, 1.0) as f32
    } else if !ui_jobs.is_empty() {
        1.0
    } else {
        0.0
    };

    ui.set_jobs_count(if active_count > 0 {
        active_count as i32
    } else {
        ui_jobs.len() as i32
    });
    ui.set_jobs_active(active_count > 0);
    ui.set_jobs_progress(overall);
    // Newest first, at most three; the rest are behind "N more operations…".
    const SIDEBAR_MAX: usize = 3;
    let shown: Vec<JobUi> = sidebar_ids.iter().rev().take(SIDEBAR_MAX).map(|&i| ui_jobs[i].clone()).collect();
    ui.set_jobs_more(sidebar_ids.len().saturating_sub(SIDEBAR_MAX) as i32);
    ui.set_sidebar_jobs(ModelRc::new(VecModel::from(shown)));
    ui.set_jobs(ModelRc::new(VecModel::from(ui_jobs)));
}

fn push_undo_state(ui: &FilesWindow, st: &AppState) {
    ui.set_can_undo(st.undo_stack.can_undo());
    ui.set_can_redo(st.undo_stack.can_redo());
    ui.set_undo_label(st.undo_stack.peek_undo_kind().unwrap_or("").into());
    ui.set_redo_label(st.undo_stack.peek_redo_kind().unwrap_or("").into());
}

fn rebuild_display_rows(ui: &FilesWindow, st: &mut AppState) {
    let t = &mut st.tabs[st.active_tab];
    let mut rows = Vec::new();

    if t.search_open
        && (!t.search_text.trim().is_empty()
            || t.search_type != TypeFilter::All
            || t.search_date != DateFilter::Any)
    {
        for (i, hit) in t.search_hits.iter().enumerate() {
            rows.push(DisplayRow {
                is_group: false,
                group_title: String::new(),
                group_count: 0,
                entry: Some(hit.entry.clone()),
                trashed_idx: None,
                depth: 0,
                expanded: false,
                match_prefix: hit.match_prefix.clone(),
                match_part: hit.match_part.clone(),
                match_suffix: hit.match_suffix.clone(),
                rel_path: hit.rel_parent.clone(),
                vx: 0.0,
                vy: 0.0,
                vw: 0.0,
                vh: 0.0,
                odd: i % 2 == 1,
            });
        }
    } else if t.in_trash() {
        for (i, tr) in t.trashed.iter().enumerate() {
            let kind = fsops::kind_of(Path::new(&tr.name), tr.is_dir);
            let entry = Entry {
                name: tr.name.clone(),
                path: tr.stored.clone(),
                is_dir: tr.is_dir,
                size: tr.size,
                modified: tr.deleted,
                created: None,
                mode: 0,
                uid: 0,
                gid: 0,
                kind,
                hidden: false,
            };
            rows.push(DisplayRow {
                is_group: false,
                group_title: String::new(),
                group_count: 0,
                entry: Some(entry),
                trashed_idx: Some(i),
                depth: 0,
                expanded: false,
                match_prefix: String::new(),
                match_part: String::new(),
                match_suffix: String::new(),
                rel_path: fsops::display_path(&st.sys, &tr.original),
                vx: 0.0,
                vy: 0.0,
                vw: 0.0,
                vh: 0.0,
                odd: i % 2 == 1,
            });
        }
    } else {
        let store_ref = &st.store;
        let groups = fsops::group_entries(&t.entries, t.view.group_by, SystemTime::now(), |p| {
            store_ref.tags_for(p)
        });
        let show_headers = t.view.group_by != GroupBy::None;
        let is_list = t.view.mode == ViewMode::List;
        let mut odd_counter = 0usize;

        for g in groups {
            if show_headers {
                rows.push(DisplayRow {
                    is_group: true,
                    group_title: group_title(ui, &g.key),
                    group_count: g.indices.len(),
                    entry: None,
                    trashed_idx: None,
                    depth: 0,
                    expanded: false,
                    match_prefix: String::new(),
                    match_part: String::new(),
                    match_suffix: String::new(),
                    rel_path: String::new(),
                    vx: 0.0,
                    vy: 0.0,
                    vw: 0.0,
                    vh: 0.0,
                    odd: false,
                });
            }
            for idx in g.indices {
                if let Some(entry) = t.entries.get(idx).cloned() {
                    let is_exp = is_list && entry.is_dir && t.expanded.contains_key(&entry.path);
                    let rel = if t.in_recent() || t.active_tag().is_some() {
                        entry
                            .path
                            .parent()
                            .map(|p| fsops::display_path(&st.sys, p))
                            .unwrap_or_default()
                    } else {
                        String::new()
                    };
                    rows.push(DisplayRow {
                        is_group: false,
                        group_title: String::new(),
                        group_count: 0,
                        entry: Some(entry.clone()),
                        trashed_idx: None,
                        depth: 0,
                        expanded: is_exp,
                        match_prefix: String::new(),
                        match_part: String::new(),
                        match_suffix: String::new(),
                        rel_path: rel,
                        vx: 0.0,
                        vy: 0.0,
                        vw: 0.0,
                        vh: 0.0,
                        odd: odd_counter % 2 == 1,
                    });
                    odd_counter += 1;
                    if is_exp {
                        append_expanded_children(
                            &entry.path,
                            1,
                            &t.expanded,
                            &mut rows,
                            &mut odd_counter,
                        );
                    }
                }
            }
        }
    }

    t.display_rows = rows;
    layout_virtual_rows(st);
}

fn append_expanded_children(
    parent: &Path,
    depth: i32,
    expanded: &HashMap<PathBuf, Vec<Entry>>,
    rows: &mut Vec<DisplayRow>,
    odd_counter: &mut usize,
) {
    if depth > 6 {
        return;
    }
    let Some(children) = expanded.get(parent) else {
        return;
    };
    for child in children {
        let is_exp = child.is_dir && expanded.contains_key(&child.path);
        rows.push(DisplayRow {
            is_group: false,
            group_title: String::new(),
            group_count: 0,
            entry: Some(child.clone()),
            trashed_idx: None,
            depth,
            expanded: is_exp,
            match_prefix: String::new(),
            match_part: String::new(),
            match_suffix: String::new(),
            rel_path: String::new(),
            vx: 0.0,
            vy: 0.0,
            vw: 0.0,
            vh: 0.0,
            odd: *odd_counter % 2 == 1,
        });
        *odd_counter += 1;
        if is_exp {
            append_expanded_children(&child.path, depth + 1, expanded, rows, odd_counter);
        }
    }
}

fn layout_virtual_rows(st: &mut AppState) {
    let t = &mut st.tabs[st.active_tab];
    let vw = t.viewport_w.max(320.0);
    let finger = if st.for_finger { 52.0 } else { 0.0 };

    match t.view.mode {
        ViewMode::Icons => {
            let pad = 12.0f32;
            let gap = 8.0f32;
            let icon = t.view.icon_size as f32;
            let tile_w = (icon + 38.0).max(106.0);
            let tile_h = icon + if t.search_open || t.in_trash() { 66.0 } else { 54.0 };
            let usable = (vw - pad * 2.0).max(tile_w);
            let cols = ((usable + gap) / (tile_w + gap)).floor().max(1.0) as usize;
            let actual_tile_w =
                ((usable - gap * (cols as f32 - 1.0)) / cols as f32).min(tile_w + 18.0);
            t.grid_cols = cols;

            let mut y = pad;
            let mut col = 0usize;
            let mut in_row = false;
            for r in &mut t.display_rows {
                if r.is_group {
                    if in_row {
                        y += tile_h + gap;
                        col = 0;
                        in_row = false;
                    }
                    r.vx = pad;
                    r.vy = y;
                    r.vw = usable;
                    r.vh = 32.0;
                    y += 36.0;
                } else {
                    r.vx = pad + col as f32 * (actual_tile_w + gap);
                    r.vy = y;
                    r.vw = actual_tile_w;
                    r.vh = tile_h;
                    in_row = true;
                    col += 1;
                    if col >= cols {
                        col = 0;
                        y += tile_h + gap;
                        in_row = false;
                    }
                }
            }
            if in_row {
                y += tile_h + gap;
            }
            t.content_height = y + pad;
        }
        ViewMode::List => {
            t.grid_cols = 1;
            let row_h = if t.search_open || t.in_trash() { 44.0 } else { 32.0f32 }.max(finger);
            let mut y = 6.0f32;
            for r in &mut t.display_rows {
                if r.is_group {
                    r.vx = 0.0;
                    r.vy = y;
                    r.vw = vw;
                    r.vh = 30.0;
                    y += 32.0;
                } else {
                    r.vx = 0.0;
                    r.vy = y;
                    r.vw = vw;
                    r.vh = row_h;
                    y += row_h + 1.0;
                }
            }
            t.content_height = y + 12.0;
        }
        ViewMode::Columns | ViewMode::Gallery => {
            t.grid_cols = 1;
            t.content_height = 0.0;
        }
    }
}

fn tag_dots_for(store: &Store, path: &Path) -> (Color, Color, Color, i32) {
    let tags = store.tags_for(path);
    let c = |idx: usize| -> Color {
        tags.get(idx)
            .map(|id| color_from_rgb(store::tag_color_rgb(id)))
            .unwrap_or(Color::from_argb_u8(0, 0, 0, 0))
    };
    (c(0), c(1), c(2), tags.len().min(3) as i32)
}

thread_local! {
    /// The views' item models, updated row by row: replacing them on every change (a click
    /// selecting a file, a thumbnail arriving) recreated the items between the two clicks of a
    /// double-click, so folders did not open.
    static VISIBLE_ITEMS: std::rc::Rc<VecModel<Item>> = std::rc::Rc::new(VecModel::default());
    static GALLERY_ITEMS: std::rc::Rc<VecModel<Item>> = std::rc::Rc::new(VecModel::default());
}

/// Fills a view model in place, binding it to the window property first if it is not yet.
fn update_rows<T: Clone + PartialEq + 'static>(
    model: &'static std::thread::LocalKey<std::rc::Rc<VecModel<T>>>,
    rows: Vec<T>,
    current: ModelRc<T>,
    bind: impl FnOnce(ModelRc<T>),
) {
    use slint::Model;
    model.with(|m| {
        let ours = ModelRc::from(m.clone());
        if current != ours {
            bind(ours);
        }
        if m.row_count() != rows.len() {
            m.set_vec(rows);
            return;
        }
        for (i, r) in rows.into_iter().enumerate() {
            if m.row_data(i).as_ref() != Some(&r) {
                m.set_row_data(i, r);
            }
        }
    });
}

fn row_to_slint_item(
    ui: &FilesWindow,
    st: &AppState,
    index: usize,
    r: &DisplayRow,
    cut_set: &HashSet<PathBuf>,
    in_home: bool,
) -> Item {
    if r.is_group {
        return Item {
            index: index as i32,
            is_group: true,
            group_title: r.group_title.as_str().into(),
            group_count: r.group_count as i32,
            vx: r.vx,
            vy: r.vy,
            vw: r.vw,
            vh: r.vh,
            ..Default::default()
        };
    }
    let Some(ref e) = r.entry else {
        return Item::default();
    };
    let display_name = if in_home && e.is_dir && r.depth == 0 {
        localize_known_folder(ui, &e.name).unwrap_or_else(|| e.name.clone())
    } else {
        e.name.clone()
    };
    let (tag1, tag2, tag3, tag_count) = tag_dots_for(&st.store, &e.path);
    let thumb = st.thumbs.get(&e.path).cloned().unwrap_or_default();
    let tab = st.tab();

    Item {
        index: index as i32,
        is_group: false,
        group_title: SharedString::new(),
        group_count: 0,
        name: display_name.into(),
        path: e.path.to_string_lossy().as_ref().into(),
        kind: e.kind.key().into(),
        is_dir: e.is_dir,
        size_text: if e.is_dir {
            SharedString::new()
        } else {
            format_size_ui(ui, e.size).into()
        },
        modified: e
            .modified
            .map(fsops::format_time)
            .unwrap_or_default()
            .into(),
        created: e
            .created
            .map(fsops::format_time)
            .unwrap_or_default()
            .into(),
        perms: if e.mode != 0 {
            fsops::format_mode(e.mode, e.is_dir).into()
        } else {
            SharedString::new()
        },
        owner: if e.mode != 0 {
            fsops::owner_name(e.uid).into()
        } else {
            SharedString::new()
        },
        thumb,
        selected: tab.selected.contains(&index),
        focused: tab.selection_focus == Some(index),
        cut: cut_set.contains(&e.path),
        depth: r.depth,
        expanded: r.expanded,
        match_prefix: r.match_prefix.as_str().into(),
        match_part: r.match_part.as_str().into(),
        match_suffix: r.match_suffix.as_str().into(),
        rel_path: r.rel_path.as_str().into(),
        tag1,
        tag2,
        tag3,
        tag_count,
        vx: r.vx,
        vy: r.vy,
        vw: r.vw,
        vh: r.vh,
        odd: r.odd,
    }
}

fn push_viewport(ui: &FilesWindow, st: &mut AppState) {
    let mode = st.tab().view.mode;
    let total_items = st
        .tab()
        .display_rows
        .iter()
        .filter(|r| !r.is_group)
        .count();
    ui.set_total_items(total_items as i32);
    ui.set_is_empty(total_items == 0);
    ui.set_virtual_content_height(st.tab().content_height);

    let cut_set: HashSet<PathBuf> = if st.clip_cut {
        st.clipboard.iter().cloned().collect()
    } else {
        HashSet::new()
    };
    let in_home = st.tab().current == st.home;

    match mode {
        ViewMode::Icons | ViewMode::List => {
            let tab = st.tab();
            let top = (tab.scroll_y - 340.0).max(0.0);
            let bottom = tab.scroll_y + tab.viewport_h + 340.0;
            let start = tab.display_rows.partition_point(|r| r.vy + r.vh < top);
            let mut visible = Vec::with_capacity(64);
            let mut need_thumbs: Vec<(PathBuf, Kind)> = Vec::new();

            for (i, r) in tab.display_rows.iter().enumerate().skip(start) {
                if r.vy > bottom {
                    break;
                }
                if let Some(ref e) = r.entry {
                    if !st.thumbs.contains_key(&e.path) {
                        need_thumbs.push((e.path.clone(), e.kind));
                    }
                }
                visible.push(row_to_slint_item(ui, st, i, r, &cut_set, in_home));
            }
            update_rows(&VISIBLE_ITEMS, visible, ui.get_visible_items(), |m| ui.set_visible_items(m));
            request_thumbs(st, need_thumbs);
        }
        ViewMode::Columns => push_miller_columns(ui, st),
        ViewMode::Gallery => push_gallery(ui, st, &cut_set, in_home),
    }

    push_status_bar(ui, st);
    push_undo_state(ui, st);
}

fn request_thumbs(st: &mut AppState, items: Vec<(PathBuf, Kind)>) {
    if items.is_empty() {
        return;
    }
    if st.sync_io {
        for (path, kind) in items.into_iter().take(40) {
            if st.thumbs.contains_key(&path) {
                continue;
            }
            if let Some(payload) = thumbs::load_or_generate(&st.thumb_cache_dir, &path, kind) {
                if let Some(img) = payload_to_image(payload) {
                    st.thumbs.insert(path, img);
                }
            }
        }
    } else if let Some(ref pool) = st.thumb_pool {
        for (path, kind) in items {
            pool.request(path, kind);
        }
    }
}

fn build_preview_info(ui: &FilesWindow, st: &mut AppState, entry: Option<&Entry>) -> PreviewInfo {
    let Some(e) = entry else {
        return PreviewInfo::default();
    };
    if !st.thumbs.contains_key(&e.path) {
        request_thumbs(st, vec![(e.path.clone(), e.kind)]);
    }
    let thumb = st.thumbs.get(&e.path).cloned().unwrap_or_default();
    let snippet = if matches!(e.kind, Kind::Text | Kind::Code) {
        thumbs::read_text_snippet(&e.path, 4096).unwrap_or_default()
    } else {
        String::new()
    };
    let (tag1, tag2, tag3, tag_count) = tag_dots_for(&st.store, &e.path);
    PreviewInfo {
        has_item: true,
        name: e.name.as_str().into(),
        path: e.path.to_string_lossy().as_ref().into(),
        kind: e.kind.key().into(),
        is_dir: e.is_dir,
        size_text: if e.is_dir {
            SharedString::new()
        } else {
            format_size_ui(ui, e.size).into()
        },
        modified: e
            .modified
            .map(fsops::format_time)
            .unwrap_or_default()
            .into(),
        created: e
            .created
            .map(fsops::format_time)
            .unwrap_or_default()
            .into(),
        perms: if e.mode != 0 {
            fsops::format_mode(e.mode, e.is_dir).into()
        } else {
            SharedString::new()
        },
        owner: if e.mode != 0 {
            fsops::owner_name(e.uid).into()
        } else {
            SharedString::new()
        },
        thumb,
        text_snippet: snippet.into(),
        tag1,
        tag2,
        tag3,
        tag_count,
    }
}

fn rebuild_miller_columns(st: &mut AppState) {
    let cur = st.tab().current.clone();
    let show_hidden = st.show_hidden;
    let sort = st.tab().view.sort;
    let desc = st.tab().view.descending;
    let ff = st.tab().view.folders_first;
    let drive_c = st.sys.drive_c();

    if st.tab().is_virtual() {
        let entries = st.tab().entries.clone();
        let tab = st.tab_mut();
        tab.miller_chain = vec![cur];
        tab.miller_entries = vec![entries];
        tab.miller_selected = vec![None];
        return;
    }

    let anchor = if cur.starts_with(&st.home) {
        st.home.clone()
    } else if cur.starts_with(&drive_c) {
        drive_c.clone()
    } else {
        PathBuf::from("/")
    };

    let mut chain = vec![anchor.clone()];
    if let Ok(rel) = cur.strip_prefix(&anchor) {
        let mut acc = anchor;
        for comp in rel.components() {
            acc = acc.join(comp.as_os_str());
            chain.push(acc.clone());
        }
    }

    let mut cols_entries = Vec::with_capacity(chain.len());
    let mut cols_sel = Vec::with_capacity(chain.len());
    for (i, dir) in chain.iter().enumerate() {
        let list =
            fsops::list_with_sysroot(dir, Some(&drive_c), show_hidden, sort, desc, ff)
                .unwrap_or_default();
        let sel = if i + 1 < chain.len() {
            let next_dir = &chain[i + 1];
            list.iter().position(|e| e.path == *next_dir)
        } else {
            None
        };
        cols_entries.push(list);
        cols_sel.push(sel);
    }

    let tab = st.tab_mut();
    tab.miller_chain = chain;
    tab.miller_entries = cols_entries;
    tab.miller_selected = cols_sel;
}

fn push_miller_columns(ui: &FilesWindow, st: &mut AppState) {
    update_watcher(st);
    let home = st.home.clone();
    let cols_data: Vec<ColumnData> = st
        .tab()
        .miller_chain
        .iter()
        .enumerate()
        .map(|(ci, dir)| {
            let title = location_title(ui, st, dir);
            let sel = st.tab().miller_selected.get(ci).copied().flatten();
            let in_home = *dir == home;
            let items: Vec<ColumnItem> = st
                .tab()
                .miller_entries
                .get(ci)
                .into_iter()
                .flatten()
                .enumerate()
                .map(|(ii, e)| {
                    let (tag1, tag2, _, tag_count) = tag_dots_for(&st.store, &e.path);
                    let name = if in_home && e.is_dir {
                        localize_known_folder(ui, &e.name).unwrap_or_else(|| e.name.clone())
                    } else {
                        e.name.clone()
                    };
                    ColumnItem {
                        name: name.into(),
                        path: e.path.to_string_lossy().as_ref().into(),
                        kind: e.kind.key().into(),
                        is_dir: e.is_dir,
                        selected: sel == Some(ii),
                        tag1,
                        tag2,
                        tag_count,
                    }
                })
                .collect();
            ColumnData {
                title: title.into(),
                path: dir.to_string_lossy().as_ref().into(),
                items: ModelRc::new(VecModel::from(items)),
            }
        })
        .collect();

    let preview_entry = st
        .tab()
        .miller_entries
        .iter()
        .zip(st.tab().miller_selected.iter())
        .rev()
        .find_map(|(list, sel)| sel.and_then(|i| list.get(i)).cloned());

    let col_count = cols_data.len();
    ui.set_miller_columns(ModelRc::new(VecModel::from(cols_data)));
    let preview = build_preview_info(ui, st, preview_entry.as_ref());
    let has_prev = preview.has_item;
    ui.set_preview(preview);
    let total_w = col_count as f32 * 232.0 + if has_prev { 310.0 } else { 0.0 };
    let target_x = (total_w - st.tab().viewport_w).max(0.0);
    ui.set_miller_scroll_x(target_x);
}

fn push_gallery(ui: &FilesWindow, st: &mut AppState, cut_set: &HashSet<PathBuf>, in_home: bool) {
    let active_row = st
        .tab()
        .gallery_row
        .filter(|&i| st.tab().display_rows.get(i).is_some_and(|r| !r.is_group))
        .or_else(|| {
            st.tab()
                .selected
                .iter()
                .copied()
                .min()
                .filter(|&i| st.tab().display_rows.get(i).is_some_and(|r| !r.is_group))
        })
        .or_else(|| st.tab().display_rows.iter().position(|r| !r.is_group));

    st.tab_mut().gallery_row = active_row;
    if let Some(r_idx) = active_row {
        if st.tab().selected.is_empty() {
            st.tab_mut().selected.insert(r_idx);
        }
    }

    let mut need_thumbs = Vec::new();
    for r in st.tab().display_rows.iter().take(120) {
        if let Some(ref e) = r.entry {
            if !st.thumbs.contains_key(&e.path) {
                need_thumbs.push((e.path.clone(), e.kind));
            }
        }
    }
    request_thumbs(st, need_thumbs);

    let film: Vec<Item> = st
        .tab()
        .display_rows
        .iter()
        .enumerate()
        .filter(|(_, r)| !r.is_group)
        .take(200)
        .map(|(i, r)| {
            let mut it = row_to_slint_item(ui, st, i, r, cut_set, in_home);
            it.selected = active_row == Some(i);
            it
        })
        .collect();

    let preview_entry = active_row
        .and_then(|i| st.tab().display_rows.get(i).and_then(|r| r.entry.clone()));
    let preview = build_preview_info(ui, st, preview_entry.as_ref());
    update_rows(&GALLERY_ITEMS, film, ui.get_gallery_items(), |m| ui.set_gallery_items(m));
    ui.set_gallery_selected(active_row.map(|i| i as i32).unwrap_or(-1));
    ui.set_preview(preview);
}

fn push_status_bar(ui: &FilesWindow, st: &AppState) {
    let tab = st.tab();
    let total = tab.display_rows.iter().filter(|r| !r.is_group).count();
    let sel_count = tab.selected.len();
    let sel_bytes: u64 = tab
        .selected
        .iter()
        .filter_map(|&i| tab.display_rows.get(i).and_then(|r| r.entry.as_ref()))
        .filter(|e| !e.is_dir)
        .map(|e| e.size)
        .sum();

    let items_str = ui
        .get_t_items_n()
        .to_string()
        .replace("{}", &total.to_string());
    let left = if sel_count > 0 {
        let sel_str = ui
            .get_t_selected_n()
            .to_string()
            .replace("{}", &sel_count.to_string());
        if sel_bytes > 0 {
            format!("{items_str}, {sel_str} ({})", format_size_ui(ui, sel_bytes))
        } else {
            format!("{items_str}, {sel_str}")
        }
    } else {
        items_str
    };
    ui.set_status_left(left.into());

    let space_path = if tab.is_virtual() {
        st.sys.drive_c()
    } else {
        tab.current.clone()
    };
    let right = fsops::space(&space_path)
        .map(|(_, free)| {
            ui.get_t_free_space()
                .to_string()
                .replace("{}", &format_size_ui(ui, free))
        })
        .unwrap_or_default();
    ui.set_status_right(right.into());

    let single_entry = if tab.selected.len() == 1 {
        tab.selected
            .iter()
            .next()
            .and_then(|&i| tab.display_rows.get(i))
            .and_then(|r| r.entry.as_ref())
    } else {
        None
    };

    ui.set_selected_count(sel_count as i32);
    ui.set_selected_is_dir(single_entry.is_some_and(|e| e.is_dir));
    ui.set_selected_is_winapp(single_entry.is_some_and(|e| {
        !e.is_dir
            && e.path.extension().and_then(|x| x.to_str()).is_some_and(|x| x.eq_ignore_ascii_case("exe") || x.eq_ignore_ascii_case("lnk"))
    }));
    let script = single_entry.filter(|e| !e.is_dir).and_then(|e| scripts::kind(&e.path));
    ui.set_selected_is_script(script.is_some());
    ui.set_selected_script_runs(script.is_some_and(scripts::can_run));
    ui.set_selected_is_linuxapp(script.is_none() && single_entry.is_some_and(|e| !e.is_dir && apps::is_linux_program(&e.path)));
    ui.set_selected_can_admin(single_entry.is_some_and(|e| !e.is_dir && apps::admin_command(&e.path).is_some()));
    ui.set_selected_is_program(single_entry.is_some_and(|e| {
        !e.is_dir && (apps::is_favor_executable(&e.path) || apps::is_desktop_shortcut(&e.path) || apps::is_linux_program(&e.path))
    }));
    ui.set_selected_is_inf(single_entry.is_some_and(|e| !e.is_dir && apps::is_favor_driver_inf(&e.path)));
    ui.set_selected_is_archive(
        single_entry.is_some_and(|e| archive::detect_archive_format(&e.path).is_some()),
    );
    ui.set_selected_is_image(single_entry.is_some_and(|e| !e.is_dir && disks::is_disk_image(&e.path)));
    ui.set_selected_is_picture(single_entry.is_some_and(|e| e.kind == Kind::Image) && !tab.in_trash());
    ui.set_selected_can_add_to_menu(
        single_entry.is_some_and(|e| favor_fileops::icons::can_add_to_apps_menu(&e.path, e.is_dir, e.mode)),
    );
    ui.set_has_clipboard(!st.clipboard.is_empty());
    ui.set_can_paste_here(!tab.is_virtual());
    ui.set_in_trash(tab.in_trash());
    ui.set_in_found(tab.search_open || tab.in_recent());
    ui.set_in_other_locations(tab.in_other_locations());
    if tab.in_other_locations() {
        let connected = st.all_net_mounted().len();
        let total_net = connected.max(st.net_recent.len());
        let left = ui
            .get_t_items_n()
            .to_string()
            .replace("{}", &total_net.to_string());
        ui.set_status_left(left.into());
        ui.set_status_right("".into());
    }
    ui.set_can_back(tab.pos > 0);
    ui.set_can_forward(tab.pos + 1 < tab.history.len());
    ui.set_type_ahead_text(tab.type_ahead.as_str().into());
}

fn sync_tab_ui_props(ui: &FilesWindow, st: &AppState) {
    let tab = st.tab();
    ui.set_view_mode(tab.view.mode.to_index());
    ui.set_icon_size_px(tab.view.icon_size as f32);
    ui.set_sort_column(match tab.view.sort {
        Sort::Name => 0,
        Sort::Size => 1,
        Sort::Kind => 2,
        Sort::Modified => 3,
        Sort::Created => 4,
    });
    ui.set_sort_descending(tab.view.descending);
    ui.set_folders_first(tab.view.folders_first);
    ui.set_group_by(match tab.view.group_by {
        GroupBy::None => 0,
        GroupBy::Type => 1,
        GroupBy::Date => 2,
        GroupBy::Tag => 3,
    });
    ui.set_show_hidden(st.show_hidden);
    ui.set_show_created(st.store.prefs.show_created);
    ui.set_show_perms(st.store.prefs.show_perms);
    ui.set_show_owner(st.store.prefs.show_owner);
    ui.set_search_open(tab.search_open);
    ui.set_search_text(tab.search_text.as_str().into());
    ui.set_search_busy(tab.search_busy);
    ui.set_search_type_filter(match tab.search_type {
        TypeFilter::All => 0,
        TypeFilter::Folders => 1,
        TypeFilter::Documents => 2,
        TypeFilter::Images => 3,
        TypeFilter::Audio => 4,
        TypeFilter::Video => 5,
        TypeFilter::Archives => 6,
    });
    ui.set_search_date_filter(match tab.search_date {
        DateFilter::Any => 0,
        DateFilter::Today => 1,
        DateFilter::Last7Days => 2,
        DateFilter::Last30Days => 3,
        DateFilter::ThisYear => 4,
    });
}

/// Folders shown anywhere in the window: every tab's folder, and in the active tab the expanded
/// rows of the list and the columns (Nautilus keeps a monitor for each folder it shows).
fn watched_dirs(st: &AppState) -> Vec<PathBuf> {
    let mut dirs: Vec<PathBuf> = Vec::new();
    let mut add = |p: &PathBuf| {
        if !dirs.contains(p) {
            dirs.push(p.clone());
        }
    };
    for (i, t) in st.tabs.iter().enumerate() {
        if t.in_trash() {
            add(&fsops::trash_dir(&st.sys));
        }
        if t.is_virtual() {
            continue;
        }
        add(&t.current);
        if i == st.active_tab {
            t.expanded.keys().for_each(&mut add);
            if t.view.mode == ViewMode::Columns {
                t.miller_chain.iter().for_each(&mut add);
            }
        }
    }
    dirs
}

fn update_watcher(st: &AppState) {
    if let Some(ref w) = st.watcher {
        w.watch_set(watched_dirs(st));
    }
}

/// The nearest folder above `p` that still exists (where a window goes when its folder is
/// deleted or its drive unmounted).
fn existing_ancestor(p: &Path, home: &Path) -> PathBuf {
    p.ancestors().skip(1).find(|a| a.is_dir()).map(Path::to_path_buf).unwrap_or_else(|| home.to_path_buf())
}

/// A watched folder changed or went away (see `favor_fileops::watch`).
fn on_watch_event(ui: &FilesWindow, state: &Shared, ev: watch::WatchEvent) {
    enum Act {
        Current,
        Trash,
        Expanded(PathBuf),
        Columns,
        Leave(PathBuf),
        None,
    }
    let act = {
        let mut st = state.borrow_mut();
        let active = st.active_tab;
        let trash = fsops::trash_dir(&st.sys);
        let home = st.home.clone();
        match ev {
            watch::WatchEvent::Changed(p) => {
                for (i, t) in st.tabs.iter_mut().enumerate() {
                    if i != active && t.current == p {
                        t.stale = true;
                    }
                }
                let t = st.tab();
                if t.in_trash() && p == trash {
                    Act::Trash
                } else if !t.is_virtual() && t.current == p {
                    Act::Current
                } else if t.expanded.contains_key(&p) {
                    Act::Expanded(p)
                } else if t.view.mode == ViewMode::Columns && t.miller_chain.contains(&p) {
                    Act::Columns
                } else {
                    Act::None
                }
            }
            watch::WatchEvent::Gone(p) => {
                for (i, t) in st.tabs.iter_mut().enumerate() {
                    if i != active && t.current.starts_with(&p) {
                        t.stale = true;
                    }
                }
                let t = st.tab_mut();
                if !t.is_virtual() && t.current.starts_with(&p) && !t.current.is_dir() {
                    Act::Leave(existing_ancestor(&p, &home))
                } else if t.expanded.contains_key(&p) {
                    t.expanded.retain(|k, _| !k.starts_with(&p));
                    Act::Expanded(PathBuf::new())
                } else {
                    Act::None
                }
            }
        }
    };
    match act {
        Act::Current => refresh_if_changed(ui, state),
        Act::Trash => refresh_active_tab(ui, state, true),
        Act::Leave(to) => navigate(ui, state, to, true),
        Act::Expanded(p) => {
            let mut st = state.borrow_mut();
            if p.as_os_str().is_empty() {
                // An expanded folder went away: its rows are already dropped.
            } else {
                let drive_c = st.sys.drive_c();
                let (hidden, sort, desc, ff) =
                    (st.show_hidden, st.tab().view.sort, st.tab().view.descending, st.tab().view.folders_first);
                match fsops::list_with_sysroot(&p, Some(&drive_c), hidden, sort, desc, ff) {
                    Ok(children) => {
                        st.tab_mut().expanded.insert(p, children);
                    }
                    Err(_) => {
                        st.tab_mut().expanded.retain(|k, _| !k.starts_with(&p));
                    }
                }
            }
            rebuild_display_rows(ui, &mut st);
            push_viewport(ui, &mut st);
            update_watcher(&st);
        }
        Act::Columns => {
            let mut st = state.borrow_mut();
            rebuild_miller_columns(&mut st);
            push_viewport(ui, &mut st);
            update_watcher(&st);
        }
        Act::None => {}
    }
}

/// A tab brought to the front: catch up with what changed while it was in the background.
fn catch_up_tab(ui: &FilesWindow, state: &Shared) {
    let gone = {
        let mut st = state.borrow_mut();
        let home = st.home.clone();
        let t = st.tab_mut();
        if !std::mem::take(&mut t.stale) {
            return;
        }
        (!t.is_virtual() && !t.current.is_dir()).then(|| existing_ancestor(&t.current, &home))
    };
    match gone {
        Some(to) => navigate(ui, state, to, true),
        None => refresh_if_changed(ui, state),
    }
}

thread_local! {
    static UI_STATE: RefCell<Option<Shared>> = const { RefCell::new(None) };
}

fn set_ui_state(state: Shared) {
    UI_STATE.with(|cell| {
        *cell.borrow_mut() = Some(state);
    });
}

fn with_ui_state<F: FnOnce(&Shared)>(f: F) {
    let cloned = UI_STATE.with(|cell| cell.borrow().clone());
    if let Some(st) = cloned {
        f(&st);
    }
}

fn refresh_active_tab(ui: &FilesWindow, state: &Shared, preserve_selection: bool) {
    let (
        tab_idx,
        current,
        drive_c,
        show_hidden,
        sort,
        descending,
        folders_first,
        sync_io,
        xbel_path,
        tag_paths,
        is_trash,
        is_recent,
        is_other_locations,
    ) = {
        let st = state.borrow();
        if let Some(ref pool) = st.thumb_pool {
            pool.reset_generation();
        }
        let tab = st.tab();
        let tag_paths = tab.active_tag().map(|id| st.store.paths_with_tag(id));
        (
            st.active_tab,
            tab.current.clone(),
            st.sys.drive_c(),
            st.show_hidden,
            tab.view.sort,
            tab.view.descending,
            tab.view.folders_first,
            st.sync_io,
            st.xbel_path.clone(),
            tag_paths,
            tab.in_trash(),
            tab.in_recent(),
            tab.in_other_locations(),
        )
    };

    ui.set_error("".into());

    if is_other_locations {
        let mut st = state.borrow_mut();
        refresh_net_mounted(&mut st);
        let t = st.tab_mut();
        t.entries.clear();
        t.trashed.clear();
        t.expanded.clear();
        t.display_rows.clear();
        t.selected.clear();
        t.selection_anchor = None;
        t.selection_focus = None;
        ui.set_loading(false);
        push_sidebar(ui, &st);
        push_tabs(ui, &st);
        push_breadcrumbs(ui, &st);
        sync_tab_ui_props(ui, &st);
        push_viewport(ui, &mut st);
        update_watcher(&st);
        return;
    }

    if is_trash {
        let mut st = state.borrow_mut();
        let trashed = fsops::trash_list(&st.sys);
        let t = st.tab_mut();
        t.trashed = trashed;
        t.entries.clear();
        t.expanded.clear();
        if !preserve_selection {
            t.selected.clear();
            t.selection_anchor = None;
            t.selection_focus = None;
        }
        rebuild_display_rows(ui, &mut st);
        push_sidebar(ui, &st);
        push_tabs(ui, &st);
        push_breadcrumbs(ui, &st);
        sync_tab_ui_props(ui, &st);
        push_viewport(ui, &mut st);
        update_watcher(&st);
        return;
    }

    if is_recent {
        let mut st = state.borrow_mut();
        let recent = xbel::read_xbel_file(&xbel_path);
        let entries: Vec<Entry> = recent
            .into_iter()
            .filter_map(|r| fsops::entry_from_path(&r.path))
            .collect();
        let t = st.tab_mut();
        t.entries = entries;
        t.trashed.clear();
        t.expanded.clear();
        if !preserve_selection {
            t.selected.clear();
        }
        rebuild_display_rows(ui, &mut st);
        push_sidebar(ui, &st);
        push_tabs(ui, &st);
        push_breadcrumbs(ui, &st);
        sync_tab_ui_props(ui, &st);
        push_viewport(ui, &mut st);
        update_watcher(&st);
        return;
    }

    if let Some(paths) = tag_paths {
        let mut st = state.borrow_mut();
        let mut entries: Vec<Entry> = paths
            .into_iter()
            .filter_map(|p| fsops::entry_from_path(&p))
            .collect();
        fsops::sort_entries(&mut entries, sort, descending, folders_first);
        let t = st.tab_mut();
        t.entries = entries;
        t.trashed.clear();
        t.expanded.clear();
        if !preserve_selection {
            t.selected.clear();
        }
        rebuild_display_rows(ui, &mut st);
        push_sidebar(ui, &st);
        push_tabs(ui, &st);
        push_breadcrumbs(ui, &st);
        sync_tab_ui_props(ui, &st);
        push_viewport(ui, &mut st);
        update_watcher(&st);
        return;
    }

    if sync_io {
        let res = fsops::list_with_sysroot(
            &current,
            Some(&drive_c),
            show_hidden,
            sort,
            descending,
            folders_first,
        );
        apply_loaded_dir(ui, state, tab_idx, &current, res, preserve_selection);
        return;
    }

    let gen = state.borrow().load_gen.fetch_add(1, Ordering::Relaxed) + 1;
    let load_gen = state.borrow().load_gen.clone();
    ui.set_loading(true);
    {
        let st = state.borrow();
        push_tabs(ui, &st);
        push_breadcrumbs(ui, &st);
        push_sidebar(ui, &st);
        sync_tab_ui_props(ui, &st);
        update_watcher(&st);
    }

    let weak = ui.as_weak();
    let dir_clone = current.clone();
    let pending = Arc::new(std::sync::Mutex::new(None));
    let pending_tx = pending.clone();
    std::thread::spawn(move || {
        let res = fsops::list_with_sysroot(
            &dir_clone,
            Some(&drive_c),
            show_hidden,
            sort,
            descending,
            folders_first,
        );
        if load_gen.load(Ordering::Relaxed) != gen {
            return;
        }
        if let Ok(mut g) = pending_tx.lock() {
            *g = Some(res);
        }
        let _ = slint::invoke_from_event_loop(move || {
            let Some(ui) = weak.upgrade() else { return };
            let Some(res) = pending.lock().ok().and_then(|mut g| g.take()) else {
                return;
            };
            with_ui_state(|state| {
                if state.borrow().load_gen.load(Ordering::Relaxed) == gen {
                    apply_loaded_dir(&ui, state, tab_idx, &dir_clone, res, preserve_selection);
                }
            });
        });
    });
}

/// What the user sees of an entry: a change elsewhere (owner, permissions — e.g. the system
/// handing files over to the user after sign-in) is not a reason to redraw anything.
fn visible_signature(entries: &[Entry]) -> Vec<(&str, bool, u64, Option<std::time::SystemTime>, bool)> {
    entries.iter().map(|e| (e.name.as_str(), e.is_dir, e.size, e.modified, e.hidden)).collect()
}

/// The folder changed on disk (watcher): re-read it quietly in the background and touch the UI
/// only when what is shown actually changed — no loading spinner, no rebuilt sidebar or tabs,
/// no thumbnail reload. Virtual places (trash, recent, tags) take the normal refresh.
fn refresh_if_changed(ui: &FilesWindow, state: &Shared) {
    let (tab_idx, current, drive_c, show_hidden, sort, descending, folders_first, before) = {
        let st = state.borrow();
        if st.sync_io || st.tab().is_virtual() || st.tab().active_tag().is_some() {
            drop(st);
            refresh_active_tab(ui, state, true);
            return;
        }
        let tab = st.tab();
        let before: Vec<(String, bool, u64, Option<std::time::SystemTime>, bool)> = visible_signature(&tab.entries)
            .into_iter()
            .map(|(n, d, s, m, h)| (n.to_string(), d, s, m, h))
            .collect();
        (
            st.active_tab,
            tab.current.clone(),
            st.sys.drive_c(),
            st.show_hidden,
            tab.view.sort,
            tab.view.descending,
            tab.view.folders_first,
            before,
        )
    };
    let weak = ui.as_weak();
    std::thread::spawn(move || {
        let res = fsops::list_with_sysroot(&current, Some(&drive_c), show_hidden, sort, descending, folders_first);
        let unchanged = res.as_ref().is_ok_and(|entries| {
            let now = visible_signature(entries);
            now.len() == before.len()
                && now.iter().zip(&before).all(|(a, b)| a.0 == b.0 && a.1 == b.1 && a.2 == b.2 && a.3 == b.3 && a.4 == b.4)
        });
        if unchanged {
            return;
        }
        let _ = slint::invoke_from_event_loop(move || {
            let Some(ui) = weak.upgrade() else { return };
            with_ui_state(|state| {
                let same_place = {
                    let st = state.borrow();
                    st.active_tab == tab_idx && st.tab().current == current
                };
                if same_place {
                    apply_loaded_dir(&ui, state, tab_idx, &current, res, true);
                }
            });
        });
    });
}

fn apply_loaded_dir(
    ui: &FilesWindow,
    state: &Shared,
    tab_idx: usize,
    dir: &Path,
    res: std::io::Result<Vec<Entry>>,
    preserve_selection: bool,
) {
    let mut st = state.borrow_mut();
    ui.set_loading(false);
    if tab_idx >= st.tabs.len() || st.tabs[tab_idx].current != dir {
        return;
    }

    let prev_sel_paths: HashSet<PathBuf> = if preserve_selection {
        st.tabs[tab_idx]
            .selected
            .iter()
            .filter_map(|&i| {
                st.tabs[tab_idx]
                    .display_rows
                    .get(i)
                    .and_then(|r| r.entry.as_ref().map(|e| e.path.clone()))
            })
            .collect()
    } else {
        HashSet::new()
    };

    match res {
        Ok(entries) => {
            let in_home = dir == st.home.as_path();
            let t = &mut st.tabs[tab_idx];
            t.entries = entries;
            if in_home {
                sort_home_by_shown_names(ui, &mut t.entries, t.view.sort, t.view.descending, t.view.folders_first);
            }
            t.trashed.clear();
            if !preserve_selection {
                t.expanded.clear();
                t.selected.clear();
                t.selection_anchor = None;
                t.selection_focus = None;
                t.gallery_row = None;
            }
        }
        Err(e) => {
            let t = &mut st.tabs[tab_idx];
            t.entries.clear();
            t.selected.clear();
            ui.set_error(format!("{}: {e}", fsops::display_path(&st.sys, dir)).into());
        }
    }

    if tab_idx == st.active_tab {
        if st.tab().view.mode == ViewMode::Columns {
            rebuild_miller_columns(&mut st);
        }
        rebuild_display_rows(ui, &mut st);
        if preserve_selection && !prev_sel_paths.is_empty() {
            let mut new_sel = HashSet::new();
            for (i, r) in st.tab().display_rows.iter().enumerate() {
                if let Some(ref e) = r.entry {
                    if prev_sel_paths.contains(&e.path) {
                        new_sel.insert(i);
                    }
                }
            }
            st.tab_mut().selected = new_sel;
        }
        let reveal = apply_pending_select(&mut st);
        // The listing is complete: a target that is not in it is not coming.
        st.tab_mut().pending_select = None;
        push_sidebar(ui, &st);
        push_tabs(ui, &st);
        push_breadcrumbs(ui, &st);
        sync_tab_ui_props(ui, &st);
        push_viewport(ui, &mut st);
        update_watcher(&st);
        let scroll = reveal.and_then(|i| st.tab().display_rows.get(i).map(|r| (r.vy, r.vh)));
        drop(st);
        if let Some((vy, vh)) = scroll {
            ui.invoke_scroll_view_to_y(vy, vh);
        }
    }
}

/// Select the file `--select` asked for, once it is in the listing. Returns its row so the
/// caller can scroll it into view.
fn apply_pending_select(st: &mut AppState) -> Option<usize> {
    let tab = st.tab_mut();
    let target = tab.pending_select.as_ref()?;
    // The folder may be shown under another spelling of the same place (C:\Users\… is
    // /home/…, symlinks): match the exact path, else the name when the folder is the same one.
    let same_dir = target.parent().is_some_and(|p| {
        p == tab.current
            || matches!((std::fs::canonicalize(p), std::fs::canonicalize(&tab.current)), (Ok(a), Ok(b)) if a == b)
    });
    let name = target.file_name();
    let idx = tab.display_rows.iter().position(|r| {
        r.entry.as_ref().is_some_and(|e| {
            &e.path == target || (same_dir && name.is_some_and(|n| e.path.file_name() == Some(n)))
        })
    })?;
    tab.pending_select = None;
    tab.selected.clear();
    tab.selected.insert(idx);
    tab.selection_anchor = Some(idx);
    tab.selection_focus = Some(idx);
    tab.gallery_row = Some(idx);
    Some(idx)
}

fn navigate(ui: &FilesWindow, state: &Shared, to: PathBuf, record: bool) {
    {
        let mut st = state.borrow_mut();
        let saved_view = st.store.view_for(&to);
        let tab = st.tab_mut();
        if record && tab.current != to {
            tab.history.truncate(tab.pos + 1);
            tab.history.push(to.clone());
            tab.pos = tab.history.len() - 1;
        }
        tab.current = to;
        tab.view = saved_view;
        tab.search_open = false;
        tab.search_text.clear();
        tab.search_hits.clear();
        tab.search_busy = false;
        tab.type_ahead.clear();
        tab.scroll_y = 0.0;
        tab.selected.clear();
        tab.selection_anchor = None;
        tab.selection_focus = None;
        tab.gallery_row = None;
    }
    ui.set_editing_path(false);
    ui.invoke_scroll_views_to_top();
    refresh_active_tab(ui, state, false);
}

fn trigger_search(ui: &FilesWindow, state: &Shared) {
    let (tab_idx, root, text, type_filter, date_filter, show_hidden, sync_io, search_gen) = {
        let mut st = state.borrow_mut();
        let _ = st.search_gen.fetch_add(1, Ordering::Relaxed) + 1;
        let tab = st.tab_mut();
        tab.search_hits.clear();
        tab.selected.clear();
        tab.scroll_y = 0.0;

        let active = !tab.search_text.trim().is_empty()
            || tab.search_type != TypeFilter::All
            || tab.search_date != DateFilter::Any;
        if !active || tab.is_virtual() {
            tab.search_busy = false;
            rebuild_display_rows(ui, &mut st);
            sync_tab_ui_props(ui, &st);
            push_viewport(ui, &mut st);
            return;
        }
        tab.search_busy = true;
        let q_root = tab.current.clone();
        let q_text = tab.search_text.clone();
        let q_type = tab.search_type;
        let q_date = tab.search_date;
        let sg = st.search_gen.clone();
        (
            st.active_tab,
            q_root,
            q_text,
            q_type,
            q_date,
            st.show_hidden,
            st.sync_io,
            sg,
        )
    };

    let gen_id = search_gen.load(Ordering::Relaxed);
    ui.set_search_busy(true);
    let query = SearchQuery {
        root,
        text,
        type_filter,
        date_filter,
        show_hidden,
    };

    if sync_io {
        let mut hits = Vec::new();
        search::run_search(query, gen_id, search_gen, |batch, _| hits.extend(batch));
        let mut st = state.borrow_mut();
        let tab = &mut st.tabs[tab_idx];
        tab.search_hits = hits;
        tab.search_busy = false;
        rebuild_display_rows(ui, &mut st);
        sync_tab_ui_props(ui, &st);
        push_viewport(ui, &mut st);
        return;
    }

    let weak = ui.as_weak();
    let gen_ref = search_gen.clone();
    search::spawn_search(query, gen_id, search_gen, move |batch, finished| {
        let weak = weak.clone();
        let gen_ref = gen_ref.clone();
        let _ = slint::invoke_from_event_loop(move || {
            let Some(ui) = weak.upgrade() else { return };
            with_ui_state(|state| {
                if gen_ref.load(Ordering::Relaxed) != gen_id {
                    return;
                }
                let mut st = state.borrow_mut();
                if tab_idx >= st.tabs.len() {
                    return;
                }
                let tab = &mut st.tabs[tab_idx];
                tab.search_hits.extend(batch);
                if finished {
                    tab.search_busy = false;
                }
                if tab_idx == st.active_tab {
                    rebuild_display_rows(&ui, &mut st);
                    sync_tab_ui_props(&ui, &st);
                    push_viewport(&ui, &mut st);
                }
            });
        });
    });
}

// ---------- Background Transfer & Archive Jobs (Nautilus Popover + Conflicts) ----------

fn spawn_transfer_job(
    ui: &FilesWindow,
    state: &Shared,
    sources: Vec<PathBuf>,
    dest_dir: PathBuf,
    mode: TransferMode,
) {
    spawn_transfer_job_as(ui, state, sources, dest_dir, mode, false);
}

/// The rights an operation goes on with, for as long as they are held: those of the person of the
/// session, or (None) those of Files.
fn rights(as_person: bool) -> std::io::Result<Option<unpriv::AsPerson>> {
    if as_person { unpriv::as_person() } else { Ok(None) }
}

/// `as_person`: with the rights of the person of the session, not those of Files, which runs as
/// root. So it is for files named by another program (dropped, pasted): it must reach nothing
/// this way that the person could not read or change.
fn spawn_transfer_job_as(
    ui: &FilesWindow,
    state: &Shared,
    sources: Vec<PathBuf>,
    dest_dir: PathBuf,
    mode: TransferMode,
    as_person: bool,
) {
    if sources.is_empty() {
        return;
    }
    let title = match mode {
        TransferMode::Copy => ui.get_t_copying().to_string(),
        TransferMode::Move => ui.get_t_moving().to_string(),
        TransferMode::Duplicate => ui.get_t_duplicating().to_string(),
    };
    if as_person {
        state.borrow_mut().foreign.extend(sources.iter().cloned());
    }
    let kind = if mode == TransferMode::Move { JobKind::Move } else { JobKind::Copy };
    // The size of big folders is counted by the operation itself, not before it starts.
    let ctrl = start_job(ui, state, title, 1, kind, Some(dest_dir.clone()));
    let count_total = |ctrl: &JobControl, sources: &[PathBuf]| {
        let total: u64 = sources.iter().map(|p| fsops::tree_size(p)).sum::<u64>().max(1);
        ctrl.total_bytes.store(total, std::sync::atomic::Ordering::Relaxed);
    };

    let weak = ui.as_weak();
    let sync_io = state.borrow().sync_io;
    let thumb_cache = state.borrow().thumb_cache_dir.clone();

    let failed = |e: std::io::Error| ops::TransferOutcome { completed_pairs: Vec::new(), skipped: 0, cancelled: false, error: Some(e.to_string()) };

    if sync_io {
        let outcome = match rights(as_person) {
            Ok(_rights) => {
                count_total(&ctrl, &sources);
                ops::execute_transfer(&sources, &dest_dir, mode, &ctrl, |_| (ConflictChoice::KeepBoth, false))
            }
            Err(e) => failed(e),
        };
        finish_transfer_job(ui, state, &ctrl, mode, outcome);
        return;
    }

    let ctrl_bg = ctrl.clone();
    std::thread::spawn(move || {
        let _rights = match rights(as_person) {
            Ok(rights) => rights,
            Err(e) => {
                let outcome = failed(e);
                let _ = slint::invoke_from_event_loop(move || {
                    let Some(ui) = weak.upgrade() else { return };
                    with_ui_state(|state| finish_transfer_job(&ui, state, &ctrl_bg, mode, outcome));
                });
                return;
            }
        };
        count_total(&ctrl_bg, &sources);
        let w_conf = weak.clone();
        let outcome = ops::execute_transfer(&sources, &dest_dir, mode, &ctrl_bg, |info: ConflictInfo| {
            let (tx, rx) = mpsc::sync_channel::<(ConflictChoice, bool)>(1);
            let src_thumb = thumbs::load_or_generate(
                &thumb_cache,
                &info.src,
                fsops::kind_of(&info.src, info.is_dir),
            );
            let dst_thumb = thumbs::load_or_generate(
                &thumb_cache,
                &info.dst,
                fsops::kind_of(&info.dst, info.is_dir),
            );
            let w2 = w_conf.clone();
            let _ = slint::invoke_from_event_loop(move || {
                let Some(ui) = w2.upgrade() else {
                    let _ = tx.send((ConflictChoice::Cancel, false));
                    return;
                };
                with_ui_state(|state| {
                    state.borrow_mut().pending_conflict = Some(PendingConflict { tx });
                    let src_newer = info.src_modified > info.dst_modified;
                    let dst_newer = info.dst_modified > info.src_modified;
                    ui.set_conflict(ConflictUi {
                        open: true,
                        name: info.name.into(),
                        src_size: format_size_ui(&ui, info.src_size).into(),
                        dst_size: format_size_ui(&ui, info.dst_size).into(),
                        src_modified: info
                            .src_modified
                            .map(fsops::format_time)
                            .unwrap_or_default()
                            .into(),
                        dst_modified: info
                            .dst_modified
                            .map(fsops::format_time)
                            .unwrap_or_default()
                            .into(),
                        src_newer,
                        dst_newer,
                        src_thumb: src_thumb.and_then(payload_to_image).unwrap_or_default(),
                        dst_thumb: dst_thumb.and_then(payload_to_image).unwrap_or_default(),
                        kind: fsops::kind_of(&info.src, info.is_dir).key().into(),
                        apply_all: false,
                    });
                });
            });
            rx.recv().unwrap_or((ConflictChoice::Cancel, false))
        });

        let _ = slint::invoke_from_event_loop(move || {
            let Some(ui) = weak.upgrade() else { return };
            with_ui_state(|state| finish_transfer_job(&ui, state, &ctrl_bg, mode, outcome));
        });
    });
}

fn finish_transfer_job(
    ui: &FilesWindow,
    state: &Shared,
    ctrl: &JobControl,
    mode: TransferMode,
    outcome: ops::TransferOutcome,
) {
    if outcome.cancelled {
        ctrl.set_status(JobStatus::Cancelled, None);
    } else if let Some(ref e) = outcome.error {
        ctrl.set_status(JobStatus::Failed, Some(e.clone()));
        ui.set_error(e.as_str().into());
    } else {
        ctrl.set_status(JobStatus::Done, None);
        favor_config::sound::play(favor_config::sound::event::COMPLETE);
        job_done_toast(ui, state, ctrl);
        if !outcome.completed_pairs.is_empty() {
            let mut st = state.borrow_mut();
            match mode {
                TransferMode::Move => st.undo_stack.push(UndoAction::Move {
                    pairs: outcome.completed_pairs,
                }),
                TransferMode::Copy | TransferMode::Duplicate => {
                    st.undo_stack.push(UndoAction::Copy {
                        pairs: outcome.completed_pairs,
                    });
                }
            }
            push_undo_state(ui, &st);
        }
    }
    push_jobs(ui, &state.borrow());
    refresh_active_tab(ui, state, true);
}

fn spawn_extract_job(ui: &FilesWindow, state: &Shared, archive_path: PathBuf) {
    spawn_extract_job_to(ui, state, archive_path, None, None);
}

/// Unpacks into `into` (or next to the archive); a locked archive asks for its password.
fn spawn_extract_job_to(ui: &FilesWindow, state: &Shared, archive_path: PathBuf, into: Option<PathBuf>, password: Option<String>) {
    let title = ui.get_t_extracting().to_string();
    let ctrl = start_job(ui, state, title, 1, JobKind::Extract, None);
    let weak = ui.as_weak();
    std::thread::spawn(move || {
        let total = fsops::tree_size(&archive_path).max(1);
        ctrl.total_bytes.store(total, std::sync::atomic::Ordering::Relaxed);
        let res = archive::extract_archive_into(
            &archive_path,
            into.as_deref(),
            password.as_deref(),
            &archive::SystemRunner,
            Some(&ctrl),
        );
        let _ = slint::invoke_from_event_loop(move || {
            let Some(ui) = weak.upgrade() else { return };
            with_ui_state(|state| {
                match res {
                    Ok(dest) => {
                        ctrl.set_dest(dest.clone());
                        ctrl.set_status(JobStatus::Done, None);
                        state.borrow_mut().undo_stack.push(UndoAction::Create {
                            created: dest,
                            is_dir: true,
                            snapshot: None,
                        });
                        job_done_toast(&ui, state, &ctrl);
                    }
                    Err(_) if ctrl.is_cancelled() => ctrl.set_status(JobStatus::Cancelled, None),
                    Err(e) if e == archive::PASSWORD_NEEDED || e == archive::PASSWORD_WRONG => {
                        // Not a failure: the archive is locked, ask for the password.
                        ctrl.set_status(JobStatus::Cancelled, None);
                        let name = archive_path.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default();
                        ui.set_unlock_name(name.into());
                        ui.set_unlock_wrong(e == archive::PASSWORD_WRONG);
                        ui.set_unlock_password(SharedString::new());
                        state.borrow_mut().unlock_pending = Some((archive_path, into));
                        ui.set_unlock_open(true);
                    }
                    Err(e) => {
                        ctrl.set_status(JobStatus::Failed, Some(e.clone()));
                        ui.set_error(e.into());
                    }
                }
                push_jobs(&ui, &state.borrow());
                refresh_active_tab(&ui, state, true);
            });
        });
    });
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
enum DestPick {
    Copy,
    Move,
    Extract,
}

/// Shows `dir` in the folder chooser of "Copy to…" and the like: its folders only.
fn dest_show(ui: &FilesWindow, state: &Shared, dir: PathBuf) {
    let mut st = state.borrow_mut();
    let entries: Vec<PickerEntry> = favor_ui::picker::list(&dir, &[])
        .into_iter()
        .filter(|e| e.is_dir)
        .map(|e| PickerEntry { name: e.name.into(), is_dir: true, detail: SharedString::new() })
        .collect();
    ui.set_dest_entries(ModelRc::new(VecModel::from(entries)));
    ui.set_dest_current(dir.to_string_lossy().as_ref().into());
    ui.set_dest_location(fsops::display_path(&st.sys, &dir).into());
    ui.set_dest_can_up(dir.parent().is_some());
    ui.set_dest_selected(-1);
    st.dest_dir = dir;
}

fn dest_open(ui: &FilesWindow, state: &Shared, kind: DestPick, items: Vec<PathBuf>) {
    use slint::Model;
    if items.is_empty() {
        return;
    }
    // The sidebar's places: favourites, bookmarks and the drives that are mounted.
    let mut places: Vec<PickerPlace> = ui
        .get_favorites()
        .iter()
        .chain(ui.get_bookmarks().iter())
        .filter(|p| p.path.starts_with('/'))
        .map(|p| PickerPlace { title: p.title, path: p.path, icon: p.icon })
        .collect();
    let ic = ui.global::<Icons>();
    places.extend(ui.get_drives().iter().filter(|d| d.mounted && !d.path.is_empty()).map(|d| PickerPlace {
        icon: if d.removable { ic.get_usb() } else { ic.get_drive() },
        title: d.title,
        path: d.path,
    }));
    ui.set_dest_places(ModelRc::new(VecModel::from(places)));
    let start = {
        let mut st = state.borrow_mut();
        let cur = if st.tab().is_virtual() { st.home.clone() } else { st.tab().current.clone() };
        let start = st.dest_last.get(&kind).filter(|p| p.is_dir()).cloned().unwrap_or(cur);
        st.dest_pick = Some((kind, items));
        start
    };
    ui.set_dest_kind(match kind {
        DestPick::Copy => 0,
        DestPick::Move => 1,
        DestPick::Extract => 2,
    });
    dest_show(ui, state, start);
    ui.set_dest_open(true);
}

/// What the "Compress" window asked for: the name without extension, the format, a password.
struct PackSpec {
    name: String,
    format: archive::PackFormat,
    password: String,
}

fn spawn_compress_job(ui: &FilesWindow, state: &Shared, sources: Vec<PathBuf>, dest_dir: PathBuf, spec: Option<PackSpec>) {
    if sources.is_empty() {
        return;
    }
    let fallback = ui.get_t_archive_stem().to_string();
    let (zip_dst, format, password) = match spec {
        Some(sp) => {
            let name = sp.name.trim().replace('/', "_");
            let name = if name.is_empty() { fallback.clone() } else { name };
            (fsops::unique_name(&dest_dir, &format!("{name}{}", sp.format.ext())), sp.format, sp.password)
        }
        None => (archive::default_zip_path(&sources, &dest_dir, &fallback), archive::PackFormat::Zip, String::new()),
    };
    let title = ui.get_t_compressing().to_string();
    let ctrl = start_job(ui, state, title, 1, JobKind::Compress, Some(zip_dst.clone()));
    let weak = ui.as_weak();
    std::thread::spawn(move || {
        let total: u64 = sources.iter().map(|p| fsops::tree_size(p)).sum::<u64>().max(1);
        ctrl.total_bytes.store(total, std::sync::atomic::Ordering::Relaxed);
        let pw = (!password.is_empty()).then_some(password.as_str());
        let res = archive::compress_as(&sources, &zip_dst, format, pw, &archive::SystemRunner, Some(&ctrl));
        let _ = slint::invoke_from_event_loop(move || {
            let Some(ui) = weak.upgrade() else { return };
            with_ui_state(|state| {
                match res {
                    Ok(created) => {
                        ctrl.set_dest(created.clone());
                        ctrl.set_status(JobStatus::Done, None);
                        state.borrow_mut().undo_stack.push(UndoAction::Create {
                            created,
                            is_dir: false,
                            snapshot: None,
                        });
                        job_done_toast(&ui, state, &ctrl);
                    }
                    Err(_) if ctrl.is_cancelled() => ctrl.set_status(JobStatus::Cancelled, None),
                    Err(e) => {
                        ctrl.set_status(JobStatus::Failed, Some(e.clone()));
                        ui.set_error(e.into());
                    }
                }
                push_jobs(&ui, &state.borrow());
                refresh_active_tab(&ui, state, true);
            });
        });
    });
}

// ---------- Open File (Archives -> Extract, .exe/.msi -> favoros, mimeapps.list -> App) ----------

/// Mounts a disk image off the UI thread, then shows it (it also appears with the drives).
fn mount_image_and_show(ui: &FilesWindow, _state: &Shared, image: &Path) {
    let weak = ui.as_weak();
    let image = image.to_path_buf();
    std::thread::spawn(move || {
        let res = disks::mount_image(&image);
        let _ = slint::invoke_from_event_loop(move || {
            let Some(ui) = weak.upgrade() else { return };
            with_ui_state(|state| match res {
                Ok(mp) => {
                    refresh_disks_cache(&mut state.borrow_mut());
                    navigate(&ui, state, mp, true);
                }
                Err(e) => ui.set_error(format!("{}: {e}", image.file_name().unwrap_or_default().to_string_lossy()).into()),
            });
        });
    });
}

fn open_path(ui: &FilesWindow, state: &Shared, path: PathBuf, kind: Kind) {
    if kind.is_folder() {
        navigate(ui, state, path, true);
        return;
    }

    // A disk image opens like a drive: mounted, then shown.
    if disks::is_disk_image(&path) {
        mount_image_and_show(ui, state, &path);
        return;
    }

    // Double-click on zip / tar.gz / 7z extracts alongside with progress!
    if archive::detect_archive_format(&path).is_some() {
        spawn_extract_job(ui, state, path);
        return;
    }

    // Record in freedesktop recently-used.xbel
    {
        let st = state.borrow();
        let _ = xbel::record_recent(&st.xbel_path, &path, &apps::mime_for_path(&path, kind));
    }

    // .deb / .rpm / Arch packages: installed into a distro container, apps land in the menu.
    if apps::is_linux_package(&path) {
        if let Err(e) = apps::install_linux_package(&path) {
            ui.set_error(format!("{}: {e}", path.file_name().unwrap_or_default().to_string_lossy()).into());
        }
        return;
    }

    // .apk / .apks / .xapk Android packages: installed via favor-droid with installer window (`59.7`).
    if apps::is_android_package(&path) {
        if let Err(e) = apps::install_android_package(&path) {
            ui.set_error(format!("{}: {e}", path.file_name().unwrap_or_default().to_string_lossy()).into());
        }
        return;
    }

    // .desktop launcher files: execute the Application/Link entry like Ubuntu Files.
    if apps::is_desktop_shortcut(&path) {
        if let Err(e) = apps::run_desktop_shortcut(&path) {
            ui.set_error(format!("{}: {e}", path.file_name().unwrap_or_default().to_string_lossy()).into());
        }
        return;
    }

    // Scripts run in the Terminal, or open as text when Settings says so.
    if let Some(r) = scripts::open(&path) {
        if let Err(e) = r {
            ui.set_error(format!("{}: {e}", path.file_name().unwrap_or_default().to_string_lossy()).into());
        }
        return;
    }

    // Linux programs: AppImages, native ELF binaries and .run installers.
    if apps::is_linux_program(&path) {
        if let Err(e) = apps::run_linux_program(&path) {
            ui.set_error(format!("{}: {e}", path.file_name().unwrap_or_default().to_string_lossy()).into());
        }
        return;
    }

    // .exe / .msi / .bat / .cmd / .lnk -> favoros
    if apps::is_favor_executable(&path) {
        if apps::run_windows_program(&path).is_err() {
            ui.set_error(
                format!(
                    "{}: {}",
                    ui.get_t_no_app(),
                    path.file_name().unwrap_or_default().to_string_lossy()
                )
                .into(),
            );
        }
        return;
    }

    // Check `~/.config/mimeapps.list` default app first!
    let custom_default = {
        let st = state.borrow();
        let mime = apps::mime_for_path(&path, kind);
        let ma = apps::MimeAppsList::load(&st.mimeapps_path);
        ma.default_for(&mime).and_then(|def_id| {
            apps::scan_desktop_apps(&st.desktop_dirs, &st.lang)
                .into_iter()
                .find(|a| a.desktop_id == def_id)
        })
    };
    if let Some(app) = custom_default {
        if apps::launch_with_app(&app, &path).is_ok() {
            return;
        }
    }

    let ext = path
        .extension()
        .and_then(|e| e.to_str())
        .unwrap_or("")
        .to_ascii_lowercase();
    let result = if kind == Kind::Image {
        favor_fileops::apps::user_command(&["favor-viewer"])
            .arg(&path)
            .spawn()
            .map(|_| ())
    } else if matches!(kind, Kind::Audio | Kind::Video) {
        // Media Player directly, as images go to Viewer: `xdg-open` without an explicit default
        // for `audio/wav` & co. silently opened nothing.
        favor_fileops::apps::user_command(&["favor-media"])
            .arg(&path)
            .spawn()
            .map(|_| ())
    } else if matches!(kind, Kind::Text | Kind::Code) {
        favor_fileops::apps::user_command(&["favor-text"])
            .arg(&path)
            .spawn()
            .map(|_| ())
    } else if ext == "flatpakref" {
        std::process::Command::new("favor-store")
            .arg(&path)
            .spawn()
            .map(|_| ())
    } else {
        favor_fileops::apps::user_command(&["xdg-open"])
            .arg(&path)
            .spawn()
            .map(|_| ())
    };
    if result.is_err() {
        ui.set_error(
            format!(
                "{}: {}",
                ui.get_t_no_app(),
                path.file_name().unwrap_or_default().to_string_lossy()
            )
            .into(),
        );
    }
}

/// "*.jpg, *.png" or "*.jpg *.png": each part a pattern, case ignored; a part without * or ?
/// matches names that contain it.
fn pattern_parts(pattern: &str) -> Vec<String> {
    pattern
        .split([',', ';', ' '])
        .map(|p| p.trim().to_lowercase())
        .filter(|p| !p.is_empty())
        .map(|p| if p.contains(['*', '?']) { p } else { format!("*{p}*") })
        .collect()
}

/// Shell-style match of `*` (any run) and `?` (one character).
fn glob_match(pat: &str, name: &str) -> bool {
    let (p, n): (Vec<char>, Vec<char>) = (pat.chars().collect(), name.chars().collect());
    let (mut pi, mut ni, mut star, mut mark) = (0usize, 0usize, None::<usize>, 0usize);
    while ni < n.len() {
        if pi < p.len() && (p[pi] == '?' || p[pi] == n[ni]) {
            pi += 1;
            ni += 1;
        } else if pi < p.len() && p[pi] == '*' {
            star = Some(pi);
            pi += 1;
            mark = ni;
        } else if let Some(sp) = star {
            pi = sp + 1;
            mark += 1;
            ni = mark;
        } else {
            return false;
        }
    }
    p[pi..].iter().all(|&c| c == '*')
}

/// Takes the tab out and remembers it so it can be reopened.
fn remember_closed_tab(st: &mut AppState, idx: usize) {
    let tab = st.tabs.remove(idx);
    let (mut history, mut pos) = (tab.history, tab.pos);
    if history.is_empty() {
        history.push(tab.current);
        pos = 0;
    }
    st.closed_tabs.push(ClosedTab { index: idx, history, pos });
    if st.closed_tabs.len() > CLOSED_TABS_MAX {
        st.closed_tabs.remove(0);
    }
}

fn open_new_tab(ui: &FilesWindow, state: &Shared, path: PathBuf) {
    {
        let mut st = state.borrow_mut();
        let view = st.store.view_for(&path);
        st.tabs.push(TabState::new(path, view));
        st.active_tab = st.tabs.len() - 1;
    }
    refresh_active_tab(ui, state, false);
}

fn update_path_autocomplete(ui: &FilesWindow, st: &AppState, input: &str) {
    let ac = fsops::autocomplete_path(&st.sys, &st.home, input, st.show_hidden, 8);
    let list: Vec<PathSuggestion> = ac
        .suggestions
        .into_iter()
        .map(|s| PathSuggestion {
            name: s.name.into(),
            display: s.display_path.into(),
            path: s.linux_path.to_string_lossy().as_ref().into(),
        })
        .collect();
    ui.set_path_suggestions(ModelRc::new(VecModel::from(list)));
    ui.set_path_suggestion_idx(-1);
}

// ---------- Quick Look (Spacebar) ----------

fn show_quicklook_index(ui: &FilesWindow, state: &Shared, idx: usize) {
    let (path, total, gen, ql_gen, sync_io, open_label, thumb_cache) = {
        let mut st = state.borrow_mut();
        if st.quicklook_paths.is_empty() {
            return;
        }
        let clamped = idx % st.quicklook_paths.len();
        st.quicklook_idx = clamped;
        let path = st.quicklook_paths[clamped].clone();
        let entry = fsops::entry_from_path(&path);
        let is_dir = entry.as_ref().is_some_and(|e| e.is_dir);
        let kind = fsops::kind_of(&path, is_dir);
        let open_label = apps::default_app_for_file(
            &st.desktop_dirs,
            &st.mimeapps_path,
            &path,
            kind,
            &st.lang,
        )
        .map(|a| ui.get_t_open_in().to_string().replace("{}", &a.name))
        .unwrap_or_else(|| ui.get_t_open().to_string());
        let g = st.quicklook_gen.fetch_add(1, Ordering::Relaxed) + 1;
        (
            path,
            st.quicklook_paths.len(),
            g,
            st.quicklook_gen.clone(),
            st.sync_io,
            open_label,
            st.thumb_cache_dir.clone(),
        )
    };

    let entry = fsops::entry_from_path(&path);
    let is_dir = entry.as_ref().is_some_and(|e| e.is_dir);
    let kind = fsops::kind_of(&path, is_dir);
    let name = path
        .file_name()
        .map(|n| n.to_string_lossy().into_owned())
        .unwrap_or_default();
    let size_text = entry
        .as_ref()
        .filter(|e| !e.is_dir)
        .map(|e| format_size_ui(ui, e.size))
        .unwrap_or_default();
    let modified = entry
        .as_ref()
        .and_then(|e| e.modified)
        .map(fsops::format_time)
        .unwrap_or_default();

    let cached_thumb = state.borrow().thumbs.get(&path).cloned().unwrap_or_default();
    let placeholder_ql = QuickLookUi {
        open: true,
        mode: if kind == Kind::Image { "image" } else { "generic" }.into(),
        name: name.clone().into(),
        path: path.to_string_lossy().as_ref().into(),
        kind: kind.key().into(),
        size_text: size_text.clone().into(),
        modified: modified.clone().into(),
        image: cached_thumb.clone(),
        open_with_label: open_label.clone().into(),
        index: idx as i32,
        total: total as i32,
        ..Default::default()
    };
    let p_bg = path.clone();

    let apply_content = move |ui: &FilesWindow, content: QuickLookContent, thumb_img: Image| {
        let mut ql = QuickLookUi {
            open: true,
            mode: "generic".into(),
            name: name.clone().into(),
            path: path.to_string_lossy().as_ref().into(),
            kind: kind.key().into(),
            size_text: size_text.clone().into(),
            modified: modified.clone().into(),
            dimensions: SharedString::new(),
            image: thumb_img,
            text_content: SharedString::new(),
            text_truncated: false,
            text_lines: 0,
            media_format: SharedString::new(),
            media_duration: SharedString::new(),
            media_resolution: SharedString::new(),
            media_audio: SharedString::new(),
            media_title: SharedString::new(),
            media_artist: SharedString::new(),
            media_album: SharedString::new(),
            media_bitrate: SharedString::new(),
            folder_summary: SharedString::new(),
            folder_children: ModelRc::new(VecModel::from(Vec::<SharedString>::new())),
            open_with_label: open_label.clone().into(),
            index: idx as i32,
            total: total as i32,
        };
        match content {
            QuickLookContent::Image {
                width,
                height,
                rgba_w,
                rgba_h,
                rgba,
            } => {
                ql.mode = "image".into();
                ql.dimensions = format!("{width} × {height} px").into();
                if rgba_w > 0 && rgba_h > 0 && rgba.len() == (rgba_w * rgba_h * 4) as usize {
                    ql.image = Image::from_rgba8(SharedPixelBuffer::clone_from_slice(
                        &rgba, rgba_w, rgba_h,
                    ));
                }
            }
            QuickLookContent::Svg { path: p } => {
                ql.mode = "image".into();
                ql.image = Image::load_from_path(&p).unwrap_or_default();
            }
            QuickLookContent::Text {
                text,
                truncated,
                lines,
            } => {
                ql.mode = "text".into();
                ql.text_content = text.into();
                ql.text_truncated = truncated;
                ql.text_lines = lines as i32;
            }
            QuickLookContent::Media(m) => {
                ql.mode = "media".into();
                ql.media_format = m.format.into();
                ql.media_duration = m.duration.into();
                ql.media_resolution = m.resolution.into();
                ql.media_audio = m.audio_info.into();
                ql.media_title = m.title.into();
                ql.media_artist = m.artist.into();
                ql.media_album = m.album.into();
                ql.media_bitrate = m.bitrate.into();
            }
            QuickLookContent::Folder(fs_sum) => {
                ql.mode = "folder".into();
                let mut count_str = ui
                    .get_t_items_n()
                    .to_string()
                    .replace("{}", &fs_sum.total_items.to_string());
                if fs_sum.truncated {
                    count_str.push('+');
                }
                let size_str = format_size_ui(ui, fs_sum.total_bytes);
                ql.folder_summary = format!("{count_str}  ·  {size_str}").into();
                let ch: Vec<SharedString> = fs_sum.top_children.into_iter().map(Into::into).collect();
                ql.folder_children = ModelRc::new(VecModel::from(ch));
            }
            QuickLookContent::Archive(arc) => {
                ql.mode = "folder".into();
                if arc.contents_unknown {
                    ql.folder_summary = arc.format.into();
                } else {
                    let size_str = if arc.total_uncompressed_bytes > 0 {
                        format!("  ·  {}", format_size_ui(ui, arc.total_uncompressed_bytes))
                    } else {
                        String::new()
                    };
                    // The slot is "{} items" in every language, so the plural is the catalogue's business.
                    let mut count = ui.get_t_items_n().to_string().replace("{}", &arc.total_entries.to_string());
                    if arc.truncated {
                        count.push('+');
                    }
                    ql.folder_summary = format!("{}  ·  {count}{size_str}", arc.format).into();
                }
                let ch: Vec<SharedString> = arc.entries.into_iter().map(Into::into).collect();
                ql.folder_children = ModelRc::new(VecModel::from(ch));
            }
            QuickLookContent::Pdf(pdf) => {
                let facts = if pdf.version.is_empty() { "PDF".to_string() } else { format!("PDF {}", pdf.version) };
                let pages = if pdf.pages > 0 {
                    format!("  ·  {}", favor_config::tr!("Страниц: {}", "Pages: {}", "Сторінок: {}", pdf.pages))
                } else {
                    String::new()
                };
                let page_image = pdf.first_page.as_deref().and_then(|png| {
                    let img = image::load_from_memory_with_format(png, image::ImageFormat::Png).ok()?.to_rgba8();
                    let (w, h) = img.dimensions();
                    Some(Image::from_rgba8(SharedPixelBuffer::clone_from_slice(img.as_raw(), w, h)))
                });
                if let Some(img) = page_image {
                    // The picture of the first page, the facts under it.
                    ql.mode = "image".into();
                    ql.image = img;
                    ql.dimensions = format!("{facts}{pages}").into();
                } else {
                    ql.mode = "media".into();
                    ql.media_format = facts.into();
                    ql.media_duration = pages.trim_start_matches(|c| c == ' ' || c == '·').to_string().into();
                    ql.media_title = pdf.title.into();
                    ql.media_artist = pdf.author.into();
                }
            }
            QuickLookContent::Generic => {
                ql.mode = "generic".into();
            }
        }
        ui.set_quicklook(ql);
    };

    if sync_io {
        let content = quicklook::load_quicklook(&p_bg, kind);
        apply_content(ui, content, cached_thumb);
        return;
    }

    // Show immediately with placeholder while loading content off-thread
    ui.set_quicklook(placeholder_ql);

    let weak = ui.as_weak();
    std::thread::spawn(move || {
        let content = quicklook::load_quicklook(&p_bg, kind);
        let video_thumb = if kind == Kind::Video {
            thumbs::load_or_generate(&thumb_cache, &p_bg, kind)
        } else {
            None
        };
        if ql_gen.load(Ordering::Relaxed) != gen {
            return;
        }
        let _ = slint::invoke_from_event_loop(move || {
            let Some(ui) = weak.upgrade() else { return };
            if ql_gen.load(Ordering::Relaxed) != gen {
                return;
            }
            let timg = video_thumb
                .and_then(payload_to_image)
                .unwrap_or_else(|| ui.get_quicklook().image);
            apply_content(&ui, content, timg);
        });
    });
}

// ---------- Finder Properties Inspector Panel (Ctrl+I) ----------

fn open_properties_for(ui: &FilesWindow, state: &Shared, target: PathBuf, drive_opt: Option<DiskItem>) {
    let (
        props_ui,
        is_dir,
        size_gen,
        gen,
        sync_io,
    ) = {
        let mut st = state.borrow_mut();
        st.props_target = Some(target.clone());
        let entry = fsops::entry_from_path(&target);
        let is_drive = drive_opt.is_some();
        let is_dir = entry.as_ref().is_some_and(|e| e.is_dir);
        let kind = if fsops::is_favor_system_dir(&target, &st.sys.drive_c()) {
            Kind::SystemFolder
        } else {
            fsops::kind_of(&target, is_dir)
        };
        let mime = if is_drive {
            String::new()
        } else {
            apps::mime_for_path(&target, kind)
        };
        let name = if let Some(ref d) = drive_opt {
            if d.is_system {
                ui.get_t_system_drive().to_string()
            } else {
                d.label.clone()
            }
        } else {
            target
                .file_name()
                .map(|n| n.to_string_lossy().into_owned())
                .unwrap_or_else(|| fsops::display_path(&st.sys, &target))
        };
        let location = if let Some(ref d) = drive_opt {
            d.mount_point
                .as_ref()
                .map(|p| fsops::display_path(&st.sys, p))
                .unwrap_or_else(|| ui.get_t_unmounted().to_string())
        } else {
            target
                .parent()
                .map(|p| fsops::display_path(&st.sys, p))
                .unwrap_or_else(|| fsops::display_path(&st.sys, &target))
        };
        let mode = entry.as_ref().map(|e| e.mode).unwrap_or(0);
        st.props_mode = mode;

        let dims = if kind == Kind::Image {
            quicklook::image_dimensions(&target)
                .map(|(w, h)| format!("{w} × {h} px"))
                .unwrap_or_default()
        } else {
            String::new()
        };

        let def_app = if !is_dir && !is_drive {
            apps::default_app_for_file(
                &st.desktop_dirs,
                &st.mimeapps_path,
                &target,
                kind,
                &st.lang,
            )
            .map(|a| a.name)
            .unwrap_or_else(|| ui.get_t_default_system().to_string())
        } else {
            String::new()
        };

        let tags = st.store.tags_for(&target);
        let has_tag = |id: &str| tags.iter().any(|t| t == id);
        let can_change_icon = !is_drive;
        let icon_key = favor_fileops::icons::icon_key_for_file(&target);
        let has_custom_icon = can_change_icon
            && favor_config::Settings::load(st.sys.root_dir())
                .icons
                .has_override(&icon_key);
        let thumb = st.thumbs.get(&target).cloned().unwrap_or_else(|| {
            thumbs::load_or_generate(&st.thumb_cache_dir, &target, kind)
                .and_then(payload_to_image)
                .unwrap_or_default()
        });

        let (drive_fs, drive_device, drive_usage, drive_detail) = if let Some(ref d) = drive_opt {
            let det = if d.is_mounted() {
                format!(
                    "{} {} / {}",
                    format_size_ui(ui, d.free),
                    ui.get_t_free_space().to_string().replace("{}", "").trim(),
                    format_size_ui(ui, d.total)
                )
            } else {
                format_size_ui(ui, d.total)
            };
            (
                d.fs_type.clone(),
                d.device
                    .as_ref()
                    .map(|p| p.to_string_lossy().into_owned())
                    .unwrap_or_default(),
                d.usage(),
                det,
            )
        } else {
            (String::new(), String::new(), 0.0, String::new())
        };

        let size_text = if let Some(ref d) = drive_opt {
            format_size_ui(ui, d.total)
        } else if is_dir {
            ui.get_t_calculating().to_string()
        } else if let Some(ref e) = entry {
            format!(
                "{} ({} {})",
                format_size_ui(ui, e.size),
                e.size,
                ui.get_t_unit_b()
            )
        } else {
            String::new()
        };

        let gen = st.props_size_gen.fetch_add(1, Ordering::Relaxed) + 1;
        let sg = st.props_size_gen.clone();

        let pui = PropertiesUi {
            open: true,
            path: target.to_string_lossy().as_ref().into(),
            name: name.into(),
            kind: kind.key().into(),
            mime: mime.into(),
            is_dir,
            is_drive,
            size_text: size_text.into(),
            size_loading: is_dir && !is_drive,
            location: location.into(),
            modified: entry
                .as_ref()
                .and_then(|e| e.modified)
                .map(fsops::format_time)
                .unwrap_or_default()
                .into(),
            created: entry
                .as_ref()
                .and_then(|e| e.created)
                .map(fsops::format_time)
                .unwrap_or_default()
                .into(),
            dimensions: dims.into(),
            owner: entry
                .as_ref()
                .map(|e| fsops::owner_name(e.uid))
                .unwrap_or_default()
                .into(),
            group: entry
                .as_ref()
                .map(|e| fsops::group_name(e.gid))
                .unwrap_or_default()
                .into(),
            mode_octal: if mode != 0 {
                format!("{:04o}", mode & 0o7777).into()
            } else {
                SharedString::new()
            },
            mode_str: if mode != 0 {
                fsops::format_mode(mode, is_dir).into()
            } else {
                SharedString::new()
            },
            can_chmod: !is_drive && mode != 0,
            u_r: (mode & 0o400) != 0,
            u_w: (mode & 0o200) != 0,
            u_x: (mode & 0o100) != 0,
            g_r: (mode & 0o040) != 0,
            g_w: (mode & 0o020) != 0,
            g_x: (mode & 0o010) != 0,
            o_r: (mode & 0o004) != 0,
            o_w: (mode & 0o002) != 0,
            o_x: (mode & 0o001) != 0,
            default_app_name: def_app.into(),
            drive_fs: drive_fs.into(),
            drive_device: drive_device.into(),
            drive_usage,
            drive_detail: drive_detail.into(),
            thumb,
            can_change_icon,
            has_custom_icon,
            tag_red: has_tag("red"),
            tag_orange: has_tag("orange"),
            tag_yellow: has_tag("yellow"),
            tag_green: has_tag("green"),
            tag_blue: has_tag("blue"),
            tag_purple: has_tag("purple"),
            tag_gray: has_tag("gray"),
        };
        (pui, is_dir && !is_drive, sg, gen, st.sync_io)
    };

    ui.set_props_panel(props_ui);

    // Background folder size calculation (never freezes UI!)
    if is_dir {
        if sync_io {
            let sum = quicklook::summarize_folder(&target, 200_000);
            let mut p = ui.get_props_panel();
            p.size_loading = false;
            p.size_text = format!(
                "{} ({})",
                format_size_ui(ui, sum.total_bytes),
                ui.get_t_items_n()
                    .to_string()
                    .replace("{}", &sum.total_items.to_string())
            )
            .into();
            ui.set_props_panel(p);
        } else {
            let weak = ui.as_weak();
            std::thread::spawn(move || {
                let sum = quicklook::summarize_folder(&target, 200_000);
                if size_gen.load(Ordering::Relaxed) != gen {
                    return;
                }
                let _ = slint::invoke_from_event_loop(move || {
                    let Some(ui) = weak.upgrade() else { return };
                    if size_gen.load(Ordering::Relaxed) != gen {
                        return;
                    }
                    let mut p = ui.get_props_panel();
                    p.size_loading = false;
                    p.size_text = format!(
                        "{} ({})",
                        format_size_ui(&ui, sum.total_bytes),
                        ui.get_t_items_n()
                            .to_string()
                            .replace("{}", &sum.total_items.to_string())
                    )
                    .into();
                    ui.set_props_panel(p);
                });
            });
        }
    }
}

// ---------- Batch Rename Helpers ----------

fn recompute_batch_preview(ui: &FilesWindow, st: &mut AppState) {
    let spec = BatchRenameSpec {
        mode: match ui.get_batch_mode() {
            1 => BatchMode::Add,
            2 => BatchMode::Format,
            _ => BatchMode::Replace,
        },
        find: ui.get_batch_find().to_string(),
        replace: ui.get_batch_replace().to_string(),
        case_sensitive: ui.get_batch_case(),
        include_extension: ui.get_batch_ext(),
        add_text: ui.get_batch_add_text().to_string(),
        add_pos: if ui.get_batch_add_pos() == 0 {
            AddPosition::Before
        } else {
            AddPosition::After
        },
        base_name: ui.get_batch_base_name().to_string(),
        format_style: match ui.get_batch_format_style() {
            1 => FormatStyle::Counter,
            2 => FormatStyle::Date,
            _ => FormatStyle::PaddedIndex,
        },
        start_number: ui.get_batch_start_num().trim().parse::<u64>().unwrap_or(1),
        place_before: ui.get_batch_place_before(),
        date_override: None,
    };

    let preview = batch_rename::preview_batch_rename(&st.batch_sources, &spec);
    let rows: Vec<BatchPreviewRow> = preview
        .items
        .iter()
        .map(|it| BatchPreviewRow {
            old_name: it.old_name.as_str().into(),
            new_name: it.new_name.as_str().into(),
            changed: it.changed,
            conflict: it.conflict,
            invalid: it.invalid,
        })
        .collect();
    ui.set_batch_preview(ModelRc::new(VecModel::from(rows)));
    ui.set_batch_can_apply(preview.can_apply());
    ui.set_batch_has_conflicts(preview.has_conflicts || preview.has_invalid);
    st.batch_preview = Some(preview);
}

fn open_batch_rename_dialog(ui: &FilesWindow, state: &Shared) {
    let paths = state.borrow().selected_paths();
    if paths.len() < 2 {
        return;
    }
    let count = paths.len() as i32;
    {
        let mut st = state.borrow_mut();
        st.batch_sources = paths;
    }
    ui.set_batch_count(count);
    ui.set_batch_mode(0);
    ui.set_batch_find("".into());
    ui.set_batch_replace("".into());
    ui.set_batch_add_text("".into());
    ui.set_batch_base_name("".into());
    ui.set_batch_start_num("1".into());
    recompute_batch_preview(ui, &mut state.borrow_mut());
    ui.set_batch_open(true);
}

// ---------- Open With Helpers ----------

fn load_icon_image_from_path(path: &Path) -> Option<Image> {
    let ext = path
        .extension()
        .and_then(|e| e.to_str())
        .map(|s| s.to_ascii_lowercase())
        .unwrap_or_default();
    if ext == "svg" {
        return Image::load_from_path(path).ok();
    }
    if ext == "ico" {
        let bytes = std::fs::read(path).ok()?;
        let png = favor_fileops::icons::ico_bytes_to_png(&bytes)?;
        let img = image::load_from_memory_with_format(&png, image::ImageFormat::Png).ok()?;
        let rgba = img.to_rgba8();
        let (w, h) = rgba.dimensions();
        return Some(Image::from_rgba8(SharedPixelBuffer::clone_from_slice(
            &rgba.into_raw(),
            w,
            h,
        )));
    }
    Image::load_from_path(path).ok().or_else(|| {
        let img = image::open(path).ok()?.to_rgba8();
        let (w, h) = img.dimensions();
        Some(Image::from_rgba8(SharedPixelBuffer::clone_from_slice(
            &img.into_raw(),
            w,
            h,
        )))
    })
}

fn builtin_open_with_icon(app_icons: &AppIcons<'_>, desktop_id: &str, icon_name: &str) -> Option<Image> {
    for raw in [desktop_id, icon_name] {
        let key = raw
            .trim()
            .strip_suffix(".desktop")
            .or_else(|| raw.trim().strip_suffix(".DESKTOP"))
            .unwrap_or(raw.trim())
            .to_ascii_lowercase();
        let img = match key.as_str() {
            "favor-files" | "files" => app_icons.get_files(),
            "favor-settings" | "settings" => app_icons.get_settings(),
            "favor-terminal" | "terminal" => {
                app_icons.get_terminal()
            }
            "favor-store" | "store" => app_icons.get_store(),
            "favor-monitor" | "monitor" => app_icons.get_monitor(),
            "favor-firewall" | "firewall" => app_icons.get_firewall(),
            "favor-install" | "installer" => app_icons.get_installer(),
            "favor-text" | "text-editor" => app_icons.get_text_editor(),
            "favor-calc" | "calculator" => app_icons.get_calculator(),
            "favor-viewer" | "image-viewer" => app_icons.get_image_viewer(),
            "favor-help" | "help" => app_icons.get_help(),
            "favor-support" => app_icons.get_support(),
            "favor-media" | "media-player" => app_icons.get_media_player(),
            "favor-pdf" | "pdf-viewer" => app_icons.get_pdf_viewer(),
            _ => continue,
        };
        return Some(img);
    }
    None
}

fn resolve_app_item_icon(
    ui: &FilesWindow,
    overrides: &favor_config::Icons,
    data_dirs: &[PathBuf],
    app: &AppEntry,
) -> Image {
    let app_icons = ui.global::<AppIcons>();
    // 1. Custom icon override always wins.
    for key in [app.desktop_id.as_str(), app.icon.as_str()] {
        if let Some(custom) = overrides.get(key) {
            let p = Path::new(custom);
            if p.is_file() {
                if let Some(img) = load_icon_image_from_path(p) {
                    return img;
                }
            }
        }
    }
    // 2. Built-in FavorOS color icons.
    if let Some(img) = builtin_open_with_icon(&app_icons, &app.desktop_id, &app.icon) {
        return img;
    }
    // 3. Freedesktop / Flatpak / container / favorwin icon file lookup.
    let stem = app.desktop_id.trim_end_matches(".desktop");
    if let Some(path) = favor_fileops::icons::find_icon(data_dirs, &app.icon)
        .or_else(|| favor_fileops::icons::find_icon(data_dirs, stem))
    {
        if let Some(img) = load_icon_image_from_path(&path) {
            return img;
        }
    }
    // 4. Empty -> OpenWithDialog renders the generic 24px program icon fallback.
    Image::default()
}

fn open_with_dialog(ui: &FilesWindow, state: &Shared, default_only: bool) {
    let target = {
        let st = state.borrow();
        if default_only {
            st.props_target.clone()
        } else {
            st.selected_paths().into_iter().next()
        }
    };
    let Some(path) = target else { return };
    let kind = fsops::kind_of(&path, path.is_dir());
    let mime = apps::mime_for_path(&path, kind);
    let (rec, other, favor_root) = {
        let st = state.borrow();
        let (r, o) = apps::apps_for_mime(&st.desktop_dirs, &st.mimeapps_path, &mime, &st.lang);
        (r, o, st.sys.root_dir().to_path_buf())
    };
    let overrides = favor_config::Settings::load(&favor_root).icons;
    let data_dirs = favor_fileops::icons::default_data_dirs(Some(&favor_root));
    let default_selected = rec
        .first()
        .or_else(|| other.first())
        .map(|a| a.desktop_id.clone())
        .unwrap_or_default();

    let to_item = |a: &AppEntry| AppItem {
        desktop_id: a.desktop_id.as_str().into(),
        name: a.name.as_str().into(),
        exec: a.exec.as_str().into(),
        icon: resolve_app_item_icon(ui, &overrides, &data_dirs, a),
        is_default: a.is_default,
        recommended: a.recommended,
    };

    ui.set_open_with_file(
        path.file_name()
            .map(|n| n.to_string_lossy().into_owned())
            .unwrap_or_default()
            .into(),
    );
    ui.set_open_with_mime(mime.as_str().into());
    ui.set_open_with_recommended(ModelRc::new(VecModel::from(
        rec.iter().map(to_item).collect::<Vec<_>>(),
    )));
    ui.set_open_with_other(ModelRc::new(VecModel::from(
        other.iter().map(to_item).collect::<Vec<_>>(),
    )));
    ui.set_open_with_selected_id(default_selected.into());
    ui.set_open_with_set_default(default_only);
    ui.set_open_with_show_other(rec.is_empty());

    let mut all_apps = rec;
    all_apps.extend(other);
    {
        let mut st = state.borrow_mut();
        st.open_with_target = Some(path);
        st.open_with_mime = mime;
        st.open_with_default_only = default_only;
        st.open_with_apps = all_apps;
    }
    ui.set_open_with_open(true);
}

// ---------- Network Places Helpers (rclone mount) ----------

fn open_net_auth_dialog(ui: &FilesWindow, state: &Shared, addr: NetAddress, auto_connect: bool) {
    let canonical = addr.canonical();
    let (saved_user, saved_domain, saved_anon, saved_mode, has_saved_pass, already_mounted) = {
        let mut st = state.borrow_mut();
        refresh_net_mounted(&mut st);
        let mounted = st
            .all_net_mounted()
            .into_iter()
            .find(|m| m.address == canonical)
            .map(|m| m.mount_point);
        let saved = st.net_passwords.get(&canonical).cloned();
        st.net_pending_addr = Some(addr.clone());
        match saved {
            Some(c) => (
                if !c.user.is_empty() {
                    c.user
                } else {
                    addr.user.clone()
                },
                c.domain,
                c.anonymous && addr.scheme.supports_anonymous(),
                c.mode.to_index(),
                !c.password.is_empty(),
                mounted,
            ),
            None => (
                addr.user.clone(),
                String::new(),
                false,
                RememberMode::Session.to_index(),
                false,
                mounted,
            ),
        }
    };

    if let Some(mp) = already_mounted {
        navigate(ui, state, mp, true);
        return;
    }

    let auth_ui = NetAuthUi {
        open: true,
        address: canonical.as_str().into(),
        title: addr.title().into(),
        scheme: addr.scheme.as_str().into(),
        badge: addr.scheme.badge().into(),
        show_domain: addr.scheme.supports_domain(),
        can_anonymous: addr.scheme.supports_anonymous(),
        anonymous: saved_anon,
        username: saved_user.into(),
        password: SharedString::new(),
        domain: saved_domain.into(),
        remember_mode: saved_mode,
        has_saved_pass,
        busy: false,
        error: SharedString::new(),
    };
    ui.set_net_auth(auth_ui);

    if auto_connect && (saved_anon || has_saved_pass) {
        spawn_net_mount(ui, state);
    }
}

enum MountPass {
    None,
    Plain(String),
    Obscured(String),
}

fn spawn_net_mount(ui: &FilesWindow, state: &Shared) {
    let auth = ui.get_net_auth();
    if auth.busy {
        return;
    }

    let (addr, runtime_dir, gen, connect_gen, saved_pass) = {
        let st = state.borrow();
        let Some(addr) = st.net_pending_addr.clone() else {
            return;
        };
        let gen = st.net_connect_gen.fetch_add(1, Ordering::Relaxed) + 1;
        let canonical = addr.canonical();
        let saved_pass = st
            .net_passwords
            .get(&canonical)
            .map(|c| c.password.clone())
            .unwrap_or(StoredPassword::Empty);
        (
            addr,
            st.net_runtime_dir.clone(),
            gen,
            st.net_connect_gen.clone(),
            saved_pass,
        )
    };

    let anonymous = auth.can_anonymous && auth.anonymous;
    let user = if anonymous {
        String::new()
    } else {
        auth.username.to_string().trim().to_string()
    };
    let domain = if anonymous || !auth.show_domain {
        String::new()
    } else {
        auth.domain.to_string().trim().to_string()
    };
    let remember_mode = RememberMode::from_index(auth.remember_mode);

    let typed_pass = auth.password.to_string();
    let pass_source = if anonymous {
        MountPass::None
    } else if !typed_pass.is_empty() {
        MountPass::Plain(typed_pass.clone())
    } else if auth.has_saved_pass {
        match saved_pass {
            StoredPassword::Plain(p) if !p.is_empty() => MountPass::Plain(p),
            StoredPassword::Obscured(o) if !o.is_empty() => MountPass::Obscured(o),
            _ => MountPass::None,
        }
    } else {
        MountPass::None
    };

    let mut busy_auth = auth;
    busy_auth.busy = true;
    busy_auth.error = SharedString::new();
    ui.set_net_auth(busy_auth);

    let weak = ui.as_weak();
    let orig_canonical = addr.canonical();
    std::thread::spawn(move || {
        let creds = NetCredentials {
            user: user.clone(),
            password: String::new(),
            domain: domain.clone(),
        };

        let result: Result<(NetMounted, Option<String>, Option<String>), MountError> =
            match pass_source {
                MountPass::Plain(plain) => match sys_net::obscure_password(&plain) {
                    Ok(obs) => {
                        sys_net::mount_with_obscured(&addr, &creds, Some(&obs), &runtime_dir)
                            .map(|m| (m, Some(plain), Some(obs)))
                    }
                    Err(e) => Err(e),
                },
                MountPass::Obscured(obs) => {
                    sys_net::mount_with_obscured(&addr, &creds, Some(&obs), &runtime_dir)
                        .map(|m| (m, None, Some(obs)))
                }
                MountPass::None => {
                    sys_net::mount(&addr, &creds, &runtime_dir).map(|m| (m, None, None))
                }
            };

        let _ = slint::invoke_from_event_loop(move || {
            let Some(ui) = weak.upgrade() else { return };
            if connect_gen.load(Ordering::Relaxed) != gen {
                // Dialog was cancelled while mount ran; refresh sidebar if mount succeeded.
                if result.is_ok() {
                    with_ui_state(|state| {
                        let mut st = state.borrow_mut();
                        refresh_net_mounted(&mut st);
                        push_sidebar(&ui, &st);
                    });
                }
                return;
            }
            with_ui_state(|state| match result {
                Ok((mounted, plain_opt, obs_opt)) => {
                    let mp = mounted.mount_point.clone();
                    {
                        let mut st = state.borrow_mut();
                        let data_dir = st.net_data_dir.clone();
                        netplaces::record_recent_server(&data_dir, &mut st.net_recent, &mounted.address);
                        if !anonymous {
                            st.net_passwords.apply(
                                &mounted.address,
                                &user,
                                &domain,
                                false,
                                plain_opt.as_deref(),
                                obs_opt.as_deref(),
                                remember_mode,
                            );
                            if orig_canonical != mounted.address {
                                st.net_passwords.apply(
                                    &orig_canonical,
                                    &user,
                                    &domain,
                                    false,
                                    plain_opt.as_deref(),
                                    obs_opt.as_deref(),
                                    remember_mode,
                                );
                            }
                        } else if remember_mode != RememberMode::Forget {
                            st.net_passwords.apply(
                                &mounted.address,
                                "",
                                "",
                                true,
                                None,
                                None,
                                remember_mode,
                            );
                        }
                        st.net_pending_addr = None;
                        refresh_net_mounted(&mut st);
                        push_sidebar(&ui, &st);
                    }
                    ui.set_net_auth(NetAuthUi::default());
                    ui.set_net_connect_address(SharedString::new());
                    ui.set_net_connect_hint(SharedString::new());
                    navigate(&ui, state, mp, true);
                }
                Err(err) => {
                    let mut a = ui.get_net_auth();
                    a.busy = false;
                    a.error = format_net_mount_error(&ui, &err).into();
                    ui.set_net_auth(a);
                }
            });
        });
    });
}

// ---------- Wiring all UI Callbacks ----------

fn wire(ui: &FilesWindow, state: Shared) {
    macro_rules! on {
        ($name:ident, |$ui:ident, $state:ident $(, $a:ident)*| $body:block) => {{
            let weak = ui.as_weak();
            let $state = state.clone();
            ui.$name(move |$($a),*| {
                let Some($ui) = weak.upgrade() else { return };
                $body
            });
        }};
    }

    // Tabs & Windows
    on!(on_select_tab, |ui, state, idx| {
        {
            let mut st = state.borrow_mut();
            let i = idx as usize;
            if i >= st.tabs.len() || i == st.active_tab {
                return;
            }
            st.active_tab = i;
        }
        let mut st = state.borrow_mut();
        rebuild_display_rows(&ui, &mut st);
        push_sidebar(&ui, &st);
        push_tabs(&ui, &st);
        push_breadcrumbs(&ui, &st);
        sync_tab_ui_props(&ui, &st);
        push_viewport(&ui, &mut st);
        update_watcher(&st);
        drop(st);
        catch_up_tab(&ui, &state);
    });

    on!(on_close_tab, |ui, state, idx| {
        let should_refresh = {
            let mut st = state.borrow_mut();
            if st.tabs.len() <= 1 {
                return;
            }
            let target = if idx < 0 {
                st.active_tab
            } else {
                (idx as usize).min(st.tabs.len() - 1)
            };
            remember_closed_tab(&mut st, target);
            if st.active_tab >= st.tabs.len() {
                st.active_tab = st.tabs.len() - 1;
            }
            true
        };
        if should_refresh {
            let mut st = state.borrow_mut();
            rebuild_display_rows(&ui, &mut st);
            push_sidebar(&ui, &st);
            push_tabs(&ui, &st);
            push_breadcrumbs(&ui, &st);
            sync_tab_ui_props(&ui, &st);
            push_viewport(&ui, &mut st);
            update_watcher(&st);
        }
    });

    on!(on_reopen_tab, |ui, state| {
        {
            let mut st = state.borrow_mut();
            let Some(c) = st.closed_tabs.pop() else { return };
            let pos = c.pos.min(c.history.len().saturating_sub(1));
            let path = c.history[pos].clone();
            let view = st.store.view_for(&path);
            let mut tab = TabState::new(path, view);
            tab.history = c.history;
            tab.pos = pos;
            let at = c.index.min(st.tabs.len());
            st.tabs.insert(at, tab);
            st.active_tab = at;
        }
        refresh_active_tab(&ui, &state, false);
    });

    on!(on_close_other_tabs, |ui, state, idx| {
        {
            let mut st = state.borrow_mut();
            let keep = (idx.max(0) as usize).min(st.tabs.len().saturating_sub(1));
            for i in (0..st.tabs.len()).rev() {
                if i != keep {
                    remember_closed_tab(&mut st, i);
                }
            }
            st.active_tab = 0;
        }
        refresh_active_tab(&ui, &state, false);
    });

    on!(on_tab_to_window, |ui, state, idx| {
        let path = {
            let st = state.borrow();
            if st.tabs.len() <= 1 {
                return;
            }
            let i = (idx.max(0) as usize).min(st.tabs.len() - 1);
            let t = &st.tabs[i];
            if t.is_virtual() { st.home.clone() } else { t.current.clone() }
        };
        if let Ok(exe) = std::env::current_exe() {
            if std::process::Command::new(exe).arg(path).spawn().is_ok() {
                ui.invoke_close_tab(idx);
            }
        }
    });

    on!(on_new_tab, |ui, state| {
        let cur = {
            let st = state.borrow();
            if st.tab().is_virtual() {
                st.home.clone()
            } else {
                st.tab().current.clone()
            }
        };
        open_new_tab(&ui, &state, cur);
    });

    on!(on_next_tab, |ui, state, reverse| {
        {
            let mut st = state.borrow_mut();
            let n = st.tabs.len();
            if n <= 1 {
                return;
            }
            st.active_tab = if reverse {
                (st.active_tab + n - 1) % n
            } else {
                (st.active_tab + 1) % n
            };
        }
        let mut st = state.borrow_mut();
        rebuild_display_rows(&ui, &mut st);
        push_sidebar(&ui, &st);
        push_tabs(&ui, &st);
        push_breadcrumbs(&ui, &st);
        sync_tab_ui_props(&ui, &st);
        push_viewport(&ui, &mut st);
        update_watcher(&st);
        drop(st);
        catch_up_tab(&ui, &state);
    });

    on!(on_reorder_tab, |ui, state, from, to| {
        let mut st = state.borrow_mut();
        let (f, t) = (from as usize, to as usize);
        if f >= st.tabs.len() || t >= st.tabs.len() || f == t {
            return;
        }
        let tab = st.tabs.remove(f);
        st.tabs.insert(t, tab);
        if st.active_tab == f {
            st.active_tab = t;
        } else if f < st.active_tab && st.active_tab <= t {
            st.active_tab -= 1;
        } else if t <= st.active_tab && st.active_tab < f {
            st.active_tab += 1;
        }
        push_tabs(&ui, &st);
    });

    on!(on_new_window, |ui, state| {
        let _ = ui;
        let cur = {
            let st = state.borrow();
            if st.tab().is_virtual() {
                st.home.clone()
            } else {
                st.tab().current.clone()
            }
        };
        if let Ok(exe) = std::env::current_exe() {
            let _ = std::process::Command::new(exe).arg(cur).spawn();
        }
    });

    on!(on_open_in_new_window, |ui, state, explicit| {
        let _ = ui;
        let dir = if !explicit.is_empty() {
            PathBuf::from(explicit.as_str())
        } else {
            let st = state.borrow();
            st.selected_entries()
                .into_iter()
                .find(|e| e.is_dir)
                .map(|e| e.path)
                .unwrap_or_else(|| st.tab().current.clone())
        };
        if let Ok(exe) = std::env::current_exe() {
            let _ = std::process::Command::new(exe).arg(dir).spawn();
        }
    });

    // Navigation & History
    on!(on_go_place, |ui, state, p| {
        navigate(&ui, &state, PathBuf::from(p.as_str()), true);
    });

    on!(on_open_in_new_tab, |ui, state, p| {
        open_new_tab(&ui, &state, PathBuf::from(p.as_str()));
    });

    on!(on_back, |ui, state| {
        let next = {
            let mut st = state.borrow_mut();
            let tab = st.tab_mut();
            if tab.pos > 0 {
                tab.pos -= 1;
                Some(tab.history[tab.pos].clone())
            } else {
                None
            }
        };
        if let Some(p) = next {
            navigate(&ui, &state, p, false);
        }
    });

    on!(on_forward, |ui, state| {
        let next = {
            let mut st = state.borrow_mut();
            let tab = st.tab_mut();
            if tab.pos + 1 < tab.history.len() {
                tab.pos += 1;
                Some(tab.history[tab.pos].clone())
            } else {
                None
            }
        };
        if let Some(p) = next {
            navigate(&ui, &state, p, false);
        }
    });

    {
        let weak = ui.as_weak();
        ui.global::<Swipe>().on_navigate(move |dir| {
            if let Some(ui) = weak.upgrade() {
                if dir < 0 {
                    ui.invoke_back();
                } else {
                    ui.invoke_forward();
                }
            }
        });
    }

    on!(on_up, |ui, state| {
        let parent = {
            let st = state.borrow();
            let tab = st.tab();
            if !tab.is_virtual() {
                tab.current.parent().map(Path::to_path_buf)
            } else {
                None
            }
        };
        if let Some(p) = parent {
            navigate(&ui, &state, p, true);
        }
    });

    on!(on_request_history, |ui, state, is_back| {
        let st = state.borrow();
        let tab = st.tab();
        let items: Vec<HistoryEntry> = if is_back {
            (0..tab.pos)
                .rev()
                .take(15)
                .map(|i| HistoryEntry {
                    index: i as i32,
                    label: location_title(&ui, &st, &tab.history[i]).into(),
                    path: tab.history[i].to_string_lossy().as_ref().into(),
                })
                .collect()
        } else {
            ((tab.pos + 1)..tab.history.len())
                .take(15)
                .map(|i| HistoryEntry {
                    index: i as i32,
                    label: location_title(&ui, &st, &tab.history[i]).into(),
                    path: tab.history[i].to_string_lossy().as_ref().into(),
                })
                .collect()
        };
        ui.set_history_entries(ModelRc::new(VecModel::from(items)));
    });

    on!(on_jump_history, |ui, state, idx| {
        let target = {
            let mut st = state.borrow_mut();
            let tab = st.tab_mut();
            let i = idx as usize;
            if i < tab.history.len() {
                tab.pos = i;
                Some(tab.history[i].clone())
            } else {
                None
            }
        };
        if let Some(p) = target {
            navigate(&ui, &state, p, false);
        }
    });

    // Nautilus Path Input & Autocomplete
    on!(on_enter_path_edit, |ui, state| {
        let disp = {
            let st = state.borrow();
            let cur = &st.tab().current;
            if st.tab().is_virtual() {
                cur.to_string_lossy().into_owned()
            } else {
                let mut d = fsops::display_path(&st.sys, cur);
                if d.contains('\\') && !d.ends_with('\\') {
                    d.push('\\');
                }
                d
            }
        };
        ui.set_path_input(disp.as_str().into());
        ui.set_editing_path(true);
        update_path_autocomplete(&ui, &state.borrow(), &disp);
    });

    on!(on_path_edited, |ui, state, text| {
        update_path_autocomplete(&ui, &state.borrow(), &text);
    });

    on!(on_path_tab_complete, |ui, state| {
        let current_text = ui.get_path_input().to_string();
        let st = state.borrow();
        let ac = fsops::autocomplete_path(&st.sys, &st.home, &current_text, st.show_hidden, 8);
        if let Some(prefix) = ac.common_prefix {
            if prefix != current_text {
                ui.set_path_input(prefix.as_str().into());
                update_path_autocomplete(&ui, &st, &prefix);
                return;
            }
        }
        if let Some(first) = ac.suggestions.first() {
            ui.set_path_input(first.display_path.as_str().into());
            update_path_autocomplete(&ui, &st, &first.display_path);
        }
    });

    on!(on_go_location, |ui, state, text| {
        let trimmed = text.trim();
        if trimmed == LOC_OTHER_LOCATIONS {
            navigate(&ui, &state, PathBuf::from(LOC_OTHER_LOCATIONS), true);
            return;
        }
        let parsed = {
            let st = state.borrow();
            fsops::parse_location(&st.sys, &st.home, &text)
        };
        match parsed {
            Some(p)
                if p.is_dir()
                    || p.as_os_str() == LOC_RECENT
                    || p.as_os_str() == LOC_TRASH
                    || p.as_os_str() == LOC_OTHER_LOCATIONS
                    || p.to_string_lossy().starts_with(LOC_TAG_PREFIX) =>
            {
                navigate(&ui, &state, p, true);
            }
            _ => {
                // A lone word here is a folder that is not there, not a computer.
                let server = trimmed.contains(['@', '\\']) || trimmed.contains("://");
                if let Some(net_addr) = sys_net::parse_address(trimmed).ok().filter(|a| server || a.names_a_computer()) {
                    ui.set_editing_path(false);
                    open_net_auth_dialog(&ui, &state, net_addr, false);
                } else {
                    ui.set_editing_path(false);
                    ui.set_error(format!("{}: {text}", ui.get_t_not_found()).into());
                }
            }
        }
    });

    on!(on_copy_path_text, |ui, state, text| {
        let _ = state;
        clipboard::write_system_text(&text);
        ui.set_toast(ui.get_t_copied_path());
    });

    // To a linked device, the shelf, an archive: one window for all of it.
    on!(on_share_selected, |ui, state| {
        let paths = state.borrow().selected_paths();
        if paths.is_empty() {
            return;
        }
        match std::process::Command::new("favor-share").args(&paths).spawn() {
            Ok(mut child) => {
                std::thread::spawn(move || child.wait());
            }
            Err(_) => ui.set_error(favor_config::tr!("Окно «Поделиться» не открылось.", "The Share window did not open.", "Вікно «Поділитися» не відкрилося.").into()),
        }
    });

    on!(on_shelve_selected, |ui, state| {
        let paths = state.borrow().selected_paths();
        if paths.is_empty() {
            return;
        }
        match std::process::Command::new("favor-shelf").args(&paths).spawn() {
            Ok(mut child) => {
                std::thread::spawn(move || child.wait());
            }
            Err(_) => ui.set_error(favor_config::tr!("Полка не открылась.", "The shelf did not open.", "Полиця не відкрилася.").into()),
        }
    });

    on!(on_copy_selected_path, |ui, state| {
        let text = {
            let st = state.borrow();
            let paths = st.selected_paths();
            if paths.is_empty() {
                fsops::display_path(&st.sys, &st.tab().current)
            } else {
                paths
                    .iter()
                    .map(|p| fsops::display_path(&st.sys, p))
                    .collect::<Vec<_>>()
                    .join("\n")
            }
        };
        clipboard::write_system_text(&text);
        ui.set_toast(ui.get_t_copied_path());
    });

    // View mode, Zoom, Viewport, Sorting, Grouping, Columns, Sidebar
    on!(on_set_view_mode, |ui, state, mode_idx| {
        let mut st = state.borrow_mut();
        let mode = ViewMode::from_index(mode_idx);
        let cur = st.tab().current.clone();
        st.tab_mut().view.mode = mode;
        st.tab_mut().scroll_y = 0.0;
        let view_copy = st.tab().view.clone();
        st.store.set_view_for(&cur, view_copy);
        if mode == ViewMode::Columns {
            rebuild_miller_columns(&mut st);
        }
        rebuild_display_rows(&ui, &mut st);
        sync_tab_ui_props(&ui, &st);
        push_viewport(&ui, &mut st);
        ui.invoke_scroll_views_to_top();
    });

    on!(on_set_icon_size, |ui, state, px| {
        let mut st = state.borrow_mut();
        let clamped = px.clamp(56, 136) as u32;
        let cur = st.tab().current.clone();
        st.tab_mut().view.icon_size = clamped;
        let view_copy = st.tab().view.clone();
        st.store.set_view_for(&cur, view_copy);
        layout_virtual_rows(&mut st);
        sync_tab_ui_props(&ui, &st);
        push_viewport(&ui, &mut st);
    });

    // Tablet mode has begun or ended.
    on!(on_relayout, |ui, state| {
        let mut st = state.borrow_mut();
        st.for_finger = ui.global::<Theme>().get_touch();
        layout_virtual_rows(&mut st);
        push_viewport(&ui, &mut st);
    });

    on!(on_viewport_changed, |ui, state, sy, vh, vw| {
        let mut st = state.borrow_mut();
        let tab = st.tab_mut();
        let width_changed = (tab.viewport_w - vw).abs() > 2.0;
        tab.scroll_y = sy.max(0.0);
        tab.viewport_h = vh.max(100.0);
        tab.viewport_w = vw.max(240.0);
        if width_changed {
            layout_virtual_rows(&mut st);
        }
        push_viewport(&ui, &mut st);
    });

    on!(on_sort_by, |ui, state, col| {
        let mut st = state.borrow_mut();
        let sort = [
            Sort::Name,
            Sort::Size,
            Sort::Kind,
            Sort::Modified,
            Sort::Created,
        ][col.clamp(0, 4) as usize];
        let cur = st.tab().current.clone();
        {
            let tab = st.tab_mut();
            tab.view.descending = tab.view.sort == sort && !tab.view.descending;
            tab.view.sort = sort;
            let desc = tab.view.descending;
            let ff = tab.view.folders_first;
            fsops::sort_entries(&mut tab.entries, sort, desc, ff);
        }
        if cur == st.home {
            let tab = st.tab_mut();
            let (s, d, ff) = (tab.view.sort, tab.view.descending, tab.view.folders_first);
            sort_home_by_shown_names(&ui, &mut tab.entries, s, d, ff);
        }
        let view_copy = st.tab().view.clone();
        st.store.set_view_for(&cur, view_copy);
        if st.tab().view.mode == ViewMode::Columns {
            rebuild_miller_columns(&mut st);
        }
        rebuild_display_rows(&ui, &mut st);
        sync_tab_ui_props(&ui, &st);
        push_viewport(&ui, &mut st);
    });

    on!(on_toggle_folders_first, |ui, state| {
        let mut st = state.borrow_mut();
        let cur = st.tab().current.clone();
        {
            let tab = st.tab_mut();
            tab.view.folders_first = !tab.view.folders_first;
            let s = tab.view.sort;
            let d = tab.view.descending;
            let ff = tab.view.folders_first;
            fsops::sort_entries(&mut tab.entries, s, d, ff);
        }
        if cur == st.home {
            let tab = st.tab_mut();
            let (s, d, ff) = (tab.view.sort, tab.view.descending, tab.view.folders_first);
            sort_home_by_shown_names(&ui, &mut tab.entries, s, d, ff);
        }
        let view_copy = st.tab().view.clone();
        st.store.set_view_for(&cur, view_copy);
        rebuild_display_rows(&ui, &mut st);
        sync_tab_ui_props(&ui, &st);
        push_viewport(&ui, &mut st);
    });

    on!(on_set_group_by, |ui, state, g| {
        let mut st = state.borrow_mut();
        let gb = match g {
            1 => GroupBy::Type,
            2 => GroupBy::Date,
            3 => GroupBy::Tag,
            _ => GroupBy::None,
        };
        let cur = st.tab().current.clone();
        st.tab_mut().view.group_by = gb;
        let view_copy = st.tab().view.clone();
        st.store.set_view_for(&cur, view_copy);
        rebuild_display_rows(&ui, &mut st);
        sync_tab_ui_props(&ui, &st);
        push_viewport(&ui, &mut st);
    });

    on!(on_toggle_column, |ui, state, col| {
        let mut st = state.borrow_mut();
        match col.as_str() {
            "created" => st.store.prefs.show_created = !st.store.prefs.show_created,
            "perms" => st.store.prefs.show_perms = !st.store.prefs.show_perms,
            "owner" => st.store.prefs.show_owner = !st.store.prefs.show_owner,
            _ => {}
        }
        let _ = st.store.save_views();
        sync_tab_ui_props(&ui, &st);
    });

    on!(on_toggle_hidden, |ui, state| {
        let show = !state.borrow().show_hidden;
        state.borrow_mut().show_hidden = show;
        refresh_active_tab(&ui, &state, false);
    });

    on!(on_sidebar_resized, |ui, state, width| {
        let _ = ui;
        let mut st = state.borrow_mut();
        st.store.prefs.sidebar_width = (width as u32).clamp(170, 360);
        let _ = st.store.save_views();
    });

    on!(on_toggle_sidebar, |ui, state| {
        let mut st = state.borrow_mut();
        st.store.prefs.sidebar_collapsed = !st.store.prefs.sidebar_collapsed;
        let collapsed = st.store.prefs.sidebar_collapsed;
        let _ = st.store.save_views();
        ui.set_sidebar_collapsed(collapsed);
    });

    // Bookmarks, Tags, Drives (Mount & Safe Eject)
    on!(on_bookmark_current, |ui, state| {
        let mut st = state.borrow_mut();
        if st.tab().is_virtual() {
            return;
        }
        let path = st.tab().current.clone();
        let name = location_title(&ui, &st, &path);
        st.store.add_bookmark(name, path);
        push_sidebar(&ui, &st);
    });

    on!(on_bookmark_selected, |ui, state| {
        let mut st = state.borrow_mut();
        let candidate = st
            .drag_sources
            .iter()
            .find(|p| p.is_dir())
            .cloned()
            .or_else(|| {
                st.selected_entries()
                    .into_iter()
                    .find(|e| e.is_dir)
                    .map(|e| e.path)
            });
        if let Some(path) = candidate {
            let name = path
                .file_name()
                .map(|n| n.to_string_lossy().into_owned())
                .unwrap_or_default();
            st.store.add_bookmark(name, path);
            push_sidebar(&ui, &st);
        }
    });

    on!(on_rename_bookmark_start, |ui, state, path, name| {
        state.borrow_mut().naming_mode =
            Some(NamingMode::RenameBookmark(PathBuf::from(path.as_str())));
        ui.set_name_title(ui.get_t_rename_bookmark());
        ui.set_name_select_end(name.len() as i32);
        ui.set_name_text(name);
        ui.set_naming(true);
    });

    on!(on_remove_bookmark, |ui, state, path| {
        let mut st = state.borrow_mut();
        st.store.remove_bookmark(Path::new(path.as_str()));
        push_sidebar(&ui, &st);
    });

    on!(on_prepare_drive_menu, |ui, state, id| {
        let st = state.borrow();
        if let Some(d) = st.all_disks().into_iter().find(|d| d.id == id.as_str()) {
            ui.set_drive_menu_mounted(d.is_mounted());
            ui.set_drive_menu_removable(d.removable);
        }
    });

    on!(on_drive_clicked, |ui, state, id| {
        let disk = state
            .borrow()
            .all_disks()
            .into_iter()
            .find(|d| d.id == id.as_str());
        let Some(disk) = disk else { return };
        if let Some(mp) = disk.mount_point {
            navigate(&ui, &state, mp, true);
        } else {
            // Mount unmounted partition into /run/media/<name> off-thread
            let weak = ui.as_weak();
            std::thread::spawn(move || {
                let res = if phones::is_phone(&disk) { phones::mount(&disk) } else { disks::mount_partition(&disk) };
                let _ = slint::invoke_from_event_loop(move || {
                    let Some(ui) = weak.upgrade() else { return };
                    with_ui_state(|state| match res {
                        Ok(mp) => {
                            refresh_disks_cache(&mut state.borrow_mut());
                            navigate(&ui, state, mp, true);
                        }
                        Err(e) => ui.set_error(e.into()),
                    });
                });
            });
        }
    });

    on!(on_mount_drive, |ui, state, id| {
        ui.invoke_drive_clicked(id);
        let _ = state;
    });

    // Format… : the Disks page of Settings, with this partition's Format sheet open (the one
    // place that formats, with its checks and choice of file system).
    on!(on_format_drive, |ui, state, id| {
        let _ = ui;
        let disk = state.borrow().all_disks().into_iter().find(|d| d.id == id.as_str());
        let Some(dev) = disk.filter(|d| d.removable && !d.is_system && !phones::is_phone(d)).and_then(|d| d.device) else {
            return;
        };
        let _ = std::process::Command::new("favor-settings")
            .args(["--page", "disks", "--format"])
            .arg(dev)
            .spawn();
    });

    on!(on_eject_drive, |ui, state, id| {
        let disk = state
            .borrow()
            .all_disks()
            .into_iter()
            .find(|d| d.id == id.as_str() || d.mount_point.as_ref().is_some_and(|p| p.to_string_lossy() == id.as_str()));
        let Some(disk) = disk else { return };
        let Some(mp) = disk.mount_point.clone() else { return };
        let parent_dev = disk.parent_device.clone();
        let phone = phones::is_phone(&disk);
        let label = disk.label.clone();
        let title = ui.get_t_safe_eject_title().to_string();
        let body = ui.get_t_safe_eject_body().to_string().replace("{}", &label);
        let weak = ui.as_weak();

        std::thread::spawn(move || {
            let res = if phone {
                phones::eject(&mp).inspect(|_| disks::send_desktop_notification(&title, &body))
            } else {
                disks::safe_eject_disk(&mp, parent_dev.as_deref(), &title, &body)
            };
            let _ = slint::invoke_from_event_loop(move || {
                let Some(ui) = weak.upgrade() else { return };
                with_ui_state(|state| match res {
                    Ok(()) => {
                        refresh_disks_cache(&mut state.borrow_mut());
                        ui.set_toast(body.into());
                        let need_nav = state.borrow().tab().current.starts_with(&mp);
                        if need_nav {
                            let home = state.borrow().home.clone();
                            navigate(&ui, state, home, true);
                        } else {
                            push_sidebar(&ui, &state.borrow());
                        }
                    }
                    Err(e) => ui.set_error(e.into()),
                });
            });
        });
    });

    on!(on_drive_properties, |ui, state, id| {
        let disk = state
            .borrow()
            .all_disks()
            .into_iter()
            .find(|d| d.id == id.as_str());
        if let Some(d) = disk {
            let p = d
                .mount_point
                .clone()
                .or_else(|| d.device.clone())
                .unwrap_or_else(|| state.borrow().sys.drive_c());
            open_properties_for(&ui, &state, p, Some(d));
        }
    });

    // Network Places (Other Locations, Connect dialog, background mount/unmount)
    on!(on_net_address_edited, |ui, state, _text| {
        let _ = state;
        if !ui.get_net_connect_hint().is_empty() {
            ui.set_net_connect_hint(SharedString::new());
        }
    });

    on!(on_net_connect_address_submit, |ui, state, text| {
        match sys_net::parse_address(text.as_str()) {
            Ok(addr) => {
                ui.set_net_connect_hint(SharedString::new());
                ui.set_net_help_open(false);
                open_net_auth_dialog(&ui, &state, addr, false);
            }
            Err(err) => {
                ui.set_net_connect_hint(format_net_parse_error(&ui, &err).into());
            }
        }
    });

    on!(on_net_connect_recent, |ui, state, addr_str| {
        match sys_net::parse_address(addr_str.as_str()) {
            Ok(addr) => {
                ui.set_net_connect_hint(SharedString::new());
                ui.set_net_help_open(false);
                open_net_auth_dialog(&ui, &state, addr, true);
            }
            Err(err) => {
                ui.set_net_connect_hint(format_net_parse_error(&ui, &err).into());
            }
        }
    });

    on!(on_net_remove_recent, |ui, state, addr_str| {
        let mut st = state.borrow_mut();
        let data_dir = st.net_data_dir.clone();
        netplaces::remove_recent_server(&data_dir, &mut st.net_recent, addr_str.as_str());
        st.net_passwords.remove(addr_str.as_str());
        push_sidebar(&ui, &st);
    });

    on!(on_net_auth_submit, |ui, state| {
        spawn_net_mount(&ui, &state);
    });

    on!(on_net_auth_cancel, |ui, state| {
        {
            let mut st = state.borrow_mut();
            st.net_connect_gen.fetch_add(1, Ordering::Relaxed);
            st.net_pending_addr = None;
        }
        ui.set_net_auth(NetAuthUi::default());
    });

    on!(on_disconnect_net_place, |ui, state, mount_point| {
        let _ = state;
        let mp = PathBuf::from(mount_point.as_str());
        let weak = ui.as_weak();
        let toast_msg = ui.get_t_net_disconnected().to_string();
        std::thread::spawn(move || {
            let res = sys_net::unmount(&mp);
            let _ = slint::invoke_from_event_loop(move || {
                let Some(ui) = weak.upgrade() else { return };
                with_ui_state(|state| match res {
                    Ok(()) => {
                        let need_nav = {
                            let mut st = state.borrow_mut();
                            refresh_net_mounted(&mut st);
                            st.tab().current.starts_with(&mp)
                        };
                        ui.set_toast(toast_msg.into());
                        if need_nav {
                            navigate(&ui, state, PathBuf::from(LOC_OTHER_LOCATIONS), true);
                        } else {
                            push_sidebar(&ui, &state.borrow());
                        }
                    }
                    Err(err) => ui.set_error(format_net_mount_error(&ui, &err).into()),
                });
            });
        });
    });

    on!(on_toggle_tag_on_selected, |ui, state, tag_id| {
        let mut st = state.borrow_mut();
        let paths = st.selected_paths();
        for p in paths {
            st.store.toggle_tag(&p, tag_id.as_str());
        }
        push_sidebar(&ui, &st);
        if st.tab().view.group_by == GroupBy::Tag {
            rebuild_display_rows(&ui, &mut st);
        }
        push_viewport(&ui, &mut st);
    });

    // Search & Finder Type-Ahead
    on!(on_toggle_search, |ui, state| {
        let mut st = state.borrow_mut();
        let tab = st.tab_mut();
        tab.search_open = !tab.search_open;
        tab.type_ahead.clear();
        if !tab.search_open {
            tab.search_text.clear();
            tab.search_hits.clear();
            tab.search_type = TypeFilter::All;
            tab.search_date = DateFilter::Any;
            tab.search_busy = false;
            st.search_gen.fetch_add(1, Ordering::Relaxed);
            rebuild_display_rows(&ui, &mut st);
            sync_tab_ui_props(&ui, &st);
            push_viewport(&ui, &mut st);
        } else {
            sync_tab_ui_props(&ui, &st);
        }
    });

    on!(on_search_changed, |ui, state, text| {
        state.borrow_mut().tab_mut().search_text = text.to_string();
        trigger_search(&ui, &state);
    });

    on!(on_set_search_type, |ui, state, idx| {
        state.borrow_mut().tab_mut().search_type = TypeFilter::from_index(idx);
        trigger_search(&ui, &state);
    });

    on!(on_set_search_date, |ui, state, idx| {
        state.borrow_mut().tab_mut().search_date = DateFilter::from_index(idx);
        trigger_search(&ui, &state);
    });

    on!(on_type_ahead_char, |ui, state, ch| {
        let scroll_target = {
            let mut st = state.borrow_mut();
            let now = Instant::now();
            let tab = st.tab_mut();
            let expired = tab
                .type_ahead_at
                .is_none_or(|t| now.duration_since(t) > Duration::from_millis(1300));
            if expired {
                tab.type_ahead.clear();
            }
            tab.type_ahead.push_str(ch.as_str());
            tab.type_ahead_at = Some(now);
            let needle = tab.type_ahead.to_lowercase();

            // Match first display row starting with typed prefix.
            let found = tab.display_rows.iter().enumerate().find_map(|(i, r)| {
                let e = r.entry.as_ref()?;
                e.name.to_lowercase().starts_with(&needle).then_some((i, r.vy, r.vh))
            });
            if let Some((idx, vy, vh)) = found {
                tab.selected.clear();
                tab.selected.insert(idx);
                tab.selection_anchor = Some(idx);
                tab.selection_focus = Some(idx);
                tab.gallery_row = Some(idx);
                push_viewport(&ui, &mut st);
                Some((vy, vh))
            } else {
                push_status_bar(&ui, &st);
                None
            }
        };
        if let Some((vy, vh)) = scroll_target {
            ui.invoke_scroll_view_to_y(vy, vh);
        }
    });

    on!(on_type_ahead_clear, |ui, state| {
        let mut st = state.borrow_mut();
        st.tab_mut().type_ahead.clear();
        st.tab_mut().type_ahead_at = None;
        push_status_bar(&ui, &st);
    });

    // Selection (Click, Ctrl, Shift, Marquee, Invert, Keyboard Arrows/Home/End/PgUp/PgDn)
    on!(on_select, |ui, state, idx, ctrl, shift| {
        let mut st = state.borrow_mut();
        let i = idx as usize;
        if i >= st.tab().display_rows.len() || st.tab().display_rows[i].is_group {
            return;
        }
        {
            let tab = st.tab_mut();
            if shift {
                let anchor = tab.selection_anchor.unwrap_or(i);
                let (lo, hi) = (anchor.min(i), anchor.max(i));
                if !ctrl {
                    tab.selected.clear();
                }
                for k in lo..=hi {
                    if tab.display_rows.get(k).is_some_and(|r| !r.is_group) {
                        tab.selected.insert(k);
                    }
                }
                tab.selection_focus = Some(i);
            } else if ctrl {
                if !tab.selected.remove(&i) {
                    tab.selected.insert(i);
                }
                tab.selection_anchor = Some(i);
                tab.selection_focus = Some(i);
            } else {
                tab.selected.clear();
                tab.selected.insert(i);
                tab.selection_anchor = Some(i);
                tab.selection_focus = Some(i);
            }
            tab.gallery_row = Some(i);
        }
        push_viewport(&ui, &mut st);
    });

    on!(on_marquee_select, |ui, state, x1, y1, x2, y2, additive| {
        let mut st = state.borrow_mut();
        {
            let tab = st.tab_mut();
            if !additive {
                tab.selected.clear();
            }
            let mut first = None;
            for (i, r) in tab.display_rows.iter().enumerate() {
                if r.is_group {
                    continue;
                }
                let rx2 = r.vx + r.vw;
                let ry2 = r.vy + r.vh;
                let intersects = r.vx < x2 && rx2 > x1 && r.vy < y2 && ry2 > y1;
                if intersects {
                    tab.selected.insert(i);
                    if first.is_none() {
                        first = Some(i);
                    }
                }
            }
            if let Some(f) = first {
                tab.selection_focus = Some(f);
                if tab.selection_anchor.is_none() {
                    tab.selection_anchor = Some(f);
                }
            }
        }
        push_viewport(&ui, &mut st);
    });

    on!(on_select_all, |ui, state| {
        let mut st = state.borrow_mut();
        let all: HashSet<usize> = st
            .tab()
            .display_rows
            .iter()
            .enumerate()
            .filter(|(_, r)| !r.is_group)
            .map(|(i, _)| i)
            .collect();
        st.tab_mut().selected = all;
        push_viewport(&ui, &mut st);
    });

    // Select by pattern (Ctrl+S): the selection follows the pattern as it is typed; Cancel
    // brings back what was selected before.
    on!(on_select_pattern, |ui, state, pattern, phase| {
        let mut st = state.borrow_mut();
        match phase {
            0 => {
                let prev = st.tab().selected.clone();
                st.pattern_prev = Some(prev);
            }
            2 => {
                if let Some(prev) = st.pattern_prev.take() {
                    st.tab_mut().selected = prev;
                }
                push_viewport(&ui, &mut st);
                return;
            }
            3 => {
                st.pattern_prev = None;
                return;
            }
            _ => {}
        }
        let pats = pattern_parts(&pattern);
        let rows = &st.tab().display_rows;
        let trashed = &st.tab().trashed;
        let picked: HashSet<usize> = rows
            .iter()
            .enumerate()
            .filter(|(_, r)| !r.is_group)
            .filter(|(_, r)| {
                let name = match (&r.entry, r.trashed_idx) {
                    (Some(e), _) => e.name.as_str(),
                    (None, Some(t)) => trashed.get(t).map(|t| t.name.as_str()).unwrap_or(""),
                    _ => "",
                };
                !pats.is_empty() && pats.iter().any(|p| glob_match(p, &name.to_lowercase()))
            })
            .map(|(i, _)| i)
            .collect();
        st.tab_mut().selected = picked;
        push_viewport(&ui, &mut st);
    });

    on!(on_invert_selection, |ui, state| {
        let mut st = state.borrow_mut();
        let inverted: HashSet<usize> = st
            .tab()
            .display_rows
            .iter()
            .enumerate()
            .filter(|(i, r)| !r.is_group && !st.tab().selected.contains(i))
            .map(|(i, _)| i)
            .collect();
        st.tab_mut().selected = inverted;
        push_viewport(&ui, &mut st);
    });

    on!(on_clear_selection, |ui, state| {
        let mut st = state.borrow_mut();
        if !st.tab().selected.is_empty() {
            st.tab_mut().selected.clear();
            st.tab_mut().selection_anchor = None;
            st.tab_mut().selection_focus = None;
            push_viewport(&ui, &mut st);
        }
    });

    on!(on_move_focus, |ui, state, dir, shift| {
        let mode = state.borrow().tab().view.mode;
        if mode == ViewMode::Gallery {
            let delta = match dir.as_str() {
                "left" | "up" => -1,
                "right" | "down" => 1,
                "home" => -10_000,
                "end" => 10_000,
                "pgup" => -5,
                "pgdn" => 5,
                _ => 0,
            };
            if delta != 0 {
                ui.invoke_step_gallery(delta);
            }
            return;
        }
        if mode == ViewMode::Columns {
            // Arrow navigation across Miller columns
            let next_sel = {
                let st = state.borrow();
                let tab = st.tab();
                let col_idx = tab
                    .miller_selected
                    .iter()
                    .rposition(|s| s.is_some())
                    .unwrap_or_else(|| tab.miller_entries.len().saturating_sub(1));
                let cur_ii = tab.miller_selected.get(col_idx).copied().flatten().unwrap_or(0);
                let col_len = tab.miller_entries.get(col_idx).map(|v| v.len()).unwrap_or(0);
                match dir.as_str() {
                    "up" if col_len > 0 => Some((col_idx as i32, cur_ii.saturating_sub(1) as i32)),
                    "down" if col_len > 0 => Some((col_idx as i32, (cur_ii + 1).min(col_len - 1) as i32)),
                    "left" if col_idx > 0 => {
                        let pi = tab.miller_selected.get(col_idx - 1).copied().flatten().unwrap_or(0);
                        Some(((col_idx - 1) as i32, pi as i32))
                    }
                    "right" if col_idx + 1 < tab.miller_entries.len() && !tab.miller_entries[col_idx + 1].is_empty() => {
                        Some(((col_idx + 1) as i32, 0))
                    }
                    _ => None,
                }
            };
            if let Some((ci, ii)) = next_sel {
                ui.invoke_select_column_item(ci, ii);
            }
            return;
        }

        // Icons & List keyboard navigation
        let scroll_target = {
            let mut st = state.borrow_mut();
            let selectable: Vec<usize> = st
                .tab()
                .display_rows
                .iter()
                .enumerate()
                .filter(|(_, r)| !r.is_group)
                .map(|(i, _)| i)
                .collect();
            if selectable.is_empty() {
                return;
            }
            let cols = if mode == ViewMode::Icons {
                st.tab().grid_cols.max(1)
            } else {
                1
            };
            let page_rows = ((st.tab().viewport_h / 48.0).floor() as usize).max(4);
            let cur_pos = st
                .tab()
                .selection_focus
                .or_else(|| st.tab().selected.iter().copied().min())
                .and_then(|row_i| selectable.iter().position(|&x| x == row_i));

            let next_pos = match (cur_pos, dir.as_str()) {
                (None, "end") => selectable.len() - 1,
                (None, _) => 0,
                (Some(_), "home") => 0,
                (Some(_), "end") => selectable.len() - 1,
                (Some(p), "left") => p.saturating_sub(1),
                (Some(p), "right") => (p + 1).min(selectable.len() - 1),
                (Some(p), "up") => p.saturating_sub(cols),
                (Some(p), "down") => (p + cols).min(selectable.len() - 1),
                (Some(p), "pgup") => p.saturating_sub(cols * page_rows),
                (Some(p), "pgdn") => (p + cols * page_rows).min(selectable.len() - 1),
                (Some(p), _) => p,
            };
            let target_row = selectable[next_pos];
            let (vy, vh) = (
                st.tab().display_rows[target_row].vy,
                st.tab().display_rows[target_row].vh,
            );
            {
                let tab = st.tab_mut();
                if shift {
                    let anchor = tab.selection_anchor.unwrap_or(target_row);
                    tab.selection_anchor = Some(anchor);
                    let (lo, hi) = (anchor.min(target_row), anchor.max(target_row));
                    tab.selected.clear();
                    for k in lo..=hi {
                        if tab.display_rows.get(k).is_some_and(|r| !r.is_group) {
                            tab.selected.insert(k);
                        }
                    }
                } else {
                    tab.selected.clear();
                    tab.selected.insert(target_row);
                    tab.selection_anchor = Some(target_row);
                }
                tab.selection_focus = Some(target_row);
                tab.gallery_row = Some(target_row);
            }
            push_viewport(&ui, &mut st);
            Some((vy, vh))
        };
        if let Some((vy, vh)) = scroll_target {
            ui.invoke_scroll_view_to_y(vy, vh);
        }
    });

    on!(on_activate, |ui, state, idx| {
        let target = {
            let st = state.borrow();
            let tab = st.tab();
            if tab.in_trash() {
                None
            } else {
                tab.display_rows
                    .get(idx as usize)
                    .and_then(|r| r.entry.as_ref())
                    .map(|e| (e.path.clone(), e.kind))
            }
        };
        if let Some((path, kind)) = target {
            open_path(&ui, &state, path, kind);
        }
    });

    on!(on_middle_click, |ui, state, idx| {
        let folder = {
            let st = state.borrow();
            if idx < 0 {
                st.selected_entries()
                    .into_iter()
                    .find(|e| e.is_dir)
                    .map(|e| e.path)
            } else {
                st.tab()
                    .display_rows
                    .get(idx as usize)
                    .and_then(|r| r.entry.as_ref())
                    .filter(|e| e.is_dir)
                    .map(|e| e.path.clone())
            }
        };
        if let Some(dir) = folder {
            open_new_tab(&ui, &state, dir);
        }
    });

    on!(on_toggle_expand, |ui, state, idx| {
        let mut st = state.borrow_mut();
        let path = match st
            .tab()
            .display_rows
            .get(idx as usize)
            .and_then(|r| r.entry.as_ref())
            .filter(|e| e.is_dir)
        {
            Some(e) => e.path.clone(),
            None => return,
        };
        let drive_c = st.sys.drive_c();
        let show_hidden = st.show_hidden;
        let sort = st.tab().view.sort;
        let desc = st.tab().view.descending;
        let ff = st.tab().view.folders_first;
        if st.tab().expanded.contains_key(&path) {
            st.tab_mut().expanded.remove(&path);
        } else if let Ok(children) =
            fsops::list_with_sysroot(&path, Some(&drive_c), show_hidden, sort, desc, ff)
        {
            st.tab_mut().expanded.insert(path, children);
        }
        rebuild_display_rows(&ui, &mut st);
        push_viewport(&ui, &mut st);
        update_watcher(&st);
    });

    on!(on_open_selected, |ui, state| {
        let targets: Vec<(PathBuf, Kind)> = {
            let st = state.borrow();
            if st.tab().in_trash() {
                return;
            }
            if st.tab().view.mode == ViewMode::Columns {
                st.tab()
                    .miller_entries
                    .iter()
                    .zip(st.tab().miller_selected.iter())
                    .rev()
                    .find_map(|(list, sel)| sel.and_then(|i| list.get(i)))
                    .map(|e| vec![(e.path.clone(), e.kind)])
                    .unwrap_or_default()
            } else {
                st.selected_entries()
                    .into_iter()
                    .map(|e| (e.path, e.kind))
                    .collect()
            }
        };
        if let [(p, k)] = targets.as_slice() {
            open_path(&ui, &state, p.clone(), *k);
        } else {
            for (p, k) in targets.into_iter().filter(|(_, k)| !k.is_folder()) {
                open_path(&ui, &state, p, k);
            }
        }
    });

    on!(on_step_gallery, |ui, state, delta| {
        let mut st = state.borrow_mut();
        let items: Vec<usize> = st
            .tab()
            .display_rows
            .iter()
            .enumerate()
            .filter(|(_, r)| !r.is_group)
            .map(|(i, _)| i)
            .collect();
        if items.is_empty() {
            return;
        }
        let cur_pos = st
            .tab()
            .gallery_row
            .and_then(|r| items.iter().position(|&x| x == r))
            .unwrap_or(0);
        let next_pos = (cur_pos as i32 + delta).clamp(0, items.len() as i32 - 1) as usize;
        let row_idx = items[next_pos];
        {
            let tab = st.tab_mut();
            tab.gallery_row = Some(row_idx);
            tab.selected.clear();
            tab.selected.insert(row_idx);
            tab.selection_focus = Some(row_idx);
        }
        push_viewport(&ui, &mut st);
    });

    // Miller Columns
    on!(on_select_column_item, |ui, state, ci, ii| {
        let mut st = state.borrow_mut();
        let (ci, ii) = (ci as usize, ii as usize);
        let entry = match st
            .tab()
            .miller_entries
            .get(ci)
            .and_then(|v| v.get(ii))
            .cloned()
        {
            Some(e) => e,
            None => return,
        };
        let drive_c = st.sys.drive_c();
        let show_hidden = st.show_hidden;
        let sort = st.tab().view.sort;
        let desc = st.tab().view.descending;
        let ff = st.tab().view.folders_first;
        {
            let tab = st.tab_mut();
            tab.miller_chain.truncate(ci + 1);
            tab.miller_entries.truncate(ci + 1);
            tab.miller_selected.truncate(ci + 1);
            if let Some(s) = tab.miller_selected.get_mut(ci) {
                *s = Some(ii);
            }
            if entry.is_dir {
                let children = fsops::list_with_sysroot(
                    &entry.path,
                    Some(&drive_c),
                    show_hidden,
                    sort,
                    desc,
                    ff,
                )
                .unwrap_or_default();
                tab.miller_chain.push(entry.path.clone());
                tab.miller_entries.push(children);
                tab.miller_selected.push(None);
                tab.current = entry.path.clone();
            } else if let Some(dir) = tab.miller_chain.get(ci).cloned() {
                tab.current = dir;
            }
        }
        push_breadcrumbs(&ui, &st);
        push_tabs(&ui, &st);
        push_miller_columns(&ui, &mut st);
        push_status_bar(&ui, &st);
    });

    on!(on_activate_column_item, |ui, state, ci, ii| {
        let entry = {
            let st = state.borrow();
            st.tab()
                .miller_entries
                .get(ci as usize)
                .and_then(|v| v.get(ii as usize))
                .cloned()
        };
        if let Some(e) = entry {
            if !e.is_dir {
                open_path(&ui, &state, e.path, e.kind);
            }
        }
    });

    on!(on_middle_column_item, |ui, state, ci, ii| {
        let dir = {
            let st = state.borrow();
            st.tab()
                .miller_entries
                .get(ci as usize)
                .and_then(|v| v.get(ii as usize))
                .filter(|e| e.is_dir)
                .map(|e| e.path.clone())
        };
        if let Some(d) = dir {
            open_new_tab(&ui, &state, d);
        }
    });

    // File Operations (New Folder, New Folder With Selection, Templates, Rename/Batch Rename,
    // Copy/Cut/Paste with system clipboard, Duplicate, Compress/Extract, Undo/Redo, Delete/Trash)
    on!(on_new_folder, |ui, state| {
        let mut st = state.borrow_mut();
        if st.tab().is_virtual() {
            return;
        }
        st.naming_mode = Some(NamingMode::NewFolder);
        let base = ui.get_t_new_folder();
        let p = fsops::unique_name(&st.tab().current, &base);
        let name = p
            .file_name()
            .unwrap_or_default()
            .to_string_lossy()
            .into_owned();
        ui.set_name_title(ui.get_t_new_folder());
        ui.set_name_select_end(name.len() as i32);
        ui.set_name_text(name.into());
        ui.set_naming(true);
    });

    on!(on_new_folder_with_selection, |ui, state| {
        let res = {
            let mut st = state.borrow_mut();
            if st.tab().is_virtual() {
                return;
            }
            let sources = st.selected_paths();
            if sources.is_empty() {
                return;
            }
            let cur = st.tab().current.clone();
            let base = ui.get_t_new_folder().to_string();
            let folder = fsops::unique_name(&cur, &base);
            if let Err(e) = std::fs::create_dir(&folder) {
                Err(e.to_string())
            } else {
                fsops::adopt_parent_owner(&folder);
                let mut moved = Vec::new();
                for s in sources {
                    if let Some(n) = s.file_name() {
                        let dst = fsops::unique_name(&folder, &n.to_string_lossy());
                        if std::fs::rename(&s, &dst).is_ok() {
                            moved.push((s, dst));
                        }
                    }
                }
                st.undo_stack.push(UndoAction::GroupIntoFolder {
                    folder: folder.clone(),
                    moved,
                });
                Ok(folder)
            }
        };
        match res {
            Ok(folder) => {
                refresh_active_tab(&ui, &state, false);
                // Immediately enter rename mode for the newly created group folder (Finder style)
                let name = folder
                    .file_name()
                    .unwrap_or_default()
                    .to_string_lossy()
                    .into_owned();
                state.borrow_mut().naming_mode = Some(NamingMode::RenameFile(folder));
                ui.set_name_title(ui.get_t_new_folder_sel());
                ui.set_name_select_end(name.len() as i32);
                ui.set_name_text(name.into());
                ui.set_naming(true);
            }
            Err(e) => ui.set_error(e.into()),
        }
    });

    on!(on_new_from_template, |ui, state, tpl_path| {
        let cur = {
            let st = state.borrow();
            if st.tab().is_virtual() {
                return;
            }
            st.tab().current.clone()
        };
        let tpl = (!tpl_path.is_empty()).then(|| PathBuf::from(tpl_path.as_str()));
        let default_name = ui.get_t_new_document_name().to_string();
        match fsops::create_from_template(&cur, tpl.as_deref(), &default_name) {
            Ok(created) => {
                state.borrow_mut().undo_stack.push(UndoAction::Create {
                    created: created.clone(),
                    is_dir: false,
                    snapshot: std::fs::read(&created).ok(),
                });
                refresh_active_tab(&ui, &state, false);
                let name = created
                    .file_name()
                    .unwrap_or_default()
                    .to_string_lossy()
                    .into_owned();
                let stem_end = fsops::rename_stem_selection_bytes(&name, false);
                state.borrow_mut().naming_mode = Some(NamingMode::RenameFile(created));
                ui.set_name_title(ui.get_t_rename());
                ui.set_name_select_end(stem_end as i32);
                ui.set_name_text(name.into());
                ui.set_naming(true);
            }
            Err(e) => ui.set_error(e.to_string().into()),
        }
    });

    on!(on_rename, |ui, state| {
        let (in_trash, paths) = {
            let st = state.borrow();
            (st.tab().in_trash(), st.selected_paths())
        };
        if in_trash || paths.is_empty() {
            return;
        }
        if paths.len() >= 2 {
            open_batch_rename_dialog(&ui, &state);
            return;
        }
        let one = paths[0].clone();
        let name = one
            .file_name()
            .unwrap_or_default()
            .to_string_lossy()
            .into_owned();
        let stem_end = fsops::rename_stem_selection_bytes(&name, one.is_dir());
        state.borrow_mut().naming_mode = Some(NamingMode::RenameFile(one));
        ui.set_name_title(ui.get_t_rename());
        ui.set_name_select_end(stem_end as i32);
        ui.set_name_text(name.into());
        ui.set_naming(true);
    });

    on!(on_name_accepted, |ui, state, name| {
        let trimmed = name.trim().to_string();
        let mode = state.borrow_mut().naming_mode.take();
        match mode {
            Some(NamingMode::RenameBookmark(path)) => {
                if !trimmed.is_empty() {
                    let mut st = state.borrow_mut();
                    st.store.rename_bookmark(&path, trimmed);
                    push_sidebar(&ui, &st);
                }
                ui.set_naming(false);
            }
            Some(NamingMode::RenameFile(path)) => {
                if !fsops::valid_name(&trimmed) {
                    state.borrow_mut().naming_mode = Some(NamingMode::RenameFile(path));
                    ui.set_error(ui.get_t_bad_name());
                    return;
                }
                let r = fsops::rename(&path, &trimmed);
                ui.set_naming(false);
                match r {
                    Ok(new_path) => {
                        if new_path != path {
                            state.borrow_mut().undo_stack.push(UndoAction::Rename {
                                pairs: vec![(path, new_path)],
                            });
                        }
                        refresh_active_tab(&ui, &state, false);
                    }
                    Err(e) => ui.set_error(e.to_string().into()),
                }
            }
            Some(NamingMode::NewFolder) => {
                if !fsops::valid_name(&trimmed) {
                    state.borrow_mut().naming_mode = Some(NamingMode::NewFolder);
                    ui.set_error(ui.get_t_bad_name());
                    return;
                }
                let dir = state.borrow().tab().current.clone();
                let r = fsops::new_folder(&dir, &trimmed);
                ui.set_naming(false);
                match r {
                    Ok(created) => {
                        state.borrow_mut().undo_stack.push(UndoAction::Create {
                            created,
                            is_dir: true,
                            snapshot: None,
                        });
                        refresh_active_tab(&ui, &state, false);
                    }
                    Err(e) => ui.set_error(e.to_string().into()),
                }
            }
            None => ui.set_naming(false),
        }
    });

    // Batch Rename
    on!(on_open_batch_rename, |ui, state| {
        open_batch_rename_dialog(&ui, &state);
    });

    on!(on_batch_spec_changed, |ui, state| {
        recompute_batch_preview(&ui, &mut state.borrow_mut());
    });

    on!(on_batch_apply, |ui, state| {
        let res = {
            let mut st = state.borrow_mut();
            let Some(preview) = st.batch_preview.take() else {
                return;
            };
            match batch_rename::apply_batch_rename(&preview) {
                Ok(pairs) => {
                    if !pairs.is_empty() {
                        st.undo_stack.push(UndoAction::Rename { pairs });
                    }
                    Ok(())
                }
                Err(e) => Err(e.to_string()),
            }
        };
        ui.set_batch_open(false);
        refresh_active_tab(&ui, &state, false);
        if let Err(e) = res {
            ui.set_error(e.into());
        }
    });

    // Copy / Cut / Paste (System clipboard `x-special/gnome-copied-files` + `text/uri-list`)
    on!(on_copy, |ui, state| {
        let mut st = state.borrow_mut();
        let paths = st.selected_paths();
        if paths.is_empty() {
            return;
        }
        clipboard::remember_given(clipboard::Given::Clipboard, &paths);
        clipboard::write_system_file_clipboard(&paths, false);
        st.clipboard = paths;
        st.clip_cut = false;
        ui.set_clipboard_files(-1);
        push_viewport(&ui, &mut st);
    });

    on!(on_cut, |ui, state| {
        let mut st = state.borrow_mut();
        let paths = st.selected_paths();
        if paths.is_empty() {
            return;
        }
        clipboard::remember_given(clipboard::Given::Clipboard, &paths);
        clipboard::write_system_file_clipboard(&paths, true);
        st.clipboard = paths;
        st.clip_cut = true;
        ui.set_clipboard_files(-1);
        push_viewport(&ui, &mut st);
    });

    on!(on_ask_clipboard, |ui, state| {
        if state.borrow().sync_io {
            return;
        }
        let weak = ui.as_weak();
        std::thread::spawn(move || {
            let files = clipboard::read_system_clipboard().has_files().map_or(-1, i32::from);
            let _ = weak.upgrade_in_event_loop(move |ui| ui.set_clipboard_files(files));
        });
    });

    on!(on_paste, |ui, state, into_selected| {
        let (items, dir, cut, foreign) = {
            let mut st = state.borrow_mut();
            if st.tab().is_virtual() {
                return;
            }
            // "Paste into folder": the selected folder, not the one that is open.
            let into = if into_selected {
                st.selected_entries().into_iter().find(|e| e.is_dir).map(|e| e.path)
            } else {
                None
            };
            let dir = into.unwrap_or_else(|| st.tab().current.clone());
            // Prefer system clipboard when available so files copied in other apps paste cleanly!
            let from_sys = if st.sync_io {
                None
            } else {
                match clipboard::read_system_clipboard() {
                    clipboard::SystemClipboard::Files(fc) => Some(fc),
                    // Something else was copied since: the files copied here before are not meant.
                    clipboard::SystemClipboard::Other => return,
                    clipboard::SystemClipboard::Unknown => None,
                }
            };
            if let Some(fc) = from_sys {
                if fc.cut {
                    st.clipboard.clear();
                    st.clip_cut = false;
                }
                let foreign = !clipboard::was_given(clipboard::Given::Clipboard, &fc.paths);
                (fc.paths, dir, fc.cut, foreign)
            } else {
                if st.clipboard.is_empty() {
                    return;
                }
                let items = st.clipboard.clone();
                let cut = st.clip_cut;
                if cut {
                    st.clipboard.clear();
                    st.clip_cut = false;
                }
                (items, dir, cut, false)
            }
        };
        // Copied and pasted into the folder they are in: copies next to them (as Explorer does),
        // not a "file already exists" question about each.
        let mode = if cut {
            TransferMode::Move
        } else if items.iter().all(|p| p.parent() == Some(dir.as_path())) {
            TransferMode::Duplicate
        } else {
            TransferMode::Copy
        };
        spawn_transfer_job_as(&ui, &state, items, dir, mode, foreign);
    });

    on!(on_set_wallpaper, |ui, state| {
        let (target, root) = {
            let st = state.borrow();
            (st.selected_paths().into_iter().next(), st.sys.root_dir().to_path_buf())
        };
        let Some(target) = target else { return };
        let mut s = favor_config::Settings::load(&root);
        s.appearance.wallpaper_image = target.to_string_lossy().into_owned();
        match s.save(&root) {
            Ok(()) => ui.set_toast(ui.get_t_wallpaper_set()),
            Err(e) => ui.set_error(e.to_string().into()),
        }
    });

    on!(on_make_link, |ui, state| {
        let (items, dir) = {
            let st = state.borrow();
            if st.tab().is_virtual() {
                return;
            }
            (st.selected_paths(), st.tab().current.clone())
        };
        let tpl = ui.get_t_link_to().to_string();
        let mut made = None;
        for p in items {
            let Some(name) = p.file_name() else { continue };
            let dst = fsops::unique_name(&dir, &tpl.replace("{}", &name.to_string_lossy()));
            match std::os::unix::fs::symlink(&p, &dst) {
                Ok(()) => {
                    fsops::adopt_parent_owner(&dst);
                    state.borrow_mut().undo_stack.push(UndoAction::Create {
                        created: dst.clone(),
                        is_dir: false,
                        snapshot: None,
                    });
                    made = Some(dst);
                }
                Err(e) => ui.set_error(e.to_string().into()),
            }
        }
        if let Some(dst) = made {
            state.borrow_mut().tab_mut().pending_select = Some(dst);
            refresh_active_tab(&ui, &state, false);
        }
    });

    on!(on_duplicate, |ui, state| {
        let (items, dir) = {
            let st = state.borrow();
            if st.tab().is_virtual() {
                return;
            }
            (st.selected_paths(), st.tab().current.clone())
        };
        if !items.is_empty() {
            spawn_transfer_job(&ui, &state, items, dir, TransferMode::Duplicate);
        }
    });

    // Archives: Compress & Extract
    on!(on_compress_selected, |ui, state| {
        let (items, dir) = {
            let st = state.borrow();
            if st.tab().is_virtual() {
                return;
            }
            (st.selected_paths(), st.tab().current.clone())
        };
        if items.is_empty() {
            return;
        }
        // The window asks for the name, format and an optional password.
        let fallback = ui.get_t_archive_stem().to_string();
        let def = archive::default_zip_path(&items, &dir, &fallback);
        let stem = def.file_name().map(|n| n.to_string_lossy().trim_end_matches(".zip").to_string()).unwrap_or(fallback);
        state.borrow_mut().pack_pending = Some((items, dir));
        ui.set_compress_name(stem.into());
        ui.set_compress_password(SharedString::new());
        ui.set_compress_open(true);
    });

    on!(on_unlock_submit, |ui, state, password| {
        ui.set_unlock_open(false);
        let pending = state.borrow_mut().unlock_pending.take();
        ui.set_unlock_password(SharedString::new());
        if let Some((archive_path, into)) = pending {
            spawn_extract_job_to(&ui, &state, archive_path, into, Some(password.to_string()));
        }
    });

    on!(on_unlock_cancel, |ui, state| {
        ui.set_unlock_open(false);
        ui.set_unlock_password(SharedString::new());
        state.borrow_mut().unlock_pending = None;
    });

    on!(on_dest_start, |ui, state, kind| {
        let kind = match kind {
            1 => DestPick::Move,
            2 => DestPick::Extract,
            _ => DestPick::Copy,
        };
        let items: Vec<PathBuf> = {
            let st = state.borrow();
            if st.tab().in_trash() {
                return;
            }
            let sel = st.selected_paths();
            if kind == DestPick::Extract {
                sel.into_iter().filter(|p| archive::detect_archive_format(p).is_some()).collect()
            } else {
                sel
            }
        };
        dest_open(&ui, &state, kind, items);
    });

    on!(on_dest_go, |ui, state, path| {
        dest_show(&ui, &state, PathBuf::from(path.as_str()));
    });

    on!(on_dest_up, |ui, state| {
        let up = state.borrow().dest_dir.parent().map(Path::to_path_buf);
        if let Some(up) = up {
            dest_show(&ui, &state, up);
        }
    });

    on!(on_dest_open_entry, |ui, state, i| {
        use slint::Model;
        if let Some(e) = ui.get_dest_entries().row_data(i as usize) {
            let dir = state.borrow().dest_dir.join(e.name.as_str());
            dest_show(&ui, &state, dir);
        }
    });

    on!(on_dest_accept, |ui, state| {
        use slint::Model;
        ui.set_dest_open(false);
        let (pick, dir) = {
            let mut st = state.borrow_mut();
            let sel = ui.get_dest_selected();
            let dir = match ui.get_dest_entries().row_data(sel.max(0) as usize) {
                Some(e) if sel >= 0 => st.dest_dir.join(e.name.as_str()),
                _ => st.dest_dir.clone(),
            };
            let pick = st.dest_pick.take();
            if let Some((kind, _)) = &pick {
                st.dest_last.insert(*kind, dir.clone());
            }
            (pick, dir)
        };
        let Some((kind, items)) = pick else { return };
        match kind {
            DestPick::Copy => spawn_transfer_job(&ui, &state, items, dir, TransferMode::Copy),
            DestPick::Move => spawn_transfer_job(&ui, &state, items, dir, TransferMode::Move),
            DestPick::Extract => {
                for a in items {
                    spawn_extract_job_to(&ui, &state, a, Some(dir.clone()), None);
                }
            }
        }
    });

    on!(on_dest_cancel, |ui, state| {
        ui.set_dest_open(false);
        state.borrow_mut().dest_pick = None;
    });

    on!(on_compress_submit, |ui, state, name, fmt, password| {
        ui.set_compress_open(false);
        let Some((items, dir)) = state.borrow_mut().pack_pending.take() else { return };
        let format = match fmt {
            1 => archive::PackFormat::SevenZ,
            2 => archive::PackFormat::TarXz,
            _ => archive::PackFormat::Zip,
        };
        let spec = PackSpec { name: name.to_string(), format, password: password.to_string() };
        ui.set_compress_password(SharedString::new());
        spawn_compress_job(&ui, &state, items, dir, Some(spec));
    });

    on!(on_mount_image_selected, |ui, state| {
        let target = state.borrow().selected_paths().into_iter().next();
        if let Some(p) = target.filter(|p| disks::is_disk_image(p)) {
            mount_image_and_show(&ui, &state, &p);
        }
    });

    on!(on_extract_selected, |ui, state| {
        let target = state.borrow().selected_paths().into_iter().next();
        if let Some(p) = target {
            if archive::detect_archive_format(&p).is_some() {
                spawn_extract_job(&ui, &state, p);
            }
        }
    });

    // Undo / Redo (Ctrl+Z / Ctrl+Shift+Z)
    on!(on_undo, |ui, state| {
        undo_in_background(&ui, &state, false);
    });

    on!(on_redo, |ui, state| {
        undo_in_background(&ui, &state, true);
    });

    // Delete (Trash with Undo, Shift+Delete permanent with confirm, Linux apps guard)
    on!(on_delete, |ui, state, permanent| {
        let (in_trash, count, paths, touches_linux_apps) = {
            let st = state.borrow();
            let paths = st.selected_paths();
            let linux_apps = paths.iter().any(|p| fsops::is_linux_apps_path(&st.sys, p));
            (st.tab().in_trash(), st.tab().selected.len(), paths, linux_apps)
        };
        if count == 0 {
            return;
        }
        if in_trash {
            state.borrow_mut().confirm_action = Some(ConfirmAction::DeleteTrashSelected);
            ui.set_confirm_text(format!("{} ({count})", ui.get_t_delete_forever_q()).into());
            ui.set_confirm_detail(ui.get_t_cannot_undo());
            ui.set_confirm_ok_label(ui.get_t_delete_btn());
            ui.set_confirming(true);
            return;
        }
        if touches_linux_apps {
            state.borrow_mut().confirm_action = Some(if permanent {
                ConfirmAction::DeleteForever(paths)
            } else {
                ConfirmAction::TrashProtectedLinuxApps(paths)
            });
            ui.set_confirm_text(ui.get_t_linux_apps_warn_title());
            ui.set_confirm_detail(ui.get_t_linux_apps_warn_body());
            ui.set_confirm_ok_label(if permanent {
                ui.get_t_delete_btn()
            } else {
                ui.get_t_move_to_trash_btn()
            });
            ui.set_confirming(true);
            return;
        }
        if permanent {
            state.borrow_mut().confirm_action = Some(ConfirmAction::DeleteForever(paths));
            ui.set_confirm_text(format!("{} ({count})", ui.get_t_delete_forever_q()).into());
            ui.set_confirm_detail(ui.get_t_cannot_undo());
            ui.set_confirm_ok_label(ui.get_t_delete_btn());
            ui.set_confirming(true);
            return;
        }

        // Move to Trash (undoable!)
        trash_in_background(&ui, &state, paths);
    });

    on!(on_confirmed, |ui, state| {
        ui.set_confirming(false);
        let action = state.borrow_mut().confirm_action.take();
        match action {
            Some(ConfirmAction::EmptyTrash) => {
                favor_config::sound::play(favor_config::sound::event::TRASH_EMPTY);
                delete_in_background(&ui, &state, DeleteWork::EmptyTrash);
            }
            Some(ConfirmAction::DeleteTrashSelected) => {
                let doomed: Vec<fsops::Trashed> = {
                    let st = state.borrow();
                    st.tab()
                        .selected
                        .iter()
                        .filter_map(|&i| {
                            st.tab()
                                .display_rows
                                .get(i)
                                .and_then(|r| r.trashed_idx)
                                .and_then(|ti| st.tab().trashed.get(ti).cloned())
                        })
                        .collect()
                };
                delete_in_background(&ui, &state, DeleteWork::Trashed(doomed));
            }
            Some(ConfirmAction::DeleteForever(paths)) => {
                delete_in_background(&ui, &state, DeleteWork::Paths(paths));
            }
            Some(ConfirmAction::TrashProtectedLinuxApps(paths)) => {
                trash_in_background(&ui, &state, paths);
            }
            None => {}
        }
    });

    on!(on_restore, |ui, state| {
        let items: Vec<fsops::Trashed> = {
            let st = state.borrow();
            st.tab()
                .selected
                .iter()
                .filter_map(|&i| {
                    st.tab()
                        .display_rows
                        .get(i)
                        .and_then(|r| r.trashed_idx)
                        .and_then(|ti| st.tab().trashed.get(ti).cloned())
                })
                .collect()
        };
        if items.is_empty() {
            return;
        }
        let title = ui.get_t_restoring().to_string();
        run_file_work(
            &ui,
            &state,
            title,
            items.len(),
            move |ctrl| {
                let mut err = None;
                for t in items {
                    if let Err(e) = fsops::restore(&t) {
                        err = Some(e.to_string());
                    }
                    ctrl.add_bytes(1);
                }
                err
            },
            |ui, state, err: Option<String>| {
                refresh_active_tab(ui, state, false);
                if let Some(e) = err {
                    ui.set_error(e.into());
                }
            },
        );
    });

    on!(on_empty_trash, |ui, state| {
        state.borrow_mut().confirm_action = Some(ConfirmAction::EmptyTrash);
        ui.set_confirm_text(ui.get_t_empty_trash_q());
        ui.set_confirm_detail(ui.get_t_cannot_undo());
        ui.set_confirm_ok_label(ui.get_t_delete_btn());
        ui.set_confirming(true);
    });

    on!(on_reload, |ui, state| {
        refresh_active_tab(&ui, &state, true);
    });

    on!(on_open_terminal, |ui, state| {
        let _ = ui;
        let dir = {
            let st = state.borrow();
            st.selected_entries()
                .into_iter()
                .find(|e| e.is_dir)
                .map(|e| e.path)
                .unwrap_or_else(|| {
                    if st.tab().is_virtual() {
                        st.home.clone()
                    } else {
                        st.tab().current.clone()
                    }
                })
        };
        let _ = favor_fileops::apps::user_command(&["favor-terminal", "--cwd"]).arg(&dir).spawn();
    });

    on!(on_add_to_apps_menu, |ui, state| {
        let selected = {
            let st = state.borrow();
            st.selected_entries().into_iter().next()
        };
        let Some(entry) = selected else { return };
        if !favor_fileops::icons::can_add_to_apps_menu(&entry.path, entry.is_dir, entry.mode) {
            return;
        }
        let user_data = favor_config::user_data_dir();
        let apps_dir = user_data.join("applications");
        let icons_dir = user_data.join("icons").join("favor-apps");
        match favor_fileops::icons::add_file_to_apps_menu(&entry.path, &apps_dir, &icons_dir) {
            Ok(added) => {
                state.borrow_mut().toast_pin_app_id = Some(added.desktop_id);
                let msg = ui
                    .get_t_added_to_menu()
                    .to_string()
                    .replace("{}", &added.name);
                ui.set_toast(msg.into());
                ui.set_toast_action_label(ui.get_t_pin_to_dock());
            }
            Err(e) => {
                ui.set_error(e.to_string().into());
            }
        }
    });

    on!(on_reveal_selected, |ui, state| {
        let target = state.borrow().selected_paths().into_iter().next();
        if let Some(target) = target {
            let dir = target.parent().map(Path::to_path_buf).unwrap_or_default();
            navigate(&ui, &state, dir, true);
            state.borrow_mut().tab_mut().pending_select = Some(target);
        }
    });

    on!(on_toast_action, |ui, state| {
        let open = state.borrow_mut().toast_open.take();
        if let Some(target) = open {
            ui.set_toast(SharedString::new());
            ui.set_toast_action_label(SharedString::new());
            let (dir, select) = if target.is_dir() {
                (target, None)
            } else {
                (target.parent().map(Path::to_path_buf).unwrap_or_default(), Some(target))
            };
            navigate(&ui, &state, dir, true);
            if let Some(f) = select {
                state.borrow_mut().tab_mut().pending_select = Some(f);
            }
            return;
        }
        let (desktop_id, root) = {
            let mut st = state.borrow_mut();
            (st.toast_pin_app_id.take(), st.sys.root_dir().to_path_buf())
        };
        ui.set_toast_action_label(SharedString::new());
        let Some(id) = desktop_id else {
            ui.set_toast(SharedString::new());
            return;
        };
        match favor_fileops::icons::pin_app_to_dock(&root, &id) {
            Ok(_) => {
                ui.set_toast(ui.get_t_pinned_to_dock());
            }
            Err(e) => {
                ui.set_toast(SharedString::new());
                ui.set_error(e.to_string().into());
            }
        }
    });

    // Quick Look (Spacebar)
    on!(on_open_quicklook, |ui, state| {
        let start_idx = {
            let mut st = state.borrow_mut();
            let sel = st.selected_paths();
            if sel.len() > 1 {
                st.quicklook_paths = sel;
                0
            } else if let Some(one) = sel.into_iter().next() {
                // Allow stepping through all items in current folder starting from selected!
                let all: Vec<PathBuf> = st
                    .tab()
                    .display_rows
                    .iter()
                    .filter_map(|r| r.entry.as_ref().map(|e| e.path.clone()))
                    .collect();
                let pos = all.iter().position(|p| p == &one).unwrap_or(0);
                st.quicklook_paths = all;
                pos
            } else {
                return;
            }
        };
        show_quicklook_index(&ui, &state, start_idx);
    });

    on!(on_close_quicklook, |ui, state| {
        state.borrow().quicklook_gen.fetch_add(1, Ordering::Relaxed);
        let mut ql = ui.get_quicklook();
        ql.open = false;
        ui.set_quicklook(ql);
    });

    on!(on_step_quicklook, |ui, state, delta| {
        let next = {
            let st = state.borrow();
            let len = st.quicklook_paths.len();
            if len <= 1 {
                return;
            }
            ((st.quicklook_idx as i32 + delta).rem_euclid(len as i32)) as usize
        };
        show_quicklook_index(&ui, &state, next);
    });

    // Properties Panel (Ctrl+I)
    on!(on_show_properties, |ui, state| {
        let target = {
            let st = state.borrow();
            if st.tab().view.mode == ViewMode::Columns {
                st.tab()
                    .miller_entries
                    .iter()
                    .zip(st.tab().miller_selected.iter())
                    .rev()
                    .find_map(|(list, sel)| sel.and_then(|i| list.get(i)).map(|e| e.path.clone()))
                    .unwrap_or_else(|| st.tab().current.clone())
            } else {
                st.selected_paths()
                    .into_iter()
                    .next()
                    .unwrap_or_else(|| st.tab().current.clone())
            }
        };
        let drive_match = state
            .borrow()
            .all_disks()
            .into_iter()
            .find(|d| d.mount_point.as_ref() == Some(&target));
        open_properties_for(&ui, &state, target, drive_match);
    });

    on!(on_close_properties, |ui, state| {
        state.borrow().props_size_gen.fetch_add(1, Ordering::Relaxed);
        let mut p = ui.get_props_panel();
        p.open = false;
        ui.set_props_panel(p);
    });

    on!(on_props_rename, |ui, state, new_name| {
        // The field wraps: a pasted line break is no part of a name.
        let trimmed = new_name.replace(['\n', '\r'], " ").trim().to_string();
        let target = state.borrow().props_target.clone();
        let Some(old_path) = target else { return };
        if !fsops::valid_name(&trimmed) {
            ui.set_error(ui.get_t_bad_name());
            return;
        }
        match fsops::rename(&old_path, &trimmed) {
            Ok(new_path) => {
                if new_path != old_path {
                    state.borrow_mut().undo_stack.push(UndoAction::Rename {
                        pairs: vec![(old_path, new_path.clone())],
                    });
                    state.borrow_mut().props_target = Some(new_path.clone());
                    let mut p = ui.get_props_panel();
                    p.path = new_path.to_string_lossy().as_ref().into();
                    p.name = trimmed.into();
                    ui.set_props_panel(p);
                    refresh_active_tab(&ui, &state, false);
                }
            }
            Err(e) => ui.set_error(e.to_string().into()),
        }
    });

    on!(on_props_toggle_perm, |ui, state, bit| {
        let (target, new_mode, is_dir) = {
            let st = state.borrow();
            let Some(ref p) = st.props_target else { return };
            let m = st.props_mode ^ (bit as u32);
            (p.clone(), m, p.is_dir())
        };
        match fsops::set_mode(&target, new_mode) {
            Ok(()) => {
                state.borrow_mut().props_mode = new_mode;
                let mut p = ui.get_props_panel();
                p.mode_octal = format!("{:04o}", new_mode & 0o7777).into();
                p.mode_str = fsops::format_mode(new_mode, is_dir).into();
                p.u_r = (new_mode & 0o400) != 0;
                p.u_w = (new_mode & 0o200) != 0;
                p.u_x = (new_mode & 0o100) != 0;
                p.g_r = (new_mode & 0o040) != 0;
                p.g_w = (new_mode & 0o020) != 0;
                p.g_x = (new_mode & 0o010) != 0;
                p.o_r = (new_mode & 0o004) != 0;
                p.o_w = (new_mode & 0o002) != 0;
                p.o_x = (new_mode & 0o001) != 0;
                ui.set_props_panel(p);
                refresh_active_tab(&ui, &state, true);
            }
            Err(e) => ui.set_error(e.to_string().into()),
        }
    });

    on!(on_props_toggle_tag, |ui, state, tag_id| {
        let target = state.borrow().props_target.clone();
        let Some(path) = target else { return };
        let tags = {
            let mut st = state.borrow_mut();
            st.store.toggle_tag(&path, tag_id.as_str());
            push_sidebar(&ui, &st);
            push_viewport(&ui, &mut st);
            st.store.tags_for(&path)
        };
        let has = |id: &str| tags.iter().any(|t| t == id);
        let mut p = ui.get_props_panel();
        p.tag_red = has("red");
        p.tag_orange = has("orange");
        p.tag_yellow = has("yellow");
        p.tag_green = has("green");
        p.tag_blue = has("blue");
        p.tag_purple = has("purple");
        p.tag_gray = has("gray");
        ui.set_props_panel(p);
    });

    on!(on_props_change_icon, |ui, state| {
        let (target, favor_root) = {
            let st = state.borrow();
            let Some(ref p) = st.props_target else { return };
            (p.clone(), st.sys.root_dir().to_path_buf())
        };
        let title = ui.get_t_pick_icon_title().to_string();
        let updated_msg = ui.get_t_icon_updated().to_string();
        let weak = ui.as_weak();
        std::thread::spawn(move || {
            let picker_bin = if Path::new("/usr/bin/favor-picker").is_file() {
                "/usr/bin/favor-picker"
            } else {
                "favor-picker"
            };
            let output = std::process::Command::new(picker_bin)
                .args(["--title", &title, "--ext", "png,svg,ico"])
                .output();
            let chosen = match output {
                Ok(out) if out.status.success() => String::from_utf8_lossy(&out.stdout)
                    .lines()
                    .next()
                    .map(str::trim)
                    .filter(|s| !s.is_empty())
                    .map(PathBuf::from),
                _ => None,
            };
            let Some(src) = chosen else { return };
            let key = favor_fileops::icons::icon_key_for_file(&target);
            let custom_dir = favor_config::custom_icons_dir();
            let saved = favor_fileops::icons::save_custom_icon(&favor_root, &custom_dir, &key, &src);
            let _ = slint::invoke_from_event_loop(move || {
                let Some(ui) = weak.upgrade() else { return };
                match saved {
                    Ok(saved_path) => {
                        let new_img = load_icon_image_from_path(&saved_path).unwrap_or_default();
                        with_ui_state(|state| {
                            let mut st = state.borrow_mut();
                            if new_img.size().width > 0 {
                                st.thumbs.insert(target.clone(), new_img.clone());
                            } else {
                                st.thumbs.remove(&target);
                            }
                            if st.props_target.as_ref() == Some(&target) && ui.get_props_panel().open {
                                let mut p = ui.get_props_panel();
                                p.thumb = new_img;
                                p.has_custom_icon = true;
                                ui.set_props_panel(p);
                            }
                            push_viewport(&ui, &mut st);
                        });
                        ui.set_toast_action_label(SharedString::new());
                        ui.set_toast(updated_msg.into());
                    }
                    Err(e) => {
                        ui.set_error(e.to_string().into());
                    }
                }
            });
        });
    });

    on!(on_props_reset_icon, |ui, state| {
        let (target, favor_root, thumb_cache_dir) = {
            let st = state.borrow();
            let Some(ref p) = st.props_target else { return };
            (p.clone(), st.sys.root_dir().to_path_buf(), st.thumb_cache_dir.clone())
        };
        let key = favor_fileops::icons::icon_key_for_file(&target);
        let custom_dir = favor_config::custom_icons_dir();
        match favor_fileops::icons::reset_custom_icon(&favor_root, &custom_dir, &key) {
            Ok(_) => {
                let kind = fsops::kind_of(&target, target.is_dir());
                let fresh = thumbs::load_or_generate(&thumb_cache_dir, &target, kind)
                    .and_then(payload_to_image)
                    .unwrap_or_default();
                {
                    let mut st = state.borrow_mut();
                    if fresh.size().width > 0 {
                        st.thumbs.insert(target.clone(), fresh.clone());
                    } else {
                        st.thumbs.remove(&target);
                    }
                    if ui.get_props_panel().open {
                        let mut p = ui.get_props_panel();
                        p.thumb = fresh;
                        p.has_custom_icon = false;
                        ui.set_props_panel(p);
                    }
                    push_viewport(&ui, &mut st);
                }
                ui.set_toast_action_label(SharedString::new());
                ui.set_toast(ui.get_t_icon_reset());
            }
            Err(e) => {
                ui.set_error(e.to_string().into());
            }
        }
    });

    // Open With Dialog
    on!(on_compat_settings, |_ui, state| {
        let target = {
            let st = state.borrow();
            let tab = st.tab();
            tab.selected.iter().next().and_then(|&i| tab.display_rows.get(i)).and_then(|r| r.entry.as_ref()).map(|e| e.path.clone())
        };
        if let Some(p) = target {
            let _ = std::process::Command::new("favor-win").arg("compat").arg(p).spawn();
        }
    });

    // The list of cards is filled when the menu opens: the tick shows what this program would use.
    on!(on_prepare_gpu_menu, |ui, state| {
        let target = {
            let st = state.borrow();
            let tab = st.tab();
            tab.selected.iter().next().and_then(|&i| tab.display_rows.get(i)).and_then(|r| r.entry.as_ref()).map(|e| e.path.clone())
        };
        let gpus = favor_config::gpu::list();
        let rows = favor_config::gpu::choices(&gpus);
        let current = match (&target, rows.is_empty()) {
            (Some(p), false) => {
                let graphics = favor_config::Settings::load(&favor_config::favor_root()).graphics;
                let path = p.to_string_lossy();
                let name = p.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default();
                favor_config::gpu::resolve(&graphics, None, &[path.as_ref(), name.as_str()], &gpus)
                    .map(|g| g.id())
                    .unwrap_or_else(|| "auto".into())
            }
            _ => String::new(),
        };
        let rows: Vec<GpuChoice> = rows
            .into_iter()
            .map(|(id, name)| GpuChoice { current: id == current, id: id.into(), name: name.into() })
            .collect();
        ui.set_gpu_choices(ModelRc::new(VecModel::from(rows)));
        use favor_config::devices;
        let android = target.as_ref().and_then(|p| devices::package_of(p.to_str()?));
        let chosen = android.map(|_| devices::Choices::load(&favor_config::favor_root())).unwrap_or_default();
        let shown: Vec<GpuChoice> = android
            .map(|package| chosen.rows(package))
            .unwrap_or_default()
            .into_iter()
            .map(|(id, name, current)| GpuChoice { current, id: format!("{}{id}", devices::CHOICE_PREFIX).into(), name: name.into() })
            .collect();
        ui.set_device_choices(ModelRc::new(VecModel::from(shown)));
        let total = devices::computer_cores();
        let cores: Vec<GpuChoice> = android
            .map(|package| chosen.core_rows(package, total))
            .unwrap_or_default()
            .into_iter()
            .map(|(n, current)| GpuChoice {
                current,
                id: format!("{}{n}", devices::CORES_PREFIX).into(),
                name: if n == 0 { total } else { n }.to_string().into(),
            })
            .collect();
        ui.set_cores_choices(ModelRc::new(VecModel::from(cores)));
    });

    winmenu::warm(&state.borrow().sys);
    on!(on_prepare_win_menu, |ui, state, on_item| {
        use favor_fileops::winmenu::On;
        let (sys, paths, on) = {
            let st = state.borrow();
            let tab = st.tab();
            let paths = if tab.in_trash() || (!on_item && tab.is_virtual()) {
                Vec::new()
            } else if on_item {
                st.selected_paths()
            } else {
                vec![tab.current.clone()]
            };
            (st.sys.clone(), paths, if on_item { On::Items } else { On::Background })
        };
        winmenu::prepare(&ui, &sys, paths, on);
    });
    {
        let weak = ui.as_weak();
        ui.on_win_menu_opened(move || {
            if let Some(ui) = weak.upgrade() {
                winmenu::opened(&ui);
            }
        });
        let weak = ui.as_weak();
        ui.on_win_menu_clicked(move |id| weak.upgrade().is_some_and(|ui| winmenu::clicked(&ui, id.as_str())));
    }

    on!(on_run_on_gpu, |ui, state, gpu| {
        let target = {
            let st = state.borrow();
            let tab = st.tab();
            tab.selected.iter().next().and_then(|&i| tab.display_rows.get(i)).and_then(|r| r.entry.as_ref()).map(|e| e.path.clone())
        };
        if let Some(p) = target {
            // The program joins Settings → Graphics → Programs, where its card is picked.
            if gpu == "settings" {
                let _ = std::process::Command::new("favor-settings").arg("--gpu-app").arg(&p).spawn();
                return;
            }
            if let Err(e) = apps::run_program_on_gpu(&p, gpu.as_str()) {
                ui.set_error(format!("{}: {e}", p.file_name().unwrap_or_default().to_string_lossy()).into());
            }
        }
    });

    on!(on_script_open, |ui, state, edit| {
        let target = {
            let st = state.borrow();
            let tab = st.tab();
            tab.selected.iter().next().and_then(|&i| tab.display_rows.get(i)).and_then(|r| r.entry.as_ref()).map(|e| e.path.clone())
        };
        if let Some(p) = target {
            if let Err(e) = if edit { scripts::edit(&p) } else { scripts::run(&p) } {
                ui.set_error(format!("{}: {e}", p.file_name().unwrap_or_default().to_string_lossy()).into());
            }
        }
    });

    on!(on_resolve_linux_deps, |ui, state| {
        let target = {
            let st = state.borrow();
            let tab = st.tab();
            tab.selected.iter().next().and_then(|&i| tab.display_rows.get(i)).and_then(|r| r.entry.as_ref()).map(|e| e.path.clone())
        };
        if let Some(p) = target {
            let mut missing = apps::missing_host_shared_libs(&p);
            for lib in apps::known_installer_missing_libs(&p) {
                if !missing.contains(&lib) {
                    missing.push(lib);
                }
            }
            if let Err(e) = apps::resolve_linux_deps(&p, &missing) {
                ui.set_error(format!("{}: {e}", p.file_name().unwrap_or_default().to_string_lossy()).into());
            }
        }
    });

    on!(on_install_inf_driver, |_ui, state| {
        let target = {
            let st = state.borrow();
            let tab = st.tab();
            tab.selected.iter().next().and_then(|&i| tab.display_rows.get(i)).and_then(|r| r.entry.as_ref()).map(|e| e.path.clone())
        };
        if let Some(p) = target {
            let _ = std::process::Command::new("favor-win").arg("install-inf").arg(p).spawn();
        }
    });

    on!(on_open_with_start, |ui, state, default_only| {
        open_with_dialog(&ui, &state, default_only);
    });

    on!(on_open_with_launch, |ui, state, desktop_id, set_default| {
        ui.set_open_with_open(false);
        let (target, mime, default_only, app) = {
            let st = state.borrow();
            let app = st
                .open_with_apps
                .iter()
                .find(|a| a.desktop_id == desktop_id.as_str())
                .cloned();
            (
                st.open_with_target.clone(),
                st.open_with_mime.clone(),
                st.open_with_default_only,
                app,
            )
        };
        let (Some(path), Some(app)) = (target, app) else {
            return;
        };
        if set_default || default_only {
            let mimeapps_path = state.borrow().mimeapps_path.clone();
            let mut ma = apps::MimeAppsList::load(&mimeapps_path);
            ma.set_default(&mime, &app.desktop_id);
            let _ = ma.save(&mimeapps_path);
            if ui.get_props_panel().open {
                let mut p = ui.get_props_panel();
                p.default_app_name = app.name.as_str().into();
                ui.set_props_panel(p);
            }
        }
        if !default_only {
            let _ = xbel::record_recent(&state.borrow().xbel_path, &path, &mime);
            if let Err(e) = apps::launch_with_app(&app, &path) {
                ui.set_error(e.to_string().into());
            }
        }
    });

    // Operations Popover & Conflict Resolution
    on!(on_ops_toggle_pause, |ui, state, id| {
        let st = state.borrow();
        if let Some(j) = st.jobs.iter().find(|j| j.id == id as u64) {
            j.toggle_pause();
        }
        push_jobs(&ui, &st);
    });

    on!(on_ops_cancel_job, |ui, state, id| {
        let st = state.borrow();
        if let Some(j) = st.jobs.iter().find(|j| j.id == id as u64) {
            j.cancel();
        }
        push_jobs(&ui, &st);
    });

    on!(on_ops_clear_finished, |ui, state| {
        let mut st = state.borrow_mut();
        st.jobs.retain(|j| {
            matches!(
                j.snapshot().status,
                JobStatus::Running | JobStatus::Paused | JobStatus::WaitingConflict
            )
        });
        push_jobs(&ui, &st);
        if st.jobs.is_empty() {
            ui.set_ops_open(false);
        }
    });

    on!(on_resolve_conflict, |ui, state, choice_str, apply_all| {
        let mut c = ui.get_conflict();
        c.open = false;
        ui.set_conflict(c);
        let choice = match choice_str.as_str() {
            "replace" => ConflictChoice::Replace,
            "skip" => ConflictChoice::Skip,
            "keep" => ConflictChoice::KeepBoth,
            _ => ConflictChoice::Cancel,
        };
        if let Some(pending) = state.borrow_mut().pending_conflict.take() {
            let _ = pending.tx.send((choice, apply_all));
        }
    });

    // Drag & Drop (internal + cross-window handoff + spring-loaded folders + Ctrl/Shift/Alt)
    on!(on_drag_start, |ui, state, idx, wx, wy, ctrl, shift, alt| {
        let (sources, has_dir, label, action) = {
            let mut st = state.borrow_mut();
            let i = idx as usize;
            if !st.tab().selected.contains(&i) {
                st.tab_mut().selected.clear();
                st.tab_mut().selected.insert(i);
            }
            let sources = st.selected_paths();
            if sources.is_empty() {
                return;
            }
            let has_dir = sources.iter().any(|p| p.is_dir());
            let label = if sources.len() == 1 {
                sources[0]
                    .file_name()
                    .map(|n| n.to_string_lossy().into_owned())
                    .unwrap_or_default()
            } else {
                ui.get_t_items_n()
                    .to_string()
                    .replace("{}", &sources.len().to_string())
            };
            let action = if alt {
                DragAction::Link
            } else if ctrl {
                DragAction::Copy
            } else if shift {
                DragAction::Move
            } else {
                DragAction::Auto
            };
            st.drag_sources = sources.clone();
            st.drag_action = action;
            st.drag_hover = None;
            st.drag_foreign = false;
            clipboard::remember_given(clipboard::Given::Drag, &sources);
            clipboard::publish_drag_handoff(&sources, action);
            (sources, has_dir, label, action)
        };
        let action_label = match action {
            DragAction::Copy => ui.get_t_drag_copy(),
            DragAction::Link => ui.get_t_drag_link(),
            DragAction::Move | DragAction::Auto => ui.get_t_drag_move(),
        };
        ui.set_drag_bookmark_active(has_dir);
        ui.set_drag(DragUi {
            active: true,
            count: sources.len() as i32,
            label: label.into(),
            action_label,
            action_kind: action.as_str().into(),
            cursor_x: wx,
            cursor_y: wy,
            ..Default::default()
        });
        // The desktop carries the files from the start: this window takes them as any other does
        // (see `incoming`). Dragged by a finger, or on another desktop, they stay in the window.
        if !state.borrow().sync_io && clipboard::start_compositor_drag(&sources) {
            ui.invoke_drag_cancel();
        }
    });

    on!(on_drag_move, |ui, state, wx, wy, ctrl, shift, alt| {
        let action = if alt {
            DragAction::Link
        } else if ctrl {
            DragAction::Copy
        } else if shift {
            DragAction::Move
        } else {
            DragAction::Auto
        };
        state.borrow_mut().drag_action = action;
        // Out of the window: the compositor takes the drag over and carries the files to the
        // program under the pointer (Telegram, a browser, another file manager).
        let size = ui.window().size();
        let scale = ui.window().scale_factor().max(0.1);
        let (w, h) = (size.width as f32 / scale, size.height as f32 / scale);
        if wx < 0.0 || wy < 0.0 || wx > w || wy > h {
            let sources = state.borrow().drag_sources.clone();
            if !sources.is_empty() && clipboard::start_compositor_drag(&sources) {
                let mut st = state.borrow_mut();
                st.drag_sources.clear();
                st.drag_hover = None;
                clipboard::clear_drag_handoff();
                ui.set_drag_bookmark_active(false);
                ui.set_drag(DragUi::default());
                return;
            }
        }
        let mut d = ui.get_drag();
        d.cursor_x = wx;
        d.cursor_y = wy;
        d.action_kind = action.as_str().into();
        d.action_label = match action {
            DragAction::Copy => ui.get_t_drag_copy(),
            DragAction::Link => ui.get_t_drag_link(),
            DragAction::Move | DragAction::Auto => ui.get_t_drag_move(),
        };
        ui.set_drag(d);
    });

    on!(on_drag_hover_target, |ui, state, target_path, target_label| {
        let mut st = state.borrow_mut();
        st.drag_hover = if target_path.is_empty() {
            None
        } else {
            Some(target_path.to_string())
        };
        let mut d = ui.get_drag();
        d.hover_target = target_path.clone();
        d.hover_label = target_label;
        if !target_path.is_empty()
            && !target_path.starts_with("tag://")
            && target_path != LOC_TRASH
        {
            let eff = clipboard::resolve_drag_action(
                st.drag_action,
                &st.drag_sources,
                Path::new(target_path.as_str()),
            );
            d.action_label = match eff {
                DragAction::Copy => ui.get_t_drag_copy(),
                DragAction::Link => ui.get_t_drag_link(),
                DragAction::Move | DragAction::Auto => ui.get_t_drag_move(),
            };
        }
        ui.set_drag(d);
        let incoming = st.incoming.clone();
        drop(st);
        incoming.show(&ui, &state);
    });

    on!(on_spring_open_folder, |ui, state, folder| {
        let p = PathBuf::from(folder.as_str());
        if p.is_dir() && state.borrow().tab().current != p {
            navigate(&ui, &state, p, true);
        }
    });

    on!(on_drag_cancel, |ui, state| {
        let mut st = state.borrow_mut();
        st.drag_sources.clear();
        st.drag_hover = None;
        clipboard::clear_drag_handoff();
        ui.set_drag_bookmark_active(false);
        ui.set_drag(DragUi::default());
    });

    on!(on_drag_drop_target, |ui, state, explicit_target, ctrl, shift, alt| {
        let (sources, target, requested_action, foreign) = {
            let mut st = state.borrow_mut();
            let mut sources = std::mem::take(&mut st.drag_sources);
            let mut foreign = std::mem::take(&mut st.drag_foreign);
            let mut req = if alt {
                DragAction::Link
            } else if ctrl {
                DragAction::Copy
            } else if shift {
                DragAction::Move
            } else {
                st.drag_action
            };
            // Cross-window handoff check if no local drag sources
            if sources.is_empty() {
                if let Some((ext_paths, ext_act)) = clipboard::take_external_drag_handoff() {
                    foreign = !clipboard::was_given(clipboard::Given::Drag, &ext_paths);
                    sources = ext_paths;
                    req = ext_act;
                }
            }
            let tgt = if !explicit_target.is_empty() {
                Some(explicit_target.to_string())
            } else {
                st.drag_hover.take()
            };
            clipboard::clear_drag_handoff();
            (sources, tgt, req, foreign)
        };
        ui.set_drag_bookmark_active(false);
        ui.set_drag(DragUi::default());

        let Some(target_str) = target else { return };
        if sources.is_empty() || target_str.is_empty() {
            return;
        }

        // Drop on Trash
        if target_str == LOC_TRASH {
            trash_in_background_as(&ui, &state, sources, foreign);
            return;
        }

        // Drop on Finder Tag
        if let Some(tag_id) = target_str.strip_prefix(LOC_TAG_PREFIX) {
            let mut st = state.borrow_mut();
            for p in sources {
                if !st.store.tags_for(&p).iter().any(|t| t == tag_id) {
                    st.store.toggle_tag(&p, tag_id);
                }
            }
            push_sidebar(&ui, &st);
            push_viewport(&ui, &mut st);
            return;
        }

        // Drop on real directory
        let dest = PathBuf::from(&target_str);
        if !dest.is_dir() {
            return;
        }
        let eff = clipboard::resolve_drag_action(requested_action, &sources, &dest);
        match eff {
            DragAction::Link => {
                for src in &sources {
                    match rights(foreign).and_then(|_rights| fsops::create_symlink(src, &dest)) {
                        Ok(created) => {
                            if foreign {
                                state.borrow_mut().foreign.insert(created.clone());
                            }
                            state.borrow_mut().undo_stack.push(UndoAction::Create {
                                created,
                                is_dir: false,
                                snapshot: None,
                            });
                        }
                        Err(e) => ui.set_error(e.to_string().into()),
                    }
                }
                refresh_active_tab(&ui, &state, true);
            }
            DragAction::Copy => {
                spawn_transfer_job_as(&ui, &state, sources, dest, TransferMode::Copy, foreign);
            }
            DragAction::Move | DragAction::Auto => {
                spawn_transfer_job_as(&ui, &state, sources, dest, TransferMode::Move, foreign);
            }
        }
    });
}

pub(crate) struct LaunchConfig {
    pub root: PathBuf,
    pub user: String,
    pub lang: String,
    pub config_dir: PathBuf,
    pub net_data_dir: PathBuf,
    pub net_runtime_dir: PathBuf,
    pub xbel_path: PathBuf,
    pub thumb_cache_dir: PathBuf,
    pub mimeapps_path: PathBuf,
    pub desktop_dirs: Vec<PathBuf>,
    pub start: Option<PathBuf>,
    pub sync_io: bool,
}

pub(crate) fn setup(ui: &FilesWindow, cfg: LaunchConfig) -> Shared {
    let LaunchConfig {
        root,
        user,
        lang,
        config_dir,
        net_data_dir,
        net_runtime_dir,
        xbel_path,
        thumb_cache_dir,
        mimeapps_path,
        desktop_dirs,
        start,
        sync_io,
    } = cfg;
    let sys = WinSysroot::new(&root, &user);
    let home = sys.drive_c().join("Users").join(&user);
    for d in ["Desktop", "Documents", "Downloads", "Pictures", "Music", "Videos"] {
        let p = home.join(d);
        if !p.exists() && std::fs::create_dir_all(&p).is_ok() {
            fsops::adopt_parent_owner(&p);
        }
    }
    let store = Store::load(config_dir);
    let start_dir = start
        .filter(|p| {
            let s = p.to_string_lossy();
            s == LOC_TRASH
                || s == LOC_RECENT
                || s == LOC_OTHER_LOCATIONS
                || s.starts_with(LOC_TAG_PREFIX)
                || p.is_dir()
        })
        .unwrap_or_else(|| home.clone());
    let start_view = store.view_for(&start_dir);

    ui.set_sidebar_width(store.prefs.sidebar_width as f32);
    ui.set_sidebar_collapsed(store.prefs.sidebar_collapsed);

    let thumb_pool = if sync_io {
        None
    } else {
        let weak = ui.as_weak();
        Some(ThumbPool::new(
            thumb_cache_dir.clone(),
            move |gen, path, payload| {
                let weak = weak.clone();
                let _ = slint::invoke_from_event_loop(move || {
                    let Some(ui) = weak.upgrade() else { return };
                    with_ui_state(|state| {
                        let mut st = state.borrow_mut();
                        if let Some(ref pool) = st.thumb_pool {
                            if pool.current_generation() != gen {
                                return;
                            }
                        }
                        if let Some(img) = payload_to_image(payload) {
                            st.thumbs.insert(path, img);
                            push_viewport(&ui, &mut st);
                        }
                    });
                });
            },
        ))
    };

    let watcher = if sync_io {
        None
    } else {
        let weak = ui.as_weak();
        Some(DirWatcher::new(move |ev| {
            let weak = weak.clone();
            let _ = slint::invoke_from_event_loop(move || {
                let Some(ui) = weak.upgrade() else { return };
                with_ui_state(|state| on_watch_event(&ui, state, ev));
            });
        }))
    };

    let disk_watcher = if sync_io {
        None
    } else {
        let weak = ui.as_weak();
        Some(DiskWatcher::new(move || {
            let weak = weak.clone();
            let _ = slint::invoke_from_event_loop(move || {
                let Some(ui) = weak.upgrade() else { return };
                with_ui_state(|state| {
                    // Only a real change of the drive/network list redraws the sidebar.
                    let changed = {
                        let mut st = state.borrow_mut();
                        let before = st.disks_cache.clone();
                        let before_net = st.net_mounted.clone();
                        refresh_disks_cache(&mut st);
                        refresh_net_mounted(&mut st);
                        st.disks_cache != before || st.net_mounted != before_net
                    };
                    if changed {
                        push_sidebar(&ui, &state.borrow());
                        // "Other locations" lists the same drives.
                        if state.borrow().tab().in_other_locations() {
                            refresh_active_tab(&ui, state, true);
                        }
                    }
                });
            });
        }))
    };

    let initial_disks = if sync_io {
        vec![DiskItem {
            id: "drive-c".into(),
            label: "C:".into(),
            device: None,
            parent_device: None,
            mount_point: Some(sys.drive_c()),
            fs_type: "ext4".into(),
            total: 256_000_000_000,
            free: 148_500_000_000,
            removable: false,
            is_system: true,
        }]
    } else {
        let mut d = disks::list_disks(&sys);
        d.extend(phones::disk_items());
        d
    };

    let initial_net_mounted = if sync_io {
        Vec::new()
    } else {
        netplaces::list_mounted_now(&net_runtime_dir)
    };
    let net_recent = netplaces::load_recent_servers(&net_data_dir);
    let net_passwords = PasswordStore::load(net_data_dir.clone());

    let state = Rc::new(RefCell::new(AppState {
        for_finger: false,
        sys,
        home,
        lang,
        xbel_path,
        thumb_cache_dir,
        mimeapps_path,
        desktop_dirs,
        store,
        tabs: vec![TabState::new(start_dir, start_view)],
        closed_tabs: Vec::new(),
        pattern_prev: None,
        pack_pending: None,
        unlock_pending: None,
        dest_pick: None,
        dest_last: HashMap::new(),
        dest_dir: PathBuf::new(),
        active_tab: 0,
        clipboard: Vec::new(),
        clip_cut: false,
        undo_stack: UndoStack::default(),
        show_hidden: false,
        naming_mode: None,
        confirm_action: None,
        thumbs: HashMap::new(),
        thumb_pool,
        watcher,
        _disk_watcher: disk_watcher,
        disks_cache: initial_disks,
        extra_demo_disks: Vec::new(),
        net_runtime_dir,
        net_data_dir,
        net_mounted: initial_net_mounted,
        extra_demo_net_mounted: Vec::new(),
        net_recent,
        net_passwords,
        net_pending_addr: None,
        net_connect_gen: Arc::new(AtomicU64::new(1)),
        jobs: Vec::new(),
        next_job_id: 0,
        pending_conflict: None,
        quicklook_paths: Vec::new(),
        quicklook_idx: 0,
        quicklook_gen: Arc::new(AtomicU64::new(1)),
        props_target: None,
        props_mode: 0,
        props_size_gen: Arc::new(AtomicU64::new(1)),
        batch_sources: Vec::new(),
        batch_preview: None,
        open_with_target: None,
        open_with_mime: String::new(),
        open_with_default_only: false,
        open_with_apps: Vec::new(),
        drag_sources: Vec::new(),
        drag_foreign: false,
        foreign: HashSet::new(),
        drag_action: DragAction::Auto,
        drag_hover: None,
        incoming: incoming::Incoming::new(),
        load_gen: Arc::new(AtomicU64::new(1)),
        search_gen: Arc::new(AtomicU64::new(1)),
        sync_io,
        toast_pin_app_id: None,
        toast_open: None,
        undo_busy: false,
    }));

    set_ui_state(state.clone());
    wire(ui, state.clone());
    refresh_active_tab(ui, &state, false);
    state
}

fn main() -> Result<(), Box<dyn std::error::Error>> {
    // Started without rights (from the browser, say): the shell starts it again as the system.
    if favor_config::open_request::handed_over("favor-files", &std::env::args().collect::<Vec<_>>()) {
        return Ok(());
    }
    favor_ui::prefer_software_renderer();
    let args: Vec<String> = std::env::args().collect();
    if let Some(i) = args.iter().position(|a| a == "--screenshots") {
        return shots::render_all(Path::new(args.get(i + 1).map(String::as_str).unwrap_or(".")));
    }
    // `favor-files --open <file>`: open as a double click in Files does (overview file search,
    // scripts, «Open» of a download in a browser — registered for programs, packages, archives
    // and disk images, which no other app opens).
    if args.get(1).map(String::as_str) == Some("--open") {
        if let Some(p) = args.get(2).map(|a| match favor_fileops::xbel::file_uri_to_path(a) {
            Some(p) if a.starts_with("file://") => p,
            _ => PathBuf::from(a),
        }) {
            if !p.is_dir() {
                if apps::is_linux_package(&p) {
                    let _ = apps::install_linux_package(&p);
                    return Ok(());
                }
                if apps::is_android_package(&p) {
                    let _ = apps::install_android_package(&p);
                    return Ok(());
                }
                if let Some(r) = scripts::open(&p) {
                    if let Err(e) = r {
                        eprintln!("favor-files: {}: {e}", p.display());
                    }
                    return Ok(());
                }
                if apps::is_favor_executable(&p) {
                    let _ = apps::run_windows_program(&p);
                    return Ok(());
                }
                if apps::is_desktop_shortcut(&p) {
                    let _ = apps::run_desktop_shortcut(&p);
                    return Ok(());
                }
                if apps::is_linux_program(&p) {
                    let _ = apps::run_linux_program(&p);
                    return Ok(());
                }
                // Extracted beside it / mounted and shown: in a Files window.
                if disks::is_disk_image(&p) || archive::detect_archive_format(&p).is_some() {
                    let _ = std::process::Command::new(std::env::current_exe()?).arg("--activate").arg(&p).spawn();
                    return Ok(());
                }
            }
            let lang = favor_config::Settings::load(&favor_config::favor_root()).locale.language;
            let kind = fsops::kind_of(&p, p.is_dir());
            if let Some(app) = apps::default_app_for_file(&apps::default_desktop_dirs(), &apps::default_mimeapps_path(), &p, kind, &lang) {
                if apps::launch_with_app(&app, &p).is_ok() {
                    return Ok(());
                }
            }
            // No default app: show the file selected in Files.
            let _ = std::process::Command::new(std::env::current_exe()?).arg("--select").arg(&p).spawn();
        }
        return Ok(());
    }
    let root = favor_config::favor_root();
    let settings = favor_config::Settings::load(&root);
    let ui = FilesWindow::new()?;
    // Mouse side buttons: back and forward, like the toolbar arrows. Caught at the window,
    // since every TouchArea under the pointer would otherwise take the press for itself.
    {
        use slint::winit_030::winit::event::{ElementState, MouseButton, WindowEvent};
        use slint::winit_030::{EventResult, WinitWindowAccessor};
        let weak = ui.as_weak();
        ui.window().on_winit_window_event(move |_, event| {
            // Files may have been copied in another window meanwhile.
            if let (WindowEvent::Focused(true), Some(ui)) = (event, weak.upgrade()) {
                ui.invoke_ask_clipboard();
            }
            if let WindowEvent::MouseInput { state: ElementState::Pressed, button, .. } = event {
                if let Some(ui) = weak.upgrade() {
                    match button {
                        MouseButton::Back => {
                            ui.invoke_back();
                            return EventResult::PreventDefault;
                        }
                        MouseButton::Forward => {
                            ui.invoke_forward();
                            return EventResult::PreventDefault;
                        }
                        _ => {}
                    }
                }
            }
            EventResult::Propagate
        });
    }
    favor_ui::init_app("favor-files", &settings.locale.language);
    let weak = ui.as_weak();
    favor_ui::on_back(move || {
        weak.upgrade().filter(|ui| ui.get_can_back()).map(|ui| ui.invoke_back()).is_some()
    });
    ui.set_t_resolve_deps(
        favor_config::i18n::pick(
            "Решить зависимости…",
            "Resolve dependencies…",
            "Вирішити залежності…",
        )
        .into(),
    );
    ui.set_dark(settings.appearance.dark);
    favor_ui::apply_accessibility!(ui.global::<Theme>(), &settings);
    favor_ui::follow_settings!(ui, Theme);
    ui.global::<Theme>().on_longest_word(|name| favor_ui::longest_word(&name));
    ui.set_accent_color(favor_ui::accent_color(settings.appearance.accent));
    ui.global::<Theme>().set_animations(settings.appearance.animations);
    let mut start: Option<PathBuf> = None;
    let mut properties_target: Option<PathBuf> = None;
    let mut select_target: Option<PathBuf> = None;
    let mut activate = false;
    let mut operation_kind: Option<String> = None;
    let mut operation_dest: Option<PathBuf> = None;
    let mut operation_sources: Vec<PathBuf> = Vec::new();

    // Desktop entries pass `%U`: file:// addresses become paths.
    let args: Vec<String> = args
        .into_iter()
        .map(|a| match favor_fileops::xbel::file_uri_to_path(&a) {
            Some(p) if a.starts_with("file://") => p.to_string_lossy().into_owned(),
            _ => a,
        })
        .collect();
    let mut idx = 1usize;
    while idx < args.len() {
        match args[idx].as_str() {
            "--properties" => {
                if let Some(p) = args.get(idx + 1) {
                    properties_target = Some(PathBuf::from(p));
                    idx += 2;
                    continue;
                }
            }
            "--select" | "--activate" => {
                if let Some(p) = args.get(idx + 1) {
                    activate = args[idx] == "--activate";
                    select_target = Some(PathBuf::from(p));
                    idx += 2;
                    continue;
                }
            }
            "--operation" => {
                if let Some(op) = args.get(idx + 1) {
                    operation_kind = Some(op.clone());
                    idx += 2;
                    continue;
                }
            }
            "--dest" => {
                if let Some(d) = args.get(idx + 1) {
                    operation_dest = Some(PathBuf::from(d));
                    idx += 2;
                    continue;
                }
            }
            other if !other.starts_with("--") => {
                if operation_kind.is_some() {
                    operation_sources.push(PathBuf::from(other));
                } else if start.is_none() {
                    start = Some(PathBuf::from(other));
                }
            }
            _ => {}
        }
        idx += 1;
    }

    if start.is_none() {
        if let Some(ref p) = properties_target {
            start = p.parent().map(Path::to_path_buf).or_else(|| Some(p.clone()));
        } else if let Some(ref p) = select_target {
            start = p.parent().map(Path::to_path_buf);
        } else if let Some(ref d) = operation_dest {
            start = Some(d.clone());
        } else if let Some(first) = operation_sources.first() {
            start = first.parent().map(Path::to_path_buf);
        }
    }

    let state = setup(
        &ui,
        LaunchConfig {
            root,
            user: settings.session.user_name,
            lang: settings.locale.language,
            config_dir: Store::default_config_dir(),
            net_data_dir: netplaces::default_data_dir(),
            net_runtime_dir: netplaces::default_runtime_dir(),
            xbel_path: xbel::default_xbel_path(),
            thumb_cache_dir: thumbs::default_cache_dir(),
            mimeapps_path: apps::default_mimeapps_path(),
            desktop_dirs: apps::default_desktop_dirs(),
            start,
            sync_io: false,
        },
    );

    if let Some(target) = select_target.clone().or_else(|| properties_target.clone()) {
        let mut st = state.borrow_mut();
        // The listing may still be loading in the background: remember the target, and select
        // it right away if the rows are already there.
        st.tab_mut().pending_select = Some(target);
        let reveal = apply_pending_select(&mut st);
        push_viewport(&ui, &mut st);
        let scroll = reveal.and_then(|i| st.tab().display_rows.get(i).map(|r| (r.vy, r.vh)));
        drop(st);
        if let Some((vy, vh)) = scroll {
            ui.invoke_scroll_view_to_y(vy, vh);
        }
    }

    if let Some(target) = properties_target {
        open_properties_for(&ui, &state, target, None);
    }

    // `--activate <file>`: shown selected and opened as by a double click (an archive or disk
    // image a browser opens).
    if let Some(target) = select_target.clone().filter(|_| activate) {
        let kind = fsops::kind_of(&target, target.is_dir());
        open_path(&ui, &state, target, kind);
    }

    if let Some(op) = operation_kind {
        let dest = operation_dest.unwrap_or_else(|| state.borrow().tab().current.clone());
        match op.as_str() {
            // The desktop hands its long ones over, files from other programs among them.
            "copy" => spawn_transfer_job_as(&ui, &state, operation_sources, dest, TransferMode::Copy, true),
            "move" => spawn_transfer_job_as(&ui, &state, operation_sources, dest, TransferMode::Move, true),
            "duplicate" => {
                spawn_transfer_job_as(&ui, &state, operation_sources, dest, TransferMode::Duplicate, true)
            }
            "compress" => spawn_compress_job(&ui, &state, operation_sources, dest, None),
            "extract" => {
                for arch in operation_sources {
                    spawn_extract_job(&ui, &state, arch);
                }
            }
            _ => {}
        }
    }
    incoming::attach(&ui, &state);
    let ran = ui.run();
    incoming::stop(&state);
    Ok(ran?)
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Verifies that every `@tr("...")` string across `ui/*.slint` exists in
    /// `po/translations.tsv` and in both generated `po/{ru,uk}/LC_MESSAGES/favor-files.po`.
    #[test]
    fn select_pattern_matches_like_a_shell() {
        let pats = pattern_parts("*.JPG, *.png");
        assert!(pats.iter().any(|p| glob_match(p, "photo.jpg")));
        assert!(pats.iter().any(|p| glob_match(p, "a.png")));
        assert!(!pats.iter().any(|p| glob_match(p, "a.jpeg")));
        assert!(glob_match("img_??.raw", "img_01.raw"));
        assert!(!glob_match("img_??.raw", "img_1.raw"));
        let plain = pattern_parts("report");
        assert!(glob_match(&plain[0], "q3 report final.pdf"));
        assert!(pattern_parts("  ").is_empty());
    }

    #[test]
    fn translations_match_slint_ui() {
        let base = Path::new(env!("CARGO_MANIFEST_DIR"));
        let mut slint_files: Vec<PathBuf> = std::fs::read_dir(base.join("ui"))
            .unwrap()
            .flatten()
            .map(|e| e.path())
            .filter(|p| p.extension().and_then(|e| e.to_str()) == Some("slint"))
            .collect();
        slint_files.sort();

        let mut ids: Vec<String> = Vec::new();
        for f in slint_files {
            let src = std::fs::read_to_string(&f).unwrap();
            let bytes = src.as_bytes();
            let mut i = 0;
            while i + 5 < bytes.len() {
                if &bytes[i..i + 5] == b"@tr(\"" {
                    i += 5;
                    let start = i;
                    while i < bytes.len() {
                        if bytes[i] == b'\\' && i + 1 < bytes.len() {
                            i += 2;
                            continue;
                        }
                        if bytes[i] == b'"' {
                            let s = &src[start..i];
                            if !ids.iter().any(|x| x == s) {
                                ids.push(s.to_string());
                            }
                            break;
                        }
                        i += 1;
                    }
                }
                i += 1;
            }
        }

        let tsv = std::fs::read_to_string(base.join("../../i18n/ru.tsv")).unwrap();
        let mut tsv_keys = HashSet::new();
        for line in tsv.lines() {
            if line.is_empty() || line.starts_with('#') {
                continue;
            }
            let parts: Vec<&str> = line.split('\t').collect();
            assert!(parts.len() >= 2, "bad i18n/ru.tsv line: {line:?}");
            tsv_keys.insert(parts[0].to_string());
        }

        let missing_tsv: Vec<&String> = ids.iter().filter(|id| !tsv_keys.contains(*id)).collect();
        assert!(
            missing_tsv.is_empty(),
            "missing in i18n/ru.tsv: {missing_tsv:?}"
        );

        for lang in ["ru", "uk"] {
            let po = std::fs::read_to_string(
                base.join(format!("po/{lang}/LC_MESSAGES/favor-files.po")),
            )
            .unwrap();
            for id in &ids {
                let needle = format!("msgid \"{id}\"");
                assert!(po.contains(&needle), "missing {needle} in {lang} .po");
            }
        }
    }

    #[test]
    fn disk_c_layout_rules_and_stem_selection() {
        let d = std::env::temp_dir().join(format!("favor-files-c-layout-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&d);
        let sys = WinSysroot::new(d.join("root"), "Alex");
        let dc = sys.drive_c();
        std::fs::create_dir_all(dc.join("Windows/System32")).unwrap();
        std::fs::create_dir_all(dc.join("ProgramData")).unwrap();
        std::fs::create_dir_all(dc.join("FavorOS/Logs")).unwrap();
        std::fs::create_dir_all(dc.join("Program Files/Linux/Flatpak")).unwrap();
        std::fs::create_dir_all(dc.join("Users/Alex")).unwrap();

        // Windows & ProgramData hidden by default, FavorOS shown as SystemFolder
        let hidden_off = fsops::list_with_sysroot(&dc, Some(&dc), false, Sort::Name, false, true).unwrap();
        assert!(!hidden_off.iter().any(|e| e.name.eq_ignore_ascii_case("Windows")));
        assert!(!hidden_off.iter().any(|e| e.name.eq_ignore_ascii_case("ProgramData")));
        let favor = hidden_off.iter().find(|e| e.name == "FavorOS").expect("FavorOS folder visible");
        assert_eq!(favor.kind, Kind::SystemFolder);

        // Visible when show_hidden is enabled
        let hidden_on = fsops::list_with_sysroot(&dc, Some(&dc), true, Sort::Name, false, true).unwrap();
        assert!(hidden_on.iter().any(|e| e.name == "Windows"));
        assert!(hidden_on.iter().any(|e| e.name == "ProgramData"));

        // C:\Program Files\Linux guard
        assert!(fsops::is_linux_apps_path(&sys, &dc.join("Program Files/Linux")));
        assert!(fsops::is_linux_apps_path(&sys, &dc.join("Program Files/Linux/Flatpak")));
        assert!(!fsops::is_linux_apps_path(&sys, &dc.join("Users/Alex")));

        // /home <-> C:\Users display mapping
        assert_eq!(
            fsops::display_path(&sys, Path::new("/home/alex/Documents")),
            "C:\\Users\\alex\\Documents"
        );
        assert_eq!(
            fsops::parse_location(&sys, Path::new("/home/alex"), "C:\\Users\\alex\\Docs"),
            Some(PathBuf::from("/home/alex/Docs"))
        );

        // F2 stem selection bytes (UTF-8 Cyrillic + compound archive extension + folders)
        assert_eq!(fsops::rename_stem_selection_bytes("Отчёт.pdf", false), "Отчёт".len());
        assert_eq!(fsops::rename_stem_selection_bytes("backup.tar.gz", false), "backup".len());
        assert_eq!(fsops::rename_stem_selection_bytes(".gitignore", false), ".gitignore".len());
        assert_eq!(fsops::rename_stem_selection_bytes("Folder.v2", true), "Folder.v2".len());

        let _ = std::fs::remove_dir_all(&d);
    }

    /// Generates acceptance screenshots into `<repo>/docs/files/` when run with `--ignored`.
    #[test]
    #[ignore]
    fn render_docs_screenshots() {
        let out = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../docs/files");
        shots::render_all(&out).expect("render screenshots into docs/files");
    }
}
