//! Settings → Apps → a program ("App info" in the menu of its card and of its icon).

use std::cell::RefCell;
use std::time::Duration;

use favor_profiles::comp;
use slint::ComponentHandle;

use crate::{appfacts, installed, AppUi, SettingsWindow};

pub const PAGE: i32 = 37;

thread_local! {
    /// The desktop id of the program shown, and the name its windows have.
    static SHOWN: RefCell<Option<(String, String)>> = const { RefCell::new(None) };
    static LOOK: slint::Timer = slint::Timer::default();
}

/// `windows`: what its windows call themselves, when that is not the id.
pub fn open(ui: &SettingsWindow, id: &str, windows: Option<&str>) {
    if installed::index_of(id).is_none() {
        // Not a program of the menu: the list is what there is to show.
        ui.set_section(installed::PAGE);
        return;
    }
    let changed = SHOWN.with_borrow(|s| s.as_ref().is_none_or(|(was, _)| was != id));
    SHOWN.set(Some((id.to_string(), windows.unwrap_or(id).to_string())));
    installed::push(ui);
    ui.set_app_confirm(-1);
    ui.set_app_error("".into());
    ui.set_section(PAGE);
    read_facts(ui, id, changed);
}

/// Measuring a large program takes a while: the page is there at once, the numbers come later.
fn read_facts(ui: &SettingsWindow, id: &str, clear: bool) {
    let Some(e) = installed::index_of(id).and_then(installed::entry) else { return };
    if clear {
        show_facts(ui, &appfacts::Facts::default());
    }
    ui.global::<AppUi>().set_measuring(e.source != installed::Source::System);
    let weak = ui.as_weak();
    std::thread::spawn(move || {
        let facts = appfacts::read(&e);
        let _ = weak.upgrade_in_event_loop(move |ui| {
            // Another program may be open by now.
            if SHOWN.with_borrow(|s| s.as_ref().is_some_and(|(id, _)| *id == e.id)) {
                ui.global::<AppUi>().set_measuring(false);
                show_facts(&ui, &facts);
            }
        });
    });
}

fn show_facts(ui: &SettingsWindow, f: &appfacts::Facts) {
    let g = ui.global::<AppUi>();
    g.set_size(f.size.map(favor_config::i18n::size).unwrap_or_default().into());
    g.set_version(f.version.as_str().into());
    g.set_limited(f.permissions.is_some());
    g.set_permissions(f.permissions.as_deref().unwrap_or_default().join(", ").into());
}

/// The list of programs was read anew: the page shows the same program, or goes away with it.
pub fn follow(ui: &SettingsWindow) {
    let Some((id, _)) = SHOWN.with_borrow(Clone::clone) else { return };
    let Some((i, row)) = installed::find(ui, &id) else {
        SHOWN.set(None);
        if ui.get_section() == PAGE {
            ui.set_section(installed::PAGE);
        }
        return;
    };
    let g = ui.global::<AppUi>();
    g.set_index(i);
    g.set_name(row.name);
    g.set_source(row.source);
    g.set_icon(row.icon);
    g.set_kind(row.kind);
    g.set_removable(row.removable);
    g.set_compat(row.compat);
    g.set_movable(row.movable);
}

fn windows() -> Vec<u64> {
    let Some((id, name)) = SHOWN.with_borrow(Clone::clone) else { return Vec::new() };
    let all = comp::line(&comp::runtime_dir().join("favor-comp.sock"), "windows").map(|w| comp::parse_windows(&w)).unwrap_or_default();
    all.into_iter().filter(|w| w.app_id.eq_ignore_ascii_case(&name) || w.app_id.eq_ignore_ascii_case(&id)).map(|w| w.id).collect()
}

pub fn shown(ui: &SettingsWindow, page: i32) {
    if page != PAGE {
        LOOK.with(slint::Timer::stop);
        return;
    }
    let weak = ui.as_weak();
    let look = move || {
        if let Some(ui) = weak.upgrade() {
            ui.global::<AppUi>().set_running(!windows().is_empty());
        }
    };
    look();
    LOOK.with(|t| t.start(slint::TimerMode::Repeated, Duration::from_secs(1), look));
}

pub fn wire(ui: &SettingsWindow) {
    ui.global::<AppUi>().on_stop(|| {
        let sock = comp::runtime_dir().join("favor-comp.sock");
        for id in windows() {
            comp::line(&sock, &format!("close {id}"));
        }
    });
    let weak = ui.as_weak();
    ui.on_app_details(move |i| {
        if let (Some(ui), Some(e)) = (weak.upgrade(), installed::entry(i)) {
            open(&ui, &e.id, None);
        }
    });
}

pub fn demo_data(ui: &SettingsWindow) {
    let g = ui.global::<AppUi>();
    g.set_index(2);
    g.set_name("WinBox".into());
    g.set_source("Windows".into());
    g.set_kind(3);
    g.set_removable(true);
    g.set_compat(true);
    g.set_movable(1);
    g.set_running(true);
    g.set_size(favor_config::i18n::size(214_958_080).into());
    g.set_version("4.1".into());
    g.set_limited(true);
    g.set_permissions("Camera, Microphone".into());
}
