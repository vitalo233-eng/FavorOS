//! The kernel of tablets that start it from an Android boot partition.
//!
//! A PC keeps the kernel on the EFI partition, where favor-init replaces the file. Here it is the
//! kernel field of the Android boot image in `boot_a`, and a kernel that does not start leaves the
//! tablet without a system. So the image carries the kernel of the board, and it is put in place
//! with a way back:
//!
//! * the running kernel is kept beside (`linux-good.img`), and the new one is noted as on trial;
//! * the initial system inside the kernel counts its starts; when none of them is confirmed, it
//!   puts the kept image back by itself;
//! * a desktop that stays up confirms the kernel.
//!
//! The record and the counting are those of <https://github.com/joonhoekim/tb323fu-linux> (MIT),
//! so other systems on the same tablet agree with FavorOS on which kernel is good.

use std::fs::{self, File, OpenOptions};
use std::io::{Read, Write};
use std::os::fd::AsRawFd;
use std::os::unix::fs::FileExt;
use std::path::{Path, PathBuf};

use crate::updater::{sha256_bytes, sha256_file};

/// The only partition ever written: the other slot holds the way back to Android.
const PARTITION: &str = "boot_a";
const PAGE: usize = 4096;
const FOOTER: usize = 64;
/// Starts without a desktop before the initial system goes back to the kept kernel.
const TRIES: &str = "3";
const MIN_BATTERY: u8 = 30;

/// The kernel for this board in the system image (`usr/share/favoros/boot/boards/NAME/kernel.json`).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Offer {
    /// gzip of the arm64 `Image`, beside the description.
    pub file: PathBuf,
    pub sha256: String,
    /// What `/proc/version` says when it runs.
    pub version: String,
    /// Where the record is kept: the first of these partitions the tablet has (see [`roots`]),
    /// and the folder on it.
    pub state_partitions: Vec<String>,
    pub state_dir: String,
}

/// The kernel meant for a board with these `compatible` names.
pub fn offer(boards: &Path, compatible: &[String]) -> Option<Offer> {
    let mut dirs: Vec<PathBuf> = fs::read_dir(boards).ok()?.flatten().map(|e| e.path()).collect();
    dirs.sort();
    dirs.into_iter().find_map(|dir| {
        let v: serde_json::Value = serde_json::from_slice(&fs::read(dir.join("kernel.json")).ok()?).ok()?;
        let text = |k: &str| v[k].as_str().filter(|s| !s.is_empty()).map(String::from);
        if !compatible.contains(&text("compatible")?) {
            return None;
        }
        Some(Offer {
            file: dir.join("Image.gz"),
            sha256: text("sha256")?,
            version: text("version")?,
            state_partitions: v["state_partitions"].as_array()?.iter().filter_map(|p| p.as_str().map(String::from)).collect(),
            state_dir: text("state_dir")?,
        })
    })
}

/// `key=value` lines shared with the initial system; keys unknown here stay as they are.
#[derive(Debug, Default, Clone, PartialEq, Eq)]
struct Record(Vec<(String, String)>);

impl Record {
    fn parse(text: &str) -> Self {
        Self(text.lines().filter_map(|l| l.split_once('=')).map(|(k, v)| (k.into(), v.into())).collect())
    }

    fn get(&self, key: &str) -> &str {
        self.0.iter().rfind(|(k, _)| k == key).map_or("", |(_, v)| v)
    }

    fn set(&mut self, key: &str, value: &str) {
        self.0.retain(|(k, _)| k != key);
        if !value.is_empty() {
            self.0.push((key.into(), value.into()));
        }
    }

    fn end_trial(&mut self) {
        self.0.retain(|(k, _)| k != "tries" && k != "trial" && !k.starts_with("trial_"));
    }

    fn load(state: &Path) -> Self {
        Self::parse(&fs::read_to_string(state.join("kernel-state")).unwrap_or_default())
    }

    fn save(&self, state: &Path) -> Result<(), String> {
        let text: String = self.0.iter().map(|(k, v)| format!("{k}={v}\n")).collect();
        put(&state.join("kernel-state"), text.as_bytes())
    }
}

/// Writes a file so that a power cut leaves either the old one or the new one.
pub(crate) fn put(path: &Path, data: &[u8]) -> Result<(), String> {
    let tmp = path.with_extension("tmp");
    let written = File::create(&tmp)
        .and_then(|mut f| f.write_all(data).and_then(|()| f.sync_all()))
        .and_then(|()| fs::rename(&tmp, path))
        .and_then(|()| File::open(path.parent().unwrap_or(Path::new("/")))?.sync_all());
    written.map_err(|e| {
        let _ = fs::remove_file(&tmp);
        format!("{}: {e}", path.display())
    })
}

fn u32_le(d: &[u8], at: usize) -> usize {
    u32::from_le_bytes(d[at..at + 4].try_into().unwrap()) as usize
}

fn u64_be(d: &[u8], at: usize) -> usize {
    u64::from_be_bytes(d[at..at + 8].try_into().unwrap()) as usize
}

fn padded(n: usize) -> usize {
    n.next_multiple_of(PAGE)
}

/// An Android boot image (header 3 or 4, no ramdisk) as large as its partition.
struct BootImage<'a> {
    data: &'a [u8],
    kernel: &'a [u8],
    /// The maker's signature of the kernel it came with, and the block that describes it: kept as
    /// they are, the boot loader looks for them.
    signature: &'a [u8],
    vbmeta: &'a [u8],
}

impl<'a> BootImage<'a> {
    fn parse(data: &'a [u8]) -> Result<Self, String> {
        let bad = |why: &str| Err(format!("not a boot image this can change: {why}"));
        if data.len() < 2 * PAGE || !data.starts_with(b"ANDROID!") {
            return bad("no Android header");
        }
        if !(3..=4).contains(&u32_le(data, 40)) {
            return bad("header version");
        }
        if u32_le(data, 12) != 0 {
            return bad("it has a ramdisk");
        }
        let kernel_end = PAGE + u32_le(data, 8);
        let footer = &data[data.len() - FOOTER..];
        if !footer.starts_with(b"AVBf") {
            return bad("no AVB footer");
        }
        let (payload, at, size) = (u64_be(footer, 12), u64_be(footer, 20), u64_be(footer, 28));
        let end = at.checked_add(size).filter(|e| *e <= data.len() - FOOTER);
        if payload != at || end.is_none() || kernel_end <= PAGE || padded(kernel_end) > at {
            return bad("sizes do not add up");
        }
        let (signature, vbmeta) = (&data[padded(kernel_end)..at], &data[at..at + size]);
        if !vbmeta.starts_with(b"AVB0") || !(signature.is_empty() || signature.starts_with(b"AVB0")) {
            return bad("no AVB block");
        }
        Ok(Self { data, kernel: &data[PAGE..kernel_end], signature, vbmeta })
    }

    fn with_kernel(&self, kernel: &[u8]) -> Result<Vec<u8>, String> {
        let mut out = self.data[..PAGE].to_vec();
        out[8..12].copy_from_slice(&(kernel.len() as u32).to_le_bytes());
        out.extend_from_slice(kernel);
        out.resize(padded(out.len()), 0);
        out.extend_from_slice(self.signature);
        out.resize(padded(out.len()), 0);
        let at = out.len() as u64;
        out.extend_from_slice(self.vbmeta);
        let foot = self.data.len() - FOOTER;
        if out.len() > foot {
            return Err(format!("the kernel does not fit into {PARTITION}"));
        }
        out.resize(foot, 0);
        out.extend_from_slice(&self.data[foot..]);
        out[foot + 12..foot + 20].copy_from_slice(&at.to_be_bytes());
        out[foot + 20..foot + 28].copy_from_slice(&at.to_be_bytes());
        Ok(out)
    }
}

/// The `/proc/version` line inside a kernel (arm64 `Image`, or gzip of it).
fn version_of(kernel: &[u8]) -> Option<String> {
    let mut raw = Vec::new();
    let image: &[u8] = if kernel.starts_with(&[0x1f, 0x8b]) {
        flate2::read::GzDecoder::new(kernel).read_to_end(&mut raw).ok()?;
        &raw
    } else {
        kernel
    };
    if image.get(56..60) != Some(b"ARM\x64") {
        return None;
    }
    const START: &[u8] = b"Linux version ";
    let mut from = 0;
    while let Some(i) = image[from..].windows(START.len()).position(|w| w == START) {
        let line = &image[from + i..];
        let line = &line[..line.iter().take(1024).position(|b| *b == b'\n' || *b == 0)?];
        // The kernel has a second line like this one, without the number of the build.
        let numbered = line.windows(3).any(|w| w[0] == b' ' && w[1] == b'#' && w[2].is_ascii_digit());
        if numbered {
            return String::from_utf8(line.to_vec()).ok();
        }
        from += i + START.len();
    }
    None
}

fn release(version: &str) -> &str {
    version.split_whitespace().nth(2).unwrap_or(version)
}

/// Reads a partition from the disk itself, not from what the kernel remembers of it.
fn read_partition(dev: &Path) -> Result<Vec<u8>, String> {
    let mut f = File::open(dev).map_err(|e| format!("{}: {e}", dev.display()))?;
    const BLKFLSBUF: libc::c_ulong = 0x1261;
    // SAFETY: neither call touches our memory; on a plain file (tests) both simply do nothing.
    unsafe {
        libc::ioctl(f.as_raw_fd(), BLKFLSBUF as _, 0);
        libc::posix_fadvise(f.as_raw_fd(), 0, 0, libc::POSIX_FADV_DONTNEED);
    }
    let mut data = Vec::new();
    f.read_to_end(&mut data).map_err(|e| format!("{}: {e}", dev.display()))?;
    Ok(data)
}

fn write_partition(dev: &Path, data: &[u8]) -> Result<(), String> {
    OpenOptions::new()
        .write(true)
        .open(dev)
        .and_then(|mut f| f.write_all(data).and_then(|()| f.sync_all()))
        .map_err(|e| format!("{}: {e}", dev.display()))?;
    if read_partition(dev)? == data {
        Ok(())
    } else {
        Err(format!("{} does not read back as written", dev.display()))
    }
}

/// Keeps `image` as the one to go back to.
fn keep_good(state: &Path, record: &mut Record, image: &[u8], version: &str) -> Result<(), String> {
    let sum = sha256_bytes(image);
    let file = state.join("linux-good.img");
    if record.get("good_sha256") != sum || sha256_file(&file).ok().as_deref() != Some(sum.as_str()) {
        put(&file, image)?;
        if sha256_file(&file).as_deref() != Ok(sum.as_str()) {
            return Err(format!("{} does not read back as written", file.display()));
        }
        put(&state.join("linux-good.img.sha256"), format!("{sum}\n").as_bytes())?;
    }
    if record.get("good_sha256") != sum {
        // The number and the name in the record are those of another kernel.
        record.0.retain(|(k, _)| !k.starts_with("good_"));
    }
    record.set("good", release(version));
    record.set("good_sha256", &sum);
    record.set("good_version", version);
    Ok(())
}

/// The desktop stays up: the kernel that runs is a good one. `true` when it was on trial.
fn confirm(boot: &Path, state: &Path, running: &str) -> Result<bool, String> {
    let mut record = Record::load(state);
    if record.get("trial_version") != running {
        return Ok(false);
    }
    let image = read_partition(boot)?;
    if sha256_bytes(&image) != record.get("trial_sha256") {
        // Another system has put something else there since.
        record.end_trial();
        return record.save(state).map(|()| false);
    }
    keep_good(state, &mut record, &image, running)?;
    record.end_trial();
    record.set("failed", "");
    record.set("failed_sha256", "");
    record.save(state).map(|()| true)
}

#[derive(Debug, PartialEq, Eq)]
enum Put {
    Installed,
    /// Did not start before, and was taken back.
    FailedBefore,
    /// The partition holds something other than the running kernel: whoever put it there knows why.
    NotOurs,
}

/// Puts the offered kernel into the boot partition, on trial.
fn install(offer: &Offer, boot: &Path, state: &Path, running: &str) -> Result<Put, String> {
    let kernel = fs::read(&offer.file).map_err(|e| format!("{}: {e}", offer.file.display()))?;
    if sha256_bytes(&kernel) != offer.sha256 || version_of(&kernel).as_deref() != Some(offer.version.as_str()) {
        return Err("the kernel in the system image is damaged".into());
    }
    let old = read_partition(boot)?;
    let image = BootImage::parse(&old)?;
    if version_of(image.kernel).as_deref() != Some(running) {
        return Ok(Put::NotOurs);
    }
    let new = image.with_kernel(&kernel)?;
    let check = BootImage::parse(&new)?;
    if check.kernel != kernel || check.signature != image.signature || check.vbmeta != image.vbmeta || new.len() != old.len() {
        return Err("the new boot image is not what it should be".into());
    }
    let sum = sha256_bytes(&new);
    let mut record = Record::load(state);
    if record.get("failed_sha256") == sum {
        return Ok(Put::FailedBefore);
    }
    // The way back first, then the note about the trial, and only then the partition.
    keep_good(state, &mut record, &old, running)?;
    record.end_trial();
    for (k, v) in [
        ("trial", release(&offer.version)),
        ("trial_version", &offer.version),
        ("trial_sha256", &sum),
        ("trial_channel", "stable"),
        ("tries", "0"),
        ("max", TRIES),
    ] {
        record.set(k, v);
    }
    record.save(state)?;
    if let Err(e) = write_partition(boot, &new) {
        let back = write_partition(boot, &old);
        record.end_trial();
        let _ = record.save(state);
        return Err(match back {
            Ok(()) => format!("{e}; the previous kernel is back"),
            Err(b) => format!("{e}; putting the previous kernel back failed too: {b}"),
        });
    }
    Ok(Put::Installed)
}

/// Partitions by their name: (name, device), sorted.
pub(crate) fn partitions() -> Vec<(String, PathBuf)> {
    let mut all: Vec<(String, PathBuf)> = fs::read_dir("/sys/class/block")
        .into_iter()
        .flatten()
        .flatten()
        .filter_map(|e| {
            let text = fs::read_to_string(e.path().join("uevent")).ok()?;
            let of = |k: &str| text.lines().find_map(|l| l.strip_prefix(k)).map(String::from);
            Some((of("PARTNAME=")?, Path::new("/dev").join(of("DEVNAME=")?)))
        })
        .collect();
    all.sort();
    all
}

/// Whether a partition has one of these names (`*` at the end: any name that starts so).
pub(crate) fn fits(names: &[String], name: &str) -> bool {
    names.iter().any(|p| match p.strip_suffix('*') {
        Some(start) => name.len() > start.len() && name.starts_with(start),
        None => name == p,
    })
}

fn super_block(dev: &Path) -> Option<[u8; 256]> {
    let mut sb = [0u8; 256];
    File::open(dev).and_then(|f| f.read_exact_at(&mut sb, 1024)).ok()?;
    (sb[56..58] == [0x53, 0xef]).then_some(sb)
}

/// The label of an ext4 file system.
pub fn label(dev: &Path) -> Option<String> {
    let sb = super_block(dev)?;
    let name = &sb[120..136];
    Some(String::from_utf8_lossy(&name[..name.iter().position(|b| *b == 0).unwrap_or(16)]).into_owned())
}

/// What tells an ext4 file system from every other one, as 32 digits.
pub fn id(dev: &Path) -> Option<String> {
    Some(super_block(dev)?[104..120].iter().map(|b| format!("{b:02x}")).collect())
}

/// The partitions among `all` (sorted) a system may be on, in the order the initial system takes
/// them. `NAME:LABEL` is a partition Android has under that name too: it counts only with a file
/// system of that label, so Android's own data is never taken for a system, and it comes first.
/// The others follow in the order of their names.
pub(crate) fn roots(names: &[String], all: &[(String, PathBuf)]) -> Vec<(String, PathBuf)> {
    let labelled = names.iter().filter_map(|n| n.split_once(':'));
    let mut found: Vec<_> = labelled.flat_map(|(n, l)| all.iter().filter(move |(p, d)| p == n && label(d).as_deref() == Some(l))).cloned().collect();
    found.extend(all.iter().filter(|(n, _)| fits(names, n)).cloned());
    found
}

/// Where a whole file system is mounted (for writing), by its device number in `mountinfo`.
fn mounted_at(mountinfo: &str, number: &str, write: bool) -> Option<PathBuf> {
    mountinfo.lines().find_map(|l| {
        let f: Vec<&str> = l.split(' ').collect();
        (f.len() > 5 && f[2] == number && f[3] == "/" && (!write || f[5].split(',').any(|o| o == "rw"))).then(|| f[4].into())
    })
}

/// Runs `job` with the folder of the record.
fn with_state<T>(offer: &Offer, dev: &Path, job: impl FnOnce(&Path) -> Result<T, String>) -> Result<T, String> {
    with_root(dev, true, |root| {
        let dir = root.join(offer.state_dir.trim_start_matches('/'));
        fs::create_dir_all(&dir).map_err(|e| format!("{}: {e}", dir.display()))?;
        job(&dir)
    })
}

/// Runs `job` with the root of a partition, mounting it for that time if need be.
pub(crate) fn with_root<T>(dev: &Path, write: bool, job: impl FnOnce(&Path) -> Result<T, String>) -> Result<T, String> {
    // One place for all to mount at.
    static ONE: std::sync::Mutex<()> = std::sync::Mutex::new(());
    let _one = ONE.lock().unwrap_or_else(|e| e.into_inner());
    let name = dev.file_name().and_then(|n| n.to_str()).unwrap_or_default();
    let number = fs::read_to_string(format!("/sys/class/block/{name}/dev")).unwrap_or_default();
    let info = fs::read_to_string("/proc/self/mountinfo").unwrap_or_default();
    if let Some(at) = mounted_at(&info, number.trim(), write) {
        return job(&at);
    }
    let at = Path::new("/run/favor-kernel-state");
    let _ = fs::create_dir_all(at);
    let ok = |c: &mut std::process::Command| c.status().is_ok_and(|s| s.success());
    if !ok(std::process::Command::new("mount").args(["-t", "ext4", "-o", if write { "rw,nosuid,nodev,noexec" } else { "ro,nosuid,nodev,noexec" }]).arg(dev).arg(at)) {
        return Err(format!("{} cannot be mounted", dev.display()));
    }
    let done = job(at);
    if !ok(std::process::Command::new("umount").arg(at)) {
        // SAFETY: plain syscall.
        unsafe { libc::sync() };
    }
    let _ = fs::remove_dir(at);
    done
}

fn power_is_enough() -> bool {
    crate::power::read_ac_online() || crate::power::read_battery_details().is_some_and(|b| b.percent >= MIN_BATTERY)
}

#[derive(Debug, PartialEq, Eq)]
pub enum Outcome {
    /// Nothing to do on this machine or for this kernel.
    Nothing,
    /// The kernel that runs was on trial and is kept now.
    Confirmed,
    /// The new kernel runs from the next start.
    Installed,
    /// Worth another look later: little power.
    Later,
}

/// What the board calls itself, the most exact name first.
pub(crate) fn compatible() -> Vec<String> {
    let names = fs::read("/proc/device-tree/compatible").unwrap_or_default();
    names.split(|b| *b == 0).filter(|s| !s.is_empty()).map(|s| String::from_utf8_lossy(s).into_owned()).collect()
}

/// To be called when the desktop has been up for a while. `applied` remembers which kernel was
/// put in place last: each one is tried once, whatever comes of it.
pub fn tend(boards: &Path, applied: &Path) -> Result<Outcome, String> {
    let Some(offer) = offer(boards, &compatible()) else { return Ok(Outcome::Nothing) };
    let running = fs::read_to_string("/proc/version").map_err(|e| format!("/proc/version: {e}"))?;
    let running = running.trim();
    let all = partitions();
    let boot = match all.iter().filter(|(n, _)| n == PARTITION).collect::<Vec<_>>()[..] {
        [(_, dev)] => dev,
        _ => return Err(format!("{PARTITION} is missing or not the only one")),
    };
    let (_, state) = &roots(&offer.state_partitions, &all).into_iter().next().ok_or("no partition for the record of kernels")?;
    let confirmed = with_state(&offer, state, |dir| confirm(boot, dir, running))?;
    let tried = fs::read_to_string(applied).is_ok_and(|t| t.trim() == offer.sha256);
    if running == offer.version || tried {
        return Ok(if confirmed { Outcome::Confirmed } else { Outcome::Nothing });
    }
    if !power_is_enough() {
        return Ok(Outcome::Later);
    }
    let put_in = with_state(&offer, state, |dir| {
        put(applied, format!("{}\n", offer.sha256).as_bytes())?;
        install(&offer, boot, dir, running)
    })?;
    Ok(if put_in == Put::Installed { Outcome::Installed } else { Outcome::Nothing })
}

#[cfg(test)]
mod tests {
    use super::*;

    const OLD: &str = "Linux version 7.3.0-board (me@pc) (clang) #4 SMP PREEMPT Mon Dec 21 18:05:54 2026";
    const NEW: &str = "Linux version 7.3.0-board (me@pc) (clang) #5 SMP PREEMPT Fri Dec 25 02:31:27 2026";

    fn kernel(version: &str, size: usize) -> Vec<u8> {
        let mut k = vec![0u8; 64];
        k[56..60].copy_from_slice(b"ARM\x64");
        k.extend_from_slice(b"Linux version 7.3.0-board (me@pc) (clang) # SMP PREEMPT \n\0");
        k.extend_from_slice(version.as_bytes());
        k.push(b'\n');
        let mut x = 7u32;
        k.extend((0..size).map(|_| {
            x = x.wrapping_mul(1_103_515_245).wrapping_add(12345);
            (x >> 16) as u8
        }));
        k
    }

    fn gz(data: &[u8]) -> Vec<u8> {
        let mut e = flate2::write::GzEncoder::new(Vec::new(), flate2::Compression::fast());
        e.write_all(data).unwrap();
        e.finish().unwrap()
    }

    fn boot_image(kernel: &[u8]) -> Vec<u8> {
        let mut d = vec![0u8; PAGE];
        d[..8].copy_from_slice(b"ANDROID!");
        d[8..12].copy_from_slice(&(kernel.len() as u32).to_le_bytes());
        d[40] = 4;
        d[44..60].copy_from_slice(b"some cmdline....");
        d.extend_from_slice(kernel);
        d.resize(padded(d.len()), 0);
        let mut sig = vec![1u8; 2 * PAGE];
        sig[..4].copy_from_slice(b"AVB0");
        d.extend(sig);
        let at = d.len() as u64;
        d.extend_from_slice(b"AVB0 the block of the maker");
        d.resize(64 * PAGE - FOOTER, 0);
        d.extend_from_slice(b"AVBf\0\0\0\x01\0\0\0\0");
        d.extend_from_slice(&at.to_be_bytes());
        d.extend_from_slice(&at.to_be_bytes());
        d.extend_from_slice(&27u64.to_be_bytes());
        d.resize(64 * PAGE, 0);
        d
    }

    struct Tablet {
        _dir: tempfile::TempDir,
        boot: PathBuf,
        state: PathBuf,
        offer: Offer,
        first: Vec<u8>,
    }

    fn tablet() -> Tablet {
        let dir = tempfile::tempdir().unwrap();
        let (boot, state) = (dir.path().join("boot_a"), dir.path().join("state"));
        fs::create_dir(&state).unwrap();
        let first = boot_image(&gz(&kernel(OLD, 9000)));
        fs::write(&boot, &first).unwrap();
        let new = gz(&kernel(NEW, 30_000));
        let boards = dir.path().join("boards/tab");
        fs::create_dir_all(&boards).unwrap();
        fs::write(boards.join("Image.gz"), &new).unwrap();
        let about = serde_json::json!({"compatible": "maker,tab", "sha256": sha256_bytes(&new), "version": NEW,
            "state_partitions": ["root", "sys-*"], "state_dir": "var/lib/tab"});
        fs::write(boards.join("kernel.json"), about.to_string()).unwrap();
        assert_eq!(offer(&dir.path().join("boards"), &["maker,other".into()]), None);
        let offer = offer(&dir.path().join("boards"), &["maker,tab".into(), "soc".into()]).unwrap();
        Tablet { _dir: dir, boot, state, offer, first }
    }

    #[test]
    fn a_new_kernel_is_on_trial_until_the_desktop_stays_up() {
        let t = tablet();
        assert_eq!(install(&t.offer, &t.boot, &t.state, OLD), Ok(Put::Installed));
        let now = fs::read(&t.boot).unwrap();
        assert_eq!(now.len(), t.first.len());
        let image = BootImage::parse(&now).unwrap();
        assert_eq!(version_of(image.kernel).as_deref(), Some(NEW));
        assert_eq!(&now[44..60], b"some cmdline....");
        assert_eq!(fs::read(t.state.join("linux-good.img")).unwrap(), t.first);
        let r = Record::load(&t.state);
        assert_eq!((r.get("trial_version"), r.get("tries"), r.get("good_version")), (NEW, "0", OLD));
        assert_eq!(r.get("good_sha256"), sha256_bytes(&t.first));
        assert_eq!(r.get("trial_sha256"), sha256_bytes(&now));
        // Still the old kernel until the restart: nothing to confirm.
        assert_eq!(confirm(&t.boot, &t.state, OLD), Ok(false));
        assert_eq!(confirm(&t.boot, &t.state, NEW), Ok(true));
        let r = Record::load(&t.state);
        assert_eq!((r.get("trial"), r.get("tries"), r.get("good_version")), ("", "", NEW));
        assert_eq!(fs::read(t.state.join("linux-good.img")).unwrap(), now);
        assert_eq!(confirm(&t.boot, &t.state, NEW), Ok(false));
    }

    #[test]
    fn a_kernel_that_was_taken_back_is_not_put_in_again() {
        let t = tablet();
        install(&t.offer, &t.boot, &t.state, OLD).unwrap();
        // What the initial system does after the last try.
        let mut r = Record::load(&t.state);
        let failed = r.get("trial_sha256").to_string();
        r.end_trial();
        r.set("failed_sha256", &failed);
        r.save(&t.state).unwrap();
        fs::write(&t.boot, &t.first).unwrap();
        assert_eq!(install(&t.offer, &t.boot, &t.state, OLD), Ok(Put::FailedBefore));
        assert_eq!(fs::read(&t.boot).unwrap(), t.first);
    }

    #[test]
    fn what_is_not_understood_is_not_touched() {
        let t = tablet();
        assert_eq!(install(&t.offer, &t.boot, &t.state, "Linux version 6.6 #1"), Ok(Put::NotOurs));
        for (at, byte) in [(0, b'X'), (12, 1), (40, 2), (64 * PAGE - FOOTER, b'X'), (64 * PAGE - FOOTER + 19, 1)] {
            let mut d = t.first.clone();
            d[at] = byte;
            fs::write(&t.boot, &d).unwrap();
            assert!(install(&t.offer, &t.boot, &t.state, OLD).is_err(), "byte {at}");
            assert_eq!(fs::read(&t.boot).unwrap(), d);
        }
        fs::write(&t.boot, &t.first).unwrap();
        let mut damaged = fs::read(&t.offer.file).unwrap();
        damaged[100] ^= 1;
        fs::write(&t.offer.file, damaged).unwrap();
        assert!(install(&t.offer, &t.boot, &t.state, OLD).is_err());
        assert!(!t.state.join("kernel-state").exists());
        // Too large for the partition.
        assert!(BootImage::parse(&t.first).unwrap().with_kernel(&vec![0; 62 * PAGE]).is_err());
    }

    #[test]
    fn the_record_keeps_what_others_wrote() {
        let mut r = Record::parse("good=a\ngood_serial=7\ntrial=b\ntrial_keep=1\ntries=2\nmax=2\n");
        r.end_trial();
        r.set("good", "c");
        assert_eq!(r, Record::parse("good_serial=7\nmax=2\ngood=c\n"));
    }

    #[test]
    fn the_record_is_where_the_initial_system_looks() {
        let t = tablet();
        let of = |names: &[&str]| {
            let mut all: Vec<_> = names.iter().enumerate().map(|(i, n)| (n.to_string(), PathBuf::from(format!("/dev/p{i}")))).collect();
            all.sort();
            roots(&t.offer.state_partitions, &all).into_iter().next().map(|(_, d)| d)
        };
        assert_eq!(of(&["sys-b", "boot_a", "root", "sys-a"]), Some("/dev/p2".into()));
        assert_eq!(of(&["sys-b", "sys-a", "sys-"]), Some("/dev/p1".into()));
        assert_eq!(of(&["userdata", "rootfs"]), None);
        let info = "30 1 179:1 /home /home rw,relatime - ext4 /dev/x rw\n31 1 179:1 / /var/lib/favoros rw,relatime - ext4 /dev/x rw\n32 1 8:15 / /mnt ro - ext4 /dev/y ro\n";
        assert_eq!(mounted_at(info, "179:1", true), Some("/var/lib/favoros".into()));
        assert_eq!(mounted_at(info, "8:15", true), None);
        assert_eq!(mounted_at(info, "8:15", false), Some("/mnt".into()));
    }

    #[test]
    fn a_partition_of_android_counts_only_when_it_is_ours() {
        let d = tempfile::tempdir().unwrap();
        let dev = d.path().join("data");
        let ext4 = |label: &str| {
            let mut b = vec![0u8; 4096];
            b[1080..1082].copy_from_slice(&[0x53, 0xef]);
            b[1144..1144 + label.len()].copy_from_slice(label.as_bytes());
            b
        };
        let names: Vec<String> = ["root", "userdata:favoros", "sys-*"].map(String::from).into();
        let all = [("root".to_string(), PathBuf::from("/dev/p1")), ("sys-a".into(), "/dev/p2".into()), ("userdata".into(), dev.clone())];
        let found = || roots(&names, &all).into_iter().map(|(n, _)| n).collect::<Vec<_>>();
        // Missing, too short, empty, f2fs, a system half copied, a name that only starts so.
        assert_eq!(found(), ["root", "sys-a"]);
        let mut f2fs = vec![0u8; 4096];
        f2fs[1024..1028].copy_from_slice(&0xf2f5_2010u32.to_le_bytes());
        for b in [vec![0; 100], vec![0; 4096], f2fs, ext4(""), ext4("favoros-new"), ext4("data")] {
            fs::write(&dev, b).unwrap();
            assert_eq!(found(), ["root", "sys-a"]);
        }
        fs::write(&dev, ext4("favoros")).unwrap();
        assert_eq!(found(), ["userdata", "root", "sys-a"]);
        fs::write(&dev, ext4("sixteen-letters-")).unwrap();
        assert_eq!(label(&dev).as_deref(), Some("sixteen-letters-"));
    }

    /// With the real files: BOOT_IMAGE (a copy of boot_a), KERNEL_GZ, and WANT, made by another tool.
    #[test]
    #[ignore = "needs a boot image of a tablet"]
    fn real_boot_image() {
        let read = |k: &str| fs::read(std::env::var(k).unwrap()).unwrap();
        let (old, kernel) = (read("BOOT_IMAGE"), read("KERNEL_GZ"));
        let image = BootImage::parse(&old).unwrap();
        assert!(image.with_kernel(image.kernel).unwrap() == old);
        assert!(image.with_kernel(&kernel).unwrap() == read("WANT"));
        println!("{}\n{}", version_of(image.kernel).unwrap(), version_of(&kernel).unwrap());
    }

    /// Installs from BOARDS into the files TABLET_BOOT and TABLET_STATE, to try the counting of
    /// the initial system on what is left there.
    #[test]
    #[ignore = "needs a boot image of a tablet"]
    fn real_install() {
        let path = |k: &str| PathBuf::from(std::env::var(k).unwrap());
        let (boot, state) = (path("TABLET_BOOT"), path("TABLET_STATE"));
        let offer = offer(&path("BOARDS"), &[std::env::var("BOARD").unwrap()]).unwrap();
        let running = version_of(BootImage::parse(&read_partition(&boot).unwrap()).unwrap().kernel).unwrap();
        println!("{:?}", install(&offer, &boot, &state, &running));
    }
}
