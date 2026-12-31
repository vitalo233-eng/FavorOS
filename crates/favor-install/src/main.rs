//! FavorOS graphical installer. `--demo` shows sample disks and simulates the installation;
//! `--screenshots <dir>` renders every step off-screen. `--oobe`: the first start of a ready-made
//! system (`setup.rs`).

use slint::{ComponentHandle, ModelRc, SharedString, VecModel};
use std::cell::RefCell;
use std::rc::Rc;
use favor_install::manual::{ManualLayout, Role, Row};
use favor_install::raid::{assess_storage, InstallPlan, RaidLevel};
use favor_install::storage::{format_capacity, preview_demo_disks, probe_physical_disks, PhysicalDisk};
use favor_install::{auth, install};

slint::include_modules!();

mod setup;

const LEVELS: [(RaidLevel, &str); 5] = [
    (RaidLevel::Single, "single"),
    (RaidLevel::Raid0, "raid0"),
    (RaidLevel::Raid1, "raid1"),
    (RaidLevel::Raid5, "raid5"),
    (RaidLevel::Raid10, "raid10"),
];

struct State {
    disks: Vec<PhysicalDisk>,
    selected: Vec<bool>,
    raid: usize,
    /// «RAID-массив» mode: disks are check boxes and a level is chosen.
    raid_mode: bool,
    manual: Option<ManualLayout>,
    demo: bool,
}

/// A touch screen and no keyboard: names the computer a tablet and offers the on-screen keyboard.
fn is_tablet_board() -> bool {
    favor_config::board::is_tb323fu() || favor_config::board::touch_without_keyboard()
}

fn set_touch(ui: &Installer, on: bool) {
    let theme = ui.global::<Theme>();
    theme.set_touch(on);
    theme.set_finger(if on { 1.0 } else { 0.0 });
}

impl State {
    fn chosen(&self) -> Vec<PhysicalDisk> {
        self.disks.iter().zip(&self.selected).filter(|(_, s)| **s).map(|(d, _)| d.clone()).collect()
    }
}

fn disk_items(st: &State) -> ModelRc<DiskItem> {
    let items: Vec<DiskItem> = st
        .disks
        .iter()
        .zip(&st.selected)
        .map(|(d, sel)| DiskItem {
            title: format!("{} · {}", d.model.trim(), format_capacity(d.size_bytes)).into(),
            detail: format!("{} · {}", d.dev_path, d.bus.badge()).into(),
            selected: *sel,
            usable: !d.is_live_media,
        })
        .collect();
    ModelRc::new(VecModel::from(items))
}

fn part_rows(m: &ManualLayout) -> ModelRc<PartRow> {
    let rows: Vec<PartRow> = m
        .rows()
        .into_iter()
        .map(|r| match r {
            Row::Existing { part, role } => PartRow {
                kind: "existing".into(),
                number: part.number as i32,
                index: 0,
                label: format!("{} {}", favor_install::manual::short_dev(&part.dev), part.label).trim().into(),
                detail: part.fs_label().into(),
                size: format_capacity(part.size_bytes).into(),
                role: match role {
                    Some(Role::Esp) => "esp",
                    Some(Role::System) => "system",
                    None => "",
                }
                .into(),
            },
            Row::Deleted { part } => PartRow {
                kind: "deleted".into(),
                number: part.number as i32,
                index: 0,
                label: favor_install::manual::short_dev(&part.dev).into(),
                detail: part.fs_label().into(),
                size: format_capacity(part.size_bytes).into(),
                role: "".into(),
            },
            Row::New { index, part } => PartRow {
                kind: "new".into(),
                number: 0,
                index: index as i32,
                label: SharedString::new(),
                detail: SharedString::new(),
                size: format_capacity(part.size_bytes).into(),
                role: if part.role == Role::Esp { "esp" } else { "system" }.into(),
            },
            Row::Free { index, gap } => PartRow {
                kind: "free".into(),
                number: 0,
                index: index as i32,
                label: SharedString::new(),
                detail: SharedString::new(),
                size: format_capacity(gap.size_bytes).into(),
                role: "".into(),
            },
        })
        .collect();
    ModelRc::new(VecModel::from(rows))
}

/// Re-evaluates the disk step: list, RAID choices, capacity line and the blocking error.
fn refresh_disks(ui: &Installer, st: &State) {
    ui.set_disks(disk_items(st));
    let chosen = st.chosen();
    let raid_items: Vec<RaidItem> = LEVELS[1..]
        .iter()
        .map(|(lvl, key)| RaidItem { key: (*key).into(), enabled: chosen.len() >= lvl.min_disks(), min_disks: lvl.min_disks() as i32 })
        .collect();
    ui.set_raid_levels(ModelRc::new(VecModel::from(raid_items)));
    ui.set_raid_mode(st.raid_mode);
    ui.set_raid(st.raid as i32 - 1);
    ui.set_chosen_count(chosen.len() as i32);
    if let Some(m) = &st.manual {
        ui.set_parts(part_rows(m));
        ui.set_wipe_all(m.wipe_all);
        ui.set_capacity(SharedString::new());
        ui.set_disk_error(m.validate().err().unwrap_or_default().into());
        return;
    }
    if chosen.is_empty() {
        ui.set_capacity(SharedString::new());
        ui.set_disk_error(slint::format!("{}", tr_choose_disk()));
        return;
    }
    let level = LEVELS[st.raid.min(4)].0;
    let a = assess_storage(&chosen, level);
    ui.set_capacity(if a.valid { format!("C: {}", format_capacity(a.drive_c_bytes)) } else { String::new() }.into());
    ui.set_disk_error(a.validation_error.unwrap_or_default().into());
}

/// Keeps the chosen RAID level possible for the number of ticked disks
/// (RAID 10 → 5 → 1 when disks are unticked; 0 = «single» when fewer than two remain).
fn fit_raid_level(s: &mut State) {
    if !s.raid_mode {
        return;
    }
    let n = s.chosen().len();
    if n < 2 {
        return; // the page shows «tick at least two disks»
    }
    if s.raid == 0 {
        s.raid = 2;
    }
    // Step down 10 → 5 → 1 (never to striping, which loses data on a disk failure).
    while s.raid > 2 && LEVELS[s.raid].0.min_disks() > n {
        s.raid -= 1;
    }
}

fn tr_choose_disk() -> &'static str {
    "—"
}

fn update_note_text() -> String {
    favor_config::tr!(
        "Обновление с установочного носителя: ваши файлы, настройки и программы на диске C: сохранятся.",
        "Update from installation media: your files, settings and programs on drive C: will be kept.",
        "Оновлення з інсталяційного носія: ваші файли, налаштування та програми на диску C: збережуться."
    )
}

fn validate_user(ui: &Installer) {
    let code = if ui.get_user_name().trim().is_empty() {
        1
    } else {
        let (p, r) = (ui.get_password(), ui.get_password2());
        if p != r {
            3
        } else if !p.is_empty() && p.chars().count() < 4 {
            2
        } else {
            0
        }
    };
    ui.set_user_error(code);
}

fn build_plan(ui: &Installer, st: &State) -> InstallPlan {
    let manual = st.manual.clone();
    let disks = match &manual {
        Some(m) => vec![m.disk.clone()],
        None => st.chosen(),
    };
    let level = if manual.is_some() { RaidLevel::Single } else { LEVELS[st.raid.min(4)].0 };
    let assessment = assess_storage(&disks, level);
    let (password_hash, password_plain) = match auth::validate_installer_password(&ui.get_password(), &ui.get_password2()) {
        Ok(Some(pw)) => (auth::hash_password(&pw), pw),
        _ => (String::new(), String::new()),
    };
    let lang = favor_ui::language_code(ui.get_language());
    let tz = ui.get_timezone_id().to_string();
    let mut favor = favor_config::Settings::default();
    favor.locale.language = lang.into();
    favor.locale.timezone = tz.clone();
    favor.locale.auto_timezone = !ui.get_timezone_manual();
    favor.appearance.dark = ui.get_dark();
    favor.appearance.auto_theme = ui.get_auto_theme();
    if is_tablet_board() {
        favor.accessibility.screen_keyboard = true;
    }
    favor.session.live_avatar = ui.get_live_index().clamp(-1, 9);
    favor.session.user_name = ui.get_user_name().trim().to_string();
    favor.session.auto_login = ui.get_auto_login();
    InstallPlan {
        disks,
        raid_level: level,
        assessment,
        user_name: ui.get_user_name().trim().to_string(),
        hostname: { let h = ui.get_hostname().trim().to_string(); if h.is_empty() { "FavorOS-PC".into() } else { h } },
        timezone: tz.into(),
        locale_ru: lang == "ru",
        dark_mode: ui.get_dark(),
        accent_name: "Ocean".into(),
        gaming_profile: true,
        auto_login: ui.get_auto_login(),
        password_hash,
        password_plain,
        favor_toml: favor.to_toml(),
        input_conf: keyboards(lang),
        manual,
        avatar: usize::try_from(ui.get_avatar_index()).ok().and_then(|i| avatar_files().into_iter().nth(i)),
    }
}

/// The language's own layouts (Ubuntu does the same): "us,de" → us + de.
fn keyboards(lang: &str) -> String {
    let mut kb = favor_input::InputConfig::default();
    kb.layouts = favor_config::i18n::language(lang).xkb.split(',').map(str::to_string).collect();
    kb.variants = vec![String::new(); kb.layouts.len()];
    kb.serialize()
}

/// Built-in account pictures (the same set as Settings → Users).
fn avatar_files() -> Vec<std::path::PathBuf> {
    for dir in [
        std::path::PathBuf::from("/usr/share/favoros/avatars"),
        std::path::PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../../assets/avatars"),
    ] {
        let mut v: Vec<std::path::PathBuf> = std::fs::read_dir(&dir)
            .into_iter()
            .flatten()
            .flatten()
            .map(|e| e.path())
            .filter(|p| p.extension().is_some_and(|e| e == "png"))
            .collect();
        if !v.is_empty() {
            v.sort();
            return v;
        }
    }
    vec![]
}

/// Languages whose native or English name contains `query` (case-insensitive).
fn language_items(query: &str) -> ModelRc<LangItem> {
    let q = query.trim().to_lowercase();
    let v: Vec<LangItem> = favor_ui::languages()
        .iter()
        .enumerate()
        .filter(|(_, l)| q.is_empty() || l.native.to_lowercase().contains(&q) || l.english.to_lowercase().contains(&q) || l.code.to_lowercase().starts_with(&q))
        .map(|(i, l)| LangItem { native: l.native.into(), english: l.english.into(), index: i as i32 })
        .collect();
    ModelRc::new(VecModel::from(v))
}

fn summary(plan: &InstallPlan, raid_key: &str, lang: &str) -> Vec<SummaryLine> {
    let line = |kind: i32, text: String, key: &str| SummaryLine { kind, text: text.into(), key: key.into() };
    let mut v = Vec::new();
    let disks: Vec<String> = plan.disks.iter().map(|d| format!("{} ({})", d.dev_path, format_capacity(d.size_bytes))).collect();
    v.push(line(1, disks.join(", "), ""));
    if let Some(m) = &plan.manual {
        for l in m.summary() {
            v.push(line(0, l, ""));
        }
    } else {
        v.push(line(4, format_capacity(plan.assessment.drive_c_bytes), raid_key));
    }
    v.push(line(2, format!("{} · {}", plan.user_name, plan.hostname), ""));
    let zone = favor_ui::zones::Picker::new(lang).label_of(&plan.timezone);
    v.push(line(3, zone, ""));
    v
}

fn main() -> Result<(), Box<dyn std::error::Error>> {
    favor_ui::prefer_software_renderer();
    let args: Vec<String> = std::env::args().collect();
    let demo = args.iter().any(|a| a == "--demo");
    let shots = args.iter().position(|a| a == "--screenshots").map(|i| args.get(i + 1).cloned().unwrap_or_else(|| ".".into()));
    if shots.is_some() {
        shots::install_platform();
    }
    if args.iter().any(|a| a == "--oobe") {
        return setup::run(demo, shots.as_deref().map(std::path::Path::new));
    }
    let demo = demo || !favor_install::storage::is_live_favor_environment();
    let disks = if demo {
        preview_demo_disks()
    } else {
        probe_physical_disks()
    };
    let first_usable = disks.iter().position(|d| !d.is_live_media);
    let selected: Vec<bool> = (0..disks.len()).map(|i| Some(i) == first_usable).collect();
    let state = Rc::new(RefCell::new(State { disks, selected, raid: 0, raid_mode: false, manual: None, demo }));

    let ui = Installer::new()?;
    favor_ui::init_app("favor-install", "en");
    ui.set_languages(favor_ui::language_names());
    ui.set_language(favor_ui::language_index("en"));
    ui.set_language_items(language_items(""));
    ui.on_language_query({
        let weak = ui.as_weak();
        move |q| {
            if let Some(ui) = weak.upgrade() {
                ui.set_language_items(language_items(&q));
            }
        }
    });
    let zones = favor_ui::zones::Picker::new("en");
    ui.set_timezone_label(zones.label_of(&ui.get_timezone_id()).into());
    ui.set_timezone_items(zones.query(""));
    {
        let (weak, z) = (ui.as_weak(), zones.clone());
        ui.on_timezone_query(move |q| {
            if let Some(ui) = weak.upgrade() {
                ui.set_timezone_items(z.query(&q));
            }
        });
        // Start with the zone of the network the computer is on, when it is online.
        if !demo {
            let weak = ui.as_weak();
            std::thread::spawn(move || {
                let Some(zone) = favor_sys::timesync::detect_timezone() else { return };
                let label = favor_ui::zones::Picker::new(favor_config::i18n::lang()).label_of(&zone);
                let _ = slint::invoke_from_event_loop(move || {
                    let Some(ui) = weak.upgrade() else { return };
                    if !ui.get_timezone_manual() {
                        ui.set_timezone_label(label.into());
                        ui.set_timezone_id(zone.into());
                    }
                });
            });
        }
        let (weak, z) = (ui.as_weak(), zones.clone());
        ui.on_timezone_picked(move |row| {
            let (Some(ui), Some(zone)) = (weak.upgrade(), z.picked(row)) else { return };
            ui.set_timezone_id(zone.id.into());
            ui.set_timezone_label(z.label_of(zone.id).into());
        });
    }
    ui.set_hostname(if is_tablet_board() { "FavorOS-Tab" } else { "FavorOS-PC" }.into());
    set_touch(&ui, is_tablet_board());
    ui.set_demo(demo);
    refresh_disks(&ui, &state.borrow());
    validate_user(&ui);
    let pics: Vec<slint::Image> = avatar_files().iter().filter_map(|p| slint::Image::load_from_path(p).ok()).collect();
    ui.set_avatars(ModelRc::new(VecModel::from(pics)));

    ui.set_live(!demo || args.iter().any(|a| a == "--live"));
    ui.on_try_live(|| std::process::exit(3));
    {
        let (weak, z, st) = (ui.as_weak(), zones.clone(), state.clone());
        ui.on_language_changed(move |i| {
            let lang = favor_ui::language_code(i);
            favor_ui::apply_language(lang);
            z.set_lang(lang);
            if let Some(ui) = weak.upgrade() {
                ui.set_timezone_label(z.label_of(&ui.get_timezone_id()).into());
                ui.set_timezone_items(z.query(""));
                // Capacity line, disk errors and partition rows are built in Rust: redo them.
                refresh_disks(&ui, &st.borrow());
                if !ui.get_update_target().is_empty() {
                    ui.set_update_note(update_note_text().into());
                }
            }
        });
    }
    {
        let (weak, st) = (ui.as_weak(), state.clone());
        ui.on_toggle_disk(move |i| {
            let Some(ui) = weak.upgrade() else { return };
            let mut s = st.borrow_mut();
            let i = i as usize;
            if i >= s.disks.len() || s.disks[i].is_live_media {
                return;
            }
            if s.manual.is_some() {
                // Manual partitioning works on one disk.
                for (j, sel) in s.selected.iter_mut().enumerate() {
                    *sel = j == i;
                }
                s.manual = Some(ManualLayout::new(s.disks[i].clone()));
            } else if s.raid_mode {
                s.selected[i] = !s.selected[i];
                fit_raid_level(&mut s);
            } else {
                // One disk: picking a disk replaces the previous choice.
                for (j, sel) in s.selected.iter_mut().enumerate() {
                    *sel = j == i;
                }
            }
            refresh_disks(&ui, &s);
        });
    }
    {
        let (weak, st) = (ui.as_weak(), state.clone());
        ui.on_set_mode(move |mode| {
            let Some(ui) = weak.upgrade() else { return };
            let mut s = st.borrow_mut();
            let on = mode == 2;
            ui.set_manual(on);
            s.raid_mode = mode == 1;
            if s.raid_mode {
                // Start with every usable disk of the same kind as the first one picked.
                let usable: Vec<usize> = (0..s.disks.len()).filter(|&j| !s.disks[j].is_live_media).collect();
                if s.chosen().len() < 2 {
                    for j in usable.iter().take(2) {
                        s.selected[*j] = true;
                    }
                }
                if s.raid == 0 {
                    s.raid = 2; // mirror: the safe default
                }
                fit_raid_level(&mut s);
            } else if !on {
                s.raid = 0;
                let first = s.selected.iter().position(|x| *x).or_else(|| s.disks.iter().position(|d| !d.is_live_media));
                for (j, sel) in s.selected.iter_mut().enumerate() {
                    *sel = Some(j) == first;
                }
            }
            if on {
                let idx = s.selected.iter().position(|x| *x).or_else(|| s.disks.iter().position(|d| !d.is_live_media));
                if let Some(i) = idx {
                    for (j, sel) in s.selected.iter_mut().enumerate() {
                        *sel = j == i;
                    }
                    s.manual = Some(ManualLayout::new(s.disks[i].clone()));
                }
            } else {
                s.manual = None;
            }
            refresh_disks(&ui, &s);
        });
    }
    {
        let (weak, st) = (ui.as_weak(), state.clone());
        ui.on_set_raid(move |i| {
            let Some(ui) = weak.upgrade() else { return };
            let mut s = st.borrow_mut();
            s.raid = (i.max(0) as usize + 1).min(4);
            refresh_disks(&ui, &s);
        });
    }
    {
        let (weak, st) = (ui.as_weak(), state.clone());
        ui.on_set_wipe_all(move |w| {
            let Some(ui) = weak.upgrade() else { return };
            let mut s = st.borrow_mut();
            if let Some(m) = s.manual.as_mut() {
                m.set_wipe_all(w);
            }
            refresh_disks(&ui, &s);
        });
    }
    {
        let (weak, st) = (ui.as_weak(), state.clone());
        ui.on_part_action(move |action, number, index| {
            let Some(ui) = weak.upgrade() else { return };
            let mut s = st.borrow_mut();
            let size = ui.get_new_size().trim().replace(',', ".").parse::<f64>().ok().map(|gb| (gb * 1e9) as u64);
            let Some(m) = s.manual.as_mut() else { return };
            let (n, idx) = (number.max(0) as u32, index.max(0) as usize);
            let r = match action.as_str() {
                "system" => { m.set_role(n, Role::System); Ok(()) }
                "esp" => { m.set_role(n, Role::Esp); Ok(()) }
                "unset" => { m.unset_role(n); Ok(()) }
                "delete" => { m.delete_part(n); Ok(()) }
                "restore" => { m.restore_part(n); Ok(()) }
                "remove-new" => { m.remove_new(idx); Ok(()) }
                "create-system" => m.create(idx, Role::System, size),
                "create-esp" => m.create(idx, Role::Esp, size.or(Some(512 * 1024 * 1024))),
                _ => Ok(()),
            };
            refresh_disks(&ui, &s);
            if let Err(e) = r {
                ui.set_disk_error(e.into());
            }
        });
    }
    {
        let weak = ui.as_weak();
        ui.on_user_edited(move || {
            if let Some(ui) = weak.upgrade() {
                validate_user(&ui);
            }
        });
    }
    {
        // Review text is rebuilt whenever the page is entered.
        let (weak, st) = (ui.as_weak(), state.clone());
        ui.on_step_changed(move |step| {
            if let (Some(ui), 3) = (weak.upgrade(), step) {
                let st = st.borrow();
                let plan = build_plan(&ui, &st);
                let key = if st.manual.is_some() { "single" } else { LEVELS[st.raid.min(4)].1 };
                ui.set_summary(ModelRc::new(VecModel::from(summary(&plan, key, favor_ui::language_code(ui.get_language())))));
            }
        });
    }
    {
        let (weak, st) = (ui.as_weak(), state.clone());
        ui.on_start_install(move || {
            let Some(ui) = weak.upgrade() else { return };
            let plan = build_plan(&ui, &st.borrow());
            let demo = st.borrow().demo;
            let weak = ui.as_weak();
            std::thread::spawn(move || {
                let progress = |p: f32, text: &str| {
                    eprintln!("[install {:3.0}%] {text}", p * 100.0); // details go to the log
                    let text = text.to_string();
                    let weak = weak.clone();
                    let _ = slint::invoke_from_event_loop(move || {
                        if let Some(ui) = weak.upgrade() {
                            ui.set_progress(p);
                            ui.set_progress_text(text.into());
                        }
                    });
                };
                let result = if demo {
                    for (p, text) in install::build_preview_steps(&plan) {
                        progress(p, &text);
                        std::thread::sleep(std::time::Duration::from_millis(350));
                    }
                    Ok(())
                } else {
                    install::execute_real_install(&plan, |p, t| progress(p, t)).map(|_| ())
                };
                // A plain marker for scripts and tests: the install really ended (the window
                // itself stays open on «Restart»).
                match &result {
                    Ok(()) => {
                        let _ = std::fs::write("/run/favor-install.done", "");
                    }
                    Err(e) => {
                        let _ = std::fs::write("/run/favor-install.failed", e.to_string());
                    }
                }
                let _ = slint::invoke_from_event_loop(move || {
                    if let Some(ui) = weak.upgrade() {
                        match result {
                            Ok(()) => {
                                ui.set_progress(1.0);
                                ui.set_finished(true);
                            }
                            Err(e) => ui.set_install_error(e.into()),
                        }
                    }
                });
            });
        });
    }
    // An installed FavorOS on the disks can be updated in place (probed off the UI thread:
    // mounting takes a moment).
    let update_target = std::sync::Arc::new(std::sync::Mutex::new(None::<favor_install::update::InstalledSystem>));
    if !demo {
        let weak = ui.as_weak();
        let target = update_target.clone();
        std::thread::spawn(move || {
            let Some(found) = favor_install::update::find_installed() else { return };
            let v = if found.version.is_empty() { "FavorOS".to_string() } else { format!("FavorOS {}", found.version) };
            let label = format!("{v} · {}", found.device);
            *target.lock().unwrap() = Some(found);
            let _ = slint::invoke_from_event_loop(move || {
                if let Some(ui) = weak.upgrade() {
                    ui.set_update_target(label.into());
                    ui.set_update_note(update_note_text().into());
                }
            });
        });
    }
    {
        let weak = ui.as_weak();
        let target = update_target.clone();
        ui.on_start_update(move || {
            let Some(found) = target.lock().unwrap().clone() else { return };
            let weak = weak.clone();
            std::thread::spawn(move || {
                let progress = |p: f32, text: &str| {
                    eprintln!("[update {:3.0}%] {text}", p * 100.0);
                    let text = text.to_string();
                    let weak = weak.clone();
                    let _ = slint::invoke_from_event_loop(move || {
                        if let Some(ui) = weak.upgrade() {
                            ui.set_progress(p);
                            ui.set_progress_text(text.into());
                        }
                    });
                };
                let result = favor_install::update::execute_update(&found, progress);
                match &result {
                    Ok(()) => {
                        let _ = std::fs::write("/run/favor-install.done", "");
                    }
                    Err(e) => {
                        let _ = std::fs::write("/run/favor-install.failed", e.to_string());
                    }
                }
                let _ = slint::invoke_from_event_loop(move || {
                    if let Some(ui) = weak.upgrade() {
                        match result {
                            Ok(()) => {
                                ui.set_progress(1.0);
                                ui.set_finished(true);
                            }
                            Err(e) => ui.set_install_error(e.into()),
                        }
                    }
                });
            });
        });
    }
    ui.on_reboot(move || {
        if !demo {
            // favor-init (PID 1) restarts the machine on SIGTERM after syncing and unmounting.
            // SAFETY: kill(2) with a constant pid and signal.
            unsafe { libc::kill(1, libc::SIGTERM) };
        }
    });

    if let Some(dir) = shots {
        return shots::render(&ui, &state, std::path::Path::new(&dir));
    }
    ui.run()?;
    Ok(())
}

mod shots {
    use super::*;
    use slint::platform::software_renderer::{MinimalSoftwareWindow, PremultipliedRgbaColor, RepaintBufferType};
    use slint::platform::{Platform, WindowAdapter};

    thread_local! {
        static WINDOW: Rc<MinimalSoftwareWindow> = MinimalSoftwareWindow::new(RepaintBufferType::NewBuffer);
    }
    struct Offscreen;
    impl Platform for Offscreen {
        fn create_window_adapter(&self) -> Result<Rc<dyn WindowAdapter>, slint::PlatformError> {
            Ok(WINDOW.with(|w| w.clone()))
        }
    }

    pub fn install_platform() {
        let _ = slint::platform::set_platform(Box::new(Offscreen));
    }

    fn snap(path: &std::path::Path) -> Result<(), Box<dyn std::error::Error>> {
        snap_sized(path, 1280, 800)
    }

    pub fn snap_sized(path: &std::path::Path, w: u32, h: u32) -> Result<(), Box<dyn std::error::Error>> {
        WINDOW.with(|win| {
            win.set_size(slint::PhysicalSize::new(w, h));
            slint::platform::update_timers_and_animations();
            let mut buf = vec![PremultipliedRgbaColor::default(); (w * h) as usize];
            win.request_redraw();
            win.draw_if_needed(|r| {
                r.render(&mut buf, w as usize);
            });
            let mut img = image::RgbaImage::new(w, h);
            for (px, c) in img.pixels_mut().zip(buf.iter()) {
                *px = image::Rgba([c.red, c.green, c.blue, 255]);
            }
            img.save(path)
        })?;
        Ok(())
    }

    pub fn render(ui: &Installer, st: &Rc<RefCell<State>>, dir: &std::path::Path) -> Result<(), Box<dyn std::error::Error>> {
        std::fs::create_dir_all(dir)?;
        ui.global::<Theme>().set_animations(false);
        ui.show()?;
        ui.set_user_name("Alex".into());
        validate_user(ui);
        for step in 0..4 {
            ui.set_step(step);
            if step == 3 {
                let plan = build_plan(ui, &st.borrow());
                let key = LEVELS[st.borrow().raid.min(4)].1;
                ui.set_summary(ModelRc::new(VecModel::from(summary(&plan, key, favor_ui::language_code(ui.get_language())))));
            }
            snap(&dir.join(format!("install-{step}.png")))?;
        }
        ui.invoke_set_mode(1);
        ui.set_step(1);
        snap(&dir.join("install-1-raid.png"))?;
        ui.invoke_toggle_disk(2);
        ui.invoke_set_raid(2);
        snap(&dir.join("install-1-raid5.png"))?;
        ui.invoke_set_mode(2);
        ui.set_step(1);
        snap(&dir.join("install-1-manual.png"))?;
        ui.set_step(4);
        ui.set_progress(0.42);
        ui.set_progress_text(
            favor_config::tr!(
                "Копирование системного образа…",
                "Copying the system image…",
                "Копіювання системного образу…"
            )
            .into(),
        );
        snap(&dir.join("install-4.png"))?;
        // Small screen (VMware's default 1024×768): the user page scrolls, the buttons stay visible.
        ui.set_step(2);
        snap_sized(&dir.join("install-2-1024x768.png"), 1024, 768)?;
        // No driver for the graphics: 800×600.
        for step in 0..4 {
            ui.set_step(step);
            snap_sized(&dir.join(format!("install-{step}-800x600.png")), 800, 600)?;
        }
        ui.invoke_set_mode(1);
        ui.set_step(1);
        snap_sized(&dir.join("install-1-raid-800x600.png"), 800, 600)?;
        // A phone held upright.
        set_touch(ui, true);
        for (step, name) in [(0, "language"), (2, "user"), (3, "review")] {
            ui.set_step(step);
            snap_sized(&dir.join(format!("phone-{name}.png")), 432, 960)?;
            snap_sized(&dir.join(format!("phone-{name}.png")), 432, 960)?;
        }
        set_touch(ui, false);
        // The playing live picture over time: it must move inside its circle, never the circle itself.
        if std::env::var_os("FAVOR_SHOTS_AVATAR_FRAMES").is_some() {
            ui.global::<Theme>().set_animations(true);
            ui.set_step(2);
            for f in 0..8 {
                std::thread::sleep(std::time::Duration::from_millis(900));
                snap(&dir.join(format!("avatar-frame-{f}.png")))?;
            }
        }
        Ok(())
    }
}
