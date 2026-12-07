mod auth;
mod icons;
mod install;
mod manual;
mod raid;
mod storage;
mod theme;
mod wallpaper;

use iced::widget::{
    button, column, container, image, progress_bar, row, scrollable, stack, text, text_input,
};
use iced::{
    time, window, Alignment, Color, ContentFit, Element, Length, Padding, Subscription, Task, Theme,
};
use install::{build_preview_steps, execute_real_install, InstallReport};
use manual::{ManualLayout, Role, Row};
use raid::{assess_storage, InstallPlan, RaidLevel};
use std::collections::BTreeSet;
use std::fs::File;
use std::io::BufWriter;
use std::path::PathBuf;
use std::process::{Command, ExitCode};
use std::sync::{Arc, Mutex};
use std::thread;
use std::time::Duration;
use storage::{
    format_capacity, is_live_winos_environment, preview_demo_disks, probe_physical_disks,
    DiskBus, PhysicalDisk,
};
use theme::{
    badge_style, banner_style, ghost_button, glass_input_style, install_progress_style,
    mode_pill_button, primary_button, selectable_card_button, sub_card_style, swatch_button,
    wizard_card_style, Accent, Palette,
};

fn main() -> ExitCode {
    let args: Vec<String> = std::env::args().collect();
    if args.iter().any(|a| a == "--cli-install") {
        return run_cli_install(&args);
    }

    let standalone = std::env::var("WINOS_DESKTOP_SESSION").as_deref() == Ok("1");
    let res = iced::application(InstallerApp::boot, InstallerApp::update, InstallerApp::view)
        .title(|_: &InstallerApp| "Установка WiLi OS".to_string())
        .theme(InstallerApp::theme)
        .subscription(InstallerApp::subscription)
        .decorations(!standalone)
        .window_size((1200.0, 760.0))
        .run();

    match res {
        Ok(()) => ExitCode::SUCCESS,
        Err(e) => {
            eprintln!("[winos-installer] GUI error: {e}");
            ExitCode::FAILURE
        }
    }
}

/// Non-interactive CLI installer for automated QEMU/KVM & enterprise deployment:
/// `winos-installer --cli-install --raid 0 --disks /dev/nvme0n1,/dev/nvme1n1 --user Alex --password secret --no-auto-login --hostname WiLi-NVMe --execute`
fn run_cli_install(args: &[String]) -> ExitCode {
    let mut raid_str = "single".to_string();
    let mut disks_csv = String::new();
    let mut user_name = "User".to_string();
    let mut hostname = "WiLi-PC".to_string();
    let mut timezone = "Europe/Moscow".to_string();
    let mut password = String::new();
    let mut auto_login = true;
    let mut execute = false;

    let mut i = 1;
    while i < args.len() {
        match args[i].as_str() {
            "--raid" if i + 1 < args.len() => {
                raid_str = args[i + 1].clone();
                i += 2;
            }
            "--disks" if i + 1 < args.len() => {
                disks_csv = args[i + 1].clone();
                i += 2;
            }
            "--user" if i + 1 < args.len() => {
                user_name = args[i + 1].clone();
                i += 2;
            }
            "--hostname" if i + 1 < args.len() => {
                hostname = args[i + 1].clone();
                i += 2;
            }
            "--timezone" if i + 1 < args.len() => {
                timezone = args[i + 1].clone();
                i += 2;
            }
            "--password" if i + 1 < args.len() => {
                password = args[i + 1].clone();
                i += 2;
            }
            "--auto-login" => {
                auto_login = true;
                i += 1;
            }
            "--no-auto-login" => {
                auto_login = false;
                i += 1;
            }
            "--execute" => {
                execute = true;
                i += 1;
            }
            _ => i += 1,
        }
    }

    if !password.is_empty() && password.chars().count() < 4 {
        eprintln!("Ошибка: пароль должен содержать минимум 4 символа.");
        return ExitCode::FAILURE;
    }
    let password_hash = if password.is_empty() {
        String::new()
    } else {
        auth::hash_password(&password)
    };

    let Some(raid_level) = RaidLevel::from_cli(&raid_str) else {
        eprintln!("Неизвестный уровень RAID: '{raid_str}' (допустимо: single, 0, 1, 5, 10)");
        return ExitCode::FAILURE;
    };

    let all_disks = probe_physical_disks();
    let requested: Vec<&str> = disks_csv
        .split(',')
        .map(|s| s.trim())
        .filter(|s| !s.is_empty())
        .collect();
    let selected: Vec<PhysicalDisk> = all_disks
        .into_iter()
        .filter(|d| requested.iter().any(|r| r == &d.dev_path || r == &d.name))
        .collect();

    let assessment = assess_storage(&selected, raid_level);
    if !assessment.valid {
        eprintln!(
            "Ошибка конфигурации дисков: {}",
            assessment
                .validation_error
                .unwrap_or_else(|| "недопустимый набор дисков".into())
        );
        return ExitCode::FAILURE;
    }

    let plan = InstallPlan {
        disks: selected,
        raid_level,
        assessment,
        user_name,
        hostname,
        timezone,
        locale_ru: true,
        dark_mode: true,
        accent_name: "Ocean".into(),
        gaming_profile: true,
        auto_login,
        password_hash,
        password_plain: password.clone(),
        manual: None,
    };

    println!("=== План установки WiLi OS ===");
    println!("  Режим       : {}", plan.raid_level.title_ru());
    println!(
        "  Диски       : {}",
        plan.disks
            .iter()
            .map(|d| format!("{} ({})", d.dev_path, format_capacity(d.size_bytes)))
            .collect::<Vec<_>>()
            .join(", ")
    );
    println!("  Целевой том : {}", plan.target_volume_device());
    println!(
        "  Объём C:\\   : {}",
        format_capacity(plan.assessment.drive_c_bytes)
    );
    println!("  Скорость    : {}", plan.assessment.speed_label);
    println!(
        "  Пароль      : {}",
        if plan.has_password() {
            "Задан (SHA-256)"
        } else {
            "Не задан"
        }
    );
    println!(
        "  Автовход    : {}",
        if plan.auto_login { "Включён" } else { "Выключен (экран входа)" }
    );

    if !execute {
        println!("(Режим dry-run — добавьте --execute для реальной установки)");
        return ExitCode::SUCCESS;
    }

    match execute_real_install(&plan, |pct, msg| {
        println!("[{:>3}%] {msg}", (pct * 100.0) as u32);
    }) {
        Ok(report) => {
            println!("=== WiLi OS успешно установлена ===");
            println!("  Том         : {}", report.target_volume);
            println!("  RAID        : {}", report.raid_level.title_ru());
            if let Some(u) = report.raid_uuid {
                println!("  RAID UUID   : {u}");
            }
            println!("  ESP зеркал  : {}", report.esp_count);
            println!("  Casefold C: : {}", report.casefold_enabled);
            ExitCode::SUCCESS
        }
        Err(e) => {
            eprintln!("Ошибка установки: {e}");
            ExitCode::FAILURE
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Step {
    Welcome = 0,
    StorageRaid = 1,
    Profile = 2,
    Review = 3,
    Installing = 4,
}

#[derive(Debug, Clone)]
struct LiveInstallState {
    progress: f32,
    current_message: String,
    logs: Vec<String>,
    finished: bool,
    error: Option<String>,
    report: Option<InstallReport>,
}

impl Default for LiveInstallState {
    fn default() -> Self {
        Self {
            progress: 0.0,
            current_message: "Подготовка к установке...".into(),
            logs: Vec::new(),
            finished: false,
            error: None,
            report: None,
        }
    }
}

#[derive(Debug, Clone)]
enum Message {
    Tick,
    GoToStep(Step),
    NextStep,
    PrevStep,

    // Step 0: Welcome
    SetLocaleRu(bool),
    ToggleTheme,
    SetAccent(Accent),
    SetTimezone(String),

    // Step 1: Storage & RAID
    SetRaidMode(bool),
    ToggleDisk(usize),
    SelectRaidLevel(RaidLevel),
    SetManualMode,
    ManualPickDisk(usize),
    ManualDelete(u32),
    ManualRestore(u32),
    ManualSetRole(u32, Role),
    ManualUnsetRole(u32),
    ManualCreate(usize, Role),
    ManualRemoveNew(usize),
    ManualWipeAll(bool),
    ManualToggleEspFormat,
    ManualSizeChanged(String),
    RefreshDisks,

    // Step 2: Profile
    UserNameChanged(String),
    HostnameChanged(String),
    PasswordChanged(String),
    PasswordConfirmChanged(String),
    ToggleShowPassword,
    ToggleAutoLogin,
    SetGamingProfile(bool),

    // Step 3: Review
    ToggleConfirmErase,
    StartInstall,

    // Step 4: Installing / Done
    ToggleShowLogs,
    RebootNow,
    ExitInstaller,

    // Screenshot capture
    ScreenshotCaptured(window::Screenshot),
}

struct InstallerApp {
    step: Step,
    live_winos: bool,
    using_demo_disks: bool,
    wp_dark: image::Handle,
    wp_light: image::Handle,

    // Appearance & Locale
    locale_ru: bool,
    dark_mode: bool,
    accent: Accent,
    timezone: String,

    // Storage & RAID
    disks: Vec<PhysicalDisk>,
    raid_mode: bool,
    selected_indices: BTreeSet<usize>,
    raid_level: RaidLevel,
    manual_mode: bool,
    manual: Option<ManualLayout>,
    manual_size_input: String,
    manual_error: Option<String>,

    // Profile
    user_name: String,
    hostname: String,
    password: String,
    password_confirm: String,
    show_password: bool,
    auto_login: bool,
    gaming_profile: bool,

    // Review & Install execution
    confirm_erase: bool,
    show_logs: bool,
    install_progress: f32,
    install_status: String,
    install_logs: Vec<String>,
    install_done: bool,
    install_error: Option<String>,
    live_shared: Option<Arc<Mutex<LiveInstallState>>>,
    preview_steps: Vec<(f32, String)>,
    preview_cursor: usize,

    // Single-shot screenshot capture
    capture_out: Option<PathBuf>,
    capture_requested: bool,
}

impl InstallerApp {
    fn boot() -> (Self, Task<Message>) {
        let live_winos = is_live_winos_environment();
        let force_demo = std::env::var("WINOS_INSTALLER_DEMO_DISKS").as_deref() == Ok("1");
        let probed = probe_physical_disks();
        let usable_real: Vec<PhysicalDisk> =
            probed.iter().filter(|d| !d.is_live_media).cloned().collect();

        let (disks, using_demo_disks) = if force_demo || (!live_winos && usable_real.len() < 2) {
            (preview_demo_disks(), true)
        } else if !probed.is_empty() {
            (probed, !live_winos)
        } else {
            (preview_demo_disks(), true)
        };

        let mut selected_indices = BTreeSet::new();
        let mut raid_mode = false;
        let mut raid_level = RaidLevel::Single;
        let mut step = Step::Welcome;
        let mut dark_mode = true;
        let mut accent = Accent::Ocean;
        let mut confirm_erase = false;
        let mut show_logs = false;
        let mut install_progress = 0.0f32;
        let mut install_status = String::new();
        let mut install_logs = Vec::new();
        let mut install_done = false;
        let mut init_user_name = String::new();
        let mut init_password = String::new();
        let mut init_password_confirm = String::new();
        let mut init_auto_login = true;

        // Pre-select first non-live disk by default
        if let Some(first_idx) = disks.iter().position(|d| !d.is_live_media) {
            selected_indices.insert(first_idx);
        }

        let initial_view = std::env::var("WINOS_INITIAL_VIEW").unwrap_or_default();
        match initial_view.as_str() {
            "welcome" => {
                step = Step::Welcome;
            }
            "raid0_nvme" => {
                step = Step::StorageRaid;
                raid_mode = true;
                raid_level = RaidLevel::Raid0;
                selected_indices.clear();
                selected_indices.insert(0);
                selected_indices.insert(1);
            }
            "raid5_light" => {
                step = Step::StorageRaid;
                dark_mode = false;
                accent = Accent::Violet;
                raid_mode = true;
                raid_level = RaidLevel::Raid5;
                selected_indices.clear();
                selected_indices.insert(0);
                selected_indices.insert(1);
                selected_indices.insert(2);
            }
            "profile" => {
                step = Step::Profile;
                raid_mode = true;
                raid_level = RaidLevel::Raid0;
                selected_indices.clear();
                selected_indices.insert(0);
                selected_indices.insert(1);
                init_user_name = "Алексей".into();
                init_password = "WiLi OS2026".into();
                init_password_confirm = "WiLi OS2026".into();
                init_auto_login = false;
            }
            "review" => {
                step = Step::Review;
                accent = Accent::Ocean;
                raid_mode = true;
                raid_level = RaidLevel::Raid0;
                selected_indices.clear();
                selected_indices.insert(0);
                selected_indices.insert(1);
                init_user_name = "Алексей".into();
                init_password = "WiLi OS2026".into();
                init_password_confirm = "WiLi OS2026".into();
                init_auto_login = false;
                confirm_erase = true;
            }
            "complete" => {
                step = Step::Installing;
                accent = Accent::Emerald;
                raid_mode = true;
                raid_level = RaidLevel::Raid0;
                selected_indices.clear();
                selected_indices.insert(0);
                selected_indices.insert(1);
                install_progress = 1.0;
                install_done = true;
                show_logs = true;
                install_status =
                    "Установка WiLi OS завершена! Том: /dev/md0 (RAID 0) • casefold=true".into();
                install_logs = vec![
                    "GPT-разметка создана на /dev/nvme0n1 и /dev/nvme1n1 (p1=512M UEFI ESP, p2=RAID)".into(),
                    "mdadm --create /dev/md0 --level=0 --raid-devices=2 --chunk=256 /dev/nvme0n1p2 /dev/nvme1n1p2".into(),
                    "mkfs.ext4 -L WiLiOS_C -O casefold /dev/md0 (1.86 ТБ)".into(),
                    "Образ WiLi OS 0.5 (Linux 7.3.8 + winos_nt + binfmt_pe + Wine 10/DXVK) развёрнут".into(),
                    "Загрузчик UEFI зеркалирован на оба NVMe-накопителя (ESP ×2)".into(),
                ];
            }
            _ => {}
        }

        let capture_out = std::env::var("WINOS_CAPTURE_OUT")
            .ok()
            .filter(|s| !s.trim().is_empty())
            .map(PathBuf::from);

        let app = Self {
            step,
            live_winos,
            using_demo_disks,
            wp_dark: wallpaper::generate_dark_wallpaper(),
            wp_light: wallpaper::generate_light_wallpaper(),
            locale_ru: true,
            dark_mode,
            accent,
            timezone: "Europe/Kyiv (UTC+2)".into(),
            disks,
            raid_mode,
            selected_indices,
            raid_level,
            manual_mode: false,
            manual: None,
            manual_size_input: String::new(),
            manual_error: None,
            user_name: init_user_name,
            hostname: "WiLi-PC".into(),
            password: init_password,
            password_confirm: init_password_confirm,
            show_password: false,
            auto_login: init_auto_login,
            gaming_profile: true,
            confirm_erase,
            show_logs,
            install_progress,
            install_status,
            install_logs,
            install_done,
            install_error: None,
            live_shared: None,
            preview_steps: Vec::new(),
            preview_cursor: 0,
            capture_out,
            capture_requested: false,
        };

        (app, Task::none())
    }

    fn theme(&self) -> Theme {
        if self.dark_mode {
            Theme::Dark
        } else {
            Theme::Light
        }
    }

    fn palette(&self) -> Palette {
        Palette::build(self.dark_mode, self.accent)
    }

    fn selected_disks(&self) -> Vec<PhysicalDisk> {
        self.selected_indices
            .iter()
            .filter_map(|&idx| self.disks.get(idx).cloned())
            .collect()
    }

    fn effective_raid_level(&self) -> RaidLevel {
        if self.raid_mode {
            self.raid_level
        } else {
            RaidLevel::Single
        }
    }

    fn build_plan(&self) -> InstallPlan {
        let manual = if self.manual_mode { self.manual.clone() } else { None };
        let (disks, level, assessment) = if self.manual_mode {
            let disks: Vec<PhysicalDisk> = manual.iter().map(|m| m.disk.clone()).collect();
            let mut a = assess_storage(&disks, RaidLevel::Single);
            match manual.as_ref().map(|m| m.validate()) {
                Some(Ok(())) => {
                    a.valid = true;
                    a.validation_error = None;
                }
                Some(Err(e)) => {
                    a.valid = false;
                    a.validation_error = Some(e);
                }
                None => {
                    a.valid = false;
                    a.validation_error = Some("Выберите диск.".into());
                }
            }
            a.drive_c_bytes = manual
                .as_ref()
                .and_then(|m| m.role_size(Role::System))
                .unwrap_or(0);
            a.caution_note = None;
            a.size_mismatch_warning = None;
            (disks, RaidLevel::Single, a)
        } else {
            let disks = self.selected_disks();
            let level = self.effective_raid_level();
            let a = assess_storage(&disks, level);
            (disks, level, a)
        };
        let user = self.user_name.trim();
        let host = self.hostname.trim();
        let accent_name = match self.accent {
            Accent::Ocean => "Ocean",
            Accent::Violet => "Violet",
            Accent::Emerald => "Emerald",
            Accent::Coral => "Coral",
        }
        .to_string();
        let (password_hash, password_plain) =
            match auth::validate_installer_password(&self.password, &self.password_confirm) {
                Ok(Some(pw)) => (auth::hash_password(&pw), pw),
                _ => (String::new(), String::new()),
            };
        InstallPlan {
            disks,
            raid_level: level,
            assessment,
            user_name: if user.is_empty() {
                "User".into()
            } else {
                user.into()
            },
            hostname: if host.is_empty() {
                "WiLi-PC".into()
            } else {
                host.into()
            },
            timezone: self.timezone.clone(),
            locale_ru: self.locale_ru,
            dark_mode: self.dark_mode,
            accent_name,
            gaming_profile: self.gaming_profile,
            auto_login: self.auto_login,
            password_hash,
            password_plain,
            manual,
        }
    }

    fn profile_can_continue(&self) -> bool {
        !self.user_name.trim().is_empty()
            && !self.hostname.trim().is_empty()
            && auth::validate_installer_password(&self.password, &self.password_confirm).is_ok()
    }

    fn subscription(&self) -> Subscription<Message> {
        if self.capture_out.is_some() {
            return time::every(Duration::from_millis(550)).map(|_| Message::Tick);
        }
        if self.step == Step::Installing && !self.install_done && self.install_error.is_none() {
            return time::every(Duration::from_millis(320)).map(|_| Message::Tick);
        }
        Subscription::none()
    }

    fn update(&mut self, message: Message) -> Task<Message> {
        match message {
            Message::Tick => {
                if self.capture_out.is_some() {
                    if !self.capture_requested {
                        self.capture_requested = true;
                        return window::oldest()
                            .and_then(window::screenshot)
                            .map(Message::ScreenshotCaptured);
                    }
                    return Task::none();
                }

                if self.step == Step::Installing && !self.install_done && self.install_error.is_none()
                {
                    if let Some(ref shared) = self.live_shared {
                        if let Ok(st) = shared.lock() {
                            self.install_progress = st.progress;
                            self.install_status = st.current_message.clone();
                            self.install_logs = st.logs.clone();
                            self.install_done = st.finished;
                            self.install_error = st.error.clone();
                        }
                    } else if self.preview_cursor < self.preview_steps.len() {
                        let (pct, msg) = self.preview_steps[self.preview_cursor].clone();
                        self.install_progress = pct;
                        self.install_status = msg.clone();
                        self.install_logs.push(msg);
                        self.preview_cursor += 1;
                        if self.preview_cursor >= self.preview_steps.len() {
                            self.install_done = true;
                        }
                    }
                }
            }
            Message::GoToStep(s) => {
                if self.step != Step::Installing {
                    self.step = s;
                }
            }
            Message::NextStep => match self.step {
                Step::Welcome => self.step = Step::StorageRaid,
                Step::StorageRaid => {
                    if self.build_plan().assessment.valid {
                        self.step = Step::Profile;
                    }
                }
                Step::Profile => {
                    if self.profile_can_continue() {
                        self.step = Step::Review;
                    }
                }
                Step::Review => {}
                Step::Installing => {}
            },
            Message::PrevStep => match self.step {
                Step::Welcome => {}
                Step::StorageRaid => self.step = Step::Welcome,
                Step::Profile => self.step = Step::StorageRaid,
                Step::Review => self.step = Step::Profile,
                Step::Installing => {
                    if self.install_error.is_some() {
                        self.step = Step::Review;
                        self.install_error = None;
                    }
                }
            },
            Message::SetLocaleRu(ru) => self.locale_ru = ru,
            Message::ToggleTheme => self.dark_mode = !self.dark_mode,
            Message::SetAccent(a) => self.accent = a,
            Message::SetTimezone(tz) => self.timezone = tz,
            Message::SetRaidMode(enable_raid) => {
                self.manual_mode = false;
                self.raid_mode = enable_raid;
                if enable_raid {
                    if self.raid_level == RaidLevel::Single {
                        self.raid_level = RaidLevel::Raid0;
                    }
                    // Auto-select first 2 non-live disks (preferring NVMe) for instant 2× NVMe RAID 0 delight!
                    if self.selected_indices.len() < 2 {
                        self.selected_indices.clear();
                        for (idx, d) in self.disks.iter().enumerate() {
                            if !d.is_live_media {
                                self.selected_indices.insert(idx);
                                if self.selected_indices.len() == 2 {
                                    break;
                                }
                            }
                        }
                    }
                } else {
                    self.raid_level = RaidLevel::Single;
                    if let Some(&first) = self.selected_indices.iter().next() {
                        self.selected_indices.clear();
                        self.selected_indices.insert(first);
                    }
                }
            }
            Message::ToggleDisk(idx) => {
                if let Some(d) = self.disks.get(idx) {
                    if d.is_live_media {
                        return Task::none();
                    }
                }
                if !self.raid_mode {
                    self.selected_indices.clear();
                    self.selected_indices.insert(idx);
                } else if self.selected_indices.contains(&idx) {
                    self.selected_indices.remove(&idx);
                } else {
                    self.selected_indices.insert(idx);
                }
            }
            Message::SetManualMode => {
                self.manual_mode = true;
                self.manual_error = None;
                if self.manual.is_none() {
                    let first = self
                        .selected_indices
                        .iter()
                        .copied()
                        .find(|&i| self.disks.get(i).map_or(false, |d| !d.is_live_media))
                        .or_else(|| self.disks.iter().position(|d| !d.is_live_media));
                    if let Some(i) = first {
                        self.manual = Some(ManualLayout::new(self.disks[i].clone()));
                    }
                }
            }
            Message::ManualPickDisk(i) => {
                if let Some(d) = self.disks.get(i) {
                    if !d.is_live_media {
                        self.manual = Some(ManualLayout::new(d.clone()));
                        self.manual_error = None;
                    }
                }
            }
            Message::ManualDelete(n) => {
                self.manual_error = None;
                if let Some(m) = self.manual.as_mut() {
                    m.delete_part(n);
                }
            }
            Message::ManualRestore(n) => {
                self.manual_error = None;
                if let Some(m) = self.manual.as_mut() {
                    m.restore_part(n);
                }
            }
            Message::ManualSetRole(n, r) => {
                self.manual_error = None;
                if let Some(m) = self.manual.as_mut() {
                    m.set_role(n, r);
                }
            }
            Message::ManualUnsetRole(n) => {
                self.manual_error = None;
                if let Some(m) = self.manual.as_mut() {
                    m.unset_role(n);
                }
            }
            Message::ManualCreate(gap, role) => {
                let size = self
                    .manual_size_input
                    .trim()
                    .replace(',', ".")
                    .parse::<f64>()
                    .ok()
                    .filter(|v| *v > 0.0)
                    .map(|gb| (gb * manual::GIB as f64) as u64);
                if let Some(m) = self.manual.as_mut() {
                    self.manual_error = m.create(gap, role, size).err();
                }
            }
            Message::ManualRemoveNew(i) => {
                self.manual_error = None;
                if let Some(m) = self.manual.as_mut() {
                    m.remove_new(i);
                }
            }
            Message::ManualWipeAll(w) => {
                self.manual_error = None;
                if let Some(m) = self.manual.as_mut() {
                    m.set_wipe_all(w);
                }
            }
            Message::ManualToggleEspFormat => {
                if let Some(m) = self.manual.as_mut() {
                    m.esp_format = !m.esp_format;
                }
            }
            Message::ManualSizeChanged(v) => self.manual_size_input = v,
            Message::SelectRaidLevel(lvl) => {
                self.raid_mode = lvl != RaidLevel::Single;
                self.raid_level = lvl;
            }
            Message::RefreshDisks => {
                if self.live_winos {
                    self.disks = probe_physical_disks();
                    if let Some(m) = self.manual.as_ref() {
                        let dev = m.disk.dev_path.clone();
                        self.manual = self
                            .disks
                            .iter()
                            .find(|d| d.dev_path == dev)
                            .cloned()
                            .map(ManualLayout::new);
                    }
                    self.selected_indices.clear();
                    if let Some(first) = self.disks.iter().position(|d| !d.is_live_media) {
                        self.selected_indices.insert(first);
                    }
                }
            }
            Message::UserNameChanged(s) => self.user_name = s,
            Message::HostnameChanged(s) => self.hostname = s,
            Message::PasswordChanged(s) => self.password = s,
            Message::PasswordConfirmChanged(s) => self.password_confirm = s,
            Message::ToggleShowPassword => self.show_password = !self.show_password,
            Message::ToggleAutoLogin => self.auto_login = !self.auto_login,
            Message::SetGamingProfile(g) => self.gaming_profile = g,
            Message::ToggleConfirmErase => self.confirm_erase = !self.confirm_erase,
            Message::StartInstall => {
                let plan = self.build_plan();
                if !plan.assessment.valid || !self.confirm_erase {
                    return Task::none();
                }
                self.step = Step::Installing;
                self.install_progress = 0.04;
                self.install_done = false;
                self.install_error = None;
                self.install_logs.clear();

                if self.live_winos && !self.using_demo_disks {
                    let shared = Arc::new(Mutex::new(LiveInstallState::default()));
                    self.live_shared = Some(shared.clone());
                    thread::spawn(move || {
                        let res = execute_real_install(&plan, |pct, msg| {
                            if let Ok(mut st) = shared.lock() {
                                st.progress = pct;
                                st.current_message = msg.to_string();
                                st.logs.push(msg.to_string());
                            }
                        });
                        if let Ok(mut st) = shared.lock() {
                            match res {
                                Ok(rep) => {
                                    st.progress = 1.0;
                                    st.finished = true;
                                    st.report = Some(rep);
                                }
                                Err(err) => {
                                    st.error = Some(err);
                                }
                            }
                        }
                    });
                } else {
                    self.live_shared = None;
                    self.preview_steps = build_preview_steps(&plan);
                    self.preview_cursor = 0;
                    self.install_status = "Запуск безопасного предпросмотра установки...".into();
                }
            }
            Message::ToggleShowLogs => self.show_logs = !self.show_logs,
            Message::RebootNow => {
                if self.live_winos {
                    let _ = Command::new("/bin/reboot").arg("-f").status();
                }
                return iced::exit();
            }
            Message::ExitInstaller => {
                return iced::exit();
            }
            Message::ScreenshotCaptured(shot) => {
                if let Some(ref path) = self.capture_out {
                    let _ = save_png(path, shot.size.width, shot.size.height, &shot.rgba);
                }
                return iced::exit();
            }
        }
        Task::none()
    }

    fn view(&self) -> Element<'_, Message> {
        let p = self.palette();
        let wp = if self.dark_mode {
            self.wp_dark.clone()
        } else {
            self.wp_light.clone()
        };

        let bg = image(wp)
            .width(Length::Fill)
            .height(Length::Fill)
            .content_fit(ContentFit::Cover);

        let header = self.view_header(p);
        let body = match self.step {
            Step::Welcome => self.view_welcome(p),
            Step::StorageRaid => self.view_storage_raid(p),
            Step::Profile => self.view_profile(p),
            Step::Review => self.view_review(p),
            Step::Installing => self.view_installing(p),
        };
        let footer = self.view_footer(p);

        let wizard = container(
            column![header, body, footer]
                .spacing(16)
                .padding(Padding {
                    top: 22.0,
                    right: 28.0,
                    bottom: 22.0,
                    left: 28.0,
                })
                .height(Length::Fill),
        )
        .width(Length::Fixed(1080.0))
        .height(Length::Fixed(690.0))
        .style(wizard_card_style(p));

        let centered = container(wizard)
            .width(Length::Fill)
            .height(Length::Fill)
            .center_x(Length::Fill)
            .center_y(Length::Fill);

        stack![bg, centered].into()
    }

    fn view_header(&self, p: Palette) -> Element<'_, Message> {
        let steps = [
            (Step::Welcome, "Язык"),
            (Step::StorageRaid, "Диск"),
            (Step::Profile, "Пользователь"),
            (Step::Review, "Проверка"),
            (Step::Installing, "Установка"),
        ];

        let cur_idx = self.step as usize;
        let mut stepper = row![].spacing(6).align_y(Alignment::Center);
        for (st, label) in steps {
            let idx = st as usize;
            let active = idx == cur_idx;
            let done = idx < cur_idx || (self.step == Step::Installing && self.install_done);
            let pill_bg = if active {
                p.accent
            } else if done {
                Color::from_rgba(p.ok.r, p.ok.g, p.ok.b, 0.22)
            } else {
                p.pill_bg
            };
            let txt_col = if active {
                Color::WHITE
            } else if done {
                p.ok
            } else {
                p.text_muted
            };

            let pill = container(text(label).size(12).color(txt_col))
                .padding([5, 11])
                .style(badge_style(pill_bg, 10.0));
            let step_el: Element<'_, Message> = if done && self.step != Step::Installing {
                button(pill)
                    .padding(0)
                    .style(|_, _| button::Style::default())
                    .on_press(Message::GoToStep(st))
                    .into()
            } else {
                pill.into()
            };
            stepper = stepper.push(step_el);
        }

        // Предупреждаем только о демо-режиме; в обычной установке лишних значков нет.
        let mode_badge: Element<'_, Message> = if self.live_winos && !self.using_demo_disks {
            container(text("")).into()
        } else {
            container(text("Демо-режим").size(11).color(p.warn))
                .padding([4, 9])
                .style(badge_style(p.warn_bg, 8.0))
                .into()
        };

        let theme_btn = button(if self.dark_mode {
            icons::ic_sun(15.0, p.text_primary)
        } else {
            icons::ic_moon(15.0, p.text_primary)
        })
        .padding([6, 9])
        .style(ghost_button(p))
        .on_press(Message::ToggleTheme);

        row![
            row![
                icons::ic_winos_logo(34.0),
                text("Установка WiLi OS").size(15).color(p.text_primary),
            ]
            .spacing(10)
            .align_y(Alignment::Center),
            container(text("")).width(Length::Fill),
            stepper,
            container(text("")).width(Length::Fixed(10.0)),
            mode_badge,
            theme_btn,
        ]
        .spacing(8)
        .align_y(Alignment::Center)
        .into()
    }

    fn view_welcome(&self, p: Palette) -> Element<'_, Message> {
        let hero = column![
            row![
                icons::ic_winos_logo(58.0),
                column![
                    text("Добро пожаловать").size(28).color(p.text_primary),
                    text("Выберите язык, оформление и часовой пояс.")
                        .size(13.5)
                        .color(p.text_secondary),
                ]
                .spacing(4),
            ]
            .spacing(16)
            .align_y(Alignment::Center),
        ];

        // Language + Theme + Timezone controls
        let lang_card = container(
            column![
                row![
                    icons::ic_globe(15.0, p.accent),
                    text("Язык и раскладка").size(13).color(p.text_primary),
                ]
                .spacing(7)
                .align_y(Alignment::Center),
                row![
                    button(
                        column![
                            text("Русский").size(13.5).color(p.text_primary),
                            text("Раскладки: русская, английская").size(11).color(p.text_muted),
                        ]
                        .spacing(2)
                        .padding([6, 8])
                    )
                    .width(Length::Fill)
                    .style(selectable_card_button(p, self.locale_ru, false))
                    .on_press(Message::SetLocaleRu(true)),
                    button(
                        column![
                            text("English").size(13.5).color(p.text_primary),
                            text("Layouts: English, Russian").size(11).color(p.text_muted),
                        ]
                        .spacing(2)
                        .padding([6, 8])
                    )
                    .width(Length::Fill)
                    .style(selectable_card_button(p, !self.locale_ru, false))
                    .on_press(Message::SetLocaleRu(false)),
                ]
                .spacing(8),
            ]
            .spacing(10)
            .padding(14),
        )
        .width(Length::Fill)
        .style(sub_card_style(p));

        let look_card = container(
            column![
                text("Оформление").size(13).color(p.text_primary),
                row![
                    button(text("Тёмная").size(12.5))
                        .padding([8, 12])
                        .width(Length::Fill)
                        .style(selectable_card_button(p, self.dark_mode, false))
                        .on_press(if self.dark_mode {
                            Message::SetAccent(self.accent)
                        } else {
                            Message::ToggleTheme
                        }),
                    button(text("Светлая").size(12.5))
                        .padding([8, 12])
                        .width(Length::Fill)
                        .style(selectable_card_button(p, !self.dark_mode, false))
                        .on_press(if !self.dark_mode {
                            Message::SetAccent(self.accent)
                        } else {
                            Message::ToggleTheme
                        }),
                ]
                .spacing(8),
                row![
                    text("Цвет:").size(12).color(p.text_muted),
                    swatch(Accent::Ocean, self.accent),
                    swatch(Accent::Violet, self.accent),
                    swatch(Accent::Emerald, self.accent),
                    swatch(Accent::Coral, self.accent),
                ]
                .spacing(8)
                .align_y(Alignment::Center),
            ]
            .spacing(10)
            .padding(14),
        )
        .width(Length::Fill)
        .style(sub_card_style(p));

        let tz_choices = [
            "Europe/Kyiv (UTC+2)",
            "Europe/Moscow (UTC+3)",
            "Asia/Almaty (UTC+5)",
            "UTC (UTC+0)",
        ];
        let mut tz_row = row![text("Часовой пояс:").size(12.5).color(p.text_secondary)]
            .spacing(8)
            .align_y(Alignment::Center);
        for tz in tz_choices {
            let active = self.timezone == tz;
            tz_row = tz_row.push(
                button(text(tz).size(12))
                    .padding([6, 11])
                    .style(selectable_card_button(p, active, false))
                    .on_press(Message::SetTimezone(tz.to_string())),
            );
        }

        let tz_card = container(tz_row.padding([11, 14]))
            .width(Length::Fill)
            .style(sub_card_style(p));

        column![hero, row![lang_card, look_card].spacing(12), tz_card]
            .spacing(16)
            .height(Length::Fill)
            .into()
    }

    fn view_storage_raid(&self, p: Palette) -> Element<'_, Message> {
        let plan = self.build_plan();
        let assess = &plan.assessment;

        // Top title + Simple / RAID mode switcher
        let header_row = row![
            column![
                text("Куда установить WiLi OS?").size(22).color(p.text_primary),
                text(if self.manual_mode {
                    "Укажите, какие разделы удалить, создать или использовать. Остальные не изменятся."
                } else if self.raid_mode {
                    "Выберите два или больше дисков и тип массива. Данные на них будут удалены."
                } else {
                    "Выберите диск. Все данные на нём будут удалены."
                })
                .size(12.5)
                .color(p.text_secondary),
            ]
            .spacing(2)
            .width(Length::Fill),
            row![
                button(
                    row![
                        icons::ic_drive(14.0, if !self.raid_mode && !self.manual_mode { Color::WHITE } else { p.text_secondary }),
                        text("Один диск").size(12.5),
                    ]
                    .spacing(6)
                    .align_y(Alignment::Center)
                )
                .padding([8, 14])
                .style(mode_pill_button(p, !self.raid_mode && !self.manual_mode))
                .on_press(Message::SetRaidMode(false)),
                button(
                    row![
                        icons::ic_raid(14.0, if self.raid_mode && !self.manual_mode { Color::WHITE } else { p.text_secondary }),
                        text("Несколько дисков").size(12.5),
                    ]
                    .spacing(6)
                    .align_y(Alignment::Center)
                )
                .padding([8, 14])
                .style(mode_pill_button(p, self.raid_mode && !self.manual_mode))
                .on_press(Message::SetRaidMode(true)),
                button(text("Вручную").size(12.5))
                    .padding([8, 14])
                    .style(mode_pill_button(p, self.manual_mode))
                    .on_press(Message::SetManualMode),
            ]
            .spacing(8),
        ]
        .spacing(12)
        .align_y(Alignment::Center);

        if self.manual_mode {
            return column![header_row, self.view_manual(p)]
                .spacing(12)
                .height(Length::Fill)
                .into();
        }

        // 2-column grid of clean Hardware Drive Cards
        let mut drive_grid = column![].spacing(8);
        for chunk in self.disks.chunks(2).enumerate() {
            let (row_idx, slice) = chunk;
            let mut r = row![].spacing(10);
            for (offset, disk) in slice.iter().enumerate() {
                let idx = row_idx * 2 + offset;
                let selected = self.selected_indices.contains(&idx);
                r = r.push(self.view_drive_card(p, idx, disk, selected));
            }
            if slice.len() == 1 {
                r = r.push(container(text("")).width(Length::Fill));
            }
            drive_grid = drive_grid.push(r);
        }

        // RAID level selector row (visible in RAID mode)
        let raid_picker: Element<'_, Message> = if self.raid_mode {
            let n = self.selected_indices.len();
            let levels = [
                RaidLevel::Raid0,
                RaidLevel::Raid1,
                RaidLevel::Raid5,
                RaidLevel::Raid10,
            ];
            let mut r = row![].spacing(10);
            for lvl in levels {
                let enough = match lvl {
                    RaidLevel::Raid10 => n >= 4 && n % 2 == 0,
                    _ => n >= lvl.min_disks(),
                };
                let active = self.raid_level == lvl;
                let badge_txt = match lvl {
                    RaidLevel::Raid0 => "от 2 дисков",
                    RaidLevel::Raid1 => "от 2 дисков",
                    RaidLevel::Raid5 => "от 3 дисков",
                    RaidLevel::Raid10 => "4, 6 или 8 дисков",
                    RaidLevel::Single => "",
                };
                let card = button(
                    column![
                        row![
                            text(lvl.title_ru())
                                .size(14)
                                .color(if active { p.accent } else if enough { p.text_primary } else { p.text_muted }),
                            container(text("")).width(Length::Fill),
                            if active {
                                icons::ic_check(14.0, p.accent)
                            } else {
                                container(text("")).into()
                            },
                        ]
                        .align_y(Alignment::Center),
                        text(lvl.subtitle_ru())
                            .size(11.5)
                            .color(if enough { p.text_secondary } else { p.text_muted }),
                        text(badge_txt).size(10.5).color(p.text_muted),
                    ]
                    .spacing(3)
                    .padding([8, 10]),
                )
                .width(Length::Fill)
                .style(selectable_card_button(p, active, !enough))
                .on_press(Message::SelectRaidLevel(lvl));
                r = r.push(card);
            }
            r.into()
        } else {
            container(
                row![
                    icons::ic_shield(16.0, p.ok),
                    text("Разметка автоматическая: загрузочный раздел и диск C: на всё свободное место.")
                        .size(12)
                        .color(p.text_secondary),
                ]
                .spacing(10)
                .align_y(Alignment::Center)
                .padding([10, 14]),
            )
            .width(Length::Fill)
            .style(sub_card_style(p))
            .into()
        };

        // Visual Partition Layout Bar + 3 Metric Pills
        let summary_panel: Element<'_, Message> = if assess.valid {
            let esp_label = if self.raid_mode {
                format!("Загрузка ×{}", plan.disks.len())
            } else {
                "Загрузка".into()
            };
            let drive_c_label = format!(
                "Диск C: • {}",
                format_capacity(assess.drive_c_bytes)
            );

            let bar = row![
                container(text(esp_label).size(11).color(Color::WHITE))
                    .padding([7, 10])
                    .width(Length::FillPortion(2))
                    .style(badge_style(p.esp_bar, 8.0)),
                container(text("Система").size(11).color(Color::WHITE))
                    .padding([7, 10])
                    .width(Length::FillPortion(2))
                    .style(badge_style(p.sys_bar, 8.0)),
                container(text(drive_c_label).size(11.5).color(Color::WHITE))
                    .padding([7, 12])
                    .width(Length::FillPortion(6))
                    .style(badge_style(p.drive_c_bar, 8.0)),
            ]
            .spacing(4);

            let metrics = row![
                metric_pill(
                    p,
                    "Диск C:",
                    format_capacity(assess.drive_c_bytes),
                    p.accent
                ),
                metric_pill(p, "Скорость", assess.speed_label.clone(), p.ok),
                metric_pill(
                    p,
                    "Если диск сломается",
                    assess.fault_tolerance_label.clone(),
                    if plan.raid_level == RaidLevel::Raid0 {
                        p.warn
                    } else {
                        p.text_primary
                    }
                ),
            ]
            .spacing(10);

            let mut panel = column![
                text("Разметка")
                    .size(12)
                    .color(p.text_muted),
                bar,
                metrics,
            ]
            .spacing(9);

            if let Some(ref mismatch) = assess.size_mismatch_warning {
                panel = panel.push(
                    container(
                        row![
                            icons::ic_warn(15.0, p.warn),
                            text(mismatch.clone()).size(11.5).color(p.warn),
                        ]
                        .spacing(8)
                        .align_y(Alignment::Center)
                        .padding([7, 11]),
                    )
                    .width(Length::Fill)
                    .style(banner_style(p.warn_bg, p.warn)),
                );
            } else if let Some(ref note) = assess.caution_note {
                let col = if plan.raid_level == RaidLevel::Raid0 {
                    p.warn
                } else {
                    p.ok
                };
                let bg = if plan.raid_level == RaidLevel::Raid0 {
                    p.warn_bg
                } else {
                    Color::from_rgba(p.ok.r, p.ok.g, p.ok.b, 0.12)
                };
                panel = panel.push(
                    container(
                        row![
                            if plan.raid_level == RaidLevel::Raid0 {
                                icons::ic_warn(15.0, col)
                            } else {
                                icons::ic_shield(15.0, col)
                            },
                            text(note.clone()).size(11.5).color(p.text_secondary),
                        ]
                        .spacing(8)
                        .align_y(Alignment::Center)
                        .padding([7, 11]),
                    )
                    .width(Length::Fill)
                    .style(banner_style(bg, col)),
                );
            }

            container(panel.padding(14))
                .width(Length::Fill)
                .style(sub_card_style(p))
                .into()
        } else {
            let err = assess
                .validation_error
                .clone()
                .unwrap_or_else(|| "Выберите диски для установки.".to_string());
            container(
                row![
                    icons::ic_warn(18.0, p.warn),
                    text(err).size(13).color(p.warn),
                ]
                .spacing(10)
                .align_y(Alignment::Center)
                .padding(14),
            )
            .width(Length::Fill)
            .style(banner_style(p.warn_bg, p.warn))
            .into()
        };

        scrollable(
            column![header_row, drive_grid, raid_picker, summary_panel]
                .spacing(12)
                .width(Length::Fill),
        )
        .height(Length::Fill)
        .into()
    }

    fn view_manual(&self, p: Palette) -> Element<'_, Message> {
        // Выбор диска
        let mut disk_row = row![].spacing(8);
        for (i, d) in self.disks.iter().enumerate() {
            if d.is_live_media {
                continue;
            }
            let active = self.manual.as_ref().map_or(false, |m| m.disk.dev_path == d.dev_path);
            disk_row = disk_row.push(
                button(
                    column![
                        text(&d.model).size(12.5).color(p.text_primary),
                        text(format!("{} • {}", format_capacity(d.size_bytes), d.dev_path))
                            .size(11)
                            .color(p.text_muted),
                    ]
                    .spacing(2)
                    .padding([4, 6]),
                )
                .style(selectable_card_button(p, active, false))
                .on_press(Message::ManualPickDisk(i)),
            );
        }

        let Some(m) = self.manual.as_ref() else {
            return column![disk_row, text("Нет дисков для установки.").size(13).color(p.warn)]
                .spacing(10)
                .into();
        };

        let small = |label: String, active: bool, msg: Message| {
            button(text(label).size(11.5))
                .padding([4, 9])
                .style(mode_pill_button(p, active))
                .on_press(msg)
        };

        let toolbar = row![
            if m.wipe_all {
                small("Отменить очистку".into(), true, Message::ManualWipeAll(false))
            } else {
                small("Очистить диск".into(), false, Message::ManualWipeAll(true))
            },
            container(text("")).width(Length::Fill),
            text("Размер нового диска C:").size(11.5).color(p.text_muted),
            text_input("всё место", &self.manual_size_input)
                .on_input(Message::ManualSizeChanged)
                .padding([5, 8])
                .size(12)
                .width(Length::Fixed(90.0))
                .style(glass_input_style(p)),
            text("ГБ").size(11.5).color(p.text_muted),
        ]
        .spacing(8)
        .align_y(Alignment::Center);

        let col_w = [Length::Fixed(150.0), Length::Fixed(90.0), Length::Fixed(90.0), Length::Fixed(150.0)];
        let head = row![
            text("Раздел").size(11).color(p.text_muted).width(col_w[0]),
            text("Тип").size(11).color(p.text_muted).width(col_w[1]),
            text("Размер").size(11).color(p.text_muted).width(col_w[2]),
            text("Назначение").size(11).color(p.text_muted).width(col_w[3]),
            text("").width(Length::Fill),
        ]
        .spacing(10)
        .padding([0, 12]);

        let role_badge = |role: Option<Role>| -> Element<'_, Message> {
            match role {
                Some(r) => container(text(r.title()).size(11).color(Color::WHITE))
                    .padding([2, 8])
                    .style(badge_style(if r == Role::Esp { p.esp_bar } else { p.drive_c_bar }, 6.0))
                    .into(),
                None => text("—").size(12).color(p.text_muted).into(),
            }
        };

        let mut table = column![head].spacing(4);
        for r in m.rows() {
            let line: Element<'_, Message> = match r {
                Row::Existing { part, role } => {
                    let name = if !part.label.is_empty() {
                        part.label.clone()
                    } else {
                        part.name.clone()
                    };
                    let mut actions = row![
                        small("EFI".into(), role == Some(Role::Esp), if role == Some(Role::Esp) {
                            Message::ManualUnsetRole(part.number)
                        } else {
                            Message::ManualSetRole(part.number, Role::Esp)
                        }),
                        small("Диск C:".into(), role == Some(Role::System), if role == Some(Role::System) {
                            Message::ManualUnsetRole(part.number)
                        } else {
                            Message::ManualSetRole(part.number, Role::System)
                        }),
                    ]
                    .spacing(4)
                    .align_y(Alignment::Center);
                    if role == Some(Role::Esp) {
                        actions = actions.push(small(
                            if m.esp_format { "Форматировать ✓".into() } else { "Без форматирования".into() },
                            m.esp_format,
                            Message::ManualToggleEspFormat,
                        ));
                    }
                    actions = actions.push(small("Удалить".into(), false, Message::ManualDelete(part.number)));
                    row![
                        column![
                            text(manual::short_dev(&part.dev)).size(12.5).color(p.text_primary),
                            text(truncate(&name, 22)).size(10.5).color(p.text_muted),
                        ]
                        .width(col_w[0]),
                        text(part.fs_label().to_string()).size(12).color(p.text_secondary).width(col_w[1]),
                        text(format_capacity(part.size_bytes)).size(12).color(p.text_secondary).width(col_w[2]),
                        container(role_badge(role)).width(col_w[3]),
                        container(actions).width(Length::Fill).align_right(Length::Fill),
                    ]
                    .spacing(10)
                    .align_y(Alignment::Center)
                    .into()
                }
                Row::Deleted { part } => {
                    let restore: Element<'_, Message> = if m.wipe_all {
                        text("").into()
                    } else {
                        small("Вернуть".into(), false, Message::ManualRestore(part.number)).into()
                    };
                    row![
                        text(manual::short_dev(&part.dev)).size(12.5).color(p.text_muted).width(col_w[0]),
                        text(part.fs_label().to_string()).size(12).color(p.text_muted).width(col_w[1]),
                        text(format_capacity(part.size_bytes)).size(12).color(p.text_muted).width(col_w[2]),
                        text("будет удалён").size(12).color(p.danger).width(col_w[3]),
                        container(restore).width(Length::Fill).align_right(Length::Fill),
                    ]
                    .spacing(10)
                    .align_y(Alignment::Center)
                    .into()
                }
                Row::New { index, part } => row![
                    text("Новый раздел").size(12.5).color(p.ok).width(col_w[0]),
                    text(if part.role == Role::Esp { "FAT32" } else { "ext4" })
                        .size(12)
                        .color(p.text_secondary)
                        .width(col_w[1]),
                    text(format_capacity(part.size_bytes)).size(12).color(p.text_secondary).width(col_w[2]),
                    container(role_badge(Some(part.role))).width(col_w[3]),
                    container(small("Убрать".into(), false, Message::ManualRemoveNew(index)))
                        .width(Length::Fill)
                        .align_right(Length::Fill),
                ]
                .spacing(10)
                .align_y(Alignment::Center)
                .into(),
                Row::Free { index, gap } => row![
                    text("Свободно").size(12.5).color(p.text_muted).width(col_w[0]),
                    text("").width(col_w[1]),
                    text(format_capacity(gap.size_bytes)).size(12).color(p.text_secondary).width(col_w[2]),
                    text("").width(col_w[3]),
                    container(
                        row![
                            small("+ Загрузочный".into(), false, Message::ManualCreate(index, Role::Esp)),
                            small("+ Диск C:".into(), false, Message::ManualCreate(index, Role::System)),
                        ]
                        .spacing(4)
                    )
                    .width(Length::Fill)
                    .align_right(Length::Fill),
                ]
                .spacing(10)
                .align_y(Alignment::Center)
                .into(),
            };
            table = table.push(
                container(line)
                    .padding([6, 12])
                    .width(Length::Fill)
                    .style(sub_card_style(p)),
            );
        }

        let problem = self.manual_error.clone().or_else(|| m.validate().err());
        let status: Element<'_, Message> = match problem {
            Some(e) => container(
                row![icons::ic_warn(15.0, p.warn), text(e.clone()).size(12).color(p.warn)]
                    .spacing(8)
                    .align_y(Alignment::Center)
                    .padding([8, 12]),
            )
            .width(Length::Fill)
            .style(banner_style(p.warn_bg, p.warn))
            .into(),
            None => {
                let mut c = column![].spacing(3);
                for line in m.summary() {
                    c = c.push(text(line).size(12).color(p.text_secondary));
                }
                container(
                    row![icons::ic_shield(15.0, p.ok), c]
                        .spacing(8)
                        .padding([8, 12]),
                )
                .width(Length::Fill)
                .style(banner_style(Color::from_rgba(p.ok.r, p.ok.g, p.ok.b, 0.10), p.ok))
                .into()
            }
        };

        scrollable(column![disk_row, toolbar, table, status].spacing(10))
            .height(Length::Fill)
            .into()
    }

    fn view_drive_card<'a>(
        &'a self,
        p: Palette,
        idx: usize,
        disk: &'a PhysicalDisk,
        selected: bool,
    ) -> Element<'a, Message> {
        let bus_col = match disk.bus {
            DiskBus::Nvme => Color::from_rgb8(56, 189, 248),
            DiskBus::SataSsd | DiskBus::Virtio => p.ok,
            DiskBus::Hdd => p.warn,
            DiskBus::Usb => Color::from_rgb8(167, 139, 250),
        };
        let icon = match disk.bus {
            DiskBus::Nvme => icons::ic_nvme(26.0, if selected { p.accent } else { bus_col }),
            _ => icons::ic_drive(26.0, if selected { p.accent } else { bus_col }),
        };

        let check_badge: Element<'a, Message> = if disk.is_live_media {
            container(text("Live-носитель").size(10.5).color(p.text_muted))
                .padding([3, 8])
                .style(badge_style(p.pill_bg, 6.0))
                .into()
        } else if selected {
            container(icons::ic_check(13.0, Color::WHITE))
                .width(Length::Fixed(24.0))
                .height(Length::Fixed(24.0))
                .center_x(Length::Fixed(24.0))
                .center_y(Length::Fixed(24.0))
                .style(badge_style(p.accent, 12.0))
                .into()
        } else {
            container(text(""))
                .width(Length::Fixed(24.0))
                .height(Length::Fixed(24.0))
                .style(badge_style(p.pill_bg, 12.0))
                .into()
        };

        let bus_badge = container(text(disk.bus.badge()).size(10.5).color(bus_col))
            .padding([2, 7])
            .style(badge_style(Color::from_rgba(bus_col.r, bus_col.g, bus_col.b, 0.16), 6.0));

        let card_content = row![
            container(icon)
                .width(Length::Fixed(44.0))
                .height(Length::Fixed(44.0))
                .center_x(Length::Fixed(44.0))
                .center_y(Length::Fixed(44.0))
                .style(badge_style(
                    if selected { p.accent_soft } else { p.pill_bg },
                    11.0
                )),
            column![
                row![
                    text(&disk.model).size(13.5).color(p.text_primary),
                    container(text("")).width(Length::Fill),
                    text(format_capacity(disk.size_bytes))
                        .size(14)
                        .color(if selected { p.accent } else { p.text_primary }),
                ]
                .align_y(Alignment::Center),
                row![
                    bus_badge,
                    text(disk.dev_path.clone())
                        .size(11)
                        .color(p.text_muted),
                ]
                .spacing(8)
                .align_y(Alignment::Center),
            ]
            .spacing(5)
            .width(Length::Fill),
            check_badge,
        ]
        .spacing(12)
        .align_y(Alignment::Center)
        .padding([10, 12]);

        button(card_content)
            .width(Length::Fill)
            .style(selectable_card_button(p, selected, disk.is_live_media))
            .on_press(Message::ToggleDisk(idx))
            .into()
    }

    fn view_profile(&self, p: Palette) -> Element<'_, Message> {
        let user_clean = if self.user_name.trim().is_empty() {
            "User"
        } else {
            self.user_name.trim()
        };

        let title = column![
            text("Пользователь и безопасность").size(22).color(p.text_primary),
            text("Учётная запись, пароль и способ входа при включении компьютера.")
                .size(13)
                .color(p.text_secondary),
        ]
        .spacing(3);

        let user_card = container(
            column![
                row![
                    icons::ic_user(18.0, p.accent),
                    text("Учётная запись").size(14.5).color(p.text_primary),
                ]
                .spacing(8)
                .align_y(Alignment::Center),
                row![
                    column![
                        text("Имя пользователя").size(12).color(p.text_secondary),
                        text_input("Например: Иван", &self.user_name)
                            .on_input(Message::UserNameChanged)
                            .padding([9, 12])
                            .style(glass_input_style(p)),
                        text(format!("Папка: C:\\Users\\{user_clean}"))
                            .size(11.5)
                            .color(p.accent),
                    ]
                    .spacing(5)
                    .width(Length::Fill),
                    column![
                        text("Имя компьютера").size(12).color(p.text_secondary),
                        text_input("Например: WiLi-PC", &self.hostname)
                            .on_input(Message::HostnameChanged)
                            .padding([9, 12])
                            .style(glass_input_style(p)),
                        text("Видно в локальной сети")
                            .size(11.5)
                            .color(p.text_muted),
                    ]
                    .spacing(5)
                    .width(Length::Fill),
                ]
                .spacing(16),
            ]
            .spacing(11)
            .padding(16),
        )
        .width(Length::Fill)
        .style(sub_card_style(p));

        let pw_check = auth::validate_installer_password(&self.password, &self.password_confirm);
        let (pw_badge_txt, pw_badge_col, pw_hint_txt, pw_hint_col) = match pw_check {
            Ok(Some(_)) => (
                "Пароль задан (SHA-256)",
                p.ok,
                "Пароль защищает экран входа и экран блокировки WiLi OS.".to_string(),
                p.ok,
            ),
            Ok(None) if !self.auto_login => (
                "Без пароля",
                p.warn,
                "Автоматический вход выключен: задайте пароль для защиты либо войдите в 1 клик с экрана приветствия.".to_string(),
                p.warn,
            ),
            Ok(None) => (
                "Не задан (опционально)",
                p.text_muted,
                "Можно оставить пустым — пароль и автовход всегда можно изменить позже в «Настройках системы».".to_string(),
                p.text_muted,
            ),
            Err(err) => (
                "Проверьте пароль",
                p.danger,
                err,
                p.danger,
            ),
        };

        let security_card = container(
            column![
                row![
                    icons::ic_lock(18.0, p.accent),
                    text("Пароль и вход в систему").size(14.5).color(p.text_primary),
                    container(text("")).width(Length::Fill),
                    container(text(pw_badge_txt).size(11).color(pw_badge_col))
                        .padding([3, 10])
                        .style(badge_style(
                            Color::from_rgba(pw_badge_col.r, pw_badge_col.g, pw_badge_col.b, 0.14),
                            8.0
                        )),
                    button(
                        row![
                            icons::ic_eye(14.0, p.text_secondary),
                            text(if self.show_password { "Скрыть" } else { "Показать" })
                                .size(11.5)
                                .color(p.text_primary),
                        ]
                        .spacing(6)
                        .align_y(Alignment::Center)
                    )
                    .padding([5, 10])
                    .style(ghost_button(p))
                    .on_press(Message::ToggleShowPassword),
                ]
                .spacing(8)
                .align_y(Alignment::Center),
                row![
                    column![
                        text("Пароль пользователя").size(12).color(p.text_secondary),
                        text_input("Минимум 4 символа (или пусто)", &self.password)
                            .on_input(Message::PasswordChanged)
                            .secure(!self.show_password)
                            .padding([9, 12])
                            .style(glass_input_style(p)),
                    ]
                    .spacing(5)
                    .width(Length::Fill),
                    column![
                        text("Повторите пароль").size(12).color(p.text_secondary),
                        text_input("Подтверждение пароля", &self.password_confirm)
                            .on_input(Message::PasswordConfirmChanged)
                            .secure(!self.show_password)
                            .padding([9, 12])
                            .style(glass_input_style(p)),
                    ]
                    .spacing(5)
                    .width(Length::Fill),
                ]
                .spacing(16),
                text(pw_hint_txt).size(11.5).color(pw_hint_col),
                button(
                    row![
                        container(if self.auto_login {
                            icons::ic_check(12.0, Color::WHITE)
                        } else {
                            container(text("")).into()
                        })
                        .width(Length::Fixed(20.0))
                        .height(Length::Fixed(20.0))
                        .center_x(Length::Fixed(20.0))
                        .center_y(Length::Fixed(20.0))
                        .style(badge_style(
                            if self.auto_login { p.accent } else { p.pill_bg },
                            6.0
                        )),
                        column![
                            text("Автоматический вход в систему")
                                .size(13)
                                .color(p.text_primary),
                            text(if self.auto_login {
                                "Рабочий стол открывается сразу после включения ПК без запроса пароля."
                            } else {
                                "При каждом запуске WiLi OS будет открываться экран входа с запросом пароля."
                            })
                            .size(11)
                            .color(p.text_secondary),
                        ]
                        .spacing(2)
                        .width(Length::Fill),
                        container(
                            text(if self.auto_login { "Вкл" } else { "Выкл" })
                                .size(11)
                                .color(if self.auto_login { Color::WHITE } else { p.text_muted })
                        )
                        .padding([3, 10])
                        .style(badge_style(
                            if self.auto_login { p.accent } else { p.pill_bg },
                            999.0
                        )),
                    ]
                    .spacing(12)
                    .align_y(Alignment::Center)
                    .padding([8, 12])
                )
                .width(Length::Fill)
                .style(selectable_card_button(p, self.auto_login, false))
                .on_press(Message::ToggleAutoLogin),
            ]
            .spacing(11)
            .padding(16),
        )
        .width(Length::Fill)
        .style(sub_card_style(p));

        let perf_cards = row![
            button(
                column![
                    row![
                        icons::ic_bolt(17.0, p.accent),
                        text("Производительность (рекомендуется)")
                            .size(13.5)
                            .color(p.text_primary),
                    ]
                    .spacing(8)
                    .align_y(Alignment::Center),
                    text("Максимальная скорость в играх и программах.")
                        .size(11.5)
                        .color(p.text_secondary),
                ]
                .spacing(4)
                .padding([11, 14])
            )
            .width(Length::Fill)
            .style(selectable_card_button(p, self.gaming_profile, false))
            .on_press(Message::SetGamingProfile(true)),
            button(
                column![
                    row![
                        icons::ic_shield(17.0, p.ok),
                        text("Энергосбережение")
                            .size(13.5)
                            .color(p.text_primary),
                    ]
                    .spacing(8)
                    .align_y(Alignment::Center),
                    text("Тише и дольше работает от батареи.")
                        .size(11.5)
                        .color(p.text_secondary),
                ]
                .spacing(4)
                .padding([11, 14])
            )
            .width(Length::Fill)
            .style(selectable_card_button(p, !self.gaming_profile, false))
            .on_press(Message::SetGamingProfile(false)),
        ]
        .spacing(12);

        scrollable(
            column![title, user_card, security_card, perf_cards]
                .spacing(12)
                .width(Length::Fill),
        )
        .height(Length::Fill)
        .into()
    }

    fn view_review(&self, p: Palette) -> Element<'_, Message> {
        let plan = self.build_plan();
        let disk_list = plan
            .disks
            .iter()
            .map(|d| format!("{} — {} ({})", d.model, format_capacity(d.size_bytes), d.dev_path))
            .collect::<Vec<_>>()
            .join("\n");

        let title = column![
            text("Всё готово").size(22).color(p.text_primary),
            text("Проверьте параметры перед установкой.")
                .size(13)
                .color(p.text_secondary),
        ]
        .spacing(3);

        let summary = container(
            column![
                review_row(
                    p,
                    "Тип установки",
                    &if plan.manual.is_some() {
                        "Ручная разметка".to_string()
                    } else if plan.raid_level == RaidLevel::Single {
                        "Один диск".to_string()
                    } else {
                        format!("{} из {} дисков", plan.raid_level.title_ru(), plan.disks.len())
                    }
                ),
                review_row(
                    p,
                    if plan.manual.is_some() { "Изменения" } else { "Диски (будут очищены)" },
                    &match plan.manual.as_ref() {
                        Some(m) => format!("{} — {}\n{}", m.disk.model, m.disk.dev_path, m.summary().join("\n")),
                        None => disk_list.clone(),
                    }
                ),
                review_row(p, "Размер диска C:", &format_capacity(plan.assessment.drive_c_bytes)),
                review_row(p, "Пользователь", &plan.user_name),
                review_row(
                    p,
                    "Пароль",
                    if plan.has_password() {
                        "Установлен (защита SHA-256)"
                    } else {
                        "Не задан (вход без пароля)"
                    }
                ),
                review_row(
                    p,
                    "Вход в систему",
                    if plan.auto_login {
                        "Автоматический вход"
                    } else {
                        "Запрашивать вход на экране блокировки"
                    }
                ),
                review_row(p, "Имя компьютера", &plan.hostname),
                review_row(p, "Часовой пояс", &plan.timezone),
            ]
            .spacing(10)
            .padding(18),
        )
        .width(Length::Fill)
        .style(sub_card_style(p));

        let danger_confirm = button(
            row![
                container(if self.confirm_erase {
                    icons::ic_check(13.0, Color::WHITE)
                } else {
                    container(text("")).into()
                })
                .width(Length::Fixed(22.0))
                .height(Length::Fixed(22.0))
                .center_x(Length::Fixed(22.0))
                .center_y(Length::Fixed(22.0))
                .style(badge_style(
                    if self.confirm_erase { p.accent } else { p.pill_bg },
                    6.0
                )),
                icons::ic_warn(18.0, p.warn),
                column![
                    text(if plan.manual.is_some() {
                        "Я понимаю, что данные на удаляемых и форматируемых разделах пропадут"
                    } else {
                        "Я понимаю, что все данные на этих дисках будут удалены"
                    })
                        .size(13.5)
                        .color(p.text_primary),
                    text(if self.live_winos && !self.using_demo_disks {
                        "Восстановить их после установки будет нельзя."
                    } else {
                        "Демо-режим: диски этого компьютера не изменятся."
                    })
                    .size(11.5)
                    .color(p.text_muted),
                ]
                .spacing(2),
            ]
            .spacing(12)
            .align_y(Alignment::Center)
            .padding([12, 16]),
        )
        .width(Length::Fill)
        .style(selectable_card_button(p, self.confirm_erase, false))
        .on_press(Message::ToggleConfirmErase);

        column![title, summary, danger_confirm]
            .spacing(14)
            .height(Length::Fill)
            .into()
    }

    fn view_installing(&self, p: Palette) -> Element<'_, Message> {
        let pct = (self.install_progress * 100.0).round() as u32;

        let heading = if let Some(ref err) = self.install_error {
            column![
                row![
                    icons::ic_warn(28.0, p.danger),
                    text("Установка не удалась").size(24).color(p.danger),
                ]
                .spacing(10)
                .align_y(Alignment::Center),
                text(err).size(13).color(p.text_secondary),
            ]
            .spacing(6)
        } else if self.install_done {
            column![
                row![
                    container(icons::ic_check(24.0, Color::WHITE))
                        .width(Length::Fixed(46.0))
                        .height(Length::Fixed(46.0))
                        .center_x(Length::Fixed(46.0))
                        .center_y(Length::Fixed(46.0))
                        .style(badge_style(p.ok, 23.0)),
                    column![
                        text("Готово").size(24).color(p.text_primary),
                        text("Извлеките установочную флешку и перезагрузите компьютер.")
                            .size(13)
                            .color(p.text_secondary),
                    ]
                    .spacing(3),
                ]
                .spacing(14)
                .align_y(Alignment::Center),
            ]
        } else {
            column![
                text("Устанавливаем WiLi OS").size(24).color(p.text_primary),
                text(&self.install_status).size(13).color(p.text_secondary),
            ]
            .spacing(4)
        };

        let bar_card = container(
            column![
                row![
                    text(if self.install_done {
                        "Завершено"
                    } else {
                        "Ход установки"
                    })
                    .size(12.5)
                    .color(p.text_secondary),
                    container(text("")).width(Length::Fill),
                    text(format!("{pct}%")).size(14).color(p.accent),
                ]
                .align_y(Alignment::Center),
                progress_bar(0.0..=1.0, self.install_progress)
                    .girth(10.0)
                    .style(install_progress_style(p)),
            ]
            .spacing(8)
            .padding(16),
        )
        .width(Length::Fill)
        .style(sub_card_style(p));

        let milestones = [
            (0.15, "Разметка дисков"),
            (0.45, "Подготовка разделов"),
            (0.60, "Создание диска C:"),
            (0.75, "Копирование файлов системы"),
            (0.88, "Создание пользователя"),
            (0.99, "Установка загрузчика"),
        ];

        let mut list = column![].spacing(7);
        for (threshold, label) in milestones {
            let done = self.install_progress >= threshold;
            list = list.push(
                row![
                    container(if done {
                        icons::ic_check(11.0, Color::WHITE)
                    } else {
                        container(text("")).into()
                    })
                    .width(Length::Fixed(18.0))
                    .height(Length::Fixed(18.0))
                    .center_x(Length::Fixed(18.0))
                    .center_y(Length::Fixed(18.0))
                    .style(badge_style(if done { p.ok } else { p.pill_bg }, 9.0)),
                    text(label)
                        .size(12.5)
                        .color(if done { p.text_primary } else { p.text_muted }),
                ]
                .spacing(10)
                .align_y(Alignment::Center),
            );
        }

        let stages_card = container(list.padding(16))
            .width(Length::Fill)
            .style(sub_card_style(p));

        let log_toggle = button(text(if self.show_logs {
            "Скрыть подробности"
        } else {
            "Подробности"
        }).size(12))
        .padding([6, 12])
        .style(ghost_button(p))
        .on_press(Message::ToggleShowLogs);

        let mut col = column![heading, bar_card, stages_card, log_toggle].spacing(12);

        if self.show_logs && !self.install_logs.is_empty() {
            let mut log_lines = column![].spacing(3);
            for line in &self.install_logs {
                log_lines = log_lines.push(text(line).size(11).color(p.text_secondary));
            }
            col = col.push(
                container(scrollable(log_lines).height(Length::Fixed(120.0)).width(Length::Fill))
                    .padding(12)
                    .width(Length::Fill)
                    .style(sub_card_style(p)),
            );
        }

        col.height(Length::Fill).into()
    }

    fn view_footer(&self, p: Palette) -> Element<'_, Message> {
        let plan = self.build_plan();

        let left_btn: Element<'_, Message> = match self.step {
            Step::Welcome => button(text("Выход").size(13))
                .padding([10, 18])
                .style(ghost_button(p))
                .on_press(Message::ExitInstaller)
                .into(),
            Step::Installing if self.install_error.is_none() => container(text("")).into(),
            _ => button(
                row![icons::ic_arrow_left(14.0, p.text_primary), text("Назад").size(13)]
                    .spacing(6)
                    .align_y(Alignment::Center),
            )
            .padding([10, 18])
            .style(ghost_button(p))
            .on_press(Message::PrevStep)
            .into(),
        };

        let right_btn: Element<'_, Message> = match self.step {
            Step::Welcome => button(
                row![text("Далее").size(13.5), icons::ic_arrow_right(14.0, Color::WHITE)]
                    .spacing(8)
                    .align_y(Alignment::Center),
            )
            .padding([10, 22])
            .style(primary_button(p, true))
            .on_press(Message::NextStep)
            .into(),
            Step::StorageRaid => {
                let ok = plan.assessment.valid;
                let mut b = button(
                    row![
                        text("Далее").size(13.5),
                        icons::ic_arrow_right(14.0, if ok { Color::WHITE } else { p.text_muted })
                    ]
                    .spacing(8)
                    .align_y(Alignment::Center),
                )
                .padding([10, 22])
                .style(primary_button(p, ok));
                if ok {
                    b = b.on_press(Message::NextStep);
                }
                b.into()
            }
            Step::Profile => {
                let ok = self.profile_can_continue();
                let mut b = button(
                    row![
                        text("Далее").size(13.5),
                        icons::ic_arrow_right(14.0, if ok { Color::WHITE } else { p.text_muted })
                    ]
                    .spacing(8)
                    .align_y(Alignment::Center),
                )
                .padding([10, 22])
                .style(primary_button(p, ok));
                if ok {
                    b = b.on_press(Message::NextStep);
                }
                b.into()
            }
            Step::Review => {
                let ok = plan.assessment.valid && self.confirm_erase;
                let mut b = button(
                    row![
                        text("Установить").size(13.5),
                    ]
                    .spacing(8)
                    .align_y(Alignment::Center),
                )
                .padding([11, 24])
                .style(primary_button(p, ok));
                if ok {
                    b = b.on_press(Message::StartInstall);
                }
                b.into()
            }
            Step::Installing => {
                if self.install_done {
                    button(
                        row![
                            icons::ic_reboot(15.0, Color::WHITE),
                            text(if self.live_winos {
                                "Перезагрузить"
                            } else {
                                "Закрыть"
                            })
                            .size(13.5),
                        ]
                        .spacing(8)
                        .align_y(Alignment::Center),
                    )
                    .padding([11, 24])
                    .style(primary_button(p, true))
                    .on_press(Message::RebootNow)
                    .into()
                } else {
                    container(text("Не выключайте компьютер").size(12).color(p.text_muted)).into()
                }
            }
        };

        let mut footer_row = row![left_btn].spacing(10).align_y(Alignment::Center);
        if self.step == Step::StorageRaid && self.live_winos {
            footer_row = footer_row.push(
                button(text("Обновить диски").size(12))
                    .padding([8, 14])
                    .style(ghost_button(p))
                    .on_press(Message::RefreshDisks),
            );
        }
        footer_row
            .push(container(text("")).width(Length::Fill))
            .push(right_btn)
            .into()
    }
}

fn metric_pill<'a>(
    p: Palette,
    label: &'a str,
    value: String,
    val_col: Color,
) -> Element<'a, Message> {
    container(
        column![
            text(label).size(10).color(p.text_muted),
            text(value).size(13).color(val_col),
        ]
        .spacing(3)
        .padding([8, 12]),
    )
    .width(Length::Fill)
    .style(badge_style(p.pill_bg, 10.0))
    .into()
}

fn review_row<'a>(p: Palette, key: &'a str, val: &str) -> Element<'a, Message> {
    row![
        text(key)
            .size(12.5)
            .color(p.text_muted)
            .width(Length::Fixed(190.0)),
        text(val.to_string())
            .size(12.5)
            .color(p.text_primary)
            .width(Length::Fill),
    ]
    .spacing(12)
    .into()
}

fn swatch(preset: Accent, active: Accent) -> Element<'static, Message> {
    button(text(""))
        .width(Length::Fixed(22.0))
        .height(Length::Fixed(22.0))
        .style(swatch_button(preset.color(), preset == active))
        .on_press(Message::SetAccent(preset))
        .into()
}

fn save_png(path: &PathBuf, width: u32, height: u32, rgba: &[u8]) -> Result<(), String> {
    if let Some(parent) = path.parent() {
        let _ = std::fs::create_dir_all(parent);
    }
    let file = File::create(path).map_err(|e| e.to_string())?;
    let w = BufWriter::new(file);
    let mut encoder = png::Encoder::new(w, width, height);
    encoder.set_color(png::ColorType::Rgba);
    encoder.set_depth(png::BitDepth::Eight);
    let mut writer = encoder.write_header().map_err(|e| e.to_string())?;
    writer.write_image_data(rgba).map_err(|e| e.to_string())?;
    Ok(())
}

fn truncate(s: &str, max: usize) -> String {
    if s.chars().count() <= max {
        s.to_string()
    } else {
        let t: String = s.chars().take(max.saturating_sub(1)).collect();
        format!("{t}…")
    }
}
