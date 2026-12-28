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

/// Graphics vendor from the PCI id (there is no pci.ids database in the image).
fn vendor_name(id: &str, driver: &str) -> String {
    match id.trim().trim_start_matches("0x") {
        "8086" => "Intel".into(),
        "10de" => "NVIDIA".into(),
        "1002" => "AMD".into(),
        "1af4" => "VirtIO GPU".into(),
        "1234" => "QEMU".into(),
        "15ad" => "VMware SVGA".into(),
        "80ee" => "VirtualBox".into(),
        "1b36" => "QXL".into(),
        _ => driver.to_string(),
    }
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
                    let drv = d.to_string_lossy();
                    if matches!(drv.as_ref(), "simple-framebuffer" | "simpledrm" | "vkms" | "vgem") {
                        continue;
                    }
                    let vendor = std::fs::read_to_string(e.path().join("device/vendor")).unwrap_or_default();
                    if vendor.trim().is_empty() && (drv == "msm_dpu" || drv == "msm") {
                        let sys = std::path::Path::new("/sys");
                        names.push(favor_config::adreno::find(sys).map_or("Qualcomm Adreno".to_string(), |a| a.name));
                    } else {
                        names.push(vendor_name(&vendor, &drv));
                    }
                }
            }
        }
    }
    names.sort();
    names.dedup();
    if names.is_empty() { "—".into() } else { names.join(" · ") }
}

/// Size and free space of a mounted filesystem.
fn fs_space(path: &std::path::Path) -> Option<(f64, f64)> {
    let c = std::ffi::CString::new(path.as_os_str().as_encoded_bytes()).ok()?;
    // SAFETY: statvfs fills the zeroed struct for a valid NUL-terminated path.
    let mut st: libc_statvfs = unsafe { std::mem::zeroed() };
    if unsafe { statvfs(c.as_ptr(), &mut st) } != 0 {
        return None;
    }
    Some((st.f_blocks as f64 * st.f_frsize as f64, st.f_bavail as f64 * st.f_frsize as f64))
}

/// Whether a block device (`sda`, `nvme0n1p2`, `md126`) sits on an internal drive: not USB,
/// not removable, not a loop, RAM or optical device.
fn internal_block(name: &str) -> bool {
    if ["loop", "zram", "ram", "sr", "fd", "nbd"].iter().any(|p| name.starts_with(p)) {
        return false;
    }
    let sys = std::path::Path::new("/sys/class/block").join(name);
    let Ok(real) = std::fs::canonicalize(&sys) else { return false };
    if real.to_string_lossy().contains("/usb") {
        return false;
    }
    // A partition's removable flag lives on its disk.
    let disk = if sys.join("partition").exists() { real.parent().map(|p| p.to_path_buf()).unwrap_or(real) } else { real };
    std::fs::read_to_string(disk.join("removable")).map(|v| v.trim() != "1").unwrap_or(true)
}

/// All internal drives: their whole capacity, and free space on the filesystems in use.
fn disk(root: &std::path::Path) -> String {
    let mut total = 0.0;
    if let Ok(rd) = std::fs::read_dir("/sys/block") {
        for e in rd.flatten() {
            let name = e.file_name().to_string_lossy().to_string();
            // Arrays and mapped devices are made of drives already counted.
            if name.starts_with("md") || name.starts_with("dm-") || !internal_block(&name) {
                continue;
            }
            total += std::fs::read_to_string(e.path().join("size")).ok().and_then(|v| v.trim().parse::<f64>().ok()).unwrap_or(0.0) * 512.0;
        }
    }
    let mut free = 0.0;
    let mut seen = std::collections::HashSet::new();
    for line in std::fs::read_to_string("/proc/self/mounts").unwrap_or_default().lines() {
        let mut f = line.split_whitespace();
        let (Some(src), Some(dir)) = (f.next(), f.next()) else { continue };
        let Some(dev) = src.strip_prefix("/dev/") else { continue };
        let dev = std::fs::canonicalize(src).ok().and_then(|p| p.file_name().map(|n| n.to_string_lossy().to_string())).unwrap_or(dev.to_string());
        if !internal_block(&dev) || !seen.insert(dev) {
            continue;
        }
        if let Some((_, fr)) = fs_space(std::path::Path::new(&dir.replace("\\040", " "))) {
            free += fr;
        }
    }
    if total == 0.0 {
        let Some((t, f)) = fs_space(root) else { return "—".into() };
        total = t;
        free = f;
    }
    let size = |b: f64| {
        if b >= 1e12 {
            favor_config::tr!("{:.1} ТБ", "{:.1} TB", "{:.1} ТБ", b / 1e12).replace(".0 ", " ")
        } else {
            favor_config::tr!("{:.0} ГБ", "{:.0} GB", "{:.0} ГБ", b / 1e9)
        }
    };
    favor_config::tr!("{}, свободно {}", "{}, {} free", "{}, вільно {}", size(total), size(free))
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
    let os = favor_sys::updater::read_installed_version();
    let release = favor_sys::updater::read_release_name().unwrap_or_default();
    let kernel = std::fs::read_to_string("/proc/sys/kernel/osrelease").map(|s| s.trim().to_string()).unwrap_or_default();
    let cpu = first_line_with("/proc/cpuinfo", "model name")
        .or_else(|| {
            if let Some(n) = favor_config::board::soc_name(std::path::Path::new("/")) {
                return Some(n.to_string());
            }
            let dt_model = std::fs::read("/proc/device-tree/model").unwrap_or_default();
            let s = String::from_utf8_lossy(&dt_model).trim_matches('\0').trim().to_string();
            (!s.is_empty()).then_some(s)
        })
        .unwrap_or_else(|| "—".into());
    let mem = first_line_with("/proc/meminfo", "MemTotal")
        .and_then(|v| v.split_whitespace().next().and_then(|n| n.parse::<u64>().ok()))
        .map(gib)
        .unwrap_or_else(|| "—".into());
    let host = std::fs::read_to_string("/proc/sys/kernel/hostname").map(|s| s.trim().to_string()).unwrap_or_default();
    AboutInfo {
        os: os.into(),
        release: release.into(),
        kernel: kernel.into(),
        cpu: cpu.into(),
        memory: mem.into(),
        graphics: graphics().into(),
        // The system disk: FavorOS data lives on it; "/" when that folder is absent (dev runs).
        disk: {
            let root = favor_config::favor_root();
            disk(if root.exists() { &root } else { std::path::Path::new("/") })
        }
        .into(),
        host: host.into(),
    }
}

/// Wires the AMD GPU kernel-parameter toggle on the About («System») page.
pub fn wire(ui: &crate::SettingsWindow) {
    use favor_install::install::{
        grub_cfg_has_param, kernel_cmdline_has_param, update_boot_cfg_param, update_grub_cfg_param,
        AMDGPU_OVERCLOCK_ARG,
    };
    use slint::{ComponentHandle, SharedString};

    let present = favor_sys::gpu::has_amd_gpu();
    ui.set_amd_gpu_present(present);
    if !present {
        return;
    }

    let active_in_kernel =
        kernel_cmdline_has_param(&favor_sys::gpu::proc_cmdline(), AMDGPU_OVERCLOCK_ARG);
    ui.set_amd_gpu_overclock(active_in_kernel);

    // Probe the installed grub.cfg off the UI thread so a pending toggle survives closing and
    // reopening Settings before the reboot.
    let weak_init = ui.as_weak();
    std::thread::spawn(move || {
        let configured = favor_sys::gpu::read_installed_grub_cfg()
            .map(|cfg| grub_cfg_has_param(&cfg, AMDGPU_OVERCLOCK_ARG));
        if let Some(cfg_on) = configured {
            let _ = slint::invoke_from_event_loop(move || {
                if let Some(ui) = weak_init.upgrade() {
                    if !ui.get_amd_gpu_busy() {
                        ui.set_amd_gpu_overclock(cfg_on);
                        ui.set_amd_gpu_needs_reboot(cfg_on != active_in_kernel);
                    }
                }
            });
        }
    });

    let weak = ui.as_weak();
    ui.on_amd_gpu_overclock_toggled(move |enable| {
        let Some(ui) = weak.upgrade() else { return };
        if ui.get_amd_gpu_busy() {
            return;
        }
        ui.set_amd_gpu_busy(true);
        ui.set_amd_gpu_error(SharedString::new());
        let weak2 = ui.as_weak();
        std::thread::spawn(move || {
            let res = favor_sys::gpu::update_installed_grub_cfgs(
                |cfg| update_grub_cfg_param(cfg, AMDGPU_OVERCLOCK_ARG, enable),
                |cfg| update_boot_cfg_param(cfg, AMDGPU_OVERCLOCK_ARG, enable),
            );
            let _ = slint::invoke_from_event_loop(move || {
                let Some(ui) = weak2.upgrade() else { return };
                ui.set_amd_gpu_busy(false);
                match res {
                    Ok(_) => {
                        ui.set_amd_gpu_overclock(enable);
                        ui.set_amd_gpu_needs_reboot(enable != active_in_kernel);
                        ui.set_amd_gpu_error(SharedString::new());
                    }
                    Err(e) => {
                        ui.set_amd_gpu_overclock(!enable);
                        ui.set_amd_gpu_error(e.into());
                    }
                }
            });
        });
    });
}

pub fn demo_data(ui: &crate::SettingsWindow) {
    ui.set_amd_gpu_present(true);
    ui.set_amd_gpu_overclock(true);
    ui.set_amd_gpu_needs_reboot(true);
}
