//! Background automatic update checker and downloader for FavorOS.
//!
//! Runs in a dedicated background thread owned by `favor-comp` (which runs as root and is
//! restarted across user switches):
//! - Waits ~2 minutes after session start, then checks GitHub Releases once per hour when
//!   `Settings::updates.auto_check` is enabled.
//! - When `Settings::updates.auto_install` is enabled, automatically downloads and stages the
//!   new SquashFS RootFS image (`favor-rootfs.sqsh.pending`) via `favor_sys::updater`, sharing
//!   live progress through `/run/favor-update/status.json` and coordinating with Settings via
//!   `/run/favor-update/lock`.
//! - Skips auto-download when running on battery below 20 % (not charging) or when the same
//!   version is already staged on disk.
//! - Emits at most one shell notification per version (`UpdateAvailable` or `UpdateReady`).

use std::collections::HashSet;
use std::fs;
use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;
use std::thread;
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use favor_config::Settings;
use favor_sys::updater::{
    self, SemVer, UpdateCheckResult, UpdatePhase, UpdateProgress, UPDATE_RUNTIME_DIR,
};
use smithay::reexports::calloop::channel as calloop_channel;
use tracing::{debug, info, warn};

/// Delay after compositor start before the first background update check (~2 minutes).
pub const INITIAL_DELAY_SECS: u64 = 120;
/// Interval between automatic update checks (1 hour).
pub const CHECK_INTERVAL_SECS: u64 = 3_600;
/// Minimum battery percentage required to start a background download while not charging.
pub const MIN_BATTERY_PERCENT: u8 = 20;
/// Backoff after a transient network error before retrying an automatic check (10 minutes).
const ERROR_RETRY_SECS: u64 = 600;
/// Idle poll period for re-reading `favor.toml` changes (60 seconds).
const SETTINGS_POLL_SECS: u64 = 60;
/// Persisted per-boot tracker preventing duplicate notifications across user switches.
const NOTIFIED_STATE_FILE: &str = "/run/favor-update/notified.txt";

/// Battery reading used to decide whether a background download may start.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct BatteryInfo {
    pub percent: u8,
    pub charging: bool,
}

/// Outcome of deciding whether to auto-download an available release.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum DownloadDecision {
    /// Download and stage the new release in the background.
    Download,
    /// Auto-install is off: notify the user that a new release is available.
    NotifyAvailableOnly,
    /// Skip: this version (or a newer one) is already staged as `.pending`.
    AlreadyStaged,
    /// Skip: not running on an installed FavorOS sysroot (e.g. live media).
    NotInstalledOs,
    /// Defer: laptop is on battery below [`MIN_BATTERY_PERCENT`] and not charging.
    LowBattery,
    /// Skip: release has no `.sqsh` RootFS asset.
    NoRootfsAsset,
}

/// Events sent from the background updater thread to the compositor main loop.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum AutoUpdateEvent {
    /// A new version is available and auto-install is disabled.
    UpdateAvailable { version: String },
    /// A new version has been downloaded, verified, and staged for the next reboot.
    UpdateReady { version: String },
}

/// Pure decision function for whether the background service should download a candidate release.
pub fn decide_auto_download(
    auto_install: bool,
    is_installed_os: bool,
    has_rootfs_asset: bool,
    candidate_version: &str,
    pending_version: Option<&str>,
    battery: Option<BatteryInfo>,
) -> DownloadDecision {
    if !is_installed_os {
        return DownloadDecision::NotInstalledOs;
    }
    if let Some(pending) = pending_version {
        if versions_already_cover(pending, candidate_version) {
            return DownloadDecision::AlreadyStaged;
        }
    }
    if !has_rootfs_asset {
        return DownloadDecision::NoRootfsAsset;
    }
    if !auto_install {
        return DownloadDecision::NotifyAvailableOnly;
    }
    if let Some(bat) = battery {
        if !bat.charging && bat.percent < MIN_BATTERY_PERCENT {
            return DownloadDecision::LowBattery;
        }
    }
    DownloadDecision::Download
}

fn versions_already_cover(staged: &str, candidate: &str) -> bool {
    match (SemVer::parse(staged), SemVer::parse(candidate)) {
        (Some(s), Some(c)) => s >= c,
        _ => clean_ver(staged).eq_ignore_ascii_case(clean_ver(candidate)),
    }
}

fn clean_ver(raw: &str) -> &str {
    raw.trim().trim_start_matches(['v', 'V'])
}

/// Seconds remaining until the next scheduled update check (`0` means due immediately).
pub fn next_check_wait_secs(last_check: u64, now_unix: u64, interval_secs: u64) -> u64 {
    if last_check == 0 {
        return 0;
    }
    let elapsed = now_unix.saturating_sub(last_check);
    interval_secs.saturating_sub(elapsed)
}

/// Returns `true` when an automatic update check should run now.
pub fn is_check_due(auto_check: bool, last_check: u64, now_unix: u64, interval_secs: u64) -> bool {
    auto_check && next_check_wait_secs(last_check, now_unix, interval_secs) == 0
}

/// Tracks which `(kind, version)` notifications were already shown during this boot.
#[derive(Debug, Clone)]
pub struct NotifiedTracker {
    path: PathBuf,
    sent: HashSet<String>,
}

impl NotifiedTracker {
    pub fn load(path: PathBuf) -> Self {
        let mut sent = HashSet::new();
        if let Ok(raw) = fs::read_to_string(&path) {
            for line in raw.lines() {
                let key = line.trim();
                if !key.is_empty() {
                    sent.insert(key.to_string());
                }
            }
        }
        Self { path, sent }
    }

    fn key(kind: &str, version: &str) -> String {
        format!("{kind}:{}", clean_ver(version))
    }

    pub fn should_notify(&self, kind: &str, version: &str) -> bool {
        let clean = clean_ver(version);
        if clean.is_empty() {
            return false;
        }
        !self.sent.contains(&Self::key(kind, clean))
    }

    pub fn mark_notified(&mut self, kind: &str, version: &str) {
        let key = Self::key(kind, version);
        if self.sent.insert(key) {
            self.persist();
        }
    }

    fn persist(&self) {
        if let Some(dir) = self.path.parent() {
            if fs::create_dir_all(dir).is_err() {
                return;
            }
            let _ = fs::set_permissions(dir, fs::Permissions::from_mode(0o755));
        }
        let mut lines: Vec<&str> = self.sent.iter().map(String::as_str).collect();
        lines.sort_unstable();
        let body = format!("{}\n", lines.join("\n"));
        let tmp = self.path.with_extension("txt.tmp");
        if fs::write(&tmp, body).is_ok() {
            let _ = fs::set_permissions(&tmp, fs::Permissions::from_mode(0o644));
            let _ = fs::rename(&tmp, &self.path);
        }
    }
}

/// Handle owning the background automatic update thread. Dropping it signals clean shutdown.
pub struct AutoUpdateHandle {
    running: Arc<AtomicBool>,
}

impl std::fmt::Debug for AutoUpdateHandle {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("AutoUpdateHandle").finish()
    }
}

impl AutoUpdateHandle {
    /// Spawns the background auto-update thread and returns `(handle, calloop_channel)`.
    pub fn spawn(root: PathBuf) -> (Self, calloop_channel::Channel<AutoUpdateEvent>) {
        let (tx, rx) = calloop_channel::channel::<AutoUpdateEvent>();
        let running = Arc::new(AtomicBool::new(true));
        let flag = running.clone();

        if let Err(err) = thread::Builder::new()
            .name("favor-auto-update".to_string())
            .spawn(move || run_auto_update_loop(root, tx, flag))
        {
            warn!(%err, "Failed to spawn favor-auto-update thread");
        }

        (Self { running }, rx)
    }
}

impl Drop for AutoUpdateHandle {
    fn drop(&mut self) {
        self.running.store(false, Ordering::SeqCst);
    }
}

fn unix_now_secs() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_secs())
        .unwrap_or(0)
}

fn read_battery_info() -> Option<BatteryInfo> {
    if let Some(b) = favor_sys::hardware::read_battery() {
        return Some(BatteryInfo {
            percent: b.percent,
            charging: b.charging,
        });
    }
    let dir = Path::new("/sys/class/power_supply");
    for entry in fs::read_dir(dir).ok()?.flatten() {
        let path = entry.path();
        let kind = fs::read_to_string(path.join("type")).unwrap_or_default();
        if !kind.trim().eq_ignore_ascii_case("Battery") {
            continue;
        }
        let Ok(cap) = fs::read_to_string(path.join("capacity"))
            .ok()?
            .trim()
            .parse::<u8>()
        else {
            continue;
        };
        let status = fs::read_to_string(path.join("status")).unwrap_or_default();
        let charging = status.trim().eq_ignore_ascii_case("Charging")
            || status.trim().eq_ignore_ascii_case("Full");
        return Some(BatteryInfo {
            percent: cap.min(100),
            charging,
        });
    }
    None
}

fn sleep_interruptible(duration: Duration, running: &AtomicBool) {
    let deadline = Instant::now() + duration;
    let step = Duration::from_millis(500);
    while running.load(Ordering::SeqCst) {
        let now = Instant::now();
        if now >= deadline {
            break;
        }
        thread::sleep((deadline - now).min(step));
    }
}

fn save_last_check(root: &Path, now_unix: u64) {
    let mut s = Settings::load(root);
    s.updates.last_check = now_unix;
    if let Err(err) = s.save(root) {
        warn!(%err, "auto-update: failed to save last_check in favor.toml");
    }
}

fn run_auto_update_loop(
    root: PathBuf,
    tx: calloop_channel::Sender<AutoUpdateEvent>,
    running: Arc<AtomicBool>,
) {
    // Wait ~2 minutes after session start so login, network and UI settle first.
    sleep_interruptible(Duration::from_secs(INITIAL_DELAY_SECS), &running);

    let mut notified = NotifiedTracker::load(PathBuf::from(NOTIFIED_STATE_FILE));
    let mut last_error_at: Option<Instant> = None;

    while running.load(Ordering::SeqCst) {
        let settings = Settings::load(&root);
        let disk = updater::inspect_update_disk_state(&root);

        // If a pending update is already staged on disk and not yet notified, notify once.
        if let Some(ref staged_ver) = disk.pending_version {
            if notified.should_notify("ready", staged_ver) {
                notified.mark_notified("ready", staged_ver);
                let _ = tx.send(AutoUpdateEvent::UpdateReady {
                    version: staged_ver.clone(),
                });
            }
        }

        let now = unix_now_secs();
        let in_error_backoff = last_error_at
            .is_some_and(|t| t.elapsed() < Duration::from_secs(ERROR_RETRY_SECS));

        if !in_error_backoff
            && is_check_due(
                settings.updates.auto_check,
                settings.updates.last_check,
                now,
                CHECK_INTERVAL_SECS,
            )
        {
            let succeeded = run_check_cycle(&root, &settings, &tx, &mut notified);
            if succeeded {
                last_error_at = None;
            } else {
                last_error_at = Some(Instant::now());
            }
        }

        sleep_interruptible(Duration::from_secs(SETTINGS_POLL_SECS), &running);
    }
}

/// Executes one update check (and optional background download). Returns `true` if GitHub
/// responded cleanly, `false` on a transient network/API error.
fn run_check_cycle(
    root: &Path,
    settings: &Settings,
    tx: &calloop_channel::Sender<AutoUpdateEvent>,
    notified: &mut NotifiedTracker,
) -> bool {
    let repo = updater::read_update_repo();
    let current = updater::read_installed_version();

    // Only publish `Checking` to status.json if no download/ready status is already present.
    let wrote_checking = match updater::read_shared_status() {
        Some(st) if st.progress.phase.is_active() || st.progress.phase == UpdatePhase::Ready => {
            false
        }
        _ => {
            updater::write_shared_status(&UpdateProgress::checking(&current));
            true
        }
    };

    let result = updater::check_github_updates(&repo, &current);
    match result {
        UpdateCheckResult::UpToDate { .. } | UpdateCheckResult::NoReleasesYet { .. } => {
            save_last_check(root, unix_now_secs());
            if wrote_checking {
                updater::clear_shared_status();
            }
            debug!(current = %current, "auto-update: system is up to date");
            true
        }
        UpdateCheckResult::Error(err) => {
            if wrote_checking {
                updater::clear_shared_status();
            }
            debug!(%err, "auto-update: check failed (will retry later)");
            false
        }
        UpdateCheckResult::UpdateAvailable { release, .. } => {
            save_last_check(root, unix_now_secs());
            let version = release.clean_version().to_string();
            let disk = updater::inspect_update_disk_state(root);
            let battery = read_battery_info();
            let decision = decide_auto_download(
                settings.updates.auto_install,
                disk.is_installed_os,
                release.rootfs_asset().is_some(),
                &version,
                disk.pending_version.as_deref(),
                battery,
            );
            info!(version = %version, ?decision, "auto-update: newer release found");
            match decision {
                DownloadDecision::Download => {
                    match updater::download_and_stage_update_with_progress(root, &release, |_| {}) {
                        Ok(_) => {
                            info!(version = %version, "auto-update: update staged and ready for reboot");
                            if notified.should_notify("ready", &version) {
                                notified.mark_notified("ready", &version);
                                let _ = tx.send(AutoUpdateEvent::UpdateReady { version });
                            }
                        }
                        Err(err) => {
                            warn!(version = %version, %err, "auto-update: background download failed");
                        }
                    }
                }
                DownloadDecision::NotifyAvailableOnly => {
                    if wrote_checking {
                        updater::clear_shared_status();
                    }
                    if notified.should_notify("available", &version) {
                        notified.mark_notified("available", &version);
                        let _ = tx.send(AutoUpdateEvent::UpdateAvailable { version });
                    }
                }
                DownloadDecision::AlreadyStaged => {
                    if wrote_checking {
                        updater::clear_shared_status();
                    }
                    if notified.should_notify("ready", &version) {
                        notified.mark_notified("ready", &version);
                        let _ = tx.send(AutoUpdateEvent::UpdateReady { version });
                    }
                }
                DownloadDecision::LowBattery
                | DownloadDecision::NotInstalledOs
                | DownloadDecision::NoRootfsAsset => {
                    if wrote_checking {
                        updater::clear_shared_status();
                    }
                }
            }
            let _ = UPDATE_RUNTIME_DIR;
            true
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn decide_auto_download_covers_settings_battery_and_staged_version() {
        // Normal installed OS, auto_install on, plugged in / desktop -> download.
        assert_eq!(
            decide_auto_download(true, true, true, "0.7.0", None, None),
            DownloadDecision::Download
        );
        // Battery >= 20% on battery -> download.
        assert_eq!(
            decide_auto_download(
                true,
                true,
                true,
                "0.7.0",
                None,
                Some(BatteryInfo { percent: 20, charging: false })
            ),
            DownloadDecision::Download
        );
        // Battery < 20% while discharging -> defer.
        assert_eq!(
            decide_auto_download(
                true,
                true,
                true,
                "0.7.0",
                None,
                Some(BatteryInfo { percent: 19, charging: false })
            ),
            DownloadDecision::LowBattery
        );
        // Battery < 20% while charging -> allowed.
        assert_eq!(
            decide_auto_download(
                true,
                true,
                true,
                "0.7.0",
                None,
                Some(BatteryInfo { percent: 12, charging: true })
            ),
            DownloadDecision::Download
        );
        // Auto-install disabled -> notify only.
        assert_eq!(
            decide_auto_download(false, true, true, "0.7.0", None, None),
            DownloadDecision::NotifyAvailableOnly
        );
        // Already staged same or newer version -> skip re-download.
        assert_eq!(
            decide_auto_download(true, true, true, "0.7.0", Some("0.7.0"), None),
            DownloadDecision::AlreadyStaged
        );
        assert_eq!(
            decide_auto_download(true, true, true, "0.7.0", Some("v0.7.1"), None),
            DownloadDecision::AlreadyStaged
        );
        // Older version staged -> download newer one.
        assert_eq!(
            decide_auto_download(true, true, true, "0.7.1", Some("0.7.0"), None),
            DownloadDecision::Download
        );
        // Live ISO / non-installed OS -> skip.
        assert_eq!(
            decide_auto_download(true, false, true, "0.7.0", None, None),
            DownloadDecision::NotInstalledOs
        );
        // Release without .sqsh asset -> skip.
        assert_eq!(
            decide_auto_download(true, true, false, "0.7.0", None, None),
            DownloadDecision::NoRootfsAsset
        );
    }

    #[test]
    fn check_interval_scheduling() {
        // Never checked -> due immediately when auto_check is enabled.
        assert_eq!(next_check_wait_secs(0, 10_000, CHECK_INTERVAL_SECS), 0);
        assert!(is_check_due(true, 0, 10_000, CHECK_INTERVAL_SECS));
        assert!(!is_check_due(false, 0, 10_000, CHECK_INTERVAL_SECS));

        // Checked 30 minutes ago -> wait 30 more minutes.
        assert_eq!(next_check_wait_secs(10_000, 11_800, CHECK_INTERVAL_SECS), 1_800);
        assert!(!is_check_due(true, 10_000, 11_800, CHECK_INTERVAL_SECS));

        // Checked 60+ minutes ago -> due now.
        assert_eq!(next_check_wait_secs(10_000, 13_600, CHECK_INTERVAL_SECS), 0);
        assert!(is_check_due(true, 10_000, 13_600, CHECK_INTERVAL_SECS));
    }

    #[test]
    fn notified_tracker_prevents_duplicate_notifications_per_version() {
        let dir = tempfile::tempdir().unwrap();
        let state_path = dir.path().join("notified.txt");
        let mut tracker = NotifiedTracker::load(state_path.clone());

        assert!(tracker.should_notify("available", "0.7.0"));
        assert!(tracker.should_notify("ready", "0.7.0"));

        tracker.mark_notified("available", "v0.7.0");
        assert!(!tracker.should_notify("available", "0.7.0"));
        assert!(tracker.should_notify("ready", "0.7.0"));
        assert!(tracker.should_notify("available", "0.7.1"));

        // Persists across restarts / user switches.
        let reloaded = NotifiedTracker::load(state_path);
        assert!(!reloaded.should_notify("available", "0.7.0"));
        assert!(reloaded.should_notify("ready", "0.7.0"));
    }
}
