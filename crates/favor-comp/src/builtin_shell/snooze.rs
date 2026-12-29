//! What the open card of a notification asks for: the note sleeps for a while and comes back as a
//! new one (`SnoozeHelper`), its program goes quiet or is not heard of at all.

use std::collections::HashSet;
use std::time::SystemTime;

use favor_shell::control::CalendarAction;

use super::*;

/// A sleep of the device is not counted by timers: at the latest this long after it a note is looked for.
const LOOKS: Duration = Duration::from_secs(60);

pub(super) struct Snoozed {
    pub note: NotifyNote,
    until: SystemTime,
}

/// They sleep on after a restart (`SnoozeHelper` keeps them with the policy): when each wakes, in
/// seconds since 1970, its id and when it came. What it says is with the daemon.
fn kept_file() -> Option<PathBuf> {
    let base = std::env::var_os("XDG_STATE_HOME").map(PathBuf::from).or_else(|| Some(PathBuf::from(std::env::var_os("HOME")?).join(".local/state")))?;
    Some(base.join("favoros/notes-snoozed"))
}

fn since_epoch(t: SystemTime) -> u64 {
    t.duration_since(SystemTime::UNIX_EPOCH).unwrap_or_default().as_secs()
}

impl<BackendData: Backend + 'static> FavorState<BackendData> {
    fn keep_snoozed(&self) {
        let Some(file) = kept_file() else { return };
        // Notes of the shell itself end with it.
        let lines = self.builtin_shell.snoozed.iter().filter(|s| !self.builtin_shell.local_update_notices.contains_key(&s.note.id));
        let text: String = lines.map(|s| format!("{} {} {}\n", since_epoch(s.until), s.note.id, s.note.time)).collect();
        let done = if text.is_empty() {
            std::fs::remove_file(&file).or_else(|e| if e.kind() == std::io::ErrorKind::NotFound { Ok(()) } else { Err(e) })
        } else {
            file.parent().map_or(Ok(()), std::fs::create_dir_all).and_then(|()| std::fs::write(&file, text))
        };
        if let Err(err) = done {
            tracing::warn!("keeping the notifications that sleep: {err}");
        }
    }

    /// The daemon tells what it has after a start: those put to sleep before it sleep on.
    pub(super) fn snooze_as_before(&mut self, notes: &[NotifyNote]) {
        let Some(text) = kept_file().and_then(|f| std::fs::read_to_string(f).ok()) else { return };
        let now = SystemTime::now();
        for line in text.lines() {
            let mut n = line.split(' ').map(|w| w.parse::<u64>().ok());
            let (Some(Some(until)), Some(Some(id)), Some(Some(time))) = (n.next(), n.next(), n.next()) else { continue };
            let until = SystemTime::UNIX_EPOCH + Duration::from_secs(until);
            let Some(note) = notes.iter().find(|n| u64::from(n.id) == id && n.time == time) else { continue };
            if until > now && !self.builtin_shell.snoozed.iter().any(|s| s.note.id == note.id) {
                self.builtin_shell.snoozed.push(Snoozed { note: note.clone(), until });
            }
        }
        self.snooze_waits();
    }

    /// The list goes away with a card that says how long its note sleeps.
    pub(super) fn snooze_closing_list(&mut self) {
        if let Some(CalendarAction::Snooze { ids, minutes }) = self.builtin_shell.calendar.as_mut().and_then(|c| c.take_snooze()) {
            self.snooze_notes(&ids, minutes);
        }
    }

    pub(super) fn snooze_notes(&mut self, ids: &[u32], minutes: u32) {
        let now: Duration = self.clock.now().into();
        let until = SystemTime::now() + Duration::from_secs(u64::from(minutes) * 60);
        for id in ids {
            let Some(note) = self.builtin_shell.notify_history.get(*id).cloned() else { continue };
            self.builtin_shell.notify_history.put_to_sleep(*id);
            self.builtin_shell.banner_queue.close_remote(*id, now);
            self.builtin_shell.lock_notes.retain(|n| n != id);
            self.builtin_shell.snoozed.push(Snoozed { note, until });
        }
        self.sync_calendar_notices();
        self.sync_lock_notes();
        self.sync_banners_and_timer();
        self.snooze_waits();
    }

    pub(super) fn snooze_waits(&mut self) {
        self.keep_snoozed();
        if let Some(old) = self.builtin_shell.snooze_timer.take() {
            self.handle.remove(old);
        }
        let Some(next) = self.builtin_shell.snoozed.iter().map(|s| s.until).min() else { return };
        let wait = next.duration_since(SystemTime::now()).unwrap_or_default().min(LOOKS);
        self.builtin_shell.snooze_timer = self
            .handle
            .insert_source(Timer::from_duration(wait), |_, _, state| {
                state.builtin_shell.snooze_timer = None;
                state.wake_snoozed(SystemTime::now());
                TimeoutAction::Drop
            })
            .ok();
    }

    /// Those whose time has come are told about as if they had just arrived.
    pub fn wake_snoozed(&mut self, now: SystemTime) {
        let (up, still): (Vec<_>, Vec<_>) = std::mem::take(&mut self.builtin_shell.snoozed).into_iter().partition(|s| s.until <= now);
        self.builtin_shell.snoozed = still;
        for s in up {
            match self.builtin_shell.local_update_notices.remove(&s.note.id) {
                Some(kind) => {
                    let n = s.note;
                    self.post_local_system_note(kind, n.app, &n.icon, n.summary, n.body, n.actions, n.urgency, n.timeout_ms, n.time);
                }
                None => self.handle_notify_client_event(NotifyClientEvent::Show(s.note)),
            }
        }
        self.snooze_waits();
    }

    /// A note that is not shown: it sleeps (a new text of it waits too), or its program is off.
    pub(super) fn note_is_kept_back(&mut self, note: &NotifyNote) -> bool {
        if self.wm.settings.notifications.rule(&note.app).off {
            if let Some(client) = self.builtin_shell.notify_client.as_ref() {
                client.dismiss(note.id);
            }
            return true;
        }
        match self.builtin_shell.snoozed.iter_mut().find(|s| s.note.id == note.id) {
            Some(s) => {
                s.note = note.clone();
                self.keep_snoozed();
                true
            }
            None => false,
        }
    }

    /// A press beside the banners closes the open card of one.
    pub(crate) fn banner_guts_pressed(&mut self, at: Point<f64, Logical>) {
        if self.builtin_shell.banner_guts.is_none() {
            return;
        }
        let on_it = matches!(self.surface_under(at), Some((crate::focus::PointerFocusTarget::ShellLayer(ShellLayerId::Banner), _)));
        if let Some(bn) = self.builtin_shell.banner.as_ref().filter(|_| !on_it) {
            bn.close_guts();
            self.queue_shell_actions();
            self.mark_dirty();
        }
    }

    fn change_note_rule(&mut self, id: u32, change: impl FnOnce(&mut favor_config::NotifyRule)) -> Option<String> {
        let app = self.builtin_shell.notify_history.get(id)?.app.clone();
        let mut rule = self.wm.settings.notifications.rule(&app);
        change(&mut rule);
        self.wm.settings.notifications.set_rule(&app, rule);
        if let Err(err) = self.wm.save_settings() {
            tracing::warn!("saving the rule of a program: {err}");
        }
        Some(app)
    }

    /// Without a sound it only waits in the list (`IMPORTANCE_LOW`).
    pub(super) fn note_program_loud(&mut self, id: u32, loud: bool) {
        self.change_note_rule(id, |r| (r.sound, r.banners) = (loud, loud));
        self.sync_calendar_notices();
    }

    pub(super) fn note_program_off(&mut self, id: u32) {
        let Some(app) = self.change_note_rule(id, |r| r.off = true) else { return };
        let gone: Vec<u32> = self.builtin_shell.notify_history.items().iter().filter(|n| n.app.eq_ignore_ascii_case(&app)).map(|n| n.id).collect();
        self.builtin_shell.snoozed.retain(|s| !s.note.app.eq_ignore_ascii_case(&app));
        self.snooze_waits();
        for id in gone {
            self.handle_calendar_action(CalendarAction::DismissNotice(id));
        }
        self.sync_lock_notes();
    }
}

impl BuiltinShell {
    pub fn banner_guts_open(&self) -> bool {
        self.banner_guts.is_some()
    }

    /// What the system itself says; calls and messages follow the rules of a person.
    pub(super) fn notes_without_rules(&self) -> HashSet<u32> {
        let of_system = self.local_update_notices.iter().filter(|(_, k)| !matches!(k, LocalUpdateNotice::MissedCall(_) | LocalUpdateNotice::Sms(_)));
        of_system.map(|(id, _)| *id).chain(self.local_media_notices.keys().copied()).collect()
    }

    /// The notes of the list, the newest first.
    pub fn listed_notes(&self) -> Vec<u32> {
        self.notify_history.items().iter().map(|n| n.id).collect()
    }
}
