//! Live Linux kernel telemetry for the FavorOS Task Manager and Explorer drive cards.

use favor_config::tr;
use std::ffi::CString;
use std::fs;
use std::path::Path;

#[derive(Debug, Clone)]
pub struct DiskUsage {
    pub total_bytes: u64,
    pub free_bytes: u64,
}

impl DiskUsage {
    pub fn used_bytes(&self) -> u64 {
        self.total_bytes.saturating_sub(self.free_bytes)
    }

    pub fn used_ratio(&self) -> f32 {
        if self.total_bytes == 0 {
            0.0
        } else {
            (self.used_bytes() as f64 / self.total_bytes as f64) as f32
        }
    }
}

#[derive(Debug, Clone)]
pub struct MemoryStats {
    pub total_mb: u64,
    pub used_mb: u64,
    pub available_mb: u64,
}

#[derive(Debug, Clone)]
pub struct ProcessEntry {
    pub pid: u32,
    pub name: String,
    pub rss_mb: f32,
    pub is_windows_app: bool,
}

#[derive(Debug, Clone)]
pub struct SystemSnapshot {
    pub memory: MemoryStats,
    pub uptime_secs: u64,
    pub load_avg_1m: f32,
    pub cpu_count: usize,
    pub processes: Vec<ProcessEntry>,
}

pub fn query_disk_usage(path: &Path) -> Option<DiskUsage> {
    let c_path = CString::new(path.to_string_lossy().as_bytes()).ok()?;
    let mut stat: libc::statvfs = unsafe { std::mem::zeroed() };
    let rc = unsafe { libc::statvfs(c_path.as_ptr(), &mut stat) };
    if rc != 0 {
        return None;
    }
    let frsize = stat.f_frsize as u64;
    let total_bytes = (stat.f_blocks as u64).saturating_mul(frsize);
    let free_bytes = (stat.f_bavail as u64).saturating_mul(frsize);
    Some(DiskUsage {
        total_bytes,
        free_bytes,
    })
}

pub fn collect_system_snapshot() -> SystemSnapshot {
    let memory = read_memory_stats();
    let uptime_secs = read_uptime();
    let load_avg_1m = read_loadavg();
    let cpu_count = std::thread::available_parallelism()
        .map(|n| n.get())
        .unwrap_or(1);
    let processes = read_processes(24);

    SystemSnapshot {
        memory,
        uptime_secs,
        load_avg_1m,
        cpu_count,
        processes,
    }
}

fn read_memory_stats() -> MemoryStats {
    let mut total_kb = 0u64;
    let mut avail_kb = 0u64;
    if let Ok(text) = fs::read_to_string("/proc/meminfo") {
        for line in text.lines() {
            if let Some(rest) = line.strip_prefix("MemTotal:") {
                total_kb = parse_first_u64(rest);
            } else if let Some(rest) = line.strip_prefix("MemAvailable:") {
                avail_kb = parse_first_u64(rest);
            }
        }
    }
    let total_mb = total_kb / 1024;
    let available_mb = avail_kb / 1024;
    let used_mb = total_mb.saturating_sub(available_mb);
    MemoryStats {
        total_mb,
        used_mb,
        available_mb,
    }
}

fn read_uptime() -> u64 {
    fs::read_to_string("/proc/uptime")
        .ok()
        .and_then(|s| s.split_whitespace().next()?.parse::<f64>().ok())
        .map(|v| v as u64)
        .unwrap_or(0)
}

fn read_loadavg() -> f32 {
    fs::read_to_string("/proc/loadavg")
        .ok()
        .and_then(|s| s.split_whitespace().next()?.parse::<f32>().ok())
        .unwrap_or(0.0)
}

fn read_processes(limit: usize) -> Vec<ProcessEntry> {
    let page_size = unsafe { libc::sysconf(libc::_SC_PAGESIZE) }.max(4096) as f32;
    let Ok(entries) = fs::read_dir("/proc") else {
        return Vec::new();
    };

    let mut procs = Vec::new();
    for entry in entries.flatten() {
        let Some(name_str) = entry.file_name().to_str().map(|s| s.to_string()) else {
            continue;
        };
        let Ok(pid) = name_str.parse::<u32>() else {
            continue;
        };
        let proc_dir = entry.path();
        let Ok(comm) = fs::read_to_string(proc_dir.join("comm")) else {
            continue;
        };
        let comm = comm.trim().to_string();
        if comm.is_empty() {
            continue;
        }
        let cmdline = fs::read_to_string(proc_dir.join("cmdline"))
            .unwrap_or_default()
            .replace('\0', " ");

        // Detect Windows apps cleanly (.exe name in cmdline or comm)
        let (display_name, is_windows_app) =
            if let Some(exe) = extract_exe_name(&cmdline).or_else(|| extract_exe_name(&comm)) {
                (exe, true)
            } else {
                (comm, false)
            };

        let rss_pages = fs::read_to_string(proc_dir.join("statm"))
            .ok()
            .and_then(|s| s.split_whitespace().nth(1)?.parse::<u64>().ok())
            .unwrap_or(0);
        if rss_pages == 0 {
            continue;
        }
        let rss_mb = (rss_pages as f32 * page_size) / (1024.0 * 1024.0);

        procs.push(ProcessEntry {
            pid,
            name: display_name,
            rss_mb,
            is_windows_app,
        });
    }

    // Sort Windows apps first, then by memory usage descending.
    procs.sort_by(|a, b| {
        b.is_windows_app
            .cmp(&a.is_windows_app)
            .then_with(|| b.rss_mb.total_cmp(&a.rss_mb))
    });
    procs.truncate(limit);
    procs
}

fn extract_exe_name(text: &str) -> Option<String> {
    for token in text.split_whitespace() {
        let clean = token.trim_matches('"');
        if clean.to_ascii_lowercase().ends_with(".exe") {
            let base = clean
                .rsplit(['\\', '/'])
                .next()
                .unwrap_or(clean);
            return Some(base.to_string());
        }
    }
    None
}

fn parse_first_u64(s: &str) -> u64 {
    s.split_whitespace()
        .next()
        .and_then(|v| v.parse::<u64>().ok())
        .unwrap_or(0)
}

pub fn format_bytes(bytes: u64) -> String {
    const KB: f64 = 1024.0;
    const MB: f64 = KB * 1024.0;
    const GB: f64 = MB * 1024.0;
    let b = bytes as f64;
    if b >= GB {
        tr!("{:.1} ГБ", "{:.1} GB", "{:.1} ГБ", b / GB)
    } else if b >= MB {
        tr!("{:.1} МБ", "{:.1} MB", "{:.1} МБ", b / MB)
    } else if b >= KB {
        tr!("{:.0} КБ", "{:.0} KB", "{:.0} КБ", b / KB)
    } else {
        tr!("{bytes} Б", "{bytes} B", "{bytes} Б")
    }
}

pub fn format_uptime(secs: u64) -> String {
    let h = secs / 3600;
    let m = (secs % 3600) / 60;
    let s = secs % 60;
    format!("{h:02}:{m:02}:{s:02}")
}
