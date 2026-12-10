//! System event sounds (freedesktop sound theme `favoros`, `/usr/share/sounds/favoros`):
//! `sound::play("message-new-instant")`. Respects Settings → Sound → System sounds (on/off and
//! volume), plays through PipeWire (`pw-play`) and never blocks the caller.

use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::Mutex;
use std::time::{Duration, Instant};

/// Event names of the theme (freedesktop sound naming spec plus FavorOS ones), after the
/// Windows and macOS sound schemes.
pub mod event {
    pub const LOGIN: &str = "desktop-login";
    pub const LOGOUT: &str = "desktop-logout";
    pub const SHUTDOWN: &str = "system-shutdown";
    pub const LOCK: &str = "desktop-screen-lock";
    pub const UNLOCK: &str = "desktop-screen-unlock";
    pub const NOTIFICATION: &str = "message-new-instant";
    pub const MESSAGE: &str = "message";
    pub const INFORMATION: &str = "dialog-information";
    pub const QUESTION: &str = "dialog-question";
    pub const WARNING: &str = "dialog-warning";
    pub const ERROR: &str = "dialog-error";
    pub const BELL: &str = "bell";
    pub const VOLUME: &str = "audio-volume-change";
    pub const SCREENSHOT: &str = "screen-capture";
    pub const RECORDING_START: &str = "screen-recording-start";
    pub const RECORDING_STOP: &str = "screen-recording-stop";
    pub const DEVICE_ADDED: &str = "device-added";
    pub const DEVICE_REMOVED: &str = "device-removed";
    pub const POWER_PLUG: &str = "power-plug";
    pub const POWER_UNPLUG: &str = "power-unplug";
    pub const BATTERY_LOW: &str = "battery-low";
    pub const BATTERY_CRITICAL: &str = "battery-caution";
    pub const NETWORK_UP: &str = "network-connectivity-established";
    pub const NETWORK_DOWN: &str = "network-connectivity-lost";
    pub const COMPLETE: &str = "complete";
    pub const THEME: &str = "theme-change";
    pub const TRASH_EMPTY: &str = "trash-empty";
    pub const DELETED: &str = "item-deleted";
}

/// Every event in the order Settings → Sound lists them (each can be switched off).
pub const ALL: [&str; 28] = [
    event::LOGIN, event::LOGOUT, event::SHUTDOWN, event::LOCK, event::UNLOCK,
    event::NOTIFICATION, event::MESSAGE, event::INFORMATION, event::QUESTION, event::WARNING,
    event::ERROR, event::BELL, event::VOLUME, event::SCREENSHOT, event::RECORDING_START,
    event::RECORDING_STOP, event::DEVICE_ADDED, event::DEVICE_REMOVED, event::POWER_PLUG,
    event::POWER_UNPLUG, event::BATTERY_LOW, event::BATTERY_CRITICAL, event::NETWORK_UP,
    event::NETWORK_DOWN, event::COMPLETE, event::THEME, event::DELETED, event::TRASH_EMPTY,
];

const THEME_DIR: &str = "/usr/share/sounds/favoros/stereo";
const PLAYER: &str = "/usr/bin/pw-play";
/// The system PipeWire instance (favor-init starts it for the whole session).
const PIPEWIRE_SOCKET: &str = "/run/user/0/pipewire-0";

/// File of `event` in the theme, if installed.
pub fn path_of(event: &str) -> Option<PathBuf> {
    let p = Path::new(THEME_DIR).join(format!("{event}.wav"));
    p.is_file().then_some(p)
}

/// Plays `event` unless system sounds are off. The same event is not repeated within 80 ms
/// (a held volume key, a burst of notifications).
pub fn play(event: &str) {
    let event = event.to_string();
    // Reading the settings and starting the player stay off the caller's thread (the compositor).
    std::thread::spawn(move || {
        let audio = crate::Settings::load(&crate::favor_root()).audio;
        if audio.system_sounds_enabled
            && audio.system_sounds_volume > 0
            && !audio.muted_sounds.iter().any(|e| *e == event)
        {
            play_at(&event, audio.system_sounds_volume);
        }
    });
}

/// Plays a sound file a program asked for (notification `sound-file`), with the system-sounds
/// settings (on/off, volume) like any event.
pub fn play_file(file: &Path) {
    let file = file.to_path_buf();
    std::thread::spawn(move || {
        let audio = crate::Settings::load(&crate::favor_root()).audio;
        if audio.system_sounds_enabled && audio.system_sounds_volume > 0 && file.is_file() {
            spawn_player(&file, audio.system_sounds_volume);
        }
    });
}

/// Plays `event` at `volume_pct` (0..=100) regardless of the settings (Settings' preview).
pub fn play_at(event: &str, volume_pct: u32) {
    static LAST: Mutex<Option<(String, Instant)>> = Mutex::new(None);
    if let Ok(mut last) = LAST.lock() {
        if last.as_ref().is_some_and(|(e, t)| e == event && t.elapsed() < Duration::from_millis(80)) {
            return;
        }
        *last = Some((event.to_string(), Instant::now()));
    }
    let Some(file) = path_of(event) else { return };
    spawn_player(&file, volume_pct);
}

/// Plays `file` (system sounds on and audible) and returns the player, so the caller can stop
/// it (the release intro's soundtrack when the scene is skipped). The caller reaps it.
pub fn play_file_tracked(file: &Path) -> Option<std::process::Child> {
    let audio = crate::Settings::load(&crate::favor_root()).audio;
    if !audio.system_sounds_enabled || audio.system_sounds_volume == 0 || !file.is_file() || !Path::new(PLAYER).exists() {
        return None;
    }
    player_command(file, audio.system_sounds_volume).spawn().ok()
}

fn player_command(file: &Path, volume_pct: u32) -> Command {
    let mut cmd = Command::new(PLAYER);
    cmd.arg(format!("--volume={:.2}", volume_pct.min(100) as f32 / 100.0))
        .arg("--media-category=Playback")
        .arg("--media-role=Notification")
        .arg(file)
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null());
    if std::env::var_os("PIPEWIRE_REMOTE").is_none() && Path::new(PIPEWIRE_SOCKET).exists() {
        cmd.env("PIPEWIRE_REMOTE", PIPEWIRE_SOCKET);
    }
    cmd
}

/// `pw-play` on the system PipeWire, reaped in the background.
fn spawn_player(file: &Path, volume_pct: u32) {
    if !Path::new(PLAYER).exists() {
        return;
    }
    if let Ok(mut child) = player_command(file, volume_pct).spawn() {
        // Reap it without blocking the caller.
        std::thread::spawn(move || {
            let _ = child.wait();
        });
    }
}

#[cfg(test)]
mod tests {
    #[test]
    fn theme_ships_every_event() {
        let dir = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../../assets/sounds/favoros/stereo");
        for e in super::ALL {
            assert!(dir.join(format!("{e}.wav")).is_file(), "missing sound {e}");
        }
    }
}
