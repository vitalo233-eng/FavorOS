//! Settings → Disks: drives, partitions, software RAID (mdadm) and the drive speed test.
//!
//! Reads `lsblk`, `/sys/block` and `smartctl -j`; changes go through `sfdisk`, `mkfs.*`,
//! `resize2fs`/`ntfsresize` and `mdadm`. Settings runs as root, so the tools are called
//! directly. Disks that hold the running system are shown but cannot be changed.

use serde_json::Value;
use std::collections::HashSet;
use std::fs;
use std::path::Path;
use std::process::Command;

pub const MIB: u64 = 1024 * 1024;
const SECTOR: u64 = 512;
/// Partitions start on 1 MiB boundaries.
const ALIGN: u64 = MIB;

/// Where the system keeps its own mdadm.conf (favor-init assembles the arrays from it).
const MDADM_CONF: &str = "/var/lib/favoros/system/mdadm.conf";

#[derive(Debug, Clone, Default, PartialEq)]
pub struct Health {
    /// `Some(true)` passed, `Some(false)` failing, `None` unknown.
    pub passed: Option<bool>,
    pub temperature_c: Option<i64>,
    pub power_on_hours: Option<u64>,
    /// Errors the drive could not correct (ATA 187).
    pub uncorrectable: Option<u64>,
    /// Bytes written over the drive's life.
    pub written: Option<u64>,
    /// Wear in percent (NVMe "percentage used", SSD wear indicators).
    pub wear_pct: Option<u64>,
    pub reallocated: Option<u64>,
    pub pending: Option<u64>,
    pub firmware: String,
    pub serial: String,
}

#[derive(Debug, Clone, Default, PartialEq)]
pub struct Partition {
    pub name: String,
    pub path: String,
    /// Partition number in the table.
    pub number: u32,
    pub start: u64,
    pub size: u64,
    pub fstype: String,
    pub label: String,
    pub uuid: String,
    pub part_type: String,
    pub mountpoints: Vec<String>,
    pub used: Option<u64>,
    /// md array this partition belongs to (`md127`).
    pub raid: String,
    pub system: bool,
}

#[derive(Debug, Clone, Default, PartialEq)]
pub struct Disk {
    pub name: String,
    pub path: String,
    pub model: String,
    pub vendor: String,
    pub size: u64,
    /// `nvme`, `sata`, `usb`, …
    pub transport: String,
    pub rotational: bool,
    pub removable: bool,
    /// `gpt`, `dos` or empty.
    pub table: String,
    pub partitions: Vec<Partition>,
    /// Whole disk is an md member (no table).
    pub raid: String,
    /// Holds the running system or the firmware of an Android device: nothing can be changed.
    pub system: bool,
    pub health: Health,
}

impl Disk {
    pub fn kind(&self) -> DiskKind {
        if self.transport == "usb" || self.removable {
            DiskKind::Usb
        } else if self.transport == "nvme" || self.name.starts_with("nvme") {
            DiskKind::Nvme
        } else if self.rotational {
            DiskKind::Hdd
        } else {
            DiskKind::Ssd
        }
    }

    /// Partitions and free gaps in disk order.
    pub fn segments(&self) -> Vec<Segment> {
        let mut out = Vec::new();
        let first = ALIGN;
        // GPT keeps a backup table in the last 33 sectors.
        let end = self.size.saturating_sub(if self.table == "gpt" { 34 * SECTOR } else { 0 });
        let mut parts: Vec<&Partition> = self.partitions.iter().collect();
        parts.sort_by_key(|p| p.start);
        let mut pos = first;
        for p in parts {
            // Gaps of a few MiB are alignment leftovers, not space anyone can use.
            if p.start > pos && p.start - pos >= 16 * MIB {
                out.push(Segment::Free { start: align_up(pos), size: align_down(p.start) - align_up(pos) });
            }
            out.push(Segment::Part(p.number));
            pos = pos.max(p.start + p.size);
        }
        if end > pos {
            let (s, e) = (align_up(pos), align_down(end));
            if e > s && e - s >= 16 * MIB {
                out.push(Segment::Free { start: s, size: e - s });
            }
        }
        out
    }

    pub fn partition(&self, number: u32) -> Option<&Partition> {
        self.partitions.iter().find(|p| p.number == number)
    }

    /// Free space right after partition `number` (for growing it).
    pub fn free_after(&self, number: u32) -> u64 {
        let Some(p) = self.partition(number) else { return 0 };
        let end = p.start + p.size;
        self.segments()
            .iter()
            .find_map(|s| match s {
                Segment::Free { start, size } if *start >= end && *start - end < ALIGN * 2 => {
                    Some(*start + *size - end)
                }
                _ => None,
            })
            .unwrap_or(0)
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum DiskKind {
    Nvme,
    Ssd,
    Hdd,
    Usb,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Segment {
    Part(u32),
    Free { start: u64, size: u64 },
}

#[derive(Debug, Clone, Default, PartialEq)]
pub struct RaidMember {
    pub name: String,
    /// `in_sync`, `faulty`, `spare`, `rebuilding`.
    pub state: String,
}

#[derive(Debug, Clone, Default, PartialEq)]
pub struct Raid {
    pub name: String,
    pub path: String,
    /// `raid0`, `raid1`, `raid5`, `raid6`, `raid10`.
    pub level: String,
    pub size: u64,
    pub raid_disks: u32,
    pub members: Vec<RaidMember>,
    /// `clean`, `active`, `degraded`, `inactive`, …
    pub state: String,
    pub degraded: u32,
    /// `idle`, `resync`, `recover`, `check`, `reshape`, `repair`.
    pub sync_action: String,
    /// 0..=1 while syncing.
    pub sync_progress: Option<f32>,
    pub fstype: String,
    pub label: String,
    pub uuid: String,
    pub mountpoints: Vec<String>,
    pub used: Option<u64>,
    pub system: bool,
}

#[derive(Debug, Clone, Default, PartialEq)]
pub struct Snapshot {
    pub disks: Vec<Disk>,
    pub raids: Vec<Raid>,
}

fn align_up(v: u64) -> u64 {
    v.div_ceil(ALIGN) * ALIGN
}

fn align_down(v: u64) -> u64 {
    v / ALIGN * ALIGN
}

fn s(v: &Value, k: &str) -> String {
    match v.get(k) {
        Some(Value::String(x)) => x.trim().to_string(),
        Some(Value::Number(n)) => n.to_string(),
        _ => String::new(),
    }
}

fn n(v: &Value, k: &str) -> Option<u64> {
    match v.get(k)? {
        Value::Number(x) => x.as_u64(),
        Value::String(x) => x.trim().parse().ok(),
        _ => None,
    }
}

fn b(v: &Value, k: &str) -> bool {
    match v.get(k) {
        Some(Value::Bool(x)) => *x,
        Some(Value::String(x)) => x == "1" || x == "true",
        Some(Value::Number(x)) => x.as_u64() == Some(1),
        _ => false,
    }
}

fn mountpoints(v: &Value) -> Vec<String> {
    let mut out: Vec<String> = match v.get("mountpoints") {
        Some(Value::Array(a)) => a.iter().filter_map(|m| m.as_str().map(str::to_string)).collect(),
        _ => Vec::new(),
    };
    if out.is_empty() {
        let m = s(v, "mountpoint");
        if !m.is_empty() {
            out.push(m);
        }
    }
    out.retain(|m| !m.is_empty());
    out
}

/// Mount points of the running system: anything under them cannot be changed.
fn is_system_mount(m: &str) -> bool {
    matches!(m, "/" | "/boot" | "/boot/efi" | "/efi" | "/usr" | "[SWAP]")
        || m == "/var/lib/favoros"
        || m.starts_with("/var/lib/favoros/")
        || m.starts_with("/run/favoros")
        || m.starts_with("/cdrom")
}

/// Show loop devices too (`FAVOR_DISKS_LOOP=1`), for trying the page on image files.
fn include_loops() -> bool {
    std::env::var("FAVOR_DISKS_LOOP").is_ok_and(|v| v == "1")
}

fn sysfs_u64(path: impl AsRef<Path>) -> Option<u64> {
    fs::read_to_string(path).ok()?.trim().parse().ok()
}

fn sysfs_str(path: impl AsRef<Path>) -> String {
    fs::read_to_string(path).map(|s| s.trim().to_string()).unwrap_or_default()
}

/// Devices whose backing file lives on the system (the live image, swap files).
fn loop_backed_system() -> HashSet<String> {
    let mut out = HashSet::new();
    if let Ok(rd) = fs::read_dir("/sys/block") {
        for e in rd.flatten() {
            let name = e.file_name().to_string_lossy().to_string();
            if name.starts_with("loop") {
                let f = sysfs_str(e.path().join("loop/backing_file"));
                if !f.is_empty() {
                    out.insert(name);
                }
            }
        }
    }
    out
}

/// Parses `lsblk -J -b -O` output.
pub fn parse_lsblk(json: &str) -> Snapshot {
    let Ok(root) = serde_json::from_str::<Value>(json) else { return Snapshot::default() };
    let Some(devs) = root.get("blockdevices").and_then(Value::as_array) else { return Snapshot::default() };
    let loops = include_loops();
    let busy_loops = loop_backed_system();
    let mut disks = Vec::new();
    let mut raids: Vec<Raid> = Vec::new();

    for d in devs {
        let typ = s(d, "type");
        let name = s(d, "name");
        let is_loop = typ == "loop";
        if !(typ == "disk" || (loops && is_loop && !name.is_empty())) {
            continue;
        }
        if name.starts_with("zram") || name.starts_with("ram") || name.starts_with("sr") {
            continue;
        }
        if is_loop && (s(d, "size") == "0" || (busy_loops.contains(&name) && !mountpoints(d).is_empty())) {
            continue;
        }
        if is_loop && d.get("children").is_none() && s(d, "fstype") == "squashfs" {
            continue;
        }
        let mut disk = Disk {
            path: if s(d, "path").is_empty() { format!("/dev/{name}") } else { s(d, "path") },
            name: name.clone(),
            model: s(d, "model"),
            vendor: s(d, "vendor"),
            size: n(d, "size").unwrap_or(0),
            transport: if is_loop { "loop".into() } else { s(d, "tran") },
            rotational: b(d, "rota"),
            removable: b(d, "rm") || b(d, "hotplug") && s(d, "tran") == "usb",
            table: s(d, "pttype"),
            ..Default::default()
        };
        if disk.model.is_empty() && is_loop {
            disk.model = sysfs_str(format!("/sys/block/{name}/loop/backing_file"));
        }
        if s(d, "fstype") == "linux_raid_member" {
            if let Some(md) = d.get("children").and_then(Value::as_array).and_then(|c| c.first()) {
                disk.raid = s(md, "name");
            }
        }
        let part_labels: Vec<String> = d.get("children").and_then(Value::as_array).into_iter().flatten().map(|c| s(c, "partlabel")).collect();
        let android = favor_fileops::firmware::android_drive(part_labels.iter().map(String::as_str));
        for c in d.get("children").and_then(Value::as_array).into_iter().flatten() {
            let ctyp = s(c, "type");
            if ctyp.starts_with("raid") {
                collect_raid(c, &mut raids);
                continue;
            }
            if ctyp != "part" {
                continue;
            }
            let pname = s(c, "name");
            let sys = format!("/sys/class/block/{pname}");
            let mut p = Partition {
                path: if s(c, "path").is_empty() { format!("/dev/{pname}") } else { s(c, "path") },
                name: pname.clone(),
                number: n(c, "partn").map(|x| x as u32).or_else(|| sysfs_u64(format!("{sys}/partition")).map(|x| x as u32)).unwrap_or(0),
                start: n(c, "start").map(|x| x * SECTOR).or_else(|| sysfs_u64(format!("{sys}/start")).map(|x| x * SECTOR)).unwrap_or(0),
                size: n(c, "size").unwrap_or(0),
                fstype: s(c, "fstype"),
                label: s(c, "label"),
                uuid: s(c, "uuid"),
                part_type: s(c, "parttypename"),
                mountpoints: mountpoints(c),
                used: n(c, "fsused"),
                ..Default::default()
            };
            if p.label.is_empty() {
                p.label = s(c, "partlabel");
            }
            for m in c.get("children").and_then(Value::as_array).into_iter().flatten() {
                if s(m, "type").starts_with("raid") {
                    p.raid = s(m, "name");
                    collect_raid(m, &mut raids);
                }
            }
            // What an Android device keeps for itself is locked like the running system.
            p.system = p.mountpoints.iter().any(|m| is_system_mount(m))
                || android && favor_fileops::firmware::devices_own(&s(c, "partlabel"), &s(c, "parttype"));
            disk.partitions.push(p);
        }
        disks.push(disk);
    }
    // Members of a system array are system partitions too.
    let sys_md: HashSet<String> = raids.iter().filter(|r| r.system).map(|r| r.name.clone()).collect();
    for d in &mut disks {
        for p in &mut d.partitions {
            if sys_md.contains(&p.raid) {
                p.system = true;
            }
        }
        d.system = d.partitions.iter().any(|p| p.system) || sys_md.contains(&d.raid);
    }
    raids.sort_by(|a, b| a.name.cmp(&b.name));
    Snapshot { disks, raids }
}

fn collect_raid(m: &Value, raids: &mut Vec<Raid>) {
    let name = s(m, "name");
    if name.is_empty() || raids.iter().any(|r| r.name == name) {
        return;
    }
    let mps = mountpoints(m);
    raids.push(Raid {
        path: if s(m, "path").is_empty() { format!("/dev/{name}") } else { s(m, "path") },
        level: s(m, "type"),
        size: n(m, "size").unwrap_or(0),
        fstype: s(m, "fstype"),
        label: s(m, "label"),
        uuid: s(m, "uuid"),
        system: mps.iter().any(|x| is_system_mount(x)),
        mountpoints: mps,
        used: n(m, "fsused"),
        name,
        ..Default::default()
    });
}

/// Fills the array details from `/sys/block/mdX/md`.
fn read_md_sysfs(r: &mut Raid) {
    let base = format!("/sys/block/{}/md", r.name);
    let lvl = sysfs_str(format!("{base}/level"));
    if !lvl.is_empty() {
        r.level = lvl;
    }
    r.raid_disks = sysfs_u64(format!("{base}/raid_disks")).unwrap_or(0) as u32;
    r.state = sysfs_str(format!("{base}/array_state"));
    r.degraded = sysfs_u64(format!("{base}/degraded")).unwrap_or(0) as u32;
    r.sync_action = sysfs_str(format!("{base}/sync_action"));
    let done = sysfs_str(format!("{base}/sync_completed"));
    r.sync_progress = done.split_once('/').and_then(|(a, b)| {
        let (a, b) = (a.trim().parse::<f64>().ok()?, b.trim().parse::<f64>().ok()?);
        (b > 0.0).then(|| (a / b) as f32)
    });
    r.members.clear();
    if let Ok(rd) = fs::read_dir(&base) {
        let mut members: Vec<RaidMember> = rd
            .flatten()
            .filter_map(|e| {
                let n = e.file_name().to_string_lossy().to_string();
                let dev = n.strip_prefix("dev-")?.to_string();
                let st = sysfs_str(e.path().join("state"));
                let slot = sysfs_str(e.path().join("slot"));
                let state = if st.contains("faulty") {
                    "faulty"
                } else if st.contains("in_sync") {
                    "in_sync"
                } else if slot == "none" || st.contains("spare") {
                    if r.sync_action == "recover" { "rebuilding" } else { "spare" }
                } else {
                    "rebuilding"
                };
                Some(RaidMember { name: dev, state: state.into() })
            })
            .collect();
        members.sort_by(|a, b| a.name.cmp(&b.name));
        r.members = members;
    }
}

/// Reads SMART through `smartctl -j -a`, or just the temperature from hwmon.
pub fn read_health(disk: &Disk) -> Health {
    let mut h = Health::default();
    if disk.transport == "loop" {
        return h;
    }
    if let Ok(out) = Command::new("smartctl").args(["-j", "-a", &disk.path]).output() {
        if let Ok(v) = serde_json::from_slice::<Value>(&out.stdout) {
            h = parse_smart(&v);
        }
    }
    if h.temperature_c.is_none() {
        // NVMe drives report their temperature to hwmon.
        let glob = format!("/sys/block/{}/device", disk.name);
        if let Ok(rd) = fs::read_dir(&glob) {
            for e in rd.flatten() {
                if e.file_name().to_string_lossy().starts_with("hwmon") {
                    if let Some(t) = sysfs_u64(e.path().join("temp1_input")) {
                        h.temperature_c = Some((t / 1000) as i64);
                    }
                }
            }
        }
        if h.temperature_c.is_none() {
            if let Ok(rd) = fs::read_dir(format!("/sys/block/{}/device/device", disk.name)) {
                for e in rd.flatten() {
                    if e.file_name().to_string_lossy() == "hwmon" {
                        if let Ok(rd2) = fs::read_dir(e.path()) {
                            for e2 in rd2.flatten() {
                                if let Some(t) = sysfs_u64(e2.path().join("temp1_input")) {
                                    h.temperature_c = Some((t / 1000) as i64);
                                }
                            }
                        }
                    }
                }
            }
        }
    }
    h
}

pub fn parse_smart(v: &Value) -> Health {
    let mut h = Health {
        passed: v.get("smart_status").and_then(|s| s.get("passed")).and_then(Value::as_bool),
        temperature_c: v.get("temperature").and_then(|t| t.get("current")).and_then(Value::as_i64),
        power_on_hours: v.get("power_on_time").and_then(|t| t.get("hours")).and_then(Value::as_u64),
        firmware: s(v, "firmware_version"),
        serial: s(v, "serial_number"),
        ..Default::default()
    };
    if let Some(nv) = v.get("nvme_smart_health_information_log") {
        h.wear_pct = n(nv, "percentage_used");
        // Data units are thousands of 512-byte blocks.
        h.written = n(nv, "data_units_written").map(|u| u * 512_000);
        if h.temperature_c.is_none() {
            h.temperature_c = nv.get("temperature").and_then(Value::as_i64);
        }
    }
    if let Some(table) = v.get("ata_smart_attributes").and_then(|a| a.get("table")).and_then(Value::as_array) {
        for a in table {
            let id = n(a, "id").unwrap_or(0);
            let raw = a.get("raw").and_then(|r| n(r, "value"));
            let value = n(a, "value");
            match id {
                5 => h.reallocated = raw,
                197 => h.pending = raw,
                187 => h.uncorrectable = raw,
                // Total written: 512-byte LBAs on most drives; many SSD controllers count GiB
                // or 32 MiB units, which the name or an implausibly small LBA count gives away.
                241 if h.written.is_none() => {
                    let name = a.get("name").and_then(Value::as_str).unwrap_or("").to_ascii_lowercase();
                    h.written = raw.map(|x| {
                        if name.contains("32mib") {
                            x * 32 * 1024 * 1024
                        } else if name.contains("gib") || name.contains("gb") || (x > 0 && x < 50_000_000 && name.contains("lba")) {
                            x * 1024 * 1024 * 1024
                        } else {
                            x * 512
                        }
                    });
                }
                // SSD life left / wear levelling: the normalised value counts down from 100.
                169 | 177 | 231 | 233 if h.wear_pct.is_none() => {
                    h.wear_pct = value.filter(|v| *v <= 100).map(|v| 100 - v);
                }
                _ => {}
            }
        }
    }
    h
}

/// Everything the page shows; reads SMART when `with_health`.
pub fn scan(with_health: bool) -> Snapshot {
    let out = Command::new("lsblk")
        .args(["-J", "-b", "-o", "NAME,PATH,TYPE,SIZE,MODEL,VENDOR,TRAN,ROTA,RM,HOTPLUG,PTTYPE,FSTYPE,LABEL,PARTLABEL,UUID,PARTTYPE,PARTTYPENAME,PARTN,START,MOUNTPOINTS,FSUSED"])
        .output();
    let mut snap = match out {
        Ok(o) if o.status.success() => parse_lsblk(&String::from_utf8_lossy(&o.stdout)),
        _ => {
            // Older lsblk without PARTN/START: the sysfs fallbacks fill them in.
            let o = Command::new("lsblk")
                .args(["-J", "-b", "-o", "NAME,PATH,TYPE,SIZE,MODEL,VENDOR,TRAN,ROTA,RM,HOTPLUG,PTTYPE,FSTYPE,LABEL,PARTLABEL,UUID,PARTTYPE,PARTTYPENAME,MOUNTPOINTS,FSUSED"])
                .output();
            o.map(|o| parse_lsblk(&String::from_utf8_lossy(&o.stdout))).unwrap_or_default()
        }
    };
    for r in &mut snap.raids {
        read_md_sysfs(r);
    }
    if with_health {
        let handles: Vec<_> = snap
            .disks
            .iter()
            .map(|d| {
                let d = d.clone();
                std::thread::spawn(move || read_health(&d))
            })
            .collect();
        for (d, h) in snap.disks.iter_mut().zip(handles) {
            d.health = h.join().unwrap_or_default();
        }
    }
    snap
}

// ---------------------------------------------------------------------------
// Changes
// ---------------------------------------------------------------------------

/// Filesystems the page can create, with the tool each needs.
pub const FILESYSTEMS: &[(&str, &str)] = &[
    ("ext4", "mkfs.ext4"),
    ("ntfs", "mkfs.ntfs"),
    ("exfat", "mkfs.exfat"),
    ("vfat", "mkfs.vfat"),
    ("btrfs", "mkfs.btrfs"),
    ("xfs", "mkfs.xfs"),
    ("f2fs", "mkfs.f2fs"),
    ("jfs", "mkfs.jfs"),
    ("nilfs2", "mkfs.nilfs2"),
    ("udf", "mkudffs"),
    ("hfsplus", "mkfs.hfsplus"),
    ("ext3", "mkfs.ext3"),
    ("ext2", "mkfs.ext2"),
];

pub fn have_tool(t: &str) -> bool {
    ["/usr/sbin", "/usr/bin", "/sbin", "/bin"].iter().any(|d| Path::new(d).join(t).exists())
}

/// Filesystems whose mkfs is installed.
pub fn available_filesystems() -> Vec<&'static str> {
    FILESYSTEMS.iter().filter(|(_, t)| have_tool(t)).map(|(f, _)| *f).collect()
}

fn run(cmd: &str, args: &[&str]) -> Result<String, String> {
    run_input(cmd, args, None)
}

fn run_input(cmd: &str, args: &[&str], input: Option<&str>) -> Result<String, String> {
    use std::io::Write;
    let mut c = Command::new(cmd);
    c.args(args)
        .stdout(std::process::Stdio::piped())
        .stderr(std::process::Stdio::piped())
        .stdin(if input.is_some() { std::process::Stdio::piped() } else { std::process::Stdio::null() });
    let mut child = c.spawn().map_err(|e| format!("{cmd}: {e}"))?;
    if let Some(text) = input {
        if let Some(mut si) = child.stdin.take() {
            let _ = si.write_all(text.as_bytes());
        }
    }
    let out = child.wait_with_output().map_err(|e| format!("{cmd}: {e}"))?;
    if out.status.success() {
        Ok(String::from_utf8_lossy(&out.stdout).into_owned())
    } else {
        let err = String::from_utf8_lossy(&out.stderr);
        let line = err.lines().rev().find(|l| !l.trim().is_empty()).unwrap_or("").trim();
        Err(if line.is_empty() { format!("{cmd} failed") } else { line.to_string() })
    }
}

/// Waits until the kernel and udev show `path` (after partitioning).
fn wait_for(path: &str) -> bool {
    for _ in 0..50 {
        if Path::new(path).exists() {
            return true;
        }
        std::thread::sleep(std::time::Duration::from_millis(100));
    }
    false
}

/// Makes the kernel see the disk's partition table as it is now on disk.
fn reread(disk: &str) {
    if run("blockdev", &["--rereadpt", disk]).is_err() {
        // The table is busy (another partition is mounted): sync the partitions one by one.
        // `partx -u` only updates and adds, so the ones that are gone are dropped here.
        let on_disk: HashSet<u32> = run("sfdisk", &["-J", disk])
            .ok()
            .and_then(|o| serde_json::from_str::<Value>(&o).ok())
            .and_then(|v| v.get("partitiontable")?.get("partitions")?.as_array().cloned())
            .unwrap_or_default()
            .iter()
            .filter_map(|p| {
                let node = s(p, "node");
                let digits = node.len() - node.trim_end_matches(|c: char| c.is_ascii_digit()).len();
                node[node.len() - digits..].parse().ok()
            })
            .collect();
        let dev = Path::new(disk).file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default();
        for e in fs::read_dir(format!("/sys/block/{dev}")).into_iter().flatten().flatten() {
            if let Some(n) = sysfs_u64(e.path().join("partition")).map(|n| n as u32) {
                if !on_disk.contains(&n) {
                    let _ = run("partx", &["-d", "--nr", &n.to_string(), disk]);
                }
            }
        }
        let _ = run("partx", &["-u", disk]);
        let _ = run("partx", &["-a", disk]);
    }
    let _ = run("udevadm", &["settle", "--timeout=5"]);
}

/// Device path of partition `n` on `disk` (`/dev/sda` → `/dev/sda1`, `/dev/nvme0n1` → `…p1`).
pub fn part_path(disk: &str, n: u32) -> String {
    if disk.chars().last().is_some_and(|c| c.is_ascii_digit()) {
        format!("{disk}p{n}")
    } else {
        format!("{disk}{n}")
    }
}

fn refuse_system(disk: &Disk) -> Result<(), String> {
    if disk.system {
        Err("system".into())
    } else {
        Ok(())
    }
}

/// Unmounts everything on the device and its partitions.
pub fn unmount_all(paths: &[String]) -> Result<(), String> {
    for p in paths {
        let out = run("findmnt", &["-rn", "-o", "TARGET", "-S", p]).unwrap_or_default();
        for target in out.lines().filter(|l| !l.is_empty()) {
            // `findmnt -r` writes spaces and the like as \x20.
            let target = target.replace("\\x20", " ").replace("\\x09", "\t");
            run("umount", &[&target])?;
            // The folder mount() made: gone with the mount (remove_dir leaves non-empty ones).
            if target.starts_with("/run/media/") {
                let _ = fs::remove_dir(&target);
            }
        }
    }
    Ok(())
}

/// New empty partition table (`gpt` or `dos`): every partition on the disk is lost.
pub fn new_table(disk: &Disk, kind: &str) -> Result<(), String> {
    refuse_system(disk)?;
    let paths: Vec<String> = disk.partitions.iter().map(|p| p.path.clone()).collect();
    unmount_all(&paths)?;
    for p in &disk.partitions {
        if !p.raid.is_empty() {
            return Err(format!("raid:{}", p.raid));
        }
    }
    if have_tool("wipefs") {
        for p in &disk.partitions {
            let _ = run("wipefs", &["-a", &p.path]);
        }
        let _ = run("wipefs", &["-a", &disk.path]);
    }
    let label = if kind == "dos" { "dos" } else { "gpt" };
    run_input("sfdisk", &["--wipe", "always", &disk.path], Some(&format!("label: {label}\n")))?;
    reread(&disk.path);
    Ok(())
}

/// Linux / Microsoft basic data partition type for a filesystem.
fn type_for(fs: &str, gpt: bool) -> &'static str {
    match (fs, gpt) {
        ("ntfs" | "exfat" | "vfat", true) => "EBD0A0A2-B9E5-4433-87C0-68B6B72699C7",
        ("ntfs" | "exfat", false) => "7",
        ("vfat", false) => "c",
        ("raid", true) => "A19D880F-05FC-4D3B-A006-743F0F84911E",
        ("raid", false) => "fd",
        (_, true) => "0FC63DAF-8483-4772-8E79-3D69DE4793E4",
        (_, false) => "83",
    }
}

/// Creates a partition in free space and formats it (`fs` empty = leave it unformatted).
pub fn create_partition(disk: &Disk, start: u64, size: u64, fs: &str, label: &str) -> Result<String, String> {
    refuse_system(disk)?;
    if disk.table.is_empty() {
        new_table(disk, "gpt")?;
    }
    let gpt = disk.table != "dos";
    let before: HashSet<u32> = disk.partitions.iter().map(|p| p.number).collect();
    let start_s = align_up(start) / SECTOR;
    let size_s = align_down(size) / SECTOR;
    let line = format!("start={start_s}, size={size_s}, type={}\n", type_for(fs, gpt));
    run_input("sfdisk", &["--append", "--no-reread", "--wipe-partitions", "always", &disk.path], Some(&line))?;
    reread(&disk.path);
    // The new partition's number: the one that was not there before.
    let out = run("sfdisk", &["-J", &disk.path])?;
    let v: Value = serde_json::from_str(&out).map_err(|e| e.to_string())?;
    let mut new_path = String::new();
    for p in v.get("partitiontable").and_then(|t| t.get("partitions")).and_then(Value::as_array).into_iter().flatten() {
        let node = s(p, "node");
        let digits = node.len() - node.trim_end_matches(|c: char| c.is_ascii_digit()).len();
        let num: u32 = node[node.len() - digits..].parse().unwrap_or(0);
        if !before.contains(&num) && n(p, "start") == Some(start_s) {
            new_path = node;
        }
    }
    if new_path.is_empty() {
        return Err("partition not found after creating it".into());
    }
    if !wait_for(&new_path) {
        return Err(format!("{new_path} did not appear"));
    }
    if !fs.is_empty() && fs != "raid" {
        format(&new_path, fs, label)?;
    }
    Ok(new_path)
}

/// Formats a partition or array (everything on it is lost).
pub fn format(path: &str, fs: &str, label: &str) -> Result<(), String> {
    unmount_all(&[path.to_string()])?;
    if have_tool("wipefs") {
        let _ = run("wipefs", &["-a", "-f", path]);
    }
    let label = label.trim();
    let mut args: Vec<String> = Vec::new();
    let tool = match fs {
        "ext2" | "ext3" | "ext4" => {
            args.extend(["-F".into(), "-q".into()]);
            // The new file system's top folder belongs to the people who own /home, as their
            // own folders do; root-owned it would be read-only for them.
            if let Ok(m) = fs::metadata("/home") {
                use std::os::unix::fs::MetadataExt;
                args.extend(["-E".into(), format!("root_owner={}:{}", m.uid(), m.gid())]);
            }
            if !label.is_empty() {
                args.extend(["-L".into(), label.chars().take(16).collect()]);
            }
            match fs {
                "ext2" => "mkfs.ext2",
                "ext3" => "mkfs.ext3",
                _ => "mkfs.ext4",
            }
        }
        "vfat" => {
            args.extend(["-F".into(), "32".into()]);
            if !label.is_empty() {
                args.extend(["-n".into(), label.to_uppercase().chars().take(11).collect()]);
            }
            "mkfs.vfat"
        }
        "ntfs" => {
            args.extend(["-Q".into(), "-F".into()]);
            if !label.is_empty() {
                args.extend(["-L".into(), label.to_string()]);
            }
            "mkfs.ntfs"
        }
        "exfat" => {
            if !label.is_empty() {
                args.extend(["-L".into(), label.chars().take(15).collect()]);
            }
            "mkfs.exfat"
        }
        "btrfs" => {
            args.push("-f".into());
            if !label.is_empty() {
                args.extend(["-L".into(), label.to_string()]);
            }
            "mkfs.btrfs"
        }
        "xfs" => {
            args.push("-f".into());
            if !label.is_empty() {
                args.extend(["-L".into(), label.chars().take(12).collect()]);
            }
            "mkfs.xfs"
        }
        "f2fs" => {
            args.push("-f".into());
            if !label.is_empty() {
                args.extend(["-l".into(), label.chars().take(32).collect()]);
            }
            "mkfs.f2fs"
        }
        "jfs" => {
            args.push("-q".into());
            if !label.is_empty() {
                args.extend(["-L".into(), label.chars().take(16).collect()]);
            }
            "mkfs.jfs"
        }
        "nilfs2" => {
            args.extend(["-f".into(), "-q".into()]);
            if !label.is_empty() {
                args.extend(["-L".into(), label.chars().take(80).collect()]);
            }
            "mkfs.nilfs2"
        }
        "udf" => {
            args.push("--media-type=hd".into());
            if !label.is_empty() {
                args.push(format!("--label={}", label.chars().take(30).collect::<String>()));
            }
            "mkudffs"
        }
        "hfsplus" => {
            if !label.is_empty() {
                args.extend(["-v".into(), label.chars().take(255).collect()]);
            }
            "mkfs.hfsplus"
        }
        other => return Err(format!("unsupported filesystem: {other}")),
    };
    if !have_tool(tool) {
        return Err(format!("{tool} is not installed"));
    }
    args.push(path.to_string());
    let refs: Vec<&str> = args.iter().map(String::as_str).collect();
    run(tool, &refs)?;
    Ok(())
}

/// Renames a filesystem.
pub fn set_label(path: &str, fs: &str, label: &str) -> Result<(), String> {
    let label = label.trim();
    match fs {
        "ext2" | "ext3" | "ext4" => run("e2label", &[path, label]).map(|_| ()),
        "vfat" => run("fatlabel", &[path, &label.to_uppercase()]).map(|_| ()),
        "ntfs" => run("ntfslabel", &[path, label]).map(|_| ()),
        "exfat" => run("exfatlabel", &[path, label]).map(|_| ()),
        "btrfs" => run("btrfs", &["filesystem", "label", path, label]).map(|_| ()),
        "xfs" => run("xfs_admin", &["-L", if label.is_empty() { "--" } else { label }, path]).map(|_| ()),
        "f2fs" => run("f2fslabel", &[path, label]).map(|_| ()),
        "jfs" => run("jfs_tune", &["-L", label, path]).map(|_| ()),
        "nilfs2" => run("nilfs-tune", &["-L", label, path]).map(|_| ()),
        "udf" => run("udflabel", &[path, label]).map(|_| ()),
        other => Err(format!("cannot rename {other}")),
    }
}

/// Whether `fs` can be made smaller / larger by the page.
pub fn can_resize(fs: &str) -> (bool, bool) {
    match fs {
        "ext2" | "ext3" | "ext4" => (have_tool("resize2fs") && have_tool("e2fsck"), have_tool("resize2fs")),
        "ntfs" => (have_tool("ntfsresize"), have_tool("ntfsresize")),
        "btrfs" => (false, have_tool("btrfs")),
        "xfs" => (false, have_tool("xfs_growfs")),
        "" => (true, true),
        _ => (false, false),
    }
}

/// Changes a partition's size, keeping its data: the filesystem shrinks first, or grows after.
/// A partition that was mounted is mounted back where it was.
pub fn resize_partition(disk: &Disk, number: u32, new_size: u64) -> Result<(), String> {
    refuse_system(disk)?;
    let p = disk.partition(number).ok_or("no such partition")?.clone();
    let result = resize_unmounted(disk, &p, new_size);
    if let Some(mp) = p.mountpoints.first() {
        let _ = fs::create_dir_all(mp);
        let _ = mount_at(&p.path, mp);
    }
    result
}

fn resize_unmounted(disk: &Disk, p: &Partition, new_size: u64) -> Result<(), String> {
    let number = p.number;
    let new_size = align_down(new_size).max(ALIGN);
    let max = p.size + disk.free_after(number);
    if new_size > max {
        return Err("not enough free space after the partition".into());
    }
    let grow = new_size > p.size;
    unmount_all(&[p.path.clone()])?;
    let fs = p.fstype.as_str();
    let set_part = |size: u64| -> Result<(), String> {
        let line = format!(",{}\n", size / SECTOR);
        run_input("sfdisk", &["--no-reread", "-N", &number.to_string(), &disk.path], Some(&line))?;
        reread(&disk.path);
        wait_for(&p.path);
        Ok(())
    };
    if grow {
        set_part(new_size)?;
        match fs {
            "ext2" | "ext3" | "ext4" => {
                let _ = run("e2fsck", &["-f", "-y", &p.path]);
                run("resize2fs", &[&p.path])?;
            }
            "ntfs" => {
                run_input("ntfsresize", &["-f", &p.path], Some("y\n"))?;
            }
            "btrfs" | "xfs" => {
                let tmp = format!("/run/favor-resize-{}", p.name);
                fs::create_dir_all(&tmp).map_err(|e| e.to_string())?;
                run("mount", &[&p.path, &tmp])?;
                let r = if fs == "btrfs" {
                    run("btrfs", &["filesystem", "resize", "max", &tmp])
                } else {
                    run("xfs_growfs", &[&tmp])
                };
                let _ = run("umount", &[&tmp]);
                let _ = fs::remove_dir(&tmp);
                r?;
            }
            _ => {}
        }
    } else {
        // Shrink the filesystem first, a little below the new size, then the partition.
        let fs_size = new_size.saturating_sub(MIB);
        match fs {
            "ext2" | "ext3" | "ext4" => {
                run("e2fsck", &["-f", "-y", &p.path]).or_else(|e| {
                    // e2fsck exits 1 when it fixed something: still fine.
                    if e.is_empty() { Ok(String::new()) } else { Err(e) }
                }).ok();
                run("resize2fs", &[&p.path, &format!("{}K", fs_size / 1024)])?;
            }
            "ntfs" => {
                run_input("ntfsresize", &["-f", "-s", &format!("{}k", fs_size / 1000), &p.path], Some("y\n"))?;
            }
            "" => {}
            other => return Err(format!("cannot shrink {other}")),
        }
        set_part(new_size)?;
        if matches!(fs, "ext2" | "ext3" | "ext4") {
            run("resize2fs", &[&p.path])?;
        }
    }
    Ok(())
}

/// Deletes a partition (its data is lost).
pub fn delete_partition(disk: &Disk, number: u32) -> Result<(), String> {
    refuse_system(disk)?;
    let p = disk.partition(number).ok_or("no such partition")?;
    if !p.raid.is_empty() {
        return Err(format!("raid:{}", p.raid));
    }
    unmount_all(&[p.path.clone()])?;
    if have_tool("wipefs") {
        let _ = run("wipefs", &["-a", &p.path]);
    }
    run("sfdisk", &["--no-reread", "--delete", &disk.path, &number.to_string()])?;
    reread(&disk.path);
    Ok(())
}

/// Mounts `path` at `target`, see `favor_fileops::drives`.
fn mount_at(path: &str, target: &str) -> Result<(), String> {
    favor_fileops::drives::mount_at(Path::new(path), Path::new(target), false, None).map_err(|e| e.to_string())
}

/// Mounts a filesystem under `/run/media/<label>`, like the file manager does.
pub fn mount(path: &str, label: &str) -> Result<String, String> {
    favor_fileops::drives::mount(Path::new(path), label, false, None).map(|p| p.to_string_lossy().into_owned()).map_err(|e| e.to_string())
}

/// A file system the computer can mount at startup (not swap, array members, encrypted volumes).
fn startup_fs(fs: &str) -> bool {
    matches!(fs, "ext2" | "ext3" | "ext4" | "btrfs" | "xfs" | "f2fs" | "jfs" | "ntfs" | "exfat" | "vfat" | "nilfs2" | "udf")
}

/// Partitions that only serve another system's start-up or recovery: never mounted on their own.
fn service_partition(part_type: &str) -> bool {
    let t = part_type.to_ascii_lowercase();
    ["efi", "reserved", "recovery", "bios boot", "swap", "raid", "lvm"].iter().any(|k| t.contains(k))
}

/// "Mount at startup" is offered for this partition (fixed drive, ordinary file system).
pub fn startup_partition(d: &Disk, p: &Partition) -> bool {
    !d.removable && d.transport != "usb" && !p.system && p.raid.is_empty() && !p.uuid.is_empty() && startup_fs(&p.fstype) && !service_partition(&p.part_type)
}

/// "Mount at startup" is offered for this array.
pub fn startup_raid(r: &Raid) -> bool {
    !r.system && !r.uuid.is_empty() && startup_fs(&r.fstype) && r.state != "inactive"
}

/// What is mounted when the computer starts: (device, label, name) of every file system on a
/// fixed drive or array that is not mounted yet and was not switched off in Settings → Disks.
pub fn startup_mounts(snap: &Snapshot, cfg: &favor_config::automount::Automount) -> Vec<(String, String, String)> {
    let mut out = Vec::new();
    for d in &snap.disks {
        for p in &d.partitions {
            if startup_partition(d, p) && p.mountpoints.is_empty() && cfg.enabled(&p.uuid) {
                out.push((p.path.clone(), p.label.clone(), p.name.clone()));
            }
        }
    }
    for r in &snap.raids {
        if startup_raid(r) && r.mountpoints.is_empty() && cfg.enabled(&r.uuid) {
            out.push((r.path.clone(), r.label.clone(), r.name.clone()));
        }
    }
    out
}

/// `favor-settings --automount-disks`, run by favor-init at startup. Drives and arrays that are
/// slow to appear get two more looks.
pub fn mount_at_startup() {
    // Not in the live system: the installer decides what happens to the drives there.
    if Path::new("/etc/favor-live-dev").exists() {
        return;
    }
    let root = favor_config::favor_root();
    let mut failed: HashSet<String> = HashSet::new();
    for round in 0..3 {
        if round > 0 {
            std::thread::sleep(std::time::Duration::from_secs(4));
        }
        let cfg = favor_config::automount::Automount::load(&root);
        for (path, label, _) in startup_mounts(&scan(false), &cfg) {
            if failed.contains(&path) {
                continue;
            }
            match mount(&path, &label) {
                Ok(at) => eprintln!("[automount] {path} -> {at}"),
                Err(e) => {
                    eprintln!("[automount] {path}: {}", e.trim());
                    failed.insert(path);
                }
            }
        }
    }
}

pub fn unmount(path: &str) -> Result<(), String> {
    unmount_all(&[path.to_string()])
}

/// What a filesystem check found.
#[derive(Debug, Clone, PartialEq)]
pub enum Repair {
    /// No errors.
    Clean,
    /// Errors were found and fixed.
    Fixed,
    /// Errors are left that the tool could not fix (its last message).
    Unfixed(String),
}

/// Filesystems `repair` can check.
pub fn can_repair(fs: &str) -> bool {
    match fs {
        "ext2" | "ext3" | "ext4" => have_tool("e2fsck"),
        "vfat" => have_tool("fsck.vfat"),
        "exfat" => have_tool("fsck.exfat"),
        "ntfs" => have_tool("ntfsfix"),
        "btrfs" => have_tool("btrfs"),
        "xfs" => have_tool("xfs_repair"),
        "f2fs" => have_tool("fsck.f2fs"),
        "jfs" => have_tool("fsck.jfs"),
        "hfsplus" => have_tool("fsck.hfsplus"),
        _ => false,
    }
}

/// Runs a command, returning its exit code and all it printed.
fn run_code(cmd: &str, args: &[&str]) -> Result<(i32, String), String> {
    let out = Command::new(cmd)
        .args(args)
        .stdin(std::process::Stdio::null())
        .output()
        .map_err(|e| format!("{cmd}: {e}"))?;
    let text = format!("{}\n{}", String::from_utf8_lossy(&out.stdout), String::from_utf8_lossy(&out.stderr));
    Ok((out.status.code().unwrap_or(-1), text))
}

/// The last non-empty line of a tool's output: its verdict or error.
fn last_line(text: &str) -> String {
    text.lines().rev().find(|l| !l.trim().is_empty()).unwrap_or("").trim().to_string()
}

/// Checks a filesystem and fixes what it can (`fsck`). The device is unmounted for the check
/// and mounted back where it was. Btrfs is scrubbed instead: it repairs from its own copies.
pub fn repair(path: &str, fs: &str, mountpoints: &[String]) -> Result<Repair, String> {
    if mountpoints.iter().any(|m| is_system_mount(m)) || favor_fileops::firmware::is_firmware(path) {
        return Err("system".into());
    }
    if !can_repair(fs) {
        return Err(format!("cannot check {fs}"));
    }
    unmount_all(&[path.to_string()])?;
    let result = repair_unmounted(path, fs);
    for mp in mountpoints {
        let _ = fs::create_dir_all(mp);
        let _ = mount_at(path, mp);
    }
    result
}

fn repair_unmounted(path: &str, fs: &str) -> Result<Repair, String> {
    match fs {
        // e2fsck: 0 clean, 1/2 fixed, 4 errors left, 8+ could not run.
        "ext2" | "ext3" | "ext4" => match run_code("e2fsck", &["-f", "-y", path])? {
            (0, _) => Ok(Repair::Clean),
            (1 | 2 | 3, _) => Ok(Repair::Fixed),
            (4..=7, m) => Ok(Repair::Unfixed(last_line(&m))),
            (_, m) => Err(last_line(&m)),
        },
        // jfs_fsck: the same codes as e2fsck.
        "jfs" => match run_code("fsck.jfs", &["-a", "-f", path])? {
            (0, _) => Ok(Repair::Clean),
            (1 | 2 | 3, _) => Ok(Repair::Fixed),
            (4..=7, m) => Ok(Repair::Unfixed(last_line(&m))),
            (_, m) => Err(last_line(&m)),
        },
        // fsck.f2fs -a fixes what it finds and says so ("Fix", "fixed").
        // fsck.f2fs fixes small things on every run, so a dry run decides; "[Fail]" marks an error.
        "f2fs" => {
            let (code, m) = run_code("fsck.f2fs", &["-f", "--dry-run", path])?;
            if code == 0 && !m.contains("[Fail]") {
                return Ok(Repair::Clean);
            }
            match run_code("fsck.f2fs", &["-f", "-y", path])? {
                (0, _) => match run_code("fsck.f2fs", &["-f", "--dry-run", path])? {
                    (0, m) if !m.contains("[Fail]") => Ok(Repair::Fixed),
                    (_, m) => Ok(Repair::Unfixed(last_line(&m))),
                },
                (_, m) => Ok(Repair::Unfixed(last_line(&m))),
            }
        }
        // fsck.hfsplus: "appears to be OK" or "was repaired successfully".
        "hfsplus" => match run_code("fsck.hfsplus", &["-f", "-y", path])? {
            (0, m) if m.contains("repaired") => Ok(Repair::Fixed),
            (0, _) => Ok(Repair::Clean),
            (_, m) => Ok(Repair::Unfixed(last_line(&m))),
        },
        // fsck.fat: 0 clean, 1 errors (fixed with -a), 2+ could not run.
        "vfat" => match run_code("fsck.vfat", &["-a", "-w", path])? {
            (0, _) => Ok(Repair::Clean),
            (1, _) => Ok(Repair::Fixed),
            (_, m) => Err(last_line(&m)),
        },
        // fsck.exfat: 0 clean, 1 fixed, 4 errors left, 8 could not run.
        "exfat" => match run_code("fsck.exfat", &["-y", path])? {
            (0, _) => Ok(Repair::Clean),
            (1 | 2 | 3, _) => Ok(Repair::Fixed),
            (4..=7, m) => Ok(Repair::Unfixed(last_line(&m))),
            (_, m) => Err(last_line(&m)),
        },
        // ntfsfix fixes the common problems and marks the volume for a full check in Windows.
        // ntfsfix says "… FIXED" for what it repaired, "… OK" otherwise.
        "ntfs" => match run_code("ntfsfix", &["-d", path])? {
            (0, m) if m.contains("FIXED") || m.contains("fixed") => Ok(Repair::Fixed),
            (0, _) => Ok(Repair::Clean),
            (_, m) => Ok(Repair::Unfixed(last_line(&m))),
        },
        // xfs_repair: 0 done; 2 = dirty log: replay it by mounting once, then repair again.
        "xfs" => {
            // A check alone first: xfs_repair always rebuilds, so only its -n run tells clean from not.
            let checked = run_code("xfs_repair", &["-n", path])?;
            if checked.0 == 0 {
                return Ok(Repair::Clean);
            }
            let mut r = run_code("xfs_repair", &[path])?;
            if r.0 == 2 {
                let tmp = format!("/run/favor-repair-{}", path.trim_start_matches("/dev/").replace('/', "_"));
                fs::create_dir_all(&tmp).map_err(|e| e.to_string())?;
                if run("mount", &[path, &tmp]).is_ok() {
                    let _ = run("umount", &[&tmp]);
                }
                let _ = fs::remove_dir(&tmp);
                r = run_code("xfs_repair", &[path])?;
            }
            match r {
                (0, _) => Ok(Repair::Fixed),
                (_, m) => Ok(Repair::Unfixed(last_line(&m))),
            }
        }
        "btrfs" => {
            let tmp = format!("/run/favor-repair-{}", path.trim_start_matches("/dev/").replace('/', "_"));
            fs::create_dir_all(&tmp).map_err(|e| e.to_string())?;
            run("mount", &[path, &tmp])?;
            let r = Command::new("btrfs").args(["scrub", "start", "-B", "-R", &tmp]).stdin(std::process::Stdio::null()).output();
            let _ = run("umount", &[&tmp]);
            let _ = fs::remove_dir(&tmp);
            let out = r.map_err(|e| format!("btrfs: {e}"))?;
            let text = String::from_utf8_lossy(&out.stdout);
            // Raw report: "corrected_errs: N", "uncorrectable_errs: N".
            let count = |key: &str| -> u64 {
                text.split_whitespace()
                    .collect::<Vec<_>>()
                    .windows(2)
                    .filter(|w| w[0] == key)
                    .filter_map(|w| w[1].parse::<u64>().ok())
                    .sum()
            };
            match (out.status.code(), count("uncorrectable_errs:"), count("corrected_errs:")) {
                (Some(3), _, _) | (_, 1.., _) => Ok(Repair::Unfixed("uncorrectable errors".into())),
                (Some(0), _, 1..) => Ok(Repair::Fixed),
                (Some(0), _, _) => Ok(Repair::Clean),
                _ => Err(String::from_utf8_lossy(&out.stderr).lines().last().unwrap_or("btrfs scrub failed").to_string()),
            }
        }
        other => Err(format!("cannot check {other}")),
    }
}

// ---------------------------------------------------------------------------
// Software RAID
// ---------------------------------------------------------------------------

/// Smallest number of devices for a level.
pub fn raid_min_devices(level: &str) -> usize {
    match level {
        "raid0" | "raid1" => 2,
        "raid5" => 3,
        "raid6" | "raid10" => 4,
        _ => 2,
    }
}

/// Usable size of an array from its members' sizes.
pub fn raid_capacity(level: &str, sizes: &[u64]) -> u64 {
    let n = sizes.len() as u64;
    let min = sizes.iter().copied().min().unwrap_or(0);
    match level {
        "raid0" => sizes.iter().sum(),
        "raid1" => min,
        "raid5" => min * n.saturating_sub(1),
        "raid6" => min * n.saturating_sub(2),
        "raid10" => min * n / 2,
        _ => 0,
    }
}

fn free_md_name(name: &str) -> String {
    let clean: String = name.chars().filter(|c| c.is_ascii_alphanumeric() || *c == '_' || *c == '-').collect();
    if clean.is_empty() {
        "favor-raid".into()
    } else {
        clean
    }
}

/// Saves the arrays to the system mdadm.conf so they come back after a restart.
fn save_mdadm_conf() {
    let Ok(scan) = run("mdadm", &["--detail", "--scan"]) else { return };
    let mut text = String::from("# FavorOS software RAID (Settings → Disks)\n");
    text.push_str(&scan);
    let _ = fs::write(MDADM_CONF, &text);
    let _ = fs::create_dir_all("/etc/mdadm");
    let _ = fs::write("/etc/mdadm/mdadm.conf", &text);
}

/// Builds an array from whole disks or partitions, then optionally formats it.
pub fn create_raid(snap: &Snapshot, level: &str, devices: &[String], name: &str, fs_type: &str, label: &str) -> Result<String, String> {
    if devices.len() < raid_min_devices(level) {
        return Err("not enough devices".into());
    }
    // Every device must belong to a disk that is not the system's, and be unused.
    for dev in devices {
        let owner = snap
            .disks
            .iter()
            .find(|d| d.path == *dev || d.partitions.iter().any(|p| p.path == *dev))
            .ok_or_else(|| format!("{dev}: not found"))?;
        refuse_system(owner)?;
        if let Some(p) = owner.partitions.iter().find(|p| p.path == *dev) {
            if !p.raid.is_empty() {
                return Err(format!("raid:{}", p.raid));
            }
        }
        if owner.path == *dev && !owner.raid.is_empty() {
            return Err(format!("raid:{}", owner.raid));
        }
    }
    let mut members = Vec::new();
    for dev in devices {
        members.push(prepare_member(snap, dev)?);
    }
    let name = free_md_name(name);
    // A numbered node, not /dev/md/<name>: udev names that link only for arrays of this
    // host's name, so it may never appear.
    let used: HashSet<String> = fs::read_dir("/sys/block")
        .into_iter()
        .flatten()
        .flatten()
        .map(|e| e.file_name().to_string_lossy().into_owned())
        .collect();
    let md = (0..128)
        .rev()
        .map(|n| format!("md{n}"))
        .find(|n| !used.contains(n))
        .map(|n| format!("/dev/{n}"))
        .ok_or("no free md device")?;
    let level_arg = format!("--level={}", level.trim_start_matches("raid"));
    let count = format!("--raid-devices={}", members.len());
    let name_arg = format!("--name={name}");
    let mut args: Vec<&str> = vec!["--create", &md, "--run", "--metadata=1.2", &level_arg, &count, &name_arg];
    if level == "raid1" || level == "raid10" {
        args.push("--bitmap=internal");
    }
    for m in &members {
        args.push(m);
    }
    run("mdadm", &args)?;
    let _ = run("udevadm", &["settle", "--timeout=5"]);
    if !wait_for(&md) {
        return Err(format!("{md} did not appear"));
    }
    let real = md.clone();
    save_mdadm_conf();
    if !fs_type.is_empty() {
        format(&real, fs_type, label)?;
    }
    Ok(real)
}

/// Readies a device to join an array: a whole disk gets a GPT with one RAID partition over
/// all of it (what other systems expect to find), a partition is wiped.
fn prepare_member(snap: &Snapshot, dev: &str) -> Result<String, String> {
    if let Some(d) = snap.disks.iter().find(|d| d.path == dev) {
        new_table(d, "gpt")?;
        let fresh = scan(false);
        let d = fresh.disks.iter().find(|x| x.path == dev).ok_or("disk vanished")?;
        let free = d.segments().into_iter().find_map(|s| match s {
            Segment::Free { start, size } => Some((start, size)),
            _ => None,
        });
        let (start, size) = free.ok_or("no free space")?;
        create_partition(d, start, size, "raid", "")
    } else {
        unmount_all(&[dev.to_string()])?;
        if have_tool("wipefs") {
            let _ = run("wipefs", &["-a", dev]);
        }
        Ok(dev.to_string())
    }
}

fn find_raid<'a>(snap: &'a Snapshot, name: &str) -> Result<&'a Raid, String> {
    snap.raids.iter().find(|r| r.name == name).ok_or_else(|| format!("{name}: not found"))
}

/// Adds a device to an array: as a spare, or (`grow`) as one more working member.
pub fn raid_add(snap: &Snapshot, name: &str, dev: &str, grow: bool) -> Result<(), String> {
    let r = find_raid(snap, name)?;
    if r.level == "raid0" && grow {
        return Err("raid0".into());
    }
    let dev = prepare_member(snap, dev)?;
    let dev = dev.as_str();
    run("mdadm", &["--add", &r.path, dev])?;
    if grow {
        let count = format!("--raid-devices={}", r.raid_disks + 1);
        run("mdadm", &["--grow", &r.path, &count])?;
    }
    save_mdadm_conf();
    Ok(())
}

/// Takes a member out of an array (marks it failed first).
pub fn raid_remove(snap: &Snapshot, name: &str, member: &str) -> Result<(), String> {
    let r = find_raid(snap, name)?;
    if r.system {
        return Err("system".into());
    }
    // RAID 0 has no copies: without any one member the array is gone.
    if r.level == "raid0" {
        return Err("raid0".into());
    }
    let dev = format!("/dev/{member}");
    let _ = run("mdadm", &[&r.path, "--fail", &dev]);
    run("mdadm", &[&r.path, "--remove", &dev])?;
    // A mirror with copies to spare just keeps one fewer; other levels wait degraded for a
    // replacement drive.
    let was_spare = r.members.iter().any(|m| m.name == member && m.state == "spare");
    if r.level == "raid1" && r.raid_disks > 2 && !was_spare {
        let count = format!("--raid-devices={}", r.raid_disks - 1);
        let _ = run("mdadm", &["--grow", &r.path, &count]);
    }
    let _ = run("mdadm", &["--zero-superblock", &dev]);
    save_mdadm_conf();
    Ok(())
}

/// Starts a consistency check (`check`) or a repair (`repair`).
pub fn raid_check(snap: &Snapshot, name: &str, action: &str) -> Result<(), String> {
    let r = find_raid(snap, name)?;
    fs::write(format!("/sys/block/{}/md/sync_action", r.name), action).map_err(|e| e.to_string())
}

/// Stops an array and erases its RAID marks from the members (their data is lost).
pub fn raid_delete(snap: &Snapshot, name: &str) -> Result<(), String> {
    let r = find_raid(snap, name)?;
    if r.system {
        return Err("system".into());
    }
    unmount_all(&[r.path.clone()])?;
    run("mdadm", &["--stop", &r.path])?;
    for m in &r.members {
        let _ = run("mdadm", &["--zero-superblock", &format!("/dev/{}", m.name)]);
        if have_tool("wipefs") {
            let _ = run("wipefs", &["-a", &format!("/dev/{}", m.name)]);
        }
    }
    save_mdadm_conf();
    Ok(())
}

/// Devices that can go into a new array or be added to one: unmounted partitions without
/// RAID marks and empty disks, never on a system disk.
pub fn raid_candidates(snap: &Snapshot) -> Vec<(String, u64, String)> {
    let mut out = Vec::new();
    for d in &snap.disks {
        if d.system || !d.raid.is_empty() {
            continue;
        }
        if d.partitions.is_empty() {
            out.push((d.path.clone(), d.size, d.model.clone()));
        }
        for p in &d.partitions {
            if p.raid.is_empty() && p.mountpoints.is_empty() && p.size >= 64 * MIB {
                out.push((p.path.clone(), p.size, if p.label.is_empty() { d.model.clone() } else { p.label.clone() }));
            }
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    const LSBLK: &str = r#"{"blockdevices":[
     {"name":"sda","path":"/dev/sda","type":"disk","size":1000204886016,"model":"TOSHIBA HDWL110","vendor":"ATA","tran":"sata","rota":true,"rm":false,"hotplug":false,"pttype":"gpt","fstype":null,"label":null,"mountpoints":[null],
      "children":[{"name":"sda1","path":"/dev/sda1","type":"part","size":1000202788864,"partn":1,"start":2048,"fstype":"ext4","label":"hdd","mountpoints":[null]}]},
     {"name":"nvme0n1","path":"/dev/nvme0n1","type":"disk","size":1000204886016,"model":"Samsung SSD 990 PRO","tran":"nvme","rota":false,"rm":false,"pttype":"gpt","mountpoints":[null],
      "children":[{"name":"nvme0n1p1","path":"/dev/nvme0n1p1","type":"part","size":536870912,"partn":1,"start":2048,"fstype":"vfat","mountpoints":[null]},
                  {"name":"nvme0n1p2","path":"/dev/nvme0n1p2","type":"part","size":999666221056,"partn":2,"start":1050624,"fstype":"linux_raid_member","mountpoints":[null],
                   "children":[{"name":"md126","path":"/dev/md126","type":"raid0","size":2010402258944,"fstype":"ext4","mountpoints":["/var/lib/favoros"]}]}]},
     {"name":"zram0","type":"disk","size":67108864000,"mountpoints":["[SWAP]"]}
    ]}"#;

    #[test]
    fn parses_disks_partitions_and_arrays() {
        let s = parse_lsblk(LSBLK);
        assert_eq!(s.disks.len(), 2);
        let hdd = &s.disks[0];
        assert_eq!(hdd.kind(), DiskKind::Hdd);
        assert!(!hdd.system);
        assert_eq!(hdd.partitions[0].start, 2048 * 512);
        let nv = &s.disks[1];
        assert_eq!(nv.kind(), DiskKind::Nvme);
        assert!(nv.system, "member of the array mounted at /var/lib/favoros");
        assert_eq!(nv.partitions[1].raid, "md126");
        assert_eq!(s.raids.len(), 1);
        assert!(s.raids[0].system);
    }

    #[test]
    fn segments_show_free_space_between_and_after_partitions() {
        let d = Disk {
            size: 100 * MIB,
            table: "gpt".into(),
            partitions: vec![
                Partition { number: 1, start: MIB, size: 10 * MIB, ..Default::default() },
                Partition { number: 2, start: 31 * MIB, size: 9 * MIB, ..Default::default() },
            ],
            ..Default::default()
        };
        let seg = d.segments();
        assert_eq!(seg[0], Segment::Part(1));
        assert_eq!(seg[1], Segment::Free { start: 11 * MIB, size: 20 * MIB });
        assert_eq!(seg[2], Segment::Part(2));
        assert!(matches!(seg[3], Segment::Free { start, .. } if start == 40 * MIB));
        assert_eq!(d.free_after(1), 20 * MIB);
    }

    #[test]
    fn raid_capacity_per_level() {
        let s = [100, 120, 100];
        assert_eq!(raid_capacity("raid0", &s), 320);
        assert_eq!(raid_capacity("raid1", &s), 100);
        assert_eq!(raid_capacity("raid5", &s), 200);
        assert_eq!(raid_capacity("raid10", &[100, 100, 100, 100]), 200);
    }

    #[test]
    fn nvme_and_sata_partition_paths() {
        assert_eq!(part_path("/dev/nvme0n1", 2), "/dev/nvme0n1p2");
        assert_eq!(part_path("/dev/sda", 2), "/dev/sda2");
        assert_eq!(part_path("/dev/loop3", 1), "/dev/loop3p1");
    }

    #[test]
    fn smart_json_nvme_and_ata() {
        let nv: Value = serde_json::from_str(r#"{"smart_status":{"passed":true},"temperature":{"current":41},
            "power_on_time":{"hours":1234},"nvme_smart_health_information_log":{"percentage_used":3,"data_units_written":1000}}"#).unwrap();
        let h = parse_smart(&nv);
        assert_eq!(h.passed, Some(true));
        assert_eq!(h.wear_pct, Some(3));
        assert_eq!(h.written, Some(512_000_000));
        let ata: Value = serde_json::from_str(r#"{"smart_status":{"passed":false},"ata_smart_attributes":{"table":[
            {"id":5,"value":100,"raw":{"value":8}},{"id":177,"value":93,"raw":{"value":1}},{"id":241,"name":"Total_LBAs_Written","value":99,"raw":{"value":204800000}}]}}"#).unwrap();
        let h = parse_smart(&ata);
        assert_eq!(h.passed, Some(false));
        assert_eq!(h.reallocated, Some(8));
        assert_eq!(h.wear_pct, Some(7));
        assert_eq!(h.written, Some(204800000 * 512));
    }

    /// Formats, labels, mounts, damages and repairs every file system on a scratch device.
    /// Destroys the device: run only on a loop device made for it,
    /// `FAVOR_DISKTEST_DEV=/dev/loopNp1 disks_test --ignored all_filesystems`.
    #[test]
    #[ignore]
    fn all_filesystems() {
        let dev = std::env::var("FAVOR_DISKTEST_DEV").expect("FAVOR_DISKTEST_DEV");
        assert!(dev.starts_with("/dev/loop"), "only loop devices");
        let only = std::env::var("FAVOR_DISKTEST_FS").ok();
        let mut failed = Vec::new();
        for fs in available_filesystems() {
            if only.as_deref().is_some_and(|o| !o.split(',').any(|x| x == fs)) {
                continue;
            }
            let step = |what: &str, r: Result<String, String>| match r {
                Ok(v) => {
                    eprintln!("  {fs:8} {what}: ok {v}");
                    true
                }
                Err(e) => {
                    eprintln!("  {fs:8} {what}: FAIL {e}");
                    false
                }
            };
            let mut ok = step("format", format(&dev, fs, "Test1").map(|_| String::new()));
            let _ = run("udevadm", &["settle"]);
            let seen = run("blkid", &["-o", "value", "-s", "TYPE", &dev]).unwrap_or_default();
            ok &= step("blkid", if seen.trim() == fs { Ok(seen.trim().into()) } else { Err(format!("type {seen:?}")) });
            if set_label(&dev, fs, "Test2").is_ok() || matches!(fs, "hfsplus") {
                let l = run("blkid", &["-o", "value", "-s", "LABEL", &dev]).unwrap_or_default();
                ok &= step("label", if fs == "hfsplus" || l.trim().eq_ignore_ascii_case("Test2") { Ok(l.trim().into()) } else { Err(format!("label {l:?}")) });
            } else {
                ok &= step("label", Err("set_label failed".into()));
            }
            match mount(&dev, "disktest") {
                Ok(m) => {
                    let w = fs::write(Path::new(&m).join("file"), b"favor").map_err(|e| e.to_string());
                    ok &= step("mount+write", w.map(|_| m.clone()));
                    let opts = fs::read_to_string("/proc/mounts").unwrap_or_default();
                    let line = opts.lines().find(|l| l.split(' ').nth(1) == Some(m.as_str())).unwrap_or("").to_string();
                    ok &= step("nosuid,nodev", if line.contains("nosuid") && line.contains("nodev") { Ok(String::new()) } else { Err(line) });
                    if can_repair(fs) {
                        let back = repair(&dev, fs, &[m.clone()]);
                        ok &= step("repair (mounted)", back.map(|r| format!("{r:?}")));
                    }
                    let mounted = fs::read_to_string("/proc/mounts").unwrap_or_default().lines().any(|l| l.split(' ').nth(1) == Some(m.as_str()));
                    ok &= step("remounted", if mounted { Ok(String::new()) } else { Err("not mounted again".into()) });
                    let data = fs::read(Path::new(&m).join("file")).unwrap_or_default();
                    ok &= step("data kept", if data == b"favor" { Ok(String::new()) } else { Err("file lost".into()) });
                    let _ = unmount_all(&[dev.clone()]);
                    let _ = fs::remove_dir(&m);
                }
                Err(e) => ok &= step("mount", Err(e)),
            }
            if can_repair(fs) {
                ok &= step("repair", repair(&dev, fs, &[]).map(|r| format!("{r:?}")));
                ok &= step("clean is clean", match repair(&dev, fs, &[]) {
                    Ok(Repair::Clean) => Ok(String::new()),
                    other => Err(format!("{other:?}")),
                });
            }
            if !ok {
                failed.push(fs);
            }
        }
        assert!(failed.is_empty(), "failed: {failed:?}");
    }

    /// Repairs the file system on a scratch loop device once and prints the verdict.
    #[test]
    #[ignore]
    fn repair_once() {
        let dev = std::env::var("FAVOR_DISKTEST_DEV").expect("FAVOR_DISKTEST_DEV");
        assert!(dev.starts_with("/dev/loop"), "only loop devices");
        let fs = std::env::var("FAVOR_DISKTEST_FS").expect("FAVOR_DISKTEST_FS");
        eprintln!("VERDICT {fs} {:?}", repair(&dev, &fs, &[]));
    }
}

#[cfg(test)]
mod startup_tests {
    use super::*;
    use favor_config::automount::Automount;

    fn part(name: &str, fs: &str, uuid: &str) -> Partition {
        Partition { name: name.into(), path: format!("/dev/{name}"), fstype: fs.into(), uuid: uuid.into(), ..Default::default() }
    }

    #[test]
    fn partitions_of_an_android_device_are_left_alone() {
        let snap = parse_lsblk(
            r#"{"blockdevices":[
             {"name":"sda","path":"/dev/sda","type":"disk","size":510000000000,"tran":"ufs","pttype":"gpt","mountpoints":[null],"children":[
              {"name":"sda3","path":"/dev/sda3","type":"part","size":33554432,"partn":3,"fstype":"ext4","partlabel":"persist","uuid":"P-1","parttype":"6c95e238-e343-4ba8-b489-8681ed22ad0b","mountpoints":[null]},
              {"name":"sda7","path":"/dev/sda7","type":"part","size":9000000000,"partn":7,"fstype":null,"partlabel":"super","parttype":"89a12de1-5e41-4cb3-8b4c-b1441eb5da38","mountpoints":[null]},
              {"name":"sda15","path":"/dev/sda15","type":"part","size":90000000000,"partn":15,"fstype":"ext4","partlabel":"ubuntu","uuid":"U-1","parttype":"0fc63daf-8483-4772-8e79-3d69d8477de4","parttypename":"Linux filesystem","mountpoints":[null]}]},
             {"name":"sde","path":"/dev/sde","type":"disk","size":8000000000,"tran":"ufs","pttype":"gpt","mountpoints":[null],"children":[
              {"name":"sde6","path":"/dev/sde6","type":"part","size":300000000,"partn":6,"fstype":"vfat","label":"NONAME","partlabel":"modem_a","uuid":"M-1","mountpoints":[null]},
              {"name":"sde9","path":"/dev/sde9","type":"part","size":60000000,"partn":9,"fstype":"ext4","partlabel":"dsp_a","uuid":"D-1","mountpoints":[null]}]}
            ]}"#,
        );
        let got: Vec<String> = startup_mounts(&snap, &Automount::default()).into_iter().map(|(p, _, _)| p).collect();
        assert_eq!(got, vec!["/dev/sda15"], "only the system installed beside Android");
        assert!(snap.disks.iter().all(|d| refuse_system(d).is_err()), "nothing there can be formatted or deleted");
        assert!(raid_candidates(&snap).is_empty());
    }

    #[test]
    fn startup_mounts_ordinary_file_systems_of_fixed_drives() {
        let mut efi = part("sda1", "vfat", "E-1");
        efi.part_type = "EFI System".into();
        let mut sys = part("sda2", "ext4", "S-1");
        sys.system = true;
        sys.mountpoints = vec!["/".into()];
        let mut mounted = part("sda4", "ext4", "M-1");
        mounted.mountpoints = vec!["/run/media/x".into()];
        let mut member = part("sdb1", "linux_raid_member", "R-1");
        member.raid = "md127".into();
        let fixed = Disk {
            name: "sda".into(),
            partitions: vec![efi, sys, part("sda3", "ntfs", "D-1"), mounted, part("sda5", "swap", "W-1"), part("sda6", "ext4", "OFF-1"), part("sda7", "crypto_LUKS", "L-1")],
            ..Default::default()
        };
        let stick = Disk { name: "sdc".into(), removable: true, transport: "usb".into(), partitions: vec![part("sdc1", "exfat", "U-1")], ..Default::default() };
        let array_disk = Disk { name: "sdb".into(), partitions: vec![member], ..Default::default() };
        let raid = Raid { name: "md127".into(), path: "/dev/md127".into(), fstype: "ext4".into(), uuid: "A-1".into(), label: "Raid".into(), state: "clean".into(), ..Default::default() };
        let stopped = Raid { name: "md5".into(), path: "/dev/md5".into(), fstype: "ext4".into(), uuid: "A-2".into(), state: "inactive".into(), ..Default::default() };
        let snap = Snapshot { disks: vec![fixed, stick, array_disk], raids: vec![raid, stopped] };
        let mut cfg = Automount::default();
        cfg.set("OFF-1", false);
        let got: Vec<String> = startup_mounts(&snap, &cfg).into_iter().map(|(p, _, _)| p).collect();
        assert_eq!(got, vec!["/dev/sda3", "/dev/md127"]);
        // Switched back on: mounted again at the next start.
        cfg.set("OFF-1", true);
        assert_eq!(startup_mounts(&snap, &cfg).len(), 3);
    }
}
