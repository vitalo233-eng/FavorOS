//! Settings → Notifications → Notification history: what the desktop kept of the last day.

use favor_config::note_log::{self, LoggedNote};
use slint::{ComponentHandle, Image, ModelRc, VecModel};

use crate::{LogApp, LogNote, NotesLogUi, SettingsWindow};

fn local(secs: u64) -> libc::tm {
    // SAFETY: plain C structures filled by the call.
    unsafe {
        let mut t: libc::tm = std::mem::zeroed();
        libc::localtime_r(&(secs as libc::time_t), &mut t);
        t
    }
}

fn when(secs: u64, now: u64) -> String {
    let (t, today) = (local(secs), local(now));
    let time = format!("{:02}:{:02}", t.tm_hour, t.tm_min);
    if (t.tm_year, t.tm_yday) == (today.tm_year, today.tm_yday) { time } else { format!("{:02}.{:02}, {time}", t.tm_mday, t.tm_mon + 1) }
}

/// By program, the one heard of last first (`HistoryLoader`).
fn by_program(notes: &[LoggedNote]) -> Vec<Vec<&LoggedNote>> {
    let mut out: Vec<Vec<&LoggedNote>> = Vec::new();
    for n in notes {
        match out.iter_mut().find(|l| l[0].app.eq_ignore_ascii_case(&n.app)) {
            Some(l) => l.push(n),
            None => out.push(vec![n]),
        }
    }
    out
}

fn model<T: Clone + 'static>(v: Vec<T>) -> ModelRc<T> {
    ModelRc::new(VecModel::from(v))
}

fn show(ui: &SettingsWindow, kept: &note_log::Kept, sleeping: &[(LoggedNote, u64)], now: u64, icon: impl Fn(&LoggedNote) -> Image) {
    let row = |n: &LoggedNote, at: u64| LogNote {
        app: n.app.as_str().into(),
        icon: icon(n),
        title: n.summary.as_str().into(),
        text: n.body.as_str().into(),
        when: when(at, now).into(),
    };
    let p = ui.global::<NotesLogUi>();
    p.set_snoozed(model(sleeping.iter().map(|(n, _)| row(n, n.time)).collect()));
    p.set_dismissed(model(kept.dismissed.iter().map(|n| row(n, n.time)).collect()));
    let apps = by_program(&kept.notes);
    p.set_apps(model(
        apps.iter()
            .map(|l| LogApp { name: l[0].app.as_str().into(), icon: icon(l[0]), notes: model(l.iter().map(|n| row(n, n.time)).collect()) })
            .collect(),
    ));
}

fn now() -> u64 {
    std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).unwrap_or_default().as_secs()
}

fn refresh(ui: &SettingsWindow) {
    let (Some(file), Some(sleeping)) = (note_log::file(), note_log::snoozed_file()) else { return };
    let (weak, lang) = (ui.as_weak(), crate::extras::language());
    std::thread::spawn(move || {
        let now = now();
        let kept = note_log::read(&file, now);
        let sleeping = note_log::snoozed(&sleeping, &kept);
        // The one that sleeps is told about there.
        let menu = if kept.notes.is_empty() { Vec::new() } else { crate::installed::scan(&lang) };
        let _ = weak.upgrade_in_event_loop(move |ui| {
            show(&ui, &kept, &sleeping, now, |n| crate::extras::program_icon(&n.app, &n.desktop, &menu).unwrap_or_default());
        });
    });
}

/// Turned on it begins empty; turned off nothing of it stays, also when no desktop runs.
pub fn changed(ui: &SettingsWindow, on: bool) {
    show(ui, &Default::default(), &[], now(), |_| Image::default());
    if let Some(file) = note_log::file().filter(|_| !on) {
        note_log::forget(&file);
    }
}

pub fn wire(ui: &SettingsWindow) {
    let weak = ui.as_weak();
    ui.global::<NotesLogUi>().on_refresh(move || {
        if let Some(ui) = weak.upgrade() {
            refresh(&ui);
        }
    });
    let weak = ui.as_weak();
    ui.global::<NotesLogUi>().on_of_program(move |name| {
        if let Some(ui) = weak.upgrade() {
            ui.global::<NotesLogUi>().set_open(false);
            ui.set_notify_opened(name);
        }
    });
}

pub fn demo_data(ui: &SettingsWindow) {
    let day = 1_800_000_000;
    let note = |id: u32, app: &str, title: &str, text: &str| LoggedNote {
        id,
        time: day - u64::from(id) * 1700,
        app: app.into(),
        summary: title.into(),
        body: text.into(),
        ..Default::default()
    };
    let notes = vec![
        note(1, "Telegram", "Anna", "The tickets are in the mail, see you at seven."),
        note(2, "Thunderbird", "Invoice 1042", "Due on Friday"),
        note(3, "Telegram", "Family", "Photo"),
        note(4, "FavorOS", "Update installed", ""),
    ];
    let kept = note_log::Kept { dismissed: vec![notes[1].clone(), notes[3].clone()], notes: notes.clone() };
    ui.global::<NotesLogUi>().set_on(true);
    show(ui, &kept, &[(notes[2].clone(), day + 900)], day, |_| Image::default());
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn programs_stand_by_their_last_note() {
        let n = |app: &str, time| LoggedNote { app: app.into(), time, ..Default::default() };
        let notes = [n("B", 9), n("A", 8), n("b", 7), n("C", 1)];
        let l = by_program(&notes);
        assert_eq!(l.iter().map(|l| (l[0].app.as_str(), l.len())).collect::<Vec<_>>(), [("B", 2), ("A", 1), ("C", 1)]);
    }
}
