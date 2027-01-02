//! Persistent configuration and path layout for `favor-droid`.
//!
//! Layout on FavorOS (see `docs/ANDROID-PLAN.md`):
//! - Shared read-only Android images: `/var/lib/favoros/android/images/<arch>/{system.img,vendor.img}`
//! - Shared optional overlays (not part of base image):
//!   - `/var/lib/favoros/android/overlay/gapps/<variant>/` (`gapps` / `microg`)
//! - Per-user state, data, apps, Google account:
//!   - `/var/lib/favoros/android/users/<user>/config.toml`
//!   - `/var/lib/favoros/android/users/<user>/data/`
//! - Runtime per-user directory:
//!   - `/run/favor-droid/<user>/` (state, PIDs, bridge sockets, binderfs, mountpoints)

use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;
use std::fs;
use std::path::{Path, PathBuf};

/// What happens after the last Android application window closes.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum CloseBehavior {
    /// Stop the Android container completely and free all RAM/CPU (default).
    Stop,
    /// Freeze the container via cgroup v2 freezer (0% CPU, instant resume).
    Background,
}

impl Default for CloseBehavior {
    fn default() -> Self {
        Self::Stop
    }
}

/// Permission policy for sensitive host devices (camera, microphone, geolocation).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum PermDecision {
    Ask,
    Allow,
    Deny,
    /// The program never asks for it.
    None,
}

impl Default for PermDecision {
    fn default() -> Self {
        Self::Ask
    }
}

impl PermDecision {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Ask => "ask",
            Self::Allow => "allow",
            Self::Deny => "deny",
            Self::None => "none",
        }
    }

    pub fn parse(s: &str) -> Option<Self> {
        match s.trim().to_ascii_lowercase().as_str() {
            "ask" => Some(Self::Ask),
            "allow" | "grant" | "yes" | "true" => Some(Self::Allow),
            "deny" | "no" | "false" => Some(Self::Deny),
            "none" => Some(Self::None),
            _ => None,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PermKind {
    Camera,
    Microphone,
    Location,
}

impl PermKind {
    pub fn parse(s: &str) -> Option<Self> {
        match s.trim().to_ascii_lowercase().as_str() {
            "camera" | "cam" => Some(Self::Camera),
            "microphone" | "mic" | "audio" => Some(Self::Microphone),
            "location" | "geolocation" | "gps" => Some(Self::Location),
            _ => None,
        }
    }

    pub fn as_str(self) -> &'static str {
        match self {
            Self::Camera => "camera",
            Self::Microphone => "microphone",
            Self::Location => "location",
        }
    }
}

/// Google services implementation (GApps default, slot reserved for microG).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum GappsVariant {
    Gapps,
    MicroG,
}

impl Default for GappsVariant {
    fn default() -> Self {
        Self::Gapps
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct AppPermissions {
    #[serde(default)]
    pub camera: PermDecision,
    #[serde(default)]
    pub microphone: PermDecision,
    #[serde(default)]
    pub location: PermDecision,
}

impl Default for AppPermissions {
    fn default() -> Self {
        Self {
            camera: PermDecision::Ask,
            microphone: PermDecision::Ask,
            location: PermDecision::Ask,
        }
    }
}

impl AppPermissions {
    pub fn get(&self, kind: PermKind) -> PermDecision {
        match kind {
            PermKind::Camera => self.camera,
            PermKind::Microphone => self.microphone,
            PermKind::Location => self.location,
        }
    }

    pub fn set(&mut self, kind: PermKind, decision: PermDecision) {
        match kind {
            PermKind::Camera => self.camera = decision,
            PermKind::Microphone => self.microphone = decision,
            PermKind::Location => self.location = decision,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SharedFoldersConfig {
    #[serde(default = "default_true")]
    pub downloads: bool,
    #[serde(default = "default_true")]
    pub documents: bool,
    #[serde(default = "default_true")]
    pub pictures: bool,
    #[serde(default = "default_true")]
    pub music: bool,
    #[serde(default = "default_true")]
    pub videos: bool,
}

fn default_true() -> bool {
    true
}

impl Default for SharedFoldersConfig {
    fn default() -> Self {
        Self {
            downloads: true,
            documents: true,
            pictures: true,
            music: true,
            videos: true,
        }
    }
}

/// Remembered window position and size for an Android app (`ANDROID-PLAN.md` §9).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct WindowGeometry {
    pub x: i32,
    pub y: i32,
    pub width: u32,
    pub height: u32,
}

fn is_zero(n: &u32) -> bool {
    *n == 0
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, Default)]
pub struct AppConfig {
    /// Human-readable label (cached from APK / package manager).
    #[serde(default)]
    pub name: String,
    /// Cached version string.
    #[serde(default)]
    pub version: String,
    /// The number Android compares versions by; 0 while it is not known.
    #[serde(default)]
    pub version_code: u64,
    /// A game, or another program that needs 3D: "automatic" gives it the most powerful card.
    #[serde(default)]
    pub game: bool,
    /// The device this program is shown: `real` or one of `favor_config::devices`; empty: automatic.
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub device: String,
    /// Processor cores this program sees; 0: all.
    #[serde(default, skip_serializing_if = "is_zero")]
    pub cores: u32,
    /// Path to extracted icon on host.
    #[serde(default)]
    pub icon_path: String,
    /// Keeps Android running (unfrozen) while this app is installed and enabled.
    #[serde(default)]
    pub background: bool,
    /// Per-app device permissions (camera, microphone, location).
    #[serde(default)]
    pub permissions: AppPermissions,
    /// Set in Settings while Android was off: told to Android when it starts.
    #[serde(default)]
    pub permissions_pending: bool,
    /// Remembered window placement & size.
    #[serde(default)]
    pub window: Option<WindowGeometry>,
}

/// Per-user FavorOS Android configuration (`/var/lib/favoros/android/users/<user>/config.toml`).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct UserAndroidConfig {
    /// User's chosen policy when the last Android window closes.
    #[serde(default)]
    pub close_behavior: CloseBehavior,
    /// Shared host folders mounted into the Android container.
    #[serde(default)]
    pub shared_folders: SharedFoldersConfig,
    /// Whether `adbd` is enabled (strictly bound to 127.0.0.1:5555).
    #[serde(default)]
    pub adb_enabled: bool,
    /// Draw with the video card when the image has a driver for it.
    #[serde(default = "yes")]
    pub gpu: bool,
    /// The video card for Android programs without one of their own (`vvvv:dddd`); empty: automatic.
    #[serde(default)]
    pub card: String,
    /// The device games are shown; empty: the one of `favor_config::devices`.
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub game_device: String,
    /// Devices the user made.
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub devices: BTreeMap<String, favor_config::devices::Device>,
    /// Whether the user has registered their `android_id` with Google.
    #[serde(default)]
    pub google_registered: bool,
    /// Per-package settings keyed by Android package name (e.g. `org.telegram.messenger`).
    #[serde(default)]
    pub apps: BTreeMap<String, AppConfig>,
}

fn yes() -> bool {
    true
}

impl Default for UserAndroidConfig {
    fn default() -> Self {
        Self {
            close_behavior: CloseBehavior::Stop,
            shared_folders: SharedFoldersConfig::default(),
            adb_enabled: false,
            gpu: true,
            card: String::new(),
            game_device: String::new(),
            devices: BTreeMap::new(),
            google_registered: false,
            apps: BTreeMap::new(),
        }
    }
}

impl UserAndroidConfig {
    /// What decides which device a program is shown.
    pub fn device_choices(&self) -> favor_config::devices::Choices {
        let app = |a: &AppConfig| favor_config::devices::AppChoice { name: a.name.clone(), game: a.game, device: a.device.clone(), cores: a.cores };
        favor_config::devices::Choices {
            game_device: self.game_device.clone(),
            devices: self.devices.clone(),
            apps: self.apps.iter().map(|(p, a)| (p.clone(), app(a))).collect(),
        }
    }

    /// Packages that currently have "Run in background" enabled.
    pub fn background_apps(&self) -> Vec<(&str, &AppConfig)> {
        self.apps
            .iter()
            .filter(|(_, cfg)| cfg.background)
            .map(|(pkg, cfg)| (pkg.as_str(), cfg))
            .collect()
    }

    /// True when the close-behavior toggle must be locked to "Keep running in background"
    /// because at least one app has background execution enabled (`59.8`).
    pub fn close_behavior_locked(&self) -> bool {
        self.apps.values().any(|a| a.background)
    }

    /// Effective close behavior taking background-enabled apps into account.
    pub fn effective_close_behavior(&self) -> CloseBehavior {
        if self.close_behavior_locked() {
            CloseBehavior::Background
        } else {
            self.close_behavior
        }
    }

    /// True when the container must remain fully awake (not frozen) even with 0 open windows.
    pub fn must_stay_awake(&self) -> bool {
        self.close_behavior_locked()
    }

    /// Held from reading the settings to writing them back: the desktop's commands and the service
    /// that answers Android change them at the same time.
    pub fn lock(path: &Path) -> Option<fs::File> {
        fs::create_dir_all(path.parent()?).ok()?;
        let file = fs::File::create(path.with_extension("lock")).ok()?;
        file.lock().ok()?;
        Some(file)
    }

    pub fn load(path: &Path) -> Self {
        let Ok(raw) = fs::read_to_string(path) else {
            return Self::default();
        };
        toml::from_str(&raw).unwrap_or_default()
    }

    pub fn save(&self, path: &Path) -> Result<(), String> {
        if let Some(parent) = path.parent() {
            fs::create_dir_all(parent)
                .map_err(|e| format!("create {}: {e}", parent.display()))?;
        }
        let text = toml::to_string_pretty(self).map_err(|e| format!("serialize config: {e}"))?;
        let tmp = path.with_extension("toml.tmp");
        fs::write(&tmp, text).map_err(|e| format!("write {}: {e}", tmp.display()))?;
        fs::rename(&tmp, path).map_err(|e| format!("rename {}: {e}", path.display()))
    }
}

/// System-wide Android runtime metadata (`/var/lib/favoros/android/system.toml`).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, Default)]
pub struct SystemAndroidConfig {
    /// Google services variant (`gapps` or `microg`).
    #[serde(default)]
    pub gapps_variant: GappsVariant,
}

impl SystemAndroidConfig {
    pub fn load(path: &Path) -> Self {
        let Ok(raw) = fs::read_to_string(path) else {
            return Self::default();
        };
        toml::from_str(&raw).unwrap_or_default()
    }
}

/// Canonical architecture tag used by FavorOS Android images (`x86_64` or `arm64`).
pub fn host_arch() -> &'static str {
    match std::env::consts::ARCH {
        "aarch64" => "arm64",
        other => other,
    }
}

/// Image identifier for the status.
pub fn android_image_id(version: &str, arch: &str) -> String {
    format!("android-{version}-{arch}")
}

/// The first image of ours for x86_64 with Digitalis, the translator of ARM programs, inside.
const FIRST_WITH_TRANSLATOR: u32 = 2;

/// Whether this Android runs programs made only for ARM. The number of our image is the last part
/// of its version (`android/REVISION`, it only grows): `android-17.0.0_r2.2`.
pub fn runs_arm(arch: &str, image_version: &str) -> bool {
    arch != "x86_64" || image_number(image_version) >= FIRST_WITH_TRANSLATOR
}

/// Whether this processor runs 32-bit programs: newer ARM ones do not have that mode at all. The
/// kernel refuses the 32-bit personality there.
pub fn runs_32_bit() -> bool {
    if cfg!(not(target_arch = "aarch64")) {
        return true;
    }
    const PER_LINUX32: libc::c_ulong = 0x0008;
    // SAFETY: only this thread's personality is touched, and it is put back.
    unsafe {
        let before = libc::personality(0xffff_ffff);
        let ok = libc::personality(PER_LINUX32) != -1;
        if ok && before != -1 {
            libc::personality(before as libc::c_ulong);
        }
        ok
    }
}

/// Our number of an Android image, 0 for one without it.
pub fn image_number(image_version: &str) -> u32 {
    image_version.rsplit('.').next().and_then(|n| n.parse().ok()).unwrap_or(0)
}

/// Root directory for all FavorOS Android state (overridable via `FAVOR_ANDROID_ROOT` for tests).
pub fn android_root() -> PathBuf {
    if let Ok(p) = std::env::var("FAVOR_ANDROID_ROOT") {
        if !p.is_empty() {
            return PathBuf::from(p);
        }
    }
    favor_config::favor_root().join("android")
}

/// Android is a part of the system image: it comes, changes and goes back with the system. Tests with
/// a root of their own (`FAVOR_ANDROID_ROOT`) bring the images in it.
fn images_dir(arch: &str) -> PathBuf {
    match std::env::var_os("FAVOR_ANDROID_ROOT").is_some_and(|p| !p.is_empty()) {
        true => android_root().join("images").join(arch),
        false => PathBuf::from("/usr/share/favoros/android"),
    }
}

/// Runtime root directory (overridable via `FAVOR_ANDROID_RUN` for tests).
pub fn runtime_root() -> PathBuf {
    if let Ok(p) = std::env::var("FAVOR_ANDROID_RUN") {
        if !p.is_empty() {
            return PathBuf::from(p);
        }
    }
    PathBuf::from("/run/favor-droid")
}

/// Resolved paths for a specific FavorOS user's Android instance.
#[derive(Debug, Clone)]
pub struct UserPaths {
    pub user: String,
    pub uid: u32,
    pub gid: u32,
    pub home: PathBuf,
    pub arch: String,
    pub system_root: PathBuf,
    pub images_dir: PathBuf,
    pub system_img: PathBuf,
    pub vendor_img: PathBuf,
    pub gapps_overlay_dir: PathBuf,
    /// Programs of the device's own firmware.
    pub device_overlay_dir: PathBuf,
    pub system_config: PathBuf,
    pub user_dir: PathBuf,
    pub user_config: PathBuf,
    pub data_dir: PathBuf,
    /// Readable state (`state.json`, log).
    pub run_dir: PathBuf,
    /// Closed to everyone but root: users of the PC share numbers with Android system users.
    pub private_dir: PathBuf,
    /// What Android sees as `/run/favor-host`.
    pub share_dir: PathBuf,
    pub rootfs_dir: PathBuf,
    pub binderfs_dir: PathBuf,
    pub bridge_sock: PathBuf,
    pub audio_sock: PathBuf,
    pub log_file: PathBuf,
}

impl UserPaths {
    pub fn for_user(user: &str, uid: u32, gid: u32, home: PathBuf) -> Self {
        let arch = host_arch().to_string();
        let system_root = android_root();
        let images_dir = images_dir(&arch);
        let user_dir = system_root.join("users").join(user);
        let run_dir = runtime_root().join(user);
        let private_dir = run_dir.join("private");
        let share_dir = private_dir.join("host");
        Self {
            user: user.to_string(),
            uid,
            gid,
            home,
            system_img: images_dir.join("system.img"),
            vendor_img: images_dir.join("vendor.img"),
            gapps_overlay_dir: system_root.join("overlay/gapps").join(&arch),
            device_overlay_dir: system_root.join("overlay/device").join(&arch),
            system_config: system_root.join("system.toml"),
            user_config: user_dir.join("config.toml"),
            data_dir: user_dir.join("private/data"),
            rootfs_dir: private_dir.join("rootfs"),
            binderfs_dir: private_dir.join("binderfs"),
            bridge_sock: share_dir.join("bridge.sock"),
            audio_sock: share_dir.join("audio.sock"),
            log_file: run_dir.join("android.log"),
            images_dir,
            system_root,
            user_dir,
            run_dir,
            private_dir,
            share_dir,
            arch,
        }
    }

    /// Resolves the target desktop user (from explicit `--user`, `FAVOR_USER`, `SUDO_USER`, or current user).
    pub fn current(explicit_user: Option<&str>) -> Self {
        let user = explicit_user
            .filter(|s| !s.is_empty())
            .map(str::to_string)
            .or_else(|| std::env::var("FAVOR_USER").ok().filter(|s| !s.is_empty()))
            .or_else(|| std::env::var("SUDO_USER").ok().filter(|s| !s.is_empty() && s != "root"))
            .or_else(|| std::env::var("USER").ok().filter(|s| !s.is_empty() && s != "root"))
            .unwrap_or_else(|| {
                let root = favor_config::favor_root();
                favor_config::users::session_login(&root)
                    .unwrap_or_else(|| favor_config::users::primary_login(&root))
            });

        // Look up via /etc/passwd.
        if let Ok(passwd) = fs::read_to_string("/etc/passwd") {
            for e in favor_config::users::parse_passwd(&passwd) {
                if e.login == user {
                    return Self::for_user(&user, e.uid, e.gid, PathBuf::from(e.home));
                }
            }
        }

        let uid = unsafe { libc::getuid() };
        let gid = unsafe { libc::getgid() };
        let home = favor_config::user_home();
        Self::for_user(&user, uid, gid, home)
    }

    pub fn has_images(&self) -> bool {
        self.system_img.is_file() && self.vendor_img.is_file()
    }

    /// Such as `android-17.0.0_r2.4`; empty without images.
    pub fn image_version(&self) -> String {
        fs::read_to_string(self.images_dir.join("VERSION")).unwrap_or_default().trim().to_string()
    }

    /// Computes total disk usage of a directory recursively (best-effort, bytes).
    pub fn dir_size_bytes(dir: &Path) -> u64 {
        let Ok(rd) = fs::read_dir(dir) else { return 0 };
        let mut total = 0u64;
        for entry in rd.flatten() {
            let Ok(meta) = fs::symlink_metadata(entry.path()) else { continue };
            if meta.is_file() {
                total = total.saturating_add(meta.len());
            } else if meta.is_dir() {
                total = total.saturating_add(Self::dir_size_bytes(&entry.path()));
            }
        }
        total
    }

    pub fn images_size_bytes(&self) -> u64 {
        let s = fs::metadata(&self.system_img).map(|m| m.len()).unwrap_or(0);
        let v = fs::metadata(&self.vendor_img).map(|m| m.len()).unwrap_or(0);
        s.saturating_add(v)
    }

    pub fn data_size_bytes(&self) -> u64 {
        Self::dir_size_bytes(&self.data_dir)
    }
}

pub use favor_sys::extras::clear_casefold;

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn background_app_locks_close_behavior_and_unlocks_when_disabled() {
        let mut cfg = UserAndroidConfig::default();
        assert_eq!(cfg.close_behavior, CloseBehavior::Stop);
        assert!(!cfg.close_behavior_locked());
        assert_eq!(cfg.effective_close_behavior(), CloseBehavior::Stop);

        cfg.apps.insert(
            "org.telegram.messenger".into(),
            AppConfig {
                name: "Telegram".into(),
                background: true,
                ..Default::default()
            },
        );
        assert!(cfg.close_behavior_locked());
        assert_eq!(cfg.effective_close_behavior(), CloseBehavior::Background);
        assert!(cfg.must_stay_awake());
        assert_eq!(cfg.background_apps().len(), 1);

        // Disabling background on the last app returns the switch to user's original choice (Stop).
        cfg.apps.get_mut("org.telegram.messenger").unwrap().background = false;
        assert!(!cfg.close_behavior_locked());
        assert_eq!(cfg.effective_close_behavior(), CloseBehavior::Stop);
        assert!(!cfg.must_stay_awake());
    }

    #[test]
    fn config_roundtrip_preserves_permissions_and_geometry() {
        let tmp = tempfile::tempdir().unwrap();
        let path = tmp.path().join("config.toml");
        let mut cfg = UserAndroidConfig {
            close_behavior: CloseBehavior::Background,
            adb_enabled: true,
            google_registered: true,
            ..Default::default()
        };
        cfg.apps.insert(
            "com.example.app".into(),
            AppConfig {
                name: "Example".into(),
                version: "1.2.3".into(),
                background: true,
                permissions: AppPermissions {
                    camera: PermDecision::Allow,
                    microphone: PermDecision::Deny,
                    location: PermDecision::Ask,
                },
                window: Some(WindowGeometry {
                    x: 120,
                    y: 80,
                    width: 480,
                    height: 860,
                }),
                ..Default::default()
            },
        );
        cfg.save(&path).unwrap();
        let loaded = UserAndroidConfig::load(&path);
        assert_eq!(loaded, cfg);
    }

    #[test]
    fn arm_programs_run_where_the_image_can() {
        assert!(runs_arm("arm64", "android-17.0.0_r2.1"));
        assert!(!runs_arm("x86_64", "android-17.0.0_r2.1"));
        assert!(runs_arm("x86_64", "android-17.0.0_r2.2") && runs_arm("x86_64", "android-18.0.0_r1.12"));
        assert!(!runs_arm("x86_64", "") && !runs_arm("x86_64", "17.0.0_r2-1"));
    }

    #[test]
    fn image_id_format() {
        assert_eq!(android_image_id("17.0.0_r2", "x86_64"), "android-17.0.0_r2-x86_64");
        assert_eq!(android_image_id("17.0.0_r2", "arm64"), "android-17.0.0_r2-arm64");
    }
}
