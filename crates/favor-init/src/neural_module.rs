//! The neural module of a Snapdragon (its processor "cdsp"). The kernel asks for its firmware once, when the driver
//! starts: in the start menu of a phone or a tablet, which carries only what the menu itself needs. The module then
//! stays off for good, so it is started here, from the system, where the firmware is.

use std::fs;
use std::path::Path;

fn line(p: &Path) -> String {
    fs::read_to_string(p).map(|s| s.trim().to_string()).unwrap_or_default()
}

/// Starts the modules below `sys` that are off and whose firmware lies in one of `folders`; returns what they asked for.
fn start_in(sys: &Path, folders: &[String]) -> Vec<String> {
    let mut started = Vec::new();
    for e in fs::read_dir(sys).into_iter().flatten().flatten() {
        let at = e.path();
        if line(&at.join("name")) != "cdsp" || line(&at.join("state")) != "offline" {
            continue;
        }
        let firmware = line(&at.join("firmware"));
        let there = !firmware.is_empty() && folders.iter().any(|f| ["", ".zst", ".xz"].iter().any(|x| Path::new(&format!("{f}/{firmware}{x}")).is_file()));
        if there && fs::write(at.join("state"), "start").is_ok() {
            started.push(firmware);
        }
    }
    started
}

pub fn start() {
    std::thread::spawn(|| {
        let own = line(Path::new("/sys/module/firmware_class/parameters/path"));
        let folders: Vec<String> = [own, "/lib/firmware/updates".into(), "/lib/firmware".into()].into_iter().filter(|f| !f.is_empty()).collect();
        for f in start_in(Path::new("/sys/class/remoteproc"), &folders) {
            println!("[favor-init] Neural module: started with {f}");
        }
    });
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_a_stopped_neural_module_with_firmware_is_started() {
        let dir = std::env::temp_dir().join(format!("favor-neural-{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        let fw = dir.join("firmware");
        fs::create_dir_all(fw.join("qcom")).unwrap();
        fs::write(fw.join("qcom/cdsp.mbn.zst"), "x").unwrap();
        fs::write(fw.join("qcom/modem.mbn"), "x").unwrap();
        for (n, name, state, file) in [
            ("a", "cdsp", "offline", "qcom/cdsp.mbn"),
            ("b", "mpss", "offline", "qcom/modem.mbn"),
            ("c", "cdsp", "running", "qcom/cdsp.mbn"),
            ("d", "cdsp", "offline", "qcom/none.mbn"),
        ] {
            let at = dir.join("sys").join(n);
            fs::create_dir_all(&at).unwrap();
            fs::write(at.join("name"), format!("{name}\n")).unwrap();
            fs::write(at.join("state"), format!("{state}\n")).unwrap();
            fs::write(at.join("firmware"), format!("{file}\n")).unwrap();
        }
        let got = start_in(&dir.join("sys"), &[dir.join("none").display().to_string(), fw.display().to_string()]);
        assert_eq!(got, ["qcom/cdsp.mbn"]);
        let state = |n: &str| line(&dir.join("sys").join(n).join("state"));
        assert_eq!([state("a"), state("b"), state("c"), state("d")], ["start", "offline", "running", "offline"]);
        let _ = fs::remove_dir_all(&dir);
    }
}
