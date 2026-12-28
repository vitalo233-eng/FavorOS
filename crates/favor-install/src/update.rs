//! Updating an installed FavorOS from the installation media: the system image is staged as
//! `favor-rootfs.sqsh.pending` (favor-init swaps it in at the next start and keeps the old one
//! as `.prev`), and the kernel, initramfs and boot loader on every FavorOS EFI partition are
//! replaced. User data, settings and programs on drive C: are not touched.

use std::fs;
use std::path::{Path, PathBuf};
use std::process::Command;

use favor_config::tr;

const ROOT_MNT: &str = "/mnt/favor-update";
const ESP_MNT: &str = "/mnt/favor-update-esp";

/// An installed FavorOS volume found on the disks.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct InstalledSystem {
    pub device: String,
    pub version: String,
}

fn live_backing_device() -> Option<String> {
    fs::read_to_string("/etc/favor-live-dev")
        .ok()
        .map(|s| s.trim().to_string())
        .filter(|s| !s.is_empty())
}

fn is_same_or_child_device(dev: &str, live_dev: &str) -> bool {
    if dev == live_dev {
        return true;
    }
    if let Some(rest) = dev.strip_prefix(live_dev) {
        return rest.starts_with('p') || rest.chars().next().is_some_and(|c| c.is_ascii_digit());
    }
    false
}

/// Best-effort RAID array assembly so FavorOS installed on `/dev/md*` is detected from Live USB.
fn assemble_raid_arrays() {
    for bin in ["/sbin/mdadm", "/usr/sbin/mdadm", "mdadm"] {
        if bin == "mdadm" || Path::new(bin).is_file() {
            let _ = Command::new(bin)
                .args(["--assemble", "--scan", "--no-degraded"])
                .stdout(std::process::Stdio::null())
                .stderr(std::process::Stdio::null())
                .status();
            let _ = Command::new(bin)
                .args(["--assemble", "--scan"])
                .stdout(std::process::Stdio::null())
                .stderr(std::process::Stdio::null())
                .status();
            break;
        }
    }
}

/// Every partition and RAID array (`/dev/sda2`, `/dev/nvme0n1p2`, `/dev/md0`), probed by trying
/// to mount it (as favor-init does at boot; blkid is not needed).
fn block_devices() -> Vec<String> {
    let live_dev = live_backing_device();
    let mut v: Vec<String> = fs::read_dir("/sys/class/block")
        .map(|d| {
            d.flatten()
                .filter(|e| {
                    let n = e.file_name().to_string_lossy().into_owned();
                    if n.starts_with("loop")
                        || n.starts_with("ram")
                        || n.starts_with("zram")
                        || n.starts_with("sr")
                    {
                        return false;
                    }
                    e.path().join("partition").exists() || n.starts_with("md")
                })
                .map(|e| format!("/dev/{}", e.file_name().to_string_lossy()))
                .filter(|dev| !live_dev.as_deref().is_some_and(|ld| is_same_or_child_device(dev, ld)))
                .collect()
        })
        .unwrap_or_default();
    // Probe RAID arrays first so a member partition isn't tried before its assembled md device.
    v.sort_by_key(|d| (!d.starts_with("/dev/md"), d.clone()));
    v
}

#[derive(Debug, Clone, PartialEq, Eq)]
struct MountEntry {
    path: PathBuf,
    is_rw: bool,
}

fn parse_mount_entry(mounts_text: &str, dev: &str) -> Option<MountEntry> {
    mounts_text.lines().find_map(|l| {
        let mut it = l.split_whitespace();
        let src = it.next()?;
        let target = it.next()?;
        let _fstype = it.next()?;
        let opts = it.next()?;
        if src != dev {
            return None;
        }
        let is_rw = opts.split(',').any(|o| o == "rw") && !opts.split(',').any(|o| o == "ro");
        Some(MountEntry {
            path: PathBuf::from(target),
            is_rw,
        })
    })
}

/// Where `dev` is already mounted, if anywhere, and whether it is mounted read-write.
fn mounted_info(dev: &str) -> Option<MountEntry> {
    let m = fs::read_to_string("/proc/mounts").ok()?;
    parse_mount_entry(&m, dev)
}

fn mount_bin() -> &'static str {
    if Path::new("/bin/mount").is_file() {
        "/bin/mount"
    } else if Path::new("/usr/bin/mount").is_file() {
        "/usr/bin/mount"
    } else {
        "mount"
    }
}

fn umount_bin() -> &'static str {
    if Path::new("/bin/umount").is_file() {
        "/bin/umount"
    } else if Path::new("/usr/bin/umount").is_file() {
        "/usr/bin/umount"
    } else {
        "umount"
    }
}

fn force_umount(path: &Path) {
    let ok = Command::new(umount_bin())
        .args(["-d"])
        .arg(path)
        .stdout(std::process::Stdio::null())
        .stderr(std::process::Stdio::null())
        .status()
        .is_ok_and(|s| s.success());
    if !ok {
        let _ = Command::new(umount_bin())
            .arg(path)
            .stdout(std::process::Stdio::null())
            .stderr(std::process::Stdio::null())
            .status();
    }
}

/// Safe non-interactive fsck preen used only if the kernel silently mounted a dirty volume read-only.
fn preen_filesystem(dev: &str, fstype: &str) {
    let candidates: &[(&str, &[&str])] = match fstype {
        "ext4" => &[
            ("/sbin/e2fsck", &["-p"]),
            ("/usr/sbin/e2fsck", &["-p"]),
            ("/sbin/fsck.ext4", &["-p"]),
            ("e2fsck", &["-p"]),
        ],
        "vfat" => &[
            ("/sbin/fsck.vfat", &["-a"]),
            ("/usr/sbin/fsck.vfat", &["-a"]),
            ("fsck.vfat", &["-a"]),
        ],
        _ => &[],
    };
    for (bin, args) in candidates {
        if *bin == "e2fsck" || *bin == "fsck.vfat" || Path::new(bin).is_file() {
            let _ = Command::new(bin)
                .args(*args)
                .arg(dev)
                .stdout(std::process::Stdio::null())
                .stderr(std::process::Stdio::null())
                .status();
            break;
        }
    }
}

/// Mounts `dev` at `at` (or reuses an existing mount if its rw/ro mode satisfies `ro`).
/// When `ro == false`, guarantees the returned mount is actually writable (never read-only).
fn mount(dev: &str, fstype: &str, at: &str, ro: bool) -> Option<(PathBuf, bool)> {
    if let Some(info) = mounted_info(dev) {
        if ro || info.is_rw {
            return Some((info.path, false));
        }
        // Mounted read-only (e.g. from an earlier probe or dirty mount), but we need read-write!
        // Try unmounting first (required if it was mounted with `noload`), then fall back to remount,rw.
        force_umount(&info.path);
        if let Some(still) = mounted_info(dev) {
            if still.is_rw {
                return Some((still.path, false));
            }
            let remount_ok = Command::new(mount_bin())
                .args(["-o", "remount,rw"])
                .arg(&still.path)
                .stdout(std::process::Stdio::null())
                .stderr(std::process::Stdio::null())
                .status()
                .is_ok_and(|s| s.success());
            if remount_ok && mounted_info(dev).is_some_and(|m| m.is_rw) {
                return Some((still.path, false));
            }
            return None;
        }
    }

    let _ = fs::create_dir_all(at);
    force_umount(Path::new(at));

    let try_opts: &[&str] = match (fstype, ro) {
        // `ro,noload` lets us probe ext4 volumes even if the journal is dirty (e.g. after hard power-off).
        ("ext4", true) => &["ro,noload", "ro"],
        (_, true) => &["ro"],
        (_, false) => &["rw"],
    };

    for attempt in 0..2 {
        for opts in try_opts {
            let mut cmd = Command::new(mount_bin());
            cmd.args(["-t", fstype]);
            if !opts.is_empty() {
                cmd.args(["-o", opts]);
            }
            cmd.args([dev, at]).stdout(std::process::Stdio::null()).stderr(std::process::Stdio::null());
            let mut mount = || cmd.status().is_ok_and(|s| s.success());
            let ok = if opts.contains("noload") {
                favor_sys::diskpeek::mount_untouched(dev, mount)
            } else {
                mount()
            };
            if !ok {
                continue;
            }
            if ro || mounted_info(dev).is_some_and(|m| m.is_rw) {
                return Some((PathBuf::from(at), true));
            }
            // Kernel silently downgraded the mount to read-only (dirty journal / FAT dirty bit).
            eprintln!("[update] {dev} ({fstype}) mounted read-only; running fsck preen and retrying rw");
            force_umount(Path::new(at));
        }
        if !ro && attempt == 0 {
            preen_filesystem(dev, fstype);
        } else {
            break;
        }
    }
    None
}

fn umount(path: &Path, ours: bool) {
    if ours {
        force_umount(path);
    }
}

fn find_system_image(root: &Path) -> Option<PathBuf> {
    for rel in [
        "system/favor-rootfs.sqsh",
        "system/wili-rootfs.sqsh",
        "system/winos-rootfs.sqsh",
    ] {
        let p = root.join(rel);
        if p.is_file() {
            return Some(p);
        }
    }
    None
}

fn parse_version_from_toml(path: &Path) -> Option<String> {
    let content = fs::read_to_string(path).ok()?;
    for line in content.lines() {
        if let Some(rest) = line.trim().strip_prefix("version = ") {
            let v = rest.trim().trim_matches('"').trim();
            if !v.is_empty() {
                return Some(v.to_string());
            }
        }
    }
    None
}

fn parse_version_id(content: &str) -> Option<String> {
    content.lines().find_map(|l| {
        l.trim()
            .strip_prefix("VERSION_ID=")
            .map(|v| v.trim().trim_matches('"').trim().to_string())
            .filter(|v| !v.is_empty())
    })
}

/// Reads the installed system version directly from its SquashFS image via `unsquashfs -cat`
/// (never loop-mounting inside the probed partition, so unmounting the ext4 partition never hits EBUSY),
/// with fallback to `system/update-applied.toml`.
fn installed_version(root: &Path, img: &Path) -> String {
    for rel in ["etc/favor-release", "etc/os-release"] {
        if let Ok(out) = Command::new("unsquashfs")
            .args(["-cat"])
            .arg(img)
            .arg(rel)
            .stderr(std::process::Stdio::null())
            .output()
        {
            if out.status.success() {
                let text = String::from_utf8_lossy(&out.stdout);
                if let Some(v) = parse_version_id(&text) {
                    return v;
                }
            }
        }
    }
    parse_version_from_toml(&root.join("system/update-applied.toml")).unwrap_or_default()
}

/// Finds an installed FavorOS (ext4 volume with `system/favor-rootfs.sqsh`).
pub fn find_installed() -> Option<InstalledSystem> {
    assemble_raid_arrays();
    let devs = block_devices();
    eprintln!("[update] probing {} partition(s): {:?}", devs.len(), devs);
    for dev in devs {
        let Some((root, ours)) = mount(&dev, "ext4", ROOT_MNT, true) else { continue };
        let img = find_system_image(&root);
        let version = match &img {
            Some(p) => installed_version(&root, p),
            None => String::new(),
        };
        umount(&root, ours);
        eprintln!(
            "[update] {dev}: ext4, FavorOS system {}",
            if img.is_some() { format!("found (v={version})") } else { "not found".into() }
        );
        if img.is_some() {
            return Some(InstalledSystem { device: dev, version });
        }
    }
    None
}

fn first_file(paths: &[&str]) -> Option<String> {
    paths.iter().find(|p| Path::new(p).is_file()).map(|p| p.to_string())
}

/// Updates `target`: stages the new system image and refreshes the boot files.
pub fn execute_update(target: &InstalledSystem, mut on_step: impl FnMut(f32, &str)) -> Result<(), String> {
    let version = favor_sys::updater::read_installed_version();
    let src = first_file(&[
        "/boot/live/live/favor-rootfs.sqsh",
        "/boot/live/favor-rootfs.sqsh",
        "/boot/favor-rootfs.sqsh",
    ])
    .ok_or_else(|| {
        tr!(
            "Образ системы на носителе не найден.",
            "The system image was not found on the media.",
            "Образ системи на носії не знайдено."
        )
    })?;

    on_step(
        0.05,
        &tr!(
            "Подключение установленной системы...",
            "Opening the installed system...",
            "Підключення встановленої системи..."
        ),
    );
    let (root, ours) = mount(&target.device, "ext4", ROOT_MNT, false).ok_or_else(|| {
        tr!(
            "Не удалось подключить {} для записи.",
            "Could not mount {} read-write.",
            "Не вдалося підключити {} для запису.",
            target.device
        )
    })?;
    let result = (|| -> Result<(), String> {
        let sys = root.join("system");
        fs::create_dir_all(&sys).map_err(|e| format!("mkdir {}: {e}", sys.display()))?;
        let pending = sys.join("favor-rootfs.sqsh.pending");
        let _ = fs::remove_file(&pending);
        let _ = fs::remove_file(sys.join("favor-rootfs.sqsh.part"));
        on_step(
            0.15,
            &tr!(
                "Копирование новой системы...",
                "Copying the new system...",
                "Копіювання нової системи..."
            ),
        );
        if let Err(e) = favor_sys::image::expand_image(Path::new(&src), &pending) {
            eprintln!("update image stays compressed: {e}");
            fs::copy(&src, &pending).map_err(|e| format!("copy {}: {e}", pending.display()))?;
        }
        let meta = format!("version = \"{version}\"\nsource = \"installer\"\n");
        let meta_path = sys.join("update-pending.toml");
        fs::write(&meta_path, meta).map_err(|e| format!("write {}: {e}", meta_path.display()))?;
        let _ = fs::remove_file(sys.join("update-rollback.flag"));
        for e in favor_sys::extras::install(&root, |id| on_step(0.60, &crate::install::extras_step(id))) {
            eprintln!("not from the media: {e}");
        }
        Ok(())
    })();
    let _ = Command::new("sync").status();
    umount(&root, ours);
    result?;

    on_step(
        0.80,
        &tr!(
            "Обновление ядра и загрузчика...",
            "Updating the kernel and boot loader...",
            "Оновлення ядра та завантажувача..."
        ),
    );
    let kernel = first_file(&[
        "/boot/live/boot/vmlinuz-favoros",
        "/usr/share/favoros/boot/vmlinuz-favoros",
    ]);
    let initrd = first_file(&[
        "/boot/live/boot/favor-initramfs.cpio.gz",
        "/usr/share/favoros/boot/favor-initramfs.cpio.gz",
    ]);
    let efi = first_file(&[
        &format!("/boot/live/EFI/BOOT/{}", favor_config::arch::EFI_BOOT_FILE),
        &format!("/usr/share/favoros/efi/{}", favor_config::arch::EFI_BOOT_FILE),
    ]);
    let mut updated = 0;
    for dev in block_devices() {
        let Some((esp, ours)) = mount(&dev, "vfat", ESP_MNT, false) else { continue };
        let dir = esp.join("EFI/FavorOS");
        if dir.join("vmlinuz-favoros").is_file() && !esp.starts_with("/boot/live") {
            let copy = |s: &Option<String>, d: PathBuf| -> Result<(), String> {
                let Some(s) = s else { return Ok(()) };
                let tmp = d.with_extension("new");
                fs::copy(s, &tmp).map_err(|e| format!("copy {} ({dev}): {e}", tmp.display()))?;
                fs::rename(&tmp, &d).map_err(|e| format!("rename {} ({dev}): {e}", d.display()))
            };
            let esp_res = (|| -> Result<(), String> {
                copy(&kernel, dir.join("vmlinuz-favoros"))?;
                copy(&initrd, dir.join("favor-initramfs.cpio.gz"))?;
                copy(&efi, dir.join("grubx64.efi"))?;
                // The fallback loader only where it is FavorOS's own (not a shared Windows ESP).
                let boot = esp.join("EFI/BOOT");
                if fs::read_to_string(boot.join("grub.cfg")).is_ok_and(|g| g.contains("vmlinuz-favoros")) {
                    copy(&efi, boot.join(favor_config::arch::EFI_BOOT_FILE))?;
                }
                Ok(())
            })();
            let _ = Command::new("sync").status();
            umount(&esp, ours);
            esp_res?;
            updated += 1;
        } else {
            umount(&esp, ours);
        }
    }
    if updated == 0 {
        return Err(tr!(
            "Загрузочный раздел FavorOS не найден.",
            "The FavorOS boot partition was not found.",
            "Завантажувальний розділ FavorOS не знайдено."
        ));
    }
    on_step(1.0, &tr!("Готово.", "Done.", "Готово."));
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn live_device_filter_skips_exact_and_partitions() {
        assert!(is_same_or_child_device("/dev/sdb1", "/dev/sdb1"));
        assert!(is_same_or_child_device("/dev/sdb1", "/dev/sdb"));
        assert!(is_same_or_child_device("/dev/nvme0n1p1", "/dev/nvme0n1"));
        assert!(!is_same_or_child_device("/dev/sda2", "/dev/sdb1"));
        assert!(!is_same_or_child_device("/dev/nvme1n1p2", "/dev/nvme0n1"));
    }

    #[test]
    fn parses_proc_mounts_rw_and_ro_correctly() {
        let sample = "\
/dev/nvme0n1p2 /mnt/favor-update ext4 ro,noload,relatime 0 0
/dev/sda2 /mnt/other ext4 rw,relatime 0 0
";
        assert_eq!(
            parse_mount_entry(sample, "/dev/nvme0n1p2"),
            Some(MountEntry {
                path: PathBuf::from("/mnt/favor-update"),
                is_rw: false,
            })
        );
        assert_eq!(
            parse_mount_entry(sample, "/dev/sda2"),
            Some(MountEntry {
                path: PathBuf::from("/mnt/other"),
                is_rw: true,
            })
        );
        assert_eq!(parse_mount_entry(sample, "/dev/sdb1"), None);
    }

    #[test]
    fn finds_current_and_legacy_system_images() {
        let dir = tempfile::tempdir().unwrap();
        let sys = dir.path().join("system");
        fs::create_dir_all(&sys).unwrap();
        assert!(find_system_image(dir.path()).is_none());

        fs::write(sys.join("favor-rootfs.sqsh"), b"hsqs").unwrap();
        assert_eq!(
            find_system_image(dir.path()),
            Some(sys.join("favor-rootfs.sqsh"))
        );

        fs::write(sys.join("update-applied.toml"), "version = \"0.6.27\"\n").unwrap();
        assert_eq!(
            parse_version_from_toml(&sys.join("update-applied.toml")).as_deref(),
            Some("0.6.27")
        );
        assert_eq!(
            parse_version_id("NAME=\"FavorOS\"\nVERSION_ID=\"0.6.28\"\n").as_deref(),
            Some("0.6.28")
        );
    }
}
