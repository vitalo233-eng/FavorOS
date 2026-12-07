//! Real Linux & WiLi OS System Settings backend for the GNOME/macOS-style
//! «Настройки системы» application:
//! - Persistent configuration (`<WINOS_ROOT>/system/winos-settings.toml`)
//! - Fast non-blocking sysfs/procfs hardware report (CPU, RAM, GPU/DRM/Vulkan,
//!   displays, ALSA audio cards, battery health, network interfaces, input devices, RAID/disks)
//! - Real live OS actions (CPU power profile / ACPI platform_profile, hostname,
//!   DNS resolvers, DHCP renew, timezone, safe standalone reboot/poweroff)

use std::fs;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};

use crate::theme::AccentPreset;
use crate::wallpaper::{LiveWallpaper, WallpaperFit};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PowerProfile {
    PowerSaver,
    Balanced,
    Performance,
}

impl PowerProfile {
    pub fn label_ru(self) -> &'static str {
        match self {
            PowerProfile::PowerSaver => "Экономия энергии",
            PowerProfile::Balanced => "Сбалансированный",
            PowerProfile::Performance => "Производительность",
        }
    }

    pub fn desc_ru(self) -> &'static str {
        match self {
            PowerProfile::PowerSaver => "Максимальное время работы от батареи, тихий вентилятор",
            PowerProfile::Balanced => "Оптимальный баланс скорости и энергопотребления",
            PowerProfile::Performance => "Максимальные частоты CPU для игр и компиляции",
        }
    }

    pub fn as_key(self) -> &'static str {
        match self {
            PowerProfile::PowerSaver => "power-saver",
            PowerProfile::Balanced => "balanced",
            PowerProfile::Performance => "performance",
        }
    }

    pub fn from_key(s: &str) -> Self {
        match s.trim() {
            "power-saver" | "low-power" | "powersave" => PowerProfile::PowerSaver,
            "performance" => PowerProfile::Performance,
            _ => PowerProfile::Balanced,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum DockStyle {
    Floating,
    Panel,
}

impl DockStyle {
    pub fn as_key(self) -> &'static str {
        match self {
            DockStyle::Floating => "floating",
            DockStyle::Panel => "panel",
        }
    }
    pub fn from_key(s: &str) -> Self {
        match s.trim().to_ascii_lowercase().as_str() {
            "panel" | "taskbar" | "bar" => DockStyle::Panel,
            _ => DockStyle::Floating,
        }
    }
    pub fn label_ru(self) -> &'static str {
        match self {
            DockStyle::Floating => "Плавающий Док",
            DockStyle::Panel => "Полноширинная панель",
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum DockPosition {
    Bottom,
    Left,
    Right,
}

impl DockPosition {
    pub const ALL: [DockPosition; 3] = [
        DockPosition::Bottom,
        DockPosition::Left,
        DockPosition::Right,
    ];
    pub fn as_key(self) -> &'static str {
        match self {
            DockPosition::Bottom => "bottom",
            DockPosition::Left => "left",
            DockPosition::Right => "right",
        }
    }
    pub fn from_key(s: &str) -> Self {
        match s.trim().to_ascii_lowercase().as_str() {
            "left" => DockPosition::Left,
            "right" => DockPosition::Right,
            _ => DockPosition::Bottom,
        }
    }
    pub fn label_ru(self) -> &'static str {
        match self {
            DockPosition::Bottom => "Снизу",
            DockPosition::Left => "Слева",
            DockPosition::Right => "Справа",
        }
    }
    pub fn is_vertical(self) -> bool {
        matches!(self, DockPosition::Left | DockPosition::Right)
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum DockHideMode {
    AlwaysVisible,
    AutoHide,
    IntelliHide,
}

impl DockHideMode {
    pub const ALL: [DockHideMode; 3] = [
        DockHideMode::AlwaysVisible,
        DockHideMode::AutoHide,
        DockHideMode::IntelliHide,
    ];
    pub fn as_key(self) -> &'static str {
        match self {
            DockHideMode::AlwaysVisible => "always",
            DockHideMode::AutoHide => "autohide",
            DockHideMode::IntelliHide => "intellihide",
        }
    }
    pub fn from_key(s: &str) -> Self {
        match s.trim().to_ascii_lowercase().as_str() {
            "autohide" | "auto" => DockHideMode::AutoHide,
            "intellihide" | "smart" => DockHideMode::IntelliHide,
            _ => DockHideMode::AlwaysVisible,
        }
    }
    pub fn label_ru(self) -> &'static str {
        match self {
            DockHideMode::AlwaysVisible => "Всегда виден",
            DockHideMode::AutoHide => "Автоскрытие",
            DockHideMode::IntelliHide => "Умное скрытие",
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TopbarMode {
    AlwaysVisible,
    AutoHide,
    Hidden,
}

impl TopbarMode {
    pub const ALL: [TopbarMode; 3] = [
        TopbarMode::AlwaysVisible,
        TopbarMode::AutoHide,
        TopbarMode::Hidden,
    ];
    pub fn as_key(self) -> &'static str {
        match self {
            TopbarMode::AlwaysVisible => "always",
            TopbarMode::AutoHide => "autohide",
            TopbarMode::Hidden => "hidden",
        }
    }
    pub fn from_key(s: &str) -> Self {
        match s.trim().to_ascii_lowercase().as_str() {
            "autohide" | "auto" => TopbarMode::AutoHide,
            "hidden" | "off" => TopbarMode::Hidden,
            _ => TopbarMode::AlwaysVisible,
        }
    }
    pub fn label_ru(self) -> &'static str {
        match self {
            TopbarMode::AlwaysVisible => "Всегда видна",
            TopbarMode::AutoHide => "Автоскрытие",
            TopbarMode::Hidden => "Скрыта",
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TopbarClockPos {
    Left,
    Center,
    Right,
}

impl TopbarClockPos {
    pub const ALL: [TopbarClockPos; 3] = [
        TopbarClockPos::Left,
        TopbarClockPos::Center,
        TopbarClockPos::Right,
    ];
    pub fn as_key(self) -> &'static str {
        match self {
            TopbarClockPos::Left => "left",
            TopbarClockPos::Center => "center",
            TopbarClockPos::Right => "right",
        }
    }
    pub fn from_key(s: &str) -> Self {
        match s.trim().to_ascii_lowercase().as_str() {
            "left" => TopbarClockPos::Left,
            "right" => TopbarClockPos::Right,
            _ => TopbarClockPos::Center,
        }
    }
    pub fn label_ru(self) -> &'static str {
        match self {
            TopbarClockPos::Left => "Слева",
            TopbarClockPos::Center => "По центру",
            TopbarClockPos::Right => "Справа",
        }
    }
}

/// Hardware GPU acceleration probe result used to decide whether animated live
/// wallpapers should be enabled by default on first boot.
#[derive(Debug, Clone)]
pub struct GpuAccelInfo {
    pub supported: bool,
    /// True when the desktop shell itself is using CPU `tiny-skia` (e.g. `wl_shm` compositor)
    /// even if a real hardware GPU driver is loaded for Vulkan/Wine/Flatpak apps.
    pub shell_software_renderer: bool,
    #[allow(dead_code)]
    pub driver: String,
    pub reason: String,
}

/// Pure testable evaluator for GPU hardware acceleration capability.
pub fn evaluate_gpu_accel(
    drm_drivers: &[String],
    has_render_node: bool,
    force_software: bool,
) -> GpuAccelInfo {
    if force_software {
        return GpuAccelInfo {
            supported: false,
            shell_software_renderer: true,
            driver: "software".to_string(),
            reason: "Программный рендер (принудительный режим)".to_string(),
        };
    }

    const HW_DRIVERS: &[&str] = &[
        "nvidia",
        "amdgpu",
        "radeon",
        "i915",
        "xe",
        "nouveau",
        "vmwgfx",
        "virtio_gpu",
        "virtio-pci",
        "msm",
        "panfrost",
        "panthor",
        "etnaviv",
        "v3d",
        "vc4",
        "lima",
        "iris",
    ];
    const SW_ONLY: &[&str] = &[
        "simple-framebuffer",
        "simpledrm",
        "efifb",
        "vesafb",
        "bochs-drm",
        "bochs",
        "cirrus",
        "ast",
        "mgag200",
        "vkms",
        "vgem",
    ];

    let mut hw_found: Option<String> = None;
    let mut sw_found: Option<String> = None;
    for raw in drm_drivers {
        let low = raw.trim().to_ascii_lowercase();
        if low.is_empty() {
            continue;
        }
        if HW_DRIVERS.iter().any(|h| low.contains(h)) {
            hw_found = Some(raw.clone());
            break;
        }
        if SW_ONLY.iter().any(|s| low.contains(s)) {
            sw_found = Some(raw.clone());
        }
    }

    if let Some(drv) = hw_found {
        if has_render_node {
            return GpuAccelInfo {
                supported: true,
                shell_software_renderer: false,
                driver: drv.clone(),
                reason: format!("GPU-ускорение активно ({drv} + /dev/dri/renderD*)"),
            };
        }
        // Hardware DRM driver present (e.g. NVIDIA KMS or embedded DRM without render node check)
        if drv.to_ascii_lowercase().contains("nvidia") {
            return GpuAccelInfo {
                supported: true,
                shell_software_renderer: false,
                driver: drv.clone(),
                reason: format!("GPU-ускорение активно ({drv})"),
            };
        }
    }

    if has_render_node && sw_found.is_none() {
        return GpuAccelInfo {
            supported: true,
            shell_software_renderer: false,
            driver: "dri-render".to_string(),
            reason: "GPU-ускорение активно (/dev/dri/renderD*)".to_string(),
        };
    }

    let sw_label = sw_found.unwrap_or_else(|| "framebuffer".to_string());
    GpuAccelInfo {
        supported: false,
        shell_software_renderer: true,
        driver: sw_label.clone(),
        reason: format!("Нет аппаратного GPU-ускорения ({sw_label}) — по умолчанию статичный фон"),
    }
}

/// Probes real Linux DRM/KMS sysfs, `/dev/dri/renderD*`, and active `ICED_BACKEND` renderer.
pub fn detect_gpu_acceleration() -> GpuAccelInfo {
    let force_sw = std::env::var("LIBGL_ALWAYS_SOFTWARE").as_deref() == Ok("1")
        || std::env::var("WINOS_FORCE_SW").as_deref() == Ok("1");
    let iced_tiny_skia = std::env::var("ICED_BACKEND")
        .map(|v| v.eq_ignore_ascii_case("tiny-skia"))
        .unwrap_or(false);

    let has_render_node = fs::read_dir("/dev/dri")
        .ok()
        .map(|rd| {
            rd.flatten().any(|e| {
                e.file_name()
                    .to_str()
                    .map(|n| n.starts_with("renderD"))
                    .unwrap_or(false)
            })
        })
        .unwrap_or(false);

    let mut drivers = Vec::new();
    if let Ok(entries) = fs::read_dir("/sys/class/drm") {
        for entry in entries.flatten() {
            let name = entry.file_name().to_string_lossy().into_owned();
            if !name.starts_with("card") || name.contains('-') {
                continue;
            }
            let link = entry.path().join("device").join("driver");
            if let Ok(target) = fs::read_link(&link) {
                if let Some(drv) = target.file_name().and_then(|s| s.to_str()) {
                    drivers.push(drv.to_string());
                }
            }
        }
    }

    let mut info = evaluate_gpu_accel(&drivers, has_render_node, force_sw);
    if iced_tiny_skia {
        info.shell_software_renderer = true;
        if info.supported {
            info.reason = format!(
                "Драйвер GPU ({}) загружен для Vulkan/игр; оболочка на CPU (tiny-skia) — статичный фон по умолчанию для 60 FPS",
                info.driver
            );
        }
    }
    info
}

#[derive(Debug, Clone)]
pub struct PersistedSettings {
    pub dark_mode: bool,
    pub accent: AccentPreset,
    pub wallpaper: LiveWallpaper,
    pub live_wallpaper: bool,
    pub live_wallpaper_explicit: bool,
    /// Path to user-selected custom image wallpaper (empty = use live wallpaper theme)
    pub custom_wallpaper_path: String,
    pub wallpaper_fit: WallpaperFit,
    pub user_name: String,
    pub avatar_id: usize,
    pub auto_login: bool,
    pub password_hash: String,
    pub hostname: String,
    pub timezone: String,
    pub power_profile: PowerProfile,
    pub tap_to_click: bool,
    pub natural_scroll: bool,
    // Dock & Panel settings
    pub dock_style: DockStyle,
    pub dock_position: DockPosition,
    pub dock_hide_mode: DockHideMode,
    pub dock_icon_size: f32,
    pub dock_magnification: bool,
    pub dock_magnification_boost: f32,
    pub dock_opacity: f32,
    pub dock_reveal_delay_ms: u16,
    pub dock_show_pinned: bool,
    pub dock_show_indicators: bool,
    // Topbar settings
    pub topbar_mode: TopbarMode,
    pub topbar_floating: bool,
    pub topbar_height: u16,
    pub topbar_opacity: f32,
    pub topbar_clock_pos: TopbarClockPos,
    pub topbar_show_date: bool,
    pub topbar_show_seconds: bool,
    pub topbar_show_workspaces: bool,
    pub topbar_show_app_title: bool,
    pub topbar_show_battery_pct: bool,
    pub topbar_show_layout: bool,
    pub night_light: bool,
    pub clock_24h: bool,
    pub dns_primary: String,
    pub dns_secondary: String,
}

impl Default for PersistedSettings {
    fn default() -> Self {
        let gpu_accel = detect_gpu_acceleration();
        Self {
            dark_mode: true,
            accent: AccentPreset::Ocean,
            wallpaper: LiveWallpaper::OviAurora,
            live_wallpaper: gpu_accel.supported && !gpu_accel.shell_software_renderer,
            live_wallpaper_explicit: false,
            custom_wallpaper_path: String::new(),
            wallpaper_fit: WallpaperFit::Cover,
            user_name: String::new(),
            avatar_id: 0,
            auto_login: true,
            password_hash: String::new(),
            hostname: read_current_hostname(),
            timezone: "Europe/Moscow".to_string(),
            power_profile: detect_current_power_profile(),
            tap_to_click: true,
            natural_scroll: true,
            dock_style: DockStyle::Floating,
            dock_position: DockPosition::Bottom,
            dock_hide_mode: DockHideMode::AlwaysVisible,
            dock_icon_size: 42.0,
            dock_magnification: true,
            dock_magnification_boost: 13.0,
            dock_opacity: 0.74,
            dock_reveal_delay_ms: 0,
            dock_show_pinned: true,
            dock_show_indicators: true,
            topbar_mode: TopbarMode::AlwaysVisible,
            topbar_floating: false,
            topbar_height: 34,
            topbar_opacity: 0.72,
            topbar_clock_pos: TopbarClockPos::Center,
            topbar_show_date: true,
            topbar_show_seconds: false,
            topbar_show_workspaces: true,
            topbar_show_app_title: true,
            topbar_show_battery_pct: true,
            topbar_show_layout: true,
            night_light: false,
            clock_24h: true,
            dns_primary: "1.1.1.1".to_string(),
            dns_secondary: "8.8.8.8".to_string(),
        }
    }
}

impl PersistedSettings {
    pub fn has_password(&self) -> bool {
        !self.password_hash.trim().is_empty()
    }

    #[allow(dead_code)]
    pub fn has_custom_wallpaper(&self) -> bool {
        !self.custom_wallpaper_path.trim().is_empty()
    }

    pub fn settings_path(winos_root: &Path) -> PathBuf {
        winos_root.join("system").join("winos-settings.toml")
    }

    pub fn load(winos_root: &Path) -> Self {
        let mut cfg = Self::default();
        // Inherit initial user profile, password hash, and auto-login from installer config
        let install_candidates = [
            winos_root.join("system").join("winos-install.toml"),
            PathBuf::from("/etc/winos/winos-install.toml"),
        ];
        for cand in install_candidates {
            if let Ok(raw) = fs::read_to_string(&cand) {
                cfg.apply_install_toml(&raw);
                break;
            }
        }
        let path = Self::settings_path(winos_root);
        if let Ok(raw) = fs::read_to_string(&path) {
            cfg.apply_toml(&raw);
            // Migrate legacy settings saved before shell_software_renderer detection:
            // if running on CPU tiny-skia and the user did NOT explicitly toggle live wallpaper,
            // default to crisp static wallpaper so the desktop never lags after login.
            let gpu_accel = detect_gpu_acceleration();
            if gpu_accel.shell_software_renderer && !cfg.live_wallpaper_explicit {
                cfg.live_wallpaper = false;
            }
        }
        cfg
    }

    /// Applies initial installer choices (`winos-install.toml`) as defaults prior to `winos-settings.toml`.
    pub fn apply_install_toml(&mut self, raw: &str) {
        for line in raw.lines() {
            let trimmed = line.trim();
            if trimmed.is_empty() || trimmed.starts_with('#') || trimmed.starts_with('[') {
                continue;
            }
            let Some((k, v)) = trimmed.split_once('=') else {
                continue;
            };
            let key = k.trim();
            let val = v.trim().trim_matches('"');
            match key {
                "user" if !val.is_empty() => self.user_name = val.to_string(),
                "hostname" if !val.is_empty() => self.hostname = val.to_string(),
                "timezone" if !val.is_empty() => {
                    if let Some(clean) = val.split_whitespace().next() {
                        self.timezone = clean.to_string();
                    }
                }
                "theme" => self.dark_mode = val != "light",
                "profile" => {
                    self.power_profile = match val {
                        "gaming" | "performance" => PowerProfile::Performance,
                        "power-saver" | "low-power" => PowerProfile::PowerSaver,
                        _ => PowerProfile::Balanced,
                    };
                }
                "auto_login" => self.auto_login = val == "true",
                "password_hash" => self.password_hash = val.to_string(),
                _ => {}
            }
        }
    }

    pub fn apply_toml(&mut self, raw: &str) {
        for line in raw.lines() {
            let trimmed = line.trim();
            if trimmed.is_empty() || trimmed.starts_with('#') {
                continue;
            }
            let Some((k, v)) = trimmed.split_once('=') else {
                continue;
            };
            let key = k.trim();
            let val = v.trim().trim_matches('"');
            match key {
                "dark_mode" => self.dark_mode = val == "true",
                "accent" => {
                    self.accent = match val {
                        "Violet" => AccentPreset::Violet,
                        "Emerald" => AccentPreset::Emerald,
                        "Coral" => AccentPreset::Coral,
                        _ => AccentPreset::Ocean,
                    };
                }
                "wallpaper" => self.wallpaper = LiveWallpaper::from_key(val),
                "live_wallpaper" => self.live_wallpaper = val == "true",
                "live_wallpaper_explicit" => self.live_wallpaper_explicit = val == "true",
                "custom_wallpaper_path" => self.custom_wallpaper_path = val.to_string(),
                "wallpaper_fit" => self.wallpaper_fit = WallpaperFit::from_key(val),
                "user_name" if !val.is_empty() => self.user_name = val.to_string(),
                "avatar_id" => {
                    if let Ok(id) = val.parse::<usize>() {
                        self.avatar_id = id % 20;
                    }
                }
                "auto_login" => self.auto_login = val == "true",
                "password_hash" => self.password_hash = val.to_string(),
                "hostname" if !val.is_empty() => self.hostname = val.to_string(),
                "timezone" if !val.is_empty() => self.timezone = val.to_string(),
                "power_profile" => self.power_profile = PowerProfile::from_key(val),
                "tap_to_click" => self.tap_to_click = val == "true",
                "natural_scroll" => self.natural_scroll = val == "true",
                "dock_style" => self.dock_style = DockStyle::from_key(val),
                "dock_position" => self.dock_position = DockPosition::from_key(val),
                "dock_hide_mode" => self.dock_hide_mode = DockHideMode::from_key(val),
                "dock_icon_size" => {
                    if let Ok(sz) = val.parse::<f32>() {
                        self.dock_icon_size = sz.clamp(32.0, 64.0);
                    }
                }
                "dock_magnification" => self.dock_magnification = val == "true",
                "dock_magnification_boost" => {
                    if let Ok(b) = val.parse::<f32>() {
                        self.dock_magnification_boost = b.clamp(6.0, 22.0);
                    }
                }
                "dock_opacity" => {
                    if let Ok(op) = val.parse::<f32>() {
                        self.dock_opacity = op.clamp(0.35, 1.0);
                    }
                }
                "dock_reveal_delay_ms" => {
                    if let Ok(ms) = val.parse::<u16>() {
                        self.dock_reveal_delay_ms = ms.min(500);
                    }
                }
                "dock_show_pinned" => self.dock_show_pinned = val == "true",
                "dock_show_indicators" => self.dock_show_indicators = val == "true",
                "topbar_mode" => self.topbar_mode = TopbarMode::from_key(val),
                "topbar_floating" => self.topbar_floating = val == "true",
                "topbar_height" => {
                    if let Ok(h) = val.parse::<u16>() {
                        self.topbar_height = h.clamp(28, 42);
                    }
                }
                "topbar_opacity" => {
                    if let Ok(op) = val.parse::<f32>() {
                        self.topbar_opacity = op.clamp(0.25, 1.0);
                    }
                }
                "topbar_clock_pos" => self.topbar_clock_pos = TopbarClockPos::from_key(val),
                "topbar_show_date" => self.topbar_show_date = val == "true",
                "topbar_show_seconds" => self.topbar_show_seconds = val == "true",
                "topbar_show_workspaces" => self.topbar_show_workspaces = val == "true",
                "topbar_show_app_title" => self.topbar_show_app_title = val == "true",
                "topbar_show_battery_pct" => self.topbar_show_battery_pct = val == "true",
                "topbar_show_layout" => self.topbar_show_layout = val == "true",
                "night_light" => self.night_light = val == "true",
                "clock_24h" => self.clock_24h = val == "true",
                "dns_primary" if !val.is_empty() => self.dns_primary = val.to_string(),
                "dns_secondary" => self.dns_secondary = val.to_string(),
                _ => {}
            }
        }
    }

    pub fn to_toml(&self) -> String {
        let accent_str = match self.accent {
            AccentPreset::Ocean => "Ocean",
            AccentPreset::Violet => "Violet",
            AccentPreset::Emerald => "Emerald",
            AccentPreset::Coral => "Coral",
        };
        format!(
            "# WiLi OS v0.5 System Settings (auto-generated by Настройки системы)\n\
             dark_mode = {}\n\
             accent = \"{}\"\n\
             wallpaper = \"{}\"\n\
             live_wallpaper = {}\n\
             live_wallpaper_explicit = {}\n\
             custom_wallpaper_path = \"{}\"\n\
             wallpaper_fit = \"{}\"\n\
             user_name = \"{}\"\n\
             avatar_id = {}\n\
             auto_login = {}\n\
             password_hash = \"{}\"\n\
             hostname = \"{}\"\n\
             timezone = \"{}\"\n\
             power_profile = \"{}\"\n\
             tap_to_click = {}\n\
             natural_scroll = {}\n\
             dock_style = \"{}\"\n\
             dock_position = \"{}\"\n\
             dock_hide_mode = \"{}\"\n\
             dock_icon_size = {:.1}\n\
             dock_magnification = {}\n\
             dock_magnification_boost = {:.1}\n\
             dock_opacity = {:.2}\n\
             dock_reveal_delay_ms = {}\n\
             dock_show_pinned = {}\n\
             dock_show_indicators = {}\n\
             topbar_mode = \"{}\"\n\
             topbar_floating = {}\n\
             topbar_height = {}\n\
             topbar_opacity = {:.2}\n\
             topbar_clock_pos = \"{}\"\n\
             topbar_show_date = {}\n\
             topbar_show_seconds = {}\n\
             topbar_show_workspaces = {}\n\
             topbar_show_app_title = {}\n\
             topbar_show_battery_pct = {}\n\
             topbar_show_layout = {}\n\
             night_light = {}\n\
             clock_24h = {}\n\
             dns_primary = \"{}\"\n\
             dns_secondary = \"{}\"\n",
            self.dark_mode,
            accent_str,
            self.wallpaper.as_key(),
            self.live_wallpaper,
            self.live_wallpaper_explicit,
            self.custom_wallpaper_path.replace('"', ""),
            self.wallpaper_fit.as_key(),
            self.user_name.replace('"', ""),
            self.avatar_id % 20,
            self.auto_login,
            self.password_hash.replace('"', ""),
            self.hostname.replace('"', ""),
            self.timezone.replace('"', ""),
            self.power_profile.as_key(),
            self.tap_to_click,
            self.natural_scroll,
            self.dock_style.as_key(),
            self.dock_position.as_key(),
            self.dock_hide_mode.as_key(),
            self.dock_icon_size.clamp(32.0, 64.0),
            self.dock_magnification,
            self.dock_magnification_boost.clamp(6.0, 22.0),
            self.dock_opacity.clamp(0.35, 1.0),
            self.dock_reveal_delay_ms.min(500),
            self.dock_show_pinned,
            self.dock_show_indicators,
            self.topbar_mode.as_key(),
            self.topbar_floating,
            self.topbar_height.clamp(28, 42),
            self.topbar_opacity.clamp(0.25, 1.0),
            self.topbar_clock_pos.as_key(),
            self.topbar_show_date,
            self.topbar_show_seconds,
            self.topbar_show_workspaces,
            self.topbar_show_app_title,
            self.topbar_show_battery_pct,
            self.topbar_show_layout,
            self.night_light,
            self.clock_24h,
            self.dns_primary.replace('"', ""),
            self.dns_secondary.replace('"', ""),
        )
    }

    pub fn save(&self, winos_root: &Path) -> Result<(), String> {
        let path = Self::settings_path(winos_root);
        if let Some(parent) = path.parent() {
            fs::create_dir_all(parent).map_err(|e| format!("mkdir {}: {e}", parent.display()))?;
        }
        fs::write(&path, self.to_toml())
            .map_err(|e| format!("Не удалось сохранить {}: {e}", path.display()))
    }
}

/// Returns true if `path` has a supported custom wallpaper image extension.
pub fn is_supported_wallpaper_file(path: &Path) -> bool {
    let Some(ext) = path.extension().and_then(|e| e.to_str()) else {
        return false;
    };
    matches!(
        ext.to_ascii_lowercase().as_str(),
        "png" | "jpg" | "jpeg" | "webp" | "bmp"
    )
}

/// Scans standard WiLi OS & Linux picture folders for user wallpaper images.
pub fn scan_user_wallpapers(winos_root: &Path, user_name: &str) -> Vec<PathBuf> {
    let user_dir = winos_root.join("drive_c").join("Users").join(user_name);
    let mut search_dirs = vec![
        user_dir.join("Pictures"),
        user_dir.join("Desktop"),
        user_dir.join("Downloads"),
    ];
    if let Ok(home) = std::env::var("HOME") {
        let h = PathBuf::from(home);
        search_dirs.push(h.join("Pictures"));
        search_dirs.push(h.join("Изображения"));
        search_dirs.push(h.join("Downloads"));
        search_dirs.push(h.join("Загрузки"));
    }
    search_dirs.push(PathBuf::from("/usr/share/backgrounds"));

    let mut found = Vec::new();
    let mut seen = std::collections::HashSet::new();
    for dir in search_dirs {
        let Ok(rd) = fs::read_dir(&dir) else {
            continue;
        };
        for entry in rd.flatten() {
            let p = entry.path();
            if p.is_file() && is_supported_wallpaper_file(&p) && seen.insert(p.clone()) {
                found.push(p);
                if found.len() >= 24 {
                    return found;
                }
            }
        }
    }
    found.sort();
    found
}

/// Lists subdirectories and supported image files inside `dir` for the built-in
/// WiLi OS Wallpaper File Picker (`(display_name, path, is_dir)`).
pub fn list_wallpaper_browser_entries(dir: &Path) -> Vec<(String, PathBuf, bool)> {
    let Ok(rd) = fs::read_dir(dir) else {
        return Vec::new();
    };
    let mut dirs = Vec::new();
    let mut imgs = Vec::new();
    for entry in rd.flatten() {
        let p = entry.path();
        let name = entry.file_name().to_string_lossy().into_owned();
        if name.starts_with('.') {
            continue;
        }
        if p.is_dir() {
            dirs.push((name, p, true));
        } else if p.is_file() && is_supported_wallpaper_file(&p) {
            imgs.push((name, p, false));
        }
    }
    dirs.sort_by(|a, b| a.0.to_lowercase().cmp(&b.0.to_lowercase()));
    imgs.sort_by(|a, b| a.0.to_lowercase().cmp(&b.0.to_lowercase()));
    dirs.extend(imgs);
    dirs.truncate(60);
    dirs
}

#[derive(Debug, Clone)]
pub struct GpuInfo {
    pub slot: String,
    pub vendor: String,
    pub driver: String,
    pub device_id: String,
}

#[derive(Debug, Clone)]
pub struct DisplayOutputInfo {
    pub connector: String,
    pub preferred_mode: String,
}

#[derive(Debug, Clone)]
pub struct NetIfaceInfo {
    pub name: String,
    pub is_wifi: bool,
    pub operstate: String,
    pub ipv4: Option<String>,
    pub mac: String,
    pub speed_mbps: Option<u32>,
}

#[derive(Debug, Clone)]
pub struct AudioCardInfo {
    pub index: String,
    pub name: String,
}

#[derive(Debug, Clone)]
pub struct BatteryDetails {
    pub name: String,
    pub percent: u8,
    pub status: String,
    pub health_pct: Option<u8>,
    pub power_watts: Option<f32>,
}

#[derive(Debug, Clone)]
pub struct StorageDiskInfo {
    pub name: String,
    pub model: String,
    pub size_gb: f64,
    pub kind: String,
}

#[derive(Debug, Clone)]
pub struct SystemHardwareReport {
    pub hostname: String,
    pub kernel_release: String,
    pub cpu_model: String,
    pub cpu_cores: usize,
    pub ram_total_gb: f64,
    pub ram_used_gb: f64,
    pub gpus: Vec<GpuInfo>,
    pub displays: Vec<DisplayOutputInfo>,
    pub vulkan_icds: Vec<String>,
    pub audio_cards: Vec<AudioCardInfo>,
    pub battery: Option<BatteryDetails>,
    pub net_ifaces: Vec<NetIfaceInfo>,
    pub dns_servers: Vec<String>,
    pub input_devices: Vec<String>,
    pub disks: Vec<StorageDiskInfo>,
    pub raid_summary: Option<String>,
    pub has_ntsync: bool,
    pub has_winos_nt: bool,
    pub has_binfmt_pe: bool,
    pub has_nvidia_smi: bool,
}

impl SystemHardwareReport {
    /// Fast (<3 ms) pure sysfs/procfs hardware probe — never blocks the UI thread.
    pub fn probe() -> Self {
        let hostname = read_current_hostname();
        let kernel_release = fs::read_to_string("/proc/sys/kernel/osrelease")
            .map(|s| s.trim().to_string())
            .unwrap_or_else(|_| "7.3.8".to_string());
        let (cpu_model, cpu_cores) = read_cpu_info();
        let (ram_total_gb, ram_used_gb) = read_ram_info();
        let gpus = probe_pci_gpus();
        let displays = probe_drm_outputs();
        let vulkan_icds = probe_vulkan_icds();
        let audio_cards = probe_audio_cards();
        let battery = probe_battery_details();
        let net_ifaces = probe_network_interfaces();
        let dns_servers = read_dns_servers();
        let input_devices = probe_input_devices();
        let disks = probe_block_disks();
        let raid_summary = read_mdstat_summary();

        Self {
            hostname,
            kernel_release,
            cpu_model,
            cpu_cores,
            ram_total_gb,
            ram_used_gb,
            gpus,
            displays,
            vulkan_icds,
            audio_cards,
            battery,
            net_ifaces,
            dns_servers,
            input_devices,
            disks,
            raid_summary,
            has_ntsync: Path::new("/dev/ntsync").exists(),
            has_winos_nt: Path::new("/dev/winos_nt").exists(),
            has_binfmt_pe: Path::new("/sys/module/binfmt_pe").exists()
                || Path::new("/proc/sys/fs/binfmt_misc/WiLiOS-PE").exists(),
            has_nvidia_smi: Path::new("/usr/bin/nvidia-smi").is_file(),
        }
    }
}

pub fn is_standalone_winos() -> bool {
    Path::new("/etc/winos-release").exists()
}

pub fn read_current_hostname() -> String {
    fs::read_to_string("/proc/sys/kernel/hostname")
        .ok()
        .map(|s| s.trim().to_string())
        .filter(|s| !s.is_empty())
        .unwrap_or_else(|| "WiLi-PC".to_string())
}

pub fn detect_current_power_profile() -> PowerProfile {
    if let Ok(prof) = fs::read_to_string("/sys/firmware/acpi/platform_profile") {
        return PowerProfile::from_key(&prof);
    }
    if let Ok(gov) =
        fs::read_to_string("/sys/devices/system/cpu/cpu0/cpufreq/scaling_governor")
    {
        return PowerProfile::from_key(&gov);
    }
    PowerProfile::Balanced
}

pub fn apply_power_profile(profile: PowerProfile) -> Result<String, String> {
    let mut applied_any = false;
    let acpi_val = match profile {
        PowerProfile::PowerSaver => "low-power",
        PowerProfile::Balanced => "balanced",
        PowerProfile::Performance => "performance",
    };
    if Path::new("/sys/firmware/acpi/platform_profile").exists()
        && fs::write("/sys/firmware/acpi/platform_profile", format!("{acpi_val}\n")).is_ok()
    {
        applied_any = true;
    }

    let gov_val = match profile {
        PowerProfile::PowerSaver => "powersave",
        PowerProfile::Balanced => "schedutil",
        PowerProfile::Performance => "performance",
    };
    if let Ok(entries) = fs::read_dir("/sys/devices/system/cpu") {
        for entry in entries.flatten() {
            let name = entry.file_name().to_string_lossy().into_owned();
            if name.starts_with("cpu") && name[3..].chars().all(|c| c.is_ascii_digit()) {
                let gov_path = entry.path().join("cpufreq/scaling_governor");
                if gov_path.exists() {
                    if fs::write(&gov_path, format!("{gov_val}\n")).is_ok() {
                        applied_any = true;
                    } else if profile == PowerProfile::Balanced
                        && fs::write(&gov_path, "powersave\n").is_ok()
                    {
                        applied_any = true;
                    }
                }
            }
        }
    }

    if applied_any {
        Ok(format!(
            "Профиль питания «{}» применён на уровне ядра",
            profile.label_ru()
        ))
    } else {
        Ok(format!(
            "Профиль питания «{}» сохранён (применится в WiLi OS с правами root)",
            profile.label_ru()
        ))
    }
}

pub fn apply_hostname(new_name: &str) -> Result<String, String> {
    let clean: String = new_name
        .trim()
        .chars()
        .filter(|c| c.is_ascii_alphanumeric() || *c == '-' || *c == '_')
        .take(32)
        .collect();
    if clean.is_empty() {
        return Err("Имя компьютера должно содержать латинские буквы или цифры.".to_string());
    }

    if is_standalone_winos() {
        let rc = unsafe {
            libc::sethostname(clean.as_ptr() as *const libc::c_char, clean.len())
        };
        let _ = fs::write("/etc/hostname", format!("{clean}\n"));
        let _ = fs::write(
            "/etc/hosts",
            format!("127.0.0.1 localhost {clean}\n::1       localhost {clean}\n"),
        );
        if rc == 0 {
            return Ok(format!("Имя компьютера изменено на «{clean}»"));
        }
    }
    Ok(format!(
        "Имя компьютера «{clean}» сохранено в конфигурации WiLi OS"
    ))
}

pub fn apply_dns_servers(primary: &str, secondary: &str) -> Result<String, String> {
    let p = primary.trim();
    let s = secondary.trim();
    if p.is_empty() {
        return Err("Укажите основной DNS-сервер (например, 1.1.1.1).".to_string());
    }
    if is_standalone_winos() {
        let mut content = format!("nameserver {p}\n");
        if !s.is_empty() {
            content.push_str(&format!("nameserver {s}\n"));
        }
        fs::write("/etc/resolv.conf", content)
            .map_err(|e| format!("Не удалось обновить /etc/resolv.conf: {e}"))?;
        Ok(format!("DNS обновлён: {p}{}", if s.is_empty() { String::new() } else { format!(", {s}") }))
    } else {
        Ok(format!(
            "DNS ({p}{}) сохранён (применяется в автономной WiLi OS)",
            if s.is_empty() {
                String::new()
            } else {
                format!(", {s}")
            }
        ))
    }
}

pub fn renew_dhcp_interface(iface: &str) -> Result<String, String> {
    if !is_standalone_winos() {
        return Ok(format!(
            "Обновление DHCP для {iface} доступно в автономной WiLi OS"
        ));
    }
    if Path::new("/bin/udhcpc").exists() && Path::new("/etc/udhcpc.script").exists() {
        let _ = Command::new("/bin/ip")
            .args(["link", "set", iface, "up"])
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .status();
        let status = Command::new("/bin/udhcpc")
            .args(["-i", iface, "-n", "-q", "-t", "5", "-s", "/etc/udhcpc.script"])
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .status()
            .map_err(|e| format!("Ошибка запуска udhcpc: {e}"))?;
        if status.success() {
            Ok(format!("IP-адрес по DHCP обновлён для {iface}"))
        } else {
            Err(format!("DHCP-сервер не ответил на {iface}"))
        }
    } else {
        Err("Утилита udhcpc не найдена".to_string())
    }
}

pub fn apply_timezone(tz: &str) -> Result<String, String> {
    let tz_clean = tz.trim();
    if tz_clean.is_empty() {
        return Err("Выберите часовой пояс".to_string());
    }
    if is_standalone_winos() {
        let zi = Path::new("/usr/share/zoneinfo").join(tz_clean);
        if zi.is_file() {
            let _ = fs::remove_file("/etc/localtime");
            let _ = std::os::unix::fs::symlink(&zi, "/etc/localtime");
        }
        let _ = fs::write("/etc/timezone", format!("{tz_clean}\n"));
    }
    Ok(format!("Часовой пояс установлен: {tz_clean}"))
}

pub fn trigger_power_action(reboot: bool) -> Result<String, String> {
    if !is_standalone_winos() {
        return Ok(if reboot {
            "Перезагрузка отключена в режиме предпросмотра на хосте".to_string()
        } else {
            "Выключение отключено в режиме предпросмотра на хосте".to_string()
        });
    }
    let bin = if reboot { "/bin/reboot" } else { "/bin/poweroff" };
    Command::new(bin)
        .spawn()
        .map_err(|e| format!("Не удалось выполнить {bin}: {e}"))?;
    Ok(if reboot {
        "Перезагрузка WiLi OS…".to_string()
    } else {
        "Выключение WiLi OS…".to_string()
    })
}

pub fn available_timezones() -> &'static [(&'static str, &'static str)] {
    &[
        ("Europe/Moscow", "Москва (UTC+3)"),
        ("Europe/Kyiv", "Киев (UTC+2)"),
        ("Europe/Minsk", "Минск (UTC+3)"),
        ("Asia/Almaty", "Алматы (UTC+5)"),
        ("Asia/Yekaterinburg", "Екатеринбург (UTC+5)"),
        ("Asia/Novosibirsk", "Новосибирск (UTC+7)"),
        ("Europe/Berlin", "Берлин (UTC+1)"),
        ("UTC", "Всемирное время (UTC+0)"),
    ]
}

/// Validates and applies a new WiLi OS user name (persisting into `winos-install.toml` if present
/// and ensuring `C:\Users\<name>` directories exist).
pub fn apply_user_name(winos_root: &Path, new_name: &str) -> Result<String, String> {
    let clean: String = new_name
        .trim()
        .chars()
        .filter(|c| !matches!(c, '/' | '\\' | ':' | '*' | '?' | '"' | '<' | '>' | '|'))
        .take(32)
        .collect();
    let clean = clean.trim().to_string();
    if clean.is_empty() {
        return Err("Введите корректное имя пользователя.".to_string());
    }

    // Ensure standard user profile folders exist on C:\Users\<clean>
    let user_base = winos_root.join("drive_c").join("Users").join(&clean);
    for sub in ["Desktop", "Documents", "Downloads", "Pictures", "Music"] {
        let _ = fs::create_dir_all(user_base.join(sub));
    }

    // Keep installer config in sync when present
    let install_toml = winos_root.join("system").join("winos-install.toml");
    if let Ok(raw) = fs::read_to_string(&install_toml) {
        let mut updated = Vec::new();
        let mut found = false;
        for line in raw.lines() {
            if line.trim_start().starts_with("user = ") {
                updated.push(format!("user = \"{clean}\""));
                found = true;
            } else {
                updated.push(line.to_string());
            }
        }
        if !found {
            updated.push(format!("user = \"{clean}\""));
        }
        let _ = fs::write(&install_toml, format!("{}\n", updated.join("\n")));
    }

    Ok(clean)
}

/// Keeps `winos-install.toml` synchronized when `auto_login` or `password_hash` changes in Settings.
pub fn sync_install_toml_auth(winos_root: &Path, auto_login: bool, password_hash: &str) {
    let install_toml = winos_root.join("system").join("winos-install.toml");
    let Ok(raw) = fs::read_to_string(&install_toml) else {
        return;
    };
    let clean_hash = password_hash.replace('"', "");
    let mut updated = Vec::new();
    let mut found_auto = false;
    let mut found_hash = false;
    for line in raw.lines() {
        let t = line.trim_start();
        if t.starts_with("auto_login = ") {
            updated.push(format!("auto_login = {auto_login}"));
            found_auto = true;
        } else if t.starts_with("password_hash = ") {
            updated.push(format!("password_hash = \"{clean_hash}\""));
            found_hash = true;
        } else {
            updated.push(line.to_string());
        }
    }
    if !found_auto {
        updated.push(format!("auto_login = {auto_login}"));
    }
    if !found_hash {
        updated.push(format!("password_hash = \"{clean_hash}\""));
    }
    let _ = fs::write(&install_toml, format!("{}\n", updated.join("\n")));
}

/// Pure-Rust salted SHA-256 password hash (`wili-sha256:<salt_hex>:<digest_hex>`).
pub fn hash_password(password: &str) -> String {
    let salt = generate_salt_hex();
    let digest = sha256_hex(format!("WiLiOS-v0.5:{salt}:{password}").as_bytes());
    format!("wili-sha256:{salt}:{digest}")
}

/// Verifies a plaintext password against a stored salted SHA-256 hash in constant time.
/// Supports both `wili-sha256:` and legacy `winos-sha256:` hashes.
pub fn verify_password(password: &str, stored_hash: &str) -> bool {
    let stored = stored_hash.trim();
    if stored.is_empty() {
        return true;
    }
    let (domain, rest) = if let Some(r) = stored.strip_prefix("wili-sha256:") {
        ("WiLiOS-v0.5", r)
    } else if let Some(r) = stored.strip_prefix("winos-sha256:") {
        ("WinOS-v0.5", r)
    } else {
        return false;
    };
    let Some((salt, expected_hex)) = rest.split_once(':') else {
        return false;
    };
    let actual_hex = sha256_hex(format!("{domain}:{salt}:{password}").as_bytes());
    if actual_hex.len() != expected_hex.len() {
        return false;
    }
    let mut diff = 0u8;
    for (a, b) in actual_hex.bytes().zip(expected_hex.bytes()) {
        diff |= a ^ b;
    }
    diff == 0
}

/// On standalone WiLi OS, also syncs the Linux `user` account password via `chpasswd` if available.
pub fn sync_standalone_linux_password(winos_root: &Path, user_name: &str, password: &str) {
    if !is_standalone_winos() {
        return;
    }
    let Some(hash) = winos_sysroot::accounts::crypt_password(password) else {
        return;
    };
    // Persist for the next boots (init re-applies it) and apply right away.
    let install_toml = winos_root.join("system").join("winos-install.toml");
    if let Ok(raw) = fs::read_to_string(&install_toml) {
        let mut lines: Vec<String> = raw
            .lines()
            .filter(|l| !l.trim_start().starts_with("linux_password_hash = "))
            .map(|l| l.to_string())
            .collect();
        let pos = lines
            .iter()
            .position(|l| l.trim_start().starts_with("password_hash = "))
            .map(|p| p + 1)
            .unwrap_or(lines.len());
        lines.insert(pos, format!("linux_password_hash = \"{hash}\""));
        let _ = fs::write(&install_toml, format!("{}\n", lines.join("\n")));
    }
    winos_sysroot::accounts::apply(user_name, &hash);
}

fn generate_salt_hex() -> String {
    let mut buf = [0u8; 16];
    if let Ok(mut f) = fs::File::open("/dev/urandom") {
        use std::io::Read;
        let _ = f.read_exact(&mut buf);
    } else {
        let nanos = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map(|d| d.as_nanos())
            .unwrap_or(0x5769_6e4f_5330_3500);
        buf.copy_from_slice(&nanos.to_le_bytes());
    }
    let mut out = String::with_capacity(32);
    for b in buf {
        out.push_str(&format!("{b:02x}"));
    }
    out
}

/// Compact RFC 6234 SHA-256 implementation (zero extra crate dependencies).
fn sha256_hex(input: &[u8]) -> String {
    const K: [u32; 64] = [
        0x428a2f98, 0x71374491, 0xb5c0fbcf, 0xe9b5dba5, 0x3956c25b, 0x59f111f1, 0x923f82a4, 0xab1c5ed5,
        0xd807aa98, 0x12835b01, 0x243185be, 0x550c7dc3, 0x72be5d74, 0x80deb1fe, 0x9bdc06a7, 0xc19bf174,
        0xe49b69c1, 0xefbe4786, 0x0fc19dc6, 0x240ca1cc, 0x2de92c6f, 0x4a7484aa, 0x5cb0a9dc, 0x76f988da,
        0x983e5152, 0xa831c66d, 0xb00327c8, 0xbf597fc7, 0xc6e00bf3, 0xd5a79147, 0x06ca6351, 0x14292967,
        0x27b70a85, 0x2e1b2138, 0x4d2c6dfc, 0x53380d13, 0x650a7354, 0x766a0abb, 0x81c2c92e, 0x92722c85,
        0xa2bfe8a1, 0xa81a664b, 0xc24b8b70, 0xc76c51a3, 0xd192e819, 0xd6990624, 0xf40e3585, 0x106aa070,
        0x19a4c116, 0x1e376c08, 0x2748774c, 0x34b0bcb5, 0x391c0cb3, 0x4ed8aa4a, 0x5b9cca4f, 0x682e6ff3,
        0x748f82ee, 0x78a5636f, 0x84c87814, 0x8cc70208, 0x90befffa, 0xa4506ceb, 0xbef9a3f7, 0xc67178f2,
    ];
    let mut h: [u32; 8] = [
        0x6a09e667, 0xbb67ae85, 0x3c6ef372, 0xa54ff53a,
        0x510e527f, 0x9b05688c, 0x1f83d9ab, 0x5be0cd19,
    ];

    let bit_len = (input.len() as u64).wrapping_mul(8);
    let mut msg = input.to_vec();
    msg.push(0x80);
    while (msg.len() % 64) != 56 {
        msg.push(0x00);
    }
    msg.extend_from_slice(&bit_len.to_be_bytes());

    for chunk in msg.chunks_exact(64) {
        let mut w = [0u32; 64];
        for i in 0..16 {
            w[i] = u32::from_be_bytes([
                chunk[4 * i],
                chunk[4 * i + 1],
                chunk[4 * i + 2],
                chunk[4 * i + 3],
            ]);
        }
        for i in 16..64 {
            let s0 = w[i - 15].rotate_right(7) ^ w[i - 15].rotate_right(18) ^ (w[i - 15] >> 3);
            let s1 = w[i - 2].rotate_right(17) ^ w[i - 2].rotate_right(19) ^ (w[i - 2] >> 10);
            w[i] = w[i - 16]
                .wrapping_add(s0)
                .wrapping_add(w[i - 7])
                .wrapping_add(s1);
        }

        let [mut a, mut b, mut c, mut d, mut e, mut f, mut g, mut hh] = h;
        for i in 0..64 {
            let s1 = e.rotate_right(6) ^ e.rotate_right(11) ^ e.rotate_right(25);
            let ch = (e & f) ^ ((!e) & g);
            let t1 = hh
                .wrapping_add(s1)
                .wrapping_add(ch)
                .wrapping_add(K[i])
                .wrapping_add(w[i]);
            let s0 = a.rotate_right(2) ^ a.rotate_right(13) ^ a.rotate_right(22);
            let maj = (a & b) ^ (a & c) ^ (b & c);
            let t2 = s0.wrapping_add(maj);

            hh = g;
            g = f;
            f = e;
            e = d.wrapping_add(t1);
            d = c;
            c = b;
            b = a;
            a = t1.wrapping_add(t2);
        }

        h[0] = h[0].wrapping_add(a);
        h[1] = h[1].wrapping_add(b);
        h[2] = h[2].wrapping_add(c);
        h[3] = h[3].wrapping_add(d);
        h[4] = h[4].wrapping_add(e);
        h[5] = h[5].wrapping_add(f);
        h[6] = h[6].wrapping_add(g);
        h[7] = h[7].wrapping_add(hh);
    }

    let mut out = String::with_capacity(64);
    for word in h {
        out.push_str(&format!("{word:08x}"));
    }
    out
}

fn read_cpu_info() -> (String, usize) {
    let raw = fs::read_to_string("/proc/cpuinfo").unwrap_or_default();
    let mut model = String::new();
    let mut cores = 0usize;
    for line in raw.lines() {
        if let Some(rest) = line.strip_prefix("model name") {
            if model.is_empty() {
                if let Some((_, val)) = rest.split_once(':') {
                    model = val.trim().to_string();
                }
            }
            cores += 1;
        }
    }
    if model.is_empty() {
        model = "x86_64 Processor".to_string();
    }
    (model, cores.max(1))
}

fn read_ram_info() -> (f64, f64) {
    let raw = fs::read_to_string("/proc/meminfo").unwrap_or_default();
    let mut total_kb = 0u64;
    let mut avail_kb = 0u64;
    for line in raw.lines() {
        if let Some(rest) = line.strip_prefix("MemTotal:") {
            total_kb = rest
                .split_whitespace()
                .next()
                .and_then(|v| v.parse().ok())
                .unwrap_or(0);
        } else if let Some(rest) = line.strip_prefix("MemAvailable:") {
            avail_kb = rest
                .split_whitespace()
                .next()
                .and_then(|v| v.parse().ok())
                .unwrap_or(0);
        }
    }
    let total_gb = total_kb as f64 / (1024.0 * 1024.0);
    let used_gb = total_kb.saturating_sub(avail_kb) as f64 / (1024.0 * 1024.0);
    (total_gb, used_gb)
}

fn probe_pci_gpus() -> Vec<GpuInfo> {
    let mut out = Vec::new();
    let Ok(entries) = fs::read_dir("/sys/bus/pci/devices") else {
        return out;
    };
    for entry in entries.flatten() {
        let path = entry.path();
        let class_hex = fs::read_to_string(path.join("class"))
            .unwrap_or_default()
            .trim()
            .to_string();
        if !class_hex.starts_with("0x03") {
            continue;
        }
        let vendor_hex = fs::read_to_string(path.join("vendor"))
            .unwrap_or_default()
            .trim()
            .to_string();
        let device_hex = fs::read_to_string(path.join("device"))
            .unwrap_or_default()
            .trim()
            .to_string();
        let vendor = match vendor_hex.as_str() {
            "0x10de" => "NVIDIA Corporation",
            "0x1002" => "AMD / ATI Radeon",
            "0x8086" => "Intel Graphics",
            "0x1af4" => "VirtIO GPU (QEMU/KVM)",
            "0x1234" => "QEMU Standard VGA",
            _ => "PCI Display Adapter",
        }
        .to_string();
        let driver = fs::read_link(path.join("driver"))
            .ok()
            .and_then(|p| p.file_name().map(|n| n.to_string_lossy().into_owned()))
            .unwrap_or_else(|| "efifb / simpledrm".to_string());
        out.push(GpuInfo {
            slot: entry.file_name().to_string_lossy().into_owned(),
            vendor,
            driver,
            device_id: format!("{vendor_hex}:{device_hex}"),
        });
    }
    out.sort_by(|a, b| a.slot.cmp(&b.slot));
    out
}

fn probe_drm_outputs() -> Vec<DisplayOutputInfo> {
    let mut out = Vec::new();
    let Ok(entries) = fs::read_dir("/sys/class/drm") else {
        return out;
    };
    for entry in entries.flatten() {
        let name = entry.file_name().to_string_lossy().into_owned();
        if !name.contains('-') {
            continue;
        }
        let path = entry.path();
        let status = fs::read_to_string(path.join("status"))
            .unwrap_or_default()
            .trim()
            .to_string();
        if status == "connected" {
            let preferred_mode = fs::read_to_string(path.join("modes"))
                .ok()
                .and_then(|m| m.lines().next().map(|l| l.trim().to_string()))
                .filter(|s| !s.is_empty())
                .unwrap_or_else(|| "—".to_string());
            out.push(DisplayOutputInfo {
                connector: name,
                preferred_mode,
            });
        }
    }
    out.sort_by(|a, b| a.connector.cmp(&b.connector));
    out
}

fn probe_vulkan_icds() -> Vec<String> {
    let mut out = Vec::new();
    let Ok(entries) = fs::read_dir("/usr/share/vulkan/icd.d") else {
        return out;
    };
    for entry in entries.flatten() {
        let name = entry.file_name().to_string_lossy().into_owned();
        if name.ends_with(".json") {
            out.push(name.trim_end_matches("_icd.json").trim_end_matches(".json").to_string());
        }
    }
    out.sort();
    out
}

fn probe_audio_cards() -> Vec<AudioCardInfo> {
    let raw = fs::read_to_string("/proc/asound/cards").unwrap_or_default();
    parse_asound_cards(&raw)
}

pub fn parse_asound_cards(raw: &str) -> Vec<AudioCardInfo> {
    let mut cards = Vec::new();
    for line in raw.lines() {
        let t = line.trim();
        if t.is_empty() || line.starts_with("      ") {
            continue;
        }
        if let Some((idx, rest)) = t.split_once('[') {
            let idx_clean = idx.trim();
            if idx_clean.chars().all(|c| c.is_ascii_digit()) && !idx_clean.is_empty() {
                let name = rest
                    .split_once("]:")
                    .map(|(_, r)| r.trim())
                    .unwrap_or(rest.trim())
                    .to_string();
                cards.push(AudioCardInfo {
                    index: format!("card{idx_clean}"),
                    name,
                });
            }
        }
    }
    cards
}

fn probe_battery_details() -> Option<BatteryDetails> {
    let entries = fs::read_dir("/sys/class/power_supply").ok()?;
    for entry in entries.flatten() {
        let name = entry.file_name().to_string_lossy().into_owned();
        if !name.starts_with("BAT") {
            continue;
        }
        let p = entry.path();
        let percent: u8 = fs::read_to_string(p.join("capacity"))
            .ok()?
            .trim()
            .parse()
            .ok()?;
        let status = fs::read_to_string(p.join("status"))
            .unwrap_or_else(|_| "Unknown".to_string())
            .trim()
            .to_string();

        let full: Option<f64> = fs::read_to_string(p.join("energy_full"))
            .or_else(|_| fs::read_to_string(p.join("charge_full")))
            .ok()
            .and_then(|s| s.trim().parse().ok());
        let design: Option<f64> = fs::read_to_string(p.join("energy_full_design"))
            .or_else(|_| fs::read_to_string(p.join("charge_full_design")))
            .ok()
            .and_then(|s| s.trim().parse().ok());
        let health_pct = match (full, design) {
            (Some(f), Some(d)) if d > 0.0 => Some(((f / d) * 100.0).clamp(1.0, 100.0).round() as u8),
            _ => None,
        };

        let power_watts = fs::read_to_string(p.join("power_now"))
            .ok()
            .and_then(|s| s.trim().parse::<f64>().ok())
            .map(|uw| (uw / 1_000_000.0) as f32);

        return Some(BatteryDetails {
            name,
            percent: percent.min(100),
            status,
            health_pct,
            power_watts,
        });
    }
    None
}

fn probe_network_interfaces() -> Vec<NetIfaceInfo> {
    let mut out = Vec::new();
    let Ok(entries) = fs::read_dir("/sys/class/net") else {
        return out;
    };
    for entry in entries.flatten() {
        let name = entry.file_name().to_string_lossy().into_owned();
        if name == "lo" {
            continue;
        }
        let p = entry.path();
        let is_wifi = p.join("wireless").is_dir() || p.join("phy80211").exists();
        let operstate = fs::read_to_string(p.join("operstate"))
            .unwrap_or_else(|_| "unknown".to_string())
            .trim()
            .to_string();
        let mac = fs::read_to_string(p.join("address"))
            .unwrap_or_default()
            .trim()
            .to_string();
        let speed_mbps = fs::read_to_string(p.join("speed"))
            .ok()
            .and_then(|s| s.trim().parse::<i32>().ok())
            .filter(|&v| v > 0)
            .map(|v| v as u32);
        let ipv4 = crate::wireless::query_iface_ipv4(&name);
        out.push(NetIfaceInfo {
            name,
            is_wifi,
            operstate,
            ipv4,
            mac,
            speed_mbps,
        });
    }
    out.sort_by(|a, b| a.name.cmp(&b.name));
    out
}

fn read_dns_servers() -> Vec<String> {
    let raw = fs::read_to_string("/etc/resolv.conf").unwrap_or_default();
    raw.lines()
        .filter_map(|l| l.trim().strip_prefix("nameserver"))
        .map(|s| s.trim().to_string())
        .filter(|s| !s.is_empty())
        .collect()
}

fn probe_input_devices() -> Vec<String> {
    let mut out = Vec::new();
    let Ok(entries) = fs::read_dir("/sys/class/input") else {
        return out;
    };
    for entry in entries.flatten() {
        let fname = entry.file_name().to_string_lossy().into_owned();
        if !fname.starts_with("event") {
            continue;
        }
        if let Ok(name) = fs::read_to_string(entry.path().join("device/name")) {
            let clean = name.trim().to_string();
            if !clean.is_empty() && !out.contains(&clean) {
                out.push(clean);
            }
        }
    }
    out.sort();
    out.truncate(12);
    out
}

fn probe_block_disks() -> Vec<StorageDiskInfo> {
    let mut out = Vec::new();
    let Ok(entries) = fs::read_dir("/sys/block") else {
        return out;
    };
    for entry in entries.flatten() {
        let name = entry.file_name().to_string_lossy().into_owned();
        if name.starts_with("loop") || name.starts_with("ram") || name.starts_with("zram") {
            continue;
        }
        let p = entry.path();
        let sectors: u64 = fs::read_to_string(p.join("size"))
            .ok()
            .and_then(|s| s.trim().parse().ok())
            .unwrap_or(0);
        if sectors == 0 {
            continue;
        }
        let size_gb = (sectors as f64 * 512.0) / (1024.0 * 1024.0 * 1024.0);
        let model = fs::read_to_string(p.join("device/model"))
            .unwrap_or_else(|_| {
                if name.starts_with("md") {
                    "Linux Software RAID".to_string()
                } else {
                    "Block Storage Device".to_string()
                }
            })
            .trim()
            .to_string();
        let kind = if name.starts_with("nvme") {
            "NVMe SSD"
        } else if name.starts_with("md") {
            "RAID-массив"
        } else if name.starts_with("vd") {
            "VirtIO Disk"
        } else {
            let rot = fs::read_to_string(p.join("queue/rotational"))
                .unwrap_or_default()
                .trim()
                .to_string();
            if rot == "0" { "SATA / USB SSD" } else { "HDD" }
        }
        .to_string();
        out.push(StorageDiskInfo {
            name,
            model,
            size_gb,
            kind,
        });
    }
    out.sort_by(|a, b| a.name.cmp(&b.name));
    out
}

fn read_mdstat_summary() -> Option<String> {
    let raw = fs::read_to_string("/proc/mdstat").ok()?;
    let active: Vec<String> = raw
        .lines()
        .filter(|l| l.starts_with("md"))
        .map(|l| l.trim().to_string())
        .collect();
    if active.is_empty() {
        None
    } else {
        Some(active.join(" • "))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn settings_toml_roundtrip_and_asound_parser() {
        let dir = tempfile::tempdir().unwrap();
        let mut cfg = PersistedSettings::default();
        cfg.dark_mode = false;
        cfg.accent = AccentPreset::Violet;
        cfg.wallpaper = LiveWallpaper::Horizon;
        cfg.live_wallpaper = false;
        cfg.custom_wallpaper_path = "/home/user/Pictures/sky.png".to_string();
        cfg.wallpaper_fit = WallpaperFit::Contain;
        cfg.dock_style = DockStyle::Panel;
        cfg.dock_position = DockPosition::Left;
        cfg.dock_hide_mode = DockHideMode::IntelliHide;
        cfg.dock_icon_size = 52.0;
        cfg.dock_magnification_boost = 18.0;
        cfg.dock_opacity = 0.88;
        cfg.dock_reveal_delay_ms = 120;
        cfg.dock_show_pinned = false;
        cfg.dock_show_indicators = false;
        cfg.topbar_mode = TopbarMode::AutoHide;
        cfg.topbar_floating = true;
        cfg.topbar_height = 38;
        cfg.topbar_opacity = 0.65;
        cfg.topbar_clock_pos = TopbarClockPos::Right;
        cfg.topbar_show_date = false;
        cfg.topbar_show_seconds = true;
        cfg.topbar_show_workspaces = false;
        cfg.topbar_show_app_title = false;
        cfg.topbar_show_battery_pct = false;
        cfg.topbar_show_layout = false;
        cfg.user_name = "Vitaliy".to_string();
        cfg.avatar_id = 12;
        cfg.auto_login = false;
        cfg.password_hash = hash_password("SecretWiLi OS2026!");
        cfg.hostname = "MyLaptop-WiLi OS".to_string();
        cfg.timezone = "Europe/Kyiv".to_string();
        cfg.power_profile = PowerProfile::Performance;
        cfg.tap_to_click = false;
        cfg.night_light = true;
        cfg.dns_primary = "9.9.9.9".to_string();
        cfg.dns_secondary = "1.1.1.1".to_string();
        cfg.save(dir.path()).unwrap();

        let loaded = PersistedSettings::load(dir.path());
        assert!(!loaded.dark_mode);
        assert_eq!(loaded.accent, AccentPreset::Violet);
        assert_eq!(loaded.wallpaper, LiveWallpaper::Horizon);
        assert!(!loaded.live_wallpaper);
        assert_eq!(loaded.custom_wallpaper_path, "/home/user/Pictures/sky.png");
        assert_eq!(loaded.wallpaper_fit, WallpaperFit::Contain);
        assert_eq!(loaded.dock_style, DockStyle::Panel);
        assert_eq!(loaded.dock_position, DockPosition::Left);
        assert_eq!(loaded.dock_hide_mode, DockHideMode::IntelliHide);
        assert!((loaded.dock_icon_size - 52.0).abs() < 0.1);
        assert!((loaded.dock_magnification_boost - 18.0).abs() < 0.1);
        assert!((loaded.dock_opacity - 0.88).abs() < 0.02);
        assert_eq!(loaded.dock_reveal_delay_ms, 120);
        assert!(!loaded.dock_show_pinned);
        assert!(!loaded.dock_show_indicators);
        assert_eq!(loaded.topbar_mode, TopbarMode::AutoHide);
        assert!(loaded.topbar_floating);
        assert_eq!(loaded.topbar_height, 38);
        assert!((loaded.topbar_opacity - 0.65).abs() < 0.02);
        assert_eq!(loaded.topbar_clock_pos, TopbarClockPos::Right);
        assert!(!loaded.topbar_show_date);
        assert!(loaded.topbar_show_seconds);
        assert!(!loaded.topbar_show_workspaces);
        assert!(!loaded.topbar_show_app_title);
        assert!(!loaded.topbar_show_battery_pct);
        assert!(!loaded.topbar_show_layout);
        assert_eq!(loaded.user_name, "Vitaliy");
        assert_eq!(loaded.avatar_id, 12);
        assert!(!loaded.auto_login);
        assert!(loaded.has_password());
        assert!(verify_password("SecretWiLi OS2026!", &loaded.password_hash));
        assert!(!verify_password("WrongPass", &loaded.password_hash));
        assert_eq!(loaded.hostname, "MyLaptop-WiLi OS");
        assert_eq!(loaded.timezone, "Europe/Kyiv");
        assert_eq!(loaded.power_profile, PowerProfile::Performance);
        assert!(!loaded.tap_to_click);
        assert!(loaded.night_light);
        assert_eq!(loaded.dns_primary, "9.9.9.9");
        assert_eq!(loaded.dns_secondary, "1.1.1.1");

        let cards = parse_asound_cards(
            " 0 [PCH            ]: HDA-Intel - HDA Intel PCH\n\
                   HDA Intel PCH at 0x6001110000 irq 145\n\
             1 [NVidia         ]: HDA-Intel - HDA NVidia\n",
        );
        assert_eq!(cards.len(), 2);
        assert_eq!(cards[0].index, "card0");
        assert_eq!(cards[0].name, "HDA-Intel - HDA Intel PCH");
        assert_eq!(cards[1].index, "card1");
    }

    #[test]
    fn gpu_acceleration_detector_distinguishes_hardware_from_software_fb() {
        // Real hardware GPUs -> supported = true
        assert!(evaluate_gpu_accel(&["nvidia".into()], true, false).supported);
        assert!(evaluate_gpu_accel(&["i915".into()], true, false).supported);
        assert!(evaluate_gpu_accel(&["amdgpu".into()], true, false).supported);
        assert!(evaluate_gpu_accel(&["xe".into()], true, false).supported);
        // Software-only simpledrm / bochs / no render node -> supported = false
        assert!(!evaluate_gpu_accel(&["simple-framebuffer".into()], false, false).supported);
        assert!(!evaluate_gpu_accel(&["bochs-drm".into()], false, false).supported);
        assert!(!evaluate_gpu_accel(&[], false, false).supported);
        // Forced software override -> supported = false even with hardware GPU
        assert!(!evaluate_gpu_accel(&["nvidia".into()], true, true).supported);
    }

    #[test]
    fn settings_inherits_installer_password_and_autologin_and_syncs_back() {
        let dir = tempfile::tempdir().unwrap();
        let sys_dir = dir.path().join("system");
        fs::create_dir_all(&sys_dir).unwrap();
        let pw_hash = hash_password("InstallerPass123!");
        fs::write(
            sys_dir.join("winos-install.toml"),
            format!(
                "version = \"0.5.0\"\n\
                 user = \"Алексей\"\n\
                 hostname = \"WiLi OS-Box\"\n\
                 timezone = \"Europe/Kyiv\"\n\
                 theme = \"light\"\n\
                 profile = \"gaming\"\n\
                 auto_login = false\n\
                 password_hash = \"{pw_hash}\"\n"
            ),
        )
        .unwrap();

        let loaded = PersistedSettings::load(dir.path());
        assert_eq!(loaded.user_name, "Алексей");
        assert_eq!(loaded.hostname, "WiLi OS-Box");
        assert_eq!(loaded.timezone, "Europe/Kyiv");
        assert!(!loaded.dark_mode);
        assert_eq!(loaded.power_profile, PowerProfile::Performance);
        assert!(!loaded.auto_login);
        assert!(verify_password("InstallerPass123!", &loaded.password_hash));

        // Changing settings in System Settings syncs back to winos-install.toml
        let new_hash = hash_password("NewPass456!");
        sync_install_toml_auth(dir.path(), true, &new_hash);
        let raw = fs::read_to_string(sys_dir.join("winos-install.toml")).unwrap();
        assert!(raw.contains("auto_login = true"));
        assert!(raw.contains(&new_hash));
    }
}
