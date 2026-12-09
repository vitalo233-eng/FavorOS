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
                    let vendor = std::fs::read_to_string(e.path().join("device/vendor")).unwrap_or_default();
                    names.push(vendor_name(&vendor, &d.to_string_lossy()));
                }
            }
        }
    }
    names.sort();
    names.dedup();
    if names.is_empty() { "—".into() } else { names.join(" · ") }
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
    favor_config::tr!(
        "{:.0} ГБ, свободно {:.0} ГБ",
        "{:.0} GB, {:.0} GB free",
        "{:.0} ГБ, вільно {:.0} ГБ",
        total / 1e9,
        free / 1e9
    )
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
    let cpu = first_line_with("/proc/cpuinfo", "model name").unwrap_or_else(|| "—".into());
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
