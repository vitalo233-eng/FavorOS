//! Settings → Graphics: the graphics cards of the computer, the default one and the programs
//! that have a card of their own. The choice is applied when a program starts (`favor_config::gpu`).

use crate::{installed, GpuAppItem, GpuItem, SettingsWindow};
use favor_config::gpu::{self, Gpu};
use favor_config::Settings;
use slint::{ComponentHandle, Image, ModelRc, SharedString, VecModel};
use std::cell::RefCell;
use std::path::{Path, PathBuf};
use std::rc::Rc;

const PAGE: i32 = 24;

thread_local! {
    /// Cards as listed on the page: choice `i + 1` is `GPUS[i]`, choice 0 is "automatic".
    static GPUS: RefCell<Vec<Gpu>> = const { RefCell::new(Vec::new()) };
    /// Programs of the menu, and the ones the search box shows now (indexes into the first).
    static MENU: RefCell<Vec<installed::Entry>> = const { RefCell::new(Vec::new()) };
    static FOUND: RefCell<Vec<usize>> = const { RefCell::new(Vec::new()) };
    /// The shell's card when Settings opened: a different choice waits for a new session.
    static SHELL_AT_START: RefCell<String> = const { RefCell::new(String::new()) };
    static ASKED: std::cell::Cell<bool> = const { std::cell::Cell::new(false) };
    /// The settings of the window, for results that come back from a worker thread.
    static SETTINGS: RefCell<Option<Rc<RefCell<Settings>>>> = const { RefCell::new(None) };
}

fn choice_index(gpus: &[Gpu], choice: &str) -> i32 {
    if choice.is_empty() || choice.eq_ignore_ascii_case("auto") {
        return 0;
    }
    gpus.iter().position(|g| g.id().eq_ignore_ascii_case(choice)).map(|i| i as i32 + 1).unwrap_or(-1)
}

fn choice_id(gpus: &[Gpu], idx: i32) -> String {
    match usize::try_from(idx).ok().filter(|i| *i > 0).and_then(|i| gpus.get(i - 1)) {
        Some(g) => g.id(),
        None => "auto".to_string(),
    }
}

/// `vvvv:dddd` of a card of the page.
pub fn id_of(i: i32) -> Option<String> {
    GPUS.with(|g| g.borrow().get(usize::try_from(i).ok()?).map(Gpu::id))
}

fn memory_label(bytes: u64) -> String {
    let gb = bytes as f64 / f64::from(1u32 << 30);
    if gb >= 10.0 { format!("{gb:.0} GB") } else { format!("{gb:.1} GB").replace(".0 ", " ") }
}

/// The key of a program in `graphics.apps` → what the row shows.
fn app_row(ui: &SettingsWindow, key: &str, choice: &str, gpus: &[Gpu], menu: &[installed::Entry]) -> GpuAppItem {
    let norm = |k: &str| k.strip_suffix(".desktop").unwrap_or(k).to_ascii_lowercase();
    if let Some(e) = menu.iter().find(|e| norm(&e.id) == norm(key)) {
        let detail = match e.source {
            installed::Source::Windows => ui.get_tr_gpu_windows_program().to_string(),
            _ => String::new(),
        };
        return GpuAppItem {
            name: e.name.as_str().into(),
            detail: detail.into(),
            icon: installed::find_icon(&e.icon).and_then(|p| installed::load_icon(&p)).unwrap_or_default(),
            current: choice_index(gpus, choice),
        };
    }
    // A menu entry that is gone (the program was removed): the row stays, to be removed by hand.
    if !key.contains('/') {
        return GpuAppItem {
            name: key.strip_suffix(".desktop").unwrap_or(key).into(),
            detail: SharedString::new(),
            icon: Image::default(),
            current: choice_index(gpus, choice),
        };
    }
    // A program file added from its menu in Files.
    let path = Path::new(key);
    let name = path.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_else(|| key.to_string());
    // Windows programs carry their icon inside.
    let icon = favor_fileops::icons::extract_pe_best_png(path)
        .and_then(|png| image::load_from_memory(&png).ok())
        .map(|img| {
            let px = img.thumbnail(96, 96).to_rgba8();
            Image::from_rgba8(slint::SharedPixelBuffer::<slint::Rgba8Pixel>::clone_from_slice(px.as_raw(), px.width(), px.height()))
        })
        .unwrap_or_default();
    let folder = path.parent().map(|p| p.to_string_lossy().into_owned()).unwrap_or_default();
    GpuAppItem {
        name: name.into(),
        detail: if folder.is_empty() { ui.get_tr_gpu_program_file() } else { folder.into() },
        icon,
        current: choice_index(gpus, choice),
    }
}

fn push(ui: &SettingsWindow, s: &Settings) {
    GPUS.with(|g| {
        let gpus = g.borrow();
        let default = gpu::resolve(&s.graphics, None, &[], &gpus).map(Gpu::id);
        let best = gpu::best(&gpus).map(Gpu::id);
        let cards: Vec<GpuItem> = gpus
            .iter()
            .map(|g| {
                let kind = if g.is_discrete() { ui.get_tr_gpu_discrete() } else { ui.get_tr_gpu_integrated() };
                let detail = if g.vram > 0 { format!("{kind} · {}", memory_label(g.vram)) } else { kind.to_string() };
                GpuItem {
                    name: g.name.as_str().into(),
                    detail: detail.into(),
                    discrete: g.is_discrete(),
                    drives_display: g.drives_display,
                    in_use: gpus.len() > 1 && default.as_deref() == Some(g.id().as_str()),
                    for_games: gpus.len() > 1 && default.is_none() && best.as_deref() == Some(g.id().as_str()),
                }
            })
            .collect();
        ui.set_gfx_gpus(ModelRc::new(VecModel::from(cards)));
        ui.set_gfx_default_idx(choice_index(&gpus, &s.graphics.default_gpu).max(0));
        ui.set_gfx_shell_idx(choice_index(&gpus, &s.graphics.shell_gpu).max(0));
        ui.set_gfx_shell_restart(SHELL_AT_START.with(|c| *c.borrow() != s.graphics.shell_gpu));
        MENU.with(|m| {
            let menu = m.borrow();
            let rows: Vec<GpuAppItem> = s.graphics.apps.iter().map(|(k, v)| app_row(ui, k, v, &gpus, &menu)).collect();
            ui.set_gfx_apps(ModelRc::new(VecModel::from(rows)));
        });
    });
}

/// Memory of NVIDIA cards (MiB by PCI address), asked from the driver's own tool: sysfs does not
/// tell it. Takes a moment, so it runs off the UI thread.
fn nvidia_memory() -> Vec<(u16, u64)> {
    let Ok(out) = std::process::Command::new("nvidia-smi")
        .args(["--query-gpu=pci.device_id,memory.total", "--format=csv,noheader,nounits"])
        .stdin(std::process::Stdio::null())
        .stderr(std::process::Stdio::null())
        .output()
    else {
        return vec![];
    };
    parse_nvidia_memory(&String::from_utf8_lossy(&out.stdout))
}

/// Lines like `0x220310DE, 24564` → (device id, bytes).
fn parse_nvidia_memory(text: &str) -> Vec<(u16, u64)> {
    text.lines()
        .filter_map(|l| {
            let (id, mib) = l.split_once(',')?;
            let id = u32::from_str_radix(id.trim().trim_start_matches("0x"), 16).ok()?;
            let mib: u64 = mib.trim().parse().ok()?;
            Some(((id >> 16) as u16, mib << 20))
        })
        .collect()
}

fn set_choices(ui: &SettingsWindow) {
    let first = ui.get_gfx_choices_auto();
    GPUS.with(|g| {
        let mut v: Vec<SharedString> = vec![first];
        v.extend(g.borrow().iter().map(|g| SharedString::from(g.name.as_str())));
        ui.set_gfx_choices(ModelRc::new(VecModel::from(v)));
    });
}

fn search(ui: &SettingsWindow, s: &Settings, query: &str) {
    let q = query.trim().to_lowercase();
    MENU.with(|m| {
        let menu = m.borrow();
        let taken = |e: &installed::Entry| s.graphics.app_choice(&[e.id.as_str()]).is_some();
        let hits: Vec<usize> = menu
            .iter()
            .enumerate()
            .filter(|(_, e)| !taken(e) && (q.is_empty() || e.name.to_lowercase().contains(&q)))
            .map(|(i, _)| i)
            .take(60)
            .collect();
        ui.set_gfx_found(ModelRc::new(VecModel::from(
            hits.iter().map(|&i| SharedString::from(menu[i].name.as_str())).collect::<Vec<_>>(),
        )));
        FOUND.with(|f| *f.borrow_mut() = hits);
    });
}

fn save(s: &Settings, root: &Path) {
    if let Err(e) = s.save(root) {
        eprintln!("favor-settings: cannot save settings: {e}");
    }
}

/// The card new entries of the list start with: the most powerful one.
fn best_id() -> String {
    GPUS.with(|g| gpu::best(&g.borrow()).map(Gpu::id).unwrap_or_else(|| "auto".into()))
}

/// The cards and the programs are read when the page is opened.
pub fn shown(ui: &SettingsWindow, page: i32) {
    if page != PAGE || ASKED.with(|a| a.replace(true)) {
        return;
    }
    let lang = favor_ui::language_code(ui.get_language());
    let weak = ui.as_weak();
    std::thread::spawn(move || {
        let (mut gpus, menu) = (gpu::list(), installed::scan(lang));
        let tell = |gpus: Vec<Gpu>, menu: Vec<installed::Entry>| {
            let _ = weak.upgrade_in_event_loop(move |ui| {
                GPUS.with(|g| *g.borrow_mut() = gpus);
                MENU.with(|m| *m.borrow_mut() = menu);
                set_choices(&ui);
                if let Some(st) = SETTINGS.with(|s| s.borrow().clone()) {
                    push(&ui, &st.borrow());
                    search(&ui, &st.borrow(), "");
                }
            });
        };
        tell(gpus.clone(), menu.clone());
        if gpus.iter().any(|g| g.driver == "nvidia" && g.vram == 0) {
            let mem = nvidia_memory();
            for g in gpus.iter_mut().filter(|g| g.driver == "nvidia") {
                if let Some((_, bytes)) = mem.iter().find(|(dev, _)| *dev == g.device) {
                    g.vram = *bytes;
                }
            }
            tell(gpus, menu);
        }
    });
}

pub fn wire(ui: &SettingsWindow, settings: Rc<RefCell<Settings>>, root: PathBuf, args: &[String]) {
    // `favor-settings --gpu-app <program file>` (Files → Run on graphics card → Always…): the
    // program joins the list and the page opens on it.
    if let Some(path) = args.iter().position(|a| a == "--gpu-app").and_then(|i| args.get(i + 1)) {
        GPUS.with(|g| *g.borrow_mut() = gpu::list());
        let mut s = settings.borrow_mut();
        if s.graphics.app_choice(&[path.as_str()]).is_none() {
            s.graphics.set_app(path, &best_id());
            save(&s, &root);
        }
        ui.set_section(PAGE);
    }
    SHELL_AT_START.with(|c| *c.borrow_mut() = settings.borrow().graphics.shell_gpu.clone());
    ui.on_gfx_restart_session(|| {
        let _ = std::process::Command::new("favor-ctl").arg("restart-session").spawn();
    });
    SETTINGS.with(|s| *s.borrow_mut() = Some(settings.clone()));
    {
        let (weak, st, root) = (ui.as_weak(), settings.clone(), root.clone());
        ui.on_gfx_shell_selected(move |idx| {
            let Some(ui) = weak.upgrade() else { return };
            let mut s = st.borrow_mut();
            let id = GPUS.with(|g| choice_id(&g.borrow(), idx));
            s.graphics.shell_gpu = if id == "auto" { String::new() } else { id };
            save(&s, &root);
            push(&ui, &s);
        });
    }

    {
        let (weak, st, root) = (ui.as_weak(), settings.clone(), root.clone());
        ui.on_gfx_default_selected(move |idx| {
            let Some(ui) = weak.upgrade() else { return };
            let mut s = st.borrow_mut();
            let id = GPUS.with(|g| choice_id(&g.borrow(), idx));
            s.graphics.default_gpu = if id == "auto" { String::new() } else { id };
            save(&s, &root);
            push(&ui, &s);
        });
    }
    {
        let (weak, st, root) = (ui.as_weak(), settings.clone(), root.clone());
        ui.on_gfx_app_set(move |row, idx| {
            let Some(ui) = weak.upgrade() else { return };
            let mut s = st.borrow_mut();
            let Some(key) = usize::try_from(row).ok().and_then(|i| s.graphics.apps.keys().nth(i).cloned()) else { return };
            let id = GPUS.with(|g| choice_id(&g.borrow(), idx));
            s.graphics.set_app(&key, &id);
            save(&s, &root);
            push(&ui, &s);
        });
    }
    {
        let (weak, st, root) = (ui.as_weak(), settings.clone(), root.clone());
        ui.on_gfx_app_remove(move |row| {
            let Some(ui) = weak.upgrade() else { return };
            let mut s = st.borrow_mut();
            let Some(key) = usize::try_from(row).ok().and_then(|i| s.graphics.apps.keys().nth(i).cloned()) else { return };
            s.graphics.set_app(&key, "");
            save(&s, &root);
            push(&ui, &s);
            search(&ui, &s, "");
        });
    }
    {
        let (weak, st) = (ui.as_weak(), settings.clone());
        ui.on_gfx_app_query(move |q| {
            if let Some(ui) = weak.upgrade() {
                search(&ui, &st.borrow(), q.as_str());
            }
        });
    }
    {
        let (weak, st, root) = (ui.as_weak(), settings.clone(), root.clone());
        ui.on_gfx_app_picked(move |i| {
            let Some(ui) = weak.upgrade() else { return };
            let Some(id) = usize::try_from(i)
                .ok()
                .and_then(|i| FOUND.with(|f| f.borrow().get(i).copied()))
                .and_then(|m| MENU.with(|menu| menu.borrow().get(m).map(|e| e.id.clone())))
            else {
                return;
            };
            let mut s = st.borrow_mut();
            s.graphics.set_app(&id, &best_id());
            save(&s, &root);
            push(&ui, &s);
            search(&ui, &s, "");
        });
    }
}

/// Screenshots: the cards of this computer when it has two, else a typical pair, and two programs.
pub fn demo_data(ui: &SettingsWindow) {
    let mut gpus = gpu::list();
    if gpus.len() < 2 {
        gpus = vec![
            Gpu { vendor: 0x10de, device: 0x2203, driver: "nvidia".into(), name: "NVIDIA GeForce RTX 3090 Ti".into(), drives_display: false, vram: 24 << 30 },
            Gpu { vendor: 0x8086, device: 0xa780, driver: "i915".into(), name: "Intel UHD Graphics 770".into(), drives_display: true, vram: 0 },
        ];
    }
    let mem = nvidia_memory();
    for g in gpus.iter_mut().filter(|g| g.driver == "nvidia" && g.vram == 0) {
        if let Some((_, bytes)) = mem.iter().find(|(dev, _)| *dev == g.device) {
            g.vram = *bytes;
        }
    }
    let mut s = Settings::default();
    s.graphics.set_app("blender.desktop", &gpus[0].id());
    s.graphics.set_app("/home/alex/Games/Racer/racer.exe", "auto");
    GPUS.with(|g| *g.borrow_mut() = gpus);
    set_choices(ui);
    push(ui, &s);
}

#[cfg(test)]
mod tests {
    use super::*;

    fn card(vendor: u16, device: u16) -> Gpu {
        Gpu { vendor, device, driver: "x".into(), name: "n".into(), drives_display: false, vram: 0 }
    }

    #[test]
    fn choices_map_both_ways() {
        let gpus = vec![card(0x10de, 0x2203), card(0x8086, 0xa780)];
        assert_eq!(choice_index(&gpus, ""), 0);
        assert_eq!(choice_index(&gpus, "auto"), 0);
        assert_eq!(choice_index(&gpus, "8086:A780"), 2);
        assert_eq!(choice_index(&gpus, "1002:73df"), -1);
        assert_eq!(choice_id(&gpus, 0), "auto");
        assert_eq!(choice_id(&gpus, 1), "10de:2203");
        assert_eq!(choice_id(&gpus, 9), "auto");
    }

    #[test]
    fn nvidia_tool_output() {
        assert_eq!(parse_nvidia_memory("0x220310DE, 24564\n"), vec![(0x2203, 24564 << 20)]);
        assert!(parse_nvidia_memory("No devices were found\n").is_empty());
        assert_eq!(memory_label(24564 << 20), "24 GB");
    }

    #[test]
    fn memory_is_short() {
        assert_eq!(memory_label(24 << 30), "24 GB");
        assert_eq!(memory_label(8 << 30), "8 GB");
        assert_eq!(memory_label(6 * (1 << 30) + (1 << 29)), "6.5 GB");
    }
}
