//! Sensors behind a processor of their own (favor_sys::sensor_hub): keeps the two programs running
//! that feed it and offer its readings.

use std::fs::{self, OpenOptions};
use std::path::Path;
use std::process::{Command, Stdio};
use std::time::Duration;

use favor_sys::sensor_hub::{of_this_device, prepare};

const READER: &str = "/usr/bin/favor-sensors";

/// Runs `program` for ever, its words go to /var/log/services.
pub fn keep(name: &str, program: &str, args: &[&str]) {
    loop {
        let mut cmd = Command::new(program);
        cmd.args(args).stdin(Stdio::null());
        let _ = fs::create_dir_all("/var/log/services");
        let log = OpenOptions::new().create(true).write(true).truncate(true).open(format!("/var/log/services/{name}.log"));
        match log.and_then(|f| Ok((f.try_clone()?, f))) {
            Ok((a, b)) => cmd.stdout(a).stderr(b),
            Err(_) => cmd.stdout(Stdio::null()).stderr(Stdio::null()),
        };
        let _ = cmd.status();
        std::thread::sleep(Duration::from_secs(3));
    }
}

/// Starts the sensors if this board has such a processor; false when it has not.
pub fn start() -> bool {
    let Some((data, hub)) = of_this_device().filter(|_| Path::new(READER).is_file()) else { return false };
    std::thread::spawn(move || {
        if let Err(e) = prepare(&data, &hub) {
            println!("[favor-init] Sensors: calibration not read: {e}");
        }
        for _ in 0..240 {
            if Path::new(&hub.node).exists() {
                break;
            }
            std::thread::sleep(Duration::from_millis(500));
        }
        if !Path::new(&hub.node).exists() {
            println!("[favor-init] Sensors: no {}", hub.node);
            return;
        }
        let mount = hub.mount.clone().map(|m| format!("--mount={m}"));
        std::thread::spawn(move || keep("favor-sensors", READER, &mount.iter().map(String::as_str).collect::<Vec<_>>()));
        // It repeats every refused write to its log: silent.
        keep("hexagonrpcd", "/bin/sh", &["-c", &format!("exec {} >/dev/null 2>&1", hub.command())]);
    });
    true
}
