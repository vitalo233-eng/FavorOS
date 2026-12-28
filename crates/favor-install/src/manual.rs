//! Ручная разметка диска: чтение текущих разделов, план изменений и его применение.
//!
//! Пользователь выбирает один диск и для него:
//! - удаляет ненужные разделы (или очищает диск целиком — новая таблица GPT);
//! - назначает существующий раздел загрузочным (EFI) и/или диском C:;
//! - создаёт новые разделы в свободном месте.
//!
//! Остальные разделы (например, Windows) не трогаются.

use crate::storage::{format_capacity, partition_path, PhysicalDisk};
use favor_config::{i18n::pick, tr};
use std::collections::{BTreeMap, BTreeSet};
use std::fs::{self, File};
use std::io::{Read, Seek, SeekFrom};

pub const MIB: u64 = 1024 * 1024;
pub const GIB: u64 = 1024 * MIB;
pub const ESP_NEW_BYTES: u64 = 512 * MIB;
pub const MIN_SYSTEM_BYTES: u64 = 16 * GIB;
const MIN_ESP_BYTES: u64 = 100 * MIB;
const MIN_GAP_BYTES: u64 = 16 * MIB;

pub const GUID_ESP: &str = "C12A7328-F81F-11D2-BA4B-00A0C93EC93B";
pub const GUID_LINUX: &str = "0FC63DAF-8483-4772-8E79-3D69D8477DE4";
/// GPT-имя раздела C:, по нему загрузчик находит установленную систему.
pub const SYSTEM_PART_NAME: &str = "FavorOS Drive C";

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TableKind {
    None,
    Gpt,
    Dos,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PartInfo {
    pub dev: String,
    pub number: u32,
    pub start_bytes: u64,
    pub size_bytes: u64,
    pub fs: String,
    pub label: String,
    pub name: String,
}

impl PartInfo {
    pub fn end_bytes(&self) -> u64 {
        self.start_bytes + self.size_bytes
    }

    /// «NTFS», «FAT32», «ext4», «RAID», «—»
    pub fn fs_label(&self) -> &str {
        if self.fs.is_empty() {
            "—"
        } else {
            &self.fs
        }
    }

    pub fn is_fat(&self) -> bool {
        self.fs.starts_with("FAT")
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DiskLayout {
    pub total_bytes: u64,
    pub table: TableKind,
    pub parts: Vec<PartInfo>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Role {
    Esp,
    System,
}

impl Role {
    pub fn title(self) -> &'static str {
        match self {
            Role::Esp => pick("Загрузочный (EFI)", "Boot (EFI)", "Завантажувальний (EFI)"),
            Role::System => pick("Диск C:", "Drive C:", "Диск C:"),
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct NewPart {
    pub start_bytes: u64,
    pub size_bytes: u64,
    pub role: Role,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Gap {
    pub start_bytes: u64,
    pub size_bytes: u64,
}

/// Строка таблицы разметки для отображения (по порядку на диске).
#[derive(Debug, Clone)]
pub enum Row {
    Existing { part: PartInfo, role: Option<Role> },
    Deleted { part: PartInfo },
    New { index: usize, part: NewPart },
    Free { index: usize, gap: Gap },
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ManualLayout {
    pub disk: PhysicalDisk,
    pub probed: DiskLayout,
    /// Очистить диск целиком и создать новую таблицу GPT.
    pub wipe_all: bool,
    pub delete: BTreeSet<u32>,
    pub roles: BTreeMap<u32, Role>,
    pub new_parts: Vec<NewPart>,
    /// Форматировать выбранный существующий загрузочный раздел.
    pub esp_format: bool,
}

impl ManualLayout {
    pub fn new(disk: PhysicalDisk) -> Self {
        let probed = probe_layout(&disk);
        let mut m = Self {
            disk,
            probed,
            wipe_all: false,
            delete: BTreeSet::new(),
            roles: BTreeMap::new(),
            new_parts: Vec::new(),
            esp_format: false,
        };
        // Если на диске уже есть EFI-раздел (например, от Windows) — предлагаем его.
        if let Some(esp) = m
            .probed
            .parts
            .iter()
            .find(|p| p.is_fat() && p.size_bytes >= MIN_ESP_BYTES && p.size_bytes <= 2 * GIB)
        {
            m.roles.insert(esp.number, Role::Esp);
        }
        m
    }

    pub fn kept_parts(&self) -> Vec<&PartInfo> {
        if self.wipe_all {
            return Vec::new();
        }
        self.probed
            .parts
            .iter()
            .filter(|p| !self.delete.contains(&p.number))
            .collect()
    }

    /// Свободные участки с учётом удалённых и новых разделов (выровнены по 1 МиБ).
    pub fn gaps(&self) -> Vec<Gap> {
        let mut used: Vec<(u64, u64)> = self
            .kept_parts()
            .iter()
            .map(|p| (p.start_bytes, p.end_bytes()))
            .chain(self.new_parts.iter().map(|n| (n.start_bytes, n.start_bytes + n.size_bytes)))
            .collect();
        used.sort();
        let disk_end = self.probed.total_bytes.saturating_sub(MIB) / MIB * MIB;
        let mut cursor = MIB;
        let mut gaps = Vec::new();
        for (s, e) in used {
            let gap_end = s / MIB * MIB;
            if gap_end > cursor && gap_end - cursor >= MIN_GAP_BYTES {
                gaps.push(Gap { start_bytes: cursor, size_bytes: gap_end - cursor });
            }
            cursor = cursor.max(e.div_ceil(MIB) * MIB);
        }
        if disk_end > cursor && disk_end - cursor >= MIN_GAP_BYTES {
            gaps.push(Gap { start_bytes: cursor, size_bytes: disk_end - cursor });
        }
        gaps
    }

    pub fn rows(&self) -> Vec<Row> {
        let mut rows: Vec<(u64, Row)> = Vec::new();
        for p in &self.probed.parts {
            if self.wipe_all || self.delete.contains(&p.number) {
                rows.push((p.start_bytes, Row::Deleted { part: p.clone() }));
            } else {
                rows.push((
                    p.start_bytes,
                    Row::Existing { part: p.clone(), role: self.roles.get(&p.number).copied() },
                ));
            }
        }
        for (index, n) in self.new_parts.iter().enumerate() {
            rows.push((n.start_bytes, Row::New { index, part: n.clone() }));
        }
        for (index, g) in self.gaps().into_iter().enumerate() {
            rows.push((g.start_bytes, Row::Free { index, gap: g }));
        }
        // Удалённые показываем рядом со своим местом, но после того, что занимает их место.
        rows.sort_by_key(|(start, r)| (*start, matches!(r, Row::Deleted { .. }) as u8));
        rows.into_iter().map(|(_, r)| r).collect()
    }

    fn clear_role(&mut self, role: Role) {
        self.roles.retain(|_, r| *r != role);
        self.new_parts.retain(|n| n.role != role);
    }

    pub fn set_role(&mut self, number: u32, role: Role) {
        self.clear_role(role);
        self.roles.remove(&number);
        self.roles.insert(number, role);
        if role == Role::Esp {
            let fat = self
                .probed
                .parts
                .iter()
                .find(|p| p.number == number)
                .map(|p| p.is_fat())
                .unwrap_or(false);
            self.esp_format = !fat;
        }
    }

    pub fn unset_role(&mut self, number: u32) {
        self.roles.remove(&number);
    }

    pub fn delete_part(&mut self, number: u32) {
        self.roles.remove(&number);
        self.delete.insert(number);
    }

    pub fn restore_part(&mut self, number: u32) {
        self.delete.remove(&number);
        // Восстановленный раздел мог оказаться под новым — убираем пересекающиеся новые.
        if let Some(p) = self.probed.parts.iter().find(|p| p.number == number).cloned() {
            self.new_parts.retain(|n| {
                n.start_bytes + n.size_bytes <= p.start_bytes || n.start_bytes >= p.end_bytes()
            });
        }
    }

    pub fn set_wipe_all(&mut self, wipe: bool) {
        self.wipe_all = wipe;
        self.new_parts.clear();
        self.roles.clear();
        self.delete.clear();
        if !wipe {
            let fresh = ManualLayout::new(self.disk.clone());
            self.roles = fresh.roles;
        }
    }

    /// Создаёт раздел в свободном участке. `size` = None → всё место участка.
    pub fn create(&mut self, gap_index: usize, role: Role, size: Option<u64>) -> Result<(), String> {
        let gap = self
            .gaps()
            .get(gap_index)
            .cloned()
            .ok_or_else(|| {
                tr!("Свободное место не найдено.", "No free space found.", "Вільне місце не знайдено.")
            })?;
        let want = match role {
            Role::Esp => ESP_NEW_BYTES,
            Role::System => size.unwrap_or(gap.size_bytes),
        };
        let want = (want / MIB * MIB).min(gap.size_bytes);
        if role == Role::Esp && want < ESP_NEW_BYTES {
            return Err(tr!(
                "Для загрузочного раздела нужно 512 МБ свободного места.",
                "The boot partition needs 512 MB of free space.",
                "Для завантажувального розділу потрібно 512 МБ вільного місця."
            ));
        }
        if role == Role::System && want < MIN_SYSTEM_BYTES {
            return Err(tr!(
                "Диску C: нужно минимум 16 ГБ.",
                "Drive C: needs at least 16 GB.",
                "Диску C: потрібно щонайменше 16 ГБ."
            ));
        }
        self.clear_role(role);
        self.new_parts.push(NewPart { start_bytes: gap.start_bytes, size_bytes: want, role });
        self.new_parts.sort_by_key(|n| n.start_bytes);
        Ok(())
    }

    pub fn remove_new(&mut self, index: usize) {
        if index < self.new_parts.len() {
            self.new_parts.remove(index);
        }
    }

    pub fn role_size(&self, role: Role) -> Option<u64> {
        if let Some(n) = self.new_parts.iter().find(|n| n.role == role) {
            return Some(n.size_bytes);
        }
        let num = self.roles.iter().find(|(_, r)| **r == role).map(|(n, _)| *n)?;
        self.probed
            .parts
            .iter()
            .find(|p| p.number == num && !self.delete.contains(&num) && !self.wipe_all)
            .map(|p| p.size_bytes)
    }

    pub fn validate(&self) -> Result<(), String> {
        if self.disk.is_live_media {
            return Err(tr!(
                "Это установочная флешка — на неё ставить нельзя.",
                "This is the installation USB drive — you cannot install onto it.",
                "Це інсталяційна флешка — на неї встановлювати не можна."
            ));
        }
        if self.probed.table == TableKind::Dos && !self.wipe_all {
            return Err(tr!(
                "Диск размечен в старом формате MBR. Чтобы установить FavorOS, очистите диск (будет создана таблица GPT).",
                "The disk uses the old MBR format. To install FavorOS, wipe the disk (a GPT table will be created).",
                "Диск розмічено в старому форматі MBR. Щоб встановити FavorOS, очистьте диск (буде створено таблицю GPT)."
            ));
        }
        let Some(sys) = self.role_size(Role::System) else {
            return Err(tr!(
                "Выберите или создайте раздел для диска C:.",
                "Select or create a partition for drive C:.",
                "Виберіть або створіть розділ для диска C:."
            ));
        };
        if sys < MIN_SYSTEM_BYTES {
            return Err(tr!(
                "Диску C: нужно минимум 16 ГБ.",
                "Drive C: needs at least 16 GB.",
                "Диску C: потрібно щонайменше 16 ГБ."
            ));
        }
        let Some(esp) = self.role_size(Role::Esp) else {
            return Err(tr!(
                "Выберите или создайте загрузочный раздел (EFI, 512 МБ).",
                "Select or create a boot partition (EFI, 512 MB).",
                "Виберіть або створіть завантажувальний розділ (EFI, 512 МБ)."
            ));
        };
        if esp < MIN_ESP_BYTES {
            return Err(tr!(
                "Загрузочный раздел слишком маленький (нужно от 100 МБ).",
                "The boot partition is too small (100 MB or more is needed).",
                "Завантажувальний розділ замалий (потрібно від 100 МБ)."
            ));
        }
        Ok(())
    }

    /// Понятный список изменений для экрана проверки.
    pub fn summary(&self) -> Vec<String> {
        let mut out = Vec::new();
        if self.wipe_all {
            out.push(tr!(
                "Диск будет полностью очищен ({} разделов удалится)",
                "The disk will be wiped completely ({} partitions will be deleted)",
                "Диск буде повністю очищено ({} розділів буде видалено)",
                self.probed.parts.len()
            ));
        }
        for p in &self.probed.parts {
            if !self.wipe_all && self.delete.contains(&p.number) {
                out.push(tr!(
                    "Удалить раздел {} ({}, {})",
                    "Delete partition {} ({}, {})",
                    "Видалити розділ {} ({}, {})",
                    short_dev(&p.dev),
                    p.fs_label(),
                    format_capacity(p.size_bytes)
                ));
            }
        }
        for n in &self.new_parts {
            out.push(tr!(
                "Создать: {} — {}",
                "Create: {} — {}",
                "Створити: {} — {}",
                n.role.title(),
                format_capacity(n.size_bytes)
            ));
        }
        if !self.wipe_all {
            for (num, role) in &self.roles {
                if let Some(p) = self.probed.parts.iter().find(|p| p.number == *num) {
                    let action = match role {
                        Role::System => pick(
                            "отформатировать как диск C:",
                            "format as drive C:",
                            "відформатувати як диск C:",
                        ),
                        Role::Esp if self.esp_format => pick(
                            "отформатировать как загрузочный",
                            "format as boot partition",
                            "відформатувати як завантажувальний",
                        ),
                        Role::Esp => pick(
                            "использовать как загрузочный (без форматирования)",
                            "use as boot partition (no formatting)",
                            "використати як завантажувальний (без форматування)",
                        ),
                    };
                    out.push(tr!(
                        "Раздел {} ({}, {}): {}",
                        "Partition {} ({}, {}): {}",
                        "Розділ {} ({}, {}): {}",
                        short_dev(&p.dev),
                        p.fs_label(),
                        format_capacity(p.size_bytes),
                        action
                    ));
                }
            }
        }
        let untouched = self
            .kept_parts()
            .iter()
            .filter(|p| !self.roles.contains_key(&p.number))
            .count();
        if untouched > 0 {
            out.push(tr!(
                "Остальные разделы не изменятся: {0}",
                "Other partitions left unchanged: {0}",
                "Інші розділи не зміняться: {0}"
            , untouched));
        }
        out
    }
}

pub fn short_dev(dev: &str) -> String {
    dev.trim_start_matches("/dev/").to_string()
}

/// Читает таблицу разделов и файловые системы диска.
pub fn probe_layout(disk: &PhysicalDisk) -> DiskLayout {
    let base = disk.dev_path.trim_start_matches("/dev/").to_string();
    let mut parts = Vec::new();
    if let Ok(entries) = fs::read_dir(format!("/sys/block/{base}")) {
        for e in entries.flatten() {
            let name = e.file_name().to_string_lossy().into_owned();
            let dir = e.path();
            if !name.starts_with(&base) || !dir.join("partition").exists() {
                continue;
            }
            let rd = |f: &str| fs::read_to_string(dir.join(f)).unwrap_or_default().trim().to_string();
            let number: u32 = rd("partition").parse().unwrap_or(0);
            let start: u64 = rd("start").parse().unwrap_or(0);
            let size: u64 = rd("size").parse().unwrap_or(0);
            let part_name = rd("uevent")
                .lines()
                .find_map(|l| l.strip_prefix("PARTNAME=").map(|s| s.to_string()))
                .unwrap_or_default();
            let dev = format!("/dev/{name}");
            let (fs_name, label) = detect_fs(&dev);
            parts.push(PartInfo {
                dev,
                number,
                start_bytes: start * 512,
                size_bytes: size * 512,
                fs: fs_name,
                label,
                name: part_name,
            });
        }
    }
    parts.sort_by_key(|p| p.start_bytes);
    DiskLayout {
        total_bytes: disk.size_bytes,
        table: detect_table(&disk.dev_path),
        parts,
    }
}

fn read_at(f: &mut File, off: u64, len: usize) -> Option<Vec<u8>> {
    f.seek(SeekFrom::Start(off)).ok()?;
    let mut buf = vec![0u8; len];
    f.read_exact(&mut buf).ok()?;
    Some(buf)
}

pub fn detect_table(disk_dev: &str) -> TableKind {
    let Ok(mut f) = File::open(disk_dev) else {
        return TableKind::None;
    };
    for off in [512u64, 4096] {
        if read_at(&mut f, off, 8).as_deref() == Some(b"EFI PART") {
            return TableKind::Gpt;
        }
    }
    match read_at(&mut f, 510, 2) {
        Some(sig) if sig == [0x55, 0xAA] => TableKind::Dos,
        _ => TableKind::None,
    }
}

fn clean_label(raw: &[u8]) -> String {
    String::from_utf8_lossy(raw)
        .trim_matches(|c: char| c == '\0' || c.is_whitespace())
        .to_string()
}

/// Определяет файловую систему по сигнатурам в начале раздела.
pub fn detect_fs(dev: &str) -> (String, String) {
    let Ok(mut f) = File::open(dev) else {
        return (String::new(), String::new());
    };
    let Some(head) = read_at(&mut f, 0, 8192) else {
        return (String::new(), String::new());
    };
    if &head[3..11] == b"NTFS    " {
        return ("NTFS".into(), String::new());
    }
    if &head[3..11] == b"EXFAT   " {
        return ("exFAT".into(), String::new());
    }
    if &head[3..11] == b"-FVE-FS-" {
        return ("BitLocker".into(), String::new());
    }
    if &head[0..6] == b"LUKS\xba\xbe" {
        return ("LUKS".into(), String::new());
    }
    if &head[0..4] == b"XFSB" {
        return ("XFS".into(), clean_label(&head[108..120]));
    }
    if head[1080] == 0x53 && head[1081] == 0xEF {
        let label = clean_label(&head[1144..1160]);
        return ("ext4".into(), label);
    }
    if &head[82..87] == b"FAT32" {
        return ("FAT32".into(), clean_label(&head[71..82]));
    }
    if &head[54..59] == b"FAT16" || &head[54..59] == b"FAT12" {
        return ("FAT16".into(), clean_label(&head[43..54]));
    }
    if head[4096..4100] == [0xfc, 0x4e, 0x2b, 0xa9] {
        return ("RAID".into(), String::new());
    }
    if let Some(sw) = read_at(&mut f, 4086, 10) {
        if sw == b"SWAPSPACE2" || sw == b"SWAP-SPACE" {
            return ("swap".into(), String::new());
        }
    }
    if let Some(b) = read_at(&mut f, 0x10040, 8) {
        if b == b"_BHRfS_M" {
            return ("Btrfs".into(), String::new());
        }
    }
    (String::new(), String::new())
}

/// Куда ставить загрузчик после ручной разметки.
#[derive(Debug, Clone)]
pub struct EspTarget {
    pub dev: String,
    pub disk_dev: String,
    pub part_number: u32,
    /// Раздел уже существовал и не форматировался (например, общий с Windows).
    pub shared: bool,
}

/// Применяет ручную разметку. Возвращает раздел для C: (ещё не отформатирован) и загрузочный.
/// Runs a command with arguments, returning stdout.
pub type RunFn<'a> = &'a dyn Fn(&str, &[&str]) -> Result<String, String>;
/// Runs a command feeding `stdin`.
pub type RunStdinFn<'a> = &'a dyn Fn(&str, &[&str], &str) -> Result<(), String>;

pub fn apply(
    m: &ManualLayout,
    log: &mut dyn FnMut(f32, String),
    run: RunFn,
    run_stdin: RunStdinFn,
    zero_head: &dyn Fn(&str),
) -> Result<(String, EspTarget), String> {
    m.validate()?;
    let disk = m.disk.dev_path.as_str();

    log(0.12, tr!("Подготовка диска {0}...", "Preparing disk {0}...", "Підготовка диска {0}...", disk));
    if m.wipe_all || m.probed.table == TableKind::None {
        for p in &m.probed.parts {
            zero_head(&p.dev);
        }
        run_stdin("sfdisk", &["--force", "--wipe", "always", disk], "label: gpt\n")?;
    } else if !m.delete.is_empty() {
        let mut nums = Vec::new();
        for p in &m.probed.parts {
            if m.delete.contains(&p.number) {
                zero_head(&p.dev);
                nums.push(p.number.to_string());
            }
        }
        let mut args: Vec<&str> = vec!["--force", "--delete", disk];
        args.extend(nums.iter().map(|s| s.as_str()));
        log(
            0.16,
            tr!(
                "Удаление разделов {} на {1}",
                "Deleting partitions {} on {1}",
                "Видалення розділів {} на {1}",
                nums.join(", "), disk
            ),
        );
        run("sfdisk", &args)?;
    }

    for n in &m.new_parts {
        let (guid, name) = match n.role {
            Role::Esp => (GUID_ESP, "FavorOS EFI"),
            Role::System => (GUID_LINUX, SYSTEM_PART_NAME),
        };
        log(
            0.22,
            tr!(
                "Создание раздела: {} ({})",
                "Creating partition: {} ({})",
                "Створення розділу: {} ({})",
                n.role.title(),
                format_capacity(n.size_bytes)
            ),
        );
        let script = format!(
            "start={}MiB, size={}MiB, type={guid}, name=\"{name}\"\n",
            n.start_bytes / MIB,
            n.size_bytes / MIB
        );
        run_stdin("sfdisk", &["--force", "--append", disk], &script)?;
    }

    refresh_devices();

    // Номера новых разделов узнаём по их началу на диске.
    let mut fresh = probe_layout(&m.disk);
    for _ in 0..40 {
        let all_found = m
            .new_parts
            .iter()
            .all(|n| fresh.parts.iter().any(|p| p.start_bytes == n.start_bytes));
        if all_found {
            break;
        }
        std::thread::sleep(std::time::Duration::from_millis(250));
        refresh_devices();
        fresh = probe_layout(&m.disk);
    }
    let resolve = |role: Role| -> Result<(u32, bool), String> {
        if let Some(n) = m.new_parts.iter().find(|n| n.role == role) {
            return fresh
                .parts
                .iter()
                .find(|p| p.start_bytes == n.start_bytes)
                .map(|p| (p.number, true))
                .ok_or_else(|| {
                    tr!(
                        "Новый раздел «{}» не появился в системе.",
                        "The new partition \"{}\" did not appear in the system.",
                        "Новий розділ «{}» не з'явився в системі.",
                        role.title()
                    )
                });
        }
        m.roles
            .iter()
            .find(|(_, r)| **r == role)
            .map(|(num, _)| (*num, false))
            .ok_or_else(|| {
                tr!(
                    "Не выбран раздел «{}».",
                    "No partition selected for \"{}\".",
                    "Не вибрано розділ «{}».",
                    role.title()
                )
            })
    };
    let (sys_num, _) = resolve(Role::System)?;
    let (esp_num, esp_new) = resolve(Role::Esp)?;
    let sys_dev = partition_path(disk, sys_num as u8);
    let esp_dev = partition_path(disk, esp_num as u8);
    let sys_num_s = sys_num.to_string();
    let esp_num_s = esp_num.to_string();

    // Тип и имя раздела C: — по имени загрузчик находит систему.
    let _ = run("sfdisk", &["--force", "--part-type", disk, &sys_num_s, GUID_LINUX]);
    let _ = run("sfdisk", &["--force", "--part-label", disk, &sys_num_s, SYSTEM_PART_NAME]);
    // Старые разделы с тем же именем (прежние установки) переименовываем.
    for p in &fresh.parts {
        if p.number != sys_num && p.name == SYSTEM_PART_NAME {
            let n = p.number.to_string();
            let _ = run("sfdisk", &["--force", "--part-label", disk, &n, "FavorOS old"]);
        }
    }

    let format_esp = esp_new || m.esp_format;
    if format_esp {
        let _ = run("sfdisk", &["--force", "--part-type", disk, &esp_num_s, GUID_ESP]);
    }
    refresh_devices();

    zero_head(&sys_dev);
    if format_esp {
        log(
            0.34,
            tr!(
                "Форматирование загрузочного раздела {0}",
                "Formatting boot partition {0}",
                "Форматування завантажувального розділу {0}"
            , esp_dev),
        );
        zero_head(&esp_dev);
        run("mkfs.vfat", &["-F", "32", "-n", "FAVOROS_EFI", &esp_dev])?;
    }

    Ok((
        sys_dev,
        EspTarget {
            dev: esp_dev,
            disk_dev: disk.to_string(),
            part_number: esp_num,
            shared: !format_esp,
        },
    ))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::storage::DiskBus;

    fn disk(gib: u64) -> PhysicalDisk {
        PhysicalDisk {
            name: "nvme0n1".into(),
            dev_path: "/dev/nvme0n1".into(),
            model: "Test".into(),
            serial: String::new(),
            size_bytes: gib * GIB,
            bus: DiskBus::Nvme,
            removable: false,
            is_live_media: false,
            existing_partitions: 0,
        }
    }

    fn part(n: u32, start_mib: u64, size_mib: u64, fs: &str) -> PartInfo {
        PartInfo {
            dev: format!("/dev/nvme0n1p{n}"),
            number: n,
            start_bytes: start_mib * MIB,
            size_bytes: size_mib * MIB,
            fs: fs.into(),
            label: String::new(),
            name: String::new(),
        }
    }

    fn layout(parts: Vec<PartInfo>) -> ManualLayout {
        let d = disk(100);
        ManualLayout {
            probed: DiskLayout { total_bytes: d.size_bytes, table: TableKind::Gpt, parts },
            disk: d,
            wipe_all: false,
            delete: BTreeSet::new(),
            roles: BTreeMap::new(),
            new_parts: Vec::new(),
            esp_format: false,
        }
    }

    #[test]
    fn dual_boot_keeps_windows_and_reuses_esp() {
        // EFI 100 МБ + MSR 16 МБ + Windows 50 ГБ, остальное свободно
        let mut m = layout(vec![
            part(1, 1, 100, "FAT32"),
            part(2, 101, 16, ""),
            part(3, 117, 50 * 1024, "NTFS"),
        ]);
        m.set_role(1, Role::Esp);
        assert!(!m.esp_format, "существующий FAT32 EFI не форматируем");
        let gaps = m.gaps();
        assert_eq!(gaps.len(), 1);
        m.create(0, Role::System, None).unwrap();
        assert!(m.validate().is_ok());
        assert!(m.summary().iter().any(|s| s.contains("без форматирования")));
        assert!(m.summary().iter().any(|s| s.contains("не изменятся")));
    }

    #[test]
    fn deleting_partition_frees_space_and_roles_are_unique() {
        let mut m = layout(vec![part(1, 1, 512, "FAT32"), part(2, 513, 20 * 1024, "ext4")]);
        m.set_role(2, Role::System);
        m.set_role(1, Role::Esp);
        assert!(m.validate().is_ok());
        m.delete_part(2);
        assert!(m.validate().is_err());
        assert_eq!(m.gaps()[0].start_bytes, 513 * MIB);
        m.create(0, Role::System, Some(30 * GIB)).unwrap();
        assert_eq!(m.role_size(Role::System), Some(30 * GIB));
        // Повторное назначение роли убирает её у прежнего раздела
        m.restore_part(2);
        assert!(m.new_parts.is_empty(), "восстановленный раздел вытесняет новый на его месте");
        m.set_role(2, Role::System);
        assert_eq!(m.roles.values().filter(|r| **r == Role::System).count(), 1);
    }

    #[test]
    fn mbr_disk_requires_wipe_and_small_c_rejected() {
        let mut m = layout(vec![part(1, 1, 1024, "NTFS")]);
        m.probed.table = TableKind::Dos;
        assert!(m.validate().unwrap_err().contains("MBR"));
        m.set_wipe_all(true);
        assert_eq!(m.gaps().len(), 1);
        m.create(0, Role::Esp, None).unwrap();
        assert!(m.create(0, Role::System, Some(2 * GIB)).is_err());
        m.create(0, Role::System, None).unwrap();
        assert!(m.validate().is_ok());
    }
}

/// New partitions appear in /dev: udevd creates the nodes (wait for it), mdev on old images.
pub(crate) fn refresh_devices() {
    use std::process::{Command, Stdio};
    if std::path::Path::new("/usr/bin/udevadm").exists() {
        let _ = Command::new("/usr/bin/udevadm").args(["settle", "--timeout=5"]).stdout(Stdio::null()).stderr(Stdio::null()).status();
    } else if std::path::Path::new("/bin/mdev").exists() {
        let _ = Command::new("/bin/mdev").arg("-s").status();
    }
}
