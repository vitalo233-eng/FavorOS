mod calendar;
mod charts;
mod explorer;
mod hardware;
mod icons;
mod missioncenter;
mod remote;
mod settings;
mod store;
mod sysinfo;
mod terminal;
mod theme;
mod updater;
mod wallpaper;
mod wireless;

use calendar::{build_month_calendar, next_month, prev_month};
use missioncenter::{launch_mission_center, sync_missioncenter_theme};
use remote::{
    add_ssh_authorized_key, apply_rdp_service, apply_ssh_service, apply_vnc_service,
    launch_firewall_app, probe_remote_runtime, remove_ssh_authorized_key, sync_all_remote_firewall,
    RemoteAccessConfig, RemoteRuntimeStatus,
};
use charts::Sparkline;
use chrono::{Datelike, Local};
use explorer::{
    create_new_folder, empty_recycle_bin, ensure_demo_apps, list_directory, list_recycle_bin,
    move_to_recycle_bin, paste_entry, rename_entry, restore_from_recycle_bin, sort_items,
    ExplorerItem, ExplorerLocation, ItemKind, RecycleEntry, SortField,
};
use hardware::{
    set_pipewire_volume, terminate_process, toggle_pipewire_mute, write_backlight, HardwareSnapshot,
};
use iced::keyboard::{self, key::Named, Key};
use iced::widget::{
    button, column, container, image, mouse_area, progress_bar, row, scrollable, slider, stack,
    text, text_input,
};
use iced::{
    clipboard, event, mouse, time, window, Alignment, Background, Border, Color, ContentFit,
    Element, Event, Length, Padding, Point, Subscription, Task, Theme,
};
use std::fs::File;
use std::io::BufWriter;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::atomic::{AtomicBool, AtomicU32, AtomicU8, Ordering};
use std::time::{Duration, Instant};

/// Lock-free filter state read by `event::listen_with(filter_global_event)` so
/// irrelevant high-frequency events (`RedrawRequested`, `CursorMoved` outside hot zones,
/// `KeyReleased`, `ModifiersChanged`, `ButtonPressed`) are dropped BEFORE waking
/// `WinOsShell::update()` or triggering a redundant full-screen `view()` rebuild!
struct ShellEventFilter {
    dragging_or_resizing: AtomicBool,
    hot_zone_active: AtomicBool,
    dock_mag_enabled: AtomicBool,
    dock_auto_hide: AtomicBool,
    topbar_auto_hide: AtomicBool,
    dock_pos: AtomicU8, // 0=Bottom, 1=Left, 2=Right
    locked: AtomicBool,
    viewport_w: AtomicU32,
    viewport_h: AtomicU32,
}

static SHELL_EVENT_FILTER: ShellEventFilter = ShellEventFilter {
    dragging_or_resizing: AtomicBool::new(false),
    hot_zone_active: AtomicBool::new(false),
    dock_mag_enabled: AtomicBool::new(true),
    dock_auto_hide: AtomicBool::new(false),
    topbar_auto_hide: AtomicBool::new(false),
    dock_pos: AtomicU8::new(0),
    locked: AtomicBool::new(false),
    viewport_w: AtomicU32::new(1280),
    viewport_h: AtomicU32::new(800),
};

/// Latest pointer position, recorded even for moves the filter drops, so drags and resizes
/// start from where the cursor really is.
static LAST_CURSOR_X: AtomicU32 = AtomicU32::new(0);
static LAST_CURSOR_Y: AtomicU32 = AtomicU32::new(0);

fn last_cursor_pos() -> Point {
    Point::new(
        f32::from_bits(LAST_CURSOR_X.load(Ordering::Relaxed)),
        f32::from_bits(LAST_CURSOR_Y.load(Ordering::Relaxed)),
    )
}

fn filter_global_event(
    ev: Event,
    _status: event::Status,
    _window: window::Id,
) -> Option<Message> {
    match ev {
        Event::Window(window::Event::Resized(_)) => Some(Message::GlobalEvent(ev)),
        Event::Keyboard(keyboard::Event::KeyPressed { .. }) => Some(Message::GlobalEvent(ev)),
        Event::Mouse(mouse::Event::ButtonReleased(mouse::Button::Left)) => {
            if SHELL_EVENT_FILTER.dragging_or_resizing.load(Ordering::Relaxed) {
                Some(Message::GlobalEvent(ev))
            } else {
                None
            }
        }
        Event::Mouse(mouse::Event::CursorLeft) => {
            if SHELL_EVENT_FILTER.hot_zone_active.load(Ordering::Relaxed)
                || SHELL_EVENT_FILTER.dragging_or_resizing.load(Ordering::Relaxed)
            {
                Some(Message::GlobalEvent(ev))
            } else {
                None
            }
        }
        Event::Mouse(mouse::Event::CursorMoved { position }) => {
            LAST_CURSOR_X.store(position.x.to_bits(), Ordering::Relaxed);
            LAST_CURSOR_Y.store(position.y.to_bits(), Ordering::Relaxed);
            if SHELL_EVENT_FILTER.dragging_or_resizing.load(Ordering::Relaxed) {
                return Some(Message::GlobalEvent(ev));
            }
            if SHELL_EVENT_FILTER.locked.load(Ordering::Relaxed) {
                return None;
            }
            let vw = SHELL_EVENT_FILTER.viewport_w.load(Ordering::Relaxed).max(320) as f32;
            let vh = SHELL_EVENT_FILTER.viewport_h.load(Ordering::Relaxed).max(240) as f32;
            let dock_watch = SHELL_EVENT_FILTER.dock_mag_enabled.load(Ordering::Relaxed)
                || SHELL_EVENT_FILTER.dock_auto_hide.load(Ordering::Relaxed);
            let near_dock = if dock_watch {
                match SHELL_EVENT_FILTER.dock_pos.load(Ordering::Relaxed) {
                    1 => position.x <= 150.0,
                    2 => position.x >= vw - 150.0,
                    _ => position.y >= vh - 150.0,
                }
            } else {
                false
            };
            let near_topbar = SHELL_EVENT_FILTER.topbar_auto_hide.load(Ordering::Relaxed)
                && position.y <= 56.0;
            if near_dock || near_topbar {
                SHELL_EVENT_FILTER
                    .hot_zone_active
                    .store(true, Ordering::Relaxed);
                Some(Message::GlobalEvent(ev))
            } else if SHELL_EVENT_FILTER
                .hot_zone_active
                .swap(false, Ordering::Relaxed)
            {
                // Deliver one final exit move so dock wave / AutoHide settles cleanly to rest!
                Some(Message::GlobalEvent(ev))
            } else {
                None
            }
        }
        // Drop RedrawRequested, ButtonPressed, WheelScrolled, KeyReleased, ModifiersChanged,
        // CursorEntered, Moved, Focused, Unfocused, Touch — prevents infinite redraw storms!
        _ => None,
    }
}
use store::{
    curated_flathub_catalog, detect_flatpak_status, ensure_flathub_remote, install_flatpak_app,
    launch_flatpak_app, list_installed_flatpaks, merge_catalog, search_flathub_live,
    uninstall_flatpak_app, update_all_flatpaks, FlatpakStatus, InstalledFlatpak, StoreApp,
    StoreCategory,
};
use sysinfo::{
    collect_system_snapshot, format_bytes, format_uptime, query_disk_usage, SystemSnapshot,
};
use settings::{
    apply_dns_servers, apply_hostname, apply_power_profile, apply_timezone, apply_user_name,
    available_timezones, detect_gpu_acceleration, hash_password, is_supported_wallpaper_file,
    list_wallpaper_browser_entries, renew_dhcp_interface, scan_user_wallpapers,
    sync_install_toml_auth, sync_standalone_linux_password, trigger_power_action, verify_password,
    DockHideMode, DockPosition, DockStyle, GpuAccelInfo, PersistedSettings, PowerProfile,
    SystemHardwareReport, TopbarClockPos, TopbarMode,
};
use icons::{SettingsBadgeKind, AVATAR_NAMES};
use terminal::{
    execute_shell_command, launch_wezterm, CommandExecResult, TerminalEntry, QUICK_COMMANDS,
};
use updater::{
    cancel_pending_update, cancel_rollback_previous, check_github_updates,
    download_and_stage_update, inspect_update_disk_state, read_installed_version, read_update_repo,
    stage_rollback_previous, GithubRelease, UpdateCheckResult, UpdateDiskState,
    GITHUB_RELEASES_URL, GITHUB_REPO_URL,
};
use wallpaper::{
    render_ovi_aurora_handle, render_ovi_aurora_prescaled_handle, smootherstep,
    render_live_prescaled_rgba, render_live_rgba, publish_wallpaper_rgba, fit_image_to_screen,
    CustomWallpaperOverlayCanvas, LiveWallpaper, LiveWallpaperCanvas, WallpaperFit,
};
use wireless::{
    connect_bluetooth_device, connect_wifi_network, disconnect_bluetooth_device, probe_bluetooth,
    scan_wifi_networks, set_bluetooth_power, BluetoothDevice, WirelessSnapshot,
};
use theme::{
    accent_pill_button, accent_swatch_button, borderless_input_style, calendar_day_style,
    card_style, context_menu_style, divider_v, dock_item_button, file_tile_button,
    floating_window_focused_style, glass_input_style, glass_slider_style, headerbar_style,
    inspector_drawer_style, pill_container_style, popover_style, quick_toggle_button, scrim_style,
    sidebar_item_button, sidebar_style, tab_pill_style, thin_progress_style, topbar_pill_button,
    traffic_light_button, AccentPreset, GlassPalette,
};
use winos_compat::{CompatDb, GraphicsBackend};
use winos_exec::planner::{build_execution_plan, find_runtime_binary, KernelCapabilities};
use winos_nt::{RegHive, RegValue, WinosNtClient};
use winos_sysroot::WinSysroot;
use winos_volumed::{discover_drives, WindowsDrive};

fn main() -> iced::Result {
    if std::env::var_os("WILI_PROFILE").is_some() {
        // Let a profiler attach without root (Yama ptrace_scope=1).
        unsafe {
            libc::prctl(libc::PR_SET_PTRACER, libc::PR_SET_PTRACER_ANY, 0, 0, 0);
        }
    }
    sampler::start_if_requested();
    let standalone = std::env::var("WINOS_DESKTOP_SESSION").as_deref() == Ok("1");
    let win_size = if standalone {
        (1280.0, 800.0)
    } else {
        (1360.0, 820.0)
    };
    iced::application(WinOsShell::boot, WinOsShell::update, WinOsShell::view)
        .title(|_: &WinOsShell| "WiLi OS".to_string())
        .theme(WinOsShell::theme)
        .style(|_state: &WinOsShell, theme: &Theme| iced::theme::Style {
            // Transparent where nothing is drawn: the compositor shows the wallpaper there.
            background_color: if std::env::var_os("WILI_DWM_WALLPAPER").is_some() {
                Color::TRANSPARENT
            } else {
                theme.palette().background
            },
            text_color: theme.palette().text,
        })
        .subscription(WinOsShell::subscription)
        .decorations(!standalone)
        .window_size(win_size)
        .run()
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum WindowKind {
    Explorer,
    Store,
    Terminal,
    TaskManager,
    RunDialog,
    Settings,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum SnapMode {
    Floating,
    LeftHalf,
    RightHalf,
    Maximized,
}

#[derive(Debug, Clone)]
struct WindowInstance {
    kind: WindowKind,
    workspace: usize,
    x: f32,
    y: f32,
    width: f32,
    height: f32,
    snap: SnapMode,
    minimized: bool,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum ExplorerViewMode {
    Grid,
    List,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum MonitorTab {
    Performance,
    WindowsApps,
    KernelNt,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum SettingsTab {
    User,
    Network,
    Bluetooth,
    RemoteAccess,
    Appearance,
    Panels,
    Display,
    Sound,
    Power,
    Input,
    Storage,
    Apps,
    DateTime,
    Updates,
    About,
}

impl SettingsTab {
    const ALL: &'static [SettingsTab] = &[
        SettingsTab::User,
        SettingsTab::Network,
        SettingsTab::Bluetooth,
        SettingsTab::RemoteAccess,
        SettingsTab::Appearance,
        SettingsTab::Panels,
        SettingsTab::Display,
        SettingsTab::Sound,
        SettingsTab::Power,
        SettingsTab::Input,
        SettingsTab::Storage,
        SettingsTab::Apps,
        SettingsTab::DateTime,
        SettingsTab::Updates,
        SettingsTab::About,
    ];

    fn label(self) -> &'static str {
        match self {
            SettingsTab::User => "Пользователь",
            SettingsTab::Network => "Wi-Fi и сеть",
            SettingsTab::Bluetooth => "Bluetooth",
            SettingsTab::RemoteAccess => "Удалённое управление",
            SettingsTab::Appearance => "Оформление",
            SettingsTab::Panels => "Док и панели",
            SettingsTab::Display => "Дисплей и графика",
            SettingsTab::Sound => "Звук",
            SettingsTab::Power => "Питание и батарея",
            SettingsTab::Input => "Клавиатура и тачпад",
            SettingsTab::Storage => "Диски и RAID",
            SettingsTab::Apps => "Приложения и Wine",
            SettingsTab::DateTime => "Дата, время и язык",
            SettingsTab::Updates => "Обновление ОС",
            SettingsTab::About => "О системе",
        }
    }

    fn subtitle(self) -> &'static str {
        match self {
            SettingsTab::User => "Профиль, выбор аватарки (20 стилей), имя, пароль и автовход",
            SettingsTab::Network => "Беспроводные сети, Ethernet, DHCP, DNS-серверы и брандмауэр",
            SettingsTab::Bluetooth => "Стек BlueZ, поиск и подключение беспроводных устройств",
            SettingsTab::RemoteAccess => "SSH-сервер (Dropbear), RDP (xrdp), VNC (RFB 3.8) и правила брандмауэра",
            SettingsTab::Appearance => "Живые обои, свои обои, тема интерфейса и акцентный цвет",
            SettingsTab::Panels => "Док-бар, режим панели, автоскрытие, размер и верхняя панель",
            SettingsTab::Display => "Видеокарты (NVIDIA/AMD/Intel), Vulkan, мониторы и яркость",
            SettingsTab::Sound => "Громкость, звуковые карты HDA/SOF/USB и управление аудио",
            SettingsTab::Power => "Заряд батареи, профили производительности CPU и питание ПК",
            SettingsTab::Input => "Раскладка клавиатуры, жесты тачпада и устройства ввода",
            SettingsTab::Storage => "Диски C:/D:/E:, NVMe SSD, RAID-массивы и файловая система",
            SettingsTab::Apps => "Программы Windows (.exe), Flatpak и движок Wine/DXVK/VKD3D",
            SettingsTab::DateTime => "Часовой пояс, формат часов и региональные параметры",
            SettingsTab::Updates => "Атомарные OTA-обновления WiLi OS через GitHub Releases и безопасный откат",
            SettingsTab::About => "Имя компьютера, процессор, память, ядро Linux и модули WiLi OS",
        }
    }

    fn badge(self) -> SettingsBadgeKind {
        match self {
            SettingsTab::User => SettingsBadgeKind::User,
            SettingsTab::Network => SettingsBadgeKind::Wifi,
            SettingsTab::Bluetooth => SettingsBadgeKind::Bluetooth,
            SettingsTab::RemoteAccess => SettingsBadgeKind::RemoteAccess,
            SettingsTab::Appearance => SettingsBadgeKind::Appearance,
            SettingsTab::Panels => SettingsBadgeKind::Panels,
            SettingsTab::Display => SettingsBadgeKind::Display,
            SettingsTab::Sound => SettingsBadgeKind::Sound,
            SettingsTab::Power => SettingsBadgeKind::Power,
            SettingsTab::Input => SettingsBadgeKind::Input,
            SettingsTab::Storage => SettingsBadgeKind::Storage,
            SettingsTab::Apps => SettingsBadgeKind::Apps,
            SettingsTab::DateTime => SettingsBadgeKind::DateTime,
            SettingsTab::Updates => SettingsBadgeKind::Updates,
            SettingsTab::About => SettingsBadgeKind::About,
        }
    }

    fn matches_query(self, query_lower: &str) -> bool {
        if query_lower.is_empty() {
            return true;
        }
        let keywords = match self {
            SettingsTab::User => "пользователь аккаунт профиль аватарка аватар имя пароль вход автовход autologin password avatar",
            SettingsTab::Network => "wifi wi-fi сеть интернет ethernet lan dns dhcp ip firewall брандмауэр фаервол nftables",
            SettingsTab::Bluetooth => "bluetooth блютуз блютух bluez наушники мышь",
            SettingsTab::RemoteAccess => "удалённое управление удаленное доступ ssh rdp vnc сервер dropbear xrdp mstsc rfb порт ключ firewall брандмауэр фаервол",
            SettingsTab::Appearance => "оформление тема тёмная светлая акцент обои живые свои фото картинка анимация волны аврора ови ovi сияние космос туманность",
            SettingsTab::Panels => "док панель dock panel taskbar автоскрытие autohide появление размер верхняя панель topbar часы позиция слева справа снизу прозрачность",
            SettingsTab::Display => "дисплей экран графика монитор яркость gpu nvidia amd intel vulkan ночной",
            SettingsTab::Sound => "звук аудио громкость динамики микрофон alsa pipewire hda sof",
            SettingsTab::Power => "питание батарея заряд аккумулятор энергия производительность cpu выключение перезагрузка",
            SettingsTab::Input => "клавиатура тачпад мышь ввод раскладка ru en горячие клавиши",
            SettingsTab::Storage => "диски память хранилище raid nvme ssd casefold проводник",
            SettingsTab::Apps => "приложения программы wine dxvk vkd3d flatpak игры exe",
            SettingsTab::DateTime => "дата время часы часовой пояс timezone язык локаль",
            SettingsTab::Updates => "обновление обновления update ota github гитхаб релиз release версия откат rollback squashfs",
            SettingsTab::About => "о системе компьютер hostname имя ядро linux версия процессор озу",
        };
        self.label().to_lowercase().contains(query_lower)
            || self.subtitle().to_lowercase().contains(query_lower)
            || keywords.contains(query_lower)
    }
}

#[derive(Debug, Clone)]
struct ExplorerTab {
    title: String,
    location: ExplorerLocation,
    history: Vec<ExplorerLocation>,
    items: Vec<ExplorerItem>,
    selected_index: Option<usize>,
}

#[derive(Debug, Clone)]
struct FileClipboard {
    path: PathBuf,
    cut: bool,
}

#[derive(Debug, Clone)]
struct NotificationItem {
    title: String,
    body: String,
    time_str: String,
}

#[derive(Debug, Clone)]
struct ContextMenuState {
    item_index: usize,
    x: f32,
    y: f32,
}

#[derive(Debug, Clone)]
enum Message {
    Tick,
    AnimFrame(Instant),
    GlobalEvent(Event),

    // Workspaces, Lock Screen, Top bar & Overlays
    SwitchWorkspace(usize),
    LockScreen,
    UnlockScreen,
    ToggleLauncher,
    ToggleControlCenter,
    ToggleCalendar,
    CloseOverlays,
    LauncherSearchChanged(String),
    CalendarPrevMonth,
    CalendarNextMonth,
    CalendarToday,
    ClearNotifications,

    // Hardware & Appearance
    ToggleTheme,
    SetAccent(AccentPreset),
    ToggleLayout,
    /// Command line from the compositor (global shortcuts, layout changes).
    DwmCommand(String),
    ToggleOverview,
    ScreenshotDone(Result<String, String>),
    OverviewPick(WindowKind),
    OverviewHover(Option<WindowKind>),
    KbAddLayout(String),
    KbRemoveLayout(usize),
    KbMoveLayout(usize, bool),
    KbSetSwitch(&'static str),
    KbSetCaps(&'static str),
    ShortcutCapture(&'static str),
    ShortcutCancelCapture,
    ShortcutClear(&'static str),
    ShortcutsReset,
    DisplayPickRes(u32, u32),
    DisplayPickMode(u32, u32, u32),
    DisplayKeep,
    DisplayRevert,
    VolumeChanged(f32),
    ToggleMute,
    BrightnessChanged(f32),

    // Multi-window management, Snap, Drag, Resize
    OpenOrFocusWindow(WindowKind),
    FocusWindow(WindowKind),
    CloseWindow(WindowKind),
    MinimizeWindow(WindowKind),
    SetWindowSnap(WindowKind, SnapMode),
    StartWindowDrag(WindowKind),
    StartWindowResize(WindowKind),

    // Explorer tabs, breadcrumbs, real file ops, Recycle Bin, context menu
    SelectExplorerTab(usize),
    NewExplorerTab(ExplorerLocation),
    CloseExplorerTab(usize),
    SetExplorerView(ExplorerViewMode),
    SetSortField(SortField),
    ToggleDetailsPane,
    ClearSelection,
    HoverItem(Option<usize>),
    FolderFilterChanged(String),
    ToggleAddressEdit,
    AddressInputChanged(String),
    AddressSubmit,
    NavigateThisPc,
    NavigateRecycleBin,
    NavigateLinuxDir(PathBuf),
    NavigateWindowsPath(String),
    NavigateUp,
    NavigateBack,
    RefreshExplorer,
    SelectItem(usize),
    ActivateItem(usize),
    OpenContextMenu(usize),
    CloseContextMenu,
    CreateNewFolder,
    StartRenameItem(usize),
    RenameInputChanged(String),
    CommitRename,
    CancelRename,
    CopyItem(usize),
    CutItem(usize),
    PasteClipboard,
    DeleteItemToTrash(usize),
    RestoreTrashItem(usize),
    EmptyTrash,
    ContextOpenNewTab(usize),
    ContextCopyPath(usize),

    // Launch & Run
    LaunchWindowsTarget(String),
    RunInputChanged(String),
    RunSubmit,

    // System Monitor, Process Kill & NT Registry Editor
    SetMonitorTab(MonitorTab),
    KillProcess(u32),
    RegKeyInputChanged(String),
    RegNameInputChanged(String),
    RegValInputChanged(String),
    AddRegistryEntry,
    RunNtPipeSelfTest,

    // System Settings («Настройки системы» — macOS / GNOME style)
    SetSettingsTab(SettingsTab),
    OpenSettingsTab(SettingsTab),
    SettingsSearchChanged(String),
    SettingsRefreshHardware,
    SettingsSetDarkMode(bool),
    SettingsSelectWallpaper(LiveWallpaper),
    SettingsToggleLiveWallpaper,
    SettingsCustomWallpaperPathChanged(String),
    SettingsApplyCustomWallpaper(PathBuf),
    SettingsClearCustomWallpaper,
    SettingsSetWallpaperFit(WallpaperFit),
    SettingsToggleWallpaperPicker,
    SettingsWallpaperBrowserCd(PathBuf),
    SettingsWallpaperBrowserUp,
    ExplorerSetAsWallpaper(PathBuf),
    // Dock & Topbar customization («Док и панели»)
    SettingsSetDockStyle(DockStyle),
    SettingsSetDockPosition(DockPosition),
    SettingsSetDockHideMode(DockHideMode),
    SettingsSetDockIconSize(f32),
    SettingsSetDockMagBoost(f32),
    SettingsSetDockOpacity(f32),
    SettingsSetDockRevealDelay(u16),
    SettingsToggleDockShowPinned,
    SettingsToggleDockShowIndicators,
    SettingsSetTopbarMode(TopbarMode),
    SettingsToggleTopbarFloating,
    SettingsSetTopbarHeight(f32),
    SettingsSetTopbarOpacity(f32),
    SettingsSetTopbarClockPos(TopbarClockPos),
    SettingsToggleTopbarShowDate,
    SettingsToggleTopbarShowSeconds,
    SettingsToggleTopbarShowWorkspaces,
    SettingsToggleTopbarShowAppTitle,
    SettingsToggleTopbarShowBatteryPct,
    SettingsToggleTopbarShowLayout,
    SettingsToggleDockMagnification,
    SettingsToggleNightLight,
    SettingsToggleTapToClick,
    SettingsToggleNaturalScroll,
    SettingsTestBusyCursor,
    SettingsToggleClock24h,
    SetPowerProfile(PowerProfile),
    SettingsHostnameChanged(String),
    SettingsApplyHostname,
    SettingsDnsPrimaryChanged(String),
    SettingsDnsSecondaryChanged(String),
    SettingsApplyDns,
    SettingsRenewDhcp(String),
    SettingsSetTimezone(String),
    SettingsSystemPower(bool),
    SettingsOpenTerminalDoctor,
    // User Account Settings (Avatar, Username, Password, Auto-Login) + Lock Screen Password
    SettingsSelectAvatar(usize),
    SettingsUserNameChanged(String),
    SettingsApplyUserName,
    SettingsCurPasswordChanged(String),
    SettingsNewPasswordChanged(String),
    SettingsConfirmPasswordChanged(String),
    SettingsApplyPassword,
    SettingsRemovePassword,
    SettingsToggleShowPassword,
    SettingsToggleAutoLogin,
    LockPasswordChanged(String),

    // WiLi OS Remote Management (SSH / RDP / VNC) & Standalone Firewall App
    RemoteRefresh,
    RemoteToggleSsh,
    RemoteSshPortChanged(String),
    RemoteToggleSshPassword,
    RemoteApplySsh,
    RemoteSshKeyInputChanged(String),
    RemoteAddSshKey,
    RemoteRemoveSshKey(usize),
    RemoteToggleRdp,
    RemoteRdpPortChanged(String),
    RemoteRdpPasswordChanged(String),
    RemoteToggleRdpTls,
    RemoteApplyRdp,
    RemoteToggleVnc,
    RemoteVncPortChanged(String),
    RemoteVncPasswordChanged(String),
    RemoteToggleVncViewOnly,
    RemoteApplyVnc,
    RemoteToggleAutoFirewall,
    RemoteCopyText(String),
    LaunchFirewallApp,

    // WiLi OS OTA System Updates (GitHub Releases: vitalo233-eng/WiLi-OS)
    UpdatesCheck,
    UpdatesChecked(UpdateCheckResult),
    UpdatesDownloadInstall(GithubRelease),
    UpdatesInstallFinished(Result<String, String>),
    UpdatesCancelPending,
    UpdatesScheduleRollback,
    UpdatesCancelRollback,
    UpdatesCopyUrl(String),

    // WiLi OS App Store (Flatpak + Flathub)
    StoreSelectCategory(StoreCategory),
    StoreSearchChanged(String),
    StoreSearchSubmit,
    StoreSearchFinished(Result<Vec<StoreApp>, String>),
    StoreSelectApp(Option<String>),
    StoreInstallApp(String),
    StoreUninstallApp(String),
    StoreLaunchApp(String),
    StoreUpdateAll,
    StoreConnectFlathub,
    StoreRefreshInstalled,
    StoreCustomIdChanged(String),
    StoreInstallCustomId,
    StoreActionFinished(String, Result<String, String>),
    StoreStateRefreshed(FlatpakStatus, Vec<InstalledFlatpak>),

    // Built-in Interactive Terminal («Терминал WiLi OS»)
    TerminalInputChanged(String),
    TerminalSubmit,
    TerminalRunQuick(String),
    TerminalCommandFinished(CommandExecResult),
    TerminalClear,
    TerminalHistoryPrev,
    TerminalHistoryNext,

    // Real Wi-Fi & Bluetooth Hardware Settings
    OpenNetworkSettings,
    WirelessRefresh,
    WirelessRefreshed(WirelessSnapshot),
    WifiSelectSsid(String),
    WifiPasswordChanged(String),
    WifiConnectSubmit,
    WifiConnectFinished(Result<String, String>),
    BluetoothTogglePower,
    BluetoothScan,
    BluetoothScanned((bool, bool, Vec<BluetoothDevice>)),
    BluetoothConnect(String),
    BluetoothDisconnect(String),
    BluetoothActionFinished(Result<String, String>),

    DismissToast,
    TogglePowerMenu,
    SuspendSystem,
    ScreenshotCaptured(window::Screenshot),
}

struct WinOsShell {
    sysroot: WinSysroot,
    compat_db: CompatDb,
    caps: KernelCapabilities,
    hw: HardwareSnapshot,
    nt_client: WinosNtClient,
    drives: Vec<WindowsDrive>,
    pinned_exes: Vec<ExplorerItem>,
    recycle_entries: Vec<RecycleEntry>,

    dark_mode: bool,
    accent: AccentPreset,
    layout_ru: bool,
    /// Keyboard layout codes in switching order and the active one (from the compositor).
    kb_layouts: Vec<String>,
    kb_active: usize,
    overview_open: bool,
    /// 0 = normal desktop, 1 = windows laid out in the overview grid.
    overview_t: f32,
    overview_hover: Option<WindowKind>,
    input_cfg: winos_dwm::keyboard::InputConfig,
    shortcuts: winos_dwm::shortcuts::Shortcuts,
    /// Action whose shortcut is being recorded in Settings.
    shortcut_capture: Option<&'static str>,
    /// Monitor modes published by the compositor: (w, h, hz, current, preferred).
    display_modes: Vec<(u32, u32, u32, bool, bool)>,
    display_sel_res: Option<(u32, u32)>,
    /// New mode awaiting confirmation: previous display.conf text and revert deadline.
    display_pending: Option<(String, Instant)>,
    locked: bool,

    // Live wallpaper, OVI Aurora shader & smooth Lock <-> Desktop morph state
    gpu_accel: GpuAccelInfo,
    wallpaper_time: f32,
    /// Strictly monotonic OVI ribbon phase surge across Lock/Unlock transitions
    wallpaper_phase: f32,
    /// `0.0` = Desktop, `1.0` = Lock Screen (morphs wallpaper + desktop/lock UI smoothly)
    lock_progress: f32,
    /// `0.0` = idle; `0.0..=1.0` = expanding luminous ripple during unlock (and OVI `burst`)
    unlock_pulse: f32,
    /// `0.0` = idle; `0.0..=1.0` = authentic OVI Aurora radial `burst` transition shockwave
    ovi_burst: f32,
    /// `0.0` = idle; decays `1.0 -> 0.0` for wrong-password horizontal card shake
    lock_shake: f32,
    /// Cached rendered OVI Aurora frame & Settings preview thumbnail
    ovi_frame_handle: image::Handle,
    ovi_is_prescaled: bool,
    /// Set in the desktop session: the compositor draws the wallpaper from this file.
    wp_publish: Option<PathBuf>,
    /// Last published wallpaper state (custom path, fit, size, dark) to avoid redundant work.
    wp_key: String,
    ovi_preview_handle: image::Handle,
    /// User-selected custom image wallpaper state + built-in WiLi OS file browser
    custom_wallpaper_handle: Option<image::Handle>,
    custom_wallpaper_input: String,
    wallpaper_picker_open: bool,
    wallpaper_browser_dir: PathBuf,
    wallpaper_quick_list: Vec<PathBuf>,
    /// Smooth 60 FPS Dock & Topbar AutoHide / IntelliHide reveal factors (`0.0..=1.0`)
    dock_reveal: f32,
    dock_edge_hover_since: Option<Instant>,
    topbar_reveal: f32,
    /// Only used by `WINOS_INITIAL_VIEW=morph_*` screenshot inspection
    freeze_morph_preview: bool,
    /// Tracks whether we currently hold a `shell-task` busy cursor token in `$XDG_RUNTIME_DIR/winos-busy.d`
    cursor_task_token_active: bool,
    last_cursor_task_keepalive: Option<Instant>,

    // 3 real virtual workspaces (0, 1, 2)
    current_workspace: usize,
    launcher_open: bool,
    control_center_open: bool,
    calendar_open: bool,
    launcher_search: String,

    cal_year: i32,
    cal_month: u32,
    notifications: Vec<NotificationItem>,

    // Multi-window state (drag + resize + snap + Z-order)
    windows: Vec<WindowInstance>,
    cursor_pos: Point,
    dragging_window: Option<(WindowKind, Point)>,
    power_menu_open: bool,
    resizing_window: Option<(WindowKind, Point, (f32, f32))>,

    // Smooth 60 FPS animation state (continuous macOS Dock proximity wave)
    last_frame: Option<Instant>,
    viewport: (f32, f32),
    cursor_in_window: bool,
    dock_scales: [f32; 9],
    overlay_anim: f32,

    // WiLi OS App Store (Flatpak + Flathub)
    flatpak_status: FlatpakStatus,
    store_curated: Vec<StoreApp>,
    store_installed: Vec<InstalledFlatpak>,
    store_live_hits: Vec<StoreApp>,
    store_category: StoreCategory,
    store_search: String,
    store_selected_id: Option<String>,
    store_busy_id: Option<String>,
    store_searching: bool,
    store_custom_id: String,

    // Built-in Interactive Terminal state
    term_cwd: PathBuf,
    term_input: String,
    term_entries: Vec<TerminalEntry>,
    term_history: Vec<String>,
    term_hist_cursor: Option<usize>,
    term_running: bool,

    // Real Wi-Fi & Bluetooth state
    wireless: WirelessSnapshot,
    wifi_selected_ssid: String,
    wifi_password: String,
    wireless_busy: bool,

    // Explorer state
    explorer_tabs: Vec<ExplorerTab>,
    active_explorer_tab: usize,
    explorer_view: ExplorerViewMode,
    sort_desc: bool,
    show_details_pane: bool,
    hovered_item: Option<usize>,
    user_name: String,
    sort_field: SortField,
    folder_filter: String,
    editing_address: bool,
    address_input: String,
    file_clipboard: Option<FileClipboard>,
    renaming_index: Option<usize>,
    rename_input: String,
    context_menu: Option<ContextMenuState>,

    // System Monitor + NT Registry Editor + Full System Settings
    monitor_tab: MonitorTab,
    settings_tab: SettingsTab,
    settings_search: String,
    sys_settings: PersistedSettings,
    sys_report: SystemHardwareReport,
    hostname_input: String,
    dns_primary_input: String,
    dns_secondary_input: String,
    user_name_input: String,
    cur_password_input: String,
    new_password_input: String,
    confirm_password_input: String,
    show_settings_password: bool,
    lock_password_input: String,
    lock_error: Option<String>,
    // WiLi OS Remote Management (SSH / RDP / VNC) + Firewall summary
    remote_cfg: RemoteAccessConfig,
    remote_runtime: RemoteRuntimeStatus,
    ssh_port_input: String,
    rdp_port_input: String,
    rdp_password_input: String,
    vnc_port_input: String,
    vnc_password_input: String,
    ssh_key_input: String,

    // WiLi OS GitHub Releases OTA Updater state
    installed_version: String,
    update_repo: String,
    update_check: Option<UpdateCheckResult>,
    update_disk_state: UpdateDiskState,
    update_busy: bool,
    update_busy_label: String,
    update_last_checked: Option<String>,
    snapshot: SystemSnapshot,
    cpu_history: Vec<f32>,
    ram_history: Vec<f32>,
    reg_key_input: String,
    reg_name_input: String,
    reg_val_input: String,

    run_input: String,
    clock_label: String,
    lock_clock: String,
    lock_date: String,
    toast: Option<(String, String)>,
    toast_at: Option<Instant>,

    capture_out: Option<PathBuf>,
    capture_requested: bool,
}

impl WinOsShell {
    fn boot() -> (Self, Task<Message>) {
        let root = WinSysroot::default_root();
        let user_name = detect_user_name();
        let sysroot = WinSysroot::new(root, &user_name);
        let _ = sysroot.initialize();
        // Демо-программы только по явному запросу (скриншоты/тесты), не в реальной системе.
        if std::env::var_os("WINOS_DEMO_APPS").is_some() {
            ensure_demo_apps(&sysroot, &user_name);
        }

        let compat_db = CompatDb::load_from_path_or_default(sysroot.compat_db_path())
            .unwrap_or_else(|_| CompatDb::load_default().expect("embedded compat-db"));
        let caps = KernelCapabilities::detect();
        let hw = HardwareSnapshot::probe();
        let nt_client = WinosNtClient::connect();
        let drives = discover_drives(&sysroot).unwrap_or_default();
        let recycle_entries = list_recycle_bin(&sysroot);

        let pf_dir = sysroot.drive_c().join("Program Files");
        let pf_win = sysroot
            .linux_to_win(&pf_dir)
            .unwrap_or_else(|| r"C:\Program Files".to_string());
        let pf_items = list_directory(&pf_dir, &sysroot, &compat_db);
        let pinned_exes: Vec<ExplorerItem> = pf_items
            .iter()
            .filter(|i| i.kind == ItemKind::Executable)
            .take(3)
            .cloned()
            .collect();

        let capture_out = std::env::var("WINOS_CAPTURE_OUT")
            .ok()
            .filter(|s| !s.trim().is_empty())
            .map(PathBuf::from);
        let initial_view = std::env::var("WINOS_INITIAL_VIEW").unwrap_or_default();

        let snapshot = collect_system_snapshot();
        let cur_mem = if snapshot.memory.total_mb == 0 {
            42.0
        } else {
            (snapshot.memory.used_mb as f32 / snapshot.memory.total_mb as f32) * 100.0
        };
        let cur_cpu = ((snapshot.load_avg_1m / snapshot.cpu_count as f32) * 100.0).clamp(8.0, 96.0);

        let default_selected = pf_items
            .iter()
            .position(|i| i.name == "WiLi_DX12_Game.exe")
            .or_else(|| (!pf_items.is_empty()).then_some(0));

        let tab_pf = ExplorerTab {
            title: "Program Files".to_string(),
            location: ExplorerLocation::Directory {
                linux_path: pf_dir,
                win_path: pf_win.clone(),
            },
            history: vec![ExplorerLocation::ThisPc],
            items: pf_items,
            selected_index: default_selected,
        };
        let tab_pc = ExplorerTab {
            title: "Этот компьютер".to_string(),
            location: ExplorerLocation::ThisPc,
            history: Vec::new(),
            items: Vec::new(),
            selected_index: None,
        };

        let gpu_accel = detect_gpu_acceleration();
        let mut sys_settings = PersistedSettings::load(sysroot.root_dir());
        let user_name = if !sys_settings.user_name.trim().is_empty() {
            sys_settings.user_name.clone()
        } else {
            sys_settings.user_name = user_name.clone();
            user_name
        };
        let sys_report = SystemHardwareReport::probe();
        let mut dark_mode = sys_settings.dark_mode;
        let mut accent = sys_settings.accent;
        let mut locked = initial_view.is_empty() && !sys_settings.auto_login;
        let mut init_wallpaper_time = 2.8_f32;
        let mut init_lock_progress_override: Option<f32> = None;
        let mut init_unlock_pulse = 0.0_f32;
        let mut init_ovi_burst = 0.0_f32;
        let mut control_center_open = false;
        let mut active_explorer_tab = 0usize;
        let mut monitor_tab = MonitorTab::Performance;
        let mut settings_tab = SettingsTab::User;
        let mut store_category = StoreCategory::Featured;
        let mut store_selected_id: Option<String> = None;

        let flatpak_status = detect_flatpak_status();
        let store_curated = curated_flathub_catalog();
        let store_installed = list_installed_flatpaks();
        let wireless = if initial_view == "network" || initial_view == "bluetooth" {
            scan_wifi_networks()
        } else {
            WirelessSnapshot::default()
        };

        let windows = match initial_view.as_str() {
            "desktop_ovi" => {
                sys_settings.wallpaper = LiveWallpaper::OviAurora;
                sys_settings.custom_wallpaper_path.clear();
                init_wallpaper_time = 2.8;
                Vec::new()
            }
            "lock_ovi" => {
                sys_settings.wallpaper = LiveWallpaper::OviAurora;
                sys_settings.custom_wallpaper_path.clear();
                init_wallpaper_time = 2.8;
                locked = true;
                Vec::new()
            }
            "burst_ovi" => {
                sys_settings.wallpaper = LiveWallpaper::OviAurora;
                sys_settings.custom_wallpaper_path.clear();
                init_wallpaper_time = 3.2;
                locked = false;
                init_lock_progress_override = Some(0.46);
                init_unlock_pulse = 0.36;
                init_ovi_burst = 0.36;
                Vec::new()
            }
            "dock_panel" => {
                sys_settings.wallpaper = LiveWallpaper::OviAurora;
                sys_settings.custom_wallpaper_path.clear();
                sys_settings.dock_style = DockStyle::Panel;
                sys_settings.dock_position = DockPosition::Bottom;
                sys_settings.dock_hide_mode = DockHideMode::AlwaysVisible;
                sys_settings.topbar_floating = true;
                init_wallpaper_time = 2.8;
                Vec::new()
            }
            "dock_left" => {
                sys_settings.wallpaper = LiveWallpaper::OviAurora;
                sys_settings.custom_wallpaper_path.clear();
                sys_settings.dock_style = DockStyle::Floating;
                sys_settings.dock_position = DockPosition::Left;
                sys_settings.dock_hide_mode = DockHideMode::AlwaysVisible;
                sys_settings.dock_icon_size = 44.0;
                init_wallpaper_time = 2.8;
                Vec::new()
            }
            "desktop_ps" | "desktop_silk" => {
                sys_settings.wallpaper = LiveWallpaper::Bloom;
                sys_settings.custom_wallpaper_path.clear();
                init_wallpaper_time = 3.4;
                Vec::new()
            }
            "lock_ps" | "lock_silk" => {
                sys_settings.wallpaper = LiveWallpaper::Bloom;
                sys_settings.custom_wallpaper_path.clear();
                init_wallpaper_time = 3.4;
                locked = true;
                Vec::new()
            }
            "morph_ps" | "morph_silk" => {
                sys_settings.wallpaper = LiveWallpaper::Bloom;
                sys_settings.custom_wallpaper_path.clear();
                init_wallpaper_time = 3.8;
                locked = false;
                init_lock_progress_override = Some(0.52);
                init_unlock_pulse = 0.38;
                Vec::new()
            }
            "desktop_aurora" => {
                sys_settings.wallpaper = LiveWallpaper::Dunes;
                sys_settings.custom_wallpaper_path.clear();
                init_wallpaper_time = 4.2;
                Vec::new()
            }
            "lock_aurora" => {
                sys_settings.wallpaper = LiveWallpaper::Dunes;
                sys_settings.custom_wallpaper_path.clear();
                init_wallpaper_time = 4.2;
                locked = true;
                Vec::new()
            }
            "desktop_nebula" => {
                sys_settings.wallpaper = LiveWallpaper::Horizon;
                sys_settings.custom_wallpaper_path.clear();
                init_wallpaper_time = 5.1;
                Vec::new()
            }
            "lock_nebula" => {
                sys_settings.wallpaper = LiveWallpaper::Horizon;
                sys_settings.custom_wallpaper_path.clear();
                init_wallpaper_time = 5.1;
                locked = true;
                Vec::new()
            }
            "lock_avatar" => {
                locked = true;
                if !sys_settings.has_password() {
                    sys_settings.password_hash = hash_password("winos");
                }
                Vec::new()
            }
            "terminal" => vec![WindowInstance {
                kind: WindowKind::Terminal,
                workspace: 0,
                x: 120.0,
                y: 44.0,
                width: 1020.0,
                height: 610.0,
                snap: SnapMode::Floating,
                minimized: false,
            }],
            "network" | "bluetooth" | "settings" | "settings_user" | "settings_display"
            | "settings_power" | "settings_updates" | "settings_about" | "settings_appearance"
            | "settings_panels" | "settings_remote" => {
                settings_tab = match initial_view.as_str() {
                    "network" => SettingsTab::Network,
                    "bluetooth" => SettingsTab::Bluetooth,
                    "settings_remote" => SettingsTab::RemoteAccess,
                    "settings_user" => SettingsTab::User,
                    "settings_display" => SettingsTab::Display,
                    "settings_power" => SettingsTab::Power,
                    "settings_appearance" => SettingsTab::Appearance,
                    "settings_panels" => SettingsTab::Panels,
                    "settings_updates" => SettingsTab::Updates,
                    _ => SettingsTab::About,
                };
                vec![WindowInstance {
                    kind: WindowKind::Settings,
                    workspace: 0,
                    x: 100.0,
                    y: 36.0,
                    width: 1080.0,
                    height: 650.0,
                    snap: SnapMode::Floating,
                    minimized: false,
                }]
            }
            "store_dark" => vec![WindowInstance {
                kind: WindowKind::Store,
                workspace: 0,
                x: 80.0,
                y: 26.0,
                width: 1200.0,
                height: 660.0,
                snap: SnapMode::Floating,
                minimized: false,
            }],
            "store_detail" => {
                accent = AccentPreset::Violet;
                store_selected_id = Some("org.blender.Blender".to_string());
                vec![WindowInstance {
                    kind: WindowKind::Store,
                    workspace: 0,
                    x: 80.0,
                    y: 26.0,
                    width: 1200.0,
                    height: 660.0,
                    snap: SnapMode::Floating,
                    minimized: false,
                }]
            }
            "store_light" => {
                dark_mode = false;
                accent = AccentPreset::Emerald;
                store_category = StoreCategory::Games;
                vec![WindowInstance {
                    kind: WindowKind::Store,
                    workspace: 0,
                    x: 80.0,
                    y: 26.0,
                    width: 1200.0,
                    height: 660.0,
                    snap: SnapMode::Floating,
                    minimized: false,
                }]
            }
            "snapped" => vec![
                WindowInstance {
                    kind: WindowKind::Explorer,
                    workspace: 0,
                    x: 12.0,
                    y: 10.0,
                    width: 660.0,
                    height: 675.0,
                    snap: SnapMode::LeftHalf,
                    minimized: false,
                },
                WindowInstance {
                    kind: WindowKind::TaskManager,
                    workspace: 0,
                    x: 684.0,
                    y: 10.0,
                    width: 660.0,
                    height: 675.0,
                    snap: SnapMode::RightHalf,
                    minimized: false,
                },
            ],
            "lock_screen" => {
                locked = true;
                accent = AccentPreset::Violet;
                vec![WindowInstance {
                    kind: WindowKind::Explorer,
                    workspace: 0,
                    x: 110.0,
                    y: 36.0,
                    width: 1140.0,
                    height: 625.0,
                    snap: SnapMode::Floating,
                    minimized: false,
                }]
            }
            "hw_control" => {
                control_center_open = true;
                dark_mode = true;
                vec![WindowInstance {
                    kind: WindowKind::Explorer,
                    workspace: 0,
                    x: 96.0,
                    y: 36.0,
                    width: 1140.0,
                    height: 625.0,
                    snap: SnapMode::Floating,
                    minimized: false,
                }]
            }
            "kernel_reg_edit" => {
                monitor_tab = MonitorTab::KernelNt;
                accent = AccentPreset::Emerald;
                vec![WindowInstance {
                    kind: WindowKind::TaskManager,
                    workspace: 0,
                    x: 130.0,
                    y: 36.0,
                    width: 1100.0,
                    height: 630.0,
                    snap: SnapMode::Floating,
                    minimized: false,
                }]
            }
            "recycle_bin" => {
                active_explorer_tab = 1;
                dark_mode = false;
                vec![WindowInstance {
                    kind: WindowKind::Explorer,
                    workspace: 0,
                    x: 110.0,
                    y: 36.0,
                    width: 1140.0,
                    height: 625.0,
                    snap: SnapMode::Floating,
                    minimized: false,
                }]
            }
            _ => vec![WindowInstance {
                kind: WindowKind::Explorer,
                workspace: 0,
                x: 110.0,
                y: 36.0,
                width: 1140.0,
                height: 625.0,
                snap: SnapMode::Floating,
                minimized: false,
            }],
        };

        let mut explorer_tabs = if initial_view == "recycle_bin" { vec![tab_pf, tab_pc] } else { let _ = tab_pf; vec![tab_pc] };
        if initial_view == "recycle_bin" {
            explorer_tabs[1] = ExplorerTab {
                title: "Корзина".to_string(),
                location: ExplorerLocation::RecycleBin,
                history: vec![ExplorerLocation::ThisPc],
                items: Vec::new(),
                selected_index: None,
            };
        }

        let today = Local::now().date_naive();
        let notifications: Vec<NotificationItem> = Vec::new();

        let address_input = explorer_tabs[active_explorer_tab]
            .location
            .display_address();
        let initial_term_cwd = sysroot.drive_c().to_path_buf();

        let init_viewport = if std::env::var("WINOS_DESKTOP_SESSION").as_deref() == Ok("1") {
            (1280.0_f32, 800.0_f32)
        } else {
            (1360.0_f32, 820.0_f32)
        };
        let init_lock_progress = init_lock_progress_override.unwrap_or(if locked { 1.0 } else { 0.0 });
        let init_ovi_energy = 0.85 + 0.15 * init_lock_progress;
        let prescale_init = gpu_accel.shell_software_renderer;
        let ovi_frame_handle = if prescale_init {
            render_ovi_aurora_prescaled_handle(
                360,
                225,
                init_viewport.0 as u32,
                init_viewport.1 as u32,
                init_wallpaper_time,
                0.0,
                init_lock_progress,
                init_ovi_burst,
                init_ovi_energy,
                dark_mode,
            )
        } else {
            render_ovi_aurora_handle(
                360,
                225,
                init_wallpaper_time,
                0.0,
                init_lock_progress,
                init_ovi_burst,
                init_ovi_energy,
                dark_mode,
            )
        };
        let ovi_preview_handle = render_ovi_aurora_handle(
            320,
            94,
            init_wallpaper_time,
            0.0,
            0.0,
            0.0,
            0.85,
            dark_mode,
        );

        let custom_wallpaper_handle = if !sys_settings.custom_wallpaper_path.trim().is_empty() {
            let p = PathBuf::from(sys_settings.custom_wallpaper_path.trim());
            if p.is_file() {
                Some(image::Handle::from_path(p))
            } else {
                None
            }
        } else {
            None
        };
        let custom_wallpaper_input = sys_settings.custom_wallpaper_path.clone();
        let wallpaper_quick_list = scan_user_wallpapers(sysroot.root_dir(), &user_name);
        let default_pictures = sysroot
            .drive_c()
            .join("Users")
            .join(&user_name)
            .join("Pictures");
        let wallpaper_browser_dir = if default_pictures.is_dir() {
            default_pictures
        } else if let Ok(home) = std::env::var("HOME") {
            let h = PathBuf::from(&home);
            if h.join("Pictures").is_dir() {
                h.join("Pictures")
            } else if h.join("Изображения").is_dir() {
                h.join("Изображения")
            } else {
                h
            }
        } else {
            sysroot.drive_c().to_path_buf()
        };

        let has_init_windows = windows.iter().any(|w| !w.minimized && w.workspace == 0);
        let init_dock_reveal = match sys_settings.dock_hide_mode {
            DockHideMode::AlwaysVisible => 1.0,
            DockHideMode::IntelliHide => if has_init_windows { 0.0 } else { 1.0 },
            DockHideMode::AutoHide => 0.0,
        };
        let init_topbar_reveal = match sys_settings.topbar_mode {
            TopbarMode::AlwaysVisible => 1.0,
            TopbarMode::AutoHide | TopbarMode::Hidden => 0.0,
        };
        let init_dock_size = sys_settings.dock_icon_size.clamp(32.0, 64.0);
        let init_clock_label = format_ru_clock(
            sys_settings.clock_24h,
            sys_settings.topbar_show_date,
            sys_settings.topbar_show_seconds,
        );
        let installed_version = read_installed_version();
        let update_repo = read_update_repo();
        let update_disk_state = inspect_update_disk_state(sysroot.root_dir());
        let remote_cfg = RemoteAccessConfig::load(sysroot.root_dir());
        let remote_runtime = probe_remote_runtime(sysroot.root_dir(), &remote_cfg);
        let _ = sync_missioncenter_theme(sysroot.root_dir(), dark_mode, accent);
        let ssh_port_input = remote_cfg.ssh_port.to_string();
        let rdp_port_input = remote_cfg.rdp_port.to_string();
        let rdp_password_input = remote_cfg.rdp_password.clone();
        let vnc_port_input = remote_cfg.vnc_port.to_string();
        let vnc_password_input = remote_cfg.vnc_password.clone();

        let shell = Self {
            sysroot,
            compat_db,
            caps,
            hw,
            nt_client,
            drives,
            pinned_exes,
            recycle_entries,
            dark_mode,
            accent,
            layout_ru: true,
            kb_layouts: winos_dwm::keyboard::InputConfig::load(&PathBuf::from(
                std::env::var("WINOS_ROOT").unwrap_or_else(|_| "/var/lib/winos".into()),
            ))
            .layouts,
            kb_active: 0,
            overview_open: std::env::var_os("WILI_DEBUG_OVERVIEW").is_some(),
            overview_t: 0.0,
            overview_hover: None,
            input_cfg: winos_dwm::keyboard::InputConfig::load(&shell_winos_root()),
            shortcuts: winos_dwm::shortcuts::Shortcuts::load(&shell_winos_root()),
            shortcut_capture: None,
            display_modes: Vec::new(),
            display_sel_res: None,
            display_pending: None,
            locked,
            gpu_accel,
            wallpaper_time: init_wallpaper_time,
            wallpaper_phase: 0.0,
            lock_progress: init_lock_progress,
            unlock_pulse: init_unlock_pulse,
            ovi_burst: init_ovi_burst,
            lock_shake: 0.0,
            ovi_frame_handle,
            ovi_is_prescaled: prescale_init,
            wp_publish: std::env::var_os("WILI_DWM_WALLPAPER")
                .filter(|_| prescale_init)
                .map(PathBuf::from),
            wp_key: String::new(),
            ovi_preview_handle,
            custom_wallpaper_handle,
            custom_wallpaper_input,
            wallpaper_picker_open: false,
            wallpaper_browser_dir,
            wallpaper_quick_list,
            dock_reveal: init_dock_reveal,
            dock_edge_hover_since: None,
            topbar_reveal: init_topbar_reveal,
            freeze_morph_preview: matches!(
                initial_view.as_str(),
                "morph_ps" | "morph_silk" | "burst_ovi"
            ),
            cursor_task_token_active: false,
            last_cursor_task_keepalive: None,
            current_workspace: 0,
            launcher_open: false,
            control_center_open,
            calendar_open: false,
            launcher_search: String::new(),
            cal_year: today.year(),
            cal_month: today.month(),
            notifications,
            windows,
            cursor_pos: Point::ORIGIN,
            dragging_window: None,
            power_menu_open: false,
            resizing_window: None,
            last_frame: None,
            viewport: init_viewport,
            cursor_in_window: false,
            dock_scales: [init_dock_size; 9],
            overlay_anim: if control_center_open { 1.0 } else { 0.0 },
            flatpak_status,
            store_curated,
            store_installed,
            store_live_hits: Vec::new(),
            store_category,
            store_search: String::new(),
            store_selected_id,
            store_busy_id: None,
            store_searching: false,
            store_custom_id: String::new(),
            term_cwd: initial_term_cwd,
            term_input: String::new(),
            term_entries: vec![TerminalEntry {
                prompt: "WiLi OS".to_string(),
                command: "uname -sr".to_string(),
                output: "WiLi OS v0.5 • Встроенный терминал (/bin/sh). Введите команду или нажмите быструю кнопку выше (winos doctor, GPU, Wi-Fi, Bluetooth).".to_string(),
                exit_code: 0,
            }],
            term_history: Vec::new(),
            term_hist_cursor: None,
            term_running: false,
            wireless,
            wifi_selected_ssid: String::new(),
            wifi_password: String::new(),
            wireless_busy: false,
            explorer_tabs,
            active_explorer_tab,
            explorer_view: ExplorerViewMode::List,
            sort_desc: false,
            show_details_pane: false,
            hovered_item: None,
            user_name: user_name.clone(),
            sort_field: SortField::Name,
            folder_filter: String::new(),
            editing_address: false,
            address_input,
            file_clipboard: None,
            renaming_index: None,
            rename_input: String::new(),
            context_menu: None,
            monitor_tab,
            settings_tab,
            settings_search: String::new(),
            hostname_input: sys_settings.hostname.clone(),
            dns_primary_input: sys_settings.dns_primary.clone(),
            dns_secondary_input: sys_settings.dns_secondary.clone(),
            user_name_input: user_name.clone(),
            cur_password_input: String::new(),
            new_password_input: String::new(),
            confirm_password_input: String::new(),
            show_settings_password: false,
            lock_password_input: String::new(),
            lock_error: None,
            remote_cfg,
            remote_runtime,
            ssh_port_input,
            rdp_port_input,
            rdp_password_input,
            vnc_port_input,
            vnc_password_input,
            ssh_key_input: String::new(),
            installed_version,
            update_repo,
            update_check: None,
            update_disk_state,
            update_busy: false,
            update_busy_label: String::new(),
            update_last_checked: None,
            clock_label: init_clock_label,
            lock_clock: Local::now()
                .format(if sys_settings.clock_24h { "%H:%M" } else { "%I:%M %p" })
                .to_string(),
            sys_settings,
            sys_report,
            snapshot,
            cpu_history: build_initial_curve(cur_cpu, 0.35),
            ram_history: build_initial_curve(cur_mem, 0.10),
            reg_key_input: r"Software\WiLiOS\UserPrefs".to_string(),
            reg_name_input: "ThemeMode".to_string(),
            reg_val_input: "AuroraDark".to_string(),
            run_input: r"C:\Program Files\WiLi_DX12_Game.exe".to_string(),
            lock_date: format_ru_long_date(),
            toast: None,
            toast_at: None,
            capture_out,
            capture_requested: false,
        };
        shell.sync_event_filter();

        (shell, Task::none())
    }

    fn theme(&self) -> Theme {
        if self.dark_mode {
            Theme::Dark
        } else {
            Theme::Light
        }
    }

    fn refresh_clock_labels(&mut self) {
        self.clock_label = format_ru_clock(
            self.sys_settings.clock_24h,
            self.sys_settings.topbar_show_date,
            self.sys_settings.topbar_show_seconds,
        );
        self.lock_clock = Local::now()
            .format(if self.sys_settings.clock_24h {
                "%H:%M"
            } else {
                "%I:%M %p"
            })
            .to_string();
        self.lock_date = format_ru_long_date();
    }

    fn refresh_ovi_frame(&mut self) {
        let energy = 0.85 + 0.15 * self.lock_progress + 0.25 * (if self.ovi_burst > 0.001 { 1.0 - self.ovi_burst } else { 0.0 });
        if self.gpu_accel.shell_software_renderer {
            // On the CPU renderer the wallpaper must match the screen 1:1: letting tiny-skia
            // upscale a small frame costs a full-screen bilinear pass (hundreds of ms) on every
            // redraw, which made the whole desktop run at 1-2 FPS.
            if let Some(path) = self.wp_publish.clone() {
                // The compositor shows the wallpaper; we only draw the UI on top of it.
                let (w, h, px) = render_live_prescaled_rgba(
                    self.sys_settings.wallpaper,
                    360,
                    225,
                    self.viewport.0.round().max(320.0) as u32,
                    self.viewport.1.round().max(240.0) as u32,
                    self.wallpaper_time,
                    self.wallpaper_phase,
                    self.lock_progress,
                    self.ovi_burst,
                    energy,
                    self.dark_mode,
                );
                publish_wallpaper_rgba(&path, w, h, &px);
                self.ovi_is_prescaled = true;
                return;
            }
            let (w, h, px) = render_live_prescaled_rgba(
                self.sys_settings.wallpaper,
                360,
                225,
                self.viewport.0.round().max(320.0) as u32,
                self.viewport.1.round().max(240.0) as u32,
                self.wallpaper_time,
                self.wallpaper_phase,
                self.lock_progress,
                self.ovi_burst,
                energy,
                self.dark_mode,
            );
            self.ovi_frame_handle = image::Handle::from_rgba(w, h, px);
            self.ovi_is_prescaled = true;
        } else {
            let (w, h) = if self.gpu_accel.shell_software_renderer {
                (240, 150)
            } else {
                (360, 225)
            };
            self.ovi_frame_handle = image::Handle::from_rgba(w, h, render_live_rgba(
                self.sys_settings.wallpaper,
                w,
                h,
                self.wallpaper_time,
                self.wallpaper_phase,
                self.lock_progress,
                self.ovi_burst,
                energy,
                self.dark_mode,
            ));
            self.ovi_is_prescaled = false;
        }
    }

    /// Keeps the compositor wallpaper in step with settings (custom image, fit, theme, size).
    fn sync_published_wallpaper(&mut self) {
        let Some(path) = self.wp_publish.clone() else {
            return;
        };
        let custom = if self.custom_wallpaper_handle.is_some() {
            self.sys_settings.custom_wallpaper_path.trim().to_string()
        } else {
            String::new()
        };
        let (vw, vh) = (
            self.viewport.0.round().max(320.0) as u32,
            self.viewport.1.round().max(240.0) as u32,
        );
        let key = format!(
            "{custom}|{}|{vw}x{vh}|{}|{}",
            self.sys_settings.wallpaper_fit.as_key(),
            self.dark_mode,
            self.sys_settings.wallpaper.as_key()
        );
        if key == self.wp_key {
            return;
        }
        self.wp_key = key;
        if !custom.is_empty() {
            let fit = self.sys_settings.wallpaper_fit;
            let backdrop = if self.dark_mode { [8, 13, 28] } else { [232, 238, 248] };
            std::thread::spawn(move || {
                if let Some(px) =
                    fit_image_to_screen(std::path::Path::new(&custom), fit, vw, vh, backdrop)
                {
                    publish_wallpaper_rgba(&path, vw, vh, &px);
                }
            });
        } else {
            self.refresh_ovi_frame();
        }
    }

    /// True when the compositor draws the current wallpaper and the shell stays transparent.
    fn wallpaper_by_compositor(&self) -> bool {
        self.wp_publish.is_some()
    }

    fn load_display_modes(&mut self) {
        let raw = std::fs::read_to_string("/run/wili-display-modes").unwrap_or_default();
        self.display_modes = raw
            .lines()
            .filter_map(|l| {
                let mut it = l.split_whitespace();
                let m = it.next()?;
                let flags: Vec<&str> = it.collect();
                let (res, hz) = m.split_once('@')?;
                let (w, h) = res.split_once('x')?;
                Some((
                    w.parse().ok()?,
                    h.parse().ok()?,
                    hz.parse().ok()?,
                    flags.contains(&"current"),
                    flags.contains(&"preferred"),
                ))
            })
            .collect();
    }

    fn save_input_cfg(&mut self) {
        let path = winos_dwm::keyboard::InputConfig::path(&shell_winos_root());
        if let Some(dir) = path.parent() {
            let _ = std::fs::create_dir_all(dir);
        }
        let _ = std::fs::write(&path, self.input_cfg.serialize());
        if !dwm_ipc::available() {
            return;
        }
        self.kb_layouts = self.input_cfg.layouts.clone();
        self.kb_active = 0;
    }

    fn save_shortcuts(&mut self) {
        let path = winos_dwm::shortcuts::Shortcuts::path(&shell_winos_root());
        if let Some(dir) = path.parent() {
            let _ = std::fs::create_dir_all(dir);
        }
        let _ = std::fs::write(&path, self.shortcuts.serialize());
        dwm_ipc::send("reload_shortcuts");
    }

    /// Records the next key combination for the shortcut being edited.
    fn capture_shortcut_key(
        &mut self,
        physical: keyboard::key::Physical,
        modifiers: keyboard::Modifiers,
    ) -> Task<Message> {
        let Some(action) = self.shortcut_capture else {
            return Task::none();
        };
        let keyboard::key::Physical::Code(code) = physical else {
            return Task::none();
        };
        let Some(evdev) = physical_to_evdev(code) else {
            return Task::none(); // modifier alone or unsupported key: keep waiting
        };
        let plain = !modifiers.control() && !modifiers.alt() && !modifiers.shift() && !modifiers.logo();
        if plain && evdev == 1 {
            return self.update(Message::ShortcutCancelCapture); // Esc
        }
        if plain && evdev == 14 {
            self.shortcuts.set(action, None); // Backspace disables
        } else {
            self.shortcuts.set(
                action,
                Some(winos_dwm::shortcuts::Combo {
                    ctrl: modifiers.control(),
                    alt: modifiers.alt(),
                    shift: modifiers.shift(),
                    sup: modifiers.logo(),
                    key: evdev,
                }),
            );
        }
        self.shortcut_capture = None;
        dwm_ipc::send("capture off");
        self.save_shortcuts();
        Task::none()
    }

    /// Short layout code for the top bar (EN / RU / UA ...).
    fn layout_short_label(&self) -> String {
        if !dwm_ipc::available() {
            return if self.layout_ru { "RU".into() } else { "EN".into() };
        }
        let code = self
            .kb_layouts
            .get(self.kb_active)
            .map(String::as_str)
            .unwrap_or("us");
        match code {
            "us" | "gb" => "EN".into(),
            "ua" => "UA".into(),
            "by" => "BY".into(),
            other => other.to_ascii_uppercase(),
        }
    }

    /// Reads `/run/wili-input-state` written by the compositor.
    fn refresh_layout_state(&mut self) {
        let Ok(raw) = std::fs::read_to_string("/run/wili-input-state") else {
            return;
        };
        for line in raw.lines() {
            if let Some(v) = line.strip_prefix("layout=") {
                self.kb_active = v.trim().parse().unwrap_or(0);
            } else if let Some(v) = line.strip_prefix("names=") {
                let names: Vec<String> = v.split(',').map(|x| x.trim().to_string()).filter(|x| !x.is_empty()).collect();
                if !names.is_empty() {
                    self.kb_layouts = names;
                }
            }
        }
    }

    /// Applies a command sent by the compositor (global shortcut or state change).
    fn handle_dwm_command(&mut self, cmd: &str) -> Task<Message> {
        let mut parts = cmd.split_whitespace();
        let head = parts.next().unwrap_or("");
        let arg = parts.next();
        if head == "layout" {
            self.refresh_layout_state();
            return Task::none();
        }
        if self.locked {
            // Only hardware keys work on the lock screen.
            return match head {
                "vol_up" | "vol_down" | "vol_mute" | "bright_up" | "bright_down" => {
                    self.handle_hardware_key(head)
                }
                "power" => self.update(Message::TogglePowerMenu),
                _ => Task::none(),
            };
        }
        let focused = self.focused_window_kind();
        match head {
            "overview" => return self.update(Message::ToggleOverview),
            "launcher" => {
                self.overview_open = false;
                return self.update(Message::ToggleLauncher);
            }
            "explorer" => return self.update(Message::OpenOrFocusWindow(WindowKind::Explorer)),
            "settings" => return self.update(Message::OpenOrFocusWindow(WindowKind::Settings)),
            "terminal" => return self.update(Message::OpenOrFocusWindow(WindowKind::Terminal)),
            "taskmgr" => return self.update(Message::OpenOrFocusWindow(WindowKind::TaskManager)),
            "run" => return self.update(Message::OpenOrFocusWindow(WindowKind::RunDialog)),
            "lock" => {
                self.overview_open = false;
                return self.update(Message::LockScreen);
            }
            "notifications" => return self.update(Message::ToggleControlCenter),
            "power" | "sleep" => {
                if head == "sleep" {
                    return self.update(Message::SuspendSystem);
                }
                self.control_center_open = true;
                self.power_menu_open = true;
            }
            "desktop" => {
                // Toggle: minimize everything on this desktop, or bring it all back.
                let here: Vec<usize> = self
                    .windows
                    .iter()
                    .enumerate()
                    .filter(|(_, w)| w.workspace == self.current_workspace)
                    .map(|(i, _)| i)
                    .collect();
                let any_open = here.iter().any(|&i| !self.windows[i].minimized);
                for i in here {
                    self.windows[i].minimized = any_open;
                }
            }
            "switch_window" => {
                let here: Vec<WindowKind> = self
                    .windows
                    .iter()
                    .filter(|w| w.workspace == self.current_workspace)
                    .map(|w| w.kind)
                    .collect();
                if here.len() > 1 {
                    // Raise the window just below the top one (classic Alt+Tab toggle).
                    let k = here[here.len() - 2];
                    if let Some(w) = self.windows.iter_mut().find(|w| w.kind == k) {
                        w.minimized = false;
                    }
                    self.bring_to_front(k);
                } else if let Some(&k) = here.first() {
                    if let Some(w) = self.windows.iter_mut().find(|w| w.kind == k) {
                        w.minimized = false;
                    }
                }
            }
            "close" => {
                if let Some(k) = focused {
                    return self.update(Message::CloseWindow(k));
                }
            }
            "maximize" => {
                if let Some(k) = focused {
                    return self.update(Message::SetWindowSnap(k, SnapMode::Maximized));
                }
            }
            "restore" => {
                if let Some(k) = focused {
                    let snapped = self.windows.iter().any(|w| w.kind == k && w.snap != SnapMode::Floating);
                    if snapped {
                        if let Some(w) = self.windows.iter_mut().find(|w| w.kind == k) {
                            w.snap = SnapMode::Floating;
                        }
                    } else {
                        return self.update(Message::MinimizeWindow(k));
                    }
                }
            }
            "snap_left" => {
                if let Some(k) = focused {
                    return self.update(Message::SetWindowSnap(k, SnapMode::LeftHalf));
                }
            }
            "snap_right" => {
                if let Some(k) = focused {
                    return self.update(Message::SetWindowSnap(k, SnapMode::RightHalf));
                }
            }
            "move_ws_prev" | "move_ws_next" => {
                if let Some(k) = focused {
                    let ws = if head == "move_ws_prev" {
                        self.current_workspace.saturating_sub(1)
                    } else {
                        (self.current_workspace + 1).min(WORKSPACES - 1)
                    };
                    if let Some(w) = self.windows.iter_mut().find(|w| w.kind == k) {
                        w.workspace = ws;
                    }
                    return self.update(Message::SwitchWorkspace(ws));
                }
            }
            "ws" => {
                if let Some(n) = arg.and_then(|a| a.parse::<usize>().ok()) {
                    // The compositor already switched; just follow it.
                    self.current_workspace = n.min(WORKSPACES - 1);
                    self.context_menu = None;
                }
            }
            "screenshot_ready" => {
                // The compositor dumped the full screen; store it as PNG in Pictures.
                let src = arg.unwrap_or("/run/wili-screenshot.bgra").to_string();
                let dir = self
                    .sysroot
                    .drive_c()
                    .join("Users")
                    .join(&self.user_name)
                    .join("Pictures");
                let name = format!("Снимок экрана {}.png", Local::now().format("%Y-%m-%d %H-%M-%S"));
                let dest = dir.join(&name);
                return Task::perform(
                    async move { save_screen_dump_png(&src, &dir, &dest).map(|_| name) },
                    Message::ScreenshotDone,
                );
            }
            "vol_up" | "vol_down" | "vol_mute" | "bright_up" | "bright_down" => {
                return self.handle_hardware_key(head);
            }
            _ => {}
        }
        Task::none()
    }

    fn handle_hardware_key(&mut self, key: &str) -> Task<Message> {
        match key {
            "vol_up" => self.update(Message::VolumeChanged((self.hw.volume_pct + 5.0).min(100.0))),
            "vol_down" => self.update(Message::VolumeChanged((self.hw.volume_pct - 5.0).max(0.0))),
            "vol_mute" => self.update(Message::ToggleMute),
            "bright_up" => {
                self.update(Message::BrightnessChanged((self.hw.brightness_pct + 5.0).min(100.0)))
            }
            "bright_down" => {
                self.update(Message::BrightnessChanged((self.hw.brightness_pct - 5.0).max(5.0)))
            }
            _ => Task::none(),
        }
    }

    fn refresh_ovi_preview(&mut self) {
        self.ovi_preview_handle = render_ovi_aurora_handle(
            320,
            94,
            self.wallpaper_time,
            self.wallpaper_phase * 0.25,
            0.0,
            0.0,
            0.85,
            self.dark_mode,
        );
    }

    fn has_visible_windows_here(&self) -> bool {
        self.windows
            .iter()
            .any(|w| !w.minimized && w.workspace == self.current_workspace)
    }

    fn dock_target_reveal(&self) -> f32 {
        if self.locked || self.lock_progress > 0.2 {
            return 0.0;
        }
        let want = dock_should_be_visible_raw(
            self.sys_settings.dock_hide_mode,
            self.sys_settings.dock_position,
            self.cursor_pos,
            self.cursor_in_window,
            self.viewport,
            self.dock_reveal > 0.25,
            self.sys_settings.dock_icon_size,
            self.has_visible_windows_here(),
            self.launcher_open,
        );
        if !want {
            return 0.0;
        }
        // Apply configurable edge reveal delay only when waking from a fully hidden state
        if self.dock_reveal < 0.05
            && self.sys_settings.dock_hide_mode != DockHideMode::AlwaysVisible
            && !self.launcher_open
            && !(self.sys_settings.dock_hide_mode == DockHideMode::IntelliHide
                && !self.has_visible_windows_here())
            && self.sys_settings.dock_reveal_delay_ms > 0
        {
            if let Some(since) = self.dock_edge_hover_since {
                if since.elapsed() < Duration::from_millis(self.sys_settings.dock_reveal_delay_ms as u64) {
                    return 0.0;
                }
            } else {
                return 0.0;
            }
        }
        1.0
    }

    fn topbar_target_reveal(&self) -> f32 {
        if self.locked || self.lock_progress > 0.2 {
            return 0.0;
        }
        match self.sys_settings.topbar_mode {
            TopbarMode::AlwaysVisible => 1.0,
            TopbarMode::Hidden => 0.0,
            TopbarMode::AutoHide => {
                if self.calendar_open || self.control_center_open {
                    return 1.0;
                }
                let band = if self.topbar_reveal > 0.25 {
                    self.sys_settings.topbar_height as f32 + 18.0
                } else {
                    10.0
                };
                if self.cursor_in_window && self.cursor_pos.y <= band {
                    1.0
                } else {
                    0.0
                }
            }
        }
    }

    fn dock_target_for_slot(&self, slot: usize) -> f32 {
        let base = self.sys_settings.dock_icon_size.clamp(32.0, 64.0);
        if !self.sys_settings.dock_magnification
            || !self.cursor_in_window
            || self.locked
            || self.lock_progress > 0.05
            || self.dock_reveal < 0.35
        {
            return base;
        }
        let pinned_count = if self.sys_settings.dock_show_pinned {
            self.pinned_exes.len().min(3)
        } else {
            0
        };
        dock_proximity_target_size_ex(
            slot,
            pinned_count,
            self.cursor_pos,
            self.viewport,
            base,
            self.sys_settings.dock_magnification_boost.clamp(6.0, 22.0),
            self.sys_settings.dock_position,
        )
    }

    /// True when desktop wallpaper is completely covered by maximized/tiled windows.
    /// Always returns `false` on the Lock Screen or during Lock <-> Desktop transitions
    /// so the transformed lock wallpaper always plays smoothly.
    fn is_wallpaper_occluded(&self) -> bool {
        if self.locked || self.lock_progress > 0.001 {
            return false;
        }
        is_desktop_occluded_by_windows(&self.windows, self.current_workspace, self.viewport)
    }

    /// True while the user is viewing the live wallpaper preview cards in Settings -> Appearance.
    fn is_appearance_preview_visible(&self) -> bool {
        !self.locked
            && self.lock_progress < 0.01
            && self.settings_tab == SettingsTab::Appearance
            && self
                .windows
                .iter()
                .any(|w| w.kind == WindowKind::Settings && !w.minimized && w.workspace == self.current_workspace)
    }

    fn should_animate_live_wallpaper(&self) -> bool {
        if self.capture_out.is_some() || self.freeze_morph_preview {
            return false;
        }
        if !self.sys_settings.live_wallpaper {
            return false;
        }
        if self.custom_wallpaper_handle.is_some() && !self.is_appearance_preview_visible() {
            return false;
        }
        !self.is_wallpaper_occluded() || self.is_appearance_preview_visible()
    }

    fn needs_high_fps_frames(&self) -> bool {
        if self.capture_out.is_some() || self.freeze_morph_preview {
            return false;
        }
        if std::env::var_os("WILI_FAKE_DRAG").is_some() {
            return true;
        }
        let ov_target = if self.overview_open { 1.0 } else { 0.0 };
        if (self.overview_t - ov_target).abs() > 0.001 {
            return true;
        }
        let lock_target = if self.locked { 1.0_f32 } else { 0.0_f32 };
        if (self.lock_progress - lock_target).abs() > 0.002 {
            return true;
        }
        if self.unlock_pulse > 0.001 && self.unlock_pulse < 0.999 {
            return true;
        }
        if self.ovi_burst > 0.001 && self.ovi_burst < 0.999 {
            return true;
        }
        if self.lock_shake > 0.01 {
            return true;
        }
        if (self.dock_reveal - self.dock_target_reveal()).abs() > 0.01 {
            return true;
        }
        if self.dock_edge_hover_since.is_some() && self.dock_reveal < 0.05 {
            return true;
        }
        if (self.topbar_reveal - self.topbar_target_reveal()).abs() > 0.01 {
            return true;
        }
        let target_ov = if self.launcher_open || self.control_center_open || self.calendar_open {
            1.0
        } else {
            0.0
        };
        if (self.overlay_anim - target_ov).abs() > 0.01 {
            return true;
        }
        for (i, &cur) in self.dock_scales.iter().enumerate() {
            if (cur - self.dock_target_for_slot(i)).abs() > 0.08 {
                return true;
            }
        }
        false
    }

    fn subscription(&self) -> Subscription<Message> {
        let mut subs = Vec::new();
        let interval = if self.capture_out.is_some() {
            Duration::from_millis(550)
        } else if self.sys_settings.topbar_show_seconds {
            Duration::from_secs(1)
        } else {
            Duration::from_secs(2)
        };
        subs.push(time::every(interval).map(|_| Message::Tick));
        subs.push(event::listen_with(filter_global_event));
        if dwm_ipc::available() {
            subs.push(Subscription::run(dwm_ipc::commands));
        }
        if self.needs_high_fps_frames() {
            // Smooth VSync-paced transitions (lock/unlock morph, dock auto-hide & wave, popovers)
            subs.push(window::frames().map(Message::AnimFrame));
        } else if self.should_animate_live_wallpaper() {
            // Ambient live wallpaper playback (~18 FPS on CPU tiny-skia, ~30 FPS on GPU)
            let period_ms = if self.gpu_accel.shell_software_renderer {
                55
            } else {
                33
            };
            subs.push(time::every(Duration::from_millis(period_ms)).map(Message::AnimFrame));
        }
        Subscription::batch(subs)
    }

    fn palette(&self) -> GlassPalette {
        GlassPalette::build(self.dark_mode, self.accent)
    }

    fn focused_window_kind(&self) -> Option<WindowKind> {
        self.windows
            .iter()
            .rev()
            .find(|w| !w.minimized && w.workspace == self.current_workspace)
            .map(|w| w.kind)
    }

    fn active_app_title(&self) -> &'static str {
        match self.focused_window_kind() {
            None => "Рабочий стол",
            Some(WindowKind::Explorer) => "Проводник",
            Some(WindowKind::Store) => "Магазин WiLi OS",
            Some(WindowKind::Terminal) => "Терминал",
            Some(WindowKind::TaskManager) => "Монитор системы",
            Some(WindowKind::RunDialog) => "Выполнить",
            Some(WindowKind::Settings) => "Настройки",
        }
    }

    fn persist_settings(&mut self) {
        self.sys_settings.dark_mode = self.dark_mode;
        self.sys_settings.accent = self.accent;
        self.sys_settings.user_name = self.user_name.clone();
        let _ = self.sys_settings.save(self.sysroot.root_dir());
        let _ = sync_missioncenter_theme(self.sysroot.root_dir(), self.dark_mode, self.accent);
    }

    /// `C:\\Users\\<имя>\\<sub>`
    fn user_dir(&self, sub: &str) -> String {
        format!(r"C:\Users\{}\{}", self.user_name, sub)
    }

    fn active_tab(&self) -> &ExplorerTab {
        &self.explorer_tabs[self.active_explorer_tab.min(self.explorer_tabs.len() - 1)]
    }

    fn active_tab_mut(&mut self) -> &mut ExplorerTab {
        let idx = self.active_explorer_tab.min(self.explorer_tabs.len() - 1);
        &mut self.explorer_tabs[idx]
    }

    fn is_window_open_here(&self, kind: WindowKind) -> bool {
        self.windows
            .iter()
            .any(|w| w.kind == kind && w.workspace == self.current_workspace)
    }

    fn is_window_focused(&self, kind: WindowKind) -> bool {
        self.focused_window_kind() == Some(kind)
    }

    fn bring_to_front(&mut self, kind: WindowKind) {
        if let Some(pos) = self.windows.iter().position(|w| w.kind == kind) {
            let mut inst = self.windows.remove(pos);
            inst.minimized = false;
            inst.workspace = self.current_workspace;
            self.windows.push(inst);
        } else {
            let ws_count = self
                .windows
                .iter()
                .filter(|w| w.workspace == self.current_workspace)
                .count();
            let offset = (ws_count as f32) * 34.0;
            let (w, h) = match kind {
                WindowKind::Explorer => (1080.0, 610.0),
                WindowKind::Store => (1140.0, 640.0),
                WindowKind::Terminal => (960.0, 580.0),
                WindowKind::TaskManager => (980.0, 600.0),
                WindowKind::RunDialog => (560.0, 265.0),
                WindowKind::Settings => (1080.0, 650.0),
            };
            self.windows.push(WindowInstance {
                kind,
                workspace: self.current_workspace,
                x: (110.0 + offset).min(360.0),
                y: (36.0 + offset * 0.7).min(150.0),
                width: w,
                height: h,
                snap: SnapMode::Floating,
                minimized: false,
            });
        }
    }

    fn handle_keyboard(&mut self, key: Key, modifiers: keyboard::Modifiers) -> Task<Message> {
        if self.locked {
            if !self.sys_settings.has_password()
                && matches!(key, Key::Named(Named::Enter) | Key::Named(Named::Space))
            {
                let use_shader_burst =
                    self.sys_settings.live_wallpaper || !self.gpu_accel.shell_software_renderer;
                self.locked = false;
                self.lock_error = None;
                self.unlock_pulse = if use_shader_burst { 0.01 } else { 0.0 };
                self.ovi_burst = if use_shader_burst { 0.01 } else { 0.0 };
                self.last_frame = None;
            }
            return Task::none();
        }

        // Global shortcuts are intercepted by the compositor (see shortcuts.conf); the shell only
        // keeps its own fallbacks when running without it (host preview).
        let standalone_keys = !dwm_ipc::available();

        // Ctrl+Shift+Esc -> Launch Mission Center (Windows Task Manager shortcut!)
        if standalone_keys && key == Key::Named(Named::Escape) && modifiers.control() && modifiers.shift() {
            return self.update(Message::OpenOrFocusWindow(WindowKind::TaskManager));
        }

        // Ctrl+Alt+T -> Launch WezTerm + Fish Terminal
        if standalone_keys && modifiers.control() && modifiers.alt() {
            if let Key::Character(ref ch) = key {
                if ch.eq_ignore_ascii_case("t") {
                    return self.update(Message::OpenOrFocusWindow(WindowKind::Terminal));
                }
            }
        }

        // Escape dismisses overlays, menus, or inline rename
        if key == Key::Named(Named::Escape) {
            if self.overview_open {
                self.overview_open = false;
                self.last_frame = None;
                return Task::none();
            }
            self.launcher_open = false;
            self.control_center_open = false;
            self.calendar_open = false;
            self.context_menu = None;
            self.renaming_index = None;
            self.editing_address = false;
            return Task::none();
        }

        // Alt+Space -> Spotlight Launcher
        if standalone_keys && modifiers.alt() && key == Key::Named(Named::Space) {
            return self.update(Message::ToggleLauncher);
        }

        // Alt+Tab -> Cycle open windows on current workspace
        if standalone_keys && modifiers.alt() && key == Key::Named(Named::Tab) {
            let ws_kinds: Vec<WindowKind> = self
                .windows
                .iter()
                .filter(|w| w.workspace == self.current_workspace)
                .map(|w| w.kind)
                .collect();
            if let Some(&first) = ws_kinds.first() {
                self.bring_to_front(first);
            }
            return Task::none();
        }

        // Alt+1 / Alt+2 / Alt+3 -> Switch Virtual Workspaces
        if standalone_keys && modifiers.alt() {
            if let Key::Character(ref ch) = key {
                match ch.as_str() {
                    "1" => return self.update(Message::SwitchWorkspace(0)),
                    "2" => return self.update(Message::SwitchWorkspace(1)),
                    "3" => return self.update(Message::SwitchWorkspace(2)),
                    _ => {}
                }
            }
            // Alt+Left / Alt+Right / Alt+Up -> Windows Snap!
            if let Some(focused) = self.focused_window_kind() {
                match key {
                    Key::Named(Named::ArrowLeft) => {
                        return self.update(Message::SetWindowSnap(focused, SnapMode::LeftHalf));
                    }
                    Key::Named(Named::ArrowRight) => {
                        return self.update(Message::SetWindowSnap(focused, SnapMode::RightHalf));
                    }
                    Key::Named(Named::ArrowUp) => {
                        return self.update(Message::SetWindowSnap(focused, SnapMode::Maximized));
                    }
                    Key::Named(Named::ArrowDown) => {
                        return self.update(Message::SetWindowSnap(focused, SnapMode::Floating));
                    }
                    _ => {}
                }
            }
        }

        // Ctrl+T / Ctrl+W -> Explorer Tabs; Ctrl+L -> Lock Screen
        if modifiers.control() {
            if let Key::Character(ref ch) = key {
                match ch.to_ascii_lowercase().as_str() {
                    "t" if self.is_window_focused(WindowKind::Explorer) => {
                        return self.update(Message::NewExplorerTab(ExplorerLocation::ThisPc));
                    }
                    "w" if self.is_window_focused(WindowKind::Explorer) => {
                        return self.update(Message::CloseExplorerTab(self.active_explorer_tab));
                    }
                    "l" if standalone_keys => return self.update(Message::LockScreen),
                    _ => {}
                }
            }
        }

        // Explorer file shortcuts: F2 -> Rename, Delete -> Recycle Bin
        if self.is_window_focused(WindowKind::Explorer)
            && !self.editing_address
            && self.renaming_index.is_none()
        {
            if let Some(sel) = self.active_tab().selected_index {
                if key == Key::Named(Named::F2) {
                    return self.update(Message::StartRenameItem(sel));
                }
                if key == Key::Named(Named::Delete) {
                    return self.update(Message::DeleteItemToTrash(sel));
                }
            }
        }

        Task::none()
    }

    fn update(&mut self, message: Message) -> Task<Message> {
        // The global event filter drops most pointer moves; keep the position current anyway.
        self.cursor_pos = last_cursor_pos();
        let t0 = Instant::now();
        let task = self.update_inner(message);
        self.sync_published_wallpaper();
        prof::note("update", t0);
        self.sync_cursor_busy_state();
        self.sync_event_filter();
        task
    }

    fn sync_event_filter(&self) {
        SHELL_EVENT_FILTER.dragging_or_resizing.store(
            self.dragging_window.is_some() || self.resizing_window.is_some(),
            Ordering::Relaxed,
        );
        SHELL_EVENT_FILTER
            .dock_mag_enabled
            .store(self.sys_settings.dock_magnification, Ordering::Relaxed);
        SHELL_EVENT_FILTER.dock_auto_hide.store(
            self.sys_settings.dock_hide_mode != DockHideMode::AlwaysVisible,
            Ordering::Relaxed,
        );
        SHELL_EVENT_FILTER.topbar_auto_hide.store(
            self.sys_settings.topbar_mode == TopbarMode::AutoHide,
            Ordering::Relaxed,
        );
        let pos_code = match self.sys_settings.dock_position {
            DockPosition::Bottom => 0,
            DockPosition::Left => 1,
            DockPosition::Right => 2,
        };
        SHELL_EVENT_FILTER
            .dock_pos
            .store(pos_code, Ordering::Relaxed);
        SHELL_EVENT_FILTER
            .locked
            .store(self.locked, Ordering::Relaxed);
        SHELL_EVENT_FILTER
            .viewport_w
            .store(self.viewport.0.max(320.0) as u32, Ordering::Relaxed);
        SHELL_EVENT_FILTER
            .viewport_h
            .store(self.viewport.1.max(240.0) as u32, Ordering::Relaxed);
    }

    /// Synchronizes `$XDG_RUNTIME_DIR/winos-busy.d/shell-task` with active background
    /// shell tasks (App Store install/search, Wi-Fi/BT scan, Terminal execution) so
    /// `winos-dwm` smoothly animates the liquid waiting droplet beside the cursor.
    fn sync_cursor_busy_state(&mut self) {
        let busy = self.store_busy_id.is_some()
            || self.store_searching
            || self.wireless_busy
            || self.term_running
            || self.update_busy;
        if busy {
            let needs_refresh = !self.cursor_task_token_active
                || self
                    .last_cursor_task_keepalive
                    .map_or(true, |t| t.elapsed() >= Duration::from_secs(2));
            if needs_refresh {
                write_cursor_busy_token("shell-task", 5_000);
                self.cursor_task_token_active = true;
                self.last_cursor_task_keepalive = Some(Instant::now());
            }
        } else if self.cursor_task_token_active {
            clear_cursor_busy_token("shell-task");
            self.cursor_task_token_active = false;
            self.last_cursor_task_keepalive = None;
        }
    }

    fn update_inner(&mut self, message: Message) -> Task<Message> {
        match message {
            Message::Tick => {
                if self.toast_at.map_or(false, |t| t.elapsed() >= Duration::from_secs(4)) {
                    self.toast = None;
                    self.toast_at = None;
                }
                if self.capture_out.is_some() {
                    if !self.capture_requested {
                        self.capture_requested = true;
                        return window::oldest().then(|opt| match opt {
                            Some(id) => window::screenshot(id).map(Message::ScreenshotCaptured),
                            None => Task::none(),
                        });
                    }
                    return Task::none();
                }
                self.refresh_clock_labels();
                self.hw.battery = hardware::read_battery();
                if self.display_pending.as_ref().is_some_and(|(_, t)| Instant::now() >= *t) {
                    return self.update(Message::DisplayRevert);
                }

                if self.is_window_open_here(WindowKind::TaskManager) {
                    self.snapshot = collect_system_snapshot();
                    self.caps = KernelCapabilities::detect();
                    let cpu_pct = ((self.snapshot.load_avg_1m / self.snapshot.cpu_count as f32)
                        * 100.0)
                        .clamp(4.0, 100.0);
                    let ram_pct = if self.snapshot.memory.total_mb == 0 {
                        0.0
                    } else {
                        (self.snapshot.memory.used_mb as f32 / self.snapshot.memory.total_mb as f32)
                            * 100.0
                    };
                    push_sample(&mut self.cpu_history, cpu_pct);
                    push_sample(&mut self.ram_history, ram_pct);
                }
            }
            Message::AnimFrame(now) => {
                let dt = self
                    .last_frame
                    .map(|prev| now.duration_since(prev).as_secs_f32().clamp(0.004, 0.10))
                    .unwrap_or(0.016);
                self.last_frame = Some(now);

                // Overview open/close animation (~260 ms).
                let ov_target = if self.overview_open { 1.0 } else { 0.0 };
                if self.overview_t < ov_target {
                    self.overview_t = (self.overview_t + dt / 0.26).min(1.0);
                } else if self.overview_t > ov_target {
                    self.overview_t = (self.overview_t - dt / 0.22).max(0.0);
                }

                // Debug aid: WILI_FAKE_DRAG=1 swings the top window around like a mouse drag.
                if std::env::var_os("WILI_FAKE_DRAG").is_some() {
                    self.wallpaper_time += dt;
                    let t = self.wallpaper_time;
                    if let Some(w) = self.windows.last_mut() {
                        w.snap = SnapMode::Floating;
                        w.x = 300.0 + 250.0 * t.sin();
                        w.y = 120.0 + 80.0 * (t * 0.7).cos();
                    }
                }

                // Advance live wallpaper clock when visible (auto-pauses when covered by a window)
                let wp_visible = !self.is_wallpaper_occluded();
                let preview_visible = self.is_appearance_preview_visible();
                let mut ovi_dirty = false;
                if self.sys_settings.live_wallpaper
                    && !self.freeze_morph_preview
                    && ((wp_visible && self.custom_wallpaper_handle.is_none()) || preview_visible)
                {
                    self.wallpaper_time = (self.wallpaper_time + dt) % 3600.0;
                    ovi_dirty = true;
                }

                // Smooth Lock <-> Desktop morph progression (crisp on CPU tiny-skia, cinematic on GPU)
                if !self.freeze_morph_preview {
                    let prev_lp = self.lock_progress;
                    let (lock_dur, unlock_dur) = if self.gpu_accel.shell_software_renderer {
                        (0.30_f32, 0.32_f32)
                    } else {
                        (0.62_f32, 0.68_f32)
                    };
                    if self.locked {
                        self.lock_progress = (self.lock_progress + dt / lock_dur).min(1.0);
                    } else {
                        self.lock_progress = (self.lock_progress - dt / unlock_dur).max(0.0);
                    }
                    if (self.lock_progress - prev_lp).abs() > 0.0001 {
                        // Only re-evaluate full pixel shader during lock/unlock when live wallpaper
                        // is enabled or GPU-accelerated (keeps CPU unlock instant & silky-smooth!)
                        if self.sys_settings.live_wallpaper || !self.gpu_accel.shell_software_renderer
                        {
                            self.wallpaper_phase += dt * 1.15;
                            ovi_dirty = true;
                        } else if self.lock_progress <= 0.001 || self.lock_progress >= 0.999 {
                            // Snap final crisp static frame once transition settles
                            ovi_dirty = true;
                        }
                    }
                    if self.unlock_pulse > 0.0 {
                        let pulse_dur = if self.gpu_accel.shell_software_renderer {
                            0.36_f32
                        } else {
                            0.78_f32
                        };
                        self.unlock_pulse += dt / pulse_dur;
                        if self.unlock_pulse >= 1.0 {
                            self.unlock_pulse = 0.0;
                        }
                    }
                    if self.ovi_burst > 0.0 {
                        let burst_dur = if self.gpu_accel.shell_software_renderer {
                            0.42_f32
                        } else {
                            0.85_f32
                        };
                        self.ovi_burst += dt / burst_dur;
                        self.wallpaper_phase += dt * 0.75;
                        ovi_dirty = true;
                        if self.ovi_burst >= 1.0 {
                            self.ovi_burst = 0.0;
                        }
                    }
                    if self.lock_shake > 0.0 {
                        self.lock_shake = (self.lock_shake - dt / 0.45).max(0.0);
                    }
                }

                if ovi_dirty {
                    if self.custom_wallpaper_handle.is_none() && wp_visible
                    {
                        self.refresh_ovi_frame();
                    }
                    if preview_visible {
                        self.refresh_ovi_preview();
                    }
                }

                // Smooth Dock & Topbar AutoHide / IntelliHide reveal interpolation
                let reveal_smooth = 1.0 - (-18.0 * dt).exp();
                let dock_target = self.dock_target_reveal();
                self.dock_reveal += (dock_target - self.dock_reveal) * reveal_smooth;
                if (self.dock_reveal - dock_target).abs() < 0.008 {
                    self.dock_reveal = dock_target;
                }
                if self.dock_reveal > 0.1 {
                    self.dock_edge_hover_since = None;
                }

                let topbar_target = self.topbar_target_reveal();
                self.topbar_reveal += (topbar_target - self.topbar_reveal) * reveal_smooth;
                if (self.topbar_reveal - topbar_target).abs() < 0.008 {
                    self.topbar_reveal = topbar_target;
                }

                let smooth = 1.0 - (-16.0 * dt).exp();
                let target_ov =
                    if self.launcher_open || self.control_center_open || self.calendar_open {
                        1.0
                    } else {
                        0.0
                    };
                self.overlay_anim += (target_ov - self.overlay_anim) * smooth;
                if (self.overlay_anim - target_ov).abs() < 0.008 {
                    self.overlay_anim = target_ov;
                }
                let dock_smooth = 1.0 - (-20.0 * dt).exp();
                let targets: [f32; 9] =
                    std::array::from_fn(|i| self.dock_target_for_slot(i));
                for (cur, target) in self.dock_scales.iter_mut().zip(targets.iter().copied()) {
                    *cur += (target - *cur) * dock_smooth;
                    if (*cur - target).abs() < 0.06 {
                        *cur = target;
                    }
                }
            }
            Message::GlobalEvent(ev) => match ev {
                Event::Window(window::Event::Resized(size)) => {
                    if size.width > 100.0 && size.height > 100.0 {
                        let changed = (self.viewport.0 - size.width).abs() > 1.0
                            || (self.viewport.1 - size.height).abs() > 1.0;
                        self.viewport = (size.width, size.height);
                        if changed
                            && self.gpu_accel.shell_software_renderer
                            && self.custom_wallpaper_handle.is_none()
                        {
                            self.refresh_ovi_frame();
                        }
                    }
                }
                Event::Mouse(mouse::Event::CursorLeft) => {
                    self.cursor_in_window = false;
                    self.dock_edge_hover_since = None;
                    self.last_frame = None;
                }
                Event::Mouse(mouse::Event::CursorMoved { position }) => {
                    self.cursor_pos = position;
                    self.cursor_in_window = true;
                    if self.sys_settings.dock_hide_mode != DockHideMode::AlwaysVisible {
                        let near = is_cursor_near_dock_edge(
                            self.sys_settings.dock_position,
                            position,
                            self.viewport,
                            self.dock_reveal > 0.25,
                            self.sys_settings.dock_icon_size,
                        );
                        if near {
                            if self.dock_reveal < 0.05 && self.dock_edge_hover_since.is_none() {
                                self.dock_edge_hover_since = Some(Instant::now());
                            }
                        } else {
                            self.dock_edge_hover_since = None;
                        }
                    }
                    if let Some((kind, grab_offset)) = self.dragging_window {
                        let max_x = (self.viewport.0 - 240.0).max(320.0);
                        let max_y = (self.viewport.1 - 180.0).max(240.0);
                        if let Some(win) = self.windows.iter_mut().find(|w| w.kind == kind) {
                            win.snap = SnapMode::Floating;
                            win.x = (position.x - grab_offset.x).clamp(6.0, max_x);
                            win.y = (position.y - grab_offset.y).clamp(4.0, max_y);
                        }
                    } else if let Some((kind, start_pt, (orig_w, orig_h))) = self.resizing_window {
                        let max_w = (self.viewport.0 - 24.0).max(640.0);
                        let max_h = (self.viewport.1 - 110.0).max(400.0);
                        if let Some(win) = self.windows.iter_mut().find(|w| w.kind == kind) {
                            win.snap = SnapMode::Floating;
                            let dx = position.x - start_pt.x;
                            let dy = position.y - start_pt.y;
                            win.width = (orig_w + dx).clamp(520.0, max_w);
                            win.height = (orig_h + dy).clamp(320.0, max_h);
                        }
                    }
                }
                Event::Mouse(mouse::Event::ButtonReleased(mouse::Button::Left)) => {
                    self.dragging_window = None;
                    self.resizing_window = None;
                }
                Event::Keyboard(keyboard::Event::KeyPressed {
                    physical_key,
                    modifiers,
                    ..
                }) if self.shortcut_capture.is_some() => {
                    return self.capture_shortcut_key(physical_key, modifiers);
                }
                Event::Keyboard(keyboard::Event::KeyPressed { key, modifiers, .. }) => {
                    return self.handle_keyboard(key, modifiers);
                }
                _ => {}
            },
            Message::SwitchWorkspace(ws) => {
                self.current_workspace = ws.min(WORKSPACES - 1);
                self.context_menu = None;
                dwm_ipc::send(&format!("workspace {}", self.current_workspace));
            }
            Message::LockScreen => {
                let use_shader_burst =
                    self.sys_settings.live_wallpaper || !self.gpu_accel.shell_software_renderer;
                self.locked = true;
                self.unlock_pulse = 0.0;
                self.ovi_burst = if use_shader_burst { 0.01 } else { 0.0 };
                self.lock_shake = 0.0;
                self.last_frame = None;
                self.lock_password_input.clear();
                self.lock_error = None;
                self.launcher_open = false;
                self.control_center_open = false;
                self.calendar_open = false;
                self.context_menu = None;
            }
            Message::LockPasswordChanged(val) => {
                self.lock_password_input = val;
                self.lock_error = None;
            }
            Message::UnlockScreen => {
                let use_shader_burst =
                    self.sys_settings.live_wallpaper || !self.gpu_accel.shell_software_renderer;
                if self.sys_settings.has_password() {
                    if verify_password(&self.lock_password_input, &self.sys_settings.password_hash) {
                        self.locked = false;
                        self.unlock_pulse = if use_shader_burst { 0.01 } else { 0.0 };
                        self.ovi_burst = if use_shader_burst { 0.01 } else { 0.0 };
                        self.lock_shake = 0.0;
                        self.last_frame = None;
                        self.lock_password_input.clear();
                        self.lock_error = None;
                    } else {
                        self.lock_error = Some("Неверный пароль. Попробуйте снова.".to_string());
                        self.lock_password_input.clear();
                        self.lock_shake = 1.0;
                        self.last_frame = None;
                    }
                } else {
                    self.locked = false;
                    self.unlock_pulse = if use_shader_burst { 0.01 } else { 0.0 };
                    self.ovi_burst = if use_shader_burst { 0.01 } else { 0.0 };
                    self.lock_shake = 0.0;
                    self.last_frame = None;
                    self.lock_error = None;
                }
            }
            Message::ToggleLauncher => {
                self.launcher_open = !self.launcher_open;
                self.control_center_open = false;
                self.calendar_open = false;
                self.context_menu = None;
                self.overlay_anim = 0.0;
                self.last_frame = None;
            }
            Message::ToggleControlCenter => {
                self.control_center_open = !self.control_center_open;
                self.power_menu_open = false;
                self.launcher_open = false;
                self.calendar_open = false;
                self.context_menu = None;
                self.overlay_anim = 0.0;
                self.last_frame = None;
                if self.control_center_open {
                    self.caps = KernelCapabilities::detect();
                    self.hw = HardwareSnapshot::probe();
                }
            }
            Message::ToggleCalendar => {
                self.calendar_open = !self.calendar_open;
                self.launcher_open = false;
                self.control_center_open = false;
                self.context_menu = None;
                self.overlay_anim = 0.0;
                self.last_frame = None;
            }
            Message::CloseOverlays => {
                self.launcher_open = false;
                self.control_center_open = false;
                self.calendar_open = false;
                self.context_menu = None;
            }
            Message::LauncherSearchChanged(v) => self.launcher_search = v,
            Message::CalendarPrevMonth => {
                let (y, m) = prev_month(self.cal_year, self.cal_month);
                self.cal_year = y;
                self.cal_month = m;
            }
            Message::CalendarNextMonth => {
                let (y, m) = next_month(self.cal_year, self.cal_month);
                self.cal_year = y;
                self.cal_month = m;
            }
            Message::CalendarToday => {
                let today = Local::now().date_naive();
                self.cal_year = today.year();
                self.cal_month = today.month();
            }
            Message::ClearNotifications => self.notifications.clear(),
            Message::ToggleTheme => {
                self.dark_mode = !self.dark_mode;
                self.refresh_ovi_frame();
                self.refresh_ovi_preview();
                self.persist_settings();
            }
            Message::SetAccent(preset) => {
                self.accent = preset;
                self.persist_settings();
            }
            Message::ToggleLayout => {
                if dwm_ipc::available() {
                    dwm_ipc::send("layout_next");
                } else {
                    self.layout_ru = !self.layout_ru;
                }
            }
            Message::DwmCommand(cmd) => return self.handle_dwm_command(&cmd),
            Message::ToggleOverview => {
                if self.locked {
                    return Task::none();
                }
                self.overview_open = !self.overview_open;
                self.overview_hover = None;
                self.launcher_open = false;
                self.control_center_open = false;
                self.calendar_open = false;
                self.context_menu = None;
                self.last_frame = None;
            }
            Message::OverviewPick(kind) => {
                self.overview_open = false;
                self.overview_hover = None;
                self.last_frame = None;
                self.bring_to_front(kind);
            }
            Message::OverviewHover(kind) => self.overview_hover = kind,
            Message::KbAddLayout(code) => {
                if !self.input_cfg.layouts.contains(&code) && self.input_cfg.layouts.len() < 4 {
                    self.input_cfg.layouts.push(code);
                    self.input_cfg.variants.push(String::new());
                    self.save_input_cfg();
                }
            }
            Message::KbRemoveLayout(i) => {
                if self.input_cfg.layouts.len() > 1 && i < self.input_cfg.layouts.len() {
                    self.input_cfg.layouts.remove(i);
                    if i < self.input_cfg.variants.len() {
                        self.input_cfg.variants.remove(i);
                    }
                    self.save_input_cfg();
                }
            }
            Message::KbMoveLayout(i, up) => {
                let j = if up { i.checked_sub(1) } else { Some(i + 1) };
                if let Some(j) = j.filter(|&j| j < self.input_cfg.layouts.len()) {
                    self.input_cfg.layouts.swap(i, j);
                    self.input_cfg.variants.resize(self.input_cfg.layouts.len(), String::new());
                    self.input_cfg.variants.swap(i, j);
                    self.save_input_cfg();
                }
            }
            Message::KbSetSwitch(v) => {
                self.input_cfg.switch = v.to_string();
                self.save_input_cfg();
            }
            Message::KbSetCaps(v) => {
                self.input_cfg.caps = v.to_string();
                self.save_input_cfg();
            }
            Message::ShortcutCapture(action) => {
                self.shortcut_capture = Some(action);
                dwm_ipc::send("capture on");
            }
            Message::ShortcutCancelCapture => {
                self.shortcut_capture = None;
                dwm_ipc::send("capture off");
            }
            Message::ShortcutClear(action) => {
                self.shortcuts.set(action, None);
                self.save_shortcuts();
            }
            Message::DisplayPickRes(w, h) => self.display_sel_res = Some((w, h)),
            Message::DisplayPickMode(w, h, hz) => {
                let path = shell_winos_root().join("system").join("display.conf");
                let prev = std::fs::read_to_string(&path).unwrap_or_default();
                if let Some(dir) = path.parent() {
                    let _ = std::fs::create_dir_all(dir);
                }
                let _ = std::fs::write(&path, format!("mode = {w}x{h}@{hz}\n"));
                if self.display_pending.is_none() {
                    self.display_pending = Some((prev, Instant::now() + Duration::from_secs(15)));
                }
                self.display_sel_res = Some((w, h));
                // The compositor re-publishes the mode list after switching.
                return Task::perform(
                    async { std::thread::sleep(Duration::from_millis(900)) },
                    |_| Message::SetSettingsTab(SettingsTab::Display),
                );
            }
            Message::DisplayKeep => self.display_pending = None,
            Message::DisplayRevert => {
                if let Some((prev, _)) = self.display_pending.take() {
                    let path = shell_winos_root().join("system").join("display.conf");
                    if prev.trim().is_empty() {
                        let _ = std::fs::write(&path, "# monitor default\n");
                    } else {
                        let _ = std::fs::write(&path, prev);
                    }
                    self.display_sel_res = None;
                    return Task::perform(
                        async { std::thread::sleep(Duration::from_millis(900)) },
                        |_| Message::SetSettingsTab(SettingsTab::Display),
                    );
                }
            }
            Message::ShortcutsReset => {
                self.shortcuts = winos_dwm::shortcuts::Shortcuts::default();
                self.save_shortcuts();
            }
            Message::ScreenshotDone(res) => match res {
                Ok(name) => self.push_notification(
                    "Снимок экрана сохранён".to_string(),
                    format!("Изображения \\ {name}"),
                ),
                Err(e) => self.push_notification("Не удалось сохранить снимок".to_string(), e),
            },
            Message::VolumeChanged(v) => {
                self.hw.volume_pct = v;
                self.hw.muted = false;
                set_pipewire_volume(v);
            }
            Message::ToggleMute => {
                self.hw.muted = !self.hw.muted;
                toggle_pipewire_mute();
            }
            Message::BrightnessChanged(v) => {
                self.hw.brightness_pct = v;
                let _ = write_backlight(self.hw.backlight_path.as_deref(), v);
            }

            Message::OpenOrFocusWindow(kind) => {
                self.launcher_open = false;
                self.control_center_open = false;
                self.calendar_open = false;
                self.context_menu = None;
                if kind == WindowKind::Terminal {
                    match launch_wezterm(None, Some(&self.term_cwd)) {
                        Ok(msg) => {
                            self.push_notification("WezTerm • Fish".to_string(), msg);
                            return Task::none();
                        }
                        Err(_) => {
                            // Graceful fallback to built-in terminal when wezterm-gui is absent
                        }
                    }
                }
                if kind == WindowKind::TaskManager {
                    match launch_mission_center(
                        self.sysroot.root_dir(),
                        self.dark_mode,
                        self.accent,
                    ) {
                        Ok(msg) => {
                            self.push_notification("Mission Center".to_string(), msg);
                            return Task::none();
                        }
                        Err(_) => {
                            // Graceful fallback to built-in task manager when Mission Center is absent
                        }
                    }
                }
                if self.is_window_focused(kind) {
                    if let Some(w) = self.windows.iter_mut().find(|w| w.kind == kind) {
                        w.minimized = true;
                    }
                } else {
                    self.bring_to_front(kind);
                    if kind == WindowKind::TaskManager {
                        self.snapshot = collect_system_snapshot();
                        self.caps = KernelCapabilities::detect();
                    } else if kind == WindowKind::Explorer {
                        self.refresh_active_tab();
                    }
                }
            }
            Message::FocusWindow(kind) => {
                self.context_menu = None;
                self.bring_to_front(kind);
            }
            Message::CloseWindow(kind) => {
                self.windows.retain(|w| w.kind != kind);
                if kind == WindowKind::Explorer {
                    self.context_menu = None;
                }
            }
            Message::MinimizeWindow(kind) => {
                if let Some(w) = self.windows.iter_mut().find(|w| w.kind == kind) {
                    w.minimized = true;
                }
            }
            Message::SetWindowSnap(kind, snap) => {
                self.bring_to_front(kind);
                if let Some(w) = self.windows.iter_mut().find(|w| w.kind == kind) {
                    w.snap = if w.snap == snap {
                        SnapMode::Floating
                    } else {
                        snap
                    };
                }
            }
            Message::StartWindowDrag(kind) => {
                self.bring_to_front(kind);
                self.context_menu = None;
                self.cursor_pos = last_cursor_pos();
                if let Some(w) = self.windows.iter().find(|w| w.kind == kind) {
                    if w.snap == SnapMode::Floating {
                        let offset = Point::new(self.cursor_pos.x - w.x, self.cursor_pos.y - w.y);
                        self.dragging_window = Some((kind, offset));
                    }
                }
            }
            Message::StartWindowResize(kind) => {
                self.bring_to_front(kind);
                self.cursor_pos = last_cursor_pos();
                if let Some(w) = self.windows.iter().find(|w| w.kind == kind) {
                    self.resizing_window = Some((kind, self.cursor_pos, (w.width, w.height)));
                }
            }

            // Explorer tabs, real file ops, Recycle Bin
            Message::SelectExplorerTab(idx) => {
                if idx < self.explorer_tabs.len() {
                    self.active_explorer_tab = idx;
                    self.editing_address = false;
                    self.renaming_index = None;
                    self.context_menu = None;
                    self.address_input = self.active_tab().location.display_address();
                    self.refresh_active_tab();
                }
            }
            Message::NewExplorerTab(loc) => {
                let title = location_tab_title(&loc);
                let mut items = match &loc {
                    ExplorerLocation::ThisPc | ExplorerLocation::RecycleBin => Vec::new(),
                    ExplorerLocation::Directory { linux_path, .. } => {
                        list_directory(linux_path, &self.sysroot, &self.compat_db)
                    }
                };
                sort_items(&mut items, self.sort_field, self.sort_desc);
                self.explorer_tabs.push(ExplorerTab {
                    title,
                    location: loc,
                    history: Vec::new(),
                    items,
                    selected_index: None,
                });
                self.active_explorer_tab = self.explorer_tabs.len() - 1;
                self.editing_address = false;
                self.context_menu = None;
                self.address_input = self.active_tab().location.display_address();
            }
            Message::CloseExplorerTab(idx) => {
                if self.explorer_tabs.len() > 1 && idx < self.explorer_tabs.len() {
                    self.explorer_tabs.remove(idx);
                    if self.active_explorer_tab >= self.explorer_tabs.len() {
                        self.active_explorer_tab = self.explorer_tabs.len() - 1;
                    }
                    self.address_input = self.active_tab().location.display_address();
                    self.context_menu = None;
                }
            }
            Message::SetExplorerView(mode) => self.explorer_view = mode,
            Message::SetSortField(field) => {
                if self.sort_field == field {
                    self.sort_desc = !self.sort_desc;
                } else {
                    self.sort_field = field;
                    self.sort_desc = false;
                }
                let desc = self.sort_desc;
                let tab = self.active_tab_mut();
                tab.selected_index = None;
                sort_items(&mut tab.items, field, desc);
            }
            Message::ToggleDetailsPane => self.show_details_pane = !self.show_details_pane,
            Message::ClearSelection => {
                self.context_menu = None;
                self.active_tab_mut().selected_index = None;
            }
            Message::HoverItem(idx) => self.hovered_item = idx,
            Message::FolderFilterChanged(q) => self.folder_filter = q,
            Message::ToggleAddressEdit => {
                self.editing_address = !self.editing_address;
                self.address_input = self.active_tab().location.display_address();
            }
            Message::AddressInputChanged(val) => self.address_input = val,
            Message::AddressSubmit => {
                let target = self.address_input.clone();
                self.editing_address = false;
                self.navigate_by_windows_string(&target);
            }
            Message::NavigateThisPc => {
                self.push_tab_location(ExplorerLocation::ThisPc);
                self.bring_to_front(WindowKind::Explorer);
                self.context_menu = None;
            }
            Message::NavigateRecycleBin => {
                self.recycle_entries = list_recycle_bin(&self.sysroot);
                self.push_tab_location(ExplorerLocation::RecycleBin);
                self.bring_to_front(WindowKind::Explorer);
                self.context_menu = None;
            }
            Message::NavigateLinuxDir(path) => {
                let win_path = self
                    .sysroot
                    .linux_to_win(&path)
                    .unwrap_or_else(|| path.to_string_lossy().into_owned());
                self.push_tab_location(ExplorerLocation::Directory {
                    linux_path: path,
                    win_path,
                });
                self.bring_to_front(WindowKind::Explorer);
                self.context_menu = None;
            }
            Message::NavigateWindowsPath(win_path) => {
                self.navigate_by_windows_string(&win_path);
                self.bring_to_front(WindowKind::Explorer);
                self.context_menu = None;
            }
            Message::NavigateUp => {
                let current = self.active_tab().location.clone();
                match current {
                    ExplorerLocation::RecycleBin => {
                        self.push_tab_location(ExplorerLocation::ThisPc);
                    }
                    ExplorerLocation::Directory { linux_path, .. } => {
                        if linux_path == self.sysroot.drive_c() {
                            self.push_tab_location(ExplorerLocation::ThisPc);
                        } else if let Some(parent) = linux_path.parent() {
                            if let Some(win_path) = self.sysroot.linux_to_win(parent) {
                                self.push_tab_location(ExplorerLocation::Directory {
                                    linux_path: parent.to_path_buf(),
                                    win_path,
                                });
                            } else {
                                self.push_tab_location(ExplorerLocation::ThisPc);
                            }
                        }
                    }
                    ExplorerLocation::ThisPc => {}
                }
            }
            Message::NavigateBack => {
                if let Some(prev) = self.active_tab_mut().history.pop() {
                    self.set_tab_location_no_history(prev);
                }
            }
            Message::RefreshExplorer => {
                self.drives = discover_drives(&self.sysroot).unwrap_or_default();
                self.recycle_entries = list_recycle_bin(&self.sysroot);
                self.refresh_active_tab();
            }
            Message::SelectItem(idx) => {
                self.context_menu = None;
                self.renaming_index = None;
                self.active_tab_mut().selected_index = Some(idx);
            }
            Message::ActivateItem(idx) => {
                self.context_menu = None;
                self.activate_explorer_item(idx);
            }
            Message::OpenContextMenu(idx) => {
                self.active_tab_mut().selected_index = Some(idx);
                self.context_menu = Some(ContextMenuState {
                    item_index: idx,
                    x: self.cursor_pos.x.clamp(80.0, 1080.0),
                    y: self.cursor_pos.y.clamp(60.0, 520.0),
                });
            }
            Message::CloseContextMenu => self.context_menu = None,
            Message::CreateNewFolder => {
                if let ExplorerLocation::Directory { ref linux_path, .. } =
                    self.active_tab().location.clone()
                {
                    match create_new_folder(linux_path, "Новая папка") {
                        Ok(created) => {
                            self.refresh_active_tab();
                            let name = created
                                .file_name()
                                .and_then(|s| s.to_str())
                                .unwrap_or("Новая папка")
                                .to_string();
                            self.push_notification("Папка создана".into(), name);
                        }
                        Err(e) => self.push_notification("Ошибка создания".into(), format!("{e}")),
                    }
                }
            }
            Message::StartRenameItem(idx) => {
                self.context_menu = None;
                if let Some(item) = self.active_tab().items.get(idx) {
                    self.rename_input = item.name.clone();
                    self.renaming_index = Some(idx);
                }
            }
            Message::RenameInputChanged(val) => self.rename_input = val,
            Message::CommitRename => {
                if let Some(idx) = self.renaming_index.take() {
                    if let Some(item) = self.active_tab().items.get(idx).cloned() {
                        match rename_entry(&item.linux_path, &self.rename_input) {
                            Ok(_) => {
                                self.refresh_active_tab();
                                self.push_notification(
                                    "Переименовано".into(),
                                    format!("{} → {}", item.name, self.rename_input),
                                );
                            }
                            Err(e) => {
                                self.push_notification("Ошибка переименования".into(), format!("{e}"));
                            }
                        }
                    }
                }
            }
            Message::CancelRename => self.renaming_index = None,
            Message::CopyItem(idx) => {
                self.context_menu = None;
                if let Some(item) = self.active_tab().items.get(idx).cloned() {
                    self.file_clipboard = Some(FileClipboard {
                        path: item.linux_path,
                        cut: false,
                    });
                    self.push_notification("Скопировано в буфер".into(), item.name);
                }
            }
            Message::CutItem(idx) => {
                self.context_menu = None;
                if let Some(item) = self.active_tab().items.get(idx).cloned() {
                    self.file_clipboard = Some(FileClipboard {
                        path: item.linux_path,
                        cut: true,
                    });
                    self.push_notification("Вырезано в буфер".into(), item.name);
                }
            }
            Message::PasteClipboard => {
                if let (
                    Some(cb),
                    ExplorerLocation::Directory {
                        ref linux_path, ..
                    },
                ) = (self.file_clipboard.clone(), self.active_tab().location.clone())
                {
                    match paste_entry(&cb.path, linux_path, cb.cut) {
                        Ok(dst) => {
                            if cb.cut {
                                self.file_clipboard = None;
                            }
                            self.refresh_active_tab();
                            let name = dst
                                .file_name()
                                .and_then(|s| s.to_str())
                                .unwrap_or("файл")
                                .to_string();
                            self.push_notification("Вставлено".into(), name);
                        }
                        Err(e) => self.push_notification("Ошибка вставки".into(), format!("{e}")),
                    }
                }
            }
            Message::DeleteItemToTrash(idx) => {
                self.context_menu = None;
                if let Some(item) = self.active_tab().items.get(idx).cloned() {
                    match move_to_recycle_bin(&self.sysroot, &item.linux_path) {
                        Ok(_) => {
                            self.recycle_entries = list_recycle_bin(&self.sysroot);
                            self.refresh_active_tab();
                            self.push_notification(
                                "Перемещено в Корзину".into(),
                                format!("{} (можно восстановить в C:\\$Recycle.Bin)", item.name),
                            );
                        }
                        Err(e) => self.push_notification("Ошибка удаления".into(), format!("{e}")),
                    }
                }
            }
            Message::RestoreTrashItem(idx) => {
                if let Some(entry) = self.recycle_entries.get(idx).cloned() {
                    match restore_from_recycle_bin(&entry) {
                        Ok(_) => {
                            self.recycle_entries = list_recycle_bin(&self.sysroot);
                            self.push_notification(
                                "Восстановлено из Корзины".into(),
                                entry.original_win_path,
                            );
                        }
                        Err(e) => self.push_notification("Ошибка восстановления".into(), format!("{e}")),
                    }
                }
            }
            Message::EmptyTrash => {
                if empty_recycle_bin(&self.sysroot).is_ok() {
                    self.recycle_entries.clear();
                    self.push_notification("Корзина очищена".into(), r"C:\$Recycle.Bin пуста.".into());
                }
            }
            Message::ContextOpenNewTab(idx) => {
                self.context_menu = None;
                if let Some(item) = self.active_tab().items.get(idx).cloned() {
                    if item.kind == ItemKind::Folder {
                        return self.update(Message::NewExplorerTab(ExplorerLocation::Directory {
                            linux_path: item.linux_path,
                            win_path: item.win_path,
                        }));
                    } else {
                        self.launch_target(&item.win_path);
                    }
                }
            }
            Message::ContextCopyPath(idx) => {
                self.context_menu = None;
                if let Some(item) = self.active_tab().items.get(idx).cloned() {
                    self.push_notification(
                        "Путь скопирован".to_string(),
                        item.win_path.clone(),
                    );
                    return clipboard::write(item.win_path);
                }
            }

            // Launch & Run
            Message::LaunchWindowsTarget(target) => {
                self.launcher_open = false;
                self.control_center_open = false;
                self.calendar_open = false;
                self.context_menu = None;
                self.launch_target(&target);
            }
            Message::RunInputChanged(val) => self.run_input = val,
            Message::RunSubmit => {
                let target = self.run_input.trim().to_string();
                if !target.is_empty() {
                    self.launch_target(&target);
                }
            }

            // System Monitor, Kill Process, NT Registry Editor
            Message::SetMonitorTab(tab) => {
                self.monitor_tab = tab;
                self.snapshot = collect_system_snapshot();
            }
            Message::KillProcess(pid) => match terminate_process(pid) {
                Ok(()) => {
                    self.snapshot = collect_system_snapshot();
                    self.push_notification(
                        "Процесс завершён".into(),
                        format!("Процесс {pid} завершается."),
                    );
                }
                Err(msg) => self.push_notification("Защита системы".into(), msg),
            },
            Message::RegKeyInputChanged(v) => self.reg_key_input = v,
            Message::RegNameInputChanged(v) => self.reg_name_input = v,
            Message::RegValInputChanged(v) => self.reg_val_input = v,
            Message::AddRegistryEntry => {
                let k = self.reg_key_input.trim().to_string();
                let n = self.reg_name_input.trim().to_string();
                let v = self.reg_val_input.trim().to_string();
                if !k.is_empty() && !n.is_empty() {
                    match self
                        .nt_client
                        .reg_set(RegHive::Hkcu, &k, &n, RegValue::Sz(v.clone()))
                    {
                        Ok(()) => self.push_notification(
                            "Ключ NT-реестра сохранён".into(),
                            format!(r"HKCU\{k}\{n} = {v}"),
                        ),
                        Err(e) => self.push_notification("Ошибка реестра".into(), format!("{e}")),
                    }
                }
            }
            Message::RunNtPipeSelfTest => {
                let name = format!(
                    r"\Device\NamedPipe\WiLiOS_Ping_{}",
                    self.nt_client.telemetry().pipe_count + 1
                );
                if let Ok(srv) = self.nt_client.pipe_create(&name) {
                    if let Ok(cli) = self.nt_client.pipe_open(&name) {
                        let _ = self.nt_client.pipe_send(cli, b"PING_NT_KERNEL", true);
                        let got = self.nt_client.pipe_recv(srv, 64, true).unwrap_or_default();
                        let _ = self.nt_client.close_handle(cli);
                        let _ = self.nt_client.close_handle(srv);
                        self.push_notification(
                            "NT Named Pipe тест успешен".to_string(),
                            format!("Канал {name} доставил {} байт.", got.len()),
                        );
                    }
                }
            }
            Message::SetSettingsTab(tab) => {
                self.settings_tab = tab;
                if tab == SettingsTab::Display {
                    self.load_display_modes();
                }
                if matches!(tab, SettingsTab::Network | SettingsTab::Bluetooth) && !self.wireless_busy {
                    self.wireless_busy = true;
                    self.remote_runtime =
                        probe_remote_runtime(self.sysroot.root_dir(), &self.remote_cfg);
                    return Task::perform(async { scan_wifi_networks() }, Message::WirelessRefreshed);
                }
                if tab == SettingsTab::RemoteAccess {
                    self.remote_cfg = RemoteAccessConfig::load(self.sysroot.root_dir());
                    self.remote_runtime =
                        probe_remote_runtime(self.sysroot.root_dir(), &self.remote_cfg);
                    self.ssh_port_input = self.remote_cfg.ssh_port.to_string();
                    self.rdp_port_input = self.remote_cfg.rdp_port.to_string();
                    self.vnc_port_input = self.remote_cfg.vnc_port.to_string();
                }
                if tab == SettingsTab::Updates {
                    self.update_disk_state = inspect_update_disk_state(self.sysroot.root_dir());
                    if self.update_check.is_none() && !self.update_busy {
                        self.update_busy = true;
                        self.update_busy_label =
                            format!("Проверка GitHub Releases ({})...", self.update_repo);
                        let repo = self.update_repo.clone();
                        let ver = self.installed_version.clone();
                        return Task::perform(
                            async move { check_github_updates(&repo, &ver) },
                            Message::UpdatesChecked,
                        );
                    }
                }
                if matches!(
                    tab,
                    SettingsTab::Display
                        | SettingsTab::Sound
                        | SettingsTab::Power
                        | SettingsTab::Input
                        | SettingsTab::Storage
                        | SettingsTab::About
                ) {
                    self.sys_report = SystemHardwareReport::probe();
                }
            }
            Message::OpenSettingsTab(tab) => {
                self.control_center_open = false;
                self.launcher_open = false;
                self.settings_tab = tab;
                if tab == SettingsTab::Display {
                    self.load_display_modes();
                }
                self.sys_report = SystemHardwareReport::probe();
                self.bring_to_front(WindowKind::Settings);
                if matches!(tab, SettingsTab::Network | SettingsTab::Bluetooth) && !self.wireless_busy {
                    self.wireless_busy = true;
                    self.remote_runtime =
                        probe_remote_runtime(self.sysroot.root_dir(), &self.remote_cfg);
                    return Task::perform(async { scan_wifi_networks() }, Message::WirelessRefreshed);
                }
                if tab == SettingsTab::RemoteAccess {
                    self.remote_cfg = RemoteAccessConfig::load(self.sysroot.root_dir());
                    self.remote_runtime =
                        probe_remote_runtime(self.sysroot.root_dir(), &self.remote_cfg);
                    self.ssh_port_input = self.remote_cfg.ssh_port.to_string();
                    self.rdp_port_input = self.remote_cfg.rdp_port.to_string();
                    self.vnc_port_input = self.remote_cfg.vnc_port.to_string();
                }
                if tab == SettingsTab::Updates {
                    self.update_disk_state = inspect_update_disk_state(self.sysroot.root_dir());
                    if self.update_check.is_none() && !self.update_busy {
                        self.update_busy = true;
                        self.update_busy_label =
                            format!("Проверка GitHub Releases ({})...", self.update_repo);
                        let repo = self.update_repo.clone();
                        let ver = self.installed_version.clone();
                        return Task::perform(
                            async move { check_github_updates(&repo, &ver) },
                            Message::UpdatesChecked,
                        );
                    }
                }
            }
            Message::SettingsSearchChanged(val) => {
                self.settings_search = val;
            }
            Message::SettingsRefreshHardware => {
                self.sys_report = SystemHardwareReport::probe();
                self.drives = discover_drives(&self.sysroot).unwrap_or_default();
                self.hw = HardwareSnapshot::probe();
                self.remote_runtime =
                    probe_remote_runtime(self.sysroot.root_dir(), &self.remote_cfg);
                self.push_notification(
                    "Настройки системы".to_string(),
                    "Информация об оборудовании и службах обновлена.".to_string(),
                );
            }
            Message::SettingsSetDarkMode(dark) => {
                self.dark_mode = dark;
                self.refresh_ovi_frame();
                self.refresh_ovi_preview();
                self.persist_settings();
            }
            Message::SettingsSelectWallpaper(wp) => {
                self.sys_settings.wallpaper = wp;
                self.sys_settings.custom_wallpaper_path.clear();
                self.custom_wallpaper_handle = None;
                self.custom_wallpaper_input.clear();
                self.last_frame = None;
                self.refresh_ovi_frame();
                if wp == LiveWallpaper::OviAurora {
                    self.refresh_ovi_preview();
                }
                self.persist_settings();
                self.push_notification(
                    "Живые обои".to_string(),
                    format!("Выбрана тема «{}».", wp.title()),
                );
            }
            Message::SettingsToggleLiveWallpaper => {
                self.sys_settings.live_wallpaper = !self.sys_settings.live_wallpaper;
                self.sys_settings.live_wallpaper_explicit = true;
                self.last_frame = None;
                if self.custom_wallpaper_handle.is_none() {
                    self.refresh_ovi_frame();
                }
                self.persist_settings();
            }
            Message::SettingsCustomWallpaperPathChanged(val) => {
                self.custom_wallpaper_input = val;
            }
            Message::SettingsApplyCustomWallpaper(path) => {
                let effective = if path.as_os_str().is_empty() {
                    let raw = self.custom_wallpaper_input.trim();
                    if raw.is_empty() {
                        PathBuf::new()
                    } else if raw.contains('\\') || raw.as_bytes().get(1) == Some(&b':') {
                        self.sysroot
                            .win_to_linux(raw)
                            .unwrap_or_else(|_| PathBuf::from(raw))
                    } else {
                        PathBuf::from(raw)
                    }
                } else {
                    path
                };
                self.apply_custom_wallpaper_path(effective);
            }
            Message::SettingsClearCustomWallpaper => {
                self.sys_settings.custom_wallpaper_path.clear();
                self.custom_wallpaper_handle = None;
                self.custom_wallpaper_input.clear();
                self.refresh_ovi_frame();
                self.last_frame = None;
                self.persist_settings();
                self.push_notification(
                    "Обои рабочего стола".to_string(),
                    format!("Возвращены живые обои «{}».", self.sys_settings.wallpaper.title()),
                );
            }
            Message::SettingsSetWallpaperFit(fit) => {
                self.sys_settings.wallpaper_fit = fit;
                self.persist_settings();
            }
            Message::SettingsToggleWallpaperPicker => {
                self.wallpaper_picker_open = !self.wallpaper_picker_open;
                if self.wallpaper_picker_open {
                    self.wallpaper_quick_list =
                        scan_user_wallpapers(self.sysroot.root_dir(), &self.user_name);
                }
            }
            Message::SettingsWallpaperBrowserCd(dir) => {
                if dir.is_dir() {
                    self.wallpaper_browser_dir = dir;
                }
            }
            Message::SettingsWallpaperBrowserUp => {
                if let Some(parent) = self.wallpaper_browser_dir.parent() {
                    self.wallpaper_browser_dir = parent.to_path_buf();
                }
            }
            Message::ExplorerSetAsWallpaper(path) => {
                self.context_menu = None;
                self.apply_custom_wallpaper_path(path);
            }
            Message::SettingsSetDockStyle(style) => {
                self.sys_settings.dock_style = style;
                self.persist_settings();
            }
            Message::SettingsSetDockPosition(pos) => {
                self.sys_settings.dock_position = pos;
                self.dock_edge_hover_since = None;
                self.last_frame = None;
                self.persist_settings();
            }
            Message::SettingsSetDockHideMode(mode) => {
                self.sys_settings.dock_hide_mode = mode;
                self.dock_edge_hover_since = None;
                if mode == DockHideMode::AlwaysVisible {
                    self.dock_reveal = 1.0;
                }
                self.last_frame = None;
                self.persist_settings();
            }
            Message::SettingsSetDockIconSize(sz) => {
                let clean = sz.round().clamp(32.0, 64.0);
                self.sys_settings.dock_icon_size = clean;
                for s in &mut self.dock_scales {
                    *s = clean;
                }
                self.last_frame = None;
                self.persist_settings();
            }
            Message::SettingsSetDockMagBoost(boost) => {
                self.sys_settings.dock_magnification_boost = boost.round().clamp(6.0, 22.0);
                self.persist_settings();
            }
            Message::SettingsSetDockOpacity(op) => {
                self.sys_settings.dock_opacity = op.clamp(0.35, 1.0);
                self.persist_settings();
            }
            Message::SettingsSetDockRevealDelay(ms) => {
                self.sys_settings.dock_reveal_delay_ms = ms.min(500);
                self.persist_settings();
            }
            Message::SettingsToggleDockShowPinned => {
                self.sys_settings.dock_show_pinned = !self.sys_settings.dock_show_pinned;
                self.persist_settings();
            }
            Message::SettingsToggleDockShowIndicators => {
                self.sys_settings.dock_show_indicators = !self.sys_settings.dock_show_indicators;
                self.persist_settings();
            }
            Message::SettingsSetTopbarMode(mode) => {
                self.sys_settings.topbar_mode = mode;
                self.topbar_reveal = match mode {
                    TopbarMode::AlwaysVisible => 1.0,
                    TopbarMode::AutoHide | TopbarMode::Hidden => 0.0,
                };
                self.last_frame = None;
                self.persist_settings();
            }
            Message::SettingsToggleTopbarFloating => {
                self.sys_settings.topbar_floating = !self.sys_settings.topbar_floating;
                self.persist_settings();
            }
            Message::SettingsSetTopbarHeight(h) => {
                self.sys_settings.topbar_height = (h.round() as u16).clamp(28, 42);
                self.persist_settings();
            }
            Message::SettingsSetTopbarOpacity(op) => {
                self.sys_settings.topbar_opacity = op.clamp(0.25, 1.0);
                self.persist_settings();
            }
            Message::SettingsSetTopbarClockPos(pos) => {
                self.sys_settings.topbar_clock_pos = pos;
                self.persist_settings();
            }
            Message::SettingsToggleTopbarShowDate => {
                self.sys_settings.topbar_show_date = !self.sys_settings.topbar_show_date;
                self.refresh_clock_labels();
                self.persist_settings();
            }
            Message::SettingsToggleTopbarShowSeconds => {
                self.sys_settings.topbar_show_seconds = !self.sys_settings.topbar_show_seconds;
                self.refresh_clock_labels();
                self.persist_settings();
            }
            Message::SettingsToggleTopbarShowWorkspaces => {
                self.sys_settings.topbar_show_workspaces = !self.sys_settings.topbar_show_workspaces;
                self.persist_settings();
            }
            Message::SettingsToggleTopbarShowAppTitle => {
                self.sys_settings.topbar_show_app_title = !self.sys_settings.topbar_show_app_title;
                self.persist_settings();
            }
            Message::SettingsToggleTopbarShowBatteryPct => {
                self.sys_settings.topbar_show_battery_pct =
                    !self.sys_settings.topbar_show_battery_pct;
                self.persist_settings();
            }
            Message::SettingsToggleTopbarShowLayout => {
                self.sys_settings.topbar_show_layout = !self.sys_settings.topbar_show_layout;
                self.persist_settings();
            }
            Message::SettingsToggleDockMagnification => {
                self.sys_settings.dock_magnification = !self.sys_settings.dock_magnification;
                self.last_frame = None;
                self.persist_settings();
            }
            Message::SettingsToggleNightLight => {
                self.sys_settings.night_light = !self.sys_settings.night_light;
                self.persist_settings();
            }
            Message::SettingsToggleTapToClick => {
                self.sys_settings.tap_to_click = !self.sys_settings.tap_to_click;
                self.persist_settings();
            }
            Message::SettingsToggleNaturalScroll => {
                self.sys_settings.natural_scroll = !self.sys_settings.natural_scroll;
                self.persist_settings();
            }
            Message::SettingsTestBusyCursor => {
                signal_cursor_launch(2_800);
                self.push_notification(
                    "Индикатор ожидания".to_string(),
                    "Капелька ожидания на курсоре активна 2,8 сек (автоматически срабатывает при запуске приложений).".to_string(),
                );
            }
            Message::SettingsToggleClock24h => {
                self.sys_settings.clock_24h = !self.sys_settings.clock_24h;
                self.refresh_clock_labels();
                self.persist_settings();
            }
            Message::SetPowerProfile(profile) => {
                self.sys_settings.power_profile = profile;
                self.persist_settings();
                match apply_power_profile(profile) {
                    Ok(msg) => self.push_notification("Профиль питания".to_string(), msg),
                    Err(err) => self.push_notification("Ошибка питания".to_string(), err),
                }
            }
            Message::SettingsHostnameChanged(val) => {
                self.hostname_input = val;
            }
            Message::SettingsApplyHostname => match apply_hostname(&self.hostname_input) {
                Ok(msg) => {
                    self.sys_settings.hostname = self.hostname_input.trim().to_string();
                    self.persist_settings();
                    self.sys_report = SystemHardwareReport::probe();
                    self.push_notification("Имя компьютера".to_string(), msg);
                }
                Err(err) => self.push_notification("Ошибка имени".to_string(), err),
            },
            Message::SettingsDnsPrimaryChanged(val) => {
                self.dns_primary_input = val;
            }
            Message::SettingsDnsSecondaryChanged(val) => {
                self.dns_secondary_input = val;
            }
            Message::SettingsApplyDns => {
                match apply_dns_servers(&self.dns_primary_input, &self.dns_secondary_input) {
                    Ok(msg) => {
                        self.sys_settings.dns_primary = self.dns_primary_input.trim().to_string();
                        self.sys_settings.dns_secondary =
                            self.dns_secondary_input.trim().to_string();
                        self.persist_settings();
                        self.sys_report = SystemHardwareReport::probe();
                        self.push_notification("DNS-серверы".to_string(), msg);
                    }
                    Err(err) => self.push_notification("Ошибка DNS".to_string(), err),
                }
            }
            Message::SettingsRenewDhcp(iface) => match renew_dhcp_interface(&iface) {
                Ok(msg) => {
                    self.sys_report = SystemHardwareReport::probe();
                    self.push_notification("Сеть (DHCP)".to_string(), msg);
                }
                Err(err) => self.push_notification("Ошибка DHCP".to_string(), err),
            },
            Message::SettingsSetTimezone(tz) => match apply_timezone(&tz) {
                Ok(msg) => {
                    self.sys_settings.timezone = tz;
                    self.persist_settings();
                    self.push_notification("Часовой пояс".to_string(), msg);
                }
                Err(err) => self.push_notification("Часовой пояс".to_string(), err),
            },
            Message::SettingsSystemPower(reboot) => match trigger_power_action(reboot) {
                Ok(msg) => self.push_notification("Питание WiLi OS".to_string(), msg),
                Err(err) => self.push_notification("Ошибка питания".to_string(), err),
            },
            Message::SettingsOpenTerminalDoctor => {
                if let Ok(msg) = launch_wezterm(Some("winos doctor"), Some(&self.term_cwd)) {
                    self.push_notification("Диагностика WiLi OS".to_string(), msg);
                    return Task::none();
                }
                self.bring_to_front(WindowKind::Terminal);
                if !self.term_running {
                    self.term_running = true;
                    let cwd = self.term_cwd.clone();
                    return Task::perform(
                        async move { execute_shell_command("winos doctor", &cwd) },
                        Message::TerminalCommandFinished,
                    );
                }
            }
            Message::SettingsSelectAvatar(id) => {
                self.sys_settings.avatar_id = id % AVATAR_NAMES.len();
                self.persist_settings();
            }
            Message::SettingsUserNameChanged(val) => {
                self.user_name_input = val;
            }
            Message::SettingsApplyUserName => {
                match apply_user_name(self.sysroot.root_dir(), &self.user_name_input) {
                    Ok(clean) => {
                        self.user_name = clean.clone();
                        self.user_name_input = clean.clone();
                        self.persist_settings();
                        self.push_notification(
                            "Имя пользователя обновлено".to_string(),
                            format!("Активный профиль: {clean}"),
                        );
                    }
                    Err(err) => self.push_notification("Ошибка профиля".to_string(), err),
                }
            }
            Message::SettingsCurPasswordChanged(val) => {
                self.cur_password_input = val;
            }
            Message::SettingsNewPasswordChanged(val) => {
                self.new_password_input = val;
            }
            Message::SettingsConfirmPasswordChanged(val) => {
                self.confirm_password_input = val;
            }
            Message::SettingsApplyPassword => {
                if self.sys_settings.has_password()
                    && !verify_password(&self.cur_password_input, &self.sys_settings.password_hash)
                {
                    self.push_notification(
                        "Ошибка пароля".to_string(),
                        "Текущий пароль указан неверно.".to_string(),
                    );
                    return Task::none();
                }
                if self.new_password_input.chars().count() < 4 {
                    self.push_notification(
                        "Слишком короткий пароль".to_string(),
                        "Пароль должен содержать минимум 4 символа.".to_string(),
                    );
                    return Task::none();
                }
                if self.new_password_input != self.confirm_password_input {
                    self.push_notification(
                        "Пароли не совпадают".to_string(),
                        "Подтверждение не совпадает с новым паролем.".to_string(),
                    );
                    return Task::none();
                }
                let raw_pw = self.new_password_input.clone();
                self.sys_settings.password_hash = hash_password(&raw_pw);
                self.persist_settings();
                sync_install_toml_auth(
                    self.sysroot.root_dir(),
                    self.sys_settings.auto_login,
                    &self.sys_settings.password_hash,
                );
                sync_standalone_linux_password(self.sysroot.root_dir(), &self.user_name, &raw_pw);
                self.cur_password_input.clear();
                self.new_password_input.clear();
                self.confirm_password_input.clear();
                self.push_notification(
                    "Пароль сохранён".to_string(),
                    "Новый пароль защищает экран блокировки и вход в WiLi OS.".to_string(),
                );
            }
            Message::SettingsRemovePassword => {
                if self.sys_settings.has_password()
                    && !verify_password(&self.cur_password_input, &self.sys_settings.password_hash)
                {
                    self.push_notification(
                        "Подтвердите удаление".to_string(),
                        "Введите текущий пароль, чтобы удалить защиту паролем.".to_string(),
                    );
                    return Task::none();
                }
                self.sys_settings.password_hash.clear();
                self.cur_password_input.clear();
                self.new_password_input.clear();
                self.confirm_password_input.clear();
                self.persist_settings();
                sync_install_toml_auth(
                    self.sysroot.root_dir(),
                    self.sys_settings.auto_login,
                    &self.sys_settings.password_hash,
                );
                self.push_notification(
                    "Пароль удалён".to_string(),
                    "Вход в систему теперь выполняется без пароля.".to_string(),
                );
            }
            Message::SettingsToggleShowPassword => {
                self.show_settings_password = !self.show_settings_password;
            }
            Message::SettingsToggleAutoLogin => {
                self.sys_settings.auto_login = !self.sys_settings.auto_login;
                self.persist_settings();
                sync_install_toml_auth(
                    self.sysroot.root_dir(),
                    self.sys_settings.auto_login,
                    &self.sys_settings.password_hash,
                );
                self.push_notification(
                    "Автоматический вход".to_string(),
                    if self.sys_settings.auto_login {
                        "Включён: рабочий стол открывается сразу после загрузки.".to_string()
                    } else {
                        "Выключен: при запуске WiLi OS будет запрашивать вход на экране блокировки."
                            .to_string()
                    },
                );
            }

            // WiLi OS OTA System Updates (GitHub Releases)
            Message::UpdatesCheck => {
                if self.update_busy {
                    return Task::none();
                }
                self.update_busy = true;
                self.update_busy_label =
                    format!("Проверка GitHub Releases ({})...", self.update_repo);
                self.update_disk_state = inspect_update_disk_state(self.sysroot.root_dir());
                let repo = self.update_repo.clone();
                let ver = self.installed_version.clone();
                return Task::perform(
                    async move { check_github_updates(&repo, &ver) },
                    Message::UpdatesChecked,
                );
            }
            Message::UpdatesChecked(res) => {
                self.update_busy = false;
                self.update_busy_label.clear();
                self.update_last_checked = Some(Local::now().format("%H:%M:%S").to_string());
                self.update_disk_state = inspect_update_disk_state(self.sysroot.root_dir());
                match &res {
                    UpdateCheckResult::UpdateAvailable { release, .. } => {
                        self.push_notification(
                            "Доступно обновление WiLi OS".to_string(),
                            format!(
                                "Найден новый релиз {} на GitHub ({}).",
                                release.tag_name, self.update_repo
                            ),
                        );
                    }
                    UpdateCheckResult::UpToDate { current, .. } => {
                        self.push_notification(
                            "Обновление WiLi OS".to_string(),
                            format!("Установлена актуальная версия WiLi OS {current}."),
                        );
                    }
                    UpdateCheckResult::NoReleasesYet { current } => {
                        self.push_notification(
                            "Обновление WiLi OS".to_string(),
                            format!("В GitHub-репозитории пока нет релизов (текущая версия {current})."),
                        );
                    }
                    UpdateCheckResult::Error(err) => {
                        self.push_notification("Ошибка проверки обновлений".to_string(), err.clone());
                    }
                }
                self.update_check = Some(res);
            }
            Message::UpdatesDownloadInstall(release) => {
                if self.update_busy {
                    return Task::none();
                }
                self.update_busy = true;
                self.update_busy_label = format!(
                    "Скачивание WiLi OS {} и проверка SHA-256...",
                    release.clean_version()
                );
                let root_dir = self.sysroot.root_dir().to_path_buf();
                return Task::perform(
                    async move { download_and_stage_update(&root_dir, &release) },
                    Message::UpdatesInstallFinished,
                );
            }
            Message::UpdatesInstallFinished(res) => {
                self.update_busy = false;
                self.update_busy_label.clear();
                self.update_disk_state = inspect_update_disk_state(self.sysroot.root_dir());
                match res {
                    Ok(msg) => {
                        self.push_notification("Обновление WiLi OS подготовлено".to_string(), msg);
                    }
                    Err(err) => {
                        self.push_notification("Ошибка установки обновления".to_string(), err);
                    }
                }
            }
            Message::UpdatesCancelPending => {
                let res = cancel_pending_update(self.sysroot.root_dir());
                self.update_disk_state = inspect_update_disk_state(self.sysroot.root_dir());
                match res {
                    Ok(msg) => self.push_notification("Обновление отменено".to_string(), msg),
                    Err(err) => self.push_notification("Ошибка".to_string(), err),
                }
            }
            Message::UpdatesScheduleRollback => {
                let res = stage_rollback_previous(self.sysroot.root_dir());
                self.update_disk_state = inspect_update_disk_state(self.sysroot.root_dir());
                match res {
                    Ok(msg) => self.push_notification("Откат WiLi OS".to_string(), msg),
                    Err(err) => self.push_notification("Ошибка отката".to_string(), err),
                }
            }
            Message::UpdatesCancelRollback => {
                let res = cancel_rollback_previous(self.sysroot.root_dir());
                self.update_disk_state = inspect_update_disk_state(self.sysroot.root_dir());
                match res {
                    Ok(msg) => self.push_notification("Откат отменён".to_string(), msg),
                    Err(err) => self.push_notification("Ошибка".to_string(), err),
                }
            }
            Message::UpdatesCopyUrl(url) => {
                self.push_notification(
                    "Ссылка скопирована".to_string(),
                    format!("Скопировано в буфер обмена: {url}"),
                );
                return clipboard::write(url);
            }

            // WiLi OS Remote Management (SSH / RDP / VNC) & Standalone Firewall App
            Message::RemoteRefresh => {
                self.remote_cfg = RemoteAccessConfig::load(self.sysroot.root_dir());
                self.remote_runtime =
                    probe_remote_runtime(self.sysroot.root_dir(), &self.remote_cfg);
                self.ssh_port_input = self.remote_cfg.ssh_port.to_string();
                self.rdp_port_input = self.remote_cfg.rdp_port.to_string();
                self.vnc_port_input = self.remote_cfg.vnc_port.to_string();
            }
            Message::RemoteToggleSsh => {
                self.remote_cfg.ssh_enabled = !self.remote_cfg.ssh_enabled;
                match apply_ssh_service(self.sysroot.root_dir(), &self.remote_cfg) {
                    Ok(msg) => self.push_notification("SSH-сервер".to_string(), msg),
                    Err(err) => {
                        self.remote_cfg.ssh_enabled = !self.remote_cfg.ssh_enabled;
                        self.push_notification("Ошибка SSH".to_string(), err);
                    }
                }
                self.remote_runtime =
                    probe_remote_runtime(self.sysroot.root_dir(), &self.remote_cfg);
            }
            Message::RemoteSshPortChanged(val) => {
                self.ssh_port_input = val;
            }
            Message::RemoteToggleSshPassword => {
                self.remote_cfg.ssh_allow_password = !self.remote_cfg.ssh_allow_password;
                match apply_ssh_service(self.sysroot.root_dir(), &self.remote_cfg) {
                    Ok(msg) => self.push_notification("SSH-сервер".to_string(), msg),
                    Err(err) => self.push_notification("Ошибка SSH".to_string(), err),
                }
                self.remote_runtime =
                    probe_remote_runtime(self.sysroot.root_dir(), &self.remote_cfg);
            }
            Message::RemoteApplySsh => match self.ssh_port_input.trim().parse::<u16>() {
                Ok(p) if p >= 1 => {
                    self.remote_cfg.ssh_port = p;
                    match apply_ssh_service(self.sysroot.root_dir(), &self.remote_cfg) {
                        Ok(msg) => self.push_notification("SSH-сервер".to_string(), msg),
                        Err(err) => self.push_notification("Ошибка SSH".to_string(), err),
                    }
                    self.remote_runtime =
                        probe_remote_runtime(self.sysroot.root_dir(), &self.remote_cfg);
                }
                _ => {
                    self.push_notification(
                        "Некорректный порт SSH".to_string(),
                        "Укажите TCP-порт в диапазоне 1..65535 (по умолчанию 22).".to_string(),
                    );
                }
            },
            Message::RemoteSshKeyInputChanged(val) => {
                self.ssh_key_input = val;
            }
            Message::RemoteAddSshKey => {
                match add_ssh_authorized_key(self.sysroot.root_dir(), &self.ssh_key_input) {
                    Ok(total) => {
                        self.ssh_key_input.clear();
                        self.remote_runtime =
                            probe_remote_runtime(self.sysroot.root_dir(), &self.remote_cfg);
                        self.push_notification(
                            "SSH-ключ добавлен".to_string(),
                            format!("Сохранено доверенных SSH-ключей: {total}"),
                        );
                    }
                    Err(err) => self.push_notification("Ошибка SSH-ключа".to_string(), err),
                }
            }
            Message::RemoteRemoveSshKey(idx) => {
                match remove_ssh_authorized_key(self.sysroot.root_dir(), idx) {
                    Ok(total) => {
                        self.remote_runtime =
                            probe_remote_runtime(self.sysroot.root_dir(), &self.remote_cfg);
                        self.push_notification(
                            "SSH-ключ удалён".to_string(),
                            format!("Осталось доверенных ключей: {total}"),
                        );
                    }
                    Err(err) => self.push_notification("Ошибка SSH-ключа".to_string(), err),
                }
            }
            Message::RemoteToggleRdp => {
                self.remote_cfg.rdp_enabled = !self.remote_cfg.rdp_enabled;
                match apply_rdp_service(self.sysroot.root_dir(), &self.remote_cfg) {
                    Ok(msg) => self.push_notification("RDP-сервер".to_string(), msg),
                    Err(err) => {
                        self.remote_cfg.rdp_enabled = !self.remote_cfg.rdp_enabled;
                        self.push_notification("Ошибка RDP".to_string(), err);
                    }
                }
                self.remote_runtime =
                    probe_remote_runtime(self.sysroot.root_dir(), &self.remote_cfg);
            }
            Message::RemoteRdpPortChanged(val) => {
                self.rdp_port_input = val;
            }
            Message::RemoteRdpPasswordChanged(val) => {
                self.rdp_password_input = val;
            }
            Message::RemoteToggleRdpTls => {
                self.remote_cfg.rdp_require_tls = !self.remote_cfg.rdp_require_tls;
                match apply_rdp_service(self.sysroot.root_dir(), &self.remote_cfg) {
                    Ok(msg) => self.push_notification("RDP-сервер".to_string(), msg),
                    Err(err) => self.push_notification("Ошибка RDP".to_string(), err),
                }
                self.remote_runtime =
                    probe_remote_runtime(self.sysroot.root_dir(), &self.remote_cfg);
            }
            Message::RemoteApplyRdp => match self.rdp_port_input.trim().parse::<u16>() {
                Ok(p) if p >= 1 => {
                    self.remote_cfg.rdp_port = p;
                    self.remote_cfg.rdp_password = self.rdp_password_input.trim().to_string();
                    match apply_rdp_service(self.sysroot.root_dir(), &self.remote_cfg) {
                        Ok(msg) => self.push_notification("RDP-сервер".to_string(), msg),
                        Err(err) => self.push_notification("Ошибка RDP".to_string(), err),
                    }
                    self.remote_runtime =
                        probe_remote_runtime(self.sysroot.root_dir(), &self.remote_cfg);
                }
                _ => {
                    self.push_notification(
                        "Некорректный порт RDP".to_string(),
                        "Укажите TCP-порт в диапазоне 1..65535 (по умолчанию 3389).".to_string(),
                    );
                }
            },
            Message::RemoteToggleVnc => {
                self.remote_cfg.vnc_enabled = !self.remote_cfg.vnc_enabled;
                match apply_vnc_service(self.sysroot.root_dir(), &self.remote_cfg) {
                    Ok(msg) => self.push_notification("VNC-сервер".to_string(), msg),
                    Err(err) => {
                        self.remote_cfg.vnc_enabled = !self.remote_cfg.vnc_enabled;
                        self.push_notification("Ошибка VNC".to_string(), err);
                    }
                }
                self.remote_runtime =
                    probe_remote_runtime(self.sysroot.root_dir(), &self.remote_cfg);
            }
            Message::RemoteVncPortChanged(val) => {
                self.vnc_port_input = val;
            }
            Message::RemoteVncPasswordChanged(val) => {
                self.vnc_password_input = val;
            }
            Message::RemoteToggleVncViewOnly => {
                self.remote_cfg.vnc_view_only = !self.remote_cfg.vnc_view_only;
                match apply_vnc_service(self.sysroot.root_dir(), &self.remote_cfg) {
                    Ok(msg) => self.push_notification("VNC-сервер".to_string(), msg),
                    Err(err) => self.push_notification("Ошибка VNC".to_string(), err),
                }
                self.remote_runtime =
                    probe_remote_runtime(self.sysroot.root_dir(), &self.remote_cfg);
            }
            Message::RemoteApplyVnc => match self.vnc_port_input.trim().parse::<u16>() {
                Ok(p) if p >= 1024 => {
                    self.remote_cfg.vnc_port = p;
                    self.remote_cfg.vnc_password = self.vnc_password_input.trim().to_string();
                    match apply_vnc_service(self.sysroot.root_dir(), &self.remote_cfg) {
                        Ok(msg) => self.push_notification("VNC-сервер".to_string(), msg),
                        Err(err) => self.push_notification("Ошибка VNC".to_string(), err),
                    }
                    self.remote_runtime =
                        probe_remote_runtime(self.sysroot.root_dir(), &self.remote_cfg);
                }
                _ => {
                    self.push_notification(
                        "Некорректный порт VNC".to_string(),
                        "Укажите TCP-порт в диапазоне 1024..65535 (по умолчанию 5900).".to_string(),
                    );
                }
            },
            Message::RemoteToggleAutoFirewall => {
                self.remote_cfg.auto_open_firewall = !self.remote_cfg.auto_open_firewall;
                match sync_all_remote_firewall(self.sysroot.root_dir(), &self.remote_cfg) {
                    Ok(msg) => self.push_notification("Брандмауэр WiLi OS".to_string(), msg),
                    Err(err) => self.push_notification("Ошибка брандмауэра".to_string(), err),
                }
                self.remote_runtime =
                    probe_remote_runtime(self.sysroot.root_dir(), &self.remote_cfg);
            }
            Message::RemoteCopyText(val) => {
                self.push_notification(
                    "Скопировано".to_string(),
                    format!("Адрес подключения: {val}"),
                );
                return clipboard::write(val);
            }
            Message::LaunchFirewallApp => {
                self.launcher_open = false;
                self.control_center_open = false;
                match launch_firewall_app() {
                    Ok(msg) => self.push_notification("Брандмауэр WiLi OS".to_string(), msg),
                    Err(err) => self.push_notification("Ошибка запуска".to_string(), err),
                }
            }

            // WiLi OS App Store (Flatpak + Flathub)
            Message::StoreSelectCategory(cat) => {
                self.store_category = cat;
                self.store_selected_id = None;
                if cat == StoreCategory::Installed || cat == StoreCategory::Updates {
                    return Task::perform(
                        async { (detect_flatpak_status(), list_installed_flatpaks()) },
                        |(st, list)| Message::StoreStateRefreshed(st, list),
                    );
                }
            }
            Message::StoreSearchChanged(val) => {
                self.store_search = val;
                if self.store_search.trim().is_empty() {
                    self.store_live_hits.clear();
                    self.store_searching = false;
                }
            }
            Message::StoreSearchSubmit => {
                let q = self.store_search.trim().to_string();
                if q.is_empty() {
                    self.store_live_hits.clear();
                } else {
                    self.store_searching = true;
                    self.store_selected_id = None;
                    return Task::perform(
                        async move { search_flathub_live(&q) },
                        Message::StoreSearchFinished,
                    );
                }
            }
            Message::StoreSearchFinished(res) => {
                self.store_searching = false;
                match res {
                    Ok(hits) => {
                        let count = hits.len();
                        self.store_live_hits = hits;
                        if count > 0 {
                            self.push_notification(
                                "Поиск Flathub".to_string(),
                                format!("Найдено: {count}"),
                            );
                        }
                    }
                    Err(_) => {
                        self.push_notification(
                            "Каталог Flathub".to_string(),
                            format!("Нет связи с Flathub, поиск по локальному каталогу."),
                        );
                    }
                }
            }
            Message::StoreSelectApp(id) => {
                self.store_selected_id = id;
            }
            Message::StoreInstallApp(app_id) => {
                if self.store_busy_id.is_some() {
                    return Task::none();
                }
                self.store_busy_id = Some(app_id.clone());
                self.push_notification(
                    "Установка из Flathub".to_string(),
                    format!("Установка {app_id}…"),
                );
                let target = app_id.clone();
                return Task::perform(
                    async move { (target.clone(), install_flatpak_app(&target)) },
                    |(id, res)| Message::StoreActionFinished(id, res),
                );
            }
            Message::StoreUninstallApp(app_id) => {
                if self.store_busy_id.is_some() {
                    return Task::none();
                }
                self.store_busy_id = Some(app_id.clone());
                let target = app_id.clone();
                return Task::perform(
                    async move { (target.clone(), uninstall_flatpak_app(&target)) },
                    |(id, res)| Message::StoreActionFinished(id, res),
                );
            }
            Message::StoreLaunchApp(app_id) => {
                signal_cursor_launch(6_500);
                match launch_flatpak_app(&app_id) {
                    Ok(msg) => self.push_notification("Запуск приложения".to_string(), msg),
                    Err(err) => {
                        clear_cursor_busy_token("launch-shell");
                        self.push_notification("Ошибка запуска Flatpak".to_string(), err);
                    }
                }
            }
            Message::StoreUpdateAll => {
                if self.store_busy_id.is_some() {
                    return Task::none();
                }
                self.store_busy_id = Some("__update__".to_string());
                self.push_notification(
                    "Обновление Flathub".to_string(),
                    "Проверка обновлений…".to_string(),
                );
                return Task::perform(
                    async { ("__update__".to_string(), update_all_flatpaks()) },
                    |(id, res)| Message::StoreActionFinished(id, res),
                );
            }
            Message::StoreConnectFlathub => {
                if self.store_busy_id.is_some() {
                    return Task::none();
                }
                self.store_busy_id = Some("__flathub__".to_string());
                return Task::perform(
                    async { ("__flathub__".to_string(), ensure_flathub_remote()) },
                    |(id, res)| Message::StoreActionFinished(id, res),
                );
            }
            Message::StoreRefreshInstalled => {
                return Task::perform(
                    async { (detect_flatpak_status(), list_installed_flatpaks()) },
                    |(st, list)| Message::StoreStateRefreshed(st, list),
                );
            }
            Message::StoreCustomIdChanged(val) => {
                self.store_custom_id = val;
            }
            Message::StoreInstallCustomId => {
                let target = self.store_custom_id.trim().to_string();
                if target.is_empty() || self.store_busy_id.is_some() {
                    return Task::none();
                }
                self.store_busy_id = Some(target.clone());
                self.push_notification(
                    "Установка по Flatpak ID".to_string(),
                    format!("Установка {target}…"),
                );
                return Task::perform(
                    async move { (target.clone(), install_flatpak_app(&target)) },
                    |(id, res)| Message::StoreActionFinished(id, res),
                );
            }
            Message::StoreActionFinished(_id, res) => {
                self.store_busy_id = None;
                match res {
                    Ok(msg) => self.push_notification("Магазин WiLi OS".to_string(), msg),
                    Err(err) => self.push_notification("Магазин WiLi OS — ошибка".to_string(), err),
                }
                return Task::perform(
                    async { (detect_flatpak_status(), list_installed_flatpaks()) },
                    |(st, list)| Message::StoreStateRefreshed(st, list),
                );
            }
            Message::StoreStateRefreshed(st, installed) => {
                self.flatpak_status = st;
                self.store_installed = installed;
            }

            // Built-in Interactive Terminal («Терминал WiLi OS»)
            Message::TerminalInputChanged(val) => {
                self.term_input = val;
            }
            Message::TerminalSubmit => {
                let raw = self.term_input.trim().to_string();
                if raw.is_empty() || self.term_running {
                    return Task::none();
                }
                self.term_input.clear();
                self.term_hist_cursor = None;
                if raw == "clear" || raw == "cls" {
                    self.term_entries.clear();
                    return Task::none();
                }
                if self.term_history.last().map(|s| s.as_str()) != Some(raw.as_str()) {
                    self.term_history.push(raw.clone());
                }
                self.term_running = true;
                let cwd = self.term_cwd.clone();
                return Task::perform(
                    async move { execute_shell_command(&raw, &cwd) },
                    Message::TerminalCommandFinished,
                );
            }
            Message::TerminalRunQuick(cmd) => {
                if self.term_running {
                    return Task::none();
                }
                self.term_running = true;
                let cwd = self.term_cwd.clone();
                return Task::perform(
                    async move { execute_shell_command(&cmd, &cwd) },
                    Message::TerminalCommandFinished,
                );
            }
            Message::TerminalCommandFinished(res) => {
                self.term_running = false;
                let prompt = self
                    .sysroot
                    .linux_to_win(&self.term_cwd)
                    .unwrap_or_else(|| self.term_cwd.display().to_string());
                self.term_cwd = res.new_cwd;
                self.term_entries.push(TerminalEntry {
                    prompt,
                    command: res.command,
                    output: res.output,
                    exit_code: res.exit_code,
                });
                if self.term_entries.len() > 80 {
                    let drop_n = self.term_entries.len() - 80;
                    self.term_entries.drain(0..drop_n);
                }
            }
            Message::TerminalClear => {
                self.term_entries.clear();
            }
            Message::TerminalHistoryPrev => {
                if self.term_history.is_empty() {
                    return Task::none();
                }
                let idx = match self.term_hist_cursor {
                    None => self.term_history.len() - 1,
                    Some(0) => 0,
                    Some(i) => i - 1,
                };
                self.term_hist_cursor = Some(idx);
                self.term_input = self.term_history[idx].clone();
            }
            Message::TerminalHistoryNext => {
                if let Some(i) = self.term_hist_cursor {
                    if i + 1 < self.term_history.len() {
                        self.term_hist_cursor = Some(i + 1);
                        self.term_input = self.term_history[i + 1].clone();
                    } else {
                        self.term_hist_cursor = None;
                        self.term_input.clear();
                    }
                }
            }

            // Real Wi-Fi & Bluetooth Hardware Manager
            Message::OpenNetworkSettings => {
                self.control_center_open = false;
                self.settings_tab = SettingsTab::Network;
                self.bring_to_front(WindowKind::Settings);
                if !self.wireless_busy {
                    self.wireless_busy = true;
                    return Task::perform(async { scan_wifi_networks() }, Message::WirelessRefreshed);
                }
            }
            Message::WirelessRefresh => {
                if !self.wireless_busy {
                    self.wireless_busy = true;
                    return Task::perform(async { scan_wifi_networks() }, Message::WirelessRefreshed);
                }
            }
            Message::WirelessRefreshed(snap) => {
                self.wireless_busy = false;
                if let Some(ref ssid) = snap.wifi_connected_ssid {
                    self.hw.active_network = Some(ssid.clone());
                }
                self.hw.bluetooth_on = snap.bt_powered;
                self.wireless = snap;
            }
            Message::WifiSelectSsid(ssid) => {
                self.wifi_selected_ssid = ssid;
            }
            Message::WifiPasswordChanged(pw) => {
                self.wifi_password = pw;
            }
            Message::WifiConnectSubmit => {
                let ssid = self.wifi_selected_ssid.trim().to_string();
                let pw = self.wifi_password.clone();
                if ssid.is_empty() || self.wireless_busy {
                    return Task::none();
                }
                self.wireless_busy = true;
                self.push_notification(
                    "Wi-Fi".to_string(),
                    format!("Подключение к «{ssid}»…"),
                );
                return Task::perform(
                    async move { connect_wifi_network(&ssid, &pw) },
                    Message::WifiConnectFinished,
                );
            }
            Message::WifiConnectFinished(res) => {
                self.wireless_busy = false;
                match res {
                    Ok(msg) => {
                        self.wifi_password.clear();
                        self.push_notification("Wi-Fi подключён".to_string(), msg);
                    }
                    Err(err) => self.push_notification("Ошибка Wi-Fi".to_string(), err),
                }
                return Task::perform(async { scan_wifi_networks() }, Message::WirelessRefreshed);
            }
            Message::BluetoothTogglePower => {
                if self.wireless_busy {
                    return Task::none();
                }
                let next = !self.wireless.bt_powered;
                self.wireless_busy = true;
                return Task::perform(
                    async move { set_bluetooth_power(next) },
                    Message::BluetoothActionFinished,
                );
            }
            Message::BluetoothScan => {
                if self.wireless_busy {
                    return Task::none();
                }
                self.wireless_busy = true;
                self.push_notification(
                    "Bluetooth".to_string(),
                    "Поиск устройств поблизости (4 сек)…".to_string(),
                );
                return Task::perform(async { probe_bluetooth(true) }, Message::BluetoothScanned);
            }
            Message::BluetoothScanned((avail, powered, devs)) => {
                self.wireless_busy = false;
                self.wireless.bt_available = avail;
                self.wireless.bt_powered = powered;
                self.wireless.bt_devices = devs;
                self.hw.bluetooth_on = powered;
            }
            Message::BluetoothConnect(mac) => {
                if self.wireless_busy {
                    return Task::none();
                }
                self.wireless_busy = true;
                return Task::perform(
                    async move { connect_bluetooth_device(&mac) },
                    Message::BluetoothActionFinished,
                );
            }
            Message::BluetoothDisconnect(mac) => {
                if self.wireless_busy {
                    return Task::none();
                }
                self.wireless_busy = true;
                return Task::perform(
                    async move { disconnect_bluetooth_device(&mac) },
                    Message::BluetoothActionFinished,
                );
            }
            Message::BluetoothActionFinished(res) => {
                self.wireless_busy = false;
                match res {
                    Ok(msg) => self.push_notification("Bluetooth".to_string(), msg),
                    Err(err) => self.push_notification("Ошибка Bluetooth".to_string(), err),
                }
                return Task::perform(async { probe_bluetooth(false) }, Message::BluetoothScanned);
            }

            Message::DismissToast => self.toast = None,
            Message::TogglePowerMenu => self.power_menu_open = !self.power_menu_open,
            Message::SuspendSystem => {
                self.power_menu_open = false;
                self.control_center_open = false;
                if settings::is_standalone_winos() {
                    // Lock first so the session is protected on wake-up.
                    let _ = self.update(Message::LockScreen);
                    std::thread::spawn(|| {
                        std::thread::sleep(Duration::from_millis(400));
                        let _ = std::fs::write("/sys/power/state", "mem");
                    });
                }
            }
            Message::ScreenshotCaptured(shot) => {
                if let Some(ref out_path) = self.capture_out {
                    if let Some(parent) = out_path.parent() {
                        let _ = std::fs::create_dir_all(parent);
                    }
                    let _ = save_screenshot_png(out_path, &shot);
                }
                return iced::exit();
            }
        }
        Task::none()
    }

    fn push_notification(&mut self, title: String, body: String) {
        self.toast = Some((title.clone(), body.clone()));
        self.toast_at = Some(Instant::now());
        self.notifications.insert(
            0,
            NotificationItem {
                title,
                body,
                time_str: Local::now().format("%H:%M").to_string(),
            },
        );
        self.notifications.truncate(12);
    }

    fn apply_custom_wallpaper_path(&mut self, path: PathBuf) {
        if path.as_os_str().is_empty() || !path.is_file() {
            self.push_notification(
                "Обои не найдены".to_string(),
                format!("Файл не найден: {}", path.display()),
            );
            return;
        }
        if !is_supported_wallpaper_file(&path) {
            self.push_notification(
                "Неподдерживаемый формат".to_string(),
                "Поддерживаются изображения PNG, JPEG, WebP и BMP.".to_string(),
            );
            return;
        }
        let path_str = path.to_string_lossy().into_owned();
        let file_name = path
            .file_name()
            .and_then(|n| n.to_str())
            .unwrap_or(&path_str)
            .to_string();
        self.custom_wallpaper_handle = Some(image::Handle::from_path(&path));
        self.custom_wallpaper_input = path_str.clone();
        self.sys_settings.custom_wallpaper_path = path_str;
        self.wallpaper_picker_open = false;
        self.persist_settings();
        self.push_notification(
            "Обои установлены".to_string(),
            format!("Активное изображение: {file_name}"),
        );
    }

    fn navigate_by_windows_string(&mut self, raw: &str) {
        let trimmed = raw.trim();
        if trimmed.eq_ignore_ascii_case("Этот компьютер") || trimmed.is_empty() {
            self.push_tab_location(ExplorerLocation::ThisPc);
            return;
        }
        if trimmed.eq_ignore_ascii_case("Корзина")
            || trimmed.eq_ignore_ascii_case(r"C:\$Recycle.Bin")
        {
            self.recycle_entries = list_recycle_bin(&self.sysroot);
            self.push_tab_location(ExplorerLocation::RecycleBin);
            return;
        }
        match self.sysroot.win_to_linux(trimmed) {
            Ok(path) if path.is_dir() => {
                let win_path = self
                    .sysroot
                    .linux_to_win(&path)
                    .unwrap_or_else(|| trimmed.to_string());
                self.push_tab_location(ExplorerLocation::Directory {
                    linux_path: path,
                    win_path,
                });
            }
            Ok(path) if path.is_file() => self.launch_target(trimmed),
            _ => self.push_notification(
                "Путь не найден".to_string(),
                format!("Не удалось открыть «{trimmed}»."),
            ),
        }
    }

    fn push_tab_location(&mut self, next: ExplorerLocation) {
        let cur = self.active_tab().location.clone();
        if cur != next {
            self.active_tab_mut().history.push(cur);
        }
        self.set_tab_location_no_history(next);
    }

    fn set_tab_location_no_history(&mut self, next: ExplorerLocation) {
        self.address_input = next.display_address();
        self.folder_filter.clear();
        self.renaming_index = None;
        let tab = self.active_tab_mut();
        tab.title = location_tab_title(&next);
        tab.location = next;
        tab.selected_index = None;
        self.refresh_active_tab();
    }

    fn refresh_active_tab(&mut self) {
        let loc = self.active_tab().location.clone();
        match loc {
            ExplorerLocation::ThisPc => {
                self.drives = discover_drives(&self.sysroot).unwrap_or_default();
                let tab = self.active_tab_mut();
                tab.items.clear();
                tab.selected_index = None;
            }
            ExplorerLocation::RecycleBin => {
                self.recycle_entries = list_recycle_bin(&self.sysroot);
                let tab = self.active_tab_mut();
                tab.items.clear();
                tab.selected_index = None;
            }
            ExplorerLocation::Directory { linux_path, .. } => {
                let mut items = list_directory(&linux_path, &self.sysroot, &self.compat_db);
                sort_items(&mut items, self.sort_field, self.sort_desc);
                let tab = self.active_tab_mut();
                tab.items = items;
                if tab.selected_index.map_or(false, |i| i >= tab.items.len()) {
                    tab.selected_index = None;
                }
            }
        }
    }

    fn activate_explorer_item(&mut self, idx: usize) {
        let Some(item) = self.active_tab().items.get(idx).cloned() else {
            return;
        };
        if item.kind == ItemKind::Folder {
            self.push_tab_location(ExplorerLocation::Directory {
                linux_path: item.linux_path,
                win_path: item.win_path,
            });
        } else {
            self.launch_target(&item.win_path);
        }
    }

    fn launch_target(&mut self, raw_target: &str) {
        self.caps = KernelCapabilities::detect();
        match build_execution_plan(&self.sysroot, raw_target, &[], &self.caps) {
            Ok(plan) => {
                let summary = if let Some(ref prof) = plan.profile {
                    format!(
                        "{} • {} • {:?}",
                        prof.exe_name, prof.windows_version, prof.graphics_backend
                    )
                } else {
                    format!("{:?}", plan.target_kind)
                };

                if let Some(runtime_bin) = plan.runtime_binary {
                    let mut cmd = Command::new(&runtime_bin);
                    cmd.args(&plan.argv);
                    for (k, v) in &plan.env {
                        cmd.env(k, v);
                    }
                    if plan.wayland_active {
                        cmd.env_remove("DISPLAY");
                    }
                    match cmd.spawn() {
                        Ok(_child) => {
                            let _ = summary;
                            signal_cursor_launch(6_500);
                            self.push_notification("Запуск".into(), launch_name(raw_target))
                        }
                        Err(e) => self.push_notification("Ошибка запуска".into(), format!("{e}")),
                    }
                } else {
                    let _ = summary;
                    self.push_notification(
                        "Не удалось запустить".to_string(),
                        format!("{}: не найден компонент запуска Windows-программ.", launch_name(raw_target)),
                    );
                }
            }
            Err(e) => self.push_notification("Не удалось открыть".into(), format!("{e}")),
        }
    }

    // ==================== VIEW ====================

    fn view(&self) -> Element<'_, Message> {
        let t0 = Instant::now();
        let el = self.view_inner();
        prof::note("view", t0);
        el
    }

    fn view_inner(&self) -> Element<'_, Message> {
        let p = self.palette();
        let lp = self.lock_progress.clamp(0.0, 1.0);
        let transitioning = lp > 0.002 && lp < 0.998;
        let desk_vis = if lp <= 0.002 {
            1.0
        } else if lp >= 0.998 {
            0.0
        } else {
            smootherstep(((1.0 - lp) - 0.08) / 0.92)
        };
        let lock_ui = if lp >= 0.998 {
            1.0
        } else if lp <= 0.002 {
            0.0
        } else {
            smootherstep((lp - 0.16) / 0.84)
        };

        let wallpaper_layer: Element<'_, Message> = if self.wallpaper_by_compositor() {
                iced::widget::Space::new().width(Length::Fill).height(Length::Fill).into()
            } else if let Some(ref handle) = self.custom_wallpaper_handle {
                let backdrop_col = if self.dark_mode {
                    Color::from_rgb8(8, 13, 28)
                } else {
                    Color::from_rgb8(232, 238, 248)
                };
                let img_el = container(
                    image(handle.clone())
                        .width(Length::Fill)
                        .height(Length::Fill)
                        .content_fit(self.sys_settings.wallpaper_fit.to_content_fit())
                        .filter_method(image::FilterMethod::Linear),
                )
                .width(Length::Fill)
                .height(Length::Fill)
                .center_x(Length::Fill)
                .center_y(Length::Fill)
                .style(move |_| container::Style {
                    background: Some(Background::Color(backdrop_col)),
                    ..Default::default()
                });
                let overlay_el = CustomWallpaperOverlayCanvas {
                    lock_morph: lp,
                    unlock_pulse: self.unlock_pulse,
                    dark_mode: self.dark_mode,
                    accent: p.accent,
                }
                .view();
                stack![img_el, overlay_el]
                    .width(Length::Fill)
                    .height(Length::Fill)
                    .into()
            } else if self.sys_settings.wallpaper == LiveWallpaper::OviAurora || self.gpu_accel.shell_software_renderer {
                image(self.ovi_frame_handle.clone())
                    .width(Length::Fill)
                    .height(Length::Fill)
                    .content_fit(if self.ovi_is_prescaled {
                        ContentFit::Fill
                    } else {
                        ContentFit::Cover
                    })
                    .filter_method(if self.ovi_is_prescaled {
                        image::FilterMethod::Nearest
                    } else {
                        image::FilterMethod::Linear
                    })
                    .into()
            } else {
                LiveWallpaperCanvas {
                    kind: self.sys_settings.wallpaper,
                    time: self.wallpaper_time,
                    lock_morph: lp,
                    unlock_pulse: self.unlock_pulse,
                    dark_mode: self.dark_mode,
                    accent: p.accent,
                    preview: false,
                }
                .view()
            };

        let mut layers: Vec<Element<'_, Message>> = vec![wallpaper_layer];

        if self.sys_settings.night_light {
            layers.push(
                container(text(""))
                    .width(Length::Fill)
                    .height(Length::Fill)
                    .style(|_| container::Style {
                        background: Some(Background::Color(Color::from_rgba8(255, 148, 48, 0.14))),
                        ..Default::default()
                    })
                    .into(),
            );
        }

        // Desktop layer: fully active when unlocked, smoothly glides & fades during Lock <-> Unlock
        if desk_vis > 0.01 {
            let tb_h = self.sys_settings.topbar_height as f32
                + if self.sys_settings.topbar_floating { 12.0 } else { 0.0 };

            let topbar_reserved: Element<'_, Message> = match self.sys_settings.topbar_mode {
                TopbarMode::AlwaysVisible => {
                    if desk_vis >= 0.99 {
                        self.view_gnome_topbar(p, 1.0)
                    } else if desk_vis >= 0.38 {
                        container(self.view_gnome_topbar(p, desk_vis))
                            .width(Length::Fill)
                            .height(Length::Fixed((tb_h * desk_vis).max(24.0)))
                            .into()
                    } else {
                        container(text(""))
                            .width(Length::Fill)
                            .height(Length::Fixed((tb_h * desk_vis).max(0.0)))
                            .into()
                    }
                }
                TopbarMode::AutoHide | TopbarMode::Hidden => {
                    container(text("")).height(Length::Fixed(0.0)).into()
                }
            };

            let window_stage = self.view_multiwindow_stage(p);

            let dock_pos = self.sys_settings.dock_position;
            let dock_is_panel = self.sys_settings.dock_style == DockStyle::Panel;
            let dock_reserved = self.sys_settings.dock_hide_mode == DockHideMode::AlwaysVisible;
            let dock_thickness = self.dock_reserved_thickness();

            let dock_scale = if desk_vis >= 0.99 {
                1.0
            } else {
                0.58 + 0.42 * desk_vis
            };

            let build_dock_strip = |vis_factor: f32| -> Element<'_, Message> {
                let s = (0.58 + 0.42 * vis_factor.clamp(0.0, 1.0)) * dock_scale;
                let margin = if dock_is_panel {
                    0.0
                } else {
                    (12.0 * vis_factor).max(0.0)
                };
                let inner: Element<'_, Message> = if vis_factor > 0.12 && desk_vis > 0.16 {
                    self.view_floating_dock(p, s, vis_factor)
                } else {
                    container(text("")).into()
                };
                match dock_pos {
                    DockPosition::Bottom => container(inner)
                        .width(Length::Fill)
                        .height(Length::Fixed(dock_thickness))
                        .align_x(Alignment::Center)
                        .align_y(Alignment::End)
                        .padding(Padding {
                            top: 0.0,
                            right: 0.0,
                            bottom: margin,
                            left: 0.0,
                        })
                        .into(),
                    DockPosition::Left => container(inner)
                        .width(Length::Fixed(dock_thickness))
                        .height(Length::Fill)
                        .align_x(Alignment::Start)
                        .align_y(Alignment::Center)
                        .padding(Padding {
                            top: 0.0,
                            right: 0.0,
                            bottom: 0.0,
                            left: margin,
                        })
                        .into(),
                    DockPosition::Right => container(inner)
                        .width(Length::Fixed(dock_thickness))
                        .height(Length::Fill)
                        .align_x(Alignment::End)
                        .align_y(Alignment::Center)
                        .padding(Padding {
                            top: 0.0,
                            right: margin,
                            bottom: 0.0,
                            left: 0.0,
                        })
                        .into(),
                }
            };

            let main_layout: Element<'_, Message> = if dock_reserved {
                let dock_bar = build_dock_strip(desk_vis);
                match dock_pos {
                    DockPosition::Bottom => column![topbar_reserved, window_stage, dock_bar]
                        .width(Length::Fill)
                        .height(Length::Fill)
                        .into(),
                    DockPosition::Left => column![
                        topbar_reserved,
                        row![dock_bar, window_stage]
                            .width(Length::Fill)
                            .height(Length::Fill),
                    ]
                    .width(Length::Fill)
                    .height(Length::Fill)
                    .into(),
                    DockPosition::Right => column![
                        topbar_reserved,
                        row![window_stage, dock_bar]
                            .width(Length::Fill)
                            .height(Length::Fill),
                    ]
                    .width(Length::Fill)
                    .height(Length::Fill)
                    .into(),
                }
            } else {
                column![topbar_reserved, window_stage]
                    .width(Length::Fill)
                    .height(Length::Fill)
                    .into()
            };

            layers.push(main_layout);

            // AutoHide Topbar overlay layer (slides smoothly over windows without shifting layout)
            if self.sys_settings.topbar_mode == TopbarMode::AutoHide
                && self.topbar_reveal > 0.02
                && desk_vis > 0.25
            {
                let rev = ease_out(self.topbar_reveal);
                layers.push(
                    container(self.view_gnome_topbar(p, rev))
                        .width(Length::Fill)
                        .height(Length::Fill)
                        .align_y(Alignment::Start)
                        .into(),
                );
            }

            // AutoHide / IntelliHide Dock overlay layer (slides smoothly over desktop edge)
            if !dock_reserved && self.dock_reveal > 0.02 && desk_vis > 0.25 {
                let rev = ease_out(self.dock_reveal);
                let dock_overlay_inner = build_dock_strip(rev);
                let positioned_overlay: Element<'_, Message> = match dock_pos {
                    DockPosition::Bottom => container(dock_overlay_inner)
                        .width(Length::Fill)
                        .height(Length::Fill)
                        .align_y(Alignment::End)
                        .into(),
                    DockPosition::Left => container(dock_overlay_inner)
                        .width(Length::Fill)
                        .height(Length::Fill)
                        .align_x(Alignment::Start)
                        .into(),
                    DockPosition::Right => container(dock_overlay_inner)
                        .width(Length::Fill)
                        .height(Length::Fill)
                        .align_x(Alignment::End)
                        .into(),
                };
                layers.push(positioned_overlay);
            }

            if transitioning {
                let veil_a = (1.0 - desk_vis) * if self.dark_mode { 0.56 } else { 0.34 };
                let veil_col = if self.dark_mode {
                    Color::from_rgba(0.02, 0.04, 0.10, veil_a)
                } else {
                    Color::from_rgba(0.08, 0.14, 0.28, veil_a)
                };
                layers.push(
                    container(text(""))
                        .width(Length::Fill)
                        .height(Length::Fill)
                        .style(move |_| container::Style {
                            background: Some(Background::Color(veil_col)),
                            ..Default::default()
                        })
                        .into(),
                );
            }

            if !self.locked && lp < 0.05 {
                if let Some(ref cm) = self.context_menu {
                    layers.push(self.view_context_menu_overlay(p, cm));
                }
                if self.launcher_open {
                    layers.push(self.view_launcher_overlay(p));
                }
                if self.calendar_open {
                    layers.push(self.view_calendar_overlay(p));
                }
                if self.control_center_open {
                    layers.push(self.view_control_center_overlay(p));
                }
                if let Some((ref title, ref body)) = self.toast {
                    layers.push(self.view_toast_overlay(p, title, body));
                }
            }
        }

        // Lock Screen layer: smoothly morphs in/out with vertical glide & alpha choreography
        if lock_ui > 0.01 {
            layers.push(self.view_lock_screen(p, lock_ui));
        }

        stack(layers)
            .width(Length::Fill)
            .height(Length::Fill)
            .into()
    }

    fn view_lock_screen(&self, p: GlassPalette, vis: f32) -> Element<'_, Message> {
        let v = vis.clamp(0.0, 1.0);
        let fade = move |c: Color| Color::from_rgba(c.r, c.g, c.b, (c.a * v).clamp(0.0, 1.0));

        let bat_text = match &self.hw.battery {
            Some(b) => format!(
                "Заряд: {}%{}",
                b.percent,
                if b.charging { " (заряжается)" } else { "" }
            ),
            None => "Питание от сети".to_string(),
        };

        let avatar_sz = 54.0 + 34.0 * v;
        let ring_col = fade(Color::from_rgba8(255, 255, 255, 0.42));
        let mut card_col = column![
            container(icons::user_avatar(self.sys_settings.avatar_id, avatar_sz))
                .padding(3)
                .style(move |_| container::Style {
                    border: Border {
                        color: ring_col,
                        width: 2.0,
                        radius: 999.0.into(),
                    },
                    ..Default::default()
                }),
            text(self.user_name.clone()).size(21).color(fade(p.text_primary)),
            text(format!("{} • WiLi OS 0.5 • {bat_text}", self.sys_report.hostname))
                .size(11.5)
                .color(fade(p.text_muted)),
        ]
        .spacing(10)
        .align_x(Alignment::Center)
        .padding([24, 38]);

        if self.sys_settings.has_password() {
            card_col = card_col.push(
                text_input("Введите пароль…", &self.lock_password_input)
                    .on_input(Message::LockPasswordChanged)
                    .on_submit(Message::UnlockScreen)
                    .secure(true)
                    .padding([9, 14])
                    .size(13.5)
                    .style(glass_input_style(p))
                    .width(Length::Fixed(240.0)),
            );
            if let Some(ref err) = self.lock_error {
                card_col = card_col.push(
                    text(err)
                        .size(11.5)
                        .color(fade(Color::from_rgb8(248, 113, 113))),
                );
            }
        }

        let btn_bg = fade(p.accent);
        let btn_bg_hover = fade(p.accent_soft);
        let btn_text = fade(Color::WHITE);
        card_col = card_col.push(
            button(text("Войти в WiLi OS").size(14).color(btn_text))
                .padding([10, 30])
                .style(move |_theme: &Theme, status| {
                    let bg = match status {
                        button::Status::Hovered | button::Status::Pressed => btn_bg_hover,
                        _ => btn_bg,
                    };
                    button::Style {
                        background: Some(Background::Color(bg)),
                        text_color: btn_text,
                        border: Border {
                            radius: 999.0.into(),
                            ..Default::default()
                        },
                        ..Default::default()
                    }
                })
                .on_press(Message::UnlockScreen),
        );

        let card_bg = Color::from_rgba(
            p.popover_bg.r,
            p.popover_bg.g,
            p.popover_bg.b,
            (0.84 * v).clamp(0.0, 1.0),
        );
        let card_border = fade(p.border_strong);
        let card = container(card_col).style(move |_| container::Style {
            background: Some(Background::Color(card_bg)),
            text_color: Some(fade(p.text_primary)),
            border: Border {
                color: card_border,
                width: 1.0,
                radius: 20.0.into(),
            },
            ..Default::default()
        });

        // Wrong-password spring horizontal shake (non-negative padding on left/right)
        let shake_px = if self.lock_shake > 0.01 {
            (self.lock_shake * 28.0).sin() * self.lock_shake * 16.0
        } else {
            0.0
        };
        let shaken_card = container(card).padding(Padding {
            top: 0.0,
            right: (-shake_px).max(0.0),
            bottom: 0.0,
            left: shake_px.max(0.0),
        });

        // Smooth vertical choreography: rises up on lock, lifts smoothly upward on unlock
        let (top_glide, bot_glide) = if self.locked {
            ((1.0 - v) * 60.0, 0.0)
        } else {
            (0.0, (1.0 - v) * 68.0)
        };

        let scrim_a = v * if p.dark { 0.28 } else { 0.22 };
        let scrim_col = Color::from_rgba(0.01, 0.03, 0.09, scrim_a);

        container(
            column![
                container(text("")).height(Length::Fixed(top_glide)),
                text(&self.lock_clock).size(84).color(fade(Color::WHITE)),
                text(&self.lock_date)
                    .size(20)
                    .color(fade(Color::from_rgba8(241, 245, 249, 0.90))),
                container(text("")).height(26),
                shaken_card,
                container(text("")).height(Length::Fixed(bot_glide)),
            ]
            .spacing(6)
            .align_x(Alignment::Center),
        )
        .width(Length::Fill)
        .height(Length::Fill)
        .center_x(Length::Fill)
        .center_y(Length::Fill)
        .style(move |_| container::Style {
            background: Some(Background::Color(scrim_col)),
            ..Default::default()
        })
        .into()
    }

    fn view_multiwindow_stage(&self, p: GlassPalette) -> Element<'_, Message> {
        let visible_windows: Vec<&WindowInstance> = self
            .windows
            .iter()
            .filter(|w| !w.minimized && w.workspace == self.current_workspace)
            .collect();

        let in_overview = self.overview_t > 0.001;
        let ov = smootherstep(self.overview_t.clamp(0.0, 1.0));
        if visible_windows.is_empty() && !in_overview {
            return self.view_clean_desktop(p);
        }

        let focused_kind = visible_windows.last().map(|w| w.kind);
        let mut stack_layers: Vec<Element<'_, Message>> = Vec::with_capacity(visible_windows.len() + 1);
        if in_overview {
            stack_layers.push(self.view_overview_chrome(p, ov, visible_windows.is_empty()));
        }

        // Overview grid (absolute screen coordinates).
        let (vw, vh) = self.viewport;
        let tb = self.sys_settings.topbar_height as f32;
        let grid_top = tb + 168.0;
        let grid_bottom = (vh - self.dock_reserved_thickness() - 12.0).max(grid_top + 160.0);
        let grid_left = 56.0;
        let grid_right = vw - 56.0;
        let n = visible_windows.len().max(1);
        let cols = match n {
            1 => 1,
            2..=4 => 2,
            5 | 6 => 3,
            _ => (n as f32).sqrt().ceil() as usize,
        };
        let rows = n.div_ceil(cols);
        let cell_w = (grid_right - grid_left) / cols as f32;
        let cell_h = (grid_bottom - grid_top) / rows as f32;

        for (idx, win) in visible_windows.into_iter().enumerate() {
            let focused = Some(win.kind) == focused_kind;
            let content = match win.kind {
                WindowKind::Explorer => self.view_explorer_window(p, win, focused),
                WindowKind::Store => self.view_store_window(p, win, focused),
                WindowKind::Terminal => self.view_terminal_window(p, win, focused),
                WindowKind::TaskManager => self.view_task_manager_window(p, win, focused),
                WindowKind::RunDialog => self.view_run_dialog_window(p, win, focused),
                WindowKind::Settings => self.view_settings_window(p, win, focused),
            };

            let clickable: Element<'_, Message> = if in_overview {
                // Scale the live window into its grid cell; clicks pick it.
                let (ew, eh) = self.estimated_window_size(win);
                let row_i = idx / cols;
                let col_i = idx % cols;
                let in_row = if row_i + 1 == rows { n - row_i * cols } else { cols };
                let row_off = (cols - in_row) as f32 * cell_w * 0.5;
                let tcx = grid_left + row_off + cell_w * (col_i as f32 + 0.5);
                let tcy = grid_top + cell_h * (row_i as f32 + 0.5);
                let target = ((cell_w - 40.0) / ew).min((cell_h - 40.0) / eh).min(1.0);
                let scale = 1.0 + (target - 1.0) * ov;
                let hovered = self.overview_hover == Some(win.kind);
                let accent = p.accent;
                let kind = win.kind;
                let picker = mouse_area(
                    container(text(""))
                        .width(Length::Fill)
                        .height(Length::Fill)
                        .style(move |_| container::Style {
                            border: Border {
                                color: if hovered {
                                    Color { a: 0.95, ..accent }
                                } else {
                                    Color::TRANSPARENT
                                },
                                width: if hovered { 4.0 } else { 0.0 },
                                radius: 14.0.into(),
                            },
                            ..Default::default()
                        }),
                )
                .on_press(Message::OverviewPick(kind))
                .on_enter(Message::OverviewHover(Some(kind)))
                .on_exit(Message::OverviewHover(None));
                iced::widget::float(stack![content, picker])
                    .scale(scale)
                    .translate(move |b, _| {
                        let v = iced::Vector::new(
                            (tcx - (b.x + b.width / 2.0)) * ov,
                            (tcy - (b.y + b.height / 2.0)) * ov,
                        );
                        // `float` only transforms when the offset is non-zero.
                        if v == iced::Vector::ZERO { iced::Vector::new(0.001, 0.0) } else { v }
                    })
                    .into()
            } else {
                mouse_area(content).on_press(Message::FocusWindow(win.kind)).into()
            };

            let half_pad = (self.viewport.0 * 0.5 + 6.0).max(320.0);
            let positioned: Element<'_, Message> = match win.snap {
                SnapMode::Maximized => container(clickable)
                    .width(Length::Fill)
                    .height(Length::Fill)
                    .padding(Padding::from([8, 12]))
                    .into(),
                SnapMode::LeftHalf => container(clickable)
                    .width(Length::Fill)
                    .height(Length::Fill)
                    .padding(Padding {
                        top: 10.0,
                        left: 12.0,
                        right: half_pad,
                        bottom: 8.0,
                    })
                    .into(),
                SnapMode::RightHalf => container(clickable)
                    .width(Length::Fill)
                    .height(Length::Fill)
                    .padding(Padding {
                        top: 10.0,
                        left: half_pad,
                        right: 12.0,
                        bottom: 8.0,
                    })
                    .into(),
                SnapMode::Floating => container(clickable)
                    .width(Length::Fill)
                    .height(Length::Fill)
                    .padding(Padding {
                        top: win.y.max(0.0),
                        left: win.x.max(0.0),
                        right: 0.0,
                        bottom: 0.0,
                    })
                    .into(),
            };

            stack_layers.push(positioned);
        }

        stack(stack_layers)
            .width(Length::Fill)
            .height(Length::Fill)
            .into()
    }

    /// Approximate on-screen size of a window (for overview scaling and desktop thumbnails).
    fn estimated_window_size(&self, win: &WindowInstance) -> (f32, f32) {
        let (vw, vh) = self.viewport;
        let full_h = (vh - self.sys_settings.topbar_height as f32 - self.dock_reserved_thickness()).max(300.0);
        match win.snap {
            SnapMode::Floating => (win.width.max(200.0), win.height.max(150.0)),
            SnapMode::Maximized => ((vw - 24.0).max(300.0), full_h - 16.0),
            SnapMode::LeftHalf | SnapMode::RightHalf => ((vw * 0.5 - 18.0).max(200.0), full_h - 18.0),
        }
    }

    /// Dimmed backdrop with desktop thumbnails shown behind the overview grid.
    fn view_overview_chrome(&self, p: GlassPalette, ov: f32, empty: bool) -> Element<'_, Message> {
        let (vw, vh) = self.viewport;
        let tw = 176.0_f32;
        let th = (tw * vh / vw.max(1.0)).clamp(80.0, 130.0);
        let k = tw / vw.max(1.0);
        let mut strip = row![].spacing(18).align_y(Alignment::Start);
        for ws in 0..WORKSPACES {
            let active = ws == self.current_workspace;
            let mut minis: Vec<Element<'_, Message>> = vec![container(text(""))
                .width(Length::Fixed(tw))
                .height(Length::Fixed(th))
                .into()];
            for w in self.windows.iter().filter(|w| w.workspace == ws && !w.minimized) {
                let (ew, eh) = self.estimated_window_size(w);
                let (x, y) = match w.snap {
                    SnapMode::Floating => (w.x, w.y),
                    SnapMode::RightHalf => (vw * 0.5 + 6.0, 40.0),
                    _ => (12.0, 40.0),
                };
                let accent = p.accent;
                minis.push(
                    container(
                        container(text(""))
                            .width(Length::Fixed((ew * k).max(10.0)))
                            .height(Length::Fixed((eh * k).max(8.0)))
                            .style(move |_| container::Style {
                                background: Some(Background::Color(Color::from_rgba(0.12, 0.15, 0.22, 0.92 * ov))),
                                border: Border {
                                    color: Color { a: 0.55 * ov, ..accent },
                                    width: 1.0,
                                    radius: 3.0.into(),
                                },
                                ..Default::default()
                            }),
                    )
                    .padding(Padding {
                        top: (y * k).max(2.0),
                        left: (x * k).max(2.0),
                        right: 0.0,
                        bottom: 0.0,
                    })
                    .into(),
                );
            }
            let accent = p.accent;
            let thumb = container(stack(minis))
                .width(Length::Fixed(tw))
                .height(Length::Fixed(th))
                .clip(true)
                .style(move |_| container::Style {
                    background: Some(Background::Color(Color::from_rgba(1.0, 1.0, 1.0, 0.08 * ov))),
                    border: Border {
                        color: if active {
                            Color { a: ov, ..accent }
                        } else {
                            Color::from_rgba(1.0, 1.0, 1.0, 0.22 * ov)
                        },
                        width: if active { 3.0 } else { 1.0 },
                        radius: 10.0.into(),
                    },
                    ..Default::default()
                });
            strip = strip.push(
                button(
                    column![
                        thumb,
                        text(format!("Рабочий стол {}", ws + 1))
                            .size(12)
                            .color(Color::from_rgba(1.0, 1.0, 1.0, (if active { 0.95 } else { 0.7 }) * ov)),
                    ]
                    .spacing(6)
                    .align_x(Alignment::Center),
                )
                .padding(0)
                .style(|_, _| button::Style::default())
                .on_press(Message::SwitchWorkspace(ws)),
            );
        }
        let hint = text(if empty {
            "На этом рабочем столе нет открытых окон"
        } else {
            "Выберите окно · Esc или Super — закрыть"
        })
        .size(13)
        .color(Color::from_rgba(1.0, 1.0, 1.0, 0.75 * ov));
        let body = column![
            container(strip).width(Length::Fill).center_x(Length::Fill).padding(Padding {
                top: 14.0,
                right: 0.0,
                bottom: 0.0,
                left: 0.0,
            }),
            container(hint)
                .width(Length::Fill)
                .height(if empty { Length::Fill } else { Length::Shrink })
                .center_x(Length::Fill)
                .center_y(if empty { Length::Fill } else { Length::Shrink }),
        ]
        .spacing(10);
        mouse_area(
            container(body)
                .width(Length::Fill)
                .height(Length::Fill)
                .style(move |_| container::Style {
                    background: Some(Background::Color(Color::from_rgba(0.02, 0.04, 0.10, 0.42 * ov))),
                    ..Default::default()
                }),
        )
        .on_press(Message::ToggleOverview)
        .into()
    }

    fn dock_reserved_thickness(&self) -> f32 {
        let base = self.sys_settings.dock_icon_size.clamp(32.0, 64.0);
        let boost = if self.sys_settings.dock_magnification {
            self.sys_settings.dock_magnification_boost.clamp(6.0, 22.0)
        } else {
            0.0
        };
        if self.sys_settings.dock_style == DockStyle::Panel {
            (base + boost * 0.45 + 24.0).clamp(58.0, 108.0)
        } else {
            (base + boost + 40.0).clamp(80.0, 126.0)
        }
    }

    fn view_workspace_pills(&self, p: GlassPalette) -> Element<'_, Message> {
        let mut ws_row = row![].spacing(4).align_y(Alignment::Center);
        for ws in 0..WORKSPACES {
            let active = ws == self.current_workspace;
            let has_windows = self.windows.iter().any(|w| w.workspace == ws && !w.minimized);
            let pill_w = if active { 20.0 } else { 8.0 };
            let pill_color = if active {
                p.text_primary
            } else if has_windows {
                p.accent_soft
            } else {
                p.text_muted
            };
            ws_row = ws_row.push(
                button(
                    container(text(""))
                        .width(Length::Fixed(pill_w))
                        .height(Length::Fixed(6.0))
                        .style(move |_| container::Style {
                            background: Some(Background::Color(pill_color)),
                            border: Border {
                                radius: 999.0.into(),
                                ..Default::default()
                            },
                            ..Default::default()
                        }),
                )
                .padding([6, 4])
                .style(topbar_pill_button(p, false))
                .on_press(Message::SwitchWorkspace(ws)),
            );
        }
        ws_row.into()
    }

    fn view_clock_pill(&self, p: GlassPalette) -> Element<'_, Message> {
        let mut clock_row = row![text(&self.clock_label).size(13).color(p.text_primary)]
            .spacing(7)
            .align_y(Alignment::Center);
        if !self.notifications.is_empty() {
            clock_row = clock_row.push(
                container(text(""))
                    .width(6)
                    .height(6)
                    .style(move |_| container::Style {
                        background: Some(Background::Color(p.accent_soft)),
                        border: Border {
                            radius: 999.0.into(),
                            ..Default::default()
                        },
                        ..Default::default()
                    }),
            );
        }

        button(clock_row)
            .padding([4, 14])
            .style(topbar_pill_button(p, self.calendar_open))
            .on_press(Message::ToggleCalendar)
            .into()
    }

    fn view_tray_pill(&self, p: GlassPalette) -> Element<'_, Message> {
        let mut tray = row![].spacing(9).align_y(Alignment::Center);

        if self.sys_settings.topbar_show_layout {
            tray = tray.push(
                text(self.layout_short_label())
                    .size(12)
                    .color(p.text_secondary),
            );
        }
        tray = tray
            .push(icons::ic_wifi(14.0, p.text_primary))
            .push(icons::ic_volume(
                14.0,
                if self.hw.muted { p.text_muted } else { p.text_primary },
            ));

        if let Some(ref bat) = self.hw.battery {
            let bat_col = if bat.charging { p.ok } else { p.text_primary };
            let mut bat_row = row![icons::ic_battery(15.0, bat_col)]
                .spacing(4)
                .align_y(Alignment::Center);
            if self.sys_settings.topbar_show_battery_pct {
                bat_row = bat_row.push(text(format!("{}%", bat.percent)).size(11).color(bat_col));
            }
            tray = tray.push(bat_row);
        }

        tray = tray.push(icons::ic_power(14.0, p.text_primary));

        button(tray.padding([1, 6]))
            .padding([4, 8])
            .style(topbar_pill_button(p, self.control_center_open))
            .on_press(Message::ToggleControlCenter)
            .into()
    }

    /// Customizable WiLi OS Top Bar (solid edge-flush or floating capsule, adjustable height,
    /// opacity, clock position, workspace pills, active window title, battery %, and layout).
    fn view_gnome_topbar(&self, p: GlassPalette, vis: f32) -> Element<'_, Message> {
        let v = vis.clamp(0.0, 1.0);
        let tb_h = (self.sys_settings.topbar_height as f32).clamp(28.0, 42.0);
        let op = (self.sys_settings.topbar_opacity.clamp(0.25, 1.0) * v).clamp(0.0, 1.0);
        let floating = self.sys_settings.topbar_floating;

        let mut left_group = row![].spacing(10).align_y(Alignment::Center);
        if self.sys_settings.topbar_clock_pos == TopbarClockPos::Left {
            left_group = left_group.push(self.view_clock_pill(p));
        }
        if self.sys_settings.topbar_show_workspaces {
            left_group = left_group.push(self.view_workspace_pills(p));
        }
        if self.sys_settings.topbar_show_app_title {
            left_group = left_group.push(
                text(self.active_app_title())
                    .size(13)
                    .color(p.text_primary),
            );
        }

        let center_el: Element<'_, Message> =
            if self.sys_settings.topbar_clock_pos == TopbarClockPos::Center {
                self.view_clock_pill(p)
            } else {
                text("").into()
            };

        let mut right_group = row![].spacing(8).align_y(Alignment::Center);
        if self.sys_settings.topbar_clock_pos == TopbarClockPos::Right {
            right_group = right_group.push(self.view_clock_pill(p));
        }
        right_group = right_group.push(self.view_tray_pill(p));

        let bg_col = Color::from_rgba(p.topbar_bg.r, p.topbar_bg.g, p.topbar_bg.b, op);
        let border_col = Color::from_rgba(
            p.topbar_border.r,
            p.topbar_border.g,
            p.topbar_border.b,
            (if floating { 0.22 } else { p.topbar_border.a }) * v,
        );
        let radius = if floating { 14.0 } else { 0.0 };

        let bar = container(
            row![
                container(left_group).width(Length::FillPortion(4)),
                container(center_el)
                    .width(Length::FillPortion(4))
                    .center_x(Length::Fill),
                container(right_group)
                    .width(Length::FillPortion(4))
                    .align_x(Alignment::End),
            ]
            .align_y(Alignment::Center)
            .padding([0, 12]),
        )
        .width(Length::Fill)
        .height(Length::Fixed(tb_h))
        .style(move |_| container::Style {
            background: Some(Background::Color(bg_col)),
            text_color: Some(p.text_primary),
            border: Border {
                color: border_col,
                width: 1.0,
                radius: radius.into(),
            },
            ..Default::default()
        });

        if floating {
            container(bar)
                .width(Length::Fill)
                .padding(Padding {
                    top: 6.0,
                    right: 12.0,
                    bottom: 6.0,
                    left: 12.0,
                })
                .into()
        } else {
            bar.into()
        }
    }

    fn view_floating_dock(&self, p: GlassPalette, scale: f32, vis: f32) -> Element<'_, Message> {
        let s = scale.clamp(0.45, 1.0);
        let v = vis.clamp(0.0, 1.0);
        let pos = self.sys_settings.dock_position;
        let is_vertical = pos.is_vertical();
        let is_panel = self.sys_settings.dock_style == DockStyle::Panel;
        let show_ind = self.sys_settings.dock_show_indicators;
        let base_sz = self.sys_settings.dock_icon_size.clamp(32.0, 64.0);

        let mut slot_elements: Vec<Element<'_, Message>> = vec![
            dock_slot(
                p,
                0,
                icons::app_launcher(self.dock_scales[0] * s).into(),
                self.launcher_open,
                self.launcher_open,
                show_ind,
                pos,
                Message::ToggleLauncher,
            ),
            dock_slot(
                p,
                1,
                icons::app_explorer(self.dock_scales[1] * s).into(),
                self.is_window_open_here(WindowKind::Explorer),
                self.is_window_focused(WindowKind::Explorer),
                show_ind,
                pos,
                Message::OpenOrFocusWindow(WindowKind::Explorer),
            ),
            dock_slot(
                p,
                2,
                icons::app_store(self.dock_scales[2] * s).into(),
                self.is_window_open_here(WindowKind::Store),
                self.is_window_focused(WindowKind::Store),
                show_ind,
                pos,
                Message::OpenOrFocusWindow(WindowKind::Store),
            ),
            dock_slot(
                p,
                3,
                icons::app_terminal(self.dock_scales[3] * s).into(),
                self.is_window_open_here(WindowKind::Terminal),
                self.is_window_focused(WindowKind::Terminal),
                show_ind,
                pos,
                Message::OpenOrFocusWindow(WindowKind::Terminal),
            ),
            dock_slot(
                p,
                4,
                icons::app_monitor(self.dock_scales[4] * s).into(),
                self.is_window_open_here(WindowKind::TaskManager),
                self.is_window_focused(WindowKind::TaskManager),
                show_ind,
                pos,
                Message::OpenOrFocusWindow(WindowKind::TaskManager),
            ),
            dock_slot(
                p,
                5,
                icons::app_settings(self.dock_scales[5] * s).into(),
                self.is_window_open_here(WindowKind::Settings),
                self.is_window_focused(WindowKind::Settings),
                show_ind,
                pos,
                Message::OpenOrFocusWindow(WindowKind::Settings),
            ),
        ];

        if self.sys_settings.dock_show_pinned && !self.pinned_exes.is_empty() {
            let div: Element<'_, Message> = if is_vertical {
                container(
                    container(text(""))
                        .width(Length::Fixed((base_sz * 0.72 * s).max(20.0)))
                        .height(Length::Fixed(1.0))
                        .style(divider_v(p)),
                )
                .padding(Padding {
                    top: 2.0,
                    right: 4.0,
                    bottom: 2.0,
                    left: 8.0,
                })
                .into()
            } else {
                container(
                    container(text(""))
                        .width(Length::Fixed(1.0))
                        .height(Length::Fixed((base_sz * 0.74 * s).max(22.0)))
                        .style(divider_v(p)),
                )
                .padding(Padding {
                    top: 0.0,
                    right: 2.0,
                    bottom: 12.0,
                    left: 2.0,
                })
                .into()
            };
            slot_elements.push(div);

            for (idx, exe) in self.pinned_exes.iter().take(3).enumerate() {
                let slot = 6 + idx;
                let sz = self.dock_scales.get(slot).copied().unwrap_or(base_sz) * s;
                let icon_el: Element<'_, Message> = if let Some(ref handle) = exe.icon_handle {
                    image(handle.clone())
                        .width(Length::Fixed(sz))
                        .height(Length::Fixed(sz))
                        .into()
                } else {
                    icons::file_generic(sz).into()
                };
                slot_elements.push(dock_slot(
                    p,
                    slot,
                    icon_el,
                    false,
                    false,
                    show_ind,
                    pos,
                    Message::LaunchWindowsTarget(exe.win_path.clone()),
                ));
            }
        }

        let icons_bar: Element<'_, Message> = if is_vertical {
            let align_x = if pos == DockPosition::Left {
                Alignment::Start
            } else {
                Alignment::End
            };
            let mut col = column![].spacing(6).align_x(align_x);
            for el in slot_elements {
                col = col.push(el);
            }
            col.into()
        } else {
            let mut r = row![].spacing(6).align_y(Alignment::End);
            for el in slot_elements {
                r = r.push(el);
            }
            r.into()
        };

        let op = (self.sys_settings.dock_opacity.clamp(0.35, 1.0) * v).clamp(0.0, 1.0);
        let bg_col = Color::from_rgba(p.dock_bg.r, p.dock_bg.g, p.dock_bg.b, op);
        let border_col = Color::from_rgba(
            p.dock_border.r,
            p.dock_border.g,
            p.dock_border.b,
            p.dock_border.a * v,
        );
        let radius = if is_panel { 0.0 } else { 22.0 };
        let border_w = if is_panel { 1.0 } else { 1.5 };

        let surface_style = move |_: &Theme| container::Style {
            background: Some(Background::Color(bg_col)),
            text_color: Some(p.text_primary),
            border: Border {
                color: border_col,
                width: border_w,
                radius: radius.into(),
            },
            shadow: iced::Shadow::default(),
            snap: false,
        };

        if is_panel {
            if is_vertical {
                container(icons_bar)
                    .padding([12, 7])
                    .height(Length::Fill)
                    .align_y(Alignment::Center)
                    .style(surface_style)
                    .into()
            } else if self.sys_settings.topbar_mode == TopbarMode::Hidden {
                // Full single-panel taskbar mode when Topbar is Hidden + Dock is Bottom Panel!
                let left_ws = self.view_workspace_pills(p);
                let right_cluster = row![self.view_clock_pill(p), self.view_tray_pill(p)]
                    .spacing(6)
                    .align_y(Alignment::Center);
                container(
                    row![
                        container(left_ws)
                            .width(Length::FillPortion(3))
                            .align_x(Alignment::Start),
                        container(icons_bar)
                            .width(Length::FillPortion(6))
                            .center_x(Length::Fill),
                        container(right_cluster)
                            .width(Length::FillPortion(3))
                            .align_x(Alignment::End),
                    ]
                    .align_y(Alignment::Center)
                    .padding([6, 14]),
                )
                .width(Length::Fill)
                .style(surface_style)
                .into()
            } else {
                container(icons_bar)
                    .padding([6, 16])
                    .width(Length::Fill)
                    .center_x(Length::Fill)
                    .style(surface_style)
                    .into()
            }
        } else if is_vertical {
            container(icons_bar)
                .padding([12, 7])
                .style(surface_style)
                .into()
        } else {
            container(icons_bar)
                .padding([7, 12])
                .style(surface_style)
                .into()
        }
    }

    fn view_clean_desktop(&self, p: GlassPalette) -> Element<'_, Message> {
        let mut tiles = column![].spacing(8);
        for exe in &self.pinned_exes {
            let icon_el: Element<'_, Message> = if let Some(ref handle) = exe.icon_handle {
                image(handle.clone()).width(54).height(54).into()
            } else {
                icons::file_generic(54.0).into()
            };
            tiles = tiles.push(
                button(
                    column![
                        icon_el,
                        text(truncate_label(&exe.name, 16))
                            .size(12)
                            .color(p.text_primary),
                    ]
                    .spacing(6)
                    .align_x(Alignment::Center)
                    .width(Length::Fixed(108.0)),
                )
                .padding(10)
                .style(dock_item_button(p, false))
                .on_press(Message::LaunchWindowsTarget(exe.win_path.clone())),
            );
        }

        let _ = p;
        container(column![tiles].padding(Padding {
            top: 56.0,
            right: 0.0,
            bottom: 0.0,
            left: 24.0,
        }))
        .width(Length::Fill)
        .height(Length::Fill)
        .into()
    }

    /// Draggable headerbar with macOS traffic lights + Windows Snap Left/Right pills!
    fn view_draggable_headerbar<'a>(
        &'a self,
        p: GlassPalette,
        win: &WindowInstance,
        left_extra: Element<'a, Message>,
        center: Element<'a, Message>,
        right: Element<'a, Message>,
    ) -> Element<'a, Message> {
        let kind = win.kind;
        let traffic_lights = row![
            button(text(""))
                .width(12)
                .height(12)
                .style(traffic_light_button(Color::from_rgb8(255, 95, 87)))
                .on_press(Message::CloseWindow(kind)),
            button(text(""))
                .width(12)
                .height(12)
                .style(traffic_light_button(Color::from_rgb8(254, 188, 46)))
                .on_press(Message::MinimizeWindow(kind)),
            button(text(""))
                .width(12)
                .height(12)
                .style(traffic_light_button(Color::from_rgb8(40, 200, 64)))
                .on_press(Message::SetWindowSnap(kind, SnapMode::Maximized)),
        ]
        .spacing(8)
        .align_y(Alignment::Center);

        let snap_btns = row![
            button(icons::ic_snap_left(
                14.0,
                if win.snap == SnapMode::LeftHalf {
                    p.accent_soft
                } else {
                    p.text_muted
                }
            ))
            .padding([5, 6])
            .style(topbar_pill_button(p, win.snap == SnapMode::LeftHalf))
            .on_press(Message::SetWindowSnap(kind, SnapMode::LeftHalf)),
            button(icons::ic_snap_right(
                14.0,
                if win.snap == SnapMode::RightHalf {
                    p.accent_soft
                } else {
                    p.text_muted
                }
            ))
            .padding([5, 6])
            .style(topbar_pill_button(p, win.snap == SnapMode::RightHalf))
            .on_press(Message::SetWindowSnap(kind, SnapMode::RightHalf)),
        ]
        .spacing(2);

        let bar = container(
            row![
                traffic_lights,
                left_extra,
                container(center)
                    .width(Length::Fill)
                    .center_x(Length::Fill),
                right,
                snap_btns,
            ]
            .spacing(10)
            .align_y(Alignment::Center)
            .padding([0, 14]),
        )
        .width(Length::Fill)
        .center_y(Length::Fixed(44.0))
        .style(headerbar_style(p));

        mouse_area(bar)
            .on_press(Message::StartWindowDrag(kind))
            .into()
    }

    fn wrap_resizable_window<'a>(
        &'a self,
        p: GlassPalette,
        win: &WindowInstance,
        focused: bool,
        inner: Element<'a, Message>,
    ) -> Element<'a, Message> {
        let (w, h) = match win.snap {
            SnapMode::Floating => (Length::Fixed(win.width), Length::Fixed(win.height)),
            _ => (Length::Fill, Length::Fill),
        };

        let content: Element<'a, Message> = if win.snap == SnapMode::Floating {
            let grip = container(
                mouse_area(
                    container(text("◢").size(10).color(p.text_muted))
                        .padding([2, 5]),
                )
                .on_press(Message::StartWindowResize(win.kind)),
            )
            .width(Length::Fill)
            .height(Length::Fill)
            .align_x(Alignment::End)
            .align_y(Alignment::End);
            stack![inner, grip].into()
        } else {
            inner
        };

        container(content)
            .width(w)
            .height(h)
            .style(floating_window_focused_style(p, focused))
            .into()
    }

    fn view_explorer_window(
        &self,
        p: GlassPalette,
        win: &WindowInstance,
        focused: bool,
    ) -> Element<'_, Message> {
        // ---- Заголовок окна: вкладки ----
        let mut tab_row = row![].spacing(4).align_y(Alignment::Center);
        for (idx, tab) in self.explorer_tabs.iter().enumerate() {
            let active = idx == self.active_explorer_tab;
            let mut inner = row![text(truncate_label(&tab.title, 18)).size(12)]
                .spacing(6)
                .align_y(Alignment::Center);
            if self.explorer_tabs.len() > 1 {
                inner = inner.push(
                    button(icons::ic_close(10.0, p.text_muted))
                        .padding(2)
                        .style(topbar_pill_button(p, false))
                        .on_press(Message::CloseExplorerTab(idx)),
                );
            }
            tab_row = tab_row.push(
                button(inner)
                    .padding([5, 10])
                    .style(tab_pill_style(p, active))
                    .on_press(Message::SelectExplorerTab(idx)),
            );
        }
        tab_row = tab_row.push(
            button(icons::ic_plus(13.0, p.text_secondary))
                .padding([5, 7])
                .style(topbar_pill_button(p, false))
                .on_press(Message::NewExplorerTab(ExplorerLocation::ThisPc)),
        );

        let header = self.view_draggable_headerbar(
            p,
            win,
            tab_row.into(),
            container(text("")).into(),
            container(text("")).into(),
        );

        // ---- Боковая панель ----
        let cur_loc = &self.active_tab().location;
        let addr = cur_loc.display_address();
        let trash_label = if self.recycle_entries.is_empty() {
            "Корзина".to_string()
        } else {
            format!("Корзина ({})", self.recycle_entries.len())
        };
        let is_at = |sub: &str| addr.eq_ignore_ascii_case(&self.user_dir(sub));

        let mut side = column![
            sidebar_nav_item(
                p,
                icons::ic_computer(15.0, p.text_secondary).into(),
                "Этот компьютер",
                *cur_loc == ExplorerLocation::ThisPc,
                Message::NavigateThisPc,
            ),
            container(text("")).height(6),
            sidebar_nav_item(
                p,
                icons::ic_desktop(15.0, p.text_secondary).into(),
                "Рабочий стол",
                is_at("Desktop"),
                Message::NavigateWindowsPath(self.user_dir("Desktop")),
            ),
            sidebar_nav_item(
                p,
                icons::ic_download(15.0, p.text_secondary).into(),
                "Загрузки",
                is_at("Downloads"),
                Message::NavigateWindowsPath(self.user_dir("Downloads")),
            ),
            sidebar_nav_item(
                p,
                icons::ic_document(15.0, p.text_secondary).into(),
                "Документы",
                is_at("Documents"),
                Message::NavigateWindowsPath(self.user_dir("Documents")),
            ),
            sidebar_nav_item(
                p,
                icons::ic_apps(15.0, p.text_secondary).into(),
                "Программы",
                addr.eq_ignore_ascii_case(r"C:\Program Files"),
                Message::NavigateWindowsPath(r"C:\Program Files".into()),
            ),
            sidebar_nav_item(
                p,
                icons::ic_trash(15.0, p.text_secondary).into(),
                &trash_label,
                *cur_loc == ExplorerLocation::RecycleBin,
                Message::NavigateRecycleBin,
            ),
            container(text("")).height(10),
            text("Диски").size(11).color(p.text_muted),
        ]
        .spacing(2)
        .padding([12, 10])
        .width(Length::Fixed(214.0));

        for drive in &self.drives {
            let label = format!("{} ({}:)", truncate_label(&drive.label, 18), drive.letter);
            let target = drive.mount_point.clone();
            let active = matches!(cur_loc, ExplorerLocation::Directory { linux_path, .. } if *linux_path == target);
            side = side.push(sidebar_nav_item(
                p,
                icons::ic_drive(15.0, p.accent_soft).into(),
                &label,
                active,
                Message::NavigateLinuxDir(target),
            ));
        }

        // ---- Ширина и панель сведений ----
        let effective_w = match win.snap {
            SnapMode::Maximized => 1280.0,
            SnapMode::LeftHalf | SnapMode::RightHalf => 640.0,
            SnapMode::Floating => win.width,
        };
        let in_dir = matches!(self.active_tab().location, ExplorerLocation::Directory { .. });
        let details_item = if self.show_details_pane && in_dir && effective_w >= 900.0 {
            self.active_tab()
                .selected_index
                .and_then(|i| self.active_tab().items.get(i).map(|it| (i, it)))
        } else {
            None
        };
        let content_w = effective_w - 214.0 - 24.0 - if details_item.is_some() { 260.0 } else { 0.0 };

        let main_pane: Element<'_, Message> = match self.active_tab().location {
            ExplorerLocation::ThisPc => self.view_this_pc_cards(p),
            ExplorerLocation::RecycleBin => self.view_recycle_bin_pane(p),
            ExplorerLocation::Directory { .. } => match self.explorer_view {
                ExplorerViewMode::Grid => self.view_directory_grid(p, content_w),
                ExplorerViewMode::List => self.view_directory_list(p),
            },
        };

        let mut center_col = column![self.view_explorer_breadcrumb_bar(p)].spacing(8);
        if in_dir {
            center_col = center_col.push(self.view_explorer_ops_bar(p));
        }
        if self.renaming_index.is_some() {
            center_col = center_col.push(
                container(
                    row![
                        text("Новое имя:").size(12).color(p.text_secondary),
                        text_input("Имя", &self.rename_input)
                            .on_input(Message::RenameInputChanged)
                            .on_submit(Message::CommitRename)
                            .padding([5, 10])
                            .size(13)
                            .style(glass_input_style(p))
                            .width(Length::Fill),
                        button(text("Готово").size(12).color(Color::WHITE))
                            .padding([5, 12])
                            .style(accent_pill_button(p))
                            .on_press(Message::CommitRename),
                        button(text("Отмена").size(12))
                            .padding([5, 10])
                            .style(topbar_pill_button(p, false))
                            .on_press(Message::CancelRename),
                    ]
                    .spacing(8)
                    .align_y(Alignment::Center)
                    .padding([6, 10]),
                )
                .style(card_style(p)),
            );
        }
        center_col = center_col.push(container(main_pane).height(Length::Fill));
        center_col = center_col.push(self.view_explorer_status_bar(p));

        let mut body_row = row![
            container(scrollable(side))
                .height(Length::Fill)
                .style(sidebar_style(p)),
            container(center_col)
                .width(Length::Fill)
                .height(Length::Fill)
                .padding(Padding {
                    top: 10.0,
                    right: 12.0,
                    bottom: 6.0,
                    left: 12.0,
                }),
        ]
        .height(Length::Fill);

        if let Some((idx, item)) = details_item {
            body_row = body_row.push(self.view_inspector_drawer(p, idx, item));
        }

        let inner = column![header, body_row]
            .width(Length::Fill)
            .height(Length::Fill)
            .into();
        self.wrap_resizable_window(p, win, focused, inner)
    }

    /// Панель команд: создание, буфер обмена, переименование, удаление, вид, сведения.
    fn view_explorer_ops_bar(&self, p: GlassPalette) -> Element<'_, Message> {
        let sel = self.active_tab().selected_index;
        let cmd = |icon: Element<'static, Message>, label: &'static str, msg: Option<Message>| {
            let enabled = msg.is_some();
            button(
                row![icon, text(label).size(12).color(if enabled { p.text_primary } else { p.text_muted })]
                    .spacing(6)
                    .align_y(Alignment::Center),
            )
            .padding([5, 9])
            .style(topbar_pill_button(p, false))
            .on_press_maybe(msg)
        };
        let icon_col = |on: bool| if on { p.text_secondary } else { p.text_muted };

        let view_btn = |mode: ExplorerViewMode, icon: Element<'static, Message>| {
            button(icon)
                .padding([5, 7])
                .style(topbar_pill_button(p, self.explorer_view == mode))
                .on_press(Message::SetExplorerView(mode))
        };

        row![
            cmd(
                icons::ic_folder_plus(14.0, p.accent_soft).into(),
                "Новая папка",
                Some(Message::CreateNewFolder)
            ),
            container(text(""))
                .width(Length::Fixed(1.0))
                .height(Length::Fixed(18.0))
                .style(divider_v(p)),
            cmd(
                icons::ic_copy(13.0, icon_col(sel.is_some())).into(),
                "Копировать",
                sel.map(Message::CopyItem)
            ),
            cmd(
                icons::ic_document(13.0, icon_col(sel.is_some())).into(),
                "Вырезать",
                sel.map(Message::CutItem)
            ),
            cmd(
                icons::ic_document(13.0, icon_col(self.file_clipboard.is_some())).into(),
                "Вставить",
                self.file_clipboard.as_ref().map(|_| Message::PasteClipboard)
            ),
            cmd(
                icons::ic_edit(13.0, icon_col(sel.is_some())).into(),
                "Переименовать",
                sel.map(Message::StartRenameItem)
            ),
            cmd(
                icons::ic_trash(
                    13.0,
                    if sel.is_some() { Color::from_rgb8(248, 113, 113) } else { p.text_muted }
                )
                .into(),
                "Удалить",
                sel.map(Message::DeleteItemToTrash)
            ),
            container(text("")).width(Length::Fill),
            view_btn(
                ExplorerViewMode::List,
                icons::ic_list(14.0, p.text_secondary).into()
            ),
            view_btn(
                ExplorerViewMode::Grid,
                icons::ic_grid(14.0, p.text_secondary).into()
            ),
            button(icons::ic_info(14.0, p.text_secondary))
                .padding([5, 7])
                .style(topbar_pill_button(p, self.show_details_pane))
                .on_press(Message::ToggleDetailsPane),
        ]
        .spacing(3)
        .align_y(Alignment::Center)
        .into()
    }

    /// Навигация + адресная строка + поиск в текущей папке.
    fn view_explorer_breadcrumb_bar(&self, p: GlassPalette) -> Element<'_, Message> {
        let can_back = !self.active_tab().history.is_empty();
        let can_up = matches!(self.active_tab().location, ExplorerLocation::Directory { .. });
        let nav_arrows = row![
            button(icons::ic_back(14.0, if can_back { p.text_secondary } else { p.text_muted }))
                .padding([5, 7])
                .style(topbar_pill_button(p, false))
                .on_press_maybe(can_back.then_some(Message::NavigateBack)),
            button(icons::ic_up(14.0, if can_up { p.text_secondary } else { p.text_muted }))
                .padding([5, 7])
                .style(topbar_pill_button(p, false))
                .on_press_maybe(can_up.then_some(Message::NavigateUp)),
            button(icons::ic_refresh(13.0, p.text_secondary))
                .padding([5, 7])
                .style(topbar_pill_button(p, false))
                .on_press(Message::RefreshExplorer),
        ]
        .spacing(2);

        let middle: Element<'_, Message> = if self.editing_address {
            text_input(r"C:\Program Files", &self.address_input)
                .on_input(Message::AddressInputChanged)
                .on_submit(Message::AddressSubmit)
                .padding([6, 10])
                .size(13)
                .style(glass_input_style(p))
                .width(Length::Fill)
                .into()
        } else {
            let mut crumbs = row![button(row![
                icons::ic_computer(13.0, p.text_secondary),
                text("Этот компьютер").size(12).color(p.text_secondary)
            ]
            .spacing(6)
            .align_y(Alignment::Center))
            .padding([4, 8])
            .style(topbar_pill_button(p, false))
            .on_press(Message::NavigateThisPc)]
            .spacing(1)
            .align_y(Alignment::Center);

            match &self.active_tab().location {
                ExplorerLocation::RecycleBin => {
                    crumbs = crumbs
                        .push(icons::ic_chevron_right(11.0, p.text_muted))
                        .push(
                            container(text("Корзина").size(12).color(p.text_primary))
                                .padding([4, 8]),
                        );
                }
                ExplorerLocation::Directory { win_path, .. } => {
                    let segs: Vec<&str> = win_path.split('\\').filter(|s| !s.is_empty()).collect();
                    // Длинные пути сокращаем: диск › … › две последние папки.
                    let skip_from = if segs.len() > 4 { 1 } else { usize::MAX };
                    let skip_to = segs.len().saturating_sub(2);
                    let mut accum = String::new();
                    for (i, seg) in segs.iter().enumerate() {
                        if i == 0 {
                            accum.push_str(seg);
                            accum.push('\\');
                        } else {
                            if !accum.ends_with('\\') {
                                accum.push('\\');
                            }
                            accum.push_str(seg);
                        }
                        if i >= skip_from && i < skip_to {
                            if i == skip_from {
                                crumbs = crumbs
                                    .push(icons::ic_chevron_right(11.0, p.text_muted))
                                    .push(text("…").size(12).color(p.text_muted));
                            }
                            continue;
                        }
                        let label = if i == 0 {
                            format!("Локальный диск ({seg})")
                        } else {
                            seg.to_string()
                        };
                        let last = i + 1 == segs.len();
                        crumbs = crumbs.push(icons::ic_chevron_right(11.0, p.text_muted)).push(
                            button(
                                text(truncate_label(&label, 28))
                                    .size(12)
                                    .color(if last { p.text_primary } else { p.text_secondary }),
                            )
                            .padding([4, 8])
                            .style(topbar_pill_button(p, false))
                            .on_press(Message::NavigateWindowsPath(accum.clone())),
                        );
                    }
                }
                ExplorerLocation::ThisPc => {}
            }

            // Клик по пустому месту строки — ввод пути вручную (как в Windows).
            mouse_area(
                container(
                    row![crumbs, container(text("")).width(Length::Fill)]
                        .align_y(Alignment::Center)
                        .padding([2, 4]),
                )
                .width(Length::Fill)
                .style(pill_container_style(p)),
            )
            .on_press(Message::ToggleAddressEdit)
            .interaction(mouse::Interaction::Text)
            .into()
        };

        let search_hint = match &self.active_tab().location {
            ExplorerLocation::Directory { .. } => format!("Поиск: {}", truncate_label(&self.active_tab().title, 16)),
            _ => "Поиск".to_string(),
        };
        let search = container(
            row![
                icons::ic_search(13.0, p.text_muted),
                text_input(&search_hint, &self.folder_filter)
                    .on_input(Message::FolderFilterChanged)
                    .padding([3, 4])
                    .size(12)
                    .style(borderless_input_style(p)),
            ]
            .spacing(4)
            .align_y(Alignment::Center)
            .padding([2, 8]),
        )
        .width(Length::Fixed(200.0))
        .style(pill_container_style(p));

        row![nav_arrows, middle, search]
            .spacing(8)
            .align_y(Alignment::Center)
            .into()
    }

    fn view_explorer_status_bar(&self, p: GlassPalette) -> Element<'_, Message> {
        let tab = self.active_tab();
        let label = match tab.location {
            ExplorerLocation::Directory { .. } => {
                let mut s = format!("Элементов: {}", tab.items.len());
                if let Some(item) = tab.selected_index.and_then(|i| tab.items.get(i)) {
                    s.push_str("   •   Выбрано: ");
                    s.push_str(&item.name);
                    if item.kind != ItemKind::Folder {
                        s.push_str(&format!(" ({})", format_bytes(item.size_bytes)));
                    }
                }
                s
            }
            ExplorerLocation::RecycleBin => format!("Элементов: {}", self.recycle_entries.len()),
            ExplorerLocation::ThisPc => format!("Дисков: {}", self.drives.len()),
        };
        container(text(label).size(11).color(p.text_muted))
            .padding([2, 4])
            .into()
    }

    fn view_recycle_bin_pane(&self, p: GlassPalette) -> Element<'_, Message> {
        let header_row = row![
            row![
                icons::ic_trash(18.0, p.accent_soft),
                text("Корзина").size(15).color(p.text_primary),
            ]
            .spacing(8)
            .align_y(Alignment::Center),
            container(text("")).width(Length::Fill),
            button(text("Очистить корзину").size(12))
                .padding([6, 12])
                .style(topbar_pill_button(p, false))
                .on_press(Message::EmptyTrash),
        ]
        .align_y(Alignment::Center);

        if self.recycle_entries.is_empty() {
            return column![
                header_row,
                container(
                    column![
                        icons::ic_trash(44.0, p.text_muted),
                        text("Корзина пуста").size(15).color(p.text_primary),
                        text("Удалённые файлы можно восстановить отсюда.")
                            .size(12)
                            .color(p.text_muted),
                    ]
                    .spacing(8)
                    .align_x(Alignment::Center),
                )
                .width(Length::Fill)
                .height(Length::Fill)
                .center_x(Length::Fill)
                .center_y(Length::Fill),
            ]
            .spacing(12)
            .into();
        }

        let mut list = column![header_row].spacing(8);
        for (idx, entry) in self.recycle_entries.iter().enumerate() {
            list = list.push(
                container(
                    row![
                        icons::file_generic(28.0),
                        column![
                            text(&entry.display_name).size(13).color(p.text_primary),
                            text(format!(
                                "Из папки {} • {}",
                                entry.original_win_path,
                                format_bytes(entry.size_bytes)
                            ))
                            .size(11)
                            .color(p.text_muted),
                        ]
                        .spacing(2)
                        .width(Length::Fill),
                        button(text("Восстановить").size(12).color(Color::WHITE))
                            .padding([6, 12])
                            .style(accent_pill_button(p))
                            .on_press(Message::RestoreTrashItem(idx)),
                    ]
                    .spacing(12)
                    .align_y(Alignment::Center)
                    .padding([10, 14]),
                )
                .style(card_style(p)),
            );
        }

        scrollable(list).height(Length::Fill).into()
    }

    fn view_this_pc_cards(&self, p: GlassPalette) -> Element<'_, Message> {
        let folder_row = row![
            quick_folder_card(
                p,
                "Рабочий стол",
                self.user_dir("Desktop"),
                Message::NavigateWindowsPath(self.user_dir("Desktop")),
            ),
            quick_folder_card(
                p,
                "Загрузки",
                self.user_dir("Downloads"),
                Message::NavigateWindowsPath(self.user_dir("Downloads")),
            ),
            quick_folder_card(
                p,
                "Документы",
                self.user_dir("Documents"),
                Message::NavigateWindowsPath(self.user_dir("Documents")),
            ),
        ]
        .spacing(10);

        let mut drives_col = column![].spacing(10);
        let mut row_cards = row![].spacing(10);
        for (i, drive) in self.drives.iter().enumerate() {
            let usage = query_disk_usage(&drive.mount_point);
            let (ratio, detail) = match usage {
                Some(u) => (
                    u.used_ratio() * 100.0,
                    format!(
                        "Свободно {} из {}",
                        format_bytes(u.free_bytes),
                        format_bytes(u.total_bytes)
                    ),
                ),
                None => (0.0, String::new()),
            };

            let card = button(
                row![
                    icons::drive_ssd(36.0),
                    column![
                        text(format!("{} ({}:)", drive.label, drive.letter))
                            .size(13)
                            .color(p.text_primary),
                        container(progress_bar(0.0..=100.0, ratio).style(thin_progress_style(p)))
                            .height(Length::Fixed(5.0))
                            .width(Length::Fill),
                        text(detail).size(11).color(p.text_muted),
                    ]
                    .spacing(5)
                    .width(Length::Fill),
                ]
                .spacing(12)
                .align_y(Alignment::Center)
                .padding([10, 12]),
            )
            .width(Length::Fixed(300.0))
            .style(file_tile_button(p, false))
            .on_press(Message::NavigateLinuxDir(drive.mount_point.clone()));

            row_cards = row_cards.push(card);
            if i % 2 == 1 {
                drives_col = drives_col.push(row_cards);
                row_cards = row![].spacing(10);
            }
        }
        if self.drives.len() % 2 == 1 {
            drives_col = drives_col.push(row_cards);
        }

        scrollable(
            column![
                text("Папки").size(13).color(p.text_secondary),
                folder_row,
                container(text("")).height(4),
                text("Диски").size(13).color(p.text_secondary),
                drives_col,
            ]
            .spacing(10),
        )
        .height(Length::Fill)
        .into()
    }

    fn visible_items(&self) -> Vec<(usize, &ExplorerItem)> {
        let q = self.folder_filter.trim().to_lowercase();
        self.active_tab()
            .items
            .iter()
            .enumerate()
            .filter(|(_, it)| q.is_empty() || it.name.to_lowercase().contains(&q))
            .collect()
    }

    fn view_empty_folder(&self, p: GlassPalette) -> Element<'_, Message> {
        let msg = if self.folder_filter.trim().is_empty() {
            "Папка пуста"
        } else {
            "Ничего не найдено"
        };
        container(
            column![
                icons::folder_large(46.0),
                text(msg).size(13).color(p.text_muted),
            ]
            .spacing(8)
            .align_x(Alignment::Center),
        )
        .width(Length::Fill)
        .height(Length::Fill)
        .center_x(Length::Fill)
        .center_y(Length::Fill)
        .into()
    }

    /// Значки: компактная сетка, число колонок зависит от ширины окна.
    fn view_directory_grid(&self, p: GlassPalette, content_w: f32) -> Element<'_, Message> {
        let tab = self.active_tab();
        let visible = self.visible_items();
        if visible.is_empty() {
            return self.view_empty_folder(p);
        }

        const TILE_W: f32 = 108.0;
        let cols = ((content_w / (TILE_W + 6.0)).floor() as usize).max(1);
        let mut col = column![].spacing(6);
        for chunk in visible.chunks(cols) {
            let mut r = row![].spacing(6);
            for &(idx, item) in chunk {
                let selected = tab.selected_index == Some(idx);
                let hovered = self.hovered_item == Some(idx);
                let tile = container(
                    column![
                        item_icon_widget(item, 44.0),
                        text(truncate_label(&item.name, 26))
                            .size(12)
                            .color(p.text_primary)
                            .align_x(Alignment::Center)
                            .width(Length::Fill),
                    ]
                    .spacing(6)
                    .align_x(Alignment::Center)
                    .padding([10, 6]),
                )
                .width(Length::Fixed(TILE_W))
                .style(item_row_style(p, selected, hovered));
                r = r.push(item_mouse_area(tile, idx));
            }
            col = col.push(r);
        }

        mouse_area(scrollable(col).height(Length::Fill).width(Length::Fill))
            .on_press(Message::ClearSelection)
            .into()
    }

    /// Таблица: Имя | Дата изменения | Тип | Размер — сортировка кликом по заголовку.
    fn view_directory_list(&self, p: GlassPalette) -> Element<'_, Message> {
        let tab = self.active_tab();
        let visible = self.visible_items();

        let head = |label: &'static str, field: SortField, width: Length| {
            let arrow = if self.sort_field == field {
                if self.sort_desc { " ↓" } else { " ↑" }
            } else {
                ""
            };
            button(
                text(format!("{label}{arrow}"))
                    .size(11.5)
                    .color(if self.sort_field == field { p.text_primary } else { p.text_muted }),
            )
            .padding([4, 6])
            .width(width)
            .style(topbar_pill_button(p, false))
            .on_press(Message::SetSortField(field))
        };
        let header = row![
            container(text("")).width(Length::Fixed(24.0)),
            head("Имя", SortField::Name, Length::FillPortion(5)),
            head("Дата изменения", SortField::Modified, Length::Fixed(136.0)),
            head("Тип", SortField::Kind, Length::Fixed(118.0)),
            head("Размер", SortField::Size, Length::Fixed(84.0)),
        ]
        .spacing(8)
        .align_y(Alignment::Center)
        .padding([0, 8]);

        if visible.is_empty() {
            return column![header, self.view_empty_folder(p)].spacing(4).into();
        }

        let mut col = column![].spacing(1);
        for (idx, item) in visible {
            let selected = tab.selected_index == Some(idx);
            let hovered = self.hovered_item == Some(idx);
            let size_str = if item.kind == ItemKind::Folder {
                String::new()
            } else {
                format_bytes(item.size_bytes)
            };
            let date_str = item
                .modified
                .map(|t| chrono::DateTime::<Local>::from(t).format("%d.%m.%Y %H:%M").to_string())
                .unwrap_or_default();

            let line = container(
                row![
                    container(item_icon_widget(item, 20.0)).width(Length::Fixed(24.0)),
                    text(&item.name)
                        .size(12.5)
                        .color(p.text_primary)
                        .width(Length::FillPortion(5)),
                    text(date_str).size(12).color(p.text_muted).width(Length::Fixed(136.0)),
                    text(item.type_label()).size(12).color(p.text_muted).width(Length::Fixed(118.0)),
                    text(size_str).size(12).color(p.text_muted).width(Length::Fixed(84.0)),
                ]
                .spacing(8)
                .align_y(Alignment::Center)
                .padding([5, 8]),
            )
            .width(Length::Fill)
            .style(item_row_style(p, selected, hovered));
            col = col.push(item_mouse_area(line, idx));
        }

        column![
            header,
            mouse_area(scrollable(col).height(Length::Fill).width(Length::Fill))
                .on_press(Message::ClearSelection),
        ]
        .spacing(4)
        .into()
    }

    /// Панель «Сведения» (по кнопке ⓘ): только понятная пользователю информация.
    fn view_inspector_drawer<'a>(
        &'a self,
        p: GlassPalette,
        idx: usize,
        item: &'a ExplorerItem,
    ) -> Element<'a, Message> {
        let action_text = if item.kind == ItemKind::Folder { "Открыть" } else { "Запустить" };
        let mut col = column![
            column![
                item_icon_widget(item, 56.0),
                text(&item.name).size(14).color(p.text_primary).align_x(Alignment::Center),
                text(item.type_label()).size(11).color(p.text_muted),
            ]
            .spacing(6)
            .align_x(Alignment::Center)
            .width(Length::Fill),
            button(
                row![
                    icons::ic_play(12.0, Color::WHITE),
                    text(action_text).size(13).color(Color::WHITE),
                ]
                .spacing(8)
                .align_y(Alignment::Center),
            )
            .padding([8, 16])
            .width(Length::Fill)
            .style(accent_pill_button(p))
            .on_press(Message::ActivateItem(idx)),
        ]
        .spacing(12)
        .padding(16);

        if item.kind != ItemKind::Folder {
            col = col.push(meta_row(p, "Размер", &format_bytes(item.size_bytes)));
        }
        if let Some(t) = item.modified {
            col = col.push(meta_row(
                p,
                "Изменён",
                &chrono::DateTime::<Local>::from(t).format("%d.%m.%Y %H:%M").to_string(),
            ));
        }
        col = col.push(meta_row(p, "Расположение", &item.win_path));

        container(scrollable(col))
            .width(Length::Fixed(260.0))
            .height(Length::Fill)
            .style(inspector_drawer_style(p))
            .into()
    }

    fn view_task_manager_window(
        &self,
        p: GlassPalette,
        win: &WindowInstance,
        focused: bool,
    ) -> Element<'_, Message> {
        let tabs = row![
            button(text("Производительность").size(12))
                .padding([5, 10])
                .style(topbar_pill_button(p, self.monitor_tab == MonitorTab::Performance))
                .on_press(Message::SetMonitorTab(MonitorTab::Performance)),
            button(text("Приложения .exe").size(12))
                .padding([5, 10])
                .style(topbar_pill_button(p, self.monitor_tab == MonitorTab::WindowsApps))
                .on_press(Message::SetMonitorTab(MonitorTab::WindowsApps)),
            button(
                row![
                    icons::ic_database(12.0, p.accent_soft),
                    text("Реестр NT").size(12),
                ]
                .spacing(5)
                .align_y(Alignment::Center),
            )
            .padding([5, 10])
            .style(topbar_pill_button(p, self.monitor_tab == MonitorTab::KernelNt))
            .on_press(Message::SetMonitorTab(MonitorTab::KernelNt)),
        ]
        .spacing(4);

        let header = self.view_draggable_headerbar(
            p,
            win,
            text("Монитор").size(13).color(p.text_primary).into(),
            tabs.into(),
            container(text("")).width(Length::Fixed(4.0)).into(),
        );

        let body: Element<'_, Message> = match self.monitor_tab {
            MonitorTab::KernelNt => self.view_kernel_nt_tab(p),
            MonitorTab::Performance | MonitorTab::WindowsApps => {
                let only_win = self.monitor_tab == MonitorTab::WindowsApps;
                let mem_pct = if self.snapshot.memory.total_mb == 0 {
                    0.0
                } else {
                    (self.snapshot.memory.used_mb as f32 / self.snapshot.memory.total_mb as f32)
                        * 100.0
                };
                let cpu_pct = ((self.snapshot.load_avg_1m / self.snapshot.cpu_count as f32) * 100.0)
                    .clamp(2.0, 100.0);

                let charts_row = row![
                    container(
                        column![
                            row![
                                column![
                                    text("ПРОЦЕССОР").size(10).color(p.text_muted),
                                    text(format!("{} потоков • {:.0}%", self.snapshot.cpu_count, cpu_pct))
                                        .size(15)
                                        .color(p.text_primary),
                                ]
                                .spacing(2),
                                container(text("")).width(Length::Fill),
                                text(format!("Load {:.2}", self.snapshot.load_avg_1m))
                                    .size(11)
                                    .color(p.accent_soft),
                            ]
                            .align_y(Alignment::Center),
                            Sparkline::new(self.cpu_history.clone(), p.accent, p.dark).view(64.0),
                        ]
                        .spacing(8)
                        .padding(12),
                    )
                    .width(Length::Fill)
                    .style(card_style(p)),
                    container(
                        column![
                            row![
                                column![
                                    text("ПАМЯТЬ (RAM)").size(10).color(p.text_muted),
                                    text(format!(
                                        "{:.1} / {:.1} ГБ",
                                        self.snapshot.memory.used_mb as f32 / 1024.0,
                                        self.snapshot.memory.total_mb as f32 / 1024.0
                                    ))
                                    .size(15)
                                    .color(p.text_primary),
                                ]
                                .spacing(2),
                                container(text("")).width(Length::Fill),
                                text(format!(
                                    "{:.0}% • св. {:.1} ГБ",
                                    mem_pct,
                                    self.snapshot.memory.available_mb as f32 / 1024.0
                                ))
                                .size(11)
                                .color(p.ok),
                            ]
                            .align_y(Alignment::Center),
                            Sparkline::new(self.ram_history.clone(), p.ok, p.dark).view(64.0),
                        ]
                        .spacing(8)
                        .padding(12),
                    )
                    .width(Length::Fill)
                    .style(card_style(p)),
                ]
                .spacing(12);

                let mut list = column![
                    row![
                        text("ПРОЦЕСС").size(10).color(p.text_muted).width(Length::FillPortion(5)),
                        text("PID").size(10).color(p.text_muted).width(Length::FillPortion(2)),
                        text("ПАМЯТЬ").size(10).color(p.text_muted).width(Length::FillPortion(2)),
                        text("ДЕЙСТВИЕ").size(10).color(p.text_muted).width(Length::FillPortion(2)),
                    ]
                    .padding([4, 10]),
                ]
                .spacing(5);

                let filtered: Vec<_> = self
                    .snapshot
                    .processes
                    .iter()
                    .filter(|pr| !only_win || pr.is_windows_app)
                    .collect();

                if filtered.is_empty() {
                    list = list.push(
                        container(
                            text("Нет запущенных программ.")
                                .size(13)
                                .color(p.text_muted),
                        )
                        .padding(24)
                        .center_x(Length::Fill),
                    );
                } else {
                    for proc_item in filtered {
                        let pid = proc_item.pid;
                        list = list.push(
                            container(
                                row![
                                    text(&proc_item.name)
                                        .size(13)
                                        .color(p.text_primary)
                                        .width(Length::FillPortion(5)),
                                    text(pid.to_string())
                                        .size(12)
                                        .color(p.text_muted)
                                        .width(Length::FillPortion(2)),
                                    text(format!("{:.1} МБ", proc_item.rss_mb))
                                        .size(12)
                                        .color(p.text_primary)
                                        .width(Length::FillPortion(2)),
                                    container(
                                        button(text("Снять").size(11).color(Color::from_rgb8(248, 113, 113)))
                                            .padding([3, 8])
                                            .style(topbar_pill_button(p, false))
                                            .on_press(Message::KillProcess(pid)),
                                    )
                                    .width(Length::FillPortion(2)),
                                ]
                                .align_y(Alignment::Center)
                                .padding([6, 10]),
                            )
                            .style(card_style(p)),
                        );
                    }
                }

                column![charts_row, scrollable(list).height(Length::Fill)]
                    .spacing(12)
                    .padding(14)
                    .height(Length::Fill)
                    .into()
            }
        };

        let inner = column![header, body]
            .width(Length::Fill)
            .height(Length::Fill)
            .into();
        self.wrap_resizable_window(p, win, focused, inner)
    }

    fn view_kernel_nt_tab(&self, p: GlassPalette) -> Element<'_, Message> {
        let stats = self.nt_client.telemetry();
        let mode_label = if stats.kernel_accelerated {
            "/dev/winos_nt (Ядро)"
        } else {
            "winos_nt.ko собран"
        };

        let stats_row = row![
            small_kpi_card(p, "NT-УСКОРИТЕЛЬ", mode_label, "Zero-syscall mmap"),
            small_kpi_card(
                p,
                "РЕЕСТР NT",
                &format!("{} записей", stats.reg_entries),
                &format!("Чтений: {} • Записей: {}", stats.reg_lookups, stats.reg_writes),
            ),
            small_kpi_card(
                p,
                "NAMED PIPES IPC",
                &format!("{} каналов", stats.pipe_count),
                &format!("Сообщений: {} • Хендлов: {}", stats.pipe_messages, stats.handles_open),
            ),
            small_kpi_card(
                p,
                "АПТАЙМ",
                &format_uptime(self.snapshot.uptime_secs),
                "ntsync + binfmt_pe",
            ),
        ]
        .spacing(10);

        // Live NT Registry Editor bar (adds real key via WinosNtClient::reg_set!)
        let editor_bar = container(
            row![
                text("HKCU\\").size(12).color(p.accent_soft),
                text_input("Путь ключа", &self.reg_key_input)
                    .on_input(Message::RegKeyInputChanged)
                    .padding([5, 8])
                    .size(12)
                    .style(glass_input_style(p))
                    .width(Length::FillPortion(4)),
                text_input("Параметр", &self.reg_name_input)
                    .on_input(Message::RegNameInputChanged)
                    .padding([5, 8])
                    .size(12)
                    .style(glass_input_style(p))
                    .width(Length::FillPortion(2)),
                text_input("Значение", &self.reg_val_input)
                    .on_input(Message::RegValInputChanged)
                    .on_submit(Message::AddRegistryEntry)
                    .padding([5, 8])
                    .size(12)
                    .style(glass_input_style(p))
                    .width(Length::FillPortion(3)),
                button(text("+ Записать").size(12).color(Color::WHITE))
                    .padding([6, 12])
                    .style(accent_pill_button(p))
                    .on_press(Message::AddRegistryEntry),
                button(text("Тест Pipe").size(12))
                    .padding([6, 10])
                    .style(topbar_pill_button(p, false))
                    .on_press(Message::RunNtPipeSelfTest),
            ]
            .spacing(8)
            .align_y(Alignment::Center)
            .padding([8, 12]),
        )
        .style(card_style(p));

        let mut reg_list = column![
            row![
                text("КУСТ И КЛЮЧ").size(10).color(p.text_muted).width(Length::FillPortion(5)),
                text("ПАРАМЕТР").size(10).color(p.text_muted).width(Length::FillPortion(2)),
                text("ТИП").size(10).color(p.text_muted).width(Length::FillPortion(2)),
                text("ЗНАЧЕНИЕ").size(10).color(p.text_muted).width(Length::FillPortion(4)),
            ]
            .padding([4, 12]),
        ]
        .spacing(5);

        for entry in self.nt_client.list_registry_entries() {
            let full_key = format!(r"{}\{}", entry.hive.short_name(), entry.key_path);
            reg_list = reg_list.push(
                container(
                    row![
                        text(full_key)
                            .size(12)
                            .color(p.text_secondary)
                            .width(Length::FillPortion(5)),
                        text(entry.value_name)
                            .size(12)
                            .color(p.text_primary)
                            .width(Length::FillPortion(2)),
                        text(entry.value.type_name())
                            .size(11)
                            .color(p.accent_soft)
                            .width(Length::FillPortion(2)),
                        text(entry.value.display_value())
                            .size(12)
                            .color(p.text_primary)
                            .width(Length::FillPortion(4)),
                    ]
                    .padding([7, 12]),
                )
                .style(card_style(p)),
            );
        }

        column![stats_row, editor_bar, scrollable(reg_list).height(Length::Fill)]
            .spacing(12)
            .padding(14)
            .height(Length::Fill)
            .into()
    }

    fn view_terminal_window(
        &self,
        p: GlassPalette,
        win: &WindowInstance,
        focused: bool,
    ) -> Element<'_, Message> {
        let cwd_label = self
            .sysroot
            .linux_to_win(&self.term_cwd)
            .unwrap_or_else(|| self.term_cwd.display().to_string());

        let mut quick_row = row![].spacing(6).align_y(Alignment::Center);
        for &(label, cmd) in QUICK_COMMANDS {
            quick_row = quick_row.push(
                button(text(label).size(11).color(p.text_secondary))
                    .padding([4, 9])
                    .style(topbar_pill_button(p, false))
                    .on_press(Message::TerminalRunQuick(cmd.to_string())),
            );
        }

        let right_actions = row![
            button(text("↑").size(12).color(p.text_secondary))
                .padding([4, 8])
                .style(topbar_pill_button(p, false))
                .on_press(Message::TerminalHistoryPrev),
            button(text("↓").size(12).color(p.text_secondary))
                .padding([4, 8])
                .style(topbar_pill_button(p, false))
                .on_press(Message::TerminalHistoryNext),
            button(text("Очистить").size(11).color(p.text_secondary))
                .padding([4, 10])
                .style(topbar_pill_button(p, false))
                .on_press(Message::TerminalClear),
        ]
        .spacing(4);

        let header = self.view_draggable_headerbar(
            p,
            win,
            row![
                icons::app_terminal(20.0),
                text("Терминал WiLi OS").size(13).color(p.text_primary),
            ]
            .spacing(8)
            .align_y(Alignment::Center)
            .into(),
            quick_row.into(),
            right_actions.into(),
        );

        let mut lines_col = column![].spacing(10).padding(14);
        for entry in &self.term_entries {
            let status_color = if entry.exit_code == 0 {
                Color::from_rgb8(52, 211, 153)
            } else {
                Color::from_rgb8(248, 113, 113)
            };
            let mut block = column![
                row![
                    text(format!("{} >", entry.prompt))
                        .size(12.5)
                        .font(iced::Font::MONOSPACE)
                        .color(Color::from_rgb8(56, 189, 248)),
                    text(&entry.command)
                        .size(12.5)
                        .font(iced::Font::MONOSPACE)
                        .color(Color::from_rgb8(248, 250, 252)),
                    container(text("")).width(Length::Fill),
                    text(format!("код {}", entry.exit_code))
                        .size(10.5)
                        .font(iced::Font::MONOSPACE)
                        .color(status_color),
                ]
                .spacing(8)
                .align_y(Alignment::Center),
            ]
            .spacing(4);

            if !entry.output.is_empty() {
                block = block.push(
                    text(&entry.output)
                        .size(12)
                        .font(iced::Font::MONOSPACE)
                        .color(Color::from_rgb8(203, 213, 225)),
                );
            }
            lines_col = lines_col.push(block);
        }

        if self.term_running {
            lines_col = lines_col.push(
                text("Выполнение команды…")
                    .size(12)
                    .font(iced::Font::MONOSPACE)
                    .color(Color::from_rgb8(56, 189, 248)),
            );
        }

        let console_bg = container(scrollable(lines_col).height(Length::Fill))
            .width(Length::Fill)
            .height(Length::Fill)
            .style(|_theme: &Theme| container::Style {
                background: Some(Background::Color(Color::from_rgba(0.03, 0.05, 0.09, 0.94))),
                border: Border {
                    color: Color::from_rgba(1.0, 1.0, 1.0, 0.08),
                    width: 1.0,
                    radius: 12.0.into(),
                },
                ..Default::default()
            });

        let input_bar = container(
            row![
                text(format!("{cwd_label} >"))
                    .size(12.5)
                    .font(iced::Font::MONOSPACE)
                    .color(Color::from_rgb8(56, 189, 248)),
                text_input("Введите команду (ls, lspci, iw dev, nvidia-smi, winos doctor)...", &self.term_input)
                    .on_input(Message::TerminalInputChanged)
                    .on_submit(Message::TerminalSubmit)
                    .font(iced::Font::MONOSPACE)
                    .padding([7, 8])
                    .size(12.5)
                    .style(borderless_input_style(p))
                    .width(Length::Fill),
                button(text("Выполнить").size(12).color(Color::WHITE))
                    .padding([7, 14])
                    .style(accent_pill_button(p))
                    .on_press(Message::TerminalSubmit),
            ]
            .spacing(8)
            .align_y(Alignment::Center)
            .padding([6, 10]),
        )
        .style(card_style(p));

        let inner = column![
            header,
            column![console_bg, input_bar]
                .spacing(10)
                .padding(12)
                .height(Length::Fill),
        ]
        .width(Length::Fill)
        .height(Length::Fill)
        .into();

        self.wrap_resizable_window(p, win, focused, inner)
    }

    fn view_run_dialog_window(
        &self,
        p: GlassPalette,
        win: &WindowInstance,
        focused: bool,
    ) -> Element<'_, Message> {
        let header = self.view_draggable_headerbar(
            p,
            win,
            text("Выполнить").size(13).color(p.text_primary).into(),
            container(text("")).into(),
            container(text("")).into(),
        );

        let body = column![
            text("Путь к программе, например C:\\Program Files\\App\\app.exe")
                .size(12)
                .color(p.text_secondary),
            text_input(r"C:\Program Files\WiLi_DX12_Game.exe", &self.run_input)
                .on_input(Message::RunInputChanged)
                .on_submit(Message::RunSubmit)
                .padding([10, 14])
                .size(14)
                .style(glass_input_style(p)),
            row![
                button(text("DX12 демо").size(12))
                    .padding([6, 12])
                    .style(topbar_pill_button(p, false))
                    .on_press(Message::RunInputChanged(
                        r"C:\Program Files\WiLi_DX12_Game.exe".into()
                    )),
                button(text("DX11 демо").size(12))
                    .padding([6, 12])
                    .style(topbar_pill_button(p, false))
                    .on_press(Message::RunInputChanged(
                        r"C:\Program Files\Studio_DX11.exe".into()
                    )),
                container(text("")).width(Length::Fill),
                button(
                    row![
                        icons::ic_play(12.0, Color::WHITE),
                        text("Запустить").size(13).color(Color::WHITE),
                    ]
                    .spacing(6)
                    .align_y(Alignment::Center),
                )
                .padding([8, 18])
                .style(accent_pill_button(p))
                .on_press(Message::RunSubmit),
            ]
            .spacing(8)
            .align_y(Alignment::Center),
        ]
        .spacing(14)
        .padding(20);

        let inner = column![header, body].into();
        self.wrap_resizable_window(p, win, focused, inner)
    }

    fn view_store_window(
        &self,
        p: GlassPalette,
        win: &WindowInstance,
        focused: bool,
    ) -> Element<'_, Message> {
        let all_apps = merge_catalog(
            &self.store_curated,
            &self.store_installed,
            &self.store_live_hits,
        );
        let installed_count = all_apps.iter().filter(|a| a.installed).count();

        // Top search bar inside draggable headerbar
        let search_bar = container(
            row![
                icons::ic_search(14.0, p.text_muted),
                text_input(
                    "Поиск приложений",
                    &self.store_search,
                )
                .on_input(Message::StoreSearchChanged)
                .on_submit(Message::StoreSearchSubmit)
                .padding([4, 6])
                .size(12)
                .style(borderless_input_style(p))
                .width(Length::Fill),
                if self.store_searching {
                    text("Поиск...").size(11).color(p.accent_soft)
                } else {
                    text("Flathub").size(11).color(p.text_muted)
                },
            ]
            .spacing(8)
            .align_y(Alignment::Center)
            .padding([2, 10]),
        )
        .width(Length::Fixed(430.0))
        .style(pill_container_style(p));

        let right_actions = row![
            button(
                row![
                    icons::ic_refresh(13.0, p.text_secondary),
                    text("Обновить").size(11).color(p.text_secondary),
                ]
                .spacing(5)
                .align_y(Alignment::Center),
            )
            .padding([5, 10])
            .style(topbar_pill_button(p, false))
            .on_press(Message::StoreRefreshInstalled),
        ]
        .spacing(6);

        let header = self.view_draggable_headerbar(
            p,
            win,
            row![
                icons::app_store(20.0),
                text("Магазин WiLi OS").size(13).color(p.text_primary),
            ]
            .spacing(8)
            .align_y(Alignment::Center)
            .into(),
            search_bar.into(),
            right_actions.into(),
        );

        // Left Glass Sidebar (Categories + Installed + Updates + Flatpak/Flathub status card)
        let mut nav_col = column![text("КАТАЛОГ FLATHUB").size(10).color(p.text_muted)].spacing(4);
        for &cat in StoreCategory::sidebar_browse() {
            let active = self.store_selected_id.is_none() && self.store_category == cat;
            let ic_color = if active { p.accent_soft } else { p.text_secondary };
            let icon_el: Element<'_, Message> = match cat {
                StoreCategory::Featured => icons::ic_star(14.0, ic_color).into(),
                StoreCategory::Internet => icons::ic_wifi(14.0, ic_color).into(),
                StoreCategory::Games => icons::ic_play(14.0, ic_color).into(),
                StoreCategory::Development => icons::ic_code(14.0, ic_color).into(),
                StoreCategory::MediaGraphics => icons::ic_apps(14.0, ic_color).into(),
                _ => icons::ic_store(14.0, ic_color).into(),
            };
            nav_col = nav_col.push(
                button(
                    row![
                        icon_el,
                        text(cat.title_ru()).size(12.5).color(if active {
                            p.text_primary
                        } else {
                            p.text_secondary
                        }),
                    ]
                    .spacing(9)
                    .align_y(Alignment::Center),
                )
                .width(Length::Fill)
                .padding([8, 10])
                .style(sidebar_item_button(p, active))
                .on_press(Message::StoreSelectCategory(cat)),
            );
        }

        nav_col = nav_col
            .push(container(text("")).height(Length::Fixed(8.0)))
            .push(text("БИБЛИОТЕКА").size(10).color(p.text_muted));

        let inst_active =
            self.store_selected_id.is_none() && self.store_category == StoreCategory::Installed;
        nav_col = nav_col.push(
            button(
                row![
                    icons::ic_check(
                        14.0,
                        if inst_active { p.accent_soft } else { p.text_secondary }
                    ),
                    text(format!("Установленные ({installed_count})"))
                        .size(12.5)
                        .color(if inst_active {
                            p.text_primary
                        } else {
                            p.text_secondary
                        }),
                ]
                .spacing(9)
                .align_y(Alignment::Center),
            )
            .width(Length::Fill)
            .padding([8, 10])
            .style(sidebar_item_button(p, inst_active))
            .on_press(Message::StoreSelectCategory(StoreCategory::Installed)),
        );

        let upd_active =
            self.store_selected_id.is_none() && self.store_category == StoreCategory::Updates;
        nav_col = nav_col.push(
            button(
                row![
                    icons::ic_download(
                        14.0,
                        if upd_active { p.accent_soft } else { p.text_secondary }
                    ),
                    text("Обновления и ID")
                        .size(12.5)
                        .color(if upd_active {
                            p.text_primary
                        } else {
                            p.text_secondary
                        }),
                ]
                .spacing(9)
                .align_y(Alignment::Center),
            )
            .width(Length::Fill)
            .padding([8, 10])
            .style(sidebar_item_button(p, upd_active))
            .on_press(Message::StoreSelectCategory(StoreCategory::Updates)),
        );

        // Flatpak + Flathub Engine Status Footer Card
        let flathub_dot_color = if self.flatpak_status.flathub_connected {
            Color::from_rgb8(34, 197, 94)
        } else if self.flatpak_status.available {
            Color::from_rgb8(245, 158, 11)
        } else {
            Color::from_rgb8(239, 68, 68)
        };
        let flathub_label = if self.flatpak_status.flathub_connected {
            "Flathub подключён"
        } else if self.flatpak_status.available {
            "Flathub не добавлен"
        } else {
            "Flatpak не найден"
        };

        let mut status_col = column![
            row![
                icons::ic_shield(13.0, flathub_dot_color),
                text(flathub_label).size(11.5).color(p.text_primary),
            ]
            .spacing(6)
            .align_y(Alignment::Center),
            text(format!(
                "{} • bwrap {}",
                self.flatpak_status.version,
                if self.flatpak_status.bwrap_available {
                    "OK"
                } else {
                    "—"
                }
            ))
            .size(10.5)
            .color(p.text_muted),
        ]
        .spacing(5);

        if self.flatpak_status.available && !self.flatpak_status.flathub_connected {
            let busy = self.store_busy_id.as_deref() == Some("__flathub__");
            status_col = status_col.push(
                button(
                    text(if busy {
                        "Подключение..."
                    } else {
                        "Подключить Flathub"
                    })
                    .size(11)
                    .color(Color::WHITE),
                )
                .width(Length::Fill)
                .padding([6, 10])
                .style(accent_pill_button(p))
                .on_press(Message::StoreConnectFlathub),
            );
        }

        let status_card = container(status_col)
            .padding(10)
            .width(Length::Fill)
            .style(card_style(p));

        let sidebar = container(
            column![
                nav_col,
                container(text("")).height(Length::Fill),
                status_card,
            ]
            .spacing(8)
            .padding(12)
            .height(Length::Fill),
        )
        .width(Length::Fixed(218.0))
        .height(Length::Fill)
        .style(sidebar_style(p));

        // Main Content Pane
        let main_body: Element<'_, Message> = if let Some(ref sel_id) = self.store_selected_id {
            if let Some(app) = all_apps.iter().find(|a| &a.app_id == sel_id) {
                self.view_store_app_detail(p, app)
            } else {
                self.view_store_catalog_body(p, &all_apps)
            }
        } else if self.store_category == StoreCategory::Updates && self.store_search.trim().is_empty()
        {
            self.view_store_updates_body(p, &all_apps)
        } else {
            self.view_store_catalog_body(p, &all_apps)
        };

        let body_row = row![
            sidebar,
            container(main_body)
                .width(Length::Fill)
                .height(Length::Fill)
                .padding(16),
        ]
        .height(Length::Fill);

        let inner = column![header, body_row]
            .width(Length::Fill)
            .height(Length::Fill)
            .into();
        self.wrap_resizable_window(p, win, focused, inner)
    }

    fn view_store_catalog_body<'a>(
        &'a self,
        p: GlassPalette,
        all_apps: &[StoreApp],
    ) -> Element<'a, Message> {
        let query = self.store_search.trim().to_ascii_lowercase();
        let filtered: Vec<StoreApp> = all_apps
            .iter()
            .filter(|app| {
                if !query.is_empty() {
                    app.name.to_ascii_lowercase().contains(&query)
                        || app.summary.to_ascii_lowercase().contains(&query)
                        || app.app_id.to_ascii_lowercase().contains(&query)
                        || app.developer.to_ascii_lowercase().contains(&query)
                } else {
                    match self.store_category {
                        StoreCategory::Featured => true,
                        StoreCategory::Installed => app.installed,
                        cat => app.category == cat,
                    }
                }
            })
            .cloned()
            .collect();

        let mut content = column![].spacing(14);

        // Hero Banner on Featured tab when not searching
        if self.store_category == StoreCategory::Featured && query.is_empty() {
            let hero_bg = if p.dark {
                Color::from_rgba(0.11, 0.24, 0.48, 0.72)
            } else {
                Color::from_rgba(0.15, 0.39, 0.92, 0.14)
            };
            let hero_border = if p.dark {
                Color::from_rgba(0.38, 0.65, 0.98, 0.38)
            } else {
                Color::from_rgba(0.15, 0.39, 0.92, 0.32)
            };

            let hero = container(
                row![
                    icons::app_store(64.0),
                    column![
                        row![
                            text("Магазин WiLi OS • Flathub")
                                .size(20)
                                .color(p.text_primary),
                            container(
                                text("Flathub")
                                    .size(10.5)
                                    .color(p.accent_soft),
                            )
                            .padding([3, 9])
                            .style(pill_container_style(p)),
                        ]
                        .spacing(10)
                        .align_y(Alignment::Center),
                        text("Браузеры, мессенджеры, игры и инструменты — бесплатно.")
                            .size(12.5)
                            .color(p.text_secondary),
                        row![
                            button(text("Установить Firefox").size(12).color(Color::WHITE))
                                .padding([7, 14])
                                .style(accent_pill_button(p))
                                .on_press(Message::StoreInstallApp(
                                    "org.mozilla.firefox".to_string()
                                )),
                            button(
                                text("Каталог игр")
                                    .size(12)
                                    .color(p.text_primary),
                            )
                            .padding([7, 14])
                            .style(topbar_pill_button(p, false))
                            .on_press(Message::StoreSelectCategory(StoreCategory::Games)),
                            button(
                                text("Установить по ID...")
                                    .size(12)
                                    .color(p.text_secondary),
                            )
                            .padding([7, 12])
                            .style(topbar_pill_button(p, false))
                            .on_press(Message::StoreSelectCategory(StoreCategory::Updates)),
                        ]
                        .spacing(8),
                    ]
                    .spacing(8)
                    .width(Length::Fill),
                ]
                .spacing(18)
                .align_y(Alignment::Center)
                .padding(18),
            )
            .width(Length::Fill)
            .style(move |_theme: &Theme| container::Style {
                background: Some(Background::Color(hero_bg)),
                border: Border {
                    color: hero_border,
                    width: 1.0,
                    radius: 16.0.into(),
                },
                ..Default::default()
            });

            content = content.push(hero);
        }

        // Section Heading
        let heading = if !query.is_empty() {
            format!("Результаты поиска «{}» ({})", self.store_search.trim(), filtered.len())
        } else if self.store_category == StoreCategory::Featured {
            format!("Популярное на Flathub ({})", filtered.len())
        } else {
            format!("{} ({})", self.store_category.title_ru(), filtered.len())
        };

        content = content.push(
            row![
                text(heading).size(15).color(p.text_primary),
                container(text("")).width(Length::Fill),
                if let Some(ref busy) = self.store_busy_id {
                    text(format!("Выполняется операция: {busy}..."))
                        .size(11.5)
                        .color(p.accent_soft)
                } else {
                    text(format!("Хранилище: {}", self.flatpak_status.storage_dir))
                        .size(11)
                        .color(p.text_muted)
                },
            ]
            .align_y(Alignment::Center),
        );

        if filtered.is_empty() {
            let empty_msg = if self.store_category == StoreCategory::Installed {
                "Пока ничего не установлено."
            } else {
                "Ничего не найдено. Нажмите Enter, чтобы искать во всём Flathub."
            };
            content = content.push(
                container(
                    column![
                        icons::ic_store(36.0, p.text_muted),
                        text(empty_msg).size(13).color(p.text_secondary),
                    ]
                    .spacing(10)
                    .align_x(Alignment::Center)
                    .padding(32),
                )
                .width(Length::Fill)
                .center_x(Length::Fill)
                .style(card_style(p)),
            );
        } else {
            // Crisp 3-column Aurora Glass Card Grid
            for chunk in filtered.chunks(3) {
                let mut r = row![].spacing(12);
                for app in chunk {
                    r = r.push(self.view_store_app_card(p, app));
                }
                for _ in chunk.len()..3 {
                    r = r.push(container(text("")).width(Length::Fill));
                }
                content = content.push(r);
            }
        }

        scrollable(content.padding(Padding {
            top: 0.0,
            right: 14.0,
            bottom: 8.0,
            left: 0.0,
        }))
        .height(Length::Fill)
        .into()
    }

    fn view_store_app_card<'a>(&'a self, p: GlassPalette, app: &StoreApp) -> Element<'a, Message> {
        let is_busy = self.store_busy_id.as_deref() == Some(app.app_id.as_str());
        let app_id_select = app.app_id.clone();
        let app_id_action = app.app_id.clone();

        let badge: Element<'a, Message> = if app.installed {
            container(
                row![
                    icons::ic_check(10.0, Color::from_rgb8(34, 197, 94)),
                    text("Установлено")
                        .size(10)
                        .color(Color::from_rgb8(34, 197, 94)),
                ]
                .spacing(4)
                .align_y(Alignment::Center),
            )
            .padding([2, 7])
            .style(pill_container_style(p))
            .into()
        } else if app.verified {
            container(
                row![
                    icons::ic_shield(10.0, p.accent_soft),
                    text("Verified").size(10).color(p.accent_soft),
                ]
                .spacing(4)
                .align_y(Alignment::Center),
            )
            .padding([2, 7])
            .style(pill_container_style(p))
            .into()
        } else {
            container(text("Flathub").size(10).color(p.text_muted))
                .padding([2, 7])
                .style(pill_container_style(p))
                .into()
        };

        let action_btn: Element<'a, Message> = if is_busy {
            button(text("Установка...").size(11.5).color(p.text_secondary))
                .padding([6, 12])
                .style(topbar_pill_button(p, true))
                .into()
        } else if app.installed {
            button(text("Открыть").size(11.5).color(Color::WHITE))
                .padding([6, 14])
                .style(accent_pill_button(p))
                .on_press(Message::StoreLaunchApp(app_id_action))
                .into()
        } else {
            button(text("Установить").size(11.5).color(Color::WHITE))
                .padding([6, 14])
                .style(accent_pill_button(p))
                .on_press(Message::StoreInstallApp(app_id_action))
                .into()
        };

        let card_inner = column![
            row![
                icons::store_app_icon(app.icon, 44.0),
                column![
                    text(app.name.clone()).size(13.5).color(p.text_primary),
                    text(format!("{} • {}", app.developer, app.download_size))
                        .size(11)
                        .color(p.text_muted),
                ]
                .spacing(2)
                .width(Length::Fill),
            ]
            .spacing(10)
            .align_y(Alignment::Center),
            container(
                text(app.summary.clone())
                    .size(11.5)
                    .color(p.text_secondary),
            )
            .height(Length::Fixed(34.0)),
            row![
                badge,
                container(text("")).width(Length::Fill),
                button(text("Подробнее").size(11).color(p.text_secondary))
                    .padding([5, 9])
                    .style(topbar_pill_button(p, false))
                    .on_press(Message::StoreSelectApp(Some(app_id_select))),
                action_btn,
            ]
            .spacing(6)
            .align_y(Alignment::Center),
        ]
        .spacing(10)
        .padding(14);

        container(card_inner)
            .width(Length::Fill)
            .style(card_style(p))
            .into()
    }

    fn view_store_app_detail<'a>(
        &'a self,
        p: GlassPalette,
        app: &StoreApp,
    ) -> Element<'a, Message> {
        let is_busy = self.store_busy_id.as_deref() == Some(app.app_id.as_str());
        let app_id = app.app_id.clone();

        let back_row = row![
            button(
                row![
                    icons::ic_back(13.0, p.text_primary),
                    text("Назад к каталогу").size(12).color(p.text_primary),
                ]
                .spacing(6)
                .align_y(Alignment::Center),
            )
            .padding([6, 12])
            .style(topbar_pill_button(p, false))
            .on_press(Message::StoreSelectApp(None)),
            container(text("")).width(Length::Fill),
            text(format!("ID: {}", app.app_id))
                .size(11.5)
                .color(p.text_muted),
        ]
        .align_y(Alignment::Center);

        let mut action_row = row![].spacing(10);
        if is_busy {
            action_row = action_row.push(
                button(text("Выполняется...").size(13).color(p.text_secondary))
                    .padding([9, 18])
                    .style(topbar_pill_button(p, true)),
            );
        } else if app.installed {
            action_row = action_row
                .push(
                    button(
                        row![
                            icons::ic_play(13.0, Color::WHITE),
                            text("Запустить").size(13).color(Color::WHITE),
                        ]
                        .spacing(6)
                        .align_y(Alignment::Center),
                    )
                    .padding([9, 20])
                    .style(accent_pill_button(p))
                    .on_press(Message::StoreLaunchApp(app_id.clone())),
                )
                .push(
                    button(
                        row![
                            icons::ic_trash(13.0, Color::from_rgb8(248, 113, 113)),
                            text("Удалить")
                                .size(13)
                                .color(Color::from_rgb8(248, 113, 113)),
                        ]
                        .spacing(6)
                        .align_y(Alignment::Center),
                    )
                    .padding([9, 16])
                    .style(topbar_pill_button(p, false))
                    .on_press(Message::StoreUninstallApp(app_id)),
                );
        } else {
            action_row = action_row.push(
                button(
                    row![
                        icons::ic_download(14.0, Color::WHITE),
                        text("Установить из Flathub").size(13).color(Color::WHITE),
                    ]
                    .spacing(7)
                    .align_y(Alignment::Center),
                )
                .padding([9, 22])
                .style(accent_pill_button(p))
                .on_press(Message::StoreInstallApp(app_id)),
            );
        }

        let hero_card = container(
            row![
                icons::store_app_icon(app.icon, 78.0),
                column![
                    row![
                        text(app.name.clone()).size(22).color(p.text_primary),
                        if app.verified {
                            container(
                                row![
                                    icons::ic_shield(12.0, p.accent_soft),
                                    text("Проверено Flathub")
                                        .size(11)
                                        .color(p.accent_soft),
                                ]
                                .spacing(5)
                                .align_y(Alignment::Center),
                            )
                            .padding([4, 10])
                            .style(pill_container_style(p))
                        } else {
                            container(text("Flathub").size(11).color(p.text_muted))
                                .padding([4, 10])
                                .style(pill_container_style(p))
                        },
                    ]
                    .spacing(10)
                    .align_y(Alignment::Center),
                    text(format!("{} • {}", app.developer, app.category.title_ru()))
                        .size(13)
                        .color(p.text_secondary),
                    action_row,
                ]
                .spacing(8)
                .width(Length::Fill),
            ]
            .spacing(20)
            .align_y(Alignment::Center)
            .padding(20),
        )
        .width(Length::Fill)
        .style(card_style(p));

        // 4 compact spec metrics
        let metric_box = |label: &'static str, value: String| -> Element<'a, Message> {
            container(
                column![
                    text(label).size(10.5).color(p.text_muted),
                    text(value).size(14).color(p.text_primary),
                ]
                .spacing(4)
                .padding(12),
            )
            .width(Length::Fill)
            .style(card_style(p))
            .into()
        };

        let metrics = row![
            metric_box("РЕЙТИНГ", format!("★ {}", app.rating)),
            metric_box("ВЕРСИЯ", app.version.clone()),
            metric_box("РАЗМЕР", app.download_size.clone()),
            metric_box("ФОРМАТ", format!("Flatpak ({})", app.origin)),
        ]
        .spacing(10);

        let desc_card = container(
            column![
                text("О приложении").size(14).color(p.text_primary),
                text(app.description.clone())
                    .size(13)
                    .color(p.text_secondary),
            ]
            .spacing(8)
            .padding(16),
        )
        .width(Length::Fill)
        .style(card_style(p));

        let mut perm_chips = row![].spacing(8);
        for perm in &app.permissions {
            perm_chips = perm_chips.push(
                container(
                    row![
                        icons::ic_shield(11.0, p.accent_soft),
                        text(perm.clone()).size(11.5).color(p.text_primary),
                    ]
                    .spacing(5)
                    .align_y(Alignment::Center),
                )
                .padding([5, 11])
                .style(pill_container_style(p)),
            );
        }

        let sandbox_card = container(
            column![
                text("Разрешения")
                    .size(14)
                    .color(p.text_primary),
                text("Приложение работает в изоляции и не может менять систему.")
                    .size(12)
                    .color(p.text_muted),
                perm_chips,
            ]
            .spacing(10)
            .padding(16),
        )
        .width(Length::Fill)
        .style(card_style(p));

        scrollable(
            column![back_row, hero_card, metrics, desc_card, sandbox_card].spacing(12),
        )
        .height(Length::Fill)
        .into()
    }

    fn view_store_updates_body<'a>(
        &'a self,
        p: GlassPalette,
        all_apps: &[StoreApp],
    ) -> Element<'a, Message> {
        let installed: Vec<&StoreApp> = all_apps.iter().filter(|a| a.installed).collect();
        let updating = self.store_busy_id.as_deref() == Some("__update__");

        let update_card = container(
            row![
                column![
                    text("Обновления Flathub").size(16).color(p.text_primary),
                    text(format!(
                        "Установлено приложений: {} • Хранилище: {}",
                        installed.len(),
                        self.flatpak_status.storage_dir
                    ))
                    .size(12)
                    .color(p.text_secondary),
                ]
                .spacing(4)
                .width(Length::Fill),
                button(
                    text(if updating {
                        "Обновление..."
                    } else {
                        "Обновить все приложения"
                    })
                    .size(12.5)
                    .color(Color::WHITE),
                )
                .padding([9, 18])
                .style(accent_pill_button(p))
                .on_press(Message::StoreUpdateAll),
            ]
            .spacing(14)
            .align_y(Alignment::Center)
            .padding(18),
        )
        .width(Length::Fill)
        .style(card_style(p));

        let custom_card = container(
            column![
                text("Установить по ID")
                    .size(14)
                    .color(p.text_primary),
                text("Например: org.keepassxc.KeePassXC или путь к файлу .flatpakref.")
                    .size(12)
                    .color(p.text_muted),
                row![
                    text_input(
                        "ID приложения или путь к .flatpakref",
                        &self.store_custom_id,
                    )
                    .on_input(Message::StoreCustomIdChanged)
                    .on_submit(Message::StoreInstallCustomId)
                    .padding([8, 12])
                    .size(13)
                    .style(glass_input_style(p))
                    .width(Length::Fill),
                    button(text("Установить").size(12.5).color(Color::WHITE))
                        .padding([9, 18])
                        .style(accent_pill_button(p))
                        .on_press(Message::StoreInstallCustomId),
                ]
                .spacing(10)
                .align_y(Alignment::Center),
            ]
            .spacing(10)
            .padding(18),
        )
        .width(Length::Fill)
        .style(card_style(p));

        let mut col = column![update_card, custom_card].spacing(14);
        if !installed.is_empty() {
            col = col.push(
                text("Установленные")
                    .size(14)
                    .color(p.text_primary),
            );
            for app in installed {
                let id_run = app.app_id.clone();
                let id_rm = app.app_id.clone();
                col = col.push(
                    container(
                        row![
                            icons::store_app_icon(app.icon, 36.0),
                            column![
                                text(app.name.clone()).size(13).color(p.text_primary),
                                text(format!("{} • v{} • {}", app.app_id, app.version, app.download_size))
                                    .size(11)
                                    .color(p.text_muted),
                            ]
                            .spacing(2)
                            .width(Length::Fill),
                            button(text("Открыть").size(11.5).color(Color::WHITE))
                                .padding([6, 14])
                                .style(accent_pill_button(p))
                                .on_press(Message::StoreLaunchApp(id_run)),
                            button(
                                text("Удалить")
                                    .size(11.5)
                                    .color(Color::from_rgb8(248, 113, 113)),
                            )
                            .padding([6, 12])
                            .style(topbar_pill_button(p, false))
                            .on_press(Message::StoreUninstallApp(id_rm)),
                        ]
                        .spacing(10)
                        .align_y(Alignment::Center)
                        .padding(12),
                    )
                    .width(Length::Fill)
                    .style(card_style(p)),
                );
            }
        }

        scrollable(col).height(Length::Fill).into()
    }

    fn view_settings_window(
        &self,
        p: GlassPalette,
        win: &WindowInstance,
        focused: bool,
    ) -> Element<'_, Message> {
        let header = self.view_draggable_headerbar(
            p,
            win,
            row![
                icons::app_settings(16.0),
                text("Настройки системы").size(13).color(p.text_primary),
            ]
            .spacing(8)
            .align_y(Alignment::Center)
            .into(),
            text(self.settings_tab.label())
                .size(12.5)
                .color(p.text_secondary)
                .into(),
            button(text("Обновить").size(11.5).color(p.text_primary))
                .padding([4, 11])
                .style(topbar_pill_button(p, false))
                .on_press(Message::SettingsRefreshHardware)
                .into(),
        );

        // ---- Left Sidebar (macOS Sequoia + GNOME 47 style) ----
        let profile_active = self.settings_tab == SettingsTab::User;
        let profile_card = button(
            row![
                icons::user_avatar(self.sys_settings.avatar_id, 40.0),
                column![
                    text(&self.user_name).size(13).color(p.text_primary),
                    text(format!(
                        "{} • WiLi OS 0.5",
                        truncate_label(&self.sys_report.hostname, 12)
                    ))
                    .size(10.5)
                    .color(p.text_muted),
                ]
                .spacing(2)
                .width(Length::Fill),
            ]
            .spacing(10)
            .align_y(Alignment::Center)
            .padding([6, 8]),
        )
        .width(Length::Fill)
        .style(file_tile_button(p, profile_active))
        .on_press(Message::SetSettingsTab(SettingsTab::User));

        let search_box = container(
            row![
                icons::ic_search(13.0, p.text_muted),
                text_input("Поиск настроек…", &self.settings_search)
                    .on_input(Message::SettingsSearchChanged)
                    .padding([5, 4])
                    .size(12)
                    .style(borderless_input_style(p))
                    .width(Length::Fill),
            ]
            .spacing(6)
            .align_y(Alignment::Center)
            .padding([2, 10]),
        )
        .style(pill_container_style(p));

        let q_lower = self.settings_search.trim().to_lowercase();
        let mut nav_col = column![].spacing(2);
        let mut shown_tabs = 0usize;
        for &tab in SettingsTab::ALL {
            if !tab.matches_query(&q_lower) {
                continue;
            }
            // Subtle group dividers matching macOS/GNOME visual rhythm
            if q_lower.is_empty()
                && matches!(tab, SettingsTab::Network | SettingsTab::Appearance | SettingsTab::Apps)
            {
                nav_col = nav_col.push(
                    container(text(""))
                        .width(Length::Fill)
                        .height(Length::Fixed(1.0))
                        .style(divider_v(p)),
                );
            }
            let active = self.settings_tab == tab;
            nav_col = nav_col.push(
                button(
                    row![
                        icons::settings_badge(tab.badge(), 20.0),
                        text(tab.label()).size(12.5).color(if active {
                            p.text_primary
                        } else {
                            p.text_secondary
                        }),
                    ]
                    .spacing(10)
                    .align_y(Alignment::Center),
                )
                .width(Length::Fill)
                .padding([5, 10])
                .style(sidebar_item_button(p, active))
                .on_press(Message::SetSettingsTab(tab)),
            );
            shown_tabs += 1;
        }
        if shown_tabs == 0 {
            nav_col = nav_col.push(
                text("Ничего не найдено")
                    .size(12)
                    .color(p.text_muted),
            );
        }

        let sidebar = container(
            column![
                profile_card,
                search_box,
                scrollable(nav_col).height(Length::Fill),
            ]
            .spacing(10)
            .padding([12, 12]),
        )
        .width(Length::Fixed(248.0))
        .height(Length::Fill)
        .style(sidebar_style(p));

        // ---- Right Content Pane ----
        let page_header = row![
            icons::settings_badge(self.settings_tab.badge(), 32.0),
            column![
                text(self.settings_tab.label())
                    .size(18)
                    .color(p.text_primary),
                text(self.settings_tab.subtitle())
                    .size(11.5)
                    .color(p.text_muted),
            ]
            .spacing(2)
            .width(Length::Fill),
        ]
        .spacing(12)
        .align_y(Alignment::Center);

        let page_content: Element<'_, Message> = match self.settings_tab {
            SettingsTab::User => self.view_settings_user_page(p),
            SettingsTab::Network => self.view_settings_network_page(p),
            SettingsTab::Bluetooth => self.view_settings_bluetooth_page(p),
            SettingsTab::RemoteAccess => self.view_settings_remote_page(p),
            SettingsTab::Appearance => self.view_settings_appearance_page(p),
            SettingsTab::Panels => self.view_settings_panels_page(p),
            SettingsTab::Display => self.view_settings_display_page(p),
            SettingsTab::Sound => self.view_settings_sound_page(p),
            SettingsTab::Power => self.view_settings_power_page(p),
            SettingsTab::Input => self.view_settings_input_page(p),
            SettingsTab::Storage => self.view_settings_storage_page(p),
            SettingsTab::Apps => self.view_settings_apps_page(p),
            SettingsTab::DateTime => self.view_settings_datetime_page(p),
            SettingsTab::Updates => self.view_settings_updates_page(p),
            SettingsTab::About => self.view_settings_about_page(p),
        };

        let right_pane = container(
            column![
                page_header,
                scrollable(
                    container(page_content).padding(Padding {
                        top: 0.0,
                        right: 12.0,
                        bottom: 12.0,
                        left: 0.0,
                    })
                )
                .height(Length::Fill),
            ]
            .spacing(16)
            .padding([18, 22]),
        )
        .width(Length::Fill)
        .height(Length::Fill);

        let split = row![sidebar, right_pane]
            .width(Length::Fill)
            .height(Length::Fill);

        let inner = column![header, split]
            .width(Length::Fill)
            .height(Length::Fill)
            .into();
        self.wrap_resizable_window(p, win, focused, inner)
    }

    fn view_settings_user_page(&self, p: GlassPalette) -> Element<'_, Message> {
        let cur_avatar_name = AVATAR_NAMES[self.sys_settings.avatar_id % AVATAR_NAMES.len()];
        let pw_status = if self.sys_settings.has_password() {
            "Пароль установлен (SHA-256)"
        } else {
            "Пароль не задан"
        };
        let auto_status = if self.sys_settings.auto_login {
            "Автовход включён"
        } else {
            "Вход через экран блокировки"
        };

        let hero_card = container(
            row![
                container(icons::user_avatar(self.sys_settings.avatar_id, 66.0))
                    .padding(2)
                    .style(move |_| container::Style {
                        border: Border {
                            color: p.accent,
                            width: 2.0,
                            radius: 999.0.into(),
                        },
                        ..Default::default()
                    }),
                column![
                    text(&self.user_name).size(20).color(p.text_primary),
                    text(format!(
                        "Администратор WiLi OS • Аватар: {cur_avatar_name} • {pw_status} • {auto_status}"
                    ))
                    .size(11.5)
                    .color(p.text_secondary),
                    text(format!("Профиль: C:\\Users\\{}", self.user_name))
                        .size(11)
                        .color(p.text_muted),
                ]
                .spacing(4)
                .width(Length::Fill),
                button(text("Экран блокировки").size(12).color(p.text_primary))
                    .padding([7, 13])
                    .style(topbar_pill_button(p, false))
                    .on_press(Message::LockScreen),
            ]
            .spacing(16)
            .align_y(Alignment::Center)
            .padding(16),
        )
        .width(Length::Fill)
        .style(card_style(p));

        // 20-Avatar Gallery (5 columns × 4 rows)
        let mut grid = column![
            row![
                text("Выбор аватарки (20 векторных стилей)")
                    .size(14)
                    .color(p.text_primary),
                container(text("")).width(Length::Fill),
                text(format!("Выбрано: {cur_avatar_name}"))
                    .size(11.5)
                    .color(p.accent_soft),
            ]
            .align_y(Alignment::Center),
        ]
        .spacing(10);

        for row_idx in 0..4 {
            let mut r = row![].spacing(8);
            for col_idx in 0..5 {
                let id = row_idx * 5 + col_idx;
                let selected = (self.sys_settings.avatar_id % AVATAR_NAMES.len()) == id;
                r = r.push(
                    button(
                        column![
                            icons::user_avatar(id, 46.0),
                            text(AVATAR_NAMES[id]).size(10.5).color(if selected {
                                p.text_primary
                            } else {
                                p.text_muted
                            }),
                        ]
                        .spacing(5)
                        .align_x(Alignment::Center)
                        .width(Length::Fill),
                    )
                    .width(Length::Fill)
                    .padding([8, 4])
                    .style(file_tile_button(p, selected))
                    .on_press(Message::SettingsSelectAvatar(id)),
                );
            }
            grid = grid.push(r);
        }
        let avatar_card = container(grid.padding(16))
            .width(Length::Fill)
            .style(card_style(p));

        // Username Change + Auto-Login card
        let profile_card = container(
            column![
                text("Учётная запись и автоматический вход")
                    .size(14)
                    .color(p.text_primary),
                row![
                    column![
                        text("Имя пользователя").size(13).color(p.text_primary),
                        text("Отображается на экране входа, в Настройках и папке C:\\Users")
                            .size(11)
                            .color(p.text_muted),
                    ]
                    .spacing(2)
                    .width(Length::Fill),
                    text_input("Имя пользователя", &self.user_name_input)
                        .on_input(Message::SettingsUserNameChanged)
                        .on_submit(Message::SettingsApplyUserName)
                        .padding([7, 10])
                        .size(12.5)
                        .style(glass_input_style(p))
                        .width(Length::Fixed(210.0)),
                    button(text("Сохранить имя").size(12).color(Color::WHITE))
                        .padding([7, 14])
                        .style(accent_pill_button(p))
                        .on_press(Message::SettingsApplyUserName),
                ]
                .spacing(10)
                .align_y(Alignment::Center),
                container(text(""))
                    .width(Length::Fill)
                    .height(Length::Fixed(1.0))
                    .style(divider_v(p)),
                settings_toggle_row(
                    p,
                    "Автоматический вход при запуске WiLi OS",
                    "Если выключить, при старте системы откроется экран блокировки с запросом входа/пароля",
                    self.sys_settings.auto_login,
                    Message::SettingsToggleAutoLogin,
                ),
            ]
            .spacing(12)
            .padding(16),
        )
        .width(Length::Fill)
        .style(card_style(p));

        // Password Management card
        let has_pw = self.sys_settings.has_password();
        let hide_pw = !self.show_settings_password;
        let mut pw_col = column![
            row![
                text(if has_pw {
                    "Смена или удаление пароля"
                } else {
                    "Установить пароль учётной записи"
                })
                .size(14)
                .color(p.text_primary),
                container(text("")).width(Length::Fill),
                text(pw_status)
                    .size(11.5)
                    .color(if has_pw { p.ok } else { p.text_muted }),
                button(
                    text(if self.show_settings_password {
                        "Скрыть"
                    } else {
                        "Показать"
                    })
                    .size(11)
                    .color(p.text_primary),
                )
                .padding([4, 10])
                .style(topbar_pill_button(p, self.show_settings_password))
                .on_press(Message::SettingsToggleShowPassword),
            ]
            .spacing(8)
            .align_y(Alignment::Center),
        ]
        .spacing(10);

        if has_pw {
            pw_col = pw_col.push(
                text_input("Текущий пароль", &self.cur_password_input)
                    .on_input(Message::SettingsCurPasswordChanged)
                    .secure(hide_pw)
                    .padding([7, 10])
                    .size(12.5)
                    .style(glass_input_style(p))
                    .width(Length::Fill),
            );
        }

        pw_col = pw_col.push(
            row![
                text_input("Новый пароль (мин. 4 символа)", &self.new_password_input)
                    .on_input(Message::SettingsNewPasswordChanged)
                    .secure(hide_pw)
                    .padding([7, 10])
                    .size(12.5)
                    .style(glass_input_style(p))
                    .width(Length::Fill),
                text_input("Повторите новый пароль", &self.confirm_password_input)
                    .on_input(Message::SettingsConfirmPasswordChanged)
                    .on_submit(Message::SettingsApplyPassword)
                    .secure(hide_pw)
                    .padding([7, 10])
                    .size(12.5)
                    .style(glass_input_style(p))
                    .width(Length::Fill),
            ]
            .spacing(8),
        );

        let mut pw_btns = row![
            button(
                text(if has_pw {
                    "Сменить пароль"
                } else {
                    "Установить пароль"
                })
                .size(12)
                .color(Color::WHITE),
            )
            .padding([7, 16])
            .style(accent_pill_button(p))
            .on_press(Message::SettingsApplyPassword),
        ]
        .spacing(8);

        if has_pw {
            pw_btns = pw_btns.push(
                button(
                    text("Удалить пароль")
                        .size(12)
                        .color(Color::from_rgb8(248, 113, 113)),
                )
                .padding([7, 14])
                .style(topbar_pill_button(p, false))
                .on_press(Message::SettingsRemovePassword),
            );
        }
        pw_col = pw_col.push(pw_btns);

        let password_card = container(pw_col.padding(16))
            .width(Length::Fill)
            .style(card_style(p));

        column![hero_card, profile_card, password_card, avatar_card]
            .spacing(14)
            .width(Length::Fill)
            .into()
    }

    fn view_settings_network_page(&self, p: GlassPalette) -> Element<'_, Message> {
        let wifi_status = match (&self.wireless.wifi_iface, &self.wireless.wifi_connected_ssid) {
            (Some(iface), Some(ssid)) => format!(
                "Адаптер: {iface} • Подключено к «{ssid}» ({})",
                self.wireless.wifi_ip.as_deref().unwrap_or("DHCP")
            ),
            (Some(iface), None) => format!("Адаптер: {iface} • Не подключено"),
            (None, _) => "Wi-Fi адаптер не обнаружен (/sys/class/net/*/wireless)".to_string(),
        };

        let mut wifi_list = column![].spacing(6);
        if self.wireless.networks.is_empty() {
            wifi_list = wifi_list.push(
                text(if self.wireless_busy {
                    "Сканирование Wi-Fi сетей…"
                } else {
                    "Нажмите «Сканировать» для поиска ближайших Wi-Fi сетей."
                })
                .size(12)
                .color(p.text_muted),
            );
        } else {
            for net in self.wireless.networks.iter().take(10) {
                let selected = self.wifi_selected_ssid == net.ssid;
                let ssid_clone = net.ssid.clone();
                let sec_label = if net.connected {
                    "Подключено"
                } else if net.secured {
                    "WPA2/WPA3"
                } else {
                    "Открытая"
                };
                wifi_list = wifi_list.push(
                    button(
                        row![
                            icons::ic_wifi(
                                14.0,
                                if net.connected { p.ok } else { p.accent_soft }
                            ),
                            column![
                                text(&net.ssid).size(12.5).color(p.text_primary),
                                text(format!("{sec_label} • сигнал {}%", net.signal_pct))
                                    .size(10.5)
                                    .color(if net.connected { p.ok } else { p.text_muted }),
                            ]
                            .spacing(1)
                            .width(Length::Fill),
                            text(if selected { "Выбрано" } else { "Выбрать" })
                                .size(11)
                                .color(p.accent_soft),
                        ]
                        .spacing(8)
                        .align_y(Alignment::Center),
                    )
                    .width(Length::Fill)
                    .padding([8, 10])
                    .style(sidebar_item_button(p, selected || net.connected))
                    .on_press(Message::WifiSelectSsid(ssid_clone)),
                );
            }
        }

        let wifi_card = container(
            column![
                row![
                    icons::ic_wifi(16.0, p.accent_soft),
                    text("Беспроводная сеть (Wi-Fi)").size(14).color(p.text_primary),
                    container(text("")).width(Length::Fill),
                    button(text("Сканировать").size(11.5).color(p.text_primary))
                        .padding([5, 12])
                        .style(topbar_pill_button(p, false))
                        .on_press(Message::WirelessRefresh),
                ]
                .spacing(8)
                .align_y(Alignment::Center),
                text(wifi_status).size(11.5).color(p.text_secondary),
                wifi_list,
                row![
                    text_input("Имя сети (SSID)", &self.wifi_selected_ssid)
                        .on_input(Message::WifiSelectSsid)
                        .padding([7, 10])
                        .size(12)
                        .style(glass_input_style(p))
                        .width(Length::Fill),
                    text_input("Пароль Wi-Fi (пусто для открытой)", &self.wifi_password)
                        .on_input(Message::WifiPasswordChanged)
                        .on_submit(Message::WifiConnectSubmit)
                        .secure(true)
                        .padding([7, 10])
                        .size(12)
                        .style(glass_input_style(p))
                        .width(Length::Fill),
                    button(
                        text(if self.wireless_busy {
                            "Подключение…"
                        } else {
                            "Подключить"
                        })
                        .size(12)
                        .color(Color::WHITE),
                    )
                    .padding([7, 16])
                    .style(accent_pill_button(p))
                    .on_press(Message::WifiConnectSubmit),
                ]
                .spacing(8)
                .align_y(Alignment::Center),
            ]
            .spacing(10)
            .padding(16),
        )
        .width(Length::Fill)
        .style(card_style(p));

        // Ethernet & Network Interfaces card
        let mut iface_col = column![
            text("Сетевые интерфейсы (Ethernet / Wi-Fi / USB-LAN)")
                .size(13.5)
                .color(p.text_primary),
        ]
        .spacing(8);
        if self.sys_report.net_ifaces.is_empty() {
            iface_col = iface_col.push(
                text("Сетевые интерфейсы не найдены").size(12).color(p.text_muted),
            );
        } else {
            for iface in &self.sys_report.net_ifaces {
                let kind = if iface.is_wifi { "Wi-Fi" } else { "Ethernet" };
                let speed = iface
                    .speed_mbps
                    .map(|s| format!(" • {s} Мбит/с"))
                    .unwrap_or_default();
                let ip_str = iface.ipv4.as_deref().unwrap_or("нет IP");
                let up = iface.operstate == "up";
                iface_col = iface_col.push(
                    container(
                        row![
                            column![
                                text(format!("{} ({kind})", iface.name))
                                    .size(12.5)
                                    .color(p.text_primary),
                                text(format!(
                                    "{} • IP: {ip_str} • MAC: {}{speed}",
                                    if up { "Активен" } else { &iface.operstate },
                                    iface.mac
                                ))
                                .size(11)
                                .color(if up { p.ok } else { p.text_muted }),
                            ]
                            .spacing(2)
                            .width(Length::Fill),
                            button(text("Обновить DHCP").size(11).color(p.text_primary))
                                .padding([5, 10])
                                .style(topbar_pill_button(p, false))
                                .on_press(Message::SettingsRenewDhcp(iface.name.clone())),
                        ]
                        .spacing(10)
                        .align_y(Alignment::Center)
                        .padding([8, 12]),
                    )
                    .style(pill_container_style(p)),
                );
            }
        }
        let ifaces_card = container(iface_col.padding(16))
            .width(Length::Fill)
            .style(card_style(p));

        // DNS Servers card
        let active_dns = if self.sys_report.dns_servers.is_empty() {
            "не заданы".to_string()
        } else {
            self.sys_report.dns_servers.join(", ")
        };
        let dns_card = container(
            column![
                text("DNS-серверы (/etc/resolv.conf)")
                    .size(13.5)
                    .color(p.text_primary),
                text(format!("Текущие DNS: {active_dns}"))
                    .size(11.5)
                    .color(p.text_muted),
                row![
                    text_input("Основной DNS (1.1.1.1)", &self.dns_primary_input)
                        .on_input(Message::SettingsDnsPrimaryChanged)
                        .padding([7, 10])
                        .size(12)
                        .style(glass_input_style(p))
                        .width(Length::Fill),
                    text_input("Резервный DNS (8.8.8.8)", &self.dns_secondary_input)
                        .on_input(Message::SettingsDnsSecondaryChanged)
                        .padding([7, 10])
                        .size(12)
                        .style(glass_input_style(p))
                        .width(Length::Fill),
                    button(text("Сохранить DNS").size(12).color(Color::WHITE))
                        .padding([7, 14])
                        .style(accent_pill_button(p))
                        .on_press(Message::SettingsApplyDns),
                ]
                .spacing(8)
                .align_y(Alignment::Center),
            ]
            .spacing(10)
            .padding(16),
        )
        .width(Length::Fill)
        .style(card_style(p));

        // Firewall quick card linking to standalone «Брандмауэр WiLi OS» program
        let fw_card = container(
            row![
                icons::app_firewall(36.0),
                column![
                    text("Брандмауэр WiLi OS (nftables)")
                        .size(13.5)
                        .color(p.text_primary),
                    text(if self.remote_runtime.fw_enabled {
                        format!(
                            "Защита активна • профиль «{}» • правил: {}",
                            self.remote_runtime.fw_profile_label,
                            self.remote_runtime.fw_active_rules
                        )
                    } else {
                        "Брандмауэр отключён • нажмите, чтобы настроить защиту сети".to_string()
                    })
                    .size(11.5)
                    .color(if self.remote_runtime.fw_enabled {
                        p.ok
                    } else {
                        Color::from_rgb8(245, 158, 11)
                    }),
                ]
                .spacing(2)
                .width(Length::Fill),
                button(text("Открыть Брандмауэр").size(12).color(Color::WHITE))
                    .padding([7, 14])
                    .style(accent_pill_button(p))
                    .on_press(Message::LaunchFirewallApp),
            ]
            .spacing(12)
            .align_y(Alignment::Center)
            .padding(16),
        )
        .width(Length::Fill)
        .style(card_style(p));

        column![wifi_card, ifaces_card, dns_card, fw_card]
            .spacing(14)
            .width(Length::Fill)
            .into()
    }

    fn view_settings_bluetooth_page(&self, p: GlassPalette) -> Element<'_, Message> {
        let bt_status_text = if !self.wireless.bt_available {
            "Bluetooth-адаптер не обнаружен (/sys/class/bluetooth)"
        } else if self.wireless.bt_powered {
            "Bluetooth включён • служба BlueZ (bluetoothd) активна"
        } else {
            "Bluetooth выключен"
        };

        let header_card = container(
            row![
                icons::ic_bluetooth(
                    20.0,
                    if self.wireless.bt_powered {
                        p.ok
                    } else {
                        p.text_muted
                    }
                ),
                column![
                    text("Адаптер Bluetooth").size(14).color(p.text_primary),
                    text(bt_status_text).size(11.5).color(p.text_secondary),
                ]
                .spacing(2)
                .width(Length::Fill),
                button(
                    text(if self.wireless.bt_powered {
                        "Выключить"
                    } else {
                        "Включить"
                    })
                    .size(12)
                    .color(Color::WHITE),
                )
                .padding([7, 14])
                .style(accent_pill_button(p))
                .on_press(Message::BluetoothTogglePower),
                button(text("Поиск устройств (4с)").size(12).color(p.text_primary))
                    .padding([7, 14])
                    .style(topbar_pill_button(p, false))
                    .on_press(Message::BluetoothScan),
            ]
            .spacing(10)
            .align_y(Alignment::Center)
            .padding(16),
        )
        .width(Length::Fill)
        .style(card_style(p));

        let mut bt_list = column![
            text("Сопряжённые и найденные устройства")
                .size(13.5)
                .color(p.text_primary),
        ]
        .spacing(8);

        if self.wireless.bt_devices.is_empty() {
            bt_list = bt_list.push(
                text("Устройства не найдены. Включите Bluetooth и нажмите «Поиск устройств (4с)».")
                    .size(12)
                    .color(p.text_muted),
            );
        } else {
            for dev in &self.wireless.bt_devices {
                let mac_btn = dev.mac.clone();
                let btn = if dev.connected {
                    button(text("Отключить").size(11.5).color(p.text_primary))
                        .padding([6, 12])
                        .style(topbar_pill_button(p, false))
                        .on_press(Message::BluetoothDisconnect(mac_btn))
                } else {
                    button(text("Подключить").size(11.5).color(Color::WHITE))
                        .padding([6, 12])
                        .style(accent_pill_button(p))
                        .on_press(Message::BluetoothConnect(mac_btn))
                };
                bt_list = bt_list.push(
                    container(
                        row![
                            icons::ic_bluetooth(
                                15.0,
                                if dev.connected { p.ok } else { p.accent_soft }
                            ),
                            column![
                                text(&dev.name).size(13).color(p.text_primary),
                                text(format!(
                                    "{} • {}",
                                    dev.mac,
                                    if dev.connected {
                                        "Подключено"
                                    } else if dev.paired {
                                        "Сопряжено"
                                    } else {
                                        "Доступно для сопряжения"
                                    }
                                ))
                                .size(11)
                                .color(if dev.connected { p.ok } else { p.text_muted }),
                            ]
                            .spacing(2)
                            .width(Length::Fill),
                            btn,
                        ]
                        .spacing(10)
                        .align_y(Alignment::Center)
                        .padding([10, 14]),
                    )
                    .style(pill_container_style(p)),
                );
            }
        }

        let devices_card = container(bt_list.padding(16))
            .width(Length::Fill)
            .style(card_style(p));

        column![header_card, devices_card]
            .spacing(14)
            .width(Length::Fill)
            .into()
    }

    fn view_settings_remote_page(&self, p: GlassPalette) -> Element<'_, Message> {
        let primary_ip = self.remote_runtime.primary_ip().to_string();

        // ---- 1. Network Addresses & Standalone Firewall Integration Card ----
        let mut ip_chips = row![].spacing(6).align_y(Alignment::Center);
        if self.remote_runtime.local_ips.is_empty() {
            ip_chips = ip_chips.push(
                container(
                    text("Локальный IP не назначен (127.0.0.1)")
                        .size(11.5)
                        .color(p.text_muted),
                )
                .padding([4, 10])
                .style(pill_container_style(p)),
            );
        } else {
            for ip in self.remote_runtime.local_ips.iter().take(4) {
                let ip_clone = ip.clone();
                ip_chips = ip_chips.push(
                    button(text(format!("IP: {ip}")).size(11.5).color(p.accent_soft))
                        .padding([4, 10])
                        .style(topbar_pill_button(p, false))
                        .on_press(Message::RemoteCopyText(ip_clone)),
                );
            }
        }

        let fw_status_text = if self.remote_runtime.fw_enabled {
            format!(
                "Брандмауэр nftables активен • профиль «{}» • активных правил: {}",
                self.remote_runtime.fw_profile_label, self.remote_runtime.fw_active_rules
            )
        } else {
            "Брандмауэр nftables отключён — входящие порты не фильтруются".to_string()
        };

        let overview_card = container(
            column![
                row![
                    icons::app_firewall(36.0),
                    column![
                        text("Удалённый доступ и Брандмауэр WiLi OS")
                            .size(14)
                            .color(p.text_primary),
                        text(fw_status_text)
                            .size(11.5)
                            .color(if self.remote_runtime.fw_enabled {
                                p.ok
                            } else {
                                Color::from_rgb8(245, 158, 11)
                            }),
                    ]
                    .spacing(2)
                    .width(Length::Fill),
                    button(
                        row![
                            icons::ic_shield(14.0, Color::WHITE),
                            text("Брандмауэр WiLi OS").size(12).color(Color::WHITE),
                        ]
                        .spacing(6)
                        .align_y(Alignment::Center),
                    )
                    .padding([7, 14])
                    .style(accent_pill_button(p))
                    .on_press(Message::LaunchFirewallApp),
                ]
                .spacing(10)
                .align_y(Alignment::Center),
                row![
                    text("Адреса этого ПК:")
                        .size(11.5)
                        .color(p.text_secondary),
                    ip_chips,
                    container(text("")).width(Length::Fill),
                    button(text("Проверить статус").size(11).color(p.text_primary))
                        .padding([4, 10])
                        .style(topbar_pill_button(p, false))
                        .on_press(Message::RemoteRefresh),
                ]
                .spacing(8)
                .align_y(Alignment::Center),
                container(text(""))
                    .width(Length::Fill)
                    .height(Length::Fixed(1.0))
                    .style(divider_v(p)),
                settings_toggle_row(
                    p,
                    "Автоматически открывать порты в брандмауэре",
                    "При включении или отключении SSH / RDP / VNC правила nftables обновляются автоматически",
                    self.remote_cfg.auto_open_firewall,
                    Message::RemoteToggleAutoFirewall,
                ),
            ]
            .spacing(10)
            .padding(16),
        )
        .width(Length::Fill)
        .style(card_style(p));

        // ---- 2. SSH Server (Dropbear) Card ----
        let ssh_status_line = if self.remote_cfg.ssh_enabled {
            if self.remote_runtime.ssh_listening {
                format!(
                    "Активен (Dropbear) • слушает TCP :{} • ключей: {}",
                    self.remote_cfg.ssh_port,
                    self.remote_runtime.authorized_keys.len()
                )
            } else if self.remote_runtime.dropbear_installed {
                format!(
                    "Включён в конфигурации (TCP :{}) • ожидает прав root / среды WiLi OS",
                    self.remote_cfg.ssh_port
                )
            } else {
                format!(
                    "Включён в конфигурации (TCP :{}) • демон dropbear запустится при загрузке WiLi OS",
                    self.remote_cfg.ssh_port
                )
            }
        } else {
            "Отключён • удалённый доступ по SSH заблокирован".to_string()
        };
        let ssh_cmd = if self.remote_cfg.ssh_port == 22 {
            format!("ssh root@{primary_ip}")
        } else {
            format!("ssh root@{primary_ip} -p {}", self.remote_cfg.ssh_port)
        };

        let mut ssh_keys_col = column![].spacing(6);
        if self.remote_runtime.authorized_keys.is_empty() {
            ssh_keys_col = ssh_keys_col.push(
                text("Доверенные SSH-ключи не добавлены (используется вход по паролю).")
                    .size(11)
                    .color(p.text_muted),
            );
        } else {
            for (idx, key_line) in self.remote_runtime.authorized_keys.iter().enumerate() {
                let parts: Vec<&str> = key_line.split_whitespace().collect();
                let algo = parts.first().copied().unwrap_or("ssh-key");
                let comment = parts.get(2).copied().unwrap_or("без комментария");
                let body = parts.get(1).copied().unwrap_or("");
                let short_body = if body.len() > 26 {
                    format!("{}…{}", &body[..14], &body[body.len() - 8..])
                } else {
                    body.to_string()
                };
                ssh_keys_col = ssh_keys_col.push(
                    container(
                        row![
                            column![
                                text(format!("{algo} • {comment}"))
                                    .size(11.5)
                                    .color(p.text_primary),
                                text(short_body).size(10.5).color(p.text_muted),
                            ]
                            .spacing(1)
                            .width(Length::Fill),
                            button(
                                text("Удалить")
                                    .size(11)
                                    .color(Color::from_rgb8(248, 113, 113)),
                            )
                            .padding([4, 10])
                            .style(topbar_pill_button(p, false))
                            .on_press(Message::RemoteRemoveSshKey(idx)),
                        ]
                        .spacing(8)
                        .align_y(Alignment::Center)
                        .padding([6, 10]),
                    )
                    .style(pill_container_style(p)),
                );
            }
        }

        let ssh_card = container(
            column![
                row![
                    icons::ic_code(16.0, if self.remote_cfg.ssh_enabled { p.ok } else { p.accent_soft }),
                    text("SSH-сервер (Защищённый удалённый терминал)")
                        .size(14)
                        .color(p.text_primary),
                    container(text("")).width(Length::Fill),
                    container(
                        text(if self.remote_cfg.ssh_enabled {
                            format!("ВКЛ :{}", self.remote_cfg.ssh_port)
                        } else {
                            "ВЫКЛ".to_string()
                        })
                        .size(11)
                        .color(if self.remote_cfg.ssh_enabled {
                            p.ok
                        } else {
                            p.text_muted
                        }),
                    )
                    .padding([3, 10])
                    .style(pill_container_style(p)),
                ]
                .spacing(8)
                .align_y(Alignment::Center),
                settings_toggle_row(
                    p,
                    "Включить SSH-сервер (Dropbear)",
                    &ssh_status_line,
                    self.remote_cfg.ssh_enabled,
                    Message::RemoteToggleSsh,
                ),
                row![
                    text("Порт TCP:").size(12).color(p.text_secondary),
                    text_input("22", &self.ssh_port_input)
                        .on_input(Message::RemoteSshPortChanged)
                        .on_submit(Message::RemoteApplySsh)
                        .padding([6, 10])
                        .size(12)
                        .style(glass_input_style(p))
                        .width(Length::Fixed(92.0)),
                    button(text("Применить").size(11.5).color(Color::WHITE))
                        .padding([6, 14])
                        .style(accent_pill_button(p))
                        .on_press(Message::RemoteApplySsh),
                    container(text("")).width(Length::Fill),
                    button(text(format!("Копировать: {ssh_cmd}")).size(11.5).color(p.accent_soft))
                        .padding([6, 12])
                        .style(topbar_pill_button(p, false))
                        .on_press(Message::RemoteCopyText(ssh_cmd.clone())),
                ]
                .spacing(8)
                .align_y(Alignment::Center),
                settings_toggle_row(
                    p,
                    "Разрешить вход по паролю",
                    "Если отключено — вход возможен только по публичному SSH-ключу (authorized_keys)",
                    self.remote_cfg.ssh_allow_password,
                    Message::RemoteToggleSshPassword,
                ),
                container(text(""))
                    .width(Length::Fill)
                    .height(Length::Fixed(1.0))
                    .style(divider_v(p)),
                text("Авторизованные SSH-ключи (/root/.ssh/authorized_keys)")
                    .size(12)
                    .color(p.text_primary),
                ssh_keys_col,
                row![
                    text_input(
                        "Вставьте ключ: ssh-ed25519 AAAA... user@host",
                        &self.ssh_key_input
                    )
                    .on_input(Message::RemoteSshKeyInputChanged)
                    .on_submit(Message::RemoteAddSshKey)
                    .padding([6, 10])
                    .size(11.5)
                    .style(glass_input_style(p))
                    .width(Length::Fill),
                    button(text("Добавить ключ").size(11.5).color(p.text_primary))
                        .padding([6, 12])
                        .style(topbar_pill_button(p, false))
                        .on_press(Message::RemoteAddSshKey),
                ]
                .spacing(8)
                .align_y(Alignment::Center),
            ]
            .spacing(10)
            .padding(16),
        )
        .width(Length::Fill)
        .style(card_style(p));

        // ---- 3. RDP Server (xrdp + winos-dwm loopback bridge) Card ----
        let rdp_status_line = if self.remote_cfg.rdp_enabled {
            let bridge_note = if self.remote_runtime.rdp_bridge_ready {
                format!("мост winos-dwm активен • клиентов: {}", self.remote_runtime.rdp_clients)
            } else {
                "мост winos-dwm :5901 готов к подключению".to_string()
            };
            if self.remote_runtime.rdp_listening {
                format!("Активен (xrdp) • TCP :{} • {bridge_note}", self.remote_cfg.rdp_port)
            } else if self.remote_runtime.xrdp_installed {
                format!("Включён (TCP :{}) • {bridge_note}", self.remote_cfg.rdp_port)
            } else {
                format!(
                    "Включён в конфигурации (TCP :{}) • xrdp запустится в среде WiLi OS",
                    self.remote_cfg.rdp_port
                )
            }
        } else {
            "Отключён • подключения Microsoft Remote Desktop (RDP) заблокированы".to_string()
        };
        let rdp_addr = format!("{primary_ip}:{}", self.remote_cfg.rdp_port);

        let rdp_card = container(
            column![
                row![
                    icons::ic_desktop(16.0, if self.remote_cfg.rdp_enabled { p.ok } else { p.accent_soft }),
                    text("RDP-сервер (Удалённый рабочий стол • xrdp)")
                        .size(14)
                        .color(p.text_primary),
                    container(text("")).width(Length::Fill),
                    container(
                        text(if self.remote_cfg.rdp_enabled {
                            format!("ВКЛ :{}", self.remote_cfg.rdp_port)
                        } else {
                            "ВЫКЛ".to_string()
                        })
                        .size(11)
                        .color(if self.remote_cfg.rdp_enabled {
                            p.ok
                        } else {
                            p.text_muted
                        }),
                    )
                    .padding([3, 10])
                    .style(pill_container_style(p)),
                ]
                .spacing(8)
                .align_y(Alignment::Center),
                settings_toggle_row(
                    p,
                    "Включить RDP-сервер (xrdp + мост winos-dwm)",
                    &rdp_status_line,
                    self.remote_cfg.rdp_enabled,
                    Message::RemoteToggleRdp,
                ),
                row![
                    text("Порт TCP:").size(12).color(p.text_secondary),
                    text_input("3389", &self.rdp_port_input)
                        .on_input(Message::RemoteRdpPortChanged)
                        .on_submit(Message::RemoteApplyRdp)
                        .padding([6, 10])
                        .size(12)
                        .style(glass_input_style(p))
                        .width(Length::Fixed(88.0)),
                    text_input(
                        "Пароль RDP (пусто = прямой вход на экран блокировки)",
                        &self.rdp_password_input
                    )
                    .on_input(Message::RemoteRdpPasswordChanged)
                    .on_submit(Message::RemoteApplyRdp)
                    .secure(true)
                    .padding([6, 10])
                    .size(12)
                    .style(glass_input_style(p))
                    .width(Length::Fill),
                    button(text("Применить").size(11.5).color(Color::WHITE))
                        .padding([6, 14])
                        .style(accent_pill_button(p))
                        .on_press(Message::RemoteApplyRdp),
                ]
                .spacing(8)
                .align_y(Alignment::Center),
                settings_toggle_row(
                    p,
                    "Требовать шифрование TLS 1.2 / 1.3",
                    "Рекомендуется для безопасного подключения из Windows (mstsc.exe), Remmina и FreeRDP",
                    self.remote_cfg.rdp_require_tls,
                    Message::RemoteToggleRdpTls,
                ),
                row![
                    text("Подключайтесь из Windows «Подключение к удалённому рабочему столу» (mstsc.exe), Remmina или FreeRDP.")
                        .size(11)
                        .color(p.text_muted)
                        .width(Length::Fill),
                    button(text(format!("Копировать: {rdp_addr}")).size(11.5).color(p.accent_soft))
                        .padding([5, 11])
                        .style(topbar_pill_button(p, false))
                        .on_press(Message::RemoteCopyText(rdp_addr)),
                ]
                .spacing(8)
                .align_y(Alignment::Center),
            ]
            .spacing(10)
            .padding(16),
        )
        .width(Length::Fill)
        .style(card_style(p));

        // ---- 4. Native VNC Server (RFB 3.8 built into winos-dwm) Card ----
        let vnc_status_line = if self.remote_cfg.vnc_enabled {
            let auth_mode = if self.remote_cfg.vnc_password.is_empty() {
                "без пароля"
            } else {
                "пароль DES (RFC 6143)"
            };
            if self.remote_runtime.vnc_listening {
                format!(
                    "Активен (winos-dwm RFB 3.8) • TCP :{} • {auth_mode} • клиентов: {}",
                    self.remote_cfg.vnc_port, self.remote_runtime.vnc_clients
                )
            } else {
                format!(
                    "Включён (TCP :{}) • {auth_mode} • запускается внутри композитора winos-dwm",
                    self.remote_cfg.vnc_port
                )
            }
        } else {
            "Отключён • трансляция экрана по протоколу VNC (RFB 3.8) остановлена".to_string()
        };
        let vnc_uri = format!("vnc://{primary_ip}:{}", self.remote_cfg.vnc_port);

        let vnc_card = container(
            column![
                row![
                    icons::ic_computer(16.0, if self.remote_cfg.vnc_enabled { p.ok } else { p.accent_soft }),
                    text("VNC-сервер (Нативный RFB 3.8 в winos-dwm)")
                        .size(14)
                        .color(p.text_primary),
                    container(text("")).width(Length::Fill),
                    container(
                        text(if self.remote_cfg.vnc_enabled {
                            format!("ВКЛ :{}", self.remote_cfg.vnc_port)
                        } else {
                            "ВЫКЛ".to_string()
                        })
                        .size(11)
                        .color(if self.remote_cfg.vnc_enabled {
                            p.ok
                        } else {
                            p.text_muted
                        }),
                    )
                    .padding([3, 10])
                    .style(pill_container_style(p)),
                ]
                .spacing(8)
                .align_y(Alignment::Center),
                settings_toggle_row(
                    p,
                    "Включить VNC-сервер (Трансляция рабочего стола)",
                    &vnc_status_line,
                    self.remote_cfg.vnc_enabled,
                    Message::RemoteToggleVnc,
                ),
                row![
                    text("Порт TCP:").size(12).color(p.text_secondary),
                    text_input("5900", &self.vnc_port_input)
                        .on_input(Message::RemoteVncPortChanged)
                        .on_submit(Message::RemoteApplyVnc)
                        .padding([6, 10])
                        .size(12)
                        .style(glass_input_style(p))
                        .width(Length::Fixed(88.0)),
                    text_input(
                        "Пароль VNC (до 8 символов DES; пусто = без пароля)",
                        &self.vnc_password_input
                    )
                    .on_input(Message::RemoteVncPasswordChanged)
                    .on_submit(Message::RemoteApplyVnc)
                    .secure(true)
                    .padding([6, 10])
                    .size(12)
                    .style(glass_input_style(p))
                    .width(Length::Fill),
                    button(text("Применить").size(11.5).color(Color::WHITE))
                        .padding([6, 14])
                        .style(accent_pill_button(p))
                        .on_press(Message::RemoteApplyVnc),
                ]
                .spacing(8)
                .align_y(Alignment::Center),
                settings_toggle_row(
                    p,
                    "Режим «Только просмотр» (View-Only)",
                    "Блокирует ввод мыши и клавиатуры от удалённых VNC-клиентов",
                    self.remote_cfg.vnc_view_only,
                    Message::RemoteToggleVncViewOnly,
                ),
                row![
                    text("Работает напрямую с Wayland/DRM буфером без X11 • клиенты: TigerVNC, RealVNC, Remmina, macOS.")
                        .size(11)
                        .color(p.text_muted)
                        .width(Length::Fill),
                    button(text(format!("Копировать: {vnc_uri}")).size(11.5).color(p.accent_soft))
                        .padding([5, 11])
                        .style(topbar_pill_button(p, false))
                        .on_press(Message::RemoteCopyText(vnc_uri)),
                ]
                .spacing(8)
                .align_y(Alignment::Center),
            ]
            .spacing(10)
            .padding(16),
        )
        .width(Length::Fill)
        .style(card_style(p));

        column![overview_card, ssh_card, rdp_card, vnc_card]
            .spacing(14)
            .width(Length::Fill)
            .into()
    }

    fn view_settings_appearance_page(&self, p: GlassPalette) -> Element<'_, Message> {
        let dark_preview = button(
            column![
                container(
                    column![
                        row![
                            container(text("")).width(8).height(8).style(|_| container::Style {
                                background: Some(Background::Color(Color::from_rgb8(255, 95, 86))),
                                border: Border { radius: 4.0.into(), ..Default::default() },
                                ..Default::default()
                            }),
                            container(text("")).width(8).height(8).style(|_| container::Style {
                                background: Some(Background::Color(Color::from_rgb8(255, 189, 46))),
                                border: Border { radius: 4.0.into(), ..Default::default() },
                                ..Default::default()
                            }),
                            container(text("")).width(8).height(8).style(|_| container::Style {
                                background: Some(Background::Color(Color::from_rgb8(39, 201, 63))),
                                border: Border { radius: 4.0.into(), ..Default::default() },
                                ..Default::default()
                            }),
                        ]
                        .spacing(4),
                        container(text("")).height(10),
                        container(text(""))
                            .width(Length::Fill)
                            .height(10)
                            .style(|_| container::Style {
                                background: Some(Background::Color(Color::from_rgba8(255, 255, 255, 0.14))),
                                border: Border { radius: 4.0.into(), ..Default::default() },
                                ..Default::default()
                            }),
                    ]
                    .padding(10),
                )
                .width(Length::Fill)
                .height(Length::Fixed(72.0))
                .style(|_| container::Style {
                    background: Some(Background::Color(Color::from_rgb8(17, 24, 39))),
                    border: Border {
                        color: Color::from_rgba8(255, 255, 255, 0.16),
                        width: 1.0,
                        radius: 10.0.into(),
                    },
                    ..Default::default()
                }),
                row![
                    text("Тёмная тема").size(13).color(p.text_primary),
                    container(text("")).width(Length::Fill),
                    text(if self.dark_mode { "Активна" } else { "" })
                        .size(11)
                        .color(p.accent_soft),
                ]
                .align_y(Alignment::Center),
            ]
            .spacing(8),
        )
        .width(Length::Fill)
        .padding(12)
        .style(file_tile_button(p, self.dark_mode))
        .on_press(Message::SettingsSetDarkMode(true));

        let light_preview = button(
            column![
                container(
                    column![
                        row![
                            container(text("")).width(8).height(8).style(|_| container::Style {
                                background: Some(Background::Color(Color::from_rgb8(255, 95, 86))),
                                border: Border { radius: 4.0.into(), ..Default::default() },
                                ..Default::default()
                            }),
                            container(text("")).width(8).height(8).style(|_| container::Style {
                                background: Some(Background::Color(Color::from_rgb8(255, 189, 46))),
                                border: Border { radius: 4.0.into(), ..Default::default() },
                                ..Default::default()
                            }),
                            container(text("")).width(8).height(8).style(|_| container::Style {
                                background: Some(Background::Color(Color::from_rgb8(39, 201, 63))),
                                border: Border { radius: 4.0.into(), ..Default::default() },
                                ..Default::default()
                            }),
                        ]
                        .spacing(4),
                        container(text("")).height(10),
                        container(text(""))
                            .width(Length::Fill)
                            .height(10)
                            .style(|_| container::Style {
                                background: Some(Background::Color(Color::from_rgba8(15, 23, 42, 0.12))),
                                border: Border { radius: 4.0.into(), ..Default::default() },
                                ..Default::default()
                            }),
                    ]
                    .padding(10),
                )
                .width(Length::Fill)
                .height(Length::Fixed(72.0))
                .style(|_| container::Style {
                    background: Some(Background::Color(Color::from_rgb8(241, 245, 249))),
                    border: Border {
                        color: Color::from_rgba8(15, 23, 42, 0.14),
                        width: 1.0,
                        radius: 10.0.into(),
                    },
                    ..Default::default()
                }),
                row![
                    text("Светлая тема").size(13).color(p.text_primary),
                    container(text("")).width(Length::Fill),
                    text(if !self.dark_mode { "Активна" } else { "" })
                        .size(11)
                        .color(p.accent_soft),
                ]
                .align_y(Alignment::Center),
            ]
            .spacing(8),
        )
        .width(Length::Fill)
        .padding(12)
        .style(file_tile_button(p, !self.dark_mode))
        .on_press(Message::SettingsSetDarkMode(false));

        let theme_card = container(
            column![
                text("Стиль оформления").size(14).color(p.text_primary),
                row![dark_preview, light_preview].spacing(12),
            ]
            .spacing(12)
            .padding(16),
        )
        .width(Length::Fill)
        .style(card_style(p));

        let accent_card = container(
            row![
                column![
                    text("Акцентный цвет системы").size(14).color(p.text_primary),
                    text("Применяется ко всем кнопкам, слайдерам, фокусу и подсветке")
                        .size(11.5)
                        .color(p.text_muted),
                ]
                .spacing(2)
                .width(Length::Fill),
                row![
                    accent_swatch(AccentPreset::Ocean, self.accent),
                    accent_swatch(AccentPreset::Violet, self.accent),
                    accent_swatch(AccentPreset::Emerald, self.accent),
                    accent_swatch(AccentPreset::Coral, self.accent),
                ]
                .spacing(12),
            ]
            .spacing(14)
            .align_y(Alignment::Center)
            .padding(16),
        )
        .width(Length::Fill)
        .style(card_style(p));

        let has_custom = self.custom_wallpaper_handle.is_some();

        // Live Wallpapers card (2×2 grid: OVI Aurora default + 3 vector themes)
        let build_wp_card = |wp: LiveWallpaper| -> Element<'_, Message> {
            let active = !has_custom && self.sys_settings.wallpaper == wp;
            let preview_inner: Element<'_, Message> = if wp == LiveWallpaper::OviAurora {
                image(self.ovi_preview_handle.clone())
                    .width(Length::Fill)
                    .height(Length::Fill)
                    .content_fit(ContentFit::Fill)
                    .filter_method(image::FilterMethod::Linear)
                    .into()
            } else {
                LiveWallpaperCanvas {
                    kind: wp,
                    time: self.wallpaper_time,
                    lock_morph: 0.0,
                    unlock_pulse: 0.0,
                    dark_mode: self.dark_mode,
                    accent: p.accent,
                    preview: true,
                }
                .view()
            };

            let preview_box = container(preview_inner)
                .width(Length::Fill)
                .height(Length::Fixed(94.0))
                .clip(true)
                .style(move |_| container::Style {
                    border: Border {
                        color: if active { p.accent } else { p.border_strong },
                        width: if active { 2.0 } else { 1.0 },
                        radius: 10.0.into(),
                    },
                    ..Default::default()
                });

            let badge_txt = if active {
                "Активны"
            } else if wp == LiveWallpaper::OviAurora {
                "По умолчанию"
            } else {
                ""
            };

            button(
                column![
                    preview_box,
                    row![
                        text(wp.title()).size(12.5).color(p.text_primary),
                        container(text("")).width(Length::Fill),
                        text(badge_txt)
                            .size(10.5)
                            .color(if active { p.accent_soft } else { p.text_muted }),
                    ]
                    .align_y(Alignment::Center),
                    text(wp.subtitle()).size(10.5).color(p.text_muted),
                ]
                .spacing(5),
            )
            .width(Length::Fill)
            .padding(10)
            .style(file_tile_button(p, active))
            .on_press(Message::SettingsSelectWallpaper(wp))
            .into()
        };

        let wp_grid = column![
            row![
                build_wp_card(LiveWallpaper::OviAurora),
                build_wp_card(LiveWallpaper::Bloom),
            ]
            .spacing(10),
            row![
                build_wp_card(LiveWallpaper::Dunes),
                build_wp_card(LiveWallpaper::Horizon),
            ]
            .spacing(10),
        ]
        .spacing(10);

        let live_status = if has_custom {
            "Своё изображение"
        } else if !self.sys_settings.live_wallpaper {
            "Статичный режим"
        } else if self.is_wallpaper_occluded() {
            "Пауза (окно на весь экран)"
        } else {
            "Анимация активна"
        };

        let gpu_badge_col = if self.gpu_accel.supported {
            p.ok
        } else {
            Color::from_rgb8(251, 191, 36)
        };

        let wallpaper_card = container(
            column![
                row![
                    column![
                        text("Живые обои WiLi OS")
                            .size(14)
                            .color(p.text_primary),
                        text("Плавно трансформируются на экране блокировки со световой волной при входе")
                            .size(11.5)
                            .color(p.text_muted),
                    ]
                    .spacing(2)
                    .width(Length::Fill),
                    container(
                        text(live_status).size(11).color(
                            if !has_custom && self.sys_settings.live_wallpaper {
                                p.ok
                            } else {
                                p.text_muted
                            }
                        ),
                    )
                    .padding([4, 10])
                    .style(pill_container_style(p)),
                    button(text("Проверить переход").size(11.5).color(p.text_primary))
                        .padding([6, 12])
                        .style(topbar_pill_button(p, false))
                        .on_press(Message::LockScreen),
                ]
                .spacing(10)
                .align_y(Alignment::Center),
                container(
                    row![
                        container(text(""))
                            .width(8)
                            .height(8)
                            .style(move |_| container::Style {
                                background: Some(Background::Color(gpu_badge_col)),
                                border: Border {
                                    radius: 4.0.into(),
                                    ..Default::default()
                                },
                                ..Default::default()
                            }),
                        text(&self.gpu_accel.reason)
                            .size(11)
                            .color(p.text_secondary),
                    ]
                    .spacing(8)
                    .align_y(Alignment::Center)
                    .padding([6, 10]),
                )
                .width(Length::Fill)
                .style(pill_container_style(p)),
                wp_grid,
                container(text(""))
                    .width(Length::Fill)
                    .height(Length::Fixed(1.0))
                    .style(divider_v(p)),
                settings_toggle_row(
                    p,
                    "Анимация живых обоев",
                    "Включается по умолчанию при наличии аппаратного GPU-ускорения; ставится на паузу при полноэкранном окне",
                    self.sys_settings.live_wallpaper,
                    Message::SettingsToggleLiveWallpaper,
                ),
            ]
            .spacing(12)
            .padding(16),
        )
        .width(Length::Fill)
        .style(card_style(p));

        // Custom User Image Wallpaper card
        let mut custom_col = column![
            row![
                column![
                    text("Свои обои (изображение)")
                        .size(14)
                        .color(p.text_primary),
                    text("Выберите любую картинку PNG, JPEG, WebP или BMP — либо через ПКМ в Проводнике")
                        .size(11.5)
                        .color(p.text_muted),
                ]
                .spacing(2)
                .width(Length::Fill),
                button(
                    text(if self.wallpaper_picker_open {
                        "Скрыть обзор"
                    } else {
                        "Обзор файлов…"
                    })
                    .size(11.5)
                    .color(p.text_primary),
                )
                .padding([6, 12])
                .style(topbar_pill_button(p, self.wallpaper_picker_open))
                .on_press(Message::SettingsToggleWallpaperPicker),
            ]
            .spacing(10)
            .align_y(Alignment::Center),
        ]
        .spacing(10);

        if let Some(ref handle) = self.custom_wallpaper_handle {
            let active_name = Path::new(&self.sys_settings.custom_wallpaper_path)
                .file_name()
                .and_then(|n| n.to_str())
                .unwrap_or(&self.sys_settings.custom_wallpaper_path);
            let mut fit_pills = row![].spacing(6);
            for fit in WallpaperFit::ALL {
                let sel = self.sys_settings.wallpaper_fit == fit;
                fit_pills = fit_pills.push(pill_choice_button(
                    p,
                    fit.label_ru(),
                    sel,
                    [5, 10],
                    11.0,
                    Message::SettingsSetWallpaperFit(fit),
                ));
            }

            custom_col = custom_col.push(
                container(
                    row![
                        container(
                            image(handle.clone())
                                .width(Length::Fixed(116.0))
                                .height(Length::Fixed(68.0))
                                .content_fit(ContentFit::Contain)
                                .filter_method(image::FilterMethod::Linear),
                        )
                        .width(Length::Fixed(116.0))
                        .height(Length::Fixed(68.0))
                        .center_x(Length::Fixed(116.0))
                        .center_y(Length::Fixed(68.0))
                        .clip(true)
                        .style(move |_| container::Style {
                            background: Some(Background::Color(Color::from_rgb8(10, 15, 30))),
                            border: Border {
                                color: p.accent,
                                width: 1.5,
                                radius: 8.0.into(),
                            },
                            ..Default::default()
                        }),
                        column![
                            text(format!("Активные обои: {active_name}"))
                                .size(12.5)
                                .color(p.text_primary),
                            text(truncate_label(&self.sys_settings.custom_wallpaper_path, 52))
                                .size(10.5)
                                .color(p.text_muted),
                            row![
                                text("Масштаб:").size(11).color(p.text_secondary),
                                fit_pills,
                            ]
                            .spacing(8)
                            .align_y(Alignment::Center),
                        ]
                        .spacing(5)
                        .width(Length::Fill),
                        button(text("Живые обои").size(11.5).color(p.text_primary))
                            .padding([6, 12])
                            .style(topbar_pill_button(p, false))
                            .on_press(Message::SettingsClearCustomWallpaper),
                    ]
                    .spacing(12)
                    .align_y(Alignment::Center)
                    .padding(10),
                )
                .width(Length::Fill)
                .style(pill_container_style(p)),
            );
        }

        custom_col = custom_col.push(
            row![
                text_input(
                    "Путь к изображению (например, C:\\Users\\...\\photo.jpg или /home/.../wall.png)",
                    &self.custom_wallpaper_input,
                )
                .on_input(Message::SettingsCustomWallpaperPathChanged)
                .on_submit(Message::SettingsApplyCustomWallpaper(PathBuf::new()))
                .padding([7, 10])
                .size(12)
                .style(glass_input_style(p))
                .width(Length::Fill),
                button(text("Применить").size(12).color(Color::WHITE))
                    .padding([7, 14])
                    .style(accent_pill_button(p))
                    .on_press(Message::SettingsApplyCustomWallpaper(PathBuf::new())),
            ]
            .spacing(8)
            .align_y(Alignment::Center),
        );

        if !self.wallpaper_quick_list.is_empty() {
            let mut quick_row = row![].spacing(8);
            for img_path in self.wallpaper_quick_list.iter().take(4) {
                let name = img_path
                    .file_name()
                    .and_then(|n| n.to_str())
                    .unwrap_or("image")
                    .to_string();
                let sel = self.sys_settings.custom_wallpaper_path == img_path.to_string_lossy();
                quick_row = quick_row.push(
                    button(
                        column![
                            container(
                                image(image::Handle::from_path(img_path))
                                    .width(Length::Fill)
                                    .height(Length::Fixed(52.0))
                                    .content_fit(ContentFit::Contain)
                                    .filter_method(image::FilterMethod::Linear),
                            )
                            .width(Length::Fill)
                            .height(Length::Fixed(52.0))
                            .center_x(Length::Fill)
                            .center_y(Length::Fixed(52.0))
                            .clip(true)
                            .style(move |_| container::Style {
                                background: Some(Background::Color(Color::from_rgb8(10, 15, 30))),
                                border: Border {
                                    color: if sel { p.accent } else { p.border },
                                    width: if sel { 1.5 } else { 1.0 },
                                    radius: 6.0.into(),
                                },
                                ..Default::default()
                            }),
                            text(truncate_label(&name, 16))
                                .size(10.5)
                                .color(p.text_secondary),
                        ]
                        .spacing(4),
                    )
                    .width(Length::Fill)
                    .padding(6)
                    .style(file_tile_button(p, sel))
                    .on_press(Message::SettingsApplyCustomWallpaper(img_path.clone())),
                );
            }
            custom_col = custom_col.push(
                column![
                    text("Найденные изображения").size(11.5).color(p.text_secondary),
                    quick_row,
                ]
                .spacing(6),
            );
        }

        if self.wallpaper_picker_open {
            let entries = list_wallpaper_browser_entries(&self.wallpaper_browser_dir);
            let mut list_col = column![
                row![
                    button(text("↑ Вверх").size(11).color(p.text_primary))
                        .padding([4, 10])
                        .style(topbar_pill_button(p, false))
                        .on_press(Message::SettingsWallpaperBrowserUp),
                    text(self.wallpaper_browser_dir.display().to_string())
                        .size(11.5)
                        .color(p.text_secondary)
                        .width(Length::Fill),
                ]
                .spacing(8)
                .align_y(Alignment::Center),
            ]
            .spacing(4);

            if entries.is_empty() {
                list_col = list_col.push(
                    text("В этой папке нет подпапок или изображений PNG/JPEG/WebP/BMP.")
                        .size(11.5)
                        .color(p.text_muted),
                );
            } else {
                for (name, entry_path, is_dir) in entries.into_iter().take(18) {
                    let msg = if is_dir {
                        Message::SettingsWallpaperBrowserCd(entry_path)
                    } else {
                        Message::SettingsApplyCustomWallpaper(entry_path)
                    };
                    let tag = if is_dir { "Папка" } else { "Изображение" };
                    list_col = list_col.push(
                        button(
                            row![
                                if is_dir {
                                    Element::from(icons::folder_large(16.0))
                                } else {
                                    Element::from(icons::file_generic(16.0))
                                },
                                text(name)
                                    .size(12)
                                    .color(p.text_primary)
                                    .width(Length::Fill),
                                text(tag).size(10.5).color(p.text_muted),
                            ]
                            .spacing(8)
                            .align_y(Alignment::Center),
                        )
                        .width(Length::Fill)
                        .padding([5, 10])
                        .style(sidebar_item_button(p, false))
                        .on_press(msg),
                    );
                }
            }

            custom_col = custom_col.push(
                container(list_col.padding(10))
                    .width(Length::Fill)
                    .style(pill_container_style(p)),
            );
        }

        let custom_wallpaper_card = container(custom_col.padding(16))
            .width(Length::Fill)
            .style(card_style(p));

        let extras_card = container(
            column![
                settings_toggle_row(
                    p,
                    "Ночной свет (тёплые цвета)",
                    "Снижает нагрузку на глаза в тёмное время суток",
                    self.sys_settings.night_light,
                    Message::SettingsToggleNightLight,
                ),
                container(text(""))
                    .width(Length::Fill)
                    .height(Length::Fixed(1.0))
                    .style(divider_v(p)),
                row![
                    column![
                        text("Настройки Док-бара и верхней панели")
                            .size(13)
                            .color(p.text_primary),
                        text("Автоскрытие, размер значков, режим полноширинной панели, часы и индикаторы")
                            .size(11)
                            .color(p.text_muted),
                    ]
                    .spacing(2)
                    .width(Length::Fill),
                    button(text("Открыть «Док и панели» →").size(11.5).color(Color::WHITE))
                        .padding([7, 14])
                        .style(accent_pill_button(p))
                        .on_press(Message::SetSettingsTab(SettingsTab::Panels)),
                ]
                .spacing(12)
                .align_y(Alignment::Center),
            ]
            .spacing(12)
            .padding(16),
        )
        .width(Length::Fill)
        .style(card_style(p));

        column![
            wallpaper_card,
            custom_wallpaper_card,
            theme_card,
            accent_card,
            extras_card
        ]
        .spacing(14)
        .width(Length::Fill)
        .into()
    }

    fn view_settings_panels_page(&self, p: GlassPalette) -> Element<'_, Message> {
        let s = &self.sys_settings;

        // ---- Card 1: Dock & Panel Settings ----
        let style_row = row![
            button(
                column![
                    text(DockStyle::Floating.label_ru())
                        .size(13)
                        .color(p.text_primary),
                    text("Закруглённая стеклянная капсула с отступом от края")
                        .size(11)
                        .color(p.text_muted),
                ]
                .spacing(3),
            )
            .width(Length::Fill)
            .padding([10, 12])
            .style(file_tile_button(p, s.dock_style == DockStyle::Floating))
            .on_press(Message::SettingsSetDockStyle(DockStyle::Floating)),
            button(
                column![
                    text(DockStyle::Panel.label_ru())
                        .size(13)
                        .color(p.text_primary),
                    text("Классическая панель от края до края экрана")
                        .size(11)
                        .color(p.text_muted),
                ]
                .spacing(3),
            )
            .width(Length::Fill)
            .padding([10, 12])
            .style(file_tile_button(p, s.dock_style == DockStyle::Panel))
            .on_press(Message::SettingsSetDockStyle(DockStyle::Panel)),
        ]
        .spacing(10);

        let mut pos_pills = row![].spacing(6);
        for pos in DockPosition::ALL {
            let active = s.dock_position == pos;
            pos_pills = pos_pills.push(pill_choice_button(
                p,
                pos.label_ru(),
                active,
                [6, 14],
                12.0,
                Message::SettingsSetDockPosition(pos),
            ));
        }

        let mut hide_pills = row![].spacing(6);
        for mode in DockHideMode::ALL {
            let active = s.dock_hide_mode == mode;
            hide_pills = hide_pills.push(pill_choice_button(
                p,
                mode.label_ru(),
                active,
                [6, 12],
                12.0,
                Message::SettingsSetDockHideMode(mode),
            ));
        }

        let hide_hint = match s.dock_hide_mode {
            DockHideMode::AlwaysVisible => "Док закреплён на краю экрана и всегда на виду.",
            DockHideMode::AutoHide => {
                "Док скрывается и плавно выезжает при подведении курсора к краю экрана."
            }
            DockHideMode::IntelliHide => {
                "Док виден на свободном рабочем столе и автоматически скрывается при открытии окон."
            }
        };

        let delay_presets: &[(u16, &str)] = &[
            (0, "Мгновенно (0 мс)"),
            (120, "Плавно (120 мс)"),
            (260, "Задержка (260 мс)"),
        ];
        let mut delay_pills = row![].spacing(6);
        for &(ms, label) in delay_presets {
            let active = s.dock_reveal_delay_ms == ms;
            delay_pills = delay_pills.push(pill_choice_button(
                p,
                label,
                active,
                [5, 11],
                11.5,
                Message::SettingsSetDockRevealDelay(ms),
            ));
        }

        let mut size_presets = row![].spacing(6);
        for sz in [36.0_f32, 42.0, 50.0, 58.0] {
            let active = (s.dock_icon_size - sz).abs() < 1.5;
            size_presets = size_presets.push(pill_choice_button(
                p,
                format!("{} px", sz as u32),
                active,
                [4, 9],
                11.0,
                Message::SettingsSetDockIconSize(sz),
            ));
        }

        let dock_card = container(
            column![
                text("Док-бар и нижняя панель").size(14.5).color(p.text_primary),
                text("Превращайте Док в полноширинную панель, меняйте край экрана, размер и автоскрытие")
                    .size(11.5)
                    .color(p.text_muted),
                style_row,
                row![
                    column![
                        text("Расположение на экране").size(13).color(p.text_primary),
                        text("Снизу, слева или справа").size(11).color(p.text_muted),
                    ]
                    .spacing(2)
                    .width(Length::Fill),
                    pos_pills,
                ]
                .spacing(10)
                .align_y(Alignment::Center),
                container(text(""))
                    .width(Length::Fill)
                    .height(Length::Fixed(1.0))
                    .style(divider_v(p)),
                column![
                    row![
                        column![
                            text("Режим видимости и автоскрытие").size(13).color(p.text_primary),
                            text(hide_hint).size(11).color(p.text_muted),
                        ]
                        .spacing(2)
                        .width(Length::Fill),
                        hide_pills,
                    ]
                    .spacing(10)
                    .align_y(Alignment::Center),
                    row![
                        text("Скорость появления при наведении:")
                            .size(12)
                            .color(p.text_secondary)
                            .width(Length::Fill),
                        delay_pills,
                    ]
                    .spacing(8)
                    .align_y(Alignment::Center),
                ]
                .spacing(10),
                container(text(""))
                    .width(Length::Fill)
                    .height(Length::Fixed(1.0))
                    .style(divider_v(p)),
                column![
                    row![
                        text("Размер значков Дока").size(13).color(p.text_primary),
                        container(text("")).width(Length::Fill),
                        size_presets,
                        text(format!("{} px", s.dock_icon_size.round() as u32))
                            .size(12.5)
                            .color(p.accent_soft),
                    ]
                    .spacing(8)
                    .align_y(Alignment::Center),
                    slider(32.0..=64.0, s.dock_icon_size, Message::SettingsSetDockIconSize)
                        .step(1.0_f32)
                        .style(glass_slider_style(p)),
                ]
                .spacing(6),
                settings_toggle_row(
                    p,
                    "Волновое увеличение при наведении",
                    "Плавное масштабирование значков при приближении курсора",
                    s.dock_magnification,
                    Message::SettingsToggleDockMagnification,
                ),
                column![
                    row![
                        text("Сила увеличения иконок").size(12.5).color(p.text_secondary),
                        container(text("")).width(Length::Fill),
                        text(format!("+{} px", s.dock_magnification_boost.round() as u32))
                            .size(12)
                            .color(p.accent_soft),
                    ]
                    .align_y(Alignment::Center),
                    slider(
                        6.0..=22.0,
                        s.dock_magnification_boost,
                        Message::SettingsSetDockMagBoost,
                    )
                    .step(1.0_f32)
                    .style(glass_slider_style(p)),
                ]
                .spacing(4),
                column![
                    row![
                        text("Непрозрачность фона Дока").size(12.5).color(p.text_secondary),
                        container(text("")).width(Length::Fill),
                        text(format!("{}%", (s.dock_opacity * 100.0).round() as u32))
                            .size(12)
                            .color(p.accent_soft),
                    ]
                    .align_y(Alignment::Center),
                    slider(0.35..=1.0, s.dock_opacity, Message::SettingsSetDockOpacity)
                        .step(0.01_f32)
                        .style(glass_slider_style(p)),
                ]
                .spacing(4),
                container(text(""))
                    .width(Length::Fill)
                    .height(Length::Fixed(1.0))
                    .style(divider_v(p)),
                settings_toggle_row(
                    p,
                    "Показывать закреплённые программы",
                    "Быстрый запуск избранных приложений в правой/нижней секции Дока",
                    s.dock_show_pinned,
                    Message::SettingsToggleDockShowPinned,
                ),
                settings_toggle_row(
                    p,
                    "Индикаторы запущенных окон",
                    "Подсветка активных и открытых приложений точкой рядом со значком",
                    s.dock_show_indicators,
                    Message::SettingsToggleDockShowIndicators,
                ),
            ]
            .spacing(12)
            .padding(16),
        )
        .width(Length::Fill)
        .style(card_style(p));

        // ---- Card 2: Top Panel Settings ----
        let mut tb_mode_pills = row![].spacing(6);
        for mode in TopbarMode::ALL {
            let active = s.topbar_mode == mode;
            tb_mode_pills = tb_mode_pills.push(pill_choice_button(
                p,
                mode.label_ru(),
                active,
                [6, 12],
                12.0,
                Message::SettingsSetTopbarMode(mode),
            ));
        }

        let mut clock_pos_pills = row![].spacing(6);
        for pos in TopbarClockPos::ALL {
            let active = s.topbar_clock_pos == pos;
            clock_pos_pills = clock_pos_pills.push(pill_choice_button(
                p,
                pos.label_ru(),
                active,
                [6, 12],
                12.0,
                Message::SettingsSetTopbarClockPos(pos),
            ));
        }

        let tb_hint = if s.topbar_mode == TopbarMode::Hidden && s.dock_style == DockStyle::Panel {
            "Верхняя панель скрыта: часы, индикаторы и Центр управления перенесены в нижнюю панель."
        } else if s.topbar_mode == TopbarMode::AutoHide {
            "Верхняя панель скрыта и плавно появляется при подведении курсора к верхнему краю."
        } else {
            "Настройте высоту, стиль, прозрачность и видимые элементы системной панели."
        };

        let topbar_card = container(
            column![
                text("Верхняя панель").size(14.5).color(p.text_primary),
                text(tb_hint).size(11.5).color(p.text_muted),
                row![
                    column![
                        text("Режим отображения").size(13).color(p.text_primary),
                        text("Всегда видна, автоскрытие или полностью скрыта")
                            .size(11)
                            .color(p.text_muted),
                    ]
                    .spacing(2)
                    .width(Length::Fill),
                    tb_mode_pills,
                ]
                .spacing(10)
                .align_y(Alignment::Center),
                settings_toggle_row(
                    p,
                    "Плавающий стиль (скруглённая капсула)",
                    "Отделяет верхнюю панель от краёв экрана с мягким скруглением",
                    s.topbar_floating,
                    Message::SettingsToggleTopbarFloating,
                ),
                column![
                    row![
                        text("Высота верхней панели").size(12.5).color(p.text_secondary),
                        container(text("")).width(Length::Fill),
                        text(format!("{} px", s.topbar_height))
                            .size(12)
                            .color(p.accent_soft),
                    ]
                    .align_y(Alignment::Center),
                    slider(
                        28.0..=42.0,
                        s.topbar_height as f32,
                        Message::SettingsSetTopbarHeight,
                    )
                    .step(1.0_f32)
                    .style(glass_slider_style(p)),
                ]
                .spacing(4),
                column![
                    row![
                        text("Непрозрачность верхней панели").size(12.5).color(p.text_secondary),
                        container(text("")).width(Length::Fill),
                        text(format!("{}%", (s.topbar_opacity * 100.0).round() as u32))
                            .size(12)
                            .color(p.accent_soft),
                    ]
                    .align_y(Alignment::Center),
                    slider(0.25..=1.0, s.topbar_opacity, Message::SettingsSetTopbarOpacity)
                        .step(0.01_f32)
                        .style(glass_slider_style(p)),
                ]
                .spacing(4),
                container(text(""))
                    .width(Length::Fill)
                    .height(Length::Fixed(1.0))
                    .style(divider_v(p)),
                row![
                    column![
                        text("Позиция часов").size(13).color(p.text_primary),
                        text("Размещение часов и календаря на верхней панели")
                            .size(11)
                            .color(p.text_muted),
                    ]
                    .spacing(2)
                    .width(Length::Fill),
                    clock_pos_pills,
                ]
                .spacing(10)
                .align_y(Alignment::Center),
                settings_toggle_row(
                    p,
                    "Показывать дату рядом с часами",
                    "Отображает день недели, число и месяц",
                    s.topbar_show_date,
                    Message::SettingsToggleTopbarShowDate,
                ),
                settings_toggle_row(
                    p,
                    "Показывать секунды",
                    "Обновляет часы на панели каждую секунду",
                    s.topbar_show_seconds,
                    Message::SettingsToggleTopbarShowSeconds,
                ),
                settings_toggle_row(
                    p,
                    "Переключатель рабочих столов",
                    "Индикаторы трёх виртуальных рабочих столов слева",
                    s.topbar_show_workspaces,
                    Message::SettingsToggleTopbarShowWorkspaces,
                ),
                settings_toggle_row(
                    p,
                    "Название активного окна",
                    "Показывает имя текущего открытого приложения",
                    s.topbar_show_app_title,
                    Message::SettingsToggleTopbarShowAppTitle,
                ),
                settings_toggle_row(
                    p,
                    "Процент заряда батареи",
                    "Числовой индикатор заряда рядом со значком аккумулятора",
                    s.topbar_show_battery_pct,
                    Message::SettingsToggleTopbarShowBatteryPct,
                ),
                settings_toggle_row(
                    p,
                    "Индикатор раскладки (RU / EN)",
                    "Показывает текущую языковую раскладку в области уведомлений",
                    s.topbar_show_layout,
                    Message::SettingsToggleTopbarShowLayout,
                ),
            ]
            .spacing(12)
            .padding(16),
        )
        .width(Length::Fill)
        .style(card_style(p));

        column![dock_card, topbar_card]
            .spacing(14)
            .width(Length::Fill)
            .into()
    }

    fn view_settings_display_page(&self, p: GlassPalette) -> Element<'_, Message> {
        let brightness_card = container(
            column![
                row![
                    icons::ic_sun(16.0, p.accent_soft),
                    text("Яркость экрана").size(14).color(p.text_primary),
                    container(text("")).width(Length::Fill),
                    text(format!("{}%", self.hw.brightness_pct.round() as u32))
                        .size(13)
                        .color(p.accent_soft),
                ]
                .spacing(8)
                .align_y(Alignment::Center),
                slider(5.0..=100.0, self.hw.brightness_pct, Message::BrightnessChanged)
                    .style(glass_slider_style(p)),
                text(
                    self.hw
                        .backlight_path
                        .as_ref()
                        .map(|bp| format!("Аппаратная подсветка: {}", bp.display()))
                        .unwrap_or_else(|| {
                            "Аппаратный контроллер подсветки (/sys/class/backlight) не найден (внешний монитор / ВМ)".to_string()
                        })
                )
                .size(11)
                .color(p.text_muted),
                container(text(""))
                    .width(Length::Fill)
                    .height(Length::Fixed(1.0))
                    .style(divider_v(p)),
                settings_toggle_row(
                    p,
                    "Ночной свет",
                    "Тёплая цветовая температура для работы вечером",
                    self.sys_settings.night_light,
                    Message::SettingsToggleNightLight,
                ),
            ]
            .spacing(10)
            .padding(16),
        )
        .width(Length::Fill)
        .style(card_style(p));

        let mut gpu_col = column![
            row![
                text("Видеокарты и 3D-ускорение (GPU / DRM / Vulkan)")
                    .size(14)
                    .color(p.text_primary),
                container(text("")).width(Length::Fill),
                button(text("Проверить GPU в Терминале").size(11.5).color(Color::WHITE))
                    .padding([5, 12])
                    .style(accent_pill_button(p))
                    .on_press(Message::TerminalRunQuick(
                        "lspci | grep -iE 'vga|3d|display'; ls -la /dev/dri 2>/dev/null; nvidia-smi 2>/dev/null || true".to_string()
                    )),
            ]
            .align_y(Alignment::Center),
        ]
        .spacing(8);

        if self.sys_report.gpus.is_empty() {
            gpu_col = gpu_col.push(
                text("PCI-видеокарты не обнаружены").size(12).color(p.text_muted),
            );
        } else {
            for gpu in &self.sys_report.gpus {
                gpu_col = gpu_col.push(settings_kv_row(
                    p,
                    &format!("{} ({})", gpu.vendor, gpu.slot),
                    &format!("Драйвер: {} • ID {}", gpu.driver, gpu.device_id),
                ));
            }
        }
        let icd_text = if self.sys_report.vulkan_icds.is_empty() {
            "нет".to_string()
        } else {
            self.sys_report.vulkan_icds.join(", ")
        };
        gpu_col = gpu_col.push(settings_kv_row(
            p,
            "Доступные Vulkan ICD (3D / DXVK / VKD3D)",
            &icd_text,
        ));
        gpu_col = gpu_col.push(settings_kv_row(
            p,
            "Официальный стек NVIDIA 620-open (nvidia-smi)",
            if self.sys_report.has_nvidia_smi {
                "Установлен (620.73.04 • Vulkan / EGL / GLX / DLSS)"
            } else {
                "Упакован в образ WiLi OS ISO (620.73.04)"
            },
        ));
        let gpu_card = container(gpu_col.padding(16))
            .width(Length::Fill)
            .style(card_style(p));

        let mut disp_col = column![
            text("Подключённые мониторы (/sys/class/drm)")
                .size(14)
                .color(p.text_primary),
        ]
        .spacing(8);
        if self.sys_report.displays.is_empty() {
            disp_col = disp_col.push(settings_kv_row(
                p,
                "Основной дисплей",
                "1280×800 • DRM/KMS композитор winos-dwm (250 Гц опрос)",
            ));
        } else {
            for d in &self.sys_report.displays {
                disp_col = disp_col.push(settings_kv_row(
                    p,
                    &d.connector,
                    &format!("Подключён • режим {}", d.preferred_mode),
                ));
            }
        }
        let disp_card = container(disp_col.padding(16))
            .width(Length::Fill)
            .style(card_style(p));

        column![self.view_display_mode_card(p), brightness_card, gpu_card, disp_card]
            .spacing(14)
            .width(Length::Fill)
            .into()
    }

    fn view_display_mode_card(&self, p: GlassPalette) -> Element<'_, Message> {
        let pill = |label: String, active: bool, msg: Message| {
            button(text(label).size(12))
                .padding([6, 12])
                .style(topbar_pill_button(p, active))
                .on_press(msg)
        };
        let mut col = column![text("Разрешение и частота").size(14).color(p.text_primary)].spacing(8);
        if self.display_modes.is_empty() {
            col = col.push(
                text("Список режимов недоступен (запуск вне сеанса WiLi OS).")
                    .size(12)
                    .color(p.text_muted),
            );
            return container(col.padding(16)).width(Length::Fill).style(card_style(p)).into();
        }
        let current = self.display_modes.iter().find(|m| m.3).copied();
        let sel = self
            .display_sel_res
            .or(current.map(|c| (c.0, c.1)))
            .unwrap_or((self.display_modes[0].0, self.display_modes[0].1));
        let mut resolutions: Vec<(u32, u32, bool)> = Vec::new();
        for m in &self.display_modes {
            if !resolutions.iter().any(|r| r.0 == m.0 && r.1 == m.1) {
                let pref = self.display_modes.iter().any(|x| x.0 == m.0 && x.1 == m.1 && x.4);
                resolutions.push((m.0, m.1, pref));
            }
        }
        resolutions.sort_by(|a, b| (b.0 * b.1).cmp(&(a.0 * a.1)));
        let mut res_row = row![].spacing(6);
        let mut n = 0;
        for (w, h, pref) in resolutions.iter().take(12) {
            let label = if *pref {
                format!("{w}×{h} (рекомендуется)")
            } else {
                format!("{w}×{h}")
            };
            res_row = res_row.push(pill(label, (*w, *h) == sel, Message::DisplayPickRes(*w, *h)));
            n += 1;
            if n % 4 == 0 {
                col = col.push(res_row);
                res_row = row![].spacing(6);
            }
        }
        col = col.push(res_row);
        let mut rates: Vec<u32> = self
            .display_modes
            .iter()
            .filter(|m| (m.0, m.1) == sel)
            .map(|m| m.2)
            .collect();
        rates.sort_unstable_by(|a, b| b.cmp(a));
        rates.dedup();
        let mut hz_row = row![text("Частота:").size(12).color(p.text_muted)]
            .spacing(6)
            .align_y(Alignment::Center);
        for hz in rates {
            let active = current.is_some_and(|c| (c.0, c.1, c.2) == (sel.0, sel.1, hz));
            hz_row = hz_row.push(pill(format!("{hz} Гц"), active, Message::DisplayPickMode(sel.0, sel.1, hz)));
        }
        col = col.push(hz_row);
        if let Some((_, deadline)) = &self.display_pending {
            let left = deadline.saturating_duration_since(Instant::now()).as_secs();
            col = col.push(
                row![
                    text(format!("Сохранить новый режим? Возврат через {left} с"))
                        .size(12.5)
                        .color(p.text_primary)
                        .width(Length::Fill),
                    pill("Сохранить".into(), true, Message::DisplayKeep),
                    pill("Вернуть".into(), false, Message::DisplayRevert),
                ]
                .spacing(8)
                .align_y(Alignment::Center),
            );
        }
        container(col.padding(16)).width(Length::Fill).style(card_style(p)).into()
    }

    fn view_settings_sound_page(&self, p: GlassPalette) -> Element<'_, Message> {
        let vol_card = container(
            column![
                row![
                    icons::ic_volume(
                        16.0,
                        if self.hw.muted { p.text_muted } else { p.accent_soft }
                    ),
                    text("Общая громкость вывода").size(14).color(p.text_primary),
                    container(text("")).width(Length::Fill),
                    text(if self.hw.muted {
                        "Без звука".to_string()
                    } else {
                        format!("{}%", self.hw.volume_pct.round() as u32)
                    })
                    .size(13)
                    .color(p.accent_soft),
                    button(
                        text(if self.hw.muted {
                            "Включить звук"
                        } else {
                            "Заглушить"
                        })
                        .size(11.5)
                        .color(p.text_primary),
                    )
                    .padding([5, 12])
                    .style(topbar_pill_button(p, self.hw.muted))
                    .on_press(Message::ToggleMute),
                ]
                .spacing(10)
                .align_y(Alignment::Center),
                slider(0.0..=100.0, self.hw.volume_pct, Message::VolumeChanged)
                    .style(glass_slider_style(p)),
            ]
            .spacing(12)
            .padding(16),
        )
        .width(Length::Fill)
        .style(card_style(p));

        let mut cards_col = column![
            text("Обнаруженные звуковые устройства (/proc/asound/cards)")
                .size(14)
                .color(p.text_primary),
        ]
        .spacing(8);

        if self.sys_report.audio_cards.is_empty() {
            cards_col = cards_col.push(
                text("Звуковые карты не обнаружены в /proc/asound/cards")
                    .size(12)
                    .color(p.text_muted),
            );
        } else {
            for card in &self.sys_report.audio_cards {
                cards_col = cards_col.push(settings_kv_row(p, &card.index, &card.name));
            }
        }
        cards_col = cards_col.push(settings_kv_row(
            p,
            "Поддержка драйверов ядра",
            "HD Audio (Realtek / HDMI), Intel SOF (11–14 Gen / Core Ultra), USB Audio",
        ));

        let hw_card = container(cards_col.padding(16))
            .width(Length::Fill)
            .style(card_style(p));

        column![vol_card, hw_card]
            .spacing(14)
            .width(Length::Fill)
            .into()
    }

    fn view_settings_power_page(&self, p: GlassPalette) -> Element<'_, Message> {
        let bat_card = if let Some(ref b) = self.sys_report.battery {
            let status_ru = match b.status.as_str() {
                "Charging" => "Заряжается",
                "Discharging" => "От батареи",
                "Full" => "Полностью заряжена",
                other => other,
            };
            let mut details = format!("Статус: {status_ru}");
            if let Some(h) = b.health_pct {
                details.push_str(&format!(" • Здоровье: {h}%"));
            }
            if let Some(w) = b.power_watts {
                details.push_str(&format!(" • Мощность: {w:.1} Вт"));
            }
            container(
                column![
                    row![
                        icons::ic_battery(18.0, p.ok),
                        text(format!("Аккумулятор ({})", b.name))
                            .size(14)
                            .color(p.text_primary),
                        container(text("")).width(Length::Fill),
                        text(format!("{}%", b.percent)).size(16).color(p.ok),
                    ]
                    .spacing(8)
                    .align_y(Alignment::Center),
                    progress_bar(0.0..=100.0, b.percent as f32)
                        .girth(8.0)
                        .style(thin_progress_style(p)),
                    text(details).size(11.5).color(p.text_secondary),
                ]
                .spacing(10)
                .padding(16),
            )
            .width(Length::Fill)
            .style(card_style(p))
        } else {
            container(
                row![
                    icons::settings_badge(SettingsBadgeKind::Power, 26.0),
                    column![
                        text("Питание от сети (стационарный ПК / ВМ)")
                            .size(13.5)
                            .color(p.text_primary),
                        text("Батарея (/sys/class/power_supply/BAT*) не подключена")
                            .size(11.5)
                            .color(p.text_muted),
                    ]
                    .spacing(2),
                ]
                .spacing(12)
                .align_y(Alignment::Center)
                .padding(16),
            )
            .width(Length::Fill)
            .style(card_style(p))
        };

        let profiles = [
            PowerProfile::PowerSaver,
            PowerProfile::Balanced,
            PowerProfile::Performance,
        ];
        let mut prof_col = column![
            text("Режим производительности CPU (ACPI / cpufreq)")
                .size(14)
                .color(p.text_primary),
        ]
        .spacing(8);

        for prof in profiles {
            let active = self.sys_settings.power_profile == prof;
            prof_col = prof_col.push(
                button(
                    row![
                        column![
                            text(prof.label_ru()).size(13).color(p.text_primary),
                            text(prof.desc_ru()).size(11).color(p.text_muted),
                        ]
                        .spacing(2)
                        .width(Length::Fill),
                        text(if active { "Активен" } else { "Выбрать" })
                            .size(11.5)
                            .color(if active { p.ok } else { p.accent_soft }),
                    ]
                    .align_y(Alignment::Center)
                    .padding([8, 12]),
                )
                .width(Length::Fill)
                .style(sidebar_item_button(p, active))
                .on_press(Message::SetPowerProfile(prof)),
            );
        }
        let prof_card = container(prof_col.padding(16))
            .width(Length::Fill)
            .style(card_style(p));

        let actions_card = container(
            row![
                column![
                    text("Управление питанием компьютера")
                        .size(13.5)
                        .color(p.text_primary),
                    text("Безопасная блокировка экрана, перезагрузка или выключение WiLi OS")
                        .size(11.5)
                        .color(p.text_muted),
                ]
                .spacing(2)
                .width(Length::Fill),
                button(text("Блокировать").size(12).color(p.text_primary))
                    .padding([7, 13])
                    .style(topbar_pill_button(p, false))
                    .on_press(Message::LockScreen),
                button(text("Перезагрузка").size(12).color(Color::WHITE))
                    .padding([7, 13])
                    .style(accent_pill_button(p))
                    .on_press(Message::SettingsSystemPower(true)),
                button(
                    text("Выключить")
                        .size(12)
                        .color(Color::from_rgb8(248, 113, 113))
                )
                .padding([7, 13])
                .style(topbar_pill_button(p, false))
                .on_press(Message::SettingsSystemPower(false)),
            ]
            .spacing(8)
            .align_y(Alignment::Center)
            .padding(16),
        )
        .width(Length::Fill)
        .style(card_style(p));

        column![bat_card, prof_card, actions_card]
            .spacing(14)
            .width(Length::Fill)
            .into()
    }

    fn view_settings_input_page(&self, p: GlassPalette) -> Element<'_, Message> {
        let pill = |label: String, active: bool, msg: Message| {
            button(text(label).size(12))
                .padding([6, 12])
                .style(topbar_pill_button(p, active))
                .on_press(msg)
        };
        let mut layouts_col = column![
            text("Раскладки клавиатуры").size(14).color(p.text_primary),
            text("Порядок задаёт очередь переключения. До четырёх раскладок.")
                .size(11.5)
                .color(p.text_muted),
        ]
        .spacing(6);
        let count = self.input_cfg.layouts.len();
        for (i, code) in self.input_cfg.layouts.iter().enumerate() {
            let active = dwm_ipc::available() && i == self.kb_active;
            let mut r = row![
                text(code.to_uppercase()).size(12).color(p.accent_soft).width(Length::Fixed(34.0)),
                text(layout_display_name(code))
                    .size(13)
                    .color(if active { p.text_primary } else { p.text_secondary })
                    .width(Length::Fill),
            ]
            .spacing(8)
            .align_y(Alignment::Center);
            if i > 0 {
                r = r.push(pill("↑".into(), false, Message::KbMoveLayout(i, true)));
            }
            if i + 1 < count {
                r = r.push(pill("↓".into(), false, Message::KbMoveLayout(i, false)));
            }
            if count > 1 {
                r = r.push(pill("Удалить".into(), false, Message::KbRemoveLayout(i)));
            }
            layouts_col = layouts_col.push(r);
        }
        if count < 4 {
            let mut add_row = row![text("Добавить:").size(12).color(p.text_muted)]
                .spacing(6)
                .align_y(Alignment::Center);
            let mut added = 0;
            for (code, name) in LAYOUT_CATALOG {
                if self.input_cfg.layouts.iter().any(|l| l == code) {
                    continue;
                }
                add_row = add_row.push(pill(name.to_string(), false, Message::KbAddLayout(code.to_string())));
                added += 1;
                if added % 5 == 0 {
                    layouts_col = layouts_col.push(add_row);
                    add_row = row![].spacing(6).align_y(Alignment::Center);
                }
            }
            layouts_col = layouts_col.push(add_row);
        }
        let sw = self.input_cfg.switch.as_str();
        let caps = self.input_cfg.caps.as_str();
        layouts_col = layouts_col
            .push(
                container(text(""))
                    .width(Length::Fill)
                    .height(Length::Fixed(1.0))
                    .style(divider_v(p)),
            )
            .push(text("Переключение раскладки").size(13).color(p.text_primary))
            .push(
                row![
                    pill("Alt + Shift".into(), sw == "alt_shift", Message::KbSetSwitch("alt_shift")),
                    pill("Ctrl + Shift".into(), sw == "ctrl_shift", Message::KbSetSwitch("ctrl_shift")),
                    pill("Super + Пробел".into(), sw == "win_space", Message::KbSetSwitch("win_space")),
                    pill("Caps Lock".into(), sw == "caps", Message::KbSetSwitch("caps")),
                ]
                .spacing(6),
            )
            .push(text("Клавиша Caps Lock").size(13).color(p.text_primary))
            .push(
                row![
                    pill("Обычная".into(), caps == "caps", Message::KbSetCaps("caps")),
                    pill("Как Ctrl".into(), caps == "ctrl", Message::KbSetCaps("ctrl")),
                    pill("Отключена".into(), caps == "none", Message::KbSetCaps("none")),
                ]
                .spacing(6),
            );
        let layout_card = container(layouts_col.padding(16))
            .width(Length::Fill)
            .style(card_style(p));

        let touchpad_card = container(
            column![
                text("Тачпад и мышь (evdev мультитач)")
                    .size(14)
                    .color(p.text_primary),
                settings_toggle_row(
                    p,
                    "Нажатие касанием (Tap-to-Click)",
                    "Короткое касание тачпада работает как левый клик мыши",
                    self.sys_settings.tap_to_click,
                    Message::SettingsToggleTapToClick,
                ),
                container(text(""))
                    .width(Length::Fill)
                    .height(Length::Fixed(1.0))
                    .style(divider_v(p)),
                settings_toggle_row(
                    p,
                    "Естественная прокрутка двумя пальцами",
                    "Содержимое движется в направлении движения пальцев",
                    self.sys_settings.natural_scroll,
                    Message::SettingsToggleNaturalScroll,
                ),
                container(text(""))
                    .width(Length::Fill)
                    .height(Length::Fixed(1.0))
                    .style(divider_v(p)),
                row![
                    column![
                        text("Живой индикатор ожидания на курсоре")
                            .size(13)
                            .color(p.text_primary),
                        text("При запуске программ и фоновых операциях из курсора плавно вытекает вращающаяся капелька ожидания")
                            .size(11)
                            .color(p.text_muted),
                    ]
                    .spacing(2)
                    .width(Length::Fill),
                    button(text("Проверить эффект").size(12).color(Color::WHITE))
                        .padding([6, 14])
                        .style(accent_pill_button(p))
                        .on_press(Message::SettingsTestBusyCursor),
                ]
                .spacing(12)
                .align_y(Alignment::Center),
            ]
            .spacing(12)
            .padding(16),
        )
        .width(Length::Fill)
        .style(card_style(p));

        let mut dev_col = column![
            text("Подключённые устройства ввода (/sys/class/input)")
                .size(13.5)
                .color(p.text_primary),
        ]
        .spacing(6);
        if self.sys_report.input_devices.is_empty() {
            dev_col = dev_col.push(
                text("Устройства ввода не обнаружены").size(12).color(p.text_muted),
            );
        } else {
            for dev in &self.sys_report.input_devices {
                dev_col = dev_col.push(settings_kv_row(p, dev, "evdev активен"));
            }
        }
        let devices_card = container(dev_col.padding(16))
            .width(Length::Fill)
            .style(card_style(p));

        let mut sc_col = column![row![
            column![
                text("Сочетания клавиш").size(14).color(p.text_primary),
                text("Нажмите на сочетание, чтобы задать новое. Esc — отмена, Backspace — отключить.")
                    .size(11.5)
                    .color(p.text_muted),
            ]
            .spacing(2)
            .width(Length::Fill),
            button(text("Сбросить все").size(12))
                .padding([6, 12])
                .style(topbar_pill_button(p, false))
                .on_press(Message::ShortcutsReset),
        ]
        .align_y(Alignment::Center)]
        .spacing(4);
        for (action, _, label) in winos_dwm::shortcuts::ACTIONS {
            let recording = self.shortcut_capture == Some(*action);
            let combo_txt = if recording {
                "Нажмите сочетание…".to_string()
            } else {
                self.shortcuts
                    .get(action)
                    .map(|c| pretty_combo(&c.to_string()))
                    .unwrap_or_else(|| "Отключено".to_string())
            };
            let combo_btn = button(text(combo_txt).size(12))
                .padding([5, 12])
                .style(topbar_pill_button(p, recording))
                .on_press(if recording {
                    Message::ShortcutCancelCapture
                } else {
                    Message::ShortcutCapture(action)
                });
            let mut r = row![text(*label).size(12.5).color(p.text_secondary).width(Length::Fill), combo_btn]
                .spacing(8)
                .align_y(Alignment::Center);
            if self.shortcuts.get(action).is_some() && !recording {
                r = r.push(
                    button(text("×").size(13))
                        .padding([4, 9])
                        .style(topbar_pill_button(p, false))
                        .on_press(Message::ShortcutClear(action)),
                );
            }
            sc_col = sc_col.push(r);
        }
        sc_col = sc_col.push(
            text("Клавиши громкости, яркости и питания работают всегда.")
                .size(11)
                .color(p.text_muted),
        );
        let shortcuts_card = container(sc_col.padding(16))
            .width(Length::Fill)
            .style(card_style(p));

        column![layout_card, touchpad_card, devices_card, shortcuts_card]
            .spacing(14)
            .width(Length::Fill)
            .into()
    }

    fn view_settings_storage_page(&self, p: GlassPalette) -> Element<'_, Message> {
        let mut drives_col = column![
            row![
                text("Логические диски Windows (winos-volumed)")
                    .size(14)
                    .color(p.text_primary),
                container(text("")).width(Length::Fill),
                button(text("Открыть Проводник").size(11.5).color(Color::WHITE))
                    .padding([5, 12])
                    .style(accent_pill_button(p))
                    .on_press(Message::OpenOrFocusWindow(WindowKind::Explorer)),
            ]
            .align_y(Alignment::Center),
        ]
        .spacing(10);

        for drv in &self.drives {
            let usage = query_disk_usage(&drv.mount_point);
            let (used_pct, cap_label) = if let Some(u) = usage {
                let used = u.total_bytes.saturating_sub(u.free_bytes);
                let pct = if u.total_bytes == 0 {
                    0.0
                } else {
                    (used as f32 / u.total_bytes as f32) * 100.0
                };
                (
                    pct,
                    format!(
                        "{} / {} (свободно {})",
                        format_bytes(used),
                        format_bytes(u.total_bytes),
                        format_bytes(u.free_bytes)
                    ),
                )
            } else {
                (0.0, "недоступно".to_string())
            };
            drives_col = drives_col.push(
                container(
                    column![
                        row![
                            text(format!("{} ({}:)", drv.label, drv.letter))
                                .size(13)
                                .color(p.text_primary),
                            container(text("")).width(Length::Fill),
                            text(cap_label)
                                .size(11.5)
                                .color(p.text_secondary),
                        ],
                        progress_bar(0.0..=100.0, used_pct)
                            .girth(6.0)
                            .style(thin_progress_style(p)),
                        text(format!("Точка монтирования: {}", drv.mount_point.display()))
                            .size(10.5)
                            .color(p.text_muted),
                    ]
                    .spacing(6)
                    .padding([10, 12]),
                )
                .style(pill_container_style(p)),
            );
        }
        let drives_card = container(drives_col.padding(16))
            .width(Length::Fill)
            .style(card_style(p));

        let mut disks_col = column![
            text("Физические накопители и RAID-массивы")
                .size(14)
                .color(p.text_primary),
        ]
        .spacing(8);

        if let Some(ref raid) = self.sys_report.raid_summary {
            disks_col = disks_col.push(settings_kv_row(p, "Активный mdadm RAID", raid));
        }
        for d in &self.sys_report.disks {
            disks_col = disks_col.push(settings_kv_row(
                p,
                &format!("/dev/{} — {}", d.name, d.model),
                &format!("{} • {:.1} ГБ", d.kind, d.size_gb),
            ));
        }
        let disks_card = container(disks_col.padding(16))
            .width(Length::Fill)
            .style(card_style(p));

        column![drives_card, disks_card]
            .spacing(14)
            .width(Length::Fill)
            .into()
    }

    fn view_settings_apps_page(&self, p: GlassPalette) -> Element<'_, Message> {
        let rt_card = container(
            column![
                row![
                    text("Среда запуска Windows (.exe) и Linux (Flatpak)")
                        .size(14)
                        .color(p.text_primary),
                    container(text("")).width(Length::Fill),
                    button(text("Открыть Магазин WiLi OS").size(11.5).color(Color::WHITE))
                        .padding([5, 12])
                        .style(accent_pill_button(p))
                        .on_press(Message::OpenOrFocusWindow(WindowKind::Store)),
                ]
                .align_y(Alignment::Center),
                settings_kv_row(
                    p,
                    "Win32-движок",
                    "Wine 10.0 WoW64 + DXVK 2.6 + VKD3D-Proton",
                ),
                settings_kv_row(
                    p,
                    "Ядерное ускорение синхронизации (/dev/ntsync)",
                    if self.sys_report.has_ntsync {
                        "Активно"
                    } else {
                        "Не обнаружено"
                    },
                ),
                settings_kv_row(
                    p,
                    "Загрузчик PE в ядре (binfmt_pe.ko)",
                    if self.sys_report.has_binfmt_pe {
                        "Активен (прямой запуск .exe)"
                    } else {
                        "Fallback через winos-exec"
                    },
                ),
                settings_kv_row(
                    p,
                    "Установлено приложений Flatpak",
                    &format!("{} шт.", self.store_installed.len()),
                ),
            ]
            .spacing(8)
            .padding(16),
        )
        .width(Length::Fill)
        .style(card_style(p));

        let mut exe_col = column![
            text("Программы Windows на диске C:\\")
                .size(13.5)
                .color(p.text_primary),
        ]
        .spacing(8);
        if self.pinned_exes.is_empty() {
            exe_col = exe_col.push(
                text("Установленных .exe пока нет. Поместите программы в C:\\Program Files или установите Linux-приложения из Магазина WiLi OS.")
                    .size(12)
                    .color(p.text_muted),
            );
        } else {
            for exe in &self.pinned_exes {
                let icon = item_icon_widget(exe, 32.0);
                exe_col = exe_col.push(
                    container(
                        row![
                            icon,
                            column![
                                text(&exe.name).size(13).color(p.text_primary),
                                text(format!("{} • {}", exe.win_path, item_short_badge(exe)))
                                    .size(11)
                                    .color(p.text_muted),
                            ]
                            .spacing(2)
                            .width(Length::Fill),
                            button(text("Запустить").size(11.5).color(Color::WHITE))
                                .padding([5, 12])
                                .style(accent_pill_button(p))
                                .on_press(Message::LaunchWindowsTarget(exe.win_path.clone())),
                        ]
                        .spacing(10)
                        .align_y(Alignment::Center)
                        .padding([8, 12]),
                    )
                    .style(pill_container_style(p)),
                );
            }
        }
        let exe_card = container(exe_col.padding(16))
            .width(Length::Fill)
            .style(card_style(p));

        let mut rules_col = column![
            text("Автопрофили совместимости (compat-db.toml)")
                .size(13.5)
                .color(p.text_primary),
        ]
        .spacing(6);
        for rule in &self.compat_db.app {
            let desc = if !rule.match_imports.is_empty() {
                rule.match_imports.join(", ")
            } else {
                rule.match_exe.join(", ")
            };
            rules_col = rules_col.push(settings_kv_row(
                p,
                &format!("{} ({})", rule.name, desc),
                &rule
                    .graphics_backend
                    .map(|g| format!("{g:?}"))
                    .unwrap_or_else(|| "auto".into()),
            ));
        }
        let rules_card = container(rules_col.padding(16))
            .width(Length::Fill)
            .style(card_style(p));

        column![rt_card, exe_card, rules_card]
            .spacing(14)
            .width(Length::Fill)
            .into()
    }

    fn view_settings_datetime_page(&self, p: GlassPalette) -> Element<'_, Message> {
        let clock_card = container(
            row![
                column![
                    text(&self.lock_clock).size(36).color(p.text_primary),
                    text(&self.lock_date).size(13).color(p.text_secondary),
                    text(format!("Часовой пояс: {}", self.sys_settings.timezone))
                        .size(11.5)
                        .color(p.accent_soft),
                ]
                .spacing(4)
                .width(Length::Fill),
                column![
                    settings_toggle_row(
                        p,
                        "24-часовой формат времени",
                        "Отображать часы как 23:45 вместо 11:45 PM",
                        self.sys_settings.clock_24h,
                        Message::SettingsToggleClock24h,
                    ),
                ]
                .width(Length::Fixed(310.0)),
            ]
            .spacing(14)
            .align_y(Alignment::Center)
            .padding(16),
        )
        .width(Length::Fill)
        .style(card_style(p));

        let mut tz_col = column![
            text("Выбор часового пояса").size(14).color(p.text_primary),
        ]
        .spacing(8);

        for chunk in available_timezones().chunks(2) {
            let mut r = row![].spacing(8);
            for &(tz_id, tz_label) in chunk {
                let active = self.sys_settings.timezone == tz_id;
                r = r.push(
                    button(
                        row![
                            text(tz_label).size(12.5).color(p.text_primary),
                            container(text("")).width(Length::Fill),
                            text(if active { "Активен" } else { "" })
                                .size(11)
                                .color(p.ok),
                        ]
                        .align_y(Alignment::Center)
                        .padding([7, 10]),
                    )
                    .width(Length::Fill)
                    .style(sidebar_item_button(p, active))
                    .on_press(Message::SettingsSetTimezone(tz_id.to_string())),
                );
            }
            tz_col = tz_col.push(r);
        }
        let tz_card = container(tz_col.padding(16))
            .width(Length::Fill)
            .style(card_style(p));

        let lang_card = container(
            column![
                text("Язык и регион").size(14).color(p.text_primary),
                settings_kv_row(p, "Язык интерфейса WiLi OS", "Русский (Россия)"),
                settings_kv_row(p, "Кодировка файловой системы", "UTF-8 • ext4 casefold"),
            ]
            .spacing(8)
            .padding(16),
        )
        .width(Length::Fill)
        .style(card_style(p));

        column![clock_card, tz_card, lang_card]
            .spacing(14)
            .width(Length::Fill)
            .into()
    }

    fn view_settings_updates_page(&self, p: GlassPalette) -> Element<'_, Message> {
        let mut sections: Vec<Element<'_, Message>> = Vec::new();

        // 1. Hero status & check card
        let status_subtitle = if self.update_busy {
            self.update_busy_label.clone()
        } else if let Some(ref pend) = self.update_disk_state.pending_version {
            format!("Подготовлено обновление WiLi OS {pend} — требуется перезагрузка")
        } else if self.update_disk_state.rollback_queued {
            "Запланирован откат на предыдущую версию WiLi OS при следующей перезагрузке".to_string()
        } else if let Some(ref check) = self.update_check {
            match check {
                UpdateCheckResult::UpdateAvailable { current, release } => {
                    format!(
                        "Доступна новая версия WiLi OS {} (текущая {current}, релиз {})",
                        release.clean_version(),
                        release.tag_name
                    )
                }
                UpdateCheckResult::UpToDate { current, latest } => {
                    format!("Установлена последняя версия WiLi OS {current} (релиз {})", latest.tag_name)
                }
                UpdateCheckResult::NoReleasesYet { current } => {
                    format!("Установлена WiLi OS {current} • В репозитории GitHub пока не опубликованы релизы")
                }
                UpdateCheckResult::Error(err) => err.clone(),
            }
        } else {
            format!(
                "Канал обновлений: GitHub Releases ({}) • Нажмите «Проверить обновления»",
                self.update_repo
            )
        };

        let check_btn = if self.update_busy {
            button(text("Проверка...").size(12).color(p.text_muted))
                .padding([8, 16])
                .style(topbar_pill_button(p, false))
        } else {
            button(text("Проверить обновления").size(12).color(Color::WHITE))
                .padding([8, 16])
                .style(accent_pill_button(p))
                .on_press(Message::UpdatesCheck)
        };

        let checked_meta = match &self.update_last_checked {
            Some(t) => format!(
                "Текущая версия: WiLi OS {}  •  Проверено в {t}",
                self.installed_version
            ),
            None => format!(
                "Текущая версия: WiLi OS {}  •  Репозиторий: {}",
                self.installed_version, self.update_repo
            ),
        };

        let hero_card = container(
            row![
                icons::settings_badge(SettingsBadgeKind::Updates, 46.0),
                column![
                    text(format!("Центр обновлений WiLi OS {}", self.installed_version))
                        .size(18)
                        .color(p.text_primary),
                    text(status_subtitle).size(12).color(p.text_secondary),
                    text(checked_meta).size(11).color(p.text_muted),
                ]
                .spacing(4)
                .width(Length::Fill),
                check_btn,
            ]
            .spacing(16)
            .align_y(Alignment::Center)
            .padding(18),
        )
        .width(Length::Fill)
        .style(card_style(p));
        sections.push(hero_card.into());

        // 2. Pending OTA update banner (ready for atomic Stage-1 swap on reboot)
        if let Some(ref pend_ver) = self.update_disk_state.pending_version {
            let size_mb = self.update_disk_state.pending_size_bytes as f64 / (1024.0 * 1024.0);
            let pending_card = container(
                row![
                    column![
                        text(format!("Обновление WiLi OS {pend_ver} готово к установке"))
                            .size(14)
                            .color(p.text_primary),
                        text(format!(
                            "Образ SquashFS ({size_mb:.1} МБ) проверен и сохранён в system/winos-rootfs.sqsh.pending. \
                             При перезагрузке winos-init атомарно переключит систему с резервной копией для отката."
                        ))
                        .size(11.5)
                        .color(p.text_secondary),
                    ]
                    .spacing(4)
                    .width(Length::Fill),
                    row![
                        button(text("Перезагрузить и применить").size(12).color(Color::WHITE))
                            .padding([8, 14])
                            .style(accent_pill_button(p))
                            .on_press(Message::SettingsSystemPower(true)),
                        button(text("Отменить").size(12).color(p.text_secondary))
                            .padding([8, 12])
                            .style(topbar_pill_button(p, false))
                            .on_press(Message::UpdatesCancelPending),
                    ]
                    .spacing(8),
                ]
                .spacing(14)
                .align_y(Alignment::Center)
                .padding(16),
            )
            .width(Length::Fill)
            .style(card_style(p));
            sections.push(pending_card.into());
        }

        // 3. GitHub Release details card (when a release was fetched)
        if let Some(ref check) = self.update_check {
            match check {
                UpdateCheckResult::UpdateAvailable { release, .. }
                | UpdateCheckResult::UpToDate {
                    latest: release, ..
                } => {
                    let is_newer = matches!(check, UpdateCheckResult::UpdateAvailable { .. });
                    let rootfs_asset = release.rootfs_asset();
                    let sha_asset = release.sha256sums_asset();
                    let iso_asset = release.iso_asset();

                    let mut rel_col = column![
                        row![
                            column![
                                text(release.display_title())
                                    .size(15)
                                    .color(p.text_primary),
                                text(format!(
                                    "Тег: {}  •  Опубликован: {}",
                                    release.tag_name,
                                    if release.published_at.len() >= 10 {
                                        &release.published_at[..10]
                                    } else if release.published_at.is_empty() {
                                        "GitHub Releases"
                                    } else {
                                        &release.published_at
                                    }
                                ))
                                .size(11.5)
                                .color(p.text_muted),
                            ]
                            .spacing(2)
                            .width(Length::Fill),
                            if is_newer && !self.update_busy {
                                button(
                                    text(format!("Скачать и установить {}", release.tag_name))
                                        .size(12)
                                        .color(Color::WHITE),
                                )
                                .padding([8, 14])
                                .style(accent_pill_button(p))
                                .on_press(Message::UpdatesDownloadInstall(release.clone()))
                            } else if !self.update_busy && rootfs_asset.is_some() {
                                button(text("Переустановить образ").size(12).color(p.text_primary))
                                    .padding([8, 14])
                                    .style(topbar_pill_button(p, false))
                                    .on_press(Message::UpdatesDownloadInstall(release.clone()))
                            } else {
                                button(text("Актуально").size(12).color(p.text_muted))
                                    .padding([8, 14])
                                    .style(topbar_pill_button(p, false))
                            },
                        ]
                        .spacing(12)
                        .align_y(Alignment::Center),
                    ]
                    .spacing(10);

                    if !release.body.trim().is_empty() {
                        let notes: String = release
                            .body
                            .lines()
                            .take(10)
                            .collect::<Vec<_>>()
                            .join("\n");
                        rel_col = rel_col.push(
                            container(text(notes).size(11.5).color(p.text_secondary))
                                .padding([10, 12])
                                .width(Length::Fill)
                                .style(pill_container_style(p)),
                        );
                    }

                    let rootfs_desc = match rootfs_asset {
                        Some(a) => format!(
                            "{} ({:.1} МБ)",
                            a.name,
                            a.size_bytes as f64 / (1024.0 * 1024.0)
                        ),
                        None => "не прикреплён (ожидается wili-os-rootfs.sqsh)".to_string(),
                    };
                    let sha_desc = match sha_asset {
                        Some(a) => format!("{} (автопроверка SHA-256)", a.name),
                        None => "не прикреплён (проверка заголовка SquashFS)".to_string(),
                    };
                    let iso_desc = match iso_asset {
                        Some(a) => format!(
                            "{} ({:.1} МБ)",
                            a.name,
                            a.size_bytes as f64 / (1024.0 * 1024.0)
                        ),
                        None => "—".to_string(),
                    };

                    rel_col = rel_col
                        .push(settings_kv_row(p, "OTA-образ RootFS", &rootfs_desc))
                        .push(settings_kv_row(p, "Контрольные суммы", &sha_desc))
                        .push(settings_kv_row(p, "Загрузочный ISO", &iso_desc))
                        .push(
                            row![
                                text(&release.html_url).size(11).color(p.text_muted).width(Length::Fill),
                                button(text("Копировать ссылку").size(11.5).color(p.text_primary))
                                    .padding([5, 10])
                                    .style(topbar_pill_button(p, false))
                                    .on_press(Message::UpdatesCopyUrl(release.html_url.clone())),
                            ]
                            .spacing(8)
                            .align_y(Alignment::Center),
                        );

                    let rel_card = container(rel_col.padding(16))
                        .width(Length::Fill)
                        .style(card_style(p));
                    sections.push(rel_card.into());
                }
                UpdateCheckResult::NoReleasesYet { .. } => {
                    let info_card = container(
                        column![
                            text("Релизы на GitHub ещё не созданы")
                                .size(14)
                                .color(p.text_primary),
                            text(
                                "Система обновлений WiLi OS подключена к GitHub Releases. Как только вы опубликуете \
                                 новый тег (например, v0.6.0) с файлами wili-os-rootfs.sqsh и SHA256SUMS.txt \
                                 через скрипт ./os-builder/publish-release.sh или GitHub Actions, обновление \
                                 появится здесь автоматически."
                            )
                            .size(12)
                            .color(p.text_secondary),
                            row![
                                text(GITHUB_RELEASES_URL).size(11.5).color(p.accent).width(Length::Fill),
                                button(text("Копировать URL").size(11.5).color(p.text_primary))
                                    .padding([6, 12])
                                    .style(topbar_pill_button(p, false))
                                    .on_press(Message::UpdatesCopyUrl(GITHUB_RELEASES_URL.to_string())),
                            ]
                            .spacing(10)
                            .align_y(Alignment::Center),
                        ]
                        .spacing(8)
                        .padding(16),
                    )
                    .width(Length::Fill)
                    .style(card_style(p));
                    sections.push(info_card.into());
                }
                UpdateCheckResult::Error(err) => {
                    let err_card = container(
                        column![
                            text("Не удалось проверить обновления")
                                .size(14)
                                .color(p.text_primary),
                            text(err).size(12).color(p.text_secondary),
                            text("Проверьте подключение к Wi-Fi или Ethernet в разделе «Wi-Fi и сеть» и повторите попытку.")
                                .size(11.5)
                                .color(p.text_muted),
                        ]
                        .spacing(6)
                        .padding(16),
                    )
                    .width(Length::Fill)
                    .style(card_style(p));
                    sections.push(err_card.into());
                }
            }
        }

        // 4. Rollback slot card (when winos-rootfs.sqsh.prev exists on installed disk)
        if self.update_disk_state.has_previous_slot {
            let prev_mb = self.update_disk_state.previous_size_bytes as f64 / (1024.0 * 1024.0);
            let rollback_card = container(
                row![
                    column![
                        text("Резервный слот и безопасный откат")
                            .size(14)
                            .color(p.text_primary),
                        text(if self.update_disk_state.rollback_queued {
                            format!(
                                "Откат запланирован (резервный образ {prev_mb:.1} МБ). Перезагрузите ПК для возврата."
                            )
                        } else {
                            format!(
                                "Доступен резервный образ предыдущей версии ({prev_mb:.1} МБ). \
                                 При сбое загрузки winos-init откатывается автоматически."
                            )
                        })
                        .size(11.5)
                        .color(p.text_secondary),
                    ]
                    .spacing(4)
                    .width(Length::Fill),
                    if self.update_disk_state.rollback_queued {
                        row![
                            button(text("Перезагрузить сейчас").size(12).color(Color::WHITE))
                                .padding([8, 14])
                                .style(accent_pill_button(p))
                                .on_press(Message::SettingsSystemPower(true)),
                            button(text("Отменить откат").size(12).color(p.text_secondary))
                                .padding([8, 12])
                                .style(topbar_pill_button(p, false))
                                .on_press(Message::UpdatesCancelRollback),
                        ]
                        .spacing(8)
                    } else {
                        row![
                            button(text("Откатить на предыдущую").size(12).color(p.text_primary))
                                .padding([8, 14])
                                .style(topbar_pill_button(p, false))
                                .on_press(Message::UpdatesScheduleRollback),
                        ]
                        .spacing(8)
                    },
                ]
                .spacing(12)
                .align_y(Alignment::Center)
                .padding(16),
            )
            .width(Length::Fill)
            .style(card_style(p));
            sections.push(rollback_card.into());
        }

        // 5. GitHub OTA channel & architecture summary card
        let mode_label = if self.update_disk_state.is_installed_os {
            "Установленная WiLi OS (атомарные слоты active / .pending / .prev)"
        } else {
            "Live / тестовая сессия (скачанный образ сохраняется в system/winos-rootfs.sqsh.pending)"
        };
        let last_applied_label = self
            .update_disk_state
            .last_applied_version
            .as_deref()
            .unwrap_or("— (начальная установка)");

        let channel_card = container(
            column![
                text("Параметры канала обновлений GitHub Releases")
                    .size(14)
                    .color(p.text_primary),
                settings_kv_row(p, "Репозиторий GitHub", &self.update_repo),
                settings_kv_row(
                    p,
                    "API-эндпоинт",
                    &format!("api.github.com/repos/{}/releases/latest", self.update_repo),
                ),
                settings_kv_row(p, "Режим хранилища", mode_label),
                settings_kv_row(p, "Последнее OTA-обновление", last_applied_label),
                settings_kv_row(
                    p,
                    "Проверка целостности",
                    "Pure-Rust SHA-256 (SHA256SUMS.txt) + валидация SquashFS + автооткат Stage 1",
                ),
                settings_kv_row(p, "Консольная команда", "wili update  (или winos update)"),
                row![
                    text(GITHUB_REPO_URL).size(11.5).color(p.text_muted).width(Length::Fill),
                    button(text("Копировать GitHub URL").size(11.5).color(p.text_primary))
                        .padding([6, 12])
                        .style(topbar_pill_button(p, false))
                        .on_press(Message::UpdatesCopyUrl(GITHUB_REPO_URL.to_string())),
                ]
                .spacing(8)
                .align_y(Alignment::Center),
            ]
            .spacing(7)
            .padding(16),
        )
        .width(Length::Fill)
        .style(card_style(p));
        sections.push(channel_card.into());

        iced::widget::Column::with_children(sections)
            .spacing(14)
            .width(Length::Fill)
            .into()
    }

    fn view_settings_about_page(&self, p: GlassPalette) -> Element<'_, Message> {
        let hero_card = container(
            row![
                icons::app_launcher(56.0),
                column![
                    text(format!("WiLi OS {}", self.installed_version))
                        .size(22)
                        .color(p.text_primary),
                    text(format!(
                        "Автономная Windows-совместимая ОС • Ядро Linux {}",
                        self.sys_report.kernel_release
                    ))
                    .size(12.5)
                    .color(p.text_secondary),
                    text("Pure-Rust DWM (Wayland/DRM) • NVIDIA 620-open & Mesa 3D • Wine 10 + DXVK/VKD3D • Flatpak")
                        .size(11)
                        .color(p.text_muted),
                ]
                .spacing(4)
                .width(Length::Fill),
                column![
                    button(text("Обновление ОС (GitHub)").size(12).color(Color::WHITE))
                        .padding([8, 14])
                        .style(accent_pill_button(p))
                        .on_press(Message::OpenSettingsTab(SettingsTab::Updates)),
                    button(text("Диагностика (winos doctor)").size(11.5).color(p.text_primary))
                        .padding([6, 12])
                        .style(topbar_pill_button(p, false))
                        .on_press(Message::SettingsOpenTerminalDoctor),
                ]
                .spacing(6)
                .align_x(Alignment::End),
            ]
            .spacing(16)
            .align_y(Alignment::Center)
            .padding(18),
        )
        .width(Length::Fill)
        .style(card_style(p));

        let hostname_card = container(
            row![
                column![
                    text("Имя компьютера (Hostname)").size(13.5).color(p.text_primary),
                    text("Используется в локальной сети, терминале и профиле системы")
                        .size(11)
                        .color(p.text_muted),
                ]
                .spacing(2)
                .width(Length::Fill),
                text_input("WiLi-PC", &self.hostname_input)
                    .on_input(Message::SettingsHostnameChanged)
                    .on_submit(Message::SettingsApplyHostname)
                    .padding([7, 10])
                    .size(12.5)
                    .style(glass_input_style(p))
                    .width(Length::Fixed(210.0)),
                button(text("Применить").size(12).color(Color::WHITE))
                    .padding([7, 14])
                    .style(accent_pill_button(p))
                    .on_press(Message::SettingsApplyHostname),
            ]
            .spacing(10)
            .align_y(Alignment::Center)
            .padding(16),
        )
        .width(Length::Fill)
        .style(card_style(p));

        let gpu_summary = if self.sys_report.gpus.is_empty() {
            "DRM/KMS Display".to_string()
        } else {
            self.sys_report
                .gpus
                .iter()
                .map(|g| format!("{} ({})", g.vendor, g.driver))
                .collect::<Vec<_>>()
                .join(" + ")
        };

        let specs_card = container(
            column![
                text("Аппаратная и программная конфигурация")
                    .size(14)
                    .color(p.text_primary),
                settings_kv_row(
                    p,
                    "Процессор (CPU)",
                    &format!("{} ({} потоков)", self.sys_report.cpu_model, self.sys_report.cpu_cores),
                ),
                settings_kv_row(
                    p,
                    "Оперативная память (RAM)",
                    &format!(
                        "{:.1} ГБ (занято {:.1} ГБ)",
                        self.sys_report.ram_total_gb, self.sys_report.ram_used_gb
                    ),
                ),
                settings_kv_row(p, "Графика (GPU)", &gpu_summary),
                settings_kv_row(p, "Ядро ОС", &format!("Linux {}", self.sys_report.kernel_release)),
                settings_kv_row(
                    p,
                    "Нативные модули Ring 0",
                    &format!(
                        "winos_nt.ko: {} • binfmt_pe.ko: {} • ntsync: {}",
                        if self.sys_report.has_winos_nt { "активен" } else { "fallback" },
                        if self.sys_report.has_binfmt_pe { "активен" } else { "fallback" },
                        if self.sys_report.has_ntsync { "активен" } else { "нет" },
                    ),
                ),
                settings_kv_row(
                    p,
                    "Репозиторий и обновления",
                    &format!("GitHub Releases • {}", self.update_repo),
                ),
                settings_kv_row(
                    p,
                    "Файл настроек",
                    &PersistedSettings::settings_path(self.sysroot.root_dir())
                        .display()
                        .to_string(),
                ),
            ]
            .spacing(7)
            .padding(16),
        )
        .width(Length::Fill)
        .style(card_style(p));

        column![hero_card, hostname_card, specs_card]
            .spacing(14)
            .width(Length::Fill)
            .into()
    }

    fn view_context_menu_overlay(
        &self,
        p: GlassPalette,
        cm: &ContextMenuState,
    ) -> Element<'_, Message> {
        let idx = cm.item_index;
        let maybe_wallpaper_path = self
            .active_tab()
            .items
            .get(idx)
            .filter(|it| it.kind != ItemKind::Folder && is_supported_wallpaper_file(&it.linux_path))
            .map(|it| it.linux_path.clone());

        let mut col = column![
            context_menu_item(
                p,
                icons::ic_play(13.0, p.accent_soft).into(),
                "Запустить",
                Message::ActivateItem(idx),
            ),
            context_menu_item(
                p,
                icons::ic_plus(13.0, p.text_secondary).into(),
                "Открыть в новой вкладке",
                Message::ContextOpenNewTab(idx),
            ),
        ]
        .spacing(2)
        .padding(6);

        if let Some(wp_path) = maybe_wallpaper_path {
            col = col.push(context_menu_item(
                p,
                icons::settings_badge(SettingsBadgeKind::Appearance, 14.0).into(),
                "Сделать обоями рабочего стола",
                Message::ExplorerSetAsWallpaper(wp_path),
            ));
        }

        col = col
            .push(context_menu_item(
                p,
                icons::ic_edit(13.0, p.text_secondary).into(),
                "Переименовать (F2)",
                Message::StartRenameItem(idx),
            ))
            .push(context_menu_item(
                p,
                icons::ic_copy(13.0, p.text_secondary).into(),
                "Копировать файл",
                Message::CopyItem(idx),
            ))
            .push(context_menu_item(
                p,
                icons::ic_copy(13.0, p.text_secondary).into(),
                "Вырезать файл",
                Message::CutItem(idx),
            ))
            .push(context_menu_item(
                p,
                icons::ic_info(13.0, p.text_secondary).into(),
                "Скопировать путь C:\\...",
                Message::ContextCopyPath(idx),
            ))
            .push(context_menu_item(
                p,
                icons::ic_trash(13.0, Color::from_rgb8(248, 113, 113)).into(),
                "Удалить в Корзину (Del)",
                Message::DeleteItemToTrash(idx),
            ));

        let menu = container(col)
            .width(Length::Fixed(256.0))
            .style(context_menu_style(p));

        mouse_area(
            container(menu)
                .width(Length::Fill)
                .height(Length::Fill)
                .padding(Padding {
                    top: cm.y,
                    left: cm.x,
                    right: 0.0,
                    bottom: 0.0,
                }),
        )
        .on_press(Message::CloseContextMenu)
        .into()
    }

    fn view_calendar_overlay(&self, p: GlassPalette) -> Element<'_, Message> {
        let cal = build_month_calendar(self.cal_year, self.cal_month);
        let slide = (1.0 - ease_out(self.overlay_anim)) * 14.0;

        let mut notif_col = column![
            row![
                row![
                    icons::ic_bell(14.0, p.accent_soft),
                    text("Уведомления").size(14).color(p.text_primary),
                ]
                .spacing(8)
                .align_y(Alignment::Center),
                container(text("")).width(Length::Fill),
                button(text("Очистить").size(11).color(p.text_muted))
                    .padding([4, 8])
                    .style(topbar_pill_button(p, false))
                    .on_press(Message::ClearNotifications),
            ]
            .align_y(Alignment::Center),
        ]
        .spacing(10);

        if self.notifications.is_empty() {
            notif_col = notif_col.push(
                container(text("Новых уведомлений нет").size(12).color(p.text_muted))
                    .padding(36)
                    .center_x(Length::Fill),
            );
        } else {
            for n in &self.notifications {
                notif_col = notif_col.push(
                    container(
                        column![
                            row![
                                text(&n.title).size(12).color(p.text_primary),
                                container(text("")).width(Length::Fill),
                                text(&n.time_str).size(10).color(p.text_muted),
                            ],
                            text(&n.body).size(11).color(p.text_secondary),
                        ]
                        .spacing(3)
                        .padding(10),
                    )
                    .width(Length::Fill)
                    .style(card_style(p)),
                );
            }
        }

        let cal_header = row![
            button(icons::ic_back(13.0, p.text_secondary))
                .padding([4, 7])
                .style(topbar_pill_button(p, false))
                .on_press(Message::CalendarPrevMonth),
            container(
                button(text(cal.title).size(14).color(p.text_primary))
                    .padding([4, 10])
                    .style(topbar_pill_button(p, false))
                    .on_press(Message::CalendarToday),
            )
            .width(Length::Fill)
            .center_x(Length::Fill),
            button(icons::ic_chevron_right(13.0, p.text_secondary))
                .padding([4, 7])
                .style(topbar_pill_button(p, false))
                .on_press(Message::CalendarNextMonth),
        ]
        .align_y(Alignment::Center);

        let mut weekday_row = row![].spacing(4);
        for wd in ["Пн", "Вт", "Ср", "Чт", "Пт", "Сб", "Вс"] {
            weekday_row = weekday_row.push(
                container(text(wd).size(11).color(p.text_muted))
                    .width(Length::Fixed(34.0))
                    .center_x(Length::Fixed(34.0)),
            );
        }

        let mut cal_grid = column![cal_header, weekday_row].spacing(8);
        for week in &cal.weeks {
            let mut w_row = row![].spacing(4);
            for cell in week {
                w_row = w_row.push(
                    container(text(cell.day.to_string()).size(12))
                        .width(Length::Fixed(34.0))
                        .height(Length::Fixed(30.0))
                        .center_x(Length::Fixed(34.0))
                        .center_y(Length::Fixed(30.0))
                        .style(calendar_day_style(p, cell.is_today, cell.in_current_month)),
                );
            }
            cal_grid = cal_grid.push(w_row);
        }

        let popover = container(
            row![
                container(scrollable(notif_col))
                    .width(Length::Fixed(320.0))
                    .height(Length::Fixed(296.0)),
                container(text(""))
                    .width(Length::Fixed(1.0))
                    .height(Length::Fixed(288.0))
                    .style(divider_v(p)),
                container(cal_grid).width(Length::Fixed(272.0)),
            ]
            .spacing(16)
            .padding(18),
        )
        .style(popover_style(p));

        container(popover)
            .width(Length::Fill)
            .height(Length::Fill)
            .align_x(Alignment::Center)
            .align_y(Alignment::Start)
            .padding(Padding {
                top: 44.0 - slide,
                right: 0.0,
                bottom: 0.0,
                left: 0.0,
            })
            .into()
    }

    fn view_launcher_overlay(&self, p: GlassPalette) -> Element<'_, Message> {
        let query = self.launcher_search.trim().to_ascii_lowercase();
        let slide = (1.0 - ease_out(self.overlay_anim)) * 18.0;

        let search_row = container(
            row![
                icons::ic_search(17.0, p.text_muted),
                text_input(
                    "Поиск",
                    &self.launcher_search
                )
                .on_input(Message::LauncherSearchChanged)
                .padding([8, 6])
                .size(15)
                .style(borderless_input_style(p))
                .width(Length::Fill),
            ]
            .spacing(10)
            .align_y(Alignment::Center)
            .padding([4, 14]),
        )
        .style(pill_container_style(p));

        let system_grid = column![
            row![
                launcher_app_tile(
                    p,
                    icons::app_explorer(48.0).into(),
                    "Проводник",
                    Message::OpenOrFocusWindow(WindowKind::Explorer),
                ),
                launcher_app_tile(
                    p,
                    icons::app_store(48.0).into(),
                    "Магазин",
                    Message::OpenOrFocusWindow(WindowKind::Store),
                ),
                launcher_app_tile(
                    p,
                    icons::app_monitor(48.0).into(),
                    "Монитор",
                    Message::OpenOrFocusWindow(WindowKind::TaskManager),
                ),
                launcher_app_tile(
                    p,
                    icons::app_terminal(48.0).into(),
                    "Терминал",
                    Message::OpenOrFocusWindow(WindowKind::Terminal),
                ),
            ]
            .spacing(10),
            row![
                launcher_app_tile(
                    p,
                    icons::app_settings(48.0).into(),
                    "Настройки",
                    Message::OpenOrFocusWindow(WindowKind::Settings),
                ),
                launcher_app_tile(
                    p,
                    icons::app_firewall(48.0).into(),
                    "Брандмауэр",
                    Message::LaunchFirewallApp,
                ),
                launcher_app_tile(
                    p,
                    icons::app_run(48.0).into(),
                    "Выполнить",
                    Message::OpenOrFocusWindow(WindowKind::RunDialog),
                ),
                container(text("")).width(Length::Fill),
            ]
            .spacing(10),
        ]
        .spacing(10);

        let mut win_grid = row![].spacing(12);
        let mut shown = 0usize;
        for exe in &self.pinned_exes {
            if !query.is_empty() && !exe.name.to_ascii_lowercase().contains(&query) {
                continue;
            }
            let icon_el: Element<'_, Message> = if let Some(ref handle) = exe.icon_handle {
                image(handle.clone()).width(48).height(48).into()
            } else {
                icons::file_generic(48.0).into()
            };
            win_grid = win_grid.push(launcher_app_tile(
                p,
                icon_el,
                &truncate_label(&exe.name, 14),
                Message::LaunchWindowsTarget(exe.win_path.clone()),
            ));
            shown += 1;
        }
        while shown < 4 {
            win_grid = win_grid.push(container(text("")).width(Length::Fill));
            shown += 1;
        }

        let card = container(
            column![
                search_row,
                text("СИСТЕМА").size(10).color(p.text_muted),
                system_grid,
                text("ПРОГРАММЫ")
                    .size(10)
                    .color(p.text_muted),
                win_grid,
                row![
                    text("")
                        .size(11)
                        .color(p.text_muted),
                    container(text("")).width(Length::Fill),
                    button(text("Закрыть").size(12))
                        .padding([5, 12])
                        .style(topbar_pill_button(p, false))
                        .on_press(Message::CloseOverlays),
                ]
                .align_y(Alignment::Center),
            ]
            .spacing(14)
            .padding(22),
        )
        .width(Length::Fixed(620.0))
        .style(popover_style(p));

        container(card)
            .width(Length::Fill)
            .height(Length::Fill)
            .center_x(Length::Fill)
            .center_y(Length::Fill)
            .padding(Padding {
                top: slide,
                right: 0.0,
                bottom: 0.0,
                left: 0.0,
            })
            .style(scrim_style(p))
            .into()
    }

    /// Hardware-backed Control Center (PipeWire volume, backlight, real Wi-Fi/BT, Battery, Lock Screen!)
    fn view_control_center_overlay(&self, p: GlassPalette) -> Element<'_, Message> {
        let rt_ok = find_runtime_binary(&self.sysroot).is_some();
        let slide = (1.0 - ease_out(self.overlay_anim)) * 14.0;

        let toggles_row = row![
            button(
                row![
                    if self.dark_mode {
                        icons::ic_moon(15.0, Color::WHITE)
                    } else {
                        icons::ic_sun(15.0, p.text_primary)
                    },
                    text(if self.dark_mode { "Тёмная" } else { "Светлая" }).size(12),
                ]
                .spacing(8)
                .align_y(Alignment::Center),
            )
            .padding([10, 12])
            .width(Length::Fill)
            .style(quick_toggle_button(p, self.dark_mode))
            .on_press(Message::ToggleTheme),
            button(
                row![
                    icons::ic_sliders(15.0, Color::WHITE),
                    text(if self.layout_ru { "Язык: РУС" } else { "Lang: ENG" }).size(12),
                ]
                .spacing(8)
                .align_y(Alignment::Center),
            )
            .padding([10, 12])
            .width(Length::Fill)
            .style(quick_toggle_button(p, true))
            .on_press(Message::ToggleLayout),
        ]
        .spacing(10);

        let sliders_card = container(
            column![
                row![
                    button(icons::ic_volume(
                        15.0,
                        if self.hw.muted { p.text_muted } else { p.accent_soft }
                    ))
                    .padding(2)
                    .style(topbar_pill_button(p, false))
                    .on_press(Message::ToggleMute),
                    slider(0.0..=100.0, self.hw.volume_pct, Message::VolumeChanged)
                        .style(glass_slider_style(p))
                        .width(Length::Fill),
                    text(if self.hw.muted {
                        "Выкл".to_string()
                    } else {
                        format!("{:.0}%", self.hw.volume_pct)
                    })
                    .size(11)
                    .color(p.text_muted)
                    .width(Length::Fixed(36.0)),
                ]
                .spacing(8)
                .align_y(Alignment::Center),
                row![
                    icons::ic_sun(15.0, p.text_secondary),
                    slider(5.0..=100.0, self.hw.brightness_pct, Message::BrightnessChanged)
                        .style(glass_slider_style(p))
                        .width(Length::Fill),
                    text(format!("{:.0}%", self.hw.brightness_pct))
                        .size(11)
                        .color(p.text_muted)
                        .width(Length::Fixed(36.0)),
                ]
                .spacing(8)
                .align_y(Alignment::Center),
            ]
            .spacing(12)
            .padding([12, 14]),
        )
        .style(card_style(p));

        // Live Network (nmcli) & Bluetooth (bluetoothctl) status cards
        let net_label = self
            .hw
            .active_network
            .as_deref()
            .unwrap_or("Нет подключения");
        let hw_row = row![
            button(
                column![
                    row![
                        icons::ic_wifi(13.0, p.accent_soft),
                        text("Wi-Fi / Сеть").size(10).color(p.text_muted),
                    ]
                    .spacing(5)
                    .align_y(Alignment::Center),
                    text(truncate_label(net_label, 18))
                        .size(12)
                        .color(p.text_primary),
                ]
                .spacing(3),
            )
            .padding([9, 12])
            .width(Length::Fill)
            .style(file_tile_button(p, self.hw.active_network.is_some()))
            .on_press(Message::OpenNetworkSettings),
            button(
                column![
                    row![
                        icons::ic_bluetooth(13.0, p.accent_soft),
                        text("Bluetooth").size(10).color(p.text_muted),
                    ]
                    .spacing(5)
                    .align_y(Alignment::Center),
                    text(if self.hw.bluetooth_on { "Включён" } else { "Настроить" })
                        .size(12)
                        .color(if self.hw.bluetooth_on { p.ok } else { p.text_secondary }),
                ]
                .spacing(3),
            )
            .padding([9, 12])
            .width(Length::Fill)
            .style(file_tile_button(p, self.hw.bluetooth_on))
            .on_press(Message::OpenSettingsTab(SettingsTab::Bluetooth)),
        ]
        .spacing(10);

        let mut wifi_col = column![].spacing(4);
        if !self.hw.wifi_networks.is_empty() {
            wifi_col = wifi_col.push(text("ДОСТУПНЫЕ WI-FI").size(10).color(p.text_muted));
            for net in self.hw.wifi_networks.iter().take(3) {
                let mut net_row = row![
                    icons::ic_wifi(
                        13.0,
                        if net.connected { p.ok } else { p.text_muted }
                    ),
                    text(&net.ssid)
                        .size(12)
                        .color(p.text_primary)
                        .width(Length::Fill),
                ]
                .spacing(6)
                .align_y(Alignment::Center)
                .padding([6, 10]);

                if net.secured {
                    net_row = net_row.push(icons::ic_lock(11.0, p.text_muted));
                }
                net_row = net_row.push(
                    text(format!("{}%", net.signal))
                        .size(11)
                        .color(if net.connected { p.ok } else { p.text_muted }),
                );

                wifi_col = wifi_col.push(container(net_row).style(card_style(p)));
            }
        }

        let accent_bar = container(
            row![
                text("Акцент").size(12).color(p.text_secondary),
                container(text("")).width(Length::Fill),
                accent_swatch(AccentPreset::Ocean, self.accent),
                accent_swatch(AccentPreset::Violet, self.accent),
                accent_swatch(AccentPreset::Emerald, self.accent),
                accent_swatch(AccentPreset::Coral, self.accent),
            ]
            .spacing(8)
            .align_y(Alignment::Center)
            .padding([10, 12]),
        )
        .style(card_style(p));

        let footer = row![
            text(if rt_ok {
                "WiLi OS 0.5 • Win32 готов"
            } else {
                "WiLi OS 0.5 • Linux 7.3 + NT"
            })
            .size(11)
            .color(p.text_muted),
            container(text("")).width(Length::Fill),
            button(icons::settings_badge(SettingsBadgeKind::About, 16.0))
                .padding([5, 7])
                .style(topbar_pill_button(p, false))
                .on_press(Message::OpenSettingsTab(SettingsTab::About)),
            button(icons::ic_lock(14.0, p.text_primary))
                .padding([6, 8])
                .style(topbar_pill_button(p, false))
                .on_press(Message::LockScreen),
            button(icons::ic_power(14.0, Color::from_rgb8(248, 113, 113)))
                .padding([6, 8])
                .style(topbar_pill_button(p, self.power_menu_open))
                .on_press(Message::TogglePowerMenu),
        ]
        .spacing(4)
        .align_y(Alignment::Center);
        let power_btn = |label: &'static str, msg: Message| {
            button(text(label).size(12).color(p.text_primary).center())
                .width(Length::Fill)
                .padding([8, 6])
                .style(topbar_pill_button(p, false))
                .on_press(msg)
        };
        let power_row = row![
            power_btn("Сон", Message::SuspendSystem),
            power_btn("Перезагрузка", Message::SettingsSystemPower(true)),
            power_btn("Выключение", Message::SettingsSystemPower(false)),
        ]
        .spacing(6);

        let mut pop_col = column![toggles_row, sliders_card, hw_row].spacing(10);
        if !self.hw.wifi_networks.is_empty() {
            pop_col = pop_col.push(wifi_col);
        }
        pop_col = pop_col.push(accent_bar);
        if self.power_menu_open {
            pop_col = pop_col.push(power_row);
        }
        pop_col = pop_col.push(footer);

        let popover = container(pop_col.padding(16))
            .width(Length::Fixed(342.0))
            .style(popover_style(p));

        container(popover)
            .width(Length::Fill)
            .height(Length::Fill)
            .align_x(Alignment::End)
            .align_y(Alignment::Start)
            .padding(Padding {
                top: 44.0 - slide,
                right: 14.0,
                bottom: 0.0,
                left: 0.0,
            })
            .into()
    }

    fn view_toast_overlay<'a>(
        &'a self,
        p: GlassPalette,
        title: &'a str,
        body: &'a str,
    ) -> Element<'a, Message> {
        let box_el = container(
            column![
                row![
                    text(title).size(13).color(p.text_primary),
                    container(text("")).width(Length::Fill),
                    button(icons::ic_close(11.0, p.text_muted))
                        .padding([2, 6])
                        .style(topbar_pill_button(p, false))
                        .on_press(Message::DismissToast),
                ]
                .align_y(Alignment::Center),
                text(body).size(12).color(p.text_secondary),
            ]
            .spacing(4)
            .padding(14),
        )
        .width(Length::Fixed(360.0))
        .style(popover_style(p));

        container(box_el)
            .width(Length::Fill)
            .height(Length::Fill)
            .align_x(Alignment::End)
            .align_y(Alignment::Start)
            .padding(Padding {
                top: 46.0,
                right: 16.0,
                bottom: 0.0,
                left: 0.0,
            })
            .into()
    }
}

// ==================== HELPERS ====================

#[cfg(test)]
const DOCK_BASE_SIZE: f32 = 42.0;
#[cfg(test)]
const DOCK_MAX_BOOST: f32 = 13.0;
const DOCK_SLOT_SPACING: f32 = 6.0;
const DOCK_DIVIDER_EXTRA: f32 = 7.0; // 1px divider + 6px spacing between system & pinned apps
const DOCK_H_RADIUS: f32 = 118.0; // wave radius (~2 icon slots on each side)
const DOCK_V_INNER: f32 = 36.0; // full magnification inside the dock strip
const DOCK_V_OUTER: f32 = 122.0; // smooth approach ramp starting ~86px before the dock

/// Computes the stable rest-state center along the dock's primary axis (X for Bottom, Y for Left/Right).
/// Using fixed rest-state slot centers avoids layout oscillation jitter when icons expand.
fn dock_slot_rest_center_along(
    idx: usize,
    pinned_count: usize,
    axis_len: f32,
    base_size: f32,
) -> f32 {
    let sys_count = 6usize;
    let total_slots = sys_count + pinned_count;
    let slot_span = base_size + 14.0;
    let stride = slot_span + DOCK_SLOT_SPACING;
    let divider_w = if pinned_count > 0 {
        DOCK_DIVIDER_EXTRA
    } else {
        0.0
    };
    let total_w = (total_slots as f32) * slot_span
        + (total_slots.saturating_sub(1) as f32) * DOCK_SLOT_SPACING
        + divider_w;
    let start_edge = (axis_len - total_w) * 0.5;
    let extra = if idx >= sys_count && pinned_count > 0 {
        DOCK_DIVIDER_EXTRA
    } else {
        0.0
    };
    start_edge + (idx as f32) * stride + extra + slot_span * 0.5
}

#[cfg(test)]
fn dock_slot_rest_center_x(idx: usize, pinned_count: usize, viewport_w: f32) -> f32 {
    dock_slot_rest_center_along(idx, pinned_count, viewport_w, DOCK_BASE_SIZE)
}

/// Returns `true` when the cursor is inside the edge-trigger or keep-revealed band of the dock.
fn is_cursor_near_dock_edge(
    pos: DockPosition,
    cursor: Point,
    viewport: (f32, f32),
    currently_revealed: bool,
    icon_size: f32,
) -> bool {
    let (vw, vh) = viewport;
    if vw <= 0.0 || vh <= 0.0 {
        return false;
    }
    let band = if currently_revealed {
        (icon_size + 52.0).max(88.0)
    } else {
        14.0
    };
    match pos {
        DockPosition::Bottom => cursor.y >= vh - band,
        DockPosition::Left => cursor.x <= band,
        DockPosition::Right => cursor.x >= vw - band,
    }
}

/// Evaluates whether the dock should be visible under `AlwaysVisible`, `AutoHide`, or `IntelliHide`.
#[allow(clippy::too_many_arguments)]
fn dock_should_be_visible_raw(
    hide_mode: DockHideMode,
    pos: DockPosition,
    cursor: Point,
    cursor_in_window: bool,
    viewport: (f32, f32),
    currently_revealed: bool,
    icon_size: f32,
    has_visible_window: bool,
    launcher_open: bool,
) -> bool {
    if hide_mode == DockHideMode::AlwaysVisible || launcher_open {
        return true;
    }
    if hide_mode == DockHideMode::IntelliHide && !has_visible_window {
        return true;
    }
    cursor_in_window && is_cursor_near_dock_edge(pos, cursor, viewport, currently_revealed, icon_size)
}

/// Continuous 2D proximity wave magnification for dock slot `idx` supporting Bottom, Left, and Right.
fn dock_proximity_target_size_ex(
    idx: usize,
    pinned_count: usize,
    cursor: Point,
    viewport: (f32, f32),
    base_size: f32,
    max_boost: f32,
    position: DockPosition,
) -> f32 {
    let (vw, vh) = viewport;
    let total_slots = 6 + pinned_count;
    if idx >= total_slots || vw <= 0.0 || vh <= 0.0 {
        return base_size;
    }

    let edge_center_offset = 12.0 + base_size * 0.5 + 14.0;
    let (perp_dist, along_coord, axis_len) = match position {
        DockPosition::Bottom => ((cursor.y - (vh - edge_center_offset)).abs(), cursor.x, vw),
        DockPosition::Left => ((cursor.x - edge_center_offset).abs(), cursor.y, vh),
        DockPosition::Right => ((cursor.x - (vw - edge_center_offset)).abs(), cursor.y, vh),
    };

    if perp_dist >= DOCK_V_OUTER {
        return base_size;
    }
    let v_factor = if perp_dist <= DOCK_V_INNER {
        1.0
    } else {
        let t = ((perp_dist - DOCK_V_INNER) / (DOCK_V_OUTER - DOCK_V_INNER)).clamp(0.0, 1.0);
        0.5 * (1.0 + (std::f32::consts::PI * t).cos())
    };

    let first_c = dock_slot_rest_center_along(0, pinned_count, axis_len, base_size);
    let last_c = dock_slot_rest_center_along(total_slots - 1, pinned_count, axis_len, base_size);
    let edge_pad = base_size * 0.75;
    let dock_span_dist = if along_coord < first_c - edge_pad {
        (first_c - edge_pad) - along_coord
    } else if along_coord > last_c + edge_pad {
        along_coord - (last_c + edge_pad)
    } else {
        0.0
    };
    if dock_span_dist >= DOCK_H_RADIUS {
        return base_size;
    }
    let span_factor = if dock_span_dist <= 0.0 {
        1.0
    } else {
        let t = (dock_span_dist / DOCK_H_RADIUS).clamp(0.0, 1.0);
        0.5 * (1.0 + (std::f32::consts::PI * t).cos())
    };

    let slot_c = dock_slot_rest_center_along(idx, pinned_count, axis_len, base_size);
    let d_along = (along_coord - slot_c).abs();
    if d_along >= DOCK_H_RADIUS {
        return base_size;
    }
    let h_factor = 0.5 * (1.0 + (std::f32::consts::PI * (d_along / DOCK_H_RADIUS)).cos());

    base_size + max_boost * v_factor * span_factor * h_factor
}

#[cfg(test)]
fn dock_proximity_target_size(
    idx: usize,
    pinned_count: usize,
    cursor: Point,
    viewport: (f32, f32),
) -> f32 {
    dock_proximity_target_size_ex(
        idx,
        pinned_count,
        cursor,
        viewport,
        DOCK_BASE_SIZE,
        DOCK_MAX_BOOST,
        DockPosition::Bottom,
    )
}

fn ease_out(t: f32) -> f32 {
    let u = 1.0 - t.clamp(0.0, 1.0);
    1.0 - u * u * u
}

#[allow(clippy::too_many_arguments)]
fn dock_slot<'a>(
    p: GlassPalette,
    _slot_idx: usize,
    icon: Element<'a, Message>,
    open: bool,
    focused: bool,
    show_indicators: bool,
    pos: DockPosition,
    msg: Message,
) -> Element<'a, Message> {
    let dot_color = if !show_indicators {
        Color::TRANSPARENT
    } else if focused {
        p.accent_soft
    } else if open {
        p.text_muted
    } else {
        Color::TRANSPARENT
    };

    let content: Element<'a, Message> = match pos {
        DockPosition::Bottom => {
            let dot_w = if focused { 14.0 } else { 5.0 };
            column![
                icon,
                container(text(""))
                    .width(Length::Fixed(dot_w))
                    .height(Length::Fixed(3.5))
                    .style(move |_| container::Style {
                        background: Some(Background::Color(dot_color)),
                        border: Border {
                            radius: 999.0.into(),
                            ..Default::default()
                        },
                        ..Default::default()
                    }),
            ]
            .spacing(4)
            .align_x(Alignment::Center)
            .into()
        }
        DockPosition::Left => {
            let dot_h = if focused { 14.0 } else { 5.0 };
            row![
                container(text(""))
                    .width(Length::Fixed(3.5))
                    .height(Length::Fixed(dot_h))
                    .style(move |_| container::Style {
                        background: Some(Background::Color(dot_color)),
                        border: Border {
                            radius: 999.0.into(),
                            ..Default::default()
                        },
                        ..Default::default()
                    }),
                icon,
            ]
            .spacing(4)
            .align_y(Alignment::Center)
            .into()
        }
        DockPosition::Right => {
            let dot_h = if focused { 14.0 } else { 5.0 };
            row![
                icon,
                container(text(""))
                    .width(Length::Fixed(3.5))
                    .height(Length::Fixed(dot_h))
                    .style(move |_| container::Style {
                        background: Some(Background::Color(dot_color)),
                        border: Border {
                            radius: 999.0.into(),
                            ..Default::default()
                        },
                        ..Default::default()
                    }),
            ]
            .spacing(4)
            .align_y(Alignment::Center)
            .into()
        }
    };

    button(content)
        .padding([5, 7])
        .style(dock_item_button(p, focused))
        .on_press(msg)
        .into()
}

fn context_menu_item<'a>(
    p: GlassPalette,
    icon: Element<'a, Message>,
    label: &'a str,
    msg: Message,
) -> Element<'a, Message> {
    button(
        row![icon, text(label).size(13).color(p.text_primary)]
            .spacing(10)
            .align_y(Alignment::Center),
    )
    .padding([7, 12])
    .width(Length::Fill)
    .style(sidebar_item_button(p, false))
    .on_press(msg)
    .into()
}

fn sidebar_nav_item<'a>(
    p: GlassPalette,
    icon: Element<'a, Message>,
    label: &str,
    active: bool,
    msg: Message,
) -> Element<'a, Message> {
    button(
        row![icon, text(label.to_string()).size(13)]
            .spacing(10)
            .align_y(Alignment::Center),
    )
    .padding([7, 10])
    .width(Length::Fill)
    .style(sidebar_item_button(p, active))
    .on_press(msg)
    .into()
}

fn quick_folder_card<'a>(
    p: GlassPalette,
    title: &'a str,
    path: String,
    msg: Message,
) -> Element<'a, Message> {
    button(
        row![
            icons::folder_large(32.0),
            column![
                text(title).size(13).color(p.text_primary),
                text(path).size(11).color(p.text_muted),
            ]
            .spacing(2),
        ]
        .spacing(10)
        .align_y(Alignment::Center)
        .padding([10, 12]),
    )
    .width(Length::Fill)
    .style(file_tile_button(p, false))
    .on_press(msg)
    .into()
}

fn launcher_app_tile<'a>(
    p: GlassPalette,
    icon: Element<'a, Message>,
    label: &str,
    msg: Message,
) -> Element<'a, Message> {
    button(
        column![icon, text(label.to_string()).size(12).color(p.text_primary)]
            .spacing(8)
            .align_x(Alignment::Center)
            .width(Length::Fill),
    )
    .padding([12, 8])
    .width(Length::Fill)
    .style(dock_item_button(p, false))
    .on_press(msg)
    .into()
}

fn small_kpi_card<'a>(
    p: GlassPalette,
    label: &'a str,
    value: &str,
    sub: &str,
) -> Element<'a, Message> {
    container(
        column![
            text(label).size(10).color(p.text_muted),
            text(value.to_string()).size(15).color(p.text_primary),
            text(sub.to_string()).size(11).color(p.accent_soft),
        ]
        .spacing(3)
        .padding(11),
    )
    .width(Length::Fill)
    .style(card_style(p))
    .into()
}

fn item_icon_widget<'a>(item: &ExplorerItem, size: f32) -> Element<'a, Message> {
    if let Some(ref handle) = item.icon_handle {
        return image(handle.clone())
            .width(Length::Fixed(size))
            .height(Length::Fixed(size))
            .into();
    }
    match item.kind {
        ItemKind::Folder => icons::folder_large(size).into(),
        _ => icons::file_generic(size).into(),
    }
}

fn item_short_badge(item: &ExplorerItem) -> String {
    if let Some(ref prof) = item.compat_profile {
        let tag = match prof.graphics_backend {
            GraphicsBackend::Vkd3d => "DirectX 12",
            GraphicsBackend::Dxvk => "DirectX 11",
            GraphicsBackend::Vulkan => "Vulkan",
            GraphicsBackend::WineD3d => "Приложение",
            GraphicsBackend::None => ".NET / Консоль",
        };
        return format!("{tag} • {}", format_bytes(item.size_bytes));
    }
    if item.kind == ItemKind::Folder {
        "Папка".to_string()
    } else {
        format_bytes(item.size_bytes)
    }
}

fn meta_row<'a>(p: GlassPalette, key: &'a str, val: &str) -> Element<'a, Message> {
    column![
        text(key).size(11).color(p.text_muted),
        text(val.to_string()).size(12).color(p.text_primary),
    ]
    .spacing(2)
    .into()
}

fn accent_swatch<'a>(preset: AccentPreset, current: AccentPreset) -> Element<'a, Message> {
    let (color, _) = preset.colors();
    button(text(""))
        .width(20)
        .height(20)
        .style(accent_swatch_button(color, preset == current))
        .on_press(Message::SetAccent(preset))
        .into()
}

fn location_tab_title(loc: &ExplorerLocation) -> String {
    match loc {
        ExplorerLocation::ThisPc => "Этот компьютер".to_string(),
        ExplorerLocation::RecycleBin => "Корзина".to_string(),
        ExplorerLocation::Directory { win_path, .. } => win_path
            .trim_end_matches('\\')
            .rsplit('\\')
            .next()
            .unwrap_or("Диск C:")
            .to_string(),
    }
}

fn build_initial_curve(anchor: f32, variance: f32) -> Vec<f32> {
    let mut v = Vec::with_capacity(28);
    for i in 0..28 {
        let t = i as f32 / 27.0;
        let ripple =
            ((i as f32 * 0.65).sin() * 0.6 + (i as f32 * 1.15).cos() * 0.4) * (1.0 - t * 0.5);
        let sample = (anchor + ripple * anchor * variance).clamp(3.0, 98.0);
        v.push(sample);
    }
    v
}

fn push_sample(history: &mut Vec<f32>, val: f32) {
    if history.len() >= 28 {
        history.remove(0);
    }
    history.push(val);
}

fn format_ru_clock(clock_24h: bool, show_date: bool, show_seconds: bool) -> String {
    let now = Local::now();
    let time_fmt = match (clock_24h, show_seconds) {
        (true, true) => "%H:%M:%S",
        (true, false) => "%H:%M",
        (false, true) => "%I:%M:%S %p",
        (false, false) => "%I:%M %p",
    };
    if !show_date {
        return now.format(time_fmt).to_string();
    }
    let wd = match now.format("%u").to_string().as_str() {
        "1" => "пн",
        "2" => "вт",
        "3" => "ср",
        "4" => "чт",
        "5" => "пт",
        "6" => "сб",
        _ => "вс",
    };
    let month = match now.format("%m").to_string().as_str() {
        "01" => "янв",
        "02" => "фев",
        "03" => "мар",
        "04" => "апр",
        "05" => "май",
        "06" => "июн",
        "07" => "июл",
        "08" => "авг",
        "09" => "сен",
        "10" => "окт",
        "11" => "ноя",
        _ => "дек",
    };
    format!(
        "{wd}, {} {month}   {}",
        now.format("%-d"),
        now.format(time_fmt)
    )
}

fn format_ru_long_date() -> String {
    let now = Local::now();
    let wd = match now.format("%u").to_string().as_str() {
        "1" => "понедельник",
        "2" => "вторник",
        "3" => "среда",
        "4" => "четверг",
        "5" => "пятница",
        "6" => "суббота",
        _ => "воскресенье",
    };
    let month = match now.format("%m").to_string().as_str() {
        "01" => "января",
        "02" => "февраля",
        "03" => "марта",
        "04" => "апреля",
        "05" => "мая",
        "06" => "июня",
        "07" => "июля",
        "08" => "августа",
        "09" => "сентября",
        "10" => "октября",
        "11" => "ноября",
        _ => "декабря",
    };
    format!("{wd}, {} {month}", now.format("%-d"))
}

fn truncate_label(s: &str, max_chars: usize) -> String {
    let count = s.chars().count();
    if count <= max_chars {
        s.to_string()
    } else {
        let prefix: String = s.chars().take(max_chars.saturating_sub(1)).collect();
        format!("{prefix}…")
    }
}

/// Converts the compositor's screen dump (`WILIWP01` + XRGB u32 LE) into a PNG file.
fn save_screen_dump_png(src: &str, dir: &Path, dest: &Path) -> Result<(), String> {
    let bytes = std::fs::read(src).map_err(|e| e.to_string())?;
    if bytes.len() < 16 || &bytes[0..8] != b"WILIWP01" {
        return Err("повреждённый снимок".into());
    }
    let w = u32::from_le_bytes([bytes[8], bytes[9], bytes[10], bytes[11]]);
    let h = u32::from_le_bytes([bytes[12], bytes[13], bytes[14], bytes[15]]);
    let n = (w as usize) * (h as usize);
    if bytes.len() < 16 + n * 4 {
        return Err("неполный снимок".into());
    }
    let mut rgba = Vec::with_capacity(n * 4);
    for px in bytes[16..16 + n * 4].chunks_exact(4) {
        rgba.extend_from_slice(&[px[2], px[1], px[0], 255]);
    }
    std::fs::create_dir_all(dir).map_err(|e| e.to_string())?;
    let file = File::create(dest).map_err(|e| e.to_string())?;
    let mut enc = png::Encoder::new(BufWriter::new(file), w, h);
    enc.set_color(png::ColorType::Rgba);
    enc.set_depth(png::BitDepth::Eight);
    let mut wr = enc.write_header().map_err(|e| e.to_string())?;
    wr.write_image_data(&rgba).map_err(|e| e.to_string())?;
    let _ = std::fs::remove_file(src);
    Ok(())
}

fn save_screenshot_png(path: &PathBuf, shot: &window::Screenshot) -> std::io::Result<()> {
    let file = File::create(path)?;
    let w = BufWriter::new(file);
    let mut encoder = png::Encoder::new(w, shot.size.width, shot.size.height);
    encoder.set_color(png::ColorType::Rgba);
    encoder.set_depth(png::BitDepth::Eight);
    let mut writer = encoder
        .write_header()
        .map_err(|e| std::io::Error::new(std::io::ErrorKind::Other, e))?;
    writer
        .write_image_data(&shot.rgba)
        .map_err(|e| std::io::Error::new(std::io::ErrorKind::Other, e))?;
    Ok(())
}

/// Имя пользователя установленной системы (из конфигурации установщика).
fn detect_user_name() -> String {
    if let Ok(u) = std::env::var("WINOS_USER") {
        if !u.trim().is_empty() {
            return u.trim().to_string();
        }
    }
    for cfg in [
        "/var/lib/winos/system/winos-install.toml",
        "/etc/winos/winos-install.toml",
    ] {
        if let Ok(text) = std::fs::read_to_string(cfg) {
            for line in text.lines() {
                if let Some(v) = line.trim().strip_prefix("user = ") {
                    let v = v.trim().trim_matches('"');
                    if !v.is_empty() {
                        return v.to_string();
                    }
                }
            }
        }
    }
    "User".to_string()
}

fn launch_name(target: &str) -> String {
    target
        .rsplit(['\\', '/'])
        .next()
        .unwrap_or(target)
        .to_string()
}

/// Строка/плитка элемента: клик — выделить, двойной клик — открыть, ПКМ — меню.
fn item_mouse_area<'a>(content: impl Into<Element<'a, Message>>, idx: usize) -> Element<'a, Message> {
    mouse_area(content)
        .on_press(Message::SelectItem(idx))
        .on_double_click(Message::ActivateItem(idx))
        .on_right_press(Message::OpenContextMenu(idx))
        .on_enter(Message::HoverItem(Some(idx)))
        .on_exit(Message::HoverItem(None))
        .into()
}

fn item_row_style(
    p: GlassPalette,
    selected: bool,
    hovered: bool,
) -> impl Fn(&Theme) -> iced::widget::container::Style {
    move |_| {
        let bg = if selected {
            Some(Background::Color(Color::from_rgba(
                p.accent.r,
                p.accent.g,
                p.accent.b,
                if p.dark { 0.24 } else { 0.16 },
            )))
        } else if hovered {
            Some(Background::Color(p.card_bg))
        } else {
            None
        };
        iced::widget::container::Style {
            background: bg,
            border: Border {
                color: if selected { Color::from_rgba(p.accent.r, p.accent.g, p.accent.b, 0.55) } else { Color::TRANSPARENT },
                width: if selected { 1.0 } else { 0.0 },
                radius: 7.0.into(),
            },
            text_color: Some(p.text_primary),
            ..Default::default()
        }
    }
}

/// macOS / GNOME style toggle switch row inside a Settings card.
fn settings_toggle_row<'a>(
    p: GlassPalette,
    title: impl Into<String>,
    subtitle: impl Into<String>,
    enabled: bool,
    on_toggle: Message,
) -> Element<'a, Message> {
    let switch_knob = container(text(""))
        .width(Length::Fixed(18.0))
        .height(Length::Fixed(18.0))
        .style(|_| container::Style {
            background: Some(Background::Color(Color::WHITE)),
            border: Border {
                color: Color::from_rgba8(0, 0, 0, 0.12),
                width: 0.5,
                radius: 9.0.into(),
            },
            ..Default::default()
        });

    let switch_track_content = if enabled {
        row![container(text("")).width(Length::Fill), switch_knob]
            .align_y(Alignment::Center)
    } else {
        row![switch_knob, container(text("")).width(Length::Fill)]
            .align_y(Alignment::Center)
    };

    let track_bg = if enabled {
        p.accent
    } else if p.dark {
        Color::from_rgba8(255, 255, 255, 0.16)
    } else {
        Color::from_rgba8(15, 23, 42, 0.18)
    };

    let switch_btn = button(
        container(switch_track_content)
            .width(Length::Fixed(42.0))
            .height(Length::Fixed(24.0))
            .padding(3)
            .style(move |_| container::Style {
                background: Some(Background::Color(track_bg)),
                border: Border {
                    color: Color::from_rgba8(255, 255, 255, 0.14),
                    width: 1.0,
                    radius: 12.0.into(),
                },
                ..Default::default()
            }),
    )
    .padding(0)
    .style(|_, _| button::Style {
        background: None,
        ..Default::default()
    })
    .on_press(on_toggle);

    row![
        column![
            text(title.into()).size(13).color(p.text_primary),
            text(subtitle.into()).size(11).color(p.text_muted),
        ]
        .spacing(2)
        .width(Length::Fill),
        switch_btn,
    ]
    .spacing(12)
    .align_y(Alignment::Center)
    .into()
}

/// Segmented pill choice button inside Settings cards (accent when active, subtle glass otherwise).
fn pill_choice_button<'a>(
    p: GlassPalette,
    label: impl Into<String>,
    active: bool,
    pad: [u16; 2],
    size: f32,
    msg: Message,
) -> Element<'a, Message> {
    let txt = label.into();
    if active {
        button(text(txt).size(size).color(Color::WHITE))
            .padding(pad)
            .style(accent_pill_button(p))
            .on_press(msg)
            .into()
    } else {
        button(text(txt).size(size).color(p.text_primary))
            .padding(pad)
            .style(topbar_pill_button(p, false))
            .on_press(msg)
            .into()
    }
}

/// Clean key-value specification row inside a Settings card.
fn settings_kv_row<'a>(
    p: GlassPalette,
    label: &str,
    value: &str,
) -> Element<'a, Message> {
    container(
        row![
            text(label.to_string())
                .size(12.5)
                .color(p.text_secondary)
                .width(Length::FillPortion(2)),
            text(value.to_string())
                .size(12.5)
                .color(p.text_primary)
                .width(Length::FillPortion(3)),
        ]
        .spacing(12)
        .align_y(Alignment::Center)
        .padding([8, 12]),
    )
    .width(Length::Fill)
    .style(pill_container_style(p))
    .into()
}

fn cursor_busy_dir() -> PathBuf {
    std::env::var("XDG_RUNTIME_DIR")
        .map(PathBuf::from)
        .unwrap_or_else(|_| std::env::temp_dir())
        .join("winos-busy.d")
}

fn write_cursor_busy_token(name: &str, ttl_ms: u64) {
    let dir = cursor_busy_dir();
    if std::fs::create_dir_all(&dir).is_err() {
        return;
    }
    let expiry = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_millis() + ttl_ms as u128)
        .unwrap_or(0);
    let _ = std::fs::write(dir.join(name), expiry.to_string());
}

fn clear_cursor_busy_token(name: &str) {
    let _ = std::fs::remove_file(cursor_busy_dir().join(name));
}

/// Signals `winos-dwm` that an application is launching so the liquid waiting droplet
/// emerges beside the cursor until the app window maps (or `ttl_ms` expires).
fn signal_cursor_launch(ttl_ms: u64) {
    write_cursor_busy_token("launch-shell", ttl_ms);
}

/// Returns `true` when visible windows on `workspace` completely cover the desktop
/// wallpaper stage (any maximized window, `LeftHalf` + `RightHalf` tiled pair, or
/// a floating window covering ≥ 96% of the stage). Used to auto-pause live wallpapers.
fn is_desktop_occluded_by_windows(
    windows: &[WindowInstance],
    workspace: usize,
    viewport: (f32, f32),
) -> bool {
    let stage_w = viewport.0.max(640.0);
    let stage_h = (viewport.1 - 130.0).max(360.0);
    let mut has_left = false;
    let mut has_right = false;

    for w in windows
        .iter()
        .filter(|w| !w.minimized && w.workspace == workspace)
    {
        match w.snap {
            SnapMode::Maximized => return true,
            SnapMode::LeftHalf => has_left = true,
            SnapMode::RightHalf => has_right = true,
            SnapMode::Floating => {
                if w.width >= stage_w * 0.96 && w.height >= stage_h * 0.96 {
                    return true;
                }
            }
        }
    }
    has_left && has_right
}

#[cfg(test)]
mod dock_tests {
    use super::*;

    #[test]
    fn live_wallpaper_occlusion_pauses_only_when_desktop_is_fully_covered() {
        let vp = (1280.0, 800.0);
        // 1. Clean desktop -> NOT occluded (always plays)
        assert!(!is_desktop_occluded_by_windows(&[], 0, vp));

        // 2. Normal floating window -> NOT occluded (wallpaper visible around edges)
        let floating = vec![WindowInstance {
            kind: WindowKind::Settings,
            workspace: 0,
            x: 100.0,
            y: 36.0,
            width: 1080.0,
            height: 650.0,
            snap: SnapMode::Floating,
            minimized: false,
        }];
        assert!(!is_desktop_occluded_by_windows(&floating, 0, vp));

        // 3. Maximized window on current workspace -> OCCLUDED (auto-pauses!)
        let maximized = vec![WindowInstance {
            kind: WindowKind::Explorer,
            workspace: 0,
            x: 0.0,
            y: 0.0,
            width: 1280.0,
            height: 670.0,
            snap: SnapMode::Maximized,
            minimized: false,
        }];
        assert!(is_desktop_occluded_by_windows(&maximized, 0, vp));
        // Maximized on another workspace does NOT occlude workspace 1
        assert!(!is_desktop_occluded_by_windows(&maximized, 1, vp));

        // 4. Minimized maximized window -> NOT occluded (resumes playing!)
        let mut minimized = maximized.clone();
        minimized[0].minimized = true;
        assert!(!is_desktop_occluded_by_windows(&minimized, 0, vp));

        // 5. LeftHalf alone -> NOT occluded; LeftHalf + RightHalf -> OCCLUDED!
        let left_only = vec![WindowInstance {
            kind: WindowKind::Explorer,
            workspace: 0,
            x: 0.0,
            y: 0.0,
            width: 640.0,
            height: 670.0,
            snap: SnapMode::LeftHalf,
            minimized: false,
        }];
        assert!(!is_desktop_occluded_by_windows(&left_only, 0, vp));

        let mut split_full = left_only;
        split_full.push(WindowInstance {
            kind: WindowKind::Terminal,
            workspace: 0,
            x: 640.0,
            y: 0.0,
            width: 640.0,
            height: 670.0,
            snap: SnapMode::RightHalf,
            minimized: false,
        });
        assert!(is_desktop_occluded_by_windows(&split_full, 0, vp));
    }

    #[test]
    fn dock_magnification_is_continuous_monotonic_and_jitter_free() {
        let vp = (1920.0, 1080.0);
        let dock_y = vp.1 - 47.0;
        let cx2 = dock_slot_rest_center_x(2, 0, vp.0);
        let cx3 = dock_slot_rest_center_x(3, 0, vp.0);
        let gap_x = (cx2 + cx3) * 0.5;

        // 1. Far above the dock -> exact rest size (42.0)
        assert_eq!(
            dock_proximity_target_size(2, 0, Point::new(cx2, dock_y - 160.0), vp),
            DOCK_BASE_SIZE
        );

        // 2. Approaching vertically from above -> smoothly & monotonically grows BEFORE touching the icon
        let s_far = dock_proximity_target_size(2, 0, Point::new(cx2, dock_y - 95.0), vp);
        let s_mid = dock_proximity_target_size(2, 0, Point::new(cx2, dock_y - 65.0), vp);
        let s_near = dock_proximity_target_size(2, 0, Point::new(cx2, dock_y - 20.0), vp);
        assert!(s_far > DOCK_BASE_SIZE);
        assert!(s_mid > s_far);
        assert!(s_near > s_mid);
        assert!((s_near - (DOCK_BASE_SIZE + DOCK_MAX_BOOST)).abs() < 0.01);

        // 3. Cursor right in the gap between slot 2 and slot 3 -> BOTH stay smoothly enlarged (NO drop to 42!)
        let g2 = dock_proximity_target_size(2, 0, Point::new(gap_x, dock_y), vp);
        let g3 = dock_proximity_target_size(3, 0, Point::new(gap_x, dock_y), vp);
        assert!(g2 > DOCK_BASE_SIZE + 8.0);
        assert!((g2 - g3).abs() < 0.01);
    }

    #[test]
    fn vertical_dock_and_autohide_intellihide_behave_accurately() {
        let vp = (1280.0, 800.0);
        // Left dock: slot 2 center Y should magnify when cursor is near left edge at that Y
        let base = 48.0;
        let boost = 16.0;
        let cy2 = dock_slot_rest_center_along(2, 0, vp.1, base);
        let s_far = dock_proximity_target_size_ex(
            2,
            0,
            Point::new(300.0, cy2),
            vp,
            base,
            boost,
            DockPosition::Left,
        );
        let s_near = dock_proximity_target_size_ex(
            2,
            0,
            Point::new(36.0, cy2),
            vp,
            base,
            boost,
            DockPosition::Left,
        );
        assert_eq!(s_far, base);
        assert!((s_near - (base + boost)).abs() < 0.05);

        // AutoHide: hidden in screen center, revealed at screen edge, kept revealed inside dock band
        assert!(!dock_should_be_visible_raw(
            DockHideMode::AutoHide,
            DockPosition::Bottom,
            Point::new(640.0, 400.0),
            true,
            vp,
            false,
            42.0,
            false,
            false,
        ));
        assert!(dock_should_be_visible_raw(
            DockHideMode::AutoHide,
            DockPosition::Bottom,
            Point::new(640.0, 795.0),
            true,
            vp,
            false,
            42.0,
            false,
            false,
        ));
        assert!(dock_should_be_visible_raw(
            DockHideMode::AutoHide,
            DockPosition::Right,
            Point::new(1275.0, 400.0),
            true,
            vp,
            false,
            42.0,
            true,
            false,
        ));

        // IntelliHide: visible on clean desktop, hidden when a window is open until edge hover
        assert!(dock_should_be_visible_raw(
            DockHideMode::IntelliHide,
            DockPosition::Bottom,
            Point::new(640.0, 400.0),
            true,
            vp,
            false,
            42.0,
            false,
            false,
        ));
        assert!(!dock_should_be_visible_raw(
            DockHideMode::IntelliHide,
            DockPosition::Bottom,
            Point::new(640.0, 400.0),
            true,
            vp,
            false,
            42.0,
            true,
            false,
        ));

        // Clock formatting honors date & seconds toggles
        let no_date_sec = format_ru_clock(true, false, true);
        assert_eq!(no_date_sec.matches(':').count(), 2);
        assert!(!no_date_sec.contains(','));
        let with_date = format_ru_clock(true, true, false);
        assert!(with_date.contains(','));
    }
}

/// Optional timing log (WILI_PROFILE=1): time spent in update()/view() per 5 s window.
mod prof {
    use std::cell::RefCell;
    use std::time::{Duration, Instant};

    thread_local! {
        static STATE: RefCell<(Option<Instant>, Vec<(&'static str, u32, Duration, Duration)>)> =
            RefCell::new((None, Vec::new()));
    }

    pub fn note(what: &'static str, t0: Instant) {
        if std::env::var_os("WILI_PROFILE").is_none() {
            return;
        }
        let d = t0.elapsed();
        STATE.with(|s| {
            let mut s = s.borrow_mut();
            let start = *s.0.get_or_insert_with(Instant::now);
            match s.1.iter_mut().find(|e| e.0 == what) {
                Some(e) => {
                    e.1 += 1;
                    e.2 += d;
                    e.3 = e.3.max(d);
                }
                None => s.1.push((what, 1, d, d)),
            }
            if start.elapsed() >= Duration::from_secs(5) {
                let line: Vec<String> = s
                    .1
                    .iter()
                    .map(|e| format!("{} x{} total {:.0} ms max {:.1} ms", e.0, e.1, e.2.as_secs_f64() * 1e3, e.3.as_secs_f64() * 1e3))
                    .collect();
                eprintln!("[winos-shell] 5s: {}", line.join(" | "));
                s.1.clear();
                s.0 = Some(Instant::now());
            }
        });
    }
}

/// Number of virtual desktops (matches `winos_dwm::WORKSPACES`).
const WORKSPACES: usize = winos_dwm::WORKSPACES;

/// Command channels with the compositor: it writes global-shortcut actions into
/// `/run/wili-shell.fifo`; we write workspace/layout/capture commands into `/run/wili-dwm.fifo`.
mod dwm_ipc {
    use super::Message;
    use iced::futures::{SinkExt, StreamExt};
    use std::io::{BufRead, Write};
    use std::os::unix::fs::OpenOptionsExt;

    const SHELL_FIFO: &str = "/run/wili-shell.fifo";
    const DWM_FIFO: &str = "/run/wili-dwm.fifo";

    /// True inside the WiLi desktop session (the compositor is listening).
    pub fn available() -> bool {
        std::env::var_os("WILI_DWM_WALLPAPER").is_some()
    }

    pub fn send(cmd: &str) {
        if !available() {
            return;
        }
        if let Ok(mut f) = std::fs::OpenOptions::new()
            .write(true)
            .custom_flags(libc::O_NONBLOCK)
            .open(DWM_FIFO)
        {
            let _ = f.write_all(format!("{cmd}\n").as_bytes());
        }
    }

    pub fn commands() -> impl iced::futures::Stream<Item = Message> {
        iced::stream::channel(64, async |mut out| {
            let (tx, mut rx) = iced::futures::channel::mpsc::unbounded::<String>();
            std::thread::spawn(move || {
                let c = std::ffi::CString::new(SHELL_FIFO).unwrap();
                let _ = std::fs::remove_file(SHELL_FIFO);
                unsafe {
                    libc::mkfifo(c.as_ptr(), 0o622);
                }
                // Read-write so the FIFO never hits EOF when the compositor restarts.
                let Ok(f) = std::fs::OpenOptions::new().read(true).write(true).open(SHELL_FIFO)
                else {
                    return;
                };
                for line in std::io::BufReader::new(f).lines() {
                    let Ok(line) = line else { break };
                    if tx.unbounded_send(line).is_err() {
                        break;
                    }
                }
            });
            while let Some(line) = rx.next().await {
                let _ = out.send(Message::DwmCommand(line)).await;
            }
        })
    }
}

fn shell_winos_root() -> PathBuf {
    PathBuf::from(std::env::var("WINOS_ROOT").unwrap_or_else(|_| "/var/lib/winos".into()))
}

/// Keyboard layouts offered in Settings: (XKB code, display name).
const LAYOUT_CATALOG: &[(&str, &str)] = &[
    ("us", "Английская (США)"),
    ("gb", "Английская (Великобритания)"),
    ("ru", "Русская"),
    ("ua", "Украинская"),
    ("by", "Белорусская"),
    ("kz", "Казахская"),
    ("de", "Немецкая"),
    ("fr", "Французская"),
    ("es", "Испанская"),
    ("it", "Итальянская"),
    ("pl", "Польская"),
    ("cz", "Чешская"),
    ("tr", "Турецкая"),
    ("ge", "Грузинская"),
    ("am", "Армянская"),
    ("az", "Азербайджанская"),
    ("uz", "Узбекская"),
    ("il", "Иврит"),
    ("gr", "Греческая"),
];

fn layout_display_name(code: &str) -> String {
    LAYOUT_CATALOG
        .iter()
        .find(|(c, _)| *c == code)
        .map(|(_, n)| n.to_string())
        .unwrap_or_else(|| code.to_uppercase())
}

/// Maps a physical key to its Linux evdev code (layout-independent shortcut keys).
fn physical_to_evdev(code: keyboard::key::Code) -> Option<u16> {
    use keyboard::key::Code as C;
    Some(match code {
        C::Escape => 1,
        C::Digit1 => 2, C::Digit2 => 3, C::Digit3 => 4, C::Digit4 => 5, C::Digit5 => 6,
        C::Digit6 => 7, C::Digit7 => 8, C::Digit8 => 9, C::Digit9 => 10, C::Digit0 => 11,
        C::Minus => 12, C::Equal => 13, C::Backspace => 14, C::Tab => 15,
        C::KeyQ => 16, C::KeyW => 17, C::KeyE => 18, C::KeyR => 19, C::KeyT => 20, C::KeyY => 21,
        C::KeyU => 22, C::KeyI => 23, C::KeyO => 24, C::KeyP => 25,
        C::BracketLeft => 26, C::BracketRight => 27, C::Enter => 28,
        C::KeyA => 30, C::KeyS => 31, C::KeyD => 32, C::KeyF => 33, C::KeyG => 34, C::KeyH => 35,
        C::KeyJ => 36, C::KeyK => 37, C::KeyL => 38, C::Semicolon => 39, C::Quote => 40,
        C::Backquote => 41, C::Backslash => 43,
        C::KeyZ => 44, C::KeyX => 45, C::KeyC => 46, C::KeyV => 47, C::KeyB => 48, C::KeyN => 49,
        C::KeyM => 50, C::Comma => 51, C::Period => 52, C::Slash => 53, C::Space => 57,
        C::F1 => 59, C::F2 => 60, C::F3 => 61, C::F4 => 62, C::F5 => 63, C::F6 => 64,
        C::F7 => 65, C::F8 => 66, C::F9 => 67, C::F10 => 68, C::F11 => 87, C::F12 => 88,
        C::PrintScreen => 99, C::Home => 102, C::ArrowUp => 103, C::PageUp => 104,
        C::ArrowLeft => 105, C::ArrowRight => 106, C::End => 107, C::ArrowDown => 108,
        C::PageDown => 109, C::Insert => 110, C::Delete => 111,
        _ => return None,
    })
}

/// "Ctrl+Alt+T" -> "Ctrl + Alt + T", with Russian names for a few keys.
fn pretty_combo(raw: &str) -> String {
    raw.split('+')
        .map(|k| match k {
            "Super" => "Super",
            "Left" => "←",
            "Right" => "→",
            "Up" => "↑",
            "Down" => "↓",
            "Space" => "Пробел",
            "Escape" => "Esc",
            "Print" => "PrtSc",
            "Delete" => "Del",
            other => other,
        })
        .collect::<Vec<_>>()
        .join(" + ")
}

/// Debug sampling profiler: `/run/wili-sample-request` containing a number of seconds makes the
/// main thread's stack get sampled every 4 ms; raw return addresses go to /run/wili-samples.txt
/// (resolve offline with addr2line against the same binary).
mod sampler {
    use std::sync::atomic::{AtomicUsize, Ordering};

    const DEPTH: usize = 40;
    const MAX: usize = 4096;
    static mut FRAMES: [[usize; DEPTH]; MAX] = [[0; DEPTH]; MAX];
    static COUNT: AtomicUsize = AtomicUsize::new(0);

    extern "C" fn on_sigprof(_: libc::c_int) {
        let i = COUNT.fetch_add(1, Ordering::Relaxed);
        if i >= MAX {
            return;
        }
        unsafe {
            let slot = std::ptr::addr_of_mut!(FRAMES[i]) as *mut *mut libc::c_void;
            libc::backtrace(slot, DEPTH as libc::c_int);
        }
    }

    pub fn start_if_requested() {
        let main = unsafe { libc::pthread_self() };
        // Warm up glibc's unwinder outside the signal handler.
        let mut warm = [std::ptr::null_mut::<libc::c_void>(); 4];
        unsafe {
            libc::backtrace(warm.as_mut_ptr(), 4);
            libc::signal(libc::SIGPROF, on_sigprof as extern "C" fn(libc::c_int) as libc::sighandler_t);
        }
        let main_id = main as usize;
        std::thread::spawn(move || loop {
            std::thread::sleep(std::time::Duration::from_millis(500));
            let Ok(req) = std::fs::read_to_string("/run/wili-sample-request") else { continue };
            let _ = std::fs::remove_file("/run/wili-sample-request");
            let secs: u64 = req.trim().parse().unwrap_or(10).min(16);
            COUNT.store(0, Ordering::Relaxed);
            let end = std::time::Instant::now() + std::time::Duration::from_secs(secs);
            while std::time::Instant::now() < end && COUNT.load(Ordering::Relaxed) < MAX {
                unsafe {
                    libc::pthread_kill(main_id as libc::pthread_t, libc::SIGPROF);
                }
                std::thread::sleep(std::time::Duration::from_millis(4));
            }
            let n = COUNT.load(Ordering::Relaxed).min(MAX);
            let maps = std::fs::read_to_string("/proc/self/maps").unwrap_or_default();
            let mut out = String::from("# maps\n");
            for l in maps.lines().filter(|l| l.contains("winos-shell") && l.contains("r-xp")) {
                out.push_str(l);
                out.push('\n');
            }
            out.push_str("# samples\n");
            for i in 0..n {
                let row = unsafe { &*std::ptr::addr_of!(FRAMES[i]) };
                let line: Vec<String> = row.iter().take_while(|&&a| a != 0).map(|a| format!("{a:x}")).collect();
                out.push_str(&line.join(" "));
                out.push('\n');
            }
            let _ = std::fs::write("/run/wili-samples.txt", out);
        });
    }
}
