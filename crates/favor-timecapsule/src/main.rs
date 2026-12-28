//! `favor-timecapsule` — the window; `--watch` — copies by themselves; `--now` — one copy;
//! `--screenshots DIR`.

mod places;
mod shots;
mod watch;

use favor_config::{tr, Settings};
use favor_timecapsule::list::Item;
use favor_timecapsule::restore::{Plan, Report, Target};
use favor_timecapsule::{config, human, Config, Error, Head, Kind, List, Progress};
use favor_ui::picker;
use places::{local, when};
use slint::{ComponentHandle, ModelRc, VecModel};
use std::cell::RefCell;
use std::path::{Path, PathBuf};
use std::sync::atomic::Ordering;
use std::sync::Arc;
use std::time::Duration;

slint::include_modules!();

const EVERY: [u32; 4] = [0, 1, 24, 168];
const KEEP: [u32; 3] = [10, 30, 100];
const DONE: i32 = 1;
const FAILED: i32 = 2;
const FOUND: usize = 500;

#[derive(Clone, Copy, PartialEq)]
enum Pick {
    Folder,
    Place,
    Elsewhere,
}

struct App {
    ui: slint::Weak<TimeCapsuleWindow>,
    home: PathBuf,
    config: Config,
    copies: Vec<Head>,
    list: Option<Arc<List>>,
    /// The folder shown: its number and the path in it.
    at: Option<(usize, String)>,
    items: Vec<Item>,
    progress: Arc<Progress>,
    plan: Option<(Plan, Target)>,
    pick: Pick,
    pick_dir: PathBuf,
    pick_list: Vec<picker::Entry>,
    tick: slint::Timer,
}

thread_local! {
    static APP: RefCell<Option<App>> = const { RefCell::new(None) };
}

fn with(f: impl FnOnce(&mut App, &TimeCapsuleWindow)) {
    APP.with(|a| {
        let Ok(mut a) = a.try_borrow_mut() else { return };
        let Some(app) = a.as_mut() else { return };
        if let Some(ui) = app.ui.upgrade() {
            f(app, &ui);
        }
    });
}

fn rows<T: Clone + 'static>(v: Vec<T>) -> ModelRc<T> {
    ModelRc::new(VecModel::from(v))
}

fn tell(ui: &TimeCapsuleWindow, kind: i32, text: String) {
    ui.set_message_kind(kind);
    ui.set_message(text.into());
}

fn copy_row(h: &Head, now: u64) -> CopyRow {
    let detail = if h.damaged {
        tr!("Повреждена", "Damaged", "Пошкоджено")
    } else {
        match h.kind {
            Kind::Hand => tr!("Вручную · {}", "By hand · {}", "Вручну · {}", human(h.bytes)),
            Kind::Auto => tr!("Сама · {}", "By itself · {}", "Сама · {}", human(h.bytes)),
            Kind::Before => tr!("До возврата · файлов: {}", "Before putting back · files: {}", "До повернення · файлів: {}", h.files),
        }
    };
    CopyRow { id: h.id.as_str().into(), title: when(h.created, now).into(), detail: detail.into(), kind: h.kind as i32, damaged: h.damaged }
}

fn copy_note(h: &Head) -> String {
    let mut s = tr!("Файлов: {}, {}. Заняла {}.", "Files: {}, {}. Took {}.", "Файлів: {}, {}. Зайняла {}.", h.files, human(h.bytes), human(h.added));
    if h.missed_count > 0 {
        s += " ";
        s += &tr!("Не прочитано: {}.", "Not read: {}.", "Не прочитано: {}.", h.missed_count);
    }
    s
}

impl App {
    /// `job` on a thread; the window counts along. Only one at a time.
    fn run<R: Send + 'static>(&mut self, ui: &TimeCapsuleWindow, work: &str, job: impl FnOnce(&Progress) -> Result<R, Error> + Send + 'static, then: impl FnOnce(&mut App, &TimeCapsuleWindow, Result<R, Error>) + Send + 'static) {
        if !ui.get_work().is_empty() {
            return;
        }
        ui.set_work(work.into());
        ui.set_progress(0.0);
        ui.set_progress_text(tr!("Смотрим файлы…", "Looking at the files…", "Переглядаємо файли…").into());
        let p = Arc::new(Progress::default());
        self.progress = p.clone();
        self.tick.start(slint::TimerMode::Repeated, Duration::from_millis(250), || {
            with(|app, ui| {
                let (n, of, b) = (app.progress.files.load(Ordering::Relaxed), app.progress.of.load(Ordering::Relaxed), app.progress.bytes.load(Ordering::Relaxed));
                if of > 0 {
                    ui.set_progress(n as f32 / of as f32);
                    ui.set_progress_text(tr!("{} из {} · {}", "{} of {} · {}", "{} із {} · {}", n, of, human(b)).into());
                }
            });
        });
        std::thread::spawn(move || {
            let r = job(&p);
            let _ = slint::invoke_from_event_loop(move || {
                with(|app, ui| {
                    app.tick.stop();
                    ui.set_work("".into());
                    then(app, ui, r);
                });
            });
        });
    }

    fn show_place(&mut self, ui: &TimeCapsuleWindow) {
        let store = self.config.place.clone().unwrap_or_else(|| Config::home_store(&self.home));
        let missing = self.config.place.as_ref().is_some_and(|p| !p.is_dir());
        let near = store.ancestors().find(|p| p.exists()).unwrap_or(Path::new("/")).to_path_buf();
        let title = match &self.config.place {
            None => tr!("На этом устройстве", "On this device", "На цьому пристрої"),
            Some(p) => p.file_name().map_or_else(|| p.to_string_lossy().into_owned(), |n| n.to_string_lossy().into_owned()),
        };
        ui.set_place_title(title.into());
        ui.set_place_detail(if missing { Error::NoPlace.message() } else { tr!("Свободно {}", "{} free", "Вільно {}", human(favor_timecapsule::free(&near).unwrap_or(0))) }.into());
        ui.set_place_missing(missing);
        ui.set_place_chosen(self.config.place.is_some());
        ui.set_same_disk(!missing && places::same_disk(&store, &self.home));
    }

    fn show_config(&mut self, ui: &TimeCapsuleWindow) {
        let folders = self
            .config
            .folders
            .iter()
            .map(|p| FolderRow { title: p.file_name().unwrap_or(p.as_os_str()).to_string_lossy().as_ref().into(), path: p.to_string_lossy().as_ref().into(), missing: !p.is_dir() })
            .collect();
        ui.set_folders(rows(folders));
        ui.set_programs(self.config.programs);
        // Switched off in the list of startup programs: then it is off.
        if !config::autostart_on(&self.home) {
            self.config.every_hours = 0;
        }
        ui.set_every(EVERY.iter().rposition(|e| *e <= self.config.every_hours).unwrap_or(0) as i32);
        ui.set_keep(KEEP.iter().rposition(|k| *k <= self.config.keep).unwrap_or(0) as i32);
        self.show_place(ui);
    }

    fn save_config(&mut self, ui: &TimeCapsuleWindow, c: Config) {
        let on = c.every_hours > 0;
        let turned = c.every_hours != self.config.every_hours;
        let done = c.save(&self.home).and_then(|()| if turned { config::set_autostart(&self.home, on) } else { Ok(()) });
        match done {
            Ok(()) => {
                self.config = c;
                if on && turned {
                    watch::start();
                }
            }
            Err(e) => tell(ui, FAILED, Error::Io(e).message()),
        }
        self.show_config(ui);
    }

    /// Reads the copies again; the one shown stays when it is still there.
    fn refresh(&mut self, ui: &TimeCapsuleWindow) {
        // Nothing is made just by looking.
        let there = self.config.place.is_some() || Config::home_store(&self.home).is_dir();
        let found = if there { self.config.open(&self.home) } else { Err(Error::NothingChosen) };
        self.copies = match &found {
            Ok(c) => c.copies(),
            Err(_) => Vec::new(),
        };
        // From now on another disk in this place is noticed.
        if let Some(c) = found.as_ref().ok().filter(|c| c.id != self.config.capsule) {
            self.save_config(ui, Config { capsule: c.id.clone(), ..self.config.clone() });
        }
        if let Err(e) = &found {
            if there && !matches!(e, Error::NoPlace) {
                tell(ui, FAILED, e.message());
            }
        }
        let now = favor_timecapsule::now();
        ui.set_copies(rows(self.copies.iter().map(|h| copy_row(h, now)).collect()));
        if !self.copies.iter().any(|h| h.id == ui.get_copy().as_str()) {
            self.leave(ui);
        }
        self.show_place(ui);
        if matches!(found, Err(Error::NoPlace)) {
            ui.set_place_missing(true);
            ui.set_place_detail(Error::NoPlace.message().into());
        }
    }

    fn leave(&mut self, ui: &TimeCapsuleWindow) {
        self.list = None;
        self.at = None;
        self.items.clear();
        ui.set_copy("".into());
        ui.set_query("".into());
        ui.set_items(ModelRc::default());
    }

    fn save_now(&mut self, ui: &TimeCapsuleWindow) {
        ui.set_message("".into());
        let (c, home) = (self.config.clone(), self.home.clone());
        self.run(
            ui,
            "save",
            move |p| {
                let capsule = c.open(&home)?;
                let lock = capsule.lock()?;
                capsule.save(&c.roots(&home), Kind::Hand, &lock, p)
            },
            |app, ui, r| match r {
                Ok(head) => {
                    app.refresh(ui);
                    match head {
                        None => tell(ui, DONE, tr!("С прошлой копии ничего не изменилось.", "Nothing changed since the last copy.", "З минулої копії нічого не змінилося.")),
                        Some(h) => {
                            let mut text = tr!("Копия готова. {}", "The copy is ready. {}", "Копія готова. {}", copy_note(&h));
                            if let Some(m) = h.missed.first().and_then(|m| favor_timecapsule::names::decode(m)) {
                                text += " ";
                                text += &tr!("Например: {}", "For example: {}", "Наприклад: {}", m.display());
                            }
                            tell(ui, if h.missed_count > 0 { FAILED } else { DONE }, text);
                            app.choose(ui, &h.id);
                        }
                    }
                }
                Err(e) => {
                    app.refresh(ui);
                    tell(ui, FAILED, e.message());
                }
            },
        );
    }

    fn choose(&mut self, ui: &TimeCapsuleWindow, id: &str) {
        let Some(h) = self.copies.iter().find(|h| h.id == id).cloned() else { return };
        self.leave(ui);
        ui.set_copy(id.into());
        ui.set_copy_title(when(h.created, favor_timecapsule::now()).into());
        ui.set_copy_note(if h.damaged { Error::Damaged.message() } else { copy_note(&h) }.into());
        ui.set_foreign(h.device != favor_timecapsule::device());
        ui.set_here("".into());
        ui.set_can_up(false);
        ui.set_loading(true);
        let (c, home, id) = (self.config.clone(), self.home.clone(), id.to_string());
        std::thread::spawn(move || {
            let r = c.open(&home).and_then(|c| c.read(&id)).map(Arc::new);
            let _ = slint::invoke_from_event_loop(move || {
                with(|app, ui| {
                    if ui.get_copy().as_str() != id {
                        return;
                    }
                    ui.set_loading(false);
                    match r {
                        Ok(l) => {
                            app.list = Some(l);
                            app.show_items(ui);
                        }
                        Err(e) => tell(ui, FAILED, e.message()),
                    }
                });
            });
        });
    }

    fn show_items(&mut self, ui: &TimeCapsuleWindow) {
        let Some(l) = &self.list else { return };
        let q = ui.get_query();
        self.items = if q.trim().is_empty() { l.children(self.at.as_ref().map(|(r, p)| (*r, p.as_str()))) } else { l.search(q.trim(), FOUND) };
        let now = favor_timecapsule::now();
        ui.set_items(rows(
            self.items
                .iter()
                .map(|i| ItemRow { name: i.name.as_str().into(), dir: i.dir, detail: if i.dir { "".into() } else { format!("{} · {}", human(i.size), when((i.modified / 1_000_000_000).max(0) as u64, now)).into() } })
                .collect(),
        ));
        ui.set_item(-1);
        ui.set_scroll_to_top(ui.get_scroll_to_top().wrapping_add(1));
        ui.set_can_up(self.at.is_some());
        let here = self.at.as_ref().map(|(r, p)| l.head.folders[*r].join(favor_timecapsule::names::decode(p).unwrap_or_default()).to_string_lossy().trim_end_matches('/').to_string());
        ui.set_here(here.unwrap_or_default().into());
    }

    fn open_item(&mut self, ui: &TimeCapsuleWindow, i: i32) {
        let Some(it) = self.items.get(i as usize).filter(|i| i.dir) else { return };
        self.at = Some((it.root, it.path.clone()));
        ui.set_query("".into());
        self.show_items(ui);
    }

    fn up(&mut self, ui: &TimeCapsuleWindow) {
        self.at = self.at.take().filter(|(_, p)| !p.is_empty()).map(|(r, p)| (r, p.rsplit_once('/').map_or(String::new(), |(d, _)| d.to_string())));
        ui.set_query("".into());
        self.show_items(ui);
    }

    // ---- Putting back ----

    fn picks(&self, ui: &TimeCapsuleWindow) -> Vec<(usize, String)> {
        match self.items.get(ui.get_item() as usize) {
            Some(i) => vec![(i.root, i.path.clone())],
            None => self.at.iter().cloned().collect(),
        }
    }

    fn put_back(&mut self, ui: &TimeCapsuleWindow, target: Target) {
        let Some(l) = self.list.clone() else { return };
        ui.set_message("".into());
        let (c, home, picks, to) = (self.config.clone(), self.home.clone(), self.picks(ui), target.clone());
        self.run(
            ui,
            "other",
            move |p| c.open(&home)?.plan(&l, &picks, &to, p),
            move |app, ui, r| match r {
                Err(e) => tell(ui, FAILED, e.message()),
                Ok(plan) if plan.is_empty() => {
                    let text = if plan.blocked > 0 {
                        tr!("Вернуть нельзя: на месте файлов теперь папки или ссылки ({}). Верните в новую папку.", "Cannot put back: folders or links are now where the files were ({}). Put them into a new folder.", "Повернути не можна: на місці файлів тепер теки або посилання ({}). Поверніть у нову теку.", plan.blocked)
                    } else {
                        tr!("Здесь всё так же, как в копии.", "Everything here is as in the copy.", "Тут усе так само, як у копії.")
                    };
                    tell(ui, if plan.blocked > 0 { FAILED } else { DONE }, text);
                }
                Ok(plan) => {
                    // A new folder writes over nothing: no question.
                    if let Target::Into(_) = target {
                        app.plan = Some((plan, target));
                        return app.do_restore(ui);
                    }
                    let mut text = tr!("Вернутся: {}.", "Come back: {}.", "Повернуться: {}.", plan.new);
                    if plan.replaced > 0 {
                        text += " ";
                        text += &tr!("Будут заменены старыми: {}. Нынешние сначала сохраним отдельной копией.", "Replaced by the older ones: {}. The present ones are kept as a copy first.", "Буде замінено старими: {}. Нинішні спочатку збережемо окремою копією.", plan.replaced);
                    }
                    if plan.blocked > 0 {
                        text += " ";
                        text += &tr!("Останутся как есть, потому что место занято: {}.", "Stay as they are because something else is in their place: {}.", "Залишаться як є, бо місце зайняте: {}.", plan.blocked);
                    }
                    text += " ";
                    text += &tr!("Файлы, появившиеся позже, не тронем.", "Files added later are not touched.", "Файлів, що з'явилися пізніше, не чіпатимемо.");
                    ui.set_dialog_title(tr!("Вернуть файлы?", "Put the files back?", "Повернути файли?").into());
                    ui.set_dialog_text(text.into());
                    ui.set_dialog("restore".into());
                    app.plan = Some((plan, target));
                }
            },
        );
    }

    fn do_restore(&mut self, ui: &TimeCapsuleWindow) {
        let Some((plan, target)) = self.plan.take() else { return };
        let (c, home) = (self.config.clone(), self.home.clone());
        self.run(
            ui,
            "restore",
            move |p| {
                let capsule = c.open(&home)?;
                let lock = capsule.lock()?;
                capsule.restore(plan, &target, &lock, p)
            },
            |app, ui, r| {
                app.refresh(ui);
                match r {
                    Ok(r) => {
                        let bad = !r.damaged.is_empty() || !r.failed.is_empty();
                        tell(ui, if bad { FAILED } else { DONE }, report(&r));
                    }
                    Err(Error::Stopped) => tell(ui, FAILED, tr!("Остановлено. Часть файлов уже возвращена.", "Stopped. Some of the files are back already.", "Зупинено. Частину файлів уже повернуто.")),
                    Err(e) => tell(ui, FAILED, e.message()),
                }
            },
        );
    }

    fn ask_delete(&mut self, ui: &TimeCapsuleWindow) {
        ui.set_dialog_title(tr!("Удалить копию?", "Delete the copy?", "Видалити копію?").into());
        ui.set_dialog_text(tr!("{}. Файлы на своих местах останутся, другие копии тоже.", "{}. The files themselves stay, and so do the other copies.", "{}. Файли на своїх місцях залишаться, інші копії теж.", ui.get_copy_title()).into());
        ui.set_dialog("delete".into());
    }

    fn accept(&mut self, ui: &TimeCapsuleWindow) {
        let what = ui.get_dialog();
        ui.set_dialog("".into());
        if what == "restore" {
            return self.do_restore(ui);
        }
        let (c, home, id) = (self.config.clone(), self.home.clone(), ui.get_copy().to_string());
        self.run(
            ui,
            "other",
            move |_| {
                let capsule = c.open(&home)?;
                let lock = capsule.lock()?;
                capsule.delete(&id, &lock)
            },
            |app, ui, r| {
                app.refresh(ui);
                match r {
                    Ok(()) => tell(ui, DONE, tr!("Копия удалена.", "The copy is deleted.", "Копію видалено.")),
                    Err(e) => tell(ui, FAILED, e.message()),
                }
            },
        );
    }

    // ---- Choosing folders ----

    fn start_pick(&mut self, ui: &TimeCapsuleWindow, what: Pick) {
        self.pick = what;
        ui.set_pick_title(
            match what {
                Pick::Folder => tr!("Какую папку копировать", "Which folder to copy", "Яку теку копіювати"),
                Pick::Place => tr!("Диск или папка для копий", "A disk or folder for the copies", "Диск або тека для копій"),
                Pick::Elsewhere => tr!("Где сделать папку с файлами", "Where to make the folder with the files", "Де зробити теку з файлами"),
            }
            .into(),
        );
        let icons = ui.global::<Icons>();
        let drives = picker::drives();
        let mut list: Vec<PickerPlace> = vec![PickerPlace { title: tr!("Домашняя папка", "Home", "Домашня тека").into(), path: self.home.to_string_lossy().as_ref().into(), icon: icons.get_home() }];
        list.extend(drives.iter().map(|(n, p)| PickerPlace { title: n.as_str().into(), path: p.to_string_lossy().as_ref().into(), icon: icons.get_usb() }));
        ui.set_pick_places(rows(list));
        let first = if what == Pick::Place { drives.first().map(|d| d.1.clone()) } else { None };
        self.pick_go(ui, first.unwrap_or_else(|| self.home.clone()));
        ui.set_picking(true);
    }

    fn pick_go(&mut self, ui: &TimeCapsuleWindow, dir: PathBuf) {
        self.pick_list = picker::list(&dir, &["-"]);
        self.pick_list.retain(|e| e.is_dir);
        ui.set_pick_entries(rows(self.pick_list.iter().map(|e| PickerEntry { name: e.name.as_str().into(), is_dir: true, detail: "".into() }).collect()));
        ui.set_pick_selected(-1);
        ui.set_pick_can_up(dir.parent().is_some());
        ui.set_pick_current(dir.to_string_lossy().as_ref().into());
        self.pick_dir = dir;
    }

    fn pick_accept(&mut self, ui: &TimeCapsuleWindow) {
        let dir = self.pick_list.get(ui.get_pick_selected() as usize).map_or_else(|| self.pick_dir.clone(), |e| e.path.clone());
        ui.set_picking(false);
        match self.pick {
            Pick::Folder => {
                let mut c = self.config.clone();
                if !c.folders.contains(&dir) {
                    c.folders.push(dir);
                    self.save_config(ui, c);
                }
            }
            Pick::Place => {
                // The folder of the capsule itself, or one inside the home store: the folder above is meant.
                let dir = if dir.ends_with(favor_timecapsule::FOLDER) { dir.parent().map(Path::to_path_buf).unwrap_or(dir) } else { dir };
                self.save_config(ui, Config { place: Some(dir), capsule: String::new(), ..self.config.clone() });
                self.refresh(ui);
            }
            Pick::Elsewhere => {
                let t = local(favor_timecapsule::now());
                let name = tr!("Возвращённые файлы {}", "Restored files {}", "Повернуті файли {}", format!("{}-{:02}-{:02} {:02}.{:02}", t.tm_year + 1900, t.tm_mon + 1, t.tm_mday, t.tm_hour, t.tm_min));
                let to = (1..1000).map(|n| dir.join(if n == 1 { name.clone() } else { format!("{name} ({n})") })).find(|p| p.symlink_metadata().is_err());
                if let Some(to) = to {
                    self.put_back(ui, Target::Into(to));
                }
            }
        }
    }
}

fn report(r: &Report) -> String {
    let mut s = match &r.folder {
        Some(f) => tr!("Файлов возвращено: {}. Они в папке {}.", "Files put back: {}. They are in {}.", "Файлів повернуто: {}. Вони в теці {}.", r.done, f.display()),
        None => tr!("Файлов возвращено: {}.", "Files put back: {}.", "Файлів повернуто: {}.", r.done),
    };
    if r.before.is_some() {
        s += " ";
        s += &tr!("То, что было, — в отдельной копии слева.", "What was there is a copy of its own on the left.", "Те, що було, — в окремій копії ліворуч.");
    }
    if let Some(f) = r.damaged.first() {
        s += " ";
        s += &tr!("Повреждены в копии и не возвращены: {} (например, {}).", "Damaged in the copy and not put back: {} (for example {}).", "Пошкоджено в копії й не повернуто: {} (наприклад, {}).", r.damaged.len(), f);
    }
    if let Some(f) = r.failed.first() {
        s += " ";
        s += &tr!("Не удалось вернуть: {} (например, {}).", "Could not be put back: {} (for example {}).", "Не вдалося повернути: {} (наприклад, {}).", r.failed.len(), f);
    }
    s
}

fn wire(ui: &TimeCapsuleWindow) {
    ui.on_save_now(|| with(App::save_now));
    ui.on_stop(|| with(|app, _| app.progress.stop.store(true, Ordering::Relaxed)));
    ui.on_choose_copy(|id| {
        with(|app, ui| {
            ui.set_message("".into());
            app.choose(ui, &id);
        });
    });
    ui.on_open_item(|i| with(|app, ui| app.open_item(ui, i)));
    ui.on_up(|| with(App::up));
    ui.on_search(|| with(App::show_items));
    ui.on_put_back(|| with(|app, ui| app.put_back(ui, Target::Original)));
    ui.on_put_elsewhere(|| with(|app, ui| app.start_pick(ui, Pick::Elsewhere)));
    ui.on_delete_copy(|| with(App::ask_delete));
    ui.on_accept(|| with(App::accept));
    ui.on_ask_settings(|| {
        with(|app, ui| {
            app.show_config(ui);
            ui.set_dialog("settings".into());
        });
    });
    ui.on_add_folder(|| with(|app, ui| app.start_pick(ui, Pick::Folder)));
    ui.on_remove_folder(|i| {
        with(|app, ui| {
            let mut c = app.config.clone();
            if (i as usize) < c.folders.len() {
                c.folders.remove(i as usize);
                app.save_config(ui, c);
            }
        });
    });
    ui.on_choose_place(|| with(|app, ui| app.start_pick(ui, Pick::Place)));
    ui.on_place_here(|| {
        with(|app, ui| {
            app.save_config(ui, Config { place: None, capsule: String::new(), ..app.config.clone() });
            app.refresh(ui);
        });
    });
    ui.on_changed_settings(|| {
        with(|app, ui| {
            let c = Config {
                programs: ui.get_programs(),
                every_hours: EVERY[(ui.get_every() as usize).min(EVERY.len() - 1)],
                keep: KEEP[(ui.get_keep() as usize).min(KEEP.len() - 1)],
                ..app.config.clone()
            };
            app.save_config(ui, c);
        });
    });
    ui.on_pick_go(|p| with(|app, ui| app.pick_go(ui, PathBuf::from(p.as_str()))));
    ui.on_pick_up(|| {
        with(|app, ui| {
            if let Some(p) = app.pick_dir.parent().map(Path::to_path_buf) {
                app.pick_go(ui, p);
            }
        });
    });
    ui.on_pick_open(|i| {
        with(|app, ui| {
            if let Some(p) = app.pick_list.get(i as usize).map(|e| e.path.clone()) {
                app.pick_go(ui, p);
            }
        });
    });
    ui.on_pick_accept(|| with(App::pick_accept));
}

fn start(ui: &TimeCapsuleWindow, home: PathBuf) {
    let app = App {
        ui: ui.as_weak(),
        config: Config::load(&home),
        home,
        copies: Vec::new(),
        list: None,
        at: None,
        items: Vec::new(),
        progress: Arc::default(),
        plan: None,
        pick: Pick::Folder,
        pick_dir: PathBuf::new(),
        pick_list: Vec::new(),
        tick: slint::Timer::default(),
    };
    APP.with(|a| *a.borrow_mut() = Some(app));
    wire(ui);
    with(|app, ui| {
        app.show_config(ui);
        app.refresh(ui);
    });
}

/// The files are the person's: started by a system window as root, the program goes on as them.
fn become_the_person() {
    use std::os::unix::process::CommandExt;
    const BOX: &str = "/usr/bin/favor-box";
    // SAFETY: geteuid is always safe.
    if unsafe { libc::geteuid() } == 0 && favor_config::session_account().is_some() && Path::new(BOX).exists() {
        if let Ok(me) = std::env::current_exe() {
            let e = std::process::Command::new(BOX).args(["as-user", "--"]).arg(me).args(std::env::args_os().skip(1)).exec();
            eprintln!("favor-timecapsule: {e}");
            std::process::exit(1);
        }
    }
}

fn main() -> Result<(), Box<dyn std::error::Error>> {
    let args: Vec<String> = std::env::args_os().map(|a| a.to_string_lossy().into_owned()).collect();
    let arg = args.get(1).map(String::as_str);
    if arg == Some("--screenshots") {
        return shots::render(Path::new(args.get(2).map_or(".", String::as_str)));
    }
    become_the_person();
    let home = favor_config::user_home();
    let settings = Settings::load(&favor_config::favor_root());
    match arg {
        Some("--watch") => {
            favor_ui::apply_language(&settings.locale.language);
            watch::run(&home);
            return Ok(());
        }
        Some("--now") => {
            let c = Config::load(&home);
            let capsule = c.open(&home).map_err(|e| e.message())?;
            let lock = capsule.lock().map_err(|e| e.message())?;
            let h = capsule.save(&c.roots(&home), Kind::Hand, &lock, &Progress::default()).map_err(|e| e.message())?;
            println!("{}", h.map_or_else(|| "-".into(), |h| copy_note(&h)));
            return Ok(());
        }
        _ => {}
    }

    favor_ui::prefer_software_renderer();
    let ui = TimeCapsuleWindow::new()?;
    favor_ui::init_app("favor-timecapsule", &settings.locale.language);
    let theme = ui.global::<Theme>();
    theme.set_dark(settings.appearance.dark);
    theme.set_accent(favor_ui::accent_color(settings.appearance.accent));
    theme.set_animations(settings.appearance.animations);
    favor_ui::apply_accessibility!(theme, &settings);
    favor_ui::follow_settings!(ui, Theme);
    start(&ui, home);
    ui.run()?;
    // A copy being made is stopped in good order: what is not finished leaves nothing behind.
    with(|app, _| app.progress.stop.store(true, Ordering::Relaxed));
    Ok(())
}
