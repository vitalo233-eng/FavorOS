//! Sensors behind a processor of their own (Qualcomm SSC). It reads its settings through
//! hexagonrpcd; favor-sensors then offers the readings to programs. Everything particular to a
//! device is data: /usr/share/favoros/sensors/COMPATIBLE/ is laid out as hexagonrpcd wants it
//! (sensors/config, sensors/sns_reg.conf, socinfo) and has a file `hub`:
//!
//!   node=/dev/fastrpc-sdsp
//!   domain=sdsp
//!   registry=persist:sensors/registry/registry    partition and folder of the calibration
//!   program=/usr/libexec/piano/hexagonrpcd        another hexagonrpcd, which also serves /odm (sensors/odm)
//!                                                 and lets the processor write to our copy of the calibration
//!   mount=0,1,0,-1,0,0,0,0,1                      from the axes of the sensor to those of the screen

use std::fs;
use std::io;
use std::os::unix::fs::symlink;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};

const DATA: &str = "/usr/share/favoros/sensors";
const ROOT: &str = "/var/lib/favoros/sensors";
const RPC: &str = "/usr/libexec/hexagonrpc/hexagonrpcd";

#[derive(Debug, PartialEq)]
pub struct Hub {
    pub node: String,
    domain: String,
    registry: Option<(String, String)>,
    program: Option<String>,
    pub mount: Option<String>,
}

fn parse(text: &str) -> Option<Hub> {
    let get = |key: &str| text.lines().find_map(|l| l.trim().strip_prefix(key)?.strip_prefix('=')).map(str::to_string);
    let registry = get("registry").and_then(|r| r.split_once(':').map(|(p, d)| (p.to_string(), d.to_string())));
    Some(Hub { node: get("node")?, domain: get("domain")?, registry, program: get("program"), mount: get("mount") })
}

/// The folder in `data` named as one of the board's names.
fn folder(data: &Path, compatible: &[u8]) -> Option<PathBuf> {
    compatible
        .split(|&b| b == 0)
        .filter_map(|n| std::str::from_utf8(n).ok())
        .filter(|n| !n.is_empty() && !n.contains('/') && !n.starts_with('.'))
        .map(|n| data.join(n))
        .find(|d| d.join("hub").is_file())
}

fn run(program: &str, args: &[&str]) -> io::Result<()> {
    let status = Command::new(program).args(args).stdin(Stdio::null()).status()?;
    if status.success() { Ok(()) } else { Err(io::Error::other(format!("{program}: {status}"))) }
}

/// Takes the calibration out of the maker's partition.
fn copy_registry(partition: &str, from: &str, to: &Path) -> io::Result<()> {
    crate::maker_partition::with(partition, |files| {
        let part = to.with_extension("part");
        let _ = fs::remove_dir_all(&part);
        run("cp", &["-r", &files.join(from).to_string_lossy(), &part.to_string_lossy()])?;
        fs::rename(&part, to)
    })
}

/// Lays out what the processor will ask for; the calibration comes from the partition of the maker.
pub fn prepare(data: &Path, hub: &Hub) -> io::Result<()> {
    let own = Path::new(ROOT);
    fs::create_dir_all(own.join("sensors"))?;
    for name in ["dsp", "socinfo", "sensors/config", "sensors/sns_reg.conf", "sensors/odm", "sensors/vendor"] {
        let (from, to) = (data.join(name), own.join(name));
        let _ = fs::remove_file(&to);
        if from.exists() {
            symlink(from, to)?;
        }
    }
    let registry = own.join("sensors/registry");
    if let (false, Some((partition, from))) = (registry.is_dir(), &hub.registry) {
        copy_registry(partition, from, &registry)?;
    }
    Ok(())
}

fn command(rpc: &str, hub: &Hub) -> String {
    let writable = if hub.program.is_some() { format!(" -w {ROOT}/sensors/registry") } else { String::new() };
    format!("{rpc} -f {} -d {} -s -R {ROOT}{writable}", hub.node, hub.domain)
}

impl Hub {
    fn rpc(&self) -> &str {
        self.program.as_deref().unwrap_or(RPC)
    }

    /// The program that hands the processor its settings, for a shell.
    pub fn command(&self) -> String {
        command(self.rpc(), self)
    }
}

/// The folder with the settings for this board and its hub, if it has such a processor and the
/// program for it is here.
pub fn of_this_device() -> Option<(PathBuf, Hub)> {
    let data = folder(Path::new(DATA), &fs::read("/proc/device-tree/compatible").unwrap_or_default())?;
    let hub = parse(&fs::read_to_string(data.join("hub")).ok()?)?;
    Path::new(hub.rpc()).is_file().then_some((data, hub))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_hub_file_is_read() {
        let hub = parse("node=/dev/fastrpc-sdsp\ndomain=sdsp\nregistry=persist:sensors/registry\n").unwrap();
        assert_eq!((hub.node.as_str(), hub.domain.as_str()), ("/dev/fastrpc-sdsp", "sdsp"));
        assert_eq!(hub.registry, Some(("persist".into(), "sensors/registry".into())));
        assert_eq!(parse("node=/dev/x\ndomain=adsp").unwrap().registry, None);
        assert_eq!(parse("domain=adsp"), None);
        assert!(!command(RPC, &hub).contains(" -w "));
        let hub = parse("node=/dev/x\ndomain=adsp\nprogram=/usr/libexec/x\nmount=0,1,0,-1,0,0,0,0,1").unwrap();
        assert_eq!(hub.mount.as_deref(), Some("0,1,0,-1,0,0,0,0,1"));
        assert_eq!(command("/usr/libexec/x", &hub), format!("/usr/libexec/x -f /dev/x -d adsp -s -R {ROOT} -w {ROOT}/sensors/registry"));
    }

    #[test]
    fn the_board_is_found_by_any_of_its_names() {
        let dir = std::env::temp_dir().join(format!("favor-hub-{}", std::process::id()));
        fs::create_dir_all(dir.join("maker,board")).unwrap();
        fs::write(dir.join("maker,board/hub"), "").unwrap();
        assert_eq!(folder(&dir, b"maker,variant\0maker,board\0chip\0"), Some(dir.join("maker,board")));
        assert_eq!(folder(&dir, b"maker,other\0..\0"), None);
        assert_eq!(folder(&dir, b""), None);
        fs::remove_dir_all(dir).unwrap();
    }
}
