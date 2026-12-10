//! Full-screen release intro after the first sign-in of a new installation or release.
//!
//! The scene itself is one pixel shader ([`SHADER`]) drawn above everything on every output:
//! the screen darkens, a star flickers, the «1» flies in from deep space while a nebula opens
//! around it, turns into the first stroke of «U», «U», «N», «O» are drawn by a comet, then the
//! scene fades to black and the desktop comes back. Any key or click skips to the ending.
//!
//! Shown once per release name: the marker `system/release-intro-seen` (shared with
//! `favor-help`, which plays its own small intro where this one cannot run) is written when
//! the scene has been played, not when it starts.

use std::{
    path::{Path, PathBuf},
    sync::Mutex,
    time::{Duration, Instant},
};

/// GLSL ES 1.0 source (smithay prepends `#version 100`).
pub const SHADER: &str = include_str!("release_intro.frag");
/// Length of the whole scene in seconds, darkening to the desktop back.
pub const DURATION: f32 = 11.3;
/// Where a skip jumps to: the word fades to black and the desktop returns.
pub const SKIP_TO: f32 = 9.4;
/// Releases whose word the shader can draw.
const DRAWN_RELEASES: [&str; 1] = ["uno"];
/// How often the end of the scene is checked (frames come at the display's own rate: the scene
/// counts as an active animation).
pub const TICK: Duration = Duration::from_millis(50);

struct Running {
    start: Instant,
    /// Seconds added by a skip.
    offset: f32,
    /// The soundtrack player (stopped and replaced by the ending on a skip).
    sound: Option<std::process::Child>,
    release: String,
}

/// Soundtrack of a release: `<name>.wav` (whole scene) and `<name>-end.wav` (from [`SKIP_TO`]).
fn sound_file(release: &str, end: bool) -> PathBuf {
    let name = release.trim().to_ascii_lowercase();
    PathBuf::from("/usr/share/favoros/sounds/release-intro").join(if end { format!("{name}-end.wav") } else { format!("{name}.wav") })
}

fn reap(child: Option<std::process::Child>, kill: bool) {
    if let Some(mut c) = child {
        if kill {
            let _ = c.kill();
        }
        std::thread::spawn(move || {
            let _ = c.wait();
        });
    }
}

static STATE: Mutex<Option<Running>> = Mutex::new(None);

/// The marker file holding the release name whose intro was played.
pub fn marker_path(root: &Path) -> PathBuf {
    root.join("system").join("release-intro-seen")
}

/// Whether the intro of `release` is still to be shown (marker missing or another release).
pub fn is_due(root: &Path, release: Option<&str>) -> bool {
    let Some(name) = release.map(str::trim).filter(|n| !n.is_empty()) else { return false };
    let seen = std::fs::read_to_string(marker_path(root)).unwrap_or_default();
    !seen.trim().eq_ignore_ascii_case(name)
}

/// Whether this scene (not `favor-help`'s fallback) can show `release`.
pub fn can_draw(release: &str) -> bool {
    DRAWN_RELEASES.contains(&release.trim().to_ascii_lowercase().as_str())
}

pub fn write_marker(root: &Path, release: &str) {
    let path = marker_path(root);
    if let Some(dir) = path.parent() {
        let _ = std::fs::create_dir_all(dir);
    }
    let _ = std::fs::write(&path, format!("{}\n", release.trim()));
}

pub fn start(release: &str) {
    let sound = favor_config::sound::play_file_tracked(&sound_file(release, false));
    let old = STATE.lock().unwrap_or_else(|e| e.into_inner()).replace(Running {
        start: Instant::now(),
        offset: 0.0,
        sound,
        release: release.to_string(),
    });
    if let Some(r) = old {
        reap(r.sound, true);
    }
}

/// Scene time in seconds while it runs.
pub fn time() -> Option<f32> {
    let st = STATE.lock().unwrap_or_else(|e| e.into_inner());
    st.as_ref().map(|r| r.start.elapsed().as_secs_f32() + r.offset)
}

pub fn is_active() -> bool {
    time().is_some()
}

/// Jumps to the ending (no-op if already there or not running).
pub fn skip() {
    let mut st = STATE.lock().unwrap_or_else(|e| e.into_inner());
    if let Some(r) = st.as_mut() {
        let t = r.start.elapsed().as_secs_f32() + r.offset;
        let jump = skip_offset(t);
        if jump > 0.0 {
            r.offset += jump;
            // The music jumps with the picture: its ending instead of the rest.
            reap(r.sound.take(), true);
            r.sound = favor_config::sound::play_file_tracked(&sound_file(&r.release, true));
        }
    }
}

/// How far a skip at time `t` moves the clock.
fn skip_offset(t: f32) -> f32 {
    if t < SKIP_TO {
        SKIP_TO - t
    } else {
        0.0
    }
}

/// Ends the scene; the soundtrack plays out its last notes on its own.
pub fn stop() {
    if let Some(r) = STATE.lock().unwrap_or_else(|e| e.into_inner()).take() {
        reap(r.sound, false);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn due_once_per_release() {
        let d = std::env::temp_dir().join(format!("favor-intro-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&d);
        assert!(is_due(&d, Some("Uno")));
        assert!(!is_due(&d, None));
        write_marker(&d, "Uno");
        assert!(!is_due(&d, Some("uno")));
        assert!(is_due(&d, Some("Dos")));
        let _ = std::fs::remove_dir_all(&d);
    }

    #[test]
    fn only_known_words_are_drawn() {
        assert!(can_draw("Uno"));
        assert!(!can_draw("Dos"));
    }

    #[test]
    fn soundtrack_files_follow_the_release_name() {
        assert!(sound_file("Uno", false).ends_with("release-intro/uno.wav"));
        assert!(sound_file(" Uno ", true).ends_with("release-intro/uno-end.wav"));
    }

    #[test]
    fn skip_goes_to_the_ending_only_forward() {
        assert_eq!(skip_offset(2.0), SKIP_TO - 2.0);
        assert_eq!(skip_offset(9.5), 0.0);
    }
}
