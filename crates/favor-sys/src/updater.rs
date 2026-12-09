//! GitHub Releases OTA System Updater for FavorOS (`vitalo233-eng/WiLi-OS`).
//!
//! Zero external HTTP/JSON crate dependencies:
//! - Queries `https://api.github.com/repos/vitalo233-eng/WiLi-OS/releases/latest` via `curl`
//!   (bundled in standalone FavorOS along with `/etc/ssl/certs/ca-certificates.crt`);
//! - Parses the GitHub Releases JSON payload with a self-contained RFC 8259 JSON parser;
//! - Compares semantic versions (`0.5.0` vs `v0.6.0`), downloads the new immutable SquashFS
//!   RootFS (`favoros-rootfs.sqsh` / `favor-rootfs.sqsh`), verifies its SquashFS header and
//!   SHA-256 digest against `SHA256SUMS.txt` using pure-Rust streaming SHA-256;
//! - Atomically stages `system/favor-rootfs.sqsh.pending` + `system/update-pending.toml`
//!   for Stage-1 (`favor-init`) to swap on the next reboot with automatic `.prev` rollback.

use favor_config::{i18n::pick, tr};
use std::fs::{self, File};
use std::io::Read;
use std::path::{Path, PathBuf};
use std::process::Command;

pub const GITHUB_REPO: &str = "vitalo233-eng/WiLi-OS";
pub const GITHUB_REPO_URL: &str = "https://github.com/vitalo233-eng/WiLi-OS";
pub const GITHUB_RELEASES_URL: &str = "https://github.com/vitalo233-eng/WiLi-OS/releases";
pub const CURRENT_VERSION: &str = "0.6.0";

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub struct SemVer {
    pub major: u64,
    pub minor: u64,
    pub patch: u64,
}

impl SemVer {
    pub fn parse(raw: &str) -> Option<Self> {
        let trimmed = raw.trim().trim_start_matches(['v', 'V']);
        let core = trimmed
            .split(['-', '+', ' '])
            .next()
            .unwrap_or("")
            .trim();
        if core.is_empty() {
            return None;
        }
        let mut parts = core.split('.');
        let major = parts.next()?.parse::<u64>().ok()?;
        let minor = parts
            .next()
            .map(|p| p.parse::<u64>().ok())
            .unwrap_or(Some(0))?;
        let patch = parts
            .next()
            .map(|p| p.parse::<u64>().ok())
            .unwrap_or(Some(0))?;
        Some(Self {
            major,
            minor,
            patch,
        })
    }
}

pub fn is_newer_version(current: &str, candidate: &str) -> bool {
    match (SemVer::parse(current), SemVer::parse(candidate)) {
        (Some(cur), Some(cand)) => cand > cur,
        _ => {
            let c = current.trim().trim_start_matches(['v', 'V']);
            let n = candidate.trim().trim_start_matches(['v', 'V']);
            !n.is_empty() && n != c
        }
    }
}

/// Reads the installed FavorOS version from `/etc/favor-release` (falling back to
/// `/etc/favor-release`, `/etc/os-release` when `ID=favoros`, and compiled-in `CURRENT_VERSION`).
pub fn read_installed_version() -> String {
    for path in ["/etc/favor-release", "/etc/os-release"] {
        if let Ok(content) = fs::read_to_string(path) {
            if path == "/etc/os-release" {
                let id = parse_release_key(&content, "ID").unwrap_or_default();
                if !["favoros", "wilios", "winos"].iter().any(|k| id.eq_ignore_ascii_case(k)) {
                    continue;
                }
            }
            if let Some(v) = parse_release_key(&content, "VERSION_ID")
                .or_else(|| parse_release_key(&content, "VERSION"))
            {
                if SemVer::parse(&v).is_some() {
                    return v;
                }
            }
        }
    }
    CURRENT_VERSION.to_string()
}

/// Name of the installed release (`FAVOR_RELEASE_NAME` in `/etc/favor-release`, e.g. "Uno").
/// `FAVOR_RELEASE_NAME` in the environment wins (screenshots, development builds).
pub fn read_release_name() -> Option<String> {
    if let Ok(n) = std::env::var("FAVOR_RELEASE_NAME") {
        if !n.trim().is_empty() {
            return Some(n.trim().to_string());
        }
    }
    let content = fs::read_to_string("/etc/favor-release").ok()?;
    parse_release_key(&content, "FAVOR_RELEASE_NAME").filter(|n| !n.trim().is_empty())
}

/// Reads `UPDATE_REPO` from `/etc/favor-release`, defaulting to `vitalo233-eng/WiLi-OS`.
pub fn read_update_repo() -> String {
    if let Ok(content) = fs::read_to_string("/etc/favor-release") {
        if let Some(repo) = parse_release_key(&content, "UPDATE_REPO") {
            if repo.contains('/') && !repo.contains(' ') {
                return repo;
            }
        }
    }
    GITHUB_REPO.to_string()
}

fn parse_release_key(content: &str, key: &str) -> Option<String> {
    let prefix = format!("{key}=");
    for line in content.lines() {
        let trimmed = line.trim();
        if let Some(rest) = trimmed.strip_prefix(&prefix) {
            let val = rest.trim().trim_matches('"').trim_matches('\'').trim();
            if !val.is_empty() {
                return Some(val.to_string());
            }
        }
    }
    None
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ReleaseAsset {
    pub name: String,
    pub download_url: String,
    pub size_bytes: u64,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct GithubRelease {
    pub tag_name: String,
    pub name: String,
    pub body: String,
    pub html_url: String,
    pub published_at: String,
    pub prerelease: bool,
    pub assets: Vec<ReleaseAsset>,
}

impl GithubRelease {
    pub fn clean_version(&self) -> &str {
        self.tag_name.trim().trim_start_matches(['v', 'V'])
    }

    pub fn display_title(&self) -> &str {
        if !self.name.trim().is_empty() {
            self.name.trim()
        } else {
            self.tag_name.trim()
        }
    }

    /// Selects the OTA RootFS SquashFS asset (`*rootfs*.sqsh`, or any `.sqsh`).
    pub fn rootfs_asset(&self) -> Option<&ReleaseAsset> {
        self.assets
            .iter()
            .find(|a| {
                let l = a.name.to_ascii_lowercase();
                l.ends_with(".sqsh") && l.contains("rootfs")
            })
            .or_else(|| {
                self.assets
                    .iter()
                    .find(|a| a.name.to_ascii_lowercase().ends_with(".sqsh"))
            })
    }

    /// Selects the SHA-256 manifest asset (`SHA256SUMS.txt`, `SHA256SUMS`, `*.sha256`).
    pub fn sha256sums_asset(&self) -> Option<&ReleaseAsset> {
        self.assets.iter().find(|a| {
            let l = a.name.to_ascii_lowercase();
            l == "sha256sums.txt"
                || l == "sha256sums"
                || l.ends_with(".sha256")
                || l.ends_with("sha256sums.txt")
        })
    }

    /// Selects the full bootable UEFI ISO asset (`*.iso`) if published alongside the OTA SquashFS.
    pub fn iso_asset(&self) -> Option<&ReleaseAsset> {
        self.assets
            .iter()
            .find(|a| a.name.to_ascii_lowercase().ends_with(".iso"))
    }
}

#[derive(Debug, Clone)]
pub enum UpdateCheckResult {
    UpdateAvailable {
        current: String,
        release: GithubRelease,
    },
    UpToDate {
        current: String,
        latest: GithubRelease,
    },
    NoReleasesYet {
        current: String,
    },
    Error(String),
}

#[derive(Debug, Clone, Default)]
pub struct UpdateDiskState {
    pub is_installed_os: bool,
    pub pending_version: Option<String>,
    pub pending_size_bytes: u64,
    pub has_previous_slot: bool,
    pub previous_size_bytes: u64,
    pub rollback_queued: bool,
    pub last_applied_version: Option<String>,
}

/// Inspects `<sysroot>/system/` to determine OTA staging, pending reboot, and rollback availability.
pub fn inspect_update_disk_state(sysroot_dir: &Path) -> UpdateDiskState {
    let sys_dir = sysroot_dir.join("system");
    let active_sqsh = sys_dir.join("favor-rootfs.sqsh");
    let pending_sqsh = sys_dir.join("favor-rootfs.sqsh.pending");
    let prev_sqsh = sys_dir.join("favor-rootfs.sqsh.prev");
    let pending_meta = sys_dir.join("update-pending.toml");
    let applied_meta = sys_dir.join("update-applied.toml");
    let rollback_flag = sys_dir.join("update-rollback.flag");

    let pending_size_bytes = fs::metadata(&pending_sqsh).map(|m| m.len()).unwrap_or(0);
    let pending_version = if pending_sqsh.is_file() {
        fs::read_to_string(&pending_meta)
            .ok()
            .and_then(|s| parse_toml_string(&s, "version"))
            .or_else(|| Some(pick("новая сборка", "new build", "нова збірка").to_string()))
    } else {
        None
    };

    let previous_size_bytes = fs::metadata(&prev_sqsh).map(|m| m.len()).unwrap_or(0);
    let last_applied_version = fs::read_to_string(&applied_meta)
        .ok()
        .and_then(|s| parse_toml_string(&s, "version"));

    UpdateDiskState {
        is_installed_os: active_sqsh.is_file(),
        pending_version,
        pending_size_bytes,
        has_previous_slot: prev_sqsh.is_file() && previous_size_bytes > 0,
        previous_size_bytes,
        rollback_queued: rollback_flag.is_file(),
        last_applied_version,
    }
}

fn parse_toml_string(content: &str, key: &str) -> Option<String> {
    let prefix = format!("{key} = ");
    for line in content.lines() {
        if let Some(rest) = line.trim().strip_prefix(&prefix) {
            let val = rest.trim().trim_matches('"').trim();
            if !val.is_empty() {
                return Some(val.to_string());
            }
        }
    }
    None
}

fn make_curl_command() -> Command {
    let bin = if Path::new("/usr/bin/curl").is_file() {
        "/usr/bin/curl"
    } else {
        "curl"
    };
    let mut cmd = Command::new(bin);
    if std::env::var_os("SSL_CERT_FILE").is_none()
        && Path::new("/etc/ssl/certs/ca-certificates.crt").is_file()
    {
        cmd.env("SSL_CERT_FILE", "/etc/ssl/certs/ca-certificates.crt");
    }
    cmd
}

/// Checks GitHub Releases API (`GET /repos/<repo>/releases/latest`) for a newer FavorOS release.
pub fn check_github_updates(repo: &str, current_version: &str) -> UpdateCheckResult {
    let api_url = format!("https://api.github.com/repos/{repo}/releases/latest");
    const MARKER: &str = "\n__FAVOR_HTTP_CODE__:";

    let output = make_curl_command()
        .args([
            "-sS",
            "-L",
            "--connect-timeout",
            "10",
            "--max-time",
            "20",
            "-H",
            "Accept: application/vnd.github+json",
            "-H",
            "X-GitHub-Api-Version: 2022-11-28",
            "-H",
            "User-Agent: FavorOS-Updater/0.5",
            "-w",
            &format!("{MARKER}%{{http_code}}"),
            &api_url,
        ])
        .output();

    let out = match output {
        Ok(o) => o,
        Err(e) => {
            return UpdateCheckResult::Error(tr!(
                "Не удалось запустить curl для проверки GitHub Releases: {0}",
                "Could not start curl to check GitHub Releases: {0}",
                "Не вдалося запустити curl для перевірки GitHub Releases: {0}"
            , e));
        }
    };

    let stdout = String::from_utf8_lossy(&out.stdout);
    let stderr = String::from_utf8_lossy(&out.stderr).trim().to_string();

    let (body, http_code) = match stdout.rsplit_once(MARKER) {
        Some((b, code)) => (b, code.trim().parse::<u16>().unwrap_or(0)),
        None => {
            return UpdateCheckResult::Error(if stderr.is_empty() {
                pick(
                    "Нет подключения к GitHub. Проверьте Wi-Fi или Ethernet.",
                    "No connection to GitHub. Check Wi-Fi or Ethernet.",
                    "Немає підключення до GitHub. Перевірте Wi-Fi або Ethernet.",
                ).to_string()
            } else {
                tr!(
                    "Ошибка сети при обращении к GitHub: {0}",
                    "Network error while contacting GitHub: {0}",
                    "Помилка мережі під час звернення до GitHub: {0}", stderr
                )
            });
        }
    };

    if !out.status.success() && http_code == 0 {
        return UpdateCheckResult::Error(if stderr.is_empty() {
            pick(
                "Не удалось подключиться к api.github.com. Проверьте доступ в интернет.",
                "Could not connect to api.github.com. Check your internet access.",
                "Не вдалося підключитися до api.github.com. Перевірте доступ до інтернету.",
            ).to_string()
        } else {
            tr!(
                "Ошибка соединения с GitHub: {0}",
                "GitHub connection error: {0}",
                "Помилка зʼєднання з GitHub: {0}", stderr
            )
        });
    }

    match http_code {
        200 => match parse_github_release_json(body) {
            Ok(release) => {
                if is_newer_version(current_version, &release.tag_name) {
                    UpdateCheckResult::UpdateAvailable {
                        current: current_version.to_string(),
                        release,
                    }
                } else {
                    UpdateCheckResult::UpToDate {
                        current: current_version.to_string(),
                        latest: release,
                    }
                }
            }
            Err(e) => UpdateCheckResult::Error(tr!(
                "Некорректный ответ GitHub API: {0}",
                "Invalid GitHub API response: {0}",
                "Некоректна відповідь GitHub API: {0}", e
            )),
        },
        404 => UpdateCheckResult::NoReleasesYet {
            current: current_version.to_string(),
        },
        403 | 429 => UpdateCheckResult::Error(
            pick(
                "Достигнут лимит запросов GitHub API. Повторите проверку через несколько минут.",
                "GitHub API rate limit reached. Try again in a few minutes.",
                "Досягнуто ліміту запитів GitHub API. Повторіть перевірку за кілька хвилин.",
            ).to_string(),
        ),
        code => UpdateCheckResult::Error(tr!(
            "GitHub API вернул HTTP {0}. Репозиторий: {1}",
            "GitHub API returned HTTP {0}. Repository: {1}",
            "GitHub API повернув HTTP {0}. Репозиторій: {1}"
        , code, repo)),
    }
}

/// Downloads the SquashFS RootFS asset from a GitHub Release, verifies its SquashFS magic and
/// SHA-256 checksum (if `SHA256SUMS.txt` is attached to the release), and stages it atomically
/// as `<sysroot>/system/favor-rootfs.sqsh.pending` for Stage-1 `favor-init` on next reboot.
pub fn download_and_stage_update(
    sysroot_dir: &Path,
    release: &GithubRelease,
) -> Result<String, String> {
    let Some(asset) = release.rootfs_asset() else {
        let hint = if release.iso_asset().is_some() {
            pick(
                "В этом релизе опубликован только ISO-образ. Для бесшовного OTA-обновления прикрепите файл favoros-rootfs.sqsh (скрипт os-builder/publish-release.sh).",
                "This release only has an ISO image. For a seamless OTA update, attach favoros-rootfs.sqsh (script os-builder/publish-release.sh).",
                "У цьому релізі опубліковано лише ISO-образ. Для безшовного OTA-оновлення додайте файл favoros-rootfs.sqsh (скрипт os-builder/publish-release.sh).",
            )
        } else {
            pick(
                "В релизе GitHub не найден образ RootFS (*.sqsh).",
                "No RootFS image (*.sqsh) found in the GitHub release.",
                "У релізі GitHub не знайдено образ RootFS (*.sqsh).",
            )
        };
        return Err(tr!(
            "{1} Страница релиза: {}",
            "{1} Release page: {}",
            "{1} Сторінка релізу: {}",
            release.html_url, hint
        ));
    };

    let sys_dir = sysroot_dir.join("system");
    fs::create_dir_all(&sys_dir)
        .map_err(|e| tr!(
            "Не удалось создать каталог {}: {1}",
            "Could not create folder {}: {1}",
            "Не вдалося створити каталог {}: {1}",
            sys_dir.display(), e
        ))?;

    let tmp_path = sys_dir.join("favor-rootfs.sqsh.downloading");
    let pending_path = sys_dir.join("favor-rootfs.sqsh.pending");
    let pending_meta = sys_dir.join("update-pending.toml");
    let rollback_flag = sys_dir.join("update-rollback.flag");
    let _ = fs::remove_file(&tmp_path);

    let dl = make_curl_command()
        .args([
            "-fL",
            "--retry",
            "2",
            "--connect-timeout",
            "15",
            "--max-time",
            "900",
            "-H",
            "User-Agent: FavorOS-Updater/0.5",
            "-o",
            tmp_path.to_str().unwrap_or("/tmp/favor-update.sqsh"),
            &asset.download_url,
        ])
        .output()
        .map_err(|e| tr!(
            "Не удалось запустить загрузку curl: {0}",
            "Could not start the curl download: {0}",
            "Не вдалося запустити завантаження curl: {0}", e
        ))?;

    if !dl.status.success() {
        let _ = fs::remove_file(&tmp_path);
        let err = String::from_utf8_lossy(&dl.stderr).trim().to_string();
        return Err(tr!(
            "Ошибка скачивания {}: {}", "Download error {}: {}", "Помилка завантаження {}: {}",
            asset.name,
            if err.is_empty() {
                tr!("код выхода {}", "exit code {}", "код виходу {}", format!("{:?}", dl.status.code()))
            } else {
                err
            }
        ));
    }

    // 1. Validate SquashFS magic header (`hsqs` / `sqsh`)
    if !is_squashfs_file(&tmp_path) {
        let _ = fs::remove_file(&tmp_path);
        return Err(tr!(
            "Скачанный файл {} не является корректным образом SquashFS (повреждён или HTML-ответ).",
            "Downloaded file {} is not a valid SquashFS image (corrupted or an HTML response).",
            "Завантажений файл {} не є коректним образом SquashFS (пошкоджений або HTML-відповідь).",
            asset.name
        ));
    }

    // 2. Compute streaming SHA-256 and verify against SHA256SUMS.txt if present in release
    let actual_sha = sha256_file(&tmp_path)?;
    let mut sha_verified = false;
    if let Some(sums_asset) = release.sha256sums_asset() {
        let sums_out = make_curl_command()
            .args([
                "-fsSL",
                "--connect-timeout",
                "10",
                "--max-time",
                "30",
                "-H",
                "User-Agent: FavorOS-Updater/0.5",
                &sums_asset.download_url,
            ])
            .output();
        if let Ok(o) = sums_out {
            if o.status.success() {
                let text = String::from_utf8_lossy(&o.stdout);
                let sums = parse_sha256sums(&text);
                if let Some((expected, _)) = sums.iter().find(|(_, fname)| {
                    fname.eq_ignore_ascii_case(&asset.name)
                        || fname.eq_ignore_ascii_case("favor-rootfs.sqsh")
                        || fname.eq_ignore_ascii_case("favoros-rootfs.sqsh")
                }) {
                    if !expected.eq_ignore_ascii_case(&actual_sha) {
                        let _ = fs::remove_file(&tmp_path);
                        return Err(tr!(
                            "Контрольная сумма SHA-256 не совпала! Ожидалось {}, получено {}. Загрузка отклонена.",
                            "SHA-256 checksum mismatch! Expected {}, got {}. Download rejected.",
                            "Контрольна сума SHA-256 не збіглася! Очікувалося {}, отримано {}. Завантаження відхилено.",
                            &expected[..expected.len().min(16)],
                            &actual_sha[..actual_sha.len().min(16)]
                        ));
                    }
                    sha_verified = true;
                }
            }
        }
    }

    // 3. Atomically stage the pending RootFS and metadata
    let _ = fs::remove_file(&pending_path);
    fs::rename(&tmp_path, &pending_path)
        .map_err(|e| tr!(
            "Не удалось подготовить файл обновления: {0}",
            "Could not prepare the update file: {0}",
            "Не вдалося підготувати файл оновлення: {0}", e
        ))?;
    let _ = fs::remove_file(&rollback_flag);

    let meta_body = format!(
        "version = \"{}\"\ntag = \"{}\"\nasset = \"{}\"\nsha256 = \"{}\"\nsha256_verified = {}\nurl = \"{}\"\n",
        release.clean_version().replace('"', ""),
        release.tag_name.replace('"', ""),
        asset.name.replace('"', ""),
        actual_sha,
        sha_verified,
        release.html_url.replace('"', ""),
    );
    let _ = fs::write(&pending_meta, meta_body);

    let size_mb = fs::metadata(&pending_path)
        .map(|m| m.len() as f64 / (1024.0 * 1024.0))
        .unwrap_or(0.0);
    let sha_note = if sha_verified {
        pick("SHA-256 проверен ✓", "SHA-256 verified ✓", "SHA-256 перевірено ✓")
    } else {
        pick("SquashFS проверен ✓", "SquashFS verified ✓", "SquashFS перевірено ✓")
    };

    Ok(tr!(
        "Обновление FavorOS {} ({:.1} МБ, {2}) готово к установке. Перезагрузите компьютер для применения.",
        "FavorOS update {} ({:.1} MB, {2}) is ready to install. Restart the computer to apply it.",
        "Оновлення FavorOS {} ({:.1} МБ, {2}) готове до встановлення. Перезавантажте компʼютер, щоб застосувати його.",
        release.clean_version(),
        size_mb, sha_note
    ))
}

/// Cancels a staged update before reboot.
pub fn cancel_pending_update(sysroot_dir: &Path) -> Result<String, String> {
    let sys_dir = sysroot_dir.join("system");
    let _ = fs::remove_file(sys_dir.join("favor-rootfs.sqsh.pending"));
    let _ = fs::remove_file(sys_dir.join("favor-rootfs.sqsh.downloading"));
    let _ = fs::remove_file(sys_dir.join("update-pending.toml"));
    Ok(pick(
        "Подготовленное обновление отменено и удалено с диска.",
        "The prepared update was cancelled and removed from disk.",
        "Підготовлене оновлення скасовано й видалено з диска.",
    ).to_string())
}

/// Schedules a safe rollback to `favor-rootfs.sqsh.prev` on the next boot.
pub fn stage_rollback_previous(sysroot_dir: &Path) -> Result<String, String> {
    let sys_dir = sysroot_dir.join("system");
    let prev = sys_dir.join("favor-rootfs.sqsh.prev");
    if !prev.is_file() {
        return Err(pick(
            "Резервная копия предыдущей версии (favor-rootfs.sqsh.prev) не найдена.",
            "Backup of the previous version (favor-rootfs.sqsh.prev) not found.",
            "Резервну копію попередньої версії (favor-rootfs.sqsh.prev) не знайдено.",
        ).to_string());
    }
    let _ = fs::remove_file(sys_dir.join("favor-rootfs.sqsh.pending"));
    let _ = fs::remove_file(sys_dir.join("update-pending.toml"));
    fs::write(sys_dir.join("update-rollback.flag"), "rollback=1\n")
        .map_err(|e| tr!(
            "Не удалось записать флаг отката: {0}",
            "Could not write the rollback flag: {0}",
            "Не вдалося записати прапорець відкату: {0}", e
        ))?;
    Ok(pick(
        "Запланирован откат на предыдущую версию FavorOS. Перезагрузите систему для выполнения.",
        "Rollback to the previous FavorOS version is scheduled. Restart the system to perform it.",
        "Заплановано відкат до попередньої версії FavorOS. Перезавантажте систему, щоб виконати його.",
    ).to_string())
}

pub fn cancel_rollback_previous(sysroot_dir: &Path) -> Result<String, String> {
    let _ = fs::remove_file(sysroot_dir.join("system/update-rollback.flag"));
    Ok(pick(
        "Запланированный откат отменён.",
        "Scheduled rollback cancelled.",
        "Запланований відкат скасовано.",
    ).to_string())
}

fn is_squashfs_file(path: &Path) -> bool {
    let Ok(mut f) = File::open(path) else {
        return false;
    };
    let mut magic = [0u8; 4];
    f.read_exact(&mut magic).is_ok() && (&magic == b"hsqs" || &magic == b"sqsh")
}

/// Parses standard `sha256sum` text (`<64-hex>  <filename>` or `<64-hex> *<filename>`).
pub fn parse_sha256sums(content: &str) -> Vec<(String, String)> {
    let mut out = Vec::new();
    for line in content.lines() {
        let trimmed = line.trim();
        if trimmed.is_empty() || trimmed.starts_with('#') {
            continue;
        }
        let mut split = trimmed.splitn(2, |c: char| c.is_ascii_whitespace());
        let Some(hash) = split.next() else {
            continue;
        };
        let Some(rest) = split.next() else {
            continue;
        };
        if hash.len() != 64 || !hash.bytes().all(|b| b.is_ascii_hexdigit()) {
            continue;
        }
        let raw_name = rest.trim().trim_start_matches('*');
        let fname = PathBuf::from(raw_name)
            .file_name()
            .map(|n| n.to_string_lossy().into_owned())
            .unwrap_or_else(|| raw_name.to_string());
        if !fname.is_empty() {
            out.push((hash.to_ascii_lowercase(), fname));
        }
    }
    out
}

// ============================================================================
// Pure-Rust Streaming SHA-256 (FIPS 180-4 / RFC 6234)
// ============================================================================

struct Sha256 {
    h: [u32; 8],
    buf: [u8; 64],
    buf_len: usize,
    total_len: u64,
}

impl Sha256 {
    const K: [u32; 64] = [
        0x428a2f98, 0x71374491, 0xb5c0fbcf, 0xe9b5dba5, 0x3956c25b, 0x59f111f1, 0x923f82a4,
        0xab1c5ed5, 0xd807aa98, 0x12835b01, 0x243185be, 0x550c7dc3, 0x72be5d74, 0x80deb1fe,
        0x9bdc06a7, 0xc19bf174, 0xe49b69c1, 0xefbe4786, 0x0fc19dc6, 0x240ca1cc, 0x2de92c6f,
        0x4a7484aa, 0x5cb0a9dc, 0x76f988da, 0x983e5152, 0xa831c66d, 0xb00327c8, 0xbf597fc7,
        0xc6e00bf3, 0xd5a79147, 0x06ca6351, 0x14292967, 0x27b70a85, 0x2e1b2138, 0x4d2c6dfc,
        0x53380d13, 0x650a7354, 0x766a0abb, 0x81c2c92e, 0x92722c85, 0xa2bfe8a1, 0xa81a664b,
        0xc24b8b70, 0xc76c51a3, 0xd192e819, 0xd6990624, 0xf40e3585, 0x106aa070, 0x19a4c116,
        0x1e376c08, 0x2748774c, 0x34b0bcb5, 0x391c0cb3, 0x4ed8aa4a, 0x5b9cca4f, 0x682e6ff3,
        0x748f82ee, 0x78a5636f, 0x84c87814, 0x8cc70208, 0x90befffa, 0xa4506ceb, 0xbef9a3f7,
        0xc67178f2,
    ];

    fn new() -> Self {
        Self {
            h: [
                0x6a09e667, 0xbb67ae85, 0x3c6ef372, 0xa54ff53a, 0x510e527f, 0x9b05688c,
                0x1f83d9ab, 0x5be0cd19,
            ],
            buf: [0u8; 64],
            buf_len: 0,
            total_len: 0,
        }
    }

    #[allow(clippy::needless_range_loop)] // SHA-256 rounds index several arrays by round number
    fn compress(h: &mut [u32; 8], block: &[u8; 64]) {
        let mut w = [0u32; 64];
        for i in 0..16 {
            w[i] = u32::from_be_bytes([
                block[i * 4],
                block[i * 4 + 1],
                block[i * 4 + 2],
                block[i * 4 + 3],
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

        let [mut a, mut b, mut c, mut d, mut e, mut f, mut g, mut hh] = *h;
        for i in 0..64 {
            let s1 = e.rotate_right(6) ^ e.rotate_right(11) ^ e.rotate_right(25);
            let ch = (e & f) ^ ((!e) & g);
            let t1 = hh
                .wrapping_add(s1)
                .wrapping_add(ch)
                .wrapping_add(Self::K[i])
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

    fn update(&mut self, mut data: &[u8]) {
        self.total_len = self.total_len.wrapping_add(data.len() as u64);
        if self.buf_len > 0 {
            let need = 64 - self.buf_len;
            if data.len() < need {
                self.buf[self.buf_len..self.buf_len + data.len()].copy_from_slice(data);
                self.buf_len += data.len();
                return;
            }
            self.buf[self.buf_len..64].copy_from_slice(&data[..need]);
            let block = self.buf;
            Self::compress(&mut self.h, &block);
            self.buf_len = 0;
            data = &data[need..];
        }
        while data.len() >= 64 {
            let mut block = [0u8; 64];
            block.copy_from_slice(&data[..64]);
            Self::compress(&mut self.h, &block);
            data = &data[64..];
        }
        if !data.is_empty() {
            self.buf[..data.len()].copy_from_slice(data);
            self.buf_len = data.len();
        }
    }

    fn finalize_hex(mut self) -> String {
        let bit_len = self.total_len.wrapping_mul(8);
        self.buf[self.buf_len] = 0x80;
        self.buf_len += 1;
        if self.buf_len > 56 {
            for b in &mut self.buf[self.buf_len..64] {
                *b = 0;
            }
            let block = self.buf;
            Self::compress(&mut self.h, &block);
            self.buf_len = 0;
        }
        for b in &mut self.buf[self.buf_len..56] {
            *b = 0;
        }
        self.buf[56..64].copy_from_slice(&bit_len.to_be_bytes());
        let block = self.buf;
        Self::compress(&mut self.h, &block);

        let mut hex = String::with_capacity(64);
        for word in self.h {
            use std::fmt::Write;
            let _ = write!(&mut hex, "{word:08x}");
        }
        hex
    }
}

#[cfg(test)]
pub fn sha256_bytes(data: &[u8]) -> String {
    let mut h = Sha256::new();
    h.update(data);
    h.finalize_hex()
}

pub fn sha256_file(path: &Path) -> Result<String, String> {
    let mut file =
        File::open(path).map_err(|e| tr!(
            "Не удалось открыть {} для SHA-256: {1}",
            "Could not open {} for SHA-256: {1}",
            "Не вдалося відкрити {} для SHA-256: {1}",
            path.display(), e
        ))?;
    let mut hasher = Sha256::new();
    let mut buf = [0u8; 65_536];
    loop {
        let n = file
            .read(&mut buf)
            .map_err(|e| tr!(
                "Ошибка чтения {} для SHA-256: {1}",
                "Error reading {} for SHA-256: {1}",
                "Помилка читання {} для SHA-256: {1}",
                path.display(), e
            ))?;
        if n == 0 {
            break;
        }
        hasher.update(&buf[..n]);
    }
    Ok(hasher.finalize_hex())
}

// ============================================================================
// Self-contained RFC 8259 JSON parser for GitHub Releases API responses
// ============================================================================

#[derive(Debug, Clone)]
enum JsonVal {
    Null,
    Bool(bool),
    Num(f64),
    Str(String),
    Arr(Vec<JsonVal>),
    Obj(Vec<(String, JsonVal)>),
}

impl JsonVal {
    fn get(&self, key: &str) -> Option<&JsonVal> {
        let JsonVal::Obj(entries) = self else {
            return None;
        };
        entries.iter().find(|(k, _)| k == key).map(|(_, v)| v)
    }

    fn as_str(&self) -> Option<&str> {
        match self {
            JsonVal::Str(s) => Some(s.as_str()),
            _ => None,
        }
    }

    fn as_bool(&self) -> Option<bool> {
        match self {
            JsonVal::Bool(b) => Some(*b),
            _ => None,
        }
    }

    fn as_u64(&self) -> Option<u64> {
        match self {
            JsonVal::Num(n) if *n >= 0.0 => Some(*n as u64),
            _ => None,
        }
    }

    fn as_arr(&self) -> Option<&[JsonVal]> {
        match self {
            JsonVal::Arr(v) => Some(v.as_slice()),
            _ => None,
        }
    }
}

struct JsonParser<'a> {
    bytes: &'a [u8],
    pos: usize,
}

impl<'a> JsonParser<'a> {
    fn new(input: &'a str) -> Self {
        Self {
            bytes: input.as_bytes(),
            pos: 0,
        }
    }

    fn skip_ws(&mut self) {
        while self.pos < self.bytes.len() && matches!(self.bytes[self.pos], b' ' | b'\n' | b'\r' | b'\t') {
            self.pos += 1;
        }
    }

    fn peek(&self) -> Option<u8> {
        self.bytes.get(self.pos).copied()
    }

    fn parse_value(&mut self) -> Result<JsonVal, String> {
        self.skip_ws();
        let b = self.peek().ok_or_else(|| pick(
            "Неожиданный конец JSON",
            "Unexpected end of JSON",
            "Неочікуваний кінець JSON",
        ).to_string())?;
        match b {
            b'{' => self.parse_object(),
            b'[' => self.parse_array(),
            b'"' => self.parse_string().map(JsonVal::Str),
            b't' => self.expect_lit(b"true", JsonVal::Bool(true)),
            b'f' => self.expect_lit(b"false", JsonVal::Bool(false)),
            b'n' => self.expect_lit(b"null", JsonVal::Null),
            b'-' | b'0'..=b'9' => self.parse_number(),
            other => Err(tr!(
                "Неожиданный символ '{}' на позиции {}",
                "Unexpected character '{}' at position {}",
                "Неочікуваний символ '{}' на позиції {}",
                other as char,
                self.pos,
            )),
        }
    }

    fn expect_lit(&mut self, lit: &[u8], val: JsonVal) -> Result<JsonVal, String> {
        if self.bytes.get(self.pos..self.pos + lit.len()) == Some(lit) {
            self.pos += lit.len();
            Ok(val)
        } else {
            Err(tr!(
                "Ожидался литерал JSON на позиции {}",
                "Expected a JSON literal at position {}",
                "Очікувався літерал JSON на позиції {}",
                self.pos,
            ))
        }
    }

    fn parse_object(&mut self) -> Result<JsonVal, String> {
        self.pos += 1; // '{'
        let mut entries = Vec::new();
        self.skip_ws();
        if self.peek() == Some(b'}') {
            self.pos += 1;
            return Ok(JsonVal::Obj(entries));
        }
        loop {
            self.skip_ws();
            let key = self.parse_string()?;
            self.skip_ws();
            if self.peek() != Some(b':') {
                return Err(tr!(
                    "Ожидалось ':' после ключа \"{0}\"",
                    "Expected ':' after key \"{0}\"",
                    "Очікувалося ':' після ключа \"{0}\"", key
                ));
            }
            self.pos += 1;
            let val = self.parse_value()?;
            entries.push((key, val));
            self.skip_ws();
            match self.peek() {
                Some(b',') => self.pos += 1,
                Some(b'}') => {
                    self.pos += 1;
                    break;
                }
                _ => return Err(tr!(
                    "Ожидалось ',' или '}}' на позиции {}",
                    "Expected ',' or '}}' at position {}",
                    "Очікувалося ',' або '}}' на позиції {}",
                    self.pos,
                )),
            }
        }
        Ok(JsonVal::Obj(entries))
    }

    fn parse_array(&mut self) -> Result<JsonVal, String> {
        self.pos += 1; // '['
        let mut items = Vec::new();
        self.skip_ws();
        if self.peek() == Some(b']') {
            self.pos += 1;
            return Ok(JsonVal::Arr(items));
        }
        loop {
            let val = self.parse_value()?;
            items.push(val);
            self.skip_ws();
            match self.peek() {
                Some(b',') => self.pos += 1,
                Some(b']') => {
                    self.pos += 1;
                    break;
                }
                _ => return Err(tr!(
                    "Ожидалось ',' или ']' на позиции {}",
                    "Expected ',' or ']' at position {}",
                    "Очікувалося ',' або ']' на позиції {}",
                    self.pos,
                )),
            }
        }
        Ok(JsonVal::Arr(items))
    }

    fn parse_string(&mut self) -> Result<String, String> {
        if self.peek() != Some(b'"') {
            return Err(tr!(
                "Ожидалась строка JSON на позиции {}",
                "Expected a JSON string at position {}",
                "Очікувався рядок JSON на позиції {}",
                self.pos,
            ));
        }
        self.pos += 1;
        let mut out = String::new();
        while self.pos < self.bytes.len() {
            let b = self.bytes[self.pos];
            if b == b'"' {
                self.pos += 1;
                return Ok(out);
            }
            if b == b'\\' {
                self.pos += 1;
                let esc = self.peek().ok_or_else(|| pick(
                    "Незавершённая escape-последовательность",
                    "Unterminated escape sequence",
                    "Незавершена escape-послідовність",
                ).to_string())?;
                self.pos += 1;
                match esc {
                    b'"' => out.push('"'),
                    b'\\' => out.push('\\'),
                    b'/' => out.push('/'),
                    b'b' => out.push('\u{0008}'),
                    b'f' => out.push('\u{000C}'),
                    b'n' => out.push('\n'),
                    b'r' => out.push('\r'),
                    b't' => out.push('\t'),
                    b'u' => {
                        let code = self.parse_hex4()?;
                        if (0xD800..=0xDBFF).contains(&code)
                            && self.bytes.get(self.pos..self.pos + 2) == Some(b"\\u")
                        {
                            self.pos += 2;
                            let low = self.parse_hex4()?;
                            if (0xDC00..=0xDFFF).contains(&low) {
                                let cp = 0x10000
                                    + (((code as u32 - 0xD800) << 10) | (low as u32 - 0xDC00));
                                if let Some(ch) = char::from_u32(cp) {
                                    out.push(ch);
                                }
                            }
                        } else if let Some(ch) = char::from_u32(code as u32) {
                            out.push(ch);
                        }
                    }
                    other => out.push(other as char),
                }
            } else {
                // Decode UTF-8 slice up to the next `"` or `\`
                let start = self.pos;
                while self.pos < self.bytes.len()
                    && self.bytes[self.pos] != b'"'
                    && self.bytes[self.pos] != b'\\'
                {
                    self.pos += 1;
                }
                let chunk = std::str::from_utf8(&self.bytes[start..self.pos])
                    .map_err(|_| pick(
                        "Некорректная UTF-8 строка в JSON",
                        "Invalid UTF-8 string in JSON",
                        "Некоректний рядок UTF-8 у JSON",
                    ).to_string())?;
                out.push_str(chunk);
            }
        }
        Err(pick(
            "Незакрытая строка JSON",
            "Unterminated JSON string",
            "Незакритий рядок JSON",
        ).to_string())
    }

    fn parse_hex4(&mut self) -> Result<u16, String> {
        let slice = self
            .bytes
            .get(self.pos..self.pos + 4)
            .ok_or_else(|| pick(
                "Незавершённый \\uXXXX escape",
                "Unterminated \\uXXXX escape",
                "Незавершений \\uXXXX escape",
            ).to_string())?;
        self.pos += 4;
        let s = std::str::from_utf8(slice).map_err(|_| pick(
            "Некорректный \\uXXXX",
            "Invalid \\uXXXX",
            "Некоректний \\uXXXX",
        ).to_string())?;
        u16::from_str_radix(s, 16).map_err(|_| tr!(
            "Некорректное hex-число \\u{0}",
            "Invalid hex number \\u{0}",
            "Некоректне hex-число \\u{0}", s
        ))
    }

    fn parse_number(&mut self) -> Result<JsonVal, String> {
        let start = self.pos;
        if self.peek() == Some(b'-') {
            self.pos += 1;
        }
        while self.pos < self.bytes.len()
            && matches!(
                self.bytes[self.pos],
                b'0'..=b'9' | b'.' | b'e' | b'E' | b'+' | b'-'
            )
        {
            self.pos += 1;
        }
        let s = std::str::from_utf8(&self.bytes[start..self.pos])
            .map_err(|_| pick(
                "Некорректное число JSON",
                "Invalid JSON number",
                "Некоректне число JSON",
            ).to_string())?;
        let n = s
            .parse::<f64>()
            .map_err(|_| tr!(
                "Не удалось разобрать число '{0}'",
                "Could not parse number '{0}'",
                "Не вдалося розібрати число '{0}'", s
            ))?;
        Ok(JsonVal::Num(n))
    }
}

/// Parses a GitHub Releases API JSON object (`GET /repos/<owner>/<repo>/releases/latest`).
pub fn parse_github_release_json(json: &str) -> Result<GithubRelease, String> {
    let mut parser = JsonParser::new(json);
    let root = parser.parse_value()?;
    let tag_name = root
        .get("tag_name")
        .and_then(|v| v.as_str())
        .ok_or_else(|| pick(
            "Отсутствует поле tag_name в ответе GitHub Releases",
            "Missing tag_name field in the GitHub Releases response",
            "Відсутнє поле tag_name у відповіді GitHub Releases",
        ).to_string())?
        .to_string();
    let name = root
        .get("name")
        .and_then(|v| v.as_str())
        .unwrap_or(&tag_name)
        .to_string();
    let body = root
        .get("body")
        .and_then(|v| v.as_str())
        .unwrap_or("")
        .to_string();
    let html_url = root
        .get("html_url")
        .and_then(|v| v.as_str())
        .unwrap_or(GITHUB_RELEASES_URL)
        .to_string();
    let published_at = root
        .get("published_at")
        .and_then(|v| v.as_str())
        .unwrap_or("")
        .to_string();
    let prerelease = root
        .get("prerelease")
        .and_then(|v| v.as_bool())
        .unwrap_or(false);

    let mut assets = Vec::new();
    if let Some(arr) = root.get("assets").and_then(|v| v.as_arr()) {
        for item in arr {
            let Some(aname) = item.get("name").and_then(|v| v.as_str()) else {
                continue;
            };
            let Some(url) = item.get("browser_download_url").and_then(|v| v.as_str()) else {
                continue;
            };
            let size_bytes = item.get("size").and_then(|v| v.as_u64()).unwrap_or(0);
            assets.push(ReleaseAsset {
                name: aname.to_string(),
                download_url: url.to_string(),
                size_bytes,
            });
        }
    }

    Ok(GithubRelease {
        tag_name,
        name,
        body,
        html_url,
        published_at,
        prerelease,
        assets,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn semver_parsing_and_comparison() {
        assert_eq!(
            SemVer::parse("v0.5.0"),
            Some(SemVer {
                major: 0,
                minor: 5,
                patch: 0
            })
        );
        assert_eq!(
            SemVer::parse("0.6"),
            Some(SemVer {
                major: 0,
                minor: 6,
                patch: 0
            })
        );
        assert!(is_newer_version("0.5.0", "v0.5.1"));
        assert!(is_newer_version("0.5", "v0.6.0-rc1"));
        assert!(is_newer_version("0.5.0", "1.0.0"));
        assert!(!is_newer_version("0.5.0", "v0.5.0"));
        assert!(!is_newer_version("0.6.0", "v0.5.9"));
    }

    #[test]
    fn parses_github_release_payload() {
        let sample = r#"{
            "tag_name": "v0.6.0",
            "name": "FavorOS 0.6.0 — Обновление",
            "body": "Новое в релизе:\r\n- Улучшен OTA-апдейтер\n- Обновлено ядро",
            "html_url": "https://github.com/vitalo233-eng/WiLi-OS/releases/tag/v0.6.0",
            "published_at": "2026-12-08T12:00:00Z",
            "prerelease": false,
            "assets": [
                {
                    "name": "favoros-rootfs.sqsh",
                    "size": 524288000,
                    "browser_download_url": "https://github.com/vitalo233-eng/WiLi-OS/releases/download/v0.6.0/favoros-rootfs.sqsh"
                },
                {
                    "name": "SHA256SUMS.txt",
                    "size": 192,
                    "browser_download_url": "https://github.com/vitalo233-eng/WiLi-OS/releases/download/v0.6.0/SHA256SUMS.txt"
                },
                {
                    "name": "favoros-0.6.0-x86_64.iso",
                    "size": 612000000,
                    "browser_download_url": "https://github.com/vitalo233-eng/WiLi-OS/releases/download/v0.6.0/favoros-0.6.0-x86_64.iso"
                }
            ]
        }"#;

        let rel = parse_github_release_json(sample).expect("parse release");
        assert_eq!(rel.tag_name, "v0.6.0");
        assert_eq!(rel.clean_version(), "0.6.0");
        assert!(rel.body.contains("Улучшен OTA-апдейтер"));
        assert_eq!(rel.assets.len(), 3);
        assert_eq!(rel.rootfs_asset().unwrap().name, "favoros-rootfs.sqsh");
        assert_eq!(rel.sha256sums_asset().unwrap().name, "SHA256SUMS.txt");
        assert_eq!(rel.iso_asset().unwrap().name, "favoros-0.6.0-x86_64.iso");
    }

    #[test]
    fn sha256_matches_rfc6234_vectors() {
        assert_eq!(
            sha256_bytes(b""),
            "e3b0c44298fc1c149afbf4c8996fb92427ae41e4649b934ca495991b7852b855"
        );
        assert_eq!(
            sha256_bytes(b"abc"),
            "ba7816bf8f01cfea414140de5dae2223b00361a396177a9cb410ff61f20015ad"
        );
        assert_eq!(
            sha256_bytes(b"abcdbcdecdefdefgefghfghighijhijkijkljklmklmnlmnomnopnopq"),
            "248d6a61d20638b8e5c026930c3e6039a33ce45964ff2167f6ecedd419db06c1"
        );
    }

    #[test]
    fn parses_sha256sums_formats() {
        let text = "\
# FavorOS 0.6.0 checksums
ba7816bf8f01cfea414140de5dae2223b00361a396177a9cb410ff61f20015ad  build/favoros-rootfs.sqsh
248d6a61d20638b8e5c026930c3e6039a33ce45964ff2167f6ecedd419db06c1 *favoros-0.6.0-x86_64.iso
";
        let list = parse_sha256sums(text);
        assert_eq!(list.len(), 2);
        assert_eq!(list[0].1, "favoros-rootfs.sqsh");
        assert_eq!(list[1].1, "favoros-0.6.0-x86_64.iso");
    }

    #[test]
    fn disk_state_and_rollback_lifecycle() {
        let dir = std::env::temp_dir().join(format!("favor-ota-test-{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        let sys = dir.join("system");
        fs::create_dir_all(&sys).unwrap();
        fs::write(sys.join("favor-rootfs.sqsh"), b"hsqs_active").unwrap();
        fs::write(sys.join("favor-rootfs.sqsh.prev"), b"hsqs_prev").unwrap();
        fs::write(sys.join("favor-rootfs.sqsh.pending"), b"hsqs_pending").unwrap();
        fs::write(sys.join("update-pending.toml"), "version = \"0.6.0\"\n").unwrap();

        let st = inspect_update_disk_state(&dir);
        assert!(st.is_installed_os);
        assert_eq!(st.pending_version.as_deref(), Some("0.6.0"));
        assert!(st.has_previous_slot);
        assert!(!st.rollback_queued);

        cancel_pending_update(&dir).unwrap();
        let st2 = inspect_update_disk_state(&dir);
        assert!(st2.pending_version.is_none());

        stage_rollback_previous(&dir).unwrap();
        let st3 = inspect_update_disk_state(&dir);
        assert!(st3.rollback_queued);

        cancel_rollback_previous(&dir).unwrap();
        let st4 = inspect_update_disk_state(&dir);
        assert!(!st4.rollback_queued);

        let _ = fs::remove_dir_all(&dir);
    }
}
