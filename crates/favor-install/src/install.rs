//! Real disk partitioning, `mdadm` RAID 0/1/5/10 assembly, `ext4 casefold` formatting,
//! UEFI ESP mirroring, and OS deployment engine for FavorOS Installer.

use crate::manual::{self, EspTarget};
use crate::raid::{InstallPlan, RaidLevel};
use crate::storage::is_live_favor_environment;
use std::fs;
use std::io::Write;
use std::path::Path;
use std::process::{Command, Stdio};
use std::thread;
use std::time::Duration;
use favor_config::{i18n::pick, tr};
use favor_sysroot::WinSysroot;

#[derive(Debug, Clone)]
#[allow(dead_code)]
pub struct InstallReport {
    pub target_volume: String,
    pub raid_level: RaidLevel,
    pub raid_uuid: Option<String>,
    pub casefold_enabled: bool,
    pub esp_count: usize,
    pub simulated: bool,
    pub logs: Vec<String>,
}

/// Runs the real installation pipeline on target hardware disks (Live FavorOS / QEMU).
pub fn execute_real_install(
    plan: &InstallPlan,
    mut on_step: impl FnMut(f32, &str),
) -> Result<InstallReport, String> {
    if !plan.assessment.valid {
        return Err(plan
            .assessment
            .validation_error
            .clone()
            .unwrap_or_else(|| {
                tr!(
                    "Неверная конфигурация дисков.",
                    "Invalid disk configuration.",
                    "Неправильна конфігурація дисків."
                )
            }));
    }

    let mut logs = Vec::new();
    let mut log = |pct: f32, msg: String, cb: &mut dyn FnMut(f32, &str)| {
        cb(pct, &msg);
        logs.push(msg);
    };

    let (target_vol, esp_targets, raid_uuid): (String, Vec<EspTarget>, Option<String>) =
        if let Some(ref m) = plan.manual {
            release_disks(std::slice::from_ref(&m.disk.dev_path));
            let (sys, esp) = {
                let mut mlog = |pct: f32, msg: String| log(pct, msg, &mut on_step);
                manual::apply(
                    m,
                    &mut mlog,
                    &|prog, args| run_cmd(prog, args),
                    &|prog, args, input| run_cmd_stdin(prog, args, input),
                    &|dev| zero_head(dev),
                )?
            };
            (sys, vec![esp], None)
        } else {
        let mut raid_uuid: Option<String> = None;
        let target_vol = plan.target_volume_device();
        // Step 1: Clear any stale RAID metadata on target disks
        log(
            0.08,
            tr!(
                "Очистка старых метаданных RAID и подготовка дисков...",
                "Clearing old RAID metadata and preparing disks...",
                "Очищення старих метаданих RAID і підготовка дисків..."
            ),
            &mut on_step,
        );
        let disk_paths: Vec<String> = plan.disks.iter().map(|d| d.dev_path.clone()).collect();
        release_disks(&disk_paths);
        for disk in &plan.disks {
            let _ = Command::new("mdadm")
                .args(["--zero-superblock", "--force", &disk.dev_path])
                .output();
            for p in existing_partitions(&disk.dev_path) {
                let _ = Command::new("mdadm")
                    .args(["--zero-superblock", "--force", &p])
                    .output();
                zero_head(&p);
            }
        }

        // Step 2: Partition every target disk with GPT (p1 = 512M UEFI ESP, p2 = Data/RAID Member,
        // p3 = 1M BIOS boot partition in the gap before p1, for computers without UEFI)
        let gpt_script = plan.sfdisk_script_for_disk();
        for (idx, disk) in plan.disks.iter().enumerate() {
            let pct = 0.14 + (idx as f32 / plan.disks.len().max(1) as f32) * 0.14;
            log(
                pct,
                tr!(
                    "Создание GPT-разметки на {} ({})...",
                    "Creating GPT partition table on {} ({})...",
                    "Створення GPT-розмітки на {} ({})...",
                    disk.dev_path,
                    disk.model
                ),
                &mut on_step,
            );
            run_cmd_stdin("sfdisk", &["--force", "--wipe", "always", &disk.dev_path], &gpt_script)?;
        }

        // Trigger kernel/mdev partition node creation and wait until all partition nodes appear
        crate::manual::refresh_devices();
        wait_for_paths(&plan.esp_partitions(), 50)?;
        wait_for_paths(&plan.data_partitions(), 50)?;
        // Новые разделы могут лечь ровно на старые: удаляем оставшиеся подписи RAID/ФС.
        release_disks(&disk_paths);
        for p in plan.esp_partitions().iter().chain(plan.data_partitions().iter()) {
            let _ = Command::new("mdadm").args(["--zero-superblock", "--force", p]).output();
            zero_head(p);
        }

        // Step 3: Format every disk's p1 as FAT32 EFI System Partition
        for esp in plan.esp_partitions() {
            log(
                0.34,
                tr!(
                    "Форматирование системного раздела UEFI (FAT32) на {0}...",
                    "Formatting the UEFI system partition (FAT32) on {0}...",
                    "Форматування системного розділу UEFI (FAT32) на {0}..."
                , esp),
                &mut on_step,
            );
            run_cmd("mkfs.vfat", &["-F", "32", "-n", "FAVOROS_EFI", &esp])?;
        }

        // Step 4: Assemble RAID array (if RAID 0/1/5/10)
        if let Some(md_args) = plan.mdadm_create_args() {
            log(
                0.46,
                tr!(
                    "Сборка массива {} ({}) на {}...",
                    "Assembling array {} ({}) on {}...",
                    "Збирання масиву {} ({}) на {}...",
                    plan.raid_level.title_ru(),
                    plan.data_partitions().join(" + "),
                    target_vol
                ),
                &mut on_step,
            );
            let arg_refs: Vec<&str> = md_args.iter().map(|s| s.as_str()).collect();
            run_cmd("mdadm", &arg_refs)?;
            crate::manual::refresh_devices();
            wait_for_paths(std::slice::from_ref(&target_vol), 50)?;

            if let Ok(out) = Command::new("mdadm").args(["--detail", "--brief", &target_vol]).output() {
                let line = String::from_utf8_lossy(&out.stdout).trim().to_string();
                if let Some(pos) = line.find("UUID=") {
                    let u = line[pos + 5..].split_whitespace().next().unwrap_or("");
                    if !u.is_empty() {
                        raid_uuid = Some(u.to_string());
                    }
                }
                if !line.is_empty() {
                    log(0.50, format!("mdadm: {line}"), &mut on_step);
                }
            }
        }

        let esp_targets = plan
            .esp_partitions()
            .into_iter()
            .zip(plan.disks.iter())
            .map(|(dev, d)| EspTarget {
                dev,
                disk_dev: d.dev_path.clone(),
                part_number: 1,
                shared: false,
            })
            .collect();
        (target_vol, esp_targets, raid_uuid)
        };

    // Step 5: Format target volume with ext4 + native Linux kernel casefold
    log(
        0.58,
        tr!(
            "Форматирование {0} в ext4 (casefold для C:\\)...",
            "Formatting {0} as ext4 (casefold for C:\\)...",
            "Форматування {0} в ext4 (casefold для C:\\)..."
        , target_vol),
        &mut on_step,
    );
    run_cmd("mkfs.ext4", &["-q", "-F", "-L", "FavorOS_C", "-O", "casefold", &target_vol])?;

    // Step 6: Mount target volume and deploy FavorOS system image + config + unified C:\
    let target_mnt = Path::new("/mnt/favor-target");
    let _ = fs::create_dir_all(target_mnt);
    run_cmd("mount", &["-t", "ext4", &target_vol, "/mnt/favor-target"])?;

    let deploy_result = (|| -> Result<bool, String> {
        let sys_dir = target_mnt.join("system");
        fs::create_dir_all(&sys_dir).map_err(|e| format!("mkdir system: {e}"))?;

        log(
            0.70,
            tr!(
                "Копирование системного образа FavorOS (SquashFS) на целевой том...",
                "Copying the FavorOS system image (SquashFS) to the target volume...",
                "Копіювання системного образу FavorOS (SquashFS) на цільовий том..."
            ),
            &mut on_step,
        );
        let sqsh_dst = sys_dir.join("favor-rootfs.sqsh");
        let src = ["/boot/live/live/favor-rootfs.sqsh", "/boot/favor-rootfs.sqsh"]
            .into_iter()
            .map(Path::new)
            .find(|p| p.is_file());
        if let Some(src) = src {
            // Uncompressed on the disk so programs start without decompression; the compressed
            // copy is the fallback (squashfs-tools missing, too little room).
            if let Err(e) = favor_sys::image::expand_image(src, &sqsh_dst) {
                eprintln!("system image stays compressed: {e}");
                copy_verified(src, &sqsh_dst).map_err(|e| format!("copy rootfs.sqsh: {e}"))?;
            }
        } else if Path::new("/dev/vda").exists() {
            run_cmd(
                "sh",
                &[
                    "-c",
                    "dd if=/dev/vda of=/mnt/favor-target/system/favor-rootfs.sqsh bs=4M 2>/dev/null || true",
                ],
            )?;
        }

        // Write installed system metadata, initial FavorOS Shell settings & mdadm.conf
        let cfg_toml = plan.render_install_config_toml(raid_uuid.as_deref());
        favor_sys::private_file::write(&sys_dir.join("favor-install.toml"), cfg_toml.as_bytes())
            .map_err(|e| format!("write favor-install.toml: {e}"))?;
        // The welcome window is for a new account only, and only here is it known to be new.
        let _ = fs::write(sys_dir.join("new-account"), "");
        // Account picture for the lock screen and Settings (optional).
        if let Some(a) = plan.avatar.as_ref().filter(|a| a.is_file()) {
            let _ = fs::copy(a, sys_dir.join("avatar.png"));
        }

        if !plan.favor_toml.is_empty() {
            fs::write(sys_dir.join("favor.toml"), &plan.favor_toml)
                .map_err(|e| format!("write favor.toml: {e}"))?;
        }
        if !plan.input_conf.is_empty() {
            fs::write(sys_dir.join("input.conf"), &plan.input_conf)
                .map_err(|e| format!("write input.conf: {e}"))?;
        }
        let settings_toml = plan.render_initial_settings_toml();
        favor_sys::private_file::write(&sys_dir.join("favor-settings.toml"), settings_toml.as_bytes())
            .map_err(|e| format!("write favor-settings.toml: {e}"))?;

        log(
            0.78,
            tr!(
                "Настройка учётной записи {} (пароль={}, автовход={})...",
                "Setting up account {} (password={}, auto-login={})...",
                "Налаштування облікового запису {} (пароль={}, автовхід={})...",
                plan.user_name,
                if plan.has_password() { "SHA-256" } else { pick("нет", "none", "немає") },
                if plan.auto_login { pick("вкл", "on", "увімк") } else { pick("выкл", "off", "вимк") }
            ),
            &mut on_step,
        );

        if let Ok(scan) = Command::new("mdadm").args(["--detail", "--scan"]).output() {
            if !scan.stdout.is_empty() {
                let _ = fs::write(sys_dir.join("mdadm.conf"), &scan.stdout);
            }
        }

        // Initialize unified casefold Drive C:\ cleanly
        log(
            0.82,
            tr!(
                "Инициализация единого диска C:\\ (casefold, пользователь {})...",
                "Initializing unified drive C:\\ (casefold, user {})...",
                "Ініціалізація єдиного диска C:\\ (casefold, користувач {})...",
                plan.user_name
            ),
            &mut on_step,
        );
        let sysroot = WinSysroot::new(target_mnt, &plan.user_name);
        let status = sysroot
            .initialize()
            .map_err(|e| format!("WinSysroot::initialize: {e}"))?;

        // Copy Wine zlib1.dll & demo apps onto the newly installed C:\
        for (src, rel_dst) in [
            ("/usr/x86_64-w64-mingw32/lib/zlib1.dll", "windows/system32/zlib1.dll"),
            ("/usr/i686-w64-mingw32/lib/zlib1.dll", "windows/syswow64/zlib1.dll"),
        ] {
            if Path::new(src).is_file() {
                let _ = fs::copy(src, status.drive_c.join(rel_dst));
            }
        }
        if let Ok(entries) = fs::read_dir("/usr/share/favoros/demos") {
            let pf = status.drive_c.join("Program Files");
            for entry in entries.flatten() {
                if entry.path().is_file() {
                    let _ = fs::copy(entry.path(), pf.join(entry.file_name()));
                }
            }
        }

        for e in favor_sys::extras::install(target_mnt, |id| log(0.86, extras_step(id), &mut on_step)) {
            eprintln!("not from the media: {e}");
        }

        Ok(status.casefold_enabled)
    })();

    let _ = Command::new("umount").arg("/mnt/favor-target").status();
    let casefold_enabled = deploy_result?;

    // Step 7: Install REAL UEFI GRUB2 bootloader + Linux 7.3.8 kernel + initramfs onto EVERY member disk's ESP
    let esp_mnt = Path::new("/mnt/favor-esp");
    let _ = fs::create_dir_all(esp_mnt);
    let esps = &esp_targets;
    let efi_src = ["/boot/live/EFI/BOOT", "/usr/share/favoros/efi"]
        .into_iter()
        .map(|d| Path::new(d).join(favor_config::arch::EFI_BOOT_FILE))
        .find(|p| p.is_file());
    let kernel_src = [
        "/boot/live/boot/vmlinuz-favoros",
        "/usr/share/favoros/boot/vmlinuz-favoros",
    ]
    .into_iter()
    .find(|p| Path::new(p).is_file());
    let initrd_src = [
        "/boot/live/boot/favor-initramfs.cpio.gz",
        "/usr/share/favoros/boot/favor-initramfs.cpio.gz",
    ]
    .into_iter()
    .find(|p| Path::new(p).is_file());

    let raid_ascii = match plan.raid_level {
        RaidLevel::Single => "Single Disk",
        RaidLevel::Raid0 => "RAID 0",
        RaidLevel::Raid1 => "RAID 1",
        RaidLevel::Raid5 => "RAID 5",
        RaidLevel::Raid10 => "RAID 10",
    };

    let grub_cfg = installed_grub_cfg(raid_ascii);

    for (idx, target) in esps.iter().enumerate() {
        let esp = &target.dev;
        log(
            0.90 + (idx as f32 / esps.len().max(1) as f32) * 0.08,
            tr!(
                "Установка UEFI-загрузчика (+ ядро) на {2} (зеркало {}/{})...",
                "Installing the UEFI bootloader (+ kernel) on {2} (mirror {}/{})...",
                "Встановлення UEFI-завантажувача (+ ядро) на {2} (дзеркало {}/{})...",
                idx + 1,
                esps.len(), esp
            ),
            &mut on_step,
        );
        // Without a boot loader the disk does not start: a failed mount is a failed install.
        run_cmd("mount", &["-t", "vfat", esp, "/mnt/favor-esp"])
            .map_err(|e| format!("mount EFI partition {esp}: {e}"))?;
        {
            let efi_boot = esp_mnt.join("EFI/BOOT");
            let efi_favoros = esp_mnt.join("EFI/FavorOS");
            let _ = fs::create_dir_all(&efi_boot);
            let _ = fs::create_dir_all(&efi_favoros);

            if let Some(src) = &efi_src {
                // На общем EFI-разделе (например, с Windows) резервный загрузчик не перезаписываем.
                let fallback = efi_boot.join(favor_config::arch::EFI_BOOT_FILE);
                if !(target.shared && fallback.exists()) {
                    copy_verified(src, &fallback).map_err(|e| format!("{}: {e}", favor_config::arch::EFI_BOOT_FILE))?;
                }
                copy_verified(src, &efi_favoros.join("grubx64.efi")).map_err(|e| format!("grubx64.efi: {e}"))?;
            }
            if let Some(src) = kernel_src {
                copy_verified(Path::new(src), &efi_favoros.join("vmlinuz-favoros")).map_err(|e| format!("kernel: {e}"))?;
            }
            if let Some(src) = initrd_src {
                copy_verified(Path::new(src), &efi_favoros.join("favor-initramfs.cpio.gz")).map_err(|e| format!("initramfs: {e}"))?;
            }
            let _ = fs::write(efi_favoros.join("grub.cfg"), &grub_cfg);
            if !(target.shared && efi_boot.join("grub.cfg").exists()) {
                let _ = fs::write(efi_boot.join("grub.cfg"), &grub_cfg);
            }

            let boot_cfg = format!(
                "TITLE=FavorOS 0.5 ({})\n\
                 KERNEL=/EFI/FavorOS/vmlinuz-favoros\n\
                 INITRD=/EFI/FavorOS/favor-initramfs.cpio.gz\n\
                 CMDLINE=quiet loglevel=3 rdinit=/init favoros.installed=auto\n\
                 RAID_UUID={}\n",
                plan.raid_level.title_ru(),
                raid_uuid.as_deref().unwrap_or("none")
            );
            let _ = fs::write(efi_favoros.join("favor-boot.cfg"), boot_cfg);
            let _ = Command::new("umount").arg("/mnt/favor-esp").status();

            // Register UEFI NVRAM boot entry on real UEFI systems (best-effort)
            if Path::new("/sys/firmware/efi/efivars").exists() && Path::new("/sbin/efibootmgr").exists() {
                {
                    let label = if idx == 0 {
                        "FavorOS".to_string()
                    } else {
                        tr!(
                            "FavorOS (зеркало {})",
                            "FavorOS (mirror {})",
                            "FavorOS (дзеркало {})",
                            idx + 1
                        )
                    };
                    let part = target.part_number.to_string();
                    let _ = Command::new("/sbin/efibootmgr")
                        .args([
                            "--create",
                            "--disk",
                            &target.disk_dev,
                            "--part",
                            &part,
                            "--label",
                            &label,
                            "--loader",
                            r"\EFI\FavorOS\grubx64.efi",
                        ])
                        .output();
                }
            }
        }
    }

    // Step 8: Legacy BIOS boot on every whole-disk target (the same grub.cfg on the ESP).
    if plan.manual.is_none() {
        let images = ["/boot/live/boot/grub/pc", "/usr/share/favoros/boot/grub-pc"]
            .into_iter()
            .map(Path::new)
            .find(|p| p.join("core.img").is_file());
        let uefi = Path::new("/sys/firmware/efi").exists();
        for disk in &plan.disks {
            let res = match images {
                Some(dir) => crate::bios_boot::install(&disk.dev_path, &crate::storage::partition_path(&disk.dev_path, 3), dir, !uefi),
                None => Err("BIOS boot images not found".to_string()),
            };
            if let Err(e) = res {
                // Booted by UEFI the disk works without it; booted by BIOS it would not start.
                if uefi {
                    eprintln!("favor-install: BIOS boot on {}: {e}", disk.dev_path);
                } else {
                    return Err(format!("BIOS boot on {}: {e}", disk.dev_path));
                }
            }
        }
    }

    unsafe {
        libc::sync();
    }

    log(
        1.0,
        tr!(
            "Установка FavorOS завершена! Том: {} ({}) • casefold={}",
            "FavorOS installation complete! Volume: {} ({}) • casefold={}",
            "Встановлення FavorOS завершено! Том: {} ({}) • casefold={}",
            target_vol,
            plan.raid_level.title_ru(),
            casefold_enabled
        ),
        &mut on_step,
    );

    Ok(InstallReport {
        target_volume: target_vol,
        raid_level: plan.raid_level,
        raid_uuid,
        casefold_enabled,
        esp_count: esps.len(),
        simulated: false,
        logs,
    })
}

/// Safe dry-run simulation step generator used when previewing the installer on a host OS
/// (guarantees host drives are NEVER formatted or modified).
pub fn build_preview_steps(plan: &InstallPlan) -> Vec<(f32, String)> {
    let mut steps = Vec::new();
    steps.push((
        0.10,
        tr!(
            "[Предпросмотр] Проверка {} выбранных дисков и очистка старых метаданных...",
            "[Preview] Checking {} selected disks and clearing old metadata...",
            "[Попередній перегляд] Перевірка {} вибраних дисків і очищення старих метаданих...",
            plan.disks.len()
        ),
    ));
    for d in &plan.disks {
        steps.push((
            0.25,
            tr!(
                "[Предпросмотр] sfdisk GPT -> {}: p1=512M UEFI ESP, p2={}",
                "[Preview] sfdisk GPT -> {}: p1=512M UEFI ESP, p2={}",
                "[Попередній перегляд] sfdisk GPT -> {}: p1=512M UEFI ESP, p2={}",
                d.dev_path,
                if plan.raid_level == RaidLevel::Single {
                    "FavorOS Drive C"
                } else {
                    "Linux RAID Member"
                }
            ),
        ));
    }
    if let Some(args) = plan.mdadm_create_args() {
        steps.push((
            0.48,
            tr!(
                "[Предпросмотр] mdadm {}",
                "[Preview] mdadm {}",
                "[Попередній перегляд] mdadm {}",
                args.join(" ")
            ),
        ));
    }
    steps.push((
        0.65,
        tr!(
            "[Предпросмотр] mkfs.ext4 -L FavorOS_C -O casefold {}",
            "[Preview] mkfs.ext4 -L FavorOS_C -O casefold {}",
            "[Попередній перегляд] mkfs.ext4 -L FavorOS_C -O casefold {}",
            plan.target_volume_device()
        ),
    ));
    steps.push((
        0.82,
        tr!(
            "[Предпросмотр] Развёртывание FavorOS 0.5 и профиля C:\\Users\\{} (пароль: {}, автовход: {})",
            "[Preview] Deploying FavorOS 0.5 and profile C:\\Users\\{} (password: {}, auto-login: {})",
            "[Попередній перегляд] Розгортання FavorOS 0.5 і профілю C:\\Users\\{} (пароль: {}, автовхід: {})",
            plan.user_name,
            if plan.has_password() {
                pick("задан (SHA-256)", "set (SHA-256)", "задано (SHA-256)")
            } else {
                pick("не задан", "not set", "не задано")
            },
            if plan.auto_login { pick("вкл", "on", "увімк") } else { pick("выкл", "off", "вимк") }
        ),
    ));
    steps.push((
        0.95,
        tr!(
            "[Предпросмотр] Зеркалирование UEFI-загрузчика на {} ESP-раздел(ов)...",
            "[Preview] Mirroring the UEFI bootloader to {} ESP partition(s)...",
            "[Попередній перегляд] Дзеркалювання UEFI-завантажувача на {} ESP-розділ(ів)...",
            plan.disks.len()
        ),
    ));
    steps.push((
        1.0,
        tr!(
            "Готово! (Режим предпросмотра: реальные диски хоста не изменены. В Live FavorOS: {})",
            "Done! (Preview mode: the host's real disks were not changed. In Live FavorOS: {})",
            "Готово! (Режим попереднього перегляду: реальні диски хоста не змінено. У Live FavorOS: {})",
            if is_live_favor_environment() {
                pick("реальная запись", "real write", "реальний запис")
            } else {
                pick("защищено", "protected", "захищено")
            }
        ),
    ));
    steps
}

/// Copies a file and makes sure all of it is on the disk: same length as the source, flushed.
/// A short copy (read error on the install medium, lost writes) must fail the install instead of
/// leaving a system that does not boot.
/// The line shown while a box is unpacked.
pub(crate) fn extras_step(id: &str) -> String {
    let name = match id {
        "ubuntu" => "Ubuntu",
        "fedora" => "Fedora",
        _ => "Arch Linux",
    };
    tr!("Программы {}: подготовка...", "{} programs: getting ready...", "Програми {}: підготовка...", name)
}

fn copy_verified(src: &Path, dst: &Path) -> Result<(), String> {
    use std::io::{Read, Write};
    let want = fs::metadata(src).map_err(|e| e.to_string())?.len();
    let mut from = fs::File::open(src).map_err(|e| e.to_string())?;
    let mut to = fs::File::create(dst).map_err(|e| e.to_string())?;
    let mut buf = vec![0u8; 4 << 20];
    let mut done = 0u64;
    loop {
        let n = from.read(&mut buf).map_err(|e| format!("read at {done}: {e}"))?;
        if n == 0 {
            break;
        }
        to.write_all(&buf[..n]).map_err(|e| format!("write at {done}: {e}"))?;
        done += n as u64;
    }
    to.sync_all().map_err(|e| format!("flush: {e}"))?;
    let have = fs::metadata(dst).map_err(|e| e.to_string())?.len();
    if done != want || have != want {
        return Err(format!("copied {have} of {want} bytes"));
    }
    Ok(())
}

fn run_cmd(prog: &str, args: &[&str]) -> Result<String, String> {
    let out = Command::new(prog)
        .args(args)
        .output()
        .map_err(|e| {
            tr!(
                "Не удалось запустить {0}: {1}",
                "Failed to start {0}: {1}",
                "Не вдалося запустити {0}: {1}"
            , prog, e)
        })?;
    if out.status.success() {
        Ok(String::from_utf8_lossy(&out.stdout).into_owned())
    } else {
        let err = String::from_utf8_lossy(&out.stderr);
        let stdout = String::from_utf8_lossy(&out.stdout);
        Err(tr!("{1} {} завершился с ошибкой: {2} {3}", "{1} {} failed: {2} {3}", "{1} {} завершився з помилкою: {2} {3}", format!("{:?}", args), prog, err, stdout))
    }
}

fn run_cmd_stdin(prog: &str, args: &[&str], stdin_data: &str) -> Result<(), String> {
    let mut child = Command::new(prog)
        .args(args)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .map_err(|e| {
            tr!(
                "Не удалось запустить {0}: {1}",
                "Failed to start {0}: {1}",
                "Не вдалося запустити {0}: {1}"
            , prog, e)
        })?;
    if let Some(mut stdin) = child.stdin.take() {
        stdin
            .write_all(stdin_data.as_bytes())
            .map_err(|e| format!("stdin {prog}: {e}"))?;
    }
    let out = child
        .wait_with_output()
        .map_err(|e| format!("wait {prog}: {e}"))?;
    if out.status.success() {
        Ok(())
    } else {
        Err(tr!(
            "{1} ошибка: {}",
            "{1} error: {}",
            "{1} помилка: {}",
            String::from_utf8_lossy(&out.stderr), prog
        ))
    }
}

fn wait_for_paths(paths: &[String], retries: usize) -> Result<(), String> {
    for _ in 0..retries {
        if paths.iter().all(|p| Path::new(p).exists()) {
            return Ok(());
        }
        crate::manual::refresh_devices();
        thread::sleep(Duration::from_millis(100));
    }
    let missing: Vec<&str> = paths
        .iter()
        .filter(|p| !Path::new(p).exists())
        .map(|s| s.as_str())
        .collect();
    Err(tr!(
        "Устройства не появились: {}",
        "Devices did not appear: {}",
        "Пристрої не з'явилися: {}",
        missing.join(", ")
    ))
}

/// Освобождает диски перед разметкой: отмонтирует всё, что на них смонтировано,
/// и останавливает RAID-массивы (md127 и т.п.), собранные из их разделов.
pub(crate) fn release_disks(disks: &[String]) {
    let bases: Vec<String> = disks
        .iter()
        .map(|d| d.trim_start_matches("/dev/").to_string())
        .collect();
    let on_target = |name: &str| bases.iter().any(|b| name.starts_with(b.as_str()));

    // RAID-массивы, в которые входят разделы целевых дисков
    let mut md_devs = Vec::new();
    if let Ok(entries) = fs::read_dir("/sys/block") {
        for e in entries.flatten() {
            let name = e.file_name().to_string_lossy().into_owned();
            if !name.starts_with("md") {
                continue;
            }
            let uses_target = fs::read_dir(e.path().join("slaves"))
                .map(|sl| sl.flatten().any(|s| on_target(&s.file_name().to_string_lossy())))
                .unwrap_or(false);
            if uses_target {
                md_devs.push(format!("/dev/{name}"));
            }
        }
    }

    // Отмонтировать (с конца, чтобы вложенные точки ушли первыми)
    let mounts = fs::read_to_string("/proc/mounts").unwrap_or_default();
    let mut targets: Vec<String> = mounts
        .lines()
        .filter_map(|l| {
            let mut it = l.split_whitespace();
            let src = it.next()?;
            let mnt = it.next()?;
            let dev = src.trim_start_matches("/dev/");
            let hit = on_target(dev) || md_devs.iter().any(|m| m == src);
            hit.then(|| mnt.replace("\\040", " "))
        })
        .collect();
    targets.reverse();
    for mnt in targets {
        let _ = Command::new("umount").arg(&mnt).output();
        let _ = Command::new("umount").args(["-l", &mnt]).output();
    }
    let swaps = fs::read_to_string("/proc/swaps").unwrap_or_default();
    for l in swaps.lines().skip(1) {
        if let Some(src) = l.split_whitespace().next() {
            if on_target(src.trim_start_matches("/dev/")) {
                let _ = Command::new("swapoff").arg(src).output();
            }
        }
    }

    for md in &md_devs {
        let _ = Command::new("mdadm").args(["--stop", md]).output();
    }
    crate::manual::refresh_devices();
}

/// Пути существующих разделов диска (по /sys/block/<disk>/).
pub(crate) fn existing_partitions(disk: &str) -> Vec<String> {
    let base = disk.trim_start_matches("/dev/");
    let mut out = Vec::new();
    if let Ok(entries) = fs::read_dir(format!("/sys/block/{base}")) {
        for e in entries.flatten() {
            let name = e.file_name().to_string_lossy().into_owned();
            if name.starts_with(base) && e.path().join("partition").exists() {
                out.push(format!("/dev/{name}"));
            }
        }
    }
    out.sort();
    out
}

/// Затирает первые 4 МиБ раздела (подписи ФС/RAID в начале).
pub(crate) fn zero_head(dev: &str) {
    let _ = Command::new("dd")
        .args(["if=/dev/zero", &format!("of={dev}"), "bs=1M", "count=4", "conv=fsync"])
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .status();
}

/// Kernel arguments for a silent boot: messages go to the serial port only, the screen keeps
/// the firmware logo until favor-splash draws (fbcon never owns the first console).
// The screen (tty0) must be the last console = /dev/console: on laptops ttyS0 often exists without a
// wired UART, its buffer never drains and the first console write blocks boot forever.
pub const QUIET_ARGS: &str = "console=ttyS0 console=tty0 quiet loglevel=0 rd.udev.log_level=0 vt.global_cursor_default=0 fbcon=vc:2-6 udev.log_priority=3";

/// Kernel argument unlocking AMD GPU powerplay overclocking / undervolting features (e.g. LACT).
pub const AMDGPU_OVERCLOCK_ARG: &str = "amdgpu.ppfeaturemask=0xffffffff";

/// Default kernel command line for an installed FavorOS system, with optional extra arguments.
pub fn installed_kernel_cmdline(extra: &[&str]) -> String {
    let mut cmdline = format!("{QUIET_ARGS} rdinit=/init favoros.installed=auto");
    for &arg in extra {
        cmdline = set_kernel_cmdline_param(&cmdline, arg, true);
    }
    cmdline
}

/// Checks whether a kernel command line contains the exact whitespace-delimited token `param`.
pub fn kernel_cmdline_has_param(cmdline: &str, param: &str) -> bool {
    !param.is_empty() && cmdline.split_whitespace().any(|tok| tok == param)
}

/// Adds or removes a kernel command-line parameter (`key=value` or bare flag), deduplicating any
/// previous assignment to the same key.
pub fn set_kernel_cmdline_param(cmdline: &str, param: &str, enabled: bool) -> String {
    let param = param.trim();
    if param.is_empty() {
        return cmdline.split_whitespace().collect::<Vec<_>>().join(" ");
    }
    let key_prefix = param.split_once('=').map(|(k, _)| format!("{k}="));
    let mut tokens: Vec<&str> = cmdline
        .split_whitespace()
        .filter(|tok| {
            if *tok == param {
                return false;
            }
            if let Some(prefix) = &key_prefix {
                if tok.starts_with(prefix.as_str()) {
                    return false;
                }
            }
            true
        })
        .collect();
    if enabled {
        tokens.push(param);
    }
    tokens.join(" ")
}

fn is_normal_grub_linux_line(trimmed: &str) -> bool {
    trimmed.starts_with("linux ") && !trimmed.split_whitespace().any(|tok| tok == "favoros.nogui")
}

/// Returns whether the normal (non-recovery) `linux` entry in `grub.cfg` contains `param`.
pub fn grub_cfg_has_param(grub_cfg: &str, param: &str) -> bool {
    for line in grub_cfg.lines() {
        let trimmed = line.trim_start();
        if !is_normal_grub_linux_line(trimmed) {
            continue;
        }
        let rest = trimmed.strip_prefix("linux").unwrap_or("").trim_start();
        let args = rest
            .split_once(char::is_whitespace)
            .map(|(_, a)| a)
            .unwrap_or("");
        if kernel_cmdline_has_param(args, param) {
            return true;
        }
    }
    false
}

/// Adds or removes `param` on the normal (non-recovery) `linux` line(s) in `grub.cfg`.
pub fn update_grub_cfg_param(grub_cfg: &str, param: &str, enabled: bool) -> String {
    let trailing_newline = grub_cfg.ends_with('\n');
    let mut out: Vec<String> = Vec::new();
    for line in grub_cfg.lines() {
        let trimmed = line.trim_start();
        if is_normal_grub_linux_line(trimmed) {
            let indent = &line[..line.len() - trimmed.len()];
            let rest = trimmed.strip_prefix("linux").unwrap_or("").trim_start();
            let (kernel, args) = rest
                .split_once(char::is_whitespace)
                .unwrap_or((rest, ""));
            let new_args = set_kernel_cmdline_param(args, param, enabled);
            if new_args.is_empty() {
                out.push(format!("{indent}linux {kernel}"));
            } else {
                out.push(format!("{indent}linux {kernel} {new_args}"));
            }
        } else {
            out.push(line.to_string());
        }
    }
    let mut joined = out.join("\n");
    if trailing_newline {
        joined.push('\n');
    }
    joined
}

/// Updates `CMDLINE=...` in `favor-boot.cfg` if present.
pub fn update_boot_cfg_param(boot_cfg: &str, param: &str, enabled: bool) -> String {
    let trailing_newline = boot_cfg.ends_with('\n');
    let mut out: Vec<String> = Vec::new();
    for line in boot_cfg.lines() {
        if let Some(args) = line.strip_prefix("CMDLINE=") {
            let new_args = set_kernel_cmdline_param(args, param, enabled);
            out.push(format!("CMDLINE={new_args}"));
        } else {
            out.push(line.to_string());
        }
    }
    let mut joined = out.join("\n");
    if trailing_newline {
        joined.push('\n');
    }
    joined
}

/// GRUB config written to every ESP: no visible menu and no delay; holding Shift shows the
/// menu with the recovery console.
pub fn installed_grub_cfg(raid_ascii: &str) -> String {
    let cmdline = installed_kernel_cmdline(&[]);
    format!(
        "insmod all_video\n\
         insmod keystatus\n\
         set gfxpayload=keep\n\
         set default=0\n\
         set timeout_style=hidden\n\
         set timeout=0\n\
         if keystatus --shift; then\n  set timeout_style=menu\n  set timeout=-1\nfi\n\
         \n\
         menuentry \"FavorOS\" {{\n\
             linux /EFI/FavorOS/vmlinuz-favoros {cmdline}\n\
             initrd /EFI/FavorOS/favor-initramfs.cpio.gz\n\
         }}\n\
         menuentry \"FavorOS — восстановление ({raid_ascii})\" {{\n\
             linux /EFI/FavorOS/vmlinuz-favoros console=ttyS0 console=tty0 loglevel=4 rdinit=/init favoros.installed=auto favoros.nogui\n\
             initrd /EFI/FavorOS/favor-initramfs.cpio.gz\n\
         }}\n"
    )
}

#[cfg(test)]
mod grub_tests {
    use super::*;

    #[test]
    fn silent_boot_config() {
        let c = installed_grub_cfg("RAID 1");
        assert!(c.contains("set timeout=0") && c.contains("timeout_style=hidden") && c.contains("keystatus --shift"));
        let first = c.split("menuentry").nth(1).unwrap();
        assert!(first.contains("quiet") && first.contains("fbcon=vc:2-6"));
        // /dev/console is the screen, never a possibly unwired serial port.
        assert!(first.rfind("console=tty0") > first.rfind("console=ttyS0"));
    }

    #[test]
    fn kernel_param_toggle_in_grub_cfg() {
        let base = installed_grub_cfg("Single Disk");
        assert!(!grub_cfg_has_param(&base, AMDGPU_OVERCLOCK_ARG));

        let enabled = update_grub_cfg_param(&base, AMDGPU_OVERCLOCK_ARG, true);
        assert!(grub_cfg_has_param(&enabled, AMDGPU_OVERCLOCK_ARG));
        // Only the normal boot entry is modified; recovery stays clean.
        let recovery = enabled.split("menuentry").nth(2).unwrap();
        assert!(!recovery.contains(AMDGPU_OVERCLOCK_ARG));

        // Enabling again does not duplicate the parameter.
        let enabled_twice = update_grub_cfg_param(&enabled, AMDGPU_OVERCLOCK_ARG, true);
        assert_eq!(enabled_twice, enabled);

        // Replacing a different ppfeaturemask value replaces it cleanly.
        let other = update_grub_cfg_param(&base, "amdgpu.ppfeaturemask=0xfffd7fff", true);
        let replaced = update_grub_cfg_param(&other, AMDGPU_OVERCLOCK_ARG, true);
        assert_eq!(replaced, enabled);

        // Disabling restores the original grub.cfg exactly.
        let disabled = update_grub_cfg_param(&enabled, AMDGPU_OVERCLOCK_ARG, false);
        assert_eq!(disabled, base);
        assert!(!grub_cfg_has_param(&disabled, AMDGPU_OVERCLOCK_ARG));
    }

    #[test]
    fn boot_cfg_cmdline_update() {
        let base = "TITLE=FavorOS\nCMDLINE=quiet rdinit=/init\nRAID_UUID=none\n";
        let on = update_boot_cfg_param(base, AMDGPU_OVERCLOCK_ARG, true);
        assert!(on.contains("CMDLINE=quiet rdinit=/init amdgpu.ppfeaturemask=0xffffffff\n"));
        let off = update_boot_cfg_param(&on, AMDGPU_OVERCLOCK_ARG, false);
        assert_eq!(off, base);
    }
}


#[cfg(test)]
mod copy_tests {
    use super::*;

    #[test]
    fn verified_copy_is_complete() {
        let d = std::env::temp_dir().join(format!("fi-copy-{}", std::process::id()));
        fs::create_dir_all(&d).unwrap();
        let data: Vec<u8> = (0..(9u32 << 20)).map(|i| (i % 251) as u8).collect();
        fs::write(d.join("a"), &data).unwrap();
        copy_verified(&d.join("a"), &d.join("b")).unwrap();
        assert_eq!(fs::read(d.join("b")).unwrap(), data);
        assert!(copy_verified(&d.join("missing"), &d.join("c")).is_err());
        let _ = fs::remove_dir_all(&d);
    }
}
