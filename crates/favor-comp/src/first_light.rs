//! The desktop of a person who has just been through the first setup: the screen stays black, as
//! the setup left it, until the desktop is there, then opens out of a burst of light ([`SHADER`]).

use std::sync::Mutex;
use std::time::{Duration, Instant};

/// GLSL ES 1.0 source (smithay prepends `#version 100`).
pub const SHADER: &str = include_str!("first_light.frag");
/// Left by the setup (`favor-install --oobe`).
const MARKER: &str = "/run/favor-first-light";
/// Seconds of the whole scene.
const LENGTH: f32 = 3.15;
/// The wallpaper, the bar and the dock are drawn by then.
pub const WAIT: Duration = Duration::from_millis(1100);
/// A slow frame (a shader being compiled, a picture being read) holds the scene, it skips nothing.
const LONGEST_STEP: f32 = 0.05;

struct Scene {
    t: f32,
    last: Option<Instant>,
}

static STATE: Mutex<Option<Scene>> = Mutex::new(None);

fn state() -> std::sync::MutexGuard<'static, Option<Scene>> {
    STATE.lock().unwrap_or_else(|e| e.into_inner())
}

/// Black from the first frame, if the setup asked for it.
pub fn arm() -> bool {
    let asked = std::fs::remove_file(MARKER).is_ok();
    if asked {
        *state() = Some(Scene { t: 0.0, last: None });
    }
    asked
}

pub fn go() {
    if let Some(s) = state().as_mut() {
        s.last = Some(Instant::now());
    }
}

/// Without a video card there is no scene.
pub fn cancel() {
    *state() = None;
}

/// Seconds of the scene for the frame being drawn; `None` once it is over.
pub fn time() -> Option<f32> {
    let mut st = state();
    let s = st.as_mut()?;
    if let Some(last) = s.last {
        let now = Instant::now();
        s.t += now.duration_since(last).as_secs_f32().min(LONGEST_STEP);
        s.last = Some(now);
    }
    if s.t >= LENGTH {
        *st = None;
        return None;
    }
    Some(s.t)
}

pub fn is_active() -> bool {
    state().is_some()
}

/// The desktop under it is not to be seen yet.
pub fn covers_screen(t: f32) -> bool {
    t < 0.7
}
