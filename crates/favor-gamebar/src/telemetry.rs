//! Hardware telemetry for the Game Bar performance widget and HUD.
//!
//! * CPU load: `/proc/stat`; CPU temperature: hwmon `k10temp`/`zenpower` (Tctl/Tdie) or
//!   `coretemp` (Package).
//! * RAM: `/proc/meminfo`.
//! * GPU: AMD through `amdgpu` sysfs (load, VRAM, temperature); NVIDIA through `nvidia-smi`
//!   (queried on a background thread). Intel exposes no load counter without perf access, so
//!   the values stay unknown (`None`) instead of a made-up 0 %.

use std::fs;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::{Arc, Mutex};
use std::time::Duration;

#[derive(Debug, Clone, Default, PartialEq)]
pub struct TelemetrySnapshot {
    pub cpu_percent: u32,
    pub cpu_temp_c: Option<u32>,
    pub ram_used_mb: u64,
    pub ram_total_mb: u64,
    pub gpu_percent: Option<u32>,
    pub gpu_temp_c: Option<u32>,
    pub vram_used_mb: Option<u64>,
    pub vram_total_mb: Option<u64>,
}

#[derive(Debug, Clone, Default)]
struct NvidiaStats {
    busy: u32,
    vram_used: u64,
    vram_total: u64,
    temp: Option<u32>,
}

#[derive(Debug)]
pub struct TelemetrySampler {
    prev_total: u64,
    prev_idle: u64,
    amd_dev: Option<PathBuf>,
    cpu_hwmon: Option<PathBuf>,
    nvidia: Option<Arc<Mutex<Option<NvidiaStats>>>>,
}

impl Default for TelemetrySampler {
    fn default() -> Self {
        Self::new()
    }
}

impl TelemetrySampler {
    pub fn new() -> Self {
        let (total, idle) = read_cpu_ticks().unwrap_or((0, 0));
        let nvidia = has_vendor("0x10de").then(spawn_nvidia_poller);
        Self { prev_total: total, prev_idle: idle, amd_dev: find_amd_gpu(), cpu_hwmon: find_cpu_hwmon(), nvidia }
    }

    pub fn sample(&mut self) -> TelemetrySnapshot {
        let mut snap = TelemetrySnapshot::default();
        if let Some((total, idle)) = read_cpu_ticks() {
            let dt = total.saturating_sub(self.prev_total);
            let di = idle.saturating_sub(self.prev_idle);
            self.prev_total = total;
            self.prev_idle = idle;
            if dt > 0 {
                snap.cpu_percent = ((dt.saturating_sub(di) * 100) / dt).min(100) as u32;
            }
        }
        snap.cpu_temp_c = self.cpu_hwmon.as_deref().and_then(read_cpu_temp);
        if let Some((used, total)) = read_ram_mb() {
            snap.ram_used_mb = used;
            snap.ram_total_mb = total;
        }
        if let Some(dev) = self.amd_dev.as_deref() {
            snap.gpu_percent = read_u64(&dev.join("gpu_busy_percent")).map(|v| v.min(100) as u32);
            snap.vram_used_mb = read_u64(&dev.join("mem_info_vram_used")).map(|v| v / (1024 * 1024));
            snap.vram_total_mb = read_u64(&dev.join("mem_info_vram_total")).map(|v| v / (1024 * 1024));
            snap.gpu_temp_c = read_hwmon_temp1(&dev.join("hwmon"));
        }
        if let Some(nv) = self.nvidia.as_ref().and_then(|n| n.lock().ok().and_then(|g| g.clone())) {
            snap.gpu_percent = Some(nv.busy.min(100));
            snap.vram_used_mb = Some(nv.vram_used);
            snap.vram_total_mb = Some(nv.vram_total);
            snap.gpu_temp_c = nv.temp;
        }
        snap
    }
}

fn drm_cards() -> Vec<PathBuf> {
    let Ok(entries) = fs::read_dir("/sys/class/drm") else { return Vec::new() };
    let mut cards: Vec<PathBuf> = entries
        .flatten()
        .filter(|e| {
            let n = e.file_name();
            let n = n.to_string_lossy();
            n.starts_with("card") && !n.contains('-')
        })
        .map(|e| e.path().join("device"))
        .collect();
    cards.sort();
    cards
}

fn has_vendor(vendor: &str) -> bool {
    drm_cards().iter().any(|d| fs::read_to_string(d.join("vendor")).is_ok_and(|v| v.trim() == vendor))
}

/// The AMD GPU with the most VRAM (the discrete one on hybrid laptops).
fn find_amd_gpu() -> Option<PathBuf> {
    drm_cards()
        .into_iter()
        .filter(|d| d.join("gpu_busy_percent").exists())
        .max_by_key(|d| read_u64(&d.join("mem_info_vram_total")).unwrap_or(0))
}

fn find_cpu_hwmon() -> Option<PathBuf> {
    let entries = fs::read_dir("/sys/class/hwmon").ok()?;
    entries
        .flatten()
        .map(|e| e.path())
        .find(|p| fs::read_to_string(p.join("name")).is_ok_and(|n| matches!(n.trim(), "k10temp" | "zenpower" | "coretemp")))
}

/// CPU package temperature: the input labelled Tctl/Tdie/Package, else the first one.
fn read_cpu_temp(hwmon: &Path) -> Option<u32> {
    let mut first = None;
    for i in 1..=16 {
        let Some(mc) = read_u64(&hwmon.join(format!("temp{i}_input"))) else { continue };
        let label = fs::read_to_string(hwmon.join(format!("temp{i}_label"))).unwrap_or_default();
        let label = label.trim();
        if label == "Tctl" || label == "Tdie" || label.starts_with("Package") {
            return Some((mc / 1000) as u32);
        }
        first.get_or_insert((mc / 1000) as u32);
    }
    first
}

fn read_hwmon_temp1(hwmon_dir: &Path) -> Option<u32> {
    let entries = fs::read_dir(hwmon_dir).ok()?;
    entries
        .flatten()
        .find_map(|e| read_u64(&e.path().join("temp1_input")).filter(|&mc| mc > 0).map(|mc| (mc / 1000) as u32))
}

/// `nvidia-smi` every 2 s on its own thread (it takes ~50 ms to answer).
fn spawn_nvidia_poller() -> Arc<Mutex<Option<NvidiaStats>>> {
    let shared = Arc::new(Mutex::new(None));
    let out = shared.clone();
    let _ = std::thread::Builder::new().name("gamebar-nvsmi".into()).spawn(move || loop {
        let Ok(o) = Command::new("nvidia-smi")
            .args(["--query-gpu=utilization.gpu,memory.used,memory.total,temperature.gpu", "--format=csv,noheader,nounits"])
            .output()
        else {
            break; // no nvidia-smi
        };
        let stats = o.status.success().then(|| parse_nvidia_smi(&String::from_utf8_lossy(&o.stdout))).flatten();
        let ok = stats.is_some();
        if let Ok(mut g) = out.lock() {
            *g = stats;
        }
        // A driver that answers nothing usable now (waking up, reset) is asked again later.
        std::thread::sleep(Duration::from_secs(if ok { 2 } else { 10 }));
    });
    shared
}

/// One line of `utilization, memory used, memory total, temperature`. Newer drivers print the
/// temperature with decimals ("29.91"); a field the card does not report is "[N/A]" (only the
/// temperature may be missing).
fn parse_nvidia_smi(text: &str) -> Option<NvidiaStats> {
    let line = text.lines().next()?;
    let v: Vec<Option<f64>> = line.split(',').map(|s| s.trim().parse::<f64>().ok().filter(|x| x.is_finite() && *x >= 0.0)).collect();
    if v.len() != 4 {
        return None;
    }
    Some(NvidiaStats {
        busy: v[0]?.round() as u32,
        vram_used: v[1]?.round() as u64,
        vram_total: v[2]?.round() as u64,
        temp: v[3].map(|t| t.round() as u32),
    })
}

fn read_cpu_ticks() -> Option<(u64, u64)> {
    let raw = fs::read_to_string("/proc/stat").ok()?;
    let line = raw.lines().next()?;
    let nums: Vec<u64> = line.split_whitespace().skip(1).filter_map(|s| s.parse::<u64>().ok()).collect();
    if nums.len() < 4 {
        return None;
    }
    let idle = nums[3].saturating_add(nums.get(4).copied().unwrap_or(0));
    Some((nums.iter().copied().sum(), idle))
}

fn read_ram_mb() -> Option<(u64, u64)> {
    let raw = fs::read_to_string("/proc/meminfo").ok()?;
    let (mut total_kb, mut avail_kb) = (0u64, 0u64);
    for line in raw.lines() {
        if let Some(rest) = line.strip_prefix("MemTotal:") {
            total_kb = rest.split_whitespace().next()?.parse().ok()?;
        } else if let Some(rest) = line.strip_prefix("MemAvailable:") {
            avail_kb = rest.split_whitespace().next()?.parse().ok()?;
        }
    }
    (total_kb > 0).then(|| (total_kb.saturating_sub(avail_kb) / 1024, total_kb / 1024))
}

fn read_u64(path: &Path) -> Option<u64> {
    fs::read_to_string(path).ok()?.trim().parse::<u64>().ok()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn sampler_reads_host_ram_without_panicking() {
        let mut s = TelemetrySampler::new();
        let snap = s.sample();
        assert!(snap.ram_total_mb > 0);
        assert!(snap.cpu_percent <= 100);
    }

    #[test]
    fn parses_nvidia_smi_csv() {
        let s = parse_nvidia_smi("37, 2048, 8192, 61\n").unwrap();
        assert_eq!((s.busy, s.vram_used, s.vram_total, s.temp), (37, 2048, 8192, Some(61)));
        assert!(parse_nvidia_smi("[N/A], 1, 2, 3").is_none());
        // Driver 580+: the temperature with decimals.
        let s = parse_nvidia_smi("0, 13, 24564, 29.91\n").unwrap();
        assert_eq!((s.busy, s.vram_used, s.vram_total, s.temp), (0, 13, 24564, Some(30)));
        let s = parse_nvidia_smi("5, 100, 4096, [N/A]").unwrap();
        assert_eq!(s.temp, None);
    }
}
