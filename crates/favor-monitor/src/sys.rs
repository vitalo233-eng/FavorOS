//! System-wide counters for the Performance page, read from `/proc` and `/sys` under a root
//! directory (tests point it at fixtures). Rates are averages since the previous sample.

use crate::npu::{self, Npu};
use crate::soc::{self, Ram, Zones};
use std::collections::HashMap;
use std::fs;
use std::path::{Path, PathBuf};

/// Filesystem root for `/proc` and `/sys` (`/` in the app, a fixture dir in tests).
#[derive(Debug, Clone)]
pub struct Root(pub PathBuf);

impl Default for Root {
    fn default() -> Self {
        Root(PathBuf::from("/"))
    }
}

impl Root {
    pub fn path(&self, rel: &str) -> PathBuf {
        self.0.join(rel.trim_start_matches('/'))
    }
    /// The running system itself (not a test tree).
    pub fn is_live(&self) -> bool {
        self.0 == Path::new("/")
    }
    pub fn read(&self, rel: &str) -> String {
        fs::read_to_string(self.path(rel)).unwrap_or_default()
    }
    pub fn num<T: std::str::FromStr>(&self, rel: &str) -> Option<T> {
        self.read(rel).trim().parse().ok()
    }
    pub fn list(&self, rel: &str) -> Vec<String> {
        let mut v: Vec<String> = fs::read_dir(self.path(rel))
            .into_iter()
            .flatten()
            .flatten()
            .map(|e| e.file_name().to_string_lossy().into_owned())
            .collect();
        v.sort_by_key(|a| natural(a));
        v
    }
}

/// Sort key that orders `cpu2` before `cpu10`.
fn natural(s: &str) -> (String, u64) {
    let digits = s.trim_start_matches(|c: char| !c.is_ascii_digit());
    let prefix = &s[..s.len() - digits.len()];
    (prefix.to_string(), digits.parse().unwrap_or(0))
}

// ───────────────────────────── CPU ─────────────────────────────

#[derive(Debug, Clone, Default, PartialEq)]
pub struct CpuInfo {
    pub model: String,
    pub cores: u32,
    pub threads: u32,
    /// ("L1", bytes), ("L2", bytes), ("L3", bytes) — totals over the package. Only the levels whose
    /// size is known.
    pub caches: Vec<(String, u64)>,
    pub base_mhz: Option<f32>,
    pub max_mhz: Option<f32>,
    pub driver: String,
    pub governor: String,
    pub epp: String,
}

#[derive(Debug, Clone, Default, PartialEq)]
pub struct CpuSample {
    pub total: f32,
    pub cores: Vec<f32>,
    /// Per logical processor: current frequency (MHz) and its physical core's temperature.
    pub core_mhz: Vec<Option<f32>>,
    pub core_temp: Vec<Option<f32>>,
    pub mhz: f32,
    pub temp: Option<f32>,
    pub handles: u64,
    pub uptime: u64,
}

/// `cpu` lines of /proc/stat → (busy, total) jiffies; first entry is the aggregate.
pub fn parse_cpu_lines(stat: &str) -> Vec<(u64, u64)> {
    stat.lines()
        .filter(|l| l.starts_with("cpu"))
        .map(|l| {
            let v: Vec<u64> = l.split_whitespace().skip(1).filter_map(|x| x.parse().ok()).collect();
            let total: u64 = v.iter().take(8).sum();
            let idle = v.get(3).copied().unwrap_or(0) + v.get(4).copied().unwrap_or(0);
            (total.saturating_sub(idle), total)
        })
        .collect()
}

pub fn percent(now: (u64, u64), before: (u64, u64)) -> f32 {
    let busy = now.0.saturating_sub(before.0) as f32;
    let total = now.1.saturating_sub(before.1) as f32;
    if total <= 0.0 {
        0.0
    } else {
        (busy / total * 100.0).clamp(0.0, 100.0)
    }
}

fn parse_size_k(s: &str) -> u64 {
    let s = s.trim();
    let (n, mult) = if let Some(n) = s.strip_suffix('K') {
        (n, 1024)
    } else if let Some(n) = s.strip_suffix('M') {
        (n, 1024 * 1024)
    } else {
        (s, 1)
    };
    n.parse::<u64>().unwrap_or(0) * mult
}

pub fn cpu_info(root: &Root) -> CpuInfo {
    let info = root.read("proc/cpuinfo");
    let field = |name: &str| {
        info.lines().find_map(|l| {
            let (k, v) = l.split_once(':')?;
            (k.trim() == name).then(|| v.trim().to_string())
        })
    };
    let threads = info.lines().filter(|l| l.starts_with("processor")).count() as u32;
    let mut core_ids = std::collections::HashSet::new();
    let mut phys = String::new();
    for l in info.lines() {
        if let Some((k, v)) = l.split_once(':') {
            match k.trim() {
                "physical id" => phys = v.trim().to_string(),
                "core id" => {
                    core_ids.insert((phys.clone(), v.trim().to_string()));
                }
                _ => {}
            }
        }
    }
    let cores = if core_ids.is_empty() { threads } else { core_ids.len() as u32 };

    // Caches: sum unique shared_cpu_map instances per level.
    let mut caches: Vec<(String, u64)> = Vec::new();
    let mut unknown = std::collections::HashSet::new();
    let mut seen = std::collections::HashSet::new();
    for cpu in root.list("sys/devices/system/cpu").into_iter().filter(|n| n.starts_with("cpu") && n[3..].parse::<u32>().is_ok()) {
        for idx in root.list(&format!("sys/devices/system/cpu/{cpu}/cache")).into_iter().filter(|n| n.starts_with("index")) {
            let base = format!("sys/devices/system/cpu/{cpu}/cache/{idx}");
            let level = root.read(&format!("{base}/level")).trim().to_string();
            let map = root.read(&format!("{base}/shared_cpu_map")).trim().to_string();
            let kind = root.read(&format!("{base}/type")).trim().to_string();
            if level.is_empty() || !seen.insert((level.clone(), kind, map)) {
                continue;
            }
            let size = parse_size_k(&root.read(&format!("{base}/size")));
            let name = format!("L{level}");
            // A device tree may tell how a cache is shared and not how large it is.
            if size == 0 {
                unknown.insert(name);
                continue;
            }
            match caches.iter_mut().find(|(n, _)| *n == name) {
                Some(c) => c.1 += size,
                None => caches.push((name, size)),
            }
        }
    }
    caches.retain(|(name, _)| !unknown.contains(name));
    caches.sort();

    let freq = "sys/devices/system/cpu/cpu0/cpufreq";
    let khz = |f: &str| root.num::<f32>(&format!("{freq}/{f}")).map(|k| k / 1000.0);
    // On heterogeneous ARM64 SoCs (big.LITTLE), max frequency lives on the highest policy (e.g. policy6).
    let max_mhz = root
        .list("sys/devices/system/cpu/cpufreq")
        .into_iter()
        .filter(|n| n.starts_with("policy"))
        .filter_map(|p| root.num::<f32>(&format!("sys/devices/system/cpu/cpufreq/{p}/cpuinfo_max_freq")).map(|k| k / 1000.0))
        .fold(None::<f32>, |acc, v| Some(acc.map_or(v, |a| a.max(v))))
        .or_else(|| khz("cpuinfo_max_freq"));
    let model = field("model name")
        .or_else(|| field("Model"))
        .or_else(|| {
            if let Some(n) = favor_config::board::soc_name(&root.path("")) {
                return Some(n.to_string());
            }
            let dt_model = fs::read(root.path("proc/device-tree/model")).unwrap_or_default();
            let s = String::from_utf8_lossy(&dt_model).trim_matches('\0').trim().to_string();
            (!s.is_empty()).then_some(s)
        })
        .unwrap_or_default();
    CpuInfo {
        model,
        cores,
        threads,
        caches,
        base_mhz: khz("base_frequency"),
        max_mhz,
        driver: root.read(&format!("{freq}/scaling_driver")).trim().to_string(),
        governor: root.read(&format!("{freq}/scaling_governor")).trim().to_string(),
        epp: root.read(&format!("{freq}/energy_performance_preference")).trim().to_string(),
    }
}

/// Current frequency of each logical processor in MHz (cpufreq `scaling_cur_freq`).
fn cores_mhz(root: &Root, threads: u32) -> Vec<Option<f32>> {
    (0..threads)
        .map(|i| root.num::<f32>(&format!("sys/devices/system/cpu/cpu{i}/cpufreq/scaling_cur_freq")).map(|k| k / 1000.0))
        .collect()
}

/// Temperature of each logical processor's physical core: Intel `coretemp` has a «Core N»
/// sensor per core (N = `topology/core_id`) in one hwmon per «Package id P». Other chips
/// report the package only: nothing per core then.
fn cores_temp(root: &Root, threads: u32) -> Vec<Option<f32>> {
    let mut by_core = std::collections::HashMap::new();
    for hw in root.list("sys/class/hwmon") {
        let base = format!("sys/class/hwmon/{hw}");
        if root.read(&format!("{base}/name")).trim() != "coretemp" {
            continue;
        }
        let mut package = None;
        let mut cores = vec![];
        for f in root.list(&base) {
            let Some(n) = f.strip_prefix("temp").and_then(|r| r.strip_suffix("_label")) else { continue };
            let label = root.read(&format!("{base}/{f}"));
            let Some(t) = root.num::<f32>(&format!("{base}/temp{n}_input")) else { continue };
            if let Some(p) = label.trim().strip_prefix("Package id ") {
                package = p.trim().parse::<u32>().ok();
            } else if let Some(c) = label.trim().strip_prefix("Core ").and_then(|c| c.trim().parse::<u32>().ok()) {
                cores.push((c, t / 1000.0));
            }
        }
        for (c, t) in cores {
            by_core.insert((package.unwrap_or(0), c), t);
        }
    }
    if by_core.is_empty() {
        return vec![None; threads as usize];
    }
    (0..threads)
        .map(|i| {
            let topo = format!("sys/devices/system/cpu/cpu{i}/topology");
            let pkg = root.num::<u32>(&format!("{topo}/physical_package_id")).unwrap_or(0);
            root.num::<u32>(&format!("{topo}/core_id")).and_then(|c| by_core.get(&(pkg, c)).copied())
        })
        .collect()
}

/// Average current frequency in MHz: cpufreq per processor, else `/proc/cpuinfo`.
fn cpu_mhz(root: &Root, per_core: &[Option<f32>]) -> f32 {
    let known: Vec<f32> = per_core.iter().flatten().copied().collect();
    if !known.is_empty() {
        return known.iter().sum::<f32>() / known.len() as f32;
    }
    let mhz: Vec<f32> = root
        .read("proc/cpuinfo")
        .lines()
        .filter_map(|l| l.strip_prefix("cpu MHz").and_then(|r| r.split_once(':')).and_then(|(_, v)| v.trim().parse().ok()))
        .collect();
    if mhz.is_empty() {
        0.0
    } else {
        mhz.iter().sum::<f32>() / mhz.len() as f32
    }
}

/// hwmon sensors by chip name: `k10temp` (AMD Tctl), `coretemp` (Intel package), `zenpower`,
/// `cpu_thermal` (ARM); then the thermal zones named after the processor (`zones`), then the first
/// zone there is.
pub fn cpu_temp(root: &Root, zones: Option<f32>) -> Option<f32> {
    let hwmons = root.list("sys/class/hwmon");
    // Package sensors first; ACPI zones often report a constant board value.
    for chip in ["k10temp", "zenpower", "coretemp", "cpu_thermal", "acpitz"] {
        for hw in &hwmons {
            let base = format!("sys/class/hwmon/{hw}");
            if root.read(&format!("{base}/name")).trim() == chip {
                if let Some(m) = root.num::<f32>(&format!("{base}/temp1_input")) {
                    return Some(m / 1000.0);
                }
            }
        }
    }
    zones.or_else(|| root.num::<f32>("sys/class/thermal/thermal_zone0/temp").map(|m| m / 1000.0))
}

// ───────────────────────────── Memory ─────────────────────────────

#[derive(Debug, Clone, Default, PartialEq)]
pub struct Zram {
    pub name: String,
    pub disksize: u64,
    /// Uncompressed data stored.
    pub orig: u64,
    /// Compressed size.
    pub compr: u64,
    /// RAM actually used, including allocator overhead.
    pub used: u64,
    pub algorithm: String,
}

impl Zram {
    pub fn ratio(&self) -> f32 {
        if self.used == 0 {
            0.0
        } else {
            self.orig as f32 / self.used as f32
        }
    }
}

#[derive(Debug, Clone, Default, PartialEq)]
pub struct SwapDev {
    pub path: String,
    pub size: u64,
    pub used: u64,
    pub priority: i32,
}

#[derive(Debug, Clone, Default, PartialEq)]
pub struct MemSample {
    pub total: u64,
    pub used: u64,
    pub available: u64,
    pub free: u64,
    pub cached: u64,
    pub buffers: u64,
    pub shmem: u64,
    pub swap_total: u64,
    pub swap_used: u64,
    /// PSI `some avg10`: share of time at least one task stalled on memory, %.
    pub pressure: f32,
    pub zram: Vec<Zram>,
    pub swaps: Vec<SwapDev>,
    /// Memory slots of the board (read once).
    pub dimms: Vec<Dimm>,
    /// Soldered memory of a phone or a tablet (read once), and its temperature.
    pub soldered: Option<Ram>,
    pub temp: Option<f32>,
}

/// One memory slot of the board (SMBIOS "Memory Device").
#[derive(Debug, Clone, Default, PartialEq)]
pub struct Dimm {
    /// Slot name on the board (`DIMM_A2`, `Controller0-ChannelA-DIMM1`).
    pub slot: String,
    /// 0 = the slot is empty.
    pub size: u64,
    /// `DDR5`, `DDR4`, `LPDDR5`…
    pub kind: String,
    /// `DIMM`, `SODIMM`, soldered…
    pub form: String,
    /// What the module can do and what it runs at now, MT/s.
    pub speed: u32,
    pub configured_speed: u32,
    pub maker: String,
    pub part: String,
}

fn dmi_memory_type(code: u8) -> &'static str {
    match code {
        0x12 => "DDR",
        0x13 => "DDR2",
        0x18 => "DDR3",
        0x1A => "DDR4",
        0x1B => "LPDDR",
        0x1C => "LPDDR2",
        0x1D => "LPDDR3",
        0x1E => "LPDDR4",
        0x22 => "DDR5",
        0x23 => "LPDDR5",
        _ => "",
    }
}

fn dmi_form_factor(code: u8) -> &'static str {
    match code {
        0x09 => "DIMM",
        0x0D => "SODIMM",
        0x0B => "Row of chips",
        0x0F => "FB-DIMM",
        _ => "",
    }
}

/// Memory slots from the raw SMBIOS table (`/sys/firmware/dmi/tables/DMI`, readable by root):
/// every structure is a header (type, length, handle), its fields, then its strings, each ended
/// by a zero, the list by one more.
pub fn parse_dmi_memory(table: &[u8]) -> Vec<Dimm> {
    let mut out = Vec::new();
    let mut i = 0;
    while i + 4 <= table.len() {
        let (kind, len) = (table[i], table[i + 1] as usize);
        if len < 4 || i + len > table.len() {
            break;
        }
        let body = &table[i..i + len];
        // Strings.
        let mut j = i + len;
        let mut strings: Vec<String> = Vec::new();
        loop {
            let Some(end) = table[j.min(table.len())..].iter().position(|b| *b == 0) else {
                j = table.len();
                break;
            };
            if end == 0 {
                // An empty string ends the list; a structure without strings has two zeros.
                j += if strings.is_empty() { 2 } else { 1 };
                break;
            }
            strings.push(String::from_utf8_lossy(&table[j..j + end]).trim().to_string());
            j += end + 1;
        }
        if kind == 127 {
            break;
        }
        if kind == 17 && len >= 0x15 {
            let u16_at = |o: usize| body.get(o + 1).map(|hi| u16::from_le_bytes([body[o], *hi])).unwrap_or(0);
            let text = |o: usize| -> String {
                let idx = body.get(o).copied().unwrap_or(0) as usize;
                let v = if idx == 0 { String::new() } else { strings.get(idx - 1).cloned().unwrap_or_default() };
                // Placeholders boards leave in empty fields.
                let low = v.to_ascii_lowercase();
                if low.is_empty() || low.contains("unknown") || low.contains("not specified") || low.contains("no dimm") || low.contains("to be filled") || low.chars().all(|c| c == '0') {
                    String::new()
                } else {
                    v
                }
            };
            let raw = u16_at(0x0C);
            let size: u64 = match raw {
                0 | 0xFFFF => 0,
                0x7FFF => body.get(0x1C..0x20).map(|b| (u32::from_le_bytes([b[0], b[1], b[2], b[3]]) & 0x7FFF_FFFF) as u64).unwrap_or(0) << 20,
                kb if kb & 0x8000 != 0 => ((kb & 0x7FFF) as u64) << 10,
                mb => (mb as u64) << 20,
            };
            let speed = match u16_at(0x15) {
                0xFFFF => body.get(0x54..0x58).map(|b| u32::from_le_bytes([b[0], b[1], b[2], b[3]])).unwrap_or(0),
                v => v as u32,
            };
            let configured = if len >= 0x22 { u16_at(0x20) as u32 } else { 0 };
            out.push(Dimm {
                slot: text(0x10),
                size,
                kind: dmi_memory_type(body.get(0x12).copied().unwrap_or(0)).to_string(),
                form: dmi_form_factor(body.get(0x0E).copied().unwrap_or(0)).to_string(),
                speed,
                configured_speed: if configured == 0xFFFF { 0 } else { configured },
                maker: if len > 0x17 { text(0x17) } else { String::new() },
                part: if len > 0x1A { text(0x1A) } else { String::new() },
            });
        }
        i = j;
    }
    out
}

/// Memory slots of this computer (SMBIOS). Phones and tablets have no such table: their memory is
/// soldered and says nothing about itself, so there is nothing to list.
pub fn dimms(root: &Root) -> Vec<Dimm> {
    fs::read(root.path("sys/firmware/dmi/tables/DMI")).map(|t| parse_dmi_memory(&t)).unwrap_or_default()
}

pub fn parse_meminfo(text: &str) -> HashMap<String, u64> {
    text.lines()
        .filter_map(|l| {
            let (k, v) = l.split_once(':')?;
            let kb: u64 = v.split_whitespace().next()?.parse().ok()?;
            Some((k.to_string(), kb * 1024))
        })
        .collect()
}

/// `/proc/pressure/memory` → `some avg10`.
pub fn parse_psi(text: &str) -> f32 {
    text.lines()
        .find(|l| l.starts_with("some"))
        .and_then(|l| l.split_whitespace().find_map(|t| t.strip_prefix("avg10=")))
        .and_then(|v| v.parse().ok())
        .unwrap_or(0.0)
}

/// `/sys/block/zramN/mm_stat`: orig_data_size compr_data_size mem_used_total …
pub fn parse_mm_stat(text: &str) -> (u64, u64, u64) {
    let v: Vec<u64> = text.split_whitespace().filter_map(|x| x.parse().ok()).collect();
    (v.first().copied().unwrap_or(0), v.get(1).copied().unwrap_or(0), v.get(2).copied().unwrap_or(0))
}

/// `/proc/swaps` (sizes in KiB).
pub fn parse_swaps(text: &str) -> Vec<SwapDev> {
    text.lines()
        .skip(1)
        .filter_map(|l| {
            let f: Vec<&str> = l.split_whitespace().collect();
            Some(SwapDev {
                path: f.first()?.replace("\\040", " "),
                size: f.get(2)?.parse::<u64>().ok()? * 1024,
                used: f.get(3)?.parse::<u64>().ok()? * 1024,
                priority: f.get(4)?.parse().ok()?,
            })
        })
        .collect()
}

pub fn memory(root: &Root) -> MemSample {
    let m = parse_meminfo(&root.read("proc/meminfo"));
    let g = |k: &str| m.get(k).copied().unwrap_or(0);
    let total = g("MemTotal");
    let available = g("MemAvailable");
    let zram = root
        .list("sys/block")
        .into_iter()
        .filter(|n| n.starts_with("zram"))
        .filter_map(|n| {
            let disksize: u64 = root.num(&format!("sys/block/{n}/disksize"))?;
            if disksize == 0 {
                return None;
            }
            let (orig, compr, used) = parse_mm_stat(&root.read(&format!("sys/block/{n}/mm_stat")));
            let algo = root.read(&format!("sys/block/{n}/comp_algorithm"));
            let algorithm = algo
                .split_whitespace()
                .find(|a| a.starts_with('['))
                .map(|a| a.trim_matches(['[', ']']).to_string())
                .unwrap_or_else(|| algo.trim().to_string());
            Some(Zram { name: n, disksize, orig, compr, used, algorithm })
        })
        .collect();
    MemSample {
        total,
        used: total.saturating_sub(available),
        available,
        free: g("MemFree"),
        cached: g("Cached") + g("SReclaimable"),
        buffers: g("Buffers"),
        shmem: g("Shmem"),
        swap_total: g("SwapTotal"),
        swap_used: g("SwapTotal").saturating_sub(g("SwapFree")),
        pressure: parse_psi(&root.read("proc/pressure/memory")),
        zram,
        swaps: parse_swaps(&root.read("proc/swaps")),
        ..Default::default()
    }
}

// ───────────────────────────── Disks ─────────────────────────────

#[derive(Debug, Clone, Default, PartialEq)]
pub struct Raid {
    pub level: String,
    pub state: String,
    pub members: Vec<String>,
    /// `[UU]`-style map; `_` marks a failed/missing member.
    pub health: String,
    /// "resync = 12.5%" etc.
    pub progress: String,
}

impl Raid {
    pub fn degraded(&self) -> bool {
        self.health.contains('_')
    }
}

#[derive(Debug, Clone, Default, PartialEq)]
pub struct Disk {
    pub name: String,
    pub model: String,
    pub size: u64,
    pub rotational: bool,
    pub removable: bool,
    pub read_rate: u64,
    pub write_rate: u64,
    /// Active time, % of the interval (io_ticks).
    pub busy: f32,
    pub mounts: Vec<String>,
    pub raid: Option<Raid>,
}

/// `/proc/mdstat` → md device name → Raid.
pub fn parse_mdstat(text: &str) -> HashMap<String, Raid> {
    let mut out = HashMap::new();
    let mut lines = text.lines().peekable();
    while let Some(l) = lines.next() {
        let Some((name, rest)) = l.split_once(" : ") else { continue };
        let name = name.trim();
        if !name.starts_with("md") {
            continue;
        }
        let mut f = rest.split_whitespace();
        let state = f.next().unwrap_or("").to_string();
        let mut level = String::new();
        let mut members = Vec::new();
        for t in f {
            if t.starts_with("raid") || t == "linear" {
                level = t.to_string();
            } else if let Some(i) = t.find('[') {
                let mut m = t[..i].to_string();
                if t.ends_with("(F)") {
                    m.push_str(" (F)");
                }
                members.push(m);
            } else if t != "(auto-read-only)" {
                members.push(t.to_string());
            }
        }
        let mut raid = Raid { level, state, members, ..Default::default() };
        while let Some(next) = lines.peek() {
            if next.trim().is_empty() || next.contains(" : ") {
                break;
            }
            let t = lines.next().unwrap_or_default();
            if let Some(i) = t.rfind('[') {
                let tail = &t[i..];
                if tail.ends_with(']') && tail[1..tail.len() - 1].chars().all(|c| c == 'U' || c == '_') {
                    raid.health = tail.to_string();
                }
            }
            for key in ["resync", "recovery", "reshape", "check"] {
                if let Some(p) = t.find(key) {
                    let s: String = t[p..].split_whitespace().take(3).collect::<Vec<_>>().join(" ");
                    raid.progress = s;
                }
            }
        }
        out.insert(name.to_string(), raid);
    }
    out
}

/// Whole block devices worth showing: physical disks and md arrays.
pub fn is_disk(name: &str) -> bool {
    !(name.starts_with("loop") || name.starts_with("ram") || name.starts_with("zram") || name.starts_with("dm-") || name.starts_with("sr") || name.starts_with("fd") || name.starts_with("nbd"))
}

/// `/sys/block/X/stat` → (read bytes, written bytes, io_ticks ms).
pub fn parse_block_stat(text: &str) -> (u64, u64, u64) {
    let v: Vec<u64> = text.split_whitespace().filter_map(|x| x.parse().ok()).collect();
    (v.get(2).copied().unwrap_or(0) * 512, v.get(6).copied().unwrap_or(0) * 512, v.get(9).copied().unwrap_or(0))
}

// ───────────────────────────── Network ─────────────────────────────

#[derive(Debug, Clone, Default, PartialEq)]
pub struct Iface {
    pub name: String,
    pub wifi: bool,
    pub up: bool,
    pub rx_rate: u64,
    pub tx_rate: u64,
    pub rx_total: u64,
    pub tx_total: u64,
    pub mac: String,
    pub speed_mbps: Option<u32>,
    pub signal_dbm: Option<f32>,
    pub ipv4: Vec<String>,
    pub ipv6: Vec<String>,
}

/// `/proc/net/wireless` → iface → signal level dBm.
pub fn parse_wireless(text: &str) -> HashMap<String, f32> {
    text.lines()
        .skip(2)
        .filter_map(|l| {
            let (iface, rest) = l.split_once(':')?;
            let f: Vec<&str> = rest.split_whitespace().collect();
            let level: f32 = f.get(2)?.trim_end_matches('.').parse().ok()?;
            Some((iface.trim().to_string(), level))
        })
        .collect()
}

/// IPv4/IPv6 addresses per interface (getifaddrs).
fn addresses() -> HashMap<String, (Vec<String>, Vec<String>)> {
    let mut out: HashMap<String, (Vec<String>, Vec<String>)> = HashMap::new();
    unsafe {
        let mut ifa: *mut libc::ifaddrs = std::ptr::null_mut();
        if libc::getifaddrs(&mut ifa) != 0 {
            return out;
        }
        let mut cur = ifa;
        while !cur.is_null() {
            let a = &*cur;
            if !a.ifa_addr.is_null() {
                let name = std::ffi::CStr::from_ptr(a.ifa_name).to_string_lossy().into_owned();
                match (*a.ifa_addr).sa_family as i32 {
                    libc::AF_INET => {
                        let sin = &*(a.ifa_addr as *const libc::sockaddr_in);
                        let ip = std::net::Ipv4Addr::from(u32::from_be(sin.sin_addr.s_addr));
                        out.entry(name).or_default().0.push(ip.to_string());
                    }
                    libc::AF_INET6 => {
                        let sin = &*(a.ifa_addr as *const libc::sockaddr_in6);
                        let ip = std::net::Ipv6Addr::from(sin.sin6_addr.s6_addr);
                        out.entry(name).or_default().1.push(ip.to_string());
                    }
                    _ => {}
                }
            }
            cur = a.ifa_next;
        }
        libc::freeifaddrs(ifa);
    }
    out
}

// ───────────────────────────── GPU ─────────────────────────────

#[derive(Debug, Clone, Default, PartialEq)]
pub struct Gpu {
    pub card: String,
    pub driver: String,
    pub name: String,
    pub busy: Option<f32>,
    /// Time the card has worked since the start, µs, when the kernel counts it (Adreno).
    pub busy_us: Option<u64>,
    pub vram_used: Option<u64>,
    pub vram_total: Option<u64>,
    pub gtt_used: Option<u64>,
    pub gtt_total: Option<u64>,
    pub sclk_mhz: Option<u32>,
    pub mclk_mhz: Option<u32>,
    pub temp: Option<f32>,
    pub power_w: Option<f32>,
    /// The device of the card, as programs' use of it is called: the PCI address or the name of a
    /// part of the chip (`ae01000.display-controller`).
    pub device: String,
    /// PCI address (`0000:01:00.0`) and ids (`10de:2203`, board `1462:5091`).
    pub pci: String,
    pub ids: String,
    pub board: String,
    /// The firmware's primary card: the one the screen of the computer hangs on.
    pub primary: bool,
    /// `16.0 GT/s PCIe ×16` now, and the most the card can do.
    pub link: String,
    pub link_max: String,
    /// Engine → busy % (3D, video, copy…), for cards that report engines.
    pub engines: Vec<(String, f32)>,
    /// Memory controller, video encoder and decoder load, %.
    pub mem_busy: Option<f32>,
    pub enc: Option<f32>,
    pub dec: Option<f32>,
    pub fan: Option<f32>,
    pub power_limit_w: Option<f32>,
    pub pstate: String,
    pub driver_version: String,
    pub vbios: String,
    pub sclk_max_mhz: Option<u32>,
    /// Frequency range of the card (Intel), MHz.
    pub freq_min_mhz: Option<u32>,
    pub freq_max_mhz: Option<u32>,
    /// Programs on the card: (pid, busy %, memory bytes), busiest first.
    pub procs: Vec<(u32, Option<f32>, u64)>,
}

/// One line of `nvidia-smi --query-gpu=…` (see [`NVIDIA_QUERY`]).
#[derive(Debug, Clone, Default, PartialEq)]
pub struct NvidiaStat {
    pub pci: String,
    pub busy: Option<f32>,
    pub mem_busy: Option<f32>,
    pub vram_used: Option<u64>,
    pub vram_total: Option<u64>,
    pub temp: Option<f32>,
    pub power_w: Option<f32>,
    pub power_limit_w: Option<f32>,
    pub fan: Option<f32>,
    pub sclk_mhz: Option<u32>,
    pub mclk_mhz: Option<u32>,
    pub enc: Option<f32>,
    pub dec: Option<f32>,
    pub driver_version: String,
    pub pstate: String,
    pub vbios: String,
    pub sclk_max_mhz: Option<u32>,
}

pub const NVIDIA_QUERY: &str = "pci.bus_id,utilization.gpu,utilization.memory,memory.used,memory.total,temperature.gpu,power.draw,power.limit,fan.speed,clocks.current.graphics,clocks.current.memory,utilization.encoder,utilization.decoder,driver_version,pstate,vbios_version,clocks.max.graphics";

/// `00000000:01:00.0` (nvidia-smi) → `0000:01:00.0` (sysfs).
fn short_pci(s: &str) -> String {
    let s = s.trim().to_ascii_lowercase();
    match s.split_once(':') {
        Some((dom, rest)) if dom.len() > 4 => format!("{}:{rest}", &dom[dom.len() - 4..]),
        _ => s,
    }
}

pub fn parse_nvidia_line(line: &str) -> Option<NvidiaStat> {
    let f: Vec<&str> = line.split(',').map(str::trim).collect();
    if f.len() < 17 || !f[0].contains(':') {
        return None;
    }
    // "[N/A]", "[Not Supported]" and the like are simply absent.
    let num = |i: usize| f[i].parse::<f32>().ok();
    let text = |i: usize| if f[i].starts_with('[') { String::new() } else { f[i].to_string() };
    Some(NvidiaStat {
        pci: short_pci(f[0]),
        busy: num(1),
        mem_busy: num(2),
        vram_used: num(3).map(|m| (m as u64) << 20),
        vram_total: num(4).map(|m| (m as u64) << 20),
        temp: num(5),
        power_w: num(6),
        power_limit_w: num(7),
        fan: num(8),
        sclk_mhz: num(9).map(|v| v as u32),
        mclk_mhz: num(10).map(|v| v as u32),
        enc: num(11),
        dec: num(12),
        driver_version: text(13),
        pstate: text(14),
        vbios: text(15),
        sclk_max_mhz: num(16).map(|v| v as u32),
    })
}

/// A row of `nvidia-smi pmon -s um`: (card index, pid, busy %, memory bytes).
pub fn parse_nvidia_pmon(line: &str) -> Option<(u32, u32, Option<f32>, u64)> {
    let f: Vec<&str> = line.split_whitespace().collect();
    if line.trim_start().starts_with('#') || f.len() < 10 {
        return None;
    }
    let (idx, pid) = (f[0].parse().ok()?, f[1].parse().ok()?);
    Some((idx, pid, f[3].parse().ok(), f[9].parse::<u64>().unwrap_or(0) << 20))
}

/// NVIDIA's driver keeps its numbers to itself; `nvidia-smi` in loop mode hands them over once a
/// second: one process for the cards, one for the programs on them. Both stop with this program
/// (their pipe closes).
pub struct NvidiaPoller {
    cards: std::sync::Arc<std::sync::Mutex<Vec<NvidiaStat>>>,
    /// (card index, pid) → (busy %, memory, when seen).
    procs: std::sync::Arc<std::sync::Mutex<HashMap<(u32, u32), (Option<f32>, u64, std::time::Instant)>>>,
}

impl NvidiaPoller {
    fn follow(args: Vec<String>, mut on_line: impl FnMut(&str) + Send + 'static) {
        use std::io::BufRead;
        std::thread::spawn(move || loop {
            let child = std::process::Command::new("nvidia-smi")
                .args(&args)
                .stdin(std::process::Stdio::null())
                .stdout(std::process::Stdio::piped())
                .stderr(std::process::Stdio::null())
                .spawn();
            let Ok(mut child) = child else { return };
            if let Some(out) = child.stdout.take() {
                for line in std::io::BufReader::new(out).lines() {
                    let Ok(line) = line else { break };
                    on_line(&line);
                }
            }
            let _ = child.kill();
            let _ = child.wait();
            std::thread::sleep(std::time::Duration::from_secs(2));
        });
    }

    pub fn start() -> Self {
        let cards = std::sync::Arc::new(std::sync::Mutex::new(Vec::<NvidiaStat>::new()));
        let procs = std::sync::Arc::new(std::sync::Mutex::new(HashMap::new()));
        let c = cards.clone();
        let q = format!("--query-gpu={NVIDIA_QUERY}");
        Self::follow(vec![q, "--format=csv,noheader,nounits".into(), "-l".into(), "1".into()], move |l| {
            if let (Some(st), Ok(mut v)) = (parse_nvidia_line(l), c.lock()) {
                match v.iter_mut().find(|x| x.pci == st.pci) {
                    Some(x) => *x = st,
                    None => v.push(st),
                }
            }
        });
        let p = procs.clone();
        Self::follow(vec!["pmon".into(), "-s".into(), "um".into(), "-d".into(), "1".into()], move |l| {
            if let (Some((idx, pid, busy, mem)), Ok(mut m)) = (parse_nvidia_pmon(l), p.lock()) {
                m.insert((idx, pid), (busy, mem, std::time::Instant::now()));
            }
        });
        NvidiaPoller { cards, procs }
    }

    /// The card at `pci` and its position among NVIDIA cards.
    pub fn card(&self, pci: &str) -> Option<(usize, NvidiaStat)> {
        let v = self.cards.lock().ok()?;
        v.iter().position(|x| x.pci == pci).map(|i| (i, v[i].clone()))
    }

    /// Programs on NVIDIA card number `idx`, busiest first; rows not seen for 3 s are dropped.
    pub fn procs(&self, idx: usize) -> Vec<(u32, Option<f32>, u64)> {
        let Ok(mut m) = self.procs.lock() else { return vec![] };
        m.retain(|_, v| v.2.elapsed().as_secs() < 3);
        let mut v: Vec<_> = m.iter().filter(|((i, _), _)| *i as usize == idx).map(|((_, pid), (b, mem, _))| (*pid, *b, *mem)).collect();
        v.sort_by(|a, b| b.1.unwrap_or(0.0).total_cmp(&a.1.unwrap_or(0.0)).then(b.2.cmp(&a.2)).then(a.0.cmp(&b.0)));
        v
    }
}

/// `16.0 GT/s PCIe` + width 16 → `16.0 GT/s PCIe ×16`.
fn pcie_link(speed: &str, width: &str) -> String {
    let (speed, width) = (speed.trim(), width.trim());
    if speed.is_empty() || speed.starts_with("Unknown") || width.is_empty() || width == "0" {
        return String::new();
    }
    format!("{speed} ×{width}")
}

/// Active level of `pp_dpm_sclk` (`1: 2200Mhz *`).
pub fn parse_dpm(text: &str) -> Option<u32> {
    text.lines()
        .find(|l| l.trim_end().ends_with('*'))
        .and_then(|l| l.split_whitespace().nth(1))
        .and_then(|v| v.to_ascii_lowercase().trim_end_matches("mhz").parse().ok())
}

/// Device name from `pci.ids` (hwdata), e.g. "Rembrandt [Radeon 680M]".
pub fn pci_name(root: &Root, vendor: &str, device: &str) -> Option<String> {
    let vendor = vendor.trim().trim_start_matches("0x").to_ascii_lowercase();
    let device = device.trim().trim_start_matches("0x").to_ascii_lowercase();
    if vendor.is_empty() || device.is_empty() {
        return None;
    }
    for db in ["usr/share/hwdata/pci.ids", "usr/share/misc/pci.ids"] {
        let text = root.read(db);
        if text.is_empty() {
            continue;
        }
        let mut in_vendor = false;
        let mut vendor_name = String::new();
        for l in text.lines() {
            if l.starts_with('#') || l.is_empty() {
                continue;
            }
            if !l.starts_with('\t') {
                in_vendor = l.starts_with(&vendor);
                if in_vendor {
                    vendor_name = l[vendor.len()..].trim().to_string();
                }
            } else if in_vendor && !l.starts_with("\t\t") {
                let t = l.trim_start();
                if t.starts_with(&device) {
                    return Some(gpu_marketing_name(&vendor, &vendor_name, t[device.len()..].trim()));
                }
            }
        }
    }
    None
}

/// amdgpu's `gpu_busy_percent` is an instantaneous 0/100-ish reading; a background thread polls
/// it 20 times per second and `take()` returns the mean since the previous call.
pub struct BusyPoller {
    acc: std::sync::Arc<std::sync::Mutex<HashMap<String, (f32, u32)>>>,
}

impl BusyPoller {
    pub fn start(root: &Root, cards: Vec<String>) -> Self {
        let acc = std::sync::Arc::new(std::sync::Mutex::new(HashMap::new()));
        let (a, root) = (acc.clone(), root.clone());
        if !cards.is_empty() {
            std::thread::spawn(move || loop {
                for c in &cards {
                    if let Some(v) = root.num::<f32>(&format!("sys/class/drm/{c}/device/gpu_busy_percent")) {
                        if let Ok(mut m) = a.lock() {
                            let e = m.entry(c.clone()).or_insert((0.0, 0));
                            e.0 += v;
                            e.1 += 1;
                        }
                    }
                }
                std::thread::sleep(std::time::Duration::from_millis(50));
            });
        }
        BusyPoller { acc }
    }

    pub fn take(&self, card: &str) -> Option<f32> {
        let mut m = self.acc.lock().ok()?;
        let (sum, n) = m.remove(card)?;
        (n > 0).then(|| sum / n as f32)
    }
}

/// `names` caches card → marketing name (pci.ids is >1 MB, read it once).
/// "Rembrandt [Radeon 680M]" from AMD → "AMD Radeon 680M"; names without brackets are kept.
pub fn gpu_marketing_name(vendor_id: &str, vendor: &str, device: &str) -> String {
    let short = match vendor_id {
        "1002" => "AMD".to_string(),
        "10de" => "NVIDIA".to_string(),
        "8086" => "Intel".to_string(),
        _ => vendor.split_whitespace().next().unwrap_or("").replace(',', ""),
    };
    let model = match (device.rfind('['), device.rfind(']')) {
        (Some(a), Some(b)) if b > a + 1 => device[a + 1..b].to_string(),
        _ => device.to_string(),
    };
    // "Radeon 680M / 660M" style lists: keep the first.
    let model = model.split(" / ").next().unwrap_or(&model).to_string();
    if model.starts_with(&short) {
        model
    } else {
        format!("{short} {model}")
    }
}

pub fn gpus(root: &Root, names: &mut HashMap<String, String>) -> Vec<Gpu> {
    let mut out = Vec::new();
    for card in root.list("sys/class/drm").into_iter().filter(|n| n.starts_with("card") && !n.contains('-')) {
        let dev = format!("sys/class/drm/{card}/device");
        let driver = fs::read_link(root.path(&format!("{dev}/driver")))
            .ok()
            .and_then(|p| p.file_name().map(|n| n.to_string_lossy().into_owned()))
            .unwrap_or_default();
        if driver.is_empty() || matches!(driver.as_str(), "simple-framebuffer" | "simpledrm" | "efifb") {
            continue;
        }
        let name = names
            .entry(card.clone())
            .or_insert_with(|| {
                let product: String = root.read(&format!("{dev}/product_name")).trim().chars().take(80).collect();
                if !product.is_empty() {
                    return product;
                }
                let vendor = root.read(&format!("{dev}/vendor"));
                let device = root.read(&format!("{dev}/device"));
                if let Some(p) = pci_name(root, &vendor, &device) {
                    return p;
                }
                if driver == "msm_dpu" || driver == "msm" {
                    return favor_config::adreno::find(&root.path("sys")).map_or("Qualcomm Adreno".to_string(), |a| a.name);
                }
                driver.clone()
            })
            .clone();
        let (mut temp, mut power_w) = (None, None);
        for hw in root.list(&format!("{dev}/hwmon")) {
            let base = format!("{dev}/hwmon/{hw}");
            temp = temp.or_else(|| root.num::<f32>(&format!("{base}/temp1_input")).map(|m| m / 1000.0));
            power_w = power_w.or_else(|| {
                root.num::<f32>(&format!("{base}/power1_average"))
                    .or_else(|| root.num::<f32>(&format!("{base}/power1_input")))
                    .map(|u| u / 1_000_000.0)
            });
        }
        let hex = |f: &str| root.read(&format!("{dev}/{f}")).trim().trim_start_matches("0x").to_ascii_lowercase();
        let device = fs::read_link(root.path(&dev))
            .ok()
            .and_then(|p| p.file_name().map(|n| n.to_string_lossy().into_owned()))
            .unwrap_or_default();
        let board = match (hex("subsystem_vendor"), hex("subsystem_device")) {
            (v, d) if !v.is_empty() && !d.is_empty() && v != "0000" => format!("{v}:{d}"),
            _ => String::new(),
        };
        // Intel: frequency of the card instead of clock levels; ARM64 SoCs: devfreq (*gpu*).
        let gt = |f: &str| root.num::<u32>(&format!("sys/class/drm/{card}/{f}"));
        let devfreq_gpu = if driver == "msm_dpu" || driver == "msm" || driver == "panfrost" || driver == "panthor" {
            root.list("sys/class/devfreq").into_iter().find(|n| n.contains("gpu"))
        } else {
            None
        };
        let df_mhz = |f: &str| {
            devfreq_gpu
                .as_deref()
                .and_then(|d| root.num::<u64>(&format!("sys/class/devfreq/{d}/{f}")))
                .map(|hz| (hz / 1_000_000) as u32)
        };
        let sclk_mhz = parse_dpm(&root.read(&format!("{dev}/pp_dpm_sclk")))
            // 0: it slept at that very moment.
            .or_else(|| gt("gt_act_freq_mhz").filter(|f| *f > 0))
            .or_else(|| gt("gt_cur_freq_mhz"))
            .or_else(|| df_mhz("cur_freq"));
        let freq_min_mhz = gt("gt_min_freq_mhz").or_else(|| df_mhz("min_freq"));
        let freq_max_mhz = gt("gt_max_freq_mhz").or_else(|| df_mhz("max_freq"));
        let is_platform_gpu = devfreq_gpu.is_some();
        let on_pci = !hex("vendor").is_empty();
        out.push(Gpu {
            ids: if on_pci { format!("{}:{}", hex("vendor"), hex("device")) } else { String::new() },
            busy_us: devfreq_gpu.as_deref().and_then(|d| root.num(&format!("sys/class/devfreq/{d}/device/gpu_busy_time_us"))),
            board,
            primary: root.read(&format!("{dev}/boot_vga")).trim() == "1" || is_platform_gpu,
            link: pcie_link(&root.read(&format!("{dev}/current_link_speed")), &root.read(&format!("{dev}/current_link_width"))),
            link_max: pcie_link(&root.read(&format!("{dev}/max_link_speed")), &root.read(&format!("{dev}/max_link_width"))),
            freq_min_mhz,
            freq_max_mhz,
            pci: if on_pci { device.clone() } else { String::new() },
            device,
            sclk_mhz,
            card,
            busy: root.num(&format!("{dev}/gpu_busy_percent")),
            vram_used: root.num(&format!("{dev}/mem_info_vram_used")),
            vram_total: root.num(&format!("{dev}/mem_info_vram_total")),
            gtt_used: root.num(&format!("{dev}/mem_info_gtt_used")),
            gtt_total: root.num(&format!("{dev}/mem_info_gtt_total")),
            mclk_mhz: parse_dpm(&root.read(&format!("{dev}/pp_dpm_mclk"))),
            temp,
            power_w,
            driver,
            name,
            ..Default::default()
        });
    }
    out
}

/// Puts NVIDIA's own numbers into the card found in sysfs.
pub fn apply_nvidia(g: &mut Gpu, st: &NvidiaStat, procs: Vec<(u32, Option<f32>, u64)>) {
    g.busy = st.busy.or(g.busy);
    g.mem_busy = st.mem_busy;
    g.vram_used = st.vram_used.or(g.vram_used);
    g.vram_total = st.vram_total.or(g.vram_total);
    g.temp = st.temp.or(g.temp);
    g.power_w = st.power_w.or(g.power_w);
    g.power_limit_w = st.power_limit_w;
    g.fan = st.fan;
    g.sclk_mhz = st.sclk_mhz.or(g.sclk_mhz);
    g.mclk_mhz = st.mclk_mhz.or(g.mclk_mhz);
    g.sclk_max_mhz = st.sclk_max_mhz;
    g.enc = st.enc;
    g.dec = st.dec;
    g.driver_version = st.driver_version.clone();
    g.pstate = st.pstate.clone();
    g.vbios = st.vbios.clone();
    g.procs = procs;
}

// ───────────────────────────── Battery ─────────────────────────────

#[derive(Debug, Clone, Default, PartialEq)]
pub struct Battery {
    pub name: String,
    pub percent: f32,
    /// "Charging", "Discharging", "Full", "Not charging".
    pub status: String,
    pub power_w: Option<f32>,
    pub energy_now_wh: Option<f32>,
    pub energy_full_wh: Option<f32>,
    pub energy_design_wh: Option<f32>,
    pub cycles: Option<u32>,
    pub model: String,
    pub technology: String,
}

impl Battery {
    /// Health = full / design, %.
    pub fn health(&self) -> Option<f32> {
        match (self.energy_full_wh, self.energy_design_wh) {
            (Some(f), Some(d)) if d > 0.0 => Some((f / d * 100.0).min(100.0)),
            _ => None,
        }
    }
    /// Seconds to empty (discharging) or to full (charging).
    pub fn time_left(&self) -> Option<u64> {
        let p = self.power_w.filter(|p| *p > 0.1)?;
        let now = self.energy_now_wh?;
        let wh = match self.status.as_str() {
            "Discharging" => now,
            "Charging" => self.energy_full_wh? - now,
            _ => return None,
        };
        (wh > 0.0).then(|| (wh / p * 3600.0) as u64)
    }
}

pub fn batteries(root: &Root) -> Vec<Battery> {
    let mut out = Vec::new();
    for ps in root.list("sys/class/power_supply") {
        let base = format!("sys/class/power_supply/{ps}");
        if root.read(&format!("{base}/type")).trim() != "Battery" || root.read(&format!("{base}/scope")).trim() == "Device" {
            continue;
        }
        let micro = |f: &str| root.num::<f64>(&format!("{base}/{f}")).map(|v| v / 1_000_000.0);
        let voltage = micro("voltage_min_design").or_else(|| micro("voltage_now")).unwrap_or(0.0);
        // energy_* in µWh, or charge_* in µAh × voltage.
        let wh = |e: &str, c: &str| micro(e).or_else(|| micro(c).map(|ah| ah * voltage)).map(|v| v as f32);
        // Some drivers have a power that is always 0 next to a true current.
        let power = micro("power_now").filter(|w| *w != 0.0).or_else(|| Some(micro("current_now")? * micro("voltage_now")?)).or_else(|| micro("power_now")).map(|w| w.abs() as f32);
        out.push(Battery {
            name: ps,
            percent: root.num(&format!("{base}/capacity")).unwrap_or(0.0),
            status: root.read(&format!("{base}/status")).trim().to_string(),
            power_w: power,
            energy_now_wh: wh("energy_now", "charge_now"),
            energy_full_wh: wh("energy_full", "charge_full"),
            energy_design_wh: wh("energy_full_design", "charge_full_design"),
            cycles: root.num::<u32>(&format!("{base}/cycle_count")).filter(|c| *c > 0),
            model: root.read(&format!("{base}/model_name")).trim().to_string(),
            technology: root.read(&format!("{base}/technology")).trim().to_string(),
        });
    }
    out
}

// ───────────────────────────── Sampler ─────────────────────────────

#[derive(Debug, Clone, Default, PartialEq)]
pub struct SysSample {
    pub cpu: CpuSample,
    pub mem: MemSample,
    pub disks: Vec<Disk>,
    pub ifaces: Vec<Iface>,
    pub gpus: Vec<Gpu>,
    pub npus: Vec<Npu>,
    pub batteries: Vec<Battery>,
}

#[derive(Default)]
pub struct SysSampler {
    pub root: Root,
    pub info: CpuInfo,
    prev_at: Option<std::time::Instant>,
    prev_cpu: Vec<(u64, u64)>,
    prev_disk: HashMap<String, (u64, u64, u64)>,
    prev_net: HashMap<String, (u64, u64)>,
    tick: u64,
    gpu_names: HashMap<String, String>,
    busy: Option<BusyPoller>,
    nvidia: Option<NvidiaPoller>,
    dimms: Option<(Vec<Dimm>, Option<Ram>)>,
    zones: Zones,
    /// Card or neural module → the time it has worked, µs.
    prev_busy: HashMap<String, u64>,
    slow: (Vec<Battery>, HashMap<String, Vec<String>>),
}

impl SysSampler {
    pub fn new(root: Root) -> Self {
        let info = cpu_info(&root);
        SysSampler { zones: Zones::find(&root, info.threads), root, info, ..Default::default() }
    }

    /// `/proc/mounts` → whole disk → mount points (partitions mapped to their disk).
    fn mounts(&self) -> HashMap<String, Vec<String>> {
        let mut parts: HashMap<String, String> = HashMap::new();
        for d in self.root.list("sys/block") {
            parts.insert(d.clone(), d.clone());
            for p in self.root.list(&format!("sys/block/{d}")) {
                if p.starts_with(&d) {
                    parts.insert(p, d.clone());
                }
            }
        }
        let mut out: HashMap<String, Vec<String>> = HashMap::new();
        for l in self.root.read("proc/mounts").lines() {
            let mut f = l.split_whitespace();
            let (Some(dev), Some(mp)) = (f.next(), f.next()) else { continue };
            let Some(dev) = dev.strip_prefix("/dev/") else { continue };
            if let Some(disk) = parts.get(dev) {
                let mp = mp.replace("\\040", " ");
                let v = out.entry(disk.clone()).or_default();
                if !v.contains(&mp) {
                    v.push(mp);
                }
            }
        }
        out
    }

    pub fn sample(&mut self) -> SysSample {
        let now = std::time::Instant::now();
        let dt = self.prev_at.map(|t| now.duration_since(t).as_secs_f64()).unwrap_or(0.0);
        let rate = |a: u64, b: u64| if dt > 0.0 { (a.saturating_sub(b) as f64 / dt) as u64 } else { 0 };
        let root = &self.root;

        let cpu_lines = parse_cpu_lines(&root.read("proc/stat"));
        let pct: Vec<f32> = cpu_lines
            .iter()
            .enumerate()
            .map(|(i, c)| self.prev_cpu.get(i).map(|p| percent(*c, *p)).unwrap_or(0.0))
            .collect();
        let core_mhz = cores_mhz(root, self.info.threads);
        let heat = self.zones.read(root);
        let mut core_temp = cores_temp(root, self.info.threads);
        if core_temp.iter().all(Option::is_none) {
            core_temp = heat.cores;
        }
        let cpu = CpuSample {
            total: pct.first().copied().unwrap_or(0.0),
            cores: pct.iter().skip(1).copied().collect(),
            mhz: cpu_mhz(root, &core_mhz),
            core_mhz,
            core_temp,
            temp: cpu_temp(root, heat.cpu),
            handles: root.read("proc/sys/fs/file-nr").split_whitespace().next().and_then(|v| v.parse().ok()).unwrap_or(0),
            uptime: root.read("proc/uptime").split_whitespace().next().and_then(|v| v.parse::<f64>().ok()).unwrap_or(0.0) as u64,
        };

        // Slow-changing data every 5 s: batteries and the mount table.
        if self.tick.is_multiple_of(5) {
            self.slow = (batteries(root), self.mounts());
        }
        let mut gpus = gpus(root, &mut self.gpu_names);
        if self.busy.is_none() {
            let cards = gpus.iter().filter(|g| g.busy.is_some()).map(|g| g.card.clone()).collect();
            self.busy = Some(BusyPoller::start(root, cards));
        }
        if let Some(b) = &self.busy {
            for g in &mut gpus {
                if let Some(avg) = b.take(&g.card) {
                    g.busy = Some(avg);
                }
            }
        }
        if self.nvidia.is_none() && gpus.iter().any(|g| g.driver == "nvidia") && root.is_live() {
            self.nvidia = Some(NvidiaPoller::start());
        }
        if let Some(n) = &self.nvidia {
            for g in gpus.iter_mut().filter(|g| g.driver == "nvidia") {
                if let Some((idx, st)) = n.card(&g.pci) {
                    apply_nvidia(g, &st, n.procs(idx));
                }
            }
        }

        let mut npus = npu::list(root, &mut self.gpu_names);
        let mut busy_now = HashMap::new();
        let mut share = |id: &str, us: Option<u64>| {
            let us = us?;
            busy_now.insert(id.to_string(), us);
            let before = self.prev_busy.get(id)?;
            (dt > 0.0).then(|| (us.saturating_sub(*before) as f64 / (dt * 1e6) * 100.0).clamp(0.0, 100.0) as f32)
        };
        for g in &mut gpus {
            g.busy = g.busy.or_else(|| share(&g.card, g.busy_us));
            // The graphics of a phone is a part of its chip: its sensors are among the chip's.
            if g.pci.is_empty() {
                g.temp = g.temp.or(heat.gpu);
            }
        }
        for n in &mut npus {
            n.busy = share(&n.id, n.busy_us);
            if n.pci.is_empty() {
                n.temp = heat.npu;
            }
        }
        self.prev_busy = busy_now;

        let md = parse_mdstat(&root.read("proc/mdstat"));
        let mut disks = Vec::new();
        let mut disk_now = HashMap::new();
        for name in root.list("sys/block").into_iter().filter(|n| is_disk(n)) {
            let base = format!("sys/block/{name}");
            let size = root.num::<u64>(&format!("{base}/size")).unwrap_or(0) * 512;
            if size == 0 {
                continue;
            }
            let st = parse_block_stat(&root.read(&format!("{base}/stat")));
            let prev = self.prev_disk.get(&name).copied().unwrap_or(st);
            let busy = if dt > 0.0 { (st.2.saturating_sub(prev.2) as f64 / (dt * 1000.0) * 100.0).clamp(0.0, 100.0) as f32 } else { 0.0 };
            disk_now.insert(name.clone(), st);
            let model = root.read(&format!("{base}/device/model")).trim().to_string();
            disks.push(Disk {
                model,
                size,
                rotational: root.read(&format!("{base}/queue/rotational")).trim() == "1",
                removable: root.read(&format!("{base}/removable")).trim() == "1",
                read_rate: rate(st.0, prev.0),
                write_rate: rate(st.1, prev.1),
                busy,
                mounts: self.slow.1.get(&name).cloned().unwrap_or_default(),
                raid: md.get(&name).cloned(),
                name,
            });
        }

        let wireless = parse_wireless(&root.read("proc/net/wireless"));
        let addrs = if self.root.0 == Path::new("/") { addresses() } else { HashMap::new() };
        let mut ifaces = Vec::new();
        let mut net_now = HashMap::new();
        for name in root.list("sys/class/net") {
            let base = format!("sys/class/net/{name}");
            if name == "lo" || !root.path(&format!("{base}/device")).exists() {
                continue;
            }
            let rx = root.num::<u64>(&format!("{base}/statistics/rx_bytes")).unwrap_or(0);
            let tx = root.num::<u64>(&format!("{base}/statistics/tx_bytes")).unwrap_or(0);
            let prev = self.prev_net.get(&name).copied().unwrap_or((rx, tx));
            net_now.insert(name.clone(), (rx, tx));
            let (ipv4, ipv6) = addrs.get(&name).cloned().unwrap_or_default();
            ifaces.push(Iface {
                wifi: root.path(&format!("{base}/wireless")).exists() || root.path(&format!("{base}/phy80211")).exists(),
                up: root.read(&format!("{base}/operstate")).trim() == "up",
                rx_rate: rate(rx, prev.0),
                tx_rate: rate(tx, prev.1),
                rx_total: rx,
                tx_total: tx,
                mac: root.read(&format!("{base}/address")).trim().to_string(),
                speed_mbps: root.num::<i64>(&format!("{base}/speed")).filter(|s| *s > 0).map(|s| s as u32),
                signal_dbm: wireless.get(&name).copied(),
                ipv4,
                ipv6: ipv6.into_iter().filter(|a| !a.starts_with("fe80")).collect(),
                name,
            });
        }

        self.prev_at = Some(now);
        self.prev_cpu = cpu_lines;
        self.prev_disk = disk_now;
        self.prev_net = net_now;
        self.tick += 1;
        let mut mem = memory(root);
        (mem.dimms, mem.soldered) = self.dimms.get_or_insert_with(|| (dimms(root), soc::ram(root))).clone();
        mem.temp = heat.ram;
        SysSample { cpu, mem, disks, ifaces, gpus, npus, batteries: self.slow.0.clone() }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn fixture() -> (tempfile::TempDir, Root) {
        let dir = tempfile::tempdir().unwrap();
        let w = |rel: &str, text: &str| {
            let p = dir.path().join(rel);
            fs::create_dir_all(p.parent().unwrap()).unwrap();
            fs::write(p, text).unwrap();
        };
        w("proc/stat", "cpu  100 0 100 800 0 0 0 0 0 0\ncpu0 50 0 50 400 0 0 0 0 0 0\ncpu1 50 0 50 400 0 0 0 0 0 0\n");
        w("proc/meminfo", "MemTotal:       16000000 kB\nMemFree:         2000000 kB\nMemAvailable:    6000000 kB\nBuffers:          100000 kB\nCached:          3000000 kB\nSReclaimable:     200000 kB\nShmem:            300000 kB\nSwapTotal:       8000000 kB\nSwapFree:        7000000 kB\n");
        w("proc/pressure/memory", "some avg10=1.50 avg60=0.80 avg300=0.10 total=123\nfull avg10=0.20 avg60=0.00 avg300=0.00 total=4\n");
        w("proc/swaps", "Filename\t\t\t\tType\t\tSize\t\tUsed\t\tPriority\n/dev/zram0                              partition\t16000000\t1000000\t100\n/var/lib/favoros/system/swapfile          file\t\t8000000\t\t0\t\t10\n");
        w("sys/block/zram0/disksize", "16384000000\n");
        w("sys/block/zram0/mm_stat", " 1048576000  262144000  270000000        0  280000000     1000        0        0        0\n");
        w("sys/block/zram0/comp_algorithm", "lzo lzo-rle lz4 [zstd]\n");
        w("sys/block/nvme0n1/size", "1000215216\n");
        w("sys/block/nvme0n1/stat", "1000 0 2048 0 500 0 4096 0 0 1500 0 0 0 0 0 0 0\n");
        w("sys/block/nvme0n1/device/model", "Samsung SSD 980 PRO 1TB  \n");
        w("sys/block/nvme0n1/queue/rotational", "0\n");
        w("sys/block/nvme0n1/nvme0n1p2/partition", "2\n");
        w("sys/block/loop0/size", "100\n");
        w("proc/mounts", "/dev/nvme0n1p2 /var/lib/favoros ext4 rw 0 0\n/dev/loop0 / squashfs ro 0 0\n");
        w("proc/mdstat", "Personalities : [raid0] [raid1]\nmd0 : active raid1 sdb1[1] sda1[0](F)\n      1046528 blocks super 1.2 [2/1] [_U]\n      [==>.......]  recovery = 12.6% (132096/1046528) finish=0.1min\n\nmd1 : active raid0 nvme1n1[1] nvme0n1p3[0]\n      2093056 blocks super 1.2 512k chunks\n\nunused devices: <none>\n");
        w("sys/class/power_supply/BAT0/type", "Battery\n");
        w("sys/class/power_supply/BAT0/capacity", "80\n");
        w("sys/class/power_supply/BAT0/status", "Discharging\n");
        w("sys/class/power_supply/BAT0/energy_now", "40000000\n");
        w("sys/class/power_supply/BAT0/energy_full", "50000000\n");
        w("sys/class/power_supply/BAT0/energy_full_design", "62500000\n");
        w("sys/class/power_supply/BAT0/power_now", "10000000\n");
        w("sys/class/power_supply/AC/type", "Mains\n");
        w("sys/class/hwmon/hwmon2/name", "k10temp\n");
        w("sys/class/hwmon/hwmon2/temp1_input", "61250\n");
        let root = Root(dir.path().to_path_buf());
        (dir, root)
    }

    #[test]
    fn a_power_that_is_always_zero_is_counted_from_the_current() {
        let (d, root) = fixture();
        let bat = d.path().join("sys/class/power_supply/BAT0");
        for (f, v) in [("power_now", "0\n"), ("current_now", "-500000\n"), ("voltage_now", "4000000\n")] {
            fs::write(bat.join(f), v).unwrap();
        }
        assert_eq!(batteries(&root)[0].power_w, Some(2.0));
    }

    #[test]
    fn cpu_percent() {
        let a = parse_cpu_lines("cpu  100 0 100 800 0 0 0 0 0 0\ncpu0 50 0 50 400 0 0 0 0 0 0\n");
        let b = parse_cpu_lines("cpu  200 0 200 1000 0 0 0 0 0 0\ncpu0 100 0 100 500 0 0 0 0 0 0\n");
        assert_eq!(a.len(), 2);
        assert!((percent(b[0], a[0]) - 50.0).abs() < 0.01);
        assert!((percent(b[1], a[1]) - 50.0).abs() < 0.01);
    }

    #[test]
    fn memory_zram_psi_swaps() {
        let (_d, root) = fixture();
        let m = memory(&root);
        assert_eq!(m.total, 16_000_000 * 1024);
        assert_eq!(m.used, 10_000_000 * 1024);
        assert_eq!(m.cached, 3_200_000 * 1024);
        assert_eq!(m.swap_used, 1_000_000 * 1024);
        assert!((m.pressure - 1.5).abs() < 1e-6);
        assert_eq!(m.zram.len(), 1);
        let z = &m.zram[0];
        assert_eq!(z.algorithm, "zstd");
        assert_eq!((z.orig, z.compr, z.used), (1_048_576_000, 262_144_000, 270_000_000));
        assert!((z.ratio() - 3.88).abs() < 0.01);
        assert_eq!(m.swaps.len(), 2);
        assert_eq!(m.swaps[1].path, "/var/lib/favoros/system/swapfile");
        assert_eq!(m.swaps[1].priority, 10);
    }

    #[test]
    fn mdstat_degraded_and_raid0() {
        let (_d, root) = fixture();
        let md = parse_mdstat(&root.read("proc/mdstat"));
        let a = &md["md0"];
        assert_eq!(a.level, "raid1");
        assert_eq!(a.members, vec!["sdb1".to_string(), "sda1 (F)".to_string()]);
        assert!(a.degraded());
        assert!(a.progress.starts_with("recovery = 12.6%"));
        let b = &md["md1"];
        assert_eq!(b.level, "raid0");
        assert!(!b.degraded());
        assert_eq!(b.members.len(), 2);
    }

    #[test]
    fn disks_battery_temp() {
        let (d, root) = fixture();
        let mut s = SysSampler::new(root);
        let a = s.sample();
        assert_eq!(a.disks.len(), 1, "loop devices are hidden");
        let disk = &a.disks[0];
        assert_eq!(disk.model, "Samsung SSD 980 PRO 1TB");
        assert_eq!(disk.mounts, vec!["/var/lib/favoros".to_string()]);
        // Second sample: 4096 more sectors read, 500 ms io time.
        fs::write(d.path().join("sys/block/nvme0n1/stat"), "1100 0 6144 0 500 0 4096 0 0 2000 0 0 0 0 0 0 0\n").unwrap();
        std::thread::sleep(std::time::Duration::from_millis(200));
        let b = s.sample();
        assert!(b.disks[0].read_rate > 0);
        assert!(b.disks[0].busy > 0.0);
        assert_eq!(b.disks[0].write_rate, 0);
        let bat = &b.batteries[0];
        assert_eq!(bat.percent, 80.0);
        assert!((bat.health().unwrap() - 80.0).abs() < 0.01);
        assert_eq!(bat.time_left(), Some(4 * 3600));
        assert_eq!(b.cpu.temp, Some(61.25));
    }

    #[test]
    fn each_logical_processor_gets_its_cores_frequency_and_temperature() {
        let d = tempfile::tempdir().unwrap();
        let w = |rel: &str, text: &str| {
            let p = d.path().join(rel);
            fs::create_dir_all(p.parent().unwrap()).unwrap();
            fs::write(p, text).unwrap();
        };
        // Two threads of core 8 and one of core 40 (an E-core).
        for (i, core, khz) in [(0, 8, "5700000"), (1, 8, "5600000"), (2, 40, "4200000")] {
            w(&format!("sys/devices/system/cpu/cpu{i}/topology/core_id"), &format!("{core}\n"));
            w(&format!("sys/devices/system/cpu/cpu{i}/topology/physical_package_id"), "0\n");
            w(&format!("sys/devices/system/cpu/cpu{i}/cpufreq/scaling_cur_freq"), &format!("{khz}\n"));
        }
        w("sys/class/hwmon/hwmon3/name", "coretemp\n");
        w("sys/class/hwmon/hwmon3/temp1_label", "Package id 0\n");
        w("sys/class/hwmon/hwmon3/temp1_input", "70000\n");
        w("sys/class/hwmon/hwmon3/temp10_label", "Core 8\n");
        w("sys/class/hwmon/hwmon3/temp10_input", "81000\n");
        w("sys/class/hwmon/hwmon3/temp42_label", "Core 40\n");
        w("sys/class/hwmon/hwmon3/temp42_input", "55000\n");
        let root = Root(d.path().to_path_buf());
        assert_eq!(cores_temp(&root, 3), vec![Some(81.0), Some(81.0), Some(55.0)]);
        assert_eq!(cores_mhz(&root, 3), vec![Some(5700.0), Some(5600.0), Some(4200.0)]);
        assert_eq!(cpu_mhz(&root, &cores_mhz(&root, 3)), 5166.6665);
        // No per-core sensors (AMD k10temp): nothing per core.
        fs::write(d.path().join("sys/class/hwmon/hwmon3/name"), "k10temp\n").unwrap();
        assert_eq!(cores_temp(&root, 3), vec![None; 3]);
    }

    #[test]
    fn small_parsers() {
        assert_eq!(parse_dpm("0: 400Mhz\n1: 2200Mhz *\n"), Some(2200));
        assert_eq!(parse_dpm("0: 400Mhz\n"), None);
        let w = parse_wireless("Inter-| sta-|   Quality        |\n face | tus | link level noise |\n wlan0: 0000   54.  -56.  -256        0      0      0      0      0        0\n");
        assert_eq!(w["wlan0"], -56.0);
        assert_eq!(parse_block_stat("1 0 8 0 2 0 16 0 0 30 0"), (8 * 512, 16 * 512, 30));
        assert!(is_disk("nvme0n1") && is_disk("md127") && !is_disk("zram0") && !is_disk("loop3"));
        assert_eq!(natural("cpu10").1, 10);
        assert_eq!(gpu_marketing_name("1002", "Advanced Micro Devices, Inc. [AMD/ATI]", "Rembrandt [Radeon 680M]"), "AMD Radeon 680M");
        assert_eq!(gpu_marketing_name("10de", "NVIDIA Corporation", "GA102 [GeForce RTX 3090 Ti]"), "NVIDIA GeForce RTX 3090 Ti");
        assert_eq!(gpu_marketing_name("8086", "Intel Corporation", "Alder Lake-P GT2 [Iris Xe Graphics]"), "Intel Iris Xe Graphics");
    }
}

#[cfg(test)]
mod nvidia_tests {
    use super::*;

    #[test]
    fn nvidia_query_line() {
        let st = parse_nvidia_line("00000000:01:00.0, 37, 12, 270, 24564, 34, 20.49, 450.00, [N/A], 210, 405, 3, 0, 620.73.04, P8, 94.02.A0.00.11, 2115").unwrap();
        assert_eq!(st.pci, "0000:01:00.0");
        assert_eq!((st.busy, st.mem_busy, st.temp), (Some(37.0), Some(12.0), Some(34.0)));
        assert_eq!((st.vram_used, st.vram_total), (Some(270 << 20), Some(24564 << 20)));
        assert_eq!((st.fan, st.power_limit_w, st.sclk_max_mhz), (None, Some(450.0), Some(2115)));
        assert_eq!((st.pstate.as_str(), st.driver_version.as_str()), ("P8", "620.73.04"));
        assert!(parse_nvidia_line("No devices were found").is_none());
    }

    #[test]
    fn nvidia_programs() {
        assert_eq!(parse_nvidia_pmon("    0      28492     C     41      7      -      -      -      -    262      0    python"), Some((0, 28492, Some(41.0), 262 << 20)));
        assert_eq!(parse_nvidia_pmon("    0       1200     G      -      -      -      -      -      -     12      0    favor-comp").unwrap().2, None);
        assert!(parse_nvidia_pmon("# gpu         pid   type     sm    mem").is_none());
        assert!(parse_nvidia_pmon("    0          -     -      -      -      -      -      -      -      -      -    -").is_none());
    }

    #[test]
    fn link_text() {
        assert_eq!(pcie_link("16.0 GT/s PCIe\n", "16\n"), "16.0 GT/s PCIe ×16");
        assert_eq!(pcie_link("Unknown", "0"), "");
    }
}

#[cfg(test)]
mod dmi_tests {
    use super::*;

    fn device(size: u16, kind: u8, speed: u16, configured: u16, strings: &[&str]) -> Vec<u8> {
        let mut b = vec![0u8; 0x22];
        b[0] = 17;
        b[1] = 0x22;
        b[0x0C..0x0E].copy_from_slice(&size.to_le_bytes());
        b[0x0E] = 0x09;
        b[0x10] = 1;
        b[0x12] = kind;
        b[0x15..0x17].copy_from_slice(&speed.to_le_bytes());
        b[0x17] = 2;
        b[0x1A] = 3;
        b[0x20..0x22].copy_from_slice(&configured.to_le_bytes());
        for s in strings {
            b.extend_from_slice(s.as_bytes());
            b.push(0);
        }
        b.push(0);
        if strings.is_empty() {
            b.push(0);
        }
        b
    }

    #[test]
    fn memory_slots_from_the_smbios_table() {
        // A BIOS structure without strings first, then two slots (one empty), then the end mark.
        let mut t = vec![0u8, 4, 0, 0, 0, 0];
        t.extend(device(16384, 0x22, 6000, 5600, &["DIMM_A2", "Kingston", "KF560C36-16"]));
        t.extend(device(0, 0x02, 0, 0, &["DIMM_A1", "Unknown", "Not Specified"]));
        t.extend([127u8, 4, 0, 0, 0, 0]);
        let d = parse_dmi_memory(&t);
        assert_eq!(d.len(), 2);
        assert_eq!((d[0].slot.as_str(), d[0].kind.as_str(), d[0].form.as_str()), ("DIMM_A2", "DDR5", "DIMM"));
        assert_eq!((d[0].size, d[0].speed, d[0].configured_speed), (16 << 30, 6000, 5600));
        assert_eq!((d[0].maker.as_str(), d[0].part.as_str()), ("Kingston", "KF560C36-16"));
        assert_eq!((d[1].size, d[1].maker.as_str(), d[1].kind.as_str()), (0, "", ""));
        assert!(parse_dmi_memory(&[1, 2, 3]).is_empty());
    }
}
