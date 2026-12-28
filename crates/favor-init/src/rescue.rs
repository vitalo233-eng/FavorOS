//! The recovery inside the boot image of a phone: a system of its own in `/rescue.sqsh`, opened
//! only when it is needed. Its program, `favor-rescue`, does the work; here are the way to it, its
//! drivers and what follows when it ends.

use std::ffi::CString;
use std::fs;
use std::os::fd::AsRawFd;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{Duration, Instant};

use favor_sys::phone_boot::{self, Board, Unsealed};

use crate::{mount_fs, partitions_named, peek_ext4, trial_usb, umount_fs};

const IMAGE: &str = "/rescue.sqsh";
const ROOT: &str = "/rescue/root";
/// Left on the system partition by Settings: the next start opens the recovery, once.
const ASKED: &str = "system/recovery-next";
const FIRMWARE: &str = "/sys/module/firmware_class/parameters/path";

const KEY_VOLUMEUP: usize = 115;

fn pressed(keys: &[u8], key: usize) -> bool {
    keys.get(key / 8).is_some_and(|b| b & (1 << (key % 8)) != 0)
}

/// Whether it opens before the system is even looked for: this image lies on the recovery partition,
/// or came over the cable to be tried and must open nothing for writing.
pub fn comes_first() -> bool {
    fs::read_to_string("/proc/cmdline").is_ok_and(|c| first(&c))
}

fn first(cmdline: &str) -> bool {
    cmdline.split_whitespace().any(|w| w == phone_boot::RECOVERY) || phone_boot::only_looks(cmdline)
}

/// Whether volume up is held right now.
pub fn button_held() -> bool {
    fs::read_dir("/dev/input").into_iter().flatten().flatten().any(|e| {
        let Ok(f) = fs::File::open(e.path()) else { return false };
        let mut keys = [0u8; 96];
        // SAFETY: EVIOCGKEY(96) writes at most 96 bytes.
        let n = unsafe { libc::ioctl(f.as_raw_fd(), 0x8060_4518u32 as _, keys.as_mut_ptr()) };
        n >= 0 && pressed(&keys, KEY_VOLUMEUP)
    })
}

/// Lies there while a backup is being put on the partition (favor-rescue, copies.rs).
const UNFINISHED: &str = "restore-unfinished";

/// Whether the system asked for the recovery; the wish is good for one start. Half a backup is no
/// system: with one the recovery opens every time.
pub fn asked_for(dev: &str) -> bool {
    let at = "/mnt/asked";
    let _ = fs::create_dir_all(at);
    if !peek_ext4(dev, at) {
        return false;
    }
    let asked = Path::new(at).join(ASKED).is_file();
    let half = Path::new(at).join(UNFINISHED).exists();
    umount_fs(at);
    if half {
        return true;
    }
    if asked && mount_fs(dev, at, "ext4", 0, None) {
        let _ = fs::remove_file(Path::new(at).join(ASKED));
        umount_fs(at);
    }
    asked
}

/// A system on a stick or a card, as favor-rescue found it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Outside {
    /// Below `/dev`.
    pub node: String,
    id: String,
    /// What the drive calls itself.
    name: String,
}

/// Which system is to start.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Chosen {
    /// None: the one in the memory of the device.
    pub outside: Option<Outside>,
    /// A person said so, and it is the same next time.
    by_hand: bool,
}

pub enum After {
    Start(Chosen),
    FavorBoot,
}

/// Said by favor-rescue when it ends: `by-hand NODE ID NAME`, `by-itself` or `by-hand` alone for the
/// memory of the device.
const CHOSEN: &str = "run/start-from";

impl Chosen {
    fn parse(text: &str) -> Self {
        let mut w = text.trim().splitn(4, ' ');
        let by_hand = w.next() == Some("by-hand");
        let plain = |s: &&str| !s.is_empty() && s.bytes().all(|b| b.is_ascii_alphanumeric());
        let outside = match (w.next().filter(plain), w.next().filter(plain), w.next()) {
            (Some(node), Some(id), name) => Some(Outside { node: node.into(), id: id.into(), name: name.unwrap_or("").into() }),
            _ => None,
        };
        Self { outside, by_hand }
    }

    fn read() -> Self {
        Self::parse(&fs::read_to_string(Path::new(ROOT).join(CHOSEN)).unwrap_or_default())
    }
}

impl Outside {
    pub fn dev(&self) -> String {
        format!("/dev/{}", self.node)
    }

    /// It is still the drive that was chosen.
    pub fn is_there(&self) -> bool {
        let dev = PathBuf::from(self.dev());
        favor_sys::board_kernel::label(&dev).as_deref() == Some(crate::PHONE_LABEL) && favor_sys::board_kernel::id(&dev).as_ref() == Some(&self.id)
    }
}

/// On the partition of the device: the drive whose system starts, and its name for the menu. It is
/// not there for the memory of the device itself.
const START_FROM: &str = "system/start-from";

/// Keeps the choice of a person in the system partition `dev`, open for writing at this moment.
pub fn remember(dev: &str, chosen: &Chosen) {
    let at = "/mnt/asked";
    let _ = fs::create_dir_all(at);
    if !chosen.by_hand || !peek_ext4(dev, at) {
        return;
    }
    let new = chosen.outside.as_ref().map(|o| format!("{}\n{}\n", o.id, o.name));
    let same = fs::read_to_string(Path::new(at).join(START_FROM)).ok() == new;
    umount_fs(at);
    if same || !mount_fs(dev, at, "ext4", 0, None) {
        return;
    }
    let file = Path::new(at).join(START_FROM);
    let _ = match new {
        Some(text) => fs::write(&file, text),
        None => fs::remove_file(&file),
    };
    umount_fs(at);
}

/// It is open already: the menu came first.
static OPEN: AtomicBool = AtomicBool::new(false);
static STARTED: AtomicBool = AtomicBool::new(false);

fn open() -> bool {
    if OPEN.load(Ordering::SeqCst) {
        return true;
    }
    for d in ["/rescue/ro", "/rescue/rw", ROOT] {
        let _ = fs::create_dir_all(d);
    }
    let mounted = Command::new("/bin/mount").args(["-t", "squashfs", "-o", "loop,ro", IMAGE, "/rescue/ro"]).status().is_ok_and(|s| s.success())
        && mount_fs("tmpfs", "/rescue/rw", "tmpfs", 0, None)
        && fs::create_dir_all("/rescue/rw/upper").and_then(|()| fs::create_dir_all("/rescue/rw/work")).is_ok()
        && mount_fs("overlay", ROOT, "overlay", 0, Some("lowerdir=/rescue/ro,upperdir=/rescue/rw/upper,workdir=/rescue/rw/work"));
    if !mounted {
        return false;
    }
    for (what, dir) in [("proc", "proc"), ("sysfs", "sys"), ("devtmpfs", "dev"), ("tmpfs", "run"), ("tmpfs", "tmp")] {
        let at = format!("{ROOT}/{dir}");
        let _ = fs::create_dir_all(&at);
        mount_fs(what, &at, what, 0, None);
    }
    // The kernel looks for firmware in the root of this process, which has none for Wi-Fi.
    let _ = fs::write(FIRMWARE, format!("{ROOT}/usr/lib/firmware"));
    OPEN.store(true, Ordering::SeqCst);
    true
}

/// What the recovery started (SSH, Wi-Fi) would hold its port or card against the system.
fn end_all_inside(proc: &Path, root: &Path) -> usize {
    let inside = fs::read_dir(proc).into_iter().flatten().flatten().filter_map(|e| {
        let pid: i32 = e.file_name().to_str()?.parse().ok()?;
        fs::read_link(e.path().join("root")).is_ok_and(|r| r.starts_with(root)).then_some(pid)
    });
    // SAFETY: a signal to a process that lives in the folder of the recovery; never 1 or 0.
    inside.filter(|pid| *pid > 1 && unsafe { libc::kill(*pid, libc::SIGKILL) } == 0).count()
}

fn close() {
    for _ in 0..20 {
        if end_all_inside(Path::new("/proc"), Path::new(ROOT)) == 0 {
            break;
        }
        std::thread::sleep(Duration::from_millis(50));
        // SAFETY: takes back the ended ones; what they left is our child now.
        while unsafe { libc::waitpid(-1, std::ptr::null_mut(), libc::WNOHANG) } > 0 {}
    }
    let _ = fs::write(FIRMWARE, "\0");
    for at in ["tmp", "run", "dev", "sys", "proc"].map(|d| format!("{ROOT}/{d}")).iter().map(String::as_str).chain([ROOT, "/rescue/rw", "/rescue/ro"]) {
        let Ok(c) = CString::new(at) else { continue };
        // SAFETY: a valid string; what is still in use goes away with its last user.
        unsafe { libc::umount2(c.as_ptr(), libc::MNT_DETACH) };
    }
    OPEN.store(false, Ordering::SeqCst);
    STARTED.store(false, Ordering::SeqCst);
}

fn inside(program: &str, args: &[&str]) -> Command {
    let mut c = Command::new("/bin/busybox");
    c.args(["chroot", ROOT, program]).args(args).env("PATH", "/usr/sbin:/usr/bin").env("HOME", "/run").stdin(Stdio::null());
    c
}

/// Drivers by name, in this order, before those the devices ask for: nothing asks for some of them.
const DRIVERS: &str = "etc/favor-rescue/modules";

/// Those of them the menu at the start needs: the touch screen. The rest would only cost time.
const MENU_DRIVERS: &str = "etc/favor-rescue/menu-modules";

/// A script for what else a device needs: a touch screen that is read by a program, say. It ends at
/// once, what it leaves running ends with the recovery.
const START: &str = "etc/favor-rescue/start";

fn listed(list: &str) {
    if Path::new(ROOT).join(START).is_file() && !STARTED.swap(true, Ordering::SeqCst) {
        let _ = inside("busybox", &["sh", &format!("/{START}")]).stdout(Stdio::null()).stderr(Stdio::null()).status();
    }
    let listed = fs::read_to_string(Path::new(ROOT).join(list)).unwrap_or_default();
    for name in listed.lines().filter(|l| !l.is_empty()) {
        let _ = inside("busybox", &["modprobe", "-q", "-b", name]).stdout(Stdio::null()).stderr(Stdio::null()).status();
    }
}

/// Loads the drivers the recovery brings for what this device has: touch screen, Wi-Fi.
fn drivers() {
    listed(DRIVERS);
    // A driver makes devices for the next one.
    for _ in 0..4 {
        let mut wanted = Vec::new();
        collect(Path::new("/sys/devices"), 0, &mut wanted);
        wanted.sort();
        wanted.dedup();
        for name in &wanted {
            let _ = inside("busybox", &["modprobe", "-q", "-b", name]).stdout(Stdio::null()).stderr(Stdio::null()).status();
        }
        std::thread::sleep(Duration::from_millis(1500));
    }
}

fn collect(dir: &Path, depth: u8, out: &mut Vec<String>) {
    if depth > 14 {
        return;
    }
    for e in fs::read_dir(dir).into_iter().flatten().flatten() {
        if e.file_name() == "modalias" {
            if let Ok(t) = fs::read_to_string(e.path()) {
                // Without a driver only: the others are at work already.
                if !dir.join("driver").exists() && !t.trim().is_empty() {
                    out.push(t.trim().to_string());
                }
            }
        } else if e.file_type().is_ok_and(|t| t.is_dir()) {
            collect(&e.path(), depth + 1, out);
        }
    }
}

/// The menu goes on by itself 30 seconds after the last touch. One that stands longer than this
/// hangs (a screen that does not answer), and the system starts without it.
const MENU_ENDS: Duration = Duration::from_secs(120);

/// The answer of a program, or none when it failed or did not end in time.
fn ended(mut program: Command, limit: Duration) -> Option<i32> {
    let mut child = program.spawn().ok()?;
    let until = Instant::now() + limit;
    while Instant::now() < until {
        match child.try_wait() {
            Ok(None) => std::thread::sleep(Duration::from_millis(20)),
            Ok(Some(status)) => return status.code(),
            Err(_) => return None,
        }
    }
    // Not waited for: it may be stuck in a driver.
    let _ = child.kill();
    None
}

/// The menu before the system: for some seconds on the screen, then the system starts by itself.
/// Without a recovery in the image, or when it does not run, the system of the device starts at once.
pub fn menu() -> After {
    if !Path::new(IMAGE).is_file() || !open() {
        close();
        return After::Start(Chosen::default());
    }
    let _ = fs::remove_file(Path::new(ROOT).join(CHOSEN));
    std::thread::spawn(|| listed(MENU_DRIVERS));
    let mut chosen = Chosen::default();
    match ended(inside("/usr/bin/favor-rescue", &["--menu"]), MENU_ENDS) {
        Some(14) => return After::FavorBoot,
        Some(11) => crate::power::now(libc::RB_AUTOBOOT, None),
        Some(12) => crate::power::now(libc::RB_POWER_OFF, None),
        Some(10) => chosen = Chosen::read(),
        other => println!("[favor-init] Menu: {other:?}"),
    }
    let processors = Path::new("/sys/class/remoteproc");
    let began = Instant::now();
    while sound_processor_comes(processors) && began.elapsed() < Duration::from_secs(4) {
        std::thread::sleep(Duration::from_millis(50));
    }
    close();
    After::Start(chosen)
}

/// The processor that looks after USB and the battery reads its firmware from the recovery: that
/// must not close in the middle of it.
fn sound_processor_comes(class: &Path) -> bool {
    fs::read_dir(class).into_iter().flatten().flatten().any(|e| {
        let say = |f: &str| fs::read_to_string(e.path().join(f)).unwrap_or_default().trim().to_string();
        say("name") == "adsp" && say("state") == "offline"
    })
}

/// Returns when the person wants a system to start; every other end is the end of this start.
/// None: there is no recovery in this boot image, or it does not run.
pub fn run() -> Option<Chosen> {
    println!("[favor-init] Recovery");
    if !Path::new(IMAGE).is_file() || !open() {
        close();
        return None;
    }
    let _ = fs::remove_file(Path::new(ROOT).join(CHOSEN));
    std::thread::spawn(drivers);
    std::thread::spawn(trial_usb::cable);
    if Path::new(ROOT).join("root/.ssh/authorized_keys").is_file() {
        remote();
    }
    let mut failed = 0;
    while failed < 3 {
        let code = inside("/usr/bin/favor-rescue", &[]).status().ok().and_then(|s| s.code());
        match code {
            Some(10) => {
                let chosen = Chosen::read();
                close();
                return Some(chosen);
            }
            Some(11) => crate::power::now(libc::RB_AUTOBOOT, None),
            Some(12) => crate::power::now(libc::RB_POWER_OFF, None),
            Some(13) => crate::power::now(libc::RB_AUTOBOOT, Some("bootloader")),
            other => {
                failed += 1;
                println!("[favor-init] Recovery: {other:?}");
            }
        }
    }
    close();
    None
}

/// Processors (modem, sensors) whose driver came with the menu or the recovery, which have the
/// firmware of one of them only: the others gave up. The system has it, their driver begins anew.
pub fn start_the_other_processors(class: &Path) -> usize {
    let resting = fs::read_dir(class).into_iter().flatten().flatten().filter(|e| fs::read_to_string(e.path().join("state")).is_ok_and(|s| s.trim() == "offline"));
    resting
        .filter(|e| {
            let Ok(device) = fs::canonicalize(e.path().join("device")) else { return false };
            let (Ok(driver), Some(name)) = (fs::canonicalize(device.join("driver")), device.file_name()) else { return false };
            let name = name.as_encoded_bytes();
            fs::write(driver.join("unbind"), name).is_ok() && fs::write(driver.join("bind"), name).is_ok()
        })
        .count()
}

/// Only in an image its builder put a key into: SSH by that key, over the cable or Wi-Fi.
fn remote() {
    let _ = inside("/usr/sbin/dropbear", &["-R", "-s", "-p", "22"]).stdout(Stdio::null()).stderr(Stdio::null()).status();
}

/// How the battery was when the running system ended; the first stage cannot ask it. Good for one
/// start.
const POWER: &str = "restart-power";
/// Below this a device may go out in the middle of a writing.
const LOW: u8 = 20;

/// Said by the running system on its way out, for `kernel_follows`.
pub fn tell_power(system: &Path) {
    if !system.is_dir() || phone_boot::slot(&phone_boot::told().unwrap_or_default()).is_none() {
        return;
    }
    if let Some(text) = power_now(Path::new("/sys/class/power_supply")) {
        let _ = fs::write(system.join(POWER), text);
    }
}

fn power_now(supplies: &Path) -> Option<String> {
    fs::read_dir(supplies).ok()?.flatten().find_map(|e| {
        let say = |f: &str| fs::read_to_string(e.path().join(f)).unwrap_or_default().trim().to_string();
        // Mice and pens have batteries too.
        if say("type") != "Battery" || say("scope") == "Device" {
            return None;
        }
        let level: u8 = say("capacity").parse().ok()?;
        Some(format!("{level} {}\n", if matches!(say("status").as_str(), "Charging" | "Full") { "charging" } else { "battery" }))
    })
}

fn enough_power(said: &str) -> bool {
    let mut w = said.split_whitespace();
    let level = w.next().and_then(|l| l.parse::<u8>().ok());
    level.is_some_and(|l| l >= LOW) || (level.is_some() && w.next() == Some("charging"))
}

#[derive(Debug, PartialEq, Eq)]
enum Way {
    /// The kernel in the partition is the one of this system.
    Nothing,
    Write,
    /// The system before, whose kernel is still in the partition, starts once more.
    Before,
}

/// `fits`: the kernel in the partition is the one of the system before.
fn way(same: bool, safe: bool, fits: bool) -> Way {
    match (same, safe, fits) {
        (true, ..) => Way::Nothing,
        // With no system that fits the present kernel there is nothing better than to write.
        (_, true, _) | (_, _, false) => Way::Write,
        _ => Way::Before,
    }
}

const NOW: &str = "favor-rootfs.sqsh";
const PREVIOUS: &str = "favor-rootfs.sqsh.prev";

/// The system before takes its place back. The other one waits for the next start (`later`), or is
/// put aside.
fn bring_back(system: &Path, later: bool) -> bool {
    let aside = system.join(if later { "favor-rootfs.sqsh.pending" } else { "favor-rootfs.sqsh.failed" });
    let _ = fs::remove_file(&aside);
    if fs::rename(system.join(NOW), &aside).is_err() {
        return false;
    }
    if fs::rename(system.join(PREVIOUS), system.join(NOW)).is_err() {
        let _ = fs::rename(&aside, system.join(NOW));
        return false;
    }
    let (pending, applied) = (system.join("update-pending.toml"), system.join("update-applied.toml"));
    let _ = if later { fs::rename(applied, pending) } else { fs::remove_file(applied) };
    let _ = fs::File::open(system).and_then(|d| d.sync_all());
    true
}

/// Whether the kernel in the partition is the one of the system before.
fn fits_before(system: &Path, part: &Path) -> bool {
    let at = "/mnt/before";
    let _ = fs::create_dir_all(at);
    let image = system.join(PREVIOUS);
    if !image.is_file() || !Command::new("/bin/mount").args(["-t", "squashfs", "-o", "loop,ro"]).arg(&image).arg(at).status().is_ok_and(|s| s.success()) {
        return false;
    }
    let fits = Board::of_this_device(&Path::new(at).join(phone_boot::BOARDS), &phone_boot::compatible())
        .is_some_and(|(board, dir)| phone_boot::same_head(&dir.join(format!("{}.img", board.boot)), part));
    umount_fs(at);
    fits
}

/// The boot partitions of this slot follow the system that is about to start (`/mnt/ro`): the
/// kernel there fits the drivers in it. Restarts the device after a change. `true`: another system
/// has taken the place of this one and is to be opened instead.
///
/// Only a partition that already holds our boot image is ever changed here: whoever starts
/// FavorOS from memory next to another system keeps that one. A device that goes out in the
/// middle of the writing does not start by itself any more, so it is done only with our recovery
/// in its own partition, or with enough power.
pub fn kernel_follows(root: &Path, system: &Path) -> bool {
    let said = fs::read_to_string(system.join(POWER)).unwrap_or_default();
    let _ = fs::remove_file(system.join(POWER));
    let Some((board, dir)) = Board::of_this_device(&root.join(phone_boot::BOARDS), &phone_boot::compatible()) else { return false };
    let image = dir.join(format!("{}.img", board.boot));
    let cmdline = phone_boot::told().unwrap_or_default();
    let Some(slot) = phone_boot::slot(&cmdline) else { return false };
    let one = |name: &str| match &partitions_named(&format!("{name}{slot}"))[..] {
        [dev] => Some(dev.clone()),
        _ => None,
    };
    let set: Option<Vec<(PathBuf, PathBuf)>> = board.parts().iter().map(|n| Some((dir.join(format!("{n}.img")), PathBuf::from(one(n)?)))).collect();
    let Some(set) = set else { return false };
    let part = set[0].1.as_path();
    if !phone_boot::ours_or_torn(part) || !phone_boot::ours(&image) {
        return false;
    }
    let recovery = !board.recovery.is_empty() && one(&board.recovery).is_some_and(|r| phone_boot::holds_recovery(Path::new(&r)));
    let same = phone_boot::same_head(&image, part);
    let safe = recovery || enough_power(&said);
    match way(same, safe, !same && !safe && fits_before(system, part)) {
        Way::Nothing => return false,
        Way::Before => {
            println!("[favor-init] Phone: too little power to change the kernel ({}): the update waits for the next start", said.trim());
            return bring_back(system, true);
        }
        Way::Write => {}
    }
    println!("[favor-init] Phone: the kernel follows the system");
    let open: Result<Vec<Unsealed>, _> = set.iter().map(|(_, p)| Unsealed::new(&p.file_name().unwrap_or_default().to_string_lossy())).collect();
    let done = open.map_err(|e| e.to_string()).and_then(|_open| phone_boot::write(&set));
    match done {
        Ok(()) => crate::power::now(libc::RB_AUTOBOOT, None),
        Err(e) => {
            println!("[favor-init] Phone: kernel: {e}");
            fits_before(system, part) && bring_back(system, false)
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_menu_that_hangs_does_not_hold_the_start() {
        let run = |script: &str, ms: u64| {
            let mut c = Command::new("sh");
            c.args(["-c", script]);
            ended(c, Duration::from_millis(ms))
        };
        assert_eq!(run("exit 14", 5000), Some(14));
        let begun = Instant::now();
        assert_eq!(run("exec sleep 20", 100), None);
        assert!(begun.elapsed() < Duration::from_secs(5));
        assert_eq!(ended(Command::new("/no/such/program"), Duration::from_secs(1)), None);
    }

    #[test]
    fn the_choice_is_read_and_nothing_else_becomes_a_device() {
        let out = |node: &str, id: &str, name: &str| Some(Outside { node: node.into(), id: id.into(), name: name.into() });
        assert_eq!(Chosen::parse("by-hand sda1 00ff SanDisk Ultra Fit\n"), Chosen { outside: out("sda1", "00ff", "SanDisk Ultra Fit"), by_hand: true });
        assert_eq!(Chosen::parse("by-itself mmcblk0p1 00ff "), Chosen { outside: out("mmcblk0p1", "00ff", ""), by_hand: false });
        assert_eq!(Chosen::parse("by-hand"), Chosen { outside: None, by_hand: true });
        for bad in ["", "by-hand ../sda 00ff x", "by-hand sda1"] {
            assert_eq!(Chosen::parse(bad).outside, None, "{bad}");
        }
    }

    #[test]
    fn processors_without_firmware_begin_anew() {
        let d = tempfile::tempdir().unwrap();
        let (class, driver) = (d.path().join("class"), d.path().join("driver"));
        fs::create_dir_all(&driver).unwrap();
        for (n, name, state) in [("remoteproc0", "adsp", "running"), ("remoteproc1", "slpi", "offline")] {
            let device = d.path().join(format!("{name}.remoteproc"));
            fs::create_dir_all(&device).unwrap();
            fs::create_dir_all(class.join(n)).unwrap();
            fs::write(class.join(n).join("state"), format!("{state}\n")).unwrap();
            fs::write(class.join(n).join("name"), format!("{name}\n")).unwrap();
            std::os::unix::fs::symlink(&device, class.join(n).join("device")).unwrap();
            std::os::unix::fs::symlink(&driver, device.join("driver")).unwrap();
        }
        assert!(!sound_processor_comes(&class));
        assert_eq!(start_the_other_processors(&class), 1);
        assert_eq!(fs::read_to_string(driver.join("bind")).unwrap(), "slpi.remoteproc");
        fs::write(class.join("remoteproc0/state"), "offline\n").unwrap();
        assert!(sound_processor_comes(&class));
        assert_eq!(start_the_other_processors(&d.path().join("none")), 0);
    }

    #[test]
    fn a_trial_opens_it_before_the_system() {
        for (line, opens) in [("quiet favoros.installed=name:userdata", false), ("favoros.installed=name:userdata favoros.look", true), ("favoros.recovery panic=30", true)] {
            assert_eq!(super::first(line), opens, "{line}");
        }
    }

    #[test]
    fn only_what_lives_in_the_recovery_ends_with_it() {
        let mut other = Command::new("sleep").arg("30").spawn().unwrap();
        let mut ours = Command::new("sleep").arg("30").spawn().unwrap();
        let d = tempfile::tempdir().unwrap();
        for (pid, root) in [(ours.id(), "/rescue/root"), (other.id(), "/"), (1, "/rescue/root")] {
            fs::create_dir(d.path().join(pid.to_string())).unwrap();
            std::os::unix::fs::symlink(root, d.path().join(pid.to_string()).join("root")).unwrap();
        }
        assert_eq!(end_all_inside(d.path(), Path::new("/rescue/root")), 1);
        assert!(!ours.wait().unwrap().success());
        assert!(other.try_wait().unwrap().is_none());
        let _ = other.kill();
        let _ = other.wait();
    }

    #[test]
    fn a_held_button_is_one_bit() {
        let mut keys = [0u8; 96];
        assert!(!pressed(&keys, KEY_VOLUMEUP));
        keys[14] = 1 << 3;
        assert!(pressed(&keys, KEY_VOLUMEUP) && !pressed(&keys, 114) && !pressed(&keys, 9999));
    }

    #[test]
    fn only_devices_without_a_driver_want_one() {
        let d = tempfile::tempdir().unwrap();
        for (dev, alias, driver) in [("a", "of:Nfts", false), ("a/b", "pci:v1", true), ("c", "", false)] {
            fs::create_dir_all(d.path().join(dev)).unwrap();
            fs::write(d.path().join(dev).join("modalias"), format!("{alias}\n")).unwrap();
            if driver {
                fs::create_dir(d.path().join(dev).join("driver")).unwrap();
            }
        }
        let mut out = Vec::new();
        collect(d.path(), 0, &mut out);
        assert_eq!(out, ["of:Nfts"]);
    }

    #[test]
    fn the_kernel_changes_only_with_a_way_back_or_enough_power() {
        let d = tempfile::tempdir().unwrap();
        let supply = |name: &str, of: &[(&str, &str)]| {
            fs::create_dir_all(d.path().join(name)).unwrap();
            for (f, t) in of {
                fs::write(d.path().join(name).join(f), format!("{t}\n")).unwrap();
            }
        };
        assert_eq!(power_now(d.path()), None);
        supply("pen", &[("type", "Battery"), ("scope", "Device"), ("capacity", "90"), ("status", "Full")]);
        supply("usb", &[("type", "USB")]);
        assert_eq!(power_now(d.path()), None);
        supply("bat", &[("type", "Battery"), ("capacity", "12"), ("status", "Discharging")]);
        let low = power_now(d.path()).unwrap();
        assert!(!enough_power(&low) && !enough_power("") && !enough_power("charging"));
        supply("bat", &[("status", "Charging")]);
        assert!(enough_power(&power_now(d.path()).unwrap()));
        assert!(enough_power("20 battery\n") && !enough_power("19 battery\n"));

        assert_eq!(way(true, false, false), Way::Nothing);
        assert_eq!(way(false, true, true), Way::Write);
        assert_eq!(way(false, false, true), Way::Before);
        assert_eq!(way(false, false, false), Way::Write, "nothing else would run with this kernel");
    }

    #[test]
    fn an_update_without_its_kernel_waits_or_is_put_aside() {
        let make = |files: &[(&str, &str)]| {
            let d = tempfile::tempdir().unwrap();
            for (n, t) in files {
                fs::write(d.path().join(n), t).unwrap();
            }
            d
        };
        let read = |d: &tempfile::TempDir, n: &str| fs::read_to_string(d.path().join(n)).ok();
        let d = make(&[(NOW, "two"), (PREVIOUS, "one"), ("update-applied.toml", "2")]);
        assert!(bring_back(d.path(), true));
        assert_eq!((read(&d, NOW).as_deref(), read(&d, "favor-rootfs.sqsh.pending").as_deref(), read(&d, PREVIOUS)), (Some("one"), Some("two"), None));
        assert_eq!((read(&d, "update-pending.toml").as_deref(), read(&d, "update-applied.toml")), (Some("2"), None));
        let d = make(&[(NOW, "two"), (PREVIOUS, "one"), ("update-applied.toml", "2")]);
        assert!(bring_back(d.path(), false));
        assert_eq!((read(&d, NOW).as_deref(), read(&d, "favor-rootfs.sqsh.failed").as_deref(), read(&d, "favor-rootfs.sqsh.pending")), (Some("one"), Some("two"), None));
        // Without a system before everything stays.
        let d = make(&[(NOW, "two")]);
        assert!(!bring_back(d.path(), true));
        assert_eq!(read(&d, NOW).as_deref(), Some("two"));
    }
}
