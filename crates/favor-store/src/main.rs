//! FavorOS Store: browse and install Flathub apps. The catalogue is Flathub's AppStream data
//! (refreshed in the background), installs run `flatpak --user` with live progress.
//! `favor-store --screenshots <dir> [appstream.xml[.gz] icons-dir]` renders pages off-screen.

mod androidapps;
mod catalog;
mod flatpak;
mod ownapps;
mod packages;
mod winapps;

use catalog::CatalogApp;
use slint::{ComponentHandle, Image, Model, ModelRc, SharedString, VecModel};
use std::cell::RefCell;
use std::collections::{HashMap, HashSet};
use std::path::PathBuf;
use std::rc::Rc;

slint::include_modules!();

const LIST_LIMIT: usize = 150;
const WIN_SECTION: i32 = 8;
const ANDROID_SECTION: i32 = 9;
const INSTALLED_SECTION: i32 = 10;
const UPDATES_SECTION: i32 = 11;
const OWN_SECTION: i32 = 12;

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
    /// Windows programs from the FavorOS server.
    win_apps: Vec<winapps::WinApp>,
    win_installed: HashSet<String>,
    win_icons: HashMap<String, Image>,
    win_fallback_icon: Option<Image>,
    /// Android programs from F-Droid.
    droid_apps: Vec<androidapps::App>,
    droid: androidapps::Installed,
    droid_icons: HashMap<String, Image>,
    droid_fallback_icon: Option<Image>,
    /// Icons asked for already (once is enough for one that does not come).
    droid_icons_asked: HashSet<String>,
    droid_loading: bool,
    /// Our own programs from the FavorOS server, and the versions of those that are here.
    own_apps: Vec<ownapps::App>,
    own_installed: HashMap<String, String>,
    own_pictures: HashMap<String, Image>,
}

fn own_picture(st: &mut State, a: &ownapps::Asset) -> Image {
    if let Some(i) = st.own_pictures.get(&a.sha256) {
        return i.clone();
    }
    let img = ownapps::picture(a).filter(|p| p.is_file()).and_then(|p| Image::load_from_path(&p).ok());
    if let Some(i) = &img {
        st.own_pictures.insert(a.sha256.clone(), i.clone());
    }
    img.unwrap_or_default()
}

fn own_update(st: &State, a: &ownapps::App) -> bool {
    st.own_installed.get(&a.id()).is_some_and(|v| *v != a.version)
}

fn own_card(st: &mut State, a: &ownapps::App) -> AppCard {
    let id = a.id();
    AppCard {
        name: a.name.as_str().into(),
        summary: a.summary.as_str().into(),
        developer: a.developer.as_str().into(),
        icon: own_picture(st, &a.icon),
        verified: true,
        installed: st.own_installed.contains_key(&id),
        update: own_update(st, a),
        queued: is_queued(&id),
        id: id.into(),
    }
}

/// The large cards of our own programs.
fn show_own(ui: &StoreWindow, st: &mut State) {
    let color = |c: u32| slint::Color::from_argb_encoded(0xFF00_0000 | c);
    let cards: Vec<OwnApp> = st
        .own_apps
        .clone()
        .iter()
        .map(|a| {
            let c = own_card(st, a);
            OwnApp {
                version: st.own_installed.get(&a.id()).filter(|_| !c.update).unwrap_or(&a.version).as_str().into(),
                size: human(ui, a.package.size).into(),
                more: ModelRc::new(VecModel::from(a.shots.iter().skip(1).map(|s| own_picture(st, s)).filter(|i| i.size().width > 0).collect::<Vec<_>>())),
                shot: a.shots.first().map(|s| own_picture(st, s)).unwrap_or_default(),
                top: color(a.colors[0]),
                bottom: color(a.colors[1]),
                id: c.id,
                name: c.name,
                summary: c.summary,
                icon: c.icon,
                installed: c.installed,
                update: c.update,
                queued: c.queued,
                site: !a.site.is_empty(),
            }
        })
        .collect();
    // The same cards stay: a new list would play their entrance again.
    let model = ui.get_own();
    if model.row_count() == cards.len() {
        cards.into_iter().enumerate().for_each(|(i, c)| model.set_row_data(i, c));
    } else {
        ui.set_own(ModelRc::new(VecModel::from(cards)));
    }
}

fn pkg_icon(st: &mut State) -> Image {
    st.pkg_icon.get_or_insert_with(|| Image::load_from_svg_data(packages::PACKAGE_ICON_SVG).unwrap_or_default()).clone()
}

fn win_icon(st: &mut State, app: &winapps::WinApp) -> Image {
    if let Some(img) = st.win_icons.get(&app.id) {
        return img.clone();
    }
    let cached = winapps::cached_icon_path(app);
    if cached.is_file() {
        if let Ok(img) = Image::load_from_path(&cached) {
            st.win_icons.insert(app.id.clone(), img.clone());
            return img;
        }
    }
    st.win_fallback_icon
        .get_or_insert_with(|| Image::load_from_svg_data(winapps::WIN_ICON_SVG).unwrap_or_default())
        .clone()
}

fn win_card(st: &mut State, a: &winapps::WinApp) -> AppCard {
    AppCard {
        id: a.id.as_str().into(),
        name: a.name.as_str().into(),
        summary: a.summary.as_str().into(),
        developer: a.developer.as_str().into(),
        icon: win_icon(st, a),
        verified: a.verified,
        installed: st.win_installed.contains(&a.id),
        update: false,
        queued: is_queued(&a.id),
    }
}

fn droid_icon(st: &mut State, app: &androidapps::App) -> Image {
    if let Some(img) = st.droid_icons.get(&app.package) {
        return img.clone();
    }
    if let Some(img) = androidapps::cached_icon(app).and_then(|p| Image::load_from_path(&p).ok()) {
        st.droid_icons.insert(app.package.clone(), img.clone());
        return img;
    }
    st.droid_fallback_icon.get_or_insert_with(|| Image::load_from_svg_data(androidapps::ICON_SVG).unwrap_or_default()).clone()
}

fn droid_card(st: &mut State, a: &androidapps::App) -> AppCard {
    let id = a.id();
    AppCard {
        name: a.name.as_str().into(),
        summary: a.summary.as_str().into(),
        developer: if a.developer.is_empty() { "F-Droid".into() } else { a.developer.as_str().into() },
        icon: droid_icon(st, a),
        verified: false,
        installed: st.droid.apps.contains_key(&a.package),
        update: st.droid.updatable(a),
        queued: is_queued(&id),
        id: id.into(),
    }
}

fn droid_updates(st: &State) -> Vec<androidapps::App> {
    st.droid_apps.iter().filter(|a| st.droid.updatable(a)).cloned().collect()
}

/// Downloads the icons the list shows and does not have yet.
fn want_droid_icons(ui: &StoreWindow, st: &mut State, shown: &[androidapps::App]) {
    let missing: Vec<androidapps::App> = shown
        .iter()
        .filter(|a| !a.icon.is_empty() && !st.droid_icons.contains_key(&a.package) && !st.droid_icons_asked.contains(&a.package))
        .cloned()
        .collect();
    st.droid_icons_asked.extend(missing.iter().map(|a| a.package.clone()));
    if missing.is_empty() {
        return;
    }
    let weak = ui.as_weak();
    std::thread::spawn(move || {
        // A screenful at a time: the first ones appear at once.
        for part in missing.chunks(16) {
            if !androidapps::fetch_icons(part) {
                continue;
            }
            let part = part.to_vec();
            let _ = weak.upgrade_in_event_loop(move |ui| {
                STATE.with(|s| {
                    let mut st = s.borrow_mut();
                    let new: HashMap<String, Image> = part.iter().map(|a| (a.id(), droid_icon(&mut st, a))).collect();
                    let cards = ui.get_apps();
                    for i in 0..cards.row_count() {
                        if let Some(mut c) = cards.row_data(i) {
                            if let Some(img) = new.get(c.id.as_str()) {
                                c.icon = img.clone();
                                cards.set_row_data(i, c);
                            }
                        }
                    }
                    if let Some(id) = st.detail.clone().filter(|d| new.contains_key(d)) {
                        fill_detail(&ui, &mut st, &id);
                    }
                });
            });
        }
    });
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
    STATE.with(|s| show_own(ui, &mut s.borrow_mut()));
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
        installed: st.installed.contains_key(&a.id) || flatpak::builtin(&a.id).is_some(),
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
        let mut cards: Vec<AppCard> = if !query.trim().is_empty() {
            let own: Vec<ownapps::App> = ownapps::search(&st.own_apps, &query).into_iter().cloned().collect();
            let mut out: Vec<AppCard> = own.iter().map(|a| own_card(&mut st, a)).collect();
            let wins: Vec<winapps::WinApp> = winapps::search(&st.win_apps, &query).into_iter().cloned().collect();
            out.extend(wins.iter().map(|a| win_card(&mut st, a)));
            let list: Vec<CatalogApp> = catalog::search(&st.apps, &query).into_iter().cloned().collect();
            out.extend(list.iter().map(|a| card(&mut st, a)));
            let droids: Vec<androidapps::App> = androidapps::search(&st.droid_apps, &query, 60).into_iter().cloned().collect();
            out.extend(droids.iter().map(|a| droid_card(&mut st, a)));
            want_droid_icons(ui, &mut st, &droids);
            // Linux packages after the Flathub apps (the search runs in the background).
            if st.pkg_query == query.trim() {
                let hits = st.pkg_hits.clone();
                let names: HashSet<String> = list.iter().map(|a| a.name.to_lowercase()).collect();
                for h in hits.iter().filter(|h| !names.contains(&h.name.to_lowercase())) {
                    out.push(pkg_card(&mut st, h));
                }
            }
            out
        } else if section == OWN_SECTION {
            Vec::new()
        } else if section == WIN_SECTION {
            let wins = st.win_apps.clone();
            wins.iter().map(|a| win_card(&mut st, a)).collect()
        } else if section == ANDROID_SECTION {
            let part = ui.get_android_part().clamp(0, 7) as usize;
            let list: Vec<androidapps::App> = androidapps::list(&st.droid_apps, part, LIST_LIMIT).into_iter().cloned().collect();
            want_droid_icons(ui, &mut st, &list);
            list.iter().map(|a| droid_card(&mut st, a)).collect()
        } else if section == INSTALLED_SECTION || section == UPDATES_SECTION {
            let own: Vec<ownapps::App> = st
                .own_apps
                .iter()
                .filter(|a| if section == UPDATES_SECTION { own_update(&st, a) } else { st.own_installed.contains_key(&a.id()) })
                .cloned()
                .collect();
            let mut out: Vec<AppCard> = own.iter().map(|a| own_card(&mut st, a)).collect();
            if section == INSTALLED_SECTION {
                let wins: Vec<winapps::WinApp> = st
                    .win_apps
                    .iter()
                    .filter(|a| st.win_installed.contains(&a.id))
                    .cloned()
                    .collect();
                out.extend(wins.iter().map(|a| win_card(&mut st, a)));
            }
            let droids: Vec<androidapps::App> = if section == UPDATES_SECTION {
                droid_updates(&st)
            } else {
                st.droid_apps.iter().filter(|a| st.droid.apps.contains_key(&a.package)).cloned().collect()
            };
            want_droid_icons(ui, &mut st, &droids);
            out.extend(droids.iter().map(|a| droid_card(&mut st, a)));
            let mut ids: Vec<flatpak::Installed> = st.installed.values().cloned().collect();
            if section == UPDATES_SECTION {
                ids.retain(|i| st.updates.contains(&i.id));
            }
            ids.sort_by_key(|a| a.name.to_lowercase());
            let list: Vec<CatalogApp> = ids
                .iter()
                .map(|i| st.apps.iter().find(|a| a.id == i.id).cloned().unwrap_or_else(|| fallback_app(i)))
                .collect();
            out.extend(list.iter().map(|a| card(&mut st, a)));
            out
        } else {
            let list: Vec<CatalogApp> = catalog::section(&st.apps, section.clamp(0, 7) as usize)
                .into_iter()
                .take(LIST_LIMIT)
                .cloned()
                .collect();
            list.iter().map(|a| card(&mut st, a)).collect()
        };
        let _ = &mut cards;
        ui.set_apps(ModelRc::new(VecModel::from(cards)));
        let droid_updates = st.droid_apps.iter().filter(|a| st.droid.updatable(a)).count();
        let own_updates = st.own_apps.iter().filter(|a| own_update(&st, a)).count();
        ui.set_updates_count((st.updates.len() + droid_updates + own_updates) as i32);
        show_own(ui, &mut st);
        ui.set_android_missing(!st.droid.android);
        if let Some(id) = st.detail.clone() {
            fill_detail(ui, &mut st, &id);
        }
    });
}

fn fill_detail(ui: &StoreWindow, st: &mut State, id: &str) {
    let own = st.own_apps.iter().find(|a| a.id() == id).cloned();
    let shots: Vec<Image> = own.iter().flat_map(|a| &a.shots).map(|s| own_picture(st, s)).filter(|i| i.size().width > 0).collect();
    ui.set_detail_shots(ModelRc::new(VecModel::from(shots)));
    if let Some(a) = own {
        let c = own_card(st, &a);
        ui.set_detail_queued(c.queued);
        ui.set_detail(AppDetail {
            id: c.id,
            package: a.slug.as_str().into(),
            name: c.name,
            summary: c.summary,
            description: a.description.as_str().into(),
            developer: c.developer,
            license: a.license.as_str().into(),
            version: st.own_installed.get(id).unwrap_or(&a.version).as_str().into(),
            size: human(ui, if c.installed { a.package.installed } else { a.package.size }).into(),
            icon: c.icon,
            verified: true,
            installed: c.installed,
            update: c.update,
            is_win: false,
            is_android: false,
            is_own: true,
            site: !a.site.is_empty(),
            builtin: false,
        });
        return;
    }
    if winapps::is_win(id) {
        let Some(a) = st.win_apps.iter().find(|a| a.id == id).cloned() else { return };
        let d = AppDetail {
            id: a.id.as_str().into(),
            package: a.id.as_str().into(),
            name: a.name.as_str().into(),
            summary: a.summary.as_str().into(),
            description: a.description.as_str().into(),
            developer: a.developer.as_str().into(),
            license: a.license.as_str().into(),
            version: a.version.as_str().into(),
            size: localize_size(ui, &a.size).into(),
            icon: win_icon(st, &a),
            verified: a.verified,
            installed: st.win_installed.contains(&a.id),
            update: false,
            is_win: true,
            is_android: false,
            is_own: false,
            site: false,
            builtin: false,
        };
        ui.set_detail_queued(is_queued(&d.id));
        ui.set_detail(d);
        return;
    }
    if androidapps::is_android(id) {
        let Some(a) = st.droid_apps.iter().find(|a| a.id() == id).cloned() else { return };
        let have = st.droid.apps.get(&a.package).cloned();
        let mut description = a.description.clone();
        for w in &a.warnings {
            description.push_str("\n\n⚠ ");
            description.push_str(w);
        }
        let d = AppDetail {
            id: id.into(),
            package: a.package.as_str().into(),
            name: a.name.as_str().into(),
            summary: a.summary.as_str().into(),
            description: description.trim().into(),
            developer: a.developer.as_str().into(),
            license: a.license.as_str().into(),
            version: have.as_ref().map(|v| v.name.clone()).filter(|v| !v.is_empty()).unwrap_or(a.version.clone()).into(),
            size: human(ui, a.size).into(),
            icon: droid_icon(st, &a),
            verified: false,
            installed: have.is_some(),
            update: st.droid.updatable(&a),
            is_win: false,
            is_android: true,
            is_own: false,
            site: false,
            builtin: false,
        };
        ui.set_detail_queued(is_queued(&d.id));
        ui.set_detail(d);
        return;
    }
    if packages::is_pkg(id) {
        let Some(h) = st.pkg_hits.iter().find(|h| h.id == id).cloned() else { return };
        let d = AppDetail {
            id: h.id.as_str().into(),
            package: h.name.as_str().into(),
            name: h.name.as_str().into(),
            summary: h.summary.as_str().into(),
            description: if h.id.starts_with("pkg:aur:") {
                // AUR packages are build scripts anyone can upload; nobody reviews them.
                format!(
                    "{}\n\n{}\n\n{}",
                    h.summary,
                    favor_config::i18n::pick(
                        "⚠ Пакет из AUR: его собирает сценарий автора пакета, и этот сценарий никто не проверяет. Устанавливайте, только если доверяете источнику.",
                        "⚠ An AUR package: it is built by its author's script, and nobody reviews that script. Install it only if you trust the source.",
                        "⚠ Пакет з AUR: його збирає сценарій автора пакета, і цей сценарій ніхто не перевіряє. Встановлюйте, лише якщо довіряєте джерелу.",
                    ),
                    h.url
                )
                .trim()
                .into()
            } else {
                format!("{}\n\n{}", h.summary, h.url).trim().into()
            },
            developer: h.source.as_str().into(),
            license: h.license.as_str().into(),
            version: h.version.as_str().into(),
            size: Default::default(),
            icon: pkg_icon(st),
            verified: false,
            installed: st.pkg_installed.contains(&h.name),
            update: false,
            is_win: false,
            is_android: false,
            is_own: false,
            site: false,
            builtin: false,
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
        package: app.id.as_str().into(),
        name: app.name.as_str().into(),
        summary: app.summary.as_str().into(),
        description: app.description.as_str().into(),
        developer: app.developer.as_str().into(),
        license: app.license.as_str().into(),
        version: inst.as_ref().map(|i| i.version.clone()).filter(|v| !v.is_empty()).unwrap_or(app.version.clone()).into(),
        size: inst.as_ref().map(|i| localize_size(ui, &i.size)).unwrap_or_default().into(),
        icon: icon_for(st, &app),
        verified: app.verified,
        installed: inst.is_some() || flatpak::builtin(id).is_some(),
        update: st.updates.contains(id),
        is_win: false,
        is_android: false,
        is_own: false,
            site: false,
        builtin: inst.is_none() && flatpak::builtin(id).is_some(),
    };
    ui.set_detail_queued(is_queued(&d.id));
    ui.set_detail(d);
}

/// A size as flatpak or the catalogue writes it ("281.0 MB", "512 bytes", "1.2 kB") in the UI
/// language ("281,0 МБ"): the number and its unit are kept, only the spelling changes.
fn localize_size(ui: &StoreWindow, text: &str) -> String {
    // GLib puts a no-break space between them.
    let Some((num, unit)) = text.trim().split_once([' ', '\u{a0}', '\u{202f}']) else { return text.to_string() };
    if num.parse::<f64>().is_err() {
        return text.to_string();
    }
    let label = match unit.trim() {
        "bytes" | "byte" | "B" => ui.get_t_unit_b(),
        "kB" | "KB" | "KiB" => ui.get_t_unit_kb(),
        "MB" | "MiB" => ui.get_t_unit_mb(),
        "GB" | "GiB" => ui.get_t_unit_gb(),
        "TB" | "TiB" => ui.get_t_unit_tb(),
        _ => return text.to_string(),
    };
    let decimal = if ui.get_t_unit_b() != "B" { "," } else { "." };
    format!("{} {label}", num.replace('.', decimal))
}

/// A size in the UI language ("1,5 ТБ"), as Files shows it.
fn human(ui: &StoreWindow, bytes: u64) -> String {
    let b = ui.get_t_unit_b().to_string();
    let decimal = if b != "B" { ',' } else { '.' };
    let u = [b, ui.get_t_unit_kb().into(), ui.get_t_unit_mb().into(), ui.get_t_unit_gb().into(), ui.get_t_unit_tb().into()];
    favor_fileops::fsops::human_size_localized(bytes, &[&u[0], &u[1], &u[2], &u[3], &u[4]], decimal)
}

/// Flatpak errors in words a person understands (the raw text stays in the log).
fn friendly_error(raw: &str) -> String {
    let l = raw.to_lowercase();
    if l.contains("min-free-space") || l.contains("no space left") {
        favor_config::i18n::pick("Недостаточно места на диске.", "Not enough disk space.", "Недостатньо місця на диску.").into()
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
    let win_list = STATE.with(|s| s.borrow().win_apps.clone());
    let own_list = STATE.with(|s| s.borrow().own_apps.clone());
    std::thread::spawn(move || {
        // What is installed is local and quick: shown at once. Pending updates ask the remote
        // (seconds, or the network timeout): until now every installed app said "Install" so long.
        let installed = flatpak::installed();
        let pkgs = packages::installed();
        let win_inst = winapps::installed_ids(&win_list);
        let own_inst = ownapps::installed(&own_list);
        let free = flatpak::free_bytes(&flatpak::installation_dir());
        let w = weak.clone();
        let _ = slint::invoke_from_event_loop(move || {
            let Some(ui) = w.upgrade() else { return };
            STATE.with(|s| {
                let mut st = s.borrow_mut();
                st.installed = installed.into_iter().map(|i| (i.id.clone(), i)).collect();
                st.pkg_installed = pkgs;
                st.win_installed = win_inst;
                st.own_installed = own_inst;
            });
            ui.set_free_space(free.map(|f| human(&ui, f)).unwrap_or_default().into());
            show_list(&ui);
        });
        let updates = flatpak::updates();
        let _ = slint::invoke_from_event_loop(move || {
            let Some(ui) = weak.upgrade() else { return };
            STATE.with(|s| s.borrow_mut().updates = updates.into_iter().collect());
            show_list(&ui);
        });
    });
}

/// What Android has now, in the background.
fn reload_droid(ui: &StoreWindow) {
    let weak = ui.as_weak();
    std::thread::spawn(move || {
        let now = androidapps::installed();
        let _ = weak.upgrade_in_event_loop(move |ui| {
            STATE.with(|s| s.borrow_mut().droid = now);
            show_list(&ui);
        });
    });
}

/// The catalogue of Android programs: the kept one at once, a new one when it is a day old and
/// the person uses Android (`wanted`: opened the section) — it is a 25 MB download.
fn load_droid_catalogue(ui: &StoreWindow, lang: String, wanted: bool) {
    if STATE.with(|s| std::mem::replace(&mut s.borrow_mut().droid_loading, true)) {
        return;
    }
    let weak = ui.as_weak();
    std::thread::spawn(move || {
        let (known, stale) = androidapps::cached(&lang);
        let now = androidapps::installed();
        let fetch = stale && (wanted || now.android);
        let have = known.is_some();
        let apps = known.as_ref().map(|c| c.apps.clone()).unwrap_or_default();
        let _ = weak.upgrade_in_event_loop(move |ui| {
            STATE.with(|s| {
                let mut st = s.borrow_mut();
                st.droid = now;
                st.droid_apps = apps;
            });
            ui.set_android_progress(0.0);
            ui.set_android_notice(if fetch && !have { 1 } else { 0 });
            show_list(&ui);
        });
        let mut shown = 0.0;
        let said = |part: f32| {
            if part - shown >= 0.01 {
                shown = part;
                let _ = weak.upgrade_in_event_loop(move |ui| ui.set_android_progress(part.min(1.0)));
            }
        };
        let got = if fetch { androidapps::refresh(&lang, known.as_ref(), said) } else { Ok(None) };
        let _ = weak.upgrade_in_event_loop(move |ui| {
            STATE.with(|s| {
                let mut st = s.borrow_mut();
                st.droid_loading = false;
                if let Ok(Some(c)) = &got {
                    st.droid_apps = c.apps.clone();
                    st.droid_icons.clear();
                    st.droid_icons_asked.clear();
                }
            });
            match got {
                Err(e) if !have => {
                    ui.set_android_notice(2);
                    ui.set_android_error(e.into());
                }
                Err(e) => eprintln!("[favor-store] {e}"),
                Ok(_) => ui.set_android_notice(0),
            }
            show_list(&ui);
        });
    });
}

/// Our own programs: the catalogue of the last time at once, then the one from the server.
fn load_own_catalogue(ui: &StoreWindow, lang: String) {
    let weak = ui.as_weak();
    std::thread::spawn(move || {
        let show = |apps: Vec<ownapps::App>, last: bool| {
            let here = ownapps::installed(&apps);
            let _ = weak.upgrade_in_event_loop(move |ui| {
                let none = apps.is_empty();
                STATE.with(|s| {
                    let mut st = s.borrow_mut();
                    st.own_apps = apps;
                    st.own_installed = here;
                });
                ui.set_has_own(!none || !last);
                // Nothing to show there: the store opens with the other programs, as it did before.
                if none && last && ui.get_section() == OWN_SECTION {
                    ui.set_section(0);
                }
                show_list(&ui);
            });
        };
        let old = ownapps::cached(&lang);
        show(old.clone(), false);
        let apps = ownapps::fetch(&lang).unwrap_or(old);
        ownapps::fetch_pictures(&apps);
        show(apps, true);
        ownapps::tidy_all();
    });
}

/// Fetches the FavorOS Windows programs catalogue + cached icons in the background.
fn load_win_catalogue(ui: &StoreWindow, lang: String) {
    let weak = ui.as_weak();
    std::thread::spawn(move || {
        let apps = winapps::fetch_catalog(&lang);
        for a in &apps {
            let _ = winapps::fetch_icon(a);
        }
        let win_inst = winapps::installed_ids(&apps);
        let _ = slint::invoke_from_event_loop(move || {
            let Some(ui) = weak.upgrade() else { return };
            STATE.with(|s| {
                let mut st = s.borrow_mut();
                st.win_apps = apps;
                st.win_installed = win_inst;
                st.win_icons.clear();
            });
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
    if winapps::is_win(&id) {
        let Some(app) = STATE.with(|s| s.borrow().win_apps.iter().find(|a| a.id == id).cloned()) else {
            ui.set_busy_id("".into());
            ui.set_error(favor_config::i18n::pick("Программа не найдена в каталоге Windows", "App not found in Windows catalogue", "Програму не знайдено в каталозі Windows").into());
            start_next(ui);
            return;
        };
        std::thread::spawn(move || {
            let report = |e: winapps::Event| {
                let weak = weak.clone();
                let _ = slint::invoke_from_event_loop(move || {
                    let Some(ui) = weak.upgrade() else { return };
                    match e {
                        winapps::Event::Progress(p, what) => {
                            ui.set_busy_progress(p);
                            ui.set_busy_text(what.into());
                        }
                        winapps::Event::Done => {
                            favor_config::sound::play(favor_config::sound::event::COMPLETE);
                            ui.set_busy_id("".into());
                            reload_installed(&ui);
                            start_next(&ui);
                        }
                        winapps::Event::Failed(e) => {
                            ui.set_busy_id("".into());
                            ui.set_error(e.into());
                            reload_installed(&ui);
                            start_next(&ui);
                        }
                    }
                });
            };
            if kind == "remove" {
                winapps::remove(&app, report);
            } else {
                winapps::install(&app, report);
            }
        });
        return;
    }
    if ownapps::is_own(&id) {
        let Some(app) = STATE.with(|s| s.borrow().own_apps.iter().find(|a| a.id() == id).cloned()) else {
            ui.set_busy_id("".into());
            start_next(ui);
            return;
        };
        std::thread::spawn(move || {
            let report = |e: ownapps::Event| {
                let _ = weak.upgrade_in_event_loop(move |ui| {
                    match e {
                        ownapps::Event::Progress(p, what) => {
                            ui.set_busy_progress(p);
                            ui.set_busy_text(what.into());
                            return;
                        }
                        ownapps::Event::Loading(done, of) => {
                            ui.set_busy_progress(done as f32 / of.max(1) as f32 * 0.8);
                            ui.set_busy_text(format!("{} / {}", human(&ui, done), human(&ui, of)).into());
                            return;
                        }
                        ownapps::Event::Done => favor_config::sound::play(favor_config::sound::event::COMPLETE),
                        ownapps::Event::Failed(e) => ui.set_error(e.into()),
                    }
                    ui.set_busy_id("".into());
                    reload_installed(&ui);
                    start_next(&ui);
                });
            };
            if kind == "remove" {
                ownapps::remove(&app, report);
            } else {
                ownapps::install(&app, report);
            }
        });
        return;
    }
    if androidapps::is_android(&id) {
        let Some(app) = STATE.with(|s| s.borrow().droid_apps.iter().find(|a| a.id() == id).cloned()) else {
            ui.set_busy_id("".into());
            start_next(ui);
            return;
        };
        std::thread::spawn(move || {
            let report = |e: androidapps::Event| {
                let _ = weak.upgrade_in_event_loop(move |ui| {
                    match e {
                        androidapps::Event::Progress(p, what) => {
                            ui.set_busy_progress(p);
                            ui.set_busy_text(what.into());
                            return;
                        }
                        androidapps::Event::Done => favor_config::sound::play(favor_config::sound::event::COMPLETE),
                        androidapps::Event::Failed(e) => ui.set_error(e.into()),
                    }
                    ui.set_busy_id("".into());
                    reload_droid(&ui);
                    start_next(&ui);
                });
            };
            if kind == "remove" {
                androidapps::remove(&app, report);
            } else {
                androidapps::install(&app, report);
            }
        });
        return;
    }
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
        ui.on_select_section(move |section| {
            if let Some(ui) = weak.upgrade() {
                STATE.with(|s| s.borrow_mut().detail = None);
                show_list(&ui);
                if section == ANDROID_SECTION {
                    ui.invoke_load_android();
                }
            }
        });
    }
    {
        let weak = ui.as_weak();
        ui.on_select_android_part(move |_| {
            if let Some(ui) = weak.upgrade() {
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
            if let Some(f) = free.filter(|f| *f < flatpak::MIN_FREE_BYTES && !has_runtime && !androidapps::is_android(&id) && !ownapps::is_own(&id)) {
                ui.set_error(format!("{} < 2 {}", human(&ui, f), ui.get_t_unit_gb()).into());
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
            let Some(ui) = weak.upgrade() else { return };
            let (own, flatpaks, droids) = STATE.with(|s| {
                let st = s.borrow();
                let own: Vec<String> = st.own_apps.iter().filter(|a| own_update(&st, a)).map(|a| a.id()).collect();
                (own, !st.updates.is_empty(), droid_updates(&st))
            });
            for id in own {
                run_transaction(&ui, id, "install");
            }
            if flatpaks {
                run_transaction(&ui, "*".into(), "update");
            }
            for a in droids {
                run_transaction(&ui, a.id(), "install");
            }
        });
    }
    ui.on_open_site(|id| {
        if let Some(app) = STATE.with(|s| s.borrow().own_apps.iter().find(|a| a.id() == id.as_str()).cloned()) {
            ownapps::open_site(&app);
        }
    });
    {
        let weak = ui.as_weak();
        ui.on_launch(move |id| {
            let Some(ui) = weak.upgrade() else { return };
            let r = if ownapps::is_own(&id) {
                match STATE.with(|s| s.borrow().own_apps.iter().find(|a| a.id() == id.as_str()).cloned()) {
                    Some(app) => ownapps::launch(&app),
                    None => return,
                }
            } else if winapps::is_win(&id) {
                match STATE.with(|s| s.borrow().win_apps.iter().find(|a| a.id == id.as_str()).cloned()) {
                    Some(app) => winapps::launch(&app),
                    None => Err("Windows app not found".into()),
                }
            } else if androidapps::is_android(&id) {
                match STATE.with(|s| s.borrow().droid_apps.iter().find(|a| a.id() == id.as_str()).cloned()) {
                    Some(app) => androidapps::launch(&app),
                    None => return,
                }
            } else if packages::is_pkg(&id) {
                let (weak, asked) = (weak.clone(), id.to_string());
                std::thread::spawn(move || {
                    if let Some(why) = packages::why_not(&asked) {
                        let _ = weak.upgrade_in_event_loop(move |ui| ui.set_error(why.into()));
                    }
                });
                packages::launch(&id)
            } else if let Some(argv) =
                flatpak::builtin(&id).filter(|_| STATE.with(|s| !s.borrow().installed.contains_key(id.as_str())))
            {
                std::process::Command::new(&argv[0])
                    .args(&argv[1..])
                    .stdin(std::process::Stdio::null())
                    .spawn()
                    .map(|_| ())
                    .map_err(|e| e.to_string())
            } else {
                flatpak::launch(&id)
            };
            if let Err(e) = r {
                ui.set_error(e.into());
            }
        });
    }
}

/// The Flathub app a `.flatpakref` file (path or file:// address) names. Other remotes are
/// not added from a file: such a file opens nothing.
fn flatpakref_app(arg: &str) -> Option<String> {
    let path = favor_fileops::xbel::file_uri_to_path(arg).unwrap_or_else(|| arg.into());
    if path.extension().and_then(|e| e.to_str()) != Some("flatpakref") {
        return None;
    }
    let text = std::fs::read_to_string(&path).ok()?;
    let field = |k: &str| {
        text.lines().find_map(|l| l.trim().strip_prefix(k).map(|v| v.trim_start_matches([' ', '=']).trim().to_string()))
    };
    let url = field("Url")?;
    let id = field("Name")?;
    let flathub = url.starts_with("https://dl.flathub.org/") || url.starts_with("https://flathub.org/");
    let valid = id.split('.').count() >= 3
        && id.chars().all(|c| c.is_ascii_alphanumeric() || matches!(c, '.' | '_' | '-'));
    (flathub && valid).then_some(id)
}

fn main() -> Result<(), Box<dyn std::error::Error>> {
    // Started without rights (from the browser, say): the shell starts it again as the system.
    if favor_config::open_request::handed_over("favor-store", &std::env::args().collect::<Vec<_>>()) {
        return Ok(());
    }
    favor_ui::prefer_software_renderer();
    let args: Vec<String> = std::env::args().collect();
    if let Some(i) = args.iter().position(|a| a == "--screenshots") {
        let dir = args.get(i + 1).cloned().unwrap_or_else(|| ".".into());
        return shots::render_all(&dir, args.get(i + 2).cloned(), args.get(i + 3).cloned());
    }

    // A .deb / .rpm / Arch package given to the store (chosen as the program for it in a
    // browser): the package window installs those.
    if let Some(pkg) = args.iter().skip(1).map(|a| a.strip_prefix("file://").unwrap_or(a)).find(|a| favor_fileops::apps::is_linux_package(std::path::Path::new(a))) {
        if favor_fileops::apps::install_linux_package(std::path::Path::new(pkg)).is_ok() {
            return Ok(());
        }
    }

    let root = favor_config::favor_root();
    let settings = favor_config::Settings::load(&root);
    let ui = StoreWindow::new()?;
    favor_ui::init_app("favor-store", &settings.locale.language);
    let weak = ui.as_weak();
    favor_ui::on_back(move || {
        weak.upgrade().is_some_and(|ui| {
            let inside = ui.get_detail_open();
            ui.set_detail_open(false);
            inside
        })
    });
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
    ui.set_free_space(status.free.map(|f| human(&ui, f)).unwrap_or_default().into());
    wire(&ui);
    {
        let weak = ui.as_weak();
        let lang = settings.locale.language.clone();
        ui.on_refresh(move || {
            if let Some(ui) = weak.upgrade() {
                load_catalogue(&ui, lang.clone(), true);
                load_own_catalogue(&ui, lang.clone());
                load_win_catalogue(&ui, lang.clone());
                load_droid_catalogue(&ui, lang.clone(), ui.get_section() == ANDROID_SECTION);
            }
        });
    }
    {
        let weak = ui.as_weak();
        let lang = settings.locale.language.clone();
        ui.on_load_android(move || {
            if let Some(ui) = weak.upgrade() {
                load_droid_catalogue(&ui, lang.clone(), true);
            }
        });
    }
    load_own_catalogue(&ui, settings.locale.language.clone());
    load_droid_catalogue(&ui, settings.locale.language.clone(), false);
    load_win_catalogue(&ui, settings.locale.language.clone());
    // `favor-store app.flatpakref` (Files, a browser download): that app's page.
    if let Some(id) = args.iter().skip(1).find_map(|a| flatpakref_app(a)) {
        ui.invoke_open_app(id.into());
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
        // The kept catalogue of Android programs, or a fresh one (needs the network).
        let droid = androidapps::cached("ru").0.map_or_else(|| androidapps::refresh("ru", None, |_| ()), |c| Ok(Some(c)));
        match droid {
            Ok(c) => STATE.with(|s| {
                let mut st = s.borrow_mut();
                st.droid_apps = c.map(|c| c.apps).unwrap_or_default();
                let shown: Vec<androidapps::App> = [0, 2].iter().flat_map(|p| androidapps::list(&st.droid_apps, *p, 24)).cloned().collect();
                androidapps::fetch_icons(&shown);
                eprintln!("android: {} apps", st.droid_apps.len());
                st.droid.apps.insert("org.videolan.vlc".into(), androidapps::Version { name: "3.6".into(), code: 1 });
            }),
            Err(e) => eprintln!("android: {e}"),
        }
        // Our own programs, when there is a server to ask (FAVOR_UPDATE_SERVER may be file://…).
        let own = ownapps::unsigned("ru");
        ownapps::fetch_pictures(&own);
        ui.set_has_own(!own.is_empty());
        STATE.with(|s| s.borrow_mut().own_apps = own);
        ui.set_free_space("41.7 GB".into());
        eprintln!("catalogue: {n} apps");
        wire(&ui);
        let (w, h) = favor_ui::shot_size(1180, 760);
        window.set_size(slint::PhysicalSize::new(w, h));
        if std::env::var_os("FAVOR_TOUCH").is_some() {
            ui.global::<Theme>().set_touch(true);
            ui.global::<Theme>().set_finger(1.0);
        }
        ui.show()?;
        let shots: [(&str, i32, &str, Option<&str>, bool); 15] = [
            ("own", OWN_SECTION, "", None, true),
            ("own-light", OWN_SECTION, "", None, false),
            ("own-installing", OWN_SECTION, "", None, true),
            ("own-update", OWN_SECTION, "", None, true),
            ("own-app", OWN_SECTION, "", Some("favor:favor-cut"), true),
            ("updates", UPDATES_SECTION, "", None, true),
            ("explore", 0, "", None, true),
            ("games", 2, "", None, true),
            ("search", 0, "редактор", None, true),
            ("detail", 0, "", Some("com.github.tchx84.Flatseal"), true),
            ("installed-light", INSTALLED_SECTION, "", None, false),
            ("android", ANDROID_SECTION, "", None, true),
            ("android-light", ANDROID_SECTION, "", None, false),
            ("android-app", ANDROID_SECTION, "", Some("android:org.videolan.vlc"), true),
            ("installing", 0, "", Some("org.blender.Blender"), true),
        ];
        for (name, section, query, detail, dark) in shots {
            ui.set_dark(dark);
            ui.set_section(section);
            ui.set_query(query.into());
            ui.set_detail_open(false);
            ui.set_busy_id("".into());
            STATE.with(|s| {
                let mut st = s.borrow_mut();
                st.detail = None;
                st.own_installed = if matches!(name, "own-update" | "updates") { HashMap::from([("favor:favor-cut".into(), "0.9".into())]) } else { HashMap::new() };
            });
            show_list(&ui);
            if name == "own-installing" {
                ui.set_busy_id("favor:favor-cut".into());
                ui.set_busy_progress(0.42);
                ui.set_busy_text(format!("{} / {}", human(&ui, 94 << 20), human(&ui, 179 << 20)).into());
            }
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
