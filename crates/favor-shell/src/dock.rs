//! Dock shell layer: pinned + running apps, window matching, click focus/minimize/cycle,
//! magnification, position (bottom/left/right), visibility (always/intelligent/auto-hide),
//! launch bounce animation (max 5 s), and icon context menu.

use std::cell::RefCell;
use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::rc::Rc;
use std::time::Duration;

use slint::platform::software_renderer::{PremultipliedRgbaColor, RepaintBufferType};
use slint::platform::WindowEvent;
use slint::{ComponentHandle, Image, LogicalPosition, ModelRc, SharedString, VecModel};
use smithay::backend::egl::{EGLContext, EGLDisplay};
use favor_config::{DockPosition, DockStyle, DockVisibility, Settings};

use crate::apps::{self, App};
use crate::desktop::RectF;
use crate::dock_scroll::DockScroll;
use crate::gl_layer::GlLayer;
use crate::platform::{
    evdev_button_to_slint, init_platform, with_prepared_adapter, LayerWindowAdapter,
};
use crate::topbar::SoftwareFrame;
use crate::ui::{AppIcons, DockApp, DockWindow, Icons, MenuItem, Theme};

/// Special pinned desktop ID that opens Overview in "Applications" mode.
pub const LAUNCHER_APP_ID: &str = "favor-launcher";
/// Temporary empty slot shown while an app is dragged from the applications grid onto the dock.
pub const DROP_PLACEHOLDER_ID: &str = "__favor_drop__";
const DROP_PLACEHOLDER_PREFIX: &str = "__favor_drop__:";
const DROP_SPACER_PREFIX: &str = "__favor_spacer__:";
/// Margin around the dock glass pill (in logical pixels) that still counts as a drop target.
pub const DOCK_DROP_ZONE_MARGIN_PX: f32 = 32.0;
/// Maximum duration of the launch bounce animation when an app does not open a window.
pub const LAUNCH_BOUNCE_MAX: Duration = Duration::from_secs(5);
/// Duration of the short spring catch pulse when a dock icon accepts or restores a window.
pub const DOCK_ACCEPT_PULSE_DURATION: Duration = Duration::from_millis(300);
/// How long an icon jumps when its program asks for attention.
pub const DOCK_ATTENTION_DURATION: Duration = Duration::from_millis(1800);
/// Screen-edge trigger band in logical pixels for revealing a hidden dock.
pub const DOCK_EDGE_REVEAL_PX: f32 = 4.0;

const DOCK_PAD: f32 = 10.0;
const DOCK_GAP: f32 = 10.0;
const DOCK_EDGE_MARGIN: f32 = 10.0;
const DOCK_MAGNIFICATION: f32 = 1.55;
const DOCK_TOOLTIP_HEADROOM: f32 = 48.0;
const DOCK_SIDE_MARGIN: f32 = 44.0;
const BOUNCE_PERIOD_SECS: f32 = 0.65;
const BOUNCE_AMPLITUDE_PX: f32 = 14.0;

/// Minimal snapshot of a compositor window used for dock indicators and click handling.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct WindowSummary {
    pub id: u64,
    pub app_id: String,
    pub title: String,
    pub workspace: u32,
    pub minimized: bool,
    pub focused: bool,
    /// The window asks for attention.
    pub urgent: bool,
}

/// Resolved dock item combining pinned apps and running windows.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DockItemState {
    /// Canonical app id (`.desktop` id, `favor-launcher`, or raw Wayland `app_id`).
    pub id: String,
    /// Original pinned string from `Settings.dock.pinned` (if pinned) for toggling pin state.
    pub pin_key: String,
    pub title: String,
    pub icon_name: String,
    pub exec: Vec<String>,
    pub pinned: bool,
    pub window_ids: Vec<u64>,
    pub running: bool,
    pub focused: bool,
    /// One of its windows asks for attention.
    pub urgent: bool,
}

/// Action to execute when the user left-clicks a dock icon.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum DockClickDecision {
    OpenLauncher,
    Launch { id: String, exec: Vec<String> },
    FocusWindow(u64),
    MinimizeWindow(u64),
    ShowPreviews(String),
}

/// Callbacks emitted by the `DockWindow` Slint UI.
#[derive(Debug, Clone, PartialEq)]
pub enum DockAction {
    Clicked(String),
    /// The wheel was pressed on an icon: one more window of the program.
    NewWindow(String),
    OpenContextMenu {
        id: String,
        local_x: f32,
        local_y: f32,
    },
    /// An icon is being dragged along the dock (dock-local position).
    DragMove {
        id: String,
        local_x: f32,
        local_y: f32,
    },
    /// The dragged icon was released (dock-local position).
    DragEnd {
        id: String,
        local_x: f32,
        local_y: f32,
    },
    /// A button of the status area (top bar off): handled as the same top bar button.
    Status(crate::topbar::TopBarAction),
    /// A tray icon of the status area: item key, button (0 left, 1 right, 2 middle), the icon's
    /// centre in dock-local coordinates.
    Tray { key: String, button: i32, local_x: f32, local_y: f32 },
    /// The player: "toggle", "next", "previous" or "raise" for the program by its bus name.
    Player { name: String, command: String },
}

/// Context menu items for a dock icon.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum DockMenuAction {
    NewWindow,
    TogglePin,
    CloseAllWindows,
}

impl DockMenuAction {
    pub fn from_index(idx: usize) -> Option<Self> {
        match idx {
            0 => Some(Self::NewWindow),
            1 => Some(Self::TogglePin),
            2 => Some(Self::CloseAllWindows),
            3 => {
                handle_last_dock_icon_action(false);
                None
            }
            4 => {
                handle_last_dock_icon_action(true);
                None
            }
            _ => None,
        }
    }
}

#[derive(Clone)]
struct LastDockMenuTarget {
    app_id: String,
    favor_root: PathBuf,
    picker_title: String,
    has_override: bool,
}

thread_local! {
    static LAST_DOCK_CONTEXT_MENU: RefCell<Option<LastDockMenuTarget>> = const { RefCell::new(None) };
}

fn handle_last_dock_icon_action(reset: bool) {
    let target = LAST_DOCK_CONTEXT_MENU.with(|cell| cell.borrow_mut().take());
    let Some(t) = target else { return };
    if reset {
        if t.has_override {
            let custom_dir = favor_config::custom_icons_dir();
            let _ = favor_fileops::icons::reset_custom_icon(&t.favor_root, &custom_dir, &t.app_id);
            clear_real_icons_cache();
        }
    } else {
        spawn_icon_picker_for_app(t.favor_root, t.app_id, t.picker_title);
    }
}

fn resolve_picker_bin() -> PathBuf {
    if let Ok(exe) = std::env::current_exe() {
        if let Some(dir) = exe.parent() {
            let sibling = dir.join("favor-picker");
            if sibling.is_file() {
                return sibling;
            }
        }
    }
    let usr_bin = PathBuf::from("/usr/bin/favor-picker");
    if usr_bin.is_file() {
        return usr_bin;
    }
    PathBuf::from("favor-picker")
}

/// Spawns `favor-picker` on a background thread and saves the chosen icon override into
/// `favor.toml` (`[icons.overrides]`), which triggers the compositor's config watcher to
/// reload and repaint all shell layers.
pub(crate) fn spawn_icon_picker_for_app(favor_root: PathBuf, app_id: String, title: String) {
    if app_id.trim().is_empty() || app_id == LAUNCHER_APP_ID {
        return;
    }
    std::thread::spawn(move || {
        let mut cmd = std::process::Command::new(resolve_picker_bin());
        cmd.arg("--title")
            .arg(title)
            .arg("--ext")
            .arg("png,svg,ico")
            .stdin(std::process::Stdio::null())
            .stderr(std::process::Stdio::null());

        // `favor-comp` runs with WAYLAND_DISPLAY stripped from its own env; detect the
        // compositor's active Wayland socket so `favor-picker` can open its window.
        if std::env::var_os("WAYLAND_DISPLAY").is_none() {
            let runtime_candidates = [
                std::env::var_os("XDG_RUNTIME_DIR").map(PathBuf::from),
                Some(PathBuf::from("/run/user/1000")),
                Some(PathBuf::from("/run/user/0")),
            ];
            'outer: for dir in runtime_candidates.into_iter().flatten() {
                for sock in ["favor-0", "wayland-0"] {
                    if dir.join(sock).exists() {
                        cmd.env("XDG_RUNTIME_DIR", &dir);
                        cmd.env("WAYLAND_DISPLAY", sock);
                        cmd.env("XDG_SESSION_TYPE", "wayland");
                        break 'outer;
                    }
                }
            }
        }

        let Ok(out) = cmd.output() else { return };
        if !out.status.success() {
            return;
        }
        let chosen = String::from_utf8_lossy(&out.stdout).trim().to_string();
        if chosen.is_empty() {
            return;
        }
        let custom_dir = favor_config::custom_icons_dir();
        let _ = favor_fileops::icons::save_custom_icon(
            &favor_root,
            &custom_dir,
            &app_id,
            Path::new(&chosen),
        );
    });
}

/// Docks set up before FavorOS had its own Terminal still pin WezTerm, which is not in the system
/// any more. One that somebody installed is found before this.
fn terminal_of_old_pin<'a>(catalog: &'a [App], pin: &str) -> Option<&'a App> {
    let old = ["org.wezfurlong.wezterm", "wezterm"].iter().any(|id| pin.eq_ignore_ascii_case(id));
    catalog.iter().find(|a| old && a.id.eq_ignore_ascii_case("favor-terminal"))
}

/// Built-in fallback metadata for standard FavorOS pinned apps when `.desktop` files are absent.
fn builtin_fallback_exec(id: &str) -> Vec<String> {
    match id.to_ascii_lowercase().as_str() {
        "favor-files" => vec!["favor-files".into()],
        "favor-store" => vec!["favor-store".into()],
        "favor-terminal" => vec!["favor-terminal".into()],
        "favor-monitor" => vec!["favor-monitor".into()],
        "favor-firewall" => vec!["favor-firewall".into()],
        "favor-settings" => vec!["favor-settings".into()],
        "favor-text" => vec!["favor-text".into()],
        "favor-viewer" => vec!["favor-viewer".into()],
        "favor-calc" => vec!["favor-calc".into()],
        "favor-help" => vec!["favor-help".into()],
        "favor-support" => vec!["favor-support".into()],
        _ => Vec::new(),
    }
}

fn strip_exe_suffix(s: &str) -> &str {
    s.strip_suffix(".exe").unwrap_or(s)
}

fn app_matches_id_or_class(app: &App, needle: &str) -> bool {
    let n = needle.to_ascii_lowercase();
    if n.is_empty() {
        return false;
    }
    let n_stem = strip_exe_suffix(&n);
    app.id.to_ascii_lowercase() == n
        || (!app.wm_class.is_empty()
            && (app.wm_class.to_ascii_lowercase() == n
                || strip_exe_suffix(&app.wm_class.to_ascii_lowercase()) == n_stem))
        || app.id.to_ascii_lowercase().rsplit('.').next() == Some(n.as_str())
}

fn item_matches_window_app_id(item: &DockItemState, catalog: &[App], app_id: &str) -> bool {
    if item.id == LAUNCHER_APP_ID || app_id.is_empty() {
        return false;
    }
    let id_lc = app_id.to_ascii_lowercase();
    if item.id.to_ascii_lowercase() == id_lc || item.pin_key.to_ascii_lowercase() == id_lc {
        return true;
    }
    if item.id.to_ascii_lowercase().rsplit('.').next() == Some(id_lc.as_str()) {
        return true;
    }
    if let Some(app) = catalog.iter().find(|a| a.id.eq_ignore_ascii_case(&item.id)) {
        if app_matches_id_or_class(app, app_id) {
            return true;
        }
    }
    false
}

/// Pinned apps; on the live system (booted from the USB stick) «Install FavorOS» is added,
/// so after «Try FavorOS» the installer stays one click away.
pub fn effective_pinned(settings: &favor_config::Settings) -> Vec<String> {
    let mut v = settings.dock.pinned.clone();
    let live = is_live_session();
    if live && !v.iter().any(|p| p == "favor-install") {
        v.push("favor-install".into());
    }
    if !live {
        v.retain(|p| p != "favor-install");
    }
    v
}

/// True on the system booted from the USB stick / ISO (live session or installer).
pub fn is_live_session() -> bool {
    std::fs::read_to_string("/proc/cmdline")
        .map(|c| c.split_whitespace().any(|w| w == "favoros.live=1" || w == "favoros.installer=1"))
        .unwrap_or(false)
}

/// Returns `true` if `id` identifies a glowing empty drop-target placeholder slot.
pub fn is_drop_placeholder_id(id: &str) -> bool {
    id == DROP_PLACEHOLDER_ID || id.starts_with(DROP_PLACEHOLDER_PREFIX)
}

fn is_drop_spacer_id(id: &str) -> bool {
    id.starts_with(DROP_SPACER_PREFIX)
}

fn is_ephemeral_slot_id(id: &str) -> bool {
    is_drop_placeholder_id(id) || is_drop_spacer_id(id)
}

fn drop_placeholder_with_id(id: String) -> DockItemState {
    DockItemState {
        id,
        pin_key: String::new(),
        title: String::new(),
        icon_name: String::new(),
        exec: Vec::new(),
        pinned: false,
        window_ids: Vec::new(),
        running: false,
        focused: false,
        urgent: false,
    }
}

fn drop_spacer_with_id(id: String) -> DockItemState {
    drop_placeholder_with_id(id)
}

/// How long a new dock icon takes to appear, and a removed one to go.
pub const DOCK_APPEAR: Duration = Duration::from_millis(320);
pub const DOCK_VANISH: Duration = Duration::from_millis(260);

/// Look of one dock slot during its appear/vanish animation: `shrink` 0 = full slot, 1 = no slot;
/// `scale` of the icon (1 = normal); `fade` 0 = opaque, 1 = invisible.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct SlotLook {
    pub shrink: f32,
    pub scale: f32,
    pub fade: f32,
}

impl SlotLook {
    pub const REST: SlotLook = SlotLook { shrink: 0.0, scale: 1.0, fade: 0.0 };
}

/// Appearing (`t` 0..1): the slot opens, the icon grows from 0.4 with a light spring past 1
/// (up to ~1.06) and fades in.
pub fn appear_look(t: f32) -> SlotLook {
    let t = t.clamp(0.0, 1.0);
    let open = 1.0 - (1.0 - t).powi(3);
    // easeOutBack: overshoots ~10 %, so 0.4 + 0.6 × it peaks near 1.06.
    let (c1, u) = (1.70158_f32, t - 1.0);
    let back = 1.0 + (c1 + 1.0) * u.powi(3) + c1 * u.powi(2);
    let alpha = (t / 0.55).min(1.0);
    SlotLook { shrink: 1.0 - open, scale: 0.4 + 0.6 * back, fade: 1.0 - alpha * (2.0 - alpha) }
}

/// Vanishing (`t` 0..1): the icon shrinks to 0.4 and dissolves while the slot closes.
pub fn vanish_look(t: f32) -> SlotLook {
    let t = t.clamp(0.0, 1.0);
    let close = if t < 0.5 { 4.0 * t.powi(3) } else { 1.0 - (-2.0 * t + 2.0).powi(3) / 2.0 };
    SlotLook { shrink: close, scale: 1.0 - 0.6 * t * t, fade: (t / 0.8).min(1.0) }
}

/// Progress `t` in `0..=1` at which `appear_look(t).shrink == shrink`.
fn appear_t_for_shrink(shrink: f32) -> f32 {
    1.0 - shrink.clamp(0.0, 1.0).cbrt()
}

/// Progress `t` in `0..=1` at which `vanish_look(t).shrink == shrink`.
fn vanish_t_for_shrink(shrink: f32) -> f32 {
    let s = shrink.clamp(0.0, 1.0);
    if s < 0.5 {
        (s / 4.0).cbrt()
    } else {
        1.0 - ((1.0 - s) / 4.0).cbrt()
    }
}

/// Start timestamp so `appear_look` at `now` matches `shrink` seamlessly.
fn appear_start_for_shrink(now: Duration, shrink: f32) -> Duration {
    let elapsed = Duration::from_secs_f32(appear_t_for_shrink(shrink) * DOCK_APPEAR.as_secs_f32());
    now.saturating_sub(elapsed)
}

/// Start timestamp so `vanish_look` at `now` matches `shrink` seamlessly.
fn vanish_start_for_shrink(now: Duration, shrink: f32) -> Duration {
    let elapsed = Duration::from_secs_f32(vanish_t_for_shrink(shrink) * DOCK_VANISH.as_secs_f32());
    now.saturating_sub(elapsed)
}

/// An item as the dock shows it: also icons still appearing or already removed but going.
#[derive(Debug, Clone, PartialEq)]
pub struct DisplaySlot {
    pub item: DockItemState,
    pub entering: Option<Duration>,
    pub leaving: Option<Duration>,
}

impl DisplaySlot {
    pub fn look(&self, now: Duration) -> SlotLook {
        if let Some(start) = self.leaving {
            vanish_look(now.saturating_sub(start).as_secs_f32() / DOCK_VANISH.as_secs_f32())
        } else if let Some(start) = self.entering {
            appear_look(now.saturating_sub(start).as_secs_f32() / DOCK_APPEAR.as_secs_f32())
        } else {
            SlotLook::REST
        }
    }

    fn animating(&self, now: Duration) -> bool {
        self.leaving.is_some_and(|s| now.saturating_sub(s) < DOCK_VANISH)
            || self.entering.is_some_and(|s| now.saturating_sub(s) < DOCK_APPEAR)
    }
}

/// New dock contents over the shown ones: new ids start appearing, gone ids stay (vanishing)
/// at their place until their animation ends, the rest keep their state. Without `animate`
/// (startup, animations off) the result is just `next`.
pub fn merge_display(old: &[DisplaySlot], next: &[DockItemState], now: Duration, animate: bool) -> Vec<DisplaySlot> {
    let mut out: Vec<DisplaySlot> = next
        .iter()
        .map(|it| {
            let prev = old.iter().find(|d| d.item.id == it.id);
            let entering = match prev {
                Some(d) if d.leaving.is_none() => d.entering,
                // Came back while going away (or new): appears again.
                _ if animate => Some(now),
                _ => None,
            };
            DisplaySlot { item: it.clone(), entering, leaving: None }
        })
        .collect();
    if !animate {
        return out;
    }
    for (i, d) in old.iter().enumerate() {
        if next.iter().any(|it| it.id == d.item.id) {
            continue;
        }
        // After the nearest earlier neighbour still shown.
        let at = old[..i]
            .iter()
            .rev()
            .find_map(|p| out.iter().position(|o| o.item.id == p.item.id))
            .map_or(0, |p| p + 1);
        out.insert(at, DisplaySlot { item: d.item.clone(), entering: None, leaving: Some(d.leaving.unwrap_or(now)) });
    }
    out
}

/// Inserts (or moves) `id` into `pinned` at `index`; returns `true` if the list changed.
pub fn pin_at(pinned: &mut Vec<String>, id: &str, index: usize) -> bool {
    let before = pinned.clone();
    pinned.retain(|p| !p.eq_ignore_ascii_case(id));
    let index = index.min(pinned.len());
    pinned.insert(index, id.to_string());
    *pinned != before
}

/// Merges `Settings.dock.pinned` and active `windows` against `catalog` into ordered dock entries.
pub fn resolve_dock_items<F>(
    pinned: &[String],
    catalog: &[App],
    windows: &[WindowSummary],
    mut fallback_title: F,
) -> Vec<DockItemState>
where
    F: FnMut(&str) -> String,
{
    let mut items: Vec<DockItemState> = Vec::new();
    let mut seen_ids: HashSet<String> = HashSet::new();

    for pin in pinned {
        if pin.trim().is_empty() {
            continue;
        }
        if pin == LAUNCHER_APP_ID {
            if seen_ids.insert(LAUNCHER_APP_ID.to_string()) {
                items.push(DockItemState {
                    id: LAUNCHER_APP_ID.to_string(),
                    pin_key: pin.clone(),
                    title: fallback_title(LAUNCHER_APP_ID),
                    icon_name: LAUNCHER_APP_ID.to_string(),
                    exec: Vec::new(),
                    pinned: true,
                    window_ids: Vec::new(),
                    running: false,
                    focused: false,
                    urgent: false,
                });
            }
            continue;
        }

        let resolved = catalog
            .iter()
            .find(|a| a.id.eq_ignore_ascii_case(pin))
            .or_else(|| apps::for_window(catalog, pin))
            .or_else(|| terminal_of_old_pin(catalog, pin));

        let canonical_id = resolved
            .map(|a| a.id.clone())
            .unwrap_or_else(|| pin.clone());
        let key_lc = canonical_id.to_ascii_lowercase();
        if !seen_ids.insert(key_lc) {
            continue;
        }

        let (title, icon_name, exec) = match resolved {
            Some(app) => (app.name.clone(), app.icon.clone(), app.exec.clone()),
            None => {
                let exec = builtin_fallback_exec(pin);
                // The program was removed: no icon in the dock (it stays in the pinned list and
                // comes back in its place if the program is installed again).
                if exec.is_empty() {
                    seen_ids.remove(&canonical_id.to_ascii_lowercase());
                    continue;
                }
                (fallback_title(pin), pin.clone(), exec)
            }
        };

        items.push(DockItemState {
            id: canonical_id,
            pin_key: pin.clone(),
            title,
            icon_name,
            exec,
            pinned: true,
            window_ids: Vec::new(),
            running: false,
            focused: false,
            urgent: false,
        });
    }

    // Attach running windows to existing pinned/unpinned entries, or append new unpinned items.
    // In opening order (ids grow with each new window), not stacking order: focusing a window
    // must not move its icon.
    let mut by_age: Vec<&WindowSummary> = windows.iter().collect();
    by_age.sort_by_key(|w| w.id);
    for win in by_age {
        let matched_app = (!win.app_id.is_empty())
            .then(|| apps::for_window(catalog, &win.app_id))
            .flatten();

        let existing_idx = items.iter().position(|item| {
            if let Some(app) = matched_app {
                if item.id.eq_ignore_ascii_case(&app.id) {
                    return true;
                }
            }
            item_matches_window_app_id(item, catalog, &win.app_id)
        });

        if let Some(idx) = existing_idx {
            let item = &mut items[idx];
            if !item.window_ids.contains(&win.id) {
                item.window_ids.push(win.id);
            }
            item.running = true;
            item.focused |= win.focused;
            item.urgent |= win.urgent;
        } else {
            let (id, title, icon_name, exec) = match matched_app {
                Some(app) => (
                    app.id.clone(),
                    app.name.clone(),
                    app.icon.clone(),
                    app.exec.clone(),
                ),
                None => {
                    let id = if !win.app_id.is_empty() {
                        win.app_id.clone()
                    } else {
                        format!("window-{}", win.id)
                    };
                    let title = if !win.title.is_empty() {
                        win.title.clone()
                    } else {
                        id.clone()
                    };
                    (id.clone(), title, id, Vec::new())
                }
            };
            items.push(DockItemState {
                pin_key: id.clone(),
                id,
                title,
                icon_name,
                exec,
                pinned: false,
                window_ids: vec![win.id],
                running: true,
                focused: win.focused,
                urgent: win.urgent,
            });
        }
    }

    items
}

/// Filters `windows` belonging to `target_app_id`, resolving Flatpak reverse-DNS IDs and
/// `StartupWMClass` aliases through `apps::for_window`.
pub fn filter_windows_for_app<'a>(
    target_app_id: &str,
    catalog: &[App],
    windows: &'a [WindowSummary],
) -> Vec<&'a WindowSummary> {
    if target_app_id.is_empty() || target_app_id == LAUNCHER_APP_ID {
        return Vec::new();
    }
    let resolved_target = catalog
        .iter()
        .find(|a| a.id.eq_ignore_ascii_case(target_app_id))
        .or_else(|| apps::for_window(catalog, target_app_id));
    let canonical_id = resolved_target
        .map(|a| a.id.as_str())
        .unwrap_or(target_app_id);
    let synthetic_item = DockItemState {
        id: canonical_id.to_string(),
        pin_key: target_app_id.to_string(),
        title: String::new(),
        icon_name: String::new(),
        exec: Vec::new(),
        pinned: false,
        window_ids: Vec::new(),
        running: false,
        focused: false,
        urgent: false,
    };

    windows
        .iter()
        .filter(|win| {
            if let Some(win_app) = (!win.app_id.is_empty())
                .then(|| apps::for_window(catalog, &win.app_id))
                .flatten()
            {
                if win_app.id.eq_ignore_ascii_case(canonical_id) {
                    return true;
                }
            }
            item_matches_window_app_id(&synthetic_item, catalog, &win.app_id)
        })
        .collect()
}

/// Decides what a left-click on `item` should do, accounting for multi-window dock previews:
/// a single window focuses/minimizes as usual, whereas clicking a multi-window app opens its
/// preview popover first when `previews_enabled` and not already open for that app.
pub fn dock_click_decision_with_previews(
    item: &DockItemState,
    windows: &[WindowSummary],
    active_workspace: u32,
    previews_enabled: bool,
    preview_open_for_item: bool,
) -> DockClickDecision {
    if previews_enabled && !preview_open_for_item && item.window_ids.len() > 1 {
        return DockClickDecision::ShowPreviews(item.id.clone());
    }
    dock_click_decision(item, windows, active_workspace)
}

/// Decides what a left-click on `item` should do (launch, focus, minimize, or cycle windows).
pub fn dock_click_decision(
    item: &DockItemState,
    windows: &[WindowSummary],
    active_workspace: u32,
) -> DockClickDecision {
    if item.id == LAUNCHER_APP_ID {
        return DockClickDecision::OpenLauncher;
    }
    if item.window_ids.is_empty() {
        return DockClickDecision::Launch {
            id: item.id.clone(),
            exec: item.exec.clone(),
        };
    }

    if item.window_ids.len() == 1 {
        let wid = item.window_ids[0];
        if let Some(w) = windows.iter().find(|w| w.id == wid) {
            if w.focused && !w.minimized && w.workspace == active_workspace {
                return DockClickDecision::MinimizeWindow(wid);
            }
        }
        return DockClickDecision::FocusWindow(wid);
    }

    // Multiple windows for this app: cycle deterministically by window ID if one is focused,
    // otherwise focus the most recently used (topmost in stack) window of this app.
    let mut sorted_ids = item.window_ids.clone();
    sorted_ids.sort_unstable();

    if let Some(focused_id) = sorted_ids.iter().copied().find(|&id| {
        windows
            .iter()
            .any(|w| w.id == id && w.focused && !w.minimized)
    }) {
        let pos = sorted_ids
            .iter()
            .position(|&id| id == focused_id)
            .unwrap_or(0);
        let next = sorted_ids[(pos + 1) % sorted_ids.len()];
        return DockClickDecision::FocusWindow(next);
    }

    // Pick topmost visible window on active workspace, else any visible window, else last window.
    let top_active = windows
        .iter()
        .rev()
        .find(|w| sorted_ids.contains(&w.id) && !w.minimized && w.workspace == active_workspace)
        .or_else(|| {
            windows
                .iter()
                .rev()
                .find(|w| sorted_ids.contains(&w.id) && !w.minimized)
        })
        .or_else(|| windows.iter().rev().find(|w| sorted_ids.contains(&w.id)))
        .map(|w| w.id)
        .unwrap_or(sorted_ids[0]);

    DockClickDecision::FocusWindow(top_active)
}

/// Visual thickness of the unmagnified dock glass pill (without outer edge margin).
pub fn dock_glass_thickness(icon_size: u32) -> f32 {
    let icon = icon_size.clamp(32, 72) as f32;
    icon + 2.0 * DOCK_PAD + 6.0
}

/// Exclusive zone thickness reserved on the dock's screen edge (0 in `AutoHide` mode).
/// Screen edge reserved for the dock: only when it is always shown. With smart hiding windows
/// use the whole screen (a maximized window reaches the bottom) and the dock gets out of the way
/// when a window covers it, as in Ubuntu.
pub fn dock_exclusive_thickness(icon_size: u32, visibility: DockVisibility) -> i32 {
    match visibility {
        DockVisibility::AutoHide | DockVisibility::Intelligent => 0,
        DockVisibility::Always => (dock_glass_thickness(icon_size) + DOCK_EDGE_MARGIN).ceil() as i32,
    }
}

/// «Панель» style: icon size in the bar (the dock's icon size setting scaled down, 24..40).
pub fn panel_icon(icon_size: u32) -> f32 {
    (icon_size as f32 * 0.6).round().clamp(24.0, 40.0)
}

/// Space between icons in the bar: tiles 8 px around each icon, 4 px apart.
const PANEL_GAP: f32 = 20.0;

/// Height of the bar along the bottom edge.
pub fn panel_height(icon_size: u32) -> f32 {
    panel_icon(icon_size) + 22.0
}

/// Screen edge kept for the bar (as for the floating dock: only when always shown).
pub fn panel_exclusive_thickness(icon_size: u32, visibility: DockVisibility) -> i32 {
    match visibility {
        DockVisibility::AutoHide | DockVisibility::Intelligent => 0,
        DockVisibility::Always => panel_height(icon_size).ceil() as i32,
    }
}

/// Screen edge kept for the dock with these settings, in either style.
pub fn dock_exclusive_for(dock: &favor_config::Dock) -> i32 {
    if dock.style == DockStyle::Panel && dock.position == DockPosition::Bottom {
        return panel_exclusive_thickness(dock.icon_size, dock.visibility);
    }
    dock_exclusive_thickness(dock.icon_size, dock.visibility)
}

/// Icon `index` of `count` in the bar, centred along the bottom edge.
pub fn panel_icon_rect(output_w: f32, output_h: f32, icon_size: u32, count: usize, index: usize) -> RectF {
    let icon = panel_icon(icon_size);
    let count = count.max(1);
    let idx = index.min(count - 1) as f32;
    let span = count as f32 * icon + (count - 1) as f32 * PANEL_GAP;
    let x = (output_w - span) * 0.5 + idx * (icon + PANEL_GAP);
    let y = output_h - panel_height(icon_size) + 11.0;
    RectF::new(x, y, icon, icon)
}

/// Resting glass pill rectangle of the dock in output-local logical coordinates.
pub fn dock_resting_rect(
    output_w: f32,
    output_h: f32,
    position: DockPosition,
    icon_size: u32,
    item_count: usize,
) -> RectF {
    let icon = icon_size.clamp(32, 72) as f32;
    let count = item_count.max(1) as f32;
    let span = count * icon + (count - 1.0) * DOCK_GAP + 2.0 * DOCK_PAD;
    let thick = dock_glass_thickness(icon_size);
    match position {
        DockPosition::Bottom => {
            let w = span.min(output_w.max(1.0));
            let x = (output_w - w) * 0.5;
            let y = (output_h - thick - DOCK_EDGE_MARGIN).max(0.0);
            RectF::new(x, y, w, thick)
        }
        DockPosition::Left => {
            let h = span.min(output_h.max(1.0));
            let y = (output_h - h) * 0.5;
            RectF::new(DOCK_EDGE_MARGIN, y, thick, h)
        }
        DockPosition::Right => {
            let h = span.min(output_h.max(1.0));
            let y = (output_h - h) * 0.5;
            let x = (output_w - thick - DOCK_EDGE_MARGIN).max(0.0);
            RectF::new(x, y, thick, h)
        }
    }
}

/// `resting` stretched (centred) along the dock to `span`; a non-positive span keeps it.
pub fn glass_rect_with_span(resting: RectF, position: DockPosition, span: f32) -> RectF {
    if !(span > 0.0) {
        return resting;
    }
    match position {
        DockPosition::Bottom => RectF::new(resting.x + (resting.w - span) * 0.5, resting.y, span, resting.h),
        DockPosition::Left | DockPosition::Right => {
            RectF::new(resting.x, resting.y + (resting.h - span) * 0.5, resting.w, span)
        }
    }
}

/// Resting output-local logical rectangle of the dock icon at `index` (out of `item_count`).
pub fn dock_icon_rect(
    output_w: f32,
    output_h: f32,
    position: DockPosition,
    icon_size: u32,
    item_count: usize,
    index: usize,
) -> RectF {
    let icon = icon_size.clamp(32, 72) as f32;
    let count = item_count.max(1);
    let idx = index.min(count - 1) as f32;
    let base_span = count as f32 * icon + (count - 1) as f32 * DOCK_GAP;
    match position {
        DockPosition::Bottom => {
            let start_x = (output_w - base_span) * 0.5;
            let x = start_x + idx * (icon + DOCK_GAP);
            let y = (output_h - DOCK_EDGE_MARGIN - DOCK_PAD - 6.0 - icon).max(0.0);
            RectF::new(x, y, icon, icon)
        }
        DockPosition::Left => {
            let start_y = (output_h - base_span) * 0.5;
            let x = DOCK_EDGE_MARGIN + DOCK_PAD + 6.0;
            let y = start_y + idx * (icon + DOCK_GAP);
            RectF::new(x, y, icon, icon)
        }
        DockPosition::Right => {
            let start_y = (output_h - base_span) * 0.5;
            let x = (output_w - DOCK_EDGE_MARGIN - DOCK_PAD - 6.0 - icon).max(0.0);
            let y = start_y + idx * (icon + DOCK_GAP);
            RectF::new(x, y, icon, icon)
        }
    }
}

/// Computes the insertion slot index (`0..=other_indices.len()`) for a drag at output-local
/// logical `(x, y)` over or near the dock, or `None` when outside the dock drop zone.
///
/// `total_slots` is the current number of slots in the dock (including any active drop
/// placeholder or moving item); `other_indices` are the slot indices of the stationary items
/// in visual order. When `launcher_first` is true, slot `0` stays reserved for the launcher.
#[allow(clippy::too_many_arguments)]
pub fn dock_drop_slot_at(
    x: f32,
    y: f32,
    output_w: f32,
    output_h: f32,
    position: DockPosition,
    icon_size: u32,
    total_slots: usize,
    other_indices: &[usize],
    launcher_first: bool,
) -> Option<usize> {
    let n = total_slots.max(other_indices.len()).max(1);
    let r = dock_resting_rect(output_w, output_h, position, icon_size, n);
    let m = DOCK_DROP_ZONE_MARGIN_PX;
    if x < r.x - m || x > r.x + r.w + m || y < r.y - m || y > r.y + r.h + m {
        return None;
    }
    let vertical = !matches!(position, DockPosition::Bottom);
    let p = if vertical { y } else { x };
    let mut slot = 0usize;
    for (k, &idx) in other_indices.iter().enumerate() {
        let c = dock_icon_rect(output_w, output_h, position, icon_size, n, idx);
        let center = if vertical { c.y + c.h * 0.5 } else { c.x + c.w * 0.5 };
        if p > center {
            slot = k + 1;
        }
    }
    if launcher_first && !other_indices.is_empty() {
        slot = slot.max(1);
    }
    Some(slot)
}

/// Computes `(window_rect, hit_rect)` in output-local logical coordinates for the `DockWindow`
/// Slint layer. `window_rect` includes headroom for magnification, bounce, and tooltips;
/// `hit_rect` covers only the interactive dock strip so surrounding windows remain clickable.
pub fn dock_window_geometry(
    output_w: f32,
    output_h: f32,
    position: DockPosition,
    icon_size: u32,
    item_count: usize,
) -> (RectF, RectF) {
    dock_window_geometry_span(output_w, output_h, position, icon_size, item_count.max(1) as f32)
}

/// [`dock_window_geometry`] for a fractional number of icons (slots opening or closing).
pub fn dock_window_geometry_span(
    output_w: f32,
    output_h: f32,
    position: DockPosition,
    icon_size: u32,
    count: f32,
) -> (RectF, RectF) {
    let out_w = output_w.floor().max(1.0);
    let out_h = output_h.floor().max(1.0);
    let icon = icon_size.clamp(32, 72) as f32;
    let count = count.max(1.0);
    let base_span = count * icon + (count - 1.0) * DOCK_GAP;
    let dock_span = base_span + 2.0 * DOCK_PAD + icon * 2.0;
    let dock_depth = icon * DOCK_MAGNIFICATION + 2.0 * DOCK_PAD + 6.0;
    let hit_depth = (dock_depth + DOCK_EDGE_MARGIN).ceil();
    let hit_span = (base_span + 2.0 * DOCK_PAD + icon * 1.6).ceil();

    match position {
        DockPosition::Bottom => {
            let win_w = (dock_span + 2.0 * DOCK_SIDE_MARGIN)
                .ceil()
                .max(64.0)
                .min(out_w);
            let win_h = (dock_depth + DOCK_EDGE_MARGIN + DOCK_TOOLTIP_HEADROOM)
                .ceil()
                .max(64.0)
                .min(out_h);
            let win_x = ((out_w - win_w) * 0.5).floor().max(0.0);
            let win_y = (out_h - win_h).floor().max(0.0);

            let hit_w = hit_span.min(win_w);
            let hit_h = hit_depth.min(win_h);
            let hit_x = ((out_w - hit_w) * 0.5)
                .floor()
                .clamp(win_x, (win_x + win_w - hit_w).max(win_x));
            let hit_y = (out_h - hit_h).floor().max(win_y);
            (
                RectF::new(win_x, win_y, win_w, win_h),
                RectF::new(hit_x, hit_y, hit_w, hit_h),
            )
        }
        DockPosition::Left => {
            let win_w = (dock_depth + DOCK_EDGE_MARGIN + DOCK_TOOLTIP_HEADROOM + 96.0)
                .ceil()
                .max(64.0)
                .min(out_w);
            let win_h = (dock_span + 2.0 * DOCK_SIDE_MARGIN)
                .ceil()
                .max(64.0)
                .min(out_h);
            let win_y = ((out_h - win_h) * 0.5).floor().max(0.0);

            let hit_w = hit_depth.min(win_w);
            let hit_h = hit_span.min(win_h);
            let hit_y = ((out_h - hit_h) * 0.5)
                .floor()
                .clamp(win_y, (win_y + win_h - hit_h).max(win_y));
            (
                RectF::new(0.0, win_y, win_w, win_h),
                RectF::new(0.0, hit_y, hit_w, hit_h),
            )
        }
        DockPosition::Right => {
            let win_w = (dock_depth + DOCK_EDGE_MARGIN + DOCK_TOOLTIP_HEADROOM + 96.0)
                .ceil()
                .max(64.0)
                .min(out_w);
            let win_h = (dock_span + 2.0 * DOCK_SIDE_MARGIN)
                .ceil()
                .max(64.0)
                .min(out_h);
            let win_x = (out_w - win_w).floor().max(0.0);
            let win_y = ((out_h - win_h) * 0.5).floor().max(0.0);

            let hit_w = hit_depth.min(win_w);
            let hit_h = hit_span.min(win_h);
            let hit_x = (out_w - hit_w).floor().max(win_x);
            let hit_y = ((out_h - hit_h) * 0.5)
                .floor()
                .clamp(win_y, (win_y + win_h - hit_h).max(win_y));
            (
                RectF::new(win_x, win_y, win_w, win_h),
                RectF::new(hit_x, hit_y, hit_w, hit_h),
            )
        }
    }
}

/// True if `pos` (in output-local logical coordinates) touches the dock's reveal edge.
pub fn is_pointer_near_dock_edge(
    pos: (f32, f32),
    output_w: f32,
    output_h: f32,
    position: DockPosition,
) -> bool {
    match position {
        DockPosition::Bottom => pos.1 >= output_h - DOCK_EDGE_REVEAL_PX,
        DockPosition::Left => pos.0 <= DOCK_EDGE_REVEAL_PX,
        DockPosition::Right => pos.0 >= output_w - DOCK_EDGE_REVEAL_PX,
    }
}

/// Evaluates whether the dock should be hidden under `visibility` given active-workspace window
/// rectangles (in output-local coordinates) and pointer/menu state.
pub fn should_dock_hide(
    visibility: DockVisibility,
    dock_rect: RectF,
    active_ws_window_rects: &[RectF],
    pointer_near_edge: bool,
    pointer_in_dock: bool,
    menu_open: bool,
) -> bool {
    if menu_open {
        return false;
    }
    match visibility {
        DockVisibility::Always => false,
        DockVisibility::AutoHide => !(pointer_near_edge || pointer_in_dock),
        DockVisibility::Intelligent => {
            if pointer_near_edge || pointer_in_dock {
                return false;
            }
            active_ws_window_rects
                .iter()
                .any(|win_rect| win_rect.intersects(dock_rect))
        }
    }
}

/// Computes the vertical/horizontal launch bounce offset in logical pixels at `elapsed`.
pub fn bounce_offset_px(elapsed: Duration, animations_enabled: bool) -> f32 {
    if !animations_enabled || elapsed >= LAUNCH_BOUNCE_MAX {
        return 0.0;
    }
    let phase = (elapsed.as_secs_f32() % BOUNCE_PERIOD_SECS) / BOUNCE_PERIOD_SECS;
    let s = (phase * std::f32::consts::PI).sin();
    s * s * BOUNCE_AMPLITUDE_PX
}

/// Three jumps, each lower than the one before, of an icon whose program asks for attention.
pub fn attention_bounce_px(elapsed: Duration, animations_enabled: bool) -> f32 {
    if !animations_enabled || elapsed >= DOCK_ATTENTION_DURATION {
        return 0.0;
    }
    let t = elapsed.as_secs_f32() / DOCK_ATTENTION_DURATION.as_secs_f32();
    (t * 3.0 * std::f32::consts::PI).sin().abs() * (1.0 - t * 0.75) * 18.0
}

/// Computes a brief damped spring-catch offset in logical pixels when a dock icon receives
/// or restores a minimized window.
pub fn dock_accept_bounce_px(elapsed: Duration, animations_enabled: bool) -> f32 {
    if !animations_enabled || elapsed >= DOCK_ACCEPT_PULSE_DURATION {
        return 0.0;
    }
    let t = elapsed.as_secs_f32() / DOCK_ACCEPT_PULSE_DURATION.as_secs_f32();
    let fade = 1.0 - t;
    let wave = (t * 1.5 * std::f32::consts::PI).sin().abs();
    wave * (-2.4 * t).exp() * fade * 11.0
}

#[derive(Debug, Clone, Copy)]
struct LaunchingEntry {
    started: Duration,
    baseline_windows: usize,
}

/// Embedded Slint `DockWindow` layer supporting both GPU (FemtoVG) and software rendering.
pub struct DockLayer {
    component: DockWindow,
    adapter: Rc<LayerWindowAdapter>,
    actions: Rc<RefCell<Vec<DockAction>>>,
    output_size: (u32, u32),
    window_rect: RectF,
    hit_rect: RectF,
    scale: f32,
    position: DockPosition,
    visibility: DockVisibility,
    icon_size: u32,
    magnification: bool,
    animations_enabled: bool,
    language: String,
    favor_root: PathBuf,
    icon_overrides: favor_config::Icons,
    pinned: Vec<String>,
    data_dirs: Vec<PathBuf>,
    catalog: Vec<App>,
    /// Modification times of the `applications` folders at the last scan.
    catalog_stamp: Vec<Option<std::time::SystemTime>>,
    /// When they were last read, after the first time.
    catalog_read: Option<std::time::Instant>,
    /// When the folders were last looked at for new programs.
    catalog_looked: Option<std::time::Instant>,
    /// They had changed just before that: read once more when nothing is being written any longer.
    catalog_again: bool,
    /// The last reading found other programs than before.
    catalog_moved: bool,
    icon_cache: HashMap<String, Image>,
    /// Resolved dock entries without active drop placeholders or drag-reorder preview.
    base_items: Vec<DockItemState>,
    /// Active target dock entries (including any open drop placeholder or previewed reorder).
    items: Vec<DockItemState>,
    /// What the dock shows: `items` plus icons still appearing or going away.
    display: Vec<DisplaySlot>,
    /// The dock's icons, updated in place (rows are never all recreated).
    model: Rc<VecModel<DockApp>>,
    launching: HashMap<String, LaunchingEntry>,
    accept_pulses: HashMap<String, Duration>,
    /// Programs that just asked for attention: their icon jumps a few times, then only glows.
    attention: HashMap<String, Duration>,
    style: DockStyle,
    /// Length the status area adds to a floating dock (read back from the UI).
    status_span: f32,
    tray_shown: Vec<crate::ui::TrayIcon>,
    /// The dock of a monitor that is not the main one: of the status area it has the player and
    /// the clock.
    aside: bool,
    /// Unread counters by desktop id (lowercase, without `.desktop`), from favor-tray.
    badges: HashMap<String, u32>,
    /// Unread notifications: desktop id, name of the program, how many.
    note_counts: Vec<(String, String, u32)>,
    /// Slot where a dragged app would be pinned (counted among stationary items).
    drop_slot: Option<usize>,
    /// Canonical id of an existing dock icon currently preview-moved to `drop_slot` (if already on dock).
    drop_app_id: Option<String>,
    /// Active glowing placeholder slot id in `items`/`display` when dragging a new app.
    active_placeholder_id: Option<String>,
    /// Monotonic counter for unique placeholder/spacer ids during smooth transitions.
    drop_seq: u64,
    last_pointer: LogicalPosition,
    pointer_inside: bool,
    /// More icons than the screen has room for: how far they are scrolled.
    scroll: DockScroll,
    /// The length they are seen in; 0 when all fit.
    view: f32,
    /// «Панель»: how far the icons stepped aside for the status area, and the area's length.
    shift: f32,
    panel_status: f32,
    /// The active program; its icon comes into view when it changes.
    focused_id: Option<String>,
    /// Where an icon was last carried over the screen.
    carried: std::cell::Cell<(f32, f32)>,
    /// Icons grew or shrank under the pointer at the last tick.
    grew: bool,
    /// Time of the last update (slot animations).
    last_now: Duration,
    sw_buf: Vec<PremultipliedRgbaColor>,
    sw_rgba: Vec<u8>,
}

fn apps_stamp(dirs: &[PathBuf]) -> Vec<Option<std::time::SystemTime>> {
    let when = |p: PathBuf| std::fs::metadata(p).and_then(|m| m.modified()).ok();
    // A part of the device that was found brings its programs.
    dirs.iter().map(|d| when(d.join("applications"))).chain([when(favor_config::board::FOUND.into())]).collect()
}

/// How long after a change an entry may still be half written.
const SETTLES_IN: Duration = Duration::from_secs(3);
/// Reading takes tens of milliseconds, and the whole screen waits: an installer that puts one
/// entry after another has them read this often at most.
const READ_APART: Duration = Duration::from_millis(500);
/// How often the folders of the programs are looked at while frames are drawn.
const LOOK_APART: Duration = Duration::from_millis(100);

/// Whether a folder changed a moment ago: an entry may have been read half written, and the rest
/// of it changes nothing in the time of the folder.
fn changed_just_now(stamp: &[Option<std::time::SystemTime>], now: std::time::SystemTime) -> bool {
    stamp.iter().flatten().any(|t| now.duration_since(*t).is_ok_and(|d| d <= SETTLES_IN))
}

impl DockLayer {
    /// Creates a GPU-accelerated `DockWindow` layer sharing the compositor's EGL context.
    pub fn new_gl(
        display: &EGLDisplay,
        share: &EGLContext,
        output_w: u32,
        output_h: u32,
        scale: f32,
        favor_root: &Path,
        settings: &Settings,
    ) -> Result<Self, String> {
        init_platform()?;
        let scale = sanitize_scale(scale);
        let (win_rect, hit_rect) = dock_window_geometry(
            output_w.max(1) as f32,
            output_h.max(1) as f32,
            settings.dock.position,
            settings.dock.icon_size,
            settings.dock.pinned.len().max(1),
        );
        let lw = win_rect.w.ceil().max(1.0) as u32;
        let lh = win_rect.h.ceil().max(1.0) as u32;
        let pw = ((lw as f32) * scale).round().max(1.0) as u32;
        let ph = ((lh as f32) * scale).round().max(1.0) as u32;
        let gl = GlLayer::new(display, share, pw, ph)?;
        let adapter = LayerWindowAdapter::new_gl(gl, scale)?;
        Self::finish_init(
            adapter,
            (output_w.max(1), output_h.max(1)),
            win_rect,
            hit_rect,
            scale,
            favor_root,
            settings,
        )
    }

    /// Creates a software-rendered `DockWindow` layer (Pixman fallback and tests).
    pub fn new_software(
        output_w: u32,
        output_h: u32,
        scale: f32,
        favor_root: &Path,
        settings: &Settings,
    ) -> Result<Self, String> {
        init_platform()?;
        let scale = sanitize_scale(scale);
        let (win_rect, hit_rect) = dock_window_geometry(
            output_w.max(1) as f32,
            output_h.max(1) as f32,
            settings.dock.position,
            settings.dock.icon_size,
            settings.dock.pinned.len().max(1),
        );
        let lw = win_rect.w.ceil().max(1.0) as u32;
        let lh = win_rect.h.ceil().max(1.0) as u32;
        let adapter = LayerWindowAdapter::new_software(lw, lh, scale, RepaintBufferType::ReusedBuffer);
        Self::finish_init(
            adapter,
            (output_w.max(1), output_h.max(1)),
            win_rect,
            hit_rect,
            scale,
            favor_root,
            settings,
        )
    }

    fn finish_init(
        adapter: Rc<LayerWindowAdapter>,
        output_size: (u32, u32),
        window_rect: RectF,
        hit_rect: RectF,
        scale: f32,
        favor_root: &Path,
        settings: &Settings,
    ) -> Result<Self, String> {
        let component = with_prepared_adapter(adapter.clone(), DockWindow::new)
            .map_err(|e| format!("DockWindow::new failed: {e}"))?;

        let actions = Rc::new(RefCell::new(Vec::new()));
        {
            let q = actions.clone();
            component.on_launch(move |id| {
                q.borrow_mut().push(DockAction::Clicked(id.into()));
            });
        }
        {
            let q = actions.clone();
            component.on_new_window(move |id| {
                q.borrow_mut().push(DockAction::NewWindow(id.into()));
            });
        }
        {
            let q = actions.clone();
            component.on_context(move |id, x, y| {
                q.borrow_mut().push(DockAction::OpenContextMenu {
                    id: id.into(),
                    local_x: x,
                    local_y: y,
                });
            });
        }
        {
            let q = actions.clone();
            component.on_drag_move(move |id, x, y| {
                q.borrow_mut().push(DockAction::DragMove { id: id.into(), local_x: x, local_y: y });
            });
        }
        {
            let q = actions.clone();
            component.on_drag_end(move |id, x, y| {
                q.borrow_mut().push(DockAction::DragEnd { id: id.into(), local_x: x, local_y: y });
            });
        }
        {
            use crate::topbar::TopBarAction as T;
            let push = |a: T| {
                let q = actions.clone();
                move || q.borrow_mut().push(DockAction::Status(a.clone()))
            };
            component.on_toggle_calendar(push(T::ToggleCalendar));
            component.on_toggle_control(push(T::ToggleControl));
            component.on_power_menu(push(T::PowerMenu));
            component.on_stop_recording(push(T::StopRecording));
            component.on_end_help(push(T::EndHelp));
            component.on_open_game_bar(push(T::OpenGameBar));
            component.on_switch_layout(push(T::SwitchLayout));
            let q = actions.clone();
            component.on_tray_click(move |key, button, x, y| {
                q.borrow_mut().push(DockAction::Tray { key: key.into(), button, local_x: x, local_y: y });
            });
            let q = actions.clone();
            component.on_tray_scroll(move |key, delta| {
                q.borrow_mut().push(DockAction::Status(T::TrayScroll { key: key.into(), delta }));
            });
        }

        {
            let q = actions.clone();
            crate::tray::on_player_command(&component.global::<crate::ui::ShellState>(), component.as_weak(), move |name, command| {
                q.borrow_mut().push(DockAction::Player { name, command });
            });
        }

        component
            .show()
            .map_err(|e| format!("DockWindow::show failed: {e}"))?;
        adapter.sync_initial_geometry(
            window_rect.w.ceil().max(1.0) as u32,
            window_rect.h.ceil().max(1.0) as u32,
            scale,
        );

        let flatpak_root = favor_root.join("flatpak");
        let data_dirs = apps::data_dirs(&flatpak_root);
        let catalog = apps::scan(&data_dirs, &settings.locale.language);

        let mut layer = Self {
            component,
            adapter,
            actions,
            output_size,
            window_rect,
            hit_rect,
            scale,
            position: settings.dock.position,
            visibility: settings.dock.visibility,
            icon_size: settings.dock.icon_size.clamp(32, 72),
            magnification: settings.dock.magnification,
            animations_enabled: settings.appearance.animations,
            language: settings.locale.language.clone(),
            favor_root: favor_root.to_path_buf(),
            icon_overrides: settings.icons.clone(),
            pinned: effective_pinned(settings),
            catalog_stamp: apps_stamp(&data_dirs),
            catalog_read: None,
            catalog_looked: None,
            catalog_again: false,
            catalog_moved: false,
            data_dirs,
            catalog,
            icon_cache: HashMap::new(),
            base_items: Vec::new(),
            items: Vec::new(),
            display: Vec::new(),
            model: Rc::new(VecModel::default()),
            launching: HashMap::new(),
            badges: HashMap::new(),
            note_counts: Vec::new(),
            style: DockStyle::Floating,
            status_span: 0.0,
            tray_shown: Vec::new(),
            aside: false,
            accept_pulses: HashMap::new(),
            attention: HashMap::new(),
            drop_slot: None,
            drop_app_id: None,
            active_placeholder_id: None,
            drop_seq: 0,
            last_pointer: LogicalPosition::new(0.0, 0.0),
            pointer_inside: false,
            scroll: DockScroll::default(),
            view: 0.0,
            shift: 0.0,
            panel_status: 0.0,
            focused_id: None,
            carried: std::cell::Cell::new((0.0, 0.0)),
            grew: false,
            last_now: Duration::ZERO,
            sw_buf: Vec::new(),
            sw_rgba: Vec::new(),
        };
        layer.component.set_apps(ModelRc::from(layer.model.clone()));
        layer.apply_settings_inner(settings, false);
        layer.sync_windows(&[], Duration::ZERO);
        Ok(layer)
    }

    pub fn window_rect(&self) -> RectF {
        self.window_rect
    }

    pub fn hit_rect(&self) -> RectF {
        self.hit_rect
    }

    pub fn resting_rect(&self) -> RectF {
        if self.panel() {
            let (w, h) = (self.output_size.0 as f32, self.output_size.1 as f32);
            let ph = panel_height(self.icon_size);
            return RectF::new(0.0, (h - ph).max(0.0), w, ph);
        }
        let mut r = dock_resting_rect(
            self.output_size.0 as f32,
            self.output_size.1 as f32,
            self.position,
            self.icon_size,
            self.items.len().max(1),
        );
        if self.overfull() {
            r = glass_rect_with_span(r, self.position, self.view - DOCK_GAP + 2.0 * DOCK_PAD);
        }
        let (dx, dy) = self.status_shift();
        RectF::new(r.x - dx, r.y - dy, r.w + 2.0 * dx, r.h + 2.0 * dy)
    }

    /// Hides (0) or shows (1) the icons and the status area while copies of them fly in.
    pub fn set_reveal(&mut self, icons: f32, status: f32) {
        let (icons, status) = (icons.clamp(0.0, 1.0), status.clamp(0.0, 1.0));
        if (self.component.get_reveal() - icons).abs() > 0.001 || (self.component.get_status_reveal() - status).abs() > 0.001 {
            self.component.set_reveal(icons);
            self.component.set_status_reveal(status);
            self.adapter.request_redraw_now();
        }
    }

    /// Draws the dock without its glass (for a capture of the icons alone).
    pub fn set_items_only(&mut self, on: bool) {
        if self.component.get_items_only() != on {
            self.component.set_items_only(on);
            self.adapter.request_redraw_now();
        }
    }

    /// Output-local rectangles of the status area's groups (tray and badges, indicators, clock,
    /// power), empty when the dock has none.
    pub fn status_boxes(&self) -> Vec<RectF> {
        use slint::Model;
        if !self.status_area() {
            return Vec::new();
        }
        let w = self.window_rect();
        self.component.get_status_boxes().iter().map(|b| RectF::new(w.x + b.x, w.y + b.y, b.w, b.h)).collect()
    }

    /// Output-local icon rectangles by app id (as laid out now, without magnification).
    pub fn icon_rects(&self) -> Vec<(String, RectF)> {
        let n = self.items.len();
        self.items
            .iter()
            .enumerate()
            .filter(|(i, _)| self.is_seen(*i))
            .map(|(i, it)| (it.id.clone(), self.icon_rect(n, i)))
            .collect()
    }

    /// The glass pill as drawn now: the resting rectangle stretched along the dock to the
    /// length the icons take, magnified ones included.
    pub fn glass_rect(&self) -> RectF {
        glass_rect_with_span(self.resting_rect(), self.position, self.component.get_glass_span())
    }

    pub fn position(&self) -> DockPosition {
        self.position
    }

    /// The chosen size of the icons, as it is shown now.
    pub fn icon_size(&self) -> u32 {
        self.icon_size
    }

    pub fn visibility(&self) -> DockVisibility {
        self.visibility
    }

    pub fn exclusive_thickness(&self) -> i32 {
        if self.panel() {
            return panel_exclusive_thickness(self.icon_size, self.visibility);
        }
        dock_exclusive_thickness(self.icon_size, self.visibility)
    }

    pub fn physical_size(&self) -> (u32, u32) {
        self.adapter.physical_size()
    }

    pub fn items(&self) -> &[DockItemState] {
        &self.items
    }

    pub fn catalog(&self) -> &[App] {
        &self.catalog
    }

    pub fn item_by_id(&self, id: &str) -> Option<&DockItemState> {
        self.items.iter().find(|it| it.id == id)
    }

    /// Suppresses the small hover text tooltip for `app_id` while its window preview popover is open.
    pub fn set_preview_app_id(&mut self, app_id: Option<&str>) {
        let next = SharedString::from(app_id.unwrap_or(""));
        if self.component.get_preview_app_id() != next {
            self.component.set_preview_app_id(next);
            self.adapter.request_redraw_now();
        }
    }

    pub fn pointer_inside(&self) -> bool {
        self.pointer_inside
    }

    /// Returns the app id of the dock icon currently hovered by the pointer, if any.
    pub fn hovered_app_id(&self) -> Option<String> {
        if !self.pointer_inside {
            return None;
        }
        let id = self.component.get_hovered_app_id();
        (!id.is_empty()).then(|| id.to_string())
    }

    pub fn is_bouncing(&self) -> bool {
        self.animations_enabled
            && (!self.launching.is_empty()
                || !self.accept_pulses.is_empty()
                || !self.attention.is_empty()
                || self.display.iter().any(|d| d.entering.is_some() || d.leaving.is_some()))
    }

    /// Number of icons the dock is wide right now (slots opening/closing count partly).
    fn shown_span(&self, now: Duration) -> f32 {
        if self.display.is_empty() {
            return self.items.len() as f32;
        }
        self.display.iter().map(|d| 1.0 - d.look(now).shrink).sum()
    }

    fn item_index_for_window(&self, window_id: Option<u64>, app_id: &str) -> Option<usize> {
        if let Some(wid) = window_id {
            if let Some(idx) = self.items.iter().position(|it| it.window_ids.contains(&wid)) {
                return Some(idx);
            }
        }
        if !app_id.is_empty() {
            if let Some(idx) = self
                .items
                .iter()
                .position(|it| item_matches_window_app_id(it, &self.catalog, app_id))
            {
                return Some(idx);
            }
            if let Some(app) = apps::for_window(&self.catalog, app_id) {
                if let Some(idx) = self
                    .items
                    .iter()
                    .position(|it| it.id.eq_ignore_ascii_case(&app.id))
                {
                    return Some(idx);
                }
            }
        }
        None
    }

    /// The program of a window as the dock knows it, and whether it always lies in the dock.
    pub fn program_of_window(&self, window_id: u64, app_id: &str) -> Option<(&str, bool)> {
        let item = self.items.get(self.item_index_for_window(Some(window_id), app_id)?)?;
        Some((item.id.as_str(), item.pinned))
    }

    /// Output-local logical rectangle of the dock icon associated with `window_id` / `app_id`.
    pub fn icon_rect_for_window(&self, window_id: u64, app_id: &str) -> Option<RectF> {
        let idx = self.item_index_for_window(Some(window_id), app_id)?;
        Some(self.icon_rect_in_view(idx))
    }

    /// Output-local logical rectangle of the dock icon for `app_id`.
    pub fn icon_rect_for_app(&self, app_id: &str) -> Option<RectF> {
        let idx = self.item_index_for_window(None, app_id)?;
        Some(self.icon_rect_in_view(idx))
    }

    /// Returns the dock item whose icon rectangle contains output-local point `(x, y)`.
    pub fn item_at_output_pos(&self, x: f32, y: f32) -> Option<&DockItemState> {
        let count = self.items.len();
        for (idx, item) in self.items.iter().enumerate() {
            if !self.is_seen(idx) {
                continue;
            }
            let r = self.icon_rect(count, idx);
            // Generous 8 px padding around each dock icon for comfortable drag-drop targeting.
            let padded = RectF::new(r.x - 8.0, r.y - 8.0, r.w + 16.0, r.h + 16.0);
            if padded.contains(x, y) {
                return Some(item);
            }
        }
        None
    }

    /// Triggers a short damped spring bounce on the dock icon matching `window_id` / `app_id`.
    pub fn trigger_accept_pulse(&mut self, window_id: Option<u64>, app_id: &str, now: Duration) {
        if !self.animations_enabled {
            return;
        }
        let Some(idx) = self.item_index_for_window(window_id, app_id) else {
            return;
        };
        let item_id = self.items[idx].id.clone();
        if item_id == LAUNCHER_APP_ID {
            return;
        }
        self.accept_pulses.insert(item_id, now);
        self.push_items_to_slint(now);
        self.adapter.request_redraw_now();
    }

    /// Recomputes window geometry when the host output dimensions or scale change.
    pub fn resize_output(&mut self, output_w: u32, output_h: u32, scale: f32) -> bool {
        let output_w = output_w.max(1);
        let output_h = output_h.max(1);
        let scale = sanitize_scale(scale);
        let output_changed =
            self.output_size != (output_w, output_h) || (self.scale - scale).abs() > 1e-4;
        self.output_size = (output_w, output_h);
        self.scale = scale;
        let geom_changed = self.recompute_geometry();
        output_changed || geom_changed
    }

    /// The top bar is off: the dock shows its status area (tray, quick settings, clock, power).
    /// Makes it the dock of a monitor that is not the main one.
    pub fn set_aside(&mut self, settings: &Settings) {
        self.aside = true;
        self.component.set_aside(true);
        self.place_parts(&settings.dock.parts);
    }

    /// Order of the status area and what it shows.
    fn place_parts(&mut self, saved: &[String]) {
        let st = self.component.global::<crate::ui::ShellState>();
        for (at, (part, shown)) in favor_config::dock_parts::parts(saved).into_iter().enumerate() {
            let here = shown && (!self.aside || matches!(part, "player" | "clock"));
            let at = if here { at as i32 } else { -1 };
            match part {
                "player" => st.set_at_player(at),
                "tray" => st.set_at_tray(at),
                "layout" => st.set_at_layout(at),
                "indicators" => st.set_at_indicators(at),
                "clock" => st.set_at_clock(at),
                "power" => st.set_at_power(at),
                _ => {}
            }
        }
    }

    /// The program that plays now; none closes the player.
    pub fn set_player(&mut self, player: Option<&crate::tray::Player>) {
        crate::tray::show_player(&self.component.global::<crate::ui::ShellState>(), player);
        self.adapter.request_redraw_now();
    }

    pub fn set_status_area(&mut self, on: bool) {
        if self.component.get_status() != on {
            self.component.set_status(on);
            self.status_span = -1.0;
            self.recompute_geometry();
            self.adapter.request_redraw_now();
        }
    }

    pub fn status_area(&self) -> bool {
        self.component.get_status()
    }

    /// Takes the top bar's state (clock, tray, network, sound, battery, layout, recording,
    /// remote help, open panels) for the status area; the geometry follows its length.
    pub fn sync_status(&mut self, bar: &crate::topbar::TopBarLayer, tray: Vec<crate::ui::TrayIcon>) {
        if !self.status_area() {
            return;
        }
        let changed = bar.copy_status_to(&self.component.global::<crate::ui::ShellState>());
        let (cal, ctl, pwr) = bar.popover_states();
        let mut c = changed;
        if self.component.get_calendar_open() != cal {
            self.component.set_calendar_open(cal);
            c = true;
        }
        if self.component.get_control_open() != ctl {
            self.component.set_control_open(ctl);
            c = true;
        }
        if self.component.get_power_open() != pwr {
            self.component.set_power_open(pwr);
            c = true;
        }
        // Pictures and tooltips too: a program changes its icon in place (unread, microphone).
        if tray != self.tray_shown {
            self.tray_shown = tray.clone();
            self.component.set_tray(slint::ModelRc::new(slint::VecModel::from(tray)));
            c = true;
        }
        if c {
            self.adapter.request_redraw_now();
        }
        let span = self.component.get_status_span();
        if (span - self.status_span).abs() > 0.5 {
            self.status_span = span;
            self.recompute_geometry();
        }
        let end = self.component.get_panel_status();
        if (end - self.panel_status).abs() > 0.5 {
            self.panel_status = end;
            self.recompute_geometry();
        }
    }

    /// The top of the dock as drawn (popovers of the status area open above it).
    pub fn top_edge(&self) -> f32 {
        let g = self.glass_rect();
        match self.position {
            DockPosition::Bottom => g.y,
            _ => self.output_size.1 as f32,
        }
    }

    /// The dock as a panel along the bottom edge (Settings → Dock → Style).
    pub fn panel(&self) -> bool {
        self.style == DockStyle::Panel && self.position == DockPosition::Bottom
    }

    /// Output-local rectangle of icon `idx` of `count`, in either style.
    fn icon_rect(&self, count: usize, idx: usize) -> RectF {
        let (w, h) = (self.output_size.0 as f32, self.output_size.1 as f32);
        let r = if self.panel() {
            panel_icon_rect(w, h, self.icon_size, count, idx)
        } else {
            dock_icon_rect(w, h, self.position, self.icon_size, count, idx)
        };
        let (icon, gap) = self.slot();
        let vertical = self.vertical();
        let mut start = if !self.panel() && self.status_area() && self.status_span > 0.0 {
            // With the status area the row is laid out by the dock itself: take its start (the
            // estimate from the status length is off by its spacing).
            let win = if vertical { self.window_rect.y } else { self.window_rect.x };
            win + self.component.get_rest_start()
        } else {
            let len = if self.overfull() { self.view } else { count.max(1) as f32 * (icon + gap) };
            (if vertical { h } else { w } - len) * 0.5 + self.shift - self.scroll.at()
        };
        if idx == 0 && self.lead() > 0.0 {
            start += self.scroll.at();
        }
        let along = start + gap * 0.5 + idx.min(count.max(1) - 1) as f32 * (icon + gap);
        if vertical { RectF::new(r.x, along, r.w, r.h) } else { RectF::new(along, r.y, r.w, r.h) }
    }

    /// The icon's place, or the end of the dock behind which it is.
    fn icon_rect_in_view(&self, idx: usize) -> RectF {
        let mut r = self.icon_rect(self.items.len(), idx);
        if self.overfull() && !(idx == 0 && self.lead() > 0.0) {
            let (icon, gap) = self.slot();
            let step = icon + gap;
            let at = idx as f32 * step - self.scroll.at();
            let by = at.clamp(self.lead(), (self.view - step).max(self.lead())) - at;
            if self.vertical() { r.y += by } else { r.x += by }
        }
        r
    }

    /// At least half of the icon is seen.
    fn is_seen(&self, idx: usize) -> bool {
        if !self.overfull() || (idx == 0 && self.lead() > 0.0) {
            return true;
        }
        let (icon, gap) = self.slot();
        let mid = (idx as f32 + 0.5) * (icon + gap) - self.scroll.at();
        mid > self.lead() && mid < self.view
    }

    fn vertical(&self) -> bool {
        self.position != DockPosition::Bottom
    }

    /// Icon size and the space between icons.
    fn slot(&self) -> (f32, f32) {
        if self.panel() {
            (panel_icon(self.icon_size), PANEL_GAP)
        } else {
            (self.icon_size.clamp(32, 72) as f32, DOCK_GAP)
        }
    }

    /// The dock has more icons than the screen has room for and scrolls.
    pub fn overfull(&self) -> bool {
        self.view > 0.0
    }

    /// The button of all programs stays at the start while the others scroll: its slot.
    fn lead(&self) -> f32 {
        if !self.overfull() || self.display.first().is_none_or(|d| d.item.id != LAUNCHER_APP_ID) {
            return 0.0;
        }
        let (icon, gap) = self.slot();
        icon + gap
    }

    /// The room for icons along the dock, half a gap on both ends included.
    fn room(&self) -> f32 {
        let (w, h) = (self.output_size.0 as f32, self.output_size.1 as f32);
        let (icon, gap) = self.slot();
        let room = if self.panel() {
            w - self.panel_status - 2.0 * DOCK_PAD
        } else {
            // A dock at the side is in the middle of the screen: below the top bar, and as far
            // from the lower edge.
            let long = match self.vertical() {
                false => w,
                true if self.status_area() => h,
                true => h - 2.0 * crate::topbar::TOP_BAR_HEIGHT as f32 * crate::elements(),
            };
            long - self.status_span.max(0.0) - 2.0 * DOCK_PAD - 8.0 + gap
        };
        room.max(3.0 * (icon + gap))
    }

    /// Decides whether all icons fit, and tells the picture.
    fn recompute_scroll(&mut self) {
        let (icon, gap) = self.slot();
        let step = icon + gap;
        let content = self.shown_span(self.last_now) * step;
        let room = self.room();
        // Whole icons only: no cut ones at the ends while it rests.
        let view = if content > room + 0.5 { (room / step).floor() * step } else { 0.0 };
        self.scroll.set_step(step);
        let stays_at_end = view != self.view && self.scroll.is_at_end();
        self.view = view;
        self.shift = 0.0;
        if self.panel() {
            let w = self.output_size.0 as f32;
            let len = if self.overfull() { self.view } else { content };
            let middle = (w - len) * 0.5;
            let last = (w - self.panel_status - DOCK_PAD - len).max(DOCK_PAD);
            self.shift = middle.min(last) - middle;
        }
        self.scroll.set_max(if self.overfull() { content - self.view } else { 0.0 });
        if stays_at_end {
            self.scroll.jump_to_end();
        }
        self.component.set_view(self.view);
        self.component.set_content(content);
        self.component.set_shift(self.shift);
        self.component.set_scroll_max(self.scroll.max());
        self.component.set_lead(self.lead());
        self.component.set_scroll(self.scroll.at());
    }

    /// Brings icon `idx` into view, with its neighbour if there is room.
    fn show_icon(&mut self, idx: usize) {
        if !self.overfull() {
            return;
        }
        let (icon, gap) = self.slot();
        let (step, lead) = (icon + gap, self.lead());
        let a = idx as f32 * step;
        if idx == 0 && lead > 0.0 {
            return;
        }
        let more = if self.view > 5.0 * step { step } else { 0.0 };
        self.scroll.show(a - lead - more, a + step + more, self.view);
    }

    /// The wheel over the dock: turns of it, or pixels of a touchpad. False when all icons fit.
    pub fn on_wheel(&mut self, turns: f32, pixels: f32) -> bool {
        if !self.overfull() {
            return false;
        }
        let (icon, gap) = self.slot();
        self.scroll.go_by(turns * 2.0 * (icon + gap) + pixels);
        self.adapter.request_redraw_now();
        true
    }

    /// How far the icons are scrolled, in logical pixels.
    pub fn scrolled_by(&self) -> f32 {
        self.scroll.at()
    }

    /// The icons are on their way somewhere (or follow a finger).
    pub fn is_scrolling(&self) -> bool {
        self.scroll.moves() || self.scroll.is_panned()
    }

    /// The icons fly by: a finger that comes down stops them.
    pub fn is_gliding(&self) -> bool {
        self.scroll.is_fast()
    }

    /// A finger takes the icons at output-local `(x, y)` and pulls them along the dock.
    pub fn pan_begin(&mut self, x: f32, y: f32, time: u32) {
        // The press that was taken back leaves no icon lit.
        self.pointer_inside = true;
        self.on_pointer_leave();
        self.scroll.pan_begin(if self.vertical() { y } else { x }, time);
    }

    pub fn pan_to(&mut self, x: f32, y: f32, time: u32) {
        self.scroll.pan_to(if self.vertical() { y } else { x }, time);
        self.scrolled();
    }

    pub fn pan_end(&mut self, time: u32, glide: bool) {
        self.scroll.pan_end(time, glide);
        self.adapter.request_redraw_now();
    }

    /// The picture follows the scrolling; another icon may be under the pointer now.
    fn scrolled(&mut self) {
        self.component.set_scroll(self.scroll.at());
        if self.pointer_inside {
            self.on_pointer_motion(self.last_pointer.x, self.last_pointer.y);
        }
        self.adapter.request_redraw_now();
    }

    /// An icon is carried to `along` (a place in the seen stretch): near an end the dock goes on.
    fn pull_at(&mut self, along: Option<f32>) {
        let (icon, gap) = self.slot();
        let near = icon + gap;
        let pull = match along {
            Some(p) if self.overfull() => {
                let (a, b) = (self.lead() + near * 0.6 - p, p - self.view + near * 0.6);
                if a > 0.0 { -a / near } else if b > 0.0 { b / near } else { 0.0 }
            }
            _ => 0.0,
        };
        self.scroll.set_pull(pull);
    }

    /// An icon is carried over the dock (output-local): it scrolls to places out of sight.
    fn carry_at(&mut self, at: Option<(f32, f32)>) {
        let along = at.map(|(x, y)| {
            let (icon, gap) = self.slot();
            let first = self.icon_rect(self.items.len(), 1);
            let start = if self.vertical() { first.y } else { first.x } - gap * 0.5 - (icon + gap) + self.scroll.at();
            let p = if self.vertical() { y } else { x };
            p - start
        });
        self.pull_at(along);
        if self.scroll.moves() {
            self.adapter.request_redraw_now();
        }
    }

    /// The status area of a floating dock as a number of icon slots (geometry helpers count
    /// icons).
    fn status_slots(&self) -> f32 {
        if self.panel() || !self.status_area() || self.status_span <= 0.0 {
            return 0.0;
        }
        self.status_span / (self.icon_size.clamp(32, 72) as f32 + DOCK_GAP)
    }

    /// The icons move back by half the status area (the whole row stays centred).
    fn status_shift(&self) -> (f32, f32) {
        if self.panel() || !self.status_area() || self.status_span <= 0.0 {
            return (0.0, 0.0);
        }
        match self.position {
            DockPosition::Bottom => (self.status_span * 0.5, 0.0),
            _ => (0.0, self.status_span * 0.5),
        }
    }

    fn recompute_geometry(&mut self) -> bool {
        self.recompute_scroll();
        // The window holds every shown slot (it changes size only when one starts or ends);
        // the hit area follows the slots as they open and close.
        let extra = self.status_slots();
        let (win_rect, _) = dock_window_geometry_span(
            self.output_size.0 as f32,
            self.output_size.1 as f32,
            self.position,
            self.icon_size,
            self.display.len().max(self.items.len()).max(1) as f32 + extra,
        );
        let (_, hit_rect) = dock_window_geometry_span(
            self.output_size.0 as f32,
            self.output_size.1 as f32,
            self.position,
            self.icon_size,
            self.shown_span(self.last_now) + extra,
        );
        let (mut win_rect, mut hit_rect) = (win_rect, hit_rect);
        let out_w = self.output_size.0 as f32;
        let panel = self.panel();
        if panel {
            let out_h = self.output_size.1 as f32;
            let ph = panel_height(self.icon_size);
            let wh = (ph + DOCK_TOOLTIP_HEADROOM).min(out_h).ceil();
            win_rect = RectF::new(0.0, (out_h - wh).max(0.0), out_w, wh);
            hit_rect = RectF::new(0.0, (out_h - ph).max(0.0), out_w, ph);
        }
        self.component.set_panel(panel);
        self.component.set_full_span(if panel { out_w } else { 0.0 });
        self.component.set_icon_size(if panel { panel_icon(self.icon_size) } else { self.icon_size as f32 });
        self.window_rect = win_rect;
        self.hit_rect = hit_rect;
        let lw = win_rect.w.ceil().max(1.0) as u32;
        let lh = win_rect.h.ceil().max(1.0) as u32;
        self.adapter
            .set_logical_size_and_scale(lw, lh, self.scale)
    }

    /// Applies dark mode, accent colour, and animation settings through the shared helper.
    pub fn apply_theme(&mut self, theme: crate::ShellTheme) -> bool {
        let changed = crate::apply_theme_to_global(&self.component.global::<Theme>(), theme);
        self.animations_enabled = theme.animations;
        if !self.animations_enabled {
            self.launching.clear();
            self.accept_pulses.clear();
            self.attention.clear();
            self.settle_display_immediately();
        }
        if changed {
            self.adapter.request_redraw_now();
        }
        changed
    }

    fn settle_display_immediately(&mut self) {
        let had_anim = self
            .display
            .iter()
            .any(|d| d.entering.is_some() || d.leaving.is_some());
        if had_anim {
            self.display.retain(|d| d.leaving.is_none());
            for d in &mut self.display {
                d.entering = None;
            }
            self.recompute_geometry();
            self.push_items_to_slint(self.last_now);
        }
    }

    /// Current `Theme.accent` colour applied to this layer as `[r, g, b]`.
    pub fn theme_accent_rgb(&self) -> [u8; 3] {
        crate::theme_accent_rgb(&self.component.global::<Theme>())
    }

    /// Applies theme, language, position, visibility, icon size, magnification, and pinned apps.
    pub fn apply_settings(&mut self, settings: &Settings) {
        self.apply_settings_inner(settings, true);
    }

    fn apply_settings_inner(&mut self, settings: &Settings, recompute_geo: bool) {
        favor_ui::apply_language(&settings.locale.language);
        let _ = crate::apply_theme_to_global(
            &self.component.global::<Theme>(),
            crate::ShellTheme::from_settings(settings),
        );
        self.animations_enabled = settings.appearance.animations;
        if !self.animations_enabled {
            self.launching.clear();
            self.accept_pulses.clear();
            self.attention.clear();
            self.settle_display_immediately();
        }

        if self.language != settings.locale.language {
            self.language = settings.locale.language.clone();
            self.catalog = apps::scan(&self.data_dirs, &self.language);
        }

        let icons_changed = self.icon_overrides != settings.icons;
        if icons_changed {
            self.icon_overrides = settings.icons.clone();
            self.icon_cache.clear();
            clear_real_icons_cache();
        }

        let position_changed = self.position != settings.dock.position;
        self.position = settings.dock.position;
        self.visibility = settings.dock.visibility;
        self.icon_size = settings.dock.icon_size.clamp(32, 72);
        self.magnification = settings.dock.magnification;
        self.style = settings.dock.style;
        self.pinned = effective_pinned(settings);
        self.place_parts(&settings.dock.parts);

        if position_changed {
            self.on_pointer_leave();
        }

        let pos_int = match self.position {
            DockPosition::Bottom => 0,
            DockPosition::Left => 1,
            DockPosition::Right => 2,
        };
        self.component.set_position(pos_int);
        self.component.set_icon_size(if self.panel() { panel_icon(self.icon_size) } else { self.icon_size as f32 });
        self.component.set_magnify(self.magnification);
        if recompute_geo {
            self.recompute_geometry();
            if icons_changed {
                self.push_items_to_slint(self.last_now);
            }
        }
        self.adapter.request_redraw_now();
    }

    /// Re-scans desktop entries (e.g. after Flatpak install).
    pub fn refresh_catalog(&mut self) {
        self.read_catalog();
        self.icon_cache.clear();
    }

    /// True when there are other programs than before.
    fn read_catalog(&mut self) -> bool {
        self.catalog_stamp = apps_stamp(&self.data_dirs);
        self.catalog_again = changed_just_now(&self.catalog_stamp, std::time::SystemTime::now());
        self.catalog_read = Some(std::time::Instant::now());
        let catalog = apps::scan(&self.data_dirs, &self.language);
        self.catalog_moved = catalog != self.catalog;
        self.catalog = catalog;
        self.catalog_moved
    }

    /// A window brought a picture along: programs without an icon of their own show it.
    pub fn window_picture_came(&mut self) {
        self.icon_cache.clear();
        self.push_items_to_slint(self.last_now);
        self.adapter.request_redraw_now();
    }

    /// Whether a program was installed or removed since the last scan (a few `stat` calls).
    pub fn catalog_changed(&self) -> bool {
        let since = self.catalog_read.map(|t| t.elapsed());
        if self.catalog_again && since.is_none_or(|d| d > SETTLES_IN) {
            return true;
        }
        since.is_none_or(|d| d >= READ_APART) && apps_stamp(&self.data_dirs) != self.catalog_stamp
    }

    /// Re-scans when a program was installed or removed since the last scan (a few stat
    /// calls; checked with every frame while windows move, so not each time).
    fn refresh_catalog_if_changed(&mut self) {
        if self.catalog_looked.is_some_and(|t| t.elapsed() < LOOK_APART) {
            return;
        }
        self.catalog_looked = Some(std::time::Instant::now());
        if !self.catalog_changed() {
            return;
        }
        // The icons are read again with new programs, and once more after them: a picture may
        // come later than its entry. A list that is the same (something else was written in the
        // folder) keeps them.
        let icons_may_come = self.catalog_moved;
        if self.read_catalog() || icons_may_come {
            self.icon_cache.clear();
        }
    }

    /// An icon is jumping for attention: a hidden dock shows itself meanwhile.
    pub fn is_calling_attention(&self) -> bool {
        !self.attention.is_empty()
    }

    /// Starts the up-to-5-second launch bounce animation for `app_id`.
    pub fn start_launch_bounce(&mut self, app_id: &str, now: Duration) {
        if !self.animations_enabled || app_id == LAUNCHER_APP_ID {
            return;
        }
        let baseline_windows = self
            .item_by_id(app_id)
            .map(|it| it.window_ids.len())
            .unwrap_or(0);
        self.launching.insert(
            app_id.to_string(),
            LaunchingEntry {
                started: now,
                baseline_windows,
            },
        );
        self.push_items_to_slint(now);
        self.adapter.request_redraw_now();
    }

    /// Updates dock entries from current compositor windows and clears finished launch bounces.
    /// Returns `true` if the visible dock model changed.
    /// Unread counters announced by programs (desktop id → count).
    pub fn badges(&self) -> &HashMap<String, u32> {
        &self.badges
    }

    pub fn set_badges(&mut self, badges: HashMap<String, u32>) {
        let badges: HashMap<String, u32> = badges.into_iter().map(|(k, v)| (k.to_ascii_lowercase(), v)).collect();
        if badges != self.badges {
            self.badges = badges;
            self.push_items_to_slint(self.last_now);
        }
    }

    /// Unread notifications by program: the counter of those that show none of their own.
    pub fn set_note_counts(&mut self, counts: Vec<(String, String, u32)>) {
        if counts != self.note_counts {
            self.note_counts = counts;
            self.push_items_to_slint(self.last_now);
        }
    }

    /// The counter of a dock icon: its desktop id, pinned name or window app id.
    fn badge_of(&self, item: &DockItemState) -> u32 {
        let key = |s: &str| s.trim_end_matches(".desktop").to_ascii_lowercase();
        [item.id.as_str(), item.pin_key.as_str()]
            .into_iter()
            .filter(|s| !s.is_empty())
            .find_map(|s| self.badges.get(&key(s)).copied())
            .unwrap_or_else(|| {
                let name = self.catalog.iter().find(|a| a.id.eq_ignore_ascii_case(&item.id)).map_or("", |a| a.name.as_str());
                self.note_counts
                    .iter()
                    .filter(|(desktop, app, _)| crate::notify::note_is_from(desktop, app, &item.id, name, &item.pin_key))
                    .map(|(.., n)| n)
                    .sum()
            })
    }

    pub fn sync_windows(&mut self, windows: &[WindowSummary], now: Duration) -> bool {
        self.refresh_catalog_if_changed();
        let tr_apps = self.component.get_tr_applications().to_string();
        let tr_files = self.component.get_tr_files().to_string();
        let tr_store = self.component.get_tr_store().to_string();
        let tr_term = self.component.get_tr_terminal().to_string();
        let tr_mon = self.component.get_tr_monitor().to_string();
        let tr_fw = self.component.get_tr_firewall().to_string();
        let tr_set = self.component.get_tr_settings().to_string();

        let next_base = resolve_dock_items(&self.pinned, &self.catalog, windows, |id| {
            match id.to_ascii_lowercase().as_str() {
                LAUNCHER_APP_ID => tr_apps.clone(),
                "favor-files" => tr_files.clone(),
                "favor-store" => tr_store.clone(),
                "favor-terminal" => tr_term.clone(),
                "favor-monitor" => tr_mon.clone(),
                "favor-firewall" => tr_fw.clone(),
                "favor-settings" => tr_set.clone(),
                _ => id.to_string(),
            }
        });

        // Stop bounce as soon as a new window appears for a launching app.
        let mut bounce_changed = false;
        self.launching.retain(|id, entry| {
            let current_count = next_base
                .iter()
                .find(|it| it.id == *id)
                .map(|it| it.window_ids.len())
                .unwrap_or(0);
            if current_count > entry.baseline_windows
                || now.saturating_sub(entry.started) >= LAUNCH_BOUNCE_MAX
            {
                bounce_changed = true;
                false
            } else {
                true
            }
        });

        for item in &next_base {
            let before = self.base_items.iter().find(|it| it.id == item.id).is_some_and(|it| it.urgent);
            if !item.urgent {
                bounce_changed |= self.attention.remove(&item.id).is_some();
            } else if !before && self.animations_enabled {
                self.attention.insert(item.id.clone(), now);
            }
        }

        let focused = next_base.iter().find(|it| it.focused).map(|it| it.id.clone());
        let came = next_base.iter().rev().find(|it| !self.base_items.iter().any(|b| b.id == it.id)).map(|it| it.id.clone());
        let first_time = self.base_items.is_empty();
        let show = came.filter(|_| !first_time).or_else(|| focused.clone().filter(|_| focused != self.focused_id));
        self.focused_id = focused;

        let base_changed = next_base != self.base_items;
        if base_changed || bounce_changed {
            self.base_items = next_base;
            // Drop any preview-moving id that vanished from the dock.
            if let Some(ref moving) = self.drop_app_id {
                if !self.base_items.iter().any(|it| &it.id == moving) {
                    self.drop_app_id = None;
                }
            }
            let animate = self.animations_enabled && !self.display.is_empty();
            let prev_moving = self.drop_app_id.clone();
            self.apply_drop_transition(now, prev_moving.as_deref(), animate);
            self.recompute_geometry();
            if let Some(idx) = show.and_then(|id| self.items.iter().position(|it| it.id == id)) {
                self.show_icon(idx);
            }
            self.push_items_to_slint(now);
            self.adapter.request_redraw_now();
            true
        } else {
            false
        }
    }

    /// Returns `true` when an active drag-and-drop insertion slot is open on the dock.
    pub fn has_drop_slot(&self) -> bool {
        self.drop_slot.is_some()
    }

    /// Current active drop slot index (counted among stationary items), if any.
    pub fn active_drop_slot(&self) -> Option<usize> {
        self.drop_slot
    }

    /// Current animated display slots (including entering/leaving placeholders and spacers).
    pub fn display_slots(&self) -> &[DisplaySlot] {
        &self.display
    }

    fn canonical_app_id(&self, app_id: &str) -> String {
        self.catalog
            .iter()
            .find(|a| a.id.eq_ignore_ascii_case(app_id))
            .or_else(|| apps::for_window(&self.catalog, app_id))
            .or_else(|| terminal_of_old_pin(&self.catalog, app_id))
            .map(|a| a.id.clone())
            .unwrap_or_else(|| app_id.to_string())
    }

    /// Resolves `app_id` to an existing non-launcher item already present on the dock.
    fn resolve_existing_drop_app_id(&self, app_id: Option<&str>) -> Option<String> {
        let raw = app_id?.trim();
        if raw.is_empty() || raw.eq_ignore_ascii_case(LAUNCHER_APP_ID) {
            return None;
        }
        let canonical = self.canonical_app_id(raw);
        self.base_items
            .iter()
            .find(|it| {
                it.id != LAUNCHER_APP_ID
                    && (it.id.eq_ignore_ascii_case(raw)
                        || it.pin_key.eq_ignore_ascii_case(raw)
                        || it.id.eq_ignore_ascii_case(&canonical)
                        || item_matches_window_app_id(it, &self.catalog, raw))
            })
            .map(|it| it.id.clone())
    }

    /// Number of stationary pinned slots (excluding `moving_id`), clamping drop targets into the
    /// pinned region where `pin_at` inserts.
    fn pinned_slot_bound(&self, moving_id: Option<&str>) -> usize {
        self.base_items
            .iter()
            .filter(|it| Some(it.id.as_str()) != moving_id)
            .filter(|it| it.pinned)
            .count()
    }

    fn clamp_drop_slot(&self, slot: usize, moving_id: Option<&str>) -> usize {
        let stationary_count = self
            .base_items
            .iter()
            .filter(|it| Some(it.id.as_str()) != moving_id)
            .count();
        let max_slot = self.pinned_slot_bound(moving_id).min(stationary_count);
        let launcher_first = self
            .base_items
            .first()
            .is_some_and(|it| it.id == LAUNCHER_APP_ID);
        let min_slot = if launcher_first && max_slot >= 1 { 1 } else { 0 };
        slot.clamp(min_slot, max_slot)
    }

    /// Slot (`0..=stationary`) for a drag at output-local logical `(x, y)` when it is over or near
    /// the dock; `None` elsewhere. Slots are counted without any drop placeholder.
    pub fn drop_slot_at(&self, x: f32, y: f32) -> Option<usize> {
        self.drop_slot_at_for_app(x, y, None)
    }

    /// Like [`Self::drop_slot_at`], accounting for `app_id` if it is already on the dock (so its
    /// own moving slot is excluded from stationary neighbours and never oscillates).
    pub fn drop_slot_at_for_app(&self, x: f32, y: f32, app_id: Option<&str>) -> Option<usize> {
        self.carried.set((x, y));
        let moving_id = self.resolve_existing_drop_app_id(app_id);
        let other_indices: Vec<usize> = self
            .items
            .iter()
            .enumerate()
            .filter(|(_, it)| {
                !is_ephemeral_slot_id(&it.id) && Some(it.id.as_str()) != moving_id.as_deref()
            })
            .map(|(i, _)| i)
            .collect();
        let launcher_first = other_indices
            .first()
            .is_some_and(|&i| self.items[i].id == LAUNCHER_APP_ID);
        let raw = if self.panel() || self.overfull() {
            let n = self.items.len().max(other_indices.len()).max(1);
            let r = self.resting_rect();
            let m = DOCK_DROP_ZONE_MARGIN_PX;
            if x < r.x - m || x > r.x + r.w + m || y < r.y - m || y > r.y + r.h + m {
                return None;
            }
            let mut slot = 0usize;
            for (k, &idx) in other_indices.iter().enumerate() {
                let c = self.icon_rect(n, idx);
                if if self.vertical() { y > c.y + c.h * 0.5 } else { x > c.x + c.w * 0.5 } {
                    slot = k + 1;
                }
            }
            if launcher_first && !other_indices.is_empty() {
                slot = slot.max(1);
            }
            slot
        } else {
            let (dx, dy) = self.status_shift();
            dock_drop_slot_at(
                x + dx,
                y + dy,
                self.output_size.0 as f32,
                self.output_size.1 as f32,
                self.position,
                self.icon_size,
                self.items.len(),
                &other_indices,
                launcher_first,
            )?
        };
        Some(self.clamp_drop_slot(raw, moving_id.as_deref()))
    }

    /// Shows (or moves / hides with `None`) the empty drop slot; neighbours slide apart smoothly.
    pub fn set_drop_slot(&mut self, slot: Option<usize>, now: Duration) {
        self.set_drop_target(slot, None, now);
    }

    /// Shows, moves, or hides the drop target at `slot` for an app drag (`app_id`).
    ///
    /// - If `app_id` is new to the dock (or `None`), opens a glowing empty drop slot at `slot`.
    /// - If `app_id` is already present on the dock, smoothly slides its own icon into `slot`
    ///   (like reordering) with an accent highlight, and returns it when the cursor leaves.
    pub fn set_drop_target(&mut self, slot: Option<usize>, app_id: Option<&str>, now: Duration) {
        self.carry_at(slot.map(|_| self.carried.get()));
        let moving_id = slot.and_then(|_| self.resolve_existing_drop_app_id(app_id));
        let slot = slot.map(|s| self.clamp_drop_slot(s, moving_id.as_deref()));
        if self.drop_slot == slot && self.drop_app_id == moving_id {
            return;
        }
        let prev_moving = self.drop_app_id.clone();
        self.drop_slot = slot;
        self.drop_app_id = moving_id;
        let animate = self.animations_enabled && !self.display.is_empty();
        self.apply_drop_transition(now, prev_moving.as_deref(), animate);
        self.recompute_geometry();
        self.push_items_to_slint(now);
        self.adapter.request_redraw_now();
    }

    /// Commits an active drop at the current slot for `pinned_id` right before `pin_at` +
    /// `sync_windows`, handing off the open placeholder's geometry directly to the newly pinned
    /// app so the dock does not collapse and re-expand on drop.
    pub fn commit_drop_slot(&mut self, pinned_id: &str, now: Duration) {
        self.pull_at(None);
        let canonical = self.canonical_app_id(pinned_id);
        if let Some(ref ph_id) = self.active_placeholder_id {
            let already_shown = self
                .display
                .iter()
                .any(|d| d.item.id == canonical && d.leaving.is_none());
            if already_shown {
                self.display.retain(|d| d.item.id != *ph_id);
            } else if let Some(slot) = self
                .display
                .iter_mut()
                .find(|d| d.item.id == *ph_id && d.leaving.is_none())
            {
                slot.item.id = canonical;
                slot.item.pin_key = pinned_id.to_string();
                slot.leaving = None;
                if !self.animations_enabled {
                    slot.entering = None;
                }
            }
        }
        self.drop_slot = None;
        self.drop_app_id = None;
        self.active_placeholder_id = None;
        if !self.animations_enabled {
            self.display.retain(|d| !is_ephemeral_slot_id(&d.item.id) && d.leaving.is_none());
            for d in &mut self.display {
                d.entering = None;
            }
        }
        self.items = self.base_items.clone();
        self.last_now = now;
        self.recompute_geometry();
        self.push_items_to_slint(now);
        self.adapter.request_redraw_now();
    }

    /// Recomputes `self.items` and updates `self.display` with interruptible appear/vanish
    /// transitions for drop placeholders, closing spacers, and moving icons.
    fn apply_drop_transition(
        &mut self,
        now: Duration,
        prev_moving_id: Option<&str>,
        animate: bool,
    ) {
        // Prune already-finished animations so revived/leaving slots reflect live progress.
        for d in &mut self.display {
            if !d.animating(now) {
                d.entering = None;
            }
        }
        self.display.retain(|d| d.leaving.is_none() || d.animating(now));

        let moving_id = self.drop_app_id.clone();
        let stationary_set: HashSet<&str> = self
            .base_items
            .iter()
            .map(|it| it.id.as_str())
            .filter(|&id| Some(id) != moving_id.as_deref() && Some(id) != prev_moving_id)
            .collect();

        // Count how many stationary items appear before index `pos` in a display slice.
        let stationary_before_in_display = |display: &[DisplaySlot], pos: usize| -> usize {
            display[..pos]
                .iter()
                .filter(|d| d.leaving.is_none() && stationary_set.contains(d.item.id.as_str()))
                .count()
        };

        // Compose the target item list for the active drop state.
        let next_items: Vec<DockItemState> = match (self.drop_slot, moving_id.as_deref()) {
            (Some(slot), Some(mid)) => {
                self.active_placeholder_id = None;
                let mut v = self.base_items.clone();
                if let Some(orig) = v.iter().position(|it| it.id == mid) {
                    let moved = v.remove(orig);
                    let at = slot.min(v.len());
                    v.insert(at, moved);
                }
                v
            }
            (Some(slot), None) => {
                // Reuse an existing placeholder (even if still collapsing) at this exact gap
                // so rapid hover reversals revive it seamlessly without a jump.
                let reuse_id = self
                    .display
                    .iter()
                    .enumerate()
                    .find(|(idx, d)| {
                        is_drop_placeholder_id(&d.item.id)
                            && stationary_before_in_display(&self.display, *idx) == slot
                    })
                    .map(|(_, d)| d.item.id.clone());
                let ph_id = match reuse_id {
                    Some(id) => id,
                    None => {
                        self.drop_seq += 1;
                        format!("{DROP_PLACEHOLDER_PREFIX}{}", self.drop_seq)
                    }
                };
                self.active_placeholder_id = Some(ph_id.clone());
                let mut v = self.base_items.clone();
                let at = slot.min(v.len());
                v.insert(at, drop_placeholder_with_id(ph_id));
                v
            }
            (None, _) => {
                self.active_placeholder_id = None;
                self.base_items.clone()
            }
        };

        if !animate {
            self.display = next_items
                .iter()
                .map(|it| DisplaySlot {
                    item: it.clone(),
                    entering: None,
                    leaving: None,
                })
                .collect();
            self.items = next_items;
            self.last_now = now;
            return;
        }

        // Detect if a real dock item jumped across stationary neighbours (entering, moving, or
        // returning home after dragging an already-pinned app).
        let candidate_moved = moving_id.as_deref().or(prev_moving_id);
        let moved_id: Option<String> = candidate_moved.and_then(|cid| {
            let old_pos = self
                .display
                .iter()
                .position(|d| d.item.id == cid && d.leaving.is_none())?;
            let new_pos = next_items.iter().position(|it| it.id == cid)?;
            let old_before = stationary_before_in_display(&self.display, old_pos);
            let new_before = next_items[..new_pos]
                .iter()
                .filter(|it| stationary_set.contains(it.id.as_str()))
                .count();
            (old_before != new_before).then(|| cid.to_string())
        });

        // If `moved_id` is landing in a gap where a spacer/placeholder is already collapsing,
        // consume that ephemeral slot and inherit its current shrink for a seamless handoff.
        let mut consumed_ephemeral: Option<(String, f32)> = None;
        if let Some(ref mid) = moved_id {
            if let Some(new_pos) = next_items.iter().position(|it| &it.id == mid) {
                let new_before = next_items[..new_pos]
                    .iter()
                    .filter(|it| stationary_set.contains(it.id.as_str()))
                    .count();
                if let Some((_, d)) = self.display.iter().enumerate().find(|(idx, d)| {
                    is_ephemeral_slot_id(&d.item.id)
                        && d.leaving.is_some()
                        && stationary_before_in_display(&self.display, *idx) == new_before
                }) {
                    consumed_ephemeral = Some((d.item.id.clone(), d.look(now).shrink));
                }
            }
        }

        let old = std::mem::take(&mut self.display);
        let mut out: Vec<DisplaySlot> = next_items
            .iter()
            .map(|it| {
                if moved_id.as_deref() == Some(it.id.as_str()) {
                    let start = match &consumed_ephemeral {
                        Some((_, shrink)) => appear_start_for_shrink(now, *shrink),
                        None => now,
                    };
                    return DisplaySlot {
                        item: it.clone(),
                        entering: Some(start),
                        leaving: None,
                    };
                }
                let prev = old.iter().find(|d| d.item.id == it.id);
                let entering = match prev {
                    Some(d) if d.leaving.is_none() => d.entering,
                    Some(d) => Some(appear_start_for_shrink(now, d.look(now).shrink)),
                    None => Some(now),
                };
                DisplaySlot {
                    item: it.clone(),
                    entering,
                    leaving: None,
                }
            })
            .collect();

        // Keep closing slots (gone real items, old placeholders, and invisible closing spacers
        // left behind by a moved pinned icon) at their relative visual positions.
        for (i, d) in old.iter().enumerate() {
            if consumed_ephemeral
                .as_ref()
                .is_some_and(|(cid, _)| cid == &d.item.id)
            {
                continue;
            }
            let anchor_index = |out: &[DisplaySlot]| -> usize {
                old[..i]
                    .iter()
                    .rev()
                    .filter(|p| moved_id.as_deref() != Some(p.item.id.as_str()))
                    .find_map(|p| out.iter().position(|o| o.item.id == p.item.id))
                    .map_or(0, |p| p + 1)
            };
            if moved_id.as_deref() == Some(d.item.id.as_str()) && d.leaving.is_none() {
                let cur_shrink = d.look(now).shrink;
                if cur_shrink < 0.99 {
                    self.drop_seq += 1;
                    let spacer_id = format!("{DROP_SPACER_PREFIX}{}", self.drop_seq);
                    let at = anchor_index(&out);
                    out.insert(
                        at,
                        DisplaySlot {
                            item: drop_spacer_with_id(spacer_id),
                            entering: None,
                            leaving: Some(vanish_start_for_shrink(now, cur_shrink)),
                        },
                    );
                }
                continue;
            }
            if next_items.iter().any(|it| it.id == d.item.id) {
                continue;
            }
            let cur_shrink = d.look(now).shrink;
            if cur_shrink >= 0.99 {
                continue;
            }
            let leaving = d
                .leaving
                .unwrap_or_else(|| vanish_start_for_shrink(now, cur_shrink));
            let at = anchor_index(&out);
            out.insert(
                at,
                DisplaySlot {
                    item: d.item.clone(),
                    entering: None,
                    leaving: Some(leaving),
                },
            );
        }

        self.display = out;
        self.items = next_items;
        self.last_now = now;
    }

    /// Slot (counted without placeholders) of the icon `id` in the canonical dock order.
    pub fn slot_of(&self, id: &str) -> Option<usize> {
        self.base_items.iter().position(|it| it.id == id)
    }

    /// The string `id` is pinned under in `Settings.dock.pinned` (its `.desktop` key).
    pub fn pin_key_of(&self, id: &str) -> Option<String> {
        let canonical = self.canonical_app_id(id);
        self.base_items
            .iter()
            .find(|it| {
                it.pinned
                    && !it.pin_key.is_empty()
                    && (it.id.eq_ignore_ascii_case(id)
                        || it.pin_key.eq_ignore_ascii_case(id)
                        || it.id.eq_ignore_ascii_case(&canonical))
            })
            .map(|it| it.pin_key.clone())
    }

    /// Like [`Self::pinned_index_for_slot`] while the icon `dragged` is moved (left out of the
    /// count; `slot` is counted without it too).
    pub fn pinned_index_for_slot_excluding(
        &self,
        slot: usize,
        stored_pins: &[String],
        dragged: &str,
    ) -> usize {
        let canonical = self.canonical_app_id(dragged);
        let before = self
            .base_items
            .iter()
            .filter(|it| {
                !it.id.eq_ignore_ascii_case(dragged)
                    && !it.pin_key.eq_ignore_ascii_case(dragged)
                    && !it.id.eq_ignore_ascii_case(&canonical)
            })
            .take(slot)
            .filter(|it| it.pinned)
            .filter(|it| {
                stored_pins
                    .iter()
                    .any(|p| p.eq_ignore_ascii_case(&it.pin_key) || p.eq_ignore_ascii_case(&it.id))
            })
            .count();
        before.min(stored_pins.len())
    }

    /// Index in `Settings.dock.pinned` that corresponds to dock slot `slot` (pinned items come
    /// first in the dock; the live-only installer entry is not stored).
    pub fn pinned_index_for_slot(&self, slot: usize, stored_pins: &[String]) -> usize {
        let before = self
            .base_items
            .iter()
            .take(slot)
            .filter(|it| it.pinned)
            .filter(|it| {
                stored_pins
                    .iter()
                    .any(|p| p.eq_ignore_ascii_case(&it.pin_key) || p.eq_ignore_ascii_case(&it.id))
            })
            .count();
        before.min(stored_pins.len())
    }

    /// Advances launch bounce and minimize accept-pulse animations; returns `true` while active.
    pub fn tick_bounce(&mut self, now: Duration) -> bool {
        let scrolls = self.scroll.tick(now, self.animations_enabled);
        if scrolls {
            self.scrolled();
        }
        // Icons that grow and shrink move under a pointer that rests: the one it is on now is lit.
        let grows = self.pointer_inside && self.adapter.has_active_animations();
        if grows || std::mem::replace(&mut self.grew, grows) {
            self.grew = grows;
            if self.pointer_inside {
                self.on_pointer_motion(self.last_pointer.x, self.last_pointer.y);
            }
        }
        self.tick_icons(now) || scrolls
    }

    fn tick_icons(&mut self, now: Duration) -> bool {
        let slots_busy = self.display.iter().any(|d| d.entering.is_some() || d.leaving.is_some());
        if self.launching.is_empty() && self.accept_pulses.is_empty() && self.attention.is_empty() && !slots_busy {
            return false;
        }
        self.last_now = now;
        if slots_busy {
            // Finished: gone slots leave the model, appeared ones come to rest.
            for d in &mut self.display {
                if !d.animating(now) {
                    d.entering = None;
                }
            }
            self.display.retain(|d| d.leaving.is_none() || d.animating(now));
            self.recompute_geometry();
        }
        self.launching
            .retain(|_, entry| now.saturating_sub(entry.started) < LAUNCH_BOUNCE_MAX);
        self.accept_pulses
            .retain(|_, started| now.saturating_sub(*started) < DOCK_ACCEPT_PULSE_DURATION);
        self.attention
            .retain(|_, started| now.saturating_sub(*started) < DOCK_ATTENTION_DURATION);
        self.push_items_to_slint(now);
        self.adapter.request_redraw_now();
        !self.launching.is_empty()
            || !self.accept_pulses.is_empty()
            || !self.attention.is_empty()
            || self.display.iter().any(|d| d.entering.is_some() || d.leaving.is_some())
    }

    fn resolve_icon(&mut self, item: &DockItemState) -> Image {
        if is_ephemeral_slot_id(&item.id) {
            return Image::default();
        }
        let cache_key = format!("{}::{}", item.id, item.icon_name);
        if let Some(img) = self.icon_cache.get(&cache_key) {
            return img.clone();
        }

        let app_icons = self.component.global::<AppIcons>();
        let loaded = if item.id == LAUNCHER_APP_ID {
            app_icons.get_launcher()
        } else if let Some(custom_path) = self
            .icon_overrides
            .get(&item.id)
            .or_else(|| {
                (!item.pin_key.is_empty())
                    .then(|| self.icon_overrides.get(&item.pin_key))
                    .flatten()
            })
            .map(PathBuf::from)
            .filter(|p| p.is_file())
        {
            Image::load_from_path(&custom_path)
                .unwrap_or_else(|_| builtin_app_icon(&app_icons, &item.id, &item.icon_name))
        } else if let Some(path) = apps::find_icon(&self.data_dirs, &item.icon_name)
            .or_else(|| apps::find_icon(&self.data_dirs, &item.id))
        {
            Image::load_from_path(&path).unwrap_or_else(|_| builtin_app_icon(&app_icons, &item.id, &item.icon_name))
        } else {
            window_picture(&item.id).unwrap_or_else(|| builtin_app_icon(&app_icons, &item.id, &item.icon_name))
        };

        self.icon_cache.insert(cache_key, loaded.clone());
        loaded
    }

    fn push_items_to_slint(&mut self, now: Duration) {
        if self.display.is_empty() && !self.items.is_empty() {
            self.display = merge_display(&[], &self.items, now, false);
        }
        let slots = self.display.clone();
        let mut slint_items = Vec::with_capacity(slots.len());
        for slot in &slots {
            let item = &slot.item;
            let look = if self.animations_enabled { slot.look(now) } else { SlotLook::REST };
            let drop_kind = if is_drop_placeholder_id(&item.id) {
                1
            } else if is_drop_spacer_id(&item.id) {
                2
            } else if self.drop_app_id.as_deref() == Some(item.id.as_str())
                && slot.leaving.is_none()
            {
                3
            } else {
                0
            };
            let icon = self.resolve_icon(item);
            let launch_bounce = self
                .launching
                .get(&item.id)
                .map(|entry| {
                    bounce_offset_px(now.saturating_sub(entry.started), self.animations_enabled)
                })
                .unwrap_or(0.0);
            let accept_bounce = self
                .accept_pulses
                .get(&item.id)
                .map(|started| {
                    dock_accept_bounce_px(now.saturating_sub(*started), self.animations_enabled)
                })
                .unwrap_or(0.0);
            let attention_bounce = self
                .attention
                .get(&item.id)
                .map(|started| attention_bounce_px(now.saturating_sub(*started), self.animations_enabled))
                .unwrap_or(0.0);
            let bounce = launch_bounce.max(accept_bounce).max(attention_bounce);
            slint_items.push(DockApp {
                id: SharedString::from(item.id.as_str()),
                title: SharedString::from(item.title.as_str()),
                glyph: Image::default(),
                icon,
                color_a: slint::Color::from_rgb_u8(0x3B, 0x82, 0xF6),
                color_b: slint::Color::from_rgb_u8(0x1E, 0x29, 0x3B),
                running: item.running,
                focused: item.focused,
                urgent: item.urgent && !item.focused,
                badge: self.badge_of(item) as i32,
                bounce,
                windows: item.window_ids.len() as i32,
                shrink: look.shrink,
                scale_delta: look.scale - 1.0,
                fade: if drop_kind == 2 { 1.0 } else { look.fade },
                drop_kind,
            });
        }
        sync_model(&self.model, slint_items);
    }

    /// Builds localized `MenuItem` entries for right-clicking dock app `app_id`.
    pub fn context_menu_items(&self, app_id: &str) -> Vec<MenuItem> {
        let icons = self.component.global::<Icons>();
        let item = self.item_by_id(app_id);
        let is_launcher = app_id == LAUNCHER_APP_ID;
        let pinned = item.is_some_and(|i| i.pinned);
        let running = item.is_some_and(|i| i.running);
        let can_launch = !is_launcher && item.is_some_and(|i| !i.exec.is_empty());
        let has_override = !is_launcher
            && (self.icon_overrides.has_override(app_id)
                || item.is_some_and(|i| !i.pin_key.is_empty() && self.icon_overrides.has_override(&i.pin_key)));

        LAST_DOCK_CONTEXT_MENU.with(|cell| {
            *cell.borrow_mut() = (!is_launcher).then(|| LastDockMenuTarget {
                app_id: app_id.to_string(),
                favor_root: self.favor_root.clone(),
                picker_title: self.component.get_tr_pick_icon_title().to_string(),
                has_override,
            });
        });

        let mut items = vec![
            MenuItem {
                title: self.component.get_tr_new_window(),
                icon: icons.get_plus(),
                danger: false,
                separator_before: false,
                enabled: can_launch,
                ..Default::default()
            },
            MenuItem {
                title: if pinned {
                    self.component.get_tr_unpin()
                } else {
                    self.component.get_tr_pin()
                },
                icon: if pinned {
                    icons.get_unpin()
                } else {
                    icons.get_pin()
                },
                danger: false,
                separator_before: false,
                enabled: !is_launcher,
                ..Default::default()
            },
            MenuItem {
                title: self.component.get_tr_close_all(),
                icon: icons.get_close(),
                danger: true,
                separator_before: true,
                enabled: running,
                ..Default::default()
            },
        ];

        if !is_launcher {
            items.push(MenuItem {
                title: self.component.get_tr_change_icon(),
                icon: icons.get_palette(),
                danger: false,
                separator_before: true,
                enabled: true,
                ..Default::default()
            });
            if has_override {
                items.push(MenuItem {
                    title: self.component.get_tr_reset_icon(),
                    icon: icons.get_refresh(),
                    danger: false,
                    separator_before: false,
                    enabled: true,
                    ..Default::default()
                });
            }
        }

        items
    }

    /// "Run as administrator" for a dock icon that can start its program.
    /// The picture of a program's icon as the dock shows it.
    pub fn icon_picture(&self, app_id: &str) -> Option<slint::Image> {
        slint::Model::iter(&*self.model).find(|a| a.id == app_id).map(|a| a.icon)
    }

    pub fn flying(&self) -> String {
        self.component.get_flying_id().into()
    }

    /// The icon of this window's program flies here: its place is empty until it lands.
    pub fn set_flying(&mut self, window: Option<(u64, &str)>) {
        let id = window
            .and_then(|(id, app)| self.item_index_for_window(Some(id), app))
            .and_then(|i| self.items.get(i))
            .map(|i| i.id.clone())
            .unwrap_or_default();
        if self.component.get_flying_id().as_str() != id.as_str() {
            self.component.set_flying_id(id.as_str().into());
        }
    }

    /// The icon of a window's program, when it has a picture.
    pub fn icon_picture_for_window(&self, window_id: u64, app_id: &str) -> Option<slint::Image> {
        let idx = self.item_index_for_window(Some(window_id), app_id)?;
        let id = self.items.get(idx)?.id.clone();
        self.icon_picture(&id).filter(|i| i.size().width > 0)
    }

    /// The menu of the dock itself (`TaskbarDividerPopupView`): whether it is always there, and
    /// the page of its settings.
    pub fn own_menu_items(&self) -> Vec<MenuItem> {
        let icons = self.component.global::<Icons>();
        vec![
            MenuItem {
                title: self.component.get_tr_always_shown(),
                icon: icons.get_eye(),
                checked: self.visibility == DockVisibility::Always,
                enabled: true,
                ..Default::default()
            },
            MenuItem {
                title: self.component.get_tr_dock_settings(),
                icon: icons.get_settings(),
                separator_before: true,
                enabled: true,
                ..Default::default()
            },
        ]
    }

    /// Tablet mode: the program takes a half of the screen.
    pub fn split_item(&self, app_id: &str) -> Option<MenuItem> {
        let item = self.item_by_id(app_id)?;
        (app_id != LAUNCHER_APP_ID && (item.running || !item.exec.is_empty())).then(|| MenuItem {
            title: self.component.get_tr_split(),
            icon: self.component.global::<Icons>().get_columns(),
            separator_before: true,
            enabled: true,
            ..Default::default()
        })
    }

    /// The program goes into a circle at the edge; `title` in the words of the window menu.
    pub fn bubble_item(&self, app_id: &str, title: &str, separator_before: bool) -> Option<MenuItem> {
        let item = self.item_by_id(app_id)?;
        (app_id != LAUNCHER_APP_ID && (item.running || !item.exec.is_empty())).then(|| MenuItem {
            title: title.into(),
            icon: self.component.global::<Icons>().get_bubble(),
            separator_before,
            enabled: true,
            ..Default::default()
        })
    }

    /// The counter on the icon of a window's program.
    pub fn badge_for_window(&self, window_id: u64, app_id: &str) -> u32 {
        self.item_index_for_window(Some(window_id), app_id).and_then(|i| self.items.get(i)).map_or(0, |i| self.badge_of(i))
    }

    /// "App info" for a finger, with the desktop id of the program.
    pub fn info_item(&self, app_id: &str) -> Option<(MenuItem, String)> {
        let item = self.item_by_id(app_id).filter(|_| app_id != LAUNCHER_APP_ID)?;
        let row = MenuItem {
            title: self.component.get_tr_app_info(),
            icon: self.component.global::<Icons>().get_info(),
            enabled: true,
            ..Default::default()
        };
        let id = if item.pin_key.is_empty() { &item.id } else { &item.pin_key };
        Some((row, id.clone()))
    }

    pub fn admin_item(&self, app_id: &str, separator_before: bool) -> Option<MenuItem> {
        let item = self.item_by_id(app_id)?;
        if app_id == LAUNCHER_APP_ID || item.exec.is_empty() {
            return None;
        }
        crate::context_menu::admin_item(
            self.component.get_tr_run_as_admin(),
            self.component.global::<Icons>().get_shield(),
            separator_before,
            &item.exec,
        )
    }

    /// "Run on graphics card ›" for a dock icon that can start its program.
    pub fn gpu_menu(&self, app_id: &str) -> Option<crate::context_menu::GpuMenu> {
        let item = self.item_by_id(app_id)?;
        if app_id == LAUNCHER_APP_ID || item.exec.is_empty() {
            return None;
        }
        crate::context_menu::gpu_menu(
            self.component.get_tr_run_on_gpu(),
            self.component.get_tr_gpu_auto(),
            self.component.global::<Icons>().get_gpu(),
            true,
            &[app_id, item.pin_key.as_str()],
        )
    }

    /// "Show another device ›" for an Android program.
    pub fn device_menu(&self, app_id: &str, separator_before: bool) -> Option<crate::context_menu::GpuMenu> {
        let item = self.item_by_id(app_id)?;
        if item.exec.is_empty() {
            return None;
        }
        crate::context_menu::device_menu(
            self.component.get_tr_show_device(),
            self.component.get_tr_gpu_auto(),
            self.component.get_tr_device_real(),
            self.component.global::<Icons>().get_phone(),
            separator_before,
            &[app_id, item.pin_key.as_str()],
        )
    }

    /// What the program itself offers in the menu of its icon, with the commands of the rows.
    pub fn action_items(&self, app_id: &str) -> Vec<(MenuItem, Vec<String>)> {
        const MAX_ROWS: usize = 12;
        let Some(item) = self.item_by_id(app_id).filter(|i| app_id != LAUNCHER_APP_ID && !i.exec.is_empty()) else {
            return Vec::new();
        };
        let Some(text) = [app_id, item.pin_key.as_str()]
            .iter()
            .find_map(|id| apps::desktop_file_path(&self.data_dirs, id.strip_suffix(".desktop").unwrap_or(id)))
            .and_then(|path| std::fs::read_to_string(path).ok())
        else {
            return Vec::new();
        };
        let icons = self.component.global::<Icons>();
        apps::parse_actions(&text, &self.language)
            .into_iter()
            .take(MAX_ROWS)
            .enumerate()
            .map(|(i, action)| {
                // A document of a jump list: the program and the file.
                let document = action.exec.get(2).is_some_and(|a| a.starts_with('/'));
                let row = MenuItem {
                    title: action.name.into(),
                    icon: if document { icons.get_file_text() } else { icons.get_external() },
                    separator_before: i == 0 || action.separator_before,
                    enabled: true,
                    ..Default::default()
                };
                (row, action.exec)
            })
            .collect()
    }

    /// "Version ›" for a program that is in several places.
    pub fn version_menu(&self, app_id: &str, separator_before: bool) -> Option<crate::context_menu::GpuMenu> {
        let item = self.item_by_id(app_id)?;
        let app = self.catalog.iter().find(|a| a.id == item.pin_key || a.id == app_id)?;
        crate::context_menu::version_menu(
            self.component.get_tr_version(),
            self.component.global::<Icons>().get_layers(),
            separator_before,
            app,
        )
    }

    /// Icons in the dock whose program has another version chosen now: old and new entry.
    pub fn moved_pins(&self) -> Vec<(String, String)> {
        self.pinned.iter().filter_map(|p| Some((p.clone(), apps::moved_to(&self.catalog, p)?.to_string()))).collect()
    }

    /// "Processor cores ›" for an Android program.
    pub fn cores_menu(&self, app_id: &str) -> Option<crate::context_menu::GpuMenu> {
        let item = self.item_by_id(app_id)?;
        if item.exec.is_empty() {
            return None;
        }
        crate::context_menu::cores_menu(
            self.component.get_tr_cores(),
            self.component.get_tr_cores_all(),
            self.component.global::<Icons>().get_cpu(),
            false,
            &[app_id, item.pin_key.as_str()],
        )
    }

    /// Delivers pointer motion in `DockWindow`-local logical coordinates.
    pub fn on_pointer_motion(&mut self, local_x: f32, local_y: f32) {
        let pos = LogicalPosition::new(local_x, local_y);
        self.last_pointer = pos;
        self.pointer_inside = true;

        let axis_pos = match self.position {
            DockPosition::Bottom => local_x - self.component.get_dock_x(),
            DockPosition::Left | DockPosition::Right => local_y - self.component.get_dock_y(),
        };
        self.component.set_pointer_hover(true);
        self.component.set_pointer_pos(axis_pos);

        let _ = self
            .adapter
            .dispatch_event(WindowEvent::PointerMoved { position: pos });
    }

    /// Delivers pointer exit from the dock layer.
    pub fn on_pointer_leave(&mut self) {
        if self.pointer_inside {
            self.pointer_inside = false;
            self.component.set_pointer_hover(false);
            self.component.set_hovered_app_id(SharedString::default());
            let _ = self.adapter.dispatch_event(WindowEvent::PointerExited);
        }
    }

    /// Delivers pointer button press/release (Linux evdev code) at the last pointer position.
    pub fn on_pointer_button(&self, evdev_button: u32, pressed: bool) {
        let position = self.last_pointer;
        let button = evdev_button_to_slint(evdev_button);
        let event = if pressed {
            WindowEvent::PointerPressed { position, button }
        } else {
            WindowEvent::PointerReleased { position, button }
        };
        let _ = self.adapter.dispatch_event(event);
    }

    pub fn take_actions(&self) -> Vec<DockAction> {
        std::mem::take(&mut *self.actions.borrow_mut())
    }

    pub fn needs_redraw(&self) -> bool {
        self.adapter.needs_redraw()
    }

    pub fn has_active_animations(&self) -> bool {
        self.is_bouncing() || self.scroll.moves() || self.adapter.has_active_animations()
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

/// Brings `model` to `rows` in place: rows are matched by id, so only new icons are created and
/// only removed ones dropped (Slint keeps the rest, with their hover and animations).
fn sync_model(model: &VecModel<DockApp>, rows: Vec<DockApp>) {
    use slint::Model;
    let mut i = 0;
    while i < rows.len() {
        let want = &rows[i];
        match model.row_data(i) {
            Some(have) if have.id == want.id => {
                if have != *want {
                    model.set_row_data(i, want.clone());
                }
                i += 1;
            }
            Some(have) if !rows[i..].iter().any(|r| r.id == have.id) => {
                model.remove(i);
            }
            _ => {
                model.insert(i, want.clone());
                i += 1;
            }
        }
    }
    while model.row_count() > rows.len() {
        model.remove(rows.len());
    }
}

thread_local! {
    static REAL_ICONS: std::cell::RefCell<std::collections::HashMap<String, Image>> = Default::default();
    /// Pictures that windows brought along, by app id: for programs without a shortcut.
    static WINDOW_PICTURES: std::cell::RefCell<std::collections::HashMap<String, (Vec<u8>, Image)>> = Default::default();
}

fn window_picture(app_id: &str) -> Option<Image> {
    WINDOW_PICTURES.with(|p| p.borrow().get(&app_id.to_lowercase()).map(|(_, i)| i.clone()))
}

/// The picture a window of `app_id` brought along (RGBA). `true` when it is a new one: the icons
/// are drawn again then (`DockLayer::window_picture_came`).
pub fn set_window_picture(app_id: &str, width: u32, height: u32, rgba: Vec<u8>) -> bool {
    if app_id.is_empty() || width == 0 || rgba.len() != width as usize * height as usize * 4 {
        return false;
    }
    let id = app_id.to_lowercase();
    if WINDOW_PICTURES.with(|p| p.borrow().get(&id).is_some_and(|(have, _)| *have == rgba)) {
        return false;
    }
    let image = Image::from_rgba8(slint::SharedPixelBuffer::clone_from_slice(&rgba, width, height));
    WINDOW_PICTURES.with(|p| p.borrow_mut().insert(id, (rgba, image)));
    clear_real_icons_cache();
    true
}

/// Clears the thread-local overview/switcher/preview icon cache (called when custom icon
/// overrides change).
pub(crate) fn clear_real_icons_cache() {
    REAL_ICONS.with(|c| c.borrow_mut().clear());
}

/// The app's own icon for overview/switcher/preview tiles, honouring user overrides from
/// `[icons.overrides]` before built-in icons and `.desktop`/Flatpak icons. Cached per thread.
pub(crate) fn real_app_icon_with_overrides(
    app_icons: &AppIcons<'_>,
    dirs: &[PathBuf],
    overrides: &favor_config::Icons,
    id: &str,
    icon_name: &str,
) -> Image {
    let custom_path = overrides
        .get(id)
        .or_else(|| (!icon_name.is_empty()).then(|| overrides.get(icon_name)).flatten())
        .map(PathBuf::from)
        .filter(|p| p.is_file());
    let custom_tag = custom_path
        .as_ref()
        .map(|p| p.to_string_lossy().into_owned())
        .unwrap_or_default();
    let key = format!("{id}::{icon_name}::{custom_tag}");
    if let Some(img) = REAL_ICONS.with(|c| c.borrow().get(&key).cloned()) {
        return img;
    }
    let img = if let Some(path) = custom_path {
        Image::load_from_path(&path).unwrap_or_default()
    } else if is_builtin_app(id) || is_builtin_app(icon_name) {
        builtin_app_icon(app_icons, id, icon_name)
    } else if let Some(path) = apps::find_icon(dirs, icon_name).or_else(|| apps::find_icon(dirs, id)) {
        Image::load_from_path(&path).unwrap_or_default()
    } else {
        window_picture(id).unwrap_or_default()
    };
    REAL_ICONS.with(|c| c.borrow_mut().insert(key, img.clone()));
    img
}

fn is_builtin_app(key: &str) -> bool {
    matches!(
        key.to_ascii_lowercase().as_str(),
        "favor-launcher" | "favor-files" | "favor-settings" | "favor-terminal" | "favor-store"
            | "favor-monitor" | "favor-firewall" | "favor-install" | "favor-text" | "favor-calc" | "favor-viewer" | "favor-help" | "favor-support" | "favor-media" | "favor-pdf"
    )
}

fn builtin_app_icon(app_icons: &AppIcons<'_>, id: &str, icon_name: &str) -> Image {
    for key in [id, icon_name] {
        match key.to_ascii_lowercase().as_str() {
            "favor-launcher" | "launcher" => return app_icons.get_launcher(),
            "favor-files" | "files" => return app_icons.get_files(),
            "favor-settings" | "settings" => return app_icons.get_settings(),
            "favor-terminal" | "terminal" => {
                return app_icons.get_terminal();
            }
            "favor-store" | "store" => return app_icons.get_store(),
            "favor-monitor" | "monitor" => return app_icons.get_monitor(),
            "favor-firewall" | "firewall" => return app_icons.get_firewall(),
            "favor-install" | "installer" => return app_icons.get_installer(),
            "favor-text" | "text-editor" => return app_icons.get_text_editor(),
            "favor-calc" | "calculator" => return app_icons.get_calculator(),
            "favor-viewer" | "image-viewer" => return app_icons.get_image_viewer(),
            "favor-help" | "help" => return app_icons.get_help(),
            "favor-support" => return app_icons.get_support(),
            "favor-media" | "media-player" => return app_icons.get_media_player(),
            "favor-pdf" | "pdf-viewer" => return app_icons.get_pdf_viewer(),
            _ => {}
        }
    }
    app_icons.get_default_app()
}

fn sanitize_scale(scale: f32) -> f32 {
    if scale.is_finite() && scale > 0.1 {
        scale.clamp(0.5, 4.0)
    } else {
        1.0
    }
}

#[cfg(test)]
mod slot_anim_tests {
    use super::*;

    fn item(id: &str) -> DockItemState {
        drop_placeholder_with_id(id.into())
    }
    fn ids(v: &[DisplaySlot]) -> Vec<&str> {
        v.iter().map(|d| d.item.id.as_str()).collect()
    }

    #[test]
    fn curves_start_and_end_at_rest() {
        let a0 = appear_look(0.0);
        assert!((a0.shrink - 1.0).abs() < 1e-5 && (a0.scale - 0.4).abs() < 1e-5 && (a0.fade - 1.0).abs() < 1e-5);
        assert_eq!(appear_look(1.0), SlotLook { shrink: 0.0, scale: 1.0, fade: 0.0 });
        assert_eq!(vanish_look(0.0), SlotLook::REST);
        let v1 = vanish_look(1.0);
        assert!((v1.shrink - 1.0).abs() < 1e-5 && (v1.scale - 0.4).abs() < 1e-5 && (v1.fade - 1.0).abs() < 1e-5);
        let peak = (0..=100).map(|i| appear_look(i as f32 / 100.0).scale).fold(0.0_f32, f32::max);
        assert!(peak > 1.03 && peak < 1.09, "spring peak {peak}");
    }

    #[test]
    fn new_icon_appears_and_removed_one_stays_until_gone() {
        let t0 = Duration::from_secs(1);
        let shown = merge_display(&[], &[item("a"), item("b"), item("c")], t0, false);
        assert!(shown.iter().all(|d| d.entering.is_none() && d.leaving.is_none()));

        // b removed, d added after c.
        let t1 = t0 + Duration::from_millis(100);
        let next = merge_display(&shown, &[item("a"), item("c"), item("d")], t1, true);
        assert_eq!(ids(&next), ["a", "b", "c", "d"]);
        assert_eq!(next[1].leaving, Some(t1));
        assert_eq!(next[3].entering, Some(t1));

        // Another update mid-way keeps the running animations.
        let t2 = t1 + Duration::from_millis(50);
        let again = merge_display(&next, &[item("a"), item("c"), item("d")], t2, true);
        assert_eq!(again[1].leaving, Some(t1));
        assert_eq!(again[3].entering, Some(t1));

        // b comes back while going: it appears again.
        let back = merge_display(&again, &[item("a"), item("b"), item("c"), item("d")], t2, true);
        assert_eq!(ids(&back), ["a", "b", "c", "d"]);
        assert_eq!((back[1].leaving, back[1].entering), (None, Some(t2)));
    }

    #[test]
    fn reorder_moves_without_animation_and_no_animation_when_off() {
        let t = Duration::from_secs(2);
        let shown = merge_display(&[], &[item("a"), item("b"), item("c")], t, false);
        let moved = merge_display(&shown, &[item("c"), item("a"), item("b")], t, true);
        assert_eq!(ids(&moved), ["c", "a", "b"]);
        assert!(moved.iter().all(|d| d.entering.is_none() && d.leaving.is_none()));
        let off = merge_display(&shown, &[item("a")], t, false);
        assert_eq!(ids(&off), ["a"]);
    }

    #[test]
    fn model_is_updated_in_place() {
        use slint::Model;
        let row = |id: &str, w: i32| DockApp { id: id.into(), windows: w, ..Default::default() };
        let model = VecModel::from(vec![row("a", 0), row("b", 0), row("c", 0)]);
        sync_model(&model, vec![row("a", 1), row("c", 0), row("d", 0)]);
        let got: Vec<(String, i32)> = model.iter().map(|r| (r.id.to_string(), r.windows)).collect();
        assert_eq!(got, [("a".into(), 1), ("c".into(), 0), ("d".into(), 0)]);
        sync_model(&model, vec![row("d", 0), row("a", 1), row("c", 0)]);
        let got: Vec<String> = model.iter().map(|r| r.id.to_string()).collect();
        assert_eq!(got, ["d", "a", "c"]);
    }
}

#[cfg(test)]
mod tests {

    #[test]
    fn a_folder_changed_just_now_is_read_again() {
        let now = std::time::SystemTime::now();
        let (fresh, old, ahead) = (now - Duration::from_secs(1), now - Duration::from_secs(9), now + Duration::from_secs(60));
        assert!(super::changed_just_now(&[Some(fresh), Some(old), None], now));
        assert!(!super::changed_just_now(&[Some(old), None], now));
        assert!(!super::changed_just_now(&[Some(ahead)], now), "a wrong clock does not make it read for ever");
    }

    /// Ticket 48: the folder was read on every frame for three seconds after each change, and
    /// every start of a Windows program changes it. The whole screen stood still meanwhile.
    #[test]
    fn a_changed_folder_is_read_once_and_once_more_when_it_is_quiet() {
        let dir = std::env::temp_dir().join(format!("favor-dock-reads-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        let apps = dir.join("applications");
        std::fs::create_dir_all(&apps).unwrap();
        let entry = |n: &str| std::fs::write(apps.join(format!("{n}.desktop")), format!("[Desktop Entry]\nType=Application\nName={n}\nExec={n}\n")).unwrap();
        entry("one");
        let mut dock = DockLayer::new_software(1280, 800, 1.0, &dir, &Settings::default()).unwrap();
        dock.data_dirs = vec![dir.clone()];
        dock.refresh_catalog();
        let ago = |d: u64| std::time::Instant::now().checked_sub(Duration::from_millis(d));
        let names = |d: &DockLayer| d.catalog.iter().map(|a| a.name.clone()).collect::<Vec<_>>();
        assert_eq!(names(&dock), ["one"]);

        // Something else is written in the folder: read once, and the icons stay.
        dock.catalog_read = ago(600);
        dock.catalog_again = false;
        dock.icon_cache.insert("one".into(), Image::default());
        std::fs::write(apps.join("mimeinfo.cache"), "x").unwrap();
        assert!(dock.catalog_changed());
        dock.catalog_moved = false;
        let mut reads = 0;
        for _ in 0..200 {
            reads += usize::from(dock.catalog_changed());
            dock.catalog_looked = None;
            dock.sync_windows(&[], Duration::ZERO);
        }
        assert_eq!(reads, 1);
        assert!(dock.icon_cache.contains_key("one"));

        // A new program right after it waits a moment, then it is there.
        entry("two");
        dock.catalog_looked = None;
        dock.sync_windows(&[], Duration::ZERO);
        assert_eq!(names(&dock), ["one"]);
        dock.catalog_read = ago(600);
        dock.catalog_looked = None;
        dock.sync_windows(&[], Duration::ZERO);
        assert_eq!(names(&dock), ["one", "two"]);

        // An entry that was half written: the rest of it leaves the folder's time as it was.
        std::fs::write(apps.join("two.desktop"), "[Desktop Entry]\nType=Application\nName=Two whole\nExec=two\n").unwrap();
        dock.catalog_looked = None;
        dock.sync_windows(&[], Duration::ZERO);
        assert_eq!(names(&dock), ["one", "two"]);
        dock.catalog_read = ago(3100);
        dock.catalog_looked = None;
        dock.sync_windows(&[], Duration::ZERO);
        assert_eq!(names(&dock), ["one", "Two whole"]);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn removed_pinned_apps_leave_the_dock() {
        let pinned = vec![LAUNCHER_APP_ID.to_string(), "favor-files".to_string(), "steam".to_string()];
        // `steam` is not installed (no desktop entry), `favor-files` has a built-in fallback.
        let items = resolve_dock_items(&pinned, &[], &[], |id| id.to_string());
        let ids: Vec<&str> = items.iter().map(|i| i.id.as_str()).collect();
        assert_eq!(ids, vec![LAUNCHER_APP_ID, "favor-files"]);
    }

    use super::*;
    use crate::platform::update_timers_and_animations;

    fn sample_catalog() -> Vec<App> {
        vec![
            App {
                id: "favor-files".into(),
                name: "Проводник".into(),
                exec: vec!["favor-files".into()],
                icon: "favor-files".into(),
                wm_class: "favor-files".into(),
                ..Default::default()
            },
            App {
                id: "favor-terminal".into(),
                name: "Терминал".into(),
                exec: vec!["favor-terminal".into()],
                icon: "favor-terminal".into(),
                wm_class: "favor-terminal".into(),
                ..Default::default()
            },
            App {
                id: "org.gnome.Calculator".into(),
                name: "Калькулятор".into(),
                exec: vec!["gnome-calculator".into()],
                icon: "org.gnome.Calculator".into(),
                wm_class: "gnome-calculator".into(),
                ..Default::default()
            },
        ]
    }

    #[test]
    fn resolves_pinned_and_unpinned_windows_and_indicators() {
        let catalog = sample_catalog();
        let pinned = vec![
            "favor-launcher".into(),
            "favor-files".into(),
            "favor-terminal".into(),
        ];
        let windows = vec![
            WindowSummary {
                id: 10,
                app_id: "favor-terminal".into(),
                title: "Terminal".into(),
                workspace: 1,
                minimized: false,
                focused: true,
                urgent: false,
            },
            WindowSummary {
                id: 11,
                app_id: "favor-terminal".into(),
                title: "Terminal 2".into(),
                workspace: 1,
                minimized: false,
                focused: false,
                urgent: false,
            },
            WindowSummary {
                id: 20,
                app_id: "gnome-calculator".into(),
                title: "Calculator".into(),
                workspace: 1,
                minimized: false,
                focused: false,
                urgent: false,
            },
        ];

        let items = resolve_dock_items(&pinned, &catalog, &windows, |id| id.to_string());
        // 3 pinned + 1 unpinned (Calculator); an old WezTerm pin is the Terminal.
        assert_eq!(items.len(), 4);
        assert_eq!(items[0].id, LAUNCHER_APP_ID);
        assert!(!items[0].running);
        assert_eq!(items[1].id, "favor-files");
        assert!(!items[1].running);
        assert_eq!(items[2].id, "favor-terminal");
        assert!(items[2].pinned && items[2].running && items[2].focused);
        assert_eq!(items[2].window_ids, vec![10, 11]);
        assert_eq!(items[3].id, "org.gnome.Calculator");
        assert!(!items[3].pinned && items[3].running && !items[3].focused);
        assert_eq!(items[3].window_ids, vec![20]);
    }

    #[test]
    fn dock_click_handles_launch_focus_minimize_and_multiwindow_cycle() {
        let catalog = sample_catalog();
        let pinned = vec!["favor-launcher".into(), "favor-files".into(), "favor-terminal".into()];
        let windows = vec![
            WindowSummary {
                id: 1,
                app_id: "favor-files".into(),
                title: "Files".into(),
                workspace: 1,
                minimized: false,
                focused: true,
                urgent: false,
            },
            WindowSummary {
                id: 2,
                app_id: "favor-terminal".into(),
                title: "Term A".into(),
                workspace: 1,
                minimized: false,
                focused: false,
                urgent: false,
            },
            WindowSummary {
                id: 3,
                app_id: "favor-terminal".into(),
                title: "Term B".into(),
                workspace: 1,
                minimized: false,
                focused: false,
                urgent: false,
            },
        ];
        let items = resolve_dock_items(&pinned, &catalog, &windows, |id| id.to_string());

        // Launcher opens apps grid.
        assert_eq!(
            dock_click_decision(&items[0], &windows, 1),
            DockClickDecision::OpenLauncher
        );
        // Single focused window on active workspace -> minimize.
        assert_eq!(
            dock_click_decision(&items[1], &windows, 1),
            DockClickDecision::MinimizeWindow(1)
        );
        // Multi-window unfocused -> focus topmost (id 3).
        assert_eq!(
            dock_click_decision(&items[2], &windows, 1),
            DockClickDecision::FocusWindow(3)
        );
        // Multi-window with id 3 focused -> cycle to id 2.
        let mut windows_term_focused = windows.clone();
        windows_term_focused[0].focused = false;
        windows_term_focused[2].focused = true;
        let items2 = resolve_dock_items(&pinned, &catalog, &windows_term_focused, |id| id.to_string());
        assert_eq!(
            dock_click_decision(&items2[2], &windows_term_focused, 1),
            DockClickDecision::FocusWindow(2)
        );

        // With window previews enabled: single window behaves as before, multi-window opens preview first.
        assert_eq!(
            dock_click_decision_with_previews(&items[1], &windows, 1, true, false),
            DockClickDecision::MinimizeWindow(1)
        );
        assert_eq!(
            dock_click_decision_with_previews(&items[2], &windows, 1, true, false),
            DockClickDecision::ShowPreviews("favor-terminal".into())
        );
        // Clicking again while preview is already open falls back to focusing/cycling.
        assert_eq!(
            dock_click_decision_with_previews(&items[2], &windows, 1, true, true),
            DockClickDecision::FocusWindow(3)
        );
        // When previews are disabled in settings, multi-window click cycles directly.
        assert_eq!(
            dock_click_decision_with_previews(&items[2], &windows, 1, false, false),
            DockClickDecision::FocusWindow(3)
        );
    }

    #[test]
    fn filter_windows_for_app_matches_flatpak_and_startup_wm_class() {
        let mut catalog = sample_catalog();
        catalog.push(App {
            id: "org.mozilla.firefox".into(),
            name: "Firefox".into(),
            exec: vec!["flatpak".into(), "run".into(), "org.mozilla.firefox".into()],
            icon: "org.mozilla.firefox".into(),
            wm_class: "firefox".into(),
            ..Default::default()
        });
        let windows = vec![
            WindowSummary {
                id: 101,
                app_id: "gnome-calculator".into(),
                title: "Calc 1".into(),
                workspace: 1,
                minimized: false,
                focused: false,
                urgent: false,
            },
            WindowSummary {
                id: 102,
                app_id: "org.gnome.Calculator".into(),
                title: "Calc 2".into(),
                workspace: 2,
                minimized: true,
                focused: false,
                urgent: false,
            },
            WindowSummary {
                id: 201,
                app_id: "firefox".into(),
                title: "Mozilla Firefox".into(),
                workspace: 1,
                minimized: false,
                focused: true,
                urgent: false,
            },
            WindowSummary {
                id: 202,
                app_id: "org.mozilla.firefox".into(),
                title: "Private Window".into(),
                workspace: 3,
                minimized: false,
                focused: false,
                urgent: false,
            },
            WindowSummary {
                id: 301,
                app_id: "favor-files".into(),
                title: "Files".into(),
                workspace: 1,
                minimized: false,
                focused: false,
                urgent: false,
            },
        ];

        // Flatpak desktop id matches both raw Flatpak app_id and StartupWMClass window app_id.
        let calc_ids: Vec<u64> = filter_windows_for_app("org.gnome.Calculator", &catalog, &windows)
            .into_iter()
            .map(|w| w.id)
            .collect();
        assert_eq!(calc_ids, vec![101, 102]);

        let ff_ids: Vec<u64> = filter_windows_for_app("org.mozilla.firefox", &catalog, &windows)
            .into_iter()
            .map(|w| w.id)
            .collect();
        assert_eq!(ff_ids, vec![201, 202]);

        // Lookup by StartupWMClass resolves to the same Flatpak app windows.
        let ff_by_class: Vec<u64> = filter_windows_for_app("firefox", &catalog, &windows)
            .into_iter()
            .map(|w| w.id)
            .collect();
        assert_eq!(ff_by_class, vec![201, 202]);

        // Launcher never matches regular windows.
        assert!(filter_windows_for_app(LAUNCHER_APP_ID, &catalog, &windows).is_empty());
    }

    #[test]
    fn smart_hide_rule_covers_all_visibility_modes_and_edges() {
        let dock_rect = dock_resting_rect(1920.0, 1080.0, DockPosition::Bottom, 44, 7);
        let clear_win = RectF::new(100.0, 100.0, 800.0, 600.0);
        let overlapping_win = RectF::new(500.0, 500.0, 900.0, 560.0);

        // Always: never hides, reserves exclusive zone.
        assert!(!should_dock_hide(
            DockVisibility::Always,
            dock_rect,
            &[overlapping_win],
            false,
            false,
            false,
        ));
        assert!(dock_exclusive_thickness(44, DockVisibility::Always) > 0);

        // Intelligent: visible when clear, hides when overlapped, reveals on edge/hover/menu.
        assert!(!should_dock_hide(
            DockVisibility::Intelligent,
            dock_rect,
            &[clear_win],
            false,
            false,
            false,
        ));
        assert!(should_dock_hide(
            DockVisibility::Intelligent,
            dock_rect,
            &[overlapping_win],
            false,
            false,
            false,
        ));
        assert!(!should_dock_hide(
            DockVisibility::Intelligent,
            dock_rect,
            &[overlapping_win],
            true,
            false,
            false,
        ));
        assert!(!should_dock_hide(
            DockVisibility::Intelligent,
            dock_rect,
            &[overlapping_win],
            false,
            false,
            true,
        ));
        assert_eq!(dock_exclusive_thickness(44, DockVisibility::Intelligent), 0);

        // AutoHide: no exclusive zone, hides unless pointer at edge or inside dock.
        assert_eq!(dock_exclusive_thickness(44, DockVisibility::AutoHide), 0);
        assert!(should_dock_hide(
            DockVisibility::AutoHide,
            dock_rect,
            &[],
            false,
            false,
            false,
        ));
        assert!(!should_dock_hide(
            DockVisibility::AutoHide,
            dock_rect,
            &[],
            true,
            false,
            false,
        ));
        assert!(!should_dock_hide(
            DockVisibility::AutoHide,
            dock_rect,
            &[],
            false,
            true,
            false,
        ));
    }

    #[test]
    fn bounce_offset_stops_after_5s_and_software_dock_idles_at_zero_frames() {
        assert!(bounce_offset_px(Duration::from_millis(325), true) > 10.0);
        assert_eq!(bounce_offset_px(Duration::from_secs(5), true), 0.0);
        assert_eq!(bounce_offset_px(Duration::from_millis(325), false), 0.0);

        assert!(dock_accept_bounce_px(Duration::from_millis(75), true) > 3.0);
        assert_eq!(dock_accept_bounce_px(DOCK_ACCEPT_PULSE_DURATION, true), 0.0);
        assert_eq!(dock_accept_bounce_px(Duration::from_millis(75), false), 0.0);

        // Verify dock_icon_rect stays inside the output and orders icons monotonically.
        for pos in [DockPosition::Bottom, DockPosition::Left, DockPosition::Right] {
            let r0 = dock_icon_rect(1920.0, 1200.0, pos, 44, 7, 0);
            let r3 = dock_icon_rect(1920.0, 1200.0, pos, 44, 7, 3);
            assert_eq!(r0.w, 44.0);
            assert_eq!(r0.h, 44.0);
            match pos {
                DockPosition::Bottom => {
                    assert!(r3.x > r0.x);
                    assert!(r0.bottom() <= 1200.0);
                }
                DockPosition::Left => {
                    assert!(r3.y > r0.y);
                    assert!(r0.x >= 0.0 && r0.right() < 200.0);
                }
                DockPosition::Right => {
                    assert!(r3.y > r0.y);
                    assert!(r0.right() <= 1920.0 && r0.x > 1700.0);
                }
            }
        }

        let mut settings = Settings::default();
        settings.appearance.animations = false;
        let mut dock = DockLayer::new_software(1280, 800, 1.0, Path::new("/nonexistent"), &settings)
            .expect("create software dock");
        update_timers_and_animations();
        assert!(dock.render_software_if_needed().is_some());
        update_timers_and_animations();
        assert!(!dock.needs_redraw());
        assert!(!dock.has_active_animations());
        assert!(dock.render_software_if_needed().is_none());
    }

    #[test]
    fn dock_window_geometry_snaps_to_integers_and_covers_magnified_icons() {
        for (out_w, out_h) in [(1600.0_f32, 1000.0_f32), (1067.0, 667.0)] {
            for pos in [DockPosition::Bottom, DockPosition::Left, DockPosition::Right] {
                let (wr, hr) = dock_window_geometry(out_w, out_h, pos, 44, 7);
                assert_eq!(wr.x, wr.x.floor(), "win_x must be integer for {pos:?}");
                assert_eq!(wr.y, wr.y.floor(), "win_y must be integer for {pos:?}");
                assert_eq!(wr.w, wr.w.floor(), "win_w must be integer for {pos:?}");
                assert_eq!(wr.h, wr.h.floor(), "win_h must be integer for {pos:?}");
                assert!(wr.x >= 0.0 && wr.y >= 0.0);
                assert!(wr.right() <= out_w && wr.bottom() <= out_h);
                assert!(hr.x >= wr.x && hr.y >= wr.y);
                assert!(hr.right() <= wr.right() && hr.bottom() <= wr.bottom());
            }
        }
    }

    #[test]
    fn dock_pointer_hover_click_and_context_work_across_positions_and_scales() {
        for (out_w, out_h, scale) in [(1600u32, 1000u32, 1.0_f32), (1067, 667, 1.5)] {
            for pos in [DockPosition::Bottom, DockPosition::Left, DockPosition::Right] {
                let mut settings = Settings::default();
                settings.appearance.animations = false;
                settings.dock.position = pos;
                let mut dock = DockLayer::new_software(
                    out_w,
                    out_h,
                    scale,
                    Path::new("/nonexistent"),
                    &settings,
                )
                .expect("create software dock");
                update_timers_and_animations();
                let _ = dock.render_software_if_needed();

                let wr = dock.window_rect();
                let hr = dock.hit_rect();
                let icon = settings.dock.icon_size as f32;
                let gap = DOCK_GAP;
                let base_span = 7.0 * icon + 6.0 * gap;

                // Item 1 ("favor-files") and item 3 (the Terminal) rest centers.
                let (p1, p3, edge_p1) = match pos {
                    DockPosition::Bottom => {
                        let start_x = (wr.w - base_span) * 0.5;
                        let x1 = start_x + 1.0 * (icon + gap) + icon * 0.5;
                        let x3 = start_x + 3.0 * (icon + gap) + icon * 0.5;
                        let y_mid = wr.h - DOCK_EDGE_MARGIN - DOCK_PAD - 6.0 - icon * 0.5;
                        let y_edge = wr.h - 2.0;
                        ((x1, y_mid), (x3, y_mid), (x1, y_edge))
                    }
                    DockPosition::Left => {
                        let start_y = (wr.h - base_span) * 0.5;
                        let y1 = start_y + 1.0 * (icon + gap) + icon * 0.5;
                        let y3 = start_y + 3.0 * (icon + gap) + icon * 0.5;
                        let x_mid = DOCK_EDGE_MARGIN + DOCK_PAD + 6.0 + icon * 0.5;
                        let x_edge = 2.0;
                        ((x_mid, y1), (x_mid, y3), (x_edge, y1))
                    }
                    DockPosition::Right => {
                        let start_y = (wr.h - base_span) * 0.5;
                        let y1 = start_y + 1.0 * (icon + gap) + icon * 0.5;
                        let y3 = start_y + 3.0 * (icon + gap) + icon * 0.5;
                        let x_mid = wr.w - DOCK_EDGE_MARGIN - DOCK_PAD - 6.0 - icon * 0.5;
                        let x_edge = wr.w - 2.0;
                        ((x_mid, y1), (x_mid, y3), (x_edge, y1))
                    }
                };

                assert!(hr.contains(wr.x + p1.0, wr.y + p1.1), "p1 inside hit_rect for {pos:?}");
                assert!(
                    hr.contains(wr.x + edge_p1.0, wr.y + edge_p1.1),
                    "screen-edge point inside hit_rect for {pos:?}"
                );

                // Hover item 1, then move to item 3: hovered_app_id must update.
                dock.on_pointer_motion(p1.0, p1.1);
                assert_eq!(dock.hovered_app_id().as_deref(), Some("favor-files"));

                dock.on_pointer_motion(p3.0, p3.1);
                assert_eq!(
                    dock.hovered_app_id().as_deref(),
                    Some("favor-terminal")
                );

                // Screen-edge click (Fitts's law) over item 1 must still launch "favor-files".
                dock.on_pointer_motion(edge_p1.0, edge_p1.1);
                assert_eq!(dock.hovered_app_id().as_deref(), Some("favor-files"));
                dock.on_pointer_button(0x110, true);
                dock.on_pointer_button(0x110, false);
                assert_eq!(
                    dock.take_actions(),
                    vec![DockAction::Clicked("favor-files".to_string())]
                );

                // The wheel: a new window, on release and only over the icon.
                dock.on_pointer_button(0x112, true);
                assert!(dock.take_actions().is_empty(), "{pos:?}");
                dock.on_pointer_button(0x112, false);
                assert_eq!(dock.take_actions(), vec![DockAction::NewWindow("favor-files".to_string())], "{pos:?}");
                dock.on_pointer_button(0x112, true);
                dock.on_pointer_motion(p3.0, p3.1);
                dock.on_pointer_button(0x112, false);
                assert!(dock.take_actions().is_empty(), "let go over another icon at {pos:?}");
                dock.on_pointer_motion(edge_p1.0, edge_p1.1);

                // Right-click over item 1 opens context menu on release (not press) so the icon
                // does not keep pointer capture when the menu opens.
                dock.on_pointer_button(0x111, true);
                assert!(
                    dock.take_actions().is_empty(),
                    "RMB press must not open dock context menu before release"
                );
                dock.on_pointer_button(0x111, false);
                let rmb = dock.take_actions();
                assert!(
                    matches!(
                        rmb.as_slice(),
                        [DockAction::OpenContextMenu { id, .. }] if id == "favor-files"
                    ),
                    "expected RMB context menu for favor-files at {pos:?} scale={scale}, got {rmb:?}"
                );

                // Leaving dock clears hover state.
                dock.on_pointer_leave();
                assert_eq!(dock.hovered_app_id(), None);
            }
        }
    }

    #[test]
    fn pin_at_inserts_and_moves() {
        let mut v: Vec<String> = vec!["favor-launcher".into(), "favor-files".into(), "favor-store".into()];
        assert!(pin_at(&mut v, "firefox", 2));
        assert_eq!(v, vec!["favor-launcher", "favor-files", "firefox", "favor-store"]);
        assert!(pin_at(&mut v, "firefox", 99));
        assert_eq!(v.last().unwrap(), "firefox");
        assert!(!pin_at(&mut v, "firefox", 99), "same place: no change");
    }

    #[test]
    fn dock_drop_slot_at_computes_slot_across_positions_and_respects_launcher() {
        let (ow, oh, icon) = (1600.0_f32, 1000.0_f32, 48u32);
        let others = [0usize, 1, 2, 3];
        for pos in [DockPosition::Bottom, DockPosition::Left, DockPosition::Right] {
            // Far from dock -> None.
            assert_eq!(
                dock_drop_slot_at(ow * 0.5, oh * 0.5, ow, oh, pos, icon, 4, &others, true),
                None
            );

            let r0 = dock_icon_rect(ow, oh, pos, icon, 4, 0);
            let r1 = dock_icon_rect(ow, oh, pos, icon, 4, 1);
            let r2 = dock_icon_rect(ow, oh, pos, icon, 4, 2);
            let r3 = dock_icon_rect(ow, oh, pos, icon, 4, 3);
            let mid = |a: RectF, b: RectF| -> (f32, f32) {
                (
                    (a.x + a.w * 0.5 + b.x + b.w * 0.5) * 0.5,
                    (a.y + a.h * 0.5 + b.y + b.h * 0.5) * 0.5,
                )
            };

            // Before launcher stays clamped to slot 1 when launcher_first is true, or 0 otherwise.
            let before_0 = match pos {
                DockPosition::Bottom => (r0.x - 4.0, r0.y + r0.h * 0.5),
                DockPosition::Left | DockPosition::Right => (r0.x + r0.w * 0.5, r0.y - 4.0),
            };
            assert_eq!(
                dock_drop_slot_at(before_0.0, before_0.1, ow, oh, pos, icon, 4, &others, true),
                Some(1)
            );
            assert_eq!(
                dock_drop_slot_at(before_0.0, before_0.1, ow, oh, pos, icon, 4, &others, false),
                Some(0)
            );

            // Between 0 and 1 -> slot 1; between 1 and 2 -> slot 2; between 2 and 3 -> slot 3; past 3 -> slot 4.
            let (p1x, p1y) = mid(r0, r1);
            let (p2x, p2y) = mid(r1, r2);
            let (p3x, p3y) = mid(r2, r3);
            let after_3 = match pos {
                DockPosition::Bottom => (r3.right() + 4.0, r3.y + r3.h * 0.5),
                DockPosition::Left | DockPosition::Right => (r3.x + r3.w * 0.5, r3.bottom() + 4.0),
            };
            assert_eq!(dock_drop_slot_at(p1x, p1y, ow, oh, pos, icon, 4, &others, true), Some(1));
            assert_eq!(dock_drop_slot_at(p2x, p2y, ow, oh, pos, icon, 4, &others, true), Some(2));
            assert_eq!(dock_drop_slot_at(p3x, p3y, ow, oh, pos, icon, 4, &others, true), Some(3));
            assert_eq!(
                dock_drop_slot_at(after_3.0, after_3.1, ow, oh, pos, icon, 4, &others, true),
                Some(4)
            );
        }
    }

    #[test]
    fn drop_slot_animates_open_move_collapse_and_snaps_when_animations_off() {
        let mut settings = Settings::default();
        settings.appearance.animations = true;
        settings.dock.pinned = vec![
            "favor-launcher".into(),
            "favor-files".into(),
            "favor-store".into(),
            "favor-settings".into(),
        ];
        let mut dock = DockLayer::new_software(1280, 800, 1.0, Path::new("/nonexistent"), &settings)
            .expect("create software dock");
        let base_count = dock.items().len();
        assert_eq!(base_count, 4);

        // 1. Hover new app at slot 2 -> placeholder enters with spring animation.
        let t0 = Duration::from_secs(10);
        dock.set_drop_target(Some(2), Some("firefox"), t0);
        assert_eq!(dock.active_drop_slot(), Some(2));
        assert!(dock.is_bouncing(), "drop slot appear must animate");
        let ph = dock
            .display_slots()
            .iter()
            .find(|d| is_drop_placeholder_id(&d.item.id))
            .expect("placeholder present in display");
        assert_eq!(ph.entering, Some(t0));
        assert!(ph.leaving.is_none());
        let mid = ph.look(t0 + Duration::from_millis(160));
        assert!(mid.shrink > 0.0 && mid.shrink < 0.5, "mid shrink {}", mid.shrink);

        // 2. Move to slot 3 -> old placeholder leaves smoothly while new one enters.
        let t1 = t0 + Duration::from_millis(160);
        dock.set_drop_target(Some(3), Some("firefox"), t1);
        let leaving_ph = dock
            .display_slots()
            .iter()
            .filter(|d| is_drop_placeholder_id(&d.item.id) && d.leaving.is_some())
            .count();
        let entering_ph = dock
            .display_slots()
            .iter()
            .filter(|d| is_drop_placeholder_id(&d.item.id) && d.entering.is_some() && d.leaving.is_none())
            .count();
        assert_eq!(leaving_ph, 1);
        assert_eq!(entering_ph, 1);

        // 3. Leave dock -> active placeholder collapses smoothly and disappears after DOCK_VANISH.
        let t2 = t1 + Duration::from_millis(400);
        dock.tick_bounce(t2);
        dock.set_drop_target(None, None, t2);
        assert!(
            dock.display_slots()
                .iter()
                .any(|d| is_drop_placeholder_id(&d.item.id) && d.leaving.is_some()),
            "placeholder should collapse smoothly on leave"
        );
        let t3 = t2 + DOCK_VANISH + Duration::from_millis(50);
        assert!(!dock.tick_bounce(t3));
        assert!(dock
            .display_slots()
            .iter()
            .all(|d| !is_ephemeral_slot_id(&d.item.id)));

        // 4. Existing pinned app ("favor-files") dragged to slot 3 -> moves instead of adding "+".
        let t4 = t3 + Duration::from_secs(1);
        dock.set_drop_target(Some(3), Some("favor-files"), t4);
        assert!(
            dock.display_slots()
                .iter()
                .all(|d| !is_drop_placeholder_id(&d.item.id)),
            "pinned app drag should move its own icon, not add an empty placeholder"
        );
        let target_ids: Vec<&str> = dock.items().iter().map(|it| it.id.as_str()).collect();
        assert_eq!(
            target_ids,
            ["favor-launcher", "favor-store", "favor-settings", "favor-files"]
        );
        assert!(
            dock.display_slots()
                .iter()
                .any(|d| is_drop_spacer_id(&d.item.id) && d.leaving.is_some()),
            "old position should close smoothly via invisible spacer"
        );

        // 5. Animations OFF -> drop slot opens and closes immediately with zero animation,
        // and renders cleanly in both dark and light themes with a wider glass pill.
        settings.appearance.animations = false;
        dock.apply_settings(&settings);
        let t5 = t4 + Duration::from_secs(1);
        dock.set_drop_target(None, None, t5);
        let rest_w = dock.window_rect().w;
        dock.set_drop_target(Some(2), Some("firefox"), t5);
        assert!(!dock.is_bouncing());
        assert_eq!(dock.display_slots().len(), base_count + 1);
        assert!(dock.display_slots().iter().all(|d| d.entering.is_none() && d.leaving.is_none()));
        assert!(
            dock.window_rect().w > rest_w,
            "dock pill should widen when drop slot is open"
        );
        let dark_frame = dock.render_software_if_needed().expect("dark drop-slot frame");
        assert!(dark_frame.rgba.chunks_exact(4).any(|px| px[3] > 0));

        settings.appearance.dark = false;
        dock.apply_settings(&settings);
        let light_frame = dock.render_software_if_needed().expect("light drop-slot frame");
        assert!(light_frame.rgba.chunks_exact(4).any(|px| px[3] > 0));

        dock.set_drop_target(None, None, t5 + Duration::from_millis(10));
        assert_eq!(dock.display_slots().len(), base_count);
        assert_eq!(dock.window_rect().w, rest_w);
    }
}

#[cfg(test)]
mod unpinned_order_tests {
    use super::*;

    fn win(id: u64, app: &str, focused: bool) -> WindowSummary {
        WindowSummary { id, app_id: app.into(), title: app.into(), workspace: 1, minimized: false, focused, urgent: false }
    }

    #[test]
    fn focusing_does_not_reorder_unpinned_apps() {
        // Stacking order puts the focused window last; the dock keeps opening order.
        let a = resolve_dock_items(&[], &[], &[win(1, "alpha", false), win(2, "beta", false)], |s| s.to_string());
        let b = resolve_dock_items(&[], &[], &[win(2, "beta", false), win(1, "alpha", true)], |s| s.to_string());
        let ids = |v: &[DockItemState]| v.iter().map(|i| i.id.clone()).collect::<Vec<_>>();
        assert_eq!(ids(&a), vec!["alpha", "beta"]);
        assert_eq!(ids(&b), vec!["alpha", "beta"]);
    }
}

#[cfg(test)]
mod glass_span_tests {
    use super::*;

    #[test]
    fn glass_grows_around_its_centre_with_magnified_icons() {
        let rest = RectF::new(700.0, 1100.0, 400.0, 78.0);
        let g = glass_rect_with_span(rest, DockPosition::Bottom, 480.0);
        assert_eq!((g.x, g.y, g.w, g.h), (660.0, 1100.0, 480.0, 78.0));
        let side = RectF::new(8.0, 300.0, 78.0, 400.0);
        let g = glass_rect_with_span(side, DockPosition::Left, 440.0);
        assert_eq!((g.x, g.y, g.w, g.h), (8.0, 280.0, 78.0, 440.0));
        let g = glass_rect_with_span(rest, DockPosition::Bottom, 0.0);
        assert_eq!((g.x, g.w), (700.0, 400.0));
    }
}

#[cfg(test)]
mod long_dock_tests {
    use super::*;
    use crate::platform::update_timers_and_animations;

    fn win(id: u64, app: &str, focused: bool) -> WindowSummary {
        WindowSummary { id, app_id: app.into(), title: app.into(), workspace: 1, minimized: false, focused, urgent: false }
    }

    fn long_dock(w: u32, h: u32, change: impl Fn(&mut Settings)) -> DockLayer {
        let mut settings = Settings::default();
        settings.appearance.animations = false;
        settings.dock.pinned = [LAUNCHER_APP_ID, "favor-files", "favor-settings", "favor-monitor"].map(String::from).to_vec();
        change(&mut settings);
        let mut dock = DockLayer::new_software(w, h, 1.0, Path::new("/nonexistent"), &settings).expect("dock");
        let wins: Vec<WindowSummary> = (0..20u64).map(|i| win(i + 1, &format!("program{i}"), false)).collect();
        dock.sync_windows(&wins, Duration::from_millis(1));
        settle(&mut dock);
        dock
    }

    fn settle(dock: &mut DockLayer) {
        let mut ms = 10;
        while dock.tick_bounce(Duration::from_millis(ms)) {
            ms += 8;
            assert!(ms < 20_000);
        }
        update_timers_and_animations();
        let _ = dock.render_software_if_needed();
    }

    /// The icon at the output's point, as the picture has it.
    fn pointed(dock: &mut DockLayer, r: RectF) -> Option<String> {
        let w = dock.window_rect();
        dock.on_pointer_motion(r.x + r.w * 0.5 - w.x, r.y + r.h * 0.5 - w.y);
        let id = dock.hovered_app_id();
        dock.on_pointer_leave();
        id
    }

    #[test]
    fn a_full_dock_keeps_every_icon_and_scrolls_to_it() {
        for pos in [DockPosition::Bottom, DockPosition::Left, DockPosition::Right] {
            for (panel, status) in [(false, false), (false, true), (true, false), (true, true)] {
                if panel && pos != DockPosition::Bottom {
                    continue;
                }
                let what = format!("{pos:?} panel {panel} status {status}");
                let mut dock = long_dock(700, 700, |s| {
                    s.dock.position = pos;
                    s.dock.style = if panel { DockStyle::Panel } else { DockStyle::Floating };
                });
                dock.set_status_area(status);
                if status {
                    dock.status_span = dock.component.get_status_span();
                    dock.panel_status = dock.component.get_panel_status();
                    dock.recompute_geometry();
                }
                let n = dock.items().len();
                assert!(n >= 23, "{what}: {n}");
                assert!(dock.overfull(), "{what}");
                let g = dock.glass_rect();
                assert!(g.x >= 0.0 && g.y >= 0.0 && g.x + g.w <= 700.0 && g.y + g.h <= 700.0, "{what}: {g:?}");
                // A new program came into view; back to the start.
                assert!(dock.is_seen(n - 1), "{what}");
                dock.on_wheel(-100.0, 0.0);
                settle(&mut dock);
                assert_eq!(dock.scroll.at(), 0.0, "{what}");
                assert!(dock.is_seen(1) && !dock.is_seen(n - 1), "{what}");
                for turns in [0.0, 2.0, 1.0, 100.0] {
                    dock.on_wheel(turns, 0.0);
                    settle(&mut dock);
                    let rects = dock.icon_rects();
                    assert!(rects.len() >= 3 && rects.len() < n, "{what}");
                    assert_eq!(rects[0].0, LAUNCHER_APP_ID, "{what}");
                    // The picture and the numbers agree; the outermost ones may be half gone.
                    for (id, r) in &rects[..rects.len() - 1] {
                        let i = dock.items().iter().position(|it| it.id == *id).unwrap();
                        let (icon, gap) = dock.slot();
                        let mid = (i as f32 + 0.5) * (icon + gap) - dock.scroll.at();
                        if i == 0 || (mid - dock.lead() > icon * 0.6 && dock.view - mid > icon * 0.6) {
                            assert_eq!(pointed(&mut dock, *r).as_deref(), Some(id.as_str()), "{what} scrolled {}", dock.scroll.at());
                        }
                    }
                }
                assert!(dock.is_seen(n - 1) && !dock.is_seen(1), "{what}");
                // A window put away to a hidden icon goes to the end of the dock.
                let hidden = dock.icon_rect_in_view(1);
                assert!(hidden.x >= g.x && hidden.y >= g.y, "{what}: {hidden:?}");
            }
        }
    }

    #[test]
    fn a_dock_with_room_does_not_take_the_wheel() {
        let mut dock = long_dock(3840, 1200, |_| {});
        assert!(!dock.overfull());
        assert!(!dock.on_wheel(1.0, 0.0));
        dock.pan_begin(500.0, 10.0, 0);
        dock.pan_to(300.0, 10.0, 10);
        dock.pan_end(10, true);
        settle(&mut dock);
        assert_eq!(dock.scroll.at(), 0.0);
    }

    #[test]
    fn a_finger_that_pulls_the_icons_starts_and_lights_none() {
        let mut dock = long_dock(432, 960, |_| {});
        let (g, w) = (dock.glass_rect(), dock.window_rect());
        let (x, y) = (g.x + g.w * 0.6, g.y + g.h * 0.5);
        let before = dock.scroll.at();
        dock.on_pointer_motion(x - w.x, y - w.y);
        dock.on_pointer_button(0x110, true);
        dock.on_pointer_leave();
        dock.on_pointer_button(0x110, false);
        dock.pan_begin(x, y, 0);
        for i in 1..=10u32 {
            dock.pan_to(x + i as f32 * 12.0, y, i * 10);
        }
        dock.pan_end(105, true);
        settle(&mut dock);
        assert!(dock.scroll.at() < before);
        assert!(dock.component.get_hovered_app_id().is_empty());
        assert_eq!(dock.take_actions(), vec![]);
    }

    #[test]
    fn the_active_program_comes_into_view() {
        let mut dock = long_dock(432, 960, |_| {});
        let wins = |on: u64| (0..20u64).map(|i| win(i + 1, &format!("program{i}"), i == on)).collect::<Vec<_>>();
        for on in [0, 19, 10] {
            dock.sync_windows(&wins(on), Duration::from_millis(1));
            settle(&mut dock);
            let i = dock.items().iter().position(|it| it.focused).unwrap();
            assert!(dock.is_seen(i), "{on}");
        }
        // The person scrolled away: the same program does not pull it back.
        dock.on_wheel(-100.0, 0.0);
        settle(&mut dock);
        dock.sync_windows(&wins(10), Duration::from_millis(2));
        settle(&mut dock);
        assert_eq!(dock.scroll.at(), 0.0);
    }

    #[test]
    fn an_icon_carried_to_the_end_scrolls_the_dock() {
        let mut dock = long_dock(432, 960, |_| {});
        dock.on_wheel(-100.0, 0.0);
        settle(&mut dock);
        let g = dock.glass_rect();
        let y = g.y + g.h * 0.5;
        dock.carry_at(Some((g.x + g.w * 0.5, y)));
        assert!(!dock.is_scrolling());
        dock.carry_at(Some((g.x + g.w - 8.0, y)));
        assert!(dock.is_scrolling());
        for i in 0..20u64 {
            dock.tick_bounce(Duration::from_millis(1000 + i * 16));
        }
        assert!(dock.scroll.at() > 20.0);
        dock.set_drop_target(None, None, Duration::from_millis(3000));
        dock.carry_at(None);
        settle(&mut dock);
        assert!(!dock.is_scrolling());
    }

    /// `FAVOR_PREVIEW_DIR=… cargo test … long_dock_frames -- --ignored`: a full dock, to look at.
    #[test]
    #[ignore]
    fn long_dock_frames() {
        let dir = PathBuf::from(std::env::var("FAVOR_PREVIEW_DIR").expect("FAVOR_PREVIEW_DIR"));
        let ids = ["favor-files", "favor-settings", "favor-monitor", "favor-store", "favor-terminal", "favor-firewall", "favor-camera", "favor-text", "favor-calc", "favor-photos"];
        for (name, w, h, pos, panel, status, dark) in [
            ("phone", 432u32, 960u32, DockPosition::Bottom, false, false, true),
            ("light", 432, 960, DockPosition::Bottom, false, false, false),
            ("status", 760, 600, DockPosition::Bottom, false, true, true),
            ("panel", 760, 600, DockPosition::Bottom, true, true, true),
            ("left", 760, 600, DockPosition::Left, false, false, true),
            ("right", 760, 600, DockPosition::Right, false, true, false),
        ] {
            let mut dock = long_dock(w, h, |s| {
                s.dock.position = pos;
                s.dock.style = if panel { DockStyle::Panel } else { DockStyle::Floating };
                s.appearance.dark = dark;
            });
            let wins: Vec<WindowSummary> = (0..20).map(|i| win(i + 1, &if i < 10 { ids[i as usize].to_string() } else { format!("program{i}") }, i == 4)).collect();
            dock.sync_windows(&wins, Duration::from_millis(1));
            dock.set_status_area(status);
            if status {
                dock.status_span = dock.component.get_status_span();
                dock.panel_status = dock.component.get_panel_status();
                dock.recompute_geometry();
            }
            for (step, turns, point) in [("a-start", -100.0, false), ("b-middle", 2.3, false), ("c-pointer", 0.0, true), ("d-end", 100.0, false)] {
                dock.on_wheel(turns, 0.0);
                if point {
                    let (g, o) = (dock.glass_rect(), dock.window_rect());
                    dock.on_pointer_motion(g.x + g.w * 0.5 - o.x, g.y + g.h * 0.5 - o.y);
                } else {
                    dock.on_pointer_leave();
                }
                settle(&mut dock);
                for _ in 0..40 {
                    std::thread::sleep(Duration::from_millis(8));
                    update_timers_and_animations();
                    let _ = dock.render_software_if_needed();
                }
                dock.force_redraw();
                let f = dock.render_software_if_needed().expect("frame");
                let mut img = image::RgbaImage::from_raw(f.width, f.height, f.rgba.to_vec()).unwrap();
                let bg = if dark { [40u32, 60, 100] } else { [150, 180, 220] };
                for p in img.pixels_mut() {
                    let a = u32::from(p.0[3]);
                    for c in 0..3 {
                        p.0[c] = (u32::from(p.0[c]) + bg[c] * (255 - a) / 255).min(255) as u8;
                    }
                    p.0[3] = 255;
                }
                img.save(dir.join(format!("{name}-{step}.png"))).unwrap();
            }
        }
    }
}
