//! Standalone PID 1 (`/init` & `/sbin/favor-init`) for FavorOS.
//!
//! Two-stage modern OS boot:
//! - **Stage 1 (initramfs `/init`):** mounts `/dev/vda` (`favor-rootfs.sqsh` SquashFS + writable
//!   `OverlayFS` layer) and `switch_root`s cleanly into `/sbin/favor-init` as PID 1.
//! - **Stage 2 (full OS `/sbin/favor-init`):** starts `mdev` hotplug, loads Ring 0 kernel modules
//!   (`favor_nt.ko` + `binfmt_pe.ko`), mounts persistent `ext4 casefold` Drive `C:\` (`/dev/vdb`),
//!   brings up networking (`eth0` + DHCP via dhcpcd), verifies `/dev/ntsync`, GPU, Audio, and bundled
//!   Win32 runtime (Wine 10.0 + DXVK 2.6 + VKD3D), and launches the graphical desktop session
//!   (`favor-comp` with the built-in shell) alongside the console.

use std::ffi::CString;
use std::fs::{self, OpenOptions};
use std::os::unix::fs::PermissionsExt;
use std::os::unix::io::AsRawFd;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use favor_fwcore::{apply_firewall_config, FirewallConfig};
use favor_sysroot::WinSysroot;

mod console_gate;
mod hang_guard;
mod kernel_crash;
mod ld_cache;
mod neural_module;
mod pci_latency;
mod rescue;
mod sensor_hub;
mod tb323fu;
mod trial_usb;
mod usb_quirks;
mod wifi;

const BINFMT_PE_RULE: &str = ":FavorOS-PE:M::MZ::/usr/bin/favor-exec:OC\n";
/// Linux programs of PCs on ARM devices: through FEX (os-builder/arm64/build-fex-linux.sh). F: the
/// kernel keeps the translator open, so it also starts programs inside containers; P, O, C: the
/// program keeps its name, may be unreadable and keeps its set-user-ID bit (sudo).
const X86_TRANSLATOR: &str = "/usr/lib/favoros/x86/FEX";
const BINFMT_X86: [(&str, &str, &str); 2] = [
    (
        "FavorOS-x86-64",
        r"\x7fELF\x02\x01\x01\x00\x00\x00\x00\x00\x00\x00\x00\x00\x02\x00\x3e\x00",
        r"\xff\xff\xff\xff\xff\xfe\xfe\x00\x00\x00\x00\xff\xff\xff\xff\xff\xfe\xff\xff\xff",
    ),
    (
        "FavorOS-x86",
        r"\x7fELF\x01\x01\x01\x00\x00\x00\x00\x00\x00\x00\x00\x00\x02\x00\x03\x00",
        r"\xff\xff\xff\xff\xff\xfe\xfe\x00\x00\x00\x00\xff\xff\xff\xff\xff\xfe\xff\xff\xff",
    ),
];
const MS_RDONLY: libc::c_ulong = 1;

fn main() {
    let pid = unsafe { libc::getpid() };
    if pid != 1 {
        eprintln!("[favor-init] Запущен не как PID 1 (текущий PID={pid}). Выход.");
        return;
    }
    // The boot loader's first program may leave a search path of its own (busybox: only /bin), and
    // then tools called by name are "not found". Set before any thread starts.
    std::env::set_var("PATH", "/usr/sbin:/usr/bin:/sbin:/bin");

    // Stage 1: If booting from early initramfs (no /etc/favor-stage2 marker yet),
    // assemble any installed MD RAID arrays (RAID 0/1/5/10), locate either an installed
    // FavorOS volume (/dev/md0 or NVMe/disk with /system/favor-rootfs.sqsh) OR live /dev/vda,
    // mount SquashFS + OverlayFS, and switch_root!
    if !Path::new("/etc/favor-stage2").exists() && !Path::new("/etc/winos-stage2").exists() {
        mount_fs("proc", "/proc", "proc", 0, None);
        mount_fs("sysfs", "/sys", "sysfs", 0, None);
        mount_fs("devtmpfs", "/dev", "devtmpfs", 0, None);

        // Option 1 (e.g. TB323FU / ARM64 ext4 root switched into by an external initramfs):
        // If `/` is already a persistent ext4 volume containing `/system/favor-rootfs.sqsh`
        // (or `.pending`), apply atomic OTA swap + `.prev` rollback right here, mount SquashFS +
        // OverlayFS, preserve shared modules/firmware/tb323fu config, and `pivot_root` into Stage 2!
        if Path::new("/system/favor-rootfs.sqsh").is_file()
            || Path::new("/system/favor-rootfs.sqsh.pending").is_file()
        {
            if try_pivot_root_local_installed() {
                return;
            }
        }

        // Set default homehost before mdadm assembly so homehost arrays assemble cleanly
        let host = "FavorOS-PC";
        unsafe {
            libc::sethostname(host.as_ptr() as *const libc::c_char, host.len());
        }

        if Path::new("/bin/mdev").exists() {
            let _ = Command::new("/bin/mdev").arg("-s").status();
        }
        if let Some(sha256) = trial_usb::wanted(&kernel_cmdline().unwrap_or_default()) {
            boot_trial_usb(&sha256);
        }
        if let Some(spec) = trial_spec(&kernel_cmdline().unwrap_or_default()) {
            boot_trial(&spec);
        }
        if let Some(name) = phone_partition(&kernel_cmdline().unwrap_or_default()) {
            boot_phone(&name);
        }
        // В режиме установки (live) чужие RAID-массивы не собираем: иначе они
        // занимают диски и переустановка поверх них падает с «Device or resource busy».
        let live_boot = kernel_cmdline()
            .map(|c| c.contains("favoros.live=1"))
            .unwrap_or(false);
        if !live_boot && Path::new("/sbin/mdadm").exists() {
            let _ = Command::new("/sbin/mdadm")
                .args(["--assemble", "--scan", "--run"])
                .stdout(Stdio::null())
                .stderr(Stdio::null())
                .status();
            if Path::new("/bin/mdev").exists() {
                let _ = Command::new("/bin/mdev").arg("-s").status();
            }
        }

        if Path::new("/bin/busybox").exists() {
            let cmdline = kernel_cmdline().unwrap_or_default();
            let live_requested = cmdline.contains("favoros.live=1");
            let iso_hint = cmdline
                .split_whitespace()
                .find_map(|tok| {
                    tok.strip_prefix("favoros.iso=")
                        .or_else(|| tok.strip_prefix("iso-scan/filename="))
                })
                .filter(|s| !s.is_empty())
                .map(|s| s.to_string());
            let forced_installed = cmdline
                .split_whitespace()
                .find_map(|tok| tok.strip_prefix("favoros.installed="))
                .map(|s| s.to_string());

            // Wait for USB/NVMe/CD-ROM block devices to enumerate (crucial on real PCs!): a USB
            // SSD behind UAS or a hub can take well over 8 s; booting from a stick waits up to 30 s.
            let attempts = if live_requested { 120 } else { 32 };
            for attempt in 0..attempts {
                if attempt > 0 {
                    std::thread::sleep(std::time::Duration::from_millis(250));
                    if Path::new("/bin/mdev").exists() {
                        let _ = Command::new("/bin/mdev").arg("-s").status();
                    }
                    if !live_boot && Path::new("/sbin/mdadm").exists() {
                        let _ = Command::new("/sbin/mdadm")
                            .args(["--assemble", "--scan", "--run"])
                            .stdout(Stdio::null())
                            .stderr(Stdio::null())
                            .status();
                        if Path::new("/bin/mdev").exists() {
                            let _ = Command::new("/bin/mdev").arg("-s").status();
                        }
                    }
                }

                // 1. Live USB / ISO / Ventoy boot path (when booted from UEFI flash drive / Ventoy / ISO)
                if live_requested {
                    if try_switch_root_live_media(iso_hint.as_deref(), internal_iso_ok(iso_hint.is_some(), attempt)) {
                        return;
                    }
                    continue;
                }

                // 2. Installed RAID / NVMe boot path (when favoros.installed=... or no live /dev/vda)
                let mut installed_candidates = Vec::new();
                if let Some(ref dev) = forced_installed {
                    if dev != "auto" {
                        installed_candidates.push(dev.clone());
                    }
                    // Ручная разметка: раздел C: может быть любым — ищем по GPT-имени (FavorOS и
                    // имена старых установок WiLi OS / WinOS).
                    for gpt_name in [
                        "FavorOS Drive C",
                        "WiLi OS Drive C",
                        "WinOS Drive C",
                        "tb323fu-favoros",
                        "baldur-root",
                        "baldur-root-sd",
                    ] {
                        for dev in partitions_named(gpt_name) {
                            if !installed_candidates.contains(&dev) {
                                installed_candidates.push(dev);
                            }
                        }
                    }
                    for md in ["/dev/md0", "/dev/md127", "/dev/md126"] {
                        if !installed_candidates.iter().any(|c| c == md) {
                            installed_candidates.push(md.to_string());
                        }
                    }
                    for p in ["/dev/nvme0n1p2", "/dev/nvme1n1p2", "/dev/sda2", "/dev/sdb2", "/dev/vda2"] {
                        if !installed_candidates.iter().any(|c| c == p) {
                            installed_candidates.push(p.to_string());
                        }
                    }
                } else if !Path::new("/dev/vda").exists() {
                    for cand in [
                        "/dev/md0",
                        "/dev/md127",
                        "/dev/md126",
                        "/dev/nvme0n1p2",
                        "/dev/sda2",
                    ] {
                        installed_candidates.push(cand.to_string());
                    }
                }

                for dev in installed_candidates {
                    if Path::new(&dev).exists() && try_switch_root_installed(&dev) {
                        return;
                    }
                }

                // 3. Direct QEMU raw SquashFS (/dev/vda) or Live ISO/USB/Ventoy fallback
                if forced_installed.is_none() {
                    if Path::new("/dev/vda").exists() && try_switch_root_overlay("/dev/vda") {
                        return;
                    }
                    if try_switch_root_live_media(iso_hint.as_deref(), iso_hint.is_some() || attempt >= 16) {
                        return;
                    }
                }

                // If running in quick QEMU mode with /dev/vda present and not waiting on USB/installed, stop early
                if !live_requested && forced_installed.is_none() && attempt >= 4 {
                    break;
                }
            }
            if live_requested {
                live_media_not_found(iso_hint.as_deref());
            }
        }
    }

    run_stage2();
}

/// `favoros.trial=PARTITION:DIRECTORY` — a trial start next to another system: FavorOS comes from
/// `DIRECTORY/live/favor-rootfs.sqsh` on the partition with that GPT name.
fn trial_spec(cmdline: &str) -> Option<(String, String)> {
    let v = cmdline.split_whitespace().find_map(|t| t.strip_prefix("favoros.trial="))?;
    let (label, dir) = v.split_once(':')?;
    let dir = dir.trim_matches('/');
    let ok = !label.is_empty() && !dir.is_empty() && dir.split('/').all(|c| !matches!(c, "" | "." | ".."));
    ok.then(|| (label.to_string(), dir.to_string()))
}

/// In a trial start nothing may change on the built-in disks: phones keep factory calibration and
/// modem data in partitions that look like ordinary ext4 and FAT. The kernel then refuses both
/// writing to them and mounting them for writing. USB disks stay usable.
fn seal_internal_disks() -> usize {
    seal_disks_but(None)
}

/// The same for a system that lives on one of them: `root` and the disk it is on stay open.
fn seal_disks_but(root: Option<&str>) -> usize {
    let root = root.and_then(|r| r.strip_prefix("/dev/"));
    let mut sealed = 0;
    for e in fs::read_dir("/sys/class/block").into_iter().flatten().flatten() {
        let name = e.file_name().to_string_lossy().into_owned();
        let path = fs::canonicalize(e.path()).unwrap_or_default();
        if !is_internal_disk(&name, &path) {
            continue;
        }
        let Ok(f) = fs::File::open(format!("/dev/{name}")) else { continue };
        let on = libc::c_int::from(!root.is_some_and(|r| r == name || path.join(r).is_dir()));
        // SAFETY: BLKROSET reads one int.
        if unsafe { libc::ioctl(f.as_raw_fd(), 0x125d as _, &on) } == 0 {
            sealed += on as usize;
        }
    }
    sealed
}

fn is_internal_disk(name: &str, sys_path: &Path) -> bool {
    !["loop", "ram", "zram", "sr", "dm-", "md", "nbd"].iter().any(|p| name.starts_with(p))
        && !sys_path.components().any(|c| c.as_os_str().to_string_lossy().starts_with("usb"))
}

/// Opens an ext4 disk without changing anything on it, its journal included.
fn peek_ext4(dev: &str, at: &str) -> bool {
    favor_sys::diskpeek::mount_untouched(dev, || mount_fs(dev, at, "ext4", MS_RDONLY, Some("noload")))
}

/// Never returns to the ordinary search for a system: that one tries to mount every partition.
fn boot_trial((label, dir): &(String, String)) -> ! {
    for attempt in 0..80 {
        if attempt > 0 {
            std::thread::sleep(std::time::Duration::from_millis(250));
            let _ = Command::new("/bin/mdev").arg("-s").status();
        }
        seal_internal_disks();
        for dev in partitions_named(label) {
            // noload: the other system's journal is not replayed.
            if !peek_ext4(&dev, "/mnt/trial") {
                continue;
            }
            let _ = fs::create_dir_all("/mnt/live");
            let from = format!("/mnt/trial/{dir}");
            if Path::new(&from).join("live/favor-rootfs.sqsh").is_file()
                && Command::new("/bin/mount").args(["--bind", &from, "/mnt/live"]).status().is_ok_and(|s| s.success())
            {
                for d in ["/mnt/ro", "/mnt/rw", "/newroot"] {
                    let _ = fs::create_dir_all(d);
                }
                finish_switch_root_from_live_mount(&dev, TRIAL_SOURCE);
                let _ = umount_fs("/mnt/live");
            }
            let _ = umount_fs("/mnt/trial");
        }
    }
    let hint = format!("{label}:/{dir}/live/favor-rootfs.sqsh");
    loop {
        live_media_not_found(Some(&hint));
        std::thread::sleep(std::time::Duration::from_secs(5));
    }
}

/// `favoros.installed=name:PARTITION` — a phone with the system on the partition of that GPT name,
/// where Android had its data.
fn phone_partition(cmdline: &str) -> Option<String> {
    let v = cmdline.split_whitespace().find_map(|t| t.strip_prefix("favoros.installed=name:"))?;
    (!v.is_empty()).then(|| v.to_string())
}

/// Takes the partition only with a file system labelled `favoros`: anything else on it is Android's.
/// Never returns to the ordinary search for a system, which tries partitions by their numbers: on
/// a phone those are the maker's, and stay closed for writing. No system, or volume up held: the
/// recovery.
fn boot_phone(name: &str) -> ! {
    seal_internal_disks();
    let mut chosen = (rescue::comes_first() || rescue::button_held()).then(rescue::run).flatten();
    loop {
        chosen = start_phone(name, chosen);
        if chosen.is_none() {
            break;
        }
    }
    let hint = format!("{name}:/system/favor-rootfs.sqsh");
    loop {
        live_media_not_found(Some(&hint));
        std::thread::sleep(std::time::Duration::from_secs(5));
    }
}

/// Starts what was chosen, or what the menu says. Comes back only when that did not work, with what
/// the recovery says next; None: there is no recovery.
fn start_phone(name: &str, mut chosen: Option<rescue::Chosen>) -> Option<rescue::Chosen> {
    // The disk of a phone is there within a few seconds.
    for attempt in 0..24 {
        if attempt > 0 {
            std::thread::sleep(std::time::Duration::from_millis(250));
            let _ = Command::new("/bin/mdev").arg("-s").status();
        }
        for dev in partitions_named(name) {
            if favor_sys::board_kernel::label(Path::new(&dev)).as_deref() == Some(PHONE_LABEL) {
                if chosen.is_none() {
                    seal_disks_but(Some(&dev));
                    let asked = rescue::asked_for(&dev);
                    // The menu only looks.
                    seal_internal_disks();
                    let after = if asked { rescue::After::FavorBoot } else { rescue::menu() };
                    chosen = Some(match after {
                        rescue::After::Start(c) => c,
                        rescue::After::FavorBoot => rescue::run().unwrap_or_default(),
                    });
                }
                let now = chosen.clone().unwrap_or_default();
                seal_disks_but(Some(&dev));
                rescue::remember(&dev, &now);
                if let Some(out) = &now.outside {
                    if let Some(next) = start_outside(out) {
                        // Its system asked for the recovery, and there something else was chosen.
                        return Some(next);
                    }
                    println!("[favor-init] Phone: the system on {} does not start, the one of the device does", out.node);
                    seal_disks_but(Some(&dev));
                }
                try_switch_root_installed(&dev);
            }
        }
        // Android's data or nothing at all: waiting longer changes nothing.
        if attempt > 8 && !partitions_named(name).is_empty() {
            break;
        }
    }
    seal_internal_disks();
    if let Some(next) = chosen.and_then(|c| c.outside).and_then(|out| start_outside(&out)) {
        return Some(next);
    }
    rescue::run()
}

/// The system on a stick or a card; everything of the device itself stays closed for writing.
/// Comes back only when it does not start, or with what the recovery it asked for says.
fn start_outside(out: &rescue::Outside) -> Option<rescue::Chosen> {
    let _ = Command::new("/bin/mdev").arg("-s").status();
    if !out.is_there() {
        return None;
    }
    let dev = out.dev();
    seal_disks_but(Some(&dev));
    if rescue::asked_for(&dev) {
        seal_internal_disks();
        return rescue::run();
    }
    try_switch_root_installed(&dev);
    None
}

const PHONE_LABEL: &str = "favoros";

/// The system comes from a PC and stays in memory: nothing of the device's own storage is used.
fn boot_trial_usb(sha256: &str) -> ! {
    for d in ["/mnt/live", "/mnt/ro", "/mnt/rw", "/newroot"] {
        let _ = fs::create_dir_all(d);
    }
    mount_fs("tmpfs", "/mnt/live", "tmpfs", 0, Some("size=75%"));
    trial_usb::fetch(Path::new("/mnt/live"), sha256);
    // The storage of the device may have shown up only now.
    seal_internal_disks();
    finish_switch_root_from_live_mount("usb", TRIAL_SOURCE);
    loop {
        live_media_not_found(Some(trial_usb::IMAGE));
        std::thread::sleep(std::time::Duration::from_secs(5));
    }
}

const TRIAL_SOURCE: &str = "trial";

/// The boxes for a system that has none (installed before they came with it, or not from the
/// media): in the background, behind everything the person does.
fn fill_extras() {
    use favor_sys::netconfig::{internet, Internet};
    use std::os::unix::process::CommandExt;
    let wait = |s: u64| std::thread::sleep(std::time::Duration::from_secs(s));
    wait(120);
    remove_separate_android(&favor_config::favor_root());
    let mut again = 300;
    loop {
        // Gigabytes: not from the plan of a phone, and nothing to try without internet.
        while internet() != Internet::Free {
            wait(15);
        }
        let mut c = Command::new("/usr/bin/favor-box");
        // The kernel gives this process `/` as home.
        c.arg("fill").env("HOME", "/root").stdin(Stdio::null());
        if let Ok(f) = OpenOptions::new().create(true).append(true).open("/var/log/services/extras.out") {
            if let Ok(f2) = f.try_clone() {
                c.stderr(f2);
            }
            c.stdout(f);
        }
        // SAFETY: plain system calls between fork and exec. The disk only when nobody else needs it.
        unsafe {
            c.pre_exec(|| {
                libc::setpriority(libc::PRIO_PROCESS, 0, 19);
                libc::syscall(libc::SYS_ioprio_set, 1, 0, 3 << 13);
                Ok(())
            });
        }
        let done = c.status().is_ok_and(|s| s.success());
        wait(if done { 24 * 3600 } else { again });
        again = if done { 300 } else { (again * 2).min(3600) };
    }
}

/// Android was a download of its own once and lay next to the data of its users (which stay). It
/// goes when neither this system nor the one to go back to needs it.
fn remove_separate_android(root: &Path) {
    let old = root.join("android/images");
    if !old.is_dir() || !Path::new("/usr/share/favoros/android/system.img").is_file() {
        return;
    }
    let previous = root.join("system/favor-rootfs.sqsh.prev");
    let has_own = |image: &Path| {
        let out = Command::new("unsquashfs").arg("-cat").arg(image).arg("usr/share/favoros/android/VERSION").output();
        out.is_ok_and(|o| o.status.success() && !o.stdout.is_empty())
    };
    if previous.is_file() && !has_own(&previous) {
        return;
    }
    match fs::remove_dir_all(&old) {
        Ok(()) => println!("[favor-init] removed {}: Android is in the system", old.display()),
        Err(e) => eprintln!("[favor-init] {}: {e}", old.display()),
    }
    let _ = fs::remove_file(root.join("android/images.lock"));
}

/// Stage 2 of a trial start.
fn is_trial() -> bool {
    fs::read_to_string("/etc/favor-live-source").is_ok_and(|s| s.trim() == TRIAL_SOURCE)
}

/// Files that belong to this very machine (touch calibration, addresses) lie next to the trial image.
fn adopt_trial_device_files(favor_root: &Path) {
    let to = favor_root.join("device");
    for e in fs::read_dir("/boot/live/device").into_iter().flatten().flatten() {
        if e.path().is_file() && fs::create_dir_all(&to).is_ok() {
            let dst = to.join(e.file_name());
            if fs::copy(e.path(), &dst).is_ok() {
                let _ = fs::set_permissions(&dst, fs::Permissions::from_mode(0o600));
            }
        }
    }
}

/// The Wi-Fi networks of the trial start before this one: a trial system lives in memory only.
fn trial_wifi() {
    let to = Path::new("/var/lib/favoros/wpa_supplicant.conf");
    if let (false, Ok(conf)) = (to.exists(), fs::read("/boot/live/device/wpa_supplicant.conf")) {
        let _ = favor_sys::private_file::write(to, &conf);
    }
}

/// A key among those files opens SSH for its owner, by key only: a trial start on a board where the
/// screen or the touch does not work yet can be looked into.
fn trial_ssh(favor_root: &Path) {
    let Ok(key) = fs::read("/boot/live/device/authorized_keys") else { return };
    let system = favor_root.join("system");
    let _ = fs::create_dir_all(system.join("ssh"));
    let _ = fs::write(system.join("ssh/authorized_keys"), key);
    let _ = fs::write(system.join("favor-remote.toml"), "ssh_enabled = true\nssh_port = 22\nssh_allow_password = false\n");
    let mut cfg = FirewallConfig::load(favor_root);
    cfg.sync_managed_service("ssh", "SSH", 22, favor_fwcore::RuleProtocol::Tcp, true);
    let _ = cfg.save(favor_root);
}

/// The live system could not be found (stick not detected, ISO not on a readable partition):
/// say so on the screen with what was seen, and open a shell instead of hanging on a black screen.
fn live_media_not_found(iso_hint: Option<&str>) {
    use std::io::Write;
    let mut msg = String::from(
        "\n\n  FavorOS: не найден образ системы на загрузочном носителе.\n  \
         FavorOS: the system image was not found on the boot medium.\n\n  Диски / disks:\n",
    );
    if let Ok(rd) = fs::read_dir("/sys/class/block") {
        let mut names: Vec<String> = rd.flatten().map(|e| e.file_name().to_string_lossy().into_owned()).collect();
        names.sort();
        for n in names.iter().filter(|n| !n.starts_with("loop") && !n.starts_with("ram")) {
            let size = fs::read_to_string(format!("/sys/class/block/{n}/size"))
                .ok()
                .and_then(|s| s.trim().parse::<u64>().ok())
                .map(|s| s * 512 / 1_000_000_000)
                .unwrap_or(0);
            msg.push_str(&format!("    /dev/{n}  {size} GB\n"));
        }
    }
    msg.push_str(&format!(
        "\n  Ищу favoros*.iso на разделах exFAT/FAT32/NTFS/ext4 (Ventoy) или /live/favor-rootfs.sqsh.\n  \
         Подсказка ISO: {}\n  Консоль для диагностики (busybox sh):\n\n",
        iso_hint.unwrap_or("—")
    ));
    // The quiet boot keeps fbcon off tty1 (fbcon=vc:2-6), so tty1 shows nothing: switch the screen to
    // tty2 and put the message and a shell there; the serial console gets the same text.
    let _ = fs::write("/dev/console", &msg);
    let Ok(vt) = OpenOptions::new().read(true).write(true).open("/dev/tty2") else { return };
    unsafe {
        libc::ioctl(vt.as_raw_fd(), 0x5606 /* VT_ACTIVATE */, 2);
        libc::ioctl(vt.as_raw_fd(), 0x5607 /* VT_WAITACTIVE */, 2);
    }
    let _ = (&vt).write_all(msg.as_bytes());
    if Path::new("/bin/busybox").exists() {
        if let (Ok(o), Ok(e)) = (vt.try_clone(), vt.try_clone()) {
            let _ = Command::new("/bin/busybox").arg("sh").stdin(Stdio::from(vt)).stdout(Stdio::from(o)).stderr(Stdio::from(e)).status();
        }
    }
}

/// Scans attached USB flash drives, ISO/CD-ROMs, Ventoy exFAT/NTFS/FAT32/ext4 partitions,
/// and disks for `/live/favor-rootfs.sqsh` (either directly on flashed USB/CD-ROM or inside a
/// `favoros*.iso` file stored on a Ventoy flash drive!), mounts SquashFS + OverlayFS, bind-mounts
/// the Live media to `/boot/live` for the installer, and `switch_root`s cleanly into `/sbin/favor-init`.
/// Searches of 250 ms each after which an ISO file lying on an internal drive is taken as the
/// live medium (12 s): by then the stick the computer was started from has shown up.
const INTERNAL_ISO_AFTER: u32 = 48;

/// An ISO file on an internal drive may be the live medium: at once when the boot loader named
/// the file, otherwise only after the USB devices had time to appear. A stick takes a second or
/// more to show up, and a copy of the ISO left on an internal drive (downloaded under Windows)
/// used to win the race: the system then ran from that drive and the installer could not take it.
fn internal_iso_ok(hinted: bool, attempt: u32) -> bool {
    hinted || attempt >= INTERNAL_ISO_AFTER
}

fn try_switch_root_live_media(iso_hint: Option<&str>, internal_iso: bool) -> bool {
    let _ = fs::create_dir_all("/mnt/live");
    let _ = fs::create_dir_all("/mnt/ventoy");
    let _ = fs::create_dir_all("/mnt/ro");
    let _ = fs::create_dir_all("/mnt/rw");
    let _ = fs::create_dir_all("/newroot");

    let mut direct_candidates: Vec<String> = Vec::new();
    let mut ventoy_candidates: Vec<String> = Vec::new();

    if let Ok(entries) = fs::read_dir("/dev") {
        for entry in entries.flatten() {
            let name = entry.file_name().to_string_lossy().into_owned();
            if name.starts_with("sr") || name.starts_with("dm-") {
                direct_candidates.push(format!("/dev/{name}"));
            } else if name.starts_with("sd") || name.starts_with("vd") {
                let dev = format!("/dev/{name}");
                direct_candidates.push(dev.clone());
                ventoy_candidates.push(dev);
            } else if name.starts_with("nvme") && name.contains('n') {
                let dev = format!("/dev/{name}");
                direct_candidates.push(dev.clone());
                ventoy_candidates.push(dev);
            }
        }
    }
    direct_candidates.sort();

    // Pass 1: Direct flashed Live USB (`dd`/Rufus/Etcher), UEFI CD-ROM, or Ventoy dm-linear device
    for dev in &direct_candidates {
        let mounted = mount_fs(dev, "/mnt/live", "iso9660", MS_RDONLY, None)
            || mount_fs(dev, "/mnt/live", "vfat", MS_RDONLY, None)
            || mount_fs(dev, "/mnt/live", "ext4", MS_RDONLY, None)
            || mount_fs(dev, "/mnt/live", "exfat", MS_RDONLY, None);
        if !mounted {
            continue;
        }
        if Path::new("/mnt/live/live/favor-rootfs.sqsh").is_file() {
            if finish_switch_root_from_live_mount(dev, &format!("Live-носитель {dev}")) {
                return true;
            }
        }
        let _ = umount_fs("/mnt/live");
    }

    // Pass 2: Native Ventoy USB / ISO-on-partition loopback mode!
    // Supports Ventoy's default exFAT as well as NTFS3, FAT32, and ext4 partitions,
    // searching up to depth 3 for `favoros*.iso` (or `favoros.iso=...` / `iso-scan/filename=...`).
    ventoy_candidates.sort_by_key(|d| {
        let is_usb_or_sd = d.starts_with("/dev/sd") || d.starts_with("/dev/vd");
        let is_part = d
            .chars()
            .last()
            .map(|c| c.is_ascii_digit())
            .unwrap_or(false);
        // The stick the computer was started from comes first: a copy of the ISO left on an
        // internal drive (downloaded under Windows, say) must not become the live medium, or
        // that drive is busy and cannot be chosen for the installation. Then USB/SATA
        // partitions (e.g. /dev/sda1 Ventoy exFAT), whole disks, NVMe.
        (!is_usb_block_device(d), !is_usb_or_sd, !is_part, d.clone())
    });

    for dev in &ventoy_candidates {
        if !internal_iso && !is_usb_block_device(dev) {
            continue;
        }
        let mounted = mount_fs(dev, "/mnt/ventoy", "exfat", MS_RDONLY, None)
            || mount_fs(dev, "/mnt/ventoy", "vfat", MS_RDONLY, None)
            || mount_fs(dev, "/mnt/ventoy", "ntfs3", MS_RDONLY, None)
            || mount_fs(dev, "/mnt/ventoy", "ext4", MS_RDONLY, None);
        if !mounted {
            continue;
        }

        let mut iso_files: Vec<std::path::PathBuf> = Vec::new();
        if let Some(hint) = iso_hint {
            let rel = hint.trim_start_matches('/');
            let hinted = Path::new("/mnt/ventoy").join(rel);
            if hinted.is_file() {
                iso_files.push(hinted);
            }
        }
        collect_iso_candidates(Path::new("/mnt/ventoy"), 0, 3, &mut iso_files);

        // Sort: hinted ISO stays first, then any ISO named FavorOS (or legacy WiLi OS / winos)
        let hinted_first = iso_hint
            .map(|h| Path::new("/mnt/ventoy").join(h.trim_start_matches('/')));
        iso_files.sort_by_key(|p| {
            let is_hint = hinted_first.as_ref().map(|h| h == p).unwrap_or(false);
            let name_lower = p
                .file_name()
                .map(|n| n.to_string_lossy().to_ascii_lowercase())
                .unwrap_or_default();
            let is_favor = ["favor", "wili", "winos"].iter().any(|k| name_lower.contains(k));
            (!is_hint, !is_favor, p.clone())
        });
        iso_files.dedup();

        for iso_path in iso_files {
            let iso_str = iso_path.to_string_lossy().into_owned();
            let iso_ok = Command::new("/bin/mount")
                .args(["-t", "iso9660", "-o", "loop,ro", &iso_str, "/mnt/live"])
                .stdout(Stdio::null())
                .stderr(Stdio::null())
                .status()
                .map(|s| s.success())
                .unwrap_or(false);
            if !iso_ok {
                continue;
            }

            if Path::new("/mnt/live/live/favor-rootfs.sqsh").is_file() {
                let rel = iso_path
                    .strip_prefix("/mnt/ventoy")
                    .map(|p| p.display().to_string())
                    .unwrap_or_else(|_| iso_str.clone());
                let desc = format!("Ventoy ISO ({dev}:/{rel})");
                if finish_switch_root_from_live_mount(dev, &desc) {
                    return true;
                }
            }
            let _ = umount_fs("/mnt/live");
        }

        let _ = umount_fs("/mnt/ventoy");
    }

    false
}

/// `/dev/sdc1` sits on a USB device (its sysfs path runs through a USB controller).
fn is_usb_block_device(dev: &str) -> bool {
    let name = dev.trim_start_matches("/dev/");
    fs::canonicalize(format!("/sys/class/block/{name}"))
        .map(|p| p.to_string_lossy().contains("/usb"))
        .unwrap_or(false)
}

fn collect_iso_candidates(
    dir: &Path,
    depth: usize,
    max_depth: usize,
    out: &mut Vec<std::path::PathBuf>,
) {
    if depth > max_depth {
        return;
    }
    let Ok(entries) = fs::read_dir(dir) else {
        return;
    };
    for entry in entries.flatten() {
        let path = entry.path();
        let name = entry.file_name().to_string_lossy().into_owned();
        if name.starts_with('.') {
            continue;
        }
        let Ok(meta) = entry.metadata() else {
            continue;
        };
        if meta.is_dir() {
            let lower = name.to_ascii_lowercase();
            if matches!(
                lower.as_str(),
                "system volume information"
                    | "$recycle.bin"
                    | "windows"
                    | "program files"
                    | "program files (x86)"
                    | "efi"
                    | "ventoy"
                    | "found.000"
            ) {
                continue;
            }
            collect_iso_candidates(&path, depth + 1, max_depth, out);
        } else if meta.is_file() && meta.len() >= 32 * 1024 * 1024 {
            let lower = name.to_ascii_lowercase();
            if lower.ends_with(".iso") {
                out.push(path);
            }
        }
    }
}

fn finish_switch_root_from_live_mount(backing_dev: &str, desc: &str) -> bool {
    let sqsh = "/mnt/live/live/favor-rootfs.sqsh";
    if !Path::new(sqsh).is_file() {
        return false;
    }

    let loop_ok = Command::new("/bin/mount")
        .args(["-t", "squashfs", "-o", "loop,ro", sqsh, "/mnt/ro"])
        .status()
        .map(|s| s.success())
        .unwrap_or(false);
    if !loop_ok || !Path::new("/mnt/ro/sbin/favor-init").exists() {
        let _ = umount_fs("/mnt/ro");
        return false;
    }

    if !mount_fs("tmpfs", "/mnt/rw", "tmpfs", 0, None) {
        let _ = umount_fs("/mnt/ro");
        return false;
    }
    let _ = fs::create_dir_all("/mnt/rw/upper/etc");
    let _ = fs::create_dir_all("/mnt/rw/work");
    let _ = fs::write("/mnt/rw/upper/etc/favor-live-dev", format!("{backing_dev}\n"));
    let _ = fs::write("/mnt/rw/upper/etc/favor-live-source", format!("{desc}\n"));
    // The live system has no accounts with a password, so `sudo` there asks for none:
    // repairing an installed system from the stick needs it.
    {
        use std::os::unix::fs::PermissionsExt;
        let dir = "/mnt/rw/upper/etc/sudoers.d";
        let _ = fs::create_dir_all(dir);
        let file = format!("{dir}/favor-live");
        if fs::write(&file, "ALL ALL=(ALL:ALL) NOPASSWD: ALL\n").is_ok() {
            let _ = fs::set_permissions(&file, fs::Permissions::from_mode(0o440));
        }
    }

    if !mount_fs(
        "overlay",
        "/newroot",
        "overlay",
        0,
        Some("lowerdir=/mnt/ro,upperdir=/mnt/rw/upper,workdir=/mnt/rw/work"),
    ) {
        let _ = umount_fs("/mnt/ro");
        return false;
    }

    // Bind-mount the Live USB/ISO root into /newroot/boot/live so favor-installer has
    // direct access to BOOTX64.EFI, vmlinuz-favoros, initramfs, and favor-rootfs.sqsh!
    let _ = fs::create_dir_all("/newroot/boot/live");
    let _ = Command::new("/bin/mount")
        .args(["--bind", "/mnt/live", "/newroot/boot/live"])
        .status();

    println!("[favor-init] Stage 1: найден {desc} (SquashFS + OverlayFS), переход switch_root...");

    let _ = umount_fs("/proc");
    let _ = umount_fs("/sys");
    let _ = umount_fs("/dev");

    let prog = CString::new("/bin/busybox").unwrap();
    let arg0 = CString::new("switch_root").unwrap();
    let arg1 = CString::new("/newroot").unwrap();
    let arg2 = CString::new("/sbin/favor-init").unwrap();
    let argv = [
        arg0.as_ptr(),
        arg1.as_ptr(),
        arg2.as_ptr(),
        std::ptr::null(),
    ];
    unsafe {
        libc::execv(prog.as_ptr(), argv.as_ptr());
    }
    false
}

/// Validates that `path` looks like a genuine SquashFS image (`hsqs` magic and >= 4 MiB).
fn is_valid_squashfs_image(path: &str) -> bool {
    let Ok(meta) = fs::metadata(path) else {
        return false;
    };
    if !meta.is_file() || meta.len() < 4 * 1024 * 1024 {
        return false;
    }
    let Ok(mut f) = fs::File::open(path) else {
        return false;
    };
    let mut magic = [0u8; 4];
    use std::io::Read;
    f.read_exact(&mut magic).is_ok() && (&magic == b"hsqs" || &magic == b"sqsh")
}

/// The ext4 superblock says the file system has errors (the kernel found damage, usually after
/// a power cut): bit 2 of `s_state`.
fn ext4_marked_with_errors(superblock: &[u8]) -> bool {
    superblock.len() >= 0x3C
        && superblock[0x38..0x3A] == [0x53, 0xEF]
        && u16::from_le_bytes([superblock[0x3A], superblock[0x3B]]) & 0x2 != 0
}

/// A system partition marked with errors is checked before it is mounted: mounted as it is,
/// every boot adds to the damage. Only the safe automatic repairs (`e2fsck -p`); anything
/// beyond them is left for a person to decide.
fn repair_marked_filesystem(dev: &str) {
    use std::io::{Read, Seek, SeekFrom};
    let mut sb = [0u8; 0x40];
    let marked = fs::File::open(dev)
        .and_then(|mut f| f.seek(SeekFrom::Start(1024)).and_then(|_| f.read_exact(&mut sb)))
        .is_ok()
        && ext4_marked_with_errors(&sb);
    if !marked || !Path::new("/sbin/e2fsck").exists() {
        return;
    }
    println!("[favor-init] {dev}: файловая система помечена ошибками, проверка перед подключением...");
    match Command::new("/sbin/e2fsck").args(["-p", dev]).status() {
        Ok(st) => println!("[favor-init] {dev}: проверка завершена (код {}).", st.code().unwrap_or(-1)),
        Err(err) => println!("[favor-init] {dev}: проверку не удалось запустить: {err}"),
    }
}

/// Stage-1 boot directly from an installed FavorOS volume (e.g. 2× NVMe RAID 0 `/dev/md0`):
/// mounts the ext4 volume, atomically applies any staged OTA update (`favor-rootfs.sqsh.pending`)
/// with automatic rollback to `favor-rootfs.sqsh.prev` on mount failure, loop-mounts
/// `/system/favor-rootfs.sqsh` + OverlayFS, records the installed volume path for Stage 2,
/// and `switch_root`s cleanly into `/sbin/favor-init`.
fn try_switch_root_installed(dev: &str) -> bool {
    // A hibernated system comes back here, before drive C: is mounted for writing.
    try_resume_from_hibernation(dev);
    let _ = fs::create_dir_all("/mnt/installed");
    let _ = fs::create_dir_all("/mnt/ro");
    let _ = fs::create_dir_all("/mnt/rw");
    let _ = fs::create_dir_all("/newroot");

    repair_marked_filesystem(dev);
    if !mount_fs(dev, "/mnt/installed", "ext4", 0, None) {
        return false;
    }

    migrate_legacy_names(Path::new("/mnt/installed/system"));
    let sqsh = "/mnt/installed/system/favor-rootfs.sqsh";
    let pending = "/mnt/installed/system/favor-rootfs.sqsh.pending";
    let prev = "/mnt/installed/system/favor-rootfs.sqsh.prev";
    let failed = "/mnt/installed/system/favor-rootfs.sqsh.failed";
    let swap_tmp = "/mnt/installed/system/favor-rootfs.sqsh.swap";
    let pending_meta = "/mnt/installed/system/update-pending.toml";
    let applied_meta = "/mnt/installed/system/update-applied.toml";
    let rollback_flag = "/mnt/installed/system/update-rollback.flag";

    // Handle explicit user-requested rollback to previous RootFS slot
    if Path::new(rollback_flag).is_file() {
        let _ = fs::remove_file(rollback_flag);
        if is_valid_squashfs_image(prev) && Path::new(sqsh).is_file() {
            println!("[favor-init] Stage 1 OTA: запрошен откат на предыдущую версию FavorOS...");
            let _ = fs::remove_file(swap_tmp);
            if fs::rename(sqsh, swap_tmp).is_ok() {
                if fs::rename(prev, sqsh).is_ok() {
                    let _ = fs::rename(swap_tmp, prev);
                    let _ = fs::remove_file(pending_meta);
                    let _ = fs::remove_file(pending);
                    println!("[favor-init] Stage 1 OTA: откат слота RootFS выполнен.");
                } else {
                    let _ = fs::rename(swap_tmp, sqsh);
                }
            }
        }
    }

    // Handle staged atomic OTA update (`favor-rootfs.sqsh.pending` -> `favor-rootfs.sqsh`)
    let mut applied_ota = false;
    if Path::new(pending).is_file() {
        if is_valid_squashfs_image(pending) {
            println!("[favor-init] Stage 1 OTA: обнаружено подготовленное обновление FavorOS, применяем атомарно...");
            if Path::new(sqsh).is_file() {
                let _ = fs::remove_file(prev);
                if let Err(e) = fs::rename(sqsh, prev) {
                    println!("[favor-init] Stage 1 OTA: не удалось создать резервную копию .prev: {e}");
                }
            }
            match fs::rename(pending, sqsh) {
                Ok(()) => {
                    applied_ota = true;
                }
                Err(e) => {
                    println!("[favor-init] Stage 1 OTA: ошибка активации обновления: {e}");
                    if !Path::new(sqsh).is_file() && Path::new(prev).is_file() {
                        let _ = fs::rename(prev, sqsh);
                    }
                }
            }
        } else {
            println!("[favor-init] Stage 1 OTA: повреждённый файл обновления — перемещаем в .failed");
            let _ = fs::remove_file(failed);
            let _ = fs::rename(pending, failed);
            let _ = fs::remove_file(pending_meta);
        }
    }

    if !Path::new(sqsh).is_file() {
        let _ = umount_fs("/mnt/installed");
        return false;
    }

    // Loop-mount the immutable OS SquashFS image stored right on the installed RAID/NVMe volume
    let try_mount_sqsh = || -> bool {
        let ok = Command::new("/bin/mount")
            .args(["-t", "squashfs", "-o", "loop,ro", sqsh, "/mnt/ro"])
            .status()
            .map(|s| s.success())
            .unwrap_or(false);
        ok && Path::new("/mnt/ro/sbin/favor-init").exists()
    };

    let mut mounted_ok = try_mount_sqsh();
    if !mounted_ok && Path::new(prev).is_file() {
        // Automatic fail-safe rollback to the previous known-good RootFS image!
        println!("[favor-init] Stage 1 OTA: новый образ не смонтировался — автоматический откат на предыдущую версию!");
        let _ = umount_fs("/mnt/ro");
        let _ = fs::remove_file(failed);
        let _ = fs::rename(sqsh, failed);
        if fs::rename(prev, sqsh).is_ok() {
            let _ = fs::remove_file(pending_meta);
            applied_ota = false;
            mounted_ok = try_mount_sqsh();
        }
    }

    if !mounted_ok {
        let _ = umount_fs("/mnt/ro");
        let _ = umount_fs("/mnt/installed");
        return false;
    }

    if applied_ota {
        if Path::new(pending_meta).is_file() {
            let _ = fs::remove_file(applied_meta);
            let _ = fs::rename(pending_meta, applied_meta);
        }
        println!("[favor-init] Stage 1 OTA: обновление FavorOS успешно применено и проверено!");
    }

    if sync_boot_files("/mnt/ro/usr/share/favoros/boot", "/mnt/installed/system/boot-sync.toml") {
        // The EFI partition now has the kernel this system was built with: start it.
        println!("[favor-init] Stage 1 OTA: ядро обновлено, перезапуск с новым ядром...");
        let _ = umount_fs("/mnt/ro");
        let _ = umount_fs("/mnt/installed");
        unsafe {
            libc::sync();
            libc::reboot(libc::RB_AUTOBOOT);
        }
    }

    if !mount_fs("tmpfs", "/mnt/rw", "tmpfs", 0, None) {
        let _ = umount_fs("/mnt/ro");
        let _ = umount_fs("/mnt/installed");
        return false;
    }
    if phone_partition(&kernel_cmdline().unwrap_or_default()).is_some() {
        if rescue::kernel_follows(Path::new("/mnt/ro"), Path::new("/mnt/installed/system")) {
            let _ = umount_fs("/mnt/ro");
            if !try_mount_sqsh() {
                let _ = umount_fs("/mnt/installed");
                return false;
            }
        }
    }

    let _ = fs::create_dir_all("/mnt/rw/upper/etc");
    let _ = fs::create_dir_all("/mnt/rw/work");
    let _ = fs::write("/mnt/rw/upper/etc/favor-installed-dev", format!("{dev}\n"));

    if !mount_fs(
        "overlay",
        "/newroot",
        "overlay",
        0,
        Some("lowerdir=/mnt/ro,upperdir=/mnt/rw/upper,workdir=/mnt/rw/work"),
    ) {
        let _ = umount_fs("/mnt/ro");
        let _ = umount_fs("/mnt/installed");
        return false;
    }

    // Bind-mount the already-mounted installed RAID/NVMe volume into /newroot/var/lib/favoros
    let _ = fs::create_dir_all("/newroot/var/lib/favoros");
    let _ = Command::new("/bin/mount")
        .args(["--bind", "/mnt/installed", "/newroot/var/lib/favoros"])
        .status();

    println!(
        "[favor-init] Stage 1: загрузка с установленного тома {dev} (RAID/NVMe + SquashFS + OverlayFS), переход switch_root..."
    );

    let _ = umount_fs("/proc");
    let _ = umount_fs("/sys");
    let _ = umount_fs("/dev");

    let prog = CString::new("/bin/busybox").unwrap();
    let arg0 = CString::new("switch_root").unwrap();
    let arg1 = CString::new("/newroot").unwrap();
    let arg2 = CString::new("/sbin/favor-init").unwrap();
    let argv = [
        arg0.as_ptr(),
        arg1.as_ptr(),
        arg2.as_ptr(),
        std::ptr::null(),
    ];
    unsafe {
        libc::execv(prog.as_ptr(), argv.as_ptr());
    }
    false
}

/// Stage-1 boot when `/` is ALREADY a mounted writable ext4 FavorOS volume (e.g. TB323FU / ARM64
/// microSD or UFS root switched into by the board initramfs) holding `/system/favor-rootfs.sqsh`.
/// Applies atomic `.pending` OTA updates with `.prev` automatic rollback, mounts SquashFS +
/// OverlayFS, preserves shared kernel modules, extracted firmware & `/etc/tb323fu`, `pivot_root`s
/// into the immutable OS, bind-mounts the ext4 volume to `/var/lib/favoros`, and execs Stage 2.
fn try_pivot_root_local_installed() -> bool {
    // Ensure the ext4 root volume (e.g. baldur-root-sd) is read-write before OTA swap and bind-mounting
    // to `/var/lib/favoros` (unlike systemd's systemd-remount-fs, favor-init owns rw remount itself).
    if !mount_fs("", "/", "", libc::MS_REMOUNT, None) && Path::new("/bin/busybox").is_file() {
        let _ = Command::new("/bin/busybox")
            .args(["mount", "-o", "remount,rw", "/"])
            .status();
    }
    let _ = fs::create_dir_all("/run");
    if !mount_fs("tmpfs", "/run", "tmpfs", 0, None) {
        return false;
    }
    let ro = "/run/favor-ro";
    let rw = "/run/favor-rw";
    let newroot = "/run/favor-newroot";
    let _ = fs::create_dir_all(ro);
    let _ = fs::create_dir_all(rw);
    let _ = fs::create_dir_all(newroot);

    migrate_legacy_names(Path::new("/system"));
    let sqsh = "/system/favor-rootfs.sqsh";
    let pending = "/system/favor-rootfs.sqsh.pending";
    let prev = "/system/favor-rootfs.sqsh.prev";
    let failed = "/system/favor-rootfs.sqsh.failed";
    let swap_tmp = "/system/favor-rootfs.sqsh.swap";
    let pending_meta = "/system/update-pending.toml";
    let applied_meta = "/system/update-applied.toml";
    let rollback_flag = "/system/update-rollback.flag";

    if Path::new(rollback_flag).is_file() {
        let _ = fs::remove_file(rollback_flag);
        if is_valid_squashfs_image(prev) && Path::new(sqsh).is_file() {
            println!("[favor-init] Stage 1 OTA: запрошен откат на предыдущую версию FavorOS...");
            let _ = fs::remove_file(swap_tmp);
            if fs::rename(sqsh, swap_tmp).is_ok() {
                if fs::rename(prev, sqsh).is_ok() {
                    let _ = fs::rename(swap_tmp, prev);
                    let _ = fs::remove_file(pending_meta);
                    let _ = fs::remove_file(pending);
                } else {
                    let _ = fs::rename(swap_tmp, sqsh);
                }
            }
        }
    }

    let mut applied_ota = false;
    if Path::new(pending).is_file() {
        if is_valid_squashfs_image(pending) {
            println!("[favor-init] Stage 1 OTA: обнаружено подготовленное обновление FavorOS, применяем атомарно...");
            if Path::new(sqsh).is_file() {
                let _ = fs::remove_file(prev);
                let _ = fs::rename(sqsh, prev);
            }
            match fs::rename(pending, sqsh) {
                Ok(()) => applied_ota = true,
                Err(e) => {
                    println!("[favor-init] Stage 1 OTA: ошибка активации обновления: {e}");
                    if !Path::new(sqsh).is_file() && Path::new(prev).is_file() {
                        let _ = fs::rename(prev, sqsh);
                    }
                }
            }
        } else {
            println!("[favor-init] Stage 1 OTA: повреждённый файл обновления — перемещаем в .failed");
            let _ = fs::remove_file(failed);
            let _ = fs::rename(pending, failed);
            let _ = fs::remove_file(pending_meta);
        }
    }

    if !Path::new(sqsh).is_file() {
        return false;
    }

    let try_mount_sqsh = || -> bool {
        let ok = if Path::new("/bin/busybox").is_file() {
            Command::new("/bin/busybox")
                .args(["mount", "-t", "squashfs", "-o", "loop,ro", sqsh, ro])
                .status()
                .map(|s| s.success())
                .unwrap_or(false)
        } else {
            Command::new("/bin/mount")
                .args(["-t", "squashfs", "-o", "loop,ro", sqsh, ro])
                .status()
                .map(|s| s.success())
                .unwrap_or(false)
        };
        ok && (Path::new("/run/favor-ro/sbin/favor-init").exists()
            || Path::new("/run/favor-ro/usr/sbin/favor-init").exists())
    };

    let mut mounted_ok = try_mount_sqsh();
    if !mounted_ok && Path::new(prev).is_file() {
        println!("[favor-init] Stage 1 OTA: новый образ не смонтировался — автоматический откат на .prev!");
        let _ = umount_fs(ro);
        let _ = fs::remove_file(failed);
        let _ = fs::rename(sqsh, failed);
        if fs::rename(prev, sqsh).is_ok() {
            let _ = fs::remove_file(pending_meta);
            applied_ota = false;
            mounted_ok = try_mount_sqsh();
        }
    }
    if !mounted_ok {
        return false;
    }

    if applied_ota {
        if Path::new(pending_meta).is_file() {
            let _ = fs::remove_file(applied_meta);
            let _ = fs::rename(pending_meta, applied_meta);
        }
        println!("[favor-init] Stage 1 OTA: обновление FavorOS успешно применено и проверено!");
    }

    let root_dev = fs::read_to_string("/proc/mounts")
        .ok()
        .and_then(|m| {
            m.lines().find_map(|l| {
                let mut parts = l.split_whitespace();
                let src = parts.next()?;
                let tgt = parts.next()?;
                (tgt == "/" && src != "rootfs").then(|| src.to_string())
            })
        })
        .unwrap_or_else(|| "root-ext4".to_string());

    let _ = fs::create_dir_all("/run/favor-rw/upper/etc");
    let _ = fs::create_dir_all("/run/favor-rw/work");
    let _ = fs::write("/run/favor-rw/upper/etc/favor-installed-dev", format!("{root_dev}\n"));

    // Ensure overlayfs is available even on kernels where CONFIG_OVERLAY_FS=m (e.g. stock tb323fu-linux).
    if !fs::read_to_string("/proc/filesystems")
        .unwrap_or_default()
        .contains("\toverlay\n")
    {
        if let Ok(krel) = fs::read_to_string("/proc/sys/kernel/osrelease") {
            let ko = format!(
                "/usr/lib/modules/{}/kernel/fs/overlayfs/overlay.ko",
                krel.trim()
            );
            if load_kernel_module(&ko) {
                println!("[favor-init] Stage 1: загружен модуль overlay.ko");
            }
        }
    }

    if !mount_fs(
        "overlay",
        newroot,
        "overlay",
        0,
        Some("lowerdir=/run/favor-ro,upperdir=/run/favor-rw/upper,workdir=/run/favor-rw/work"),
    ) {
        eprintln!("[favor-init] Stage 1: не удалось смонтировать OverlayFS на {newroot}");
        let _ = umount_fs(ro);
        return false;
    }

    // Make `/` private so MS_MOVE and pivot_root succeed even if initramfs left shared mounts.
    unsafe {
        let slash = CString::new("/").unwrap();
        libc::mount(
            std::ptr::null(),
            slash.as_ptr(),
            std::ptr::null(),
            libc::MS_REC | libc::MS_PRIVATE,
            std::ptr::null(),
        );
    }

    let _ = fs::create_dir_all("/run/favor-newroot/oldroot");
    let _ = fs::create_dir_all("/run/favor-newroot/var/lib/favoros");
    let _ = fs::create_dir_all("/run/favor-newroot/proc");
    let _ = fs::create_dir_all("/run/favor-newroot/sys");
    let _ = fs::create_dir_all("/run/favor-newroot/dev");
    let _ = fs::create_dir_all("/run/favor-newroot/run");

    // Where the new system looks for modules and firmware: `/lib` is a folder of its own in the
    // common image and a link to `/usr/lib` in the small arm64 one.
    let new_lib = if Path::new("/run/favor-newroot/lib").is_symlink() { "usr/lib" } else { "lib" };

    // Preserve shared kernel modules tree mounted by the board initramfs (`/usr/lib/modules/<krel>`).
    if let Ok(krel) = fs::read_to_string("/proc/sys/kernel/osrelease") {
        let krel = krel.trim();
        let src_mods = format!("/usr/lib/modules/{krel}");
        if Path::new(&src_mods).is_dir() {
            let dst_mods = format!("/run/favor-newroot/{new_lib}/modules/{krel}");
            let _ = fs::create_dir_all(&dst_mods);
            if !mount_fs(&src_mods, &dst_mods, "", libc::MS_MOVE, None) {
                let _ = mount_fs(&src_mods, &dst_mods, "", libc::MS_BIND, None);
            }
        }
    }

    // Preserve device-extracted proprietary firmware stored persistently on the ext4 root.
    if Path::new("/usr/lib/firmware").is_dir()
        && fs::read_dir("/usr/lib/firmware").ok().and_then(|mut d| d.next()).is_some()
    {
        // Ensure our open-source UCM/DSP audio topology from SquashFS is available alongside blobs.
        let tplg_ro = format!("/run/favor-ro/{new_lib}/firmware/qcom/kaanapali/LENOVO-TB323FU-tplg.bin");
        let tplg_rw = "/usr/lib/firmware/qcom/kaanapali/LENOVO-TB323FU-tplg.bin";
        if Path::new(&tplg_ro).is_file() && !Path::new(tplg_rw).is_file() {
            let _ = fs::create_dir_all("/usr/lib/firmware/qcom/kaanapali");
            let _ = fs::copy(&tplg_ro, tplg_rw);
        }
        let dst_fw = format!("/run/favor-newroot/{new_lib}/firmware");
        let _ = fs::create_dir_all(&dst_fw);
        let _ = mount_fs("/usr/lib/firmware", &dst_fw, "", libc::MS_BIND, None);
    }

    // Preserve persistent board config (`/etc/tb323fu`: android-boot.sha256, bt-address, boot-menu).
    if Path::new("/etc/tb323fu").is_dir() {
        for f in ["audio.conf", "emergency-key.conf"] {
            let ro_f = format!("/run/favor-ro/etc/tb323fu/{f}");
            let rw_f = format!("/etc/tb323fu/{f}");
            if Path::new(&ro_f).is_file() && !Path::new(&rw_f).is_file() {
                let _ = fs::copy(&ro_f, &rw_f);
            }
        }
        let _ = fs::create_dir_all("/run/favor-newroot/etc/tb323fu");
        let _ = mount_fs("/etc/tb323fu", "/run/favor-newroot/etc/tb323fu", "", libc::MS_BIND, None);
    }

    // Preserve device-extracted sensor calibration & DSP files (`/var/lib/tb323fu/sensors`)
    // and optional board-local helpers (`/usr/local`, e.g. libssc-enabled iio-sensor-proxy).
    if Path::new("/var/lib/tb323fu/sensors").is_dir() {
        let _ = fs::create_dir_all("/run/favor-newroot/var/lib/tb323fu/sensors");
        let _ = mount_fs(
            "/var/lib/tb323fu/sensors",
            "/run/favor-newroot/var/lib/tb323fu/sensors",
            "",
            libc::MS_BIND,
            None,
        );
    }
    if Path::new("/usr/local/libexec/iio-sensor-proxy").is_file() {
        let _ = fs::create_dir_all("/run/favor-newroot/usr/local");
        let _ = mount_fs("/usr/local", "/run/favor-newroot/usr/local", "", libc::MS_BIND, None);
    }

    println!(
        "[favor-init] Stage 1: загрузка с тома {root_dev} (SquashFS + OverlayFS + pivot_root), переход в Stage 2..."
    );

    let _ = mount_fs("/proc", "/run/favor-newroot/proc", "", libc::MS_MOVE, None);
    let _ = mount_fs("/sys", "/run/favor-newroot/sys", "", libc::MS_MOVE, None);
    let _ = mount_fs("/dev", "/run/favor-newroot/dev", "", libc::MS_MOVE, None);

    unsafe {
        let nr = CString::new(newroot).unwrap();
        if libc::chdir(nr.as_ptr()) != 0 {
            return false;
        }
        let dot = CString::new(".").unwrap();
        let old = CString::new("oldroot").unwrap();
        if libc::syscall(libc::SYS_pivot_root, dot.as_ptr(), old.as_ptr()) != 0 {
            return false;
        }
        let slash = CString::new("/").unwrap();
        let _ = libc::chdir(slash.as_ptr());
    }

    // Bind the persistent ext4 volume (`/oldroot`) into `/var/lib/favoros` (Drive C:\ + /system)
    // and detach `/oldroot`. Non-recursive MS_BIND avoids re-exposing `/oldroot/run`.
    let _ = mount_fs("/oldroot", "/var/lib/favoros", "", libc::MS_BIND, None);
    let _ = mount_fs("", "/var/lib/favoros", "", libc::MS_REMOUNT | libc::MS_BIND, None);
    let _ = mount_fs("", "/var/lib/favoros", "", libc::MS_REMOUNT, None);
    unsafe {
        let old = CString::new("/oldroot").unwrap();
        libc::umount2(old.as_ptr(), libc::MNT_DETACH);
    }
    let _ = fs::remove_dir("/oldroot");

    let prog = CString::new("/sbin/favor-init").unwrap();
    let argv = [prog.as_ptr(), std::ptr::null()];
    unsafe {
        libc::execv(prog.as_ptr(), argv.as_ptr());
    }
    false
}

fn modprobe_module(name: &str) -> bool {
    for bin in ["/sbin/modprobe", "/usr/sbin/modprobe", "/bin/modprobe"] {
        if Path::new(bin).is_file() {
            return Command::new(bin)
                .arg(name)
                .stdout(Stdio::null())
                .stderr(Stdio::null())
                .status()
                .map(|s| s.success())
                .unwrap_or(false);
        }
    }
    false
}

fn try_switch_root_overlay(dev: &str) -> bool {
    let _ = fs::create_dir_all("/mnt/ro");
    let _ = fs::create_dir_all("/mnt/rw");
    let _ = fs::create_dir_all("/newroot");

    // Mount immutable SquashFS (or ext4 fallback) rootfs
    let mounted_ro = mount_fs(dev, "/mnt/ro", "squashfs", MS_RDONLY, None)
        || mount_fs(dev, "/mnt/ro", "ext4", MS_RDONLY, None);
    if !mounted_ro || !Path::new("/mnt/ro/sbin/favor-init").exists() {
        let _ = umount_fs("/mnt/ro");
        return false;
    }

    if !mount_fs("tmpfs", "/mnt/rw", "tmpfs", 0, None) {
        return false;
    }
    let _ = fs::create_dir_all("/mnt/rw/upper");
    let _ = fs::create_dir_all("/mnt/rw/work");

    if !mount_fs(
        "overlay",
        "/newroot",
        "overlay",
        0,
        Some("lowerdir=/mnt/ro,upperdir=/mnt/rw/upper,workdir=/mnt/rw/work"),
    ) {
        return false;
    }

    println!("[favor-init] Stage 1: смонтирован FavorOS RootFS (SquashFS + OverlayFS), переход switch_root...");

    // Unmount virtual filesystems so Stage 2 mounts them cleanly inside /newroot
    let _ = umount_fs("/proc");
    let _ = umount_fs("/sys");
    let _ = umount_fs("/dev");

    let prog = CString::new("/bin/busybox").unwrap();
    let arg0 = CString::new("switch_root").unwrap();
    let arg1 = CString::new("/newroot").unwrap();
    let arg2 = CString::new("/sbin/favor-init").unwrap();
    let argv = [
        arg0.as_ptr(),
        arg1.as_ptr(),
        arg2.as_ptr(),
        std::ptr::null(),
    ];
    unsafe {
        libc::execv(prog.as_ptr(), argv.as_ptr());
    }
    false
}

/// `/proc/cmdline` with legacy `winos.*` parameters (old GRUB configs) read as `favoros.*`.
fn kernel_cmdline() -> std::io::Result<String> {
    fs::read_to_string("/proc/cmdline").map(|c| legacy_cmdline(&c))
}

pub fn legacy_cmdline(c: &str) -> String {
    c.split_whitespace()
        .map(|t| match t.strip_prefix("winos.").or_else(|| t.strip_prefix("wili.")) {
            Some(rest) => format!("favoros.{rest}"),
            None => t.to_string(),
        })
        .collect::<Vec<_>>()
        .join(" ")
}

fn is_stage2() -> bool {
    Path::new("/etc/favor-stage2").exists() || Path::new("/etc/winos-stage2").exists()
}

/// FavorOS name for a file created by WiLi OS (wili.toml → favor.toml,
/// winos-rootfs.sqsh → favor-rootfs.sqsh, …); `None` when nothing changes.
pub fn legacy_name(name: &str) -> Option<String> {
    let (dot, rest) = match name.strip_prefix('.') {
        Some(r) => (".", r),
        None => ("", name),
    };
    for (old, new) in [("wili-os", "favoros"), ("wilios", "favoros"), ("winos", "favor"), ("wili", "favor")] {
        let Some(tail) = rest.strip_prefix(old) else { continue };
        // Only whole words: «wili.toml», «winos-rootfs…», not «wilight».
        if tail.chars().next().is_some_and(|c| c.is_alphanumeric()) {
            continue;
        }
        let new = if old == "winos" && (tail.is_empty() || tail.starts_with('.')) { "favoros" } else { new };
        return Some(format!("{dot}{new}{tail}"));
    }
    None
}

/// Renames WiLi OS files in `dir` to their FavorOS names (once; existing new files win).
fn migrate_legacy_names(dir: &Path) {
    migrate_legacy_names_except(dir, "\0");
}

fn migrate_legacy_names_except(dir: &Path, keep: &str) {
    let Ok(rd) = fs::read_dir(dir) else { return };
    for e in rd.flatten() {
        let name = e.file_name().to_string_lossy().into_owned();
        if name.contains(keep) {
            continue;
        }
        if let Some(new) = legacy_name(&name) {
            let dst = dir.join(&new);
            if !dst.exists() && fs::rename(e.path(), &dst).is_ok() {
                println!("[favor-init] Миграция: {name} → {new}");
            }
        }
    }
}

/// Old stage 1 (WiLi OS initramfs still on the ESP) mounts the volume at /var/lib/winos.
fn adopt_legacy_mount() {
    let old = Path::new("/var/lib/winos");
    let new = Path::new("/var/lib/favoros");
    let old_used = fs::read_dir(old).map(|mut d| d.next().is_some()).unwrap_or(false);
    let new_used = fs::read_dir(new).map(|mut d| d.next().is_some()).unwrap_or(false);
    if old_used && !new_used {
        let _ = fs::create_dir_all(new);
        let _ = Command::new("mount").args(["--bind", "/var/lib/winos", "/var/lib/favoros"]).status();
        println!("[favor-init] Том WiLi OS подключён как /var/lib/favoros");
    }
}

/// A tablet keeps the first stage it was installed with; updates do not touch it. One made before
/// the common image puts the modules of the running kernel and the firmware of the device into
/// `/usr/lib`, while `/lib` is a folder of its own now: no touch screen, no Wi-Fi, no USB input.
fn adopt_drivers_of_old_stage1() {
    let Ok(krel) = fs::read_to_string("/proc/sys/kernel/osrelease") else { return };
    for (from, to) in drivers_left_aside(Path::new("/"), krel.trim()) {
        let _ = fs::create_dir_all(&to);
        let ok = mount_fs(&from.to_string_lossy(), &to.to_string_lossy(), "", libc::MS_BIND, None);
        println!("[favor-init] {} → {}: {}", from.display(), to.display(), if ok { "OK" } else { "failed" });
    }
}

/// Folders of the first stage under `root` that are not where the system looks for them.
fn drivers_left_aside(root: &Path, krel: &str) -> Vec<(PathBuf, PathBuf)> {
    use std::os::unix::fs::MetadataExt;
    let (lib, usr) = (root.join("lib"), root.join("usr/lib"));
    let id = |p: &Path| fs::metadata(p).map(|m| (m.dev(), m.ino())).ok();
    if id(&lib).is_none() || id(&lib) == id(&usr) {
        return Vec::new();
    }
    let mut out = Vec::new();
    let modules = Path::new("modules").join(krel);
    if usr.join(&modules).join("modules.dep").is_file() && !lib.join(&modules).join("modules.dep").is_file() {
        out.push((usr.join(&modules), lib.join(&modules)));
    }
    let firmware = usr.join("firmware");
    if fs::read_dir(&firmware).is_ok_and(|mut d| d.next().is_some()) && id(&firmware) != id(&lib.join("firmware")) {
        out.push((firmware, lib.join("firmware")));
    }
    out
}

/// User files created under WiLi OS names (state, desktop layout).
fn migrate_user_files(favor_root: &Path) {
    // The root image keeps its name here: a WiLi OS stage 1 still on the ESP looks for
    // winos-rootfs.sqsh; only the FavorOS stage 1 renames it (try_switch_root_installed).
    migrate_legacy_names_except(&favor_root.join("system"), "rootfs.sqsh");
    // C:\WiLi → C:\FavorOS (logs, system data shown in Files).
    let (old_c, new_c) = (favor_root.join("drive_c").join("WiLi"), favor_root.join("drive_c").join("FavorOS"));
    if old_c.is_dir() && !new_c.exists() {
        let _ = fs::rename(&old_c, &new_c);
    }
    let users = favor_root.join("drive_c").join("Users");
    for u in fs::read_dir(&users).into_iter().flatten().flatten() {
        let home = u.path();
        migrate_legacy_names(&home.join(".local").join("state"));
        migrate_legacy_names(&home.join(".config"));
        migrate_legacy_names(&home.join("Desktop"));
    }
}

/// Animated logo on the framebuffer (no console text during boot and shutdown).
pub fn start_splash(mode: &str) -> Option<u32> {
    if Path::new("/proc/cmdline").exists() && fs::read_to_string("/proc/cmdline").is_ok_and(|c| c.contains("favoros.nogui") || c.contains("winos.nogui")) {
        return None;
    }
    if !Path::new("/usr/bin/favor-splash").exists() {
        return None;
    }
    // On a phone or a tablet the menu of Favor Boot has left the logo on the screen.
    let follows = mode == "--boot" && phone_partition(&kernel_cmdline().unwrap_or_default()).is_some();
    Command::new("/usr/bin/favor-splash")
        .arg(mode)
        .args(follows.then_some("--follows"))
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn()
        .ok()
        .map(|c| c.id())
}

/// Written every hour and at shutdown: the last moment this system knows to have passed.
const CLOCK_FILE: &str = "/var/lib/favoros/system/clock";

fn run_stage2() {
    power::install();
    // Before anything checks a certificate or writes a file: a device without a clock of its own
    // starts in 1970.
    if favor_sys::timesync::raise_clock(&[Path::new("/etc/favor-release"), Path::new(CLOCK_FILE)]) {
        println!("[favor-init] Часы отставали: до сверки по сети взято последнее известное время");
    }
    // ostree/flatpak stage downloads in /var/tmp; without it every install fails (O_TMPFILE).
    let _ = fs::create_dir_all("/var/tmp");
    let _ = fs::set_permissions("/var/tmp", std::os::unix::fs::PermissionsExt::from_mode(0o1777));

    // 1. Mount core Linux kernel filesystems
    mount_fs("proc", "/proc", "proc", 0, None);
    mount_fs("sysfs", "/sys", "sysfs", 0, None);
    mount_fs("devtmpfs", "/dev", "devtmpfs", 0, None);
    mount_fs("devpts", "/dev/pts", "devpts", 0, None);
    mount_fs("tmpfs", "/dev/shm", "tmpfs", 0, None);
    // Core dumps of crashed / hung system programs (favor-comp's watchdog) for debugging.
    let _ = fs::create_dir_all("/var/log/crash");
    let _ = fs::write("/proc/sys/kernel/core_pattern", "/var/log/crash/core.%e.%p");
    kernel_crash::restart_after_crash();
    hang_guard::start();
    usb_quirks::apply(Path::new("/sys/module/usbcore/parameters/quirks"));
    // Every thread takes a number, those of the kernel too, and one program that writes a lot used
    // up the kernel's 32768 on a PC with 32 processors: nothing could start. The value of other
    // systems (systemd). Android has a limit of its own (favor-droid).
    let _ = fs::write("/proc/sys/kernel/pid_max", "4194304");
    // Windows games and large programs map many regions (Proton's value).
    let _ = fs::write("/proc/sys/vm/max_map_count", "1048576");
    // Chromium/WebView2 and wineserver need a high open-file limit; the kernel
    // default (1024/4096) causes wineserver to fail with ERROR_TOO_MANY_OPEN_FILES.
    let _ = fs::write("/proc/sys/fs/nr_open", "1048576");
    // Ping without privileges for every user: Windows programs and launchers test the network
    // with ICMP (Wine's IcmpSendEcho uses an unprivileged ICMP socket).
    let _ = fs::write("/proc/sys/net/ipv4/ping_group_range", "0 2147483647");
    // What every desktop Linux sets: root (the compositor, Files, Settings) never follows a
    // link or opens a file someone else planted in /tmp or another shared sticky folder, and
    // kernel addresses stay hidden from programs.
    for (k, v) in [
        ("fs/protected_symlinks", "1"),
        ("fs/protected_hardlinks", "1"),
        ("fs/protected_regular", "1"),
        ("fs/protected_fifos", "1"),
        ("kernel/kptr_restrict", "1"),
    ] {
        let _ = fs::write(format!("/proc/sys/{k}"), v);
    }
    let nofile = libc::rlimit {
        rlim_cur: 524_288,
        rlim_max: 524_288,
    };
    unsafe {
        libc::setrlimit(libc::RLIMIT_NOFILE, &nofile);
    }
    // devtmpfs has no /dev/fd and the std streams: bash process substitution `<(…)`
    // (makepkg, many install scripts) and `cat /dev/stdin` need them.
    for (link, target) in [
        ("/dev/fd", "/proc/self/fd"),
        ("/dev/stdin", "/proc/self/fd/0"),
        ("/dev/stdout", "/proc/self/fd/1"),
        ("/dev/stderr", "/proc/self/fd/2"),
        ("/dev/core", "/proc/kcore"),
    ] {
        if fs::symlink_metadata(link).is_err() {
            let _ = std::os::unix::fs::symlink(target, link);
        }
    }
    mount_fs("tmpfs", "/run", "tmpfs", 0, None);
    power::take_requests();
    start_splash("--boot");
    mount_fs("tmpfs", "/tmp", "tmpfs", 0, None);
    mount_fs(
        "binfmt_misc",
        "/proc/sys/fs/binfmt_misc",
        "binfmt_misc",
        0,
        None,
    );
    if Path::new("/sys/firmware/efi").exists() {
        mount_fs(
            "efivarfs",
            "/sys/firmware/efi/efivars",
            "efivarfs",
            0,
            None,
        );
    }

    // Installed systems: the kernel on the EFI partition follows the image. Stage 1 does this
    // too, but a system updated from an older release still boots its old initramfs, so the
    // new image checks again here and restarts once into the new kernel.
    if Path::new("/etc/favor-installed-dev").is_file()
        && sync_boot_files("/usr/share/favoros/boot", "/var/lib/favoros/system/boot-sync.toml")
    {
        println!("[favor-init] Stage 2: ядро обновлено, перезапуск с новым ядром...");
        unsafe {
            libc::sync();
            libc::reboot(libc::RB_AUTOBOOT);
        }
    }

    // Ensure proper permissions on /tmp, /tmp/fontconfig, and /dev/shm for Wayland + Wine
    let _ = fs::create_dir_all("/tmp/fontconfig");
    unsafe {
        let tmp = CString::new("/tmp").unwrap();
        let shm = CString::new("/dev/shm").unwrap();
        libc::chmod(tmp.as_ptr(), 0o1777);
        libc::chmod(shm.as_ptr(), 0o1777);
    }

    let kernel_ver = fs::read_to_string("/proc/sys/kernel/osrelease")
        .map(|s| s.trim().to_string())
        .unwrap_or_else(|_| "unknown".to_string());

    println!();
    println!("============================================================");
    println!("  FavorOS v0.5 — Standalone Windows-compatible OS (Linux {kernel_ver})");
    println!("  PID 1 init (favor-init) starting full userspace...");
    println!("============================================================");

    // 2. Set system hostname & enable mdev hotplug device manager
    let host = "FavorOS-PC";
    unsafe {
        libc::sethostname(host.as_ptr() as *const libc::c_char, host.len());
    }
    if Path::new("/bin/mdev").exists() {
        let _ = fs::write("/proc/sys/kernel/hotplug", "/bin/mdev\n");
        let _ = Command::new("/bin/mdev").arg("-s").status();
        println!("[favor-init] Менеджер устройств mdev (hotplug) активирован");
    }

    // 2.5 Coldplug real laptop/PC PCI, ACPI, HID & USB hardware drivers (i915/xe/amdgpu/nouveau/Wi-Fi)
    //     now that /lib/firmware and /lib/modules are available on the mounted RootFS!
    if is_trial() {
        println!("[favor-init] Пробный запуск: запись на внутренние диски запрещена ({})", seal_internal_disks());
    } else if phone_partition(&kernel_cmdline().unwrap_or_default()).is_some() {
        let root = fs::read_to_string("/etc/favor-installed-dev").unwrap_or_default();
        println!("[favor-init] Phone: {} partitions of the maker are closed for writing", seal_disks_but(Some(root.trim())));
    }
    adopt_drivers_of_old_stage1();
    // Before the drivers: they are the likeliest to bring a new system down.
    let watch_image = count_start_of_image();
    // Only after the menu or the recovery is there any at this moment.
    if phone_partition(&kernel_cmdline().unwrap_or_default()).is_some() {
        match rescue::start_the_other_processors(Path::new("/sys/class/remoteproc")) {
            0 => {}
            n => println!("[favor-init] Phone: {n} processors begin anew with the firmware of the system"),
        }
    }
    coldplug_hardware_modules();
    start_udevd();
    use_board_mesa();
    use_board_settings(Path::new("/usr/share/favoros/board"), Path::new("/"), &fs::read("/proc/device-tree/compatible").unwrap_or_default());
    // Tablet board support (Lenovo Legion Y700 Gen 5 / TB323FU): no-op on PC.
    tb323fu::early_bringup();

    // 3. Load native FavorOS Ring 0 kernel modules (favor_nt.ko + binfmt_pe.ko)
    let favor_nt_loaded = load_kernel_module("/lib/modules/favoros/favor_nt.ko")
        || modprobe_module("favor_nt");
    if Path::new("/dev/favor_nt").exists() {
        // Root and the desktop user (Wine runs as either), not every account.
        if let Ok(c) = CString::new("/dev/favor_nt") {
            unsafe {
                libc::chown(c.as_ptr(), 0, user_session::session_gid());
                libc::chmod(c.as_ptr(), 0o660);
            }
        }
    }
    if favor_nt_loaded || Path::new("/dev/favor_nt").exists() {
        println!("[favor-init] Нативный модуль ядра favor_nt.ko загружен -> /dev/favor_nt (NT Registry + Named Pipes)");
    } else {
        println!("[favor-init] Информация: favor_nt.ko не загружен (будет использован user-space fallback)");
    }

    let binfmt_pe_loaded = load_kernel_module("/lib/modules/favoros/binfmt_pe.ko")
        || modprobe_module("binfmt_pe");
    if binfmt_pe_loaded || Path::new("/sys/module/binfmt_pe").exists() {
        println!("[favor-init] Нативный загрузчик binfmt_pe.ko активен в ядре (MZ + PE\\0\\0 -> /usr/bin/favor-exec)");
    } else if register_binfmt_pe() {
        println!("[favor-init] Формат PE (.exe / MZ) зарегистрирован через binfmt_misc -> /usr/bin/favor-exec");
    } else {
        println!("[favor-init] Предупреждение: не удалось зарегистрировать PE-загрузчик в ядре");
    }

    if cfg!(target_arch = "aarch64") && Path::new(X86_TRANSLATOR).exists() {
        if !Path::new("/proc/sys/fs/binfmt_misc/register").exists() && modprobe_module("binfmt_misc") {
            // A module in the kernels of some devices.
            mount_fs("binfmt_misc", "/proc/sys/fs/binfmt_misc", "binfmt_misc", 0, None);
        }
        for (name, magic, mask) in BINFMT_X86 {
            let known = Path::new("/proc/sys/fs/binfmt_misc").join(name).exists();
            if !known && fs::write("/proc/sys/fs/binfmt_misc/register", format!(":{name}:M:0:{magic}:{mask}:{X86_TRANSLATOR}:POCF")).is_err() {
                println!("[favor-init] Предупреждение: переводчик программ для ПК не зарегистрирован в ядре ({name})");
            }
        }
    }

    // 4. Verify kernel /dev/ntsync
    if Path::new("/dev/ntsync").exists() {
        println!("[favor-init] Ядерный драйвер /dev/ntsync активен");
    } else {
        println!("[favor-init] Предупреждение: /dev/ntsync отсутствует в этом ядре");
    }

    // 5. Mount persistent C:\ storage disk (already bind-mounted if booted from installed RAID/NVMe!)
    let favor_root = Path::new("/var/lib/favoros");
    let _ = fs::create_dir_all(favor_root);
    adopt_legacy_mount();
    migrate_user_files(favor_root);
    let installed_dev = fs::read_to_string("/etc/favor-installed-dev")
        .or_else(|_| fs::read_to_string("/etc/winos-installed-dev"))
        .ok()
        .map(|s| s.trim().to_string())
        .filter(|s| !s.is_empty());

    let mut installed_user = "User".to_string();
    let mut installed_display_name = String::new();
    let mut linux_hash = String::new();
    if let Some(ref dev) = installed_dev {
        // Ensure persistent `/var/lib/favoros` (Drive C:\ + /system) is always mounted read-write.
        if !mount_fs("", "/var/lib/favoros", "", libc::MS_REMOUNT, None) {
            let _ = Command::new("mount")
                .args(["-o", "remount,rw", "/var/lib/favoros"])
                .stdout(Stdio::null())
                .stderr(Stdio::null())
                .status();
        }
        println!("[favor-init] Активен установленный системный том {dev} -> /var/lib/favoros (C:\\)");
        if let Ok(cfg) = fs::read_to_string("/var/lib/favoros/system/favor-install.toml") {
            for line in cfg.lines() {
                if let Some(val) = line.strip_prefix("user = ") {
                    let clean = val.trim().trim_matches('"');
                    if !clean.is_empty() {
                        installed_user = clean.to_string();
                    }
                } else if let Some(val) = line.strip_prefix("display_name = ") {
                    let clean = val.trim().trim_matches('"');
                    if !clean.is_empty() {
                        installed_display_name = clean.to_string();
                    }
                } else if let Some(val) = line.strip_prefix("linux_password_hash = ") {
                    linux_hash = val.trim().trim_matches('"').to_string();
                } else if let Some(val) = line.strip_prefix("hostname = ") {
                    let clean = val.trim().trim_matches('"');
                    if !clean.is_empty() {
                        unsafe {
                            libc::sethostname(clean.as_ptr() as *const libc::c_char, clean.len());
                        }
                        let _ = fs::write("/etc/hostname", format!("{clean}\n"));
                        let _ = fs::write(
                            "/etc/hosts",
                            format!("127.0.0.1\tlocalhost {clean}\n::1\t\tlocalhost {clean}\n127.0.1.1\t{clean}\n"),
                        );
                    }
                }
            }
        }
    } else {
        let drive_c_dev = if is_stage2() && Path::new("/dev/vdb").exists() {
            Some("/dev/vdb")
        } else if !is_stage2() && Path::new("/dev/vda").exists() {
            Some("/dev/vda")
        } else {
            None
        };

        if let Some(dev) = drive_c_dev {
            if mount_fs(dev, "/var/lib/favoros", "ext4", 0, None) {
                println!("[favor-init] Диск {dev} смонтирован как корень FavorOS (C:\\)");
            } else {
                println!("[favor-init] Не удалось смонтировать {dev}, используется tmpfs для C:\\");
                mount_fs("tmpfs", "/var/lib/favoros", "tmpfs", 0, None);
            }
        } else {
            println!("[favor-init] Постоянный диск C:\\ не найден, используется tmpfs");
            mount_fs("tmpfs", "/var/lib/favoros", "tmpfs", 0, None);
        }
    }

    if is_trial() {
        adopt_trial_device_files(favor_root);
        trial_ssh(favor_root);
        trial_wifi();
    }
    if installed_dev.is_none() {
        favor_sys::extras::attach_live(favor_root);
    }
    migrate_user_files(favor_root);
    ld_cache::refresh(favor_root);
    // 5.5 Apply persisted user system settings (hostname, ACPI/CPU power profile)
    if let Ok(cfg) = fs::read_to_string("/var/lib/favoros/system/favor-settings.toml") {
        for line in cfg.lines() {
            if let Some(val) = line.strip_prefix("hostname = ") {
                let clean = val.trim().trim_matches('"');
                if !clean.is_empty() {
                    unsafe {
                        libc::sethostname(clean.as_ptr() as *const libc::c_char, clean.len());
                    }
                }
            }
        }
    }
    // The power mode chosen last (Settings or the quick panel); the installer's choice before
    // the first switch. Applied by whatever this computer has: ACPI profile, power-profiles-daemon
    // or the CPU's energy preference.
    {
        use favor_sys::power;
        let installed = fs::read_to_string("/var/lib/favoros/system/favor-settings.toml").ok().and_then(|cfg| {
            cfg.lines().find_map(|l| l.strip_prefix("power_profile = ").and_then(|v| power::parse_powerprofilesctl(v.trim().trim_matches('"'))))
        });
        if let Some(mode) = power::saved_power_mode().or(installed) {
            match power::apply_power_mode(mode) {
                Ok(_) => println!("[favor-init] Режим питания: {}", power::saved_mode_name(mode)),
                Err(e) => eprintln!("[favor-init] Режим питания: {e}"),
            }
        }
    }

    // 6. Initialize unified C:\ drive and synchronize Windows drive letters
    let sysroot = WinSysroot::new(favor_root, &installed_user);
    match sysroot.initialize() {
        Ok(status) => {
            println!(
                "[favor-init] Диск C:\\ готов (casefold={}, Z:\\ скрыт={})",
                status.casefold_enabled, status.drive_z_hidden
            );
            seed_builtin_demos(&status.drive_c);
        }
        Err(e) => eprintln!("[favor-init] Ошибка инициализации C:\\: {e}"),
    }

    let drives = sysroot.clone();
    std::thread::spawn(move || {
        if let Err(e) = favor_volumed::watch_drives(&drives) {
            eprintln!("[favor-init] drive letters: {e}");
        }
    });

    // 7. Bring up networking (loopback + eth0 DHCP via dhcpcd in background),
    //    modern nftables firewall, remote access daemons (SSH/RDP), & Flatpak/Flathub store
    favor_sysroot::accounts::apply(&installed_user, &linux_hash);
    if !installed_display_name.is_empty() {
        if let Ok(pw) = fs::read_to_string("/etc/passwd") {
            let updated = favor_config::users::rewrite_passwd_gecos_by_uid(
                &pw,
                favor_config::SESSION_UID,
                &installed_display_name,
            );
            if updated != pw {
                let _ = fs::write("/etc/passwd", updated);
            }
        }
    }
    // Everyone added in Settings → Users.
    favor_sysroot::accounts::apply_extra(favor_root);
    apply_timezone(favor_root);
    favor_config::i18n::set_lang(&favor_config::Settings::load(favor_root).locale.language);
    // USB devices set to their Windows driver: no Linux driver takes them, from the first moment.
    spawn_usb_modes(favor_root);
    apply_machine_id(favor_root);
    keep_last_words(favor_root);
    tb323fu::radio_bringup();
    pci_latency::allow_rest();
    // The firewall first: no network service may listen unprotected for a moment.
    init_firewall(favor_root);
    bring_up_network(favor_root);
    spawn_time_sync(favor_root);
    spawn_kernel_log();
    link_debian_repo_dirs(favor_root);
    // Settings (the desktop user) sets the keyboard backlight level directly.
    if let Ok(rd) = fs::read_dir("/sys/class/leds") {
        for e in rd.flatten() {
            if e.file_name().to_string_lossy().contains("kbd_backlight") {
                let _ = fs::set_permissions(e.path().join("brightness"), fs::Permissions::from_mode(0o666));
            }
        }
    }
    spawn_cache_reaper(favor_root);
    init_printing(favor_root);
    init_remote_services(favor_root);
    init_flatpak_store();
    // Drives of the computer are mounted at startup (Settings → Disks switches single ones off).
    if Path::new("/usr/bin/favor-settings").is_file() {
        let _ = fs::create_dir_all("/var/log/services");
        if let Ok(f) = OpenOptions::new().create(true).append(true).open("/var/log/services/automount.out") {
            let _ = Command::new("/usr/bin/favor-settings")
                .arg("--automount-disks")
                .stdin(Stdio::null())
                .stdout(Stdio::null())
                .stderr(Stdio::from(f))
                .spawn();
        }
    }
    // Service manager (systemctl / service): user and package services, enabled ones start now.
    if Path::new("/usr/bin/favor-svc").is_file() {
        let _ = fs::create_dir_all("/var/log/services");
        match OpenOptions::new().create(true).append(true).open("/var/log/services/favor-svc.out") {
            Ok(f) => {
                let f2 = f.try_clone().ok();
                let mut c = Command::new("/usr/bin/favor-svc");
                c.arg("daemon").stdin(Stdio::null()).stdout(Stdio::from(f));
                if let Some(f2) = f2 {
                    c.stderr(Stdio::from(f2));
                }
                if c.spawn().is_err() {
                    eprintln!("[favor-init] favor-svc не запустился");
                }
            }
            Err(e) => eprintln!("[favor-init] favor-svc: {e}"),
        }
    }
    // The charge limit and the power mode without the charger (Settings → Power), and the tuning of
    // graphics cards (Settings → Graphics): apart, so that a driver's library cannot take the
    // battery's service with it.
    if Path::new("/usr/bin/favor-power").is_file() {
        let _ = fs::create_dir_all("/var/log/services");
        for (what, log) in [("--service", "/var/log/services/favor-power.out"), ("--gpu", "/var/log/services/favor-gpu.out")] {
            std::thread::spawn(move || loop {
                let log = OpenOptions::new().create(true).append(true).open(log);
                let mut c = Command::new("/usr/bin/favor-power");
                c.arg(what).stdin(Stdio::null()).stdout(Stdio::null());
                c.stderr(log.map_or_else(|_| Stdio::null(), Stdio::from));
                let _ = c.status();
                std::thread::sleep(std::time::Duration::from_secs(10));
            });
        }
    }
    // The fans: the board keeps them until a person chooses a profile (Settings → Fans).
    if Path::new("/usr/bin/favor-fans").is_file() {
        let _ = fs::create_dir_all("/var/log/services");
        std::thread::spawn(|| loop {
            let log = OpenOptions::new().create(true).append(true).open("/var/log/services/favor-fans.out");
            let mut c = Command::new("/usr/bin/favor-fans");
            c.arg("--service").stdin(Stdio::null()).stdout(Stdio::null());
            c.stderr(log.map_or_else(|_| Stdio::null(), Stdio::from));
            let _ = c.status();
            // Started again soon: only then fans of a killed service go back to the board.
            std::thread::sleep(std::time::Duration::from_secs(2));
        });
    }
    // The Wi-Fi hotspot: off until a person switches it on.
    if Path::new("/usr/bin/favor-hotspot").is_file() {
        let _ = fs::create_dir_all("/var/log/services");
        std::thread::spawn(|| loop {
            let log = OpenOptions::new().create(true).append(true).open("/var/log/services/favor-hotspot.out");
            let mut c = Command::new("/usr/bin/favor-hotspot");
            c.arg("--service").stdin(Stdio::null());
            c.stdout(log.as_ref().ok().and_then(|f| f.try_clone().ok()).map_or_else(Stdio::null, Stdio::from));
            c.stderr(log.map_or_else(|_| Stdio::null(), Stdio::from));
            let _ = c.status();
            std::thread::sleep(std::time::Duration::from_secs(10));
        });
    }
    // Root Android subsystem daemon (`favor-droid daemon`): allows unprivileged users to start/stop
    // their own Android container authenticated via SO_PEERCRED (`tasks/59-android.md` §59.3).
    if Path::new("/usr/bin/favor-droid").is_file() {
        let _ = fs::create_dir_all("/var/log/services");
        if let Ok(f) = OpenOptions::new()
            .create(true)
            .append(true)
            .open("/var/log/services/favor-droid.out")
        {
            let f2 = f.try_clone().ok();
            let mut c = Command::new("/usr/bin/favor-droid");
            c.arg("daemon").stdin(Stdio::null()).stdout(Stdio::from(f));
            if let Some(f2) = f2 {
                c.stderr(Stdio::from(f2));
            }
            let _ = c.spawn();
        }
    }
    if installed_dev.is_some() {
        std::thread::spawn(fill_extras);
    }

    // 8. Hardware & Runtime inventory report
    let has_gpu = (0..4).any(|i| Path::new(&format!("/dev/dri/card{i}")).exists())
        || Path::new("/dev/fb0").exists();
    let has_audio = Path::new("/dev/snd").exists()
        && fs::read_dir("/dev/snd")
            .map(|mut rd| rd.next().is_some())
            .unwrap_or(false);
    let has_win32 = Path::new("/opt/favoros/runtime/bin/wine").exists();
    let has_flatpak = Path::new("/usr/bin/flatpak").exists();
    let has_nft = Path::new("/usr/sbin/nft").exists() || Path::new("/sbin/nft").exists();
    let has_bash = Path::new("/usr/bin/bash").exists();
    let has_mc = Path::new("/usr/bin/favor-monitor").exists();
    println!(
        "[favor-init] Подсистемы: GPU={} | Audio={} | Firewall(nft)={} | Bash={} | TaskManager={} | Win32={} | Flatpak={}",
        if has_gpu { "OK" } else { "--" },
        if has_audio { "OK" } else { "--" },
        if has_nft { "OK" } else { "--" },
        if has_bash { "OK" } else { "--" },
        if has_mc { "OK" } else { "--" },
        if has_win32 { "OK" } else { "--" },
        if has_flatpak { "OK" } else { "--" }
    );

    // 8b. Swap: zram (= RAM, priority 100) + disk swap file (= ½ RAM, priority 10).
    setup_swap(favor_root, cmdline_has("favoros.live=1"));
    drive_layout(favor_root);

    // 9. Graphical session: favor-comp on DRM/KMS (simpledrm included); console otherwise.
    if tb323fu::is_tb323fu() {
        let log_dir = favor_root.join("system");
        let _ = fs::create_dir_all(&log_dir);
        let _ = fs::create_dir_all("/var/log");
        for name in ["favor-session.log", "favor-comp.log"] {
            let dst = log_dir.join(name);
            let lnk = Path::new("/var/log").join(name);
            let _ = fs::remove_file(&lnk);
            let _ = std::os::unix::fs::symlink(&dst, &lnk);
        }
    }
    let cmdline = kernel_cmdline().unwrap_or_default();
    let nogui = cmdline.contains("favoros.nogui");
    let desktop = has_gpu && !nogui && Path::new("/usr/bin/favor-comp").exists();
    let slots = !is_trial() && phone_partition(&cmdline).is_some();
    if watch_image || slots {
        std::thread::spawn(move || watch_start(desktop, watch_image, slots));
    }
    if desktop {
        launch_favor_session(favor_root, cmdline.contains("favoros.live=1") || cmdline.contains("favoros.installer=1"));
    }

    // 10. Interactive serial/TTY console (always available for diagnostics & CLI)
    // If kernel cmdline ends with `console=tty0` (real PC monitor+keyboard) while `console=ttyS0`
    // is also configured, spawn a parallel maintenance shell on `/dev/ttyS0` for serial/QEMU access.
    spawn_serial_shell_if_needed(&cmdline);
    spawn_orphan_reaper();

    println!();
    println!("FavorOS готова. Команды: `favor update`, `favoros doctor`, `favoros nt-check`, `favoros drives`, `favoros inspect`, `favoros run`.");
    println!();

    let mut console_backoff_ms: u64 = 0;
    loop {
        if console_backoff_ms > 0 {
            std::thread::sleep(std::time::Duration::from_millis(console_backoff_ms));
        }
        if let Ok(tty) = OpenOptions::new().read(true).write(true).open("/dev/console") {
            console_gate::wait_for_login(&tty, &cmdline);
        }
        let console_started = std::time::Instant::now();
        // bash on consoles (busybox sh on images that predate the GNU command line).
        let shell = if Path::new("/usr/bin/bash").exists() {
            "/usr/bin/bash"
        } else if Path::new("/bin/sh").exists() {
            "/bin/sh"
        } else {
            "/bin/busybox"
        };
        let mut cmd = Command::new(shell);
        if shell == "/bin/busybox" {
            cmd.arg("sh");
        }
        cmd.env("FAVOR_ROOT", "/var/lib/favoros");
        cmd.env("HOME", "/root");
        cmd.env("SHELL", shell);
        cmd.env("TERM", "xterm-256color");
        cmd.env("XDG_RUNTIME_DIR", "/run");
        cmd.env("WAYLAND_DISPLAY", "favor-0");
        cmd.env("FLATPAK_USER_DIR", "/var/lib/favoros/flatpak");
        cmd.env("SSL_CERT_FILE", "/etc/ssl/certs/ca-certificates.crt");
        cmd.env("GIO_EXTRA_MODULES", favor_config::arch::GIO_MODULES);
        cmd.env("PATH", "/opt/favoros/runtime/bin:/usr/sbin:/usr/bin:/sbin:/bin");
        cmd.env("PS1", "C:\\> ");
        let _ = cmd.status();

        unsafe {
            while libc::waitpid(-1, std::ptr::null_mut(), libc::WNOHANG) > 0 {}
        }
        console_backoff_ms = if console_started.elapsed() < std::time::Duration::from_secs(3) {
            (console_backoff_ms * 2).clamp(500, 60_000)
        } else {
            0
        };
        println!("[favor-init] Сессия консоли завершена, перезапуск (Ctrl+A X в QEMU для выхода)...");
    }
}

fn cmdline_has(flag: &str) -> bool {
    kernel_cmdline().map(|c| c.split_whitespace().any(|w| w == flag)).unwrap_or(false)
}

fn mem_total_bytes() -> u64 {
    fs::read_to_string("/proc/meminfo")
        .ok()
        .and_then(|m| m.lines().find(|l| l.starts_with("MemTotal:")).and_then(|l| l.split_whitespace().nth(1)?.parse::<u64>().ok()))
        .map(|kb| kb * 1024)
        .unwrap_or(0)
}

/// Writes a v1 swap header (what `mkswap` does) to the first page of `dev` of `size` bytes.
fn write_swap_header(dev: &Path, size: u64) -> std::io::Result<()> {
    use std::io::{Seek, SeekFrom, Write};
    const PAGE: u64 = 4096;
    let pages = size / PAGE;
    if pages < 10 {
        return Err(std::io::Error::other("swap area too small"));
    }
    let mut page = vec![0u8; PAGE as usize];
    // struct swap_header_v1_2 at offset 1024: version, last_page, nr_badpages, uuid[16], label[16].
    page[1024..1028].copy_from_slice(&1u32.to_le_bytes());
    page[1028..1032].copy_from_slice(&((pages - 1) as u32).to_le_bytes());
    let mut uuid = [0u8; 16];
    if let Ok(mut r) = fs::File::open("/dev/urandom") {
        use std::io::Read;
        let _ = r.read_exact(&mut uuid);
    }
    uuid[6] = (uuid[6] & 0x0F) | 0x40;
    uuid[8] = (uuid[8] & 0x3F) | 0x80;
    page[1036..1052].copy_from_slice(&uuid);
    page[(PAGE as usize - 10)..].copy_from_slice(b"SWAPSPACE2");
    let mut f = OpenOptions::new().write(true).open(dev)?;
    f.seek(SeekFrom::Start(0))?;
    f.write_all(&page)?;
    f.sync_all()
}

/// File with where the hibernation image goes: "major:minor offset" (device of drive C: and the
/// swap file's first page on it), written by stage 2.
const RESUME_FILE: &str = "system/hibernate-resume";

/// Stage 1: if a hibernation image is waiting in the swap file, resume from it. Drive C: is
/// read with `ro,noload` (no journal replay — the hibernated system still has it mounted), then
/// unmounted; writing `/sys/power/resume` makes the kernel load the image and never return here.
fn try_resume_from_hibernation(dev: &str) {
    let probe = "/mnt/resume-probe";
    if !peek_ext4(dev, probe) {
        return;
    }
    let info = fs::read_to_string(Path::new(probe).join(RESUME_FILE)).unwrap_or_default();
    unsafe {
        let c = CString::new(probe).unwrap_or_default();
        libc::umount2(c.as_ptr(), 0);
    }
    let mut it = info.split_whitespace();
    let (Some(devno), Some(offset)) = (it.next(), it.next()) else { return };
    if devno.split(':').count() != 2 || offset.parse::<u64>().is_err() {
        return;
    }
    println!("[favor-init] Stage 1: проверка образа гибернации ({devno}, смещение {offset})");
    let _ = fs::write("/sys/power/resume_offset", offset);
    let _ = fs::write("/sys/power/resume", devno);
    // Still here: there was no image (a normal boot).
}

/// Stage 2: points the kernel at the swap file for hibernation and records the place for
/// stage 1 (see [`try_resume_from_hibernation`]).
fn prepare_hibernation(favor_root: &Path, swapfile: &Path, size: u64) {
    use std::os::unix::fs::MetadataExt;
    let Ok(meta) = fs::metadata(swapfile) else { return };
    let devno = format!("{}:{}", libc::major(meta.dev()), libc::minor(meta.dev()));
    let Some(phys) = first_physical_offset(swapfile) else { return };
    let page = 4096u64;
    let offset = phys / page;
    let _ = fs::write("/sys/power/resume_offset", offset.to_string());
    let _ = fs::write("/sys/power/resume", &devno);
    // The image has to fit the swap file (compressed, it usually is much smaller).
    let _ = fs::write("/sys/power/image_size", (size * 9 / 10).to_string());
    let _ = fs::write(favor_root.join(RESUME_FILE), format!("{devno} {offset}\n"));
    println!("[favor-init] гибернация: файл подкачки {devno}, смещение {offset}");
}

/// Physical byte offset (on its block device) of a file's first extent, via FIEMAP.
fn first_physical_offset(path: &Path) -> Option<u64> {
    #[repr(C)]
    struct Fiemap {
        start: u64,
        length: u64,
        flags: u32,
        mapped: u32,
        count: u32,
        reserved: u32,
        // One fiemap_extent.
        logical: u64,
        physical: u64,
        ext_len: u64,
        res64: [u64; 2],
        ext_flags: u32,
        res32: [u32; 3],
    }
    const FS_IOC_FIEMAP: libc::c_ulong = 0xC020_660B;
    const FIEMAP_FLAG_SYNC: u32 = 1;
    let f = fs::File::open(path).ok()?;
    let mut m = Fiemap {
        start: 0,
        length: u64::MAX,
        flags: FIEMAP_FLAG_SYNC,
        mapped: 0,
        count: 1,
        reserved: 0,
        logical: 0,
        physical: 0,
        ext_len: 0,
        res64: [0; 2],
        ext_flags: 0,
        res32: [0; 3],
    };
    // SAFETY: FIEMAP with room for exactly one extent, as requested in `count`.
    let rc = unsafe { libc::ioctl(f.as_raw_fd(), FS_IOC_FIEMAP, &mut m as *mut Fiemap) };
    (rc == 0 && m.mapped >= 1 && m.physical > 0).then_some(m.physical)
}

fn swap_on(path: &Path, priority: i32) -> bool {
    const SWAP_FLAG_PREFER: libc::c_int = 0x8000;
    let Ok(c) = CString::new(path.to_string_lossy().as_bytes()) else { return false };
    let flags = SWAP_FLAG_PREFER | (priority & 0x7FFF);
    unsafe { libc::swapon(c.as_ptr(), flags) == 0 }
}

/// zram as large as RAM (zstd, highest priority) — compressed swap in memory first; then a
/// swap file of ½ RAM on drive C: with lower priority for the rest. zswap stays off: in front
/// of zram it would compress every page twice. Runs in a thread (does not delay the desktop).
fn setup_swap(favor_root: &Path, live: bool) {
    let root = favor_root.to_path_buf();
    std::thread::spawn(move || {
        let ram = mem_total_bytes();
        if ram == 0 {
            return;
        }
        let _ = fs::write("/sys/module/zswap/parameters/enabled", "N");
        // zram0 (built into the kernel): algorithm before size, then format and enable.
        let zram = Path::new("/sys/block/zram0");
        if zram.exists() {
            let _ = fs::write(zram.join("reset"), "1");
            let _ = fs::write(zram.join("comp_algorithm"), "zstd");
            if fs::write(zram.join("disksize"), ram.to_string()).is_ok()
                && write_swap_header(Path::new("/dev/zram0"), ram).is_ok()
                && swap_on(Path::new("/dev/zram0"), 100)
            {
                println!("[favor-init] zram: {} МБ (zstd), приоритет 100", ram >> 20);
            } else {
                println!("[favor-init] zram не включён");
            }
        }
        // Disk swap file only on PC/NVMe installed systems; tablets booted from microSD
        // (TB323FU, 16 GB RAM + zstd zram at priority 100) skip the 8 GB disk swapfile to
        // avoid SD card wear and heavy boot write bursts.
        if !live && !tb323fu::is_tb323fu() {
            let file = root.join("system/swapfile");
            let want = (ram / 2) & !4095;
            let ok_size = fs::metadata(&file).map(|m| m.len() == want).unwrap_or(false);
            let ready = ok_size || {
                let _ = fs::remove_file(&file);
                OpenOptions::new().create(true).write(true).open(&file).ok().is_some_and(|f| {
                    let _ = fs::set_permissions(&file, fs::Permissions::from_mode(0o600));
                    unsafe { libc::fallocate(f.as_raw_fd(), 0, 0, want as libc::off_t) == 0 }
                })
            };
            if ready && write_swap_header(&file, want).is_ok() && swap_on(&file, 10) {
                println!("[favor-init] файл подкачки: {} МБ на диске C:, приоритет 10", want >> 20);
                prepare_hibernation(&root, &file, want);
            } else {
                let _ = fs::remove_file(&file);
                println!("[favor-init] файл подкачки на диске не включён");
            }
        }
        // Swap to compressed RAM eagerly, read one page at a time (zram has no seek cost).
        let _ = fs::write("/proc/sys/vm/swappiness", "180");
        let _ = fs::write("/proc/sys/vm/page-cluster", "0");
    });
}

/// PID 1 inherits every orphan (e.g. `flatpak` helpers whose parent exited). Children that
/// init owns are reaped by their own threads within ~2 s; a zombie that is still there on two
/// scans 5 s apart has no owner and is reaped here.
fn spawn_orphan_reaper() {
    std::thread::spawn(|| {
        let mut seen: Vec<libc::pid_t> = Vec::new();
        loop {
            std::thread::sleep(std::time::Duration::from_secs(5));
            // Mostly there is none, and the kernel says so at once.
            let now = if an_ended_child() { zombie_children_of_init() } else { Vec::new() };
            for pid in &now {
                if seen.contains(pid) {
                    unsafe { libc::waitpid(*pid, std::ptr::null_mut(), libc::WNOHANG) };
                }
            }
            seen = now;
        }
    });
}

/// Whether a child of this process has ended and nobody took its result yet; it is left there.
fn an_ended_child() -> bool {
    // SAFETY: the structure is filled by the call; nothing is reaped (WNOWAIT).
    unsafe {
        let mut info: libc::siginfo_t = std::mem::zeroed();
        libc::waitid(libc::P_ALL, 0, &mut info, libc::WEXITED | libc::WNOHANG | libc::WNOWAIT) == 0 && info.si_pid() != 0
    }
}

fn zombie_children_of_init() -> Vec<libc::pid_t> {
    let Ok(rd) = fs::read_dir("/proc") else { return Vec::new() };
    rd.flatten()
        .filter_map(|e| e.file_name().to_str()?.parse::<libc::pid_t>().ok())
        .filter(|pid| {
            let stat = fs::read_to_string(format!("/proc/{pid}/stat")).unwrap_or_default();
            // "pid (comm) S ppid ..." — comm may contain spaces, so parse after the last ')'.
            let rest = stat.rsplit_once(')').map(|(_, r)| r).unwrap_or("");
            let mut f = rest.split_whitespace();
            f.next() == Some("Z") && f.next() == Some("1")
        })
        .collect()
}

fn spawn_serial_shell_if_needed(cmdline: &str) {
    let Some(pos_s0) = cmdline.rfind(&format!("console={}", favor_config::arch::SERIAL_TTY)) else {
        return;
    };
    let pos_tty0 = cmdline.rfind("console=tty0");
    // Only spawn a secondary ttyS0 shell when tty0 owns /dev/console (comes after ttyS0)
    if !matches!(pos_tty0, Some(p0) if p0 > pos_s0) {
        return;
    }
    if !Path::new("/dev").join(favor_config::arch::SERIAL_TTY).exists() {
        return;
    }
    // Laptops expose /dev/ttyS0 without a real UART behind it (type 0 = PORT_UNKNOWN).
    let uart_type = fs::read_to_string(format!("/sys/class/tty/{}/type", favor_config::arch::SERIAL_TTY)).unwrap_or_default();
    if uart_type.trim() == "0" {
        return;
    }
    let mut backoff_ms: u64 = 200;
    let cmdline = cmdline.to_string();
    std::thread::spawn(move || loop {
        let Ok(tty) = OpenOptions::new().read(true).write(true).open(format!("/dev/{}", favor_config::arch::SERIAL_TTY)) else {
            std::thread::sleep(std::time::Duration::from_secs(2));
            return;
        };
        let Ok(tty_out) = tty.try_clone() else {
            return;
        };
        let Ok(tty_err) = tty.try_clone() else {
            return;
        };
        let _ = fs::write(
            &format!("/dev/{}", favor_config::arch::SERIAL_TTY),
            "\n[favor-init] FavorOS serial console ready.\n",
        );
        console_gate::wait_for_login(&tty, &cmdline);
        // bash on consoles (busybox sh on images that predate the GNU command line).
        let shell = if Path::new("/usr/bin/bash").exists() {
            "/usr/bin/bash"
        } else if Path::new("/bin/sh").exists() {
            "/bin/sh"
        } else {
            "/bin/busybox"
        };
        let mut cmd = Command::new(shell);
        if shell == "/bin/busybox" {
            cmd.arg("sh");
        } else if shell.ends_with("bash") {
            // Debug console for tools that drive it over the serial line: a plain "C:\>" prompt
            // without the colours and window titles of the Terminal.
            cmd.args(["--norc", "--noprofile", "-i"]);
        }
        cmd.stdin(Stdio::from(tty))
            .stdout(Stdio::from(tty_out))
            .stderr(Stdio::from(tty_err))
            .env("FAVOR_ROOT", "/var/lib/favoros")
            .env("HOME", "/root")
            .env("SHELL", shell)
            .env("TERM", "xterm-256color")
            .env("XDG_RUNTIME_DIR", "/run")
            .env("WAYLAND_DISPLAY", "favor-0")
            .env("FLATPAK_USER_DIR", "/var/lib/favoros/flatpak")
            .env("SSL_CERT_FILE", "/etc/ssl/certs/ca-certificates.crt")
            .env("GIO_EXTRA_MODULES", favor_config::arch::GIO_MODULES)
            .env("PATH", "/opt/favoros/runtime/bin:/usr/sbin:/usr/bin:/sbin:/bin")
            .env("PS1", "C:\\> ");
        let started = std::time::Instant::now();
        let _ = cmd.status();
        // A shell that dies immediately must not be respawned in a tight loop.
        backoff_ms = if started.elapsed() < std::time::Duration::from_secs(3) {
            (backoff_ms * 2).min(60_000)
        } else {
            200
        };
        std::thread::sleep(std::time::Duration::from_millis(backoff_ms));
    });
}

fn coldplug_hardware_modules() {
    let modprobe = if Path::new("/sbin/modprobe").is_file() {
        "/sbin/modprobe"
    } else if Path::new("/usr/sbin/modprobe").is_file() {
        "/usr/sbin/modprobe"
    } else {
        return;
    };

    // 1. Smart NVIDIA 620-open activation: if an NVIDIA GPU (PCI vendor 0x10de, class 0x03*)
    //    is present, load official `nvidia-drm modeset=1 fbdev=1` first; older pre-Turing GPUs
    //    that don't bind to nvidia-open automatically fall back to `nouveau` during PCI coldplug!
    let mut nvidia_gpu_present = false;
    if let Ok(entries) = fs::read_dir("/sys/bus/pci/devices") {
        for entry in entries.flatten() {
            let v = fs::read_to_string(entry.path().join("vendor")).unwrap_or_default();
            let c = fs::read_to_string(entry.path().join("class")).unwrap_or_default();
            if v.trim().eq_ignore_ascii_case("0x10de") && c.trim().starts_with("0x03") {
                nvidia_gpu_present = true;
                break;
            }
        }
    }

    let mut nvidia_bound = false;
    if nvidia_gpu_present {
        let _ = Command::new(modprobe)
            .args(["-q", "nvidia-drm", "modeset=1", "fbdev=1"])
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .status();
        let _ = Command::new(modprobe)
            .args(["-q", "nvidia-uvm"])
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .status();
        if let Ok(mut rd) = fs::read_dir("/sys/bus/pci/drivers/nvidia") {
            nvidia_bound = rd.any(|e| {
                e.ok()
                    .map(|x| x.file_name().to_string_lossy().starts_with("0000:"))
                    .unwrap_or(false)
            });
        }
        if nvidia_bound {
            println!("[favor-init] GPU NVIDIA 620-open (nvidia-drm modeset=1) активирован");
        }
    }

    // 2. Coldplug ALL PCI, ACPI, HID & USB hardware drivers (Intel/AMD/NVIDIA GPU, Wi-Fi,
    //    Bluetooth, SOF Audio, USB LAN, Webcams, Card Readers, Laptop WMI)
    let mut aliases: Vec<String> = Vec::new();
    for bus in ["pci", "acpi", "hid", "usb"] {
        let dir = format!("/sys/bus/{bus}/devices");
        let Ok(entries) = fs::read_dir(&dir) else {
            continue;
        };
        for entry in entries.flatten() {
            let p = entry.path();
            // Don't load nouveau if official NVIDIA 620 driver already bound the GPU
            if nvidia_bound && bus == "pci" {
                let v = fs::read_to_string(p.join("vendor")).unwrap_or_default();
                let c = fs::read_to_string(p.join("class")).unwrap_or_default();
                if v.trim().eq_ignore_ascii_case("0x10de") && c.trim().starts_with("0x03") {
                    continue;
                }
            }
            let ma = p.join("modalias");
            if let Ok(raw) = fs::read_to_string(ma) {
                let a = raw.trim().to_string();
                if !a.is_empty() && !aliases.iter().any(|x| x == &a) {
                    aliases.push(a);
                }
            }
        }
    }

    if !aliases.is_empty() {
        let mut cmd = Command::new(modprobe);
        cmd.args(["-a", "-b", "-q"]);
        for a in &aliases {
            cmd.arg(a);
        }
        let _ = cmd
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .status();

        // Give newly loaded GPU (i915/xe/amdgpu/nvidia/nouveau), Wi-Fi & BT drivers time to probe
        std::thread::sleep(std::time::Duration::from_millis(450));
        if Path::new("/bin/mdev").exists() {
            let _ = Command::new("/bin/mdev").arg("-s").status();
        }
        println!(
            "[favor-init] Автозагрузка драйверов оборудования (GPU/Wi-Fi/BT/Audio/Input): {} modalias",
            aliases.len()
        );
    }

    load_kvm(modprobe);

    // Ensure GPU render nodes (/dev/dri/renderD*, /dev/dri/card*, /dev/nvidia*) are world-accessible
    // so Wine/DXVK/VKD3D and sandboxed Flatpak apps get full hardware Vulkan & OpenGL 3D!
    if let Ok(entries) = fs::read_dir("/dev/dri") {
        for entry in entries.flatten() {
            if let Ok(cs) = CString::new(entry.path().to_string_lossy().as_bytes()) {
                unsafe {
                    libc::chmod(cs.as_ptr(), 0o666);
                }
            }
        }
    }
    if let Ok(entries) = fs::read_dir("/dev") {
        for entry in entries.flatten() {
            let name = entry.file_name().to_string_lossy().into_owned();
            if name.starts_with("nvidia") {
                if let Ok(cs) = CString::new(entry.path().to_string_lossy().as_bytes()) {
                    unsafe {
                        libc::chmod(cs.as_ptr(), 0o666);
                    }
                }
            }
        }
    }
}

/// The KVM module for this processor, from the `flags` line of `/proc/cpuinfo`.
fn kvm_module(cpuinfo: &str) -> Option<&'static str> {
    let flags = cpuinfo.lines().find(|l| l.starts_with("flags"))?.split_once(':')?.1;
    flags.split_whitespace().find_map(|f| match f {
        "vmx" => Some("kvm_intel"),
        "svm" => Some("kvm_amd"),
        _ => None,
    })
}

/// Hardware virtualization for virtual machines and emulators. Without it in the processor, or
/// with it turned off in the firmware, there is no `/dev/kvm` and programs emulate in software.
fn load_kvm(modprobe: &str) {
    let Some(module) = kvm_module(&fs::read_to_string("/proc/cpuinfo").unwrap_or_default()) else {
        return;
    };
    let load = |names: &[&str]| {
        let _ = Command::new(modprobe).args(["-a", "-q"]).args(names).stdout(Stdio::null()).stderr(Stdio::null()).status();
    };
    load(&[module]);
    if !Path::new("/dev/kvm").exists() {
        println!("[favor-init] KVM недоступен: виртуализация выключена в настройках прошивки (BIOS/UEFI)");
        return;
    }
    load(&["vhost_net", "vhost_vsock"]);
    // As udev's rules set it, in case udevd is not there yet: everyone on the desktop is in kvm.
    let gid = fs::read_to_string("/etc/group")
        .ok()
        .and_then(|g| g.lines().find_map(|l| l.strip_prefix("kvm:")?.split(':').nth(1)?.parse::<u32>().ok()));
    for dev in ["/dev/kvm", "/dev/vhost-net", "/dev/vhost-vsock"] {
        let path = Path::new(dev);
        if path.exists() {
            let _ = std::os::unix::fs::chown(path, None, gid);
            let _ = fs::set_permissions(path, std::os::unix::fs::PermissionsExt::from_mode(0o660));
        }
    }
    println!("[favor-init] KVM включён ({module})");
}

fn init_flatpak_store() {
    let persistent_flatpak = Path::new("/var/lib/favoros/flatpak");
    let _ = fs::create_dir_all(persistent_flatpak);
    let _ = fs::create_dir_all("/root/.local/share");
    let _ = fs::create_dir_all("/root/.cache");
    let _ = fs::create_dir_all("/root/.config");

    let user_link = Path::new("/root/.local/share/flatpak");
    if !user_link.exists() {
        let _ = std::os::unix::fs::symlink(persistent_flatpak, user_link);
    }
    let sys_link = Path::new("/var/lib/flatpak");
    if !sys_link.exists() {
        let _ = std::os::unix::fs::symlink(persistent_flatpak, sys_link);
    }

    // The installation belongs to the desktop user (flatpak refuses a user installation as
    // root): own it, and register Flathub as that user.
    let account = favor_config::session_account();
    if let Some((_, uid, gid, _)) = &account {
        let _ = std::os::unix::fs::chown(persistent_flatpak, Some(*uid), Some(*gid));
    }
    if Path::new("/usr/bin/flatpak").is_file()
        && Path::new("/etc/favoros/flathub.flatpakrepo").is_file()
    {
        let flatpak = || {
            let mut cmd = Command::new("/usr/bin/flatpak");
            if let Some((_, uid, gid, home)) = account.clone() {
                cmd.env("HOME", home).env("XDG_RUNTIME_DIR", format!("/run/user/{uid}"));
                // SAFETY: only setgroups/setgid/setuid between fork and exec.
                unsafe {
                    use std::os::unix::process::CommandExt;
                    cmd.pre_exec(move || {
                        let g = [gid];
                        if libc::setgroups(1, g.as_ptr()) != 0 || libc::setgid(gid) != 0 || libc::setuid(uid) != 0 {
                            return Err(std::io::Error::last_os_error());
                        }
                        Ok(())
                    });
                }
            } else {
                cmd.env("HOME", "/root");
            }
            cmd.env("FLATPAK_USER_DIR", "/var/lib/favoros/flatpak")
                .env("SSL_CERT_FILE", "/etc/ssl/certs/ca-certificates.crt")
                .env("GIO_EXTRA_MODULES", favor_config::arch::GIO_MODULES);
            cmd
        };
        let ok = flatpak()
            .args([
                "--user",
                "remote-add",
                "--if-not-exists",
                "flathub",
                "/etc/favoros/flathub.flatpakrepo",
            ])
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .status()
            .map(|s| s.success())
            .unwrap_or(false);
        if ok {
            println!("[favor-init] Магазин Flatpak: репозиторий Flathub активирован (/var/lib/favoros/flatpak)");
        }
        match favor_config::flathub::restore_key(Path::new("/var/lib/favoros/flatpak"), flatpak()) {
            Ok(true) => println!("[favor-init] Магазин Flatpak: ключ подписи Flathub восстановлен"),
            Ok(false) => {}
            Err(e) => eprintln!("[favor-init] Магазин Flatpak: ключ подписи Flathub: {e}"),
        }
    }
    refresh_flatpak_mime_cache(account.as_ref().map(|(_, uid, gid, _)| (*uid, *gid)));
    refresh_system_mime_cache(Path::new("/usr/share/applications"));
}

/// Paired devices and their keys, and fingerprints, live on the drive: `/var` itself is in memory,
/// and a mouse or headphones had to be paired again after every restart. Only root may read them.
fn keep_private(kept: &str, used: &str) {
    let _ = fs::create_dir_all(used);
    if fs::create_dir_all(kept).is_err() {
        return;
    }
    let _ = fs::set_permissions(kept, fs::Permissions::from_mode(0o700));
    if !mount_fs(kept, used, "", libc::MS_BIND, None) {
        eprintln!("[favor-init] {used} не переживёт перезагрузку (нет доступа к {kept})");
    }
}

/// The file types the system's own apps open (mimeinfo.cache) after an update brought new or
/// changed desktop entries: an old index left browsers without a handler for packages.
fn refresh_system_mime_cache(dir: &Path) {
    let tool = Path::new("/usr/bin/update-desktop-database");
    if !tool.is_file() || !mime_cache_stale(dir) {
        return;
    }
    let _ = Command::new(tool).arg("-q").arg(dir).stdout(Stdio::null()).stderr(Stdio::null()).status();
}

fn mime_cache_stale(dir: &Path) -> bool {
    let modified = |p: &Path| std::fs::metadata(p).and_then(|m| m.modified()).ok();
    let Some(cache) = modified(&dir.join("mimeinfo.cache")) else { return true };
    std::fs::read_dir(dir)
        .into_iter()
        .flatten()
        .flatten()
        .filter(|e| e.file_name().to_string_lossy().ends_with(".desktop"))
        .any(|e| modified(&e.path()).is_some_and(|t| t > cache))
}

/// Rebuilds `mimeinfo.cache` of the Flatpak apps (links and file types they open: `magnet:` for a
/// torrent client). Flatpak does it on every install, but older images had no
/// `update-desktop-database`, so apps installed then stay unknown to Firefox and GLib.
fn refresh_flatpak_mime_cache(owner: Option<(u32, u32)>) {
    let dir = Path::new("/var/lib/favoros/flatpak/exports/share/applications");
    let tool = Path::new("/usr/bin/update-desktop-database");
    if !dir.is_dir() || !tool.is_file() {
        return;
    }
    let mut cmd = Command::new(tool);
    cmd.arg("-q").arg(dir).stdout(Stdio::null()).stderr(Stdio::null());
    if let Some((uid, gid)) = owner {
        // SAFETY: only setgroups/setgid/setuid between fork and exec.
        unsafe {
            use std::os::unix::process::CommandExt;
            cmd.pre_exec(move || {
                let g = [gid];
                if libc::setgroups(1, g.as_ptr()) != 0 || libc::setgid(gid) != 0 || libc::setuid(uid) != 0 {
                    return Err(std::io::Error::last_os_error());
                }
                Ok(())
            });
        }
    }
    let _ = cmd.status();
}

/// Points /etc/localtime at the zone chosen in Settings (`[locale] timezone` in
/// `system/favor.toml`, or `timezone` from the installer) and exports TZ for the session.
fn apply_timezone(favor_root: &Path) {
    let read = |file: &str| fs::read_to_string(favor_root.join("system").join(file)).unwrap_or_default();
    let find = |text: &str| {
        text.lines()
            .find_map(|l| l.trim().strip_prefix("timezone").and_then(|r| r.trim_start().strip_prefix('=')))
            .map(|v| v.trim().trim_matches('"').to_string())
            .filter(|v| !v.is_empty() && !v.contains(".."))
    };
    // Without a saved zone use the settings default, so the clock in the shell and the system
    // time zone agree (network detection may replace it once online).
    let zone = find(&read("favor.toml"))
        .or_else(|| find(&read("favor-install.toml")))
        .unwrap_or_else(|| favor_config::Locale::default().timezone);
    let file = Path::new("/usr/share/zoneinfo").join(&zone);
    if file.is_file() {
        let _ = fs::remove_file("/etc/localtime");
        let _ = std::os::unix::fs::symlink(&file, "/etc/localtime");
        let _ = fs::write("/etc/timezone", format!("{zone}\n"));
        std::env::set_var("TZ", &zone);
        println!("[favor-init] Часовой пояс: {zone}");
    } else {
        eprintln!("[favor-init] Нет данных часового пояса {zone}");
    }
}

/// Settings → About → «Keep file cache in memory» off (the default): when a program that used
/// more than 50 MB exits, the page cache is dropped a few seconds later, so the used memory
/// returns to where it was. The kernel is also told to give caches back more willingly.
/// Keeps USB devices on the driver chosen in Settings → USB devices (Linux or Windows): at boot,
/// when a device is plugged in and when the choice changes.
fn spawn_usb_modes(favor_root: &Path) {
    // Saved Wi-Fi keys, the VNC password and install settings: root alone (older versions
    // saved them readable by everyone).
    for f in [
        "/var/lib/favoros/wpa_supplicant.conf",
        "/var/lib/favoros/system/favor-install.toml",
        "/var/lib/favoros/system/favor-settings.toml",
    ] {
        favor_sys::private_file::restrict(Path::new(f));
    }
    favor_sys::private_file::restrict(&favor_root.join("system").join("favor-remote.toml"));
    let root = favor_root.to_path_buf();
    let devices = favor_config::Settings::load(&root).devices;
    favor_sys::usb_mode::sync(&devices);
    // Requests of `favor-win serial-bridge` (user) for /dev/ttyFavorN links: anyone may write,
    // only the owner may remove (sticky).
    {
        use std::os::unix::fs::PermissionsExt;
        let _ = fs::create_dir_all(favor_sys::serial_links::REQUESTS);
        let _ = fs::set_permissions(favor_sys::serial_links::REQUESTS, fs::Permissions::from_mode(0o1777));
        let _ = fs::create_dir_all(favor_sys::printer_queues::REQUESTS);
        let _ = fs::set_permissions(favor_sys::printer_queues::REQUESTS, fs::Permissions::from_mode(0o1777));
        let _ = fs::create_dir_all(favor_sys::net_taps::REQUESTS);
        let _ = fs::set_permissions(favor_sys::net_taps::REQUESTS, fs::Permissions::from_mode(0o1777));
    }
    std::thread::spawn(move || {
        let mut tick = 0u32;
        let mut seen = String::new();
        let mut last = devices;
        let mut watchdog = favor_sys::usb_mode::DriverWatchdog::new();
        let mut wifi = wifi::Watch::default();
        loop {
            std::thread::sleep(std::time::Duration::from_secs(1));
            let now: Vec<String> = fs::read_dir(favor_sys::usb_mode::SYS_USB)
                .map(|rd| rd.flatten().filter_map(|e| e.file_name().into_string().ok()).collect())
                .unwrap_or_default();
            let mut now = now;
            now.sort();
            let now = now.join(" ");
            favor_sys::serial_links::sync();
            for iface in favor_sys::net_taps::sync() {
                if favor_sys::netconfig::dhcp_available() {
                    favor_sys::netconfig::start_dhcp(&iface);
                    eprintln!("[favor-init] Windows driver network adapter {iface}: DHCP");
                }
            }
            tick += 1;
            if tick % 5 == 0 {
                favor_sys::printer_queues::sync();
            }
            let settings = favor_config::Settings::load(&root);
            wifi.tick(&settings, &root);
            let devices = settings.devices;
            if now != seen || devices != last {
                for c in favor_sys::usb_mode::sync(&devices) {
                    eprintln!("[favor-init] USB {}: {:?} driver", c.sys_name, c.to);
                }
                seen = now;
                last = devices.clone();
            }
            // Task 58.3: if the Windows driver host crashes repeatedly while Windows-mode USB
            // devices are attached, fall back to their Linux drivers until the next boot and
            // notify the desktop user.
            let active_win = favor_sys::usb_mode::active_windows_devices(&devices);
            // Without such devices there is no reason to look at every process each second.
            let snap = if active_win.is_empty() { Default::default() } else { favor_sys::usb_mode::ProcSnapshot::capture() };
            if watchdog.observe(&snap, std::time::Instant::now(), !active_win.is_empty()) {
                let mut names = Vec::new();
                for d in &active_win {
                    let label = if !d.product.is_empty() {
                        d.product.clone()
                    } else {
                        format!("{:04x}:{:04x}", d.vendor_id, d.product_id)
                    };
                    eprintln!(
                        "[favor-init] Windows USB driver crash loop detected; falling back {} ({}) to Linux driver",
                        d.sys_name, label
                    );
                    let _ = favor_sys::usb_mode::fall_back_to_linux(&devices, d);
                    names.push(label);
                }
                if !names.is_empty() {
                    notify_desktop_user(
                        favor_config::i18n::pick(
                            "Драйвер Windows остановлен",
                            "Windows USB driver stopped",
                            "Драйвер Windows зупинено",
                        ),
                        &favor_config::tr!(
                            "Устройство {0} переключено обратно на драйвер Linux после повторяющихся сбоев.",
                            "Device {0} was switched back to its Linux driver after repeated crashes.",
                            "Пристрій {0} перемкнуто назад на драйвер Linux після повторюваних збоїв.",
                            names.join(", ")
                        ),
                    );
                }
            }
        }
    });
}

/// What the image carries for boards that start from an Android boot partition.
const BOARDS: &str = "/usr/share/favoros/boot/boards";

/// Settings asks for the system in `partition` to start by itself from now on.
fn start_with_system(partition: String) {
    std::thread::spawn(move || {
        use favor_sys::systems;
        let done = systems::start_with(Path::new(BOARDS), &partition).and_then(|()| systems::publish(Path::new(BOARDS)));
        if let Err(e) = done {
            eprintln!("[favor-init] выбор системы: {e}");
        }
    });
}

/// The kernel of tablets in an Android boot partition follows the system image: once the desktop
/// has been up for a while, a kernel on trial is kept, and a new one is put in for the next start.
/// With several systems on the device this one then starts by itself, unless another was chosen.
fn tend_board_kernel() {
    const STEADY: std::time::Duration = std::time::Duration::from_secs(90);
    if !Path::new(BOARDS).is_dir() {
        return;
    }
    std::thread::spawn(|| {
        use favor_sys::board_kernel::{tend, Outcome};
        use favor_sys::systems;
        if let Err(e) = systems::publish(Path::new(BOARDS)) {
            eprintln!("[favor-init] системы на устройстве: {e}");
        }
        let (mut desktop, mut since) = (None, std::time::Instant::now());
        loop {
            std::thread::sleep(std::time::Duration::from_secs(5));
            let now = tb323fu::peer_pid("/run/user/0/favor-0");
            if now != desktop {
                (desktop, since) = (now, std::time::Instant::now());
            }
            if desktop.is_some() && since.elapsed() >= STEADY {
                break;
            }
        }
        match systems::settle(Path::new(BOARDS), Path::new("/var/lib/favoros/system/start-settled")) {
            Ok(true) => {
                println!("[favor-init] FavorOS теперь запускается по умолчанию");
                let _ = systems::publish(Path::new(BOARDS));
            }
            Ok(false) => {}
            Err(e) => eprintln!("[favor-init] выбор системы: {e}"),
        }
        loop {
            match tend(Path::new(BOARDS), Path::new("/var/lib/favoros/system/board-kernel")) {
                Ok(Outcome::Later) => std::thread::sleep(std::time::Duration::from_secs(600)),
                Ok(Outcome::Installed) => {
                    println!("[favor-init] новое ядро записано, работает со следующего запуска");
                    return notify_desktop_user(
                        &favor_config::tr!("Ядро обновлено", "Kernel updated", "Ядро оновлено"),
                        &favor_config::tr!(
                            "Перезапустите устройство, чтобы закончить обновление.",
                            "Restart the device to finish the update.",
                            "Перезапустіть пристрій, щоб закінчити оновлення."
                        ),
                    );
                }
                Ok(o) => return println!("[favor-init] ядро планшета: {o:?}"),
                Err(e) => return eprintln!("[favor-init] ядро планшета: {e}"),
            }
        }
    });
}

/// Sends a desktop notification to the active session user via `favor-ctl notify`.
fn notify_desktop_user(title: &str, body: &str) {
    if !Path::new("/usr/bin/favor-ctl").exists() {
        return;
    }
    let bus = format!("unix:path=/run/user/{}/bus", favor_config::SESSION_UID);
    let mut cmd = if Path::new("/usr/bin/favor-box").exists() {
        let mut c = Command::new("/usr/bin/favor-box");
        c.args(["as-user", "--", "/usr/bin/favor-ctl", "notify", title, body]);
        c
    } else {
        let mut c = Command::new("/usr/bin/favor-ctl");
        c.args(["notify", title, body]);
        c
    };
    let _ = cmd
        .env("DBUS_SESSION_BUS_ADDRESS", bus)
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn()
        .map(|mut ch| std::thread::spawn(move || ch.wait()));
}

/// The longest mount above `path` is on an SD or eMMC card.
fn lies_on_card(mounts: &str, path: &Path) -> bool {
    mounts
        .lines()
        .filter_map(|l| {
            let mut f = l.split_whitespace();
            Some((f.next()?, Path::new(f.next()?)))
        })
        .filter(|(_, at)| path.starts_with(at))
        .max_by_key(|(_, at)| at.as_os_str().len())
        .is_some_and(|(dev, _)| dev.starts_with("/dev/mmcblk"))
}

fn pidfd(pid: u32) -> Option<std::os::fd::OwnedFd> {
    use std::os::fd::FromRawFd;
    // SAFETY: a new descriptor, checked and owned from here on.
    unsafe {
        let fd = libc::syscall(libc::SYS_pidfd_open, pid as libc::pid_t, 0) as i32;
        (fd >= 0).then(|| std::os::fd::OwnedFd::from_raw_fd(fd))
    }
}

/// Waits until one of the programs ends, `at_most` this long; the ones that ended leave the map.
fn one_ends(programs: &mut std::collections::HashMap<u32, std::os::fd::OwnedFd>, at_most: std::time::Duration) -> bool {
    let mut fds: Vec<libc::pollfd> = programs.values().map(|f| libc::pollfd { fd: f.as_raw_fd(), events: libc::POLLIN, revents: 0 }).collect();
    // SAFETY: a valid array of that length.
    if unsafe { libc::poll(fds.as_mut_ptr(), fds.len() as libc::nfds_t, at_most.as_millis() as i32) } <= 0 {
        return false;
    }
    let before = programs.len();
    programs.retain(|_, f| !fds.iter().any(|p| p.fd == f.as_raw_fd() && p.revents != 0));
    programs.len() < before
}

fn spawn_cache_reaper(favor_root: &Path) {
    let root = favor_root.to_path_buf();
    std::thread::spawn(move || {
        // From a memory card everything read again costs seconds.
        let on_card = lies_on_card(&fs::read_to_string("/proc/mounts").unwrap_or_default(), &root);
        const BIG_KB: u64 = 50 * 1024;
        // SAFETY: plain call.
        let page_kb = unsafe { libc::sysconf(libc::_SC_PAGESIZE) }.max(4096) as u64 / 1024;
        // Programs above 50 MB; the kernel tells when one ends.
        let mut big: std::collections::HashMap<u32, std::os::fd::OwnedFd> = std::collections::HashMap::new();
        let mut pressure_set: Option<bool> = None;
        let mut owed = false;
        loop {
            let exited = one_ends(&mut big, std::time::Duration::from_secs(15));
            let known = big.len();
            let keep = on_card || !favor_config::Settings::load(&root).memory.drop_file_cache;
            if pressure_set != Some(keep) {
                let _ = fs::write("/proc/sys/vm/vfs_cache_pressure", if keep { "100" } else { "200" });
                pressure_set = Some(keep);
            }
            for e in fs::read_dir("/proc").into_iter().flatten().flatten() {
                let Some(pid) = e.file_name().to_str().and_then(|s| s.parse::<u32>().ok()).filter(|p| !big.contains_key(p)) else { continue };
                let pages = fs::read_to_string(e.path().join("statm")).ok().and_then(|t| t.split_whitespace().nth(1)?.parse::<u64>().ok());
                if pages.unwrap_or(0) * page_kb >= BIG_KB {
                    if let Some(fd) = pidfd(pid) {
                        big.insert(pid, fd);
                    }
                }
            }
            // One big program after another (a compiler, an update) reads the same files again and
            // again: the cache goes once none has come or gone for a whole wait.
            let busy = exited || big.len() != known;
            owed = (owed || exited) && !keep;
            if owed && !busy {
                owed = false;
                // Clean page cache, dentries and inodes (dirty data is written first; nothing is
                // lost).
                // SAFETY: plain syscall.
                unsafe { libc::sync() };
                let _ = fs::write("/proc/sys/vm/drop_caches", "3");
            }
        }
    });
}

/// Network time: right after the network comes up (retrying while it is not there yet), then
/// hourly. Settings → Language, date and time turns it off (`locale.auto_time`).
/// Kernel messages go to /var/log/kernel.log as they come (synced to disk): after a hard hang
/// (GPU, suspend) the last lines before it are still there. The previous boot's log is kept
/// as kernel.log.1; the file stops at 8 MB.
/// `/etc/apt` and `/usr/share/keyrings` on FavorOS are persistent folders in `system/apt`:
/// what install instructions for Ubuntu add there (`curl -o /usr/share/keyrings/…`,
/// `tee /etc/apt/sources.list.d/…`) survives reboots, and favor-box carries it into the Ubuntu
/// box before apt runs (the box is where apt really works).
fn link_debian_repo_dirs(favor_root: &Path) {
    let base = favor_root.join("system/apt");
    for d in ["sources.list.d", "trusted.gpg.d", "preferences.d", "keyrings"] {
        let _ = fs::create_dir_all(base.join(d));
    }
    let link = |path: &str, target: &Path| {
        let p = Path::new(path);
        if fs::read_link(p).ok().as_deref() == Some(target) {
            return;
        }
        // A real folder from an older image: keep what is in it.
        if p.is_dir() && !p.is_symlink() {
            for e in fs::read_dir(p).into_iter().flatten().flatten() {
                let _ = fs::rename(e.path(), target.join(e.file_name()));
            }
            let _ = fs::remove_dir_all(p);
        } else {
            let _ = fs::remove_file(p);
        }
        if let Some(parent) = p.parent() {
            let _ = fs::create_dir_all(parent);
        }
        let _ = std::os::unix::fs::symlink(target, p);
    };
    link("/etc/apt", &base);
    link("/usr/share/keyrings", &base.join("keyrings"));
}

fn spawn_kernel_log() {
    use std::io::{BufRead, BufReader, Write};
    let _ = fs::create_dir_all("/var/log");
    let _ = fs::rename("/var/log/kernel.log", "/var/log/kernel.log.1");
    std::thread::spawn(|| {
        let Ok(kmsg) = fs::File::open("/dev/kmsg") else { return };
        let Ok(mut out) = OpenOptions::new().create(true).append(true).open("/var/log/kernel.log") else { return };
        let mut written = 0usize;
        // /dev/kmsg: one record per read: "prio,seq,usec,flags;text".
        for line in BufReader::new(kmsg).lines() {
            let Ok(line) = line else { continue };
            let text = match line.split_once(';') {
                Some((head, msg)) => {
                    let usec: u64 = head.split(',').nth(2).and_then(|v| v.parse().ok()).unwrap_or(0);
                    format!("[{:>6}.{:06}] {msg}\n", usec / 1_000_000, usec % 1_000_000)
                }
                None => continue,
            };
            if written > 8 << 20 {
                continue;
            }
            written += text.len();
            let _ = out.write_all(text.as_bytes());
            let _ = out.sync_data();
        }
    });
}

/// `/proc/net/route` names a way out of the local network.
fn default_route_in(table: &str) -> bool {
    table.lines().skip(1).any(|l| {
        let mut f = l.split_whitespace().skip(1);
        f.next() == Some("00000000") && f.next().is_some_and(|gw| gw != "00000000")
    })
}

fn has_default_route() -> bool {
    default_route_in(&fs::read_to_string("/proc/net/route").unwrap_or_default())
}

fn spawn_time_sync(favor_root: &Path) {
    let root = favor_root.to_path_buf();
    std::thread::spawn(move || {
        let mut retry = 10u64;
        let mut zone_done = false;
        let mut zone_retry = 5u64;
        loop {
            if !zone_done && favor_config::Settings::load(&root).locale.auto_timezone {
                if let Some(zone) = favor_sys::timesync::detect_timezone() {
                    zone_done = true;
                    let mut s = favor_config::Settings::load(&root);
                    // /etc/localtime may still be the boot default (UTC) even when the settings
                    // already name this zone: always link, save only when the zone is new.
                    if s.locale.auto_timezone && favor_sys::timesync::link_timezone(&zone) {
                        println!("[favor-init] Часовой пояс по сети: {zone}");
                        if s.locale.timezone != zone {
                            s.locale.timezone = zone;
                            let _ = s.save(&root);
                        }
                        wifi::ZONE_FOUND.store(true, std::sync::atomic::Ordering::Relaxed);
                    }
                }
            }
            let wait = if favor_config::Settings::load(&root).locale.auto_time {
                let st = favor_sys::timesync::sync();
                if st.ok {
                    println!("[favor-init] Время сверено с {} (поправка {} мс)", st.server, st.offset_ms);
                    retry = 10;
                    3600
                } else {
                    retry = (retry * 2).min(600);
                    retry
                }
            } else {
                300
            };
            favor_sys::timesync::remember_time(&root.join("system/clock"));
            // The zone could not be asked for while the clock was wrong: again soon, not in an hour.
            let wait = if !zone_done && favor_config::Settings::load(&root).locale.auto_timezone {
                zone_retry = (zone_retry * 2).min(600);
                wait.min(zone_retry)
            } else {
                wait
            };
            // A network that comes meanwhile ends the wait.
            let online = has_default_route();
            for _ in 0..wait.div_ceil(2) {
                std::thread::sleep(std::time::Duration::from_secs(2));
                if !online && has_default_route() {
                    std::thread::sleep(std::time::Duration::from_secs(1));
                    (retry, zone_retry) = (10, 5);
                    break;
                }
            }
        }
    });
}

/// Printing: avahi-daemon (network printer discovery) and cupsd. Printer configuration lives
/// in `<favor_root>/system/cups` so added printers survive reboots; spool and logs are in RAM.
fn init_printing(favor_root: &Path) {
    if Path::new("/usr/sbin/avahi-daemon").is_file() && Path::new("/run/dbus/system_bus_socket").exists() {
        let _ = fs::create_dir_all("/run/avahi-daemon");
        let _ = Command::new("/usr/sbin/avahi-daemon")
            .args(["-D", "--no-chroot"])
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .status();
    }
    if !Path::new("/usr/sbin/cupsd").is_file() {
        return;
    }
    let root = favor_root.join("system").join("cups");
    let _ = fs::create_dir_all(root.join("ppd"));
    let _ = fs::create_dir_all(root.join("ssl"));
    for f in ["cupsd.conf", "snmp.conf", "raw.convs", "raw.types"] {
        let dst = root.join(f);
        if !dst.exists() {
            let _ = fs::copy(Path::new("/etc/cups").join(f), &dst);
        }
    }
    // cups-files.conf is regenerated each boot so image updates apply; ServerRoot points at
    // the persistent directory.
    let base = fs::read_to_string("/etc/cups/cups-files.conf").unwrap_or_default();
    let body: String = base
        .lines()
        .filter(|l| !l.trim_start().starts_with("ServerRoot"))
        .map(|l| format!("{l}\n"))
        .collect();
    let _ = fs::write(root.join("cups-files.conf"), format!("{body}ServerRoot {}\n", root.display()));
    for d in ["/var/spool/cups/tmp", "/var/cache/cups", "/var/log/cups", "/run/cups/certs"] {
        let _ = fs::create_dir_all(d);
    }
    let _ = Command::new("chmod").args(["1777", "/var/spool/cups/tmp"]).status();
    match Command::new("/usr/sbin/cupsd")
        .arg("-c")
        .arg(root.join("cupsd.conf"))
        .arg("-s")
        .arg(root.join("cups-files.conf"))
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .status()
    {
        Ok(st) if st.success() => {
            println!("[favor-init] Печать: CUPS запущен");
            setup_pdf_printer(favor_root, &root);
        }
        _ => eprintln!("[favor-init] Печать: cupsd не запустился"),
    }
}

/// «Print to PDF»: cups-pdf writes into the user's Documents\PDF; the queue is created once.
fn setup_pdf_printer(favor_root: &Path, cups_root: &Path) {
    if !Path::new("/usr/lib/cups/backend/cups-pdf").exists() {
        return;
    }
    let user = fs::read_to_string(favor_root.join("system").join("favor.toml"))
        .ok()
        .and_then(|t| {
            t.lines().find_map(|l| {
                let l = l.trim();
                l.strip_prefix("user_name").and_then(|v| v.split_once('=')).map(|(_, v)| v.trim().trim_matches('"').to_string())
            })
        })
        .filter(|u| !u.is_empty())
        .unwrap_or_else(|| "User".into());
    let out = favor_root.join("drive_c").join("Users").join(&user).join("Documents").join("PDF");
    let _ = fs::create_dir_all(&out);
    let conf = fs::read_to_string("/etc/cups/cups-pdf.conf").unwrap_or_default();
    let body: String = conf
        .lines()
        .filter(|l| !l.trim_start().starts_with("Out ") && !l.trim_start().starts_with("Grp "))
        .map(|l| format!("{l}\n"))
        .collect();
    let _ = fs::write("/etc/cups/cups-pdf.conf", format!("{body}Out {}\nGrp root\n", out.display()));
    if cups_root.join("printers.conf").exists() {
        return;
    }
    let ppd = fs::read_dir("/usr/share/ppd/cups-pdf")
        .ok()
        .and_then(|d| d.flatten().map(|e| e.path()).find(|p| p.to_string_lossy().ends_with("_opt.ppd")));
    let Some(ppd) = ppd else { return };
    // cupsd forks before it listens: retry for a few seconds in the background.
    std::thread::spawn(move || {
        for _ in 0..20 {
            let ok = Command::new("/usr/sbin/lpadmin")
                .args(["-p", "PDF", "-E", "-v", "cups-pdf:/", "-D"])
                .arg(favor_config::i18n::pick("Печать в PDF", "Print to PDF", "Друк у PDF"))
                .arg("-P")
                .arg(&ppd)
                .stdout(Stdio::null())
                .stderr(Stdio::null())
                .status()
                .is_ok_and(|s| s.success());
            if ok {
                return;
            }
            std::thread::sleep(std::time::Duration::from_millis(500));
        }
    });
}

/// Network settings with a manual wired address (`None` = DHCP).
fn manual_wired() -> Option<favor_config::Network> {
    let n = favor_config::Settings::load(Path::new("/var/lib/favoros")).network;
    (n.wired_manual && !n.wired_address.trim().is_empty()).then_some(n)
}

fn bring_up_network(favor_root: &Path) {
    // Own DNS servers apply from the first moment (DHCP keeps them via /etc/favor-dhcp.script).
    if let Ok(dns) = fs::read_to_string("/var/lib/favoros/system/dns.override") {
        if !dns.trim().is_empty() {
            let _ = fs::write("/etc/resolv.conf", &dns);
        }
    }
    // Unblock Wi-Fi and Bluetooth softkill switches on laptops right away
    if Path::new("/usr/sbin/rfkill").is_file() {
        let _ = Command::new("/usr/sbin/rfkill")
            .args(["unblock", "all"])
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .status();
    }

    // Start standalone System D-Bus + BlueZ Bluetooth daemon for wireless mice/keyboards/audio
    if Path::new("/usr/bin/dbus-daemon").is_file() {
        let _ = fs::create_dir_all("/run/dbus");
        keep_private("/var/lib/favoros/system/bluetooth", "/var/lib/bluetooth");
        if Path::new("/usr/libexec/fprintd").is_file() {
            keep_private("/var/lib/favoros/system/fprint", "/var/lib/fprint");
        }
        let _ = Command::new("/usr/bin/dbus-daemon")
            .args(["--system", "--fork"])
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .status();
        // Start polkitd so system D-Bus services (iio-sensor-proxy ClaimAccelerometer, etc.) authorize cleanly.
        let polkit_bin = ["/usr/lib/polkit-1/polkitd", "/usr/libexec/polkitd"]
            .into_iter()
            .find(|p| Path::new(p).is_file());
        if let Some(pk) = polkit_bin {
            let _ = Command::new(pk)
                .arg("--no-debug")
                .stdin(Stdio::null())
                .stdout(Stdio::null())
                .stderr(Stdio::null())
                .spawn();
        }
        let bt_bin = ["/usr/sbin/bluetoothd", "/usr/libexec/bluetooth/bluetoothd"]
            .into_iter()
            .find(|p| Path::new(p).is_file());
        if let Some(bt_bin) = bt_bin {
            // Phones and headsets list the computer by its name, not as «BlueZ 5.87».
            let name = fs::read_to_string("/proc/sys/kernel/hostname").unwrap_or_default();
            let conf = Path::new("/etc/bluetooth/main.conf");
            if !name.trim().is_empty() && !conf.exists() {
                let _ = fs::create_dir_all("/etc/bluetooth");
                let _ = fs::write(
                    conf,
                    format!("[General]\nName = {}\n", name.trim()),
                );
            }
            let _ = Command::new(bt_bin)
                .stdout(Stdio::null())
                .stderr(Stdio::null())
                .spawn();
            println!("[favor-init] Bluetooth стек запущен (dbus-daemon + {bt_bin})");
        }
        // Bluetooth of Snapdragon devices often has no address of its own, and none is seen without.
        // The TB323FU keeps its address elsewhere.
        if Path::new("/proc/device-tree/soc@0").is_dir() && !tb323fu::is_tb323fu() {
            neural_module::start();
            let _ = Command::new("/usr/bin/favor-device")
                .args(["bt-address", "/var/lib/favoros/device/bluetooth-address"])
                .stdin(Stdio::null())
                .stdout(Stdio::null())
                .stderr(Stdio::null())
                .spawn();
        }
        // Amplifiers with a processor of their own: without its program the sound goes past it.
        if Path::new("/usr/share/favoros/speaker-protection").is_file() {
            std::thread::spawn(|| match Command::new("/usr/bin/favor-device").arg("speakers").stdin(Stdio::null()).output() {
                Ok(o) if o.status.success() => println!("[favor-init] {}", String::from_utf8_lossy(&o.stdout).trim()),
                Ok(o) => println!("[favor-init] Speakers without protection: {}", String::from_utf8_lossy(&o.stderr).trim()),
                Err(e) => println!("[favor-init] Speakers without protection: {e}"),
            });
        }
        // A Snapdragon phone: its modem runs only while it is served by this program.
        let modem = "/usr/bin/favor-modem";
        if Path::new("/sys/class/rmtfs").is_dir() && Path::new(modem).is_file() {
            std::thread::spawn(move || sensor_hub::keep("favor-modem", modem, &[]));
        }
        // Mobile networks: it waits for a modem and starts ModemManager then.
        let cell = "/usr/bin/favor-celld";
        if Path::new(cell).is_file() {
            std::thread::spawn(move || sensor_hub::keep("favor-celld", cell, &[]));
        }
        let nfc = "/usr/bin/favor-nfcd";
        if Path::new(nfc).is_file() {
            std::thread::spawn(move || sensor_hub::keep("favor-nfcd", nfc, &[]));
        }
        // Start iio-sensor-proxy for accelerometer auto-rotation (tablets & 2-in-1 laptops).
        // Prefer `/usr/local/libexec/iio-sensor-proxy` when present (libssc-enabled build for Qualcomm SSC).
        // Boards with a sensor processor of their own have favor-sensors under the same name instead.
        let sensor_proxy_bin = if sensor_hub::start() {
            None
        } else if Path::new("/usr/local/libexec/iio-sensor-proxy").is_file() {
            Some("/usr/local/libexec/iio-sensor-proxy")
        } else if Path::new("/usr/libexec/iio-sensor-proxy").is_file() {
            Some("/usr/libexec/iio-sensor-proxy")
        } else {
            None
        };
        if let Some(sensor_bin) = sensor_proxy_bin {
            std::thread::spawn(move || {
                // Wait briefly on Qualcomm tablets so ADSP fastrpc-adsp sensor node is up before first probe.
                if tb323fu::is_tb323fu() {
                    for _ in 0..30 {
                        if Path::new("/dev/fastrpc-adsp").exists() || Path::new("/dev/fastrpc-adsp-secure").exists() {
                            break;
                        }
                        std::thread::sleep(std::time::Duration::from_millis(500));
                    }
                    // Give hexagonrpcd a moment to serve sensor registry to ADSP before probing SSC.
                    std::thread::sleep(std::time::Duration::from_secs(2));
                    // Re-trigger fastrpc-adsp udev rule so IIO_SENSOR_PROXY_TYPE & ACCEL_MOUNT_MATRIX are set.
                    let _ = Command::new("udevadm")
                        .args(["trigger", "--subsystem-match=misc"])
                        .stdout(Stdio::null())
                        .stderr(Stdio::null())
                        .status();
                    let _ = Command::new("udevadm")
                        .args(["settle", "--timeout=5"])
                        .stdout(Stdio::null())
                        .stderr(Stdio::null())
                        .status();
                }
                loop {
                    let mut cmd = Command::new(sensor_bin);
                    if sensor_bin.starts_with("/usr/local/") {
                        cmd.env(
                            "LD_LIBRARY_PATH",
                            "/usr/local/lib/aarch64-linux-gnu:/usr/local/lib:/usr/lib/aarch64-linux-gnu",
                        );
                    }
                    cmd.stdin(Stdio::null());
                    let _ = fs::create_dir_all("/var/log/services");
                    if let Ok(f) = OpenOptions::new().create(true).append(true).open("/var/log/services/iio-sensor-proxy.log") {
                        if let Ok(f2) = f.try_clone() {
                            cmd.stdout(Stdio::from(f)).stderr(Stdio::from(f2));
                        }
                    } else {
                        cmd.stdout(Stdio::null()).stderr(Stdio::null());
                    }
                    let _ = cmd.status();
                    std::thread::sleep(std::time::Duration::from_secs(3));
                }
            });
            println!("[favor-init] Служба датчиков ориентации iio-sensor-proxy запущена ({sensor_bin})");
        }
    }

    let ip_bin = Path::new("/bin/ip");
    if !ip_bin.exists() {
        return;
    }
    let _ = Command::new(ip_bin).args(["link", "set", "lo", "up"]).status();

    wifi::bring_up(favor_root);
    wifi::start_wired(true);
}

/// Turns a wired adapter on: the address from the settings, or one from the network.
fn start_wired_adapter(iface: &str) {
    let ip_bin = Path::new("/bin/ip");
    let _ = Command::new(ip_bin).args(["link", "set", iface, "up"]).status();
    // The address of the settings is for one adapter, the one Settings shows: a second one with it
    // (a phone on a cable) would take the way to the internet away.
    let own = favor_sys::netconfig::wired_iface().is_none_or(|i| i == iface);
    if let Some(net) = manual_wired().filter(|_| own) {
        // Settings → Network → wired: static address instead of DHCP.
        let (addr, gw) = (net.wired_address.trim().to_string(), net.wired_gateway.trim().to_string());
        let cidr = if addr.contains('/') { addr } else { format!("{addr}/24") };
        let _ = Command::new(ip_bin).args(["addr", "add", &cidr, "dev", iface]).status();
        if !gw.is_empty() {
            let _ = Command::new(ip_bin).args(["route", "replace", "default", "via", &gw, "dev", iface]).status();
        }
        println!("[favor-init] Сеть: {iface} — статический адрес {cidr}");
    } else if favor_sys::netconfig::dhcp_available() {
        favor_sys::netconfig::start_dhcp(iface);
        println!("[favor-init] Сеть: интерфейс {iface} поднят (DHCP)");
    }
}

/// Rules saved by a version without Device Link know nothing of its port. A rule that is there
/// stays as the person left it.
fn add_device_link_rule(cfg: &mut FirewallConfig, link: &favor_config::link::LinkConfig) -> bool {
    let known = cfg.rules.iter().any(|r| r.managed_service.as_deref() == Some("favor-link"));
    if !known {
        cfg.sync_device_link(link.port, link.enabled);
    }
    !known
}

fn init_firewall(favor_root: &Path) {
    let mut cfg = FirewallConfig::load(favor_root);
    if add_device_link_rule(&mut cfg, &favor_config::Settings::load(favor_root).link) {
        let _ = cfg.save(favor_root);
    }
    match apply_firewall_config(favor_root, &cfg) {
        Ok(res) => {
            println!("[favor-init] Брандмауэр: {}", res.message);
        }
        Err(err) => {
            println!("[favor-init] Предупреждение брандмауэра: {err}");
        }
    }
}

/// This computer's own RDP certificate (made once, kept with the system settings); the one in
/// the image is the same on every installation, so it only stands in when none can be made.
fn rdp_tls_files(favor_root: &Path) -> (String, String) {
    let dir = favor_root.join("system").join("xrdp");
    let (cert, key) = (dir.join("cert.pem"), dir.join("key.pem"));
    if !(cert.is_file() && key.is_file()) && Path::new("/usr/bin/openssl").is_file() {
        let _ = fs::create_dir_all(&dir);
        let _ = fs::set_permissions(&dir, fs::Permissions::from_mode(0o700));
        let made = Command::new("/usr/bin/openssl")
            .args(["req", "-x509", "-newkey", "rsa:3072", "-nodes", "-days", "3650", "-subj", "/CN=FavorOS"])
            .arg("-keyout")
            .arg(&key)
            .arg("-out")
            .arg(&cert)
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .status()
            .is_ok_and(|s| s.success());
        if !made {
            let _ = fs::remove_file(&cert);
            let _ = fs::remove_file(&key);
        }
    }
    if cert.is_file() && key.is_file() {
        let _ = fs::set_permissions(&key, fs::Permissions::from_mode(0o600));
        (cert.to_string_lossy().into_owned(), key.to_string_lossy().into_owned())
    } else {
        ("/etc/xrdp/cert.pem".into(), "/etc/xrdp/key.pem".into())
    }
}

/// This installation's own /etc/machine-id (the image carries one shared by all): made once
/// and kept with the system settings.
fn apply_machine_id(favor_root: &Path) {
    let saved = favor_root.join("system").join("machine-id");
    let valid = |s: &str| s.len() == 32 && s.bytes().all(|b| b.is_ascii_hexdigit());
    let id = match fs::read_to_string(&saved) {
        Ok(s) if valid(s.trim()) => s.trim().to_string(),
        _ => {
            let mut b = [0u8; 16];
            let ok = fs::File::open("/dev/urandom").and_then(|mut f| std::io::Read::read_exact(&mut f, &mut b)).is_ok();
            if !ok {
                return;
            }
            // A version-4 UUID without dashes, as systemd writes it.
            b[6] = (b[6] & 0x0f) | 0x40;
            b[8] = (b[8] & 0x3f) | 0x80;
            let id: String = b.iter().map(|x| format!("{x:02x}")).collect();
            if fs::write(&saved, format!("{id}\n")).is_err() {
                return;
            }
            id
        }
    };
    let _ = fs::write("/etc/machine-id", format!("{id}\n"));
}

fn init_remote_services(favor_root: &Path) {
    let cfg_path = favor_root.join("system").join("favor-remote.toml");
    let Ok(raw) = fs::read_to_string(&cfg_path) else {
        return;
    };

    let mut ssh_enabled = false;
    let mut ssh_port: u16 = 22;
    let mut ssh_allow_password = true;
    let mut rdp_enabled = false;
    let mut vnc_enabled = false;
    let mut rdp_port: u16 = 3389;
    let mut rdp_require_tls = true;
    let mut rdp_password = String::new();

    for line in raw.lines() {
        let trimmed = line.trim();
        let Some((k, v)) = trimmed.split_once('=') else {
            continue;
        };
        let key = k.trim();
        let val = v.trim().trim_matches('"');
        match key {
            "ssh_enabled" => ssh_enabled = val == "true",
            "ssh_port" => {
                if let Ok(p) = val.parse::<u16>() {
                    if p > 0 {
                        ssh_port = p;
                    }
                }
            }
            "ssh_allow_password" => ssh_allow_password = val != "false",
            "rdp_enabled" => rdp_enabled = val == "true",
            "vnc_enabled" => vnc_enabled = val == "true",
            "rdp_port" => {
                if let Ok(p) = val.parse::<u16>() {
                    if p > 0 {
                        rdp_port = p;
                    }
                }
            }
            "rdp_require_tls" => rdp_require_tls = val != "false",
            "rdp_password" => rdp_password = val.to_string(),
            _ => {}
        }
    }

    // root's SSH authorized_keys lives on the system drive (a symlink from /root/.ssh), so keys
    // added with ssh-copy-id survive reboots and system updates.
    if let Err(e) = favor_sys::remote::link_root_authorized_keys(&favor_root) {
        eprintln!("[favor-init] SSH authorized_keys: {e}");
    }

    if ssh_enabled && Path::new("/usr/sbin/dropbear").is_file() {
        let key_dir = favor_root.join("system").join("ssh");
        let _ = fs::create_dir_all(&key_dir);
        let _ = fs::create_dir_all("/etc/dropbear");
        let mut keys = Vec::new();
        if Path::new("/usr/bin/dropbearkey").is_file() {
            for (algo, filename) in [
                ("ed25519", "dropbear_ed25519_host_key"),
                ("rsa", "dropbear_rsa_host_key"),
            ] {
                let kp = key_dir.join(filename);
                if !kp.is_file() {
                    let _ = Command::new("/usr/bin/dropbearkey")
                        .args(["-t", algo, "-f"])
                        .arg(&kp)
                        .stdout(Stdio::null())
                        .stderr(Stdio::null())
                        .status();
                    let _ = fs::set_permissions(&kp, fs::Permissions::from_mode(0o600));
                }
                if kp.is_file() {
                    keys.push(kp);
                }
            }
        }
        let mut cmd = Command::new("/usr/sbin/dropbear");
        cmd.args(["-E", "-p", &ssh_port.to_string(), "-P", "/run/favor-ssh.pid"]);
        if keys.is_empty() {
            cmd.arg("-R");
        } else {
            for k in &keys {
                cmd.arg("-r").arg(k);
            }
        }
        if !ssh_allow_password {
            cmd.arg("-s");
        }
        // root signs in with a key only (the desktop user may use the password).
        cmd.arg("-g");
        if let Ok(status) = cmd.stdout(Stdio::null()).stderr(Stdio::null()).status() {
            if status.success() {
                println!("[favor-init] SSH-сервер (Dropbear) запущен на порту {ssh_port}");
                std::thread::spawn(trial_usb::keep_cable);
            }
        }
    }

    if rdp_enabled && Path::new("/usr/sbin/xrdp").is_file() {
        let sec_layer = if rdp_require_tls { "tls" } else { "negotiate" };
        let has_pw = !rdp_password.is_empty();
        let autorun = if has_pw { "" } else { "FavorOS" };
        let pw_mode = if has_pw { "ask" } else { "" };
        let (cert, key) = rdp_tls_files(favor_root);
        let ini = format!(
            "[Globals]\n\
             ini_version=1\n\
             fork=true\n\
             port={rdp_port}\n\
             tcp_nodelay=true\n\
             tcp_keepalive=true\n\
             security_layer={sec_layer}\n\
             crypt_level=high\n\
             certificate={cert}\n\
             key_file={key}\n\
             ssl_protocols=TLSv1.2, TLSv1.3\n\
             autorun={autorun}\n\
             allow_channels=true\n\
             allow_multimon=false\n\
             bitmap_cache=true\n\
             bitmap_compression=true\n\
             bulk_compression=true\n\
             max_bpp=32\n\
             new_cursors=true\n\
             use_fastpath=both\n\
             ls_title=FavorOS Remote Desktop\n\
             \n\
             [Logging]\n\
             LogFile=/run/favor-xrdp.log\n\
             LogLevel=INFO\n\
             EnableSyslog=false\n\
             \n\
             [Channels]\n\
             rdpdr=false\n\
             rdpsnd=true\n\
             drdynvc=true\n\
             cliprdr=true\n\
             rail=false\n\
             xrdpvr=false\n\
             \n\
             [FavorOS]\n\
             name=FavorOS Desktop\n\
             lib=libvnc.so\n\
             ip=127.0.0.1\n\
             port=5901\n\
             username=na\n\
             password={pw_mode}\n\
         chansrvport=/run/xrdp/sockdir/0/xrdp_chansrv_socket_50\n"
        );
        let _ = fs::create_dir_all("/run/xrdp");
        let _ = fs::write("/run/favor-xrdp.ini", ini);
        if let Ok(child) = Command::new("/usr/sbin/xrdp")
            .args(["--nodaemon", "-c", "/run/favor-xrdp.ini"])
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .spawn()
        {
            let _ = fs::write("/run/favor-rdp.pid", format!("{}\n", child.id()));
            println!(
                "[favor-init] RDP-сервер (xrdp) запущен на порту {rdp_port} (мост favor-comp :5901)"
            );
        }
    }
    // Sign-in screen and per-user desktops for RDP / VNC viewers.
    if rdp_enabled || vnc_enabled {
        favor_sys::remote::ensure_remote_session_manager();
    }
}

/// The user's home is `C:\Users\<name>` on the system disk: persistent (the root overlay
/// lives in RAM) and the same folder Files shows, so Firefox downloads, app data (`.var`,
/// `.config`) and documents survive reboots and are visible. Writes `user-dirs.dirs` once.
fn session_home(favor_root: &Path, user: Option<&str>) -> String {
    let users = favor_root.join("drive_c/Users");
    let home = user
        .filter(|u| !u.is_empty())
        .map(|u| users.join(u))
        .filter(|p| p.is_dir())
        .or_else(|| {
            fs::read_dir(&users).ok()?.flatten().map(|e| e.path()).find(|p| {
                p.is_dir() && !matches!(p.file_name().and_then(|n| n.to_str()), Some("Public" | "Default" | "All Users"))
            })
        });
    let Some(home) = home else { return "/root".into() };
    let cfg = home.join(".config");
    let dirs = cfg.join("user-dirs.dirs");
    if !dirs.exists() {
        let _ = fs::create_dir_all(&cfg);
        let _ = fs::write(
            &dirs,
            "XDG_DESKTOP_DIR=\"$HOME/Desktop\"\nXDG_DOWNLOAD_DIR=\"$HOME/Downloads\"\nXDG_DOCUMENTS_DIR=\"$HOME/Documents\"\n\
             XDG_MUSIC_DIR=\"$HOME/Music\"\nXDG_PICTURES_DIR=\"$HOME/Pictures\"\nXDG_VIDEOS_DIR=\"$HOME/Videos\"\n\
             XDG_TEMPLATES_DIR=\"$HOME/Templates\"\nXDG_PUBLICSHARE_DIR=\"$HOME/Public\"\n",
        );
    }
    // `/home` is `C:\Users` (bind mount from `drive_layout`): Linux apps show `/home/<name>`.
    match home.file_name() {
        Some(name) if Path::new("/home").join(name).is_dir() => Path::new("/home").join(name).to_string_lossy().into_owned(),
        _ => home.to_string_lossy().into_owned(),
    }
}

/// FS_IOC_GETFLAGS / FS_IOC_SETFLAGS and the casefold flag (ext4 `chattr +F`).
const FS_IOC_GETFLAGS: libc::c_ulong = 0x8008_6601;
const FS_IOC_SETFLAGS: libc::c_ulong = 0x4008_6602;
const FS_CASEFOLD_FL: libc::c_long = 0x4000_0000;

/// Clears case-insensitivity on an empty directory (Linux software expects case-sensitive names).
fn clear_casefold(dir: &Path) -> bool {
    let Ok(f) = fs::File::open(dir) else { return false };
    let mut flags: libc::c_long = 0;
    unsafe {
        if libc::ioctl(f.as_raw_fd(), FS_IOC_GETFLAGS, &mut flags) != 0 {
            return false;
        }
        if flags & FS_CASEFOLD_FL == 0 {
            return true;
        }
        flags &= !FS_CASEFOLD_FL;
        libc::ioctl(f.as_raw_fd(), FS_IOC_SETFLAGS, &flags) == 0
    }
}

/// User-visible layout of drive C: (runs at boot, idempotent):
/// - `/home` = `C:\Users` (bind mount) — one folder, a Windows name and a Linux name;
/// - Linux apps (Flatpak) live in `C:\Program Files\Linux` (case-sensitive), the old
///   `<root>/flatpak` becomes a link to it (moved, not copied: same volume);
/// - `C:\FavorOS` — the system's own visible folder (logs, about); `C:\Windows` stays for
///   Windows programs (Files hides it).
fn drive_layout(favor_root: &Path) {
    let drive_c = favor_root.join("drive_c");
    if !drive_c.is_dir() {
        return;
    }
    let users = drive_c.join("Users");
    let _ = fs::create_dir_all("/home");
    if users.is_dir() {
        let src = CString::new(users.to_string_lossy().as_bytes()).unwrap_or_default();
        let dst = CString::new("/home").unwrap_or_default();
        let r = unsafe { libc::mount(src.as_ptr(), dst.as_ptr(), std::ptr::null(), libc::MS_BIND, std::ptr::null()) };
        println!("[favor-init] /home = C:\\Users: {}", if r == 0 { "OK" } else { "не удалось" });
    }

    let linux = drive_c.join("Program Files/Linux");
    let old = favor_root.join("flatpak");
    let old_is_dir = fs::symlink_metadata(&old).map(|m| m.is_dir()).unwrap_or(false);
    if !linux.exists() {
        let _ = fs::create_dir_all(&linux);
        clear_casefold(&linux);
    }
    if old_is_dir {
        let mut moved = true;
        if let Ok(rd) = fs::read_dir(&old) {
            for e in rd.flatten() {
                let to = linux.join(e.file_name());
                if !to.exists() && fs::rename(e.path(), &to).is_err() {
                    moved = false;
                }
            }
        }
        if moved && fs::remove_dir(&old).is_ok() {
            let _ = std::os::unix::fs::symlink(&linux, &old);
            println!("[favor-init] Linux-программы перенесены в C:\\Program Files\\Linux");
        }
    } else if !old.exists() {
        let _ = std::os::unix::fs::symlink(&linux, &old);
    }

    let favor = drive_c.join("FavorOS");
    let _ = fs::create_dir_all(&favor);
    let logs = favor.join("Logs");
    if !logs.exists() {
        let _ = std::os::unix::fs::symlink("/var/log", &logs);
    }
    let ver = fs::read_to_string("/etc/favor-release").or_else(|_| fs::read_to_string("/etc/os-release")).unwrap_or_default();
    let _ = fs::write(favor.join("version.txt"), ver);
}

/// Session environment shared by the compositor and everything it starts.
fn favor_session_env(favor_root: &Path) -> Vec<(String, String)> {
    let toml = fs::read_to_string(favor_root.join("system/favor.toml")).unwrap_or_default();
    let key = |k: &str| {
        toml.lines()
            .find_map(|l| l.trim().strip_prefix(k).and_then(|r| r.trim_start().strip_prefix('=')))
            .map(|v| v.trim().trim_matches('"').to_string())
    };
    let lang = format!(
        "{}.UTF-8",
        favor_config::i18n::language(key("language").as_deref().unwrap_or("ru")).locale
    );
    let runtime = "/run/user/0";
    let mut env: Vec<(String, String)> = vec![
        ("XDG_RUNTIME_DIR".into(), runtime.into()),
        ("XDG_SESSION_TYPE".into(), "wayland".into()),
        ("XDG_CURRENT_DESKTOP".into(), "favor".into()),
        // Chromium and Electron (browsers, Discord, VS Code, Claude) keep logins in the secret
        // store (oo7-daemon, below) only on desktops they know: this marker makes them use it,
        // without changing the desktop name other programs see.
        ("GNOME_DESKTOP_SESSION_ID".into(), "this-is-deprecated".into()),
        ("XDG_SESSION_DESKTOP".into(), "favor".into()),
        ("WAYLAND_DISPLAY".into(), "favor-0".into()),
        ("LIBSEAT_BACKEND".into(), "seatd".into()),
        ("DBUS_SESSION_BUS_ADDRESS".into(), format!("unix:path={runtime}/bus")),
        ("LANG".into(), lang.clone()),
        // gettext programs (GTK, Linux apps) also read LANGUAGE: e.g. "pt_BR:pt".
        ("LANGUAGE".into(), {
            let base = lang.split(['.', '_']).next().unwrap_or("en").to_string();
            let full = lang.split('.').next().unwrap_or("en").to_string();
            if full == base { base } else { format!("{full}:{base}") }
        }),
        ("XCURSOR_THEME".into(), "Adwaita".into()),
        ("XCURSOR_SIZE".into(), "24".into()),
        ("HOME".into(), {
            // The session's person: someone added in Settings → Users, or the installer's account.
            // Keep home directory bound to the login/home_dir even after the display name is renamed.
            let name = favor_config::users::session_extra(favor_root)
                .map(|a| if !a.home_dir.trim().is_empty() { a.home_dir } else { a.name })
                .or_else(|| {
                    fs::read_to_string(favor_root.join("system/favor-install.toml"))
                        .ok()
                        .and_then(|raw| {
                            raw.lines().find_map(|l| {
                                let rest = l.trim().strip_prefix("user")?.trim_start().strip_prefix('=')?;
                                let clean = rest.trim().trim_matches('"');
                                (!clean.is_empty()).then(|| clean.to_string())
                            })
                        })
                })
                .or_else(|| key("user_name"));
            session_home(favor_root, name.as_deref())
        }),
        ("FAVOR_ROOT".into(), favor_root.to_string_lossy().into_owned()),
        ("FLATPAK_USER_DIR".into(), "/var/lib/favoros/flatpak".into()),
        ("SSL_CERT_FILE".into(), "/etc/ssl/certs/ca-certificates.crt".into()),
        ("GIO_EXTRA_MODULES".into(), favor_config::arch::GIO_MODULES.into()),
        // Last: console programs installed into distro boxes (favor-box exports them there).
        ("PATH".into(), "/opt/favoros/runtime/bin:/usr/sbin:/usr/bin:/sbin:/bin:/var/lib/favoros/boxes/bin".into()),
        ("FONTCONFIG_FILE".into(), "/etc/fonts/fonts.conf".into()),
        ("XDG_DATA_DIRS".into(), favor_config::DATA_DIRS.into()),
        // Native Wayland first (X11 only as the fallback): Qt, Electron, Firefox.
        ("QT_QPA_PLATFORM".into(), "wayland;xcb".into()),
        // Use GTK3 platform theme so Qt5/Qt6 apps inherit Adwaita/AdwaitaLegacy icons & fonts.
        ("QT_QPA_PLATFORMTHEME".into(), "gtk3".into()),
        ("ELECTRON_OZONE_PLATFORM_HINT".into(), "auto".into()),
        ("MOZ_ENABLE_WAYLAND".into(), "1".into()),
        // Firefox: the system titlebar (FavorOS server-side one) instead of tabs drawn in its own.
        ("MOZ_GTK_TITLEBAR_DECORATION".into(), "system".into()),
        ("_JAVA_AWT_WM_NONREPARENTING".into(), "1".into()),
    ];
    if let Ok(tz) = std::env::var("TZ") {
        env.push(("TZ".into(), tz));
    }
    env
}

fn session_log(line: &str) {
    if let Ok(mut f) = OpenOptions::new().create(true).append(true).open("/var/log/favor-session.log") {
        use std::io::Write;
        let _ = writeln!(f, "{line}");
    }
    println!("[favor-init] {line}");
}

/// True while `pid` runs; reaps it when it has exited (the console loop may reap it first).
fn child_alive(pid: libc::pid_t) -> bool {
    child_poll(pid).is_none()
}

/// `None` while `pid` runs; `Some(crashed)` once it has exited (and is reaped). A crash is a
/// fatal signal other than SIGTERM/SIGKILL/SIGINT (someone stopping it on purpose) or a
/// non-zero exit code; status unknown (reaped elsewhere) counts as a crash.
fn child_poll(pid: libc::pid_t) -> Option<bool> {
    let mut status: libc::c_int = 0;
    let r = unsafe { libc::waitpid(pid, &mut status, libc::WNOHANG) };
    if r == 0 {
        return None;
    }
    if r != pid {
        return Some(true);
    }
    Some(if libc::WIFSIGNALED(status) {
        !matches!(libc::WTERMSIG(status), libc::SIGTERM | libc::SIGKILL | libc::SIGINT)
    } else {
        libc::WEXITSTATUS(status) != 0
    })
}

/// Returns as soon as `pid` ends: the next session must not come later than it can. Without that
/// word from the kernel after two seconds.
fn wait_for_end(pid: libc::pid_t) {
    // SAFETY: the descriptor is new, polled and closed here.
    unsafe {
        let fd = libc::syscall(libc::SYS_pidfd_open, pid, 0) as libc::c_int;
        if fd < 0 {
            return std::thread::sleep(std::time::Duration::from_secs(2));
        }
        let mut p = libc::pollfd { fd, events: libc::POLLIN, revents: 0 };
        libc::poll(&mut p, 1, -1);
        libc::close(fd);
    }
}

/// Runs the child in its own session, away from PID 1's console session: started inside
/// it, favor-comp got no input from libinput (pointer and keys were ignored).
fn own_session(cmd: &mut Command) {
    use std::os::unix::process::CommandExt;
    unsafe {
        cmd.pre_exec(|| {
            libc::setsid();
            Ok(())
        });
    }
}

/// Audio daemons are restarted if they exit (a crashed WirePlumber must not leave the system
/// silent until reboot); at most once every 3 s.
fn spawn_audio_daemon(env: &[(String, String)], program: &'static str) {
    keep_session_program(env, program, &[]);
}

/// A helper of the session that is started again when it ends.
fn keep_session_program(env: &[(String, String)], program: &'static str, args: &'static [&'static str]) {
    if !Path::new(program).exists() {
        return;
    }
    let env = env.to_vec();
    std::thread::spawn(move || loop {
        let started = std::time::Instant::now();
        if let Some(mut child) = spawn_session_client(&env, program, args) {
            let _ = child.wait();
        }
        let ran = started.elapsed();
        session_log(&format!("{program} завершился через {} с — перезапуск", ran.as_secs()));
        std::thread::sleep(std::time::Duration::from_secs(3));
    });
}

/// Starts a session helper and reaps it from a thread, so it never lingers as a zombie.
fn spawn_session_reaped(env: &[(String, String)], program: &str, args: &[&str]) {
    if let Some(mut child) = spawn_session_client(env, program, args) {
        std::thread::spawn(move || {
            let _ = child.wait();
        });
    }
}

fn spawn_session_client(env: &[(String, String)], program: &str, args: &[&str]) -> Option<std::process::Child> {
    let mut cmd = Command::new(program);
    cmd.args(args).stdin(Stdio::null());
    own_session(&mut cmd);
    for (k, v) in env {
        cmd.env(k, v);
    }
    if let Ok(f) = OpenOptions::new().create(true).append(true).open("/var/log/favor-session.log") {
        if let Ok(f2) = f.try_clone() {
            cmd.stdout(Stdio::from(f)).stderr(Stdio::from(f2));
        }
    }
    cmd.spawn().ok()
}

const SYSTEM: &str = "/var/lib/favoros/system";
/// A new system image has shown its desktop, but not for long enough yet.
static DESKTOP_SEEN: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);

/// Counts this start of a system image that has not proved itself; restarts into the previous one
/// after too many. `true`: it is still on trial.
fn count_start_of_image() -> bool {
    use favor_sys::image_trial::Step;
    if is_trial() || cmdline_has("favoros.live=1") || cmdline_has("favoros.installer=1") {
        return false;
    }
    match favor_sys::image_trial::start(Path::new(SYSTEM), &favor_sys::updater::read_installed_version()) {
        Step::Nothing => false,
        Step::Watch => true,
        Step::GoBack => {
            println!("[favor-init] Новая версия трижды не дошла до рабочего стола: возвращается прежняя, перезапуск...");
            unsafe {
                libc::sync();
                libc::reboot(libc::RB_AUTOBOOT);
            }
            false
        }
    }
}

/// Confirms the image (`trial`) and tells a boot loader with two slots (`slots`) that this one
/// starts, once one and the same desktop has run for a minute, or, on a system without a desktop,
/// once it is up for a minute and a half.
fn watch_start(desktop: bool, trial: bool, slots: bool) {
    let mut since = (0, std::time::Instant::now());
    let need = std::time::Duration::from_secs(if desktop { 60 } else { 90 });
    loop {
        std::thread::sleep(std::time::Duration::from_secs(2));
        if desktop {
            let pid = if Path::new("/run/user/0/favor-0").exists() { power::pids_named("favor-comp").first().copied().unwrap_or(0) } else { 0 };
            if pid == 0 || pid != since.0 {
                since = (pid, std::time::Instant::now());
                continue;
            }
            DESKTOP_SEEN.store(trial && since.1.elapsed().as_secs() >= 10, std::sync::atomic::Ordering::Release);
        }
        if since.1.elapsed() >= need {
            DESKTOP_SEEN.store(false, std::sync::atomic::Ordering::Release);
            if trial {
                favor_sys::image_trial::confirm(Path::new(SYSTEM), &favor_sys::updater::read_installed_version());
            }
            if slots {
                match favor_sys::slot_mark::started() {
                    Ok(true) => println!("[favor-init] Phone: the boot loader knows now that this slot starts"),
                    Ok(false) => {}
                    Err(e) => println!("[favor-init] Phone: the slot could not be marked: {e}"),
                }
            }
            return;
        }
    }
}

/// The programs around the desktop: the buses and the services of the user, sound, support.
fn start_companions(env: &[(String, String)], user: Option<&user_session::User>, root: &Path) {
    if Path::new("/usr/bin/dbus-daemon").exists() {
        // The desktop user's own session bus (programs started as the user).
        if let Some(u) = user {
            user_session::spawn_user_bus(u, env);
            // Secret store first: programs read saved logins as soon as they start.
            user_session::spawn_secret_store(u, root, env);
            // System tray (StatusNotifierWatcher) on the user's bus, before programs start.
            if Path::new("/usr/bin/favor-tray").exists() {
                user_session::spawn_supervised(u, "/usr/bin/favor-tray", env);
            }
            // Xbox / Game Pass authentication and entitlement daemon ($XDG_RUNTIME_DIR/xodus.sock).
            if Path::new("/usr/libexec/favoros/xodus-service").exists() {
                user_session::spawn_supervised(u, "/usr/libexec/favoros/xodus-service", env);
            }
            // Favor Game Bar: starts hidden, opened with Win+G / the Xbox button
            // (stays idle while turned off in Settings -> Gaming).
            if Path::new("/usr/bin/favor-gamebar").exists() {
                user_session::spawn_supervised(u, "/usr/bin/favor-gamebar", env);
            }
            if Path::new(user_session::LINK_SERVICE).exists() {
                user_session::spawn_supervised(u, user_session::LINK_SERVICE, env);
            }
        }
        // Menu entries of distro boxes and Android apps: refresh on login.
        if Path::new("/usr/bin/favor-box").exists() {
            spawn_session_reaped(env, "/usr/bin/favor-box", &["sync"]);
        }
        if Path::new("/usr/bin/favor-droid").exists() {
            spawn_session_reaped(env, "/usr/bin/favor-droid", &["sync-desktop"]);
        }
    }
    // Portal backend early: it also writes the GTK theme (title-bar buttons, colours) to
    // ~/.config before the first GTK/Flatpak app starts.
    if Path::new("/usr/bin/favor-portal").exists() {
        spawn_session_reaped(env, "/usr/bin/favor-portal", &[]);
    }
    // Support: logs of the last starts, notifications about answers, requests for remote help.
    if Path::new("/usr/bin/favor-support-agent").exists() {
        let mut env = env.to_vec();
        env.retain(|(k, _)| k != "WAYLAND_DISPLAY" && k != "DBUS_SESSION_BUS_ADDRESS");
        env.push(("WAYLAND_DISPLAY".into(), "favor-0".into()));
        env.push(("DBUS_SESSION_BUS_ADDRESS".into(), "unix:path=/run/user/0/bus".into()));
        std::thread::spawn(move || loop {
            if let Some(mut c) = spawn_session_client(&env, "/usr/bin/favor-support-agent", &[]) {
                let _ = c.wait();
            }
            std::thread::sleep(std::time::Duration::from_secs(10));
        });
    }
    // Sound: PipeWire graph, WirePlumber (devices, volume), Pulse socket for apps/Flatpaks.
    if Path::new("/usr/bin/pipewire").exists() {
        std::thread::sleep(std::time::Duration::from_millis(200)); // session bus up first
        tb323fu::drop_speaker_filter_elsewhere();
        spawn_audio_daemon(env, "/usr/bin/pipewire");
        std::thread::sleep(std::time::Duration::from_millis(300));
        spawn_audio_daemon(env, "/usr/bin/wireplumber");
        spawn_audio_daemon(env, "/usr/bin/pipewire-pulse");
        // Sound effects of Settings → Sound (equalizer, effects, microphone processing).
        spawn_audio_daemon(env, "/usr/bin/favor-soundd");
        // Who uses the camera, the microphone and the screen, and turning them off.
        keep_session_program(env, "/usr/bin/favor-privacy", &["--daemon"]);
        // Profiles that turn on by themselves: a game, the battery, the time of day.
        keep_session_program(env, "/usr/bin/favor-profiles", &["watch"]);
        // Sound for the user's programs: open the PipeWire / Pulse sockets once they exist.
        std::thread::spawn(|| user_session::open_sockets(&["/run/user/0/pipewire-0", "/run/user/0/pulse/native"], &["/run/user/0/pulse"]));
        // TB323FU speaker amplifier protection guard (opens aw882xx gain only while filter sink is live).
        tb323fu::spawn_speaker_protection_guard("/run/user/0/pipewire-0");
    }
}

/// Until a service answers at its socket, but no longer than a second.
fn wait_for_socket(path: &str) {
    let begun = std::time::Instant::now();
    while std::os::unix::net::UnixStream::connect(path).is_err() && begun.elapsed() < std::time::Duration::from_secs(1) {
        std::thread::sleep(std::time::Duration::from_millis(5));
    }
}

/// New desktop: seatd + session D-Bus + favor-comp (built-in shell), supervised from a thread.
/// Live system: the installer runs on top (exit code 3 = «Try FavorOS» → keep the desktop).
/// Three crashes within a minute each → fall back to the old session and log why.
fn launch_favor_session(favor_root: &Path, live: bool) {
    let _ = fs::write("/sys/class/graphics/fbcon/cursor_blink", "0\n");
    let _ = fs::write("/proc/sys/kernel/printk", "0 0 0 0\n");
    let _ = fs::write("/dev/tty0", "\x1b[?25l\x1b[2J\x1b[H");
    let _ = fs::create_dir_all("/var/log");
    let _ = fs::create_dir_all("/run/user/0");
    // 0711: the desktop user may reach the compositor / sound sockets inside, not list them.
    let _ = fs::set_permissions("/run/user/0", fs::Permissions::from_mode(0o711));
    let root = favor_root.to_path_buf();
    std::thread::spawn(move || {
        let mut env = favor_session_env(&root);
        let mut user = user_session::prepare(&env);
        let mut session_login = favor_config::users::session_login(&root);
        if Path::new("/usr/sbin/seatd").exists() || Path::new("/usr/bin/seatd").exists() {
            let seatd = if Path::new("/usr/sbin/seatd").exists() { "/usr/sbin/seatd" } else { "/usr/bin/seatd" };
            let _ = fs::remove_file("/run/seatd.sock");
            spawn_session_reaped(&env, seatd, &["-g", "root"]);
            wait_for_socket("/run/seatd.sock");
        }
        if Path::new("/usr/bin/dbus-daemon").exists() {
            let _ = fs::remove_file("/run/user/0/bus");
            spawn_session_reaped(&env, "/usr/bin/dbus-daemon", &["--session", "--nofork", "--address=unix:path=/run/user/0/bus"]);
        }
        // Beside the desktop, not before it: it waits for none of them, and all of them wait for it.
        {
            let (env, user, root) = (env.clone(), user, root.clone());
            std::thread::spawn(move || start_companions(&env, user.as_ref(), &root));
        }
        if !live {
            tend_board_kernel();
        }
        let mut crashes = 0u32;
        loop {
            let started = std::time::Instant::now();
            let live_installer = live && !is_trial() && Path::new("/usr/bin/favor-install").exists();
            // A tablet's image is written ready-made, a phone gets it from the recovery: they ask for
            // the user on their first start. A PC
            // gets its user from the installer: a missing file there means damage, not a new system.
            let needs_oobe = !live
                && (tb323fu::is_tb323fu() || phone_partition(&kernel_cmdline().unwrap_or_default()).is_some())
                && !root.join("system/favor-install.toml").exists()
                && !root.join("system/favor.toml").exists()
                && Path::new("/usr/bin/favor-install").exists();
            let mut cmd = Command::new("/usr/bin/favor-comp");
            if live_installer {
                cmd.args(["--installer", "--exec", "/usr/bin/favor-install"]);
            } else if needs_oobe {
                session_log("Первый запуск без пользователя — запуск мастера первоначальной настройки (OOBE)");
                cmd.args(["--installer", "--exec", "/usr/bin/favor-install --oobe"]);
            }
            cmd.stdin(Stdio::null());
            own_session(&mut cmd);
            for (k, v) in &env {
                cmd.env(k, v);
            }
            cmd.env_remove("WAYLAND_DISPLAY");
            // Compositor writes rotated logs directly to /var/log/favor-comp.log;
            // keep raw stdout/stderr (panics, driver stderr) in /var/log/favor-session.log.
            if let Ok(f) = OpenOptions::new().create(true).append(true).open("/var/log/favor-session.log") {
                if let Ok(f2) = f.try_clone() {
                    cmd.stdout(Stdio::from(f)).stderr(Stdio::from(f2));
                }
            }
            let Ok(comp) = cmd.spawn() else {
                session_log("favor-comp не запустился — остаётся текстовая консоль");
                return;
            };
            let pid = comp.id() as libc::pid_t;
            session_log(&format!("Сессия FavorOS: favor-comp PID {pid}"));
            // Wait for the Wayland socket, then start session clients.
            let mut alive = true;
            for _ in 0..100 {
                if Path::new("/run/user/0/favor-0").exists() {
                    // The user's programs connect to the compositor too (and to XWayland).
                    user_session::open_sockets(&["/run/user/0/favor-0"], &[]);
                    // The user's programs find it as wayland-0 in their own runtime dir.
                    let uid = user.as_ref().map(|u| u.uid).unwrap_or(1000);
                    let link = format!("/run/user/{uid}/wayland-0");
                    let _ = fs::remove_file(&link);
                    let _ = std::os::unix::fs::symlink("/run/user/0/favor-0", &link);
                    std::thread::spawn(|| user_session::open_sockets(&["/tmp/.X11-unix/X0"], &[]));
                    break;
                }
                if !child_alive(pid) {
                    alive = false;
                    break;
                }
                std::thread::sleep(std::time::Duration::from_millis(100));
            }
            // The welcome window is started by the compositor after the first unlock.
            let _ = live_installer;
            let mut crashed = !alive;
            while alive {
                if let Some(c) = child_poll(pid) {
                    crashed = c;
                    break;
                }
                wait_for_end(pid);
            }
            // Only real crashes count: «Выйти» (exit 0) or a stop by signal just restarts.
            if crashed && started.elapsed() < std::time::Duration::from_secs(60) {
                crashes += 1;
            } else {
                crashes = 0;
            }
            session_log(&format!("favor-comp завершился (падений подряд: {crashes})"));
            // First-boot OOBE just created the primary user in favor-install.toml:
            // re-read account/session environment and launch the normal compositor.
            if needs_oobe && root.join("system/favor-install.toml").is_file() {
                session_log("Первоначальная настройка завершена — загрузка сессии нового пользователя");
                session_login = favor_config::users::session_login(&root);
                env = favor_session_env(&root);
                user = user_session::prepare(&env);
                if let Some(u) = &user {
                    user_session::spawn_user_bus(u, &env);
                    user_session::spawn_secret_store(u, &root, &env);
                    if Path::new("/usr/bin/favor-tray").exists() {
                        user_session::spawn_supervised(u, "/usr/bin/favor-tray", &env);
                    }
                    if Path::new("/usr/libexec/favoros/xodus-service").exists() {
                        user_session::spawn_supervised(u, "/usr/libexec/favoros/xodus-service", &env);
                    }
                    if Path::new("/usr/bin/favor-gamebar").exists() {
                        user_session::spawn_supervised(u, "/usr/bin/favor-gamebar", &env);
                    }
                    if Path::new(user_session::LINK_SERVICE).exists() {
                        user_session::spawn_supervised(u, user_session::LINK_SERVICE, &env);
                    }
                }
                crashes = 0;
                continue;
            }
            // Another person signed in on the lock screen: their home, runtime dir, session bus
            // and tray, then a fresh session.
            let now_login = favor_config::users::session_login(&root);
            if now_login != session_login {
                session_login = now_login;
                session_log(&format!("Смена пользователя: {}", session_login.as_deref().unwrap_or("основной")));
                env = favor_session_env(&root);
                user = user_session::prepare(&env);
                if let Some(u) = &user {
                    user_session::spawn_user_bus(u, &env);
                    user_session::spawn_secret_store(u, &root, &env);
                    if Path::new("/usr/bin/favor-tray").exists() {
                        user_session::spawn_supervised(u, "/usr/bin/favor-tray", &env);
                    }
                    if Path::new("/usr/libexec/favoros/xodus-service").exists() {
                        user_session::spawn_supervised(u, "/usr/libexec/favoros/xodus-service", &env);
                    }
                    if Path::new("/usr/bin/favor-gamebar").exists() {
                        user_session::spawn_supervised(u, "/usr/bin/favor-gamebar", &env);
                    }
                    if Path::new(user_session::LINK_SERVICE).exists() {
                        user_session::spawn_supervised(u, user_session::LINK_SERVICE, &env);
                    }
                }
                crashes = 0;
                continue;
            }
            if crashes >= 3 {
                session_log("favor-comp падает — остаётся текстовая консоль (журнал: /var/log/favor-comp.log)");
                let _ = fs::write("/proc/sys/kernel/printk", "4 4 1 7\n");
                let _ = fs::write(
                    "/dev/tty0",
                    format!(
                        "\x1b[?25h\x1b[2J\x1b[H[favor-init] {}\n",
                        favor_config::i18n::pick(
                            "Графическая сессия не запускается. Журнал: /var/log/favor-comp.log, /var/log/favor-session.log",
                            "The graphical session does not start. Log: /var/log/favor-comp.log, /var/log/favor-session.log",
                            "Графічна сесія не запускається. Журнал: /var/log/favor-comp.log, /var/log/favor-session.log",
                        )
                    ),
                );
                return;
            }
            std::thread::sleep(std::time::Duration::from_secs(1));
        }
    });
}

/// The previous kernel's last words, see [`kernel_crash`]. The memory is not used by a live system:
/// it would take them from the installed one.
fn keep_last_words(favor_root: &Path) {
    if cmdline_has("favoros.live=1") || !mount_fs("pstore", "/sys/fs/pstore", "pstore", libc::MS_NOSUID | libc::MS_NODEV | libc::MS_NOEXEC, None) {
        return;
    }
    let now = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map_or(0, |d| d.as_secs());
    let crashes = favor_root.join("system/kernel-crash");
    if let Some(dir) = kernel_crash::keep(Path::new("/sys/fs/pstore"), &crashes, Path::new("/var/log/kernel-previous.log"), now) {
        let _ = fs::set_permissions(&crashes, PermissionsExt::from_mode(0o700));
        println!("[favor-init] Предыдущее ядро завершилось аварией, его журнал: {}", dir.display());
    }
}

fn mount_fs(
    source: &str,
    target: &str,
    fstype: &str,
    flags: libc::c_ulong,
    data: Option<&str>,
) -> bool {
    let _ = fs::create_dir_all(target);
    let c_src = if source.is_empty() {
        None
    } else {
        match CString::new(source) {
            Ok(c) => Some(c),
            Err(_) => return false,
        }
    };
    let Ok(c_tgt) = CString::new(target) else { return false };
    let c_fs = if fstype.is_empty() {
        None
    } else {
        match CString::new(fstype) {
            Ok(c) => Some(c),
            Err(_) => return false,
        }
    };
    let c_data = data.and_then(|d| CString::new(d).ok());

    let rc = unsafe {
        libc::mount(
            c_src.as_ref().map(|c| c.as_ptr()).unwrap_or(std::ptr::null()),
            c_tgt.as_ptr(),
            c_fs.as_ref().map(|c| c.as_ptr()).unwrap_or(std::ptr::null()),
            flags,
            c_data
                .as_ref()
                .map(|c| c.as_ptr() as *const libc::c_void)
                .unwrap_or(std::ptr::null()),
        )
    };
    rc == 0
}

/// Boot files the system image carries, by their name on the EFI partition (`EFI/FavorOS/`).
const BOOT_FILES: [&str; 2] = ["vmlinuz-favoros", "favor-initramfs.cpio.gz"];

/// Size and FNV-1a hash of a file: identifies one build of a boot file.
fn file_signature(path: &Path) -> Option<(u64, u64)> {
    let data = fs::read(path).ok()?;
    let mut h: u64 = 0xcbf2_9ce4_8422_2325;
    for b in &data {
        h = (h ^ u64::from(*b)).wrapping_mul(0x100_0000_01b3);
    }
    Some((data.len() as u64, h))
}

/// Brings the kernel and initramfs on every FavorOS EFI partition in line with the ones inside
/// the running system image (`src_dir`), so an update also updates the kernel. Returns `true`
/// when a file was replaced (the caller restarts into it). `marker` records the image's boot
/// files: the same set is never retried, so a failing copy cannot cause a restart loop.
fn sync_boot_files(src_dir: &str, marker: &str) -> bool {
    // Phones and tablets have no EFI partition, and their FAT partitions belong to the modem.
    if Path::new("/sys/firmware/devicetree/base").exists() && !Path::new("/sys/firmware/efi").exists() {
        return false;
    }
    let src = Path::new(src_dir);
    let sigs: Vec<(u64, u64)> = match BOOT_FILES.iter().map(|f| file_signature(&src.join(f))).collect() {
        Some(v) => v,
        None => return false, // an older image without boot files
    };
    let stamp = format!("{sigs:?}\n");
    if fs::read_to_string(marker).is_ok_and(|m| m == stamp) {
        return false;
    }
    let mut changed = false;
    let mut found = false;
    let esp = "/mnt/esp-sync";
    let mut parts: Vec<String> = fs::read_dir("/sys/class/block")
        .map(|d| d.flatten().filter(|e| e.path().join("partition").exists()).map(|e| e.file_name().to_string_lossy().into_owned()).collect())
        .unwrap_or_default();
    parts.sort();
    for name in parts {
        let dev = format!("/dev/{name}");
        if !mount_fs(&dev, esp, "vfat", 0, None) {
            continue;
        }
        let dir = Path::new(esp).join("EFI/FavorOS");
        if dir.join(BOOT_FILES[0]).is_file() {
            found = true;
            for (f, sig) in BOOT_FILES.iter().zip(&sigs) {
                let dst = dir.join(f);
                if file_signature(&dst).as_ref() == Some(sig) {
                    continue;
                }
                let tmp = dir.join(format!("{f}.new"));
                if fs::copy(src.join(f), &tmp).is_ok() && fs::rename(&tmp, &dst).is_ok() {
                    println!("[favor-init] Stage 1 OTA: {f} обновлён на {dev}");
                    changed = true;
                } else {
                    let _ = fs::remove_file(&tmp);
                }
            }
        }
        unsafe { libc::sync() };
        let _ = umount_fs(esp);
    }
    if found {
        let _ = fs::write(marker, stamp);
    }
    changed
}

fn umount_fs(target: &str) -> bool {
    let Ok(c_tgt) = CString::new(target) else { return false };
    unsafe { libc::umount2(c_tgt.as_ptr(), 0) == 0 }
}

fn load_kernel_module(path: &str) -> bool {
    let mod_path = Path::new(path);
    if !mod_path.is_file() {
        return false;
    }

    if let Ok(file) = fs::File::open(mod_path) {
        let empty = CString::new("").unwrap();
        let rc = unsafe {
            libc::syscall(
                libc::SYS_finit_module,
                file.as_raw_fd(),
                empty.as_ptr(),
                0 as libc::c_int,
            )
        };
        if rc == 0 {
            return true;
        }
    }

    if Path::new("/bin/insmod").exists() {
        if let Ok(status) = Command::new("/bin/insmod").arg(path).status() {
            return status.success();
        }
    }
    false
}

fn register_binfmt_pe() -> bool {
    let reg = Path::new("/proc/sys/fs/binfmt_misc/register");
    if !reg.exists() {
        return false;
    }
    if Path::new("/proc/sys/fs/binfmt_misc/FavorOS-PE").exists() {
        return true;
    }
    fs::write(reg, BINFMT_PE_RULE).is_ok()
}

fn seed_builtin_demos(drive_c: &Path) {
    // Seed required mingw support DLLs (zlib1.dll) into C:\Windows\System32 & SysWOW64 for Wine 10
    let dll_pairs = [
        (
            "/usr/x86_64-w64-mingw32/lib/zlib1.dll",
            drive_c.join("windows/system32/zlib1.dll"),
        ),
        (
            "/usr/i686-w64-mingw32/lib/zlib1.dll",
            drive_c.join("windows/syswow64/zlib1.dll"),
        ),
    ];
    for (src, dst) in dll_pairs {
        if Path::new(src).is_file() && !dst.exists() {
            let _ = fs::copy(src, dst);
        }
    }

    let demo_src = Path::new("/usr/share/favoros/demos");
    let Ok(entries) = fs::read_dir(demo_src) else {
        return;
    };
    let dest_dir = drive_c.join("Program Files");
    for entry in entries.flatten() {
        let src = entry.path();
        if !src.is_file() {
            continue;
        }
        let dst = dest_dir.join(entry.file_name());
        if !dst.exists() {
            let _ = fs::copy(&src, &dst);
        }
    }
}

/// Разделы с заданным GPT-именем (PARTNAME в uevent).
fn partitions_named(name: &str) -> Vec<String> {
    let mut out = Vec::new();
    if let Ok(entries) = fs::read_dir("/sys/class/block") {
        for e in entries.flatten() {
            let uevent = fs::read_to_string(e.path().join("uevent")).unwrap_or_default();
            if uevent.lines().any(|l| l.strip_prefix("PARTNAME=") == Some(name)) {
                out.push(format!("/dev/{}", e.file_name().to_string_lossy()));
            }
        }
    }
    out.sort();
    out
}

/// Shutdown and reboot for PID 1. `busybox poweroff/reboot/halt` signal PID 1
/// (SIGUSR2 / SIGTERM / SIGUSR1); Ctrl+Alt+Del arrives as SIGINT.
mod power {
    use std::sync::atomic::{AtomicI32, Ordering};
    use std::time::{Duration, Instant};

    static REQUEST: AtomicI32 = AtomicI32::new(0);

    extern "C" fn on_signal(sig: libc::c_int) {
        REQUEST.store(sig, Ordering::SeqCst);
    }

    pub fn install() {
        unsafe {
            for sig in [libc::SIGUSR1, libc::SIGUSR2, libc::SIGTERM, libc::SIGINT] {
                libc::signal(sig, on_signal as extern "C" fn(libc::c_int) as libc::sighandler_t);
            }
            // Ctrl+Alt+Del -> SIGINT to PID 1 instead of an immediate hard reset.
            libc::reboot(libc::LINUX_REBOOT_CMD_CAD_OFF);
        }
        std::thread::spawn(|| loop {
            let sig = REQUEST.load(Ordering::SeqCst);
            if sig != 0 {
                let cmd = match sig {
                    libc::SIGUSR2 => libc::RB_POWER_OFF,
                    libc::SIGUSR1 => libc::RB_HALT_SYSTEM,
                    _ => libc::RB_AUTOBOOT,
                };
                shutdown(cmd);
            }
            match power_request(std::path::Path::new("/run/favor-power/request")).as_deref() {
                Some("reboot") => shutdown(libc::RB_AUTOBOOT),
                Some("poweroff") => shutdown(libc::RB_POWER_OFF),
                Some(word) => {
                    if let Some(partition) = word.strip_prefix("start ") {
                        super::start_with_system(partition.to_string());
                    }
                }
                None => {}
            }
            std::thread::sleep(Duration::from_millis(100));
        });
    }

    /// Where Settings leaves its requests. Only once `/run` is mounted: what is made before that
    /// is hidden under it.
    pub fn take_requests() {
        // Privileged power-action dropbox for desktop settings (e.g. Update -> «Reboot now»),
        // writable by root and administrators (group `sudo`, gid 27).
        let power_dir = std::path::Path::new("/run/favor-power");
        let _ = std::fs::create_dir_all(power_dir);
        if let Some(sudo_gid) = std::fs::read_to_string("/etc/group")
            .ok()
            .and_then(|g| {
                g.lines().find_map(|l| {
                    let mut it = l.split(':');
                    let name = it.next()?;
                    let _ = it.next()?;
                    let gid = it.next()?.parse::<u32>().ok()?;
                    (name == "sudo").then_some(gid)
                })
            })
        {
            use std::ffi::CString;
            use std::os::unix::fs::PermissionsExt;
            if let Ok(c) = CString::new("/run/favor-power") {
                unsafe {
                    libc::chown(c.as_ptr(), 0, sudo_gid);
                }
            }
            let _ = std::fs::set_permissions(power_dir, std::fs::Permissions::from_mode(0o770));
        }
    }

    /// Takes the request away and returns its word. Whatever lies there — a link, a pipe, a huge
    /// file — must not stop or mislead process 1. An empty file is still being written.
    fn power_request(req: &std::path::Path) -> Option<String> {
        use std::io::Read;
        use std::os::unix::fs::OpenOptionsExt;
        std::fs::symlink_metadata(req).ok()?;
        let f = std::fs::OpenOptions::new()
            .read(true)
            .custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK | libc::O_CLOEXEC)
            .open(req);
        let mut word = String::new();
        if let Ok(f) = f {
            if f.metadata().is_ok_and(|m| m.is_file()) {
                let _ = f.take(64).read_to_string(&mut word);
                if word.is_empty() {
                    return None;
                }
            }
        }
        let _ = std::fs::remove_file(req);
        Some(word.trim().to_string())
    }

    #[test]
    fn power_requests() {
        let d = std::env::temp_dir().join(format!("favor-power-{}", std::process::id()));
        std::fs::create_dir_all(&d).unwrap();
        let r = d.join("request");
        assert_eq!(power_request(&r), None);
        std::fs::write(&r, "").unwrap();
        assert_eq!(power_request(&r), None);
        std::fs::write(&r, "reboot\n").unwrap();
        assert_eq!(power_request(&r).as_deref(), Some("reboot"));
        assert!(!r.exists());
        std::fs::write(d.join("other"), "reboot").unwrap();
        std::os::unix::fs::symlink(d.join("other"), &r).unwrap();
        assert_eq!(power_request(&r).as_deref(), Some(""));
        assert!(!r.exists() && d.join("other").exists());
        let c = std::ffi::CString::new(r.to_str().unwrap()).unwrap();
        assert_eq!(unsafe { libc::mkfifo(c.as_ptr(), 0o600) }, 0);
        assert_eq!(power_request(&r).as_deref(), Some(""));
        std::fs::remove_dir_all(d).unwrap();
    }

    fn shutdown(cmd: libc::c_int) -> ! {
        let what = match cmd {
            libc::RB_POWER_OFF => "Выключение",
            libc::RB_HALT_SYSTEM => "Остановка",
            _ => "Перезагрузка",
        };
        println!("[favor-init] {what}: завершение процессов...");
        if super::DESKTOP_SEEN.swap(false, std::sync::atomic::Ordering::AcqRel) {
            favor_sys::image_trial::ended_in_order(std::path::Path::new(super::SYSTEM));
        }
        super::rescue::tell_power(std::path::Path::new(super::SYSTEM));
        // The compositor releases the display first, then the shutdown animation takes over the
        // framebuffer until the power goes off.
        let comps = pids_named("favor-comp");
        for p in &comps {
            unsafe { libc::kill(*p as i32, libc::SIGTERM) };
        }
        let t = Instant::now();
        while t.elapsed() < Duration::from_millis(1500) && !pids_named("favor-comp").is_empty() {
            unsafe { while libc::waitpid(-1, std::ptr::null_mut(), libc::WNOHANG) > 0 {} }
            std::thread::sleep(Duration::from_millis(50));
        }
        let splash = super::start_splash("--shutdown");
        unsafe {
            libc::kill(-1, libc::SIGTERM);
        }
        let deadline = Instant::now() + Duration::from_secs(4);
        while Instant::now() < deadline && other_processes_alive_except(splash) {
            unsafe { while libc::waitpid(-1, std::ptr::null_mut(), libc::WNOHANG) > 0 {} }
            std::thread::sleep(Duration::from_millis(100));
        }
        unsafe {
            libc::kill(-1, libc::SIGKILL);
            std::thread::sleep(Duration::from_millis(200));
            while libc::waitpid(-1, std::ptr::null_mut(), libc::WNOHANG) > 0 {}
            favor_sys::timesync::remember_time(std::path::Path::new(super::CLOCK_FILE));
            libc::sync();
        }
        // Read-only first: a disk whose folders are all unmounted can stay open, and out of reach.
        let open = favor_sys::disks_end::close();
        if !open.is_empty() {
            println!("[favor-init] Не закрыты на запись: {}", open.join(", "));
        }
        unmount_all();
        println!("[favor-init] {what}.");
        unsafe {
            libc::reboot(cmd);
        }
        // reboot() only returns on failure.
        loop {
            std::thread::sleep(Duration::from_secs(60));
        }
    }

    pub(super) fn pids_named(name: &str) -> Vec<u32> {
        std::fs::read_dir("/proc")
            .map(|rd| {
                rd.flatten()
                    .filter_map(|e| {
                        let pid = e.file_name().to_str()?.parse::<u32>().ok()?;
                        let comm = std::fs::read_to_string(e.path().join("comm")).ok()?;
                        (comm.trim() == name).then_some(pid)
                    })
                    .collect()
            })
            .unwrap_or_default()
    }

    fn other_processes_alive_except(skip: Option<u32>) -> bool {
        let me = std::process::id();
        std::fs::read_dir("/proc")
            .map(|rd| {
                rd.flatten().any(|e| {
                    let name = e.file_name();
                    let Some(pid) = name.to_str().and_then(|n| n.parse::<u32>().ok()) else {
                        return false;
                    };
                    if pid == me || Some(pid) == skip {
                        return false;
                    }
                    // Kernel threads have an empty cmdline.
                    std::fs::read(e.path().join("cmdline"))
                        .map(|c| !c.is_empty())
                        .unwrap_or(false)
                })
            })
            .unwrap_or(false)
    }

    /// Unmounts everything it can (deepest first) and remounts the rest read-only.
    /// The first stage has nothing to shut down in order: everything is on the disks already.
    pub(super) fn now(cmd: libc::c_int, to: Option<&str>) -> ! {
        // SAFETY: plain system calls; the word for the boot loader lives through the call.
        unsafe {
            libc::sync();
            if let Some(c) = to.and_then(|t| std::ffi::CString::new(t).ok()) {
                libc::syscall(libc::SYS_reboot, 0xfee1_dead_u32 as libc::c_int, 0x2812_1969, 0xA1B2_C3D4_u32 as libc::c_int, c.as_ptr());
            }
            libc::reboot(cmd);
        }
        loop {
            std::thread::sleep(Duration::from_secs(1));
        }
    }

    fn unmount_all() {
        let mounts = std::fs::read_to_string("/proc/mounts").unwrap_or_default();
        let mut targets: Vec<String> = mounts
            .lines()
            .filter_map(|l| l.split_whitespace().nth(1))
            .map(|t| t.replace("\\040", " "))
            .collect();
        targets.reverse();
        for t in targets {
            if matches!(t.as_str(), "/" | "/proc" | "/sys" | "/dev") {
                continue;
            }
            let Ok(c) = std::ffi::CString::new(t.clone()) else { continue };
            unsafe {
                if libc::umount2(c.as_ptr(), 0) != 0 {
                    libc::mount(
                        std::ptr::null(),
                        c.as_ptr(),
                        std::ptr::null(),
                        libc::MS_REMOUNT | libc::MS_RDONLY,
                        std::ptr::null(),
                    );
                }
            }
        }
        let root = std::ffi::CString::new("/").unwrap();
        unsafe {
            libc::mount(
                std::ptr::null(),
                root.as_ptr(),
                std::ptr::null(),
                libc::MS_REMOUNT | libc::MS_RDONLY,
                std::ptr::null(),
            );
        }
    }
}

/// Links every file of `from` over the same path in `to` and returns how many.
fn link_over(from: &Path, to: &Path) -> std::io::Result<usize> {
    fs::create_dir_all(to)?;
    let mut n = 0;
    for e in fs::read_dir(from)? {
        let (src, dst) = { let e = e?; (e.path(), to.join(e.file_name())) };
        if src.is_dir() {
            n += link_over(&src, &dst)?;
            continue;
        }
        if dst.symlink_metadata().is_ok() {
            fs::remove_file(&dst)?;
        }
        std::os::unix::fs::symlink(&src, &dst)?;
        n += 1;
    }
    Ok(n)
}

/// Our own Mesa build for Adreno (os-builder/arm64/build-mesa.sh) takes the place of the
/// distribution's one, which serves every other GPU. The root is an overlay: nothing is lost.
fn use_board_mesa() {
    let own = Path::new("/usr/lib/favoros/mesa-adreno");
    if !own.is_dir() || !favor_config::arch::has_adreno(Path::new("/sys/bus/platform/devices")) {
        return;
    }
    match link_over(own, Path::new("/usr/lib/aarch64-linux-gnu")) {
        Ok(n) => println!("[favor-init] Mesa для Adreno подключена ({n} файлов)"),
        Err(e) => eprintln!("[favor-init] Mesa для Adreno: {e}"),
    }
}

/// Settings that hold on one device of the common image: `from/COMPATIBLE` is laid out as the root.
fn use_board_settings(from: &Path, to: &Path, compatible: &[u8]) {
    for name in compatible.split(|b| *b == 0).filter_map(|n| std::str::from_utf8(n).ok()) {
        let own = from.join(name);
        if name.is_empty() || name.contains('/') || name.starts_with('.') || !own.is_dir() {
            continue;
        }
        match link_over(&own, to) {
            Ok(n) => println!("[favor-init] Settings of {name}: {n} files"),
            Err(e) => eprintln!("[favor-init] Settings of {name}: {e}"),
        }
    }
}

/// Starts systemd-udevd (from udevadm) so libinput and others see initialised devices with
/// ID_INPUT_* properties and hwdb quirks; mdev keeps handling /dev for early boot.
fn start_udevd() {
    let udevd = "/usr/lib/systemd/systemd-udevd";
    if !Path::new(udevd).exists() {
        return;
    }
    let _ = fs::create_dir_all("/run/udev");
    let _ = Command::new(udevd).arg("--daemon").status();
    let _ = Command::new("/usr/bin/udevadm").args(["trigger", "--action=add", "--type=subsystems"]).status();
    let _ = Command::new("/usr/bin/udevadm").args(["trigger", "--action=add", "--type=devices"]).status();
    let _ = Command::new("/usr/bin/udevadm").args(["settle", "--timeout=8"]).status();
    println!("[favor-init] udevd запущен");
}

#[cfg(test)]
mod old_stage1_tests {
    use super::*;

    #[test]
    fn drivers_are_found_where_the_old_stage_put_them() {
        let root = std::env::temp_dir().join(format!("favor-stage1-{}", std::process::id()));
        let _ = fs::remove_dir_all(&root);
        let file = |p: &str| {
            fs::create_dir_all(root.join(p).parent().unwrap()).unwrap();
            fs::write(root.join(p), "x").unwrap();
        };
        // The common image alone, as on a PC and with a new first stage.
        file("lib/modules/7.4/modules.dep");
        file("lib/firmware/qca/a.bin");
        file("usr/lib/libc.so");
        assert!(drivers_left_aside(&root, "7.4").is_empty());
        // The old first stage has been here.
        file("usr/lib/modules/7.3/modules.dep");
        file("usr/lib/firmware/novatek/ts.bin");
        let found = drivers_left_aside(&root, "7.3");
        assert_eq!(found[0], (root.join("usr/lib/modules/7.3"), root.join("lib/modules/7.3")));
        assert_eq!(found[1], (root.join("usr/lib/firmware"), root.join("lib/firmware")));
        // The small image: one folder under two names.
        fs::remove_dir_all(root.join("lib")).unwrap();
        std::os::unix::fs::symlink("usr/lib", root.join("lib")).unwrap();
        assert!(drivers_left_aside(&root, "7.3").is_empty());
        let _ = fs::remove_dir_all(&root);
    }
}

#[cfg(test)]
mod device_link_tests {
    use super::*;

    #[test]
    fn old_firewall_rules_get_the_port_once() {
        let mut cfg = FirewallConfig::default();
        cfg.rules.retain(|r| r.managed_service.as_deref() != Some("favor-link"));
        let mut link = favor_config::link::LinkConfig { port: 40000, ..Default::default() };
        assert!(add_device_link_rule(&mut cfg, &link));
        let rule = |c: &FirewallConfig| c.rules.iter().find(|r| r.managed_service.as_deref() == Some("favor-link")).map(|r| (r.port.clone(), r.enabled));
        assert_eq!(rule(&cfg), Some(("40000".into(), true)));
        // Closed by the person since then: stays closed.
        cfg.sync_device_link(40000, false);
        link.enabled = true;
        assert!(!add_device_link_rule(&mut cfg, &link));
        assert_eq!(rule(&cfg), Some(("40000".into(), false)));
    }
}

#[cfg(test)]
mod live_media_tests {
    #[test]
    fn only_an_ext4_superblock_with_the_error_bit_is_checked() {
        let mut sb = [0u8; 0x40];
        assert!(!super::ext4_marked_with_errors(&sb));
        sb[0x38] = 0x53;
        sb[0x39] = 0xEF;
        sb[0x3A] = 0x1; // clean
        assert!(!super::ext4_marked_with_errors(&sb));
        sb[0x3A] = 0x3; // clean with errors
        assert!(super::ext4_marked_with_errors(&sb));
        sb[0x38] = 0; // not ext4
        assert!(!super::ext4_marked_with_errors(&sb));
    }

    use super::*;

    #[test]
    fn iso_on_an_internal_drive_waits_for_the_stick() {
        assert!(!internal_iso_ok(false, 0));
        assert!(!internal_iso_ok(false, INTERNAL_ISO_AFTER - 1));
        assert!(internal_iso_ok(false, INTERNAL_ISO_AFTER));
        // The boot loader named the file: no waiting.
        assert!(internal_iso_ok(true, 0));
    }
}

#[cfg(test)]
mod swap_tests {
    use super::*;

    #[test]
    fn a_phone_names_the_partition_of_its_system() {
        assert_eq!(phone_partition("quiet favoros.installed=name:userdata panic=30").as_deref(), Some("userdata"));
        for other in ["", "favoros.installed=auto", "favoros.installed=/dev/md0", "favoros.installed=name:"] {
            assert_eq!(phone_partition(other), None, "{other}");
        }
    }

    #[test]
    fn trial_start() {
        let t = |s: &str| trial_spec(s);
        assert_eq!(t("quiet favoros.trial=linux_data:/irina/favoros panic=15"), Some(("linux_data".into(), "irina/favoros".into())));
        for bad in ["", "favoros.trial=linux_data", "favoros.trial=:/a", "favoros.trial=x:/", "favoros.trial=x:/a/../b"] {
            assert_eq!(t(bad), None, "{bad}");
        }
        let ufs = Path::new("/sys/devices/platform/soc@0/1d84000.ufs/host0/target0:0:0/0:0:0:0/block/sda/sda5");
        assert!(is_internal_disk("sda5", ufs));
        assert!(!is_internal_disk("sdg1", Path::new("/sys/devices/platform/soc@0/a600000.usb/xhci/usb1/1-1/host1/block/sdg/sdg1")));
        assert!(!is_internal_disk("loop0", Path::new("/sys/devices/virtual/block/loop0")));
    }

    #[test]
    fn board_mesa_replaces_the_distribution_one() {
        let d = std::env::temp_dir().join(format!("favor-mesa-{}", std::process::id()));
        let (own, lib, dev) = (d.join("own"), d.join("lib"), d.join("dev"));
        fs::create_dir_all(own.join("gbm")).unwrap();
        fs::create_dir_all(&lib).unwrap();
        fs::write(own.join("libgbm.so.1"), "new").unwrap();
        fs::write(own.join("gbm/dri_gbm.so"), "new").unwrap();
        fs::write(lib.join("libgbm.so.1"), "old").unwrap();
        fs::write(lib.join("libc.so.6"), "libc").unwrap();
        assert_eq!(link_over(&own, &lib).unwrap(), 2);
        assert_eq!(link_over(&own, &lib).unwrap(), 2);
        assert_eq!(fs::read_to_string(lib.join("libgbm.so.1")).unwrap(), "new");
        assert_eq!(fs::read_to_string(lib.join("gbm/dri_gbm.so")).unwrap(), "new");
        assert_eq!(fs::read_to_string(lib.join("libc.so.6")).unwrap(), "libc");
        fs::create_dir_all(dev.join("3d00000.gpu/of_node")).unwrap();
        fs::write(dev.join("3d00000.gpu/of_node/compatible"), b"arm,mali\0").unwrap();
        assert!(!favor_config::arch::has_adreno(&dev));
        fs::write(dev.join("3d00000.gpu/of_node/compatible"), b"qcom,adreno-44050001\0qcom,adreno\0").unwrap();
        assert!(favor_config::arch::has_adreno(&dev));
        fs::remove_dir_all(d).unwrap();
    }

    #[test]
    fn settings_of_one_board_stay_on_it() {
        let d = std::env::temp_dir().join(format!("favor-board-{}", std::process::id()));
        let (from, to) = (d.join("board"), d.join("root"));
        fs::create_dir_all(from.join("lenovo,tb321fu/usr/share/x")).unwrap();
        fs::write(from.join("lenovo,tb321fu/usr/share/x/sound.conf"), "own").unwrap();
        fs::create_dir_all(&to).unwrap();
        use_board_settings(&from, &to, b"xiaomi,cupid\0qcom,sm8450\0..\0");
        assert!(!to.join("usr").exists());
        use_board_settings(&from, &to, b"lenovo,tb321fu\0qcom,sm8650\0");
        assert_eq!(fs::read_to_string(to.join("usr/share/x/sound.conf")).unwrap(), "own");
        fs::remove_dir_all(d).unwrap();
    }

    #[test]
    fn swap_header_is_valid() {
        let p = std::env::temp_dir().join(format!("favor-swap-{}", std::process::id()));
        let f = OpenOptions::new().create(true).write(true).truncate(true).open(&p).unwrap();
        f.set_len(1 << 20).unwrap();
        write_swap_header(&p, 1 << 20).unwrap();
        let b = fs::read(&p).unwrap();
        assert_eq!(&b[4086..4096], b"SWAPSPACE2");
        assert_eq!(u32::from_le_bytes(b[1024..1028].try_into().unwrap()), 1);
        assert_eq!(u32::from_le_bytes(b[1028..1032].try_into().unwrap()), 255);
        if std::env::var_os("KEEP_SWAP_TEST").is_none() {
            let _ = fs::remove_file(&p);
        }
    }
}

#[cfg(test)]
mod legacy_tests {
    use super::*;

    #[test]
    fn legacy_names_and_cmdline() {
        assert_eq!(legacy_name("wili.toml").as_deref(), Some("favor.toml"));
        assert_eq!(legacy_name("winos-install.toml").as_deref(), Some("favor-install.toml"));
        assert_eq!(legacy_name("winos-rootfs.sqsh.prev").as_deref(), Some("favor-rootfs.sqsh.prev"));
        assert_eq!(legacy_name(".wili-layout.toml").as_deref(), Some(".favor-layout.toml"));
        assert_eq!(legacy_name("wili").as_deref(), Some("favor"));
        assert_eq!(legacy_name("winos").as_deref(), Some("favoros"));
        assert_eq!(legacy_name("wili-os.fish").as_deref(), Some("favoros.fish"));
        assert_eq!(legacy_name("wilight.png"), None);
        assert_eq!(legacy_name("shortcuts.conf"), None);
        assert_eq!(legacy_cmdline("quiet winos.installed=/dev/md0 winos.live=1 root=x"), "quiet favoros.installed=/dev/md0 favoros.live=1 root=x");
    }
}

/// The desktop user (`user`, uid 1000): third-party programs run as this account, not root.
mod user_session {
    use std::fs;
    use std::ffi::CString;
    use std::os::unix::fs::PermissionsExt;
    use std::os::unix::process::CommandExt;
    use std::path::Path;
    use std::process::{Command, Stdio};

    #[derive(Clone, Copy)]
    pub struct User {
        pub uid: u32,
        pub gid: u32,
    }

    fn chown(p: &Path, uid: u32, gid: u32) {
        let _ = std::os::unix::fs::lchown(p, Some(uid), Some(gid));
    }

    fn chown_tree(p: &Path, uid: u32, gid: u32, depth: u32) {
        chown(p, uid, gid);
        if depth == 0 {
            return;
        }
        let Ok(meta) = fs::symlink_metadata(p) else { return };
        if meta.is_dir() {
            for e in fs::read_dir(p).into_iter().flatten().flatten() {
                chown_tree(&e.path(), uid, gid, depth - 1);
            }
        }
    }

    /// C:\ to the session's person, leaving C:\Users\<someone else> alone (Public is shared).
    fn chown_drive_c(drive_c: &Path, own_home: &Path, uid: u32, gid: u32) {
        chown(drive_c, uid, gid);
        for e in fs::read_dir(drive_c).into_iter().flatten().flatten() {
            let p = e.path();
            if !e.file_name().eq_ignore_ascii_case("Users") {
                chown_tree(&p, uid, gid, 63);
                continue;
            }
            chown(&p, uid, gid);
            for u in fs::read_dir(&p).into_iter().flatten().flatten() {
                let up = u.path();
                let mine = fs::canonicalize(&up).map(|c| c == own_home).unwrap_or(false);
                let public = u.file_name().eq_ignore_ascii_case("Public");
                // Plain files and links in C:\Users (desktop.ini …) belong to everyone.
                let is_dir = fs::symlink_metadata(&up).map(|m| m.is_dir()).unwrap_or(false);
                if mine || public || !is_dir {
                    chown_tree(&up, uid, gid, 62);
                }
            }
        }
    }

    /// passwd entry → home = the session home; /run/user/<uid>; home owned by the user.
    pub fn prepare(env: &[(String, String)]) -> Option<User> {
        let home = env.iter().find(|(k, _)| k == "HOME").map(|(_, v)| v.clone())?;
        if home == "/root" {
            return None;
        }
        let pw = fs::read_to_string("/etc/passwd").ok()?;
        // The session's account (the installer's uid 1000 or a person added in Settings).
        let (login, ..) = favor_config::session_account()?;
        let line = pw.lines().find(|l| l.split(':').next() == Some(login.as_str()))?.to_string();
        let f: Vec<&str> = line.split(':').collect();
        let (uid, gid): (u32, u32) = (f.get(2)?.parse().ok()?, f.get(3)?.parse().ok()?);
        if f.get(5) != Some(&home.as_str()) {
            let mut nf: Vec<String> = f.iter().map(|x| x.to_string()).collect();
            nf[5] = home.clone();
            let _ = fs::write("/etc/passwd", pw.replace(&line, &nf.join(":")));
        }
        let rt = format!("/run/user/{uid}");
        let _ = fs::create_dir_all(&rt);
        chown(Path::new(&rt), uid, gid);
        let _ = fs::set_permissions(&rt, fs::Permissions::from_mode(0o700));
        let h = Path::new(&home);
        // Whole home once; afterwards the folders programs create their files in.
        let mark = h.join(".favoros-owner");
        if fs::read_to_string(&mark).ok().as_deref() != Some(&uid.to_string()) {
            chown_tree(h, uid, gid, 64);
            let _ = fs::write(&mark, uid.to_string());
        }
        chown_tree(h, uid, gid, 1);
        for d in [".config", ".local", ".local/share", ".local/state", ".cache"] {
            let p = h.join(d);
            let _ = fs::create_dir_all(&p);
            chown_tree(&p, uid, gid, 1);
        }
        chown(&mark, uid, gid);
        // Windows programs run as the user too: their prefix, C:\ and the shader cache.
        if let Some(root) = env.iter().find(|(k, _)| k == "FAVOR_ROOT").map(|(_, v)| std::path::PathBuf::from(v)) {
            let sys = favor_sysroot::WinSysroot::new(&root, "User");
            if let Ok(pfx) = sys.ensure_wine_prefix() {
                chown_tree(&pfx, uid, gid, 64);
            }
            let cache = sys.shader_cache_dir();
            let _ = fs::create_dir_all(&cache);
            chown_tree(&cache, uid, gid, 8);
            let drive_c = sys.drive_c();
            let own_home = fs::canonicalize(h).unwrap_or_else(|_| h.to_path_buf());
            // Whole C:\ in the background (files copied in by system apps become the user's) —
            // except the other people's folders in C:\Users, which stay theirs.
            std::thread::spawn(move || {
                // SAFETY: plain nice() on this thread.
                unsafe { libc::nice(15) };
                chown_drive_c(&drive_c, &own_home, uid, gid);
            });
        }
        Some(User { uid, gid })
    }

    pub fn spawn_user_bus(u: &User, env: &[(String, String)]) {
        let path = format!("/run/user/{}/bus", u.uid);
        let _ = fs::remove_file(&path);
        let (uid, gid) = (u.uid, u.gid);
        // The usual session bus, plus root may connect: the system's notification server
        // (favor-notifyd) answers programs here, on the bus they actually use.
        let conf = "/run/favor-user-bus.conf";
        let _ = fs::write(
            conf,
            "<!DOCTYPE busconfig PUBLIC \"-//freedesktop//DTD D-Bus Bus Configuration 1.0//EN\"\n              \"http://www.freedesktop.org/standards/dbus/1.0/busconfig.dtd\">\n\
             <busconfig>\n  <include>/usr/share/dbus-1/session.conf</include>\n  \
             <policy context=\"default\">\n    <allow user=\"root\"/>\n  </policy>\n</busconfig>\n",
        );
        let mut c = Command::new("/usr/bin/dbus-daemon");
        let args: Vec<String> = if Path::new(conf).exists() && Path::new("/usr/share/dbus-1/session.conf").exists() {
            vec![format!("--config-file={conf}"), "--nofork".into(), format!("--address=unix:path={path}")]
        } else {
            vec!["--session".into(), "--nofork".into(), format!("--address=unix:path={path}")]
        };
        // Services the bus starts on demand (xdg-desktop-portal opening links and files for
        // Flatpak apps, …) inherit this environment: without the display, the desktop name and
        // the Flatpak data dirs they could not find or show the default browser.
        let keep = [
            "LANG", "LANGUAGE", "PATH", "XDG_DATA_DIRS", "FAVOR_ROOT", "XDG_CURRENT_DESKTOP", "GNOME_DESKTOP_SESSION_ID",
            "XDG_SESSION_DESKTOP", "XDG_SESSION_TYPE", "XCURSOR_THEME", "XCURSOR_SIZE",
            "GIO_EXTRA_MODULES", "SSL_CERT_FILE", "FLATPAK_USER_DIR", "FONTCONFIG_FILE",
        ];
        let home = env.iter().find(|(k, _)| k == "HOME").map(|(_, v)| v.clone()).unwrap_or_default();
        let login = favor_config::session_account().map(|a| a.0).unwrap_or_else(|| "user".into());
        c.env_clear()
            .envs(env.iter().filter(|(k, _)| keep.contains(&k.as_str())).map(|(a, b)| (a, b)))
            .env("HOME", &home)
            .env("USER", &login)
            .env("WAYLAND_DISPLAY", "wayland-0")
            // The session's sound/video server (screen-cast streams go through it too).
            .env("PIPEWIRE_REMOTE", "/run/user/0/pipewire-0")
            .env("PULSE_SERVER", "unix:/run/user/0/pulse/native")
            .env("DBUS_SESSION_BUS_ADDRESS", format!("unix:path={path}"));
        // XWayland starts on demand at :0.
        c.env("DISPLAY", ":0");
        // What the bus starts runs programs too (a download opened from a browser goes through
        // favor-portal here): without the device groups they get no graphics card.
        let groups = helper_groups(gid, &login);
        c.args(&args)
            .env("XDG_RUNTIME_DIR", format!("/run/user/{uid}"))
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null());
        // SAFETY: only setsid/setgroups/setgid/setuid between fork and exec.
        unsafe {
            c.pre_exec(move || {
                libc::setsid();
                if libc::setgroups(groups.len(), groups.as_ptr()) != 0 || libc::setgid(gid) != 0 || libc::setuid(uid) != 0 {
                    return Err(std::io::Error::last_os_error());
                }
                Ok(())
            });
        }
        if let Ok(mut child) = c.spawn() {
            std::thread::spawn(move || {
                let _ = child.wait();
            });
        }
    }

    /// Collects the user's primary gid plus device groups (video, render, input, audio, kvm) from
    /// `/etc/group` so helpers and any child processes they spawn (browsers, games) can reach
    /// GPU, audio, and input devices.
    fn helper_groups(gid: u32, login: &str) -> Vec<u32> {
        let mut groups = vec![gid];
        if let Ok(raw) = fs::read_to_string("/etc/group") {
            for line in raw.lines() {
                let mut parts = line.split(':');
                let Some(name) = parts.next() else { continue };
                let _ = parts.next();
                let Ok(id) = parts.next().unwrap_or("").parse::<u32>() else { continue };
                let members = parts.next().unwrap_or("");
                let is_member = members.split(',').any(|m| m == login);
                if (is_member || matches!(name, "video" | "render" | "input" | "audio" | "kvm"))
                    && !groups.contains(&id)
                {
                    groups.push(id);
                }
            }
        }
        groups
    }

    pub const LINK_SERVICE: &str = "/usr/bin/favor-linkd";

    /// Runs a session helper as the desktop user (its bus, runtime dir, home), restarting it
    /// if it exits.
    pub fn spawn_supervised(u: &User, program: &'static str, env: &[(String, String)]) {
        spawn_supervised_with(u, program, &[], None, env);
    }

    /// The secret store (Secret Service: logins and tokens of browsers, Electron apps, mail…)
    /// for the desktop user. Its login keyring opens with a key of this machine kept by root
    /// (`system/secrets/<uid>.key`), so it is open in every session, auto-login included, and
    /// programs never ask for a keyring password.
    pub fn spawn_secret_store(u: &User, root: &Path, env: &[(String, String)]) {
        const DAEMON: &str = "/usr/libexec/favoros/oo7-daemon";
        if !Path::new(DAEMON).exists() {
            return;
        }
        let Some(key) = machine_secret(root, u.uid) else {
            eprintln!("[favor-init] secret store: no machine key");
            return;
        };
        spawn_supervised_with(u, DAEMON, &["--login"], Some(key.into_bytes()), env);
    }

    /// Random key of this user on this machine (created once, readable by root only).
    fn machine_secret(root: &Path, uid: u32) -> Option<String> {
        use std::os::unix::fs::{DirBuilderExt, OpenOptionsExt};
        let dir = root.join("system/secrets");
        let _ = fs::DirBuilder::new().recursive(true).mode(0o700).create(&dir);
        let path = dir.join(format!("{uid}.key"));
        if let Ok(k) = fs::read_to_string(&path) {
            let k = k.trim().to_string();
            if k.len() >= 32 {
                return Some(k);
            }
        }
        let mut raw = [0u8; 32];
        fs::File::open("/dev/urandom").and_then(|mut f| std::io::Read::read_exact(&mut f, &mut raw)).ok()?;
        let key: String = raw.iter().map(|b| format!("{b:02x}")).collect();
        let mut f = fs::OpenOptions::new().write(true).create_new(true).mode(0o600).open(&path).ok()?;
        std::io::Write::write_all(&mut f, key.as_bytes()).ok()?;
        Some(key)
    }

    /// `spawn_supervised` with arguments and, optionally, bytes written to the helper's stdin
    /// at every start (then closed).
    fn spawn_supervised_with(
        u: &User,
        program: &'static str,
        args: &'static [&'static str],
        stdin: Option<Vec<u8>>,
        env: &[(String, String)],
    ) {
        let (uid, gid) = (u.uid, u.gid);
        let home = env.iter().find(|(k, _)| k == "HOME").map(|(_, v)| v.clone()).unwrap_or_default();
        let login = favor_config::session_account().map(|a| a.0).unwrap_or_else(|| "user".into());
        let groups = helper_groups(gid, &login);
        let keep: Vec<(String, String)> = env
            .iter()
            .filter(|(k, _)| {
                matches!(
                    k.as_str(),
                    "LANG"
                        | "LANGUAGE"
                        | "XDG_DATA_DIRS"
                        | "PATH"
                        | "FAVOR_ROOT"
                        | "XDG_CURRENT_DESKTOP"
                        | "GNOME_DESKTOP_SESSION_ID"
                        | "XDG_SESSION_DESKTOP"
                        | "XDG_SESSION_TYPE"
                        | "GIO_EXTRA_MODULES"
                        | "SSL_CERT_FILE"
                        | "FONTCONFIG_FILE"
                        | "MOZ_ENABLE_WAYLAND"
                        | "MOZ_GTK_TITLEBAR_DECORATION"
                )
            })
            .cloned()
            .collect();
        super::wait_for_socket(&format!("/run/user/{uid}/bus"));
        let mut wait = 0u64;
        std::thread::spawn(move || loop {
            // Another person's session now: this helper belongs to the previous one.
            if favor_config::session_account().map(|a| a.1) != Some(uid) {
                break;
            }
            let started = std::time::Instant::now();
            let mut c = Command::new(program);
            c.args(args)
                .env_clear()
                .envs(keep.iter().map(|(a, b)| (a, b)))
                .env("HOME", &home)
                .env("USER", &login)
                .env("XDG_RUNTIME_DIR", format!("/run/user/{uid}"))
                .env("DBUS_SESSION_BUS_ADDRESS", format!("unix:path=/run/user/{uid}/bus"))
                .env("WAYLAND_DISPLAY", "wayland-0")
                .env("DISPLAY", ":0")
                .env("PIPEWIRE_REMOTE", "/run/user/0/pipewire-0")
                .env("PULSE_SERVER", "unix:/run/user/0/pulse/native")
                .stdin(if stdin.is_some() { Stdio::piped() } else { Stdio::null() })
                .stdout(Stdio::null())
                .stderr(Stdio::null());
            let g = groups.clone();
            // The secret store locks its keys in memory (never written to swap).
            let memlock = stdin.is_some();
            // SAFETY: only setsid/setrlimit/setgroups/setgid/setuid between fork and exec.
            unsafe {
                c.pre_exec(move || {
                    libc::setsid();
                    if memlock {
                        let lim = libc::rlimit { rlim_cur: 64 << 20, rlim_max: 64 << 20 };
                        libc::setrlimit(libc::RLIMIT_MEMLOCK, &lim);
                    }
                    if libc::setgroups(g.len(), g.as_ptr()) != 0 || libc::setgid(gid) != 0 || libc::setuid(uid) != 0 {
                        return Err(std::io::Error::last_os_error());
                    }
                    Ok(())
                });
            }
            if let Ok(mut child) = c.spawn() {
                if let (Some(bytes), Some(mut pipe)) = (stdin.as_ref(), child.stdin.take()) {
                    let _ = std::io::Write::write_all(&mut pipe, bytes);
                }
                // It holds the port of this computer: the next person's could not listen.
                while program == LINK_SERVICE && matches!(child.try_wait(), Ok(None)) {
                    if favor_config::session_account().map(|a| a.1) != Some(uid) {
                        // SAFETY: our child, not waited for yet, so the number is still its own.
                        unsafe { libc::kill(child.id() as i32, libc::SIGTERM) };
                        break;
                    }
                    std::thread::sleep(std::time::Duration::from_secs(1));
                }
                let _ = child.wait();
            }
            // One that cannot work here (no network, no such hardware) is tried ever more rarely.
            wait = if started.elapsed() < std::time::Duration::from_secs(10) { (wait * 2).clamp(5, 60) } else { 1 };
            std::thread::sleep(std::time::Duration::from_secs(wait));
        });
    }

    /// Primary group of the desktop user (from /etc/passwd), the user id when not listed.
    pub fn session_gid() -> u32 {
        let uid = favor_config::SESSION_UID;
        fs::read_to_string("/etc/passwd")
            .unwrap_or_default()
            .lines()
            .find_map(|l| {
                let f: Vec<&str> = l.split(':').collect();
                (f.len() > 3 && f[2].parse::<u32>().ok() == Some(uid)).then(|| f[3].parse::<u32>().ok()).flatten()
            })
            .unwrap_or(uid)
    }

    /// Waits (≤ 15 s) for sockets and makes them usable by the desktop user: group of that user,
    /// 0660 — not every account on the machine (these servers run as root).
    pub fn open_sockets(sockets: &[&str], dirs: &[&str]) {
        for _ in 0..75 {
            if sockets.iter().all(|s| Path::new(s).exists()) {
                break;
            }
            std::thread::sleep(std::time::Duration::from_millis(200));
        }
        for d in dirs {
            let _ = fs::set_permissions(d, fs::Permissions::from_mode(0o711));
        }
        let gid = session_gid();
        for s in sockets {
            if let Ok(c) = CString::new(*s) {
                unsafe { libc::lchown(c.as_ptr(), 0, gid) };
            }
            let _ = fs::set_permissions(s, fs::Permissions::from_mode(0o660));
        }
    }
}

#[cfg(test)]
mod kvm_tests {
    use super::kvm_module;

    #[test]
    fn module_follows_the_processor() {
        assert_eq!(kvm_module("processor\t: 0\nflags\t\t: fpu vmx sse2\n"), Some("kvm_intel"));
        assert_eq!(kvm_module("flags\t\t: fpu svm\n"), Some("kvm_amd"));
        assert_eq!(kvm_module("vmx flags\t: ept vpid\nflags\t\t: fpu svm_lock\n"), None);
        assert_eq!(kvm_module(""), None);
    }
}

#[cfg(test)]
mod card_tests {
    use super::{lies_on_card, Path};

    #[test]
    fn the_end_of_a_program_is_told() {
        let mut child = std::process::Command::new("sleep").arg("30").spawn().unwrap();
        let mut programs = std::collections::HashMap::from([(child.id(), super::pidfd(child.id()).unwrap())]);
        let short = std::time::Duration::from_millis(50);
        assert!(!super::one_ends(&mut programs, short));
        child.kill().unwrap();
        assert!(super::one_ends(&mut programs, std::time::Duration::from_secs(5)));
        assert!(programs.is_empty() && !super::one_ends(&mut programs, short));
        assert!(super::an_ended_child());
        child.wait().unwrap();
    }

    #[test]
    fn a_memory_card_is_known_by_its_mount() {
        let m = "tmpfs / tmpfs rw 0 0\n/dev/mmcblk0p1 /var/lib/favoros ext4 rw 0 0\n/dev/sda1 /mnt ext4 rw 0 0\n";
        assert!(lies_on_card(m, Path::new("/var/lib/favoros/system")));
        assert!(!lies_on_card(m, Path::new("/mnt/x")));
        assert!(!lies_on_card(m, Path::new("/var")));
    }
}

#[cfg(test)]
mod network_tests {
    use super::default_route_in;

    #[test]
    fn a_way_out_of_the_network_is_seen() {
        let head = "Iface\tDestination\tGateway\tFlags\n";
        assert!(!default_route_in(head));
        assert!(!default_route_in(&format!("{head}wlan0\t0001A8C0\t00000000\t0001\n")));
        assert!(default_route_in(&format!("{head}wlan0\t00000000\t0101A8C0\t0003\n")));
    }
}
