//! Opens the file systems of drives under `/run/media`: for Files, Settings → Disks and the move
//! from another computer. Needs root.

use std::io::Write;
use std::os::unix::fs::DirBuilderExt;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Trouble {
    /// FileVault encrypts it: a password is needed.
    Locked,
    WrongPassword,
    Failed(String),
}

impl std::fmt::Display for Trouble {
    fn fmt(&self, f: &mut std::fmt::Formatter) -> std::fmt::Result {
        match self {
            Trouble::Locked => f.write_str(&favor_config::tr!("Диск {} заблокирован", "The {} disk is locked", "Диск {} заблоковано", "Mac")),
            Trouble::WrongPassword => f.write_str(&favor_config::tr!("Неверный пароль. Попробуйте ещё раз.", "Wrong password. Try again.", "Неправильний пароль. Спробуйте ще раз.")),
            Trouble::Failed(e) => f.write_str(e),
        }
    }
}

/// A volume of an APFS container.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Volume {
    pub number: usize,
    pub name: String,
    pub locked: bool,
}

/// From `fsapfsinfo`.
pub fn volumes(info: &str) -> Vec<Volume> {
    let mut out: Vec<Volume> = Vec::new();
    for l in info.lines() {
        if let Some(n) = l.strip_prefix("Volume: ").and_then(|r| r.split(' ').next()?.parse().ok()) {
            out.push(Volume { number: n, name: String::new(), locked: false });
        } else if let Some(v) = out.last_mut() {
            let l = l.trim();
            if l == "Is locked" {
                v.locked = true;
            } else if let Some(n) = l.strip_prefix("Name").and_then(|r| r.trim_start().strip_prefix(':')) {
                v.name = n.trim().to_string();
            }
        }
    }
    out
}

/// Volumes macOS keeps for its own start. Their names are the same in every language.
fn for_the_system(name: &str) -> bool {
    ["Preboot", "Recovery", "VM", "Update", "xART", "Hardware", "iSCPreboot"].contains(&name)
}

/// Somebody's home folder is on this volume: `/Users` of the system volume itself is empty.
fn has_people(root: &Path) -> bool {
    std::fs::read_dir(root.join("Users")).into_iter().flatten().flatten().any(|e| e.path().join("Library").is_dir())
}

fn run(c: &mut Command) -> Result<String, String> {
    let out = c.stdin(Stdio::null()).output().map_err(|e| e.to_string())?;
    if out.status.success() {
        return Ok(String::from_utf8_lossy(&out.stdout).into_owned());
    }
    let e = String::from_utf8_lossy(&out.stderr).trim().to_string();
    Err(if e.is_empty() { "mount failed".into() } else { e })
}

pub fn fs_type(dev: &Path) -> String {
    run(Command::new("blkid").args(["-o", "value", "-s", "TYPE"]).arg(dev)).map(|t| t.trim().to_string()).unwrap_or_default()
}

/// Mounts `dev` at `target` the way every drive is mounted here: no set-uid programs or device
/// nodes from a drive someone brings, and the type blkid sees named, since left to guess mount
/// tries every file system in turn and fails on a partition that still carries an older file
/// system's signature. `password`: for a Mac disk encrypted by FileVault.
pub fn mount_at(dev: &Path, target: &Path, read_only: bool, password: Option<&str>) -> Result<(), Trouble> {
    let kind = fs_type(dev);
    if kind == "apfs" {
        return mount_apfs(dev, target, password);
    }
    let kind = if kind == "ntfs" { "ntfs3".to_string() } else { kind };
    let mount = |options: &str| {
        let mut c = Command::new("mount");
        c.args(["-o", options]);
        if !kind.is_empty() && kind.chars().all(|c| c.is_ascii_alphanumeric() || c == '_') {
            c.args(["-t", &kind]);
        }
        run(c.arg(dev).arg(target)).map(|_| ())
    };
    let first = mount(if read_only { "ro,nosuid,nodev" } else { "nosuid,nodev" });
    if first.is_err() && !read_only && kind == "ntfs3" {
        // Windows that was hibernated or not shut down (Fast Startup) leaves the volume marked:
        // it can still be read safely.
        return mount("ro,nosuid,nodev").or(first).map_err(Trouble::Failed);
    }
    first.map_err(Trouble::Failed)
}

/// Opens the volume with people's folders, or the first one that is not for the system. It can
/// only be read.
fn mount_apfs(dev: &Path, target: &Path, password: Option<&str>) -> Result<(), Trouble> {
    let info = run(Command::new("fsapfsinfo").arg(dev)).map_err(Trouble::Failed)?;
    let all: Vec<Volume> = volumes(&info).into_iter().filter(|v| !for_the_system(&v.name)).collect();
    let one = |v: &Volume| -> Result<(), String> {
        let mut c = Command::new("fsapfsmount");
        c.arg("-f").arg(v.number.to_string());
        // The name of the device lets `lsblk` and `umount` know what is mounted here.
        c.args(["-X", &format!("allow_other,ro,nosuid,nodev,fsname={}", dev.display())]);
        let secret = password.filter(|_| v.locked);
        if secret.is_some() {
            c.args(["-p", "-"]);
        }
        // It stays running as the file system, so its output is not waited for.
        let mut child = c.arg(dev).arg(target).stdin(Stdio::piped()).stdout(Stdio::null()).stderr(Stdio::null()).spawn().map_err(|e| e.to_string())?;
        if let (Some(p), Some(mut i)) = (secret, child.stdin.take()) {
            let _ = writeln!(i, "{p}");
        }
        match child.wait() {
            Ok(s) if s.success() => Ok(()),
            _ => Err("fsapfsmount".into()),
        }
    };
    let close = || {
        let _ = run(Command::new("umount").arg(target));
    };
    let open: Vec<&Volume> = all.iter().filter(|v| !v.locked || password.is_some()).collect();
    let mut first = None;
    let mut refused = false;
    for v in &open {
        match one(v) {
            Ok(()) if has_people(target) => return Ok(()),
            Ok(()) => {
                first = first.or(Some(*v));
                close();
            }
            Err(_) => refused |= v.locked,
        }
    }
    if refused {
        return Err(Trouble::WrongPassword);
    }
    // The people of this Mac are on a volume that is still locked.
    if password.is_none() && all.iter().any(|v| v.locked) {
        return Err(Trouble::Locked);
    }
    match first {
        Some(v) => one(v).map_err(Trouble::Failed),
        None => Err(Trouble::Failed("APFS".into())),
    }
}

/// The folder in `/run/media` for a drive: its label, else the name of the device.
fn folder(label: &str, name: &str) -> String {
    let safe: String = label.chars().map(|c| if c.is_alphanumeric() || matches!(c, '-' | '_' | '.') { c } else { '_' }).collect();
    // "." or ".." would mount over /run/media itself or /run.
    if safe.trim_matches('.').is_empty() {
        name.to_string()
    } else {
        safe
    }
}

/// Mounts a drive under `/run/media/<label>`.
pub fn mount(dev: &Path, label: &str, read_only: bool, password: Option<&str>) -> Result<PathBuf, Trouble> {
    let name = dev.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_else(|| "disk".into());
    let target = Path::new("/run/media").join(folder(label, &name));
    std::fs::DirBuilder::new().recursive(true).mode(0o755).create(&target).map_err(|e| Trouble::Failed(e.to_string()))?;
    mount_at(dev, &target, read_only, password)?;
    Ok(target)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn volumes_of_a_mac() {
        let text = "fsapfsinfo 20261030\n\nContainer information:\n\tIdentifier\t\t\t: 076b\n\tNumber of volumes\t\t: 3\n\n\
                    Volume: 1 information:\n\tIdentifier\t\t\t: b6a7\n\tName\t\t\t\t: Macintosh HD: work\n\tNumber of snapshots\t\t: 0\n\n\
                    Volume: 2 information:\n\tName\t\t\t\t: Macintosh HD — данные\n\n\tIs locked\n\tNumber of snapshots\t\t: 0\n\n\
                    Volume: 3 information:\n\tName\t\t\t\t: Preboot\n";
        let v = volumes(text);
        assert_eq!(v.len(), 3);
        assert_eq!(v[0], Volume { number: 1, name: "Macintosh HD: work".into(), locked: false });
        assert_eq!(v[1], Volume { number: 2, name: "Macintosh HD — данные".into(), locked: true });
        assert!(for_the_system(&v[2].name));
        assert!(volumes("nonsense").is_empty());
    }

    #[test]
    fn a_label_cannot_leave_the_folder_of_drives() {
        assert_eq!(folder("..", "sdb1"), "sdb1");
        assert_eq!(folder("My disk/x", "sdb1"), "My_disk_x");
        assert_eq!(folder("", "sdb1"), "sdb1");
        assert_eq!(folder("Диск", "sdb1"), "Диск");
    }

    #[test]
    fn people_are_told_from_an_empty_folder() {
        let d = tempfile::tempdir().unwrap();
        std::fs::create_dir_all(d.path().join("Users/Shared")).unwrap();
        assert!(!has_people(d.path()));
        std::fs::create_dir_all(d.path().join("Users/anna/Library")).unwrap();
        assert!(has_people(d.path()));
    }

    /// Needs root, FUSE and a Mac disk: APFS_IMAGE, and APFS_PASSWORD when it is locked.
    #[test]
    #[ignore]
    fn a_disk_of_a_mac_opens() {
        let dev = std::path::PathBuf::from(std::env::var_os("APFS_IMAGE").expect("APFS_IMAGE"));
        let d = tempfile::tempdir().unwrap();
        let password = std::env::var("APFS_PASSWORD").ok();
        if password.is_some() {
            assert_eq!(mount_at(&dev, d.path(), true, None), Err(Trouble::Locked));
            assert_eq!(mount_at(&dev, d.path(), true, Some("not this one")), Err(Trouble::WrongPassword));
        }
        assert_eq!(mount_at(&dev, d.path(), true, password.as_deref()), Ok(()));
        let names: Vec<_> = std::fs::read_dir(d.path()).unwrap().flatten().map(|e| e.file_name()).collect();
        assert!(!names.is_empty());
        assert!(run(Command::new("umount").arg(d.path())).is_ok());
    }
}
