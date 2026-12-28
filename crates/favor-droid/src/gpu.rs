//! Which video card draws for Android, and with which of the drivers in the image.
use std::fs;
use std::os::fd::AsRawFd;
use std::path::{Path, PathBuf};

/// Intel cards of generations 7 and 8 (Ivy Bridge to Broadwell): their Vulkan driver is a separate one.
const INTEL_OLD: &str = "0152 0155 0156 0157 015a 0162 0166 016a 0402 0406 040a 040b 040e 0412 0416 041a 041b 041e 0422 0426 042a 042b 042e 0a02 0a06 0a0a 0a0b 0a0e 0a12 0a16 0a1a 0a1b 0a1e 0a22 0a26 0a2a 0a2b 0a2e 0c02 0c06 0c0a 0c0b 0c0e 0c12 0c16 0c1a 0c1b 0c1e 0c22 0c26 0c2a 0c2b 0c2e 0d02 0d06 0d0a 0d0b 0d0e 0d12 0d16 0d1a 0d1b 0d1e 0d22 0d26 0d2a 0d2b 0d2e 0f31 0f32 0f33 1602 1606 160a 160b 160d 160e 1612 1616 161a 161b 161d 161e 1622 1626 162a 162b 162d 162e 22b0 22b1 22b2 22b3";
/// Older ones have no Vulkan at all.
const INTEL_NONE: &str = "0042 0046 0102 0106 010a 0112 0116 0122 0126 2972 2982 2992 29a2 2a02 2a12 2a42 2e02 2e12 2e22 2e32 2e42 2e92";

/// The software renderer: works everywhere, slowly.
pub const SOFTWARE: &str = "lvp";

/// Sockets of the renderers outside the container, as Android sees them.
const SOCKETS: &str = "/run/favor-host/gpu";

/// A video card Android can draw with.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Card {
    /// `vvvv:dddd`, as in the settings of the system.
    pub id: String,
    /// `vulkan.<driver>.so` of the image.
    pub driver: &'static str,
    /// The node to draw through.
    pub node: Option<PathBuf>,
    /// Its driver exists only outside Android (NVIDIA): Vulkan goes there through a socket, to
    /// a renderer with this driver file (`renderer.rs`).
    pub outside: Option<PathBuf>,
}

impl Card {
    /// "driver@place", as our Vulkan loader in Android understands it.
    pub fn prop(&self) -> String {
        match &self.node {
            _ if self.outside.is_some() => format!("{}@{SOCKETS}/{}", self.driver, self.socket_name()),
            Some(n) if n.starts_with("/dev/dri") => format!("{}@{}", self.driver, n.file_name().unwrap_or_default().to_string_lossy()),
            _ => self.driver.to_string(),
        }
    }

    pub fn socket_name(&self) -> String {
        self.id.replace(':', "-")
    }
}

/// Everything Android may draw with in this start.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Cards(pub Vec<Card>);

impl Cards {
    /// The card of Android itself: the one that shows the desktop, if Android has a driver for it.
    pub fn system(&self) -> Option<&Card> {
        self.0.first()
    }

    pub fn system_driver(&self) -> &'static str {
        self.system().map_or(SOFTWARE, |c| c.driver)
    }

    pub fn by_id(&self, id: &str) -> Option<&Card> {
        self.0.iter().find(|c| c.id.eq_ignore_ascii_case(id))
    }
}

/// The card for a program: for this launch, its own (Settings → Graphics), the one for all Android
/// programs (Settings → Android), the one for everything. `None`: the card of Android itself.
pub fn choose<'a>(
    cards: &'a Cards,
    launch: Option<&str>,
    graphics: &favor_config::gpu::Graphics,
    package: &str,
    for_android: &str,
) -> Option<&'a Card> {
    let entry = format!("{}{package}", crate::apk::DESKTOP_PREFIX);
    for c in [launch, graphics.app_choice(&[&entry, package]), Some(for_android), Some(&graphics.default_gpu)].into_iter().flatten() {
        if c.eq_ignore_ascii_case("auto") {
            return None;
        }
        // One that is gone, or that Android has no driver for, gives way to the next rule.
        if let Some(card) = cards.by_id(c.trim()) {
            return Some(card);
        }
    }
    None
}

/// The driver in the image for a card of this kernel driver and PCI device number.
fn driver_for(kernel: &str, device: &str) -> Option<&'static str> {
    let device = device.trim().trim_start_matches("0x").to_ascii_lowercase();
    let listed = |ids: &str| ids.split(' ').any(|i| i == device);
    match kernel {
        "xe" => Some("intel"),
        "i915" if listed(INTEL_NONE) => None,
        "i915" if listed(INTEL_OLD) => Some("intel_hasvk"),
        "i915" => Some("intel"),
        "amdgpu" => Some("radeon"),
        "msm" | "msm_dpu" | "msm_mdss" | "adreno" => Some("freedreno"),
        _ => None,
    }
}

/// Whether the virtual machine passes Vulkan through (the "venus" protocol), not just a picture.
fn has_venus(node: &Path) -> bool {
    #[repr(C)]
    struct GetParam {
        param: u64,
        value: u64,
    }
    const SUPPORTED_CAPSETS: u64 = 7;
    const VENUS: i32 = 1 << 4;
    // DRM_IOWR(DRM_COMMAND_BASE + DRM_VIRTGPU_GETPARAM, struct drm_virtgpu_getparam)
    const GETPARAM: u64 = 0xc010_6443;
    let Ok(f) = fs::OpenOptions::new().read(true).write(true).open(node) else { return false };
    let mut out: i32 = 0;
    let mut arg = GetParam { param: SUPPORTED_CAPSETS, value: std::ptr::addr_of_mut!(out) as u64 };
    // SAFETY: the kernel writes one i32 to `out`, which outlives the call.
    let r = unsafe { libc::ioctl(f.as_raw_fd(), GETPARAM as _, std::ptr::addr_of_mut!(arg)) };
    r == 0 && out & VENUS != 0
}

/// Lists the cards. The one the PC started with comes first: it is the one that shows the desktop.
/// `outside`: whether this kernel driver's cards can draw through a renderer outside the container.
pub fn list(allowed: bool, image_has: impl Fn(&str) -> bool, outside: impl Fn(&str) -> Option<PathBuf>) -> Cards {
    if !allowed {
        return Cards::default();
    }
    list_in(Path::new("/sys/class/drm"), Path::new("/dev"), image_has, has_venus, outside)
}

fn list_in(
    sys: &Path,
    dev: &Path,
    image_has: impl Fn(&str) -> bool,
    venus: impl Fn(&Path) -> bool,
    outside: impl Fn(&str) -> Option<PathBuf>,
) -> Cards {
    let mut found: Vec<((bool, bool, String), Card)> = Vec::new();
    for e in fs::read_dir(sys).into_iter().flatten().flatten() {
        let name = e.file_name().to_string_lossy().into_owned();
        if !name.starts_with("renderD") {
            continue;
        }
        let device = e.path().join("device");
        let Some(kernel) = fs::read_link(device.join("driver")).ok().and_then(|l| Some(l.file_name()?.to_string_lossy().into_owned())) else {
            continue;
        };
        let read = |f: &str| fs::read_to_string(device.join(f)).unwrap_or_default().trim().trim_start_matches("0x").to_ascii_lowercase();
        let node = dev.join("dri").join(&name);
        let own = if kernel.starts_with("virtio") { venus(&node).then_some("virtio") } else { driver_for(&kernel, &read("device")) };
        let (driver, outside) = match own.filter(|d| image_has(d)) {
            Some(d) => (d, None),
            None => match outside(&kernel).filter(|_| image_has("virtio")) {
                Some(icd) => ("virtio", Some(icd)),
                None => continue,
            },
        };
        let order = (outside.is_some(), read("boot_vga") != "1", name);
        let id = format!("{}:{}", read("vendor"), read("device"));
        let node = outside.is_none().then_some(node);
        found.push((order, Card { id, driver, node, outside }));
    }
    found.sort_by(|a, b| a.0.cmp(&b.0));
    let mut cards: Vec<Card> = found.into_iter().map(|(_, c)| c).collect();
    // Tablets with the vendor's kernel: Adreno without DRM.
    let kgsl = dev.join("kgsl-3d0");
    if cards.is_empty() && kgsl.exists() && image_has("freedreno") {
        cards.push(Card { id: "kgsl".into(), driver: "freedreno", node: Some(kgsl), outside: None });
    }
    Cards(cards)
}

/// The uid of a program, by the text of Android's `packages.list`.
pub fn uid_in(list: &str, package: &str) -> Option<u32> {
    list.lines().find_map(|l| {
        let mut w = l.split_whitespace();
        (w.next()? == package).then(|| w.next()?.parse().ok()).flatten()
    })
}

/// The card a program draws with. "Automatic" is the same as for programs of the desktop: games go
/// to the most powerful card (`strong`), the others stay on that of Android itself.
fn card_of<'a>(
    cards: &'a Cards,
    strong: Option<&'a Card>,
    launch: Option<&str>,
    graphics: &favor_config::gpu::Graphics,
    package: &str,
    cfg: &crate::config::UserAndroidConfig,
) -> Option<&'a Card> {
    choose(cards, launch, graphics, package, &cfg.card)
        .or_else(|| strong.filter(|_| cfg.apps.get(package).is_some_and(|a| a.game)))
        .or_else(|| cards.system())
}

fn strongest(cards: &Cards) -> Option<&Card> {
    if cards.0.len() < 2 {
        return None;
    }
    cards.by_id(&favor_config::gpu::best(&favor_config::gpu::list())?.id())
}

/// Properties with the card of all programs and of every one that has another.
fn program_props(
    cards: &Cards,
    strong: Option<&Card>,
    graphics: &favor_config::gpu::Graphics,
    cfg: &crate::config::UserAndroidConfig,
    packages: &str,
) -> Vec<(String, String)> {
    let Some(system) = cards.system() else { return vec![] };
    let all = choose(cards, None, graphics, "", &cfg.card).unwrap_or(system);
    let mut out = vec![("favor.gpu.programs".to_string(), all.id.clone())];
    let own = graphics.apps.keys().filter_map(|k| k.strip_suffix(".desktop").unwrap_or(k).strip_prefix(crate::apk::DESKTOP_PREFIX));
    let games = cfg.apps.iter().filter(|(_, a)| a.game).map(|(p, _)| p.as_str());
    let programs: std::collections::BTreeSet<&str> = own.chain(games).collect();
    for package in programs {
        if let (Some(uid), Some(card)) = (uid_in(packages, package), card_of(cards, strong, None, graphics, package, cfg)) {
            out.push((format!("favor.gpu.u{uid}"), card.id.clone()));
        }
    }
    out
}

pub fn packages(paths: &crate::config::UserPaths) -> String {
    fs::read_to_string(paths.data_dir.join("system/packages.list")).unwrap_or_default()
}

/// The properties for the start of Android.
pub fn props(paths: &crate::config::UserPaths, cards: &Cards, graphics: &favor_config::gpu::Graphics, cfg: &crate::config::UserAndroidConfig) -> Vec<String> {
    let Some(system) = cards.system() else { return vec![] };
    let mut out = vec![format!("ro.favor.gpu.system={}", system.prop())];
    for (key, id) in program_props(cards, strongest(cards), graphics, cfg, &packages(paths)) {
        out.extend(cards.by_id(&id).map(|c| format!("{key}={}", c.prop())));
    }
    out
}

/// The cards of the Android that runs, by their numbers alone.
fn running(rt: &crate::state::RuntimeState) -> Cards {
    Cards(rt.cards.iter().map(|c| Card { id: c.id.clone(), driver: "", node: None, outside: None }).collect())
}

/// The card for Android programs was changed in Settings: programs that start from now on use it.
pub fn refresh(paths: &crate::config::UserPaths) {
    let rt = crate::state::RuntimeState::load(paths);
    let Some(pid) = rt.init_pid.filter(|_| rt.cards.len() > 1) else { return };
    let cards = running(&rt);
    let cfg = crate::config::UserAndroidConfig::load(&paths.user_config);
    let graphics = favor_config::Settings::load(&favor_config::favor_root()).graphics;
    for (key, id) in program_props(&cards, strongest(&cards), &graphics, &cfg, &packages(paths)) {
        let Some(card) = rt.cards.iter().find(|c| c.id == id) else { continue };
        if let Err(e) = crate::container::exec_in_container_pid(pid, &["/system/bin/setprop", &key, &card.prop]) {
            eprintln!("[favor-droid] {key}: {e}");
        }
    }
}

/// Puts a program on its card before it starts. One that already runs keeps its card, unless the
/// card was picked for this very launch: then it starts anew.
pub fn before_start(paths: &crate::config::UserPaths, package: &str, launch: Option<&str>) {
    let rt = crate::state::RuntimeState::load(paths);
    let Some(pid) = rt.init_pid.filter(|_| rt.cards.len() > 1) else { return };
    let Some(uid) = uid_in(&packages(paths), package).filter(|u| *u >= 10_000) else { return };
    let cfg = crate::config::UserAndroidConfig::load(&paths.user_config);
    let cards = running(&rt);
    let graphics = favor_config::Settings::load(&favor_config::favor_root()).graphics;
    let Some(card) = card_of(&cards, strongest(&cards), launch, &graphics, package, &cfg) else { return };
    let Some(prop) = rt.cards.iter().find(|c| c.id == card.id).map(|c| c.prop.clone()) else { return };
    let key = format!("favor.gpu.u{uid}");
    let run = |args: &[&str]| crate::container::exec_in_container_pid(pid, args);
    let now = run(&["/system/bin/getprop", &key]).unwrap_or_default();
    if now.trim() == prop {
        return;
    }
    if launch.is_some() {
        let _ = run(&["/system/bin/am", "force-stop", package]);
    }
    if let Err(e) = run(&["/system/bin/setprop", &key, &prop]) {
        eprintln!("[favor-droid] {package}: the card was not set: {e}");
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::os::unix::fs::symlink;

    fn card(root: &Path, n: u32, kernel: &str, id: &str, boot: &str) {
        let dev = root.join(format!("pci{n}"));
        fs::create_dir_all(&dev).unwrap();
        fs::create_dir_all(root.join("drivers").join(kernel)).unwrap();
        symlink(root.join("drivers").join(kernel), dev.join("driver")).unwrap();
        fs::write(dev.join("device"), id).unwrap();
        fs::write(dev.join("vendor"), if kernel == "nvidia" { "0x10de\n" } else { "0x8086\n" }).unwrap();
        fs::write(dev.join("boot_vga"), boot).unwrap();
        let r = root.join("drm").join(format!("renderD{}", 128 + n));
        fs::create_dir_all(&r).unwrap();
        symlink(&dev, r.join("device")).unwrap();
    }

    fn listed(cards: &[(&str, &str, &str)], outside: bool) -> Cards {
        let t = std::env::temp_dir().join(format!("favor-gpu-{}-{:?}", std::process::id(), std::thread::current().id()));
        let _ = fs::remove_dir_all(&t);
        fs::create_dir_all(t.join("drm")).unwrap();
        for (n, (k, id, boot)) in cards.iter().enumerate() {
            card(&t, n as u32, k, id, boot);
        }
        let g = list_in(&t.join("drm"), Path::new("/dev"), |_| true, |_| false, |k| (outside && k == "nvidia").then(|| PathBuf::from("/nvidia.json")));
        let _ = fs::remove_dir_all(&t);
        g
    }

    #[test]
    fn a_card_without_an_android_driver_gives_way_to_one_with_it() {
        let g = listed(&[("nvidia", "0x2204\n", "1\n"), ("i915", "0x4680\n", "0\n")], false);
        assert_eq!(g.system_driver(), "intel");
        assert_eq!(g.0.len(), 1);
        assert_eq!(g.0[0].prop(), "intel@renderD129");
        assert_eq!(listed(&[("nvidia", "0x2204\n", "1\n")], false).system_driver(), SOFTWARE);
        assert_eq!(listed(&[("virtio-pci", "0x1050\n", "1\n")], true).system_driver(), SOFTWARE);
    }

    #[test]
    fn a_card_with_a_renderer_outside_comes_after_the_others() {
        let g = listed(&[("nvidia", "0x2204\n", "1\n"), ("i915", "0x4680\n", "0\n")], true);
        assert_eq!(g.system_driver(), "intel");
        assert_eq!(g.0[1].prop(), "virtio@/run/favor-host/gpu/10de-2204");
        assert_eq!(listed(&[("nvidia", "0x2204\n", "1\n")], true).system_driver(), "virtio");
    }

    #[test]
    fn the_choice_goes_from_the_launch_to_the_whole_system() {
        let cards = listed(&[("nvidia", "0x2204\n", "0\n"), ("i915", "0x4680\n", "1\n")], true);
        let mut g = favor_config::gpu::Graphics::default();
        let id = |g: &favor_config::gpu::Graphics, launch: Option<&str>, android: &str| choose(&cards, launch, g, "org.game", android).map(|c| c.id.clone());
        assert_eq!(id(&g, None, ""), None);
        g.default_gpu = "10de:2204".into();
        assert_eq!(id(&g, None, "").as_deref(), Some("10de:2204"));
        assert_eq!(id(&g, None, "8086:4680").as_deref(), Some("8086:4680"));
        g.set_app("favordroid-org.game.desktop", "10de:2204");
        assert_eq!(id(&g, None, "8086:4680").as_deref(), Some("10de:2204"));
        assert_eq!(id(&g, Some("auto"), "8086:4680"), None);
        assert_eq!(id(&g, Some("1002:73bf"), "").as_deref(), Some("10de:2204"));
    }

    #[test]
    fn games_go_to_the_strongest_card_unless_told_otherwise() {
        let cards = listed(&[("nvidia", "0x2204\n", "0\n"), ("i915", "0x4680\n", "1\n")], true);
        let strong = cards.by_id("10de:2204");
        let mut g = favor_config::gpu::Graphics::default();
        let mut cfg = crate::config::UserAndroidConfig::default();
        cfg.apps.entry("org.game".into()).or_default().game = true;
        cfg.apps.entry("org.notes".into()).or_default();
        let list = "org.game 10121 0 /data x\norg.notes 10122 0 /data x\n";
        let id = |cfg: &crate::config::UserAndroidConfig, g: &favor_config::gpu::Graphics, p: &str| card_of(&cards, strong, None, g, p, cfg).map(|c| c.id.clone()).unwrap();
        assert_eq!(id(&cfg, &g, "org.game"), "10de:2204");
        assert_eq!(id(&cfg, &g, "org.notes"), "8086:4680");
        let pair = |k: &str, v: &str| (k.to_string(), v.to_string());
        assert_eq!(
            program_props(&cards, strong, &g, &cfg, list),
            [pair("favor.gpu.programs", "8086:4680"), pair("favor.gpu.u10121", "10de:2204")]
        );
        g.set_app("favordroid-org.game.desktop", "8086:4680");
        assert_eq!(id(&cfg, &g, "org.game"), "8086:4680");
        g.set_app("favordroid-org.game.desktop", "auto");
        assert_eq!(id(&cfg, &g, "org.game"), "10de:2204");
        g.set_app("favordroid-org.game.desktop", "");
        cfg.card = "8086:4680".into();
        assert_eq!(id(&cfg, &g, "org.game"), "8086:4680");
        cfg.card = "10de:2204".into();
        assert_eq!(id(&cfg, &g, "org.notes"), "10de:2204");
        assert_eq!(program_props(&cards, strong, &g, &cfg, list)[0], pair("favor.gpu.programs", "10de:2204"));
    }

    #[test]
    fn numbers_of_programs() {
        let list = "org.game.two 10120 0 /data/user/0/org.game.two default:targetSdkVersion=34 none 0 1 1 @null\norg.game 10121 0 /data x\n";
        assert_eq!(uid_in(list, "org.game"), Some(10121));
        assert_eq!(uid_in(list, "org"), None);
    }

    #[test]
    fn the_desktop_card_comes_first() {
        assert_eq!(listed(&[("i915", "0x4680", "0"), ("amdgpu", "0x73bf", "1")], false).system_driver(), "radeon");
        assert_eq!(listed(&[("i915", "0x4680", "1"), ("amdgpu", "0x73bf", "0")], false).system_driver(), "intel");
    }

    #[test]
    fn old_intel_cards() {
        assert_eq!(driver_for("i915", "0x0412\n"), Some("intel_hasvk"));
        assert_eq!(driver_for("i915", "0x1616\n"), Some("intel_hasvk"));
        assert_eq!(driver_for("i915", "0x0102\n"), None);
        assert_eq!(driver_for("i915", "0x3E92\n"), Some("intel"));
    }
}
