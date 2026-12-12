//! Zero-configuration execution planner and failure diagnostics for FavorOS.

use std::collections::BTreeMap;
use std::fs;
use std::path::{Path, PathBuf};
use thiserror::Error;
use favor_compat::{CompatDb, LaunchProfile};
use favor_pe::PeInfo;
use favor_sysroot::{parse_lnk, WinSysroot};

#[derive(Debug, Error)]
pub enum ExecError {
    #[error("I/O error: {0}")]
    Io(#[from] std::io::Error),
    #[error("PE analysis failed: {0}")]
    Pe(#[from] favor_pe::PeError),
    #[error("compat database error: {0}")]
    Compat(#[from] favor_compat::CompatError),
    #[error("sysroot error: {0}")]
    Sysroot(#[from] favor_sysroot::SysrootError),
    #[error("target file not found: {0}")]
    TargetNotFound(PathBuf),
    #[error("MSIX/APPX package error: {0}")]
    Msix(String),
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TargetKind {
    Executable,
    MsiInstaller,
    MsixPackage,
    BatchScript,
    Shortcut,
}

#[derive(Debug, Clone)]
pub struct KernelCapabilities {
    pub has_ntsync_device: bool,
    pub has_favor_nt: bool,
    pub has_binfmt_pe_kmod: bool,
    pub has_kvm: bool,
    pub has_dri_gpu: bool,
    pub has_hardware_vulkan: bool,
    pub has_binfmt_misc: bool,
    pub has_wayland_session: bool,
}

fn has_matching_vulkan_icd(driver: &str) -> bool {
    let prefixes: &[&str] = match driver {
        "amdgpu" | "radeon" => &["radeon"],
        "i915" | "xe" => &["intel"],
        "nvidia" => &["nvidia"],
        "nouveau" => &["nouveau"],
        _ => return false,
    };
    let icd_dir = Path::new("/usr/share/vulkan/icd.d");
    fs::read_dir(icd_dir)
        .map(|rd| {
            rd.flatten().any(|e| {
                let name = e.file_name().to_string_lossy().to_ascii_lowercase();
                name.ends_with(".json")
                    && !name.contains("lvp")
                    && !name.contains("swiftshader")
                    && prefixes.iter().any(|p| name.contains(p))
            })
        })
        .unwrap_or(false)
}

fn detect_hardware_vulkan() -> bool {
    if let Ok(v) = std::env::var("FAVOR_DXVK") {
        let t = v.trim();
        if t == "1" || t.eq_ignore_ascii_case("true") {
            return true;
        }
        if t == "0" || t.eq_ignore_ascii_case("false") {
            return false;
        }
    }
    let Ok(entries) = fs::read_dir("/sys/class/drm") else {
        return false;
    };
    for entry in entries.flatten() {
        let name = entry.file_name();
        let name = name.to_string_lossy();
        if !name.starts_with("renderD") {
            continue;
        }
        let driver_link = entry.path().join("device/driver");
        if let Ok(target) = fs::read_link(driver_link) {
            if let Some(driver) = target.file_name().and_then(|s| s.to_str()) {
                if has_matching_vulkan_icd(driver) {
                    return true;
                }
            }
        }
    }
    false
}

impl KernelCapabilities {
    pub fn detect() -> Self {
        Self {
            has_ntsync_device: Path::new("/dev/ntsync").exists(),
            has_favor_nt: Path::new("/dev/favor_nt").exists(),
            has_binfmt_pe_kmod: Path::new("/sys/module/binfmt_pe").exists(),
            has_kvm: Path::new("/dev/kvm").exists(),
            has_dri_gpu: Path::new("/dev/dri/renderD128").exists()
                || Path::new("/dev/dri/card0").exists()
                || Path::new("/dev/dri/card1").exists(),
            has_hardware_vulkan: detect_hardware_vulkan(),
            has_binfmt_misc: Path::new("/proc/sys/fs/binfmt_misc/status").exists(),
            has_wayland_session: std::env::var_os("WAYLAND_DISPLAY").is_some(),
        }
    }
}

#[derive(Debug, Clone)]
pub struct ExecutionPlan {
    pub target_kind: TargetKind,
    pub resolved_linux_path: PathBuf,
    pub windows_path: Option<String>,
    pub runtime_binary: Option<PathBuf>,
    pub argv: Vec<String>,
    pub env: BTreeMap<String, String>,
    pub profile: Option<LaunchProfile>,
    pub ntsync_active: bool,
    pub wayland_active: bool,
}

/// Locates the hidden Win32 engine binary, prioritizing the bundled FavorOS runtime.
pub fn find_runtime_binary(sysroot: &WinSysroot) -> Option<PathBuf> {
    let candidates = [
        sysroot.runtime_dir().join("bin/wine"),
        sysroot.runtime_dir().join("bin/wine64"),
        PathBuf::from("/opt/favoros/runtime/bin/wine"),
        PathBuf::from("/usr/lib/favoros/runtime/bin/wine"),
    ];
    for c in candidates {
        if c.is_file() {
            return Some(c);
        }
    }
    if let Ok(path_var) = std::env::var("PATH") {
        for dir in std::env::split_paths(&path_var) {
            for bin in ["wine", "wine64"] {
                let p = dir.join(bin);
                if p.is_file() {
                    return Some(p);
                }
            }
        }
    }
    None
}

/// Resolves a user-supplied target (Windows path, `.lnk`, `.msi`, `.bat`, or `.exe`)
/// and synthesizes the complete `ExecutionPlan`.
pub fn build_execution_plan(
    sysroot: &WinSysroot,
    raw_target: &str,
    user_args: &[String],
    caps: &KernelCapabilities,
) -> Result<ExecutionPlan, ExecError> {
    // Resolve Windows-style path (e.g. `C:\Program Files\App\app.exe`) or Linux path.
    let mut target_path = if looks_like_windows_path(raw_target) {
        sysroot.win_to_linux(raw_target)?
    } else {
        PathBuf::from(raw_target)
    };

    if !target_path.exists() {
        return Err(ExecError::TargetNotFound(target_path));
    }

    let mut target_kind = classify_target(&target_path);

    // If it's a `.lnk` shortcut, try resolving its target transparently.
    if target_kind == TargetKind::Shortcut {
        if let Ok(bytes) = fs::read(&target_path) {
            if let Some(lnk) = parse_lnk(&bytes) {
                if let Some(resolved) = sysroot.resolve_lnk_target(&target_path, &lnk) {
                    target_path = resolved;
                    target_kind = classify_target(&target_path);
                }
            }
        }
    }

    // If it's an `.msix`/`.appx` package, unpack into C:\Program Files\WindowsApps and launch its .exe.
    if target_kind == TargetKind::MsixPackage {
        let (_manifest, unpacked_exe) = crate::msix::unpack_package(&target_path, &sysroot.drive_c())
            .map_err(ExecError::Msix)?;
        target_path = unpacked_exe;
        target_kind = TargetKind::Executable;
    }

    let windows_path = sysroot.linux_to_win(&target_path);
    let runtime_binary = find_runtime_binary(sysroot);

    let db = CompatDb::load_from_path_or_default(sysroot.compat_db_path())?;
    let exe_name = target_path
        .file_name()
        .and_then(|s| s.to_str())
        .unwrap_or("app.exe");

    let profile = if target_kind == TargetKind::Executable {
        let pe = PeInfo::from_file(&target_path)?;
        let mut prof = db.build_profile(exe_name, &pe);
        if !caps.has_hardware_vulkan {
            // Avoid activating Vulkan-based DXVK/vkd3d-proton on VMs or software-only GPUs.
            for dll in ["d3d8", "d3d9", "d3d10core", "d3d11", "d3d12", "d3d12core", "dxgi"] {
                prof.dll_overrides.remove(dll);
            }
            if matches!(
                prof.graphics_backend,
                favor_compat::GraphicsBackend::Dxvk | favor_compat::GraphicsBackend::Vkd3d
            ) {
                prof.graphics_backend = favor_compat::GraphicsBackend::WineD3d;
            }
        }
        // What the user chose for this program (favor-win compat) wins over the automatic profile.
        crate::app_overrides::apply(&crate::app_overrides::load(&sysroot.drive_c(), exe_name), &mut prof);
        Some(prof)
    } else {
        None
    };

    let mut env = BTreeMap::new();
    let prefix = sysroot.ensure_wine_prefix().unwrap_or_else(|_| sysroot.wine_prefix());
    env.insert("WINEPREFIX".into(), prefix.to_string_lossy().into_owned());
    env.insert("WINEARCH".into(), "win64".into());
    env.insert("WINEDEBUG".into(), "-all,err+module,err+vulkan".into());
    env.insert(
        "DXVK_STATE_CACHE_PATH".into(),
        sysroot.shader_cache_dir().to_string_lossy().into_owned(),
    );
    env.insert(
        "VKD3D_SHADER_CACHE_PATH".into(),
        sysroot.shader_cache_dir().to_string_lossy().into_owned(),
    );

    let mut ntsync_active = false;
    let mut wayland_active = false;
    let mut argv = Vec::new();

    if let Some(ref prof) = profile {
        for (k, v) in &prof.env {
            env.insert(k.clone(), v.clone());
        }
        if let Some(overrides) = prof.formatted_dll_overrides() {
            env.insert("WINEDLLOVERRIDES".into(), overrides);
        }
        ntsync_active = prof.use_ntsync && caps.has_ntsync_device;
        if ntsync_active {
            env.insert("WINENTSYNC".into(), "1".into());
        } else {
            env.remove("WINENTSYNC");
        }
        wayland_active = prof.use_wayland && caps.has_wayland_session;
        if wayland_active {
            // Signal Wine's Wayland driver by unsetting legacy X11 DISPLAY when Wayland is active.
            env.insert("FAVOR_GRAPHICS_DRIVER".into(), "wayland".into());
        }
    } else if caps.has_ntsync_device {
        ntsync_active = true;
        env.insert("WINENTSYNC".into(), "1".into());
    }

    let target_arg = windows_path
        .clone()
        .unwrap_or_else(|| target_path.to_string_lossy().into_owned());

    let converted_args: Vec<String> = user_args
        .iter()
        .map(|a| convert_user_arg(sysroot, a))
        .collect();

    match target_kind {
        TargetKind::Executable | TargetKind::MsixPackage => {
            argv.push(target_arg);
            if let Some(ref prof) = profile {
                argv.extend(prof.extra_args.clone());
            }
            argv.extend(converted_args);
        }
        TargetKind::MsiInstaller => {
            argv.push("msiexec".into());
            argv.push("/i".into());
            argv.push(target_arg);
            argv.extend(converted_args);
        }
        TargetKind::BatchScript => {
            argv.push("cmd".into());
            argv.push("/c".into());
            argv.push(target_arg);
            argv.extend(converted_args);
        }
        TargetKind::Shortcut => {
            argv.push("start".into());
            argv.push(target_arg);
        }
    }

    Ok(ExecutionPlan {
        target_kind,
        resolved_linux_path: target_path,
        windows_path,
        runtime_binary,
        argv,
        env,
        profile,
        ntsync_active,
        wayland_active,
    })
}

/// Inspects captured stderr from a failed Windows process and produces a clear diagnosis.
pub fn diagnose_failure(stderr: &str) -> Vec<String> {
    let mut hints = Vec::new();
    for line in stderr.lines() {
        if let Some(idx) = line.find("import_dll Library ") {
            let rest = &line[idx + "import_dll Library ".len()..];
            if let Some(dll) = rest.split_whitespace().next() {
                hints.push(favor_config::tr!(
                    "Отсутствует системная библиотека {0} — требуется добавить её в базовый слой C:\\Windows\\System32 или правило compat-db.toml",
                    "System library {0} is missing: add it to the C:\\Windows\\System32 base layer or a compat-db.toml rule",
                    "Відсутня системна бібліотека {0} — потрібно додати її до базового шару C:\\Windows\\System32 або правило compat-db.toml"
                , dll));
            }
        } else if line.contains("vulkan") && (line.contains("Failed") || line.contains("err:")) {
            hints.push(
                favor_config::i18n::pick(
                    "Ошибка инициализации Vulkan (DXVK/VKD3D) — проверьте драйвер GPU (/dev/dri) и наличие Vulkan ICD",
                    "Vulkan (DXVK/VKD3D) initialization error: check the GPU driver (/dev/dri) and the Vulkan ICD",
                    "Помилка ініціалізації Vulkan (DXVK/VKD3D) — перевірте драйвер GPU (/dev/dri) і наявність Vulkan ICD",
                )
                .to_string(),
            );
        } else if line.contains("mscoree") || line.contains("CLR") {
            hints.push(
                favor_config::i18n::pick(
                    "Приложению требуется .NET / Wine Mono runtime в образе FavorOS",
                    "The app needs the .NET / Wine Mono runtime in the FavorOS image",
                    "Програмі потрібен .NET / Wine Mono runtime в образі FavorOS",
                )
                .to_string(),
            );
        }
    }
    hints.sort();
    hints.dedup();
    hints
}

/// Converts a Linux file path (or `file://` URI) passed as an argument to a Windows program
/// into a Windows path (`C:\...` when inside `drive_c`, else `Z:\...`), leaving flags like
/// `/S`, `/quiet`, `--fullscreen`, URLs, and existing Windows paths untouched.
pub fn convert_user_arg(sysroot: &WinSysroot, arg: &str) -> String {
    let candidate = if let Some(rest) = arg.strip_prefix("file://") {
        rest.replace("%20", " ")
    } else if arg.starts_with('/') {
        let p = Path::new(arg);
        // Distinguish real Unix paths from Windows `/flag` switches (e.g. `/S`, `/quiet`, `/tray`).
        let looks_unix_dir = arg.starts_with("/home/")
            || arg.starts_with("/mnt/")
            || arg.starts_with("/media/")
            || arg.starts_with("/tmp/")
            || arg.starts_with("/var/")
            || arg.starts_with("/run/")
            || arg.starts_with("/opt/");
        if p.exists() || looks_unix_dir {
            arg.to_string()
        } else {
            return arg.to_string();
        }
    } else {
        return arg.to_string();
    };

    let path = Path::new(&candidate);
    if let Some(win) = sysroot.linux_to_win(path) {
        return win;
    }
    if candidate.starts_with('/') {
        return format!("Z:{}", candidate.replace('/', "\\"));
    }
    arg.to_string()
}

fn looks_like_windows_path(s: &str) -> bool {
    let b = s.as_bytes();
    b.len() >= 2 && b[0].is_ascii_alphabetic() && b[1] == b':'
}

fn classify_target(path: &Path) -> TargetKind {
    let ext = path
        .extension()
        .and_then(|e| e.to_str())
        .map(|e| e.to_ascii_lowercase());
    match ext.as_deref() {
        Some("msi") => TargetKind::MsiInstaller,
        Some("msix") | Some("appx") => TargetKind::MsixPackage,
        Some("bat") | Some("cmd") => TargetKind::BatchScript,
        Some("lnk") => TargetKind::Shortcut,
        _ => TargetKind::Executable,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use favor_compat::GraphicsBackend;
    use favor_pe::builder::PeBuilder;

    #[test]
    fn builds_zero_config_plan_from_windows_path() {
        let tmp = tempfile::tempdir().unwrap();
        let sys = WinSysroot::new(tmp.path().join("favoros"), "User");
        sys.initialize().unwrap();

        let game_dir = sys.drive_c().join("Program Files/TestGame");
        fs::create_dir_all(&game_dir).unwrap();
        let exe_path = game_dir.join("Game.exe");
        let pe_bytes = PeBuilder::new_x64_gui()
            .add_import("d3d11.dll", &["D3D11CreateDevice"])
            .add_import("vcruntime140.dll", &["__C_specific_handler"])
            .build();
        fs::write(&exe_path, pe_bytes).unwrap();

        let caps = KernelCapabilities {
            has_ntsync_device: true,
            has_favor_nt: true,
            has_binfmt_pe_kmod: true,
            has_kvm: true,
            has_dri_gpu: true,
            has_hardware_vulkan: true,
            has_binfmt_misc: true,
            has_wayland_session: true,
        };

        // Pass mixed-case Windows path directly!
        let plan = build_execution_plan(
            &sys,
            r"C:\program files\testgame\GAME.EXE",
            &["--fullscreen".into()],
            &caps,
        )
        .unwrap();

        assert_eq!(plan.target_kind, TargetKind::Executable);
        assert_eq!(plan.resolved_linux_path, exe_path);
        assert_eq!(
            plan.windows_path.as_deref(),
            Some(r"C:\Program Files\TestGame\Game.exe")
        );
        assert!(plan.ntsync_active);
        // Wine: X11 driver through XWayland by default.
        assert!(!plan.wayland_active);
        let prof = plan.profile.unwrap();
        assert_eq!(prof.graphics_backend, GraphicsBackend::Dxvk);
        assert_eq!(
            plan.argv,
            vec![r"C:\Program Files\TestGame\Game.exe", "--fullscreen"]
        );
    }

    #[test]
    fn wraps_msi_installers_automatically() {
        let tmp = tempfile::tempdir().unwrap();
        let sys = WinSysroot::new(tmp.path().join("favoros"), "User");
        sys.initialize().unwrap();

        let msi = sys.drive_c().join("Users/User/Downloads/setup.msi");
        fs::write(&msi, b"MSI_DUMMY").unwrap();

        let caps = KernelCapabilities {
            has_ntsync_device: true,
            has_favor_nt: false,
            has_binfmt_pe_kmod: false,
            has_kvm: false,
            has_dri_gpu: false,
            has_hardware_vulkan: false,
            has_binfmt_misc: false,
            has_wayland_session: false,
        };

        let plan = build_execution_plan(&sys, msi.to_str().unwrap(), &[], &caps).unwrap();
        assert_eq!(plan.target_kind, TargetKind::MsiInstaller);
        assert_eq!(plan.argv[0], "msiexec");
        assert_eq!(plan.argv[1], "/i");
    }

    #[test]
    fn diagnoses_missing_dll_from_stderr() {
        let stderr = "0024:err:module:import_dll Library MSVCP140_1.dll (which is needed by L\"C:\\\\app.exe\") not found\n";
        let hints = diagnose_failure(stderr);
        assert_eq!(hints.len(), 1);
        assert!(hints[0].contains("MSVCP140_1.dll"));
    }

    #[test]
    fn falls_back_to_wined3d_without_hardware_vulkan() {
        let tmp = tempfile::tempdir().unwrap();
        let sys = WinSysroot::new(tmp.path().join("favoros"), "User");
        sys.initialize().unwrap();

        let exe_path = sys.drive_c().join("Program Files/Game.exe");
        let pe_bytes = PeBuilder::new_x64_gui()
            .add_import("d3d11.dll", &["D3D11CreateDevice"])
            .build();
        fs::write(&exe_path, pe_bytes).unwrap();

        let caps = KernelCapabilities {
            has_ntsync_device: false,
            has_favor_nt: false,
            has_binfmt_pe_kmod: false,
            has_kvm: false,
            has_dri_gpu: true,
            has_hardware_vulkan: false,
            has_binfmt_misc: false,
            has_wayland_session: true,
        };

        let plan = build_execution_plan(&sys, exe_path.to_str().unwrap(), &[], &caps).unwrap();
        let prof = plan.profile.unwrap();
        assert_eq!(prof.graphics_backend, GraphicsBackend::WineD3d);
        assert!(!prof.dll_overrides.contains_key("d3d11"));
        assert!(!prof.dll_overrides.contains_key("dxgi"));
    }

    #[test]
    fn converts_linux_file_args_to_windows_paths_and_preserves_flags() {
        let tmp = tempfile::tempdir().unwrap();
        let sys = WinSysroot::new(tmp.path().join("favoros"), "User");
        sys.initialize().unwrap();
        let doc = sys.drive_c().join("Users/User/Documents/song.flp");
        fs::create_dir_all(doc.parent().unwrap()).unwrap();
        fs::write(&doc, b"FLP").unwrap();

        assert_eq!(
            convert_user_arg(&sys, doc.to_str().unwrap()),
            r"C:\Users\User\Documents\song.flp"
        );
        assert_eq!(
            convert_user_arg(&sys, "/home/user/project/file.psd"),
            r"Z:\home\user\project\file.psd"
        );
        assert_eq!(
            convert_user_arg(&sys, "file:///home/user/my%20file.txt"),
            r"Z:\home\user\my file.txt"
        );
        // Windows flags and URLs must stay intact.
        assert_eq!(convert_user_arg(&sys, "/S"), "/S");
        assert_eq!(convert_user_arg(&sys, "/quiet"), "/quiet");
        assert_eq!(convert_user_arg(&sys, "--fullscreen"), "--fullscreen");
        assert_eq!(convert_user_arg(&sys, "https://example.com"), "https://example.com");
    }
}
