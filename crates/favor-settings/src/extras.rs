//! Settings pages: Notifications (DND via favor-notifyd, per-app banners), Default apps
//! (`mimeapps.list`) and Multitasking (hot corner, Alt+Tab scope).

use crate::defaultapps;
use crate::{DefaultAppRow, SettingsWindow, NotifyAppRow};
use slint::{ComponentHandle, ModelRc, SharedString, VecModel};
use std::cell::RefCell;
use std::io::{BufRead, BufReader, Write};
use std::os::unix::net::UnixStream;
use std::path::{Path, PathBuf};
use std::rc::Rc;
use std::time::Duration;
use favor_config::Settings;

fn notify_socket() -> PathBuf {
    let dir = std::env::var("XDG_RUNTIME_DIR").unwrap_or_else(|_| "/run/user/0".into());
    PathBuf::from(dir).join("favor-notify.sock")
}

/// Current «Do not disturb» from favor-notifyd (its `subscribe` reply starts with `dnd 0|1`).
fn query_dnd() -> Option<bool> {
    let mut s = UnixStream::connect(notify_socket()).ok()?;
    s.set_read_timeout(Some(Duration::from_millis(300))).ok()?;
    s.write_all(b"subscribe\n").ok()?;
    let mut r = BufReader::new(s);
    for _ in 0..64 {
        let mut line = String::new();
        if r.read_line(&mut line).ok()? == 0 {
            return None;
        }
        if let Some(v) = line.trim().strip_prefix("dnd ") {
            return Some(v.trim() == "1");
        }
    }
    None
}

fn set_dnd(on: bool) {
    if let Ok(mut s) = UnixStream::connect(notify_socket()) {
        let _ = s.set_write_timeout(Some(Duration::from_millis(300)));
        let _ = s.write_all(if on { b"dnd on\n" } else { b"dnd off\n" });
    }
}

/// A program that sent notifications: the shell keeps `name<TAB>desktop file` lines.
fn notification_apps() -> Vec<(String, String)> {
    let home = favor_config::user_home();
    let mut v: Vec<(String, String)> = std::fs::read_to_string(Path::new(&home).join(".local/state/favor/notification-apps"))
        .unwrap_or_default()
        .lines()
        .map(|l| l.split_once('\t').unwrap_or((l, "")))
        .filter(|(name, _)| !name.trim().is_empty())
        // System notifications were sent under the tool's name before they carried "FavorOS".
        .map(|(name, id)| (if name == "favor-ctl" { "FavorOS" } else { name.trim() }.to_string(), id.trim().to_string()))
        .collect();
    v.sort_by_key(|(a, _)| a.to_lowercase());
    v.dedup_by(|b, a| a.0 == b.0);
    v
}

pub fn program_icon(name: &str, id: &str, menu: &[crate::installed::Entry]) -> Option<slint::Image> {
    let e = menu.iter().find(|e| !id.is_empty() && e.id.eq_ignore_ascii_case(id));
    let e = e.or_else(|| menu.iter().find(|e| e.name.eq_ignore_ascii_case(name)))?;
    crate::installed::load_icon(&crate::installed::find_icon(&e.icon)?)
}

fn notify_rows(s: &Settings, apps: &[(String, String)], menu: &[crate::installed::Entry]) -> Vec<NotifyAppRow> {
    apps.iter()
        .map(|(name, id)| {
            let r = s.notifications.rule(name);
            NotifyAppRow {
                name: name.as_str().into(),
                icon: program_icon(name, id, menu).unwrap_or_default(),
                banners: r.banners,
                sound: r.sound,
                lock_screen: r.lock_screen,
                important: r.important,
                shown: !r.off,
            }
        })
        .collect()
}

type DefaultApps = Vec<(Vec<defaultapps::Candidate>, Option<usize>)>;

fn default_apps(lang: &str) -> DefaultApps {
    defaultapps::load(&defaultapps::data_dirs(), lang, &defaultapps::mimeapps_path())
}

fn push_default_apps(ui: &SettingsWindow, cats: DefaultApps) -> Vec<Vec<String>> {
    let mut ids = Vec::new();
    let rows: Vec<DefaultAppRow> = cats
        .into_iter()
        .map(|(cands, cur)| {
            ids.push(cands.iter().map(|c| c.id.clone()).collect());
            DefaultAppRow {
                items: ModelRc::new(VecModel::from(cands.iter().map(|c| SharedString::from(c.name.as_str())).collect::<Vec<_>>())),
                current: cur.map(|c| c as i32).unwrap_or(-1),
            }
        })
        .collect();
    ui.set_default_apps(ModelRc::new(VecModel::from(rows)));
    ids
}

/// Examples for pictures of the page.
pub fn demo_data(ui: &SettingsWindow) {
    let row = |name: &str, banners, sound, important| NotifyAppRow {
        name: name.into(),
        icon: Default::default(),
        banners,
        sound,
        lock_screen: true,
        important,
        shown: true,
    };
    let rows = vec![row("Discord", true, false, false), row("Telegram", true, true, true), row("Thunderbird", false, true, false)];
    ui.set_notify_apps(ModelRc::new(VecModel::from(rows)));
    ui.set_notify_opened("Telegram".into());
}

pub fn load(ui: &SettingsWindow, s: &Settings) {
    ui.set_hot_corner(s.desktop.hot_corner);
    ui.set_hot_corner_pressure(s.desktop.hot_corner_pressure.min(100) as f32);
    let c = s.desktop.hot_corners;
    let v: Vec<i32> = [c.top_left, c.top_right, c.bottom_left, c.bottom_right].iter().map(|a| a.index() as i32).collect();
    ui.set_hot_corners(ModelRc::new(VecModel::from(v)));
    ui.set_overview_show_minimized(s.desktop.overview_show_minimized);
    ui.set_switcher_current(s.desktop.switcher_current_workspace);
    let a = &s.accessibility;
    ui.set_a11y_magnifier(a.magnifier);
    ui.set_a11y_zoom(a.magnifier_zoom as f32);
    ui.set_a11y_contrast(a.high_contrast);
    ui.set_a11y_sticky(a.sticky_keys);
    ui.set_a11y_osk(a.screen_keyboard);
    ui.set_a11y_osk_auto(a.screen_keyboard_auto);
    ui.set_a11y_osk_words(a.keyboard_suggestions);
    ui.set_a11y_osk_correct(a.keyboard_correction);
    ui.set_a11y_osk_glide(a.keyboard_glide);
    ui.set_a11y_reader(a.screen_reader);
    ui.set_a11y_reader_available(["/usr/bin/espeak-ng", "/usr/bin/espeak"].iter().any(|p| std::path::Path::new(p).exists()));
}

pub fn store(ui: &SettingsWindow, s: &mut Settings) {
    s.desktop.hot_corner = ui.get_hot_corner();
    s.desktop.hot_corner_pressure = ui.get_hot_corner_pressure().round().clamp(0.0, 100.0) as u32;
    use slint::Model;
    let m = ui.get_hot_corners();
    let at = |i: usize| favor_config::HotAction::from_index(m.row_data(i).unwrap_or(0).max(0) as usize);
    s.desktop.hot_corners = favor_config::HotCorners { top_left: at(0), top_right: at(1), bottom_left: at(2), bottom_right: at(3) };
    s.desktop.overview_show_minimized = ui.get_overview_show_minimized();
    s.desktop.switcher_current_workspace = ui.get_switcher_current();
    let a = &mut s.accessibility;
    a.magnifier = ui.get_a11y_magnifier();
    a.magnifier_zoom = ((ui.get_a11y_zoom() as f64) * 4.0).round() / 4.0;
    a.high_contrast = ui.get_a11y_contrast();
    a.sticky_keys = ui.get_a11y_sticky();
    a.screen_keyboard = ui.get_a11y_osk();
    a.screen_keyboard_auto = ui.get_a11y_osk_auto();
    a.keyboard_suggestions = ui.get_a11y_osk_words();
    a.keyboard_correction = ui.get_a11y_osk_correct();
    a.keyboard_glide = ui.get_a11y_osk_glide();
    a.screen_reader = ui.get_a11y_reader();
}

/// What the pages of notifications and of programs show, read when they are opened.
struct Shown {
    settings: Rc<RefCell<Settings>>,
    lang: String,
    rows: Rc<VecModel<NotifyAppRow>>,
    ids: Rc<RefCell<Vec<Vec<String>>>>,
    read: RefCell<Vec<i32>>,
}

thread_local! {
    static SHOWN: RefCell<Option<Rc<Shown>>> = const { RefCell::new(None) };
}

/// The language the page of programs is read in.
pub fn language() -> String {
    SHOWN.with(|s| s.borrow().as_ref().map_or(String::new(), |s| s.lang.clone()))
}

pub fn shown(ui: &SettingsWindow, page: i32) {
    let Some(s) = SHOWN.with(|s| s.borrow().clone()) else { return };
    if ![15, 16].contains(&page) || s.read.borrow().contains(&page) {
        return;
    }
    s.read.borrow_mut().push(page);
    let (weak, lang) = (ui.as_weak(), s.lang.clone());
    std::thread::spawn(move || {
        if page == 16 {
            let cats = default_apps(&lang);
            let _ = weak.upgrade_in_event_loop(move |ui| {
                if let Some(s) = SHOWN.with(|s| s.borrow().clone()) {
                    *s.ids.borrow_mut() = push_default_apps(&ui, cats);
                }
            });
            return;
        }
        let dnd = query_dnd().unwrap_or(false);
        let apps = notification_apps();
        let menu = if apps.is_empty() { Vec::new() } else { crate::installed::scan(&lang) };
        let _ = weak.upgrade_in_event_loop(move |ui| {
            ui.set_notify_dnd(dnd);
            if let Some(s) = SHOWN.with(|s| s.borrow().clone()) {
                s.rows.set_vec(notify_rows(&s.settings.borrow(), &apps, &menu));
            }
        });
    });
}

pub fn wire(ui: &SettingsWindow, settings: Rc<RefCell<Settings>>, root: PathBuf) {
    let lang = settings.borrow().locale.language.clone();
    let ids: Rc<RefCell<Vec<Vec<String>>>> = Rc::default();
    let (scripts_edit, for_scripts, scripts_root) = (settings.borrow().apps.scripts_edit, settings.clone(), root.clone());

    ui.on_notify_dnd_toggled(set_dnd);
    let rows: Rc<VecModel<NotifyAppRow>> = Rc::default();
    ui.set_notify_apps(ModelRc::from(rows.clone()));
    let shown = Shown { settings: settings.clone(), lang: lang.clone(), rows: rows.clone(), ids: ids.clone(), read: RefCell::default() };
    SHOWN.with(|s| *s.borrow_mut() = Some(Rc::new(shown)));
    ui.set_notify_lock_screen(settings.borrow().notifications.lock_screen as i32);
    ui.set_notify_snooze(settings.borrow().notifications.snooze);
    let settings_history = settings.borrow().notifications.history;
    let change = move |f: &dyn Fn(&mut favor_config::Notifications)| {
        let mut s = settings.borrow_mut();
        f(&mut s.notifications);
        if let Err(e) = s.save(&root) {
            eprintln!("favor-settings: cannot save settings: {e}");
        }
    };
    {
        let change = change.clone();
        ui.on_notify_lock_screen_chosen(move |i| {
            use favor_config::LockNotes::*;
            change(&|n| n.lock_screen = [Off, Names, Full][i.clamp(0, 2) as usize]);
        });
    }
    {
        let change = change.clone();
        ui.on_notify_snooze_toggled(move |on| change(&|n| n.snooze = on));
    }
    ui.global::<crate::NotesLogUi>().set_on(settings_history);
    {
        let (change, weak) = (change.clone(), ui.as_weak());
        ui.global::<crate::NotesLogUi>().on_toggled(move |on| {
            change(&|n| n.history = on);
            if let Some(ui) = weak.upgrade() {
                crate::notes_log::changed(&ui, on);
            }
        });
    }
    ui.on_notify_app_changed(move |i, row| {
        let (banners, sound, lock_screen, important) = (row.banners, row.sound, row.lock_screen, row.important);
        let off = !row.shown;
        change(&|n| n.set_rule(&row.name, favor_config::NotifyRule { banners, sound, lock_screen, important, off }));
        // The row stays the same element: what is open stays open.
        slint::Model::set_row_data(&*rows, i as usize, row);
    });
    ui.set_scripts_open(scripts_edit as i32);
    ui.on_scripts_open_chosen(move |i| {
        let mut s = for_scripts.borrow_mut();
        s.apps.scripts_edit = i == 1;
        if let Err(e) = s.save(&scripts_root) {
            eprintln!("favor-settings: cannot save settings: {e}");
        }
    });
    {
        let (weak, ids) = (ui.as_weak(), ids.clone());
        ui.on_default_app_chosen(move |cat, idx| {
            let Some(ui) = weak.upgrade() else { return };
            let id = ids.borrow().get(cat as usize).and_then(|v| v.get(idx as usize)).cloned();
            if let Some(id) = id {
                if let Err(e) = defaultapps::choose(&defaultapps::mimeapps_path(), cat as usize, &id) {
                    eprintln!("favor-settings: cannot write mimeapps.list: {e}");
                }
            }
            *ids.borrow_mut() = push_default_apps(&ui, default_apps(&lang));
        });
    }
}
