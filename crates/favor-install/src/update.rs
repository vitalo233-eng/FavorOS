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
#[derive(Debug, Clone)]
pub struct InstalledSystem {
    pub device: String,
    pub version: String,
}

/// Every partition and RAID array (`/dev/sda2`, `/dev/nvme0n1p2`, `/dev/md0`), probed by trying
/// to mount it (as favor-init does at boot; blkid is not needed).
fn block_devices() -> Vec<String> {
    let mut v: Vec<String> = fs::read_dir("/sys/class/block")
        .map(|d| {
            d.flatten()
                .filter(|e| {
                    let n = e.file_name().to_string_lossy().into_owned();
                    e.path().join("partition").exists() || n.starts_with("md")
                })
                .map(|e| format!("/dev/{}", e.file_name().to_string_lossy()))
                .collect()
        })
        .unwrap_or_default();
    v.sort();
    v
}

/// Where `dev` is already mounted, if anywhere.
fn mounted_at(dev: &str) -> Option<PathBuf> {
    let m = fs::read_to_string("/proc/mounts").ok()?;
    m.lines().find_map(|l| {
        let mut it = l.split_whitespace();
        (it.next()? == dev).then(|| PathBuf::from(it.next().unwrap_or("/")))
    })
}

/// Mounts `dev` at `at` (or reuses an existing mount); returns the path and whether we mounted it.
fn mount(dev: &str, fstype: &str, at: &str, ro: bool) -> Option<(PathBuf, bool)> {
    if let Some(p) = mounted_at(dev) {
        return Some((p, false));
    }
    let _ = fs::create_dir_all(at);
    let mut cmd = Command::new("mount");
    cmd.args(["-t", fstype]);
    if ro {
        cmd.args(["-o", "ro"]);
    }
    cmd.args([dev, at]).stderr(std::process::Stdio::null()).status().ok()?.success().then(|| (PathBuf::from(at), true))
}

fn umount(path: &Path, ours: bool) {
    if ours {
        let _ = Command::new("umount").arg(path).status();
    }
}

/// The version of an installed system, read from its image (`/etc/favor-release`).
fn installed_version(root: &Path) -> String {
    let at = "/mnt/favor-update-img";
    let _ = fs::create_dir_all(at);
    let img = root.join("system/favor-rootfs.sqsh");
    let ok = Command::new("mount")
        .args(["-t", "squashfs", "-o", "loop,ro"])
        .arg(&img)
        .arg(at)
        .stderr(std::process::Stdio::null())
        .status()
        .is_ok_and(|s| s.success());
    if !ok {
        return String::new();
    }
    let v = fs::read_to_string(Path::new(at).join("etc/favor-release"))
        .ok()
        .and_then(|s| s.lines().find_map(|l| l.strip_prefix("VERSION_ID=").map(|v| v.trim_matches('"').to_string())))
        .unwrap_or_default();
    let _ = Command::new("umount").arg(at).status();
    v
}

/// Finds an installed FavorOS (ext4 volume with `system/favor-rootfs.sqsh`).
pub fn find_installed() -> Option<InstalledSystem> {
    for dev in block_devices() {
        let Some((root, ours)) = mount(&dev, "ext4", ROOT_MNT, true) else { continue };
        let found = root.join("system/favor-rootfs.sqsh").is_file();
        let version = installed_version(&root);
        umount(&root, ours);
        eprintln!("[update] {dev}: ext4, FavorOS system {}", if found { "found" } else { "not found" });
        if found {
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
    let src = first_file(&["/boot/live/live/favor-rootfs.sqsh", "/boot/favor-rootfs.sqsh"])
        .ok_or_else(|| tr!("Образ системы на носителе не найден.", "The system image was not found on the media.", "Образ системи на носії не знайдено."))?;

    on_step(0.05, &tr!("Подключение установленной системы...", "Opening the installed system...", "Підключення встановленої системи..."));
    let (root, ours) = mount(&target.device, "ext4", ROOT_MNT, false)
        .ok_or_else(|| tr!("Не удалось подключить {}.", "Could not mount {}.", "Не вдалося підключити {}.", target.device))?;
    let result = (|| -> Result<(), String> {
        let sys = root.join("system");
        let pending = sys.join("favor-rootfs.sqsh.pending");
        let _ = fs::remove_file(&pending);
        let _ = fs::remove_file(sys.join("favor-rootfs.sqsh.part"));
        on_step(0.15, &tr!("Копирование новой системы...", "Copying the new system...", "Копіювання нової системи..."));
        if let Err(e) = favor_sys::image::expand_image(Path::new(&src), &pending) {
            eprintln!("update image stays compressed: {e}");
            fs::copy(&src, &pending).map_err(|e| e.to_string())?;
        }
        let meta = format!("version = \"{version}\"\nsource = \"installer\"\n");
        fs::write(sys.join("update-pending.toml"), meta).map_err(|e| e.to_string())?;
        let _ = fs::remove_file(sys.join("update-rollback.flag"));
        Ok(())
    })();
    let _ = Command::new("sync").status();
    umount(&root, ours);
    result?;

    on_step(0.80, &tr!("Обновление ядра и загрузчика...", "Updating the kernel and boot loader...", "Оновлення ядра та завантажувача..."));
    let kernel = first_file(&["/boot/live/boot/vmlinuz-favoros", "/usr/share/favoros/boot/vmlinuz-favoros"]);
    let initrd = first_file(&["/boot/live/boot/favor-initramfs.cpio.gz", "/usr/share/favoros/boot/favor-initramfs.cpio.gz"]);
    let efi = first_file(&["/boot/live/EFI/BOOT/BOOTX64.EFI", "/usr/share/favoros/efi/BOOTX64.EFI"]);
    let mut updated = 0;
    for dev in block_devices() {
        let Some((esp, ours)) = mount(&dev, "vfat", ESP_MNT, false) else { continue };
        let dir = esp.join("EFI/FavorOS");
        if dir.join("vmlinuz-favoros").is_file() && !esp.starts_with("/boot/live") {
            let copy = |s: &Option<String>, d: PathBuf| -> Result<(), String> {
                let Some(s) = s else { return Ok(()) };
                let tmp = d.with_extension("new");
                fs::copy(s, &tmp).map_err(|e| e.to_string())?;
                fs::rename(&tmp, &d).map_err(|e| e.to_string())
            };
            copy(&kernel, dir.join("vmlinuz-favoros"))?;
            copy(&initrd, dir.join("favor-initramfs.cpio.gz"))?;
            copy(&efi, dir.join("grubx64.efi"))?;
            // The fallback loader only where it is FavorOS's own (not a shared Windows ESP).
            let boot = esp.join("EFI/BOOT");
            if fs::read_to_string(boot.join("grub.cfg")).is_ok_and(|g| g.contains("vmlinuz-favoros")) {
                copy(&efi, boot.join("BOOTX64.EFI"))?;
            }
            updated += 1;
        }
        let _ = Command::new("sync").status();
        umount(&esp, ours);
    }
    if updated == 0 {
        return Err(tr!("Загрузочный раздел FavorOS не найден.", "The FavorOS boot partition was not found.", "Завантажувальний розділ FavorOS не знайдено."));
    }
    on_step(1.0, &tr!("Готово.", "Done.", "Готово."));
    Ok(())
}
