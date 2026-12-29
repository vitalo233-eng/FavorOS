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
    RegistryFile,
    DriverInf,
}

#[derive(Debug, Clone)]
pub struct KernelCapabilities {
    pub has_ntsync_device: bool,
    pub has_favor_nt: bool,
    pub has_binfmt_pe_kmod: bool,
    pub has_kvm: bool,
    pub has_dri_gpu: bool,
    pub has_hardware_vulkan: bool,
    pub has_nvidia_gpu: bool,
    pub has_binfmt_misc: bool,
    pub has_wayland_session: bool,
}

fn has_matching_vulkan_icd(driver: &str) -> bool {
    let prefixes: &[&str] = match driver {
        "amdgpu" | "radeon" => &["radeon"],
        "i915" | "xe" => &["intel"],
        "nvidia" => &["nvidia"],
        "nouveau" => &["nouveau"],
        // Snapdragon: the card belongs to the display part of the driver (`msm_dpu`, `msm_mdss`).
        d if d == "msm" || d.starts_with("msm_") || d.starts_with("msm-") || d == "adreno" => &["freedreno"],
        "panfrost" | "panthor" => &["panfrost"],
        "asahi" => &["asahi"],
        "v3d" => &["broadcom"],
        "powervr" | "pvrsrvkm" => &["powervr"],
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

/// On ARM the old floating-point commands of 32-bit programs are counted with the 64-bit numbers
/// of the processor. Windows itself sets that precision for every program; the full 80 bits have
/// to be imitated and take some thirty times longer.
fn x87_precision(arch: &str, chosen: Option<String>) -> Option<String> {
    (arch == "aarch64").then(|| chosen.unwrap_or_else(|| "1".into()))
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

fn detect_nvidia_gpu() -> bool {
    let Ok(entries) = fs::read_dir("/sys/class/drm") else {
        return false;
    };
    for entry in entries.flatten() {
        if !entry.file_name().to_string_lossy().starts_with("renderD") {
            continue;
        }
        if let Ok(target) = fs::read_link(entry.path().join("device/driver")) {
            if target.file_name().and_then(|s| s.to_str()) == Some("nvidia") {
                return true;
            }
        }
    }
    false
}

/// Resolves the desktop user's home directory even when `favor-win` is launched by a root
/// process (Files, App Menu, Dock) with `HOME=/root`.
fn resolve_user_home(env_home: Option<&Path>, session_home: Option<&Path>) -> Option<PathBuf> {
    if let Some(p) = env_home.filter(|p| !p.as_os_str().is_empty() && *p != Path::new("/root")) {
        return Some(p.to_path_buf());
    }
    if let Some(p) = session_home.filter(|p| !p.as_os_str().is_empty()) {
        return Some(p.to_path_buf());
    }
    env_home
        .filter(|p| !p.as_os_str().is_empty())
        .map(Path::to_path_buf)
}

/// `detect_anticheat_runtimes` for the person whose session it is.
pub fn anticheat_runtimes(drive_c: &Path) -> (Option<PathBuf>, Option<PathBuf>) {
    let env_home = std::env::var_os("HOME").map(PathBuf::from);
    let acct_home = favor_config::session_account().map(|(_, _, _, h)| PathBuf::from(h));
    detect_anticheat_runtimes(drive_c, resolve_user_home(env_home.as_deref(), acct_home.as_deref()).as_deref())
}

/// Discovers installed EasyAntiCheat and BattlEye Proton Linux runtime directories (system-wide,
/// user-local, or inside Steam libraries) so multiplayer games can use them automatically.
pub fn detect_anticheat_runtimes(drive_c: &Path, home: Option<&Path>) -> (Option<PathBuf>, Option<PathBuf>) {
    let mut eac_candidates = vec![PathBuf::from("/usr/share/favoros/anticheat/eac")];
    let mut be_candidates = vec![PathBuf::from("/usr/share/favoros/anticheat/battleye")];
    if let Some(h) = home {
        eac_candidates.push(h.join(".local/share/favoros/anticheat/eac"));
        be_candidates.push(h.join(".local/share/favoros/anticheat/battleye"));
        for steam in steam_common_dirs(h) {
            eac_candidates.push(steam.join("Proton EasyAntiCheat Runtime"));
            be_candidates.push(steam.join("Proton BattlEye Runtime"));
        }
    }
    let win_steam = drive_c.join("Program Files (x86)/Steam/steamapps/common");
    eac_candidates.push(win_steam.join("Proton EasyAntiCheat Runtime"));
    be_candidates.push(win_steam.join("Proton BattlEye Runtime"));

    let eac = eac_candidates.into_iter().find(|p| p.is_dir());
    let be = be_candidates.into_iter().find(|p| p.is_dir());
    (eac, be)
}

/// `steamapps/common` of every Steam library: the default ones and those Steam lists in
/// `libraryfolders.vdf` (other drives), where Steam puts its free tools as well.
fn steam_common_dirs(home: &Path) -> Vec<PathBuf> {
    let roots = [
        home.join(".steam/steam"),
        home.join(".local/share/Steam"),
        home.join(".var/app/com.valvesoftware.Steam/.local/share/Steam"),
    ];
    let mut dirs: Vec<PathBuf> = roots.iter().map(|r| r.join("steamapps/common")).collect();
    for root in &roots {
        let Ok(vdf) = std::fs::read_to_string(root.join("steamapps/libraryfolders.vdf")) else { continue };
        for path in library_paths(&vdf) {
            let common = PathBuf::from(path).join("steamapps/common");
            if !dirs.contains(&common) {
                dirs.push(common);
            }
        }
    }
    dirs
}

/// The `"path"` values of a Steam `libraryfolders.vdf`.
fn library_paths(vdf: &str) -> Vec<String> {
    vdf.lines()
        .filter_map(|line| {
            let mut parts = line.split('"').filter(|p| !p.trim().is_empty());
            (parts.next()? == "path").then(|| parts.next().map(|p| p.replace("\\\\", "\\")))?
        })
        .collect()
}

/// By the whole path: a game may have a start.exe of its own.
const START_EXE: &str = r"C:\windows\system32\start.exe";

/// `WINEDLLOVERRIDES` entries that load the BattlEye runtime's Wine DLLs (found through
/// `WINEDLLPATH`) before the Windows ones games ship; the Windows one stays the fallback.
/// Easy Anti-Cheat is not here: Wine itself takes the runtime's DLL only when the game ships
/// the Linux module next to its own one, which is how a developer allows Linux.
pub fn anticheat_dll_overrides(be: bool) -> String {
    if be { "beclient_x64,beclient=b,n".into() } else { String::new() }
}

/// Folders the anti-cheat runtimes add to Wine's DLL search path, as Proton's Wine does for
/// `PROTON_EAC_RUNTIME` and `PROTON_BATTLEYE_RUNTIME` (its `set_dll_path`): our Wine finds them
/// through `WINEDLLPATH`, the same list.
pub fn anticheat_dll_dirs(eac: Option<&Path>, be: Option<&Path>) -> Vec<PathBuf> {
    let mut dirs = Vec::new();
    if let Some(be) = be {
        dirs.push(be.join("v1/lib/wine"));
        dirs.push(be.join("v1/lib64/wine"));
    }
    if let Some(eac) = eac {
        dirs.push(eac.join("v2/lib32"));
        dirs.push(eac.join("v2/lib64"));
    }
    dirs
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
            has_nvidia_gpu: detect_nvidia_gpu(),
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
    pub working_dir: Option<PathBuf>,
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

/// vkd3d-proton 3.2 keeps Direct3D 12 descriptors in `VK_EXT_descriptor_heap` by default; with
/// NVIDIA drivers 610 and newer the card then reads address 0 (Xid 31, GPCCLIENT_GCC) and the
/// game exits. Its earlier way, descriptor buffers, works. A choice made by hand wins.
fn vkd3d_config(on_nvidia: bool, set: Option<&str>) -> Option<String> {
    let set = set.unwrap_or("").trim();
    if !on_nvidia || set.split([',', ';']).any(|o| o.trim().ends_with("descriptor_heap")) {
        return None;
    }
    Some(if set.is_empty() { "no_descriptor_heap".into() } else { format!("{set},no_descriptor_heap") })
}

/// Resolves a user-supplied target (Windows path, `.lnk`, `.msi`, `.bat`, or `.exe`)
/// and synthesizes the complete `ExecutionPlan`.
pub fn build_execution_plan(
    sysroot: &WinSysroot,
    raw_target: &str,
    user_args: &[String],
    caps: &KernelCapabilities,
) -> Result<ExecutionPlan, ExecError> {
    build_execution_plan_with_gpu_env(sysroot, raw_target, user_args, caps, None)
}

fn build_execution_plan_with_gpu_env(
    sysroot: &WinSysroot,
    raw_target: &str,
    user_args: &[String],
    caps: &KernelCapabilities,
    gpu_env_override: Option<Vec<(String, String)>>,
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
    let mut working_dir: Option<PathBuf> = None;
    let mut lnk_args: Vec<String> = Vec::new();

    // If it's a `.lnk` shortcut, resolve its target, working directory, and launch arguments.
    if target_kind == TargetKind::Shortcut {
        if let Ok(bytes) = fs::read(&target_path) {
            if let Some(lnk) = parse_lnk(&bytes) {
                if let Some(resolved) = sysroot.resolve_lnk_target(&target_path, &lnk) {
                    if let Some(ref wd) = lnk.working_dir {
                        if let Some(wd_linux) =
                            sysroot.resolve_win_or_relative(wd, target_path.parent(), None)
                        {
                            if wd_linux.is_dir() {
                                working_dir = Some(wd_linux);
                            }
                        }
                    }
                    if let Some(ref a) = lnk.arguments {
                        lnk_args = crate::app_overrides::split_args(a);
                    }
                    target_path = resolved;
                    target_kind = classify_target(&target_path);
                }
            }
        }
    }

    if working_dir.is_none() {
        working_dir = target_path
            .parent()
            .filter(|p| !p.as_os_str().is_empty() && p.is_dir())
            .map(Path::to_path_buf);
    }

    // If it's an `.msix`/`.appx`/`.msixbundle`/`.appxbundle` package, unpack into C:\Program Files\WindowsApps and launch its .exe.
    let mut package_full_name: Option<String> = None;
    if target_kind == TargetKind::MsixPackage {
        let (manifest, unpacked_exe) = crate::msix::unpack_package(&target_path, &sysroot.drive_c())
            .map_err(ExecError::Msix)?;
        package_full_name = Some(manifest.full_name);
        target_path = unpacked_exe;
        target_kind = TargetKind::Executable;
    } else if target_kind == TargetKind::Executable {
        package_full_name = crate::msix::package_full_name_for_path(&target_path);
    }

    let windows_path = sysroot.linux_to_win(&target_path);
    let runtime_binary = find_runtime_binary(sysroot);

    let db = CompatDb::load_from_path_or_default(sysroot.compat_db_path())?;
    let exe_name = target_path
        .file_name()
        .and_then(|s| s.to_str())
        .unwrap_or("app.exe");

    let mut anticheat_launcher = false;
    let profile = if target_kind == TargetKind::Executable {
        let pe = PeInfo::from_file(&target_path)?;
        anticheat_launcher = crate::support::is_anticheat_launcher(&pe);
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
        if caps.has_hardware_vulkan {
            native_direct3d(&db, &mut prof);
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
    if let Some(v) = x87_precision(std::env::consts::ARCH, std::env::var("FEX_X87REDUCEDPRECISION").ok()) {
        env.insert("FEX_X87REDUCEDPRECISION".into(), v);
    }
    env.insert("WINEDEBUG".into(), "-all,err+module,err+vulkan,err+mscoree".into());
    let shader_cache = sysroot.shader_cache_dir();
    let mesa_cache = shader_cache.join("mesa");
    let nvidia_cache = shader_cache.join("nvidia");
    let _ = fs::create_dir_all(&mesa_cache);
    let _ = fs::create_dir_all(&nvidia_cache);
    // Direct3D 9-11 keep their cache in %LOCALAPPDATA%\dxvk by themselves. The Direct3D 12 layer
    // names the file after the program, so one folder serves all of them.
    let d3d12_cache = sysroot.d3d12_cache_dir();
    if fs::create_dir_all(&d3d12_cache).is_ok() {
        if let Some(win) = sysroot.linux_to_win(&d3d12_cache) {
            env.insert("VKD3D_SHADER_CACHE_PATH".into(), win);
        }
    }
    env.insert(
        "MESA_SHADER_CACHE_DIR".into(),
        mesa_cache.to_string_lossy().into_owned(),
    );
    env.insert("MESA_SHADER_CACHE_MAX_SIZE".into(), "4G".into());
    env.insert("__GL_SHADER_DISK_CACHE".into(), "1".into());
    env.insert(
        "__GL_SHADER_DISK_CACHE_PATH".into(),
        nvidia_cache.to_string_lossy().into_owned(),
    );
    env.insert("__GL_SHADER_DISK_CACHE_SKIP_CLEANUP".into(), "1".into());

    if caps.has_hardware_vulkan {
        // Mesa's software Vulkan stays out of the way of a real card: programs that take "the
        // first adapter" (WMI, Vulkan games) must not land on it.
        env.insert("VK_LOADER_DRIVERS_DISABLE".into(), "*lvp_icd*".into());
    }
    // The card the user chose for this launch, for this program or for everything; by default
    // the best one (Direct3D goes there by itself, OpenGL is sent after it).
    {
        let gpu_env = match gpu_env_override {
            Some(v) => v,
            None => {
                let graphics = favor_config::Settings::load(&favor_config::favor_root()).graphics;
                let path = target_path.to_string_lossy();
                let launch_choice = std::env::var(favor_config::gpu::ENV_CHOICE).ok();
                favor_config::gpu::launch_env(
                    &graphics,
                    launch_choice.as_deref(),
                    &[path.as_ref(), exe_name],
                    true,
                )
            }
        };
        for (k, v) in gpu_env {
            env.insert(k, v);
        }
    }

    // The anti-cheat runtimes for every Windows program, with a profile or without: a game
    // started by its launcher (Epic, Ubisoft) inherits the launcher's environment.
    let (eac, be) = anticheat_runtimes(&sysroot.drive_c());
    if let Some(p) = &eac {
        env.entry("PROTON_EAC_RUNTIME".into())
            .or_insert_with(|| p.to_string_lossy().into_owned());
    }
    if let Some(p) = &be {
        env.entry("PROTON_BATTLEYE_RUNTIME".into())
            .or_insert_with(|| p.to_string_lossy().into_owned());
    }
    let anticheat = anticheat_dll_dirs(eac.as_deref(), be.as_deref());
    if !anticheat.is_empty() {
        let mut path: Vec<String> = env
            .get("WINEDLLPATH")
            .cloned()
            .or_else(|| std::env::var("WINEDLLPATH").ok())
            .map(|v| v.split(':').filter(|p| !p.is_empty()).map(str::to_owned).collect())
            .unwrap_or_default();
        for dir in anticheat {
            let dir = dir.to_string_lossy().into_owned();
            if !path.contains(&dir) {
                path.push(dir);
            }
        }
        env.insert("WINEDLLPATH".into(), path.join(":"));
    }

    let mut ntsync_active = false;
    let mut wayland_active = false;
    let mut argv = Vec::new();

    if let Some(ref prof) = profile {
        for (k, v) in &prof.env {
            env.insert(k.clone(), v.clone());
        }
        // Wine's ntdll reads it and takes the version only when the name is its own: programs this
        // one starts see the Windows of the system again.
        if let Some(v) = &prof.windows_version {
            let v = crate::app_overrides::wine_version(v, prof.arch == favor_pe::PeArch::X86);
            env.insert("FAVOR_WIN_VERSION".into(), format!("{exe_name}={v}"));
        }
        let mut overrides = prof.formatted_dll_overrides().unwrap_or_default();
        if caps.has_hardware_vulkan && caps.has_nvidia_gpu {
            env.insert("DXVK_ENABLE_NVAPI".into(), "1".into());
            env.insert("PROTON_ENABLE_NVAPI".into(), "1".into());
            if !overrides.is_empty() {
                overrides.push(';');
            }
            overrides.push_str("nvapi64=n;nvapi=n");
        }
        if !overrides.is_empty() {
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
    } else {
        if caps.has_ntsync_device {
            ntsync_active = true;
            env.insert("WINENTSYNC".into(), "1".into());
        }
        if caps.has_hardware_vulkan {
            // Installers, scripts and shortcuts start programs too: those get the same Direct3D.
            let mut overrides = direct3d_dlls(&db).map(|d| format!("{d}=native,builtin")).collect::<Vec<_>>().join(";");
            if caps.has_nvidia_gpu {
                env.insert("DXVK_ENABLE_NVAPI".into(), "1".into());
                overrides.push_str(";nvapi64=n;nvapi=n");
            }
            env.insert("WINEDLLOVERRIDES".into(), overrides);
        }
    }
    // Applied after profile `env` so DX12 / UE4-5 rules setting `VKD3D_CONFIG` keep
    // `no_descriptor_heap` on NVIDIA GPUs (otherwise `prof.env` overwrites it).
    let on_nvidia =
        caps.has_nvidia_gpu && env.get("VK_LOADER_DRIVERS_SELECT").is_none_or(|d| d.contains("nvidia"));
    let current_vkd3d = env
        .get("VKD3D_CONFIG")
        .cloned()
        .or_else(|| std::env::var("VKD3D_CONFIG").ok());
    if let Some(v) = vkd3d_config(on_nvidia, current_vkd3d.as_deref()) {
        env.insert("VKD3D_CONFIG".into(), v);
    }

    // With a runtime the game's own Windows BattlEye DLL is replaced by the runtime's Wine
    // build, as Proton's launch script does; otherwise the native DLL is loaded and the game closes.
    let extra = anticheat_dll_overrides(be.is_some());
    if !extra.is_empty() {
        let joined = match env.get("WINEDLLOVERRIDES").filter(|v| !v.is_empty()) {
            Some(v) => format!("{v};{extra}"),
            None => extra,
        };
        env.insert("WINEDLLOVERRIDES".into(), joined);
    }

    // Ensure Wine receives the FavorOS locale (e.g. ru_RU.UTF-8 / uk_UA.UTF-8 -> CP1251) when
    // LANG is unset or C/POSIX, so legacy non-Unicode Windows installers/apps show Cyrillic cleanly.
    let cur_lang = std::env::var("LANG").unwrap_or_default();
    if cur_lang.is_empty() || cur_lang == "C" || cur_lang == "POSIX" || cur_lang.starts_with("C.") {
        let lang_code = favor_config::Settings::load(&favor_config::favor_root()).locale.language;
        let locale = match lang_code.as_str() {
            "ru" => "ru_RU.UTF-8",
            "uk" => "uk_UA.UTF-8",
            "de" => "de_DE.UTF-8",
            "fr" => "fr_FR.UTF-8",
            "es" => "es_ES.UTF-8",
            "pl" => "pl_PL.UTF-8",
            _ => "en_US.UTF-8",
        };
        env.entry("LANG".into()).or_insert_with(|| locale.to_string());
    }

    if let Some(ref pfn) = package_full_name {
        env.insert("FAVOR_PACKAGE_FULL_NAME".into(), pfn.clone());
        let fw_dirs = crate::msix::framework_windows_paths(&sysroot.drive_c());
        if !fw_dirs.is_empty() {
            let joined = fw_dirs.join(";");
            let existing = env.get("WINEPATH").cloned().unwrap_or_default();
            let combined = if existing.is_empty() {
                joined
            } else {
                format!("{existing};{joined}")
            };
            env.insert("WINEPATH".into(), combined);
        }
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
            if anticheat_launcher {
                argv.extend([START_EXE, "/wait", "/exec"].map(String::from));
            }
            argv.push(target_arg);
            argv.extend(lnk_args);
            if let Some(ref prof) = profile {
                for a in &prof.extra_args {
                    if !argv.contains(a) {
                        argv.push(a.clone());
                    }
                }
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
            // cmd takes the quotes off a line that begins with one: `call` keeps names with & and ().
            argv.push("call".into());
            argv.push(target_arg);
            argv.extend(converted_args);
        }
        TargetKind::Shortcut => {
            argv.push(START_EXE.into());
            argv.push(target_arg);
        }
        TargetKind::RegistryFile => {
            argv.push("regedit".into());
            argv.push("/s".into());
            argv.push(target_arg);
        }
        TargetKind::DriverInf => {
            argv.push("rundll32.exe".into());
            argv.push("setupapi.dll,InstallHinfSection".into());
            argv.push("DefaultInstall".into());
            argv.push("132".into());
            argv.push(target_arg);
        }
    }

    Ok(ExecutionPlan {
        target_kind,
        resolved_linux_path: target_path,
        windows_path,
        working_dir,
        runtime_binary,
        argv,
        env,
        profile,
        ntsync_active,
        wayland_active,
    })
}

/// Direct3D libraries served by DXVK and vkd3d-proton.
fn direct3d_dlls(db: &CompatDb) -> impl Iterator<Item = &'static str> {
    let dxvk: &[&str] = if db.defaults.enable_dxvk { &["d3d8", "d3d9", "d3d10core", "d3d11", "dxgi"] } else { &[] };
    let vkd3d: &[&str] = if db.defaults.enable_vkd3d && db.defaults.enable_dxvk { &["d3d12", "d3d12core"] } else { &[] };
    dxvk.iter().chain(vkd3d).copied()
}

/// Every Direct3D version goes through DXVK / vkd3d-proton, whatever the program file itself
/// imports. The renderer usually sits in an engine library, a launcher starts the real game, and
/// games with several renderers load `d3d12.dll` only when asked: with DXVK's `dxgi.dll` and Wine's
/// own `d3d12.dll` together `D3D12CreateDevice` fails. A rule that asks for Wine's Direct3D
/// (`graphics_backend = "wined3d"`) and libraries a rule set itself are left alone.
fn native_direct3d(db: &CompatDb, prof: &mut LaunchProfile) {
    let wants_wined3d = db
        .app
        .iter()
        .any(|r| prof.matched_rules.contains(&r.name) && r.graphics_backend == Some(favor_compat::GraphicsBackend::WineD3d));
    if wants_wined3d {
        return;
    }
    for dll in direct3d_dlls(db) {
        prof.dll_overrides.entry(dll.to_string()).or_insert_with(|| "native,builtin".to_string());
    }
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
        } else if line.contains("expect_no_runtimes") {
            // A .NET program that crashed for another reason, not a missing runtime.
        } else if line.contains("Permission denied") && line.contains("/dev/dri") {
            hints.push(
                favor_config::i18n::pick(
                    "У программы нет доступа к видеокарте (/dev/dri)",
                    "The program has no access to the graphics card (/dev/dri)",
                    "Програма не має доступу до відеокарти (/dev/dri)",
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
/// into a Windows path (`C:\...` when inside `drive_c` or a mapped drive, else `\\?\unix\...`,
/// the name Wine itself gives to files outside every drive: there is no `Z:`), leaving flags like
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
        return format!(r"\\?\unix{}", candidate.replace('/', "\\"));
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
        Some("msix") | Some("appx") | Some("msixbundle") | Some("appxbundle") => {
            TargetKind::MsixPackage
        }
        Some("bat") | Some("cmd") => TargetKind::BatchScript,
        Some("lnk") => TargetKind::Shortcut,
        Some("reg") => TargetKind::RegistryFile,
        Some("inf") => TargetKind::DriverInf,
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
            has_nvidia_gpu: false,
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
            has_nvidia_gpu: false,
            has_binfmt_misc: false,
            has_wayland_session: false,
        };

        let plan = build_execution_plan(&sys, msi.to_str().unwrap(), &[], &caps).unwrap();
        assert_eq!(plan.target_kind, TargetKind::MsiInstaller);
        assert_eq!(plan.argv[0], "msiexec");
        assert_eq!(plan.argv[1], "/i");
    }

    #[test]
    fn batch_files_keep_the_quotes_of_their_name() {
        let tmp = tempfile::tempdir().unwrap();
        let sys = WinSysroot::new(tmp.path().join("favoros"), "User");
        sys.initialize().unwrap();

        let bat = sys.drive_c().join("Users/User/Downloads/a & b (1).bat");
        fs::write(&bat, b"@echo off").unwrap();

        let caps = KernelCapabilities {
            has_ntsync_device: true,
            has_favor_nt: false,
            has_binfmt_pe_kmod: false,
            has_kvm: false,
            has_dri_gpu: false,
            has_hardware_vulkan: false,
            has_nvidia_gpu: false,
            has_binfmt_misc: false,
            has_wayland_session: false,
        };

        let plan = build_execution_plan(&sys, bat.to_str().unwrap(), &[], &caps).unwrap();
        assert_eq!(plan.target_kind, TargetKind::BatchScript);
        assert_eq!(plan.argv, ["cmd", "/c", "call", "C:\\Users\\User\\Downloads\\a & b (1).bat"]);
    }

    #[test]
    fn diagnoses_missing_dll_from_stderr() {
        let stderr = "0024:err:module:import_dll Library MSVCP140_1.dll (which is needed by L\"C:\\\\app.exe\") not found\n";
        let hints = diagnose_failure(stderr);
        assert_eq!(hints.len(), 1);
        assert!(hints[0].contains("MSVCP140_1.dll"));
    }

    #[test]
    fn old_arithmetic_is_fast_on_arm() {
        assert_eq!(x87_precision("aarch64", None).as_deref(), Some("1"));
        assert_eq!(x87_precision("aarch64", Some("0".into())).as_deref(), Some("0"));
        assert_eq!(x87_precision("x86_64", None), None);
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
            has_nvidia_gpu: false,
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
            r"\\?\unix\home\user\project\file.psd"
        );
        assert_eq!(
            convert_user_arg(&sys, "file:///home/user/my%20file.txt"),
            r"\\?\unix\home\user\my file.txt"
        );
        // Windows flags and URLs must stay intact.
        assert_eq!(convert_user_arg(&sys, "/S"), "/S");
        assert_eq!(convert_user_arg(&sys, "/quiet"), "/quiet");
        assert_eq!(convert_user_arg(&sys, "--fullscreen"), "--fullscreen");
        assert_eq!(convert_user_arg(&sys, "https://example.com"), "https://example.com");
    }

    #[test]
    fn direct3d12_avoids_descriptor_heap_on_nvidia() {
        assert_eq!(vkd3d_config(false, None), None);
        assert_eq!(vkd3d_config(true, None).as_deref(), Some("no_descriptor_heap"));
        assert_eq!(vkd3d_config(true, Some("dxr")).as_deref(), Some("dxr,no_descriptor_heap"));
        assert_eq!(vkd3d_config(true, Some("descriptor_heap")), None);
    }

    #[test]
    fn enables_nvapi_on_nvidia_gpu_and_detects_anticheat_runtimes() {
        let tmp = tempfile::tempdir().unwrap();
        let sys = WinSysroot::new(tmp.path().join("favoros"), "User");
        sys.initialize().unwrap();

        let exe_path = sys.drive_c().join("Program Files/Game.exe");
        let pe_bytes = PeBuilder::new_x64_gui()
            .add_import("d3d11.dll", &["D3D11CreateDevice"])
            .build();
        fs::write(&exe_path, pe_bytes).unwrap();

        let caps = KernelCapabilities {
            has_ntsync_device: true,
            has_favor_nt: false,
            has_binfmt_pe_kmod: false,
            has_kvm: false,
            has_dri_gpu: true,
            has_hardware_vulkan: true,
            has_nvidia_gpu: true,
            has_binfmt_misc: false,
            has_wayland_session: true,
        };
        let plan = build_execution_plan(&sys, exe_path.to_str().unwrap(), &[], &caps).unwrap();
        assert_eq!(plan.env.get("DXVK_ENABLE_NVAPI").map(String::as_str), Some("1"));
        assert!(plan
            .env
            .get("WINEDLLOVERRIDES")
            .is_some_and(|v| v.contains("nvapi64=n;nvapi=n")));

        let fake_home = tmp.path().join("home");
        let eac_dir = fake_home.join(".steam/steam/steamapps/common/Proton EasyAntiCheat Runtime");
        let be_dir = sys.drive_c().join("Program Files (x86)/Steam/steamapps/common/Proton BattlEye Runtime");
        fs::create_dir_all(&eac_dir).unwrap();
        fs::create_dir_all(&be_dir).unwrap();
        assert_eq!(anticheat_dll_overrides(false), "");
        assert_eq!(anticheat_dll_overrides(true), "beclient_x64,beclient=b,n");
        let (eac, be) = detect_anticheat_runtimes(&sys.drive_c(), Some(&fake_home));
        assert_eq!(eac.as_deref(), Some(eac_dir.as_path()));
        assert_eq!(be.as_deref(), Some(be_dir.as_path()));
    }

    #[test]
    fn anticheat_runtime_on_another_steam_library_and_its_dll_dirs() {
        let tmp = tempfile::tempdir().unwrap();
        let home = tmp.path().join("home");
        let steam = home.join(".local/share/Steam/steamapps");
        fs::create_dir_all(&steam).unwrap();
        let other = tmp.path().join("games");
        let eac_dir = other.join("steamapps/common/Proton EasyAntiCheat Runtime");
        fs::create_dir_all(&eac_dir).unwrap();
        let vdf = format!(
            "\"libraryfolders\"\n{{\n\t\"0\"\n\t{{\n\t\t\"path\"\t\t\"{}\"\n\t\t\"label\"\t\t\"\"\n\t}}\n}}\n",
            other.display()
        );
        fs::write(steam.join("libraryfolders.vdf"), vdf).unwrap();
        let drive_c = tmp.path().join("c");
        let (eac, be) = detect_anticheat_runtimes(&drive_c, Some(&home));
        assert_eq!(eac.as_deref(), Some(eac_dir.as_path()));
        assert!(be.is_none());
        assert_eq!(
            anticheat_dll_dirs(eac.as_deref(), None),
            vec![eac_dir.join("v2/lib32"), eac_dir.join("v2/lib64")]
        );
    }

    #[test]
    fn resolve_user_home_prefers_session_home_when_invoked_as_root() {
        assert_eq!(
            resolve_user_home(Some(Path::new("/root")), Some(Path::new("/home/player"))),
            Some(PathBuf::from("/home/player"))
        );
        assert_eq!(
            resolve_user_home(Some(Path::new("/home/alice")), Some(Path::new("/home/player"))),
            Some(PathBuf::from("/home/alice"))
        );
        assert_eq!(
            resolve_user_home(Some(Path::new("/root")), None),
            Some(PathBuf::from("/root"))
        );
    }

    #[test]
    fn dx12_profile_keeps_no_descriptor_heap_on_nvidia() {
        let tmp = tempfile::tempdir().unwrap();
        let sys = WinSysroot::new(tmp.path().join("favoros"), "User");
        sys.initialize().unwrap();

        let exe_path = sys.drive_c().join("Program Files/Game-Win64-Shipping.exe");
        let pe_bytes = PeBuilder::new_x64_gui()
            .add_import("d3d12.dll", &["D3D12CreateDevice"])
            .build();
        fs::write(&exe_path, pe_bytes).unwrap();

        let caps = KernelCapabilities {
            has_ntsync_device: true,
            has_favor_nt: false,
            has_binfmt_pe_kmod: false,
            has_kvm: false,
            has_dri_gpu: true,
            has_hardware_vulkan: true,
            has_nvidia_gpu: true,
            has_binfmt_misc: false,
            has_wayland_session: true,
        };
        let plan = build_execution_plan_with_gpu_env(
            &sys,
            exe_path.to_str().unwrap(),
            &[],
            &caps,
            Some(Vec::new()),
        )
        .unwrap();
        assert!(!plan.env.contains_key("FAVOR_WIN_VERSION"), "the system's Windows without a rule");
        // The cache folder must exist and have a name on a drive Windows programs can see.
        let cache = plan.env.get("VKD3D_SHADER_CACHE_PATH").expect("Direct3D 12 cache folder");
        assert!(sys.win_to_linux(cache).unwrap().is_dir(), "{cache}");
        let cfg = plan.env.get("VKD3D_CONFIG").map(String::as_str).unwrap_or("");
        assert!(
            cfg.split(',').any(|o| o.trim() == "no_descriptor_heap"),
            "expected no_descriptor_heap in VKD3D_CONFIG, got {cfg:?}"
        );
        assert!(
            cfg.split(',').any(|o| o.trim() == "force_static_cbv"),
            "expected profile VKD3D_CONFIG options to be preserved, got {cfg:?}"
        );

        let choice = crate::app_overrides::AppOverrides { windows_version: Some("win7".into()), ..Default::default() };
        crate::app_overrides::save(&sys.drive_c(), "Game-Win64-Shipping.exe", &choice).unwrap();
        let old = build_execution_plan_with_gpu_env(&sys, exe_path.to_str().unwrap(), &[], &caps, Some(Vec::new())).unwrap();
        assert_eq!(old.env.get("FAVOR_WIN_VERSION").map(String::as_str), Some("Game-Win64-Shipping.exe=win7"));

        let intel_plan = build_execution_plan_with_gpu_env(
            &sys,
            exe_path.to_str().unwrap(),
            &[],
            &caps,
            Some(vec![("VK_LOADER_DRIVERS_SELECT".into(), "*intel*".into())]),
        )
        .unwrap();
        let intel_cfg = intel_plan.env.get("VKD3D_CONFIG").map(String::as_str).unwrap_or("");
        assert!(
            !intel_cfg.split(',').any(|o| o.trim() == "no_descriptor_heap"),
            "non-NVIDIA selection must not force no_descriptor_heap, got {intel_cfg:?}"
        );
    }
}
