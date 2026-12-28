//! GitHub Releases OTA System Updater for FavorOS (`vitalo233-eng/FavorOS`).
//!
//! Zero external HTTP/JSON crate dependencies:
//! - Queries `https://api.github.com/repos/vitalo233-eng/FavorOS/releases/latest` via `curl`
//!   (bundled in standalone FavorOS along with `/etc/ssl/certs/ca-certificates.crt`);
//! - Parses the GitHub Releases JSON payload with a self-contained RFC 8259 JSON parser;
//! - Compares semantic versions (`0.5.0` vs `v0.6.0`), downloads the new immutable SquashFS
//!   RootFS (`favoros-rootfs.sqsh` / `favor-rootfs.sqsh`), verifies its SquashFS header and
//!   SHA-256 digest against `SHA256SUMS.txt` using pure-Rust streaming SHA-256;
//! - Atomically stages `system/favor-rootfs.sqsh.pending` + `system/update-pending.toml`
//!   for Stage-1 (`favor-init`) to swap on the next reboot with automatic `.prev` rollback.

use favor_config::{i18n::pick, tr};
use std::collections::VecDeque;
use std::ffi::CString;
use std::fs::{self, File, OpenOptions};
use std::io::Read;
use std::os::unix::ffi::OsStrExt;
use std::os::unix::fs::PermissionsExt;
use std::os::unix::io::AsRawFd;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

pub const GITHUB_REPO: &str = "vitalo233-eng/FavorOS";
pub const GITHUB_REPO_URL: &str = "https://github.com/vitalo233-eng/FavorOS";
pub const GITHUB_RELEASES_URL: &str = "https://github.com/vitalo233-eng/FavorOS/releases";
pub const CURRENT_VERSION: &str = "0.6.0";

/// Runtime directory shared across processes for update status and lock files.
pub const UPDATE_RUNTIME_DIR: &str = "/run/favor-update";
/// Shared JSON file describing current update progress across all processes.
pub const UPDATE_STATUS_FILE: &str = "/run/favor-update/status.json";
/// Cross-process advisory lock preventing concurrent update downloads.
pub const UPDATE_LOCK_FILE: &str = "/run/favor-update/lock";

const PROGRESS_POLL_INTERVAL: Duration = Duration::from_millis(250);
const STATUS_WRITE_MIN_INTERVAL: Duration = Duration::from_millis(250);
const SPEED_WINDOW_MS: u64 = 4_000;
const MAX_DOWNLOAD_ATTEMPTS: u32 = 4;

/// Phase of an OTA system update.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum UpdatePhase {
    Checking,
    Analyzing,
    Downloading,
    Assembling,
    Verifying,
    Preparing,
    Ready,
    Failed(String),
}

impl UpdatePhase {
    pub fn as_str(&self) -> &'static str {
        match self {
            UpdatePhase::Checking => "checking",
            UpdatePhase::Analyzing => "analyzing",
            UpdatePhase::Downloading => "downloading",
            UpdatePhase::Assembling => "assembling",
            UpdatePhase::Verifying => "verifying",
            UpdatePhase::Preparing => "preparing",
            UpdatePhase::Ready => "ready",
            UpdatePhase::Failed(_) => "failed",
        }
    }

    pub fn error_message(&self) -> Option<&str> {
        match self {
            UpdatePhase::Failed(msg) => Some(msg.as_str()),
            _ => None,
        }
    }

    pub fn is_active(&self) -> bool {
        matches!(
            self,
            UpdatePhase::Checking
                | UpdatePhase::Analyzing
                | UpdatePhase::Downloading
                | UpdatePhase::Assembling
                | UpdatePhase::Verifying
                | UpdatePhase::Preparing
        )
    }
}

/// Real-time progress snapshot for an OTA update operation.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct UpdateProgress {
    pub phase: UpdatePhase,
    pub done_bytes: u64,
    pub total_bytes: u64,
    pub bytes_per_sec: u64,
    pub eta_secs: Option<u64>,
    pub version: String,
}

impl UpdateProgress {
    pub fn checking(version: impl Into<String>) -> Self {
        Self {
            phase: UpdatePhase::Checking,
            done_bytes: 0,
            total_bytes: 0,
            bytes_per_sec: 0,
            eta_secs: None,
            version: version.into(),
        }
    }

    pub fn analyzing(version: impl Into<String>) -> Self {
        Self {
            phase: UpdatePhase::Analyzing,
            done_bytes: 0,
            total_bytes: 0,
            bytes_per_sec: 0,
            eta_secs: None,
            version: version.into(),
        }
    }

    pub fn ready(version: impl Into<String>, total_bytes: u64) -> Self {
        Self {
            phase: UpdatePhase::Ready,
            done_bytes: total_bytes,
            total_bytes,
            bytes_per_sec: 0,
            eta_secs: Some(0),
            version: version.into(),
        }
    }

    pub fn failed(version: impl Into<String>, error: impl Into<String>) -> Self {
        Self {
            phase: UpdatePhase::Failed(error.into()),
            done_bytes: 0,
            total_bytes: 0,
            bytes_per_sec: 0,
            eta_secs: None,
            version: version.into(),
        }
    }

    /// Completion percentage in `0.0..=100.0`.
    pub fn percent(&self) -> f32 {
        match self.phase {
            UpdatePhase::Ready => 100.0,
            _ => compute_percent(self.done_bytes, self.total_bytes),
        }
    }

    /// Rounded completion percentage in `0..=100`.
    pub fn percent_u8(&self) -> u8 {
        (self.percent().round() as u8).min(100)
    }
}

/// Persisted snapshot stored in `/run/favor-update/status.json`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct UpdateStatusFile {
    pub progress: UpdateProgress,
    pub updated_at: u64,
}

/// Computes progress percentage in `0.0..=100.0` (`0.0` when `total_bytes == 0`).
pub fn compute_percent(done_bytes: u64, total_bytes: u64) -> f32 {
    if total_bytes == 0 {
        return 0.0;
    }
    let ratio = (done_bytes as f64 / total_bytes as f64).clamp(0.0, 1.0);
    (ratio * 100.0) as f32
}

/// Computes remaining seconds from bytes done, total bytes and current speed.
pub fn compute_eta_secs(done_bytes: u64, total_bytes: u64, bytes_per_sec: u64) -> Option<u64> {
    if total_bytes == 0 || bytes_per_sec == 0 {
        return None;
    }
    if done_bytes >= total_bytes {
        return Some(0);
    }
    let remaining = total_bytes - done_bytes;
    Some(remaining.div_ceil(bytes_per_sec))
}

/// Sliding-window throughput estimator (bytes/sec over the last 3–5 seconds).
#[derive(Debug, Clone)]
pub struct SpeedEstimator {
    window_ms: u64,
    samples: VecDeque<(u64, u64)>,
}

impl Default for SpeedEstimator {
    fn default() -> Self {
        Self::new(SPEED_WINDOW_MS)
    }
}

impl SpeedEstimator {
    pub fn new(window_ms: u64) -> Self {
        Self {
            window_ms: window_ms.max(500),
            samples: VecDeque::with_capacity(32),
        }
    }

    pub fn reset(&mut self) {
        self.samples.clear();
    }

    /// Records a `(elapsed_ms, done_bytes)` sample and returns the sliding-window speed in B/s.
    pub fn record_ms(&mut self, now_ms: u64, done_bytes: u64) -> u64 {
        if let Some(&(prev_t, prev_b)) = self.samples.back() {
            if now_ms < prev_t || done_bytes < prev_b {
                self.samples.clear();
            }
        }
        self.samples.push_back((now_ms, done_bytes));
        while self.samples.len() > 2 && now_ms.saturating_sub(self.samples[1].0) >= self.window_ms {
            self.samples.pop_front();
        }
        let (Some(&(t0, b0)), Some(&(t1, b1))) = (self.samples.front(), self.samples.back()) else {
            return 0;
        };
        let dt_ms = t1.saturating_sub(t0);
        if dt_ms < 50 {
            return 0;
        }
        let delta = b1.saturating_sub(b0);
        ((delta as f64) * 1000.0 / (dt_ms as f64)).round() as u64
    }
}

fn unix_now_secs() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_secs())
        .unwrap_or(0)
}

pub(crate) fn json_escape(raw: &str) -> String {
    let mut out = String::with_capacity(raw.len());
    for ch in raw.chars() {
        match ch {
            '"' => out.push_str("\\\""),
            '\\' => out.push_str("\\\\"),
            '\n' => out.push_str("\\n"),
            '\r' => out.push_str("\\r"),
            '\t' => out.push_str("\\t"),
            c if (c as u32) < 0x20 => {
                use std::fmt::Write;
                let _ = write!(&mut out, "\\u{:04x}", c as u32);
            }
            c => out.push(c),
        }
    }
    out
}

/// Serializes an [`UpdateStatusFile`] to JSON.
pub fn format_status_json(record: &UpdateStatusFile) -> String {
    let p = &record.progress;
    let eta = match p.eta_secs {
        Some(s) => s.to_string(),
        None => "null".to_string(),
    };
    let err = p.phase.error_message().unwrap_or("");
    format!(
        "{{\n  \"phase\": \"{}\",\n  \"done_bytes\": {},\n  \"total_bytes\": {},\n  \"bytes_per_sec\": {},\n  \"eta_secs\": {},\n  \"version\": \"{}\",\n  \"error\": \"{}\",\n  \"updated_at\": {}\n}}\n",
        p.phase.as_str(),
        p.done_bytes,
        p.total_bytes,
        p.bytes_per_sec,
        eta,
        json_escape(&p.version),
        json_escape(err),
        record.updated_at,
    )
}

/// Parses JSON produced by [`format_status_json`].
pub fn parse_status_json(raw: &str) -> Result<UpdateStatusFile, String> {
    let mut parser = JsonParser::new(raw);
    let root = parser.parse_value()?;
    let phase_str = root
        .get("phase")
        .and_then(|v| v.as_str())
        .ok_or_else(|| "missing phase field in update status.json".to_string())?;
    let error_str = root
        .get("error")
        .and_then(|v| v.as_str())
        .unwrap_or("")
        .to_string();
    let phase = match phase_str {
        "checking" => UpdatePhase::Checking,
        "analyzing" => UpdatePhase::Analyzing,
        "downloading" => UpdatePhase::Downloading,
        "assembling" => UpdatePhase::Assembling,
        "verifying" => UpdatePhase::Verifying,
        "preparing" => UpdatePhase::Preparing,
        "ready" => UpdatePhase::Ready,
        "failed" => UpdatePhase::Failed(error_str),
        other => return Err(format!("unknown update phase: {other}")),
    };
    let done_bytes = root.get("done_bytes").and_then(|v| v.as_u64()).unwrap_or(0);
    let total_bytes = root.get("total_bytes").and_then(|v| v.as_u64()).unwrap_or(0);
    let bytes_per_sec = root
        .get("bytes_per_sec")
        .and_then(|v| v.as_u64())
        .unwrap_or(0);
    let eta_secs = root.get("eta_secs").and_then(|v| v.as_u64());
    let version = root
        .get("version")
        .and_then(|v| v.as_str())
        .unwrap_or("")
        .to_string();
    let updated_at = root.get("updated_at").and_then(|v| v.as_u64()).unwrap_or(0);
    Ok(UpdateStatusFile {
        progress: UpdateProgress {
            phase,
            done_bytes,
            total_bytes,
            bytes_per_sec,
            eta_secs,
            version,
        },
        updated_at,
    })
}

/// Atomically writes `progress` to `path` (temp file + rename).
pub fn write_status_file(path: &Path, progress: &UpdateProgress) -> std::io::Result<()> {
    if let Some(dir) = path.parent() {
        fs::create_dir_all(dir)?;
        let _ = fs::set_permissions(dir, fs::Permissions::from_mode(0o755));
    }
    let record = UpdateStatusFile {
        progress: progress.clone(),
        updated_at: unix_now_secs(),
    };
    let body = format_status_json(&record);
    let file_name = path
        .file_name()
        .and_then(|n| n.to_str())
        .unwrap_or("status.json");
    let tmp = path.with_file_name(format!(".{file_name}.tmp.{}", std::process::id()));
    fs::write(&tmp, body)?;
    let _ = fs::set_permissions(&tmp, fs::Permissions::from_mode(0o644));
    fs::rename(&tmp, path)
}

/// Reads and parses an update status file.
pub fn read_status_file(path: &Path) -> Option<UpdateStatusFile> {
    let raw = fs::read_to_string(path).ok()?;
    parse_status_json(&raw).ok()
}

/// Reads the canonical shared status file (`/run/favor-update/status.json`).
pub fn read_shared_status() -> Option<UpdateStatusFile> {
    read_status_file(Path::new(UPDATE_STATUS_FILE))
}

/// Best-effort atomic write to `/run/favor-update/status.json`.
pub fn write_shared_status(progress: &UpdateProgress) {
    let _ = write_status_file(Path::new(UPDATE_STATUS_FILE), progress);
}

/// Removes `/run/favor-update/status.json` if present.
pub fn clear_shared_status() {
    let _ = fs::remove_file(UPDATE_STATUS_FILE);
}

/// Required free disk space for an OTA image: remaining image size plus safety margin.
pub fn required_disk_space(image_size_bytes: u64, existing_part_bytes: u64) -> u64 {
    const MIN_MARGIN: u64 = 64 * 1024 * 1024;
    const MAX_MARGIN: u64 = 512 * 1024 * 1024;
    if image_size_bytes == 0 {
        return 128 * 1024 * 1024;
    }
    let margin = (image_size_bytes / 10).clamp(MIN_MARGIN, MAX_MARGIN);
    image_size_bytes
        .saturating_sub(existing_part_bytes)
        .saturating_add(margin)
}

fn format_space_mib(bytes: u64) -> String {
    if bytes >= 1024 * 1024 * 1024 {
        format!("{:.1} GB", bytes as f64 / (1024.0 * 1024.0 * 1024.0))
    } else {
        format!("{} MB", bytes.div_ceil(1024 * 1024))
    }
}

/// Checks whether `available_bytes` suffices for downloading `image_size_bytes` (with margin).
pub fn check_disk_space(
    available_bytes: u64,
    image_size_bytes: u64,
    existing_part_bytes: u64,
) -> Result<(), String> {
    let needed = required_disk_space(image_size_bytes, existing_part_bytes);
    if available_bytes < needed {
        return Err(tr!(
            "Недостаточно места на диске для загрузки обновления: нужно {}, свободно {}.",
            "Not enough free disk space to download the update: {} required, {} available.",
            "Недостатньо місця на диску для завантаження оновлення: потрібно {}, вільно {}.",
            format_space_mib(needed),
            format_space_mib(available_bytes)
        ));
    }
    Ok(())
}

fn available_disk_bytes(dir: &Path) -> Option<u64> {
    let c_path = CString::new(dir.as_os_str().as_bytes()).ok()?;
    let mut stat: libc::statvfs = unsafe {
        // SAFETY: statvfs is a plain-old-data C struct; zero-initializing before statvfs() is safe.
        std::mem::zeroed()
    };
    let rc = unsafe {
        // SAFETY: c_path is a valid NUL-terminated C string and stat is a valid mutable pointer.
        libc::statvfs(c_path.as_ptr(), &mut stat)
    };
    if rc != 0 {
        return None;
    }
    let block_size = if stat.f_frsize > 0 {
        stat.f_frsize as u64
    } else {
        stat.f_bsize as u64
    };
    Some((stat.f_bavail as u64).saturating_mul(block_size))
}

struct UpdateLock {
    _file: File,
}

enum LockAttempt {
    Acquired(UpdateLock),
    AlreadyLocked,
    Unavailable,
}

fn try_acquire_lock(path: &Path) -> LockAttempt {
    if let Some(dir) = path.parent() {
        if fs::create_dir_all(dir).is_err() {
            return LockAttempt::Unavailable;
        }
        let _ = fs::set_permissions(dir, fs::Permissions::from_mode(0o755));
    }
    let Ok(file) = OpenOptions::new()
        .create(true)
        .read(true)
        .write(true)
        .truncate(false)
        .open(path)
    else {
        return LockAttempt::Unavailable;
    };
    let rc = unsafe {
        // SAFETY: file.as_raw_fd() is a valid open file descriptor owned by `file`.
        libc::flock(file.as_raw_fd(), libc::LOCK_EX | libc::LOCK_NB)
    };
    if rc == 0 {
        LockAttempt::Acquired(UpdateLock { _file: file })
    } else {
        let err = std::io::Error::last_os_error();
        if err.kind() == std::io::ErrorKind::WouldBlock
            || err.raw_os_error() == Some(libc::EWOULDBLOCK)
        {
            LockAttempt::AlreadyLocked
        } else {
            LockAttempt::Unavailable
        }
    }
}

struct StatusPublisher {
    path: PathBuf,
    last_write: Option<Instant>,
    last_phase: Option<&'static str>,
}

impl StatusPublisher {
    fn new(path: PathBuf) -> Self {
        Self {
            path,
            last_write: None,
            last_phase: None,
        }
    }

    fn publish(&mut self, progress: &UpdateProgress) {
        let phase_key = progress.phase.as_str();
        let phase_changed = self.last_phase != Some(phase_key);
        let due = self
            .last_write
            .is_none_or(|t| t.elapsed() >= STATUS_WRITE_MIN_INTERVAL);
        if phase_changed || due {
            let _ = write_status_file(&self.path, progress);
            self.last_write = Some(Instant::now());
            self.last_phase = Some(phase_key);
        }
    }

    fn flush(&mut self, progress: &UpdateProgress) {
        let _ = write_status_file(&self.path, progress);
        self.last_write = Some(Instant::now());
        self.last_phase = Some(progress.phase.as_str());
    }
}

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
        // An unreadable version is never an update (it could be a downgrade).
        _ => false,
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

/// Reads `UPDATE_REPO` from `/etc/favor-release`, defaulting to `vitalo233-eng/FavorOS`.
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

/// Reads the optional FavorOS delta update server base URL (e.g. `http://10.10.10.1:8080`).
///
/// Lookup priority:
/// 1. `FAVOR_UPDATE_SERVER` environment variable (set to `"off"` or `"none"` to disable).
/// 2. `/etc/favoros/update-server.conf` (`URL=...` or bare URL line).
/// 3. `UPDATE_SERVER=` in `/etc/favor-release`.
pub fn read_update_server() -> Option<String> {
    if let Ok(val) = std::env::var("FAVOR_UPDATE_SERVER") {
        let trimmed = val.trim().trim_end_matches('/');
        if trimmed.is_empty()
            || trimmed.eq_ignore_ascii_case("off")
            || trimmed.eq_ignore_ascii_case("none")
        {
            return None;
        }
        return Some(trimmed.to_string());
    }
    if let Ok(content) = fs::read_to_string("/etc/favoros/update-server.conf") {
        if let Some(url) = parse_server_conf(&content) {
            return Some(url);
        }
    }
    if let Ok(content) = fs::read_to_string("/etc/favor-release") {
        if let Some(url) = parse_release_key(&content, "UPDATE_SERVER") {
            let trimmed = url.trim().trim_end_matches('/');
            if trimmed.starts_with("http://") || trimmed.starts_with("https://") {
                return Some(trimmed.to_string());
            }
        }
    }
    None
}

fn parse_server_conf(content: &str) -> Option<String> {
    for line in content.lines() {
        let trimmed = line.trim();
        if trimmed.is_empty() || trimmed.starts_with('#') {
            continue;
        }
        let val = trimmed
            .strip_prefix("URL=")
            .or_else(|| trimmed.strip_prefix("UPDATE_SERVER="))
            .unwrap_or(trimmed)
            .trim()
            .trim_matches('"')
            .trim_matches('\'')
            .trim_end_matches('/');
        if val.eq_ignore_ascii_case("off") || val.eq_ignore_ascii_case("none") {
            return None;
        }
        if val.starts_with("http://") || val.starts_with("https://") || val.starts_with("file://") {
            return Some(val.to_string());
        }
    }
    None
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

    /// Selects the OTA RootFS SquashFS asset matching the host CPU architecture
    /// (`asset_matches_host_arch`).
    pub fn rootfs_asset(&self) -> Option<&ReleaseAsset> {
        self.assets
            .iter()
            .find(|a| {
                let l = a.name.to_ascii_lowercase();
                l.ends_with(".sqsh") && l.contains("rootfs") && asset_matches_host_arch(&a.name)
            })
            .or_else(|| {
                self.assets.iter().find(|a| {
                    a.name.to_ascii_lowercase().ends_with(".sqsh")
                        && asset_matches_host_arch(&a.name)
                })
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

    /// Selects the FastCDC delta chunk index asset matching the host CPU architecture.
    pub fn chunk_index_asset(&self) -> Option<&ReleaseAsset> {
        self.assets.iter().find(|a| {
            let l = a.name.to_ascii_lowercase();
            (l == "favoros-chunk-index.json" || l.ends_with(".chunk-index.json"))
                && asset_matches_host_arch(&a.name)
        })
    }
}

/// Refuses a file whose name says it is for another processor. A name that says nothing is fine:
/// the update server names the processor in the manifest (`check_manifest_arch`), and GitHub, where
/// such files are x86_64, is only asked on x86_64.
pub fn asset_matches_host_arch(name: &str) -> bool {
    asset_matches_arch(name, favor_config::arch::ARCH)
}

fn asset_matches_arch(name: &str, ours: &str) -> bool {
    let l = name.to_ascii_lowercase();
    let arm64 = l.contains("arm64") || l.contains("aarch64");
    let x86_64 = l.contains("x86_64") || l.contains("amd64") || l.contains("x64");
    match ours {
        "aarch64" => arm64 || !x86_64,
        _ => !arm64,
    }
}

/// The ISO of a release as `SHA256SUMS.txt` lists it.
fn iso_file_name(version: &str, arch: &str) -> String {
    format!("favoros-{}-{arch}.iso", version.trim_start_matches(['v', 'V']))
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

pub(crate) fn make_curl_command() -> Command {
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

/// Resolves a potentially relative URL path against `base_url`.
fn resolve_server_url(base_url: &str, path_or_url: &str) -> String {
    let trimmed = path_or_url.trim();
    if trimmed.starts_with("http://")
        || trimmed.starts_with("https://")
        || trimmed.starts_with("file://")
    {
        return trimmed.to_string();
    }
    let base = base_url.trim_end_matches('/');
    if trimmed.starts_with('/') {
        format!("{base}{trimmed}")
    } else {
        format!("{base}/{trimmed}")
    }
}

/// A system image of another processor would not start. Manifests without `arch` are older than
/// the arm64 edition: they are x86_64.
fn check_manifest_arch(manifest: Option<&str>, ours: &str) -> Result<(), String> {
    let theirs = manifest.unwrap_or("x86_64");
    if theirs == ours {
        Ok(())
    } else {
        Err(format!("the update is for {theirs}, this computer is {ours}"))
    }
}

/// Parses a FavorOS update server `/updates/latest.json` manifest into a [`GithubRelease`].
pub fn parse_favor_server_latest_json(json: &str, base_url: &str) -> Result<GithubRelease, String> {
    let mut parser = JsonParser::new(json);
    let root = parser.parse_value()?;
    check_manifest_arch(root.get("arch").and_then(|v| v.as_str()), favor_config::arch::ARCH)?;

    let version = root
        .get("version")
        .and_then(|v| v.as_str())
        .filter(|s| !s.trim().is_empty())
        .ok_or_else(|| "missing version in latest.json".to_string())?
        .trim()
        .to_string();
    let tag_name = root
        .get("tag")
        .and_then(|v| v.as_str())
        .filter(|s| !s.trim().is_empty())
        .map(|s| s.trim().to_string())
        .unwrap_or_else(|| format!("v{}", version.trim_start_matches(['v', 'V'])));
    let codename = root
        .get("codename")
        .and_then(|v| v.as_str())
        .unwrap_or("")
        .trim();
    let name = root
        .get("name")
        .and_then(|v| v.as_str())
        .filter(|s| !s.trim().is_empty())
        .map(|s| s.trim().to_string())
        .unwrap_or_else(|| {
            if codename.is_empty() {
                format!("FavorOS {version}")
            } else {
                format!("FavorOS {version} {codename}")
            }
        });

    let notes_ru = root
        .get("notes")
        .and_then(|n| n.get("ru"))
        .and_then(|v| v.as_str())
        .or_else(|| root.get("notes_ru").and_then(|v| v.as_str()))
        .unwrap_or("");
    let notes_en = root
        .get("notes")
        .and_then(|n| n.get("en"))
        .and_then(|v| v.as_str())
        .or_else(|| root.get("notes_en").and_then(|v| v.as_str()))
        .unwrap_or("");
    let notes_uk = root
        .get("notes")
        .and_then(|n| n.get("uk"))
        .and_then(|v| v.as_str())
        .or_else(|| root.get("notes_uk").and_then(|v| v.as_str()))
        .unwrap_or("");
    let fallback_body = root
        .get("body")
        .and_then(|v| v.as_str())
        .or_else(|| root.get("notes").and_then(|v| v.as_str()))
        .unwrap_or("");
    let chosen_notes = pick(notes_ru, notes_en, notes_uk);
    let body = if !chosen_notes.is_empty() {
        chosen_notes.to_string()
    } else if !notes_en.is_empty() {
        notes_en.to_string()
    } else if !notes_ru.is_empty() {
        notes_ru.to_string()
    } else {
        fallback_body.to_string()
    };

    let html_url = root
        .get("html_url")
        .and_then(|v| v.as_str())
        .filter(|s| !s.trim().is_empty())
        .map(|s| resolve_server_url(base_url, s))
        .unwrap_or_else(|| base_url.trim_end_matches('/').to_string());
    let published_at = root
        .get("published_at")
        .and_then(|v| v.as_str())
        .unwrap_or("")
        .to_string();

    let mut assets = Vec::new();
    if let Some(chunk_url) = root
        .get("chunk_index_url")
        .and_then(|v| v.as_str())
        .filter(|s| !s.trim().is_empty())
    {
        let uncompressed_size = root
            .get("uncompressed_size")
            .and_then(|v| v.as_u64())
            .unwrap_or(0);
        assets.push(ReleaseAsset {
            name: "favoros-chunk-index.json".to_string(),
            download_url: resolve_server_url(base_url, chunk_url),
            size_bytes: uncompressed_size,
        });
    }
    if let Some(rootfs_url) = root
        .get("rootfs_url")
        .and_then(|v| v.as_str())
        .filter(|s| !s.trim().is_empty())
    {
        let rootfs_size = root.get("rootfs_size").and_then(|v| v.as_u64()).unwrap_or(0);
        assets.push(ReleaseAsset {
            name: "favoros-rootfs.sqsh".to_string(),
            download_url: resolve_server_url(base_url, rootfs_url),
            size_bytes: rootfs_size,
        });
    }
    if let Some(sums_url) = root
        .get("sha256sums_url")
        .and_then(|v| v.as_str())
        .filter(|s| !s.trim().is_empty())
    {
        assets.push(ReleaseAsset {
            name: "SHA256SUMS.txt".to_string(),
            download_url: resolve_server_url(base_url, sums_url),
            size_bytes: 0,
        });
    }
    if let Some(iso_url) = root
        .get("iso_url")
        .and_then(|v| v.as_str())
        .filter(|s| !s.trim().is_empty())
    {
        let iso_size = root.get("iso_size").and_then(|v| v.as_u64()).unwrap_or(0);
        let iso_name = iso_url
            .rsplit('/')
            .next()
            .filter(|s| s.ends_with(".iso"))
            .unwrap_or("favoros.iso")
            .to_string();
        assets.push(ReleaseAsset {
            name: iso_name,
            download_url: resolve_server_url(base_url, iso_url),
            size_bytes: iso_size,
        });
    }

    Ok(GithubRelease {
        tag_name,
        name,
        body,
        html_url,
        published_at,
        prerelease: false,
        assets,
    })
}

/// Checks a FavorOS self-hosted delta update server (`GET <base_url>/updates/latest.json`).
pub fn check_favor_server_updates(base_url: &str, current_version: &str) -> Result<UpdateCheckResult, String> {
    let url = format!("{}/{}", base_url.trim_end_matches('/'), favor_config::arch::UPDATE_MANIFEST);
    let body = if let Some(path) = url.strip_prefix("file://") {
        fs::read_to_string(path).map_err(|e| format!("read {path}: {e}"))?
    } else {
        const MARKER: &str = "\n__FAVOR_HTTP_CODE__:";
        let out = make_curl_command()
            .args([
                "-sS",
                "-L",
                "--compressed",
                "--connect-timeout",
                "3",
                "--max-time",
                "8",
                "-H",
                "User-Agent: FavorOS-Updater/0.6",
                "-w",
                &format!("{MARKER}%{{http_code}}"),
                &url,
            ])
            .output()
            .map_err(|e| format!("curl error: {e}"))?;
        let stdout = String::from_utf8_lossy(&out.stdout);
        let (body, http_code) = stdout
            .rsplit_once(MARKER)
            .map(|(b, c)| (b, c.trim().parse::<u16>().unwrap_or(0)))
            .unwrap_or(("", 0));
        if !out.status.success() || http_code != 200 {
            return Err(format!("update server returned HTTP {http_code}"));
        }
        // The web server answers an unknown path with the site's front page.
        if body.trim_start().starts_with('<') {
            return Err(format!("{} is not published", favor_config::arch::UPDATE_MANIFEST));
        }
        body.to_string()
    };

    let release = parse_favor_server_latest_json(&body, base_url)?;
    if is_newer_version(current_version, &release.tag_name) && fits_this_phone(&boards_in(&body)) {
        Ok(UpdateCheckResult::UpdateAvailable {
            current: current_version.to_string(),
            release,
        })
    } else {
        Ok(UpdateCheckResult::UpToDate {
            current: current_version.to_string(),
            latest: release,
        })
    }
}

/// The devices whose own kernel the published image brings (`boards` of the manifest).
pub fn published_boards(base_url: &str) -> Result<Vec<String>, String> {
    let url = format!("{}/{}", base_url.trim_end_matches('/'), favor_config::arch::UPDATE_MANIFEST);
    Ok(boards_in(&crate::chunked_update::fetch_text_url(&url)?))
}

/// A phone starts from the boot image its system brings: an image without one would not start here.
fn fits_this_phone(boards: &[String]) -> bool {
    let cmdline = fs::read_to_string("/proc/cmdline").unwrap_or_default();
    fits(&cmdline, &crate::phone_boot::compatible(), boards)
}

fn fits(cmdline: &str, compatible: &[String], boards: &[String]) -> bool {
    !cmdline.split_whitespace().any(|w| w.starts_with("favoros.installed=name:")) || compatible.iter().any(|c| boards.contains(c))
}

fn boards_in(manifest: &str) -> Vec<String> {
    let v: serde_json::Value = serde_json::from_str(manifest).unwrap_or_default();
    v["boards"].as_array().into_iter().flatten().filter_map(|b| b.as_str().map(String::from)).collect()
}

/// Checks for a newer FavorOS release.
///
/// If a FavorOS delta update server is configured (`UPDATE_SERVER` in `/etc/favor-release`,
/// `/etc/favoros/update-server.conf`, or `FAVOR_UPDATE_SERVER`), queries it first and falls
/// back to GitHub Releases API (`GET /repos/<repo>/releases/latest`) if unreachable.
pub fn check_github_updates(repo: &str, current_version: &str) -> UpdateCheckResult {
    let server = read_update_server().map(|url| check_favor_server_updates(&url, current_version));
    if let Some(Ok(res)) = server {
        return res;
    }
    // GitHub releases hold x86_64 images only.
    if favor_config::arch::ARCH != "x86_64" {
        return UpdateCheckResult::Error(tr!(
            "Сервер обновлений не ответил: {0}",
            "The update server did not answer: {0}",
            "Сервер оновлень не відповів: {0}",
            server.and_then(Result::err).unwrap_or_else(|| "—".to_string())
        ));
    }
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
    download_and_stage_update_with_progress(sysroot_dir, release, |_| {})
}

/// Same as [`download_and_stage_update`], reporting live progress through `on_progress` and
/// `/run/favor-update/status.json`. Coordinated across processes via `/run/favor-update/lock`:
/// if another process is already downloading, this call follows its shared progress instead of
/// starting a second download.
pub fn download_and_stage_update_with_progress(
    sysroot_dir: &Path,
    release: &GithubRelease,
    on_progress: impl FnMut(&UpdateProgress),
) -> Result<String, String> {
    let lock_path = Path::new(UPDATE_LOCK_FILE);
    let status_path = Path::new(UPDATE_STATUS_FILE);
    download_and_stage_with_paths(sysroot_dir, release, lock_path, status_path, on_progress)
}

fn download_and_stage_with_paths(
    sysroot_dir: &Path,
    release: &GithubRelease,
    lock_path: &Path,
    status_path: &Path,
    mut on_progress: impl FnMut(&UpdateProgress),
) -> Result<String, String> {
    let version = release.clean_version().to_string();
    let mut publisher = StatusPublisher::new(status_path.to_path_buf());

    // Acquire cross-process flock (falling back to a sysroot-local lock if /run is unprivileged).
    let fallback_lock = sysroot_dir.join("system/.update-lock");
    let _lock_guard = match try_acquire_lock(lock_path) {
        LockAttempt::Acquired(guard) => Some(guard),
        LockAttempt::AlreadyLocked => {
            return follow_active_download(sysroot_dir, release, lock_path, status_path, &mut on_progress);
        }
        LockAttempt::Unavailable => match try_acquire_lock(&fallback_lock) {
            LockAttempt::Acquired(guard) => Some(guard),
            LockAttempt::AlreadyLocked => {
                return follow_active_download(
                    sysroot_dir,
                    release,
                    &fallback_lock,
                    status_path,
                    &mut on_progress,
                );
            }
            LockAttempt::Unavailable => None,
        },
    };

    let fail = |msg: String, pub_ref: &mut StatusPublisher, cb: &mut dyn FnMut(&UpdateProgress)| {
        let p = UpdateProgress::failed(&version, &msg);
        cb(&p);
        pub_ref.flush(&p);
        Err(msg)
    };

    let Some(_asset) = release.rootfs_asset().or_else(|| release.chunk_index_asset()) else {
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
        let msg = tr!(
            "{1} Страница релиза: {}",
            "{1} Release page: {}",
            "{1} Сторінка релізу: {}",
            release.html_url, hint
        );
        return fail(msg, &mut publisher, &mut on_progress);
    };

    let sys_dir = sysroot_dir.join("system");
    if let Err(e) = fs::create_dir_all(&sys_dir) {
        let msg = tr!(
            "Не удалось создать каталог {}: {1}",
            "Could not create folder {}: {1}",
            "Не вдалося створити каталог {}: {1}",
            sys_dir.display(), e
        );
        return fail(msg, &mut publisher, &mut on_progress);
    }

    let part_path = sys_dir.join("favor-rootfs.sqsh.part");
    let part_meta = sys_dir.join("favor-rootfs.sqsh.part.meta");
    let pending_path = sys_dir.join("favor-rootfs.sqsh.pending");
    let pending_meta = sys_dir.join("update-pending.toml");
    let rollback_flag = sys_dir.join("update-rollback.flag");

    // 0. Fast path: SteamOS-style FastCDC chunked delta update when chunk index is advertised.
    if let Some(chunk_asset) = release.chunk_index_asset() {
        let space_ok = match (available_disk_bytes(&sys_dir), chunk_asset.size_bytes) {
            (Some(avail), sz) if sz > 0 => check_disk_space(avail, sz, 0).is_ok(),
            _ => true,
        };
        if space_ok {
            let seed_files = vec![
                sys_dir.join("favor-rootfs.sqsh"),
                sys_dir.join("favor-rootfs.sqsh.prev"),
                PathBuf::from("/boot/live/favor-rootfs.sqsh"),
            ];
            let cache_dir = sys_dir.join(".chunk-cache");
            match crate::chunked_update::reconstruct_from_chunk_index(
                &chunk_asset.download_url,
                &version,
                &seed_files,
                &cache_dir,
                &part_path,
                true,
                |prog| {
                    on_progress(prog);
                    publisher.publish(prog);
                },
            ) {
                Ok(delta) => {
                    let prep = UpdateProgress {
                        phase: UpdatePhase::Preparing,
                        done_bytes: delta.total_size,
                        total_bytes: delta.total_size,
                        bytes_per_sec: 0,
                        eta_secs: None,
                        version: version.clone(),
                    };
                    on_progress(&prep);
                    publisher.flush(&prep);

                    let _ = fs::remove_file(&pending_path);
                    if delta.compressed {
                        let room = available_disk_bytes(&sys_dir).unwrap_or(0);
                        if room > crate::image::expanded_size_estimate(delta.total_size) + 512 * 1024 * 1024 {
                            if crate::image::expand_image(&part_path, &pending_path).is_ok() {
                                let _ = fs::remove_file(&part_path);
                            }
                        }
                    }
                    if !pending_path.is_file() {
                        if let Err(e) = fs::rename(&part_path, &pending_path) {
                            let msg = tr!(
                                "Не удалось подготовить файл обновления: {0}",
                                "Could not prepare the update file: {0}",
                                "Не вдалося підготувати файл оновлення: {0}", e
                            );
                            return fail(msg, &mut publisher, &mut on_progress);
                        }
                    }
                    let _ = fs::remove_file(&part_meta);
                    let _ = fs::remove_file(&rollback_flag);

                    let meta_body = format!(
                        "version = \"{}\"\ntag = \"{}\"\nasset = \"{}\"\nsha256 = \"{}\"\nsha256_verified = true\nurl = \"{}\"\n",
                        release.clean_version().replace('"', ""),
                        release.tag_name.replace('"', ""),
                        chunk_asset.name.replace('"', ""),
                        delta.sha256,
                        release.html_url.replace('"', ""),
                    );
                    let meta_tmp = pending_meta.with_extension("toml.tmp");
                    if fs::write(&meta_tmp, &meta_body).is_ok() {
                        let _ = fs::rename(&meta_tmp, &pending_meta);
                    } else {
                        let _ = fs::write(&pending_meta, meta_body);
                    }

                    let size_bytes = fs::metadata(&pending_path)
                        .map(|m| m.len())
                        .unwrap_or(delta.total_size);
                    let ready = UpdateProgress::ready(&version, size_bytes);
                    on_progress(&ready);
                    publisher.flush(&ready);

                    let dl_mb = delta.downloaded_bytes as f64 / (1024.0 * 1024.0);
                    let reuse_pct = if delta.total_size > 0 {
                        ((delta.reused_bytes as f64 / delta.total_size as f64) * 100.0).round() as u32
                    } else {
                        0
                    };
                    return Ok(tr!(
                        "Обновление FavorOS {} готово к установке (дельта: скачано {:.1} МБ, переиспользовано {}%, SHA-256 проверен ✓). Перезагрузите компьютер для применения.",
                        "FavorOS update {} is ready to install (delta: downloaded {:.1} MB, reused {}%, SHA-256 verified ✓). Restart the computer to apply it.",
                        "Оновлення FavorOS {} готове до встановлення (дельта: завантажено {:.1} МБ, перевикористано {}%, SHA-256 перевірено ✓). Перезавантажте компʼютер, щоб застосувати його.",
                        release.clean_version(),
                        dl_mb,
                        reuse_pct
                    ));
                }
                Err(e) => {
                    // Fall back to full SquashFS download if the release also carries one.
                    if release.rootfs_asset().is_none() {
                        return fail(e, &mut publisher, &mut on_progress);
                    }
                    eprintln!("chunked delta update failed ({e}), falling back to full image");
                }
            }
        }
    }

    let Some(asset) = release.rootfs_asset() else {
        return fail(
            pick(
                "Недостаточно места для дельта-обновления и отсутствует сжатый образ RootFS.",
                "Not enough space for delta update and no compressed RootFS image is available.",
                "Недостатньо місця для дельта-оновлення і відсутній стиснений образ RootFS.",
            )
            .to_string(),
            &mut publisher,
            &mut on_progress,
        );
    };

    // Validate whether an existing .part file matches this exact release asset before resuming.
    let expected_meta = format!("{}\n{}\n{}\n", release.tag_name, asset.download_url, asset.size_bytes);
    let existing_part_bytes = match fs::metadata(&part_path) {
        Ok(m) => {
            let meta_ok = fs::read_to_string(&part_meta).ok().as_deref() == Some(expected_meta.as_str());
            let size_ok = asset.size_bytes == 0 || m.len() <= asset.size_bytes;
            if meta_ok && size_ok {
                m.len()
            } else {
                let _ = fs::remove_file(&part_path);
                0
            }
        }
        Err(_) => 0,
    };
    let _ = fs::write(&part_meta, &expected_meta);

    // Pre-check available disk space before starting the download.
    if let Some(avail) = available_disk_bytes(&sys_dir) {
        if let Err(msg) = check_disk_space(avail, asset.size_bytes, existing_part_bytes) {
            return fail(msg, &mut publisher, &mut on_progress);
        }
    }

    let total_bytes = asset.size_bytes;
    let start_instant = Instant::now();
    let mut speed = SpeedEstimator::default();

    // Emit initial Downloading progress right away.
    let initial = UpdateProgress {
        phase: UpdatePhase::Downloading,
        done_bytes: existing_part_bytes,
        total_bytes,
        bytes_per_sec: 0,
        eta_secs: None,
        version: version.clone(),
    };
    on_progress(&initial);
    publisher.flush(&initial);

    // 1. Download with curl -C - resume support and bounded retries.
    let already_complete = total_bytes > 0 && existing_part_bytes == total_bytes;
    if !already_complete {
        let mut last_err = String::new();
        let mut succeeded = false;
        for attempt in 1..=MAX_DOWNLOAD_ATTEMPTS {
            let mut cmd = make_curl_command();
            cmd.args([
                "-fL",
                "-sS",
                "-C",
                "-",
                "--connect-timeout",
                "15",
                "--speed-time",
                "30",
                "--speed-limit",
                "1024",
                "--max-time",
                "1800",
                "-H",
                "User-Agent: FavorOS-Updater/0.6",
                "-o",
                part_path.to_str().unwrap_or("/tmp/favor-update.sqsh.part"),
                &asset.download_url,
            ])
            .stdout(Stdio::null())
            .stderr(Stdio::piped());

            let mut child = match cmd.spawn() {
                Ok(c) => c,
                Err(e) => {
                    let msg = tr!(
                        "Не удалось запустить загрузку curl: {0}",
                        "Could not start the curl download: {0}",
                        "Не вдалося запустити завантаження curl: {0}", e
                    );
                    return fail(msg, &mut publisher, &mut on_progress);
                }
            };

            let stderr_handle = child.stderr.take().map(|mut pipe| {
                std::thread::spawn(move || {
                    let mut buf = Vec::new();
                    let _ = pipe.read_to_end(&mut buf);
                    String::from_utf8_lossy(&buf).trim().to_string()
                })
            });

            let status = loop {
                match child.try_wait() {
                    Ok(Some(st)) => break Ok(st),
                    Ok(None) => {
                        std::thread::sleep(PROGRESS_POLL_INTERVAL);
                        let done = fs::metadata(&part_path).map(|m| m.len()).unwrap_or(0);
                        let now_ms = start_instant.elapsed().as_millis() as u64;
                        let bps = speed.record_ms(now_ms, done);
                        let eta = compute_eta_secs(done, total_bytes, bps);
                        let prog = UpdateProgress {
                            phase: UpdatePhase::Downloading,
                            done_bytes: done,
                            total_bytes,
                            bytes_per_sec: bps,
                            eta_secs: eta,
                            version: version.clone(),
                        };
                        on_progress(&prog);
                        publisher.publish(&prog);
                    }
                    Err(e) => break Err(e),
                }
            };

            let stderr_text = stderr_handle
                .and_then(|h| h.join().ok())
                .unwrap_or_default();

            match status {
                Ok(st) if st.success() => {
                    succeeded = true;
                    break;
                }
                Ok(st) => {
                    // HTTP 416 / curl range error (exit 33): reset partial file before retrying.
                    if st.code() == Some(33) || stderr_text.contains("416") {
                        let _ = fs::remove_file(&part_path);
                        speed.reset();
                    }
                    last_err = if stderr_text.is_empty() {
                        tr!("код выхода {}", "exit code {}", "код виходу {}", format!("{:?}", st.code()))
                    } else {
                        stderr_text
                    };
                }
                Err(e) => {
                    last_err = e.to_string();
                }
            }

            if attempt < MAX_DOWNLOAD_ATTEMPTS {
                std::thread::sleep(Duration::from_secs(u64::from(attempt) * 2));
            }
        }

        if !succeeded {
            let msg = tr!(
                "Ошибка скачивания {}: {}",
                "Download error {}: {}",
                "Помилка завантаження {}: {}",
                asset.name, last_err
            );
            return fail(msg, &mut publisher, &mut on_progress);
        }
    }

    // 2. Validate SquashFS magic header (`hsqs` / `sqsh`)
    if !is_squashfs_file(&part_path) {
        let _ = fs::remove_file(&part_path);
        let _ = fs::remove_file(&part_meta);
        let msg = tr!(
            "Скачанный файл {} не является корректным образом SquashFS (повреждён или HTML-ответ).",
            "Downloaded file {} is not a valid SquashFS image (corrupted or an HTML response).",
            "Завантажений файл {} не є коректним образом SquashFS (пошкоджений або HTML-відповідь).",
            asset.name
        );
        return fail(msg, &mut publisher, &mut on_progress);
    }

    // 3. Compute streaming SHA-256 with real byte progress and verify against SHA256SUMS.txt
    let verify_start = Instant::now();
    let mut verify_speed = SpeedEstimator::default();
    let actual_sha = match sha256_file_with_progress(&part_path, |done, total| {
        let now_ms = verify_start.elapsed().as_millis() as u64;
        let bps = verify_speed.record_ms(now_ms, done);
        let eta = compute_eta_secs(done, total, bps);
        let prog = UpdateProgress {
            phase: UpdatePhase::Verifying,
            done_bytes: done,
            total_bytes: total,
            bytes_per_sec: bps,
            eta_secs: eta,
            version: version.clone(),
        };
        on_progress(&prog);
        publisher.publish(&prog);
    }) {
        Ok(h) => h,
        Err(msg) => return fail(msg, &mut publisher, &mut on_progress),
    };

    let mut sha_verified = false;
    if let Some(sums_asset) = release.sha256sums_asset() {
        // SHA256SUMS.txt must carry the release signature; without it the hash proves nothing.
        let signed = crate::chunked_update::fetch_text_url(&sums_asset.download_url).and_then(|text| {
            let sig = crate::chunked_update::fetch_text_url(&format!("{}.sig", sums_asset.download_url))
                .map_err(|e| format!("update signature missing ({e})"))?;
            crate::signing::verify_update_signature(text.as_bytes(), &sig).map(|_| text)
        });
        {
            {
                let text = match signed {
                    Ok(t) => t,
                    Err(e) => {
                        let _ = fs::remove_file(&part_path);
                        let _ = fs::remove_file(&part_meta);
                        let msg = tr!(
                            "Подпись обновления не прошла проверку ({0}). Загрузка отклонена.",
                            "The update signature did not check out ({0}). Download rejected.",
                            "Підпис оновлення не пройшов перевірку ({0}). Завантаження відхилено.", e
                        );
                        return fail(msg, &mut publisher, &mut on_progress);
                    }
                };
                let sums = parse_sha256sums(&text);
                if let Some((expected, _)) = sums.iter().find(|(_, fname)| {
                    fname.eq_ignore_ascii_case(&asset.name)
                        || fname.eq_ignore_ascii_case("favor-rootfs.sqsh")
                        || fname.eq_ignore_ascii_case("favoros-rootfs.sqsh")
                }) {
                    if !expected.eq_ignore_ascii_case(&actual_sha) {
                        let _ = fs::remove_file(&part_path);
                        let _ = fs::remove_file(&part_meta);
                        let msg = tr!(
                            "Контрольная сумма SHA-256 не совпала! Ожидалось {}, получено {}. Загрузка отклонена.",
                            "SHA-256 checksum mismatch! Expected {}, got {}. Download rejected.",
                            "Контрольна сума SHA-256 не збіглася! Очікувалося {}, отримано {}. Завантаження відхилено.",
                            &expected[..expected.len().min(16)],
                            &actual_sha[..actual_sha.len().min(16)]
                        );
                        return fail(msg, &mut publisher, &mut on_progress);
                    }
                    // The signed list names this release's ISO: an older signed list can't pass for it.
                    let iso_name = iso_file_name(&version, favor_config::arch::ARCH);
                    sha_verified = sums.iter().any(|(_, f)| f.eq_ignore_ascii_case(&iso_name));
                }
            }
        }
    }
    if !sha_verified {
        let _ = fs::remove_file(&part_path);
        let _ = fs::remove_file(&part_meta);
        let msg = tr!(
            "Обновление {0} не подписано или не совпадает со списком контрольных сумм. Загрузка отклонена.",
            "Update {0} is not signed or does not match the checksum list. Download rejected.",
            "Оновлення {0} не підписане або не збігається зі списком контрольних сум. Завантаження відхилено.",
            version
        );
        return fail(msg, &mut publisher, &mut on_progress);
    }

    // 4. Atomically stage the pending RootFS and metadata
    let file_size = fs::metadata(&part_path).map(|m| m.len()).unwrap_or(total_bytes);
    let prep = UpdateProgress {
        phase: UpdatePhase::Preparing,
        done_bytes: file_size,
        total_bytes: file_size,
        bytes_per_sec: 0,
        eta_secs: None,
        version: version.clone(),
    };
    on_progress(&prep);
    publisher.flush(&prep);

    let _ = fs::remove_file(&pending_path);
    // Installed systems run from an uncompressed image; keep the xz one if there is no room.
    let room = available_disk_bytes(&sys_dir).unwrap_or(0);
    if room > crate::image::expanded_size_estimate(file_size) + 512 * 1024 * 1024 {
        match crate::image::expand_image(&part_path, &pending_path) {
            Ok(()) => {
                let _ = fs::remove_file(&part_path);
            }
            Err(e) => eprintln!("update image stays compressed: {e}"),
        }
    }
    if !pending_path.is_file() {
        if let Err(e) = fs::rename(&part_path, &pending_path) {
        let msg = tr!(
            "Не удалось подготовить файл обновления: {0}",
            "Could not prepare the update file: {0}",
            "Не вдалося підготувати файл оновлення: {0}", e
        );
        return fail(msg, &mut publisher, &mut on_progress);
        }
    }
    let _ = fs::remove_file(&part_meta);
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
    let meta_tmp = pending_meta.with_extension("toml.tmp");
    if fs::write(&meta_tmp, &meta_body).is_ok() {
        let _ = fs::rename(&meta_tmp, &pending_meta);
    } else {
        let _ = fs::write(&pending_meta, meta_body);
    }

    let size_bytes = fs::metadata(&pending_path).map(|m| m.len()).unwrap_or(file_size);
    let ready = UpdateProgress::ready(&version, size_bytes);
    on_progress(&ready);
    publisher.flush(&ready);

    let size_mb = size_bytes as f64 / (1024.0 * 1024.0);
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

/// Follows an in-progress update owned by another process holding `lock_path`.
fn follow_active_download(
    sysroot_dir: &Path,
    release: &GithubRelease,
    lock_path: &Path,
    status_path: &Path,
    on_progress: &mut impl FnMut(&UpdateProgress),
) -> Result<String, String> {
    let mut last_seen: Option<UpdateProgress> = None;
    loop {
        if let Some(rec) = read_status_file(status_path) {
            if last_seen.as_ref() != Some(&rec.progress) {
                on_progress(&rec.progress);
                last_seen = Some(rec.progress.clone());
            }
            match &rec.progress.phase {
                UpdatePhase::Ready => {
                    return Ok(tr!(
                        "Обновление FavorOS {} готово к установке. Перезагрузите компьютер для применения.",
                        "FavorOS update {} is ready to install. Restart the computer to apply it.",
                        "Оновлення FavorOS {} готове до встановлення. Перезавантажте компʼютер, щоб застосувати його.",
                        rec.progress.version
                    ));
                }
                UpdatePhase::Failed(err) => {
                    return Err(err.clone());
                }
                _ => {}
            }
        }
        std::thread::sleep(PROGRESS_POLL_INTERVAL);
        // Once the other holder releases flock, check final status / disk state.
        if let LockAttempt::Acquired(_guard) = try_acquire_lock(lock_path) {
            if let Some(rec) = read_status_file(status_path) {
                if last_seen.as_ref() != Some(&rec.progress) {
                    on_progress(&rec.progress);
                }
                match rec.progress.phase {
                    UpdatePhase::Ready => {
                        return Ok(tr!(
                            "Обновление FavorOS {} готово к установке. Перезагрузите компьютер для применения.",
                            "FavorOS update {} is ready to install. Restart the computer to apply it.",
                            "Оновлення FavorOS {} готове до встановлення. Перезавантажте компʼютер, щоб застосувати його.",
                            rec.progress.version
                        ));
                    }
                    UpdatePhase::Failed(err) => return Err(err),
                    _ => {}
                }
            }
            let disk = inspect_update_disk_state(sysroot_dir);
            if let Some(v) = disk.pending_version {
                let ready = UpdateProgress::ready(&v, disk.pending_size_bytes);
                on_progress(&ready);
                return Ok(tr!(
                    "Обновление FavorOS {} готово к установке. Перезагрузите компьютер для применения.",
                    "FavorOS update {} is ready to install. Restart the computer to apply it.",
                    "Оновлення FavorOS {} готове до встановлення. Перезавантажте компʼютер, щоб застосувати його.",
                    v
                ));
            }
            return Err(tr!(
                "Предыдущая загрузка FavorOS {} была прервана. Повторите попытку.",
                "The previous download of FavorOS {} was interrupted. Try again.",
                "Попереднє завантаження FavorOS {} було перервано. Повторіть спробу.",
                release.clean_version()
            ));
        }
    }
}

/// Cancels a staged update before reboot.
pub fn cancel_pending_update(sysroot_dir: &Path) -> Result<String, String> {
    let sys_dir = sysroot_dir.join("system");
    let _ = fs::remove_file(sys_dir.join("favor-rootfs.sqsh.pending"));
    let _ = fs::remove_file(sys_dir.join("favor-rootfs.sqsh.downloading"));
    let _ = fs::remove_file(sys_dir.join("favor-rootfs.sqsh.part"));
    let _ = fs::remove_file(sys_dir.join("favor-rootfs.sqsh.part.meta"));
    let _ = fs::remove_file(sys_dir.join("update-pending.toml"));
    let _ = fs::remove_dir_all(sys_dir.join(".chunk-cache"));
    clear_shared_status();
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

pub(crate) fn is_squashfs_file(path: &Path) -> bool {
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

pub struct Sha256 {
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

    pub fn new() -> Self {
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

    pub fn update(&mut self, mut data: &[u8]) {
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

    pub fn finalize_hex(mut self) -> String {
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

pub fn sha256_bytes(data: &[u8]) -> String {
    let mut h = Sha256::new();
    h.update(data);
    h.finalize_hex()
}

pub fn sha256_file(path: &Path) -> Result<String, String> {
    sha256_file_with_progress(path, |_, _| {})
}

/// Computes SHA-256 of `path`, reporting `(bytes_read, total_bytes)` periodically.
pub fn sha256_file_with_progress(
    path: &Path,
    mut on_progress: impl FnMut(u64, u64),
) -> Result<String, String> {
    let mut file = File::open(path).map_err(|e| {
        tr!(
            "Не удалось открыть {} для SHA-256: {1}",
            "Could not open {} for SHA-256: {1}",
            "Не вдалося відкрити {} для SHA-256: {1}",
            path.display(), e
        )
    })?;
    let total = file.metadata().map(|m| m.len()).unwrap_or(0);
    let mut hasher = Sha256::new();
    let mut buf = [0u8; 262_144];
    let mut done: u64 = 0;
    let mut last_report = Instant::now();
    on_progress(0, total);
    loop {
        let n = file.read(&mut buf).map_err(|e| {
            tr!(
                "Ошибка чтения {} для SHA-256: {1}",
                "Error reading {} for SHA-256: {1}",
                "Помилка читання {} для SHA-256: {1}",
                path.display(), e
            )
        })?;
        if n == 0 {
            break;
        }
        hasher.update(&buf[..n]);
        done = done.saturating_add(n as u64);
        if last_report.elapsed() >= PROGRESS_POLL_INTERVAL {
            on_progress(done, total);
            last_report = Instant::now();
        }
    }
    on_progress(done, total);
    Ok(hasher.finalize_hex())
}

// ============================================================================
// Self-contained RFC 8259 JSON parser for GitHub Releases API responses
// ============================================================================

#[derive(Debug, Clone)]
pub(crate) enum JsonVal {
    Null,
    Bool(bool),
    Num(f64),
    Str(String),
    Arr(Vec<JsonVal>),
    Obj(Vec<(String, JsonVal)>),
}

impl JsonVal {
    pub(crate) fn get(&self, key: &str) -> Option<&JsonVal> {
        let JsonVal::Obj(entries) = self else {
            return None;
        };
        entries.iter().find(|(k, _)| k == key).map(|(_, v)| v)
    }

    pub(crate) fn as_str(&self) -> Option<&str> {
        match self {
            JsonVal::Str(s) => Some(s.as_str()),
            _ => None,
        }
    }

    pub(crate) fn as_bool(&self) -> Option<bool> {
        match self {
            JsonVal::Bool(b) => Some(*b),
            _ => None,
        }
    }

    pub(crate) fn as_u64(&self) -> Option<u64> {
        match self {
            JsonVal::Num(n) if *n >= 0.0 => Some(*n as u64),
            _ => None,
        }
    }

    pub(crate) fn as_arr(&self) -> Option<&[JsonVal]> {
        match self {
            JsonVal::Arr(v) => Some(v.as_slice()),
            _ => None,
        }
    }
}

pub(crate) struct JsonParser<'a> {
    bytes: &'a [u8],
    pos: usize,
}

impl<'a> JsonParser<'a> {
    pub(crate) fn new(input: &'a str) -> Self {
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

    pub(crate) fn parse_value(&mut self) -> Result<JsonVal, String> {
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
            "html_url": "https://github.com/vitalo233-eng/FavorOS/releases/tag/v0.6.0",
            "published_at": "2026-12-08T12:00:00Z",
            "prerelease": false,
            "assets": [
                {
                    "name": "favoros-rootfs.sqsh",
                    "size": 524288000,
                    "browser_download_url": "https://github.com/vitalo233-eng/FavorOS/releases/download/v0.6.0/favoros-rootfs.sqsh"
                },
                {
                    "name": "SHA256SUMS.txt",
                    "size": 192,
                    "browser_download_url": "https://github.com/vitalo233-eng/FavorOS/releases/download/v0.6.0/SHA256SUMS.txt"
                },
                {
                    "name": "favoros-0.6.0-x86_64.iso",
                    "size": 612000000,
                    "browser_download_url": "https://github.com/vitalo233-eng/FavorOS/releases/download/v0.6.0/favoros-0.6.0-x86_64.iso"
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

    #[test]
    fn percent_speed_and_eta_calculations() {
        assert_eq!(compute_percent(0, 0), 0.0);
        assert_eq!(compute_percent(0, 1000), 0.0);
        assert!((compute_percent(400, 1000) - 40.0).abs() < 0.01);
        assert_eq!(compute_percent(1500, 1000), 100.0);

        assert_eq!(compute_eta_secs(0, 0, 100), None);
        assert_eq!(compute_eta_secs(500, 1000, 0), None);
        assert_eq!(compute_eta_secs(1000, 1000, 50), Some(0));
        assert_eq!(compute_eta_secs(500, 1000, 100), Some(5));
        assert_eq!(compute_eta_secs(501, 1000, 100), Some(5));

        // Sliding-window speed estimator averages over the last 4 s.
        let mut est = SpeedEstimator::new(4_000);
        assert_eq!(est.record_ms(0, 0), 0);
        assert_eq!(est.record_ms(1_000, 10_000_000), 10_000_000);
        assert_eq!(est.record_ms(2_000, 20_000_000), 10_000_000);
        // Slow down to 2 MB/s after t=2s: by t=6s the old 10 MB/s phase has slid out of the 4s window.
        let _ = est.record_ms(3_000, 22_000_000);
        let _ = est.record_ms(4_000, 24_000_000);
        let _ = est.record_ms(5_000, 26_000_000);
        let spd = est.record_ms(6_000, 28_000_000);
        assert!((1_900_000..=2_100_000).contains(&spd), "expected ~2 MB/s, got {spd}");
    }

    #[test]
    fn status_json_atomic_write_and_roundtrip() {
        let dir = tempfile::tempdir().unwrap();
        let status_path = dir.path().join("status.json");

        let dl = UpdateProgress {
            phase: UpdatePhase::Downloading,
            done_bytes: 851_443_712,
            total_bytes: 2_040_109_465,
            bytes_per_sec: 13_002_342,
            eta_secs: Some(91),
            version: "0.7.0".to_string(),
        };
        write_status_file(&status_path, &dl).unwrap();
        let loaded = read_status_file(&status_path).expect("read downloading status");
        assert_eq!(loaded.progress, dl);
        assert!(loaded.updated_at > 0);
        assert_eq!(loaded.progress.percent_u8(), 42);

        let failed = UpdateProgress::failed("0.7.0", "Disk \"full\"\nline 2");
        write_status_file(&status_path, &failed).unwrap();
        let loaded_err = read_status_file(&status_path).expect("read failed status");
        assert_eq!(loaded_err.progress, failed);

        let ready = UpdateProgress::ready("0.7.0", 2_040_109_465);
        write_status_file(&status_path, &ready).unwrap();
        let loaded_ready = read_status_file(&status_path).expect("read ready status");
        assert_eq!(loaded_ready.progress, ready);
        assert_eq!(loaded_ready.progress.percent_u8(), 100);
    }

    #[test]
    fn disk_space_and_flock_and_sha_progress() {
        let img = 2_000_000_000u64;
        assert!(check_disk_space(1_500_000_000, img, 0).is_err());
        assert!(check_disk_space(2_300_000_000, img, 0).is_ok());
        // With 1.5 GB already in .part, only ~0.5 GB + margin is needed.
        assert!(check_disk_space(800_000_000, img, 1_500_000_000).is_ok());

        let dir = tempfile::tempdir().unwrap();
        let lock_path = dir.path().join("lock");
        let guard = match try_acquire_lock(&lock_path) {
            LockAttempt::Acquired(g) => g,
            _ => panic!("expected first flock acquisition to succeed"),
        };
        assert!(matches!(try_acquire_lock(&lock_path), LockAttempt::AlreadyLocked));
        drop(guard);
        assert!(matches!(try_acquire_lock(&lock_path), LockAttempt::Acquired(_)));

        // Streaming SHA-256 progress reports start and end bytes accurately.
        let file_path = dir.path().join("sample.bin");
        fs::write(&file_path, b"abc").unwrap();
        let mut seen = Vec::new();
        let hash = sha256_file_with_progress(&file_path, |d, t| seen.push((d, t))).unwrap();
        assert_eq!(
            hash,
            "ba7816bf8f01cfea414140de5dae2223b00361a396177a9cb410ff61f20015ad"
        );
        assert_eq!(seen.first(), Some(&(0, 3)));
        assert_eq!(seen.last(), Some(&(3, 3)));
    }

    #[test]
    fn parses_favor_server_latest_json_and_conf() {
        let raw = r#"{
            "version": "0.6.27",
            "codename": "Uno",
            "published_at": "2026-12-12T21:20:00Z",
            "notes": {
                "ru": "Исправления USB-драйверов и дельта-обновления",
                "en": "USB driver fixes and delta updates",
                "uk": "Виправлення USB-драйверів і дельта-оновлення"
            },
            "iso_url": "/releases/favoros-0.6.27-x86_64.iso",
            "iso_size": 1560000000,
            "rootfs_url": "/releases/favoros-rootfs.sqsh",
            "rootfs_size": 1478388839,
            "uncompressed_size": 3950000000,
            "sha256sums_url": "/releases/SHA256SUMS.txt",
            "chunk_index_url": "/updates/index/0.6.27.json"
        }"#;
        let rel = parse_favor_server_latest_json(raw, "http://10.10.10.1:8080/").unwrap();
        assert_eq!(rel.clean_version(), "0.6.27");
        assert_eq!(rel.name, "FavorOS 0.6.27 Uno");
        assert_eq!(
            rel.chunk_index_asset().unwrap().download_url,
            "http://10.10.10.1:8080/updates/index/0.6.27.json"
        );
        assert_eq!(
            rel.rootfs_asset().unwrap().download_url,
            "http://10.10.10.1:8080/releases/favoros-rootfs.sqsh"
        );
        assert_eq!(
            rel.iso_asset().unwrap().download_url,
            "http://10.10.10.1:8080/releases/favoros-0.6.27-x86_64.iso"
        );
        assert!(!rel.body.is_empty());

        assert_eq!(
            parse_server_conf("# comment\nURL=\"http://10.10.10.1:8080/\"\n"),
            Some("http://10.10.10.1:8080".to_string())
        );
        assert_eq!(parse_server_conf("URL=off\n"), None);
    }

    #[test]
    fn refuses_an_image_of_another_processor() {
        assert!(check_manifest_arch(None, "x86_64").is_ok());
        assert!(check_manifest_arch(Some("aarch64"), "aarch64").is_ok());
        assert!(check_manifest_arch(None, "aarch64").is_err());
        assert!(check_manifest_arch(Some("aarch64"), "x86_64").is_err());
    }

    #[test]
    fn a_tablet_finds_its_update_on_the_server() {
        // The names the parser gives to the files of the update server.
        for name in ["favoros-chunk-index.json", "favoros-rootfs.sqsh"] {
            assert!(asset_matches_arch(name, "aarch64"), "{name}");
            assert!(asset_matches_arch(name, "x86_64"), "{name}");
        }
        assert!(asset_matches_arch("favoros-rootfs-arm64.sqsh", "aarch64"));
        assert!(!asset_matches_arch("favoros-rootfs-arm64.sqsh", "x86_64"));
        assert!(asset_matches_arch("favoros-rootfs-x86_64.sqsh", "x86_64"));
        assert!(!asset_matches_arch("favoros-rootfs-x86_64.sqsh", "aarch64"));

        let raw = format!(
            r#"{{"version": "0.6.95", "arch": "{}", "rootfs_url": "/r/favoros-rootfs.sqsh", "chunk_index_url": "/i/0.6.95.json"}}"#,
            favor_config::arch::ARCH
        );
        let rel = parse_favor_server_latest_json(&raw, "https://example.org").unwrap();
        assert!(rel.rootfs_asset().is_some() && rel.chunk_index_asset().is_some());
    }

    #[test]
    fn the_signed_list_is_checked_for_the_iso_of_this_processor() {
        let sums = parse_sha256sums(
            "6d91574f89b9c3b2b67db49ae74e53c0ea75fe529a57fb5f566962705583944e  favoros-0.6.95-aarch64.iso\n",
        );
        assert_eq!(sums[0].1, iso_file_name("v0.6.95", "aarch64"));
        assert_ne!(sums[0].1, iso_file_name("0.6.95", "x86_64"));
    }

    #[test]
    fn a_phone_takes_only_a_system_with_its_boot_image() {
        let phone = "a=b favoros.installed=name:userdata";
        let names = ["xiaomi,cupid".to_string(), "qcom,sm8450".to_string()];
        assert!(fits(phone, &names, &boards_in(r#"{"version":"1.0","boards":["xiaomi,cupid"]}"#)));
        assert!(!fits(phone, &names, &boards_in(r#"{"version":"1.0","boards":["xiaomi,zeus"]}"#)));
        assert!(!fits(phone, &names, &boards_in(r#"{"version":"1.0"}"#)));
        assert!(fits("quiet favoros.installed=LABEL", &names, &[]));
    }
}
