//! The factory partitions of an Android device (odm, vendor, …) inside its `super` partition, to
//! read the settings of this very model from them. Nothing is written, and Android need not run.
//!
//! The layout is that of AOSP's liblp: sizes in little endian, extents in sectors of 512 bytes.

use std::fs::{self, File};
use std::io::{self, Read, Seek, SeekFrom};
use std::path::Path;
use std::process::{Command, Stdio};

const GEOMETRY: u64 = 4096;
const METADATA: u64 = 3 * 4096;
const GEOMETRY_MAGIC: u32 = 0x616c_4467;
const HEADER_MAGIC: u32 = 0x414c_5030;
const LINEAR: u32 = 0;
/// More than any device has; a damaged table must not ask for more memory.
const TABLES_MAX: usize = 1 << 20;

fn u32_at(b: &[u8], at: usize) -> Option<u32> {
    Some(u32::from_le_bytes(b.get(at..at + 4)?.try_into().ok()?))
}

fn u64_at(b: &[u8], at: usize) -> Option<u64> {
    Some(u64::from_le_bytes(b.get(at..at + 8)?.try_into().ok()?))
}

/// Where the partition begins and how long its first piece is, in bytes. An update of Android may
/// have added pieces: they lie elsewhere, and the files of the factory are in the first one.
fn first_piece(metadata: &[u8], name: &str) -> Option<(u64, u64)> {
    if u32_at(metadata, 0)? != HEADER_MAGIC {
        return None;
    }
    let tables = metadata.get(u32_at(metadata, 8)? as usize..)?;
    let table = |i: usize| Some((u32_at(metadata, 80 + 12 * i)? as usize, u32_at(metadata, 84 + 12 * i)? as usize, u32_at(metadata, 88 + 12 * i)? as usize));
    let ((partitions, count, size), (extents, extent_count, extent_size)) = (table(0)?, table(1)?);
    let entry = (0..count.min(1024))
        .filter_map(|i| tables.get(partitions + i * size..))
        .find(|e| e.get(..36).is_some_and(|n| n.split(|&c| c == 0).next() == Some(name.as_bytes())))?;
    let (first, pieces) = (u32_at(entry, 40)? as usize, u32_at(entry, 44)?);
    if pieces == 0 || first >= extent_count {
        return None;
    }
    let e = tables.get(extents + first * extent_size..)?;
    (u32_at(e, 8)? == LINEAR && u32_at(e, 20)? == 0).then_some(())?;
    Some((u64_at(e, 12)?.checked_mul(512)?, u64_at(e, 0)?.checked_mul(512)?))
}

fn find(disk: &mut (impl Read + Seek), name: &str, slot: usize) -> io::Result<(u64, u64)> {
    let bad = |m: &str| io::Error::new(io::ErrorKind::InvalidData, m.to_string());
    let mut geometry = [0u8; 52];
    disk.seek(SeekFrom::Start(GEOMETRY))?;
    disk.read_exact(&mut geometry)?;
    let (max, slots) = (u32_at(&geometry, 40).unwrap_or(0) as usize, u32_at(&geometry, 44).unwrap_or(0) as usize);
    if u32_at(&geometry, 0) != Some(GEOMETRY_MAGIC) || max == 0 || max > TABLES_MAX || slot >= slots {
        return Err(bad("no Android partition table"));
    }
    let mut metadata = vec![0; max];
    disk.seek(SeekFrom::Start(METADATA + (slot * max) as u64))?;
    disk.read_exact(&mut metadata)?;
    first_piece(&metadata, name).ok_or_else(|| bad("no such factory partition"))
}

fn run(program: &str, args: &[&str]) -> io::Result<String> {
    let out = Command::new(program).args(args).stdin(Stdio::null()).output()?;
    if out.status.success() {
        Ok(String::from_utf8_lossy(&out.stdout).trim().to_string())
    } else {
        Err(io::Error::other(format!("{program}: {}", String::from_utf8_lossy(&out.stderr).trim())))
    }
}

/// `read` gets the folder where the factory partition `name` (without its slot) is open for reading.
/// The slot in use comes first; the other one serves where it is empty.
pub fn with_partition<T>(super_dev: &Path, name: &str, mut read: impl FnMut(&Path) -> io::Result<T>) -> io::Result<T> {
    let cmdline = fs::read_to_string("/proc/cmdline").unwrap_or_default() + &fs::read_to_string("/proc/bootconfig").unwrap_or_default();
    let b_first = cmdline.contains("slot_suffix=_b") || cmdline.contains("slot_suffix = \"_b\"");
    let mut last = io::Error::from(io::ErrorKind::NotFound);
    for (slot, suffix) in if b_first { [(1, "_b"), (0, "_a")] } else { [(0, "_a"), (1, "_b")] } {
        let at = match find(&mut File::open(super_dev)?, &format!("{name}{suffix}"), slot) {
            Ok(at) => at,
            Err(e) => {
                last = e;
                continue;
            }
        };
        match open_piece(super_dev, at, &mut read) {
            Ok(v) => return Ok(v),
            Err(e) => last = e,
        }
    }
    Err(last)
}

fn open_piece<T>(dev: &Path, (start, len): (u64, u64), read: &mut impl FnMut(&Path) -> io::Result<T>) -> io::Result<T> {
    let mount = format!("/run/favor-factory-{}", std::process::id());
    fs::create_dir_all(&mount)?;
    let _ = run("modprobe", &["erofs"]);
    let (start, len, dev) = (start.to_string(), len.to_string(), dev.to_string_lossy());
    let done = run("losetup", &["--find", "--show", "--read-only", "--offset", &start, "--sizelimit", &len, &dev]).and_then(|lp| {
        // Not ext4: it writes to its disk even when it is mounted for reading.
        let done = run("mount", &["-t", "erofs", "-o", "ro,nodev,nosuid,noexec", &lp, &mount]).and_then(|_| {
            let r = read(Path::new(&mount));
            let _ = run("umount", &[&mount]);
            r
        });
        let _ = run("losetup", &["--detach", &lp]);
        done
    });
    let _ = fs::remove_dir(&mount);
    done
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Two partitions, the second of two pieces, as liblp lays them out.
    fn disk() -> Vec<u8> {
        let mut meta = vec![0u8; 4096];
        let put = |b: &mut Vec<u8>, at: usize, v: &[u8]| b[at..at + v.len()].copy_from_slice(v);
        put(&mut meta, 0, &HEADER_MAGIC.to_le_bytes());
        put(&mut meta, 8, &256u32.to_le_bytes());
        for (i, v) in [0u32, 2, 52, 104, 3, 24].iter().enumerate() {
            put(&mut meta, 80 + 4 * i, &v.to_le_bytes());
        }
        for (i, (name, first, n)) in [("vendor_a", 0u32, 1u32), ("odm_a", 1, 2)].iter().enumerate() {
            let e = 256 + 52 * i;
            put(&mut meta, e, name.as_bytes());
            put(&mut meta, e + 40, &first.to_le_bytes());
            put(&mut meta, e + 44, &n.to_le_bytes());
        }
        for (i, (sectors, at)) in [(8u64, 2048u64), (16, 4096), (2, 9000)].iter().enumerate() {
            let e = 256 + 104 + 24 * i;
            put(&mut meta, e, &sectors.to_le_bytes());
            put(&mut meta, e + 12, &at.to_le_bytes());
        }
        let mut disk = vec![0u8; METADATA as usize];
        put(&mut disk, GEOMETRY as usize, &GEOMETRY_MAGIC.to_le_bytes());
        put(&mut disk, GEOMETRY as usize + 40, &4096u32.to_le_bytes());
        put(&mut disk, GEOMETRY as usize + 44, &1u32.to_le_bytes());
        disk.extend(meta);
        disk
    }

    #[test]
    fn a_factory_partition_is_found() {
        let mut d = io::Cursor::new(disk());
        assert_eq!(find(&mut d, "odm_a", 0).unwrap(), (4096 * 512, 16 * 512));
        assert_eq!(find(&mut d, "vendor_a", 0).unwrap(), (2048 * 512, 8 * 512));
        assert!(find(&mut d, "odm", 0).is_err());
        assert!(find(&mut d, "odm_a", 1).is_err());
        assert!(find(&mut io::Cursor::new(vec![0; 65536]), "odm_a", 0).is_err());
        assert!(find(&mut io::Cursor::new(vec![0; 10]), "odm_a", 0).is_err());
    }
}
