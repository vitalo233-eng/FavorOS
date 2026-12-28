//! The light beside the back camera, as the kernel shows it among the lamps of the device.
//! The rule `71-favoros-camera-light.rules` lets people of the group `video` switch it.

use std::os::unix::process::CommandExt;
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};

pub struct Lamp {
    knob: PathBuf,
    most: u32,
    now: u32,
    /// How it shone before the camera lit it: a person may use it as a flashlight.
    before: Option<u32>,
    guard: Option<Guard>,
}

/// Puts the lamp out when this program ends without doing so, however it ends: a shell of its own
/// waits for the other end of a pipe to close.
struct Guard(Child);

impl Guard {
    fn stand(knob: &Path, was: u32) -> Option<Self> {
        Command::new("/bin/sh")
            .args(["-c", "read -r _; echo \"$1\" > \"$2\"", "camera-lamp"])
            .arg(was.to_string())
            .arg(knob)
            .stdin(Stdio::piped())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            // What ends the camera from a terminal does not end this one.
            .process_group(0)
            .spawn()
            .ok()
            .map(Self)
    }
}

impl Drop for Guard {
    fn drop(&mut self) {
        let _ = self.0.kill();
        let _ = self.0.wait();
    }
}

fn find(leds: &Path) -> Option<(PathBuf, u32)> {
    let mut all: Vec<PathBuf> = std::fs::read_dir(leds).ok()?.flatten().map(|e| e.path()).collect();
    all.sort();
    let of = |what: &str| all.iter().find(|p| p.file_name().is_some_and(|n| n.to_string_lossy().rsplit(':').next().is_some_and(|f| f.starts_with(what)))).cloned();
    let p = of("torch").or_else(|| of("flash"))?;
    let most = std::fs::read_to_string(p.join("max_brightness")).ok()?.trim().parse().ok()?;
    Some((p.join("brightness"), most))
}

impl Lamp {
    /// The lamp, if there is one and this person may switch it.
    pub fn find() -> Option<Self> {
        let (knob, most) = find(Path::new("/sys/class/leds"))?;
        std::fs::OpenOptions::new().write(true).open(&knob).ok()?;
        Some(Self { knob, most, now: 0, before: None, guard: None })
    }

    pub fn shine(&mut self, part: f32) {
        let v = (self.most as f32 * part.clamp(0.0, 1.0)).round() as u32;
        if v == self.now {
            return;
        }
        let was = *self.before.get_or_insert_with(|| std::fs::read_to_string(&self.knob).ok().and_then(|b| b.trim().parse().ok()).unwrap_or(0));
        if self.guard.is_none() {
            self.guard = Guard::stand(&self.knob, was);
        }
        // Done with it: as it was found.
        if std::fs::write(&self.knob, if v == 0 { was } else { v }.to_string()).is_ok() {
            self.now = v;
            if v == 0 {
                self.before = None;
                self.guard = None;
            }
        }
    }
}

impl Drop for Lamp {
    fn drop(&mut self) {
        self.shine(0.0);
    }
}

#[cfg(test)]
mod tests {
    #[test]
    fn a_flashlight_that_was_on_stays_on() {
        let d = tempfile::tempdir().unwrap();
        let knob = d.path().join("brightness");
        let lamp = || super::Lamp { knob: knob.clone(), most: 200, now: 0, before: None, guard: None };
        let now = || std::fs::read_to_string(&knob).unwrap().trim().to_string();
        std::fs::write(&knob, "128\n").unwrap();
        // A camera that never lights it leaves it alone.
        lamp().shine(0.0);
        assert_eq!(now(), "128");
        let mut l = lamp();
        l.shine(1.0);
        assert_eq!(now(), "200");
        l.shine(0.4);
        assert_eq!(now(), "80");
        l.shine(0.0);
        assert_eq!(now(), "128");
        // Switched off by hand between two photos, and the camera closed while it shines.
        std::fs::write(&knob, "0").unwrap();
        l.shine(1.0);
        drop(l);
        assert_eq!(now(), "0");
    }

    #[test]
    fn a_camera_that_dies_leaves_no_light() {
        let d = tempfile::tempdir().unwrap();
        let knob = d.path().join("brightness");
        std::fs::write(&knob, "200").unwrap();
        let mut g = super::Guard::stand(&knob, 0).unwrap();
        std::thread::sleep(std::time::Duration::from_millis(100));
        assert_eq!(std::fs::read_to_string(&knob).unwrap(), "200");
        // The kernel closes the pipe of a dead program just so.
        drop(g.0.stdin.take());
        g.0.wait().unwrap();
        assert_eq!(std::fs::read_to_string(&knob).unwrap().trim(), "0");
    }

    #[test]
    fn the_lamp_is_known_by_what_it_is_for() {
        let d = tempfile::tempdir().unwrap();
        for n in ["mmc0::", "aw22127:rgb:indicator", "white:flash"] {
            std::fs::create_dir(d.path().join(n)).unwrap();
            std::fs::write(d.path().join(n).join("max_brightness"), "255\n").unwrap();
        }
        assert_eq!(super::find(d.path()), Some((d.path().join("white:flash/brightness"), 255)));
        std::fs::remove_dir_all(d.path().join("white:flash")).unwrap();
        assert_eq!(super::find(d.path()), None);
    }
}
