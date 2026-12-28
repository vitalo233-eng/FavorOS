//! A small partition where the maker of a phone or tablet keeps what belongs to this very unit
//! (`persist`: calibration, addresses). It is only read: from a copy in memory, for ext4 writes to
//! its disk even when it is mounted for reading.

use std::fs::{self, File};
use std::io::{self, Read};
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};

/// Anything larger is not such a partition.
const MAX: u64 = 256 << 20;

/// The device of the partition with this name.
pub fn named(name: &str) -> Option<PathBuf> {
    let line = format!("PARTNAME={name}");
    fs::read_dir("/sys/class/block").ok()?.flatten().find_map(|e| {
        let is = fs::read_to_string(e.path().join("uevent")).is_ok_and(|t| t.lines().any(|l| l == line));
        is.then(|| Path::new("/dev").join(e.file_name()))
    })
}

fn run(program: &str, args: &[&str]) -> io::Result<()> {
    let status = Command::new(program).args(args).stdin(Stdio::null()).status()?;
    if status.success() { Ok(()) } else { Err(io::Error::other(format!("{program}: {status}"))) }
}

/// `read` gets the folder with the files of the partition.
pub fn with<T>(name: &str, read: impl FnOnce(&Path) -> io::Result<T>) -> io::Result<T> {
    let dev = named(name).ok_or(io::ErrorKind::NotFound)?;
    let (image, mount) = (format!("/run/favor-{name}-{}.img", std::process::id()), format!("/run/favor-{name}-{}", std::process::id()));
    let done = (|| {
        let size = io::copy(&mut File::open(&dev)?.take(MAX + 1), &mut favor_file(&image)?)?;
        if size > MAX {
            return Err(io::Error::other("the partition is too large"));
        }
        fs::create_dir_all(&mount)?;
        run("mount", &["-t", "ext4", "-o", "loop,ro,noload,nodev,nosuid,noexec", &image, &mount])?;
        let r = read(Path::new(&mount));
        let _ = run("umount", &[&mount]);
        r
    })();
    let _ = fs::remove_file(&image);
    let _ = fs::remove_dir(&mount);
    done
}

fn favor_file(path: &str) -> io::Result<File> {
    use std::os::unix::fs::OpenOptionsExt;
    let _ = fs::remove_file(path);
    fs::OpenOptions::new().write(true).create_new(true).mode(0o600).open(path)
}
