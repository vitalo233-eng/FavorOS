//! Settings → Profiles: the cards and the page of one profile. Turning on and off is done by
//! `favor-profiles`, the same as from the panel.

use std::cell::{OnceCell, RefCell};
use std::path::{Path, PathBuf};
use std::rc::Rc;
use std::time::Duration;

use favor_config::{tr, Settings};
use favor_profiles::machine::{Machine, Real};
use favor_profiles::{apply, auto, revert, summary, when};
use slint::{ComponentHandle, ModelRc, SharedString, VecModel};

use crate::profile_edit as edit;
use crate::{ProfileRow, ProfilesUi, SettingsWindow};

pub const PAGE: i32 = 29;

fn on(ui: &SettingsWindow) -> ProfilesUi<'_> {
    ui.global::<ProfilesUi>()
}

fn told(r: Result<Vec<String>, String>) -> Result<(), String> {
    match r? {
        p if p.is_empty() => Ok(()),
        p => Err(partly(&p)),
    }
}

fn partly(problems: &[String]) -> String {
    tr!("Не всё удалось: {}.", "Not everything worked: {}.", "Не все вдалося: {}.", problems.join("; "))
}

struct Page {
    root: PathBuf,
    /// The profile on the page, not saved until something is changed.
    draft: RefCell<favor_config::profiles::ScenarioProfile>,
    lists: edit::Lists,
    save: slint::Timer,
}

fn show(ui: &SettingsWindow, s: &Settings, m: &dyn Machine) {
    let rows: Vec<ProfileRow> = s
        .profiles
        .items
        .iter()
        .map(|p| ProfileRow {
            id: p.id.as_str().into(),
            name: p.shown_name().into(),
            does: ModelRc::new(VecModel::from(summary(p, m).into_iter().map(SharedString::from).collect::<Vec<_>>())),
            when: when(p).join(", ").into(),
            active: s.profiles.active_id == p.id,
        })
        .collect();
    on(ui).set_profiles(ModelRc::new(VecModel::from(rows)));
    on(ui).set_auto_switch(s.profiles.auto_switch);
}

/// Switches in a thread and shows what came of it.
fn switch(ui: &SettingsWindow, root: &Path, to: Option<String>) {
    if on(ui).get_busy() {
        return;
    }
    let s = Settings::load(root);
    on(ui).set_busy(true);
    on(ui).set_busy_id(to.clone().unwrap_or(s.profiles.active_id).into());
    on(ui).set_status("".into());
    let (weak, root) = (ui.as_weak(), root.to_path_buf());
    std::thread::spawn(move || {
        let done = match &to {
            Some(id) => told(apply(&root, &Real, id, false)),
            None => told(revert(&root, &Real)),
        };
        let _ = weak.upgrade_in_event_loop(move |ui| {
            let u = on(&ui);
            u.set_busy(false);
            u.set_bad(done.is_err());
            u.set_status(done.err().unwrap_or_default().into());
            show(&ui, &Settings::load(&root), &Real);
        });
    });
}

fn connect(ui: &SettingsWindow, page: &Rc<Page>) {
    macro_rules! on {
        ($set:ident, |$ui:ident, $p:ident $(, $a:ident : $t:ty)*| $body:block) => {{
            let (weak, $p) = (ui.as_weak(), page.clone());
            on(ui).$set(move |$($a: $t),*| {
                let Some($ui) = weak.upgrade() else { return };
                $body
            });
        }};
    }
    on!(on_toggle, |ui, p, id: SharedString| {
        let on = Settings::load(&p.root).profiles.active_id == id.as_str();
        switch(&ui, &p.root, (!on).then(|| id.to_string()));
    });
    on!(on_auto_toggled, |ui, p, v: bool| {
        let mut s = Settings::load(&p.root);
        s.profiles.auto_switch = v;
        report(&ui, s.save(&p.root));
    });
    on!(on_edit_one, |ui, p, id: SharedString| {
        if let Some(prof) = Settings::load(&p.root).profiles.items.iter().find(|x| x.id == id.as_str()) {
            open(&ui, &p, prof.clone());
        }
    });
    on!(on_create, |ui, p| {
        let taken = Settings::load(&p.root).profiles.items;
        let id = (1..).map(|n| format!("own-{n}")).find(|id| !taken.iter().any(|t| t.id == *id)).unwrap_or_default();
        open(&ui, &p, favor_config::profiles::ScenarioProfile { id, name: tr!("Мой профиль", "My profile", "Мій профіль"), ..Default::default() });
    });
    on!(on_changed, |ui, p| {
        let e = on(&ui).get_edit();
        let right = !e.hours || (auto::minutes(&e.from).is_some() && auto::minutes(&e.to).is_some());
        on(&ui).set_hours_right(right);
        let next = p.lists.to_profile(&e, &p.draft.borrow());
        *p.draft.borrow_mut() = next;
        let (weak, page) = (ui.as_weak(), Rc::downgrade(&p));
        p.save.start(slint::TimerMode::SingleShot, Duration::from_millis(500), move || {
            if let (Some(ui), Some(p)) = (weak.upgrade(), page.upgrade()) {
                save_draft(&ui, &p);
            }
        });
    });
    on!(on_remove, |ui, p| {
        p.save.stop();
        let id = p.draft.borrow().id.clone();
        on(&ui).set_editing(false);
        let (weak, root) = (ui.as_weak(), p.root.clone());
        std::thread::spawn(move || {
            let off = if Settings::load(&root).profiles.active_id == id { told(revert(&root, &Real)) } else { Ok(()) };
            let mut s = Settings::load(&root);
            s.profiles.items.retain(|x| x.id != id);
            let saved = s.save(&root);
            let _ = weak.upgrade_in_event_loop(move |ui| {
                report(&ui, saved);
                if let Err(e) = off {
                    on(&ui).set_bad(true);
                    on(&ui).set_status(e.into());
                }
                show(&ui, &Settings::load(&root), &Real);
            });
        });
    });
}

fn open(ui: &SettingsWindow, page: &Page, p: favor_config::profiles::ScenarioProfile) {
    on(ui).set_edit(page.lists.to_edit(&p));
    *page.draft.borrow_mut() = p;
    on(ui).set_hours_right(true);
    on(ui).set_status("".into());
    on(ui).set_editing(true);
}

fn report(ui: &SettingsWindow, r: std::io::Result<()>) {
    on(ui).set_bad(r.is_err());
    on(ui).set_status(r.err().map(|e| tr!("Не сохранено: {}", "Not saved: {}", "Не збережено: {}", e)).unwrap_or_default().into());
}

fn save_draft(ui: &SettingsWindow, page: &Page) {
    page.save.stop();
    let draft = page.draft.borrow().clone();
    let mut s = Settings::load(&page.root);
    match s.profiles.items.iter_mut().find(|x| x.id == draft.id) {
        Some(x) if *x == draft => return,
        Some(x) => *x = draft.clone(),
        None => s.profiles.items.push(draft.clone()),
    }
    let saved = s.save(&page.root);
    let ok = saved.is_ok();
    report(ui, saved);
    show(ui, &s, &Real);
    // The profile is on: what was changed on its page is seen at once.
    if ok && s.profiles.active_id == draft.id {
        switch(ui, &page.root, Some(draft.id));
    }
}

thread_local! {
    static OPENED: OnceCell<Rc<Page>> = const { OnceCell::new() };
}

/// The lists are made when the page is opened for the first time: they ask the hardware.
pub fn shown(ui: &SettingsWindow, page: i32) {
    if page != PAGE {
        OPENED.with(|o| {
            if let Some(p) = o.get().filter(|p| p.save.running()) {
                save_draft(ui, p);
            }
        });
        on(ui).set_editing(false);
        on(ui).set_asking(false);
        return;
    }
    let root = favor_config::favor_root();
    OPENED.with(|o| {
        o.get_or_init(|| {
            let page = Rc::new(Page { root: root.clone(), draft: Default::default(), lists: edit::Lists::of_this_computer(), save: slint::Timer::default() });
            connect(ui, &page);
            page
        })
        .lists
        .show(ui);
    });
    on(ui).set_status("".into());
    show(ui, &Settings::load(&root), &Real);
}

/// Quick settings, the watcher or another window switched meanwhile.
pub fn follow(ui: &SettingsWindow, s: &Settings) {
    if ui.get_section() == PAGE && !on(ui).get_busy() {
        show(ui, s, &Real);
    }
}

/// What waits to be written, when the window is closed.
pub fn finish(ui: &SettingsWindow) {
    shown(ui, -1);
}

/// "Back" inside the page.
pub fn back(ui: &SettingsWindow) -> bool {
    let inside = on(ui).get_editing();
    if inside {
        on(ui).invoke_back();
    }
    inside
}

pub fn demo_data(ui: &SettingsWindow) {
    let mut s = Settings::default();
    s.profiles.active_id = "night".into();
    s.profiles.auto_switch = true;
    show(ui, &s, &Real);
}
