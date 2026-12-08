//! FavorOS Store: browse and install Flathub apps. The catalogue is Flathub's AppStream data
//! (refreshed in the background), installs run `flatpak --user` with live progress.
//! `favor-store --screenshots <dir> [appstream.xml[.gz] icons-dir]` renders pages off-screen.

mod catalog;
mod flatpak;
mod packages;

use catalog::CatalogApp;
use slint::{ComponentHandle, Image, Model, ModelRc, SharedString, VecModel};
use std::cell::RefCell;
use std::collections::{HashMap, HashSet};
use std::path::PathBuf;
use std::rc::Rc;

slint::include_modules!();

const LIST_LIMIT: usize = 150;

#[derive(Default)]
struct State {
    installation: PathBuf,
    /// Icon directory override (screenshots).
    icons_dir: Option<PathBuf>,
    apps: Vec<CatalogApp>,
    installed: HashMap<String, flatpak::Installed>,
    updates: HashSet<String>,
    icons: HashMap<String, Image>,
    detail: Option<String>,
    /// Linux packages found for `pkg_query` (Arch Linux + AUR).
    pkg_query: String,
    pkg_hits: Vec<packages::Hit>,
    pkg_installed: HashSet<String>,
    pkg_icon: Option<Image>,
}

fn pkg_icon(st: &mut State) -> Image {
    st.pkg_icon.get_or_insert_with(|| Image::load_from_svg_data(packages::PACKAGE_ICON_SVG).unwrap_or_default()).clone()
}

fn pkg_card(st: &mut State, h: &packages::Hit) -> AppCard {
    AppCard {
        id: h.id.as_str().into(),
        name: h.name.as_str().into(),
        summary: h.summary.as_str().into(),
        developer: h.source.as_str().into(),
        icon: pkg_icon(st),
        verified: false,
        installed: st.pkg_installed.contains(&h.name),
        update: false,
        queued: is_queued(&h.id),
    }
}

thread_local! {
    static STATE: RefCell<State> = RefCell::new(State::default());
    /// Transactions waiting for the running one (Flatpak serializes them anyway).
    static QUEUE: RefCell<std::collections::VecDeque<(String, &'static str)>> = RefCell::new(Default::default());
}

fn is_queued(id: &str) -> bool {
    QUEUE.with(|q| q.borrow().iter().any(|(i, _)| i == id))
}

/// Mirrors the queue into the cards and the open app page.
fn sync_queue_ui(ui: &StoreWindow) {
    let apps = ui.get_apps();
    for i in 0..apps.row_count() {
        if let Some(mut c) = apps.row_data(i) {
            let q = is_queued(&c.id);
            if c.queued != q {
                c.queued = q;
                apps.set_row_data(i, c);
            }
        }
    }
    ui.set_detail_queued(is_queued(&ui.get_detail().id));
}

/// Starts the next queued transaction, if any.
fn start_next(ui: &StoreWindow) {
    let next = QUEUE.with(|q| q.borrow_mut().pop_front());
    sync_queue_ui(ui);
    if let Some((id, kind)) = next {
        run_transaction(ui, id, kind);
    }
}

fn icon_for(st: &mut State, app: &CatalogApp) -> Image {
    if let Some(i) = st.icons.get(&app.id) {
        return i.clone();
    }
    let path = match &st.icons_dir {
        Some(d) => Some(d.join(&app.icon)).filter(|p| p.is_file()),
        None => catalog::icon_path(&st.installation, &app.icon),
    };
    let img = path.and_then(|p| Image::load_from_path(&p).ok()).unwrap_or_default();
    st.icons.insert(app.id.clone(), img.clone());
    img
}

fn card(st: &mut State, a: &CatalogApp) -> AppCard {
    AppCard {
        id: a.id.as_str().into(),
        name: a.name.as_str().into(),
        summary: a.summary.as_str().into(),
        developer: a.developer.as_str().into(),
        icon: icon_for(st, a),
        verified: a.verified,
        installed: st.installed.contains_key(&a.id),
        update: st.updates.contains(&a.id),
        queued: is_queued(&a.id),
    }
}

/// Installed apps that are not in the catalogue still get a card.
fn fallback_app(i: &flatpak::Installed) -> CatalogApp {
    CatalogApp { id: i.id.clone(), name: i.name.clone(), version: i.version.clone(), ..Default::default() }
}

fn show_list(ui: &StoreWindow) {
    STATE.with(|s| {
        let mut st = s.borrow_mut();
        let query = ui.get_query().to_string();
        let section = ui.get_section();
        let list: Vec<CatalogApp> = if !query.trim().is_empty() {
            catalog::search(&st.apps, &query).into_iter().cloned().collect()
        } else if section == 8 || section == 9 {
            let mut ids: Vec<flatpak::Installed> = st.installed.values().cloned().collect();
            if section == 9 {
                ids.retain(|i| st.updates.contains(&i.id));
            }
            ids.sort_by_key(|a| a.name.to_lowercase());
            ids.iter().map(|i| st.apps.iter().find(|a| a.id == i.id).cloned().unwrap_or_else(|| fallback_app(i))).collect()
        } else {
            catalog::section(&st.apps, section.clamp(0, 7) as usize).into_iter().take(LIST_LIMIT).cloned().collect()
        };
        let mut cards: Vec<AppCard> = list.iter().map(|a| card(&mut st, a)).collect();
        // Linux packages after the Flathub apps (the search runs in the background).
        if !query.trim().is_empty() && st.pkg_query == query.trim() {
            let hits = st.pkg_hits.clone();
            let names: HashSet<String> = list.iter().map(|a| a.name.to_lowercase()).collect();
            for h in hits.iter().filter(|h| !names.contains(&h.name.to_lowercase())) {
                cards.push(pkg_card(&mut st, h));
            }
        }
        ui.set_apps(ModelRc::new(VecModel::from(cards)));
        ui.set_updates_count(st.updates.len() as i32);
        if let Some(id) = st.detail.clone() {
            fill_detail(ui, &mut st, &id);
        }
    });
}

fn fill_detail(ui: &StoreWindow, st: &mut State, id: &str) {
    if packages::is_pkg(id) {
        let Some(h) = st.pkg_hits.iter().find(|h| h.id == id).cloned() else { return };
        let d = AppDetail {
            id: h.id.as_str().into(),
            name: h.name.as_str().into(),
            summary: h.summary.as_str().into(),
            description: format!("{}\n\n{}", h.summary, h.url).trim().into(),
            developer: h.source.as_str().into(),
            license: h.license.as_str().into(),
            version: h.version.as_str().into(),
            size: Default::default(),
            icon: pkg_icon(st),
            verified: false,
            installed: st.pkg_installed.contains(&h.name),
            update: false,
        };
        ui.set_detail_queued(is_queued(&d.id));
        ui.set_detail(d);
        return;
    }
    let app = st
        .apps
        .iter()
        .find(|a| a.id == id)
        .cloned()
        .or_else(|| st.installed.get(id).map(fallback_app))
        .unwrap_or_else(|| CatalogApp { id: id.into(), name: id.into(), ..Default::default() });
    let inst = st.installed.get(id).cloned();
    let d = AppDetail {
        id: app.id.as_str().into(),
        name: app.name.as_str().into(),
        summary: app.summary.as_str().into(),
        description: app.description.as_str().into(),
        developer: app.developer.as_str().into(),
        license: app.license.as_str().into(),
        version: inst.as_ref().map(|i| i.version.clone()).filter(|v| !v.is_empty()).unwrap_or(app.version.clone()).into(),
        size: inst.as_ref().map(|i| i.size.clone()).unwrap_or_default().into(),
        icon: icon_for(st, &app),
        verified: app.verified,
        installed: inst.is_some(),
        update: st.updates.contains(id),
    };
    ui.set_detail_queued(is_queued(&d.id));
    ui.set_detail(d);
}

fn human(bytes: u64) -> String {
    let gb = bytes as f64 / 1024f64.powi(3);
    if gb >= 1.0 {
        format!("{gb:.1} GB")
    } else {
        format!("{:.0} MB", bytes as f64 / 1024f64.powi(2))
    }
}

/// Flatpak errors in words a person understands (the raw text stays in the log).
fn friendly_error(raw: &str) -> String {
    let l = raw.to_lowercase();
    if l.contains("min-free-space") || l.contains("no space left") {
        "Недостаточно места на диске.".into()
    } else if l.contains("could not resolve") || l.contains("timeout") || l.contains("timed out") || l.contains("network") {
        String::new() // the notice already says: check the connection
    } else {
        eprintln!("[favor-store] {raw}");
        String::new()
    }
}

/// Re-reads installed apps and pending updates in the background.
fn reload_installed(ui: &StoreWindow) {
    let weak = ui.as_weak();
    std::thread::spawn(move || {
        let installed = flatpak::installed();
        let updates = flatpak::updates();
        let pkgs = packages::installed();
        let free = flatpak::free_bytes(&flatpak::installation_dir());
        let _ = slint::invoke_from_event_loop(move || {
            let Some(ui) = weak.upgrade() else { return };
            STATE.with(|s| {
                let mut st = s.borrow_mut();
                st.installed = installed.into_iter().map(|i| (i.id.clone(), i)).collect();
                st.updates = updates.into_iter().collect();
                st.pkg_installed = pkgs;
            });
            ui.set_free_space(free.map(human).unwrap_or_default().into());
            show_list(&ui);
        });
    });
}

fn load_catalogue(ui: &StoreWindow, lang: String, refresh: bool) {
    let weak = ui.as_weak();
    ui.set_loading(true);
    std::thread::spawn(move || {
        let dir = flatpak::installation_dir();
        let mut apps = catalog::load(&dir, &lang);
        let mut failed = None;
        if refresh || apps.is_empty() {
            let w2 = weak.clone();
            let have = !apps.is_empty();
            let _ = slint::invoke_from_event_loop(move || {
                if let (Some(ui), false) = (w2.upgrade(), have) {
                    ui.set_notice(2);
                }
            });
            match flatpak::refresh_appstream() {
                Ok(()) => apps = catalog::load(&dir, &lang),
                Err(e) => failed = Some(e),
            }
        }
        let _ = slint::invoke_from_event_loop(move || {
            let Some(ui) = weak.upgrade() else { return };
            ui.set_loading(false);
            let empty = apps.is_empty();
            STATE.with(|s| s.borrow_mut().apps = apps);
            if ui.get_notice() == 2 || ui.get_notice() == 3 {
                ui.set_notice(0);
            }
            if let (true, Some(e)) = (empty, failed) {
                let space = e.contains("min-free-space") || e.to_lowercase().contains("no space left");
                if space && flatpak::on_tmpfs(&flatpak::installation_dir()) {
                    // Live USB: memory is the disk; say that instead of "check the internet".
                    ui.set_notice(4);
                    ui.set_notice_detail("".into());
                } else {
                    ui.set_notice(3);
                    ui.set_notice_detail(friendly_error(&e).into());
                }
            }
            show_list(&ui);
        });
    });
}

/// Runs a Flatpak transaction for `id` ("*" = update everything) with progress in the UI.
fn run_transaction(ui: &StoreWindow, id: String, kind: &'static str) {
    if !ui.get_busy_id().is_empty() {
        // Busy: queue it (once) instead of ignoring the click.
        if ui.get_busy_id() != id.as_str() && !is_queued(&id) {
            QUEUE.with(|q| q.borrow_mut().push_back((id, kind)));
            sync_queue_ui(ui);
        }
        return;
    }
    ui.set_error("".into());
    ui.set_busy_id(id.as_str().into());
    ui.set_busy_progress(-1.0);
    ui.set_busy_text("".into());
    let weak = ui.as_weak();
    if packages::is_pkg(&id) {
        std::thread::spawn(move || {
            packages::transaction(&id, kind == "remove", |e| {
                let weak = weak.clone();
                let _ = slint::invoke_from_event_loop(move || {
                    let Some(ui) = weak.upgrade() else { return };
                    match e {
                        packages::Event::Progress(p, what) => {
                            ui.set_busy_progress(p);
                            ui.set_busy_text(what.into());
                        }
                        packages::Event::Done => {
                            favor_config::sound::play(favor_config::sound::event::COMPLETE);
                            ui.set_busy_id("".into());
                            reload_installed(&ui);
                            start_next(&ui);
                        }
                        packages::Event::Failed(e) => {
                            ui.set_busy_id("".into());
                            ui.set_error(e.into());
                            reload_installed(&ui);
                            start_next(&ui);
                        }
                    }
                });
            });
        });
        return;
    }
    std::thread::spawn(move || {
        let report = |p: flatpak::Progress| {
            let weak = weak.clone();
            let _ = slint::invoke_from_event_loop(move || {
                let Some(ui) = weak.upgrade() else { return };
                match p {
                    flatpak::Progress::Step { step, steps, what } => {
                        ui.set_busy_progress(if steps > 0 { (step as f32 - 0.5).max(0.0) / steps as f32 } else { -1.0 });
                        ui.set_busy_text(format!("{step}/{steps} · {what}").into());
                    }
                    flatpak::Progress::Done => {
                        favor_config::sound::play(favor_config::sound::event::COMPLETE);
                        ui.set_busy_id("".into());
                        reload_installed(&ui);
                        start_next(&ui);
                    }
                    flatpak::Progress::Failed(e) => {
                        ui.set_busy_id("".into());
                        ui.set_error(e.into());
                        reload_installed(&ui);
                        start_next(&ui);
                    }
                }
            });
        };
        match kind {
            "install" => flatpak::install(&id, report),
            "remove" => {
                flatpak::uninstall(&id, report);
                flatpak::cleanup();
            }
            _ => flatpak::update_all(report),
        }
    });
}

fn wire(ui: &StoreWindow) {
    ui.on_search(|_| {});
    {
        let weak = ui.as_weak();
        ui.on_search(move |_| {
            if let Some(ui) = weak.upgrade() {
                STATE.with(|s| s.borrow_mut().detail = None);
                show_list(&ui);
                // Linux packages: after a short pause in typing, in the background.
                let query = ui.get_query().trim().to_string();
                if query.chars().count() >= 2 && STATE.with(|s| s.borrow().pkg_query != query) {
                    let weak = ui.as_weak();
                    std::thread::spawn(move || {
                        std::thread::sleep(std::time::Duration::from_millis(400));
                        let still = {
                            let (w, q) = (weak.clone(), query.clone());
                            let (tx, rx) = std::sync::mpsc::channel();
                            let _ = slint::invoke_from_event_loop(move || {
                                let _ = tx.send(w.upgrade().is_some_and(|ui| ui.get_query().trim() == q));
                            });
                            rx.recv().unwrap_or(false)
                        };
                        if !still {
                            return;
                        }
                        let hits = packages::search(&query, 30);
                        let _ = slint::invoke_from_event_loop(move || {
                            let Some(ui) = weak.upgrade() else { return };
                            STATE.with(|s| {
                                let mut st = s.borrow_mut();
                                st.pkg_query = query;
                                st.pkg_hits = hits;
                            });
                            show_list(&ui);
                        });
                    });
                }
            }
        });
    }
    {
        let weak = ui.as_weak();
        ui.on_select_section(move |_| {
            if let Some(ui) = weak.upgrade() {
                STATE.with(|s| s.borrow_mut().detail = None);
                show_list(&ui);
            }
        });
    }
    {
        let weak = ui.as_weak();
        ui.on_open_app(move |id| {
            let Some(ui) = weak.upgrade() else { return };
            STATE.with(|s| {
                let mut st = s.borrow_mut();
                st.detail = Some(id.to_string());
                fill_detail(&ui, &mut st, &id);
            });
            ui.set_detail_open(true);
        });
    }
    {
        let weak = ui.as_weak();
        ui.on_install(move |id| {
            let Some(ui) = weak.upgrade() else { return };
            // Refuse early instead of failing half-way when the drive is too small.
            let free = flatpak::free_bytes(&flatpak::installation_dir());
            let has_runtime = STATE.with(|s| !s.borrow().installed.is_empty());
            if let Some(f) = free.filter(|f| *f < flatpak::MIN_FREE_BYTES && !has_runtime) {
                ui.set_error(format!("{} < 2 GB", human(f)).into());
                if flatpak::on_tmpfs(&flatpak::installation_dir()) {
                    ui.set_notice(4);
                    ui.set_notice_detail("".into());
                }
            }
            run_transaction(&ui, id.to_string(), "install");
        });
    }
    {
        let weak = ui.as_weak();
        ui.on_remove(move |id| {
            if let Some(ui) = weak.upgrade() {
                run_transaction(&ui, id.to_string(), "remove");
            }
        });
    }
    {
        let weak = ui.as_weak();
        ui.on_update_all(move || {
            if let Some(ui) = weak.upgrade() {
                run_transaction(&ui, "*".into(), "update");
            }
        });
    }
    {
        let weak = ui.as_weak();
        ui.on_launch(move |id| {
            let Some(ui) = weak.upgrade() else { return };
            let r = if packages::is_pkg(&id) { packages::launch(&id) } else { flatpak::launch(&id) };
            if let Err(e) = r {
                ui.set_error(e.into());
            }
        });
    }
}

fn main() -> Result<(), Box<dyn std::error::Error>> {
    favor_ui::prefer_software_renderer();
    let args: Vec<String> = std::env::args().collect();
    if let Some(i) = args.iter().position(|a| a == "--screenshots") {
        let dir = args.get(i + 1).cloned().unwrap_or_else(|| ".".into());
        return shots::render_all(&dir, args.get(i + 2).cloned(), args.get(i + 3).cloned());
    }

    let root = favor_config::favor_root();
    let settings = favor_config::Settings::load(&root);
    let ui = StoreWindow::new()?;
    favor_ui::init_app("favor-store", &settings.locale.language);
    ui.set_dark(settings.appearance.dark);
    favor_ui::apply_accessibility!(ui.global::<Theme>(), &settings);
    favor_ui::follow_settings!(ui, Theme);
    ui.set_accent_color(favor_ui::accent_color(settings.appearance.accent));
    ui.global::<Theme>().set_animations(settings.appearance.animations);
    STATE.with(|s| s.borrow_mut().installation = flatpak::installation_dir());

    let status = flatpak::status();
    if !status.available {
        ui.set_notice(1);
    } else if status.ram_disk {
        ui.set_notice(4);
    }
    ui.set_free_space(status.free.map(human).unwrap_or_default().into());
    wire(&ui);
    {
        let weak = ui.as_weak();
        let lang = settings.locale.language.clone();
        ui.on_refresh(move || {
            if let Some(ui) = weak.upgrade() {
                load_catalogue(&ui, lang.clone(), true);
            }
        });
    }
    if status.available {
        // Show the cached catalogue at once, refresh it when older than a day.
        let stale = std::fs::metadata(catalog::appstream_dir(&flatpak::installation_dir()))
            .and_then(|m| m.modified())
            .ok()
            .and_then(|t| t.elapsed().ok())
            .is_none_or(|age| age.as_secs() > 24 * 3600);
        load_catalogue(&ui, settings.locale.language.clone(), stale);
        reload_installed(&ui);
    }
    ui.run()?;
    Ok(())
}

mod shots {
    use super::*;
    use slint::platform::software_renderer::{MinimalSoftwareWindow, PremultipliedRgbaColor, RepaintBufferType};
    use slint::platform::{Platform, WindowAdapter};

    struct Offscreen(Rc<MinimalSoftwareWindow>);
    impl Platform for Offscreen {
        fn create_window_adapter(&self) -> Result<Rc<dyn WindowAdapter>, slint::PlatformError> {
            Ok(self.0.clone())
        }
    }

    pub fn render_all(dir: &str, appstream: Option<String>, icons: Option<String>) -> Result<(), Box<dyn std::error::Error>> {
        let dir = std::path::Path::new(dir);
        std::fs::create_dir_all(dir)?;
        let window = MinimalSoftwareWindow::new(RepaintBufferType::NewBuffer);
        slint::platform::set_platform(Box::new(Offscreen(window.clone()))).map_err(|e| format!("{e}"))?;
        favor_ui::apply_language("ru");
        let ui = StoreWindow::new()?;
        ui.global::<Theme>().set_animations(false);
        let apps = match appstream {
            Some(p) if p.ends_with(".gz") => catalog::parse(std::io::BufReader::new(flate2::read::GzDecoder::new(std::fs::File::open(&p)?)), "ru"),
            Some(p) => catalog::parse(std::io::BufReader::new(std::fs::File::open(&p)?), "ru"),
            None => Vec::new(),
        };
        let n = apps.len();
        STATE.with(|s| {
            let mut st = s.borrow_mut();
            st.apps = apps;
            st.icons_dir = icons.map(PathBuf::from);
            for id in ["org.mozilla.firefox", "org.telegram.desktop", "org.gnome.Calculator"] {
                st.installed.insert(id.into(), flatpak::Installed { id: id.into(), name: id.into(), version: "".into(), size: "212 MB".into() });
            }
            st.updates.insert("org.telegram.desktop".into());
        });
        ui.set_free_space("41.7 GB".into());
        eprintln!("catalogue: {n} apps");
        wire(&ui);
        let (w, h) = (1180u32, 760u32);
        window.set_size(slint::PhysicalSize::new(w, h));
        ui.show()?;
        let shots: [(&str, i32, &str, Option<&str>, bool); 6] = [
            ("explore", 0, "", None, true),
            ("games", 2, "", None, true),
            ("search", 0, "редактор", None, true),
            ("detail", 0, "", Some("com.github.tchx84.Flatseal"), true),
            ("installed-light", 8, "", None, false),
            ("installing", 0, "", Some("org.blender.Blender"), true),
        ];
        for (name, section, query, detail, dark) in shots {
            ui.set_dark(dark);
            ui.set_section(section);
            ui.set_query(query.into());
            ui.set_detail_open(false);
            ui.set_busy_id("".into());
            STATE.with(|s| s.borrow_mut().detail = None);
            show_list(&ui);
            if let Some(id) = detail {
                ui.invoke_open_app(id.into());
            }
            if name == "installing" {
                ui.set_busy_id("org.blender.Blender".into());
                ui.set_busy_progress(0.45);
                ui.set_busy_text("3/5 · org.freedesktop.Platform.GL.default".into());
            }
            slint::platform::update_timers_and_animations();
            let mut buf = vec![PremultipliedRgbaColor::default(); (w * h) as usize];
            window.request_redraw();
            window.draw_if_needed(|r| {
                r.render(&mut buf, w as usize);
            });
            let mut img = image::RgbaImage::new(w, h);
            for (px, c) in img.pixels_mut().zip(buf.iter()) {
                *px = image::Rgba([c.red, c.green, c.blue, 255]);
            }
            img.save(dir.join(format!("store-{name}.png")))?;
        }
        let _: SharedString = SharedString::new();
        Ok(())
    }
}
