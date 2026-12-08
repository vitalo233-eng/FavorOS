//! System-wide counters for the Performance page, read from `/proc` and `/sys` under a root
//! directory (tests point it at fixtures). Rates are averages since the previous sample.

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
    pub fn read(&self, rel: &str) -> String {
        fs::read_to_string(self.path(rel)).unwrap_or_default()
    }
    fn num<T: std::str::FromStr>(&self, rel: &str) -> Option<T> {
        self.read(rel).trim().parse().ok()
    }
    fn list(&self, rel: &str) -> Vec<String> {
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
    /// ("L1", bytes), ("L2", bytes), ("L3", bytes) — totals over the package.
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
            match caches.iter_mut().find(|(n, _)| *n == name) {
                Some(c) => c.1 += size,
                None => caches.push((name, size)),
            }
        }
    }
    caches.sort();

    let freq = "sys/devices/system/cpu/cpu0/cpufreq";
    let khz = |f: &str| root.num::<f32>(&format!("{freq}/{f}")).map(|k| k / 1000.0);
    CpuInfo {
        model: field("model name").or_else(|| field("Model")).unwrap_or_default(),
        cores,
        threads,
        caches,
        base_mhz: khz("base_frequency"),
        max_mhz: khz("cpuinfo_max_freq"),
        driver: root.read(&format!("{freq}/scaling_driver")).trim().to_string(),
        governor: root.read(&format!("{freq}/scaling_governor")).trim().to_string(),
        epp: root.read(&format!("{freq}/energy_performance_preference")).trim().to_string(),
    }
}

/// Average current frequency in MHz: cpufreq `scaling_cur_freq`, else `/proc/cpuinfo`.
fn cpu_mhz(root: &Root, threads: u32) -> f32 {
    let mut sum = 0.0;
    let mut n = 0;
    for i in 0..threads {
        if let Some(k) = root.num::<f32>(&format!("sys/devices/system/cpu/cpu{i}/cpufreq/scaling_cur_freq")) {
            sum += k / 1000.0;
            n += 1;
        }
    }
    if n > 0 {
        return sum / n as f32;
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
/// `cpu_thermal` (ARM); falls back to the first thermal zone.
pub fn cpu_temp(root: &Root) -> Option<f32> {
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
    root.num::<f32>("sys/class/thermal/thermal_zone0/temp").map(|m| m / 1000.0)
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
    pub vram_used: Option<u64>,
    pub vram_total: Option<u64>,
    pub gtt_used: Option<u64>,
    pub gtt_total: Option<u64>,
    pub sclk_mhz: Option<u32>,
    pub mclk_mhz: Option<u32>,
    pub temp: Option<f32>,
    pub power_w: Option<f32>,
}

/// Active level of `pp_dpm_sclk` (`1: 2200Mhz *`).
pub fn parse_dpm(text: &str) -> Option<u32> {
    text.lines()
        .find(|l| l.trim_end().ends_with('*'))
        .and_then(|l| l.split_whitespace().nth(1))
        .and_then(|v| v.to_ascii_lowercase().trim_end_matches("mhz").parse().ok())
}

/// Device name from `pci.ids` (hwdata), e.g. "Rembrandt [Radeon 680M]".
fn pci_name(root: &Root, vendor: &str, device: &str) -> Option<String> {
    let vendor = vendor.trim().trim_start_matches("0x").to_ascii_lowercase();
    let device = device.trim().trim_start_matches("0x").to_ascii_lowercase();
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
    pub paused: std::sync::Arc<std::sync::atomic::AtomicBool>,
}

impl BusyPoller {
    pub fn start(root: &Root, cards: Vec<String>) -> Self {
        let acc = std::sync::Arc::new(std::sync::Mutex::new(HashMap::new()));
        let paused = std::sync::Arc::new(std::sync::atomic::AtomicBool::new(false));
        let (a, p, root) = (acc.clone(), paused.clone(), root.clone());
        if !cards.is_empty() {
            std::thread::spawn(move || loop {
                if p.load(std::sync::atomic::Ordering::Relaxed) {
                    std::thread::sleep(std::time::Duration::from_millis(500));
                    continue;
                }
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
        BusyPoller { acc, paused }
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
                pci_name(root, &vendor, &device).unwrap_or_else(|| driver.clone())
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
        out.push(Gpu {
            card,
            busy: root.num(&format!("{dev}/gpu_busy_percent")),
            vram_used: root.num(&format!("{dev}/mem_info_vram_used")),
            vram_total: root.num(&format!("{dev}/mem_info_vram_total")),
            gtt_used: root.num(&format!("{dev}/mem_info_gtt_used")),
            gtt_total: root.num(&format!("{dev}/mem_info_gtt_total")),
            sclk_mhz: parse_dpm(&root.read(&format!("{dev}/pp_dpm_sclk"))),
            mclk_mhz: parse_dpm(&root.read(&format!("{dev}/pp_dpm_mclk"))),
            temp,
            power_w,
            driver,
            name,
        });
    }
    out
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
        let power = micro("power_now").or_else(|| Some(micro("current_now")? * micro("voltage_now")?)).map(|w| w.abs() as f32);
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
    slow: (Vec<Battery>, HashMap<String, Vec<String>>),
}

impl SysSampler {
    pub fn new(root: Root) -> Self {
        let info = cpu_info(&root);
        SysSampler { root, info, ..Default::default() }
    }

    /// Stops background polling while the window is minimized.
    pub fn set_paused(&self, paused: bool) {
        if let Some(b) = &self.busy {
            b.paused.store(paused, std::sync::atomic::Ordering::Relaxed);
        }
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
        let cpu = CpuSample {
            total: pct.first().copied().unwrap_or(0.0),
            cores: pct.iter().skip(1).copied().collect(),
            mhz: cpu_mhz(root, self.info.threads),
            temp: cpu_temp(root),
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
        SysSample { cpu, mem: memory(root), disks, ifaces, gpus, batteries: self.slow.0.clone() }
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
