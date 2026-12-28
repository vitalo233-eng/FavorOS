//! Settings → Disks page: fills the UI from [`crate::disks`] and runs changes and the speed
//! test in the background.

use crate::diskbench::{self, Event, Target};
use crate::disks::{self, Disk, Segment, Snapshot, MIB};
use crate::{BenchCell, DiskCard, DiskSeg, InfoRow, PickItem, RaidCard, RaidChip, SettingsWindow};
use slint::{ComponentHandle, ModelRc, SharedString, VecModel, Weak};
use std::cell::RefCell;
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;

fn tr(ru: &str, en: &str, uk: &str) -> String {
    favor_config::i18n::pick(ru, en, uk).to_string()
}

fn bg<T: Send + 'static>(
    weak: Weak<SettingsWindow>,
    work: impl FnOnce() -> T + Send + 'static,
    done: impl FnOnce(&SettingsWindow, T) + Send + 'static,
) {
    std::thread::spawn(move || {
        let result = work();
        let _ = slint::invoke_from_event_loop(move || {
            if let Some(ui) = weak.upgrade() {
                done(&ui, result);
            }
        });
    });
}

/// Sizes the way the file manager shows them (binary units).
pub fn human(bytes: u64) -> String {
    let units = [tr("Б", "B", "Б"), tr("КБ", "KB", "КБ"), tr("МБ", "MB", "МБ"), tr("ГБ", "GB", "ГБ"), tr("ТБ", "TB", "ТБ")];
    let mut v = bytes as f64;
    let mut i = 0;
    while v >= 1024.0 && i < units.len() - 1 {
        v /= 1024.0;
        i += 1;
    }
    if i == 0 || v >= 100.0 {
        format!("{:.0} {}", v, units[i])
    } else {
        format!("{:.1} {}", v, units[i]).replace('.', decimal_sep())
    }
}

fn decimal_sep() -> &'static str {
    match favor_config::i18n::lang() {
        "ru" | "uk" => ",",
        "en" => ".",
        _ => favor_config::i18n::cldr("@decimal").unwrap_or("."),
    }
}

fn fs_name(fs: &str) -> String {
    match fs {
        "" => tr("не размечен", "unformatted", "не розмічений"),
        "vfat" => "FAT32".into(),
        "exfat" => "exFAT".into(),
        "ntfs" => "NTFS".into(),
        "f2fs" => "F2FS".into(),
        "jfs" => "JFS".into(),
        "nilfs2" => "NILFS2".into(),
        "udf" => "UDF".into(),
        "hfsplus" => "HFS+".into(),
        "linux_raid_member" => "RAID".into(),
        "swap" => tr("подкачка", "swap", "підкачка"),
        other => other.to_string(),
    }
}

/// "3 раздела", "5 partitions": the plural the language needs.
fn parts_word(n: usize) -> String {
    let slavic = |one: &str, few: &str, many: &str| {
        let (m10, m100) = (n % 10, n % 100);
        let w = if m10 == 1 && m100 != 11 {
            one
        } else if (2..=4).contains(&m10) && !(12..=14).contains(&m100) {
            few
        } else {
            many
        };
        format!("{n} {w}")
    };
    match favor_config::i18n::pick("ru", "en", "uk") {
        "ru" => slavic("раздел", "раздела", "разделов"),
        "uk" => slavic("розділ", "розділи", "розділів"),
        _ if n == 1 => favor_config::tr!("{} раздел", "{} partition", "{} розділ", n),
        _ => favor_config::tr!("{} разделов", "{} partitions", "{} розділів", n),
    }
}

fn fs_color(fs: &str) -> i32 {
    match fs {
        "ext2" | "ext3" | "ext4" => 1,
        "ntfs" => 2,
        "vfat" | "exfat" => 3,
        "linux_raid_member" => 4,
        "swap" => 5,
        "btrfs" | "xfs" => 6,
        _ => 7,
    }
}

#[derive(Debug, Clone)]
enum Sheet {
    Create { disk: String, start: u64, max: u64 },
    Format { path: String },
    Resize { disk: String, number: u32, min: u64, max: u64 },
    Rename { path: String, fs: String },
    Table { disk: String },
    Delete { disk: String, number: u32 },
    RaidCreate { cands: Vec<(String, u64, String)>, checked: Vec<bool> },
    RaidAdd { raid: String, cands: Vec<(String, u64, String)>, chosen: Option<usize> },
    RaidDelete { raid: String },
    RaidRemove { raid: String, member: String },
    Repair { path: String, fs: String, mounts: Vec<String> },
    /// The outcome of a check, shown in the same sheet; OK closes it.
    Done,
}

#[derive(Default)]
struct State {
    snap: Snapshot,
    disk: usize,
    seg: Option<usize>,
    segs: Vec<Segment>,
    sheet: Option<Sheet>,
    fs_items: Vec<&'static str>,
    bench_targets: Vec<(Target, bool)>,
    bench_stop: Option<Arc<AtomicBool>>,
    loaded: bool,
    scanning: bool,
    health_next: bool,
    /// Files asked to format this partition (`--format /dev/sdb1`): picked once the drives are read.
    want_format: Option<String>,
}

thread_local! {
    static ST: RefCell<State> = RefCell::new(State::default());
}

fn with<R>(f: impl FnOnce(&mut State) -> R) -> R {
    ST.with(|s| f(&mut s.borrow_mut()))
}

fn sel_disk(st: &State) -> Option<&Disk> {
    st.snap.disks.get(st.disk)
}

fn error_text(e: &str) -> String {
    if e == "system" {
        return tr(
            "На этом диске работает система: его нельзя менять.",
            "The system runs from this drive: it cannot be changed.",
            "На цьому диску працює система: його не можна змінювати.",
        );
    }
    if let Some(md) = e.strip_prefix("raid:") {
        return favor_config::tr!(
            "Раздел входит в RAID {}. Сначала уберите его из массива.",
            "The partition is part of RAID {}. Take it out of the array first.",
            "Розділ входить до RAID {}. Спершу приберіть його з масиву.",
            md
        );
    }
    if e.contains("target is busy") {
        return tr(
            "Раздел занят: закройте файлы и программы, которые с ним работают, и попробуйте снова.",
            "The partition is busy: close the files and programs that use it and try again.",
            "Розділ зайнятий: закрийте файли та програми, що з ним працюють, і спробуйте знову.",
        );
    }
    if e == "space" {
        return tr("Мало свободного места для тестового файла.", "Not enough free space for the test file.", "Замало вільного місця для тестового файлу.");
    }
    if e == "raid0" {
        return tr(
            "В RAID 0 нет копий: диски нельзя добавлять или убирать, только удалить весь массив.",
            "RAID 0 keeps no copies: drives cannot be added or taken out, only the whole array deleted.",
            "У RAID 0 немає копій: диски не можна додавати чи прибирати, лише видалити весь масив.",
        );
    }
    e.to_string()
}

/// Loads the drives (with SMART when `health`) and refreshes the page.
fn rescan(ui: &SettingsWindow, health: bool) {
    if with(|s| std::mem::replace(&mut s.scanning, true)) {
        if health {
            with(|s| s.health_next = true);
        }
        return;
    }
    if health {
        ui.set_dk_loading(true);
    }
    bg(ui.as_weak(), move || disks::scan(health), move |ui, mut snap| {
        with(|s| {
            s.scanning = false;
            s.loaded = true;
            if !health {
                // Keep the SMART data read earlier.
                for d in &mut snap.disks {
                    if let Some(old) = s.snap.disks.iter().find(|o| o.path == d.path) {
                        d.health = old.health.clone();
                    }
                }
            }
            let keep = s.snap.disks.get(s.disk).map(|d| d.path.clone());
            // Real drives first, image files (loop) after them.
            snap.disks.sort_by_key(|d| d.transport == "loop");
            s.snap = snap;
            s.disk = keep.and_then(|p| s.snap.disks.iter().position(|d| d.path == p)).unwrap_or(0);
            s.fs_items = disks::available_filesystems();
        });
        push_all(ui);
        if let Some(dev) = with(|s| s.want_format.take()) {
            pick_for_format(ui, &dev);
        }
        if with(|s| std::mem::take(&mut s.health_next)) {
            rescan(ui, true);
        } else {
            ui.set_dk_loading(false);
        }
    });
}

fn push_all(ui: &SettingsWindow) {
    push_disks(ui);
    push_selected(ui);
    push_raids(ui);
    push_bench_targets(ui);
}

fn health_of(d: &Disk) -> (i32, String) {
    let h = &d.health;
    match h.passed {
        Some(false) => (3, tr("Неисправен", "Failing", "Несправний")),
        Some(true)
            if h.reallocated.unwrap_or(0) > 0
                || h.pending.unwrap_or(0) > 0
                || h.uncorrectable.unwrap_or(0) > 0
                || h.wear_pct.unwrap_or(0) >= 90 =>
        {
            (2, tr("Внимание", "Attention", "Увага"))
        }
        Some(true) => (1, tr("Исправен", "Good", "Справний")),
        None => (0, String::new()),
    }
}

fn push_disks(ui: &SettingsWindow) {
    let (cards, sel) = with(|s| {
        let cards: Vec<DiskCard> = s
            .snap
            .disks
            .iter()
            .map(|d| {
                let kind = if d.transport == "loop" {
                    4
                } else {
                    match d.kind() {
                        disks::DiskKind::Nvme => 0,
                        disks::DiskKind::Ssd => 1,
                        disks::DiskKind::Hdd => 2,
                        disks::DiskKind::Usb => 3,
                    }
                };
                let kind_text = match kind {
                    0 => "NVMe SSD".to_string(),
                    1 => "SSD".to_string(),
                    2 => tr("жёсткий диск", "hard drive", "жорсткий диск"),
                    3 => "USB".to_string(),
                    _ => tr("образ", "image", "образ"),
                };
                let mut sub = format!("{} · {} · {}", human(d.size), kind_text, d.name);
                if !d.raid.is_empty() {
                    sub.push_str(&format!(" · RAID {}", d.raid));
                }
                let (health, health_text) = health_of(d);
                DiskCard {
                    name: d.name.clone().into(),
                    model: if d.model.is_empty() { d.name.clone().into() } else { d.model.clone().into() },
                    subtitle: sub.into(),
                    kind,
                    health,
                    health_text: health_text.into(),
                    temp: d.health.temperature_c.map(|t| format!("{t} °C")).unwrap_or_default().into(),
                    system: d.system,
                }
            })
            .collect();
        (cards, s.disk as i32)
    });
    ui.set_dk_disks(ModelRc::new(VecModel::from(cards)));
    ui.set_dk_selected_disk(sel);
}

fn push_selected(ui: &SettingsWindow) {
    with(|s| {
        let Some(d) = s.snap.disks.get(s.disk).cloned() else {
            s.segs.clear();
            return;
        };
        s.segs = d.segments();
        if s.seg.is_some_and(|i| i >= s.segs.len()) {
            s.seg = None;
        }
    });
    let (d, segs, seg) = with(|s| (sel_disk(s).cloned(), s.segs.clone(), s.seg));
    let Some(d) = d else {
        ui.set_dk_segments(ModelRc::default());
        return;
    };
    let total = d.size.max(1) as f32;
    let items: Vec<DiskSeg> = segs
        .iter()
        .map(|sg| match sg {
            Segment::Free { size, .. } => DiskSeg {
                title: tr("Свободно", "Free", "Вільно").into(),
                subtitle: human(*size).into(),
                color: 0,
                frac: *size as f32 / total,
                used: 0.0,
                free: true,
                mounted: false,
            },
            Segment::Part(n) => {
                let p = d.partition(*n).cloned().unwrap_or_default();
                let title = if !p.label.is_empty() { p.label.clone() } else { fs_name(&p.fstype) };
                DiskSeg {
                    title: title.into(),
                    subtitle: format!("{} · {}", human(p.size), fs_name(&p.fstype)).into(),
                    color: fs_color(&p.fstype),
                    frac: p.size as f32 / total,
                    used: p.used.map(|u| u as f32 / p.size.max(1) as f32).unwrap_or(0.0),
                    free: false,
                    mounted: !p.mountpoints.is_empty(),
                }
            }
        })
        .collect();
    ui.set_dk_segments(ModelRc::new(VecModel::from(items)));
    ui.set_dk_selected_seg(seg.map_or(-1, |i| i as i32));
    ui.set_dk_locked(d.system);

    // Drive details.
    let h = &d.health;
    let mut info = vec![InfoRow {
        title: tr("Таблица разделов", "Partition table", "Таблиця розділів").into(),
        value: match d.table.as_str() {
            "gpt" => "GPT".into(),
            "dos" => "MBR".into(),
            _ => tr("нет", "none", "немає").into(),
        },
    }];
    if !h.serial.is_empty() {
        info.push(InfoRow { title: tr("Серийный номер", "Serial number", "Серійний номер").into(), value: h.serial.clone().into() });
    }
    if !h.firmware.is_empty() {
        info.push(InfoRow { title: tr("Прошивка", "Firmware", "Прошивка").into(), value: h.firmware.clone().into() });
    }
    if let Some(t) = h.temperature_c {
        info.push(InfoRow { title: tr("Температура", "Temperature", "Температура").into(), value: format!("{t} °C").into() });
    }
    if let Some(hours) = h.power_on_hours {
        info.push(InfoRow {
            title: tr("Время работы", "Powered on", "Час роботи").into(),
            value: format!("{} {} ({} {})", hours, tr("ч", "h", "год"), hours / 24, tr("дн.", "days", "дн.")).into(),
        });
    }
    if let Some(w) = h.written {
        info.push(InfoRow { title: tr("Записано за всё время", "Written in total", "Записано за весь час").into(), value: human(w).into() });
    }
    if let Some(w) = h.wear_pct {
        info.push(InfoRow {
            title: tr("Износ", "Wear", "Знос").into(),
            value: format!("{w}% · {} {}%", tr("ресурс", "life left", "ресурс"), 100u64.saturating_sub(w)).into(),
        });
    }
    if let Some(r) = h.reallocated {
        info.push(InfoRow { title: tr("Переназначенные секторы", "Reallocated sectors", "Перепризначені сектори").into(), value: r.to_string().into() });
    }
    if let Some(r) = h.uncorrectable.filter(|r| *r > 0) {
        info.push(InfoRow { title: tr("Неисправимые ошибки", "Uncorrectable errors", "Невиправні помилки").into(), value: r.to_string().into() });
    }
    if let Some(r) = h.pending.filter(|r| *r > 0) {
        info.push(InfoRow { title: tr("Нестабильные секторы", "Pending sectors", "Нестабільні сектори").into(), value: r.to_string().into() });
    }
    if h.passed.is_none() && d.transport != "loop" && !disks::have_tool("smartctl") {
        info.push(InfoRow {
            title: "S.M.A.R.T.".into(),
            value: tr("нет данных", "not available", "немає даних").into(),
        });
    }
    ui.set_dk_disk_info(ModelRc::new(VecModel::from(info)));

    // The chosen segment.
    let locked = d.system;
    let mut seg_info = Vec::new();
    let (mut auto_shown, mut auto_on) = (false, false);
    let (mut mount, mut unmount, mut format, mut resize, mut rename, mut delete, mut create) =
        (false, false, false, false, false, false, false);
    let mut repair = false;
    let count = d.partitions.len();
    let mut seg_title = format!("{} · {}", human(d.size), parts_word(count));
    match seg.and_then(|i| segs.get(i)) {
        Some(Segment::Free { start, size }) => {
            seg_title = format!("{} {}", tr("Свободное место:", "Free space:", "Вільне місце:"), human(*size));
            create = !locked && *size >= 8 * MIB;
            let _ = start;
        }
        Some(Segment::Part(n)) => {
            if let Some(p) = d.partition(*n) {
                seg_title = format!("{} · {}", p.path, fs_name(&p.fstype));
                seg_info.push(InfoRow { title: tr("Размер", "Size", "Розмір").into(), value: human(p.size).into() });
                if let Some(u) = p.used {
                    seg_info.push(InfoRow {
                        title: tr("Занято", "Used", "Зайнято").into(),
                        value: format!("{} ({:.0}%)", human(u), u as f64 * 100.0 / p.size.max(1) as f64).into(),
                    });
                }
                if !p.mountpoints.is_empty() {
                    seg_info.push(InfoRow { title: tr("Подключён в", "Mounted at", "Підключено в").into(), value: p.mountpoints.join(", ").into() });
                }
                if !p.part_type.is_empty() {
                    seg_info.push(InfoRow { title: tr("Тип раздела", "Partition type", "Тип розділу").into(), value: p.part_type.clone().into() });
                }
                if !p.uuid.is_empty() {
                    seg_info.push(InfoRow { title: "UUID".into(), value: p.uuid.clone().into() });
                }
                if !p.raid.is_empty() {
                    seg_info.push(InfoRow { title: "RAID".into(), value: p.raid.clone().into() });
                }
                auto_shown = disks::startup_partition(&d, &p);
                auto_on = favor_config::automount::Automount::load(&favor_config::favor_root()).enabled(&p.uuid);
                let fs = p.fstype.as_str();
                let plain = p.raid.is_empty() && fs != "linux_raid_member" && fs != "swap";
                let mounted = !p.mountpoints.is_empty();
                mount = plain && !mounted && !fs.is_empty() && !p.system;
                unmount = mounted && !p.system;
                format = !locked && plain;
                let (shrink, grow) = disks::can_resize(fs);
                resize = !locked && plain && (shrink || (grow && d.free_after(*n) >= MIB));
                rename = !locked && plain && !fs.is_empty() && matches!(fs, "ext2" | "ext3" | "ext4" | "vfat" | "ntfs" | "exfat" | "btrfs" | "xfs" | "f2fs" | "jfs" | "nilfs2" | "udf");
                delete = !locked && p.raid.is_empty();
                repair = !p.system && plain && disks::can_repair(fs);
            }
        }
        None => {}
    }
    ui.set_dk_seg_title(seg_title.into());
    ui.set_dk_seg_info(ModelRc::new(VecModel::from(seg_info)));
    ui.set_dk_auto_shown(auto_shown);
    ui.set_dk_auto_mount(auto_on);
    ui.set_dk_can_mount(mount);
    ui.set_dk_can_unmount(unmount);
    ui.set_dk_can_format(format);
    ui.set_dk_can_resize(resize);
    ui.set_dk_can_rename(rename);
    ui.set_dk_can_repair(repair);
    ui.set_dk_can_delete(delete);
    ui.set_dk_can_create(create);
    ui.set_dk_can_table(!locked && d.raid.is_empty());
}

/// Settings → Disks → "Mount at startup" of one file system.
fn set_startup_mount(ui: &SettingsWindow, uuid: &str, on: bool) {
    let root = favor_config::favor_root();
    let mut cfg = favor_config::automount::Automount::load(&root);
    cfg.set(uuid, on);
    if let Err(e) = cfg.save(&root) {
        ui.set_dk_status_ok(false);
        ui.set_dk_status(e.to_string().into());
    }
    rescan(ui, false);
}

fn push_raids(ui: &SettingsWindow) {
    let automount = favor_config::automount::Automount::load(&favor_config::favor_root());
    let (cards, can) = with(|s| {
        let cards: Vec<RaidCard> = s
            .snap
            .raids
            .iter()
            .map(|r| {
                let level = r.level.replace("raid", "RAID ");
                let syncing = r.sync_action != "idle" && !r.sync_action.is_empty() && r.sync_progress.is_some();
                let (state, text) = if r.state == "inactive" || r.state.is_empty() && r.members.is_empty() {
                    (3, tr("Остановлен", "Stopped", "Зупинено"))
                } else if syncing {
                    let what = match r.sync_action.as_str() {
                        "check" => tr("Проверка", "Checking", "Перевірка"),
                        "repair" => tr("Исправление", "Repairing", "Виправлення"),
                        "reshape" => tr("Перестройка", "Reshaping", "Перебудова"),
                        "recover" => tr("Восстановление", "Rebuilding", "Відновлення"),
                        _ => tr("Синхронизация", "Syncing", "Синхронізація"),
                    };
                    (2, format!("{what} {:.0}%", r.sync_progress.unwrap_or(0.0) * 100.0))
                } else if r.degraded > 0 {
                    (1, tr("Деградирован", "Degraded", "Деградований"))
                } else {
                    (0, tr("Исправен", "Healthy", "Справний"))
                };
                let mut sub = format!("{} · {}", human(r.size), fs_name(&r.fstype));
                if !r.mountpoints.is_empty() {
                    sub.push_str(&format!(" · {}", r.mountpoints.join(", ")));
                }
                let members: Vec<RaidChip> = r
                    .members
                    .iter()
                    .map(|m| RaidChip {
                        name: m.name.clone().into(),
                        state: match m.state.as_str() {
                            "faulty" => 1,
                            "spare" => 2,
                            "rebuilding" => 3,
                            _ => 0,
                        },
                    })
                    .collect();
                RaidCard {
                    name: r.name.clone().into(),
                    title: format!("{level} · {}", if r.label.is_empty() { r.name.clone() } else { format!("{} ({})", r.label, r.name) }).into(),
                    subtitle: sub.into(),
                    state,
                    state_text: text.into(),
                    progress: if syncing { r.sync_progress.unwrap_or(0.0) } else { -1.0 },
                    members: ModelRc::new(VecModel::from(members)),
                    system: r.system,
                    can_grow: r.level != "raid0",
                    auto_shown: disks::startup_raid(r),
                    auto_mount: automount.enabled(&r.uuid),
                    mount: if !r.mountpoints.is_empty() {
                        2
                    } else if r.fstype.is_empty() || r.fstype == "swap" {
                        0
                    } else {
                        1
                    },
                }
            })
            .collect();
        let can = disks::have_tool("mdadm") && disks::raid_candidates(&s.snap).len() >= 2;
        (cards, can)
    });
    ui.set_dk_raids(ModelRc::new(VecModel::from(cards)));
    ui.set_dk_can_raid(can);
}

fn push_bench_targets(ui: &SettingsWindow) {
    let (names, keep) = with(|s| {
        let mut list: Vec<(Target, bool, String)> = Vec::new();
        let mut seen = std::collections::HashSet::new();
        let mut add_mount = |mp: &str, title: String| {
            if mp.is_empty() || mp == "/" || mp == "[SWAP]" || !seen.insert(mp.to_string()) {
                return;
            }
            list.push((Target::Folder(PathBuf::from(mp)), true, format!("{title} — {mp}")));
        };
        for r in &s.snap.raids {
            // One entry per array: its first mount point (the system array has several).
            if let Some(mp) = r.mountpoints.first() {
                add_mount(mp, format!("RAID {}", r.name));
            }
        }
        for d in &s.snap.disks {
            for p in &d.partitions {
                for mp in &p.mountpoints {
                    let name = if p.label.is_empty() { format!("{} {}", d.model, p.name) } else { p.label.clone() };
                    add_mount(mp, name);
                }
            }
        }
        for d in &s.snap.disks {
            if d.transport == "loop" {
                continue;
            }
            list.push((
                Target::Device(PathBuf::from(&d.path)),
                false,
                format!("{} — {} ({})", d.model, d.path, tr("только чтение", "read only", "лише читання")),
            ));
        }
        for r in &s.snap.raids {
            list.push((
                Target::Device(PathBuf::from(&r.path)),
                false,
                format!("RAID {} — {} ({})", r.name, r.path, tr("только чтение", "read only", "лише читання")),
            ));
        }
        let names: Vec<SharedString> = list.iter().map(|(_, _, n)| n.clone().into()).collect();
        let changed = s.bench_targets.len() != list.len();
        s.bench_targets = list.into_iter().map(|(t, w, _)| (t, w)).collect();
        (names, !changed)
    });
    ui.set_dk_bench_targets(ModelRc::new(VecModel::from(names)));
    if !keep {
        ui.set_dk_bench_target(0);
    }
    sync_bench_write(ui);
}

fn sync_bench_write(ui: &SettingsWindow) {
    let w = with(|s| s.bench_targets.get(ui.get_dk_bench_target().max(0) as usize).is_some_and(|t| t.1));
    ui.set_dk_bench_can_write(w);
}

fn empty_cells() -> ModelRc<BenchCell> {
    ModelRc::new(VecModel::from(vec![BenchCell::default(); 4]))
}

fn cell(mbps: f64, iops: f64, random: bool, active: bool, done: bool) -> BenchCell {
    let value = if mbps >= 1000.0 {
        format!("{:.0}", mbps)
    } else if mbps >= 100.0 {
        format!("{:.1}", mbps)
    } else {
        format!("{:.2}", mbps)
    };
    let unit = if random && iops > 0.0 {
        if iops >= 1000.0 {
            format!("MB/s\n{:.1}k IOPS", iops / 1000.0)
        } else {
            format!("MB/s\n{:.0} IOPS", iops)
        }
    } else {
        "MB/s".to_string()
    };
    // Log scale up to 15 GB/s.
    let frac = if mbps <= 0.0 { 0.0 } else { ((mbps.log10() + 1.0) / (15000f64.log10() + 1.0)).clamp(0.02, 1.0) as f32 };
    BenchCell { value: value.into(), unit: unit.into(), frac, active, done }
}

fn set_cell(ui: &SettingsWindow, write: bool, idx: usize, c: BenchCell) {
    let model = if write { ui.get_dk_bench_write() } else { ui.get_dk_bench_read() };
    use slint::Model;
    if idx < model.row_count() {
        model.set_row_data(idx, c);
    }
}

fn cell_done(ui: &SettingsWindow, write: bool, idx: usize) -> bool {
    use slint::Model;
    let model = if write { ui.get_dk_bench_write() } else { ui.get_dk_bench_read() };
    model.row_data(idx).is_some_and(|c| c.done)
}

fn start_bench(ui: &SettingsWindow) {
    let Some((target, can_write)) = with(|s| s.bench_targets.get(ui.get_dk_bench_target().max(0) as usize).cloned()) else {
        return;
    };
    let size = [256 * MIB, 1024 * MIB, 4096 * MIB, 16384 * MIB][ui.get_dk_bench_size().clamp(0, 3) as usize];
    let runs = [1, 3, 5][ui.get_dk_bench_runs().clamp(0, 2) as usize];
    let stop = Arc::new(AtomicBool::new(false));
    with(|s| s.bench_stop = Some(stop.clone()));
    ui.set_dk_bench_read(ModelRc::new(VecModel::from(vec![BenchCell::default(); 4])));
    ui.set_dk_bench_write(ModelRc::new(VecModel::from(vec![BenchCell::default(); 4])));
    ui.set_dk_bench_running(true);
    ui.set_dk_bench_status(SharedString::new());
    ui.set_dk_bench_prepare(-1.0);
    let weak = ui.as_weak();
    let cfg = diskbench::Config { target, size, runs, seconds: 5.0, write: can_write };
    std::thread::spawn(move || {
        let w2 = weak.clone();
        let res = diskbench::run(cfg, stop, move |ev| {
            let w = w2.clone();
            let _ = slint::invoke_from_event_loop(move || {
                let Some(ui) = w.upgrade() else { return };
                match ev {
                    Event::Preparing(f) => ui.set_dk_bench_prepare(f),
                    Event::Measure { idx, write, mbps, iops, .. } => {
                        ui.set_dk_bench_prepare(-1.0);
                        // A late tick after the test has its final number.
                        if cell_done(&ui, write, idx) {
                            return;
                        }
                        let random = diskbench::PROFILES[idx].random;
                        set_cell(&ui, write, idx, cell(mbps, iops, random, true, false));
                        ui.set_dk_bench_status(
                            format!(
                                "{} {} · {}",
                                diskbench::PROFILES[idx].title(),
                                if write { tr("запись", "write", "запис") } else { tr("чтение", "read", "читання") },
                                tr("идёт замер…", "measuring…", "триває вимір…")
                            )
                            .into(),
                        );
                    }
                    Event::Done { idx, write, mbps, iops } => {
                        let random = diskbench::PROFILES[idx].random;
                        set_cell(&ui, write, idx, cell(mbps, iops, random, false, true));
                    }
                    Event::Finished => {}
                }
            });
        });
        let _ = slint::invoke_from_event_loop(move || {
            let Some(ui) = weak.upgrade() else { return };
            let stopped = with(|s| s.bench_stop.take()).is_some_and(|f| f.load(Ordering::Relaxed));
            ui.set_dk_bench_running(false);
            ui.set_dk_bench_prepare(-1.0);
            for write in [false, true] {
                use slint::Model;
                let model = if write { ui.get_dk_bench_write() } else { ui.get_dk_bench_read() };
                for i in 0..model.row_count() {
                    if let Some(mut c) = model.row_data(i).filter(|c| c.active) {
                        c.active = false;
                        model.set_row_data(i, c);
                    }
                }
            }
            ui.set_dk_bench_status(match res {
                Ok(()) if stopped => tr("Остановлено.", "Stopped.", "Зупинено.").into(),
                Ok(()) => tr("Готово. Значения — лучший из замеров.", "Done. The numbers are the best of the runs.", "Готово. Значення — найкращий із вимірів.").into(),
                Err(e) if e == "stopped" => tr("Остановлено.", "Stopped.", "Зупинено.").into(),
                Err(e) => error_text(&e).into(),
            });
        });
    });
}

// ---------------------------------------------------------------------------
// Sheets
// ---------------------------------------------------------------------------

fn open_sheet(ui: &SettingsWindow, sheet: Sheet) {
    ui.set_ds_error(SharedString::new());
    ui.set_ds_busy(false);
    ui.set_ds_summary(SharedString::new());
    ui.set_ds_warning(SharedString::new());
    ui.set_ds_subtitle(SharedString::new());
    ui.set_ds_danger(false);
    ui.set_ds_ok_enabled(true);
    ui.set_ds_label(SharedString::new());
    let fs_items: Vec<SharedString> = with(|s| s.fs_items.iter().map(|f| fs_name(f).into()).collect());
    ui.set_ds_fs_items(ModelRc::new(VecModel::from(fs_items)));
    ui.set_ds_fs_index(0);
    let lost = |what: &str| {
        favor_config::tr!(
            "Все данные на {} будут удалены без возможности восстановления.",
            "Everything on {} will be erased and cannot be recovered.",
            "Усі дані на {} буде видалено без можливості відновлення.",
            what
        )
    };
    match &sheet {
        Sheet::Create { max, .. } => {
            ui.set_ds_mode("create".into());
            ui.set_ds_title(tr("Новый раздел", "New partition", "Новий розділ").into());
            ui.set_ds_size_min(8.0);
            ui.set_ds_size_max((*max / MIB) as f32);
            ui.set_ds_size_value((*max / MIB) as f32);
            ui.set_ds_ok_text(tr("Создать", "Create", "Створити").into());
        }
        Sheet::Format { path } => {
            ui.set_ds_mode("format".into());
            ui.set_ds_title(tr("Форматировать", "Format", "Форматувати").into());
            ui.set_ds_subtitle(path.clone().into());
            ui.set_ds_warning(lost(path).into());
            ui.set_ds_danger(true);
            ui.set_ds_ok_text(tr("Форматировать", "Format", "Форматувати").into());
        }
        Sheet::Resize { min, max, .. } => {
            ui.set_ds_mode("resize".into());
            ui.set_ds_title(tr("Изменить размер", "Resize", "Змінити розмір").into());
            ui.set_ds_size_min((*min / MIB) as f32);
            ui.set_ds_size_max((*max / MIB) as f32);
            let cur = with(|s| match (sel_disk(s), &sheet) {
                (Some(d), Sheet::Resize { number, .. }) => d.partition(*number).map(|p| p.size).unwrap_or(*min),
                _ => *min,
            });
            ui.set_ds_size_value((cur / MIB) as f32);
            ui.set_ds_warning(
                tr(
                    "Данные сохраняются, но перед изменением размера лучше сделать копию важных файлов.",
                    "Data is kept, but back up important files before resizing.",
                    "Дані зберігаються, але перед зміною розміру краще зробити копію важливих файлів.",
                )
                .into(),
            );
            ui.set_ds_ok_text(tr("Изменить", "Resize", "Змінити").into());
        }
        Sheet::Rename { path, .. } => {
            ui.set_ds_mode("rename".into());
            ui.set_ds_title(tr("Переименовать", "Rename", "Перейменувати").into());
            ui.set_ds_subtitle(path.clone().into());
            ui.set_ds_ok_text(tr("Сохранить", "Save", "Зберегти").into());
        }
        Sheet::Table { disk } => {
            ui.set_ds_mode("table".into());
            ui.set_ds_title(tr("Новая таблица разделов", "New partition table", "Нова таблиця розділів").into());
            ui.set_ds_subtitle(tr("GPT — для современных компьютеров, MBR — для старых.", "GPT for modern computers, MBR for old ones.", "GPT — для сучасних комп’ютерів, MBR — для старих.").into());
            ui.set_ds_table_kind(0);
            ui.set_ds_warning(lost(disk).into());
            ui.set_ds_danger(true);
            ui.set_ds_ok_text(tr("Стереть и создать", "Erase and create", "Стерти і створити").into());
        }
        Sheet::Delete { disk, number } => {
            ui.set_ds_mode("delete".into());
            ui.set_ds_title(tr("Удалить раздел?", "Delete the partition?", "Видалити розділ?").into());
            let path = disks::part_path(disk, *number);
            ui.set_ds_subtitle(path.clone().into());
            ui.set_ds_warning(lost(&path).into());
            ui.set_ds_danger(true);
            ui.set_ds_ok_text(tr("Удалить", "Delete", "Видалити").into());
        }
        Sheet::RaidCreate { .. } => {
            ui.set_ds_mode("raid-create".into());
            ui.set_ds_title(tr("Новый RAID", "New RAID", "Новий RAID").into());
            ui.set_ds_raid_level(1);
            ui.set_ds_label("favor-raid".into());
            ui.set_ds_ok_text(tr("Создать RAID", "Create RAID", "Створити RAID").into());
            ui.set_ds_danger(false);
        }
        Sheet::RaidAdd { raid, .. } => {
            ui.set_ds_mode("raid-add".into());
            ui.set_ds_title(tr("Добавить диск в RAID", "Add a drive to RAID", "Додати диск до RAID").into());
            ui.set_ds_subtitle(raid.clone().into());
            ui.set_ds_raid_grow(true);
            ui.set_ds_ok_text(tr("Добавить", "Add", "Додати").into());
        }
        Sheet::RaidDelete { raid } => {
            ui.set_ds_mode("raid-delete".into());
            ui.set_ds_title(tr("Удалить RAID?", "Delete the RAID?", "Видалити RAID?").into());
            ui.set_ds_subtitle(raid.clone().into());
            ui.set_ds_warning(
                tr(
                    "Массив будет остановлен, а метки RAID стёрты со всех его дисков. Все данные массива будут потеряны.",
                    "The array is stopped and the RAID marks are erased from all its drives. All data on the array is lost.",
                    "Масив буде зупинено, а мітки RAID стерто з усіх його дисків. Усі дані масиву буде втрачено.",
                )
                .into(),
            );
            ui.set_ds_danger(true);
            ui.set_ds_ok_text(tr("Удалить RAID", "Delete RAID", "Видалити RAID").into());
        }
        Sheet::Done => {}
        Sheet::Repair { path, mounts, .. } => {
            ui.set_ds_mode("repair".into());
            ui.set_ds_title(tr("Проверить и исправить", "Check and repair", "Перевірити й виправити").into());
            ui.set_ds_subtitle(path.clone().into());
            let mut text = tr(
                "Файловая система будет проверена, найденные ошибки — исправлены. Это может занять от минуты до часа на больших дисках.",
                "The file system is checked and the errors found are fixed. It takes from a minute to an hour on big drives.",
                "Файлову систему буде перевірено, знайдені помилки — виправлено. Це може тривати від хвилини до години на великих дисках.",
            );
            if !mounts.is_empty() {
                text.push(' ');
                text.push_str(&tr(
                    "На время проверки раздел будет отключён: закройте файлы и программы, которые с ним работают.",
                    "The partition is unmounted during the check: close the files and programs that use it.",
                    "На час перевірки розділ буде відключено: закрийте файли та програми, що з ним працюють.",
                ));
            }
            ui.set_ds_warning(text.into());
            ui.set_ds_ok_text(tr("Проверить", "Check", "Перевірити").into());
        }
        Sheet::RaidRemove { raid, member } => {
            ui.set_ds_mode("raid-remove".into());
            ui.set_ds_title(tr("Убрать диск из RAID?", "Take the drive out of RAID?", "Прибрати диск з RAID?").into());
            ui.set_ds_subtitle(format!("{member} → {raid}").into());
            ui.set_ds_warning(
                tr(
                    "Массив продолжит работу без этого диска. Метка RAID на диске будет стёрта.",
                    "The array keeps working without this drive. The RAID mark on the drive is erased.",
                    "Масив продовжить роботу без цього диска. Мітку RAID на диску буде стерто.",
                )
                .into(),
            );
            ui.set_ds_danger(true);
            ui.set_ds_ok_text(tr("Убрать", "Remove", "Прибрати").into());
        }
    }
    with(|s| s.sheet = Some(sheet));
    refresh_sheet(ui);
    ui.set_ds_open(true);
}

const LEVELS: [&str; 5] = ["raid0", "raid1", "raid5", "raid6", "raid10"];

/// Recomputes the sheet's summary, size text, picks and whether OK can be pressed.
fn refresh_sheet(ui: &SettingsWindow) {
    let Some(sheet) = with(|s| s.sheet.clone()) else { return };
    match sheet {
        Sheet::Create { .. } | Sheet::Resize { .. } => {
            let v = ui.get_ds_size_value().max(0.0) as u64 * MIB;
            ui.set_ds_size_text(human(v).into());
        }
        Sheet::RaidCreate { cands, checked } => {
            let picks: Vec<PickItem> = cands
                .iter()
                .zip(&checked)
                .map(|((p, size, desc), c)| PickItem { title: p.clone().into(), subtitle: format!("{} · {}", human(*size), desc).into(), checked: *c })
                .collect();
            ui.set_ds_picks(ModelRc::new(VecModel::from(picks)));
            let level = LEVELS[ui.get_ds_raid_level().clamp(0, 4) as usize];
            let sizes: Vec<u64> = cands.iter().zip(&checked).filter(|(_, c)| **c).map(|(c, _)| c.1).collect();
            let need = disks::raid_min_devices(level);
            let ok = sizes.len() >= need && (level != "raid10" || sizes.len() % 2 == 0);
            ui.set_ds_ok_enabled(ok);
            ui.set_ds_summary(if ok {
                favor_config::tr!(
                    "Итоговый размер: {}",
                    "Usable size: {}",
                    "Підсумковий розмір: {}",
                    human(disks::raid_capacity(level, &sizes))
                )
                .into()
            } else {
                favor_config::tr!(
                    "Выберите не меньше {} дисков или разделов.",
                    "Choose at least {} drives or partitions.",
                    "Виберіть щонайменше {} дисків або розділів.",
                    need
                )
                .into()
            });
            let whole: Vec<String> = with(|s| {
                cands
                    .iter()
                    .zip(&checked)
                    .filter(|(c, k)| **k && s.snap.disks.iter().any(|d| d.path == c.0))
                    .map(|(c, _)| c.0.clone())
                    .collect()
            });
            let chosen: Vec<String> = cands.iter().zip(&checked).filter(|(_, k)| **k).map(|(c, _)| c.0.clone()).collect();
            ui.set_ds_warning(if chosen.is_empty() {
                SharedString::new()
            } else {
                let more = if whole.is_empty() {
                    String::new()
                } else {
                    tr(" Целые диски получат новую таблицу разделов.", " Whole drives get a new partition table.", " Цілі диски отримають нову таблицю розділів.")
                };
                favor_config::tr!("Будут стёрты: {}.{}", "These will be erased: {}.{}", "Буде стерто: {}.{}", chosen.join(", "), more).into()
            });
            ui.set_ds_danger(!chosen.is_empty());
        }
        Sheet::RaidAdd { raid, cands, chosen } => {
            let picks: Vec<PickItem> = cands
                .iter()
                .enumerate()
                .map(|(i, (p, size, desc))| PickItem { title: p.clone().into(), subtitle: format!("{} · {}", human(*size), desc).into(), checked: chosen == Some(i) })
                .collect();
            ui.set_ds_picks(ModelRc::new(VecModel::from(picks)));
            let can_grow = with(|s| s.snap.raids.iter().find(|r| r.name == raid).is_some_and(|r| r.level != "raid0"));
            ui.set_ds_can_grow(can_grow);
            ui.set_ds_ok_enabled(chosen.is_some());
            ui.set_ds_warning(match chosen.and_then(|i| cands.get(i)) {
                Some(c) => favor_config::tr!("{} будет стёрт.", "{} will be erased.", "{} буде стерто.", c.0).into(),
                None => SharedString::new(),
            });
            ui.set_ds_danger(chosen.is_some());
        }
        _ => {}
    }
}

fn run_change(ui: &SettingsWindow, work: impl FnOnce(&Snapshot) -> Result<(), String> + Send + 'static) {
    let snap = with(|s| s.snap.clone());
    ui.set_ds_busy(true);
    ui.set_dk_busy(true);
    bg(ui.as_weak(), move || work(&snap), |ui, r| {
        ui.set_ds_busy(false);
        ui.set_dk_busy(false);
        match r {
            Ok(()) => {
                ui.set_ds_open(false);
                with(|s| s.sheet = None);
                ui.set_dk_status(SharedString::new());
            }
            Err(e) => ui.set_ds_error(error_text(&e).into()),
        }
        rescan(ui, false);
    });
}

fn sheet_ok(ui: &SettingsWindow) {
    let Some(sheet) = with(|s| s.sheet.clone()) else { return };
    let find = |path: &str| with(|s| s.snap.disks.iter().find(|d| d.path == path).cloned());
    let fs = with(|s| s.fs_items.get(ui.get_ds_fs_index().max(0) as usize).copied().unwrap_or("ext4"));
    let label = ui.get_ds_label().to_string();
    let size = ui.get_ds_size_value().max(0.0) as u64 * MIB;
    match sheet {
        Sheet::Create { disk, start, max } => {
            let Some(d) = find(&disk) else { return };
            let size = size.min(max);
            run_change(ui, move |_| disks::create_partition(&d, start, size, fs, &label).map(|_| ()));
        }
        Sheet::Format { path } => run_change(ui, move |_| disks::format(&path, fs, &label)),
        Sheet::Resize { disk, number, .. } => {
            let Some(d) = find(&disk) else { return };
            run_change(ui, move |_| disks::resize_partition(&d, number, size));
        }
        Sheet::Rename { path, fs } => run_change(ui, move |_| disks::set_label(&path, &fs, &label)),
        Sheet::Table { disk } => {
            let Some(d) = find(&disk) else { return };
            let kind = if ui.get_ds_table_kind() == 1 { "dos" } else { "gpt" };
            run_change(ui, move |_| disks::new_table(&d, kind));
        }
        Sheet::Delete { disk, number } => {
            let Some(d) = find(&disk) else { return };
            with(|s| s.seg = None);
            run_change(ui, move |_| disks::delete_partition(&d, number));
        }
        Sheet::RaidCreate { cands, checked } => {
            let level = LEVELS[ui.get_ds_raid_level().clamp(0, 4) as usize];
            let devs: Vec<String> = cands.iter().zip(&checked).filter(|(_, c)| **c).map(|(c, _)| c.0.clone()).collect();
            let name = if label.trim().is_empty() { "favor-raid".to_string() } else { label.clone() };
            run_change(ui, move |snap| disks::create_raid(snap, level, &devs, &name, fs, &name).map(|_| ()));
        }
        Sheet::RaidAdd { raid, cands, chosen } => {
            let Some(dev) = chosen.and_then(|i| cands.get(i)).map(|c| c.0.clone()) else { return };
            let grow = ui.get_ds_raid_grow();
            run_change(ui, move |snap| disks::raid_add(snap, &raid, &dev, grow));
        }
        Sheet::RaidDelete { raid } => run_change(ui, move |snap| disks::raid_delete(snap, &raid)),
        Sheet::RaidRemove { raid, member } => run_change(ui, move |snap| disks::raid_remove(snap, &raid, &member)),
        Sheet::Done => {
            ui.set_ds_open(false);
            with(|s| s.sheet = None);
        }
        Sheet::Repair { path, fs, mounts } => {
            ui.set_ds_busy(true);
            ui.set_dk_busy(true);
            let shown = path.clone();
            bg(ui.as_weak(), move || disks::repair(&path, &fs, &mounts), move |ui, r| {
                ui.set_ds_busy(false);
                ui.set_dk_busy(false);
                let (ok, text) = match r {
                    Ok(disks::Repair::Clean) => (true, favor_config::tr!("{}: ошибок не найдено.", "{}: no errors found.", "{}: помилок не знайдено.", shown)),
                    Ok(disks::Repair::Fixed) => (true, favor_config::tr!(
                        "{}: проверка завершена, ошибки исправлены.",
                        "{}: check finished, the errors are fixed.",
                        "{}: перевірку завершено, помилки виправлено.",
                        shown
                    )),
                    Ok(disks::Repair::Unfixed(m)) => (false, favor_config::tr!(
                        "{}: часть ошибок исправить не удалось ({}). Скопируйте важные данные на другой диск.",
                        "{}: some errors could not be fixed ({}). Copy important data to another drive.",
                        "{}: частину помилок виправити не вдалося ({}). Скопіюйте важливі дані на інший диск.",
                        shown,
                        m
                    )),
                    Err(e) => {
                        ui.set_ds_error(error_text(&e).into());
                        rescan(ui, false);
                        return;
                    }
                };
                // The verdict stays in the sheet the user is looking at.
                with(|s| s.sheet = Some(Sheet::Done));
                ui.set_ds_mode("done".into());
                ui.set_ds_title(
                    if ok { tr("Проверка завершена", "Check finished", "Перевірку завершено") } else { tr("Остались ошибки", "Errors are left", "Залишилися помилки") }
                        .into(),
                );
                ui.set_ds_danger(!ok);
                ui.set_ds_warning(text.into());
                ui.set_ds_ok_text(tr("Готово", "Done", "Готово").into());
                if ok {
                    crate::diskspage::fs_errors_cleared(&shown);
                }
                rescan(ui, false);
            });
        }
    }
}

fn on_action(ui: &SettingsWindow, a: &str) {
    ui.set_dk_status(SharedString::new());
    let (d, seg) = with(|s| (sel_disk(s).cloned(), s.seg.and_then(|i| s.segs.get(i).copied())));
    let part = match (&d, seg) {
        (Some(d), Some(Segment::Part(n))) => d.partition(n).cloned(),
        _ => None,
    };
    match a {
        "refresh" => rescan(ui, true),
        "create" => {
            if let (Some(d), Some(Segment::Free { start, size })) = (&d, seg) {
                open_sheet(ui, Sheet::Create { disk: d.path.clone(), start, max: size });
            }
        }
        "format" => {
            if let Some(p) = part {
                open_sheet(ui, Sheet::Format { path: p.path });
            }
        }
        "resize" => {
            if let (Some(d), Some(p)) = (&d, part) {
                let (shrink, _) = disks::can_resize(&p.fstype);
                let min = if shrink { p.used.map(|u| u + u / 10 + 64 * MIB).unwrap_or(p.size / 2).min(p.size).max(16 * MIB) } else { p.size };
                let max = p.size + d.free_after(p.number);
                open_sheet(ui, Sheet::Resize { disk: d.path.clone(), number: p.number, min, max });
            }
        }
        "rename" => {
            if let Some(p) = part {
                let label = p.label.clone();
                open_sheet(ui, Sheet::Rename { path: p.path, fs: p.fstype });
                ui.set_ds_label(label.into());
            }
        }
        "delete" => {
            if let (Some(d), Some(p)) = (&d, part) {
                open_sheet(ui, Sheet::Delete { disk: d.path.clone(), number: p.number });
            }
        }
        "repair" => {
            if let Some(p) = part {
                open_sheet(ui, Sheet::Repair { path: p.path, fs: p.fstype, mounts: p.mountpoints });
            }
        }
        "table" => {
            if let Some(d) = &d {
                open_sheet(ui, Sheet::Table { disk: d.path.clone() });
            }
        }
        "auto-on" | "auto-off" => {
            let Some(p) = part else { return };
            set_startup_mount(ui, &p.uuid, a == "auto-on");
        }
        "mount" | "unmount" => {
            let Some(p) = part else { return };
            let mount = a == "mount";
            ui.set_dk_busy(true);
            bg(ui.as_weak(), move || if mount { disks::mount(&p.path, &p.label).map(|_| ()) } else { disks::unmount(&p.path) }, |ui, r| {
                ui.set_dk_busy(false);
                if let Err(e) = r {
                    { ui.set_dk_status_ok(false); ui.set_dk_status(error_text(&e).into()); }
                }
                rescan(ui, false);
            });
        }
        "raid-create" => {
            let cands = with(|s| disks::raid_candidates(&s.snap));
            let checked = vec![false; cands.len()];
            open_sheet(ui, Sheet::RaidCreate { cands, checked });
        }
        _ => {}
    }
}

fn on_raid_action(ui: &SettingsWindow, a: &str, i: i32, j: i32) {
    let Some(r) = with(|s| s.snap.raids.get(i.max(0) as usize).cloned()) else { return };
    match a {
        "add" => {
            // Only what is at least as big as the members already in the array.
            let need = r
                .members
                .iter()
                .filter_map(|m| std::fs::read_to_string(format!("/sys/class/block/{}/size", m.name)).ok())
                .filter_map(|v| v.trim().parse::<u64>().ok())
                .map(|sectors| sectors * 512)
                .min()
                .unwrap_or(0);
            let cands: Vec<_> = with(|s| disks::raid_candidates(&s.snap)).into_iter().filter(|c| c.1 >= need).collect();
            open_sheet(ui, Sheet::RaidAdd { raid: r.name, cands, chosen: None });
        }
        "remove" => {
            if let Some(m) = r.members.get(j.max(0) as usize) {
                open_sheet(ui, Sheet::RaidRemove { raid: r.name.clone(), member: m.name.clone() });
            }
        }
        "check" => {
            let name = r.name.clone();
            run_change(ui, move |snap| disks::raid_check(snap, &name, "check"));
        }
        "delete" => open_sheet(ui, Sheet::RaidDelete { raid: r.name }),
        "repair" => open_sheet(ui, Sheet::Repair { path: r.path, fs: r.fstype, mounts: r.mountpoints }),
        "auto-on" | "auto-off" => set_startup_mount(ui, &r.uuid, a == "auto-on"),
        "format" => open_sheet(ui, Sheet::Format { path: r.path }),
        "mount" | "unmount" => {
            let mount = a == "mount";
            ui.set_dk_busy(true);
            bg(
                ui.as_weak(),
                move || if mount { disks::mount(&r.path, &r.label).map(|_| ()) } else { disks::unmount(&r.path) },
                |ui, res| {
                    ui.set_dk_busy(false);
                    if let Err(e) = res {
                        { ui.set_dk_status_ok(false); ui.set_dk_status(error_text(&e).into()); }
                    }
                    rescan(ui, false);
                },
            );
        }
        _ => {}
    }
}

/// Opens "Format" for `device` (a partition), as Files' "Format…" asks.
pub fn request_format(ui: &SettingsWindow, device: &str) {
    with(|s| s.want_format = Some(device.to_string()));
    if with(|s| s.loaded && !s.scanning) {
        let dev = with(|s| s.want_format.take()).unwrap_or_default();
        pick_for_format(ui, &dev);
    } else {
        rescan(ui, false);
    }
}

fn pick_for_format(ui: &SettingsWindow, device: &str) {
    let found = with(|s| {
        let (di, n) = s.snap.disks.iter().enumerate().find_map(|(di, d)| {
            d.partitions.iter().find(|p| p.path == device).map(|p| (di, p.number))
        })?;
        let disk = &s.snap.disks[di];
        if disk.system {
            return None;
        }
        let seg = disk.segments().iter().position(|g| matches!(g, Segment::Part(m) if *m == n));
        s.disk = di;
        s.seg = seg;
        Some(())
    });
    push_disks(ui);
    push_selected(ui);
    if found.is_some() {
        open_sheet(ui, Sheet::Format { path: device.to_string() });
    }
}

pub fn wire(ui: &SettingsWindow) {
    ui.set_dk_loading(true);
    ui.set_dk_bench_read(empty_cells());
    ui.set_dk_bench_write(empty_cells());
    {
        let weak = ui.as_weak();
        ui.on_dk_select_disk(move |i| {
            let Some(ui) = weak.upgrade() else { return };
            with(|s| {
                s.disk = i.max(0) as usize;
                s.seg = None;
            });
            ui.set_dk_status(SharedString::new());
            push_disks(&ui);
            push_selected(&ui);
        });
    }
    {
        let weak = ui.as_weak();
        ui.on_dk_select_seg(move |i| {
            let Some(ui) = weak.upgrade() else { return };
            with(|s| s.seg = if s.seg == Some(i as usize) { None } else { Some(i.max(0) as usize) });
            push_selected(&ui);
        });
    }
    {
        let weak = ui.as_weak();
        ui.on_dk_action(move |a| {
            if let Some(ui) = weak.upgrade() {
                on_action(&ui, &a);
            }
        });
    }
    {
        let weak = ui.as_weak();
        ui.on_dk_raid_action(move |a, i, j| {
            if let Some(ui) = weak.upgrade() {
                on_raid_action(&ui, &a, i, j);
            }
        });
    }
    {
        let weak = ui.as_weak();
        ui.on_dk_bench_start(move || {
            if let Some(ui) = weak.upgrade() {
                start_bench(&ui);
            }
        });
    }
    ui.on_dk_bench_stop(|| {
        with(|s| {
            if let Some(stop) = &s.bench_stop {
                stop.store(true, Ordering::Relaxed);
            }
        });
    });
    {
        let weak = ui.as_weak();
        ui.on_ds_toggle_pick(move |i| {
            let Some(ui) = weak.upgrade() else { return };
            with(|s| match &mut s.sheet {
                Some(Sheet::RaidCreate { checked, .. }) => {
                    if let Some(c) = checked.get_mut(i.max(0) as usize) {
                        *c = !*c;
                    }
                }
                Some(Sheet::RaidAdd { chosen, .. }) => *chosen = Some(i.max(0) as usize),
                _ => {}
            });
            refresh_sheet(&ui);
        });
    }
    {
        let weak = ui.as_weak();
        ui.on_ds_changed(move || {
            if let Some(ui) = weak.upgrade() {
                refresh_sheet(&ui);
            }
        });
    }
    {
        let weak = ui.as_weak();
        ui.on_ds_ok(move || {
            if let Some(ui) = weak.upgrade() {
                sheet_ok(&ui);
            }
        });
    }
    {
        let weak = ui.as_weak();
        ui.on_ds_cancel(move || {
            if let Some(ui) = weak.upgrade() {
                ui.set_ds_open(false);
                with(|s| s.sheet = None);
            }
        });
    }

    // Load when the page is first shown; then keep RAID progress and mounts current.
    let weak = ui.as_weak();
    let timer = Box::leak(Box::new(slint::Timer::default()));
    let mut ticks = 0u32;
    timer.start(slint::TimerMode::Repeated, std::time::Duration::from_millis(700), move || {
        let Some(ui) = weak.upgrade() else { return };
        if ui.get_section() != 23 {
            return;
        }
        sync_bench_write(&ui);
        ticks += 1;
        let loaded = with(|s| s.loaded);
        if !loaded {
            // The list at once, S.M.A.R.T. (seconds on sleeping hard drives) right after.
            with(|s| s.health_next = true);
            ui.set_dk_loading(true);
            rescan(&ui, false);
        } else if ticks % 5 == 0 && !ui.get_ds_open() && !ui.get_dk_busy() && !ui.get_dk_bench_running() {
            rescan(&ui, false);
        }
    });
}

/// Tells the compositor's file system watcher (`favor-comp`, fs_health) that `device` was
/// repaired, so new errors on it are reported again.
pub fn fs_errors_cleared(device: &str) {
    use std::io::Write;
    let _ = std::fs::create_dir_all("/run/favor-fs-health");
    if let Ok(mut f) = std::fs::OpenOptions::new().create(true).append(true).open("/run/favor-fs-health/cleared") {
        let _ = writeln!(f, "{device}");
    }
}
