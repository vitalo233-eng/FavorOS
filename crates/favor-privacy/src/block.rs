//! Turning cameras and microphones off.
//!
//! A USB camera is taken away from its driver: it disappears for every program, also one that is
//! filming. A camera built in another way has no such switch, and the window says so.
//! Microphones are muted in the sound system and muted again whenever somebody undoes it; the
//! recording devices of the sound cards are closed for programs of the person.

use crate::devices::is_camera_node;
use crate::graph::Source;
use crate::{tidy, Device};
use std::collections::{BTreeSet, HashMap};
use std::os::unix::fs::{MetadataExt, PermissionsExt};
use std::path::{Path, PathBuf};

fn read(p: PathBuf) -> String {
    std::fs::read_to_string(p).map(|s| s.trim().to_string()).unwrap_or_default()
}

struct Part {
    path: PathBuf,
    device: PathBuf,
    on: bool,
}

/// The parts of USB devices that are of the class «video».
fn usb_parts(sys: &Path) -> Vec<Part> {
    let mut v: Vec<Part> = std::fs::read_dir(sys.join("bus/usb/devices"))
        .into_iter()
        .flatten()
        .flatten()
        .filter(|e| e.file_name().to_string_lossy().contains(':') && read(e.path().join("bInterfaceClass")).eq_ignore_ascii_case("0e"))
        .filter_map(|e| {
            let name = e.file_name().to_string_lossy().split(':').next()?.to_string();
            Some(Part { device: e.path().with_file_name(name), on: read(e.path().join("authorized")) != "0", path: e.path() })
        })
        .collect();
    v.sort_by(|a, b| a.path.cmp(&b.path));
    v
}

/// Turns the USB cameras off or on. Does nothing where nothing has to change.
pub fn switch_usb_cameras(sys: &Path, off: bool) -> Result<(), String> {
    let parts: Vec<Part> = usb_parts(sys).into_iter().filter(|p| p.on == off).collect();
    let put = |p: PathBuf, text: &str| std::fs::write(&p, text).map_err(|e| format!("{}: {e}", p.display()));
    let mut first = Ok(());
    for p in &parts {
        first = first.and(put(p.path.join("authorized"), if off { "0" } else { "1" }));
    }
    if !off {
        // The driver takes all parts at once, so it is called only when all are allowed again.
        for p in &parts {
            if !p.path.join("driver").exists() {
                let name = p.path.file_name().unwrap_or_default().to_string_lossy().into_owned();
                // It answers with an error for parts it takes along with the first.
                let _ = std::fs::write(sys.join("bus/usb/drivers_probe"), name);
            }
        }
    }
    first
}

/// All cameras by name. `known` keeps what the nodes are, to ask each only once.
pub fn cameras(sys: &Path, dev: &Path, known: &mut HashMap<(PathBuf, u64), bool>) -> Vec<Device> {
    let mut list: Vec<(PathBuf, Device)> = Vec::new();
    for p in usb_parts(sys) {
        match list.iter_mut().find(|(d, _)| *d == p.device) {
            Some((_, d)) => d.off |= !p.on,
            None => {
                let name = tidy(&read(p.device.join("product")));
                list.push((p.device, Device { name: if name.is_empty() { "USB".into() } else { name }, off: !p.on, can_switch: true }));
            }
        }
    }
    let mut out: Vec<Device> = list.into_iter().map(|(_, d)| d).collect();
    for node in crate::devices::video_nodes(dev) {
        let class = sys.join("class/video4linux").join(node.file_name().unwrap_or_default());
        // Without a device behind it a program made it; what that program does is its own business.
        let Ok(device) = std::fs::canonicalize(class.join("device")) else { continue };
        if device.join("bInterfaceClass").exists() {
            continue;
        }
        let Ok(m) = std::fs::metadata(&node) else { continue };
        if *known.entry((node.clone(), m.ino())).or_insert_with(|| is_camera_node(&node)) {
            let name = tidy(&read(class.join("name")));
            if !out.iter().any(|d| d.name == name) {
                out.push(Device { name, off: false, can_switch: false });
            }
        }
    }
    out
}

/// What to do with the microphones: `(id, mute)`. `ours` are those muted here, by node name: only
/// they are turned on again, what the person muted stays muted.
pub fn microphone_plan(sources: &[Source], off: bool, ours: &BTreeSet<String>) -> (Vec<(u64, bool)>, BTreeSet<String>) {
    let mut plan = Vec::new();
    let mut ours = ours.clone();
    for s in sources {
        if off && !s.muted {
            plan.push((s.id, true));
            ours.insert(s.node.clone());
        } else if !off && ours.remove(&s.node) && s.muted {
            plan.push((s.id, false));
        }
    }
    (plan, ours)
}

/// Closes the recording devices of the sound cards for all but the system, or opens them again.
pub fn close_capture_nodes(dev: &Path, off: bool, was: &mut HashMap<PathBuf, u32>) -> Result<(), String> {
    let mut first = Ok(());
    for node in crate::devices::capture_nodes(dev) {
        let Ok(m) = std::fs::metadata(&node) else { continue };
        let mode = m.mode() & 0o777;
        let want = if off {
            0o600
        } else {
            match was.remove(&node) {
                Some(m) => m,
                // Closed by a service that ended before it could open it again: as udev has it.
                None if mode == 0o600 && m.gid() != 0 => 0o660,
                None => continue,
            }
        };
        if mode == want {
            continue;
        }
        match std::fs::set_permissions(&node, std::fs::Permissions::from_mode(want)) {
            Ok(()) if off => {
                was.entry(node).or_insert(mode);
            }
            Ok(()) => {}
            Err(e) => first = first.and(Err(format!("{}: {e}", node.display()))),
        }
    }
    first
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::fs;

    fn usb(sys: &Path, name: &str, class: &str) {
        let p = sys.join("bus/usb/devices").join(name);
        fs::create_dir_all(&p).unwrap();
        fs::write(p.join("bInterfaceClass"), format!("{class}\n")).unwrap();
        fs::write(p.join("authorized"), "1\n").unwrap();
    }

    #[test]
    fn only_cameras_are_turned_off_and_back_on() {
        let d = tempfile::tempdir().unwrap();
        for (n, c) in [("1-2:1.0", "0e"), ("1-2:1.1", "0e"), ("1-2:1.2", "01"), ("1-3:1.0", "03")] {
            usb(d.path(), n, c);
        }
        fs::create_dir_all(d.path().join("bus/usb/devices/1-2")).unwrap();
        fs::write(d.path().join("bus/usb/devices/1-2/product"), "Webcam C920\n").unwrap();
        let at = |n: &str| fs::read_to_string(d.path().join("bus/usb/devices").join(n).join("authorized")).unwrap().trim().to_string();
        let none = d.path().join("dev");
        let list = |k: &mut _| cameras(d.path(), &none, k);
        let mut k = HashMap::new();
        assert_eq!(list(&mut k), [Device { name: "Webcam C920".into(), off: false, can_switch: true }]);
        switch_usb_cameras(d.path(), true).unwrap();
        assert_eq!([at("1-2:1.0"), at("1-2:1.1"), at("1-2:1.2"), at("1-3:1.0")], ["0", "0", "1", "1"]);
        assert!(list(&mut k)[0].off);
        switch_usb_cameras(d.path(), false).unwrap();
        assert_eq!([at("1-2:1.0"), at("1-2:1.1")], ["1", "1"]);
        // A probe for each part that has no driver yet.
        assert_eq!(fs::read_to_string(d.path().join("bus/usb/drivers_probe")).unwrap(), "1-2:1.1");
    }

    #[test]
    fn what_the_person_muted_stays_muted() {
        let s = |id, node: &str, muted| Source { id, node: node.into(), name: node.into(), muted };
        let (plan, ours) = microphone_plan(&[s(1, "usb", false), s(2, "built-in", true)], true, &BTreeSet::new());
        assert_eq!(plan, [(1, true)]);
        // Somebody unmuted it: muted again.
        assert_eq!(microphone_plan(&[s(1, "usb", false)], true, &ours).0, [(1, true)]);
        // Back on with the USB one unplugged: it is remembered until it returns.
        let (plan, ours) = microphone_plan(&[s(2, "built-in", true)], false, &ours);
        assert!(plan.is_empty() && ours.contains("usb"));
        let (plan, ours) = microphone_plan(&[s(7, "usb", true), s(2, "built-in", true)], false, &ours);
        assert_eq!(plan, [(7, false)]);
        assert!(ours.is_empty());
    }

    #[test]
    fn recording_devices_are_closed_and_opened_as_they_were() {
        let d = tempfile::tempdir().unwrap();
        let snd = d.path().join("snd");
        fs::create_dir(&snd).unwrap();
        for n in ["pcmC0D0c", "pcmC0D0p", "controlC0"] {
            fs::write(snd.join(n), "").unwrap();
            fs::set_permissions(snd.join(n), fs::Permissions::from_mode(0o640)).unwrap();
        }
        let mode = |n: &str| fs::metadata(snd.join(n)).unwrap().mode() & 0o777;
        let mut was = HashMap::new();
        close_capture_nodes(d.path(), true, &mut was).unwrap();
        close_capture_nodes(d.path(), true, &mut was).unwrap();
        assert_eq!([mode("pcmC0D0c"), mode("pcmC0D0p"), mode("controlC0")], [0o600, 0o640, 0o640]);
        close_capture_nodes(d.path(), false, &mut was).unwrap();
        assert_eq!(mode("pcmC0D0c"), 0o640);
        // The service was killed in between and knows nothing any more.
        if fs::metadata(d.path()).unwrap().gid() != 0 {
            close_capture_nodes(d.path(), true, &mut was).unwrap();
            close_capture_nodes(d.path(), false, &mut HashMap::new()).unwrap();
            assert_eq!(mode("pcmC0D0c"), 0o660);
        }
    }
}
