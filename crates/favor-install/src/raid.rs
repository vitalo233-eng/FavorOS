//! Zero-fear Disk & RAID Layout Planner for FavorOS Installer.
//!
//! Translates simple user choices (e.g. "2× NVMe -> RAID 0") into exact GPT
//! geometry (mirrored UEFI ESP on every member disk + Linux RAID `md0` with
//! 256 KiB chunking + unified `ext4 casefold` Drive `C:\`), calculating exact
//! usable capacity, performance gain, fault tolerance, and mixed-size warnings.

use crate::storage::{format_capacity, partition_path, PhysicalDisk};
use favor_config::{i18n::pick, tr};

pub const ESP_BYTES: u64 = 512 * 1024 * 1024; // 512 MiB FAT32 UEFI System Partition
pub const SYSTEM_IMAGE_RESERVE_BYTES: u64 = 1024 * 1024 * 1024; // ~1 GiB OS SquashFS + kernel + A/B slot
pub const RAID_CHUNK_KB: u32 = 256; // Optimal 256 KiB stripe size for NVMe SSDs

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RaidLevel {
    Single,
    Raid0,
    Raid1,
    Raid5,
    Raid10,
}

impl RaidLevel {
    pub fn title_ru(self) -> &'static str {
        match self {
            RaidLevel::Single => pick("Обычный диск", "Single disk", "Звичайний диск"),
            RaidLevel::Raid0 => "RAID 0",
            RaidLevel::Raid1 => "RAID 1",
            RaidLevel::Raid5 => "RAID 5",
            RaidLevel::Raid10 => "RAID 10",
        }
    }

    pub fn subtitle_ru(self) -> &'static str {
        match self {
            RaidLevel::Single => pick("Один диск", "One disk", "Один диск"),
            RaidLevel::Raid0 => pick("Максимум скорости", "Maximum speed", "Максимум швидкості"),
            RaidLevel::Raid1 => pick("Зеркало", "Mirror", "Дзеркало"),
            RaidLevel::Raid5 => pick("Скорость и защита", "Speed and protection", "Швидкість і захист"),
            RaidLevel::Raid10 => pick("Скорость и зеркало", "Speed and mirror", "Швидкість і дзеркало"),
        }
    }

    #[allow(dead_code)]
    pub fn description_ru(self) -> &'static str {
        match self {
            RaidLevel::Single => {
                pick("Установка на один диск.", "Install on a single disk.", "Встановлення на один диск.")
            }
            RaidLevel::Raid0 => {
                pick(
                    "Объединяет диски в один быстрый диск C:.",
                    "Combines the disks into one fast drive C:.",
                    "Об'єднує диски в один швидкий диск C:.",
                )
            }
            RaidLevel::Raid1 => {
                pick(
                    "Данные хранятся на каждом диске. Поломка одного не страшна.",
                    "Data is stored on every disk. Losing one is not a problem.",
                    "Дані зберігаються на кожному диску. Поломка одного не страшна.",
                )
            }
            RaidLevel::Raid5 => {
                pick(
                    "Быстрее одного диска и переживает поломку одного из них.",
                    "Faster than one disk and survives the failure of any one of them.",
                    "Швидше за один диск і переживає поломку одного з них.",
                )
            }
            RaidLevel::Raid10 => {
                pick(
                    "Скорость RAID 0 и надёжность RAID 1.",
                    "The speed of RAID 0 and the reliability of RAID 1.",
                    "Швидкість RAID 0 і надійність RAID 1.",
                )
            }
        }
    }

    pub fn mdadm_level(self) -> Option<&'static str> {
        match self {
            RaidLevel::Single => None,
            RaidLevel::Raid0 => Some("0"),
            RaidLevel::Raid1 => Some("1"),
            RaidLevel::Raid5 => Some("5"),
            RaidLevel::Raid10 => Some("10"),
        }
    }

    pub fn min_disks(self) -> usize {
        match self {
            RaidLevel::Single => 1,
            RaidLevel::Raid0 | RaidLevel::Raid1 => 2,
            RaidLevel::Raid5 => 3,
            RaidLevel::Raid10 => 4,
        }
    }

    pub fn from_cli(s: &str) -> Option<Self> {
        match s.trim().to_ascii_lowercase().as_str() {
            "single" | "none" => Some(RaidLevel::Single),
            "0" | "raid0" => Some(RaidLevel::Raid0),
            "1" | "raid1" => Some(RaidLevel::Raid1),
            "5" | "raid5" => Some(RaidLevel::Raid5),
            "10" | "raid10" => Some(RaidLevel::Raid10),
            _ => None,
        }
    }
}

#[derive(Debug, Clone)]
#[allow(dead_code)]
pub struct RaidAssessment {
    pub valid: bool,
    pub validation_error: Option<String>,
    pub raw_total_bytes: u64,
    pub usable_array_bytes: u64,
    pub esp_bytes: u64,
    pub system_bytes: u64,
    pub drive_c_bytes: u64,
    pub speed_label: String,
    pub fault_tolerance_label: String,
    pub caution_note: Option<String>,
    pub size_mismatch_warning: Option<String>,
}

/// Evaluates selected disks + desired RAID level and computes exact capacity, speed,
/// fault tolerance, and human-friendly validation messages.
pub fn assess_storage(disks: &[PhysicalDisk], level: RaidLevel) -> RaidAssessment {
    let n = disks.len();
    let raw_total: u64 = disks.iter().map(|d| d.size_bytes).sum();

    if n == 0 {
        return RaidAssessment {
            valid: false,
            validation_error: Some(tr!("Выберите диск.", "Select a disk.", "Виберіть диск.")),
            raw_total_bytes: 0,
            usable_array_bytes: 0,
            esp_bytes: ESP_BYTES,
            system_bytes: SYSTEM_IMAGE_RESERVE_BYTES,
            drive_c_bytes: 0,
            speed_label: "—".into(),
            fault_tolerance_label: "—".into(),
            caution_note: None,
            size_mismatch_warning: None,
        };
    }

    if disks.iter().any(|d| d.is_live_media) {
        return RaidAssessment {
            valid: false,
            validation_error: Some(
                tr!(
                    "Это установочная флешка — на неё ставить нельзя.",
                    "This is the installation USB drive — you cannot install onto it.",
                    "Це інсталяційна флешка — на неї встановлювати не можна.",
                ),
            ),
            raw_total_bytes: raw_total,
            usable_array_bytes: 0,
            esp_bytes: ESP_BYTES,
            system_bytes: SYSTEM_IMAGE_RESERVE_BYTES,
            drive_c_bytes: 0,
            speed_label: "—".into(),
            fault_tolerance_label: "—".into(),
            caution_note: None,
            size_mismatch_warning: None,
        };
    }

    // Validate disk count for each RAID level
    let count_err = match level {
        RaidLevel::Single if n != 1 => {
            Some(tr!("Выберите один диск.", "Select one disk.", "Виберіть один диск."))
        }
        RaidLevel::Raid0 if n < 2 => {
            Some(tr!(
                "Для RAID 0 выберите минимум 2 диска.",
                "Select at least 2 disks for RAID 0.",
                "Для RAID 0 виберіть щонайменше 2 диски.",
            ))
        }
        RaidLevel::Raid1 if n < 2 => Some(tr!(
            "Для RAID 1 выберите минимум 2 диска.",
            "Select at least 2 disks for RAID 1.",
            "Для RAID 1 виберіть щонайменше 2 диски.",
        )),
        RaidLevel::Raid5 if n < 3 => {
            Some(tr!(
                "Для RAID 5 нужно минимум 3 диска (выбрано: {0}).",
                "RAID 5 needs at least 3 disks (selected: {0}).",
                "Для RAID 5 потрібно щонайменше 3 диски (вибрано: {0}).", n
            ))
        }
        RaidLevel::Raid10 if n < 4 || !n.is_multiple_of(2) => Some(tr!(
            "Для RAID 10 нужно чётное число дисков от 4 (4, 6, 8; выбрано: {0}).",
            "RAID 10 needs an even number of disks, at least 4 (4, 6, 8; selected: {0}).",
            "Для RAID 10 потрібна парна кількість дисків від 4 (4, 6, 8; вибрано: {0}).", n
        )),
        _ => None,
    };

    if let Some(err) = count_err {
        return RaidAssessment {
            valid: false,
            validation_error: Some(err),
            raw_total_bytes: raw_total,
            usable_array_bytes: 0,
            esp_bytes: ESP_BYTES,
            system_bytes: SYSTEM_IMAGE_RESERVE_BYTES,
            drive_c_bytes: 0,
            speed_label: "—".into(),
            fault_tolerance_label: "—".into(),
            caution_note: None,
            size_mismatch_warning: None,
        };
    }

    let min_disk = disks.iter().map(|d| d.size_bytes).min().unwrap_or(0);
    let max_disk = disks.iter().map(|d| d.size_bytes).max().unwrap_or(0);

    // Every disk reserves 512 MiB for the UEFI ESP + ~16 MiB GPT/mdadm metadata alignment
    let per_disk_data = min_disk.saturating_sub(ESP_BYTES + 16 * 1024 * 1024);
    if per_disk_data < 1024 * 1024 * 1024 {
        return RaidAssessment {
            valid: false,
            validation_error: Some(
                tr!(
                    "Слишком маленький диск: требуется минимум 2 ГБ на каждый диск.",
                    "Disk too small: at least 2 GB is required on each disk.",
                    "Замалий диск: потрібно щонайменше 2 ГБ на кожному диску.",
                ),
            ),
            raw_total_bytes: raw_total,
            usable_array_bytes: 0,
            esp_bytes: ESP_BYTES,
            system_bytes: SYSTEM_IMAGE_RESERVE_BYTES,
            drive_c_bytes: 0,
            speed_label: "—".into(),
            fault_tolerance_label: "—".into(),
            caution_note: None,
            size_mismatch_warning: None,
        };
    }

    let n64 = n as u64;
    let usable_array_bytes = match level {
        RaidLevel::Single => per_disk_data,
        RaidLevel::Raid0 => per_disk_data.saturating_mul(n64),
        RaidLevel::Raid1 => per_disk_data,
        RaidLevel::Raid5 => per_disk_data.saturating_mul(n64.saturating_sub(1)),
        RaidLevel::Raid10 => per_disk_data.saturating_mul(n64 / 2),
    };

    let drive_c_bytes = usable_array_bytes.saturating_sub(SYSTEM_IMAGE_RESERVE_BYTES);

    let speed_label = match level {
        RaidLevel::Single => tr!("Обычная", "Normal", "Звичайна"),
        RaidLevel::Raid0 => tr!("до {0}× быстрее", "up to {0}× faster", "до {0}× швидше", n),
        RaidLevel::Raid1 => tr!("чтение до {0}× быстрее", "reads up to {0}× faster", "читання до {0}× швидше", n),
        RaidLevel::Raid5 => tr!(
            "чтение до {}× быстрее",
            "reads up to {}× faster",
            "читання до {}× швидше",
            n.saturating_sub(1)
        ),
        RaidLevel::Raid10 => tr!("до {}× быстрее", "up to {}× faster", "до {}× швидше", n / 2),
    };

    let fault_tolerance_label = match level {
        RaidLevel::Single | RaidLevel::Raid0 => {
            tr!("Данные потеряются", "Data will be lost", "Дані буде втрачено")
        }
        RaidLevel::Raid1 | RaidLevel::Raid5 | RaidLevel::Raid10 => tr!(
            "Система продолжит работать",
            "The system keeps running",
            "Система продовжить працювати"
        ),
    };

    let caution_note = match level {
        RaidLevel::Raid0 => Some(tr!(
            "Если любой из дисков сломается, данные потеряются. Делайте резервные копии.",
            "If any disk fails, the data will be lost. Keep backups.",
            "Якщо будь-який із дисків зламається, дані буде втрачено. Робіть резервні копії.",
        )),
        RaidLevel::Single => None,
        _ => None,
    };

    // Warn nicely if disks in a RAID array differ in capacity by > 5%
    let size_mismatch_warning = if level != RaidLevel::Single && max_disk > min_disk + (min_disk / 20)
    {
        Some(tr!(
            "Выбраны диски разного объёма ({} и {}): массив RAID выравнивается по меньшему диску ({}).",
            "The selected disks differ in size ({} and {}): the RAID array is sized to the smallest disk ({}).",
            "Вибрано диски різного обсягу ({} і {}): масив RAID вирівнюється за меншим диском ({}).",
            format_capacity(min_disk),
            format_capacity(max_disk),
            format_capacity(min_disk)
        ))
    } else {
        None
    };

    RaidAssessment {
        valid: true,
        validation_error: None,
        raw_total_bytes: raw_total,
        usable_array_bytes,
        esp_bytes: ESP_BYTES,
        system_bytes: SYSTEM_IMAGE_RESERVE_BYTES,
        drive_c_bytes,
        speed_label,
        fault_tolerance_label,
        caution_note,
        size_mismatch_warning,
    }
}

#[derive(Debug, Clone)]
pub struct InstallPlan {
    pub disks: Vec<PhysicalDisk>,
    pub raid_level: RaidLevel,
    pub assessment: RaidAssessment,
    pub user_name: String,
    pub hostname: String,
    pub timezone: String,
    pub locale_ru: bool,
    pub dark_mode: bool,
    pub accent_name: String,
    pub gaming_profile: bool,
    pub auto_login: bool,
    /// Salted SHA-256 hash (`favor-sha256:<salt>:<digest>`) or empty when no password is set.
    pub password_hash: String,
    /// Пароль в открытом виде — только чтобы при установке получить хеш для входа в Linux/SSH.
    pub password_plain: String,
    /// FavorOS Shell 2 settings (`system/favor.toml`) chosen in the installer; empty = defaults.
    pub favor_toml: String,
    /// Keyboard layouts for the chosen language (`system/input.conf`); empty = defaults.
    pub input_conf: String,
    /// Ручная разметка (если выбрана) — тогда `disks` содержит один диск.
    pub manual: Option<crate::manual::ManualLayout>,
    /// Account picture chosen in the installer (copied to `system/avatar.png`).
    pub avatar: Option<std::path::PathBuf>,
}

impl InstallPlan {
    /// Generates an exact GPT `sfdisk` script for each target disk:
    /// - Partition 1: 512 MiB FAT32 EFI System Partition (mirrored on every RAID member!)
    /// - Partition 2: Remaining space — Linux RAID GUID (for RAID) or Linux Filesystem GUID (Single)
    pub fn sfdisk_script_for_disk(&self) -> String {
        let p2_type = if self.raid_level == RaidLevel::Single {
            "0FC63DAF-8483-4772-8E79-3D69D8477DE4" // Linux filesystem
        } else {
            "A19D880F-05FC-4D3B-A006-743F0F84911E" // Linux RAID
        };
        let p2_name = if self.raid_level == RaidLevel::Single {
            "FavorOS Drive C"
        } else {
            "FavorOS RAID Member"
        };
        format!(
            "label: gpt\n\
             start=2M, size=512M, type=C12A7328-F81F-11D2-BA4B-00A0C93EC93B, name=\"FavorOS EFI\"\n\
             type={p2_type}, name=\"{p2_name}\"\n\
             start=1M, size=1M, type=21686148-6449-6E6F-744E-656564454649, name=\"FavorOS BIOS boot\"\n"
        )
    }

    pub fn esp_partitions(&self) -> Vec<String> {
        self.disks
            .iter()
            .map(|d| partition_path(&d.dev_path, 1))
            .collect()
    }

    pub fn data_partitions(&self) -> Vec<String> {
        self.disks
            .iter()
            .map(|d| partition_path(&d.dev_path, 2))
            .collect()
    }

    pub fn target_volume_device(&self) -> String {
        if self.raid_level == RaidLevel::Single {
            self.data_partitions()
                .into_iter()
                .next()
                .unwrap_or_else(|| "/dev/nvme0n1p2".into())
        } else {
            "/dev/md0".into()
        }
    }

    /// Generates exact `mdadm --create` arguments for RAID 0 / 1 / 5 / 10.
    pub fn mdadm_create_args(&self) -> Option<Vec<String>> {
        let lvl = self.raid_level.mdadm_level()?;
        let parts = self.data_partitions();
        let mut args = vec![
            "--create".into(),
            "/dev/md0".into(),
            "--level".into(),
            lvl.into(),
            "--raid-devices".into(),
            parts.len().to_string(),
            "--metadata=1.2".into(),
            "--name=FavorOS_RAID".into(),
            "--homehost=FavorOS-PC".into(),
            "--force".into(),
            "--run".into(),
        ];
        if matches!(
            self.raid_level,
            RaidLevel::Raid0 | RaidLevel::Raid5 | RaidLevel::Raid10
        ) {
            args.push(format!("--chunk={RAID_CHUNK_KB}"));
        }
        args.extend(parts);
        Some(args)
    }

    /// Clean IANA timezone name (strips optional UI suffix such as `" (UTC+2)"`).
    pub fn clean_timezone(&self) -> String {
        self.timezone
            .split_whitespace()
            .next()
            .filter(|s| !s.is_empty())
            .unwrap_or("Europe/Moscow")
            .to_string()
    }

    pub fn has_password(&self) -> bool {
        !self.password_hash.trim().is_empty()
    }

    /// Generates `/system/favor-install.toml` persisted on the installed volume.
    pub fn render_install_config_toml(&self, raid_uuid: Option<&str>) -> String {
        let members: Vec<String> = self
            .disks
            .iter()
            .map(|d| format!("\"{}\"", d.dev_path))
            .collect();
        format!(
            "# FavorOS Installed System Configuration\n\
             version = \"0.5.0\"\n\
             user = \"{}\"\n\
             hostname = \"{}\"\n\
             timezone = \"{}\"\n\
             locale = \"{}\"\n\
             theme = \"{}\"\n\
             profile = \"{}\"\n\
             auto_login = {}\n\
             password_hash = \"{}\"\n\
             linux_password_hash = \"{}\"\n\n\
             [storage]\n\
             raid_level = \"{}\"\n\
             target_volume = \"{}\"\n\
             raid_uuid = \"{}\"\n\
             chunk_kb = {}\n\
             members = [{}]\n",
            self.user_name.replace('"', ""),
            self.hostname.replace('"', ""),
            self.clean_timezone().replace('"', ""),
            if self.locale_ru { "ru_RU.UTF-8" } else { "en_US.UTF-8" },
            if self.dark_mode { "dark" } else { "light" },
            if self.gaming_profile { "gaming" } else { "balanced" },
            self.auto_login,
            self.password_hash.replace('"', ""),
            crate::auth::linux_crypt(&self.password_plain).unwrap_or_default(),
            self.raid_level.title_ru(),
            self.target_volume_device(),
            raid_uuid.unwrap_or(""),
            if self.raid_level == RaidLevel::Single { 0 } else { RAID_CHUNK_KB },
            members.join(", ")
        )
    }

    /// Generates initial `/system/favor-settings.toml` for `favor-shell` on first boot.
    /// Intentionally omits `live_wallpaper` so first boot auto-detects target GPU acceleration.
    pub fn render_initial_settings_toml(&self) -> String {
        let accent = if matches!(
            self.accent_name.as_str(),
            "Ocean" | "Violet" | "Emerald" | "Coral"
        ) {
            self.accent_name.as_str()
        } else {
            "Ocean"
        };
        let power = if self.gaming_profile {
            "performance"
        } else {
            "power-saver"
        };
        format!(
            "# FavorOS v0.5 Initial System Settings (generated by favor-installer)\n\
             dark_mode = {}\n\
             accent = \"{}\"\n\
             user_name = \"{}\"\n\
             auto_login = {}\n\
             password_hash = \"{}\"\n\
             hostname = \"{}\"\n\
             timezone = \"{}\"\n\
             power_profile = \"{}\"\n",
            self.dark_mode,
            accent,
            self.user_name.replace('"', ""),
            self.auto_login,
            self.password_hash.replace('"', ""),
            self.hostname.replace('"', ""),
            self.clean_timezone().replace('"', ""),
            power,
        )
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::storage::DiskBus;

    fn mk_nvme(idx: usize, gib: u64) -> PhysicalDisk {
        PhysicalDisk {
            name: format!("nvme{idx}n1"),
            dev_path: format!("/dev/nvme{idx}n1"),
            model: format!("Test NVMe {idx}"),
            serial: format!("SER{idx}"),
            size_bytes: gib * 1024 * 1024 * 1024,
            bus: DiskBus::Nvme,
            removable: false,
            is_live_media: false,
            existing_partitions: 0,
        }
    }

    #[test]
    fn raid0_across_two_nvme_doubles_capacity_and_builds_valid_mdadm_plan() {
        let disks = vec![mk_nvme(0, 1000), mk_nvme(1, 1000)];
        let a = assess_storage(&disks, RaidLevel::Raid0);
        assert!(a.valid);
        assert!(a.size_mismatch_warning.is_none());
        // ~2000 GiB minus 2×512 MiB ESP minus 1 GiB OS reserve
        assert!(a.drive_c_bytes > 1995 * 1024 * 1024 * 1024);

        let plan = InstallPlan {
            disks,
            raid_level: RaidLevel::Raid0,
            assessment: a,
            user_name: "Alex".into(),
            hostname: "FavorOS-NVMe".into(),
            timezone: "Europe/Moscow (UTC+3)".into(),
            locale_ru: true,
            dark_mode: true,
            accent_name: "Violet".into(),
            gaming_profile: true,
            auto_login: false,
            password_hash: "favor-sha256:0123456789abcdef:deadbeef".into(),
            password_plain: String::new(),
            favor_toml: String::new(),
            input_conf: String::new(),
            manual: None,
            avatar: None,
        };
        assert_eq!(plan.esp_partitions(), vec!["/dev/nvme0n1p1", "/dev/nvme1n1p1"]);
        assert_eq!(plan.data_partitions(), vec!["/dev/nvme0n1p2", "/dev/nvme1n1p2"]);
        assert_eq!(plan.target_volume_device(), "/dev/md0");
        assert!(plan.has_password());
        assert_eq!(plan.clean_timezone(), "Europe/Moscow");

        let install_toml = plan.render_install_config_toml(Some("abcd-1234"));
        assert!(install_toml.contains("auto_login = false"));
        assert!(install_toml.contains("password_hash = \"favor-sha256:0123456789abcdef:deadbeef\""));
        assert!(install_toml.contains("timezone = \"Europe/Moscow\""));

        let settings_toml = plan.render_initial_settings_toml();
        assert!(settings_toml.contains("user_name = \"Alex\""));
        assert!(settings_toml.contains("auto_login = false"));
        assert!(settings_toml.contains("password_hash = \"favor-sha256:0123456789abcdef:deadbeef\""));
        assert!(settings_toml.contains("accent = \"Violet\""));
        assert!(!settings_toml.contains("live_wallpaper"));

        let md_args = plan.mdadm_create_args().unwrap();
        assert!(md_args.contains(&"0".to_string()));
        assert!(md_args.contains(&"--chunk=256".to_string()));
        assert!(md_args.contains(&"/dev/nvme0n1p2".to_string()));
        assert!(md_args.contains(&"/dev/nvme1n1p2".to_string()));
    }

    #[test]
    fn validates_raid1_raid5_raid10_and_mixed_disk_sizes() {
        let d2 = vec![mk_nvme(0, 500), mk_nvme(1, 1000)];
        let r1 = assess_storage(&d2, RaidLevel::Raid1);
        assert!(r1.valid);
        assert!(r1.size_mismatch_warning.is_some());
        assert!(r1.usable_array_bytes < 500 * 1024 * 1024 * 1024);

        // RAID 5 requires >= 3 disks
        assert!(!assess_storage(&d2, RaidLevel::Raid5).valid);
        let d3 = vec![mk_nvme(0, 1000), mk_nvme(1, 1000), mk_nvme(2, 1000)];
        let r5 = assess_storage(&d3, RaidLevel::Raid5);
        assert!(r5.valid);
        assert!(r5.usable_array_bytes > 1990 * 1024 * 1024 * 1024);

        // RAID 10 requires >= 4 even disks
        assert!(!assess_storage(&d3, RaidLevel::Raid10).valid);
        let d4 = vec![mk_nvme(0, 1000), mk_nvme(1, 1000), mk_nvme(2, 1000), mk_nvme(3, 1000)];
        let r10 = assess_storage(&d4, RaidLevel::Raid10);
        assert!(r10.valid);
        assert!(r10.usable_array_bytes > 1990 * 1024 * 1024 * 1024);
    }
}
