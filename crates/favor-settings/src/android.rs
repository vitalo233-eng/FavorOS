//! Settings → Program environments → Android (`tasks/59-android.md` §59.8, `tasks/61-program-environments.md`).
//!
//! Drives `favor-droid` off the UI thread and keeps the Android card, per-app background/permission
//! settings, Google uncertified registration wizard and ADB toggle in sync.

use crate::AndroidFolders;
use crate::{AndroidAppRow, AndroidDevice, AndroidBgAppRow, SettingsWindow};
use favor_config::i18n::pick;
use slint::{ComponentHandle, ModelRc, SharedString, VecModel};
use std::io::{BufRead, BufReader};
use std::path::Path;
use std::process::{Command, Stdio};
use std::thread;

fn droid_bin() -> &'static str {
    if Path::new("/usr/bin/favor-droid").exists() {
        "/usr/bin/favor-droid"
    } else {
        "favor-droid"
    }
}

fn fmt_size(bytes: u64) -> String {
    favor_config::i18n::size(bytes)
}

/// "android-17.0.0_r2.1" as people say it: "Android 17".
fn version_label(image: &str) -> String {
    let v = image.trim_start_matches("android-");
    match v.split(['.', '_', '-']).next() {
        Some(n) if !n.is_empty() && n.bytes().all(|b| b.is_ascii_digit()) => format!("Android {n}"),
        _ => image.to_string(),
    }
}

fn state_label(state: &str) -> &'static str {
    match state {
        "running" => pick("Работает", "Running", "Працює"),
        "frozen" => pick("Заморожен в фоне", "Frozen in background", "Заморожено у фоні"),
        "starting" => pick("Запускается…", "Starting…", "Запускається…"),
        "not_installed" => pick("Не установлен", "Not installed", "Не встановлено"),
        _ => pick("Остановлен", "Stopped", "Зупинено"),
    }
}

/// What draws in the Android that runs now.
fn driver_label(driver: &str) -> &'static str {
    match driver {
        "intel" | "intel_hasvk" => pick("Рисует видеокарта Intel", "Drawn by the Intel video card", "Малює відеокарта Intel"),
        "radeon" => pick("Рисует видеокарта AMD", "Drawn by the AMD video card", "Малює відеокарта AMD"),
        "freedreno" => pick("Рисует видеокарта Adreno", "Drawn by the Adreno video card", "Малює відеокарта Adreno"),
        "virtio" => pick("Рисует видеокарта основного ПК", "Drawn by the host's video card", "Малює відеокарта основного ПК"),
        "lvp" => pick(
            "Рисует процессор: в образе нет драйвера для этой видеокарты",
            "Drawn by the processor: the image has no driver for this video card",
            "Малює процесор: в образі немає драйвера для цієї відеокарти",
        ),
        _ => "",
    }
}

fn perm_to_idx(s: &str) -> i32 {
    match s {
        "allow" => 1,
        "deny" => 2,
        "none" => -1,
        _ => 0,
    }
}

fn idx_to_perm(i: i32) -> &'static str {
    match i {
        1 => "allow",
        2 => "deny",
        _ => "ask",
    }
}

#[derive(Default)]
struct AndroidSnapshot {
    state: String,
    state_text: String,
    image_version: String,
    size_summary: String,
    mem_text: String,
    running: bool,
    close_behavior_idx: i32,
    close_locked: bool,
    bg_apps: Vec<(String, String, String)>, // (pkg, name, icon)
    adb_enabled: bool,
    gpu: bool,
    card: String,
    /// Cards Android can draw with, `(id, name)`; the second is chosen by its number.
    cards: Vec<(String, String)>,
    driver: String,
    adb_addr: String,
    google_registered: bool,
    google_installed: bool,
    google_size: String,
    restart_needed: bool,
    android_id: String,
    register_url: String,
    apps: Vec<AppSnap>,
    devices: favor_config::devices::Choices,
    folders: AndroidFolders,
}

#[derive(Clone)]
struct AppSnap {
    package: String,
    name: String,
    version: String,
    icon_path: String,
    background: bool,
    camera: i32,
    microphone: i32,
    location: i32,
}

fn fetch_snapshot() -> AndroidSnapshot {
    let mut snap = AndroidSnapshot {
        state: "stopped".into(),
        state_text: state_label("stopped").into(),
        register_url: "https://www.google.com/android/uncertified/".into(),
        ..Default::default()
    };

    if let Ok(out) = Command::new(droid_bin())
        .args(["status", "--json"])
        .stdin(Stdio::null())
        .output()
    {
        if out.status.success() {
            if let Ok(v) = serde_json::from_slice::<serde_json::Value>(&out.stdout) {
                let st = v["state"].as_str().unwrap_or("stopped");
                snap.state = st.to_string();
                snap.state_text = state_label(st).to_string();
                snap.running = st == "running" || st == "frozen" || st == "starting";
                snap.image_version = v["image_version"].as_str().unwrap_or("").to_string();
                let img_sz = v["image_size_bytes"].as_u64().unwrap_or(0);
                let data_sz = v["data_size_bytes"].as_u64().unwrap_or(0);
                let mem_sz = v["memory_bytes"].as_u64().unwrap_or(0);
                snap.size_summary = format!(
                    "{}: {} · {}: {}",
                    pick("Образ", "Image", "Образ"),
                    fmt_size(img_sz),
                    pick("Данные", "Data", "Дані"),
                    fmt_size(data_sz)
                );
                if mem_sz > 0 {
                    snap.mem_text = format!(
                        "{}: {}",
                        pick("Память", "Memory", "Пам’ять"),
                        fmt_size(mem_sz)
                    );
                }
                snap.close_locked = v["close_behavior_locked"].as_bool().unwrap_or(false);
                let eff = v["effective_close_behavior"].as_str().unwrap_or("stop");
                snap.close_behavior_idx = if eff == "background" { 1 } else { 0 };
                snap.adb_enabled = v["adb_enabled"].as_bool().unwrap_or(false);
                snap.gpu = v["gpu"].as_bool().unwrap_or(true);
                snap.card = v["card"].as_str().unwrap_or("").to_string();
                let usable: Vec<&str> = v["cards"].as_array().into_iter().flatten().filter_map(|c| c.as_str()).collect();
                snap.cards = favor_config::gpu::list()
                    .into_iter()
                    .filter(|g| usable.is_empty() || usable.iter().any(|u| u.eq_ignore_ascii_case(&g.id())))
                    .map(|g| (g.id(), g.name))
                    .collect();
                let shared = |name: &str| v["shared_folders"][name].as_bool().unwrap_or(true);
                snap.folders = AndroidFolders {
                    downloads: shared("downloads"),
                    documents: shared("documents"),
                    pictures: shared("pictures"),
                    music: shared("music"),
                    videos: shared("videos"),
                };
                if snap.running {
                    snap.driver = driver_label(v["video_driver"].as_str().unwrap_or("")).to_string();
                }
                snap.adb_addr = v["adb_address"].as_str().unwrap_or("").to_string();
                snap.google_registered = v["google_registered"].as_bool().unwrap_or(false);
                snap.google_installed = v["google_installed"].as_bool().unwrap_or(false);
                if let Some(bytes) = v["google_download"].as_u64() {
                    snap.google_size = format!("{} MB", bytes / 1_000_000);
                }
                snap.restart_needed = v["restart_needed"].as_bool().unwrap_or(false);
                snap.android_id = v["android_id"].as_str().unwrap_or("").to_string();
                if let Some(url) = v["register_url"].as_str() {
                    snap.register_url = url.to_string();
                }
                if let Some(arr) = v["background_apps"].as_array() {
                    for item in arr {
                        snap.bg_apps.push((
                            item["package"].as_str().unwrap_or("").to_string(),
                            item["name"].as_str().unwrap_or("").to_string(),
                            item["icon"].as_str().unwrap_or("").to_string(),
                        ));
                    }
                }
            }
        }
    }

    if let Ok(out) = Command::new(droid_bin())
        .args(["list", "--json"])
        .stdin(Stdio::null())
        .output()
    {
        if out.status.success() {
            if let Ok(arr) = serde_json::from_slice::<Vec<serde_json::Value>>(&out.stdout) {
                for item in arr {
                    let p = &item["permissions"];
                    snap.apps.push(AppSnap {
                        package: item["package"].as_str().unwrap_or("").to_string(),
                        name: item["name"].as_str().unwrap_or("").to_string(),
                        version: item["version"].as_str().unwrap_or("").to_string(),
                        icon_path: item["icon"].as_str().unwrap_or("").to_string(),
                        background: item["background"].as_bool().unwrap_or(false),
                        camera: perm_to_idx(p["camera"].as_str().unwrap_or("ask")),
                        microphone: perm_to_idx(p["microphone"].as_str().unwrap_or("ask")),
                        location: perm_to_idx(p["location"].as_str().unwrap_or("ask")),
                    });
                }
            }
        }
    }

    snap.devices = favor_config::devices::Choices::load(&favor_config::favor_root());
    snap
}

thread_local! {
    /// Devices of the lists on the page; a program has "automatic" before them.
    static DEVICES: std::cell::RefCell<Vec<String>> = const { std::cell::RefCell::new(Vec::new()) };
    /// Cards of the list on the page: choice `i + 1` is `CARDS[i]`, choice 0 is "automatic".
    static CARDS: std::cell::RefCell<Vec<String>> = const { std::cell::RefCell::new(Vec::new()) };
}

fn show_cards(ui: &SettingsWindow, chosen: &str, cards: Vec<(String, String)>) {
    // A card that is no longer in the computer means "automatic", as for the programs themselves.
    let current = cards.iter().position(|(id, _)| id.eq_ignore_ascii_case(chosen)).map_or(0, |i| i as i32 + 1);
    let mut names = vec![ui.get_gfx_choices_auto()];
    names.extend(cards.iter().map(|(_, name)| SharedString::from(name.as_str())));
    CARDS.with(|c| *c.borrow_mut() = cards.into_iter().map(|(id, _)| id).collect());
    ui.set_android_cards(ModelRc::new(VecModel::from(names)));
    ui.set_android_card(current);
}

fn show_devices(ui: &SettingsWindow, choices: &favor_config::devices::Choices) {
    let all = choices.all();
    let label = |d: &favor_config::devices::Device| match d.gpu.replace(" (TM)", "") {
        card if card.is_empty() => d.name.clone(),
        card => format!("{} · {card}", d.name),
    };
    let ids: Vec<String> = std::iter::once(favor_config::devices::REAL.to_string()).chain(all.iter().map(|e| e.id.clone())).collect();
    let mut names = vec![ui.get_android_device_real()];
    names.extend(all.iter().map(|e| SharedString::from(label(&e.device))));
    let games = choices.for_games();
    ui.set_android_game_devices(ModelRc::new(VecModel::from(names.clone())));
    ui.set_android_game_device(ids.iter().position(|id| id == games).map_or(-1, |i| i as i32));
    names.insert(0, ui.get_gfx_choices_auto());
    ui.set_android_app_devices(ModelRc::new(VecModel::from(names)));
    let own: Vec<AndroidDevice> = all
        .into_iter()
        .filter(|e| e.own)
        .map(|e| AndroidDevice {
            details: e.device.details().into(),
            id: e.id.into(),
            name: e.device.name.into(),
            maker: e.device.maker.into(),
            model: e.device.model.into(),
            soc: e.device.soc.into(),
            gpu: e.device.gpu.into(),
        })
        .collect();
    ui.set_android_own_devices(ModelRc::new(VecModel::from(own)));
    DEVICES.with(|d| *d.borrow_mut() = ids);
}

/// The number of a program's device in its list: 0 is "automatic", -1 that it has no choice.
fn device_number(choices: &favor_config::devices::Choices, package: &str) -> i32 {
    if !favor_config::devices::offered_for(package) {
        return -1;
    }
    let chosen = choices.chosen(package);
    DEVICES.with(|d| d.borrow().iter().position(|id| id == chosen).map_or(0, |i| i as i32 + 1))
}

/// The numbers of cores to choose from for a program and the chosen one, -1 without a choice.
fn cores_of(ui: &SettingsWindow, choices: &favor_config::devices::Choices, package: &str) -> (ModelRc<SharedString>, i32) {
    let total = favor_config::devices::computer_cores();
    let rows = match favor_config::devices::offered_for(package) {
        true => choices.core_rows(package, total),
        false => vec![],
    };
    let current = rows.iter().position(|(_, now)| *now).map_or(-1, |i| i as i32);
    let name = |n: u32| match n {
        0 => format!("{} ({total})", ui.get_android_cores_all()).into(),
        n => SharedString::from(n.to_string()),
    };
    (ModelRc::new(VecModel::from(rows.into_iter().map(|(n, _)| name(n)).collect::<Vec<_>>())), current)
}

fn apply_snapshot(ui: &SettingsWindow, snap: AndroidSnapshot) {
    ui.set_android_installed(snap.state != "not_installed");
    ui.set_android_state(snap.state_text.into());
    ui.set_android_version(version_label(&snap.image_version).into());
    ui.set_android_size(snap.size_summary.into());
    ui.set_android_memory(snap.mem_text.into());
    ui.set_android_running(snap.running);
    ui.set_android_close_behavior(snap.close_behavior_idx);
    ui.set_android_close_locked(snap.close_locked);
    ui.set_android_adb(snap.adb_enabled);
    ui.set_android_gpu(snap.gpu);
    show_cards(ui, &snap.card, snap.cards);
    ui.set_android_folders(snap.folders);
    ui.set_android_driver(snap.driver.into());
    ui.set_android_adb_addr(snap.adb_addr.into());
    ui.set_android_google_registered(snap.google_registered);
    ui.set_android_google_visible(snap.google_installed);
    ui.set_android_google_size(snap.google_size.into());
    ui.set_android_restart_needed(snap.restart_needed);
    ui.set_android_device_id(snap.android_id.into());

    let bg_rows: Vec<AndroidBgAppRow> = snap
        .bg_apps
        .into_iter()
        .map(|(pkg, name, icon)| AndroidBgAppRow {
            package: SharedString::from(pkg),
            name: SharedString::from(name),
            icon: crate::installed::find_icon(&icon)
                .and_then(|p| crate::installed::load_icon(&p))
                .unwrap_or_default(),
        })
        .collect();
    ui.set_android_bg_apps(ModelRc::new(VecModel::from(bg_rows)));

    show_devices(ui, &snap.devices);
    let app_rows: Vec<AndroidAppRow> = snap
        .apps
        .into_iter()
        .map(|a| (cores_of(ui, &snap.devices, &a.package), a))
        .map(|((core_counts, cores), a)| AndroidAppRow {
            cores,
            core_counts,
            game: snap.devices.apps.get(&a.package).is_some_and(|c| c.game),
            device: device_number(&snap.devices, &a.package),
            package: SharedString::from(a.package),
            name: SharedString::from(a.name),
            version: SharedString::from(a.version),
            icon: crate::installed::find_icon(&a.icon_path)
                .and_then(|p| crate::installed::load_icon(&p))
                .unwrap_or_default(),
            background: a.background,
            camera: a.camera,
            microphone: a.microphone,
            location: a.location,
        })
        .collect();
    ui.set_android_apps(ModelRc::new(VecModel::from(app_rows)));
}

pub fn reload(ui: &SettingsWindow) {
    let weak = ui.as_weak();
    thread::spawn(move || {
        let snap = fetch_snapshot();
        let _ = weak.upgrade_in_event_loop(move |ui| apply_snapshot(&ui, snap));
    });
}

fn run_action(ui: &SettingsWindow, args: Vec<String>, done_msg: Option<&'static str>) {
    ui.set_android_busy(true);
    ui.set_android_message(SharedString::new());
    let weak = ui.as_weak();
    thread::spawn(move || {
        let res = Command::new(droid_bin())
            .args(&args)
            .stdin(Stdio::null())
            .output();
        let err = match res {
            Ok(o) if o.status.success() => None,
            Ok(o) => {
                let txt = String::from_utf8_lossy(&o.stderr).trim().to_string();
                Some(if txt.is_empty() {
                    String::from_utf8_lossy(&o.stdout).trim().to_string()
                } else {
                    txt
                })
            }
            Err(e) => Some(e.to_string()),
        };
        let snap = fetch_snapshot();
        let _ = weak.upgrade_in_event_loop(move |ui| {
            ui.set_android_busy(false);
            apply_snapshot(&ui, snap);
            if let Some(e) = err {
                ui.set_android_message(e.into());
            } else if let Some(m) = done_msg {
                ui.set_android_message(m.into());
            }
        });
    });
}

/// Shows that a download has begun: `job` says under which card its progress goes.
fn begin(ui: &SettingsWindow, job: &str) {
    ui.set_android_busy(true);
    ui.set_android_job(job.into());
    ui.set_android_message(SharedString::new());
    ui.set_android_progress(0.0);
    ui.set_android_stage(pick("Подготовка…", "Preparing…", "Підготовка…").into());
}

fn finish(ui: &SettingsWindow, snap: AndroidSnapshot, message: String) {
    ui.set_android_busy(false);
    ui.set_android_job(SharedString::new());
    ui.set_android_progress(-1.0);
    apply_snapshot(ui, snap);
    ui.set_android_message(message.trim_end().into());
}

/// Runs `favor-droid` and passes on its `(percent, stage)`.
fn follow(args: &[&str], mut said: impl FnMut(f32, &str)) -> Result<(), String> {
    let mut child = Command::new(droid_bin())
        // The command first: the service refuses options before it.
        .args(args)
        .arg("--gui")
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .map_err(|e| e.to_string())?;
    let refusal = child
        .stderr
        .take()
        .map(|e| thread::spawn(move || BufReader::new(e).lines().map_while(Result::ok).last()));
    let (mut percent, mut stage, mut error) = (0.0f32, String::new(), None);
    for line in child.stdout.take().into_iter().flat_map(|o| BufReader::new(o).lines().map_while(Result::ok)) {
        match line.strip_prefix("@@").and_then(|l| l.split_once('\t')) {
            Some(("PROGRESS", v)) => percent = v.trim().parse().unwrap_or(percent),
            Some(("STAGE", v)) => stage = v.to_string(),
            Some(("ERROR", e)) => {
                error = Some(e.to_string());
                continue;
            }
            _ => continue,
        }
        said(percent, &stage);
    }
    let ok = child.wait().is_ok_and(|s| s.success());
    let last = refusal.and_then(|t| t.join().ok()).flatten();
    if ok && error.is_none() {
        return Ok(());
    }
    Err(error.or(last.map(|l| l.trim_start_matches("favor-droid: ").to_string())).unwrap_or_default())
}

fn show_progress(weak: &slint::Weak<SettingsWindow>, part: f32, stage: &str) {
    let stage = SharedString::from(stage);
    let _ = weak.upgrade_in_event_loop(move |ui| {
        ui.set_android_progress(part);
        ui.set_android_stage(stage);
    });
}

fn failed(error: &str) -> String {
    format!(
        "{} {error}",
        pick(
            "Не получилось. Загруженное сохранено, можно продолжить.",
            "It did not work. What was downloaded is kept, you can go on.",
            "Не вийшло. Завантажене збережено, можна продовжити.",
        )
    )
}

/// Google Play, downloaded by this computer.
fn install_from_google(ui: &SettingsWindow, job: &'static str, args: &'static [&'static str], done: &'static str) {
    begin(ui, job);
    let weak = ui.as_weak();
    thread::spawn(move || {
        let result = follow(args, |v, stage| show_progress(&weak, v / 100.0, stage));
        let snap = fetch_snapshot();
        let _ = weak.upgrade_in_event_loop(move |ui| {
            let message = result.map_or_else(|e| failed(&e), |()| done.to_string());
            finish(&ui, snap, message);
        });
    });
}

fn open_page(url: &str) {
    let _ = Command::new("xdg-open")
        .arg(url)
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn();
}

pub fn demo_data(ui: &SettingsWindow) {
    ui.set_android_state(pick("Остановлен", "Stopped", "Зупинено").into());
    ui.set_android_version("Android 17 (17.0.0_r2)".into());
    ui.set_android_google_size("261 MB".into());
    ui.set_android_size(
        format!(
            "{}: 1.45 GB · {}: 240 MB",
            pick("Образ", "Image", "Образ"),
            pick("Данные", "Data", "Дані"),
        )
        .into(),
    );
    ui.set_android_running(false);
    ui.set_android_close_behavior(0);
    ui.set_android_close_locked(false);
    ui.set_android_adb(false);
    ui.set_android_google_registered(false);
    ui.set_android_device_id("3948571203948571203".into());
    ui.set_android_gpu(true);
    let cards = [("10de:2203", "NVIDIA GeForce RTX 3090 Ti"), ("8086:a780", "Intel UHD Graphics 770")];
    show_cards(ui, "", cards.map(|(id, name)| (id.to_string(), name.to_string())).into());
    let mine = favor_config::devices::Device { name: "Pixel".into(), model: "Pixel 9 Pro".into(), gpu: "Mali-G715".into(), ..Default::default() };
    show_devices(ui, &favor_config::devices::Choices { devices: [("own-1".to_string(), mine)].into(), ..Default::default() });
    let (core_counts, cores) = cores_of(ui, &Default::default(), "org.game");
    let game = AndroidAppRow { cores, core_counts, package: "org.game".into(), name: "Game".into(), game: true, camera: -1, microphone: -1, location: -1, ..Default::default() };
    ui.set_android_apps(ModelRc::new(VecModel::from(vec![game])));
}

pub fn wire(ui: &SettingsWindow) {
    // A build without Android has no page for it.
    ui.set_android_installed(Path::new("/usr/share/favoros/android/system.img").exists());
    reload(ui);

    // Close policy (Stop vs Keep running in background).
    {
        let weak = ui.as_weak();
        ui.on_android_close_behavior_changed(move |idx| {
            let Some(ui) = weak.upgrade() else { return };
            let val = if idx == 1 { "background" } else { "stop" };
            run_action(&ui, vec!["config".into(), "set".into(), "close_behavior".into(), val.into()], None);
        });
    }

    // Stop Android now.
    {
        let weak = ui.as_weak();
        ui.on_android_stop_now(move || {
            let Some(ui) = weak.upgrade() else { return };
            run_action(
                &ui,
                vec!["stop".into()],
                Some(pick("Android остановлен.", "Android stopped.", "Android зупинено.")),
            );
        });
    }

    // Reset Android user data.
    {
        let weak = ui.as_weak();
        ui.on_android_reset(move || {
            let Some(ui) = weak.upgrade() else { return };
            run_action(
                &ui,
                vec!["reset".into()],
                Some(pick(
                    "Данные Android сброшены.",
                    "Android data has been reset.",
                    "Дані Android скинуто.",
                )),
            );
        });
    }

    // ADB debugging toggle (127.0.0.1 only).
    {
        let weak = ui.as_weak();
        ui.on_android_adb_toggled(move |on| {
            let Some(ui) = weak.upgrade() else { return };
            run_action(
                &ui,
                vec!["adb".into(), if on { "on" } else { "off" }.into()],
                None,
            );
        });
    }

    // Drawing with the video card.
    {
        let weak = ui.as_weak();
        ui.on_android_gpu_toggled(move |on| {
            let Some(ui) = weak.upgrade() else { return };
            run_action(&ui, vec!["config".into(), "set".into(), "gpu".into(), on.to_string()], None);
        });
    }

    // The card for all Android programs; a program's own one is set in Graphics.
    {
        let weak = ui.as_weak();
        ui.on_android_card_selected(move |idx| {
            let Some(ui) = weak.upgrade() else { return };
            let id = CARDS.with(|c| usize::try_from(idx - 1).ok().and_then(|i| c.borrow().get(i).cloned()));
            run_action(&ui, vec!["config".into(), "set".into(), "card".into(), id.unwrap_or_else(|| "auto".into())], None);
        });
    }

    // The device games and single programs are shown.
    {
        let weak = ui.as_weak();
        ui.on_android_game_device_selected(move |idx| {
            let Some(ui) = weak.upgrade() else { return };
            let Some(id) = DEVICES.with(|d| usize::try_from(idx).ok().and_then(|i| d.borrow().get(i).cloned())) else { return };
            run_action(&ui, vec!["config".into(), "set".into(), "game_device".into(), id], None);
        });
    }
    {
        let weak = ui.as_weak();
        ui.on_android_app_device(move |pkg, idx| {
            let Some(ui) = weak.upgrade() else { return };
            let id = DEVICES.with(|d| usize::try_from(idx - 1).ok().and_then(|i| d.borrow().get(i).cloned()));
            let id = id.unwrap_or_else(|| favor_config::devices::AUTO.into());
            run_action(&ui, vec!["app-config".into(), pkg.to_string(), "device".into(), id], None);
        });
    }
    {
        let weak = ui.as_weak();
        ui.on_android_app_cores(move |pkg, idx| {
            use favor_config::devices;
            let Some(ui) = weak.upgrade() else { return };
            let rows = devices::Choices::load(&favor_config::favor_root()).core_rows(&pkg, devices::computer_cores());
            let Some((cores, _)) = usize::try_from(idx).ok().and_then(|i| rows.get(i).copied()) else { return };
            run_action(&ui, vec!["app-config".into(), pkg.to_string(), "cores".into(), cores.to_string()], None);
        });
    }
    {
        let weak = ui.as_weak();
        ui.on_android_device_save(move |id, d| {
            let Some(ui) = weak.upgrade() else { return };
            let json = serde_json::json!({
                "name": d.name.as_str(), "maker": d.maker.as_str(), "model": d.model.as_str(),
                "soc": d.soc.as_str(), "gpu": d.gpu.as_str(),
            });
            run_action(&ui, vec!["device".into(), "set".into(), id.to_string(), json.to_string()], None);
        });
    }
    {
        let weak = ui.as_weak();
        ui.on_android_device_remove(move |id| {
            let Some(ui) = weak.upgrade() else { return };
            run_action(&ui, vec!["device".into(), "remove".into(), id.to_string()], None);
        });
    }

    // Google Play.
    {
        let weak = ui.as_weak();
        ui.on_android_google_install(move || {
            let Some(ui) = weak.upgrade() else { return };
            install_from_google(
                &ui,
                "google",
                &["google-install"],
                pick(
                    "Google Play установлен, он есть в меню.",
                    "Google Play is installed, it is in the menu.",
                    "Google Play встановлено, він є в меню.",
                ),
            );
        });
    }
    {
        let weak = ui.as_weak();
        ui.on_android_google_remove(move || {
            let Some(ui) = weak.upgrade() else { return };
            run_action(
                &ui,
                vec!["google-install".into(), "remove".into()],
                Some(pick("Google Play удалён.", "Google Play is removed.", "Google Play видалено.")),
            );
        });
    }
    ui.on_android_open_license(|| open_page("https://play.google.com/about/play-terms/"));

    // Google account & uncertified device registration wizard.
    {
        let weak = ui.as_weak();
        ui.on_android_google_open_register(move || {
            open_page("https://www.google.com/android/uncertified/");
            if let Some(ui) = weak.upgrade() {
                reload(&ui);
            }
        });
    }
    {
        let weak = ui.as_weak();
        ui.on_android_google_copy_id(move || {
            let Some(ui) = weak.upgrade() else { return };
            let id = ui.get_android_device_id().to_string();
            if !id.is_empty() {
                if let Ok(mut child) = Command::new("wl-copy")
                    .stdin(Stdio::piped())
                    .stdout(Stdio::null())
                    .stderr(Stdio::null())
                    .spawn()
                {
                    if let Some(mut stdin) = child.stdin.take() {
                        use std::io::Write;
                        let _ = stdin.write_all(id.as_bytes());
                    }
                    let _ = child.wait();
                }
                ui.set_android_message(
                    pick(
                        "Идентификатор устройства скопирован в буфер обмена.",
                        "Device ID copied to clipboard.",
                        "Ідентифікатор пристрою скопійовано до буфера обміну.",
                    )
                    .into(),
                );
            }
        });
    }
    {
        let weak = ui.as_weak();
        ui.on_android_google_mark_registered(move || {
            let Some(ui) = weak.upgrade() else { return };
            run_action(
                &ui,
                vec![
                    "config".into(),
                    "set".into(),
                    "google_registered".into(),
                    "true".into(),
                ],
                None,
            );
        });
    }
    {
        ui.on_android_google_sign_in(|| {
            let _ = Command::new(droid_bin())
                .args(["run", "com.android.vending"])
                .stdin(Stdio::null())
                .stdout(Stdio::null())
                .stderr(Stdio::null())
                .spawn();
        });
    }

    // Per-app background toggle, permissions, shared folders, open data, remove.
    {
        let weak = ui.as_weak();
        ui.on_android_app_background(move |pkg, on| {
            let Some(ui) = weak.upgrade() else { return };
            run_action(
                &ui,
                vec![
                    "app-config".into(),
                    pkg.to_string(),
                    "background".into(),
                    if on { "true" } else { "false" }.into(),
                ],
                None,
            );
        });
    }
    {
        let weak = ui.as_weak();
        ui.on_android_app_perm(move |pkg, kind, idx| {
            let Some(ui) = weak.upgrade() else { return };
            run_action(
                &ui,
                vec![
                    "app-config".into(),
                    pkg.to_string(),
                    kind.to_string(),
                    idx_to_perm(idx).into(),
                ],
                None,
            );
        });
    }
    {
        let weak = ui.as_weak();
        ui.on_android_folder(move |folder, on| {
            let Some(ui) = weak.upgrade() else { return };
            run_action(&ui, vec!["config".into(), "set".into(), format!("shared_{folder}"), on.to_string()], None);
        });
    }
    {
        ui.on_android_app_open_data(|pkg| {
            let root = favor_config::favor_root();
            let login = favor_config::users::session_login(&root)
                .unwrap_or_else(|| favor_config::users::primary_login(&root));
            let dir = root.join("android/users").join(login).join("data/data").join(pkg.as_str());
            let target = if dir.exists() {
                dir
            } else {
                root.join("android")
            };
            let _ = Command::new("favor-files")
                .arg(target)
                .stdin(Stdio::null())
                .stdout(Stdio::null())
                .stderr(Stdio::null())
                .spawn();
        });
    }
    {
        let weak = ui.as_weak();
        ui.on_android_app_remove(move |pkg| {
            let Some(ui) = weak.upgrade() else { return };
            run_action(&ui, vec!["uninstall".into(), pkg.to_string()], None);
        });
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn versions_are_named_for_people() {
        assert_eq!(version_label("android-17.0.0_r2.1"), "Android 17");
    }
}
