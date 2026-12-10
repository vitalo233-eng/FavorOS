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

fn notification_apps() -> Vec<String> {
    let home = std::env::var("HOME").unwrap_or_else(|_| "/root".into());
    let mut v: Vec<String> = std::fs::read_to_string(Path::new(&home).join(".local/state/favor/notification-apps"))
        .unwrap_or_default()
        .lines()
        .map(str::trim)
        .filter(|l| !l.is_empty())
        .map(String::from)
        .collect();
    v.sort_by_key(|a| a.to_lowercase());
    v.dedup();
    v
}

fn push_notify_apps(ui: &SettingsWindow, s: &Settings, apps: &[String]) {
    let rows: Vec<NotifyAppRow> = apps
        .iter()
        .map(|a| NotifyAppRow {
            name: a.as_str().into(),
            banners: !s.notifications.muted_apps.iter().any(|m| m.eq_ignore_ascii_case(a)),
        })
        .collect();
    ui.set_notify_apps(ModelRc::new(VecModel::from(rows)));
}

fn push_default_apps(ui: &SettingsWindow, lang: &str) -> Vec<Vec<String>> {
    let cats = defaultapps::load(&defaultapps::data_dirs(), lang, &defaultapps::mimeapps_path());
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
    ui.set_a11y_large(a.large_text);
    ui.set_a11y_sticky(a.sticky_keys);
    ui.set_a11y_osk(a.screen_keyboard);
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
    a.large_text = ui.get_a11y_large();
    a.sticky_keys = ui.get_a11y_sticky();
    a.screen_keyboard = ui.get_a11y_osk();
    a.screen_reader = ui.get_a11y_reader();
}

pub fn wire(ui: &SettingsWindow, settings: Rc<RefCell<Settings>>, root: PathBuf) {
    ui.set_notify_dnd(query_dnd().unwrap_or(false));
    let apps = Rc::new(notification_apps());
    push_notify_apps(ui, &settings.borrow(), &apps);
    let lang = settings.borrow().locale.language.clone();
    let ids = Rc::new(RefCell::new(push_default_apps(ui, &lang)));

    ui.on_notify_dnd_toggled(set_dnd);
    {
        let (weak, settings, apps, root) = (ui.as_weak(), settings.clone(), apps.clone(), root.clone());
        ui.on_notify_app_toggled(move |i, banners| {
            let Some(ui) = weak.upgrade() else { return };
            let Some(app) = apps.get(i as usize) else { return };
            let mut s = settings.borrow_mut();
            s.notifications.muted_apps.retain(|m| !m.eq_ignore_ascii_case(app));
            if !banners {
                s.notifications.muted_apps.push(app.clone());
            }
            if let Err(e) = s.save(&root) {
                eprintln!("favor-settings: cannot save settings: {e}");
            }
            push_notify_apps(&ui, &s, &apps);
        });
    }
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
            *ids.borrow_mut() = push_default_apps(&ui, &lang);
        });
    }
}
