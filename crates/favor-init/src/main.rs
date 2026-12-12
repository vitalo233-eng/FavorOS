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
use std::path::Path;
use std::process::{Command, Stdio};
use favor_fwcore::{apply_firewall_config, FirewallConfig};
use favor_sysroot::WinSysroot;
use favor_volumed::sync_drives;

const BINFMT_PE_RULE: &str = ":FavorOS-PE:M::MZ::/usr/bin/favor-exec:OC\n";
const MS_RDONLY: libc::c_ulong = 1;

fn main() {
    let pid = unsafe { libc::getpid() };
    if pid != 1 {
        eprintln!("[favor-init] Запущен не как PID 1 (текущий PID={pid}). Выход.");
        return;
    }

    // Stage 1: If booting from early initramfs (no /etc/favor-stage2 marker yet),
    // assemble any installed MD RAID arrays (RAID 0/1/5/10), locate either an installed
    // FavorOS volume (/dev/md0 or NVMe/disk with /system/favor-rootfs.sqsh) OR live /dev/vda,
    // mount SquashFS + OverlayFS, and switch_root!
    if !Path::new("/etc/favor-stage2").exists() && !Path::new("/etc/winos-stage2").exists() {
        mount_fs("proc", "/proc", "proc", 0, None);
        mount_fs("sysfs", "/sys", "sysfs", 0, None);
        mount_fs("devtmpfs", "/dev", "devtmpfs", 0, None);

        // Set default homehost before mdadm assembly so homehost arrays assemble cleanly
        let host = "FavorOS-PC";
        unsafe {
            libc::sethostname(host.as_ptr() as *const libc::c_char, host.len());
        }

        if Path::new("/bin/mdev").exists() {
            let _ = Command::new("/bin/mdev").arg("-s").status();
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
                    if try_switch_root_live_media(iso_hint.as_deref()) {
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
                    for gpt_name in ["FavorOS Drive C", "WiLi OS Drive C", "WinOS Drive C"] {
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
                    if try_switch_root_live_media(iso_hint.as_deref()) {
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
fn try_switch_root_live_media(iso_hint: Option<&str>) -> bool {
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
        // Check USB/SATA partitions first (e.g. /dev/sda1 Ventoy exFAT), then whole disks, then NVMe
        (!is_usb_or_sd, !is_part, d.clone())
    });

    for dev in &ventoy_candidates {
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
    Command::new("/usr/bin/favor-splash")
        .arg(mode)
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn()
        .ok()
        .map(|c| c.id())
}

fn run_stage2() {
    power::install();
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
    // Windows games and large programs map many regions (Proton's value).
    let _ = fs::write("/proc/sys/vm/max_map_count", "1048576");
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
    coldplug_hardware_modules();
    start_udevd();

    // 3. Load native FavorOS Ring 0 kernel modules (favor_nt.ko + binfmt_pe.ko)
    let favor_nt_loaded = load_kernel_module("/lib/modules/favoros/favor_nt.ko");
    if favor_nt_loaded || Path::new("/dev/favor_nt").exists() {
        println!("[favor-init] Нативный модуль ядра favor_nt.ko загружен -> /dev/favor_nt (NT Registry + Named Pipes)");
    } else {
        println!("[favor-init] Информация: favor_nt.ko не загружен (будет использован user-space fallback)");
    }

    let binfmt_pe_loaded = load_kernel_module("/lib/modules/favoros/binfmt_pe.ko");
    if binfmt_pe_loaded || Path::new("/sys/module/binfmt_pe").exists() {
        println!("[favor-init] Нативный загрузчик binfmt_pe.ko активен в ядре (MZ + PE\\0\\0 -> /usr/bin/favor-exec)");
    } else if register_binfmt_pe() {
        println!("[favor-init] Формат PE (.exe / MZ) зарегистрирован через binfmt_misc -> /usr/bin/favor-exec");
    } else {
        println!("[favor-init] Предупреждение: не удалось зарегистрировать PE-загрузчик в ядре");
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

    migrate_user_files(favor_root);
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
            } else if let Some(val) = line.strip_prefix("power_profile = ") {
                let prof = val.trim().trim_matches('"');
                let acpi = match prof {
                    "power-saver" => "low-power",
                    "performance" => "performance",
                    _ => "balanced",
                };
                if Path::new("/sys/firmware/acpi/platform_profile").exists() {
                    let _ = fs::write("/sys/firmware/acpi/platform_profile", format!("{acpi}\n"));
                }
            }
        }
    }

    // 6. Initialize unified C:\ drive and synchronize Windows drive letters
    let mut sysroot = WinSysroot::new(favor_root, &installed_user);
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

    if let Ok(drives) = sync_drives(&mut sysroot) {
        println!("[favor-init] Смонтированные диски:");
        for d in drives {
            println!(
                "             {}:\\ \"{}\" ({:?}) -> {}",
                d.letter,
                d.label,
                d.kind,
                d.mount_point.display()
            );
        }
    }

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
    bring_up_network();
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
    init_firewall(favor_root);
    init_remote_services(favor_root);
    init_flatpak_store();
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
    let has_wezterm = Path::new("/usr/bin/wezterm-gui").exists();
    let has_mc = Path::new("/usr/bin/favor-monitor").exists();
    println!(
        "[favor-init] Подсистемы: GPU={} | Audio={} | Firewall(nft)={} | Bash={} | WezTerm={} | TaskManager={} | Win32={} | Flatpak={}",
        if has_gpu { "OK" } else { "--" },
        if has_audio { "OK" } else { "--" },
        if has_nft { "OK" } else { "--" },
        if has_bash { "OK" } else { "--" },
        if has_wezterm { "OK" } else { "--" },
        if has_mc { "OK" } else { "--" },
        if has_win32 { "OK" } else { "--" },
        if has_flatpak { "OK" } else { "--" }
    );

    // 8b. Swap: zram (= RAM, priority 100) + disk swap file (= ½ RAM, priority 10).
    setup_swap(favor_root, cmdline_has("favoros.live=1"));
    drive_layout(favor_root);

    // 9. Graphical session: favor-comp on DRM/KMS (simpledrm included); console otherwise.
    let cmdline = kernel_cmdline().unwrap_or_default();
    let nogui = cmdline.contains("favoros.nogui");
    if has_gpu && !nogui && Path::new("/usr/bin/favor-comp").exists() {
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
        cmd.env("GIO_EXTRA_MODULES", "/usr/lib/x86_64-linux-gnu/gio/modules");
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
    if !mount_fs(dev, probe, "ext4", MS_RDONLY, Some("noload")) {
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
        // Disk swap file only on the installed system (drive C: is on a real disk).
        if !live {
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
            let now = zombie_children_of_init();
            for pid in &now {
                if seen.contains(pid) {
                    unsafe { libc::waitpid(*pid, std::ptr::null_mut(), libc::WNOHANG) };
                }
            }
            seen = now;
        }
    });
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
    let Some(pos_s0) = cmdline.rfind("console=ttyS0") else {
        return;
    };
    let pos_tty0 = cmdline.rfind("console=tty0");
    // Only spawn a secondary ttyS0 shell when tty0 owns /dev/console (comes after ttyS0)
    if !matches!(pos_tty0, Some(p0) if p0 > pos_s0) {
        return;
    }
    if !Path::new("/dev/ttyS0").exists() {
        return;
    }
    // Laptops expose /dev/ttyS0 without a real UART behind it (type 0 = PORT_UNKNOWN).
    let uart_type = fs::read_to_string("/sys/class/tty/ttyS0/type").unwrap_or_default();
    if uart_type.trim() == "0" {
        return;
    }
    let mut backoff_ms: u64 = 200;
    std::thread::spawn(move || loop {
        let Ok(tty) = OpenOptions::new().read(true).write(true).open("/dev/ttyS0") else {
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
            "/dev/ttyS0",
            "\n[favor-init] FavorOS serial console ready (/dev/ttyS0).\n",
        );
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
            .env("GIO_EXTRA_MODULES", "/usr/lib/x86_64-linux-gnu/gio/modules")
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
        let ok = cmd
            .args([
                "--user",
                "remote-add",
                "--if-not-exists",
                "flathub",
                "/etc/favoros/flathub.flatpakrepo",
            ])
            .env("FLATPAK_USER_DIR", "/var/lib/favoros/flatpak")
            .env("SSL_CERT_FILE", "/etc/ssl/certs/ca-certificates.crt")
            .env("GIO_EXTRA_MODULES", "/usr/lib/x86_64-linux-gnu/gio/modules")
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .status()
            .map(|s| s.success())
            .unwrap_or(false);
        if ok {
            println!("[favor-init] Магазин Flatpak: репозиторий Flathub активирован (/var/lib/favoros/flatpak)");
        }
    }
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
            let devices = favor_config::Settings::load(&root).devices;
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
            let snap = favor_sys::usb_mode::ProcSnapshot::capture();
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

fn spawn_cache_reaper(favor_root: &Path) {
    let root = favor_root.to_path_buf();
    std::thread::spawn(move || {
        const BIG_KB: u64 = 50 * 1024;
        let mut big: std::collections::HashMap<u32, u64> = std::collections::HashMap::new();
        let mut pressure_set: Option<bool> = None;
        loop {
            std::thread::sleep(std::time::Duration::from_secs(3));
            let keep = favor_config::Settings::load(&root).memory.keep_file_cache;
            if pressure_set != Some(keep) {
                let _ = fs::write("/proc/sys/vm/vfs_cache_pressure", if keep { "100" } else { "200" });
                pressure_set = Some(keep);
            }
            // Processes above 50 MB now.
            let mut now: std::collections::HashMap<u32, u64> = std::collections::HashMap::new();
            if let Ok(rd) = fs::read_dir("/proc") {
                for e in rd.flatten() {
                    let Some(pid) = e.file_name().to_str().and_then(|s| s.parse::<u32>().ok()) else { continue };
                    let rss = fs::read_to_string(e.path().join("status"))
                        .ok()
                        .and_then(|st| {
                            st.lines()
                                .find_map(|l| l.strip_prefix("VmRSS:"))
                                .and_then(|v| v.split_whitespace().next()?.parse::<u64>().ok())
                        })
                        .unwrap_or(0);
                    if rss >= BIG_KB {
                        now.insert(pid, rss);
                    }
                }
            }
            // Gone, or a zombie waiting to be reaped (its /proc entry is still there).
            let gone = |pid: &u32| {
                fs::read_to_string(format!("/proc/{pid}/status"))
                    .map(|st| st.lines().any(|l| l.starts_with("State:") && l.contains('Z')))
                    .unwrap_or(true)
            };
            let exited = big.keys().any(|pid| !now.contains_key(pid) && gone(pid));
            big = now;
            if exited && !keep {
                // Let the program's helpers finish too, then drop clean page cache, dentries and
                // inodes (dirty data is written first; nothing is lost).
                std::thread::sleep(std::time::Duration::from_secs(3));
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

fn spawn_time_sync(favor_root: &Path) {
    let root = favor_root.to_path_buf();
    std::thread::spawn(move || {
        let mut retry = 10u64;
        let mut zone_done = false;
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
            std::thread::sleep(std::time::Duration::from_secs(wait));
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
                .args(["-p", "PDF", "-E", "-v", "cups-pdf:/", "-D", "Печать в PDF", "-P"])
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

fn bring_up_network() {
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
        let _ = fs::create_dir_all("/var/lib/bluetooth");
        let _ = Command::new("/usr/bin/dbus-daemon")
            .args(["--system", "--fork"])
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .status();
        if Path::new("/usr/sbin/bluetoothd").is_file() {
            let _ = Command::new("/usr/sbin/bluetoothd")
                .stdout(Stdio::null())
                .stderr(Stdio::null())
                .spawn();
            println!("[favor-init] Bluetooth стек запущен (dbus-daemon + bluetoothd)");
        }
    }

    let ip_bin = Path::new("/bin/ip");
    if !ip_bin.exists() {
        return;
    }
    let _ = Command::new(ip_bin).args(["link", "set", "lo", "up"]).status();

    let Ok(ifaces) = fs::read_dir("/sys/class/net") else {
        return;
    };
    for entry in ifaces.flatten() {
        let iface = entry.file_name().to_string_lossy().into_owned();
        if iface == "lo" {
            continue;
        }
        let is_wifi = entry.path().join("wireless").is_dir() || entry.path().join("phy80211").exists();
        let _ = Command::new(ip_bin).args(["link", "set", &iface, "up"]).status();

        if is_wifi {
            println!("[favor-init] Wi-Fi интерфейс обнаружен: {iface}");
            let wpa_conf = Path::new("/var/lib/favoros/wpa_supplicant.conf");
            if wpa_conf.is_file() && Path::new("/usr/sbin/wpa_supplicant").is_file() {
                let _ = Command::new("/usr/sbin/wpa_supplicant")
                    .args(["-B", "-i", &iface, "-c", "/var/lib/favoros/wpa_supplicant.conf"])
                    .stdout(Stdio::null())
                    .stderr(Stdio::null())
                    .status();
                favor_sys::netconfig::start_dhcp(&iface);
                println!("[favor-init] Wi-Fi автоподключение запущено ({iface})");
            }
        } else if let Some(net) = manual_wired() {
            // Settings → Network → wired: static address instead of DHCP.
            let (addr, gw) = (net.wired_address.trim().to_string(), net.wired_gateway.trim().to_string());
            let cidr = if addr.contains('/') { addr } else { format!("{addr}/24") };
            let _ = Command::new(ip_bin).args(["addr", "add", &cidr, "dev", &iface]).status();
            if !gw.is_empty() {
                let _ = Command::new(ip_bin).args(["route", "replace", "default", "via", &gw, "dev", &iface]).status();
            }
            println!("[favor-init] Сеть: {iface} — статический адрес {cidr}");
        } else if favor_sys::netconfig::dhcp_available() {
            favor_sys::netconfig::start_dhcp(&iface);
            println!("[favor-init] Сеть: интерфейс {iface} поднят (DHCP)");
        }
    }
}

fn init_firewall(favor_root: &Path) {
    let cfg = FirewallConfig::load(favor_root);
    match apply_firewall_config(favor_root, &cfg) {
        Ok(res) => {
            println!("[favor-init] Брандмауэр: {}", res.message);
        }
        Err(err) => {
            println!("[favor-init] Предупреждение брандмауэра: {err}");
        }
    }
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
        if let Ok(status) = cmd.stdout(Stdio::null()).stderr(Stdio::null()).status() {
            if status.success() {
                println!("[favor-init] SSH-сервер (Dropbear) запущен на порту {ssh_port}");
            }
        }
    }

    if rdp_enabled && Path::new("/usr/sbin/xrdp").is_file() {
        let sec_layer = if rdp_require_tls { "tls" } else { "negotiate" };
        let has_pw = !rdp_password.is_empty();
        let autorun = if has_pw { "" } else { "FavorOS" };
        let pw_mode = if has_pw { "ask" } else { "" };
        let ini = format!(
            "[Globals]\n\
             ini_version=1\n\
             fork=true\n\
             port={rdp_port}\n\
             tcp_nodelay=true\n\
             tcp_keepalive=true\n\
             security_layer={sec_layer}\n\
             crypt_level=high\n\
             certificate=/etc/xrdp/cert.pem\n\
             key_file=/etc/xrdp/key.pem\n\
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
        ("WEZTERM_CONFIG_FILE".into(), "/etc/wezterm/wezterm.lua".into()),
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
        ("GIO_EXTRA_MODULES".into(), "/usr/lib/x86_64-linux-gnu/gio/modules".into()),
        // Last: console programs installed into distro boxes (favor-box exports them there).
        ("PATH".into(), "/opt/favoros/runtime/bin:/usr/sbin:/usr/bin:/sbin:/bin:/var/lib/favoros/boxes/bin".into()),
        ("FONTCONFIG_FILE".into(), "/etc/fonts/fonts.conf".into()),
        ("XDG_DATA_DIRS".into(), "/var/lib/favoros/flatpak/exports/share:/usr/local/share:/usr/share".into()),
        // Native Wayland first (X11 only as the fallback): Qt, Electron, Firefox.
        ("QT_QPA_PLATFORM".into(), "wayland;xcb".into()),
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
    if !Path::new(program).exists() {
        return;
    }
    let env = env.to_vec();
    std::thread::spawn(move || loop {
        let started = std::time::Instant::now();
        if let Some(mut child) = spawn_session_client(&env, program, &[]) {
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
            spawn_session_reaped(&env, seatd, &["-g", "root"]);
            std::thread::sleep(std::time::Duration::from_millis(300));
        }
        if Path::new("/usr/bin/dbus-daemon").exists() {
            let _ = fs::remove_file("/run/user/0/bus");
            spawn_session_reaped(&env, "/usr/bin/dbus-daemon", &["--session", "--nofork", "--address=unix:path=/run/user/0/bus"]);
            // The desktop user's own session bus (programs started as the user).
            if let Some(u) = &user {
                user_session::spawn_user_bus(u, &env);
                // System tray (StatusNotifierWatcher) on the user's bus, before programs start.
                if Path::new("/usr/bin/favor-tray").exists() {
                    user_session::spawn_supervised(u, "/usr/bin/favor-tray", &env);
                }
            }
            // Menu entries of distro boxes: refresh (e.g. to the run-as-user form).
            if Path::new("/usr/bin/favor-box").exists() {
                spawn_session_reaped(&env, "/usr/bin/favor-box", &["sync"]);
            }
        }
        // Portal backend early: it also writes the GTK theme (title-bar buttons, colours) to
        // ~/.config before the first GTK/Flatpak app starts.
        if Path::new("/usr/bin/favor-portal").exists() {
            spawn_session_reaped(&env, "/usr/bin/favor-portal", &[]);
        }
        // Sound: PipeWire graph, WirePlumber (devices, volume), Pulse socket for apps/Flatpaks.
        if Path::new("/usr/bin/pipewire").exists() {
            std::thread::sleep(std::time::Duration::from_millis(200)); // session bus up first
            spawn_audio_daemon(&env, "/usr/bin/pipewire");
            std::thread::sleep(std::time::Duration::from_millis(300));
            spawn_audio_daemon(&env, "/usr/bin/wireplumber");
            spawn_audio_daemon(&env, "/usr/bin/pipewire-pulse");
            // Sound for the user's programs: open the PipeWire / Pulse sockets once they exist.
            std::thread::spawn(|| user_session::open_sockets(&["/run/user/0/pipewire-0", "/run/user/0/pulse/native"], &["/run/user/0/pulse"]));
        }
        let mut crashes = 0u32;
        loop {
            let started = std::time::Instant::now();
            let live_installer = live && Path::new("/usr/bin/favor-install").exists();
            let mut cmd = Command::new("/usr/bin/favor-comp");
            if live_installer {
                cmd.args(["--installer", "--exec", "/usr/bin/favor-install"]);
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
                std::thread::sleep(std::time::Duration::from_secs(2));
            }
            // Only real crashes count: «Выйти» (exit 0) or a stop by signal just restarts.
            if crashed && started.elapsed() < std::time::Duration::from_secs(60) {
                crashes += 1;
            } else {
                crashes = 0;
            }
            session_log(&format!("favor-comp завершился (падений подряд: {crashes})"));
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
                    if Path::new("/usr/bin/favor-tray").exists() {
                        user_session::spawn_supervised(u, "/usr/bin/favor-tray", &env);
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
                    "\x1b[?25h\x1b[2J\x1b[H[favor-init] Графическая сессия не запускается. \
                     Журнал: /var/log/favor-comp.log, /var/log/favor-session.log\n",
                );
                return;
            }
            std::thread::sleep(std::time::Duration::from_secs(1));
        }
    });
}

fn mount_fs(
    source: &str,
    target: &str,
    fstype: &str,
    flags: libc::c_ulong,
    data: Option<&str>,
) -> bool {
    let _ = fs::create_dir_all(target);
    let Ok(c_src) = CString::new(source) else { return false };
    let Ok(c_tgt) = CString::new(target) else { return false };
    let Ok(c_fs) = CString::new(fstype) else { return false };
    let c_data = data.and_then(|d| CString::new(d).ok());

    let rc = unsafe {
        libc::mount(
            c_src.as_ptr(),
            c_tgt.as_ptr(),
            c_fs.as_ptr(),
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
            drive_c.join("Windows/System32/zlib1.dll"),
        ),
        (
            "/usr/i686-w64-mingw32/lib/zlib1.dll",
            drive_c.join("Windows/SysWOW64/zlib1.dll"),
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
            std::thread::sleep(Duration::from_millis(100));
        });
    }

    fn shutdown(cmd: libc::c_int) -> ! {
        let what = match cmd {
            libc::RB_POWER_OFF => "Выключение",
            libc::RB_HALT_SYSTEM => "Остановка",
            _ => "Перезагрузка",
        };
        println!("[favor-init] {what}: завершение процессов...");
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
            libc::sync();
        }
        unmount_all();
        unsafe {
            libc::sync();
        }
        println!("[favor-init] {what}.");
        unsafe {
            libc::reboot(cmd);
        }
        // reboot() only returns on failure.
        loop {
            std::thread::sleep(Duration::from_secs(60));
        }
    }

    fn pids_named(name: &str) -> Vec<u32> {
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
mod swap_tests {
    use super::*;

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
    use std::os::unix::fs::PermissionsExt;
    use std::os::unix::process::CommandExt;
    use std::path::Path;
    use std::process::{Command, Stdio};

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
            "LANG", "LANGUAGE", "PATH", "XDG_DATA_DIRS", "FAVOR_ROOT", "XDG_CURRENT_DESKTOP",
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
        c.args(&args)
            .env("XDG_RUNTIME_DIR", format!("/run/user/{uid}"))
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null());
        // SAFETY: only setsid/setgroups/setgid/setuid between fork and exec.
        unsafe {
            c.pre_exec(move || {
                libc::setsid();
                let g = [gid];
                if libc::setgroups(1, g.as_ptr()) != 0 || libc::setgid(gid) != 0 || libc::setuid(uid) != 0 {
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

    /// Runs a session helper as the desktop user (its bus, runtime dir, home), restarting it
    /// if it exits.
    pub fn spawn_supervised(u: &User, program: &'static str, env: &[(String, String)]) {
        let (uid, gid) = (u.uid, u.gid);
        let home = env.iter().find(|(k, _)| k == "HOME").map(|(_, v)| v.clone()).unwrap_or_default();
        let login = favor_config::session_account().map(|a| a.0).unwrap_or_else(|| "user".into());
        let keep: Vec<(String, String)> = env
            .iter()
            .filter(|(k, _)| matches!(k.as_str(), "LANG" | "LANGUAGE" | "XDG_DATA_DIRS" | "PATH" | "FAVOR_ROOT"))
            .cloned()
            .collect();
        std::thread::sleep(std::time::Duration::from_millis(400)); // user bus up first
        std::thread::spawn(move || loop {
            // Another person's session now: this helper belongs to the previous one.
            if favor_config::session_account().map(|a| a.1) != Some(uid) {
                break;
            }
            let started = std::time::Instant::now();
            let mut c = Command::new(program);
            c.env_clear()
                .envs(keep.iter().map(|(a, b)| (a, b)))
                .env("HOME", &home)
                .env("USER", &login)
                .env("XDG_RUNTIME_DIR", format!("/run/user/{uid}"))
                .env("DBUS_SESSION_BUS_ADDRESS", format!("unix:path=/run/user/{uid}/bus"))
                .stdin(Stdio::null())
                .stdout(Stdio::null())
                .stderr(Stdio::null());
            // SAFETY: only setsid/setgroups/setgid/setuid between fork and exec.
            unsafe {
                c.pre_exec(move || {
                    libc::setsid();
                    let g = [gid];
                    if libc::setgroups(1, g.as_ptr()) != 0 || libc::setgid(gid) != 0 || libc::setuid(uid) != 0 {
                        return Err(std::io::Error::last_os_error());
                    }
                    Ok(())
                });
            }
            if let Ok(mut child) = c.spawn() {
                let _ = child.wait();
            }
            let wait = if started.elapsed() < std::time::Duration::from_secs(10) { 5 } else { 1 };
            std::thread::sleep(std::time::Duration::from_secs(wait));
        });
    }

    /// Waits (≤ 15 s) for sockets and makes them usable by the desktop user.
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
        for s in sockets {
            let _ = fs::set_permissions(s, fs::Permissions::from_mode(0o666));
        }
    }
}
