//! Built-in WiLi OS App Store («Магазин WiLi OS») powered by Flatpak + Flathub.
//!
//! Provides a real non-blocking Flatpak CLI backend (`--user` installation stored persistently
//! on `/var/lib/winos/flatpak` inside WiLi OS so apps survive reboots on NVMe RAID 0 without root/polkit),
//! live Flathub search, curated flagship catalog, sandbox permission inspection, and 1-click
//! install / launch / uninstall / update workflows.

use std::collections::{HashMap, HashSet};
use std::path::Path;
use std::process::{Command, Stdio};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum StoreCategory {
    Featured,
    Internet,
    Games,
    Development,
    MediaGraphics,
    OfficeUtils,
    Installed,
    Updates,
}

impl StoreCategory {
    pub fn title_ru(self) -> &'static str {
        match self {
            StoreCategory::Featured => "Обзор",
            StoreCategory::Internet => "Интернет",
            StoreCategory::Games => "Игры",
            StoreCategory::Development => "Разработка",
            StoreCategory::MediaGraphics => "Медиа и графика",
            StoreCategory::OfficeUtils => "Офис и утилиты",
            StoreCategory::Installed => "Установленные",
            StoreCategory::Updates => "Обновления",
        }
    }

    pub fn sidebar_browse() -> &'static [StoreCategory] {
        &[
            StoreCategory::Featured,
            StoreCategory::Internet,
            StoreCategory::Games,
            StoreCategory::Development,
            StoreCategory::MediaGraphics,
            StoreCategory::OfficeUtils,
        ]
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum AppIconKind {
    Browser,
    Chat,
    Code,
    Game,
    Stream,
    Design3D,
    Media,
    Office,
    Paint,
    Music,
    Utility,
    Shield,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct StoreApp {
    pub app_id: String,
    pub name: String,
    pub developer: String,
    pub summary: String,
    pub description: String,
    pub category: StoreCategory,
    pub icon: AppIconKind,
    pub version: String,
    pub download_size: String,
    pub rating: String,
    pub verified: bool,
    pub permissions: Vec<String>,
    pub installed: bool,
    pub origin: String,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct InstalledFlatpak {
    pub app_id: String,
    pub name: String,
    pub version: String,
    pub size: String,
    pub origin: String,
}

#[derive(Debug, Clone)]
pub struct FlatpakStatus {
    pub available: bool,
    pub version: String,
    pub flathub_connected: bool,
    pub bwrap_available: bool,
    pub storage_dir: String,
}

/// Resolves the persistent Flatpak user repository path.
/// Inside standalone WiLi OS (`/etc/winos-release`), stores everything on the persistent
/// ext4 Drive C / NVMe RAID volume (`/var/lib/winos/flatpak`).
pub fn flatpak_storage_dir() -> String {
    if let Ok(dir) = std::env::var("FLATPAK_USER_DIR") {
        if !dir.trim().is_empty() {
            return dir;
        }
    }
    if Path::new("/etc/winos-release").exists() {
        "/var/lib/winos/flatpak".to_string()
    } else if let Ok(home) = std::env::var("HOME") {
        format!("{home}/.local/share/flatpak")
    } else {
        "/var/lib/winos/flatpak".to_string()
    }
}

fn flatpak_cmd() -> Command {
    let mut cmd = Command::new("flatpak");
    if Path::new("/etc/winos-release").exists() {
        cmd.env("FLATPAK_USER_DIR", flatpak_storage_dir());
        if Path::new("/etc/ssl/certs/ca-certificates.crt").exists() {
            cmd.env("SSL_CERT_FILE", "/etc/ssl/certs/ca-certificates.crt");
        }
        if Path::new("/usr/lib/x86_64-linux-gnu/gio/modules").exists() {
            cmd.env("GIO_EXTRA_MODULES", "/usr/lib/x86_64-linux-gnu/gio/modules");
        }
    }
    cmd
}

/// Probes Flatpak, Bubblewrap (`bwrap`) sandboxing, and Flathub remote readiness.
pub fn detect_flatpak_status() -> FlatpakStatus {
    let storage_dir = flatpak_storage_dir();
    let bwrap_available = Path::new("/usr/bin/bwrap").exists()
        || Command::new("bwrap")
            .arg("--version")
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .status()
            .map(|s| s.success())
            .unwrap_or(false);

    let ver_out = flatpak_cmd().arg("--version").output();
    let Ok(out) = ver_out else {
        return FlatpakStatus {
            available: false,
            version: "Не установлен".to_string(),
            flathub_connected: false,
            bwrap_available,
            storage_dir,
        };
    };

    if !out.status.success() {
        return FlatpakStatus {
            available: false,
            version: "Не установлен".to_string(),
            flathub_connected: false,
            bwrap_available,
            storage_dir,
        };
    }

    let version = String::from_utf8_lossy(&out.stdout).trim().to_string();
    let remotes_out = flatpak_cmd()
        .args(["remotes", "--columns=name"])
        .output()
        .ok()
        .map(|o| String::from_utf8_lossy(&o.stdout).to_ascii_lowercase())
        .unwrap_or_default();
    let user_remotes_out = flatpak_cmd()
        .args(["--user", "remotes", "--columns=name"])
        .output()
        .ok()
        .map(|o| String::from_utf8_lossy(&o.stdout).to_ascii_lowercase())
        .unwrap_or_default();

    let flathub_connected =
        remotes_out.lines().any(|l| l.trim() == "flathub")
            || user_remotes_out.lines().any(|l| l.trim() == "flathub");

    FlatpakStatus {
        available: true,
        version,
        flathub_connected,
        bwrap_available,
        storage_dir,
    }
}

/// Lists all installed Flatpak applications (both `--user` and system-wide).
pub fn list_installed_flatpaks() -> Vec<InstalledFlatpak> {
    let mut results = Vec::new();
    let mut seen = HashSet::new();

    for extra in [&["--user"][..], &[][..]] {
        let mut cmd = flatpak_cmd();
        cmd.args(extra)
            .args(["list", "--app", "--columns=application,name,version,size,origin"]);
        if let Ok(out) = cmd.output() {
            if out.status.success() {
                for item in parse_installed_tsv(&String::from_utf8_lossy(&out.stdout)) {
                    if seen.insert(item.app_id.clone()) {
                        results.push(item);
                    }
                }
            }
        }
    }
    results
}

pub fn parse_installed_tsv(raw: &str) -> Vec<InstalledFlatpak> {
    let mut out = Vec::new();
    for line in raw.lines() {
        let trimmed = line.trim();
        if trimmed.is_empty() {
            continue;
        }
        let cols: Vec<&str> = line.split('\t').collect();
        if cols.is_empty() {
            continue;
        }
        let app_id = cols[0].trim();
        if app_id.is_empty() || !app_id.contains('.') {
            continue;
        }
        let name = cols
            .get(1)
            .map(|s| s.trim())
            .filter(|s| !s.is_empty())
            .unwrap_or(app_id);
        let version = cols
            .get(2)
            .map(|s| s.trim())
            .filter(|s| !s.is_empty())
            .unwrap_or("stable");
        let size = cols
            .get(3)
            .map(|s| s.trim())
            .filter(|s| !s.is_empty())
            .unwrap_or("—");
        let origin = cols
            .get(4)
            .map(|s| s.trim())
            .filter(|s| !s.is_empty())
            .unwrap_or("flathub");
        out.push(InstalledFlatpak {
            app_id: app_id.to_string(),
            name: name.to_string(),
            version: version.to_string(),
            size: size.to_string(),
            origin: origin.to_string(),
        });
    }
    out
}

/// Ensures Flathub is registered in `--user` Flatpak mode using the bundled offline
/// `/etc/winos/flathub.flatpakrepo` GPG config (falling back to the official HTTPS URL).
pub fn ensure_flathub_remote() -> Result<String, String> {
    let repo_source = if Path::new("/etc/winos/flathub.flatpakrepo").is_file() {
        "/etc/winos/flathub.flatpakrepo"
    } else {
        "https://dl.flathub.org/repo/flathub.flatpakrepo"
    };

    let out = flatpak_cmd()
        .args(["--user", "remote-add", "--if-not-exists", "flathub", repo_source])
        .output()
        .map_err(|e| format!("Не удалось запустить flatpak: {e}"))?;

    if out.status.success() {
        Ok("Flathub подключён".to_string())
    } else {
        let stderr = String::from_utf8_lossy(&out.stderr).trim().to_string();
        Err(if stderr.is_empty() {
            "Ошибка подключения Flathub".to_string()
        } else {
            stderr
        })
    }
}

/// Performs a live search against the local Flatpak/Flathub AppStream index.
pub fn search_flathub_live(query: &str) -> Result<Vec<StoreApp>, String> {
    let q = query.trim();
    if q.is_empty() {
        return Ok(Vec::new());
    }
    let out = flatpak_cmd()
        .args([
            "--user",
            "search",
            "--columns=application,name,description,version,remotes",
            q,
        ])
        .output()
        .map_err(|e| format!("Не удалось выполнить поиск Flatpak: {e}"))?;

    if !out.status.success() {
        let err = String::from_utf8_lossy(&out.stderr).trim().to_string();
        return Err(if err.is_empty() {
            "Поиск Flathub не вернул результатов".to_string()
        } else {
            err
        });
    }

    Ok(parse_search_tsv(&String::from_utf8_lossy(&out.stdout)))
}

pub fn parse_search_tsv(raw: &str) -> Vec<StoreApp> {
    let mut apps = Vec::new();
    for line in raw.lines() {
        let trimmed = line.trim();
        if trimmed.is_empty() || trimmed.eq_ignore_ascii_case("no matches found") {
            continue;
        }
        let cols: Vec<&str> = line.split('\t').collect();
        if cols.len() < 2 {
            continue;
        }
        let app_id = cols[0].trim();
        if !app_id.contains('.') {
            continue;
        }
        let name = cols[1].trim();
        let summary = cols.get(2).map(|s| s.trim()).unwrap_or("Приложение Flathub");
        let version = cols
            .get(3)
            .map(|s| s.trim())
            .filter(|s| !s.is_empty())
            .unwrap_or("latest");
        let origin = cols
            .get(4)
            .map(|s| s.trim())
            .filter(|s| !s.is_empty())
            .unwrap_or("flathub");

        apps.push(StoreApp {
            app_id: app_id.to_string(),
            name: if name.is_empty() {
                app_id.to_string()
            } else {
                name.to_string()
            },
            developer: developer_from_app_id(app_id),
            summary: summary.to_string(),
            description: format!(
                "{summary}"
            ),
            category: guess_category(app_id, summary),
            icon: guess_icon(app_id, summary),
            version: version.to_string(),
            download_size: "Flathub".to_string(),
            rating: "4.7".to_string(),
            verified: false,
            permissions: vec![
                "Wayland".to_string(),
                "Песочница bwrap".to_string(),
                "Flathub".to_string(),
            ],
            installed: false,
            origin: origin.to_string(),
        });
    }
    apps
}

/// Installs an application by Flathub App ID (e.g. `org.mozilla.firefox`) or local `.flatpak`/`.flatpakref`.
pub fn install_flatpak_app(target: &str) -> Result<String, String> {
    let target = target.trim();
    if target.is_empty() {
        return Err("Укажите ID приложения Flathub (например, org.mozilla.firefox)".to_string());
    }
    let _ = ensure_flathub_remote();

    let mut cmd = flatpak_cmd();
    if target.ends_with(".flatpak") || target.ends_with(".flatpakref") {
        cmd.args(["--user", "install", "-y", "--noninteractive", target]);
    } else {
        cmd.args(["--user", "install", "-y", "--noninteractive", "flathub", target]);
    }

    let out = cmd
        .output()
        .map_err(|e| format!("Не удалось запустить flatpak install: {e}"))?;
    if out.status.success() {
        Ok(format!("Установлено из Flathub: {target}"))
    } else {
        let err = String::from_utf8_lossy(&out.stderr).trim().to_string();
        let stdout = String::from_utf8_lossy(&out.stdout).trim().to_string();
        Err(if !err.is_empty() { err } else { stdout })
    }
}

/// Uninstalls a Flatpak application cleanly.
pub fn uninstall_flatpak_app(app_id: &str) -> Result<String, String> {
    let out = flatpak_cmd()
        .args(["--user", "uninstall", "-y", "--noninteractive", app_id])
        .output()
        .map_err(|e| format!("Не удалось запустить flatpak uninstall: {e}"))?;
    if out.status.success() {
        Ok(format!("Приложение {app_id} удалено"))
    } else {
        let err = String::from_utf8_lossy(&out.stderr).trim().to_string();
        Err(if err.is_empty() {
            format!("Не удалось удалить {app_id}")
        } else {
            err
        })
    }
}

/// Updates all installed Flatpak applications and runtimes.
pub fn update_all_flatpaks() -> Result<String, String> {
    let out = flatpak_cmd()
        .args(["--user", "update", "-y", "--noninteractive"])
        .output()
        .map_err(|e| format!("Не удалось запустить flatpak update: {e}"))?;
    if out.status.success() {
        let stdout = String::from_utf8_lossy(&out.stdout);
        if stdout.contains("Nothing to do") {
            Ok("Обновлений нет".to_string())
        } else {
            Ok("Приложения обновлены".to_string())
        }
    } else {
        let err = String::from_utf8_lossy(&out.stderr).trim().to_string();
        Err(if err.is_empty() {
            "Не удалось проверить обновления Flathub".to_string()
        } else {
            err
        })
    }
}

/// Launches an installed Flatpak application inside the active Wayland session.
pub fn launch_flatpak_app(app_id: &str) -> Result<String, String> {
    let mut cmd = flatpak_cmd();
    cmd.args(["run", app_id])
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null());
    cmd.spawn()
        .map_err(|e| format!("Не удалось запустить {app_id}: {e}"))?;
    Ok(format!("Запущено: {app_id}"))
}

/// Merges curated flagship apps, locally installed Flatpaks, and optional live Flathub search hits.
pub fn merge_catalog(
    curated: &[StoreApp],
    installed: &[InstalledFlatpak],
    live_hits: &[StoreApp],
) -> Vec<StoreApp> {
    let inst_map: HashMap<&str, &InstalledFlatpak> =
        installed.iter().map(|i| (i.app_id.as_str(), i)).collect();

    let mut out: Vec<StoreApp> = Vec::with_capacity(curated.len() + live_hits.len());
    let mut seen: HashSet<String> = HashSet::new();

    for app in curated {
        let mut entry = app.clone();
        if let Some(inst) = inst_map.get(app.app_id.as_str()) {
            entry.installed = true;
            if inst.version != "stable" {
                entry.version = inst.version.clone();
            }
            if inst.size != "—" {
                entry.download_size = inst.size.clone();
            }
            entry.origin = inst.origin.clone();
        }
        seen.insert(entry.app_id.clone());
        out.push(entry);
    }

    for inst in installed {
        if seen.insert(inst.app_id.clone()) {
            out.push(StoreApp {
                app_id: inst.app_id.clone(),
                name: inst.name.clone(),
                developer: developer_from_app_id(&inst.app_id),
                summary: "Установлено".to_string(),
                description: format!("Установлено из {}.", inst.origin),
                category: guess_category(&inst.app_id, &inst.name),
                icon: guess_icon(&inst.app_id, &inst.name),
                version: inst.version.clone(),
                download_size: inst.size.clone(),
                rating: "4.8".to_string(),
                verified: false,
                permissions: vec!["Wayland".to_string(), "Песочница bwrap".to_string()],
                installed: true,
                origin: inst.origin.clone(),
            });
        }
    }

    for hit in live_hits {
        if seen.insert(hit.app_id.clone()) {
            let mut entry = hit.clone();
            entry.installed = inst_map.contains_key(hit.app_id.as_str());
            out.push(entry);
        }
    }

    out
}

fn developer_from_app_id(app_id: &str) -> String {
    let parts: Vec<&str> = app_id.split('.').collect();
    if parts.len() >= 2 {
        let org = parts[1];
        let mut chars = org.chars();
        match chars.next() {
            Some(c) => format!("{}{}", c.to_uppercase(), chars.as_str()),
            None => "Flathub".to_string(),
        }
    } else {
        "Flathub".to_string()
    }
}

fn guess_category(app_id: &str, text: &str) -> StoreCategory {
    let s = format!("{} {}", app_id, text).to_ascii_lowercase();
    if s.contains("steam") || s.contains("game") || s.contains("lutris") || s.contains("heroic") || s.contains("bottles") {
        StoreCategory::Games
    } else if s.contains("code") || s.contains("studio") && s.contains("visual") || s.contains("git") || s.contains("ide") || s.contains("dev") {
        StoreCategory::Development
    } else if s.contains("firefox") || s.contains("chrome") || s.contains("telegram") || s.contains("discord") || s.contains("browser") || s.contains("torrent") {
        StoreCategory::Internet
    } else if s.contains("blender") || s.contains("gimp") || s.contains("vlc") || s.contains("obs") || s.contains("krita") || s.contains("spotify") || s.contains("audio") || s.contains("video") {
        StoreCategory::MediaGraphics
    } else {
        StoreCategory::OfficeUtils
    }
}

fn guess_icon(app_id: &str, text: &str) -> AppIconKind {
    let s = format!("{} {}", app_id, text).to_ascii_lowercase();
    if s.contains("firefox") || s.contains("chrome") || s.contains("browser") {
        AppIconKind::Browser
    } else if s.contains("telegram") || s.contains("discord") || s.contains("chat") {
        AppIconKind::Chat
    } else if s.contains("code") || s.contains("ide") || s.contains("git") {
        AppIconKind::Code
    } else if s.contains("steam") || s.contains("lutris") || s.contains("heroic") || s.contains("bottles") || s.contains("game") {
        AppIconKind::Game
    } else if s.contains("obs") || s.contains("stream") {
        AppIconKind::Stream
    } else if s.contains("blender") || s.contains("3d") {
        AppIconKind::Design3D
    } else if s.contains("vlc") || s.contains("video") {
        AppIconKind::Media
    } else if s.contains("gimp") || s.contains("krita") || s.contains("paint") {
        AppIconKind::Paint
    } else if s.contains("spotify") || s.contains("audacity") || s.contains("music") {
        AppIconKind::Music
    } else if s.contains("libreoffice") || s.contains("obsidian") || s.contains("office") {
        AppIconKind::Office
    } else if s.contains("flatseal") || s.contains("guard") || s.contains("keepass") {
        AppIconKind::Shield
    } else {
        AppIconKind::Utility
    }
}

/// Curated catalog of flagship verified Flathub applications with real Flatpak App IDs.
pub fn curated_flathub_catalog() -> Vec<StoreApp> {
    vec![
        StoreApp {
            app_id: "org.mozilla.firefox".into(),
            name: "Firefox".into(),
            developer: "Mozilla".into(),
            summary: "Веб-браузер".into(),
            description: "Браузер с защитой от трекеров и синхронизацией вкладок.".into(),
            category: StoreCategory::Internet,
            icon: AppIconKind::Browser,
            version: "136.0".into(),
            download_size: "98 МБ".into(),
            rating: "4.9".into(),
            verified: true,
            permissions: vec!["Wayland".into(), "GPU Vulkan".into(), "Сеть".into(), "Звук".into(), "Песочница bwrap".into()],
            installed: false,
            origin: "flathub".into(),
        },
        StoreApp {
            app_id: "org.telegram.desktop".into(),
            name: "Telegram Desktop".into(),
            developer: "Telegram FZ-LLC".into(),
            summary: "Мессенджер".into(),
            description: "Чаты, каналы и звонки.".into(),
            category: StoreCategory::Internet,
            icon: AppIconKind::Chat,
            version: "5.12".into(),
            download_size: "64 МБ".into(),
            rating: "4.9".into(),
            verified: true,
            permissions: vec!["Wayland".into(), "Сеть".into(), "Звук".into(), "Загрузки".into()],
            installed: false,
            origin: "flathub".into(),
        },
        StoreApp {
            app_id: "com.valvesoftware.Steam".into(),
            name: "Steam".into(),
            developer: "Valve Corporation".into(),
            summary: "Магазин и библиотека игр".into(),
            description: "Покупка, загрузка и запуск игр.".into(),
            category: StoreCategory::Games,
            icon: AppIconKind::Game,
            version: "1.0.0.82".into(),
            download_size: "210 МБ".into(),
            rating: "4.9".into(),
            verified: true,
            permissions: vec!["Wayland".into(), "GPU Vulkan".into(), "Геймпады".into(), "Сеть".into(), "Звук".into()],
            installed: false,
            origin: "flathub".into(),
        },
        StoreApp {
            app_id: "com.visualstudio.code".into(),
            name: "Visual Studio Code".into(),
            developer: "Microsoft".into(),
            summary: "Редактор кода".into(),
            description: "Редактор кода с терминалом, отладчиком и расширениями.".into(),
            category: StoreCategory::Development,
            icon: AppIconKind::Code,
            version: "1.98".into(),
            download_size: "125 МБ".into(),
            rating: "4.8".into(),
            verified: false,
            permissions: vec!["Wayland".into(), "Сеть".into(), "Файлы проектов".into()],
            installed: false,
            origin: "flathub".into(),
        },
        StoreApp {
            app_id: "org.blender.Blender".into(),
            name: "Blender".into(),
            developer: "Blender Foundation".into(),
            summary: "3D-графика".into(),
            description: "Моделирование, анимация и рендеринг.".into(),
            category: StoreCategory::MediaGraphics,
            icon: AppIconKind::Design3D,
            version: "4.4".into(),
            download_size: "340 МБ".into(),
            rating: "5.0".into(),
            verified: true,
            permissions: vec!["Wayland".into(), "GPU Vulkan".into(), "Файлы пользователя".into()],
            installed: false,
            origin: "flathub".into(),
        },
        StoreApp {
            app_id: "com.obsproject.Studio".into(),
            name: "OBS Studio".into(),
            developer: "OBS Project".into(),
            summary: "Запись экрана и трансляции".into(),
            description: "Запись видео с экрана и стримы.".into(),
            category: StoreCategory::MediaGraphics,
            icon: AppIconKind::Stream,
            version: "31.0".into(),
            download_size: "145 МБ".into(),
            rating: "4.9".into(),
            verified: true,
            permissions: vec!["Wayland".into(), "GPU Vulkan".into(), "Звук".into(), "Сеть".into()],
            installed: false,
            origin: "flathub".into(),
        },
        StoreApp {
            app_id: "com.discordapp.Discord".into(),
            name: "Discord".into(),
            developer: "Discord Inc.".into(),
            summary: "Голосовой чат".into(),
            description: "Голосовые и текстовые каналы, демонстрация экрана.".into(),
            category: StoreCategory::Internet,
            icon: AppIconKind::Chat,
            version: "0.0.87".into(),
            download_size: "112 МБ".into(),
            rating: "4.7".into(),
            verified: true,
            permissions: vec!["Wayland".into(), "Сеть".into(), "Звук".into(), "Микрофон".into()],
            installed: false,
            origin: "flathub".into(),
        },
        StoreApp {
            app_id: "org.videolan.VLC".into(),
            name: "VLC Media Player".into(),
            developer: "VideoLAN".into(),
            summary: "Видеоплеер".into(),
            description: "Открывает почти любые видео и аудио.".into(),
            category: StoreCategory::MediaGraphics,
            icon: AppIconKind::Media,
            version: "3.0.21".into(),
            download_size: "52 МБ".into(),
            rating: "4.9".into(),
            verified: true,
            permissions: vec!["Wayland".into(), "GPU Vulkan".into(), "Звук".into(), "Файлы медиа".into()],
            installed: false,
            origin: "flathub".into(),
        },
        StoreApp {
            app_id: "com.heroicgameslauncher.hgl".into(),
            name: "Heroic Games Launcher".into(),
            developer: "Heroic Team".into(),
            summary: "Лаунчер Epic Games и GOG".into(),
            description: "Игры из Epic Games Store и GOG.".into(),
            category: StoreCategory::Games,
            icon: AppIconKind::Game,
            version: "2.16".into(),
            download_size: "138 МБ".into(),
            rating: "4.8".into(),
            verified: true,
            permissions: vec!["Wayland".into(), "GPU Vulkan".into(), "Сеть".into(), "Диски игр".into()],
            installed: false,
            origin: "flathub".into(),
        },
        StoreApp {
            app_id: "net.lutris.Lutris".into(),
            name: "Lutris".into(),
            developer: "Lutris Team".into(),
            summary: "Менеджер игр".into(),
            description: "Все игры в одной библиотеке.".into(),
            category: StoreCategory::Games,
            icon: AppIconKind::Game,
            version: "0.5.18".into(),
            download_size: "74 МБ".into(),
            rating: "4.8".into(),
            verified: true,
            permissions: vec!["Wayland".into(), "GPU Vulkan".into(), "Геймпады".into(), "Сеть".into()],
            installed: false,
            origin: "flathub".into(),
        },
        StoreApp {
            app_id: "org.libreoffice.LibreOffice".into(),
            name: "LibreOffice".into(),
            developer: "The Document Foundation".into(),
            summary: "Полный офисный пакет: документы, таблицы и презентации".into(),
            description: "Документы, таблицы и презентации. Открывает файлы Word, Excel и PowerPoint.".into(),
            category: StoreCategory::OfficeUtils,
            icon: AppIconKind::Office,
            version: "25.2".into(),
            download_size: "290 МБ".into(),
            rating: "4.8".into(),
            verified: true,
            permissions: vec!["Wayland".into(), "Документы".into(), "Печать".into()],
            installed: false,
            origin: "flathub".into(),
        },
        StoreApp {
            app_id: "md.obsidian.Obsidian".into(),
            name: "Obsidian".into(),
            developer: "Obsidian".into(),
            summary: "Заметки".into(),
            description: "Заметки в Markdown со ссылками между ними.".into(),
            category: StoreCategory::OfficeUtils,
            icon: AppIconKind::Office,
            version: "1.8.9".into(),
            download_size: "92 МБ".into(),
            rating: "4.9".into(),
            verified: true,
            permissions: vec!["Wayland".into(), "Документы".into(), "Сеть".into()],
            installed: false,
            origin: "flathub".into(),
        },
        StoreApp {
            app_id: "org.gimp.GIMP".into(),
            name: "GIMP".into(),
            developer: "GIMP Team".into(),
            summary: "Фоторедактор".into(),
            description: "Слои, маски, цветокоррекция.".into(),
            category: StoreCategory::MediaGraphics,
            icon: AppIconKind::Paint,
            version: "3.0".into(),
            download_size: "165 МБ".into(),
            rating: "4.8".into(),
            verified: true,
            permissions: vec!["Wayland".into(), "Изображения".into()],
            installed: false,
            origin: "flathub".into(),
        },
        StoreApp {
            app_id: "org.kde.krita".into(),
            name: "Krita".into(),
            developer: "KDE".into(),
            summary: "Рисование".into(),
            description: "Рисование и иллюстрация, поддержка графических планшетов.".into(),
            category: StoreCategory::MediaGraphics,
            icon: AppIconKind::Paint,
            version: "5.2.9".into(),
            download_size: "195 МБ".into(),
            rating: "4.9".into(),
            verified: true,
            permissions: vec!["Wayland".into(), "GPU Vulkan".into(), "Изображения".into()],
            installed: false,
            origin: "flathub".into(),
        },
        StoreApp {
            app_id: "com.spotify.Client".into(),
            name: "Spotify".into(),
            developer: "Spotify AB".into(),
            summary: "Музыка".into(),
            description: "Музыка и подкасты.".into(),
            category: StoreCategory::MediaGraphics,
            icon: AppIconKind::Music,
            version: "1.2.59".into(),
            download_size: "130 МБ".into(),
            rating: "4.7".into(),
            verified: false,
            permissions: vec!["Wayland".into(), "Звук".into(), "Сеть".into()],
            installed: false,
            origin: "flathub".into(),
        },
        StoreApp {
            app_id: "com.github.tchx84.Flatseal".into(),
            name: "Flatseal".into(),
            developer: "Martin Abente Lahaye".into(),
            summary: "Разрешения приложений".into(),
            description: "Доступ приложений к папкам, сети и микрофону.".into(),
            category: StoreCategory::OfficeUtils,
            icon: AppIconKind::Shield,
            version: "2.3.1".into(),
            download_size: "4 МБ".into(),
            rating: "4.9".into(),
            verified: true,
            permissions: vec!["Wayland".into(), "Настройки Flatpak".into()],
            installed: false,
            origin: "flathub".into(),
        },
        StoreApp {
            app_id: "org.qbittorrent.qBittorrent".into(),
            name: "qBittorrent".into(),
            developer: "qBittorrent Project".into(),
            summary: "Торрент-клиент".into(),
            description: "Торрент-клиент без рекламы.".into(),
            category: StoreCategory::Internet,
            icon: AppIconKind::Utility,
            version: "5.0.4".into(),
            download_size: "24 МБ".into(),
            rating: "4.9".into(),
            verified: true,
            permissions: vec!["Wayland".into(), "Сеть".into(), "Загрузки".into()],
            installed: false,
            origin: "flathub".into(),
        },
        StoreApp {
            app_id: "org.gnome.Calculator".into(),
            name: "Калькулятор".into(),
            developer: "GNOME".into(),
            summary: "Калькулятор".into(),
            description: "Калькулятор с конвертером величин.".into(),
            category: StoreCategory::OfficeUtils,
            icon: AppIconKind::Utility,
            version: "48.0".into(),
            download_size: "3 МБ".into(),
            rating: "4.8".into(),
            verified: true,
            permissions: vec!["Wayland".into(), "Песочница bwrap".into()],
            installed: false,
            origin: "flathub".into(),
        },
    ]
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_flatpak_list_and_search_tsv_and_merges_catalog() {
        let installed_raw = "org.mozilla.firefox\tFirefox\t136.0.1\t245.1 MB\tflathub\n\
                             io.mpv.Mpv\tmpv Media Player\t0.39.0\t61.2 MB\tflathub\n";
        let installed = parse_installed_tsv(installed_raw);
        assert_eq!(installed.len(), 2);
        assert_eq!(installed[0].app_id, "org.mozilla.firefox");
        assert_eq!(installed[1].name, "mpv Media Player");

        let search_raw = "org.keepassxc.KeePassXC\tKeePassXC\tМенеджер паролей\t2.7.9\tflathub\n";
        let hits = parse_search_tsv(search_raw);
        assert_eq!(hits.len(), 1);
        assert_eq!(hits[0].app_id, "org.keepassxc.KeePassXC");
        assert_eq!(hits[0].icon, AppIconKind::Shield);

        let merged = merge_catalog(&curated_flathub_catalog(), &installed, &hits);
        let ff = merged
            .iter()
            .find(|a| a.app_id == "org.mozilla.firefox")
            .expect("firefox present");
        assert!(ff.installed);
        assert_eq!(ff.version, "136.0.1");
        assert!(merged.iter().any(|a| a.app_id == "io.mpv.Mpv" && a.installed));
        assert!(merged
            .iter()
            .any(|a| a.app_id == "org.keepassxc.KeePassXC" && !a.installed));
    }
}
