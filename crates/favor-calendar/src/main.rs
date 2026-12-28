//! FavorOS Calendar. `favor-calendar` opens the window; `favor-calendar --remind` is the
//! background part that rings the reminders (started at sign-in by an autostart entry that the
//! window itself puts in `~/.config/autostart`). `--screenshots DIR` draws pictures without a display.

use std::cell::{Cell, RefCell};
use std::path::{Path, PathBuf};
use std::rc::Rc;
use std::sync::mpsc;
use std::time::Duration;

use favor_calendar::*;
use favor_config::tr;
use favor_ui::{clock, zones};
use slint::{ComponentHandle, Model, ModelRc, SharedString, VecModel};

slint::include_modules!();

const AUTOSTART_FILE: &str = "favor-calendar-reminders.desktop";
const MAX_ICS_BYTES: u64 = 8 * 1024 * 1024;

fn lang() -> &'static str {
    favor_config::i18n::lang()
}

fn init_viewer_zone() {
    let s = favor_config::Settings::load(&favor_config::favor_root());
    set_viewer_zone(&s.locale.timezone);
}

fn today() -> Ymd {
    local_at(now_unix_secs(), "").0
}

fn zone_name(zone: &str) -> String {
    if zone.is_empty() {
        return tr!("Моё время", "My clock", "Мій час");
    }
    zones::all().iter().find(|z| z.id == zones::canonical(zone)).map(|z| z.name(lang()).to_string()).unwrap_or_else(|| zone.to_string())
}

fn date_time(d: Ymd) -> clock::DateTime {
    clock::DateTime { year: d.y, month: d.m, day: d.d, weekday: d.weekday(), hour: 0, minute: 0, second: 0 }
}

// ---------------------------------------------------------------- reminders (background part)

fn gvariant_str(s: &str) -> String {
    let mut out = String::from("'");
    for c in s.chars() {
        match c {
            '\'' | '\\' => {
                out.push('\\');
                out.push(c);
            }
            '\n' => out.push_str("\\n"),
            c if c.is_control() => {}
            c => out.push(c),
        }
    }
    out.push('\'');
    out
}

/// One notification through the session's notification service (favor-notifyd).
fn notify(title: &str, body: &str) -> bool {
    let ok = std::process::Command::new("gdbus")
        .args(["call", "--session", "--dest", "org.freedesktop.Notifications", "--object-path", "/org/freedesktop/Notifications", "--method", "org.freedesktop.Notifications.Notify"])
        .arg(gvariant_str("Calendar"))
        .arg("0")
        .arg(gvariant_str("favor-calendar"))
        .arg(gvariant_str(title))
        .arg(gvariant_str(body))
        .args(["@as []", "{'desktop-entry': <'favor-calendar'>, 'urgency': <byte 1>}", "30000"])
        .stdin(std::process::Stdio::null())
        .stdout(std::process::Stdio::null())
        .stderr(std::process::Stdio::null())
        .status()
        .is_ok_and(|s| s.success());
    if ok {
        return true;
    }
    std::process::Command::new("notify-send").args(["-a", "Calendar", "--"]).arg(title).arg(body).status().is_ok_and(|s| s.success())
}

fn runtime_dir() -> PathBuf {
    std::env::var_os("XDG_RUNTIME_DIR").filter(|d| !d.is_empty()).map(PathBuf::from).unwrap_or_else(std::env::temp_dir)
}

/// Takes the lock that says "the reminder part is running". Returns the open file to keep.
fn lock_reminders() -> Option<std::fs::File> {
    use std::os::fd::AsRawFd;
    let f = std::fs::OpenOptions::new().create(true).truncate(false).write(true).open(runtime_dir().join("favor-calendar-reminders.lock")).ok()?;
    // SAFETY: flock on a descriptor we own.
    (unsafe { libc::flock(f.as_raw_fd(), libc::LOCK_EX | libc::LOCK_NB) } == 0).then_some(f)
}

fn reminders_running() -> bool {
    lock_reminders().is_none()
}

fn state_path() -> PathBuf {
    CalendarStore::default_path().with_file_name("reminders-state")
}

/// Waits on the clock that also runs while the computer sleeps: a reminder due meanwhile is shown
/// at once after it.
fn sleep_through(secs: i64) {
    let t = libc::timespec { tv_sec: secs as libc::time_t, tv_nsec: 0 };
    // SAFETY: reads the structure given.
    if unsafe { libc::clock_nanosleep(libc::CLOCK_BOOTTIME, 0, &t, std::ptr::null_mut()) } != 0 {
        std::thread::sleep(Duration::from_secs(1));
    }
}

fn run_reminders() {
    let Some(_lock) = lock_reminders() else { return };
    favor_config::i18n::init_from_settings();
    let path = CalendarStore::default_path();
    let legacy = CalendarStore::legacy_path(&favor_config::favor_root());
    let mut last = std::fs::read_to_string(state_path()).ok().and_then(|s| s.trim().parse::<i64>().ok()).unwrap_or_else(now_unix_secs);
    let mut cache: Option<(std::time::SystemTime, CalendarStore)> = None;
    loop {
        init_viewer_zone();
        let now = now_unix_secs();
        let mtime = std::fs::metadata(&path).and_then(|m| m.modified()).ok();
        let stale = match (&cache, mtime) {
            (Some((t, _)), Some(m)) => *t != m,
            _ => true,
        };
        if stale {
            if let Ok(s) = CalendarStore::load(&path, Some(&legacy)) {
                cache = Some((mtime.unwrap_or(std::time::UNIX_EPOCH), s));
            }
        }
        if let Some((_, store)) = &cache {
            for a in due_now(store, last, now) {
                if !notify(&a.title, &a.body) {
                    eprintln!("favor-calendar: could not show the reminder \"{}\"", a.title);
                }
            }
        }
        last = now;
        let _ = write_private_atomic(&state_path(), last.to_string().as_bytes());
        // Sleep until the next reminder, but look again at least once a minute (edits, clock changes).
        let wait = cache.as_ref().and_then(|(_, s)| s.next_alert_after(now)).map(|t| (t - now).clamp(1, 60)).unwrap_or(60);
        sleep_through(wait);
    }
}

fn autostart_path() -> PathBuf {
    favor_config::user_home().join(".config").join("autostart").join(AUTOSTART_FILE)
}

/// Makes sure the reminders will be rung: the autostart entry exists and the part is running.
/// Returns a plain sentence when it is not so.
fn ensure_reminders() -> Result<(), String> {
    let entry = autostart_path();
    if !entry.exists() {
        let text = "[Desktop Entry]\nType=Application\nName=Calendar reminders\nExec=favor-calendar --remind\nNoDisplay=true\nX-GNOME-Autostart-enabled=true\n";
        write_private_atomic(&entry, text.as_bytes()).map_err(|e| e.to_string())?;
    }
    if !reminders_running() {
        let exe = std::env::current_exe().map_err(|e| e.to_string())?;
        std::process::Command::new(exe)
            .arg("--remind")
            .stdin(std::process::Stdio::null())
            .stdout(std::process::Stdio::null())
            .stderr(std::process::Stdio::null())
            .spawn()
            .map_err(|e| e.to_string())?;
    }
    Ok(())
}

/// The 42 cells of a month page: spill days of the months around it included.
fn month_cells(y: i32, m: u32, sunday: bool, today: Ymd, sel: Option<Ymd>, counts: &std::collections::HashMap<Ymd, i32>) -> (Ymd, Vec<CellRow>) {
    let first = Ymd { y, m, d: 1 };
    let lead = if sunday { (first.weekday() + 1) % 7 } else { first.weekday() } as i64;
    let start = first.add_days(-lead);
    let cells = (0..42)
        .map(|i| {
            let d = start.add_days(i);
            CellRow { day: d.d as i32, date: d.text().into(), current: d.m == m, today: d == today, selected: Some(d) == sel, count: counts.get(&d).copied().unwrap_or(0) }
        })
        .collect();
    (start, cells)
}

/// A date the way the person's language writes it ("четверг, 24 декабря 2026"); empty stays empty.
fn date_label(iso: &str) -> String {
    Ymd::parse(iso).map(|d| clock::full_date(&date_time(d), lang())).unwrap_or_default()
}

fn clock_24h() -> bool {
    favor_config::Settings::load(&favor_config::favor_root()).panel.clock_24h
}

fn time_label(minutes: u32, h24: bool) -> String {
    let t = clock::DateTime { year: 2000, month: 1, day: 1, weekday: 5, hour: minutes / 60, minute: minutes % 60, second: 0 };
    clock::time_text(&t, h24, false)
}

// ---------------------------------------------------------------- window

struct App {
    ui: slint::Weak<CalendarWindow>,
    store: RefCell<CalendarStore>,
    path: PathBuf,
    /// Why the file cannot be saved (it could not be read); nothing is written then.
    locked: Option<String>,
    saver: mpsc::Sender<(PathBuf, String)>,
    month: Cell<(i32, u32)>,
    selected: Cell<Ymd>,
    editing: RefCell<Option<(String, Ymd)>>,
    zone_for_clock: Cell<bool>,
    form_zone: RefCell<String>,
    all_zones: Vec<zones::Zone>,
    pk_dir: RefCell<(PathBuf, Vec<favor_ui::picker::Entry>)>,
    pending_base: RefCell<Option<CalendarEvent>>,
    dp_month: Cell<(i32, u32)>,
    dp_target: Cell<i32>,
}

const REMIND_MINS: [u32; 6] = [0, 0, 5, 15, 60, 1440];

impl App {
    fn ui(&self) -> CalendarWindow {
        self.ui.upgrade().expect("window")
    }

    fn date_of_target(&self, target: i32) -> String {
        let ui = self.ui();
        match target {
            0 => ui.get_f_date(),
            1 => ui.get_f_end_date(),
            2 => ui.get_f_until(),
            _ => ui.get_r_date(),
        }
        .to_string()
    }

    fn show_date_picker(&self) {
        let ui = self.ui();
        let (y, m) = self.dp_month.get();
        let chosen = Ymd::parse(&self.date_of_target(self.dp_target.get()));
        let (_, cells) = month_cells(y, m, clock::sunday_first(lang()), today(), chosen, &Default::default());
        ui.set_dp_cells(ModelRc::new(VecModel::from(cells)));
        ui.set_dp_title(clock::month_title(y, m, lang()).into());
    }

    fn set_date(&self, target: i32, iso: &str) {
        let ui = self.ui();
        let label = SharedString::from(date_label(iso));
        match target {
            0 => {
                ui.set_f_date(iso.into());
                ui.set_f_date_label(label);
            }
            1 => {
                ui.set_f_end_date(iso.into());
                ui.set_f_end_date_label(label);
            }
            2 => {
                ui.set_f_until(iso.into());
                ui.set_f_until_label(label);
            }
            _ => {
                ui.set_r_date(iso.into());
                ui.set_r_date_label(label);
            }
        }
    }

    fn status(&self, text: String, error: bool) {
        let ui = self.ui();
        ui.set_status(text.into());
        ui.set_status_error(error);
    }

    /// Writes the calendar off the window's thread; failures come back as a message.
    fn persist(&self) {
        if let Some(why) = &self.locked {
            self.status(tr!("Файл календаря не прочитан ({}); изменения не сохраняются.", "The calendar file could not be read ({}); changes are not saved.", "Файл календаря не прочитано ({}); зміни не зберігаються.", why), true);
            return;
        }
        match toml::to_string_pretty(&*self.store.borrow()) {
            Ok(text) => {
                let _ = self.saver.send((self.path.clone(), text));
            }
            Err(e) => self.status(e.to_string(), true),
        }
        if let Err(e) = ensure_reminders() {
            self.status(tr!("Напоминания не будут звонить: {}", "Reminders will not ring: {}", "Нагадування не дзвонитимуть: {}", e), true);
        }
    }

    fn refresh(&self) {
        let ui = self.ui();
        let (y, m) = self.month.get();
        let sunday = clock::sunday_first(lang());
        let first = Ymd { y, m, d: 1 };
        let lead = if sunday { (first.weekday() + 1) % 7 } else { first.weekday() } as i64;
        let start = first.add_days(-lead);
        let store = self.store.borrow();
        let occ = store.occurrences(start, start.add_days(41));
        let mut counts = std::collections::HashMap::<Ymd, i32>::new();
        for o in &occ {
            let mut d = o.date;
            while d <= o.last_date.min(o.date.add_days(40)) {
                *counts.entry(d).or_default() += 1;
                d = d.add_days(1);
            }
        }
        let sel = self.selected.get();
        let (_, cells) = month_cells(y, m, sunday, today(), Some(sel), &counts);
        ui.set_cells(ModelRc::new(VecModel::from(cells)));
        ui.set_weekdays(ModelRc::new(VecModel::from(clock::weekday_headers(lang()).into_iter().map(SharedString::from).collect::<Vec<_>>())));
        ui.set_month_title(clock::month_title(y, m, lang()).into());
        ui.set_day_title(clock::full_date(&date_time(sel), lang()).into());
        let h24 = clock_24h();
        let rows: Vec<AgendaRow> = store
            .on_day(sel)
            .into_iter()
            .map(|o| {
                let time = if o.all_day {
                    tr!("Весь день", "All day", "Увесь день")
                } else {
                    format!("{}–{}", time_label(o.start_min, h24), time_label(o.end_min, h24))
                };
                AgendaRow { id: o.event_id.into(), rule_date: o.rule_date.text().into(), time: time.into(), title: o.title.into(), detail: o.location.into(), repeats: o.repeats }
            })
            .collect();
        ui.set_agenda(ModelRc::new(VecModel::from(rows)));
        let rems: Vec<ReminderRow> = store
            .reminders
            .iter()
            .map(|r| ReminderRow { id: r.id.clone().into(), title: r.title.clone().into(), due: r.due.clone().into(), done: r.done, rings: r.due_instant().is_some() })
            .collect();
        ui.set_reminders(ModelRc::new(VecModel::from(rems)));
        let now = now_unix_secs();
        let all = &self.all_zones;
        let clocks: Vec<ClockRow> = store
            .world_clocks
            .iter()
            .enumerate()
            .map(|(i, c)| {
                let (min, off) = c.now(now);
                let name = all.iter().find(|z| z.id == zones::canonical(&c.zone)).map(|z| z.name(lang()).to_string()).unwrap_or_else(|| c.city.clone());
                ClockRow { index: i as i32, city: name.into(), time: hm_text(min).into(), offset: format!("UTC{}", zones::offset_text(off)).into() }
            })
            .collect();
        ui.set_clocks(ModelRc::new(VecModel::from(clocks)));
        ui.set_reminders_note(
            if reminders_running() {
                tr!("Напоминания включены: они прозвенят, даже когда окно закрыто.", "Reminders are on: they ring even when this window is closed.", "Нагадування ввімкнені: вони продзвонять, навіть коли вікно закрите.")
            } else {
                tr!("Напоминания зазвонят после первого сохранения.", "Reminders start to ring after the first save.", "Нагадування задзвонять після першого збереження.")
            }
            .into(),
        );
    }

    fn open_form(&self, ev: Option<(CalendarEvent, Ymd)>) {
        let ui = self.ui();
        let (e, editing) = match ev {
            Some((e, rule)) => {
                let id = e.id.clone();
                (e, Some((id, rule)))
            }
            None => (CalendarEvent { date: self.selected.get().text(), ..Default::default() }, None),
        };
        let sunday = clock::sunday_first(lang());
        let heads = clock::weekday_headers(lang());
        let mon_first: Vec<String> = if sunday { heads[1..].iter().chain(heads[..1].iter()).cloned().collect() } else { heads };
        ui.set_day_names(ModelRc::new(VecModel::from(mon_first.into_iter().map(SharedString::from).collect::<Vec<_>>())));
        ui.set_repeat_names(ModelRc::new(VecModel::from(vec![
            SharedString::from(tr!("Нет", "Never", "Ні")),
            tr!("День", "Daily", "День").into(),
            tr!("Неделя", "Weekly", "Тиждень").into(),
            tr!("Месяц", "Monthly", "Місяць").into(),
            tr!("Год", "Yearly", "Рік").into(),
        ])));
        let mut remind_names: Vec<SharedString> = vec![
            tr!("Нет", "None", "Ні").into(),
            tr!("В момент", "At start", "На початку").into(),
            tr!("5 мин", "5 min", "5 хв").into(),
            tr!("15 мин", "15 min", "15 хв").into(),
            tr!("1 час", "1 hour", "1 год").into(),
            tr!("1 день", "1 day", "1 день").into(),
        ];
        let mut remind = if !e.remind { 0 } else { REMIND_MINS.iter().enumerate().skip(1).find(|(_, m)| **m == e.reminder_mins).map(|(i, _)| i as i32).unwrap_or(-1) };
        if remind < 0 {
            // A time this list does not have (from an imported file) stays as it is.
            remind_names.push(tr!("{} мин", "{} min", "{} хв", e.reminder_mins).into());
            remind = 6;
        }
        ui.set_remind_names(ModelRc::new(VecModel::from(remind_names)));
        ui.set_form_id(e.id.clone().into());
        ui.set_f_title(e.title.clone().into());
        ui.set_f_all_day(e.all_day);
        ui.set_f_date(e.date.clone().into());
        ui.set_f_date_label(date_label(&e.date).into());
        ui.set_f_end_date(e.end_date.clone().into());
        ui.set_f_end_date_label(date_label(&e.end_date).into());
        ui.set_f_start(e.start_time.clone().into());
        ui.set_f_end(e.end_time.clone().into());
        ui.set_f_repeat(match e.recurrence {
            Recurrence::None => 0,
            Recurrence::Daily => 1,
            Recurrence::Weekly => 2,
            Recurrence::Monthly => 3,
            Recurrence::Yearly => 4,
        });
        ui.set_f_every(e.interval.max(1).to_string().into());
        let start_wd = Ymd::parse(&e.date).map(|d| d.weekday() as u8).unwrap_or(0);
        ui.set_f_days(ModelRc::new(VecModel::from((0..7u8).map(|d| e.by_day.contains(&d) || (e.by_day.is_empty() && d == start_wd)).collect::<Vec<_>>())));
        ui.set_f_until(e.until.clone().into());
        ui.set_f_until_label(date_label(&e.until).into());
        ui.set_f_remind(remind);
        ui.set_f_location(e.location.clone().into());
        ui.set_f_notes(e.notes.clone().into());
        *self.form_zone.borrow_mut() = e.tz.clone();
        ui.set_f_zone_label(zone_name(&e.tz).into());
        ui.set_form_error("".into());
        ui.set_form_can_delete(editing.is_some());
        ui.set_form_repeats(e.recurrence != Recurrence::None);
        *self.editing.borrow_mut() = editing;
        // Kept for the save: what the form does not edit.
        *self.pending_base.borrow_mut() = Some(e);
        ui.set_form_open(true);
    }

    fn form_to_event(&self) -> Result<CalendarEvent, String> {
        let ui = self.ui();
        let mut e = self.pending_base.borrow().clone().unwrap_or_default();
        e.title = ui.get_f_title().trim().to_string();
        e.all_day = ui.get_f_all_day();
        e.date = ui.get_f_date().trim().to_string();
        e.end_date = ui.get_f_end_date().trim().to_string();
        e.start_time = ui.get_f_start().trim().to_string();
        e.end_time = ui.get_f_end().trim().to_string();
        e.recurrence = [Recurrence::None, Recurrence::Daily, Recurrence::Weekly, Recurrence::Monthly, Recurrence::Yearly][ui.get_f_repeat().clamp(0, 4) as usize];
        e.interval = ui.get_f_every().trim().parse::<u32>().ok().filter(|n| (1..=999).contains(n)).ok_or_else(|| tr!("«Повторять каждые» — число от 1 до 999.", "\"Every\" must be a number from 1 to 999.", "«Повторювати кожні» — число від 1 до 999."))?;
        let days = ui.get_f_days();
        e.by_day = (0..7u8).filter(|d| days.row_data(*d as usize).unwrap_or(false)).collect();
        if e.recurrence != Recurrence::Weekly {
            e.by_day.clear();
        }
        e.until = ui.get_f_until().trim().to_string();
        let r = ui.get_f_remind().max(0) as usize;
        e.remind = r != 0;
        if r > 0 && r < REMIND_MINS.len() {
            e.reminder_mins = REMIND_MINS[r];
        }
        e.tz = if e.all_day { String::new() } else { self.form_zone.borrow().clone() };
        e.location = ui.get_f_location().trim().to_string();
        e.notes = ui.get_f_notes().to_string();
        if e.all_day && e.reminder_mins == 15 && r == 3 {
            // "15 minutes before" an all-day event has no meaning: it rings at 09:00 of the day.
            e.reminder_mins = 0;
        }
        if let Some(p) = e.problem() {
            return Err(match p {
                "title" => tr!("Введите название.", "Enter a title.", "Введіть назву."),
                "date" => tr!("Дата должна быть вида 2026-12-24.", "The date must look like 2026-12-24.", "Дата має бути виду 2026-12-24."),
                "time" => tr!("Время должно быть вида 09:30.", "The time must look like 09:30.", "Час має бути виду 09:30."),
                "end" => tr!("Конец раньше начала.", "The end is before the start.", "Кінець раніше початку."),
                "until" => tr!("«Пока» — дата вида 2027-12-31 или пусто.", "\"Until\" must be a date like 2027-12-31 or empty.", "«Доки» — дата виду 2027-12-31 або порожньо."),
                _ => tr!("Этот часовой пояс не найден в системе.", "This time zone is not in the system.", "Цей часовий пояс не знайдено в системі."),
            });
        }
        Ok(e)
    }
}

fn run_window() {
    init_viewer_zone();
    let path = CalendarStore::default_path();
    let legacy = CalendarStore::legacy_path(&favor_config::favor_root());
    let (store, locked) = match CalendarStore::load(&path, Some(&legacy)) {
        Ok(s) => (s, None),
        Err(e) => (CalendarStore::default(), Some(e.to_string())),
    };
    let ui = CalendarWindow::new().expect("CalendarWindow");
    favor_ui::init_app("favor-calendar", favor_config::i18n::lang());
    favor_ui::follow_settings!(&ui, Theme);
    favor_ui::on_back({
        let weak = ui.as_weak();
        move || {
            let Some(ui) = weak.upgrade() else { return false };
            if ui.get_date_open() {
                ui.invoke_dp_close();
            } else if ui.get_zone_open() {
                ui.invoke_zone_close();
            } else if ui.get_form_open() {
                ui.invoke_form_cancel();
            } else {
                return false;
            }
            true
        }
    });
    let (app, _saved) = build_app(&ui, store, path, locked);
    app.set_date(3, &today().text());
    app.refresh();
    if let Some(why) = &app.locked {
        app.status(tr!("Файл календаря не прочитан ({}); он не будет изменён.", "The calendar file could not be read ({}); it will not be changed.", "Файл календаря не прочитано ({}); його не буде змінено.", why), true);
    }
    // Clocks tick; nothing else changes by itself.
    let tick = slint::Timer::default();
    {
        let app = app.clone();
        tick.start(slint::TimerMode::Repeated, Duration::from_secs(20), move || app.refresh());
    }
    let _ = ui.run();
}

/// Wires every callback of the window.
fn build_app(ui: &CalendarWindow, store: CalendarStore, path: PathBuf, locked: Option<String>) -> (Rc<App>, ()) {
    let (tx, rx) = mpsc::channel::<(PathBuf, String)>();
    let weak = ui.as_weak();
    std::thread::spawn(move || {
        while let Ok((mut path, mut text)) = rx.recv() {
            // Only the newest text is worth writing when several are waiting.
            while let Ok(next) = rx.try_recv() {
                (path, text) = next;
            }
            if let Err(e) = write_private_atomic(&path, text.as_bytes()) {
                let w = weak.clone();
                let _ = slint::invoke_from_event_loop(move || {
                    if let Some(ui) = w.upgrade() {
                        ui.set_status(tr!("Не удалось сохранить календарь: {}", "Could not save the calendar: {}", "Не вдалося зберегти календар: {}", e).into());
                        ui.set_status_error(true);
                    }
                });
            }
        }
    });
    let t = today();
    let app = Rc::new(App {
        ui: ui.as_weak(),
        store: RefCell::new(store),
        path,
        locked,
        saver: tx,
        month: Cell::new((t.y, t.m)),
        selected: Cell::new(t),
        editing: RefCell::new(None),
        zone_for_clock: Cell::new(false),
        form_zone: RefCell::new(String::new()),
        all_zones: zones::all(),
        pk_dir: RefCell::new((PathBuf::new(), Vec::new())),
        pending_base: RefCell::new(None),
        dp_month: Cell::new((t.y, t.m)),
        dp_target: Cell::new(0),
    });
    wire(ui, &app);
    (app, ())
}

fn pk_show(app: &App, dir: &Path) {
    let ui = app.ui();
    let entries = favor_ui::picker::list(dir, &["ics"]);
    let rows: Vec<PickerEntry> = entries
        .iter()
        .map(|e| PickerEntry { name: e.name.as_str().into(), is_dir: e.is_dir, detail: if e.is_dir { "".into() } else { favor_ui::picker::human(e.size).into() } })
        .collect();
    ui.set_pk_entries(ModelRc::new(VecModel::from(rows)));
    ui.set_pk_current(dir.to_string_lossy().as_ref().into());
    ui.set_pk_location(dir.to_string_lossy().as_ref().into());
    ui.set_pk_can_up(dir.parent().is_some());
    ui.set_pk_selected(-1);
    let home = favor_config::user_home();
    let places: Vec<PickerPlace> = favor_ui::picker::places(&home)
        .into_iter()
        .map(|(k, p)| PickerPlace { title: k.into(), path: p.to_string_lossy().as_ref().into(), icon: ui.global::<Icons>().get_folder() })
        .collect();
    ui.set_pk_places(ModelRc::new(VecModel::from(places)));
    *app.pk_dir.borrow_mut() = (dir.to_path_buf(), entries);
}

fn zone_rows(app: &App, query: &str) -> Vec<ZoneRow> {
    let idx = if query.trim().is_empty() { (0..app.all_zones.len()).collect() } else { zones::filter_in(&app.all_zones, query, lang()) };
    idx.into_iter().take(60).map(|i| ZoneRow { id: app.all_zones[i].id.into(), label: app.all_zones[i].label(lang()).into() }).collect()
}

fn wire(ui: &CalendarWindow, app: &Rc<App>) {
    macro_rules! on {
        ($setter:ident, |$a:ident $(, $arg:ident)*| $body:expr) => {{
            let $a = app.clone();
            ui.$setter(move |$($arg),*| $body);
        }};
    }
    on!(on_prev_month, |a| {
        let (y, m) = a.month.get();
        a.month.set(if m == 1 { (y - 1, 12) } else { (y, m - 1) });
        a.refresh();
    });
    on!(on_next_month, |a| {
        let (y, m) = a.month.get();
        a.month.set(if m == 12 { (y + 1, 1) } else { (y, m + 1) });
        a.refresh();
    });
    on!(on_go_today, |a| {
        let t = today();
        a.month.set((t.y, t.m));
        a.selected.set(t);
        a.refresh();
    });
    on!(on_select_day, |a, d| {
        if let Some(d) = Ymd::parse(d.as_str()) {
            a.selected.set(d);
            a.month.set((d.y, d.m));
            a.refresh();
        }
    });
    on!(on_open_date, |a, target| {
        a.dp_target.set(target);
        let from = Ymd::parse(&a.date_of_target(target)).or_else(|| Ymd::parse(&a.date_of_target(0))).unwrap_or_else(today);
        a.dp_month.set((from.y, from.m));
        a.show_date_picker();
        a.ui().set_date_open(true);
    });
    on!(on_clear_date, |a, target| a.set_date(target, ""));
    on!(on_dp_prev, |a| {
        let (y, m) = a.dp_month.get();
        a.dp_month.set(if m == 1 { (y - 1, 12) } else { (y, m - 1) });
        a.show_date_picker();
    });
    on!(on_dp_next, |a| {
        let (y, m) = a.dp_month.get();
        a.dp_month.set(if m == 12 { (y + 1, 1) } else { (y, m + 1) });
        a.show_date_picker();
    });
    on!(on_dp_close, |a| a.ui().set_date_open(false));
    on!(on_dp_pick, |a, iso| {
        a.set_date(a.dp_target.get(), iso.as_str());
        a.ui().set_date_open(false);
    });
    on!(on_new_event, |a| a.open_form(None));
    on!(on_edit_event, |a, id, rule| {
        let found = a.store.borrow().event(id.as_str()).cloned();
        if let (Some(e), Some(r)) = (found, Ymd::parse(rule.as_str())) {
            a.open_form(Some((e, r)));
        }
    });
    on!(on_form_cancel, |a| a.ui().set_form_open(false));
    on!(on_form_save, |a| {
        match a.form_to_event() {
            Err(msg) => a.ui().set_form_error(msg.into()),
            Ok(e) => {
                if let Some(why) = &a.locked {
                    a.ui().set_form_error(why.as_str().into());
                    return;
                }
                if e.id.is_empty() {
                    a.store.borrow_mut().add_event(e.clone());
                } else {
                    a.store.borrow_mut().update_event(e.clone());
                }
                if let Some(d) = Ymd::parse(&e.date) {
                    a.selected.set(d);
                    a.month.set((d.y, d.m));
                }
                a.ui().set_form_open(false);
                a.persist();
                a.refresh();
            }
        }
    });
    on!(on_form_delete, |a, all| {
        let Some((id, rule)) = a.editing.borrow().clone() else { return };
        if all {
            a.store.borrow_mut().remove_event(&id);
        } else {
            a.store.borrow_mut().skip_occurrence(&id, rule);
        }
        a.ui().set_form_open(false);
        a.persist();
        a.refresh();
    });
    on!(on_open_zone, |a| {
        a.zone_for_clock.set(false);
        let ui = a.ui();
        ui.set_zone_results(ModelRc::new(VecModel::from(zone_rows(&a, ""))));
        ui.set_zone_open(true);
    });
    on!(on_add_clock, |a| {
        a.zone_for_clock.set(true);
        let ui = a.ui();
        ui.set_zone_results(ModelRc::new(VecModel::from(zone_rows(&a, ""))));
        ui.set_zone_open(true);
    });
    on!(on_zone_search, |a, q| {
        a.ui().set_zone_results(ModelRc::new(VecModel::from(zone_rows(&a, q.as_str()))));
    });
    on!(on_zone_close, |a| a.ui().set_zone_open(false));
    on!(on_zone_pick, |a, id| {
        let ui = a.ui();
        if a.zone_for_clock.get() {
            let zone = id.to_string();
            let city = a.all_zones.iter().find(|z| z.id == zone).map(|z| z.en.to_string()).unwrap_or_default();
            let exists = a.store.borrow().world_clocks.iter().any(|c| c.zone == zone);
            if !exists {
                a.store.borrow_mut().world_clocks.push(WorldClock { city, zone, utc_offset_mins: 0 });
                a.persist();
            }
        } else {
            *a.form_zone.borrow_mut() = id.to_string();
            ui.set_f_zone_label(zone_name(id.as_str()).into());
        }
        ui.set_zone_open(false);
        a.refresh();
    });
    on!(on_add_reminder, |a| {
        let ui = a.ui();
        let title = ui.get_r_title().trim().to_string();
        let (d, t) = (ui.get_r_date().trim().to_string(), ui.get_r_time().trim().to_string());
        let err = if title.is_empty() {
            Some(tr!("Напишите, о чём напомнить.", "Write what to remind you about.", "Напишіть, про що нагадати."))
        } else if Ymd::parse(&d).is_none() {
            Some(tr!("Дата должна быть вида 2026-12-24.", "The date must look like 2026-12-24.", "Дата має бути виду 2026-12-24."))
        } else if parse_hm(&t).is_none() {
            Some(tr!("Время должно быть вида 18:00.", "The time must look like 18:00.", "Час має бути виду 18:00."))
        } else if instant_at(Ymd::parse(&d).unwrap(), parse_hm(&t).unwrap(), "") <= now_unix_secs() {
            Some(tr!("Это время уже прошло.", "This time has already passed.", "Цей час уже минув."))
        } else {
            None
        };
        if let Some(e) = err {
            ui.set_r_error(e.into());
            return;
        }
        ui.set_r_error("".into());
        a.store.borrow_mut().add_reminder(&title, &format!("{d} {t}"));
        ui.set_r_title("".into());
        a.persist();
        a.refresh();
    });
    on!(on_toggle_reminder, |a, id| {
        a.store.borrow_mut().toggle_reminder(id.as_str());
        a.persist();
        a.refresh();
    });
    on!(on_delete_reminder, |a, id| {
        a.store.borrow_mut().remove_reminder(id.as_str());
        a.persist();
        a.refresh();
    });
    on!(on_delete_clock, |a, i| {
        let mut s = a.store.borrow_mut();
        if (i as usize) < s.world_clocks.len() {
            s.world_clocks.remove(i as usize);
        }
        drop(s);
        a.persist();
        a.refresh();
    });
    on!(on_export_ics, |a| {
        let dir = favor_config::user_home().join("Downloads");
        let _ = std::fs::create_dir_all(&dir);
        let ics = a.store.borrow().export_ics();
        // Never over a file that is already there.
        let mut result = Err(std::io::Error::other("no free name"));
        for n in 0..100 {
            let name = if n == 0 { "favoros-calendar.ics".to_string() } else { format!("favoros-calendar-{n}.ics") };
            let target = dir.join(&name);
            match std::fs::OpenOptions::new().write(true).create_new(true).open(&target).and_then(|mut f| std::io::Write::write_all(&mut f, ics.as_bytes()).and_then(|_| f.sync_all())) {
                Ok(()) => {
                    result = Ok(target);
                    break;
                }
                Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists => continue,
                Err(e) => {
                    result = Err(e);
                    break;
                }
            }
        }
        match result {
            Ok(p) => a.status(tr!("Сохранено в {}", "Saved to {}", "Збережено в {}", p.display()), false),
            Err(e) => a.status(tr!("Не удалось сохранить файл: {}", "Could not save the file: {}", "Не вдалося зберегти файл: {}", e), true),
        }
    });
    on!(on_import_ics, |a| {
        let start = favor_config::user_home().join("Downloads");
        let dir = if start.is_dir() { start } else { favor_config::user_home() };
        pk_show(&a, &dir);
        a.ui().set_asking_file(true);
    });
    on!(on_pk_go, |a, p| pk_show(&a, Path::new(p.as_str())));
    on!(on_pk_up, |a| {
        let cur = a.pk_dir.borrow().0.clone();
        if let Some(p) = cur.parent() {
            pk_show(&a, p);
        }
    });
    on!(on_pk_open, |a, i| {
        let entry = a.pk_dir.borrow().1.get(i.max(0) as usize).cloned();
        if let Some(e) = entry {
            if e.is_dir {
                pk_show(&a, &e.path);
            } else {
                a.ui().invoke_pk_accept();
            }
        }
    });
    on!(on_pk_cancel, |a| a.ui().set_asking_file(false));
    on!(on_pk_accept, |a| {
        let ui = a.ui();
        let sel = ui.get_pk_selected();
        let entry = a.pk_dir.borrow().1.get(sel.max(0) as usize).cloned();
        let Some(e) = entry.filter(|_| sel >= 0) else { return };
        if e.is_dir {
            pk_show(&a, &e.path);
            return;
        }
        ui.set_asking_file(false);
        if let Some(why) = &a.locked {
            a.status(why.clone(), true);
            return;
        }
        let read = std::fs::File::open(&e.path).and_then(|f| {
            let mut buf = Vec::new();
            std::io::Read::read_to_end(&mut std::io::Read::take(f, MAX_ICS_BYTES + 1), &mut buf)?;
            Ok(buf)
        });
        match read {
            Ok(b) if b.len() as u64 > MAX_ICS_BYTES => a.status(tr!("Файл слишком большой для календаря.", "This file is too big for a calendar.", "Цей файл завеликий для календаря."), true),
            Ok(b) => {
                let rep = a.store.borrow_mut().import_ics(&String::from_utf8_lossy(&b));
                a.persist();
                a.refresh();
                let mut text = tr!("Добавлено: {}, обновлено: {}, пропущено: {}.", "Added: {}, updated: {}, skipped: {}.", "Додано: {}, оновлено: {}, пропущено: {}.", rep.added, rep.updated, rep.skipped);
                if rep.simplified > 0 {
                    text.push(' ');
                    text.push_str(&tr!("Событий с правилом, которого нет в этой программе: {}. Они добавлены проще.", "Events with a rule this program does not have: {}. They came in simpler.", "Подій з правилом, якого немає в цій програмі: {}. Їх додано простіше.", rep.simplified));
                }
                a.status(text, rep.added + rep.updated == 0);
            }
            Err(err) => a.status(tr!("Не удалось прочитать файл: {}", "Could not read the file: {}", "Не вдалося прочитати файл: {}", err), true),
        }
    });
}

// ---------------------------------------------------------------- screenshots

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

    fn frame(window: &MinimalSoftwareWindow, w: u32, h: u32, path: &Path) -> Result<(), Box<dyn std::error::Error>> {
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
        img.save(path)?;
        Ok(())
    }

    /// The program over a window of its own, nothing read or written.
    fn app_of(ui: &CalendarWindow, store: CalendarStore, t: Ymd) -> Rc<App> {
        Rc::new(App {
            ui: ui.as_weak(),
            store: RefCell::new(store),
            path: PathBuf::new(),
            locked: None,
            saver: mpsc::channel().0,
            month: Cell::new((t.y, t.m)),
            selected: Cell::new(t),
            editing: RefCell::new(None),
            zone_for_clock: Cell::new(false),
            form_zone: RefCell::new(String::new()),
            all_zones: zones::all(),
            pk_dir: RefCell::new((PathBuf::new(), Vec::new())),
            pending_base: RefCell::new(None),
            dp_month: Cell::new((t.y, t.m)),
            dp_target: Cell::new(0),
        })
    }

    pub fn render_all(out: &Path) -> Result<(), Box<dyn std::error::Error>> {
        std::fs::create_dir_all(out)?;
        let window = MinimalSoftwareWindow::new(RepaintBufferType::NewBuffer);
        slint::platform::set_platform(Box::new(Offscreen(window.clone()))).map_err(|e| format!("{e}"))?;
        favor_ui::apply_language("ru");
        set_viewer_zone("Europe/Kyiv");
        let t = today();
        let mut s = CalendarStore::default();
        s.world_clocks = vec![
            WorldClock { city: "Kyiv".into(), zone: "Europe/Kyiv".into(), utc_offset_mins: 0 },
            WorldClock { city: "New York".into(), zone: "America/New_York".into(), utc_offset_mins: 0 },
            WorldClock { city: "Tokyo".into(), zone: "Asia/Tokyo".into(), utc_offset_mins: 0 },
        ];
        s.add_event(CalendarEvent { title: "Планёрка".into(), date: t.text(), start_time: "10:00".into(), end_time: "10:30".into(), recurrence: Recurrence::Weekly, location: "Переговорная".into(), ..Default::default() });
        s.add_event(CalendarEvent { title: "Звонок в Нью-Йорк".into(), date: t.text(), start_time: "16:00".into(), end_time: "17:00".into(), tz: "America/New_York".into(), ..Default::default() });
        s.add_event(CalendarEvent { title: "Отпуск".into(), date: t.add_days(3).text(), all_day: true, end_date: t.add_days(6).text(), ..Default::default() });
        s.add_reminder("Позвонить маме", &format!("{} 18:00", t.add_days(1).text()));
        for (dark, name, w, h) in [(true, "dark", 960u32, 640u32), (false, "light", 960, 640), (true, "narrow-dark", 420, 760), (false, "narrow-light", 420, 760)] {
            let ui = CalendarWindow::new()?;
            ui.global::<Theme>().set_animations(false);
            ui.global::<Theme>().set_dark(dark);
            let app = app_of(&ui, s.clone(), t);
            app.set_date(3, &t.text());
            app.refresh();
            window.set_size(slint::PhysicalSize::new(w, h));
            ui.show()?;
            frame(&window, w, h, &out.join(format!("calendar-{name}.png")))?;
            if !name.starts_with("narrow") {
                ui.set_tab(1);
                frame(&window, w, h, &out.join(format!("reminders-{name}.png")))?;
                ui.set_tab(2);
                frame(&window, w, h, &out.join(format!("clocks-{name}.png")))?;
                ui.set_tab(0);
            }
            if !name.starts_with("narrow") {
                // A day and a list with nothing in them.
                let full = app.store.replace(CalendarStore::default());
                app.refresh();
                frame(&window, w, h, &out.join(format!("empty-day-{name}.png")))?;
                ui.set_tab(1);
                frame(&window, w, h, &out.join(format!("empty-reminders-{name}.png")))?;
                ui.set_tab(0);
                app.store.replace(full);
                app.refresh();
            }
            let first = app.store.borrow().events[0].clone();
            app.open_form(Some((first, t)));
            frame(&window, w, h, &out.join(format!("form-{name}.png")))?;
            app.dp_target.set(1);
            app.show_date_picker();
            ui.set_date_open(true);
            frame(&window, w, h, &out.join(format!("datepicker-{name}.png")))?;
            ui.set_date_open(false);
            ui.hide()?;
        }
        Ok(())
    }

    #[test]
    fn typing_starts_in_the_title_of_a_new_event() {
        let window = MinimalSoftwareWindow::new(RepaintBufferType::NewBuffer);
        slint::platform::set_platform(Box::new(Offscreen(window.clone()))).unwrap();
        let ui = CalendarWindow::new().unwrap();
        ui.global::<Theme>().set_animations(false);
        let app = app_of(&ui, CalendarStore::default(), today());
        app.refresh();
        window.set_size(slint::PhysicalSize::new(960, 640));
        ui.show().unwrap();
        window.dispatch_event(slint::platform::WindowEvent::WindowActiveChanged(true));
        let shown = || {
            let mut buf = vec![PremultipliedRgbaColor::default(); 960 * 640];
            window.request_redraw();
            window.draw_if_needed(|r| {
                r.render(&mut buf, 960);
            });
        };
        shown();
        // A new one twice, then one that has a title: typing goes on after it.
        let there = CalendarEvent { title: "Чай".into(), date: today().text(), ..Default::default() };
        for (event, typed, title) in [(None, "Dentist", "Dentist"), (None, "Tea", "Tea"), (Some((there, today())), " 5", "Чай 5")] {
            app.open_form(event);
            ui.set_form_open(true);
            shown();
            for c in typed.chars() {
                window.dispatch_event(slint::platform::WindowEvent::KeyPressed { text: c.into() });
                window.dispatch_event(slint::platform::WindowEvent::KeyReleased { text: c.into() });
            }
            assert_eq!(ui.get_f_title(), title);
            ui.set_form_open(false);
            shown();
        }
    }
}

fn main() {
    favor_ui::prefer_software_renderer();
    favor_config::i18n::init_from_settings();
    let args: Vec<String> = std::env::args().collect();
    if args.iter().any(|a| a == "--remind") {
        run_reminders();
        return;
    }
    if let Some(i) = args.iter().position(|a| a == "--screenshots") {
        let out = PathBuf::from(args.get(i + 1).map(String::as_str).unwrap_or("."));
        if let Err(e) = shots::render_all(&out) {
            eprintln!("favor-calendar: {e}");
            std::process::exit(1);
        }
        return;
    }
    run_window();
}
