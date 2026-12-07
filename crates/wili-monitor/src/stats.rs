//! Sampling of /proc and /sys for the task manager. Every `Sampler::sample()` compares with
//! the previous call, so CPU %, disk and network rates are averages over the interval.

use std::collections::HashMap;
use std::fs;
use std::path::Path;
use std::time::Instant;

#[derive(Debug, Clone, Default, PartialEq)]
pub struct Process {
    pub pid: u32,
    pub name: String,
    pub cmdline: String,
    pub user: String,
    pub state: char,
    pub threads: u32,
    /// Percent of the whole machine (100 = all cores busy), like GNOME/Windows show it.
    pub cpu: f32,
    pub rss: u64,
    pub windows_app: bool,
}

#[derive(Debug, Clone, Default, PartialEq)]
pub struct Snapshot {
    pub cpu_total: f32,
    pub cpu_cores: Vec<f32>,
    pub cpu_model: String,
    pub cpu_mhz: f32,
    pub mem_total: u64,
    pub mem_used: u64,
    pub mem_cached: u64,
    pub swap_total: u64,
    pub swap_used: u64,
    pub disk_read: u64,
    pub disk_write: u64,
    pub net_rx: u64,
    pub net_tx: u64,
    pub gpu_busy: Option<f32>,
    pub gpu_vram_used: Option<u64>,
    pub gpu_vram_total: Option<u64>,
    pub gpu_name: String,
    pub uptime: u64,
    pub processes: Vec<Process>,
}

#[derive(Default)]
struct Prev {
    at: Option<Instant>,
    cpu: Vec<(u64, u64)>, // (busy, total) for "cpu" then each core
    procs: HashMap<u32, u64>,
    disk: (u64, u64),
    net: (u64, u64),
}

#[derive(Default)]
pub struct Sampler {
    prev: Prev,
    users: HashMap<u32, String>,
    clk_tck: f64,
}

/// `cpu` lines of /proc/stat → (busy, total) jiffies.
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

fn percent(now: (u64, u64), before: (u64, u64)) -> f32 {
    let busy = now.0.saturating_sub(before.0) as f32;
    let total = now.1.saturating_sub(before.1) as f32;
    if total <= 0.0 {
        0.0
    } else {
        (busy / total * 100.0).clamp(0.0, 100.0)
    }
}

/// `/proc/<pid>/stat` → (comm, state, utime+stime, threads). The comm may contain spaces
/// and parentheses, so split at the last ')'.
pub fn parse_proc_stat(s: &str) -> Option<(String, char, u64, u32)> {
    let open = s.find('(')?;
    let close = s.rfind(')')?;
    let comm = s[open + 1..close].to_string();
    let rest: Vec<&str> = s[close + 1..].split_whitespace().collect();
    let state = rest.first()?.chars().next()?;
    let utime: u64 = rest.get(11)?.parse().ok()?;
    let stime: u64 = rest.get(12)?.parse().ok()?;
    let threads: u32 = rest.get(17)?.parse().ok()?;
    Some((comm, state, utime + stime, threads))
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

/// Sectors read/written by whole disks (not partitions), in bytes.
pub fn parse_diskstats(text: &str) -> (u64, u64) {
    let mut r = 0;
    let mut w = 0;
    for l in text.lines() {
        let f: Vec<&str> = l.split_whitespace().collect();
        if f.len() < 10 {
            continue;
        }
        let name = f[2];
        let whole = (name.starts_with("nvme") && !name.contains('p'))
            || ((name.starts_with("sd") || name.starts_with("vd") || name.starts_with("hd")) && !name.ends_with(|c: char| c.is_ascii_digit()))
            || (name.starts_with("mmcblk") && !name.contains('p'));
        if whole {
            r += f[5].parse::<u64>().unwrap_or(0) * 512;
            w += f[9].parse::<u64>().unwrap_or(0) * 512;
        }
    }
    (r, w)
}

/// Bytes received/sent on all interfaces except loopback.
pub fn parse_netdev(text: &str) -> (u64, u64) {
    let mut rx = 0;
    let mut tx = 0;
    for l in text.lines().skip(2) {
        let Some((iface, rest)) = l.split_once(':') else { continue };
        if iface.trim() == "lo" {
            continue;
        }
        let f: Vec<u64> = rest.split_whitespace().filter_map(|x| x.parse().ok()).collect();
        rx += f.first().copied().unwrap_or(0);
        tx += f.get(8).copied().unwrap_or(0);
    }
    (rx, tx)
}

fn read(p: impl AsRef<Path>) -> String {
    fs::read_to_string(p).unwrap_or_default()
}

fn cpu_model() -> (String, f32) {
    let info = read("/proc/cpuinfo");
    let model = info
        .lines()
        .find_map(|l| l.strip_prefix("model name").and_then(|r| r.split_once(':')).map(|(_, v)| v.trim().to_string()))
        .unwrap_or_default();
    let mhz: Vec<f32> = info
        .lines()
        .filter_map(|l| l.strip_prefix("cpu MHz").and_then(|r| r.split_once(':')).and_then(|(_, v)| v.trim().parse().ok()))
        .collect();
    let avg = if mhz.is_empty() { 0.0 } else { mhz.iter().sum::<f32>() / mhz.len() as f32 };
    (model, avg)
}

/// amdgpu/i915/… sysfs: busy %, VRAM used/total, device name.
fn gpu() -> (Option<f32>, Option<u64>, Option<u64>, String) {
    for i in 0..4 {
        let dev = format!("/sys/class/drm/card{i}/device");
        if !Path::new(&dev).exists() {
            continue;
        }
        let busy = read(format!("{dev}/gpu_busy_percent")).trim().parse::<f32>().ok();
        let used = read(format!("{dev}/mem_info_vram_used")).trim().parse::<u64>().ok();
        let total = read(format!("{dev}/mem_info_vram_total")).trim().parse::<u64>().ok();
        let driver = fs::read_link(format!("{dev}/driver"))
            .ok()
            .and_then(|p| p.file_name().map(|n| n.to_string_lossy().into_owned()))
            .unwrap_or_default();
        if busy.is_some() || used.is_some() || !driver.is_empty() {
            return (busy, used, total, driver);
        }
    }
    (None, None, None, String::new())
}

fn exe_name(cmdline: &str) -> Option<String> {
    cmdline.split(['\0', ' ']).map(|t| t.trim_matches('"')).find(|t| t.to_ascii_lowercase().ends_with(".exe")).map(|t| {
        t.rsplit(['\\', '/']).next().unwrap_or(t).to_string()
    })
}

impl Sampler {
    pub fn new() -> Self {
        let tck = unsafe { libc::sysconf(libc::_SC_CLK_TCK) };
        let mut s = Sampler { clk_tck: if tck > 0 { tck as f64 } else { 100.0 }, ..Default::default() };
        for l in read("/etc/passwd").lines() {
            let f: Vec<&str> = l.split(':').collect();
            if let (Some(name), Some(uid)) = (f.first(), f.get(2).and_then(|u| u.parse().ok())) {
                s.users.entry(uid).or_insert_with(|| name.to_string());
            }
        }
        s
    }

    pub fn sample(&mut self) -> Snapshot {
        let now = Instant::now();
        let dt = self.prev.at.map(|t| now.duration_since(t).as_secs_f64()).unwrap_or(0.0);
        let ncpu = std::thread::available_parallelism().map(|n| n.get()).unwrap_or(1) as f64;

        let cpu = parse_cpu_lines(&read("/proc/stat"));
        let pct: Vec<f32> = cpu
            .iter()
            .enumerate()
            .map(|(i, c)| self.prev.cpu.get(i).map(|p| percent(*c, *p)).unwrap_or(0.0))
            .collect();

        let mem = parse_meminfo(&read("/proc/meminfo"));
        let g = |k: &str| mem.get(k).copied().unwrap_or(0);
        let mem_total = g("MemTotal");
        let mem_used = mem_total.saturating_sub(g("MemAvailable"));
        let disk = parse_diskstats(&read("/proc/diskstats"));
        let net = parse_netdev(&read("/proc/net/dev"));
        let rate = |a: u64, b: u64| if dt > 0.0 { (a.saturating_sub(b) as f64 / dt) as u64 } else { 0 };

        let mut procs = Vec::new();
        let mut ticks = HashMap::new();
        let page = unsafe { libc::sysconf(libc::_SC_PAGESIZE) }.max(4096) as u64;
        for e in fs::read_dir("/proc").into_iter().flatten().flatten() {
            let Ok(pid) = e.file_name().to_string_lossy().parse::<u32>() else { continue };
            let dir = e.path();
            let Some((comm, state, t, threads)) = parse_proc_stat(&read(dir.join("stat"))) else { continue };
            ticks.insert(pid, t);
            let rss = read(dir.join("statm")).split_whitespace().nth(1).and_then(|v| v.parse::<u64>().ok()).unwrap_or(0) * page;
            if rss == 0 {
                continue; // kernel threads
            }
            let cmdline = read(dir.join("cmdline")).replace('\0', " ").trim().to_string();
            let cpu = match (self.prev.procs.get(&pid), dt > 0.0) {
                (Some(before), true) => ((t.saturating_sub(*before) as f64 / self.clk_tck) / dt / ncpu * 100.0) as f32,
                _ => 0.0,
            };
            use std::os::unix::fs::MetadataExt;
            let uid = fs::metadata(&dir).map(|m| m.uid()).unwrap_or(0);
            let (name, windows_app) = match exe_name(&cmdline) {
                Some(exe) => (exe, true),
                None => (comm, false),
            };
            procs.push(Process {
                pid,
                name,
                cmdline,
                user: self.users.get(&uid).cloned().unwrap_or_else(|| uid.to_string()),
                state,
                threads,
                cpu: cpu.clamp(0.0, 100.0),
                rss,
                windows_app,
            });
        }

        let (busy, vram_used, vram_total, gpu_name) = gpu();
        let (model, mhz) = cpu_model();
        let snap = Snapshot {
            cpu_total: pct.first().copied().unwrap_or(0.0),
            cpu_cores: pct.iter().skip(1).copied().collect(),
            cpu_model: model,
            cpu_mhz: mhz,
            mem_total,
            mem_used,
            mem_cached: g("Cached") + g("Buffers"),
            swap_total: g("SwapTotal"),
            swap_used: g("SwapTotal").saturating_sub(g("SwapFree")),
            disk_read: rate(disk.0, self.prev.disk.0),
            disk_write: rate(disk.1, self.prev.disk.1),
            net_rx: rate(net.0, self.prev.net.0),
            net_tx: rate(net.1, self.prev.net.1),
            gpu_busy: busy,
            gpu_vram_used: vram_used,
            gpu_vram_total: vram_total,
            gpu_name,
            uptime: read("/proc/uptime").split_whitespace().next().and_then(|v| v.parse::<f64>().ok()).unwrap_or(0.0) as u64,
            processes: procs,
        };
        self.prev = Prev { at: Some(now), cpu, procs: ticks, disk, net };
        snap
    }
}

/// Sends SIGTERM (`force` = SIGKILL).
pub fn end_process(pid: u32, force: bool) -> Result<(), String> {
    let sig = if force { libc::SIGKILL } else { libc::SIGTERM };
    if unsafe { libc::kill(pid as libc::pid_t, sig) } == 0 {
        Ok(())
    } else {
        Err(std::io::Error::last_os_error().to_string())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn cpu_percent() {
        let a = parse_cpu_lines("cpu  100 0 100 800 0 0 0 0 0 0\ncpu0 50 0 50 400 0 0 0 0 0 0\n");
        let b = parse_cpu_lines("cpu  200 0 200 1000 0 0 0 0 0 0\ncpu0 100 0 100 500 0 0 0 0 0 0\n");
        assert_eq!(a.len(), 2);
        assert!((percent(b[0], a[0]) - 50.0).abs() < 0.01);
        assert!((percent(b[1], a[1]) - 50.0).abs() < 0.01);
    }

    #[test]
    fn proc_stat_with_spaces() {
        let s = "1234 (Web Content (x)) S 1 1234 1234 0 -1 4194560 100 0 0 0 250 50 0 0 20 0 7 0 100 200 300";
        let (comm, state, t, th) = parse_proc_stat(s).unwrap();
        assert_eq!(comm, "Web Content (x)");
        assert_eq!(state, 'S');
        assert_eq!(t, 300);
        assert_eq!(th, 7);
    }

    #[test]
    fn disks_and_net() {
        let d = "259 0 nvme0n1 10 0 2048 0 5 0 1024 0 0 0 0\n259 1 nvme0n1p1 10 0 2048 0 5 0 1024 0 0 0 0\n8 0 sda 1 0 8 0 1 0 8 0 0 0 0\n8 1 sda1 1 0 8 0 1 0 8 0 0 0 0\n";
        assert_eq!(parse_diskstats(d), ((2048 + 8) * 512, (1024 + 8) * 512));
        let n = "Inter-|\n face |\n    lo: 100 1 0 0 0 0 0 0 100 1 0 0 0 0 0 0\n  eth0: 5000 10 0 0 0 0 0 0 700 5 0 0 0 0 0 0\n";
        assert_eq!(parse_netdev(n), (5000, 700));
        let m = parse_meminfo("MemTotal:       16000 kB\nMemAvailable:    6000 kB\n");
        assert_eq!(m["MemTotal"], 16000 * 1024);
    }

    #[test]
    fn exe_detection() {
        assert_eq!(exe_name("wine C:\\Games\\Game.EXE -windowed").as_deref(), Some("Game.EXE"));
        assert_eq!(exe_name("/usr/bin/foot"), None);
    }

    #[test]
    fn live_sample_works() {
        let mut s = Sampler::new();
        let a = s.sample();
        assert!(a.mem_total > 0);
        assert!(a.processes.iter().any(|p| p.pid == std::process::id()));
        std::thread::sleep(std::time::Duration::from_millis(50));
        let b = s.sample();
        assert_eq!(b.cpu_cores.len(), std::thread::available_parallelism().unwrap().get());
    }
}
