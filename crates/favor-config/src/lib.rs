//! FavorOS system settings.
//!
//! One TOML file (`<root>/system/favor.toml`, root = `$FAVOR_ROOT` or `/var/lib/favoros`) shared by
//! the compositor, the built-in shell and the apps. Every field has a default, unknown keys are
//! ignored, so old files keep loading after upgrades. Writers save atomically (temp + rename);
//! readers poll [`Watcher::changed`] (one `stat` per call).

use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::time::SystemTime;

pub mod admin;
pub mod adreno;
pub mod always_on;
pub mod wake;
pub mod arch;
pub mod automount;
pub mod away;
pub mod base64;
pub mod captions;
pub mod devices;
pub mod board;
pub mod flathub;
pub mod open_request;
pub mod opened;
pub mod program_keys;
pub mod cpu_tuning;
pub mod power_tuning;
pub mod privacy;
pub mod profiles;
pub mod text_cursor;
pub mod gpu;
pub mod dock_parts;
pub mod quick;
pub mod i18n;
pub mod layout_shortcut;
pub mod link;
pub mod services;
pub mod sizes;
pub mod sock;
pub mod sound;
pub mod sound_fx;
pub mod sun;
pub mod sync;
pub mod note_log;
pub mod players;
pub mod tablet;
pub mod touch;
pub mod users;
pub mod versions;
pub mod vision;

pub use layout_shortcut::{LayoutSwitchShortcut, DEFAULT_LAYOUT_SWITCH, PRESET_LAYOUT_SWITCHES};
pub use tablet::{
    compute_calibration_from_4_points, tablet_label, default_quick_menu_items, default_ring_modes,
    normalize_tablet_name, parse_key_combo_evdev, parse_tablet_action, Tablet, TabletAction,
    TabletAppOverride, TabletProfile, TabletQuickItem, TabletRingMode, IDENTITY_CALIBRATION,
};

/// Root of the persistent FavorOS data (`C:` drive and system settings).
pub fn favor_root() -> PathBuf {
    std::env::var_os("FAVOR_ROOT")
        .map(PathBuf::from)
        .unwrap_or_else(|| PathBuf::from("/var/lib/favoros"))
}

/// uid of the desktop account: the person's own Linux login (e.g. `alex`), which runs
/// third-party programs (Linux packages, Flatpak, Windows programs). FavorOS itself is root.
pub const SESSION_UID: u32 = 1000;

/// `XDG_DATA_DIRS` of every program in the session: Flatpak's exported apps first, so links
/// and file types that Flatpak apps open (`tg://` in Telegram, `discord://`) are found by GIO,
/// browsers and the portal alike.
pub const DATA_DIRS: &str = "/var/lib/favoros/flatpak/exports/share:/usr/local/share:/usr/share";

/// The desktop account from /etc/passwd: (login, uid, gid, home). It is the person the
/// session belongs to (`system/session-user`, see [`users`]), else the installer's (uid 1000).
pub fn session_account() -> Option<(String, u32, u32, String)> {
    // A remote desktop session runs as its own user (`FAVOR_SESSION_USER`, set by the remote
    // session manager for that session's compositor and inherited by its programs).
    let login = std::env::var("FAVOR_SESSION_USER")
        .ok()
        .filter(|l| !l.is_empty())
        .or_else(|| users::session_login(&favor_root()));
    session_account_for(Path::new("/etc/passwd"), login.as_deref())
}

pub fn session_account_in(passwd: &Path) -> Option<(String, u32, u32, String)> {
    session_account_for(passwd, None)
}

/// Creates a folder in the desktop user's home with everything above it that is missing. Made by
/// root, each new folder goes to the user: one left with root on the way locks out their programs.
pub fn create_user_dir(dir: &Path) -> std::io::Result<()> {
    // SAFETY: geteuid() has no preconditions.
    let root = unsafe { libc::geteuid() } == 0;
    let owner = if root { session_account().map(|(_, uid, gid, _)| (uid, gid)) } else { None };
    create_dir_for(dir, owner)
}

fn create_dir_for(dir: &Path, owner: Option<(u32, u32)>) -> std::io::Result<()> {
    if dir.is_dir() {
        return Ok(());
    }
    if let Some(up) = dir.parent().filter(|p| !p.as_os_str().is_empty()) {
        create_dir_for(up, owner)?;
    }
    match std::fs::create_dir(dir) {
        Ok(()) => match owner {
            Some((uid, gid)) => std::os::unix::fs::lchown(dir, Some(uid), Some(gid)),
            None => Ok(()),
        },
        Err(_) if dir.is_dir() => Ok(()),
        Err(e) => Err(e),
    }
}

/// `login` (an account with uid ≥ 1000), or the uid-1000 account.
pub fn session_account_for(passwd: &Path, login: Option<&str>) -> Option<(String, u32, u32, String)> {
    let text = std::fs::read_to_string(passwd).ok()?;
    let parse = |l: &str| -> Option<(String, u32, u32, String)> {
        let f: Vec<&str> = l.split(':').collect();
        let uid: u32 = f.get(2)?.parse().ok()?;
        Some((f[0].to_string(), uid, f.get(3)?.parse().ok()?, f.get(5)?.to_string()))
    };
    if let Some(login) = login {
        if let Some(a) = text.lines().filter_map(parse).find(|a| a.0 == login && a.1 >= SESSION_UID) {
            return Some(a);
        }
    }
    text.lines().filter_map(parse).find(|a| a.1 == SESSION_UID)
}

/// Path of the settings file under `root`: the session person's own file once it exists,
/// else the shared one (`system/favor.toml`, the starting point for everyone).
pub fn settings_path(root: &Path) -> PathBuf {
    match user_settings_path(root) {
        Some(p) if p.exists() => p,
        _ => root.join("system").join("favor.toml"),
    }
}

/// Where the session person's settings are saved: `system/favor-user-<login>.toml`.
/// Only for the real data root (tests and tools on another root keep the shared file).
pub fn user_settings_path(root: &Path) -> Option<PathBuf> {
    if root != favor_root() {
        return None;
    }
    let login = session_account()?.0;
    let safe = users::safe_path_component(&login);
    (!safe.is_empty()).then(|| root.join("system").join(format!("favor-user-{safe}.toml")))
}

/// Path the settings are written to (the person's own file when there is a session person).
fn settings_write_path(root: &Path) -> PathBuf {
    user_settings_path(root).unwrap_or_else(|| root.join("system").join("favor.toml"))
}

/// Home directory of the active desktop user (prefers `$HOME` unless it is `/root`
/// and a desktop account exists in `/etc/passwd`).
pub fn user_home() -> PathBuf {
    if let Some(home) = std::env::var_os("HOME").filter(|h| !h.is_empty()) {
        let p = PathBuf::from(&home);
        if p != Path::new("/root") {
            return p;
        }
        if let Some((_, _, _, acct_home)) = session_account() {
            if !acct_home.is_empty() && acct_home != "/root" {
                return PathBuf::from(acct_home);
            }
        }
        return p;
    }
    if let Some((_, _, _, acct_home)) = session_account() {
        if !acct_home.is_empty() {
            return PathBuf::from(acct_home);
        }
    }
    PathBuf::from("/root")
}

/// User XDG data directory (`~/.local/share`).
pub fn user_data_dir() -> PathBuf {
    if let Some(xdg) = std::env::var_os("XDG_DATA_HOME").filter(|v| !v.is_empty()) {
        let p = PathBuf::from(xdg);
        if !p.starts_with("/root") {
            return p;
        }
    }
    user_home().join(".local/share")
}

/// Directory storing user-selected custom icon copies (`~/.local/share/icons/favor-custom`).
pub fn custom_icons_dir() -> PathBuf {
    user_data_dir().join("icons").join("favor-custom")
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Default)]
#[serde(rename_all = "snake_case")]
pub enum Accent {
    #[default]
    Ocean,
    Violet,
    Emerald,
    Coral,
    Amber,
    Graphite,
    Black,
}

impl Accent {
    pub const ALL: [Accent; 7] = [
        Accent::Ocean,
        Accent::Violet,
        Accent::Emerald,
        Accent::Coral,
        Accent::Amber,
        Accent::Graphite,
        Accent::Black,
    ];

    /// Main accent colour as 0xRRGGBB.
    pub fn rgb(self) -> u32 {
        match self {
            Accent::Ocean => 0x38BDF8,
            Accent::Violet => 0xA78BFA,
            Accent::Emerald => 0x34D399,
            Accent::Coral => 0xFB7185,
            Accent::Amber => 0xFBBF24,
            Accent::Graphite => 0x94A3B8,
            Accent::Black => 0x0E1014,
        }
    }

    /// The colour of light effects (glows, rings, selection): black gives a silver light.
    pub fn glow_rgb(self) -> u32 {
        self.wallpaper_rgb()
    }

    /// The colour live wallpapers are tinted with: black gives them a silver, monochrome light
    /// (a black tint would put them out).
    pub fn wallpaper_rgb(self) -> u32 {
        match self {
            Accent::Black => 0xCBD2DC,
            a => a.rgb(),
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Default)]
#[serde(rename_all = "snake_case")]
pub enum LiveWallpaper {
    #[default]
    // "ribbons" was removed; a saved choice of it opens Aurora.
    #[serde(alias = "ribbons")]
    Aurora,
    Waves,
    Particles,
    Folds,
    Hills,
    Petals,
    Prism,
    Bloom,
    Dunes,
    Horizon,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Default)]
#[serde(rename_all = "snake_case")]
pub enum WallpaperFit {
    #[default]
    Cover,
    Contain,
    Center,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Default)]
#[serde(rename_all = "snake_case")]
pub enum WallpaperFps {
    /// Power-saving ~30 fps (2 vblanks at 60 Hz, 4 at 120 Hz, 5 at 144 Hz).
    #[default]
    Eco,
    /// Full display refresh rate (every vblank).
    Smooth,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Default)]
#[serde(rename_all = "snake_case")]
pub enum MinimizeStyle {
    /// macOS-style curved funnel deformation into the dock icon (GLES, falls back to scale on Pixman).
    #[default]
    Genie,
    /// Uniform scale + fade toward the dock icon.
    Scale,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct Appearance {
    pub dark: bool,
    /// Light by day, dark after sunset (`dark` then follows the sun at the time zone's city).
    pub auto_theme: bool,
    pub accent: Accent,
    pub wallpaper: LiveWallpaper,
    /// Custom image; empty = use `wallpaper`.
    pub wallpaper_image: String,
    pub wallpaper_fit: WallpaperFit,
    /// Animate the live wallpaper (otherwise a still frame).
    pub animate_wallpaper: bool,
    /// Frame rate mode for animated live wallpapers (`eco` = 30 fps, `smooth` = display rate).
    pub wallpaper_fps: WallpaperFps,
    /// Live shader wallpaper gently reacts to system audio playback (GPU only).
    pub wallpaper_audio_reactive: bool,
    /// The reaction was switched on once when it became the default (users may turn it off).
    /// Missing in older configs (read as `false`), so they get it switched on once.
    #[serde(default)]
    pub wallpaper_audio_default_applied: bool,
    /// Window open/close/minimize and shell animations.
    pub animations: bool,
    /// Window minimize/unminimize animation style (`genie` or `scale`).
    pub minimize_style: MinimizeStyle,
    /// Blur behind panels and menus (GPU only).
    pub blur: bool,
    /// UI scale in percent (100, 125, 150, 175, 200).
    pub scale_percent: u32,
    /// Effects (animations, moving wallpaper, blur) were turned off automatically because the
    /// computer has no graphics acceleration; they come back by themselves when it has.
    pub effects_auto_off: bool,
    /// Frosted-glass app windows: 0 none (opaque), 1 light, 2 strong. The compositor draws the
    /// blurred wallpaper under translucent FavorOS app windows (GPU and `blur` only).
    pub window_transparency: u8,
}

/// Highest `Appearance::window_transparency` level.
pub const WINDOW_TRANSPARENCY_MAX: u8 = 2;

/// Opacity of an app window's background for a transparency level (clamped to
/// `0..=WINDOW_TRANSPARENCY_MAX`). Light windows need more body than dark ones: dark text over a
/// bright wallpaper loses contrast sooner than light text over a dimmed one.
pub fn window_bg_opacity(level: u8, dark: bool) -> f32 {
    match (level.min(WINDOW_TRANSPARENCY_MAX), dark) {
        (0, _) => 1.0,
        (1, true) => 0.72,
        (1, false) => 0.84,
        (_, true) => 0.45,
        (_, false) => 0.66,
    }
}

impl Appearance {
    /// Transparency level that is actually in effect: none without blur or when effects were
    /// switched off for lack of graphics acceleration (an unblurred see-through window is
    /// unreadable).
    pub fn effective_window_transparency(&self) -> u8 {
        if !self.blur || self.effects_auto_off {
            0
        } else {
            self.window_transparency.min(WINDOW_TRANSPARENCY_MAX)
        }
    }

    /// True when audio-reactive live wallpaper effects are actually active: enabled by the user,
    /// animated live wallpaper is selected (no custom static picture), and hardware effects are on.
    pub fn effective_wallpaper_audio_reactive(&self) -> bool {
        self.wallpaper_audio_reactive
            && self.animate_wallpaper
            && !self.effects_auto_off
            && self.wallpaper_image.trim().is_empty()
    }
}

/// True when a hardware GPU driver (amdgpu, i915, nouveau, nvidia, …) drives a render node, or a
/// virtual GPU with 3D enabled (VMware SVGA with «Accelerate 3D graphics», virtio-gpu with virgl).
/// Without one everything is drawn by the processor (llvmpipe / software).
pub fn hardware_acceleration() -> bool {
    let Ok(rd) = std::fs::read_dir("/sys/class/drm") else { return false };
    rd.flatten()
        .filter(|e| e.file_name().to_string_lossy().starts_with("renderD"))
        .any(|e| {
            let Some(drv) = std::fs::read_link(e.path().join("device/driver")).ok() else { return false };
            let drv = drv.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default();
            let node = std::path::Path::new("/dev/dri").join(e.file_name());
            driver_accelerated(&drv, || virtual_gpu_has_3d(&drv, &node))
        })
}

/// Whether render-node driver `drv` draws with a GPU; `has_3d` asks a virtual GPU whether its
/// 3D engine is on (`None`: could not ask).
fn driver_accelerated(drv: &str, has_3d: impl FnOnce() -> Option<bool>) -> bool {
    const HW: [&str; 14] =
        ["amdgpu", "radeon", "i915", "xe", "nouveau", "nvidia", "msm", "panfrost", "panthor", "lima", "v3d", "etnaviv", "asahi", "powervr"];
    // Snapdragon: the node belongs to the display part, named after its generation (msm_dpu, msm_mdp).
    if HW.contains(&drv) || drv.starts_with("msm_") || drv.starts_with("msm-") {
        return true;
    }
    match drv {
        // VMware enables 3D by default; a node we may not open is taken as accelerated.
        "vmwgfx" => has_3d().unwrap_or(true),
        // virtio-gpu is mostly used without virgl: unknown means software.
        "virtio_gpu" => has_3d().unwrap_or(false),
        _ => false,
    }
}

/// Asks the kernel driver of a virtual GPU whether 3D is available (DRM getparam ioctls).
fn virtual_gpu_has_3d(drv: &str, node: &std::path::Path) -> Option<bool> {
    use std::os::fd::AsRawFd;
    // _IOWR('d', DRM_COMMAND_BASE + nr, 16 bytes)
    const fn iowr16(nr: u64) -> u64 {
        (3 << 30) | (16 << 16) | ((b'd' as u64) << 8) | (0x40 + nr)
    }
    let file = std::fs::File::open(node).ok()?;
    let fd = file.as_raw_fd();
    match drv {
        "vmwgfx" => {
            // struct drm_vmw_getparam_arg { u64 value; u32 param; u32 pad; }, DRM_VMW_PARAM_3D = 2
            let mut arg = [0u64; 2];
            arg[1] = 2;
            // SAFETY: `arg` is a valid 16-byte buffer matching the ioctl's argument size.
            let r = unsafe { libc::ioctl(fd, iowr16(0) as _, arg.as_mut_ptr()) };
            (r == 0).then_some(arg[0] != 0)
        }
        "virtio_gpu" => {
            // struct drm_virtgpu_getparam { u64 param; u64 value (pointer to int) }, 3D_FEATURES = 1
            let mut value: libc::c_int = 0;
            let mut arg = [1u64, std::ptr::addr_of_mut!(value) as u64];
            // SAFETY: `arg` is 16 bytes; `value` outlives the call the kernel writes it in.
            let r = unsafe { libc::ioctl(fd, iowr16(3) as _, arg.as_mut_ptr()) };
            (r == 0).then_some(value != 0)
        }
        _ => None,
    }
}

#[cfg(test)]
mod accel_tests {
    use super::driver_accelerated;

    #[test]
    fn hardware_and_virtual_gpus() {
        assert!(driver_accelerated("i915", || None));
        assert!(driver_accelerated("msm", || None));
        assert!(driver_accelerated("msm_dpu", || None));
        assert!(driver_accelerated("vmwgfx", || Some(true)));
        assert!(!driver_accelerated("vmwgfx", || Some(false)));
        assert!(driver_accelerated("vmwgfx", || None));
        assert!(driver_accelerated("virtio_gpu", || Some(true)));
        assert!(!driver_accelerated("virtio_gpu", || None));
        assert!(!driver_accelerated("simpledrm", || Some(true)));
        assert!(!driver_accelerated("bochs-drm", || None));
    }
}

impl Appearance {
    /// Matches the effects to the hardware: off without graphics acceleration (remembered as
    /// automatic), back on when acceleration appears. A manual choice in Settings is kept.
    /// Returns true when something changed.
    pub fn fit_effects_to_hardware(&mut self, accelerated: bool) -> bool {
        if !accelerated && !self.effects_auto_off {
            self.effects_auto_off = true;
            self.animations = false;
            self.animate_wallpaper = false;
            self.blur = false;
            true
        } else if accelerated && self.effects_auto_off {
            self.effects_auto_off = false;
            self.animations = true;
            self.blur = true;
            self.animate_wallpaper = true;
            true
        } else {
            false
        }
    }
}

impl Default for Appearance {
    fn default() -> Self {
        Self {
            dark: true,
            auto_theme: false,
            accent: Accent::Ocean,
            wallpaper: LiveWallpaper::Aurora,
            wallpaper_image: String::new(),
            wallpaper_fit: WallpaperFit::Cover,
            // All effects on by default; computers without 3D acceleration get them switched off at
            // the first start (fit_effects_to_hardware).
            animate_wallpaper: true,
            wallpaper_fps: WallpaperFps::Eco,
            wallpaper_audio_reactive: true,
            wallpaper_audio_default_applied: true,
            animations: true,
            minimize_style: MinimizeStyle::Genie,
            blur: true,
            scale_percent: 100,
            effects_auto_off: false,
            window_transparency: 1,
        }
    }
}

/// The menu of programs: «Простор» fills the screen over a blurred wallpaper, «Компакт» is a
/// card above the dock with windows still in sight (the windows overview stays full screen).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Default)]
#[serde(rename_all = "snake_case")]
pub enum MenuStyle {
    #[default]
    Spacious,
    Compact,
}

/// How the dock looks: «Парящий» (a glass pill with magnified icons) or «Панель» (a thin bar
/// along the bottom edge, icons in the middle in tiles; on the left and right sides the dock
/// stays floating).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Default)]
#[serde(rename_all = "snake_case")]
pub enum DockStyle {
    #[default]
    Floating,
    Panel,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Default)]
#[serde(rename_all = "snake_case")]
pub enum DockPosition {
    #[default]
    Bottom,
    Left,
    Right,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Default)]
#[serde(rename_all = "snake_case")]
pub enum DockVisibility {
    /// Always shown, windows avoid it.
    #[default]
    Always,
    /// Hides when a window overlaps it.
    Intelligent,
    /// Hidden until the pointer touches the screen edge.
    AutoHide,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct Dock {
    pub position: DockPosition,
    pub visibility: DockVisibility,
    /// In tablet mode: always there, or out of the way in programs until it is pulled up.
    pub tablet_always: bool,
    /// Icon size in logical pixels (32..=72).
    pub icon_size: u32,
    pub magnification: bool,
    /// Floating glass over the desktop, or a panel along the whole bottom edge.
    pub style: DockStyle,
    /// How the menu of programs opens.
    pub menu: MenuStyle,
    /// The top bar is shown; off, its status area (tray, quick settings, clock, power) is at
    /// the end of the dock and windows use the top of the screen.
    pub top_bar: bool,
    /// Show live window preview thumbnails when hovering running dock icons.
    pub window_previews: bool,
    /// The other monitors have a dock too: programs, the player and the clock.
    pub other_monitors: bool,
    /// Parts of the area at the end of the dock, see [`dock_parts`]; empty is a new system's.
    pub parts: Vec<String>,
    /// Programs the player does not show, by the name each says of itself, see [`players`].
    pub player_hidden: Vec<String>,
    /// Pinned apps by desktop-entry id (e.g. `favor-files`).
    pub pinned: Vec<String>,
    /// Apps already offered in the dock once (added to existing setups by an update): not
    /// pinned again after the person unpins them.
    pub seeded: Vec<String>,
}

/// Menu entry (without `.desktop`) of the browser this image opens links with. One place says it:
/// `/usr/share/applications/mimeapps.list`, written by `os-builder/build-image.sh`.
pub fn system_browser() -> &'static str {
    static NAME: std::sync::OnceLock<String> = std::sync::OnceLock::new();
    NAME.get_or_init(|| browser_of(&std::fs::read_to_string("/usr/share/applications/mimeapps.list").unwrap_or_default()))
}

fn browser_of(mimeapps: &str) -> String {
    let entry = mimeapps.lines().find_map(|l| l.trim().strip_prefix("x-scheme-handler/https="));
    let name = entry.and_then(|v| v.split(';').next()).and_then(|v| v.trim().strip_suffix(".desktop"));
    name.filter(|n| !n.is_empty()).unwrap_or("favor-browser").to_string()
}

/// Apps added to the dock of existing setups once, after the menu button: the browser.
fn dock_seeds() -> [&'static str; 1] {
    [system_browser()]
}

impl Dock {
    /// Pins each seed app once (right after the launcher) and remembers it.
    pub fn apply_seeds(&mut self) {
        for seed in dock_seeds() {
            if self.seeded.iter().any(|s| s == seed) {
                continue;
            }
            // The browser of earlier images: its icon turns into the new one where it stands
            // (`X-FavorVersionIds` of the new entry).
            let stands = self.seeded.iter().any(|s| s == "firefox") && self.pinned.iter().any(|p| p == "firefox");
            self.seeded.push(seed.to_string());
            if !stands && !self.pinned.iter().any(|p| p == seed) {
                let at = self.pinned.iter().position(|p| p == "favor-launcher").map(|i| i + 1).unwrap_or(0);
                self.pinned.insert(at, seed.to_string());
            }
        }
    }
}

impl Default for Dock {
    fn default() -> Self {
        Self {
            position: DockPosition::Bottom,
            visibility: DockVisibility::Always,
            tablet_always: false,
            icon_size: 44,
            magnification: true,
            style: DockStyle::Floating,
            top_bar: true,
            menu: MenuStyle::Spacious,
            window_previews: true,
            other_monitors: false,
            parts: Vec::new(),
            player_hidden: Vec::new(),
            pinned: [
                "favor-launcher",
                system_browser(),
                "favor-files",
                "favor-store",
                "favor-terminal",
                "favor-monitor",
                "favor-firewall",
                "favor-settings",
            ]
            .iter()
            .map(|s| s.to_string())
            .collect(),
            seeded: dock_seeds().iter().map(|s| s.to_string()).collect(),
        }
    }
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct Panel {
    pub show_seconds: bool,
    pub show_date: bool,
    pub show_battery_percent: bool,
    pub clock_24h: bool,
    /// Tiles of the quick settings, see [`quick`]; empty is the menu of a new system.
    pub quick_tiles: Vec<String>,
}

impl Default for Panel {
    fn default() -> Self {
        Self {
            show_seconds: false,
            show_date: true,
            show_battery_percent: true,
            clock_24h: true,
            quick_tiles: Vec::new(),
        }
    }
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct Desktop {
    /// Tablet mode: windows take the whole screen and the system is used with gestures.
    pub tablet_mode: bool,
    /// Tablet mode when the keyboard is taken off or folded back.
    pub tablet_auto: TabletAuto,
    /// Tablet mode: the thin line at the bottom edge that shows where gestures begin.
    pub gesture_hint: bool,
    /// Tablet mode: a program can be pinned to the screen; unpinning it locks the screen.
    pub app_pinning: bool,
    pub pin_locks: bool,
    /// Tablet mode: two quick presses of the power button open the camera.
    pub power_camera: bool,
    /// Tablet mode: a swipe down at the bottom edge brings the top of an upright screen into reach,
    /// or shows the notifications instead.
    pub one_hand: bool,
    pub one_hand_shade: bool,
    /// The gestures of tablet mode were shown to this person.
    pub gestures_shown: bool,
    /// Tablet mode: the shortcuts in the lower corners of the lock screen.
    pub lock_left: LockShortcut,
    pub lock_right: LockShortcut,
    /// Tablet mode: what plays is on the lock screen too.
    pub lock_player: bool,
    /// Greeting with the user name and date in the top-left corner.
    pub greeting: bool,
    pub icons: bool,
    pub workspaces: u32,
    /// Hot corners master switch (each corner's action is in `hot_corners`).
    pub hot_corner: bool,
    pub hot_corners: HotCorners,
    /// How hard the pointer must be pushed into a hot corner (0..=100, default 40).
    pub hot_corner_pressure: u32,
    /// Alt+Tab lists only windows of the current workspace.
    pub switcher_current_workspace: bool,
    /// Show minimized windows in Overview too (default true).
    pub overview_show_minimized: bool,
    /// Desktop icon size: `small`, `medium`, `large`.
    pub icon_size: String,
    /// Icon order: `name`, `kind`, `modified`, `size`.
    pub icon_sort: String,
    pub icon_sort_desc: bool,
    pub show_trash: bool,
    /// Empty the Trash automatically of what has been there longer than this many days
    /// (0 = never).
    pub trash_auto_empty_days: u32,
    pub show_hidden: bool,
    /// Icons always stand in a row in their order, with no gaps; a dropped icon takes
    /// its place in that order.
    pub auto_arrange: bool,
    /// Where the icons start: `top-right`, `top-left`, `bottom-right`, `bottom-left`.
    pub arrange_corner: String,
    /// Fill rows first instead of columns.
    pub arrange_rows: bool,
    /// Space between icons: 0 compact, 1 normal, 2 wide.
    pub icon_spacing: u32,
    /// Icons on every monitor, not only the main one.
    pub icons_all_monitors: bool,
    /// The icon settings above are in use (older systems kept them in the desktop folder).
    pub icon_prefs_saved: bool,
}

impl Default for Desktop {
    fn default() -> Self {
        Self {
            tablet_mode: board::new_system_is_for_fingers(),
            tablet_auto: TabletAuto::Never,
            gesture_hint: true,
            app_pinning: false,
            power_camera: true,
            pin_locks: true,
            one_hand: false,
            one_hand_shade: false,
            gestures_shown: false,
            lock_left: LockShortcut::Flashlight,
            lock_right: LockShortcut::Camera,
            lock_player: true,
            greeting: true,
            icons: true,
            workspaces: 4,
            hot_corner: true,
            hot_corners: HotCorners::default(),
            hot_corner_pressure: 40,
            switcher_current_workspace: false,
            overview_show_minimized: true,
            icon_size: "medium".into(),
            icon_sort: "name".into(),
            icon_sort_desc: false,
            show_trash: false,
            trash_auto_empty_days: 0,
            show_hidden: false,
            auto_arrange: true,
            arrange_corner: "top-right".into(),
            arrange_rows: false,
            icon_spacing: 1,
            icons_all_monitors: true,
            icon_prefs_saved: false,
        }
    }
}

/// Activation thresholds derived from [`Desktop::hot_corner_pressure`] (`0..=100`).
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct HotCornerThresholds {
    /// Outward unaccelerated pointer push (logical px) required within 1 s.
    pub pressure_px: f32,
    /// Fallback dwell delay for absolute pointer devices (tablets, VM absolute mouse).
    pub dwell_delay: std::time::Duration,
}

/// Maps a hot-corner push strength (`0..=100`, clamped) to relative-pressure and
/// absolute-device dwell thresholds.
///
/// - `0` triggers immediately on touching the corner (`0 px`, `0 ms`).
/// - `40` (default) requires `120 px` of outward push or `200 ms` dwell.
/// - `100` requires a firm `400 px` push or `600 ms` dwell.
pub fn hot_corner_thresholds(strength: u32) -> HotCornerThresholds {
    let clamped = strength.min(100);
    if clamped == 0 {
        return HotCornerThresholds {
            pressure_px: 0.0,
            dwell_delay: std::time::Duration::ZERO,
        };
    }
    let s = clamped as f32 / 100.0;
    let pressure_px = (700.0 * s + 500.0 * s * s) / 3.0;
    let dwell_ms = ((1300.0 * s + 500.0 * s * s) / 3.0).round() as u64;
    HotCornerThresholds {
        pressure_px,
        dwell_delay: std::time::Duration::from_millis(dwell_ms),
    }
}

impl Desktop {
    /// Thresholds for the configured [`Self::hot_corner_pressure`].
    pub fn hot_corner_thresholds(&self) -> HotCornerThresholds {
        hot_corner_thresholds(self.hot_corner_pressure)
    }
}

/// What a corner of the lock screen does (`BuiltInKeyguardQuickAffordanceKeys` of Android).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Default)]
#[serde(rename_all = "kebab-case")]
pub enum LockShortcut {
    #[default]
    None,
    Flashlight,
    Camera,
    DoNotDisturb,
    Mute,
    VideoCamera,
}

impl LockShortcut {
    /// In the order of the numbers of the lock screen and of Settings.
    pub const ALL: [LockShortcut; 6] = [Self::None, Self::Flashlight, Self::Camera, Self::DoNotDisturb, Self::Mute, Self::VideoCamera];

    pub fn index(self) -> i32 {
        Self::ALL.iter().position(|s| *s == self).unwrap_or(0) as i32
    }

    pub fn at(index: i32) -> Self {
        usize::try_from(index).ok().and_then(|i| Self::ALL.get(i).copied()).unwrap_or_default()
    }
}

/// What the keyboard being taken off means for tablet mode.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Default)]
#[serde(rename_all = "kebab-case")]
pub enum TabletAuto {
    #[default]
    Never,
    Ask,
    Always,
}

/// What happens when the pointer is pushed into a screen corner.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Default)]
#[serde(rename_all = "kebab-case")]
pub enum HotAction {
    #[default]
    None,
    Overview,
    Apps,
    ShowDesktop,
    Notifications,
    QuickSettings,
    Lock,
    ScreenOff,
}

impl HotAction {
    pub const ALL: [HotAction; 8] = [
        HotAction::None,
        HotAction::Overview,
        HotAction::Apps,
        HotAction::ShowDesktop,
        HotAction::Notifications,
        HotAction::QuickSettings,
        HotAction::Lock,
        HotAction::ScreenOff,
    ];
    pub fn index(self) -> usize {
        Self::ALL.iter().position(|a| *a == self).unwrap_or(0)
    }
    pub fn from_index(i: usize) -> Self {
        Self::ALL.get(i).copied().unwrap_or_default()
    }
}

/// Actions of the four screen corners (macOS-style hot corners).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct HotCorners {
    pub top_left: HotAction,
    pub top_right: HotAction,
    pub bottom_left: HotAction,
    pub bottom_right: HotAction,
}

impl Default for HotCorners {
    fn default() -> Self {
        Self { top_left: HotAction::Overview, top_right: HotAction::None, bottom_left: HotAction::None, bottom_right: HotAction::None }
    }
}

/// Notification preferences (banners are shown by the shell, stored by favor-notifyd).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, Default)]
#[serde(default)]
pub struct Notifications {
    /// App names whose notifications go straight to the list without a banner.
    pub muted_apps: Vec<String>,
    /// Apps whose banners come without a sound.
    pub silent_apps: Vec<String>,
    /// Apps never shown on the lock screen.
    pub off_lock_screen: Vec<String>,
    /// Apps that get through «Do not disturb».
    pub important_apps: Vec<String>,
    /// Apps whose notifications are not shown at all.
    pub off_apps: Vec<String>,
    /// A notification may be put to sleep for a while from the list (touch mode).
    pub snooze: bool,
    /// What the lock screen shows of the notifications that came while it is up.
    pub lock_screen: LockNotes,
    /// Banners wait (a profile switches it).
    pub do_not_disturb: bool,
    /// Those of the last day are kept and shown in Settings.
    pub history: bool,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Default)]
#[serde(rename_all = "lowercase")]
pub enum LockNotes {
    Off,
    /// Only which program and how many.
    #[default]
    Names,
    Full,
}

/// How the notifications of one program behave.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct NotifyRule {
    pub banners: bool,
    pub sound: bool,
    pub lock_screen: bool,
    pub important: bool,
    /// Nothing of it is shown.
    pub off: bool,
}

impl Notifications {
    pub fn rule(&self, app: &str) -> NotifyRule {
        let has = |l: &[String]| l.iter().any(|a| a.eq_ignore_ascii_case(app));
        NotifyRule {
            banners: !has(&self.muted_apps),
            sound: !has(&self.silent_apps),
            lock_screen: !has(&self.off_lock_screen),
            important: has(&self.important_apps),
            off: has(&self.off_apps),
        }
    }

    pub fn set_rule(&mut self, app: &str, r: NotifyRule) {
        let lists = [
            (&mut self.muted_apps, !r.banners),
            (&mut self.silent_apps, !r.sound),
            (&mut self.off_lock_screen, !r.lock_screen),
            (&mut self.important_apps, r.important),
            (&mut self.off_apps, r.off),
        ];
        for (list, on) in lists {
            list.retain(|a| !a.eq_ignore_ascii_case(app));
            if on {
                list.push(app.to_string());
            }
        }
    }
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct Locale {
    /// UI language code: `ru`, `en`, `uk`.
    pub language: String,
    /// IANA time zone, e.g. `Europe/Kyiv`.
    pub timezone: String,
    /// Keep the clock right with network time (SNTP).
    pub auto_time: bool,
    /// Follow the time zone of the network the computer is on (by IP address).
    pub auto_timezone: bool,
}

impl Default for Locale {
    fn default() -> Self {
        Self { language: "en".into(), timezone: "Europe/Kyiv".into(), auto_time: true, auto_timezone: true }
    }
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct Session {
    /// Display name of the user (also the Linux login alias).
    pub user_name: String,
    pub auto_login: bool,
    /// Lock after this many minutes idle (0 = never).
    pub lock_after_min: u32,
    /// Turn the screen off after this many minutes idle (0 = never).
    pub screen_off_min: u32,
    /// Animated account picture (`LiveAvatar` kind 0..9); -1 = the still picture.
    pub live_avatar: i32,
}

impl Default for Session {
    fn default() -> Self {
        Self { user_name: "User".into(), auto_login: false, lock_after_min: 5, screen_off_min: 10, live_avatar: -1 }
    }
}

/// Per-output display configuration persisted in `favor.toml`.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct OutputConfig {
    /// DRM connector name (e.g. `"eDP-1"`, `"HDMI-A-1"`).
    pub name: String,
    /// Monitor make/model identifier used to match the display across ports.
    pub make_model: String,
    pub enabled: bool,
    /// Explicit mode `(width, height, refresh_mhz)`; `None` selects the preferred mode.
    pub mode: Option<(u32, u32, u32)>,
    /// Output scale factor (`1.0..=3.0`, step `0.25`).
    pub scale: f64,
    /// Output rotation: `"normal"`, `"90"`, `"180"`, `"270"`.
    pub transform: String,
    /// Explicit logical position `(x, y)`; `None` lays out monitors left-to-right.
    pub position: Option<(i32, i32)>,
    pub vrr: bool,
    pub primary: bool,
}

impl Default for OutputConfig {
    fn default() -> Self {
        Self {
            name: String::new(),
            make_model: String::new(),
            enabled: true,
            mode: None,
            scale: 1.0,
            transform: "normal".into(),
            position: None,
            vrr: false,
            primary: false,
        }
    }
}

/// Display layout and monitor configuration.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct Display {
    pub outputs: Vec<OutputConfig>,
    /// Several monitors: `extend` (one wide desktop) or `mirror` (the same picture on all).
    pub screens: String,
    /// Allow non-integer display scales (125%, 150%, 175%).
    pub fractional_scaling: bool,
    /// The built-in screen turns with the device (accelerometer). Unset: on for tablets, that is a
    /// touch screen without a keyboard; a laptop keeps its picture still.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub auto_rotate: Option<bool>,
    /// The built-in screen follows the light around it (ambient light sensor).
    pub auto_brightness: bool,
    /// Night light: warmer colours to reduce blue light.
    pub night_light: bool,
    /// Colour temperature while night light is on, Kelvin (2500..=6000).
    pub night_light_temperature: u32,
    /// Turn night light on by schedule (`night_light_from`..`night_light_to`, local time).
    pub night_light_scheduled: bool,
    /// "HH:MM".
    pub night_light_from: String,
    pub night_light_to: String,
    pub vision: vision::Vision,
}

impl Default for Display {
    fn default() -> Self {
        Self {
            outputs: Vec::new(),
            screens: "extend".into(),
            fractional_scaling: true,
            auto_rotate: None,
            auto_brightness: false,
            night_light: false,
            night_light_temperature: 4000,
            night_light_scheduled: false,
            night_light_from: "20:00".into(),
            night_light_to: "07:00".into(),
            vision: vision::Vision::default(),
        }
    }
}

impl Display {
    /// The built-in screen turns with the device: as chosen, or by the kind of device.
    pub fn rotates(&self) -> bool {
        self.auto_rotate.unwrap_or_else(board::touch_without_keyboard)
    }

    /// Whether night light should be on at local time `minutes` after midnight.
    pub fn night_light_active_at(&self, minutes: u32) -> bool {
        if !self.night_light_scheduled {
            return self.night_light;
        }
        within_hours(&self.night_light_from, &self.night_light_to, minutes).unwrap_or(self.night_light)
    }
}

/// Whether `minutes` after midnight lies between two times of day ("HH:MM"), also across
/// midnight. `None` when a time cannot be read.
pub fn within_hours(from: &str, to: &str, minutes: u32) -> Option<bool> {
    let parse = |s: &str| -> Option<u32> {
        let (h, m) = s.trim().split_once(':')?;
        Some(h.parse::<u32>().ok()?.min(23) * 60 + m.parse::<u32>().ok()?.min(59))
    };
    let (from, to) = (parse(from)?, parse(to)?);
    Some(if from <= to { minutes >= from && minutes < to } else { minutes >= from || minutes < to })
}

/// RGB gains (0..=1) for a colour temperature in Kelvin (Tanner Helland's approximation,
/// normalised so 6500 K is neutral).
pub fn temperature_rgb(kelvin: u32) -> [f32; 3] {
    fn raw(k: f64) -> [f64; 3] {
        let t = k / 100.0;
        let r = if t <= 66.0 { 255.0 } else { 329.698_727_446 * (t - 60.0).powf(-0.133_204_759_2) };
        let g = if t <= 66.0 { 99.470_802_586_1 * t.ln() - 161.119_568_166_1 } else { 288.122_169_528_3 * (t - 60.0).powf(-0.075_514_849_2) };
        let b = if t >= 66.0 { 255.0 } else if t <= 19.0 { 0.0 } else { 138.517_731_223_1 * (t - 10.0).ln() - 305.044_792_730_7 };
        [r.clamp(0.0, 255.0), g.clamp(0.0, 255.0), b.clamp(0.0, 255.0)]
    }
    let k = kelvin.clamp(1000, 6500) as f64;
    let (c, n) = (raw(k), raw(6500.0));
    [(c[0] / n[0]).min(1.0) as f32, (c[1] / n[1]).min(1.0) as f32, (c[2] / n[2]).min(1.0) as f32]
}

/// System sound and alert preferences.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct Audio {
    /// Alert / system sound volume in percent (0..=100).
    pub system_sounds_volume: u32,
    /// Play system alert sounds.
    pub system_sounds_enabled: bool,
    /// Events whose sound is switched off (names from `sound::ALL`).
    pub muted_sounds: Vec<String>,
    /// What calls and notifications do on a touch device; see [`Settings::ring`].
    pub ring: Ring,
    /// Tablet mode: the power button and louder pressed together.
    pub hush: Hush,
    /// How often the volume panel has said in words what a ring mode does.
    pub ring_hints: u8,
    /// Equalizer, effects and microphone processing (favor-soundd).
    pub fx: sound_fx::SoundFx,
}

impl Default for Audio {
    fn default() -> Self {
        // Quiet by default, as on Windows and macOS: no sound for every volume step.
        Self {
            system_sounds_volume: 70,
            system_sounds_enabled: true,
            muted_sounds: vec!["audio-volume-change".into()],
            ring: Ring::Sound,
            hush: Hush::Off,
            ring_hints: 0,
            fx: sound_fx::SoundFx::default(),
        }
    }
}

/// The ringer mode of Android (`AudioManager.RINGER_MODE_*`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Default)]
#[serde(rename_all = "snake_case")]
pub enum Ring {
    #[default]
    Sound,
    Silent,
    Vibrate,
}

/// What the power button together with louder does (`Settings.Secure.VOLUME_HUSH_GESTURE`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Default)]
#[serde(rename_all = "snake_case")]
pub enum Hush {
    #[default]
    Off,
    Vibrate,
    Mute,
}

impl Hush {
    pub const ALL: [Self; 3] = [Self::Off, Self::Vibrate, Self::Mute];
}

/// What touches feel and sound like: the motors of the device and quiet clicks.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct Feedback {
    pub vibration: bool,
    /// Percent of what the motors can do.
    pub strength: u32,
    /// Keys of the on-screen keyboard.
    pub vibrate_keys: bool,
    /// Gestures, menus and buttons.
    pub vibrate_touch: bool,
    pub key_sound: bool,
    pub touch_sound: bool,
    /// Loudness of the clicks in percent.
    pub volume: u32,
}

impl Default for Feedback {
    fn default() -> Self {
        Self { vibration: true, strength: 70, vibrate_keys: true, vibrate_touch: true, key_sound: true, touch_sound: true, volume: 50 }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Default)]
#[serde(rename_all = "snake_case")]
pub enum LightMode {
    #[default]
    Off,
    Steady,
    Breathe,
    Rainbow,
}

/// The coloured light built into the case.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct CaseLight {
    pub mode: LightMode,
    /// `0xRRGGBB`
    pub color: u32,
    /// Percent.
    pub brightness: u32,
    /// Shows how the battery is charging, whatever the mode.
    pub charging: bool,
    /// Pulses when a notification comes.
    pub notifications: bool,
}

impl Default for CaseLight {
    fn default() -> Self {
        Self { mode: LightMode::Off, color: 0x38BDF8, brightness: 70, charging: true, notifications: true }
    }
}

/// The lights of several colours built into this device, not those of keyboards and controllers.
pub fn case_lights() -> Vec<PathBuf> {
    let Ok(rd) = std::fs::read_dir("/sys/class/leds") else { return Vec::new() };
    let mut out: Vec<PathBuf> = rd
        .flatten()
        .map(|e| e.path())
        .filter(|p| {
            let real = std::fs::canonicalize(p).unwrap_or_default().to_string_lossy().into_owned();
            let elsewhere = ["/usb", "/uhid/", "/bluetooth/", "kbd", "keyboard"].iter().any(|w| real.contains(w));
            !elsewhere && std::fs::read_to_string(p.join("multi_index")).is_ok_and(|t| light_channels(&t).is_some())
        })
        .collect();
    out.sort();
    out
}

/// The order of colours of a light (`multi_index`): for every channel 0 red, 1 green, 2 blue.
/// Nothing for a light without all three, or with others beside them.
pub fn light_channels(index: &str) -> Option<Vec<usize>> {
    let out: Option<Vec<usize>> = index.split_whitespace().map(|n| ["red", "green", "blue"].iter().position(|c| *c == n)).collect();
    out.filter(|v| (0..3).all(|c| v.contains(&c)))
}

/// Event nodes of the motors built into this device. A game controller has motors too, but also
/// buttons; those belong to the games.
pub fn motors() -> Vec<PathBuf> {
    motors_in(Path::new("/sys/class/input"))
}

fn motors_in(dir: &Path) -> Vec<PathBuf> {
    let Ok(rd) = std::fs::read_dir(dir) else { return Vec::new() };
    let mut out: Vec<PathBuf> = rd
        .flatten()
        .filter_map(|e| {
            let caps = |name: &str| {
                let text = std::fs::read_to_string(e.path().join("device/capabilities").join(name)).unwrap_or_default();
                text.split_whitespace().rev().map(|w| u64::from_str_radix(w, 16).unwrap_or(0)).collect::<Vec<_>>()
            };
            const FF_RUMBLE: usize = 0x50;
            let node = e.file_name().into_string().ok().filter(|n| n.starts_with("event"))?;
            let shakes = caps("ff").get(FF_RUMBLE / 64).is_some_and(|w| w & (1 << (FF_RUMBLE % 64)) != 0);
            let has_keys = caps("key").iter().any(|w| *w != 0);
            (shakes && !has_keys).then(|| Path::new("/dev/input").join(node))
        })
        .collect();
    out.sort();
    out
}

/// Tells the shell what a finger did in a program (`tap`, `toggle`, `hold`); it decides whether it
/// is felt or heard. Nothing waits for it, and nothing is told where there is no such shell.
pub fn feel(what: &str) {
    tell_shell(&format!("feel {what}\n"));
}

/// A finger is being added: the shell shows where the reader under the screen is and keeps touches
/// there from the programs. Said again and again, it forgets this by itself after two seconds.
pub fn finger_spot(on: bool) {
    tell_shell(if on { "finger-spot on\n" } else { "finger-spot off\n" });
}

/// One line for the shell, whatever it answers.
fn tell_shell(line: &str) {
    use std::io::Write as _;
    use std::os::unix::net::UnixStream;
    thread_local! {
        static SHELL: std::cell::RefCell<Option<UnixStream>> = const { std::cell::RefCell::new(None) };
    }
    let connect = || {
        let dir = std::env::var_os("XDG_RUNTIME_DIR").filter(|d| !d.is_empty()).map_or_else(|| PathBuf::from("/run"), PathBuf::from);
        let s = UnixStream::connect(dir.join("favor-comp.sock")).ok()?;
        s.set_nonblocking(true).ok()?;
        Some(s)
    };
    SHELL.with(|shell| {
        let mut shell = shell.borrow_mut();
        // The connection may be from before the shell started again: then once more.
        for _ in 0..2 {
            if shell.is_none() {
                *shell = connect();
            }
            let Some(s) = shell.as_mut() else { return };
            if s.write_all(line.as_bytes()).is_ok() {
                let mut answers = [0u8; 256];
                while matches!(std::io::Read::read(s, &mut answers), Ok(n) if n > 0) {}
                return;
            }
            *shell = None;
        }
    });
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Default)]
#[serde(rename_all = "snake_case")]
pub enum PowerProfile {
    PowerSaver,
    #[default]
    Balanced,
    Performance,
}

/// Power management and automatic suspend preferences.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct Power {
    /// Active performance/power profile.
    pub profile: PowerProfile,
    /// Auto-suspend after this many minutes idle on battery (0 = never).
    pub suspend_battery_min: u32,
    /// Auto-suspend after this many minutes idle when plugged in (0 = never).
    pub suspend_ac_min: u32,
    /// Asleep, the device stays connected to Wi-Fi, and what is addressed to it wakes it.
    /// Not chosen: phones and tablets do, computers do not.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub connected_sleep: Option<bool>,
    /// What closing the laptop lid does on battery / plugged in.
    pub lid_battery: LidAction,
    pub lid_ac: LidAction,
}

impl Default for Power {
    fn default() -> Self {
        Self {
            profile: PowerProfile::Balanced,
            suspend_battery_min: 20,
            suspend_ac_min: 0,
            connected_sleep: None,
            lid_battery: LidAction::Hibernate,
            lid_ac: LidAction::Hibernate,
        }
    }
}

/// Laptop lid closed: what happens (with an external monitor connected, nothing).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Default)]
#[serde(rename_all = "snake_case")]
pub enum LidAction {
    Suspend,
    /// Memory saved to disk, power off; sleep when hibernation is not available.
    #[default]
    Hibernate,
    Lock,
    ScreenOff,
    Shutdown,
    Nothing,
}

impl LidAction {
    pub const ALL: [LidAction; 6] = [
        LidAction::Suspend,
        LidAction::Hibernate,
        LidAction::Lock,
        LidAction::ScreenOff,
        LidAction::Shutdown,
        LidAction::Nothing,
    ];
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Default)]
#[serde(rename_all = "snake_case")]
pub enum AccelProfile {
    #[default]
    Adaptive,
    Flat,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Default)]
#[serde(rename_all = "snake_case")]
pub enum ClickMethod {
    /// Two-finger click acts as right click (`clickfinger`).
    #[default]
    Clickfinger,
    /// Bottom-right corner click acts as right click (`button_areas`).
    ButtonAreas,
}

/// What a click of the wheel does (Settings → Mouse).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Default)]
#[serde(rename_all = "snake_case")]
pub enum MiddleClick {
    /// Pastes the text selected last, as in other Linux systems.
    #[default]
    PasteSelected,
    /// Pastes the clipboard.
    PasteClipboard,
    /// Hold and pull to scroll, as in Windows.
    Scroll,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Default)]
#[serde(rename_all = "snake_case")]
pub enum GestureFingers {
    /// Three-finger touchpad swipe gestures only.
    Three,
    /// Four-finger touchpad swipe gestures only.
    Four,
    /// Both three- and four-finger touchpad swipe gestures (default, GNOME-style).
    #[default]
    Both,
}

impl GestureFingers {
    /// Returns true if a swipe gesture with `fingers` fingers should be handled by the compositor.
    #[inline]
    pub fn matches(self, fingers: u32) -> bool {
        match self {
            GestureFingers::Three => fingers == 3,
            GestureFingers::Four => fingers == 4,
            GestureFingers::Both => fingers == 3 || fingers == 4,
        }
    }
}

/// Mouse and touchpad libinput configuration.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct Pointer {
    /// Mouse acceleration speed (`-1.0..=1.0`).
    pub mouse_speed: f64,
    /// Mouse acceleration profile (`adaptive` or `flat`).
    pub mouse_accel_profile: AccelProfile,
    /// Natural scrolling on mice.
    pub mouse_natural_scroll: bool,
    /// Touchpad acceleration speed (`-1.0..=1.0`).
    pub touchpad_speed: f64,
    /// Touchpad acceleration profile (`adaptive` or `flat`).
    pub touchpad_accel_profile: AccelProfile,
    /// Natural scrolling on touchpads.
    pub touchpad_natural_scroll: bool,
    /// Tap-to-click on touchpads.
    pub tap_to_click: bool,
    /// Two-finger scrolling on touchpads.
    pub two_finger_scroll: bool,
    /// Disable touchpad while typing (DWT). Off by default so the touchpad stays usable
    /// alongside the keyboard (e.g. games, simultaneous input).
    #[serde(alias = "touchpad_disable_while_typing")]
    pub disable_while_typing: bool,
    /// Clickpad right-click method (`clickfinger` or `button_areas`).
    pub click_method: ClickMethod,
    /// Enable multi-finger touchpad gestures (overview, app grid, workspace switching).
    pub touchpad_gestures: bool,
    /// Finger count(s) accepted for touchpad swipe gestures (`three`, `four`, or `both`).
    pub gesture_fingers: GestureFingers,
    /// Primary button on the right (left-handed mouse).
    pub left_handed: bool,
    /// Pressing left+right together acts as the middle button.
    pub middle_click_emulation: bool,
    /// What a click of the wheel does.
    pub middle_click: MiddleClick,
    /// Scroll distance multiplier for mouse wheels (0.25..=4.0).
    pub mouse_scroll_speed: f64,
    /// Scroll distance multiplier for touchpads (0.25..=4.0).
    pub touchpad_scroll_speed: f64,
    /// Pointer (cursor) size in logical pixels: 24, 32, 48 or 64.
    pub cursor_size: u32,
    /// The «touchpad works while typing» default (0.6.6) was applied once to this file: older
    /// files saved `disable_while_typing = true` as the old default, not as a choice.
    #[serde(default)]
    pub dwt_default_applied: bool,
}

impl Default for Pointer {
    fn default() -> Self {
        Self {
            mouse_speed: 0.0,
            mouse_accel_profile: AccelProfile::Adaptive,
            mouse_natural_scroll: false,
            touchpad_speed: 0.0,
            touchpad_accel_profile: AccelProfile::Adaptive,
            touchpad_natural_scroll: true,
            tap_to_click: true,
            two_finger_scroll: true,
            disable_while_typing: false,
            click_method: ClickMethod::Clickfinger,
            touchpad_gestures: true,
            gesture_fingers: GestureFingers::Both,
            left_handed: false,
            middle_click_emulation: false,
            middle_click: MiddleClick::default(),
            mouse_scroll_speed: 1.0,
            touchpad_scroll_speed: 1.0,
            cursor_size: 24,
            dwt_default_applied: true,
        }
    }
}

// Graphics tablets and pen displays live in `crate::tablet` (re-exported as `Tablet`).

/// Keyboard repeat, layout switching and startup LED options.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct Keyboard {
    /// Key repeat delay in milliseconds.
    pub repeat_delay: i32,
    /// Key repeat rate in characters per second.
    pub repeat_rate: i32,
    /// Turn NumLock on at compositor startup.
    pub numlock_on_start: bool,
    /// Shortcut for switching keyboard layouts (e.g. `Alt+Shift`, `Ctrl+Shift`,
    /// `Super+Space`, `CapsLock`, `Ctrl+Space`, or a custom combination). Empty or `"none"`
    /// disables the shortcut.
    pub layout_switch_shortcut: String,
}

impl Default for Keyboard {
    fn default() -> Self {
        Self {
            repeat_delay: 250,
            repeat_rate: 25,
            numlock_on_start: true,
            layout_switch_shortcut: DEFAULT_LAYOUT_SWITCH.into(),
        }
    }
}

impl Keyboard {
    /// Parses [`Self::layout_switch_shortcut`] into a validated [`LayoutSwitchShortcut`].
    pub fn parsed_layout_switch(&self) -> Option<LayoutSwitchShortcut> {
        LayoutSwitchShortcut::parse(&self.layout_switch_shortcut)
    }
}

/// Screenshot and screen-recording preferences.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct Screenshot {
    /// Include the mouse pointer in screenshots.
    pub show_pointer: bool,
    /// Include it in screen recordings: a video without it does not show what is pressed.
    pub record_pointer: bool,
    /// Copy screenshots to the Wayland clipboard as `image/png`.
    pub copy_to_clipboard: bool,
    /// Target frame rate for screen recording (30 or 60 fps).
    pub record_fps: u32,
    /// Last selected logical capture region `[x, y, w, h]`.
    pub last_region: Option<[i32; 4]>,
    /// Shortcut combo to start/stop screen recording (e.g. `Ctrl+Shift+Alt+R`).
    pub record_shortcut: String,
}

impl Default for Screenshot {
    fn default() -> Self {
        Self {
            show_pointer: false,
            record_pointer: true,
            copy_to_clipboard: true,
            record_fps: 30,
            last_region: None,
            record_shortcut: "Ctrl+Shift+Alt+R".into(),
        }
    }
}

impl Screenshot {
    /// Clamped recording frame rate (30 or 60 fps).
    pub fn clamped_record_fps(&self) -> u32 {
        if self.record_fps >= 60 { 60 } else { 30 }
    }
}

/// Settings → Network: manual wired address, DNS servers and proxy.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, Default)]
#[serde(default)]
pub struct Network {
    /// Wired connection: static address instead of DHCP.
    pub wired_manual: bool,
    /// `192.168.1.50/24`
    pub wired_address: String,
    pub wired_gateway: String,
    /// Own DNS servers for every connection (empty = from DHCP / the VPN).
    pub dns_servers: Vec<String>,
    /// Manual proxy for apps (http_proxy, https_proxy, … in their environment).
    pub proxy_manual: bool,
    /// `host:port`
    pub proxy_http: String,
    pub proxy_https: String,
    pub proxy_socks: String,
    /// Comma-separated hosts that bypass the proxy.
    pub proxy_ignore: String,
    /// Country Wi-Fi works in (`UA`); empty = the one of the time zone.
    pub wifi_country: String,
}

impl Network {
    /// Environment variables apps get for the proxy (empty when off).
    pub fn proxy_env(&self) -> Vec<(&'static str, String)> {
        if !self.proxy_manual {
            return Vec::new();
        }
        let url = |scheme: &str, v: &str| {
            let v = v.trim();
            if v.is_empty() {
                None
            } else if v.contains("://") {
                Some(v.to_string())
            } else {
                Some(format!("{scheme}://{v}"))
            }
        };
        let mut env = Vec::new();
        if let Some(h) = url("http", &self.proxy_http) {
            env.push(("http_proxy", h.clone()));
            env.push(("HTTP_PROXY", h));
        }
        if let Some(h) = url("http", &self.proxy_https).or_else(|| url("http", &self.proxy_http)) {
            env.push(("https_proxy", h.clone()));
            env.push(("HTTPS_PROXY", h));
        }
        if let Some(h) = url("socks5h", &self.proxy_socks) {
            env.push(("all_proxy", h.clone()));
            env.push(("ALL_PROXY", h));
        }
        let ignore = if self.proxy_ignore.trim().is_empty() { "localhost,127.0.0.1,::1".to_string() } else { self.proxy_ignore.replace(' ', "") };
        env.push(("no_proxy", ignore.clone()));
        env.push(("NO_PROXY", ignore));
        env
    }
}

/// Height of the on-screen keyboard.
pub const SCREEN_KEYBOARD_HEIGHT: i32 = 328;

/// Settings → Accessibility (seeing, hearing, typing).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct Accessibility {
    /// Full-screen magnifier following the pointer (Super+Alt+8).
    pub magnifier: bool,
    /// Magnification when the magnifier is on (1.25–8).
    pub magnifier_zoom: f64,
    /// Stronger borders and text contrast in the shell and FavorOS apps.
    pub high_contrast: bool,
    /// Text 20 % larger; since [`sizes::Sizes`] only for older systems that read this file.
    pub large_text: bool,
    /// Modifier keys latch until the next key (press Shift, then A for «A»).
    pub sticky_keys: bool,
    /// Show the on-screen keyboard (also from the panel when it is on).
    pub screen_keyboard: bool,
    /// It comes up by itself when a finger touches a text field.
    pub screen_keyboard_auto: bool,
    /// It offers words while one types.
    pub keyboard_suggestions: bool,
    /// A space or a full stop puts a mistyped word right.
    pub keyboard_correction: bool,
    /// A word may be drawn in one stroke over the letters.
    pub keyboard_glide: bool,
    /// Read out focused windows, notifications and menu items (espeak-ng).
    pub screen_reader: bool,
}

impl Default for Accessibility {
    fn default() -> Self {
        Self {
            magnifier: false,
            magnifier_zoom: 2.0,
            high_contrast: false,
            large_text: false,
            sticky_keys: false,
            screen_keyboard: false,
            screen_keyboard_auto: true,
            keyboard_suggestions: true,
            keyboard_correction: true,
            keyboard_glide: true,
            screen_reader: false,
        }
    }
}

/// A named group of apps in the applications grid (GNOME-style app folder).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, Default)]
#[serde(default)]
pub struct AppFolder {
    pub name: String,
    /// Desktop-entry ids in display order.
    pub apps: Vec<String>,
}

/// Applications grid layout: custom order and folders.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, Default)]
#[serde(default)]
pub struct Apps {
    /// `false` = alphabetical (default), `true` = the user's own order in `order`.
    pub custom_order: bool,
    /// Top-level grid items: app ids and `folder:<name>` entries.
    pub order: Vec<String>,
    pub folders: Vec<AppFolder>,
    /// Apps launched at least once (others carry a «new» dot after installation).
    pub seen: Vec<String>,
    /// A double click on a script (`.sh`, `.ps1`, `.bat`…) opens it as text instead of running it.
    pub scripts_edit: bool,
}

/// Memory behaviour.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, Default)]
#[serde(default)]
pub struct Memory {
    /// Forget the files programs read as soon as they close, so that used memory goes back down.
    /// Off (default): they stay while nothing else needs the memory, and the program opens again
    /// several times faster. (`keep_file_cache` of older versions was off by itself and is not
    /// read.)
    pub drop_file_cache: bool,
}

/// Which driver stack drives a USB device.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Default)]
#[serde(rename_all = "snake_case")]
pub enum DriverStyle {
    #[default]
    Linux,
    Windows,
}

/// Per-device USB driver selection rule.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, Default)]
#[serde(default)]
pub struct UsbRule {
    pub vendor_id: u16,
    pub product_id: u16,
    pub serial: String,
    pub driver: DriverStyle,
    /// Windows driver chosen by hand (path of its INF in drive C: or FavorOS); empty = the best
    /// one, as Windows picks it.
    #[serde(skip_serializing_if = "String::is_empty")]
    pub inf: String,
}

/// Device driver preferences.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, Default)]
#[serde(default)]
pub struct Devices {
    pub usb: Vec<UsbRule>,
}

impl Devices {
    /// Returns the configured driver for a USB device.
    /// A rule with a matching non-empty `serial` takes precedence over a wildcard (`serial == ""`).
    pub fn driver_for(&self, vendor_id: u16, product_id: u16, serial: &str) -> DriverStyle {
        if !serial.is_empty() {
            if let Some(rule) = self
                .usb
                .iter()
                .find(|r| r.vendor_id == vendor_id && r.product_id == product_id && r.serial == serial)
            {
                return rule.driver;
            }
        }
        if let Some(rule) = self
            .usb
            .iter()
            .find(|r| r.vendor_id == vendor_id && r.product_id == product_id && r.serial.is_empty())
        {
            return rule.driver;
        }
        DriverStyle::Linux
    }

    /// Sets the driver for a USB device. Setting [`DriverStyle::Linux`] removes the rule because
    /// Linux is the default and is not stored in `favor.toml`.
    /// The Windows driver chosen by hand for a device (its rule's `inf`).
    pub fn inf_for(&self, vendor_id: u16, product_id: u16, serial: &str) -> String {
        let find = |s: &str| {
            self.usb
                .iter()
                .find(|r| r.vendor_id == vendor_id && r.product_id == product_id && r.serial == s)
        };
        find(serial).or_else(|| find("")).map(|r| r.inf.clone()).unwrap_or_default()
    }

    /// Chooses a Windows driver by hand (empty = automatic); the device is set to Windows.
    pub fn set_inf(&mut self, vendor_id: u16, product_id: u16, serial: &str, inf: &str) {
        if self.driver_for(vendor_id, product_id, serial) != DriverStyle::Windows
            || !self.usb.iter().any(|r| r.vendor_id == vendor_id && r.product_id == product_id && r.serial == serial)
        {
            self.set_driver(vendor_id, product_id, serial, DriverStyle::Windows);
        }
        if let Some(r) = self
            .usb
            .iter_mut()
            .find(|r| r.vendor_id == vendor_id && r.product_id == product_id && r.serial == serial)
        {
            r.inf = inf.to_string();
        }
    }

    pub fn set_driver(&mut self, vendor_id: u16, product_id: u16, serial: &str, driver: DriverStyle) {
        self.usb
            .retain(|r| !(r.vendor_id == vendor_id && r.product_id == product_id && r.serial == serial));
        // Linux is the default and not stored, unless it overrides a rule for the whole model.
        let model_rule = !serial.is_empty()
            && self.usb.iter().any(|r| {
                r.vendor_id == vendor_id && r.product_id == product_id && r.serial.is_empty() && r.driver != driver
            });
        if driver != DriverStyle::Linux || model_rule {
            self.usb.push(UsbRule {
                vendor_id,
                product_id,
                serial: serial.to_string(),
                driver,
                inf: String::new(),
            });
        }
    }
}

/// Custom icon overrides for apps and files (`icons.overrides`: `app_id` / `desktop-id` / path -> icon path).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, Default)]
#[serde(default)]
pub struct Icons {
    /// Map of app/desktop/file identifier to absolute icon file path.
    pub overrides: BTreeMap<String, String>,
}

impl Icons {
    /// Normalizes an override key: desktop IDs drop `.desktop` and become lowercase;
    /// absolute file paths are kept verbatim (trimmed).
    pub fn normalize_key(key: &str) -> String {
        let trimmed = key.trim();
        if trimmed.is_empty() {
            return String::new();
        }
        if trimmed.starts_with('/') {
            return trimmed.to_string();
        }
        let stripped = trimmed
            .strip_suffix(".desktop")
            .or_else(|| trimmed.strip_suffix(".DESKTOP"))
            .unwrap_or(trimmed);
        stripped.to_ascii_lowercase()
    }

    /// Looks up a custom icon path for `key` (matching exact, normalized, or `.desktop`-stripped forms).
    pub fn get(&self, key: &str) -> Option<&str> {
        let trimmed = key.trim();
        if trimmed.is_empty() {
            return None;
        }
        if let Some(v) = self.overrides.get(trimmed).filter(|v| !v.trim().is_empty()) {
            return Some(v.as_str());
        }
        let norm = Self::normalize_key(trimmed);
        if let Some(v) = self.overrides.get(&norm).filter(|v| !v.trim().is_empty()) {
            return Some(v.as_str());
        }
        for (k, v) in &self.overrides {
            if !v.trim().is_empty() && Self::normalize_key(k) == norm {
                return Some(v.as_str());
            }
        }
        None
    }

    /// Sets or replaces the custom icon path for `key`.
    pub fn set(&mut self, key: &str, icon_path: impl Into<String>) {
        let norm = Self::normalize_key(key);
        if norm.is_empty() {
            return;
        }
        let val = icon_path.into();
        self.overrides.retain(|k, _| Self::normalize_key(k) != norm);
        if !val.trim().is_empty() {
            self.overrides.insert(norm, val);
        }
    }

    /// Removes any custom icon override for `key` and returns the previously stored path.
    pub fn remove(&mut self, key: &str) -> Option<String> {
        let norm = Self::normalize_key(key);
        if norm.is_empty() {
            return None;
        }
        let matching: Vec<String> = self
            .overrides
            .keys()
            .filter(|k| Self::normalize_key(k) == norm)
            .cloned()
            .collect();
        let mut prev = None;
        for k in matching {
            if let Some(v) = self.overrides.remove(&k) {
                if prev.is_none() {
                    prev = Some(v);
                }
            }
        }
        prev
    }

    /// Returns `true` when `key` has an active custom icon override.
    pub fn has_override(&self, key: &str) -> bool {
        self.get(key).is_some()
    }

    /// Builds a filesystem-safe stem for storing a custom icon PNG under [`custom_icons_dir`].
    pub fn safe_filename_stem(key: &str) -> String {
        let norm = Self::normalize_key(key);
        if norm.starts_with('/') {
            // Stable FNV-1a 64-bit hash + basename so arbitrary file paths stay short and unique.
            let mut h: u64 = 0xcbf29ce484222325;
            for &b in norm.as_bytes() {
                h ^= u64::from(b);
                h = h.wrapping_mul(0x100000001b3);
            }
            let base = Path::new(&norm)
                .file_stem()
                .and_then(|s| s.to_str())
                .unwrap_or("file");
            let clean: String = base
                .chars()
                .map(|c| if c.is_ascii_alphanumeric() || c == '-' || c == '_' { c.to_ascii_lowercase() } else { '-' })
                .take(32)
                .collect();
            let clean = clean.trim_matches('-');
            if clean.is_empty() {
                format!("file-{h:016x}")
            } else {
                format!("file-{clean}-{h:016x}")
            }
        } else {
            let clean: String = norm
                .chars()
                .map(|c| {
                    if c.is_ascii_alphanumeric() || c == '-' || c == '_' || c == '.' {
                        c
                    } else {
                        '_'
                    }
                })
                .collect();
            let clean = clean.trim_matches('.');
            if clean.is_empty() {
                "app".to_string()
            } else {
                clean.to_string()
            }
        }
    }
}

/// System update preferences (Settings → Updates and background updater).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct Updates {
    /// Check for FavorOS updates automatically in the background (hourly).
    pub auto_check: bool,
    /// Download and stage new FavorOS releases automatically in the background.
    pub auto_install: bool,
    /// Unix timestamp (seconds since epoch) of the last completed update check (0 = never).
    pub last_check: u64,
}

impl Default for Updates {
    fn default() -> Self {
        Self {
            auto_check: true,
            auto_install: true,
            last_check: 0,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Default)]
#[serde(rename_all = "snake_case")]
pub enum HudPreset {
    /// Single compact horizontal strip (FPS / CPU / GPU).
    Strip,
    /// Compact vertical telemetry card.
    #[default]
    Compact,
    /// Full telemetry card with frametime graph and temperatures.
    Detailed,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Default)]
#[serde(rename_all = "snake_case")]
pub enum HudCorner {
    #[default]
    TopLeft,
    TopRight,
    BottomLeft,
    BottomRight,
}

/// Gaming overlay (Favor Game Bar), replay capture, and linked gaming accounts.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct Gaming {
    /// Enable Favor Game Bar (`Win+G` / gamepad Guide button).
    pub gamebar_enabled: bool,
    /// Global shortcut that toggles Favor Game Bar (default `Super+G`).
    pub hotkey: String,
    /// Open Favor Game Bar when pressing the gamepad Guide / Xbox button.
    pub gamepad_guide_opens: bool,
    /// Keep the performance HUD pinned click-through above games.
    pub hud_pinned: bool,
    /// Performance HUD layout preset.
    pub hud_preset: HudPreset,
    /// Corner for the pinned performance HUD.
    pub hud_corner: HudCorner,
    /// Enable background ring-buffer instant replay recording.
    pub replay_enabled: bool,
    /// Instant replay window length in seconds (15, 30, or 60).
    pub replay_seconds: u32,
    /// Instant replay capture frame rate (30 or 60).
    pub replay_fps: u32,
    /// Directory for game screenshots and replay clips (empty = default Videos/FavorOS Captures).
    pub capture_dir: String,
    /// Automatically detect already signed-in Xbox / Discord / Steam accounts on startup.
    pub auto_detect_accounts: bool,
    /// Enable Xbox Live provider integration inside Favor Game Bar.
    pub xbox_enabled: bool,
    /// Enable Xbox Party Chat support inside Favor Game Bar.
    pub xbox_party_chat_enabled: bool,
    /// Enable Discord provider integration inside Favor Game Bar.
    pub discord_enabled: bool,
    /// Enable Steam provider integration inside Favor Game Bar.
    pub steam_enabled: bool,
}

impl Default for Gaming {
    fn default() -> Self {
        Self {
            gamebar_enabled: true,
            hotkey: "Super+G".to_string(),
            gamepad_guide_opens: true,
            hud_pinned: false,
            hud_preset: HudPreset::Compact,
            hud_corner: HudCorner::TopLeft,
            replay_enabled: false,
            replay_seconds: 30,
            replay_fps: 30,
            capture_dir: String::new(),
            auto_detect_accounts: true,
            xbox_enabled: true,
            xbox_party_chat_enabled: true,
            discord_enabled: true,
            steam_enabled: true,
        }
    }
}

/// What a [`Settings`] value looked like when it was last read from or written to disk:
/// [`Settings::save`] writes only the keys changed since, so another program's changes to the
/// rest (the dock's pins, a USB driver, the network) are not put back. Never compared.
#[derive(Default)]
pub struct SaveBase(std::sync::Mutex<Option<toml::Table>>);

impl SaveBase {
    fn get(&self) -> Option<toml::Table> {
        self.0.lock().ok()?.clone()
    }
    fn set(&self, t: Option<toml::Table>) {
        if let Ok(mut g) = self.0.lock() {
            *g = t;
        }
    }
}

impl Clone for SaveBase {
    fn clone(&self) -> Self {
        Self(std::sync::Mutex::new(self.get()))
    }
}

impl PartialEq for SaveBase {
    fn eq(&self, _: &Self) -> bool {
        true
    }
}

impl std::fmt::Debug for SaveBase {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("SaveBase")
    }
}

/// All system settings.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, Default)]
#[serde(default)]
pub struct Settings {
    #[serde(skip)]
    pub save_base: SaveBase,
    pub appearance: Appearance,
    pub dock: Dock,
    pub panel: Panel,
    pub desktop: Desktop,
    pub locale: Locale,
    pub session: Session,
    pub display: Display,
    pub pointer: Pointer,
    /// Graphics tablets and pen displays.
    pub tablet: Tablet,
    pub keyboard: Keyboard,
    pub audio: Audio,
    pub power: Power,
    pub screenshot: Screenshot,
    pub apps: Apps,
    pub notifications: Notifications,
    pub accessibility: Accessibility,
    /// How large the text and the elements are.
    pub sizes: sizes::Sizes,
    pub feedback: Feedback,
    pub light: CaseLight,
    pub network: Network,
    pub memory: Memory,
    pub devices: Devices,
    pub icons: Icons,
    pub updates: Updates,
    pub gaming: Gaming,
    /// Graphics cards: the default one and per-program choices.
    pub graphics: gpu::Graphics,
    /// FavorOS Device Link (continuity across PCs, tablets, and phones).
    pub link: link::LinkConfig,
    /// Scenario / Focus mode profiles.
    pub profiles: profiles::ProfilesConfig,
    /// Application privacy permissions and live sensor indicator config.
    pub privacy: privacy::PrivacyConfig,
    /// Battery charge limits, fan curves, and AC/battery auto-switching.
    pub power_tuning: power_tuning::PowerTuningConfig,
    /// E2E settings synchronization and local snapshot backup.
    pub sync: sync::SyncConfig,
    /// Local offline Live Captions & translation.
    pub captions: captions::CaptionsConfig,
    /// The clock and news on the resting screen.
    pub always_on: always_on::AlwaysOn,
    /// Picking the device up and tapping twice.
    pub wake: wake::Wake,
}

impl Settings {
    /// How calls and notifications tell of themselves. Only tablet mode has the button for it;
    /// without it nothing stays silent.
    pub fn ring(&self) -> Ring {
        if self.desktop.tablet_mode { self.audio.ring } else { Ring::Sound }
    }

    /// Whether Favor Game Bar should play smooth open/close animations.
    pub fn effective_gamebar_animations(&self) -> bool {
        self.appearance.animations && !self.appearance.effects_auto_off
    }

    /// Whether Favor Game Bar should render frosted-glass backdrop blur.
    pub fn effective_gamebar_blur(&self) -> bool {
        self.appearance.blur && !self.appearance.effects_auto_off
    }
}

impl Settings {
    /// The settings as the shell shows them: the dock's icons are as large as the size of the
    /// elements asks; in tablet mode they are large enough for a finger, and the dock has its own
    /// choice of when it is seen.
    pub fn as_shown(&self) -> Self {
        let dock = self.dock_shown().into_owned();
        Self { dock, ..self.clone() }
    }

    /// The dock of `as_shown`.
    pub fn dock_shown(&self) -> std::borrow::Cow<'_, Dock> {
        let mut dock = std::borrow::Cow::Borrowed(&self.dock);
        if self.desktop.tablet_mode {
            let d = dock.to_mut();
            // On the home screen it is there; a program has the whole screen.
            d.visibility = if d.tablet_always { DockVisibility::Always } else { DockVisibility::Intelligent };
        }
        let icon = self.dock_icon(self.desktop.tablet_mode);
        if icon != dock.icon_size {
            dock.to_mut().icon_size = icon;
        }
        dock
    }

    /// The dock's icons as they are shown with a mouse or in tablet mode.
    pub fn dock_icon(&self, tablet: bool) -> u32 {
        let icon = if tablet { Self::tablet_dock_icon(self.dock.icon_size) } else { self.dock.icon_size };
        match self.elements_percent(tablet) {
            100 => icon,
            k => ((icon * k + 50) / 100).clamp(32, 72),
        }
    }

    /// 32..=72 of the settings as 48..=72: the smallest is still right for a finger, and every
    /// step of the setting is seen.
    pub fn tablet_dock_icon(icon_size: u32) -> u32 {
        48 + (icon_size.clamp(32, 72) - 32) * 3 / 5
    }
}

impl Settings {
    /// Parses TOML; unreadable or invalid files give defaults (never fails at boot). One bad
    /// value (a wrong type after a downgrade, a hand edit) loses only itself: every other
    /// setting is kept, key by key.
    pub fn from_toml(raw: &str) -> Self {
        let mut s: Self = toml::from_str(raw).unwrap_or_else(|_| Self::from_toml_lenient(raw));
        s.dock.apply_seeds();
        if !s.appearance.wallpaper_audio_default_applied {
            s.appearance.wallpaper_audio_reactive = true;
            s.appearance.wallpaper_audio_default_applied = true;
        }
        if !s.pointer.dwt_default_applied {
            s.pointer.disable_while_typing = false;
            s.pointer.dwt_default_applied = true;
        }
        s.tablet.sanitize();
        s.save_base.set(s.as_table());
        s
    }

    fn from_toml_lenient(raw: &str) -> Self {
        let Ok(file) = raw.parse::<toml::Table>() else { return Self::default() };
        let Ok(toml::Value::Table(mut base)) = toml::Value::try_from(Self::default()) else { return Self::default() };
        let fits = |t: &toml::Table| toml::Value::Table(t.clone()).try_into::<Self>().is_ok();
        for (section, value) in file {
            match (value, base.get(&section).cloned()) {
                (toml::Value::Table(keys), Some(toml::Value::Table(_))) => {
                    for (k, v) in keys {
                        let mut cand = base.clone();
                        if let Some(toml::Value::Table(t)) = cand.get_mut(&section) {
                            t.insert(k, v);
                        }
                        if fits(&cand) {
                            base = cand;
                        }
                    }
                }
                (v, _) => {
                    let mut cand = base.clone();
                    cand.insert(section, v);
                    if fits(&cand) {
                        base = cand;
                    }
                }
            }
        }
        toml::Value::Table(base).try_into().unwrap_or_default()
    }

    pub fn to_toml(&self) -> String {
        toml::to_string_pretty(self).unwrap_or_default()
    }

    pub fn load(root: &Path) -> Self {
        let own = user_settings_path(root);
        let path = settings_path(root);
        let mut s = std::fs::read_to_string(&path)
            .map(|raw| {
                // Kept aside once before the next save writes the repaired settings over it.
                if toml::from_str::<Self>(&raw).is_err() {
                    let aside = path.with_extension("toml.broken");
                    if !aside.exists() {
                        let _ = std::fs::write(&aside, &raw);
                    }
                }
                Self::from_toml(&raw)
            })
            .unwrap_or_default();
        s.save_base.set(s.as_table());
        // First time for this person: start from the shared settings, with their own name.
        if let Some(own) = own.filter(|p| !p.exists()) {
            let login = own
                .file_stem()
                .and_then(|n| n.to_str())
                .and_then(|n| n.strip_prefix("favor-user-"))
                .unwrap_or_default()
                .to_string();
            if login != users::primary_login(root) {
                if let Some(a) = users::load(root).into_iter().find(|a| a.login == login) {
                    s.session.user_name = a.name;
                    s.session.live_avatar = a.live_avatar;
                }
            }
        }
        s
    }

    fn as_table(&self) -> Option<toml::Table> {
        match toml::Value::try_from(self) {
            Ok(toml::Value::Table(t)) => Some(t),
            _ => None,
        }
    }

    /// The file to write: what is on disk now, with the keys this value changed since it was
    /// loaded or last saved (`base`) put over it.
    fn merged_over_disk(&self, base: &toml::Table, root: &Path) -> Option<String> {
        let mine = self.as_table()?;
        let mut out = Self::load(root).as_table()?;
        for (section, value) in &mine {
            match (value, base.get(section)) {
                (toml::Value::Table(keys), Some(toml::Value::Table(old))) => {
                    let toml::Value::Table(dst) = out.entry(section.clone()).or_insert_with(|| toml::Value::Table(toml::Table::new())) else {
                        continue;
                    };
                    for (k, v) in keys {
                        if old.get(k) != Some(v) {
                            dst.insert(k.clone(), v.clone());
                        }
                    }
                    for k in old.keys().filter(|k| !keys.contains_key(*k)) {
                        dst.remove(k);
                    }
                }
                (v, old) if old != Some(v) => {
                    out.insert(section.clone(), v.clone());
                }
                _ => {}
            }
        }
        let text = toml::to_string_pretty(&out).ok()?;
        toml::from_str::<Self>(&text).is_ok().then_some(text)
    }

    /// Saves atomically (write temp file, then rename over the old one). Only what changed in
    /// this value since it was loaded or last saved is written; the rest stays as on disk.
    pub fn save(&self, root: &Path) -> std::io::Result<()> {
        let path = settings_write_path(root);
        if let Some(dir) = path.parent() {
            std::fs::create_dir_all(dir)?;
        }
        let text = self
            .save_base
            .get()
            .and_then(|base| self.merged_over_disk(&base, root))
            .unwrap_or_else(|| self.to_toml());
        // Settings, the compositor and the shell save this file: each writes its own temporary
        // file, so one never renames another's half-written one into place.
        static SEQ: std::sync::atomic::AtomicU32 = std::sync::atomic::AtomicU32::new(0);
        let n = SEQ.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
        let tmp = path.with_extension(format!("toml.{}.{n}.tmp", std::process::id()));
        std::fs::write(&tmp, text)?;
        std::fs::rename(&tmp, &path).inspect_err(|_| {
            let _ = std::fs::remove_file(&tmp);
        })?;
        self.save_base.set(self.as_table());
        Ok(())
    }
}

/// Cheap change detection for the settings file (modification time + size).
pub struct Watcher {
    path: PathBuf,
    stamp: Option<(SystemTime, u64)>,
}

impl Watcher {
    pub fn new(root: &Path) -> Self {
        let path = settings_write_path(root);
        let stamp = Self::stamp_of(&path);
        Self { path, stamp }
    }

    fn stamp_of(path: &Path) -> Option<(SystemTime, u64)> {
        let m = std::fs::metadata(path).ok()?;
        Some((m.modified().ok()?, m.len()))
    }

    /// True once after every change of the file (including creation and removal).
    pub fn changed(&mut self) -> bool {
        let now = Self::stamp_of(&self.path);
        if now != self.stamp {
            self.stamp = now;
            true
        } else {
            false
        }
    }
}

#[cfg(test)]
mod tests {

    #[test]
    fn every_new_folder_on_the_way_gets_the_owner() {
        use std::os::unix::fs::MetadataExt;
        let tmp = tempfile::tempdir().unwrap();
        let me = std::fs::metadata(tmp.path()).unwrap();
        let dir = tmp.path().join("share/icons/favorwin");
        create_dir_for(&dir, Some((me.uid(), me.gid()))).unwrap();
        create_dir_for(&dir, None).unwrap();
        assert!(dir.is_dir());
        // A file in the way is an error, not a folder.
        std::fs::write(tmp.path().join("f"), "x").unwrap();
        assert!(create_dir_for(&tmp.path().join("f/a"), None).is_err());
        // Someone else's owner cannot be set without root: the call must reach every new folder.
        if me.uid() != 0 {
            assert!(create_dir_for(&tmp.path().join("a/b"), Some((0, 0))).is_err());
        }
    }

    #[test]
    fn tablet_area_and_pen_feel() {
        let mut t = Tablet::default();
        // 16:10 tablet on a 16:9 screen: the top and bottom strips go unused.
        let (x, y) = t.map(0.5, 0.0, Some(1.6), 16.0 / 9.0);
        assert!((x - 0.5).abs() < 1e-9 && y == 0.0);
        let (_, y) = t.map(0.5, 0.5, Some(1.6), 16.0 / 9.0);
        assert!((y - 0.5).abs() < 1e-9);
        let (_, y) = t.map(0.5, 0.04, Some(1.6), 16.0 / 9.0);
        assert_eq!(y, 0.0);
        // A wide tablet on a 4:3 screen: the sides go unused.
        let (x, _) = t.map(0.1, 0.5, Some(2.0), 4.0 / 3.0);
        assert_eq!(x, 0.0);
        t.keep_aspect = false;
        assert_eq!(t.map(0.25, 0.75, Some(2.0), 1.0), (0.25, 0.75));
        t.left_handed = true;
        assert_eq!(t.map(0.25, 0.75, None, 1.0), (0.75, 0.25));
        t.pressure = 0;
        assert_eq!(t.pressure_curve(0.25), 0.25);
        t.pressure = 2;
        assert!((t.pressure_curve(0.5) - 0.25).abs() < 1e-9);
        t.pressure = -2;
        assert!((t.pressure_curve(0.25) - 0.5).abs() < 1e-9);
    }

    use super::*;

    #[test]
    fn save_keeps_what_others_changed() {
        let dir = std::env::temp_dir().join(format!("favor-merge-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(dir.join("system")).unwrap();
        Settings::default().save(&dir).unwrap();
        // Settings (the app) has the file open; another program changes the network.
        let mut app = Settings::load(&dir);
        let mut other = Settings::load(&dir);
        other.session.user_name = "Other".into();
        other.save(&dir).unwrap();
        // The app changes something of its own, twice, the second time back to the start.
        let start = app.appearance.animations;
        app.appearance.animations = !start;
        app.save(&dir).unwrap();
        let disk = Settings::load(&dir);
        assert_eq!(disk.session.user_name, "Other");
        assert_eq!(disk.appearance.animations, !start);
        app.appearance.animations = start;
        app.save(&dir).unwrap();
        let disk = Settings::load(&dir);
        assert_eq!(disk.appearance.animations, start);
        assert_eq!(disk.session.user_name, "Other");
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn one_bad_value_keeps_the_rest() {
        let mut good = Settings::default();
        good.session.user_name = "Anna".into();
        good.appearance.animations = !Settings::default().appearance.animations;
        let mut raw = good.to_toml();
        // A wrong type in one key, an unknown section, a wrong type for a whole section.
        raw = raw.replacen("animations = ", "animations_old = ", 1);
        raw.push_str("\n[appearance_extra]\nx = 1\n");
        let mut t: toml::Table = raw.parse().unwrap();
        t.get_mut("appearance").unwrap().as_table_mut().unwrap().insert("animations".into(), toml::Value::String("yes".into()));
        t.insert("network".into(), toml::Value::Integer(5));
        let back = Settings::from_toml(&toml::to_string(&t).unwrap());
        assert_eq!(back.session.user_name, "Anna");
        assert_eq!(back.appearance.animations, Settings::default().appearance.animations);
        // Not TOML at all: defaults.
        assert_eq!(Settings::from_toml("[[[").session.user_name, Settings::default().session.user_name);
    }

    #[test]
    fn night_light_schedule_and_temperature() {
        let mut d = Display::default();
        assert!(!d.night_light_active_at(22 * 60));
        d.night_light_scheduled = true;
        assert!(d.night_light_active_at(22 * 60));
        assert!(d.night_light_active_at(3 * 60));
        assert!(!d.night_light_active_at(12 * 60));
        d.night_light_from = "08:00".into();
        d.night_light_to = "09:30".into();
        assert!(d.night_light_active_at(9 * 60));
        assert!(!d.night_light_active_at(10 * 60));
        let n = temperature_rgb(6500);
        assert!(n.iter().all(|c| (*c - 1.0).abs() < 0.01));
        let w = temperature_rgb(3500);
        assert!(w[0] > 0.99 && w[1] < 0.9 && w[2] < w[1]);
    }

    #[test]
    fn defaults_roundtrip_and_partial_files() {
        let s = Settings::default();
        assert_eq!(Settings::from_toml(&s.to_toml()), s);
        let partial = Settings::from_toml("[appearance]\ndark = false\nunknown = 1\n");
        assert!(!partial.appearance.dark);
        assert_eq!(partial.dock, Dock::default());
        assert_eq!(Settings::from_toml("not toml at all ]]"), Settings::default());
    }

    #[test]
    fn save_is_atomic_and_watched() {
        let dir = tempfile::tempdir().unwrap();
        let mut w = Watcher::new(dir.path());
        assert!(!w.changed());
        let mut s = Settings::default();
        s.locale.language = "uk".into();
        s.save(dir.path()).unwrap();
        assert!(w.changed());
        assert!(!w.changed());
        assert_eq!(Settings::load(dir.path()).locale.language, "uk");
        assert!(!settings_path(dir.path()).with_extension("toml.tmp").exists());
    }

    #[test]
    fn display_pointer_keyboard_roundtrip_and_legacy_toml() {
        // Legacy favor.toml without [display], [pointer], or [keyboard] loads with defaults.
        let legacy = "[appearance]\ndark = false\n[desktop]\nworkspaces = 6\n";
        let parsed = Settings::from_toml(legacy);
        assert!(!parsed.appearance.dark);
        assert_eq!(parsed.desktop.workspaces, 6);
        assert_eq!(parsed.display, Display::default());
        assert_eq!(parsed.pointer, Pointer::default());
        assert_eq!(parsed.keyboard, Keyboard::default());

        // Populated new sections roundtrip losslessly.
        let mut s = Settings::default();
        s.display.outputs.push(OutputConfig {
            name: "eDP-1".into(),
            make_model: "BOE NE160QDM".into(),
            enabled: true,
            mode: Some((2560, 1600, 165_000)),
            scale: 1.5,
            transform: "90".into(),
            position: Some((0, 0)),
            vrr: true,
            primary: true,
        });
        s.pointer.mouse_speed = -0.25;
        s.pointer.mouse_accel_profile = AccelProfile::Flat;
        s.pointer.mouse_natural_scroll = true;
        s.pointer.touchpad_speed = 0.5;
        s.pointer.tap_to_click = false;
        s.pointer.two_finger_scroll = false;
        s.pointer.disable_while_typing = true;
        s.pointer.click_method = ClickMethod::ButtonAreas;
        s.pointer.touchpad_gestures = false;
        s.pointer.gesture_fingers = GestureFingers::Four;
        s.keyboard.repeat_delay = 300;
        s.keyboard.repeat_rate = 35;
        s.keyboard.numlock_on_start = false;
        s.keyboard.layout_switch_shortcut = "Ctrl+Alt+L".into();

        let raw = s.to_toml();
        assert_eq!(Settings::from_toml(&raw), s);
        assert_eq!(
            s.keyboard.parsed_layout_switch(),
            LayoutSwitchShortcut::parse("Ctrl+Alt+L")
        );

        // Legacy [keyboard] without layout_switch_shortcut keeps default Alt+Shift.
        let legacy_kb = Settings::from_toml("[keyboard]\nrepeat_delay = 320\n");
        assert_eq!(legacy_kb.keyboard.repeat_delay, 320);
        assert_eq!(legacy_kb.keyboard.layout_switch_shortcut, "Alt+Shift");
    }

    #[test]
    fn wallpaper_fps_default_and_toml_roundtrip() {
        let def = Settings::default();
        assert_eq!(def.appearance.wallpaper_fps, WallpaperFps::Eco);

        // Old config without wallpaper_fps defaults to eco.
        let legacy = Settings::from_toml("[appearance]\nanimate_wallpaper = true\n");
        assert!(legacy.appearance.animate_wallpaper);
        assert_eq!(legacy.appearance.wallpaper_fps, WallpaperFps::Eco);

        // Explicit smooth and eco values serialize as snake_case strings.
        let smooth = Settings::from_toml("[appearance]\nwallpaper_fps = \"smooth\"\n");
        assert_eq!(smooth.appearance.wallpaper_fps, WallpaperFps::Smooth);
        assert!(smooth.to_toml().contains("wallpaper_fps = \"smooth\""));

        let eco = Settings::from_toml("[appearance]\nwallpaper_fps = \"eco\"\n");
        assert_eq!(eco.appearance.wallpaper_fps, WallpaperFps::Eco);
        assert!(eco.to_toml().contains("wallpaper_fps = \"eco\""));
    }

    #[test]
    fn wallpaper_audio_reactive_default_roundtrip_and_effective_gate() {
        let def = Settings::default();
        assert!(def.appearance.wallpaper_audio_reactive);
        assert!(def.appearance.effective_wallpaper_audio_reactive());

        // Older configs get it switched on once, even when they had it off.
        let legacy = Settings::from_toml("[appearance]\nwallpaper_audio_reactive = false\n");
        assert!(legacy.appearance.wallpaper_audio_reactive);
        // After that the user's choice stays.
        let off = Settings::from_toml(
            "[appearance]\nwallpaper_audio_reactive = false\nwallpaper_audio_default_applied = true\n",
        );
        assert!(!off.appearance.wallpaper_audio_reactive);

        // Roundtrip when enabled.
        let enabled = Settings::from_toml("[appearance]\nwallpaper_audio_reactive = true\n");
        assert!(enabled.appearance.wallpaper_audio_reactive);
        assert!(enabled.appearance.effective_wallpaper_audio_reactive());
        assert!(enabled.to_toml().contains("wallpaper_audio_reactive = true"));
        assert_eq!(Settings::from_toml(&enabled.to_toml()), enabled);

        // Disabled automatically when effects_auto_off, still wallpaper, or static picture is active.
        let mut a = enabled.appearance.clone();
        a.effects_auto_off = true;
        assert!(!a.effective_wallpaper_audio_reactive());
        a.effects_auto_off = false;
        a.animate_wallpaper = false;
        assert!(!a.effective_wallpaper_audio_reactive());
        a.animate_wallpaper = true;
        a.wallpaper_image = "/usr/share/wallpapers/photo.jpg".into();
        assert!(!a.effective_wallpaper_audio_reactive());
    }

    #[test]
    fn audio_power_and_fractional_scaling_roundtrip() {
        // Legacy TOML without new fields loads defaults cleanly.
        let legacy = Settings::from_toml("[appearance]\ndark = true\n");
        assert!(legacy.display.fractional_scaling);
        assert_eq!(legacy.audio, Audio::default());
        assert_eq!(legacy.power, Power::default());

        let mut s = Settings::default();
        s.display.fractional_scaling = false;
        s.audio.system_sounds_volume = 55;
        s.audio.system_sounds_enabled = false;
        s.power.profile = PowerProfile::Performance;
        s.power.suspend_battery_min = 30;
        s.power.suspend_ac_min = 60;
        let raw = s.to_toml();
        assert_eq!(Settings::from_toml(&raw), s);
    }

    #[test]
    fn minimize_style_default_and_toml_roundtrip() {
        let def = Settings::default();
        assert_eq!(def.appearance.minimize_style, MinimizeStyle::Genie);

        let legacy = Settings::from_toml("[appearance]\nanimations = true\n");
        assert_eq!(legacy.appearance.minimize_style, MinimizeStyle::Genie);

        let scale = Settings::from_toml("[appearance]\nminimize_style = \"scale\"\n");
        assert_eq!(scale.appearance.minimize_style, MinimizeStyle::Scale);
        assert!(scale.to_toml().contains("minimize_style = \"scale\""));

        let genie = Settings::from_toml("[appearance]\nminimize_style = \"genie\"\n");
        assert_eq!(genie.appearance.minimize_style, MinimizeStyle::Genie);
        assert!(genie.to_toml().contains("minimize_style = \"genie\""));
    }

    #[test]
    fn window_transparency_default_roundtrip_and_opacity() {
        let def = Settings::default();
        assert_eq!(def.appearance.window_transparency, 1);
        let legacy = Settings::from_toml("[appearance]\nblur = true\n");
        assert_eq!(legacy.appearance.window_transparency, 1);
        let strong = Settings::from_toml("[appearance]\nwindow_transparency = 2\n");
        assert_eq!(strong.appearance.window_transparency, 2);
        assert!(strong.to_toml().contains("window_transparency = 2"));

        assert_eq!(window_bg_opacity(0, true), 1.0);
        assert_eq!(window_bg_opacity(0, false), 1.0);
        assert!(window_bg_opacity(1, true) > window_bg_opacity(2, true));
        assert!(window_bg_opacity(1, false) > window_bg_opacity(2, false));
        // Light theme keeps more body than dark at every level.
        assert!(window_bg_opacity(1, false) > window_bg_opacity(1, true));
        assert!(window_bg_opacity(2, false) > window_bg_opacity(2, true));
        assert_eq!(window_bg_opacity(9, true), window_bg_opacity(2, true));
        for l in 0..=2 {
            for d in [false, true] {
                let o = window_bg_opacity(l, d);
                assert!((0.45..=1.0).contains(&o), "readability floor: {l} {d} {o}");
            }
        }

        let mut a = Appearance { window_transparency: 2, ..Appearance::default() };
        assert_eq!(a.effective_window_transparency(), 2);
        a.window_transparency = 7;
        assert_eq!(a.effective_window_transparency(), 2);
        a.blur = false;
        assert_eq!(a.effective_window_transparency(), 0);
        a.blur = true;
        a.effects_auto_off = true;
        assert_eq!(a.effective_window_transparency(), 0);
    }

    #[test]
    fn dock_window_previews_default_and_roundtrip() {
        let def = Settings::default();
        assert!(def.dock.window_previews);

        let legacy = Settings::from_toml("[dock]\nicon_size = 48\n");
        assert_eq!(legacy.dock.icon_size, 48);
        assert!(legacy.dock.window_previews);

        let disabled = Settings::from_toml("[dock]\nwindow_previews = false\n");
        assert!(!disabled.dock.window_previews);
        assert!(disabled.to_toml().contains("window_previews = false"));
        assert_eq!(Settings::from_toml(&disabled.to_toml()), disabled);
    }

    #[test]
    fn screenshot_settings_defaults_and_roundtrip() {
        let def = Settings::default();
        assert!(!def.screenshot.show_pointer && def.screenshot.record_pointer);
        assert!(def.screenshot.copy_to_clipboard);
        assert_eq!(def.screenshot.record_fps, 30);
        assert_eq!(def.screenshot.last_region, None);
        assert_eq!(def.screenshot.record_shortcut, "Ctrl+Shift+Alt+R");
        assert_eq!(def.screenshot.clamped_record_fps(), 30);

        // Legacy TOML without [screenshot] loads with defaults.
        let legacy = Settings::from_toml("[appearance]\ndark = true\n");
        assert_eq!(legacy.screenshot, Screenshot::default());

        let mut s = Settings::default();
        s.screenshot.show_pointer = true;
        s.screenshot.copy_to_clipboard = false;
        s.screenshot.record_fps = 60;
        s.screenshot.last_region = Some([120, 80, 640, 480]);
        s.screenshot.record_shortcut = "Ctrl+Alt+R".into();
        assert_eq!(s.screenshot.clamped_record_fps(), 60);
        assert_eq!(Settings::from_toml(&s.to_toml()), s);
    }

    #[test]
    fn hot_corner_pressure_defaults_roundtrip_and_thresholds() {
        // Default and legacy TOML compatibility.
        let def = Settings::default();
        assert_eq!(def.desktop.hot_corner_pressure, 40);
        let legacy = Settings::from_toml("[desktop]\nhot_corner = true\n");
        assert_eq!(legacy.desktop.hot_corner_pressure, 40);

        let mut custom = Settings::default();
        custom.desktop.hot_corner_pressure = 75;
        let raw = custom.to_toml();
        assert!(raw.contains("hot_corner_pressure = 75"));
        assert_eq!(Settings::from_toml(&raw).desktop.hot_corner_pressure, 75);

        // Anchor points and monotonicity.
        let t0 = hot_corner_thresholds(0);
        assert_eq!(t0.pressure_px, 0.0);
        assert_eq!(t0.dwell_delay, std::time::Duration::ZERO);

        let t40 = hot_corner_thresholds(40);
        assert!((t40.pressure_px - 120.0).abs() < 0.5, "got {}", t40.pressure_px);
        assert_eq!(t40.dwell_delay, std::time::Duration::from_millis(200));

        let t100 = hot_corner_thresholds(100);
        assert!((t100.pressure_px - 400.0).abs() < 0.5, "got {}", t100.pressure_px);
        assert_eq!(t100.dwell_delay, std::time::Duration::from_millis(600));

        // Out-of-range values clamp cleanly to 100.
        assert_eq!(hot_corner_thresholds(150), t100);

        // Strictly increasing across 0..=100.
        let mut prev = t0;
        for s in 1..=100 {
            let cur = hot_corner_thresholds(s);
            assert!(cur.pressure_px > prev.pressure_px, "non-monotonic pressure at {s}");
            assert!(cur.dwell_delay >= prev.dwell_delay, "non-monotonic dwell at {s}");
            prev = cur;
        }
    }

    #[test]
    fn overview_show_minimized_default_and_roundtrip() {
        let def = Settings::default();
        assert!(def.desktop.overview_show_minimized);

        // Legacy favor.toml without overview_show_minimized defaults to true.
        let legacy = Settings::from_toml("[desktop]\nhot_corner = true\n");
        assert!(legacy.desktop.overview_show_minimized);

        let disabled = Settings::from_toml("[desktop]\noverview_show_minimized = false\n");
        assert!(!disabled.desktop.overview_show_minimized);
        assert!(disabled.to_toml().contains("overview_show_minimized = false"));
        assert_eq!(Settings::from_toml(&disabled.to_toml()), disabled);
    }

    #[test]
    fn touchpad_disable_while_typing_default_false_and_roundtrip() {
        // Default is false so typing does not lock out the touchpad.
        let def = Settings::default();
        assert!(!def.pointer.disable_while_typing);

        // Legacy favor.toml without the key defaults to false.
        let legacy = Settings::from_toml("[pointer]\ntap_to_click = true\n");
        assert!(legacy.pointer.tap_to_click);
        assert!(!legacy.pointer.disable_while_typing);

        // Explicit true (chosen after the new default was applied) roundtrips cleanly.
        let enabled = Settings::from_toml("[pointer]\ndisable_while_typing = true\ndwt_default_applied = true\n");
        assert!(enabled.pointer.disable_while_typing);
        assert!(enabled.to_toml().contains("disable_while_typing = true"));
        assert_eq!(Settings::from_toml(&enabled.to_toml()), enabled);

        // Alias `touchpad_disable_while_typing` is also accepted when parsing TOML.
        let aliased = Settings::from_toml("[pointer]\ntouchpad_disable_while_typing = true\ndwt_default_applied = true\n");
        assert!(aliased.pointer.disable_while_typing);
    }
}

#[cfg(test)]
mod network_tests {
    use super::*;

    #[test]
    fn proxy_environment() {
        let mut n = Network::default();
        assert!(n.proxy_env().is_empty());
        n.proxy_manual = true;
        n.proxy_http = "10.0.0.1:3128".into();
        n.proxy_socks = "socks.lan:1080".into();
        let env = n.proxy_env();
        let get = |k: &str| env.iter().find(|(key, _)| *key == k).map(|(_, v)| v.clone());
        assert_eq!(get("http_proxy").as_deref(), Some("http://10.0.0.1:3128"));
        assert_eq!(get("https_proxy").as_deref(), Some("http://10.0.0.1:3128"), "HTTPS falls back to the HTTP proxy");
        assert_eq!(get("all_proxy").as_deref(), Some("socks5h://socks.lan:1080"));
        assert_eq!(get("no_proxy").as_deref(), Some("localhost,127.0.0.1,::1"));
        let s = Settings { network: n.clone(), ..Default::default() };
        assert_eq!(Settings::from_toml(&s.to_toml()).network, n);
    }

    #[test]
    fn devices_chosen_inf_sets_windows_and_is_kept() {
        let mut d = Devices::default();
        d.set_inf(0x1532, 0x0084, "SN1", "/c/windows/inf/oem3.inf");
        assert_eq!(d.driver_for(0x1532, 0x0084, "SN1"), DriverStyle::Windows);
        assert_eq!(d.inf_for(0x1532, 0x0084, "SN1"), "/c/windows/inf/oem3.inf");
        d.set_inf(0x1532, 0x0084, "SN1", "");
        assert_eq!(d.inf_for(0x1532, 0x0084, "SN1"), "");
        assert_eq!(d.usb.len(), 1);
    }

    #[test]
    fn devices_usb_roundtrip_priority_and_removal() {
        let dir = tempfile::tempdir().unwrap();

        // Legacy TOML without [devices] loads cleanly with default Linux behaviour.
        let legacy = Settings::from_toml("[appearance]\ndark = true\n");
        assert!(legacy.devices.usb.is_empty());
        assert_eq!(legacy.devices.driver_for(0x1532, 0x0084, "SN1"), DriverStyle::Linux);

        // Save / load roundtrip.
        let mut s = Settings::default();
        s.devices.set_driver(0x1532, 0x0084, "SN1", DriverStyle::Windows);
        assert_eq!(s.devices.usb.len(), 1);
        assert_eq!(s.devices.driver_for(0x1532, 0x0084, "SN1"), DriverStyle::Windows);
        assert_eq!(s.devices.driver_for(0x1532, 0x0084, "SN2"), DriverStyle::Linux);

        s.save(dir.path()).unwrap();
        let loaded = Settings::load(dir.path());
        assert_eq!(loaded.devices, s.devices);
        assert_eq!(loaded.devices.driver_for(0x1532, 0x0084, "SN1"), DriverStyle::Windows);

        // Serial rule takes precedence over wildcard (empty serial) rule.
        let mut d = Devices {
            usb: vec![
                UsbRule {
                    vendor_id: 0x046d,
                    product_id: 0xc52b,
                    serial: String::new(),
                    driver: DriverStyle::Windows,
                    inf: String::new(),
                },
                UsbRule {
                    vendor_id: 0x046d,
                    product_id: 0xc52b,
                    serial: "MOUSE-A".into(),
                    driver: DriverStyle::Linux,
                    inf: String::new(),
                },
            ],
        };
        assert_eq!(d.driver_for(0x046d, 0xc52b, "MOUSE-A"), DriverStyle::Linux);
        assert_eq!(d.driver_for(0x046d, 0xc52b, "MOUSE-B"), DriverStyle::Windows);
        assert_eq!(d.driver_for(0x046d, 0xc52b, ""), DriverStyle::Windows);

        // Setting Linux removes the matching rule so defaults are not stored.
        d.set_driver(0x046d, 0xc52b, "", DriverStyle::Linux);
        assert_eq!(d.usb.len(), 1);
        d.set_driver(0x046d, 0xc52b, "MOUSE-A", DriverStyle::Linux);
        assert!(d.usb.is_empty());
        assert_eq!(d.driver_for(0x046d, 0xc52b, "MOUSE-A"), DriverStyle::Linux);
    }

    #[test]
    fn icons_overrides_roundtrip_and_normalization() {
        let dir = tempfile::tempdir().unwrap();

        // Legacy TOML without [icons] loads with empty overrides.
        let legacy = Settings::from_toml("[appearance]\ndark = false\n");
        assert!(legacy.icons.overrides.is_empty());

        let mut s = Settings::default();
        s.icons.set("org.gnome.Calculator.desktop", "/home/user/.local/share/icons/favor-custom/org.gnome.calculator.png");
        s.icons.set("/home/user/Games/App.exe", "/home/user/.local/share/icons/favor-custom/file-app.png");
        assert!(s.icons.has_override("org.gnome.Calculator"));
        assert!(s.icons.has_override("org.gnome.calculator.desktop"));
        assert_eq!(
            s.icons.get("org.gnome.Calculator"),
            Some("/home/user/.local/share/icons/favor-custom/org.gnome.calculator.png")
        );
        assert_eq!(
            s.icons.get("/home/user/Games/App.exe"),
            Some("/home/user/.local/share/icons/favor-custom/file-app.png")
        );

        s.save(dir.path()).unwrap();
        let loaded = Settings::load(dir.path());
        assert_eq!(loaded.icons, s.icons);

        let removed = s.icons.remove("org.gnome.Calculator");
        assert_eq!(
            removed.as_deref(),
            Some("/home/user/.local/share/icons/favor-custom/org.gnome.calculator.png")
        );
        assert!(!s.icons.has_override("org.gnome.Calculator"));
        assert_eq!(Icons::safe_filename_stem("favorwin-fl-studio-2026.desktop"), "favorwin-fl-studio-2026");
        assert!(Icons::safe_filename_stem("/tmp/My App.exe").starts_with("file-my-app-"));
    }

    #[test]
    fn updates_defaults_roundtrip_and_legacy_toml() {
        let def = Settings::default();
        assert!(def.updates.auto_check);
        assert!(def.updates.auto_install);
        assert_eq!(def.updates.last_check, 0);

        // Legacy TOML without [updates] defaults to auto_check=true, auto_install=true, last_check=0.
        let legacy = Settings::from_toml("[appearance]\ndark = false\n");
        assert_eq!(legacy.updates, Updates::default());

        let mut s = Settings::default();
        s.updates.auto_check = true;
        s.updates.auto_install = false;
        s.updates.last_check = 1_765_000_123;
        let raw = s.to_toml();
        assert!(raw.contains("[updates]"));
        assert!(raw.contains("auto_install = false"));
        assert!(raw.contains("last_check = 1765000123"));
        assert_eq!(Settings::from_toml(&raw), s);
    }
}

#[cfg(test)]
mod dock_seed_tests {

    #[test]
    fn old_files_get_the_touchpad_while_typing_default_once() {
        // A file from before 0.6.6: the old default saved explicitly.
        let old = Settings::from_toml("[pointer]\ndisable_while_typing = true\n");
        assert!(!old.pointer.disable_while_typing);
        // Turned on again afterwards: the choice stays.
        let mut s = old.clone();
        s.pointer.disable_while_typing = true;
        let again = Settings::from_toml(&s.to_toml());
        assert!(again.pointer.disable_while_typing);
    }

    use super::*;

    #[test]
    fn the_image_names_its_browser() {
        assert_eq!(super::browser_of(""), "favor-browser");
        assert_eq!(super::browser_of("[Default Applications]\ntext/html=x.desktop\nx-scheme-handler/https=other.desktop;y.desktop\n"), "other");
        assert_eq!(super::browser_of("x-scheme-handler/https=\n"), "favor-browser");
    }

    #[test]
    fn the_browser_is_pinned_once_after_the_launcher() {
        let browser = system_browser();
        let mut d = Dock { pinned: vec!["favor-launcher".into(), "favor-files".into()], seeded: vec![], ..Dock::default() };
        d.apply_seeds();
        assert_eq!(d.pinned, vec!["favor-launcher", browser, "favor-files"]);
        // Unpinned later: stays unpinned.
        d.pinned.retain(|p| p != browser);
        d.apply_seeds();
        assert!(!d.pinned.iter().any(|p| p == browser));
        assert_eq!(Dock::default().pinned[1], browser);
        let mut old = Dock { pinned: vec!["favor-files".into(), "firefox".into()], seeded: vec!["firefox".into()], ..Dock::default() };
        old.apply_seeds();
        assert_eq!((old.pinned.len(), old.seeded.len()), (2, 2));
    }
}
