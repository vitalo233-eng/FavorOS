//! Graphics cards of the computer and which one a program renders on.
//!
//! A choice is "auto" or one card (`vvvv:dddd`). It comes, in this order, from the launch itself
//! (context menu → `FAVOR_GPU` in the environment), the program's own setting, the default card
//! in Settings. Launchers call [`launch_env`] and put the result into the program's environment.

use std::collections::BTreeMap;
use std::fs;
use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};

/// One-launch choice of the card, set by "Run on graphics card" and inherited by helpers
/// (`favor-win`, `favor-box`) on the way to the program.
pub const ENV_CHOICE: &str = "FAVOR_GPU";

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Gpu {
    pub vendor: u16,
    pub device: u16,
    /// Kernel driver: `nvidia`, `amdgpu`, `i915`, `xe`, `nouveau`…
    pub driver: String,
    /// Name for people: "NVIDIA GeForce RTX 3090 Ti".
    pub name: String,
    /// A monitor (or the laptop panel) is connected to this card.
    pub drives_display: bool,
    /// Dedicated video memory in bytes, when the driver tells.
    pub vram: u64,
}

impl Gpu {
    /// The identifier kept in settings and passed in `FAVOR_GPU`.
    pub fn id(&self) -> String {
        format!("{:04x}:{:04x}", self.vendor, self.device)
    }

    /// 0 = integrated or unknown; higher = better for games.
    pub fn discrete_rank(&self) -> u8 {
        match self.driver.as_str() {
            "nvidia" => 3,
            // Integrated Radeons report the small part of RAM set aside for them.
            "amdgpu" | "radeon" if self.vram >= 3 << 30 => 2,
            // Intel Arc cards: the only Intel devices with gigabytes of their own memory.
            "xe" | "i915" if self.vram >= 3 << 30 => 2,
            "nouveau" => 1,
            _ => 0,
        }
    }

    pub fn is_discrete(&self) -> bool {
        self.discrete_rank() > 0
    }
}

/// Graphics settings: the default card and per-program choices.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct Graphics {
    /// Card for every program without its own choice: empty = automatic, else `vvvv:dddd`.
    pub default_gpu: String,
    /// Card the shell itself (desktop, windows, effects) draws on: empty = automatic, else
    /// `vvvv:dddd`. Read when the session starts.
    pub shell_gpu: String,
    /// Program → card (`vvvv:dddd`) or `auto`. The key is a menu entry (`firefox.desktop`) or the
    /// full path of a program file; Windows programs also match by file name (`game.exe`).
    pub apps: BTreeMap<String, String>,
}

impl Graphics {
    /// The stored choice for a program, by any of its keys; `None` when it has none.
    /// Case and a `.desktop` ending do not matter.
    pub fn app_choice(&self, keys: &[&str]) -> Option<&str> {
        let norm = |k: &str| k.strip_suffix(".desktop").unwrap_or(k).to_ascii_lowercase();
        keys.iter()
            .filter(|k| !k.is_empty())
            .find_map(|k| self.apps.iter().find(|(name, _)| norm(name) == norm(k)).map(|(_, v)| v.as_str()))
    }

    /// Sets or (with an empty value) forgets the choice of a program.
    pub fn set_app(&mut self, key: &str, choice: &str) {
        if choice.is_empty() {
            self.apps.remove(key);
        } else {
            self.apps.insert(key.to_string(), choice.to_string());
        }
    }
}

fn read_hex(path: &Path) -> Option<u16> {
    let s = fs::read_to_string(path).ok()?;
    u16::from_str_radix(s.trim().trim_start_matches("0x"), 16).ok()
}

/// "Vendor Device" from a `pci.ids` database.
fn pci_ids_name(db: &str, vendor: u16, device: u16) -> Option<String> {
    let (v, d) = (format!("{vendor:04x}"), format!("{device:04x}"));
    let mut vendor_name: Option<&str> = None;
    for line in db.lines() {
        if line.starts_with('#') || line.is_empty() {
            continue;
        }
        if !line.starts_with('\t') {
            if vendor_name.is_some() {
                break;
            }
            if let Some(rest) = line.strip_prefix(v.as_str()) {
                vendor_name = Some(rest.trim());
            }
        } else if let (Some(vn), Some(rest)) = (vendor_name, line.strip_prefix('\t')) {
            if let Some(dev) = rest.strip_prefix(d.as_str()).filter(|_| !rest.starts_with('\t')) {
                return Some(tidy_name(vn, dev.trim()));
            }
        }
    }
    None
}

/// "Intel Corporation" + "Raptor Lake-S GT1 [UHD Graphics 770]" → "Intel UHD Graphics 770".
fn tidy_name(vendor: &str, device: &str) -> String {
    let vendor = match vendor {
        v if v.starts_with("Intel") => "Intel",
        v if v.starts_with("NVIDIA") => "NVIDIA",
        v if v.starts_with("Advanced Micro Devices") => "AMD",
        v => v,
    };
    // The marketing name is in the last brackets; several models may share them ("A / B").
    let model = match (device.rfind('['), device.rfind(']')) {
        (Some(a), Some(b)) if a < b => device[a + 1..b].split('/').next().unwrap_or(device).trim(),
        _ => device,
    };
    if model.starts_with(vendor) { model.to_string() } else { format!("{vendor} {model}") }
}

fn fallback_name(vendor: u16, device: u16) -> String {
    let v = match vendor {
        0x10de => "NVIDIA",
        0x1002 => "AMD",
        0x8086 => "Intel",
        _ => "GPU",
    };
    format!("{v} {device:04x}")
}

/// Graphics cards of this computer.
pub fn list() -> Vec<Gpu> {
    list_from(Path::new("/sys/class/drm"), Path::new("/proc/driver/nvidia/gpus"), &pci_ids())
}

fn pci_ids() -> String {
    ["/usr/share/misc/pci.ids", "/usr/share/hwdata/pci.ids"]
        .iter()
        .find_map(|p| fs::read_to_string(p).ok())
        .unwrap_or_default()
}

/// [`list`] with the places it reads (tests pass their own).
pub fn list_from(drm: &Path, nvidia_proc: &Path, pci_db: &str) -> Vec<Gpu> {
    let Ok(entries) = fs::read_dir(drm) else { return vec![] };
    let mut names: Vec<String> = entries
        .flatten()
        .map(|e| e.file_name().to_string_lossy().into_owned())
        .filter(|n| n.strip_prefix("card").is_some_and(|r| !r.is_empty() && r.bytes().all(|b| b.is_ascii_digit())))
        .collect();
    names.sort();
    let mut gpus: Vec<Gpu> = vec![];
    for name in names {
        let card = drm.join(&name);
        let dev = card.join("device");
        let driver = fs::read_link(dev.join("driver"))
            .ok()
            .and_then(|t| t.file_name().map(|s| s.to_string_lossy().into_owned()))
            .unwrap_or_default();
        // Virtual and display-only devices (simpledrm, vkms…) are not cards to choose from.
        if driver.is_empty() || matches!(driver.as_str(), "simple-framebuffer" | "vkms" | "vgem" | "evdi" | "udl") {
            continue;
        }
        let pci_ids = (read_hex(&dev.join("vendor")), read_hex(&dev.join("device")));
        let (vendor, device, platform_name) = match pci_ids {
            (Some(v), Some(d)) => (v, d, None),
            _ => {
                // ARM64 / SoC platform DRM GPUs (e.g. Qualcomm Adreno via msm_dpu/msm, Panfrost, Panthor, V3D).
                let soc_name = if driver == "msm_dpu" || driver == "msm" {
                    let sys = drm.parent().and_then(Path::parent).unwrap_or(drm);
                    crate::adreno::find(sys).map_or("Qualcomm Adreno".to_string(), |a| a.name)
                } else {
                    match driver.as_str() {
                        "panfrost" | "panthor" => "ARM Mali".to_string(),
                        "etnaviv" => "Vivante GPU".to_string(),
                        "vc4" | "v3d" => "Broadcom VideoCore".to_string(),
                        "tegra" => "NVIDIA Tegra".to_string(),
                        other => format!("SoC GPU ({other})"),
                    }
                };
                let vid = if driver == "msm_dpu" || driver == "msm" { 0x5143 } else { 0x0000 };
                (vid, 0x0840, Some(soc_name))
            }
        };
        let drives_display = fs::read_dir(&card)
            .map(|rd| {
                rd.flatten().any(|e| {
                    e.file_name().to_string_lossy().starts_with(&format!("{name}-"))
                        && fs::read_to_string(e.path().join("status")).is_ok_and(|s| s.trim() == "connected")
                })
            })
            .unwrap_or(false);
        let mut vram = fs::read_to_string(dev.join("mem_info_vram_total"))
            .ok()
            .and_then(|s| s.trim().parse().ok())
            .unwrap_or(0);
        // The PCI address ("0000:01:00.0") names NVIDIA's own description of the card.
        let pci_addr = fs::read_link(&dev).ok().and_then(|t| t.file_name().map(|s| s.to_string_lossy().into_owned()));
        let nvidia_model = pci_addr.as_deref().filter(|_| driver == "nvidia").and_then(|addr| {
            let info = fs::read_to_string(nvidia_proc.join(addr).join("information")).ok()?;
            info.lines().find_map(|l| l.strip_prefix("Model:")).map(|m| m.trim().to_string())
        });
        if driver == "nvidia" && vram == 0 {
            // Any NVIDIA card with the proprietary driver is a discrete one; the exact size is
            // only shown to people and is not known without the driver's library.
            vram = 0;
        }
        let name = platform_name
            .or_else(|| nvidia_model.filter(|m| !m.is_empty()))
            .or_else(|| pci_ids_name(pci_db, vendor, device))
            .unwrap_or_else(|| fallback_name(vendor, device));
        // The same card can appear twice (a second DRM node): keep one.
        if gpus.iter().any(|g| g.vendor == vendor && g.device == device && g.driver == driver) {
            if drives_display {
                if let Some(g) = gpus.iter_mut().find(|g| g.vendor == vendor && g.device == device) {
                    g.drives_display = true;
                }
            }
            continue;
        }
        gpus.push(Gpu { vendor, device, driver, name, drives_display, vram });
    }
    gpus
}

/// `vvvv:dddd` of the card behind a DRM device number (`/sys/dev/char/<major>:<minor>`).
pub fn drm_device_id(sys_dev_char: &Path, major: u32, minor: u32) -> Option<String> {
    let dev = sys_dev_char.join(format!("{major}:{minor}")).join("device");
    Some(format!("{:04x}:{:04x}", read_hex(&dev.join("vendor"))?, read_hex(&dev.join("device"))?))
}

/// Which of the session's DRM devices (`ids`: their `vvvv:dddd`) the shell draws on by the
/// user's choice. `None`: automatic, or the chosen card is not there. A choice that did not
/// survive its first start (`pending` still set from it) is dropped: the shell must come up.
pub fn shell_choice(graphics: &Graphics, ids: &[String], pending: bool) -> Option<usize> {
    let want = graphics.shell_gpu.trim();
    if want.is_empty() || want.eq_ignore_ascii_case("auto") || pending {
        return None;
    }
    ids.iter().position(|id| id.eq_ignore_ascii_case(want))
}

/// The card games should use when nothing is chosen: the best discrete one, else the one that
/// drives the screen.
pub fn best(gpus: &[Gpu]) -> Option<&Gpu> {
    let display = gpus.iter().find(|g| g.drives_display).or(gpus.first())?;
    let top = gpus.iter().max_by_key(|g| g.discrete_rank())?;
    Some(if top.discrete_rank() > display.discrete_rank() { top } else { display })
}

fn vulkan_driver_pattern(driver: &str) -> Option<&'static str> {
    Some(match driver {
        "nvidia" => "*nvidia*",
        "amdgpu" | "radeon" => "*radeon*",
        "i915" | "xe" => "*intel*",
        "msm" | "msm_dpu" => "*freedreno*",
        "nouveau" => "*nouveau*",
        _ => return None,
    })
}

/// Environment that makes OpenGL render on `target`.
fn opengl_env(target: &Gpu, gpus: &[Gpu], lib_dir: &Path) -> Vec<(String, String)> {
    let display = gpus.iter().find(|g| g.drives_display);
    let drives_display = display.is_some_and(|d| d.id() == target.id() && d.driver == target.driver);
    if target.driver != "nvidia" {
        return if drives_display { vec![] } else { vec![("DRI_PRIME".into(), target.id())] };
    }
    // The driver's own OpenGL, on another card's screen too. Not Mesa's zink with `DRI_PRIME`:
    // everything of Mesa in the program is sent to a card Mesa has no driver for, and a program
    // that passes pictures between its processes (WebKit) shows a black window.
    if !lib_dir.join("libGLX_nvidia.so.0").exists() {
        return vec![];
    }
    let mut env = vec![("__GLX_VENDOR_LIBRARY_NAME".into(), "nvidia".into())];
    if !drives_display {
        env.push(("__NV_PRIME_RENDER_OFFLOAD".into(), "1".into()));
    }
    env
}

/// Environment for a program that must run on `target`: Vulkan (and through it Direct3D) and
/// OpenGL. With cards of different makers the choice is exact; two cards of one maker are told
/// apart by Mesa (`DRI_PRIME`).
pub fn env_for(target: &Gpu, gpus: &[Gpu], lib_dir: &Path) -> Vec<(String, String)> {
    let mut env = opengl_env(target, gpus, lib_dir);
    let same_driver = gpus.iter().filter(|g| vulkan_driver_pattern(&g.driver) == vulkan_driver_pattern(&target.driver)).count();
    if gpus.len() > 1 {
        if let Some(pat) = vulkan_driver_pattern(&target.driver) {
            env.push(("VK_LOADER_DRIVERS_SELECT".into(), pat.into()));
        }
        if same_driver > 1 && !env.iter().any(|(k, _)| k == "DRI_PRIME") {
            env.push(("DRI_PRIME".into(), target.id()));
        }
    }
    env.push((ENV_CHOICE.into(), target.id()));
    env
}

/// What "automatic" means for a Windows program or a game: Direct3D already goes to the best
/// card, OpenGL is sent there too when another card drives the screen.
pub fn auto_game_env(gpus: &[Gpu], lib_dir: &Path) -> Vec<(String, String)> {
    let (Some(display), Some(top)) = (gpus.iter().find(|g| g.drives_display), best(gpus)) else { return vec![] };
    if top.id() == display.id() {
        return vec![];
    }
    opengl_env(top, gpus, lib_dir)
}

/// Where the system keeps the OpenGL libraries of the drivers.
pub fn lib_dir() -> PathBuf {
    PathBuf::from(crate::arch::LIB_DIR)
}

/// The choice for a program: this launch (`FAVOR_GPU`), then the program's own, then the default.
/// `None` = automatic.
pub fn resolve<'a>(graphics: &'a Graphics, launch_choice: Option<&'a str>, keys: &[&str], gpus: &'a [Gpu]) -> Option<&'a Gpu> {
    let pick = |c: &str| -> Option<Option<&'a Gpu>> {
        let c = c.trim();
        if c.is_empty() {
            None
        } else if c.eq_ignore_ascii_case("auto") {
            Some(None)
        } else {
            // A card that was removed from the computer: fall through to the next rule.
            gpus.iter().find(|g| g.id().eq_ignore_ascii_case(c)).map(Some)
        }
    };
    if let Some(r) = launch_choice.and_then(pick) {
        return r;
    }
    if let Some(r) = graphics.app_choice(keys).and_then(pick) {
        return r;
    }
    pick(&graphics.default_gpu).flatten()
}

/// Environment to add when starting a program. `launch_choice`: the card picked for this one
/// launch, if any. `keys`: the program's menu entry and/or file path. `game`: Windows programs
/// and games — "automatic" sends them to the best card.
pub fn launch_env(graphics: &Graphics, launch_choice: Option<&str>, keys: &[&str], game: bool) -> Vec<(String, String)> {
    let gpus = list();
    if gpus.len() < 2 {
        return vec![];
    }
    match resolve(graphics, launch_choice, keys, &gpus) {
        Some(g) => env_for(g, &gpus, &lib_dir()),
        None if game => auto_game_env(&gpus, &lib_dir()),
        None => vec![],
    }
}

/// What was chosen for this launch or for this program itself (not the default card): a launcher
/// hands it down in `FAVOR_GPU` to the helper that starts the program (`favor-win`).
pub fn explicit_choice(graphics: &Graphics, launch_choice: Option<&str>, keys: &[&str]) -> Option<String> {
    launch_choice
        .map(str::trim)
        .filter(|c| !c.is_empty())
        .or_else(|| graphics.app_choice(keys))
        .map(str::to_string)
}

/// Rows of a "which card" list: `("auto", "")` first, then every card as `(id, name)`.
/// Empty when the computer has one card — there is nothing to choose.
pub fn choices(gpus: &[Gpu]) -> Vec<(String, String)> {
    if gpus.len() < 2 {
        return vec![];
    }
    let mut v = vec![("auto".to_string(), String::new())];
    v.extend(gpus.iter().map(|g| (g.id(), g.name.clone())));
    v
}

#[cfg(test)]
mod tests {
    use super::*;

    const PCI: &str = "# test\n8086  Intel Corporation\n\ta780  Raptor Lake-S GT1 [UHD Graphics 770]\n\t46a6  Alder Lake-P GT2 [Iris Xe Graphics]\n10de  NVIDIA Corporation\n\t2203  GA102 [GeForce RTX 3090 Ti]\n1002  Advanced Micro Devices, Inc. [AMD/ATI]\n\t73df  Navi 22 [Radeon RX 6700/6700 XT/6750 XT / 6800M/6850M XT]\n";

    fn card(root: &Path, n: u32, vendor: &str, device: &str, driver: &str, connected: bool, vram: Option<u64>) {
        let card = root.join(format!("card{n}"));
        let pci = root.join(format!("pci/0000:0{n}:00.0"));
        fs::create_dir_all(&pci).unwrap();
        fs::create_dir_all(&card).unwrap();
        std::os::unix::fs::symlink(&pci, card.join("device")).unwrap();
        fs::write(pci.join("vendor"), format!("{vendor}\n")).unwrap();
        fs::write(pci.join("device"), format!("{device}\n")).unwrap();
        std::os::unix::fs::symlink(format!("/sys/bus/pci/drivers/{driver}"), pci.join("driver")).unwrap();
        if let Some(v) = vram {
            fs::write(pci.join("mem_info_vram_total"), format!("{v}\n")).unwrap();
        }
        let conn = card.join(format!("card{n}-HDMI-A-1"));
        fs::create_dir_all(&conn).unwrap();
        fs::write(conn.join("status"), if connected { "connected\n" } else { "disconnected\n" }).unwrap();
    }

    fn libs(root: &Path, nvidia: bool) -> PathBuf {
        let d = root.join("lib");
        fs::create_dir_all(&d).unwrap();
        if nvidia {
            fs::write(d.join("libGLX_nvidia.so.0"), b"").unwrap();
        }
        d
    }

    fn desktop_with_monitor_on_the_motherboard(t: &Path) -> Vec<Gpu> {
        card(t, 1, "0x10de", "0x2203", "nvidia", false, None);
        card(t, 2, "0x8086", "0xa780", "i915", true, None);
        let nv = t.join("nv/0000:01:00.0");
        fs::create_dir_all(&nv).unwrap();
        fs::write(nv.join("information"), "Model: \t\t NVIDIA GeForce RTX 3090 Ti\nIRQ: 130\n").unwrap();
        list_from(t, &t.join("nv"), PCI)
    }

    #[test]
    fn cards_get_names_people_know() {
        let t = tempfile::tempdir().unwrap();
        let gpus = desktop_with_monitor_on_the_motherboard(t.path());
        assert_eq!(gpus.len(), 2);
        assert_eq!(gpus[0].name, "NVIDIA GeForce RTX 3090 Ti");
        assert_eq!(gpus[1].name, "Intel UHD Graphics 770");
        assert_eq!(gpus[0].id(), "10de:2203");
        assert!(gpus[0].is_discrete() && !gpus[1].is_discrete() && gpus[1].drives_display);
        assert_eq!(pci_ids_name(PCI, 0x1002, 0x73df).unwrap(), "AMD Radeon RX 6700");
        assert_eq!(fallback_name(0x10de, 0x1234), "NVIDIA 1234");
    }

    #[test]
    fn automatic_sends_games_to_the_discrete_card() {
        let t = tempfile::tempdir().unwrap();
        let gpus = desktop_with_monitor_on_the_motherboard(t.path());
        assert_eq!(best(&gpus).unwrap().id(), "10de:2203");
        let env = auto_game_env(&gpus, &libs(t.path(), true));
        assert!(env.contains(&("__GLX_VENDOR_LIBRARY_NAME".into(), "nvidia".into())));
        assert!(env.contains(&("__NV_PRIME_RENDER_OFFLOAD".into(), "1".into())));
        // Without NVIDIA's OpenGL nothing is changed: OpenGL keeps working on the integrated card.
        let t2 = tempfile::tempdir().unwrap();
        assert!(auto_game_env(&gpus, &libs(t2.path(), false)).is_empty());
    }

    #[test]
    fn a_chosen_card_gets_vulkan_and_opengl() {
        let t = tempfile::tempdir().unwrap();
        let gpus = desktop_with_monitor_on_the_motherboard(t.path());
        let d = libs(t.path(), true);
        let intel = env_for(&gpus[1], &gpus, &d);
        assert!(intel.contains(&("VK_LOADER_DRIVERS_SELECT".into(), "*intel*".into())));
        assert!(!intel.iter().any(|(k, _)| k == "DRI_PRIME" || k == "MESA_LOADER_DRIVER_OVERRIDE"));
        let nv = env_for(&gpus[0], &gpus, &d);
        assert!(nv.contains(&("VK_LOADER_DRIVERS_SELECT".into(), "*nvidia*".into())));
        assert!(nv.contains(&("__NV_PRIME_RENDER_OFFLOAD".into(), "1".into())));
        // Nothing that Mesa reads: what the program draws with Mesa stays on the screen's card.
        assert!(!nv.iter().any(|(k, _)| k == "DRI_PRIME" || k.starts_with("MESA_")));
        assert!(nv.contains(&(ENV_CHOICE.into(), "10de:2203".into())));
    }

    #[test]
    fn shell_card_is_the_chosen_one_unless_it_failed_or_is_gone() {
        let t = tempfile::tempdir().unwrap();
        let dev = t.path().join("226:129/device");
        fs::create_dir_all(&dev).unwrap();
        fs::write(dev.join("vendor"), "0x10de\n").unwrap();
        fs::write(dev.join("device"), "0x2203\n").unwrap();
        assert_eq!(drm_device_id(t.path(), 226, 129).as_deref(), Some("10de:2203"));
        assert_eq!(drm_device_id(t.path(), 226, 1), None);
        let ids = vec!["8086:a780".to_string(), "10de:2203".to_string()];
        let mut g = Graphics::default();
        assert_eq!(shell_choice(&g, &ids, false), None);
        g.shell_gpu = "10DE:2203".into();
        assert_eq!(shell_choice(&g, &ids, false), Some(1));
        assert_eq!(shell_choice(&g, &ids, true), None);
        g.shell_gpu = "1002:73df".into();
        assert_eq!(shell_choice(&g, &ids, false), None);
    }

    #[test]
    fn laptop_with_a_radeon_uses_plain_prime() {
        let t = tempfile::tempdir().unwrap();
        card(t.path(), 0, "0x8086", "0x46a6", "i915", true, None);
        card(t.path(), 1, "0x1002", "0x73df", "amdgpu", false, Some(12 << 30));
        let gpus = list_from(t.path(), &t.path().join("nv"), PCI);
        assert_eq!(auto_game_env(&gpus, &libs(t.path(), true)), vec![("DRI_PRIME".to_string(), "1002:73df".to_string())]);
    }

    #[test]
    fn nothing_changes_with_one_card_or_when_the_discrete_card_drives_the_screen() {
        let t = tempfile::tempdir().unwrap();
        card(t.path(), 0, "0x10de", "0x2203", "nvidia", true, None);
        card(t.path(), 1, "0x8086", "0xa780", "i915", false, None);
        let gpus = list_from(t.path(), &t.path().join("nv"), PCI);
        assert!(auto_game_env(&gpus, &libs(t.path(), true)).is_empty());
        let t = tempfile::tempdir().unwrap();
        card(t.path(), 0, "0x1002", "0x1638", "amdgpu", true, Some(512 << 20));
        let gpus = list_from(t.path(), &t.path().join("nv"), PCI);
        assert_eq!(gpus.len(), 1);
        assert!(auto_game_env(&gpus, &libs(t.path(), true)).is_empty());
    }

    #[test]
    fn the_launch_choice_wins_over_the_program_and_the_default() {
        let t = tempfile::tempdir().unwrap();
        let gpus = desktop_with_monitor_on_the_motherboard(t.path());
        let mut g = Graphics { default_gpu: "8086:a780".into(), ..Default::default() };
        g.set_app("game.exe", "10de:2203");
        g.set_app("blender.desktop", "auto");
        let id = |r: Option<&Gpu>| r.map(|g| g.id());
        assert_eq!(id(resolve(&g, None, &["notes.desktop"], &gpus)).as_deref(), Some("8086:a780"));
        assert_eq!(id(resolve(&g, None, &["/games/x/Game.EXE", "Game.EXE"], &gpus)).as_deref(), Some("10de:2203"));
        assert_eq!(id(resolve(&g, None, &["blender.desktop"], &gpus)), None);
        assert_eq!(id(resolve(&g, Some("auto"), &["game.exe"], &gpus)), None);
        assert_eq!(id(resolve(&g, Some("8086:a780"), &["game.exe"], &gpus)).as_deref(), Some("8086:a780"));
        // A card that is no longer in the computer is skipped.
        g.set_app("old.exe", "1002:ffff");
        assert_eq!(id(resolve(&g, None, &["old.exe"], &gpus)).as_deref(), Some("8086:a780"));
        g.set_app("old.exe", "");
        assert!(g.app_choice(&["old.exe"]).is_none());
        assert_eq!(g.app_choice(&["Blender"]), Some("auto"));
        assert_eq!(explicit_choice(&g, None, &["notes.desktop"]), None);
        assert_eq!(explicit_choice(&g, None, &["blender"]).as_deref(), Some("auto"));
        assert_eq!(explicit_choice(&g, Some("10de:2203"), &["blender"]).as_deref(), Some("10de:2203"));
        assert_eq!(choices(&gpus).len(), 3);
        assert!(choices(&gpus[..1]).is_empty());
    }
}
