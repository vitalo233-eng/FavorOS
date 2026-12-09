//! AMD GPU detection and installed-system GRUB kernel-argument helpers.

use favor_config::i18n::pick;
use std::collections::{HashMap, HashSet};
use std::fs::{self, File};
use std::io::{Read, Write};
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};

const AMD_PCI_VENDOR: &str = "0x1002";
const FAVOR_KERNEL_MARKER: &str = "/EFI/FavorOS/vmlinuz-favoros";
const TEMP_ESP_MOUNT: &str = "/run/favor-esp-edit";

/// Returns `true` if any DRM card under `/sys/class/drm` is an AMD GPU (PCI vendor `0x1002`).
pub fn has_amd_gpu() -> bool {
    has_amd_gpu_in(Path::new("/sys/class/drm"))
}

/// Testable variant of [`has_amd_gpu`] operating on an arbitrary DRM sysfs directory.
pub fn has_amd_gpu_in(drm_dir: &Path) -> bool {
    let Ok(rd) = fs::read_dir(drm_dir) else {
        return false;
    };
    for entry in rd.flatten() {
        let name = entry.file_name().to_string_lossy().into_owned();
        if !name.starts_with("card") || name.contains('-') {
            continue;
        }
        if let Ok(vendor) = fs::read_to_string(entry.path().join("device/vendor")) {
            let v = vendor.trim().to_ascii_lowercase();
            if v == AMD_PCI_VENDOR || v == "1002" {
                return true;
            }
        }
    }
    false
}

/// Reads the running kernel command line from `/proc/cmdline`.
pub fn proc_cmdline() -> String {
    fs::read_to_string("/proc/cmdline").unwrap_or_default()
}

fn is_root() -> bool {
    // SAFETY: geteuid has no preconditions.
    unsafe { libc::geteuid() == 0 }
}

/// Reads `EFI/FavorOS/grub.cfg` inside an ESP root directory if present.
pub fn read_esp_grub_cfg(esp_root: &Path) -> Option<String> {
    let path = esp_root.join("EFI/FavorOS/grub.cfg");
    path.is_file().then(|| fs::read_to_string(path).ok()).flatten()
}

fn write_synced(path: &Path, content: &str) -> Result<(), String> {
    let tmp = path.with_extension("cfg.tmp");
    let res = (|| -> std::io::Result<()> {
        let mut f = File::create(&tmp)?;
        f.write_all(content.as_bytes())?;
        f.sync_all()?;
        fs::rename(&tmp, path)
    })();
    if res.is_ok() {
        return Ok(());
    }
    let _ = fs::remove_file(&tmp);
    let mut f = File::create(path).map_err(|e| format!("{}: {e}", path.display()))?;
    f.write_all(content.as_bytes())
        .map_err(|e| format!("{}: {e}", path.display()))?;
    let _ = f.sync_all();
    Ok(())
}

/// Updates FavorOS bootloader configs inside one ESP root directory.
/// Returns `Ok(true)` if this directory contained a FavorOS installation (`EFI/FavorOS/grub.cfg`),
/// `Ok(false)` otherwise.
pub fn update_esp_root(
    esp_root: &Path,
    update_grub: &dyn Fn(&str) -> String,
    update_boot: &dyn Fn(&str) -> String,
) -> Result<bool, String> {
    let main_grub = esp_root.join("EFI/FavorOS/grub.cfg");
    if !main_grub.is_file() {
        return Ok(false);
    }
    let old = fs::read_to_string(&main_grub)
        .map_err(|e| format!("{}: {e}", main_grub.display()))?;
    let next = update_grub(&old);
    if next != old {
        write_synced(&main_grub, &next)?;
    }

    // Update the fallback EFI/BOOT/grub.cfg only when it belongs to FavorOS (never touch another OS).
    let fallback_grub = esp_root.join("EFI/BOOT/grub.cfg");
    if fallback_grub.is_file() {
        if let Ok(fb_old) = fs::read_to_string(&fallback_grub) {
            if fb_old.contains(FAVOR_KERNEL_MARKER) {
                let fb_next = update_grub(&fb_old);
                if fb_next != fb_old {
                    write_synced(&fallback_grub, &fb_next)?;
                }
            }
        }
    }

    let boot_cfg = esp_root.join("EFI/FavorOS/favor-boot.cfg");
    if boot_cfg.is_file() {
        if let Ok(bc_old) = fs::read_to_string(&boot_cfg) {
            let bc_next = update_boot(&bc_old);
            if bc_next != bc_old {
                write_synced(&boot_cfg, &bc_next)?;
            }
        }
    }

    Ok(true)
}

fn mounted_sources() -> HashMap<String, PathBuf> {
    let mut map = HashMap::new();
    let Ok(text) = fs::read_to_string("/proc/mounts") else {
        return map;
    };
    for line in text.lines() {
        let mut it = line.split_whitespace();
        let (Some(src), Some(target)) = (it.next(), it.next()) else {
            continue;
        };
        if src.starts_with("/dev/") {
            map.insert(src.to_string(), PathBuf::from(target.replace("\\040", " ")));
        }
    }
    map
}

fn already_mounted_esp_roots(mounts: &HashMap<String, PathBuf>) -> Vec<PathBuf> {
    let mut roots = Vec::new();
    let mut push = |p: PathBuf| {
        if p.join("EFI/FavorOS/grub.cfg").is_file() && !roots.contains(&p) {
            roots.push(p);
        }
    };
    for candidate in ["/boot/efi", "/boot"] {
        push(PathBuf::from(candidate));
    }
    for target in mounts.values() {
        push(target.clone());
    }
    roots
}

fn is_fat_partition(dev: &str) -> bool {
    let Ok(mut f) = File::open(dev) else {
        return false;
    };
    let mut head = [0u8; 512];
    if f.read_exact(&mut head).is_err() {
        return false;
    }
    &head[82..87] == b"FAT32" || &head[54..59] == b"FAT16" || &head[54..59] == b"FAT12"
}

fn candidate_fat_partitions(mounted: &HashMap<String, PathBuf>) -> Vec<String> {
    let mut parts = Vec::new();
    let Ok(disks) = fs::read_dir("/sys/block") else {
        return parts;
    };
    for disk in disks.flatten() {
        let dname = disk.file_name().to_string_lossy().into_owned();
        if dname.starts_with("loop")
            || dname.starts_with("ram")
            || dname.starts_with("sr")
            || dname.starts_with("dm-")
            || dname.starts_with("md")
            || dname.starts_with("zram")
            || dname.starts_with("fd")
        {
            continue;
        }
        let Ok(children) = fs::read_dir(disk.path()) else {
            continue;
        };
        for child in children.flatten() {
            if !child.path().join("partition").exists() {
                continue;
            }
            let pname = child.file_name().to_string_lossy().into_owned();
            let dev = format!("/dev/{pname}");
            if mounted.contains_key(&dev) {
                continue;
            }
            if is_fat_partition(&dev) {
                parts.push(dev);
            }
        }
    }
    parts.sort();
    parts
}

struct TempMount {
    target: PathBuf,
}

impl TempMount {
    fn mount(dev: &str, read_only: bool) -> Option<Self> {
        let target = PathBuf::from(TEMP_ESP_MOUNT);
        let _ = fs::create_dir_all(&target);
        let mut cmd = Command::new("mount");
        cmd.args(["-t", "vfat"]);
        if read_only {
            cmd.args(["-o", "ro"]);
        }
        let ok = cmd
            .arg(dev)
            .arg(&target)
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .status()
            .is_ok_and(|s| s.success());
        ok.then_some(Self { target })
    }
}

impl Drop for TempMount {
    fn drop(&mut self) {
        let _ = Command::new("umount")
            .arg(&self.target)
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .status();
    }
}

/// Reads the first available installed FavorOS `grub.cfg` across mounted or unmounted ESPs.
/// Returns `None` on Live systems or when lacking permissions to mount ESP partitions.
pub fn read_installed_grub_cfg() -> Option<String> {
    let mounts = mounted_sources();
    for root in already_mounted_esp_roots(&mounts) {
        if let Some(cfg) = read_esp_grub_cfg(&root) {
            return Some(cfg);
        }
    }
    if !is_root() {
        return None;
    }
    for dev in candidate_fat_partitions(&mounts) {
        let Some(mnt) = TempMount::mount(&dev, true) else {
            continue;
        };
        if let Some(cfg) = read_esp_grub_cfg(&mnt.target) {
            return Some(cfg);
        }
    }
    None
}

/// Updates `grub.cfg` (and `favor-boot.cfg` if present) on every installed FavorOS ESP partition
/// (including RAID mirrors). Returns the number of ESPs updated.
pub fn update_installed_grub_cfgs(
    update_grub: impl Fn(&str) -> String,
    update_boot: impl Fn(&str) -> String,
) -> Result<usize, String> {
    if !is_root() {
        return Err(pick(
            "Для изменения параметров загрузки нужны права администратора.",
            "Administrator privileges are required to change boot parameters.",
            "Для зміни параметрів завантаження потрібні права адміністратора.",
        )
        .to_string());
    }

    let mounts = mounted_sources();
    let mut updated = 0usize;
    let mut visited_roots = HashSet::new();

    for root in already_mounted_esp_roots(&mounts) {
        if visited_roots.insert(root.clone())
            && update_esp_root(&root, &update_grub, &update_boot)?
        {
            updated += 1;
        }
    }

    for dev in candidate_fat_partitions(&mounts) {
        let Some(mnt) = TempMount::mount(&dev, false) else {
            continue;
        };
        if update_esp_root(&mnt.target, &update_grub, &update_boot)? {
            updated += 1;
        }
    }

    if updated == 0 {
        return Err(pick(
            "Загрузчик установленной системы не найден (параметр работает только после установки FavorOS на диск).",
            "Installed system bootloader not found (this setting works only on an installed FavorOS system).",
            "Завантажувач встановленої системи не знайдено (параметр працює лише після встановлення FavorOS на диск).",
        )
        .to_string());
    }

    // SAFETY: sync flushes kernel filesystem buffers to disk.
    unsafe {
        libc::sync();
    }
    Ok(updated)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn detects_amd_gpu_vendor_in_drm_dir() {
        let dir = tempfile::tempdir().unwrap();
        assert!(!has_amd_gpu_in(dir.path()));

        // Intel GPU only.
        fs::create_dir_all(dir.path().join("card0/device")).unwrap();
        fs::write(dir.path().join("card0/device/vendor"), "0x8086\n").unwrap();
        // Connector directory with a dash must be ignored.
        fs::create_dir_all(dir.path().join("card0-DP-1/device")).unwrap();
        fs::write(dir.path().join("card0-DP-1/device/vendor"), "0x1002\n").unwrap();
        assert!(!has_amd_gpu_in(dir.path()));

        // Second card is AMD (0x1002).
        fs::create_dir_all(dir.path().join("card1/device")).unwrap();
        fs::write(dir.path().join("card1/device/vendor"), "0x1002\n").unwrap();
        assert!(has_amd_gpu_in(dir.path()));
    }

    #[test]
    fn updates_favoros_esp_and_leaves_foreign_boot_cfg_untouched() {
        let esp = tempfile::tempdir().unwrap();
        fs::create_dir_all(esp.path().join("EFI/FavorOS")).unwrap();
        fs::create_dir_all(esp.path().join("EFI/BOOT")).unwrap();

        let favor_grub = "menuentry \"FavorOS\" {\n    linux /EFI/FavorOS/vmlinuz-favoros quiet\n}\n";
        let foreign_grub = "menuentry \"OtherOS\" {\n    linux /vmlinuz quiet\n}\n";
        let boot_cfg = "TITLE=FavorOS\nCMDLINE=quiet rdinit=/init\n";

        fs::write(esp.path().join("EFI/FavorOS/grub.cfg"), favor_grub).unwrap();
        fs::write(esp.path().join("EFI/BOOT/grub.cfg"), foreign_grub).unwrap();
        fs::write(esp.path().join("EFI/FavorOS/favor-boot.cfg"), boot_cfg).unwrap();

        let add = |s: &str| s.replace("quiet", "quiet amdgpu.ppfeaturemask=0xffffffff");
        assert!(update_esp_root(esp.path(), &add, &add).unwrap());

        let updated_main = read_esp_grub_cfg(esp.path()).unwrap();
        assert!(updated_main.contains("amdgpu.ppfeaturemask=0xffffffff"));
        // Foreign EFI/BOOT/grub.cfg must remain untouched.
        let fb = fs::read_to_string(esp.path().join("EFI/BOOT/grub.cfg")).unwrap();
        assert_eq!(fb, foreign_grub);
        let bc = fs::read_to_string(esp.path().join("EFI/FavorOS/favor-boot.cfg")).unwrap();
        assert!(bc.contains("amdgpu.ppfeaturemask=0xffffffff"));

        // When EFI/BOOT/grub.cfg is FavorOS's own fallback, it is updated too.
        fs::write(esp.path().join("EFI/BOOT/grub.cfg"), favor_grub).unwrap();
        assert!(update_esp_root(esp.path(), &add, &add).unwrap());
        let fb2 = fs::read_to_string(esp.path().join("EFI/BOOT/grub.cfg")).unwrap();
        assert!(fb2.contains("amdgpu.ppfeaturemask=0xffffffff"));
    }

    #[test]
    fn skips_esp_without_favoros_grub() {
        let esp = tempfile::tempdir().unwrap();
        assert!(read_esp_grub_cfg(esp.path()).is_none());
        let id = |s: &str| s.to_string();
        assert!(!update_esp_root(esp.path(), &id, &id).unwrap());
    }
}
