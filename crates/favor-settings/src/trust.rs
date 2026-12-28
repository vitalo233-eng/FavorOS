//! Settings → Apps → Favor Trust: what the person and the administrator blocked or allowed, and
//! the journal. The rules and the files are in `favor_fileops::{trust, trust_apps}`.

use std::cell::RefCell;
use std::path::{Path, PathBuf};
use std::time::Duration;

use favor_config::i18n::pick;
use favor_config::tr;
use favor_fileops::trust::{self, About, Answer, By, Entry, Event, Line, Origin, Signature, Store, Subject, System};
use favor_fileops::{apps, trust_apps};
use favor_ui::picker;
use slint::{ComponentHandle, Image, Model, ModelRc, VecModel};

use crate::{installed, PickerEntry, SettingsWindow, TrustProgram, TrustRow, TrustUi};

pub const PAGE: i32 = 33;
/// Rows of the journal that are drawn; the search looks through all.
const DRAWN: usize = 300;
/// As long as a row takes to leave (`Theme.slow`).
const LEAVES: Duration = Duration::from_millis(400);

fn on(ui: &SettingsWindow) -> TrustUi<'_> {
    ui.global::<TrustUi>()
}

/// A program of the menu that can be blocked.
struct Program {
    name: String,
    icon: String,
    source: installed::Source,
    label: String,
    subject: Subject,
}

struct App {
    ui: slint::Weak<SettingsWindow>,
    store: Store,
    entries: Vec<Entry>,
    lines: Vec<Line>,
    /// Which decisions the lists have shown, to let new ones grow in.
    seen: Option<Vec<Entry>>,
    programs: Vec<Program>,
    now: trust_apps::Launch,
    file: PathBuf,
    pick_dir: PathBuf,
    pick_list: Vec<picker::Entry>,
    pick_folder: bool,
    timer: slint::Timer,
}

thread_local! {
    static APP: RefCell<Option<App>> = const { RefCell::new(None) };
}

fn with(f: impl FnOnce(&mut App, &SettingsWindow)) {
    APP.with(|a| {
        let Ok(mut a) = a.try_borrow_mut() else { return };
        let Some(app) = a.as_mut() else { return };
        if let Some(ui) = app.ui.upgrade() {
            f(app, &ui);
        }
    });
}

// ───────────────────────────── Words ─────────────────────────────

fn kind(s: System) -> i32 {
    match s {
        System::Linux => 0,
        System::Windows => 1,
        System::Android => 2,
        System::Script => 3,
    }
}

fn kind_text(s: System) -> &'static str {
    match s {
        System::Linux => "Linux",
        System::Windows => "Windows",
        System::Android => "Android",
        System::Script => pick("Скрипт", "Script", "Скрипт"),
    }
}

fn signature_text(a: &About) -> &'static str {
    match a.signature {
        Signature::None => pick("Не подписано", "Not signed", "Не підписано"),
        Signature::Valid => pick("Подпись действительна", "Valid signature", "Підпис дійсний"),
        Signature::Unconfirmed => pick("Подпись не подтверждена", "Signature not confirmed", "Підпис не підтверджено"),
        Signature::Damaged => pick("Файл изменился после подписи", "Changed after it was signed", "Файл змінився після підпису"),
        Signature::Revoked => pick("Сертификат отозван", "The certificate was revoked", "Сертифікат відкликано"),
        Signature::Unchecked => "",
    }
}

fn event_text(l: &Line) -> &'static str {
    let admin = l.by == By::Admin;
    match l.event {
        Event::Asked => match l.about.from {
            Some(Origin::Unknown) => pick("Спрошено: происхождение неизвестно", "Asked: the origin is not known", "Запитано: походження невідоме"),
            _ => pick("Спрошено перед первым запуском", "Asked before the first start", "Запитано перед першим запуском"),
        },
        Event::Refused => pick("Не запущено: вы отказались", "Not started: you declined", "Не запущено: ви відмовилися"),
        Event::Allowed => pick("Разрешено вами", "Allowed by you", "Дозволено вами"),
        Event::Blocked if admin => pick("Заблокировано администратором", "Blocked by the administrator", "Заблоковано адміністратором"),
        Event::Blocked => pick("Заблокировано вами", "Blocked by you", "Заблоковано вами"),
        Event::Unblocked if admin => pick("Блокировка снята администратором", "Unblocked by the administrator", "Блокування знято адміністратором"),
        Event::Unblocked => pick("Блокировка снята вами", "Unblocked by you", "Блокування знято вами"),
        Event::Forgotten => pick("Разрешение забыто: спросим снова", "The permission is forgotten: you will be asked again", "Дозвіл забуто: запитаємо знову"),
        Event::Stopped if admin => pick("Не запущено: заблокировано администратором", "Not started: blocked by the administrator", "Не запущено: заблоковано адміністратором"),
        Event::Stopped => pick("Не запущено: заблокировано вами", "Not started: you blocked it", "Не запущено: заблоковано вами"),
        Event::Changed => pick("Не запущено: файл менялся во время проверки", "Not started: the file changed while it was checked", "Не запущено: файл змінювався під час перевірки"),
        Event::Unasked => pick("Не запущено: не было экрана, чтобы спросить", "Not started: there was no screen to ask on", "Не запущено: не було екрана, щоб запитати"),
        Event::Other => pick("Запись более новой версии", "A record of a newer version", "Запис новішої версії"),
    }
}

/// 0 quiet, 1 allowed, 2 blocked or not started, 3 a question.
fn tone(e: Event) -> i32 {
    match e {
        Event::Allowed | Event::Unblocked => 1,
        Event::Blocked | Event::Stopped | Event::Refused | Event::Changed | Event::Unasked => 2,
        Event::Asked => 3,
        Event::Forgotten | Event::Other => 0,
    }
}

/// "Decision" above the journal: all, allowed, blocked, not started, asked.
fn decided(e: Event, filter: i32) -> bool {
    match filter {
        1 => matches!(e, Event::Allowed | Event::Unblocked),
        2 => e == Event::Blocked,
        3 => matches!(e, Event::Stopped | Event::Refused | Event::Changed | Event::Unasked),
        4 => matches!(e, Event::Asked | Event::Forgotten),
        _ => true,
    }
}

/// "Programs" above the journal: all, Windows, Linux with its scripts, Android.
fn of_kind(s: System, filter: i32) -> bool {
    match filter {
        1 => s == System::Windows,
        2 => matches!(s, System::Linux | System::Script),
        3 => s == System::Android,
        _ => true,
    }
}

fn joined(parts: &[String]) -> String {
    parts.iter().filter(|p| !p.is_empty()).cloned().collect::<Vec<_>>().join(" · ")
}

fn shown_name(a: &About, path: &Path) -> String {
    let name = if a.name.is_empty() { path.file_name().unwrap_or_default().to_string_lossy().into_owned() } else { a.name.clone() };
    let name = favor_fileops::scripts::visible(&name);
    if name.is_empty() { pick("Без имени", "Untitled", "Без імені").into() } else { name }
}

fn found(query: &str, texts: &[&str]) -> bool {
    let q = query.trim().to_lowercase();
    q.is_empty() || texts.iter().any(|t| t.to_lowercase().contains(&q))
}

/// Lists for other programs: a field that a spreadsheet would take for a formula stays text.
fn csv(lines: &[Line]) -> String {
    let field = |t: &str| {
        let t = if t.starts_with(['=', '+', '-', '@', '\t', '\r']) { format!("'{t}") } else { t.to_string() };
        format!("\"{}\"", t.replace('"', "\"\""))
    };
    let mut out = String::from("\u{feff}");
    let head = [
        pick("Когда", "When", "Коли"),
        pick("Программа", "Program", "Програма"),
        pick("Тип", "Type", "Тип"),
        pick("Решение", "Decision", "Рішення"),
        pick("Издатель", "Publisher", "Видавець"),
        pick("Источник", "File source", "Джерело"),
        pick("Файл", "File", "Файл"),
    ];
    let mut row = |cells: &[&str]| {
        out.push_str(&cells.iter().map(|c| field(c)).collect::<Vec<_>>().join(","));
        out.push_str("\r\n");
    };
    row(&head);
    for l in lines {
        let from = l.about.from.as_ref().map(trust::origin_text).unwrap_or_default();
        row(&[&trust::date(l.when), &shown_name(&l.about, &l.path), kind_text(l.about.system), event_text(l), &l.about.publisher, &from, &l.path.to_string_lossy()]);
    }
    out
}

// ───────────────────────────── The page ─────────────────────────────

impl App {
    fn icon_of(&self, e: &Entry) -> Image {
        let trust::What::App { ids } = &e.what else { return Image::default() };
        let of = |p: &&Program| matches!(&p.subject, Subject::App(n) if n == ids);
        self.programs.iter().find(of).and_then(|p| installed::find_icon(&p.icon)).and_then(|p| installed::load_icon(&p)).unwrap_or_default()
    }

    fn row(&self, i: usize, e: &Entry) -> TrustRow {
        let blocked = e.answer == Answer::Blocked;
        let line = if blocked {
            let what = matches!(e.what, trust::What::File { .. });
            let why = match (e.by == By::Admin, what) {
                (true, _) => pick("Заблокировал администратор", "Blocked by the administrator", "Заблокував адміністратор"),
                (_, true) => pick("Вы заблокировали этот файл", "You blocked this file", "Ви заблокували цей файл"),
                _ => pick("Вы заблокировали эту программу", "You blocked this program", "Ви заблокували цю програму"),
            };
            joined(&[kind_text(e.about.system).into(), why.into(), trust::date(e.when)])
        } else {
            let from = e.about.from.as_ref().map(trust::origin_text).unwrap_or_default();
            joined(&[kind_text(e.about.system).into(), from, e.about.publisher.clone(), signature_text(&e.about).into(), trust::date(e.when)])
        };
        TrustRow {
            index: i as i32,
            kind: kind(e.about.system),
            tone: if blocked { 2 } else { 1 },
            icon: self.icon_of(e),
            name: shown_name(&e.about, e.path()).into(),
            line: line.into(),
            detail: e.path().to_string_lossy().as_ref().into(),
            open: blocked && trust_apps::is_running(e, &self.now),
            admin: e.by == By::Admin,
            fresh: self.seen.as_ref().is_some_and(|s| !s.contains(e)),
            leaving: false,
        }
    }

    fn push(&self, ui: &SettingsWindow) {
        let (u, q) = (on(ui), on(ui).get_query());
        let list = |answer: Answer| {
            let all = self.entries.iter().enumerate().filter(|(_, e)| e.answer == answer);
            let rows: Vec<TrustRow> =
                all.clone().filter(|(_, e)| found(&q, &[&shown_name(&e.about, e.path()), &e.path().to_string_lossy(), &e.about.publisher])).map(|(i, e)| self.row(i, e)).collect();
            (all.count() as i32, ModelRc::new(VecModel::from(rows)))
        };
        let (n, rows) = list(Answer::Blocked);
        u.set_blocked_count(n);
        u.set_blocked(rows);
        let (n, rows) = list(Answer::Allowed);
        u.set_allowed_count(n);
        u.set_allowed(rows);
        u.set_journal_count(self.lines.len() as i32);
        let (kinds, decision) = (u.get_kind(), u.get_decision());
        let rows: Vec<TrustRow> = self
            .lines
            .iter()
            .rev()
            .filter(|l| of_kind(l.about.system, kinds) && decided(l.event, decision))
            .filter(|l| found(&q, &[&shown_name(&l.about, &l.path), &l.path.to_string_lossy(), event_text(l), &l.about.publisher]))
            .take(DRAWN)
            .enumerate()
            .map(|(i, l)| {
                let from = l.about.from.as_ref().map(trust::origin_text).unwrap_or_default();
                TrustRow {
                    index: i as i32,
                    kind: kind(l.about.system),
                    tone: tone(l.event),
                    icon: Image::default(),
                    name: shown_name(&l.about, &l.path).into(),
                    line: event_text(l).into(),
                    detail: joined(&[trust::date(l.when), kind_text(l.about.system).into(), from]).into(),
                    open: false,
                    admin: l.by == By::Admin,
                    fresh: false,
                    leaving: false,
                }
            })
            .collect();
        u.set_journal(ModelRc::new(VecModel::from(rows)));
    }

    fn reload(&mut self, ui: &SettingsWindow) {
        self.entries = trust::decisions(&self.store);
        self.lines = trust::journal(&self.store);
        self.push(ui);
        self.seen = Some(self.entries.clone());
        self.look_what_runs();
    }

    /// Reading all of `/proc` takes a moment: not in the window's own thread.
    fn look_what_runs(&self) {
        if !self.entries.iter().any(|e| e.answer == Answer::Blocked) {
            return;
        }
        std::thread::spawn(|| {
            let now = trust_apps::running();
            let _ = slint::invoke_from_event_loop(move || {
                with(|app, ui| {
                    app.now = now;
                    let rows = on(ui).get_blocked();
                    for i in 0..rows.row_count() {
                        let Some(mut r) = rows.row_data(i) else { continue };
                        let open = app.entries.get(r.index as usize).is_some_and(|e| trust_apps::is_running(e, &app.now));
                        if r.open != open && !r.leaving {
                            r.open = open;
                            rows.set_row_data(i, r);
                        }
                    }
                });
            });
        });
    }

    fn tell(ui: &SettingsWindow, text: String, bad: bool) {
        on(ui).set_message(text.into());
        on(ui).set_message_bad(bad);
    }

    /// Changes a decision away from the window; the administrator's ones after the password.
    /// `leaves`: the line that goes away then.
    fn change(&mut self, ui: &SettingsWindow, admin: bool, leaves: Option<(Answer, i32)>, f: impl FnOnce(&Store) -> std::io::Result<()> + Send + 'static) {
        on(ui).set_busy(true);
        Self::tell(ui, String::new(), false);
        let store = self.store.clone();
        if cfg!(test) {
            let r = f(&store).map(|()| true);
            return self.changed(ui, r, leaves);
        }
        std::thread::spawn(move || {
            let sure = !admin || std::process::Command::new("favor-admin").arg("authorize").status().is_ok_and(|s| s.success());
            let r = if sure { f(&store).map(|()| true) } else { Ok(false) };
            let _ = slint::invoke_from_event_loop(move || with(|app, ui| app.changed(ui, r, leaves)));
        });
    }

    /// `Ok(false)`: the administrator did not confirm, all stays as it was.
    fn changed(&mut self, ui: &SettingsWindow, r: std::io::Result<bool>, leaves: Option<(Answer, i32)>) {
        on(ui).set_busy(false);
        match r {
            Ok(true) => {
                on(ui).set_adding(false);
                let gone = leaves.is_some_and(|(list, i)| leave(ui, list, i)) && ui.get_animations();
                self.timer.start(slint::TimerMode::SingleShot, if gone { LEAVES } else { Duration::ZERO }, || with(App::reload));
            }
            Ok(false) => {}
            Err(e) => {
                let text = tr!("Не удалось изменить: {0}", "Could not change it: {0}", "Не вдалося змінити: {0}", e);
                if on(ui).get_adding() {
                    on(ui).set_add_problem(text.into());
                } else {
                    Self::tell(ui, text, true);
                }
            }
        }
    }

    /// Lifts a block, or forgets that a file was allowed.
    fn forget(&mut self, ui: &SettingsWindow, i: i32) {
        let Some(e) = self.entries.get(i as usize).cloned() else { return };
        self.change(ui, e.by == By::Admin, Some((e.answer, i)), move |s| trust::forget(s, &e));
    }

    fn block_allowed(&mut self, ui: &SettingsWindow, i: i32) {
        let Some(e) = self.entries.get(i as usize).cloned() else { return };
        self.change(ui, false, Some((Answer::Allowed, i)), move |s| trust::block_known(s, &e));
    }

    // ---- Adding ----

    fn read_programs(&mut self) {
        let menu = installed::scan(favor_config::i18n::lang());
        let argv = |e: &installed::Entry| apps::expand_exec_standalone(&e.exec).map(|(p, a)| std::iter::once(p).chain(a).collect::<Vec<_>>());
        let windows: Vec<PathBuf> = menu.iter().filter_map(|e| trust_apps::windows_target(&argv(e)?)).collect();
        self.programs = menu
            .iter()
            .filter_map(|e| {
                Some(Program {
                    name: e.name.clone(),
                    icon: e.icon.clone(),
                    source: e.source,
                    label: installed::label(e),
                    subject: trust_apps::subject_of(&argv(e)?, &windows)?,
                })
            })
            .collect();
        // Several entries of one program (LibreOffice and its Writer) are one line.
        self.programs.sort_by_key(|p| p.name.chars().count());
        let mut seen = Vec::new();
        self.programs.retain(|p| {
            let new = !seen.contains(&p.subject);
            if new {
                seen.push(p.subject.clone());
            }
            new
        });
        self.programs.sort_by_key(|p| p.name.to_lowercase());
    }

    fn begin_add(&mut self, ui: &SettingsWindow) {
        let u = on(ui);
        u.set_add_query("".into());
        u.set_chosen(-1);
        u.set_chosen_file("".into());
        u.set_add_problem("".into());
        u.set_for_all(false);
        // SAFETY: always safe.
        u.set_may_for_all(unsafe { libc::geteuid() } == 0 && crate::users::is_admin(&favor_config::favor_root()));
        self.file = PathBuf::new();
        self.push_programs(ui);
        u.set_adding(true);
    }

    fn push_programs(&self, ui: &SettingsWindow) {
        let q = on(ui).get_add_query();
        let blocked = |s: &Subject| {
            self.entries.iter().any(|e| e.answer == Answer::Blocked && matches!((&e.what, s), (trust::What::App { ids }, Subject::App(n)) if ids == n))
        };
        let rows: Vec<TrustProgram> = self
            .programs
            .iter()
            .enumerate()
            .filter(|(_, p)| found(&q, &[&p.name]) && !blocked(&p.subject))
            .map(|(i, p)| TrustProgram {
                index: i as i32,
                kind: kind(system_of(p.source)),
                icon: installed::find_icon(&p.icon).and_then(|p| installed::load_icon(&p)).unwrap_or_default(),
                name: p.name.as_str().into(),
                source: if p.label.is_empty() { pick("Входит в FavorOS", "Part of FavorOS", "Входить до FavorOS") } else { &p.label }.into(),
            })
            .collect();
        on(ui).set_programs(ModelRc::new(VecModel::from(rows)));
    }

    fn add(&mut self, ui: &SettingsWindow) {
        let for_all = on(ui).get_for_all() && on(ui).get_may_for_all();
        let (subject, name, system) = match self.programs.get(on(ui).get_chosen() as usize) {
            Some(p) => (p.subject.clone(), p.name.clone(), system_of(p.source)),
            None if self.file.as_os_str().is_empty() => return,
            None => (Subject::File(self.file.clone()), self.file.file_name().unwrap_or_default().to_string_lossy().into_owned(), system_of_file(&self.file)),
        };
        on(ui).set_add_problem("".into());
        let from = match &subject {
            Subject::File(p) => Some(favor_fileops::scripts::origin(p)),
            Subject::App(_) => None,
        };
        let about = About { name, system, from, publisher: String::new(), signature: Signature::Unchecked };
        self.change(ui, for_all, None, move |s| trust::block(s, &subject, about, for_all));
    }

    /// A file from the picker. Shortcuts stand for their program.
    fn chose(&mut self, ui: &SettingsWindow, file: PathBuf) {
        let shortcut = match file.extension().unwrap_or_default().to_string_lossy().to_lowercase().as_str() {
            "desktop" => apps::parse_desktop_shortcut(&file, "en").and_then(|s| apps::expand_exec_standalone(&s.exec)).map(|(p, a)| std::iter::once(p).chain(a).collect::<Vec<_>>()),
            "lnk" => Some(vec!["favor-win".to_string(), file.to_string_lossy().into_owned()]),
            _ => None,
        };
        let file = match shortcut {
            Some(argv) => match trust_apps::windows_target(&argv).or_else(|| trust_apps::launch_of(&argv).files.into_iter().next()) {
                Some(f) => f,
                None => return on(ui).set_add_problem(pick("Этот ярлык ведёт к программе из списка: выберите её там.", "This shortcut leads to a program of the list: choose it there.", "Цей ярлик веде до програми зі списку: виберіть її там.").into()),
            },
            None => file,
        };
        let program = apps::is_favor_executable(&file) || apps::is_linux_program(&file) || favor_fileops::scripts::kind(&file).is_some();
        let problem = if !trust_apps::may_block(&file) {
            pick("Это часть системы, её заблокировать нельзя.", "This is a part of the system and cannot be blocked.", "Це частина системи, її не можна заблокувати.")
        } else if !program {
            pick("Это не программа.", "This is not a program.", "Це не програма.")
        } else {
            on(ui).set_chosen(-1);
            on(ui).set_chosen_file(file.file_name().unwrap_or_default().to_string_lossy().as_ref().into());
            self.file = file;
            ""
        };
        on(ui).set_add_problem(problem.into());
    }

    // ---- Files ----

    fn start_pick(&mut self, ui: &SettingsWindow, folder: bool) {
        let home = favor_config::user_home();
        self.pick_folder = folder;
        let u = on(ui);
        u.set_pick_folder(folder);
        u.set_pick_title(if folder { pick("Куда сохранить файл", "Where to save the file", "Куди зберегти файл") } else { pick("Программа или скрипт", "A program or a script", "Програма або скрипт") }.into());
        u.set_pick_places(ModelRc::new(VecModel::from(crate::sync::pick_places(ui, &home))));
        let first = home.join(if folder { "Documents" } else { "Downloads" });
        self.pick_go(ui, if first.is_dir() { first } else { home });
        u.set_picking(true);
    }

    fn pick_go(&mut self, ui: &SettingsWindow, dir: PathBuf) {
        self.pick_list = picker::list(&dir, &[]);
        if self.pick_folder {
            self.pick_list.retain(|e| e.is_dir);
        }
        let rows: Vec<PickerEntry> =
            self.pick_list.iter().map(|e| PickerEntry { name: e.name.as_str().into(), is_dir: e.is_dir, detail: if e.is_dir { "".into() } else { picker::human(e.size).into() } }).collect();
        let u = on(ui);
        u.set_pick_entries(ModelRc::new(VecModel::from(rows)));
        u.set_pick_selected(-1);
        u.set_pick_can_up(dir.parent().is_some());
        u.set_pick_current(dir.to_string_lossy().as_ref().into());
        self.pick_dir = dir;
    }

    fn pick_open(&mut self, ui: &SettingsWindow, i: i32) {
        let Some(e) = self.pick_list.get(i as usize).cloned() else { return };
        if e.is_dir {
            return self.pick_go(ui, e.path);
        }
        on(ui).set_picking(false);
        self.chose(ui, e.path);
    }

    fn pick_accept(&mut self, ui: &SettingsWindow) {
        if !self.pick_folder {
            return self.pick_open(ui, on(ui).get_pick_selected());
        }
        let dir = self.pick_list.get(on(ui).get_pick_selected() as usize).map_or_else(|| self.pick_dir.clone(), |e| e.path.clone());
        on(ui).set_picking(false);
        let stem = format!("Favor Trust {}", trust::date(trust::now()).replace([':', ' '], "-"));
        match trust::save_for_person(&dir, &stem, "csv", csv(&self.lines).as_bytes()) {
            Ok(p) => Self::tell(ui, tr!("Журнал сохранён: {0}", "The journal is saved: {0}", "Журнал збережено: {0}", p.display()), false),
            Err(e) => Self::tell(ui, tr!("Не удалось сохранить: {0}", "Could not save: {0}", "Не вдалося зберегти: {0}", e), true),
        }
    }
}

/// Lets a line of a list go.
fn leave(ui: &SettingsWindow, list: Answer, index: i32) -> bool {
    let rows = if list == Answer::Blocked { on(ui).get_blocked() } else { on(ui).get_allowed() };
    let Some((i, mut r)) = (0..rows.row_count()).filter_map(|i| Some((i, rows.row_data(i)?))).find(|(_, r)| r.index == index) else { return false };
    r.leaving = true;
    rows.set_row_data(i, r);
    true
}

fn system_of(s: installed::Source) -> System {
    match s {
        installed::Source::Windows => System::Windows,
        installed::Source::Android => System::Android,
        _ => System::Linux,
    }
}

fn system_of_file(p: &Path) -> System {
    if favor_fileops::scripts::kind(p).is_some() {
        System::Script
    } else if apps::is_favor_executable(p) {
        System::Windows
    } else {
        System::Linux
    }
}

pub fn shown(ui: &SettingsWindow, page: i32) {
    let begun = APP.with(|a| a.borrow().is_some());
    if page != PAGE {
        if begun {
            on(ui).set_message("".into());
            on(ui).set_query("".into());
            with(|app, _| app.seen = None);
        }
        return;
    }
    if !begun {
        let app = App {
            ui: ui.as_weak(),
            store: Store::system(),
            entries: vec![],
            lines: vec![],
            seen: None,
            programs: vec![],
            now: trust_apps::Launch::default(),
            file: PathBuf::new(),
            pick_dir: PathBuf::new(),
            pick_list: vec![],
            pick_folder: false,
            timer: slint::Timer::default(),
        };
        APP.with(|a| *a.borrow_mut() = Some(app));
        connect(ui);
    }
    with(|app, ui| {
        app.read_programs();
        app.reload(ui);
    });
}

fn connect(ui: &SettingsWindow) {
    let u = on(ui);
    u.on_filter(|| with(|app, ui| app.push(ui)));
    u.on_unblock(|i| with(|app, ui| app.forget(ui, i)));
    u.on_ask_again(|i| with(|app, ui| app.forget(ui, i)));
    u.on_block_allowed(|i| with(|app, ui| app.block_allowed(ui, i)));
    u.on_begin_add(|| with(App::begin_add));
    u.on_filter_add(|| with(|app, ui| app.push_programs(ui)));
    u.on_add(|| with(App::add));
    u.on_pick_file(|| with(|app, ui| app.start_pick(ui, false)));
    u.on_save(|| with(|app, ui| app.start_pick(ui, true)));
    u.on_clear(|| {
        with(|app, ui| {
            if let Err(e) = trust::clear_journal(&app.store) {
                App::tell(ui, tr!("Не удалось очистить журнал: {0}", "Could not clear the journal: {0}", "Не вдалося очистити журнал: {0}", e), true);
            }
            app.reload(ui);
        })
    });
    u.on_pick_go(|p| with(|app, ui| app.pick_go(ui, PathBuf::from(p.as_str()))));
    u.on_pick_up(|| {
        with(|app, ui| {
            if let Some(up) = app.pick_dir.parent().map(Path::to_path_buf) {
                app.pick_go(ui, up);
            }
        })
    });
    u.on_pick_open(|i| with(|app, ui| app.pick_open(ui, i)));
    u.on_pick_accept(|| with(App::pick_accept));
}

/// "Back" closes what lies over the page first.
pub fn back(ui: &SettingsWindow) -> bool {
    let u = on(ui);
    let open = u.get_picking() || u.get_asking_clear() || u.get_adding();
    if u.get_picking() {
        u.set_picking(false);
    } else {
        u.set_asking_clear(false);
        u.set_adding(false);
    }
    open
}

/// Made-up lists for pictures: 0 blocked, 1 allowed, 2 the journal, 3 adding, 4 empty.
pub fn demo_data(ui: &SettingsWindow, state: i32) {
    let now = 1_798_260_000;
    let about = |name: &str, system, from: Option<Origin>, publisher: &str, signature| About { name: name.into(), system, from, publisher: publisher.into(), signature };
    let entry = |answer, what, about, by, ago: i64| Entry { answer, what, about, by, who: "alex".into(), when: now - ago };
    let file = |p: &str| trust::What::File { sha256: p.into(), path: p.into(), size: 1, places: vec![] };
    let app = |i: &str| trust::What::App { ids: vec![i.into()] };
    let site = |s: &str| Some(Origin::Internet(s.into()));
    let mut now_open = trust_apps::Launch::default();
    now_open.ids.push("flatpak:org.example.Chat".into());
    let entries = vec![
        entry(Answer::Blocked, app("android:com.example.puzzle"), about("Puzzle World", System::Android, None, "", Signature::Unchecked), By::Admin, 400),
        entry(Answer::Blocked, app("flatpak:org.example.Chat"), about("Chat", System::Linux, None, "", Signature::Unchecked), By::User, 9000),
        entry(Answer::Blocked, file("/home/alex/Downloads/FreeSpeedUp-Setup.exe"), about("FreeSpeedUp-Setup.exe", System::Windows, site("downloads.example.com"), "", Signature::None), By::User, 90_000),
        entry(Answer::Allowed, file("/home/alex/Downloads/npp.8.9.Installer.x64.exe"), about("npp.8.9.Installer.x64.exe", System::Windows, site("notepad-plus-plus.org"), "Notepad++", Signature::Valid), By::User, 7000),
        entry(Answer::Allowed, file("/home/alex/Downloads/krita-5.3.1-x86_64.AppImage"), about("krita-5.3.1-x86_64.AppImage", System::Linux, site("krita.org"), "", Signature::None), By::User, 260_000),
        entry(Answer::Allowed, file("/run/media/USB/backup.sh"), about("backup.sh", System::Script, Some(Origin::Medium("USB".into())), "", Signature::Unchecked), By::User, 700_000),
    ];
    let line = |event, i: usize, ago: i64| Line { when: now - ago, event, by: entries[i].by, about: entries[i].about.clone(), path: entries[i].path().into() };
    let lines = vec![
        line(Event::Asked, 5, 700_005),
        line(Event::Allowed, 5, 700_000),
        line(Event::Asked, 4, 260_020),
        line(Event::Allowed, 4, 260_000),
        line(Event::Refused, 2, 90_400),
        line(Event::Blocked, 2, 90_000),
        line(Event::Blocked, 1, 9000),
        line(Event::Asked, 3, 7030),
        line(Event::Allowed, 3, 7000),
        line(Event::Stopped, 2, 3000),
        line(Event::Blocked, 0, 400),
    ];
    let program = |name: &str, label: &str, source| Program { name: name.into(), icon: String::new(), source, label: label.into(), subject: Subject::App(vec![name.into()]) };
    let app = App {
        ui: ui.as_weak(),
        store: Store::system(),
        entries: if state == 4 { vec![] } else { entries },
        lines: if state == 4 { vec![] } else { lines },
        seen: None,
        programs: vec![
            program("Blender", "Flathub", installed::Source::Flatpak),
            program("Epic Games Launcher", "Windows", installed::Source::Windows),
            program("GIMP", "Ubuntu", installed::Source::Linux),
            program("Notepad++", "Windows", installed::Source::Windows),
            program("Telegram", "Android", installed::Source::Android),
        ],
        now: now_open,
        file: PathBuf::new(),
        pick_dir: PathBuf::new(),
        pick_list: vec![],
        pick_folder: false,
        timer: slint::Timer::default(),
    };
    let u = on(ui);
    u.set_tab(match state {
        1 => 1,
        2 => 2,
        _ => 0,
    });
    app.push(ui);
    app.push_programs(ui);
    u.set_may_for_all(true);
    u.set_chosen(1);
    u.set_adding(state == 3);
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The page itself, without a screen: add a file, lift the block, allow, ask again, clear.
    #[test]
    fn the_page_changes_what_counts() {
        let d = std::env::temp_dir().join(format!("favor-trust-page-{}", std::process::id()));
        std::fs::create_dir_all(&d).unwrap();
        let script = d.join("run.sh");
        std::fs::write(&script, "#!/bin/sh\n").unwrap();
        let text = d.join("notes.txt");
        std::fs::write(&text, "x").unwrap();
        let ui = crate::shots::offscreen_window();
        let store = Store { own: d.join("own"), admin: d.join("admin.json") };
        let app = App {
            ui: ui.as_weak(),
            store: store.clone(),
            entries: vec![],
            lines: vec![],
            seen: None,
            programs: vec![],
            now: trust_apps::Launch::default(),
            file: PathBuf::new(),
            pick_dir: PathBuf::new(),
            pick_list: vec![],
            pick_folder: false,
            timer: slint::Timer::default(),
        };
        APP.with(|a| *a.borrow_mut() = Some(app));
        connect(&ui);
        let u = on(&ui);
        with(App::reload);
        assert_eq!((u.get_blocked_count(), u.get_journal_count()), (0, 0));

        // What is not a program, or is the system's, is refused in the window.
        u.invoke_begin_add();
        for p in [text, PathBuf::from("/usr/bin/env")] {
            with(|app, ui| app.chose(ui, p));
            assert!(!u.get_add_problem().is_empty() && u.get_chosen_file().is_empty());
        }
        with(|app, ui| app.chose(ui, script.clone()));
        assert!(u.get_add_problem().is_empty());
        assert_eq!(u.get_chosen_file(), "run.sh");
        u.invoke_add();
        with(App::reload);
        assert!(!u.get_adding() && u.get_blocked_count() == 1);
        assert!(u.get_blocked().row_data(0).unwrap().fresh);
        assert!(trust::stop(&store, &[], std::slice::from_ref(&script)).is_some());

        // The line leaves, then the decision is gone and the file starts again.
        u.invoke_unblock(u.get_blocked().row_data(0).unwrap().index);
        assert!(u.get_blocked().row_data(0).unwrap().leaving);
        with(App::reload);
        assert_eq!(u.get_blocked_count(), 0);
        assert!(trust::stop(&store, &[], std::slice::from_ref(&script)).is_none());

        // The search and the journal: both changes are there, the newest first.
        assert_eq!(u.get_journal_count(), 2);
        u.set_decision(2);
        u.invoke_filter();
        assert_eq!(u.get_journal().row_count(), 1);
        u.set_decision(0);
        u.set_query("nothing like it".into());
        u.invoke_filter();
        assert_eq!((u.get_journal().row_count(), u.get_journal_count()), (0, 2));
        u.set_query("".into());

        // Clearing the journal leaves the decisions.
        u.invoke_begin_add();
        with(|app, ui| app.chose(ui, script.clone()));
        u.invoke_add();
        u.invoke_clear();
        assert_eq!((u.get_blocked_count(), u.get_journal_count()), (1, 0));

        let _ = std::fs::remove_dir_all(&d);
    }

    /// What can be blocked on this computer: `cargo test -p favor-settings -- --ignored the_menu --nocapture`.
    #[test]
    #[ignore]
    fn the_menu_of_this_computer() {
        let menu = installed::scan("en");
        for e in &menu {
            let argv = apps::expand_exec_standalone(&e.exec).map(|(p, a)| std::iter::once(p).chain(a).collect::<Vec<_>>()).unwrap_or_default();
            println!("{:32} {:?}", e.name, trust_apps::subject_of(&argv, &[]));
        }
    }

    #[test]
    fn the_journal_as_a_table() {
        let l = Line {
            when: 0,
            event: Event::Blocked,
            by: By::User,
            about: About { name: "=cmd|\"x\"!A1".into(), system: System::Windows, from: None, publisher: String::new(), signature: Signature::None },
            path: "/a, b".into(),
        };
        let t = csv(&[l]);
        let row = t.lines().nth(1).unwrap();
        assert!(row.contains("\"'=cmd|\"\"x\"\"!A1\"") && row.ends_with("\"/a, b\""), "{row}");
    }

    #[test]
    fn filters_of_the_journal() {
        let all = [Event::Asked, Event::Refused, Event::Allowed, Event::Blocked, Event::Unblocked, Event::Forgotten, Event::Stopped, Event::Changed, Event::Unasked];
        for e in all {
            assert!(decided(e, 0));
            assert_eq!((1..=4).filter(|f| decided(e, *f)).count(), 1, "{e:?}");
        }
        assert!(of_kind(System::Script, 2) && !of_kind(System::Script, 1) && of_kind(System::Android, 3));
    }
}
