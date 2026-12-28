//! What the recovery does to the device, one piece of work at a time, on a thread of its own.

use std::fs::{self, File};
use std::io::{Read, Write};
use std::net::TcpListener;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::Sender;
use std::sync::Arc;
use std::time::Instant;

use favor_config::{i18n::pick, tr};
use favor_sys::updater::{self, GithubRelease, Sha256, UpdateProgress};

use crate::disk::{self, Device, IMAGE, PREVIOUS};
use crate::outside::{self, Target};
use crate::{copies, net, receive};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Stage {
    Prepare,
    Fetch,
    Check,
    Unpack,
    Place,
    Start,
}

pub enum Say {
    Stage(Stage),
    /// The same for work with other stages than an installation.
    Step { number: i32, name: &'static str, stoppable: bool },
    /// Such work ended; an empty error: the person stopped it.
    Over(Result<String, String>),
    Progress { done: u64, total: u64, speed: u64 },
    /// Waiting for a computer: where its browser goes and what it types there.
    Address { places: Vec<String>, code: String },
    /// The image carries no proof that it is ours: the person decides.
    Unsigned { version: String, answer: Sender<bool> },
    /// `packed`: there was no room to unpack it, or it did not work.
    Done { version: String, packed: bool },
    /// Empty: the person stopped it.
    Failed(String),
}

#[derive(Debug, Clone)]
pub enum From {
    Net(Box<GithubRelease>),
    Computer,
    File { volume: String, path: PathBuf },
}

pub struct Order {
    pub from: From,
    /// Accounts and files stay; only the system is replaced.
    pub keep: bool,
    pub to: Target,
}

pub type Tell = Arc<dyn Fn(Say) + Send + Sync>;

/// How far it is and how fast, not more often than the screen can show it.
pub struct Meter {
    tell: Tell,
    began: Instant,
    last: Option<Instant>,
    first: Option<u64>,
}

impl Meter {
    pub fn new(tell: &Tell) -> Self {
        Self { tell: tell.clone(), began: Instant::now(), last: None, first: None }
    }

    pub fn at(&mut self, done: u64, total: u64) {
        let first = *self.first.get_or_insert_with(|| { self.began = Instant::now(); done });
        if done < total && self.last.is_some_and(|l| l.elapsed().as_millis() < 120) {
            return;
        }
        self.last = Some(Instant::now());
        let speed = (done.saturating_sub(first) as f64 / self.began.elapsed().as_secs_f64().max(0.2)) as u64;
        (self.tell)(Say::Progress { done, total, speed });
    }
}

pub fn stopped(stop: &AtomicBool) -> Result<(), String> {
    if stop.load(Ordering::Relaxed) { Err(String::new()) } else { Ok(()) }
}

pub fn install(device: &Device, order: &Order, tell: &Tell, stop: &AtomicBool) {
    tell(match run(device, order, tell, stop) {
        Ok((version, packed)) => Say::Done { version, packed },
        Err(e) => Say::Failed(e),
    });
}

fn run(device: &Device, order: &Order, tell: &Tell, stop: &AtomicBool) -> Result<(String, bool), String> {
    tell(Say::Stage(Stage::Prepare));
    // The file is looked at before anything is erased.
    let stick = match &order.from {
        From::File { volume, path } => {
            if matches!(&order.to, Target::Drive(d) if outside::disk_of(Path::new("/sys/class/block"), volume) == *d) {
                return Err(pick("Файл лежит на этом же накопителе", "The file is on this very drive", "Файл лежить на цьому ж накопичувачі").into());
            }
            let m = disk::mount_plugged(volume, false)?;
            let file = m.path().join(path);
            if !is_system(&file) {
                return Err(not_a_system());
            }
            Some((m, file))
        }
        _ => None,
    };
    if let (Some(level @ 0..LOW), false) = battery() {
        return Err(tr!("Заряд {0} %. Подключите зарядку и попробуйте снова", "The battery is at {0} %. Connect a charger and try again", "Заряд {0} %. Під'єднайте зарядку і спробуйте знову", level));
    }
    stopped(stop)?;
    if !order.keep {
        device.format(&order.to)?;
    }
    // Dropped in the order: file system, then the partition is closed for writing again.
    let (root, _open) = device.open_at(&order.to)?;
    let system = root.path().join("system");
    fs::create_dir_all(&system).map_err(|e| format!("system: {e}"))?;
    let new = system.join("favor-rootfs.sqsh.new");
    for left in ["new", "raw", "tmp"] {
        let _ = fs::remove_file(new.with_extension(left));
    }

    tell(Say::Stage(Stage::Fetch));
    let mut meter = Meter::new(tell);
    let mut proof = receive::Proof::default();
    match &order.from {
        From::Net(release) => {
            // Checked against the signed list on the way; a broken download goes on where it was.
            updater::download_and_stage_update_with_progress(root.path(), release, |p| at_update(&mut meter, p))?;
            fs::rename(system.join("favor-rootfs.sqsh.pending"), &new).map_err(|e| format!("{IMAGE}: {e}"))?;
            let _ = fs::rename(system.join("update-pending.toml"), system.join("update-applied.toml"));
        }
        From::Computer => {
            let listener = TcpListener::bind(("0.0.0.0", 80)).map_err(|e| format!("port 80: {e}"))?;
            let code = receive::new_code();
            tell(Say::Address { places: net::addresses(), code: code.clone() });
            // Some room stays for the files of the system.
            let room = disk::free(root.path()).saturating_sub(SPARE);
            proof = receive::receive(&listener, &code, &new, room, stop, |d, t| meter.at(d, t))?;
        }
        From::File { .. } => {
            let from = &stick.as_ref().ok_or("no file")?.1;
            copy(from, &new, stop, |d, t| meter.at(d, t))?;
            proof = proof_beside(from);
        }
    }
    drop(stick);

    tell(Say::Stage(Stage::Check));
    let done = (|| {
        if !is_system(&new) {
            return Err(not_a_system());
        }
        let mut meter = Meter::new(tell);
        let signed = matches!(order.from, From::Net(_)) || proves(&proof, &new, |d, t| meter.at(d, t))?;
        let mut inside = disk::look_into(&new)?;
        let version = disk::version_in(inside.path()).ok_or_else(not_a_system)?;
        if device.boot_images(inside.path()).is_none() {
            return Err(tr!("В FavorOS {0} ещё нет поддержки этого устройства", "FavorOS {0} does not support this device yet", "У FavorOS {0} ще немає підтримки цього пристрою", version));
        }
        if !signed {
            let (answer, wait) = std::sync::mpsc::channel();
            tell(Say::Unsigned { version: version.clone(), answer });
            if !wait.recv().unwrap_or(false) {
                return Err(String::new());
            }
        }
        stopped(stop)?;
        // A stick reads slower than it unpacks: there it stays as it came.
        let mut packed = order.to == Target::Inside && !favor_sys::image::is_uncompressed(&new).unwrap_or(false);
        if packed {
            tell(Say::Stage(Stage::Unpack));
            match unpack(&new, inside.path(), disk::free(root.path()), &mut Meter::new(tell)) {
                Ok(()) => {
                    drop(inside);
                    inside = disk::look_into(&new)?;
                    if disk::version_in(inside.path()).as_ref() != Some(&version) || device.boot_images(inside.path()).is_none() {
                        return Err(not_a_system());
                    }
                    packed = false;
                }
                // It works compressed too, only slower.
                Err(e) => eprintln!("favor-rescue: the system stays compressed: {e}"),
            }
        }
        tell(Say::Stage(Stage::Place));
        put_in_place(&system)?;
        tell(Say::Stage(Stage::Start));
        // The kernel and the drivers in the system belong together: both or none.
        if order.to == Target::Inside || !device.boot_is_of(inside.path()) {
            device.write_boot(inside.path()).inspect_err(|_| take_back(&system))?;
        }
        Ok((version, packed))
    })();
    if done.is_err() {
        let _ = fs::remove_file(&new);
    }
    let done = done?;
    // Whatever a restoring left half done is a whole system again.
    let _ = fs::remove_file(root.path().join(copies::UNFINISHED));
    net::carry_to(root.path());
    Ok(done)
}

/// What stays free for the files of the system and of the person.
pub const SPARE: u64 = 512 << 20;

/// The system lies on the disk uncompressed: programs start faster, and Android reads its files
/// many times faster.
fn unpack(image: &Path, inside: &Path, free: u64, meter: &mut Meter) -> Result<(), String> {
    let size = bytes_in(inside);
    if free < size + SPARE {
        return Err(format!("{} MB free, {} MB needed", free >> 20, (size + SPARE) >> 20));
    }
    let raw = image.with_extension("raw");
    favor_sys::image::expand_image_with(image, &raw, |done| meter.at(done.min(size), size))?;
    fs::rename(&raw, image).map_err(|e| format!("{IMAGE}: {e}"))
}

/// The length of all files, each one once whatever names it has.
fn bytes_in(dir: &Path) -> u64 {
    fn walk(dir: &Path, seen: &mut std::collections::HashSet<u64>) -> u64 {
        use std::os::unix::fs::MetadataExt;
        let files = fs::read_dir(dir).into_iter().flatten().flatten();
        files
            .filter_map(|e| e.metadata().ok().map(|m| (e, m)))
            .map(|(e, m)| match m.is_dir() {
                true => walk(&e.path(), seen),
                false if m.is_file() && (m.nlink() < 2 || seen.insert(m.ino())) => m.len(),
                false => 0,
            })
            .sum()
    }
    walk(dir, &mut Default::default())
}

fn at_update(meter: &mut Meter, p: &UpdateProgress) {
    if p.total_bytes > 0 {
        meter.at(p.done_bytes, p.total_bytes);
    }
}

fn not_a_system() -> String {
    pick("Это не файл системы FavorOS", "This is not a FavorOS system file", "Це не файл системи FavorOS").into()
}

fn is_system(file: &Path) -> bool {
    let mut b = [0u8; 4];
    File::open(file).and_then(|mut f| f.read_exact(&mut b)).is_ok() && b == *b"hsqs"
}

fn copy(from: &Path, to: &Path, stop: &AtomicBool, mut at: impl FnMut(u64, u64)) -> Result<(), String> {
    let e = |e: std::io::Error| format!("{IMAGE}: {e}");
    let mut r = File::open(from).map_err(e)?;
    let total = r.metadata().map_err(e)?.len();
    let mut w = File::create(to).map_err(e)?;
    let mut buf = vec![0u8; 1 << 20];
    let mut done = 0;
    loop {
        stopped(stop)?;
        let n = r.read(&mut buf).map_err(e)?;
        if n == 0 {
            break;
        }
        w.write_all(&buf[..n]).map_err(e)?;
        done += n as u64;
        at(done, total);
    }
    w.sync_all().map_err(e)
}

fn proof_beside(file: &Path) -> receive::Proof {
    let dir = file.parent().unwrap_or(Path::new("/"));
    let small = |name: &str| fs::metadata(dir.join(name)).ok().filter(|m| m.len() < 64 << 10).and_then(|_| fs::read(dir.join(name)).ok()).unwrap_or_default();
    receive::Proof { sums: small("SHA256SUMS.txt"), signature: String::from_utf8_lossy(&small("SHA256SUMS.txt.sig")).into_owned() }
}

/// Whether a list with our signature names this very file. A list with a wrong signature, or one
/// that names another file, is an error; no list at all is not.
fn proves(proof: &receive::Proof, file: &Path, mut at: impl FnMut(u64, u64)) -> Result<bool, String> {
    if proof.sums.is_empty() || proof.signature.is_empty() {
        return Ok(false);
    }
    favor_sys::signing::verify_update_signature(&proof.sums, &proof.signature)?;
    let e = |e: std::io::Error| format!("{IMAGE}: {e}");
    let mut f = File::open(file).map_err(e)?;
    let total = f.metadata().map_err(e)?.len();
    let (mut sum, mut buf, mut done) = (Sha256::new(), vec![0u8; 1 << 20], 0);
    loop {
        let n = f.read(&mut buf).map_err(e)?;
        if n == 0 {
            break;
        }
        sum.update(&buf[..n]);
        done += n as u64;
        at(done, total);
    }
    let sum = sum.finalize_hex();
    let text = String::from_utf8_lossy(&proof.sums).into_owned();
    if text.lines().any(|l| l.split_whitespace().next().is_some_and(|h| h.eq_ignore_ascii_case(&sum))) {
        Ok(true)
    } else {
        Err(pick("Файл не совпадает с подписанным списком", "The file does not match the signed list", "Файл не збігається з підписаним списком").into())
    }
}

/// The new system becomes the one that starts, the one before it stays beside.
fn put_in_place(system: &Path) -> Result<(), String> {
    let (now, old, new) = (system.join(IMAGE), system.join(PREVIOUS), system.join("favor-rootfs.sqsh.new"));
    let e = |e: std::io::Error| format!("{IMAGE}: {e}");
    // An update that waited for the next start would replace what was just installed.
    for left in ["favor-rootfs.sqsh.pending", "update-pending.toml", "update-rollback.flag"] {
        let _ = fs::remove_file(system.join(left));
    }
    if now.is_file() {
        fs::rename(&now, &old).map_err(e)?;
    }
    fs::rename(&new, &now).map_err(e)?;
    sync(system);
    Ok(())
}

fn take_back(system: &Path) {
    let (now, old) = (system.join(IMAGE), system.join(PREVIOUS));
    let _ = fs::rename(&now, system.join("favor-rootfs.sqsh.new"));
    let _ = fs::rename(&old, &now);
    sync(system);
}

fn sync(dir: &Path) {
    let _ = File::open(dir).and_then(|d| d.sync_all());
}

/// Starts the version before this one from now on; the present one becomes "previous".
pub fn go_back(device: &Device) -> Result<String, String> {
    let (root, _open) = device.open()?;
    let system = root.path().join("system");
    let inside = disk::look_into(&system.join(PREVIOUS))?;
    let version = disk::version_in(inside.path()).ok_or_else(not_a_system)?;
    // The files first: they can be put back for certain. After a power cut in between the first
    // stage lets the kernel follow.
    swapped(&system, || device.write_boot(inside.path()))?;
    Ok(version)
}

/// Swaps the two versions for as long as `then` succeeds.
fn swapped(system: &Path, then: impl FnOnce() -> Result<(), String>) -> Result<(), String> {
    let had = swap(system)?;
    then().inspect_err(|_| {
        if had {
            let _ = swap(system);
        } else {
            let _ = fs::rename(system.join(IMAGE), system.join(PREVIOUS));
            sync(system);
        }
    })
}

/// Whether there was a present version to swap with. After an error everything is as it was.
fn swap(system: &Path) -> Result<bool, String> {
    let (now, old, between) = (system.join(IMAGE), system.join(PREVIOUS), system.join("favor-rootfs.sqsh.swap"));
    let e = |e: std::io::Error| format!("{IMAGE}: {e}");
    if !old.is_file() {
        return Err(e(std::io::ErrorKind::NotFound.into()));
    }
    let had = now.is_file();
    if had {
        fs::rename(&now, &between).map_err(e)?;
    }
    if let Err(err) = fs::rename(&old, &now) {
        if had {
            let _ = fs::rename(&between, &now);
        }
        return Err(e(err));
    }
    if had {
        fs::rename(&between, &old).map_err(e)?;
    }
    for left in ["favor-rootfs.sqsh.pending", "update-pending.toml", "update-rollback.flag"] {
        let _ = fs::remove_file(system.join(left));
    }
    sync(system);
    Ok(had)
}

/// Puts this recovery into the partition the boot loader starts for "volume up and power".
pub fn keep_recovery(device: &Device) -> Result<(), String> {
    let (root, _open) = device.open()?;
    let inside = disk::look_into(&root.path().join("system").join(IMAGE))?;
    device.write_recovery(inside.path())
}

/// A device that goes out in the middle of writing has to begin again.
pub const LOW: u8 = 20;

/// The level in hundredths, if the device tells it, and whether it charges.
pub fn battery() -> (Option<u8>, bool) {
    for e in fs::read_dir("/sys/class/power_supply").into_iter().flatten().flatten() {
        let say = |f: &str| fs::read_to_string(e.path().join(f)).unwrap_or_default().trim().to_string();
        if say("type") == "Battery" {
            if let Ok(level) = say("capacity").parse() {
                return (Some(level), matches!(say("status").as_str(), "Charging" | "Full"));
            }
        }
    }
    (None, false)
}

/// Files a stick has that look like a system: in its top folder and where an installer keeps it.
pub fn files() -> Vec<(String, PathBuf, u64)> {
    let mut found = Vec::new();
    for volume in disk::plugged() {
        let Ok(m) = disk::mount_plugged(&volume, false) else { continue };
        for dir in ["", "live", "favoros", "Download"] {
            for e in fs::read_dir(m.path().join(dir)).into_iter().flatten().flatten() {
                let (path, name) = (e.path(), e.file_name().to_string_lossy().into_owned());
                if name.ends_with(".sqsh") && is_system(&path) {
                    let size = e.metadata().map_or(0, |m| m.len());
                    found.push((volume.clone(), path.strip_prefix(m.path()).unwrap_or(&path).to_path_buf(), size));
                }
            }
        }
    }
    found
}

/// What the device says of itself without what names this very device.
pub fn clean(log: &str) -> String {
    let mut out = String::with_capacity(log.len());
    for line in log.lines() {
        for (i, word) in line.split(' ').enumerate() {
            if i > 0 {
                out.push(' ');
            }
            let secret = ["serialno=", "cpuid=", "imei", "barcode", "uid="].iter().find_map(|k| word.to_ascii_lowercase().find(k).map(|at| at + k.len()));
            let bare = word.trim_matches(|c: char| !c.is_ascii_hexdigit());
            let address = bare.len() == 17 && bare.split(':').count() == 6 && bare.bytes().all(|b| b == b':' || b.is_ascii_hexdigit());
            match secret.filter(|at| word.is_char_boundary(*at)) {
                Some(at) => { out.push_str(&word[..at]); out.push('*') }
                None if address => out.push_str("**:**:**:**:**:**"),
                None => out.push_str(word),
            }
        }
        out.push('\n');
    }
    out
}

/// The journal of this start on the first stick that takes it. Says the name of the file.
pub fn save_log() -> Result<String, String> {
    let mut buf = vec![0u8; 4 << 20];
    // SAFETY: SYSLOG_ACTION_READ_ALL writes at most the given length.
    let n = unsafe { libc::klogctl(3, buf.as_mut_ptr().cast(), buf.len() as libc::c_int) };
    buf.truncate(usize::try_from(n).unwrap_or(0));
    let text = clean(&String::from_utf8_lossy(&buf));
    let none = || pick("Подключите флешку или карту памяти", "Connect a USB stick or a memory card", "Під'єднайте флешку або картку пам'яті").to_string();
    for volume in disk::plugged() {
        let Ok(m) = disk::mount_plugged(&volume, true) else { continue };
        let name = "favor-boot-log.txt";
        if fs::write(m.path().join(name), &text).is_ok() {
            return Ok(name.into());
        }
    }
    Err(none())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn system(files: &[(&str, &str)]) -> tempfile::TempDir {
        let d = tempfile::tempdir().unwrap();
        for (n, t) in files {
            fs::write(d.path().join(n), t).unwrap();
        }
        d
    }

    fn read(d: &tempfile::TempDir, n: &str) -> Option<String> {
        fs::read_to_string(d.path().join(n)).ok()
    }

    #[test]
    fn the_system_before_stays_beside_the_new_one() {
        let d = system(&[(IMAGE, "one"), (PREVIOUS, "zero"), ("favor-rootfs.sqsh.new", "two"), ("favor-rootfs.sqsh.pending", "late")]);
        put_in_place(d.path()).unwrap();
        assert_eq!((read(&d, IMAGE).as_deref(), read(&d, PREVIOUS).as_deref(), read(&d, "favor-rootfs.sqsh.pending")), (Some("two"), Some("one"), None));
        take_back(d.path());
        assert_eq!((read(&d, IMAGE).as_deref(), read(&d, PREVIOUS)), (Some("one"), None));
    }

    #[test]
    fn going_back_can_be_undone() {
        let d = system(&[(IMAGE, "two"), (PREVIOUS, "one")]);
        swap(d.path()).unwrap();
        assert_eq!((read(&d, IMAGE).as_deref(), read(&d, PREVIOUS).as_deref()), (Some("one"), Some("two")));
        // The present one may be gone.
        fs::remove_file(d.path().join(IMAGE)).unwrap();
        swap(d.path()).unwrap();
        assert_eq!((read(&d, IMAGE).as_deref(), read(&d, PREVIOUS)), (Some("two"), None));
        assert!(swap(d.path()).is_err());
        assert_eq!(read(&d, IMAGE).as_deref(), Some("two"), "a swap that fails changes nothing");
    }

    #[test]
    fn without_its_kernel_the_version_before_does_not_come_back() {
        let no = || Err("the disk is gone".to_string());
        let d = system(&[(IMAGE, "two"), (PREVIOUS, "one")]);
        assert!(swapped(d.path(), no).is_err());
        assert_eq!((read(&d, IMAGE).as_deref(), read(&d, PREVIOUS).as_deref()), (Some("two"), Some("one")));
        swapped(d.path(), || Ok(())).unwrap();
        assert_eq!((read(&d, IMAGE).as_deref(), read(&d, PREVIOUS).as_deref()), (Some("one"), Some("two")));
        let d = system(&[(PREVIOUS, "one")]);
        assert!(swapped(d.path(), no).is_err());
        assert_eq!((read(&d, IMAGE), read(&d, PREVIOUS).as_deref()), (None, Some("one")));
    }

    #[test]
    fn a_file_without_a_list_is_unsigned_and_a_false_list_is_an_error() {
        let d = system(&[("f", "hsqs....")]);
        let f = d.path().join("f");
        let no = |_: u64, _: u64| {};
        assert_eq!(proves(&receive::Proof::default(), &f, no), Ok(false));
        assert_eq!(proves(&receive::Proof { sums: b"x".to_vec(), signature: String::new() }, &f, no), Ok(false));
        assert!(proves(&receive::Proof { sums: b"x  f".to_vec(), signature: "00".repeat(64) }, &f, no).is_err());
        assert!(is_system(&f) && !is_system(d.path()));
    }

    #[test]
    fn without_room_the_system_stays_as_it_came() {
        let d = system(&[("a", "12345"), ("image", "hsqs")]);
        fs::create_dir(d.path().join("sub")).unwrap();
        fs::write(d.path().join("sub/b"), "123").unwrap();
        fs::hard_link(d.path().join("a"), d.path().join("sub/same")).unwrap();
        std::os::unix::fs::symlink("a", d.path().join("link")).unwrap();
        assert_eq!(bytes_in(d.path()), 12);
        let tell: Tell = Arc::new(|_| {});
        let image = d.path().join("image");
        assert!(unpack(&image, d.path(), SPARE + 11, &mut Meter::new(&tell)).unwrap_err().contains("needed"));
        // Nor does a failure touch it.
        assert!(unpack(&image, d.path(), SPARE + 12, &mut Meter::new(&tell)).is_err());
        assert_eq!(read(&d, "image").as_deref(), Some("hsqs"));
        assert_eq!(fs::read_dir(d.path()).unwrap().count(), 4);
    }

    #[test]
    fn a_journal_does_not_name_the_device() {
        let t = clean("[ 0.0] cmdline: a=b androidboot.serialno=1234abcd androidboot.cpuid=0x55 quiet\nwlan0: mac 02:fa:70:05:00:01, ok");
        assert_eq!(t, "[ 0.0] cmdline: a=b androidboot.serialno=* androidboot.cpuid=* quiet\nwlan0: mac **:**:**:**:**:** ok\n");
    }
}
