//! "About" facts read from the running system.

use crate::AboutInfo;

fn first_line_with(path: &str, key: &str) -> Option<String> {
    let raw = std::fs::read_to_string(path).ok()?;
    raw.lines()
        .find(|l| l.starts_with(key))
        .and_then(|l| l.split_once(':'))
        .map(|(_, v)| v.trim().to_string())
}

fn gib(kib: u64) -> String {
    format!("{:.1} GiB", kib as f64 / 1024.0 / 1024.0)
}

fn graphics() -> String {
    let mut names = Vec::new();
    if let Ok(rd) = std::fs::read_dir("/sys/class/drm") {
        for e in rd.flatten() {
            let n = e.file_name().to_string_lossy().to_string();
            if !n.starts_with("card") || n.contains('-') {
                continue;
            }
            if let Ok(t) = std::fs::read_link(e.path().join("device/driver")) {
                if let Some(d) = t.file_name() {
                    names.push(d.to_string_lossy().to_string());
                }
            }
        }
    }
    names.sort();
    names.dedup();
    if names.is_empty() { "—".into() } else { names.join(", ") }
}

fn disk(path: &std::path::Path) -> String {
    let Ok(c) = std::ffi::CString::new(path.as_os_str().as_encoded_bytes()) else { return "—".into() };
    // SAFETY: statvfs fills the zeroed struct for a valid NUL-terminated path.
    let mut st: libc_statvfs = unsafe { std::mem::zeroed() };
    if unsafe { statvfs(c.as_ptr(), &mut st) } != 0 {
        return "—".into();
    }
    let total = st.f_blocks as f64 * st.f_frsize as f64;
    let free = st.f_bavail as f64 * st.f_frsize as f64;
    format!("{:.0} GB, {:.0} GB free", total / 1e9, free / 1e9)
}

#[repr(C)]
#[allow(non_camel_case_types)]
struct libc_statvfs {
    f_bsize: u64,
    f_frsize: u64,
    f_blocks: u64,
    f_bfree: u64,
    f_bavail: u64,
    f_files: u64,
    f_ffree: u64,
    f_favail: u64,
    f_fsid: u64,
    f_flag: u64,
    f_namemax: u64,
    spare: [i32; 6],
}

extern "C" {
    fn statvfs(path: *const std::ffi::c_char, buf: *mut libc_statvfs) -> i32;
}

pub fn collect() -> AboutInfo {
    let os = std::fs::read_to_string("/etc/favor-release")
        .ok()
        .and_then(|r| r.lines().find(|l| l.starts_with("PRETTY_NAME=")).map(|l| l[12..].trim_matches('"').to_string()))
        .unwrap_or_else(|| "FavorOS".into());
    let kernel = std::fs::read_to_string("/proc/sys/kernel/osrelease").map(|s| s.trim().to_string()).unwrap_or_default();
    let cpu = first_line_with("/proc/cpuinfo", "model name").unwrap_or_else(|| "—".into());
    let mem = first_line_with("/proc/meminfo", "MemTotal")
        .and_then(|v| v.split_whitespace().next().and_then(|n| n.parse::<u64>().ok()))
        .map(gib)
        .unwrap_or_else(|| "—".into());
    let host = std::fs::read_to_string("/proc/sys/kernel/hostname").map(|s| s.trim().to_string()).unwrap_or_default();
    AboutInfo {
        os: os.into(),
        kernel: kernel.into(),
        cpu: cpu.into(),
        memory: mem.into(),
        graphics: graphics().into(),
        disk: disk(&favor_config::favor_root()).into(),
        host: host.into(),
    }
}
