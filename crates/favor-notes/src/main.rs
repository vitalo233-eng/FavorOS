//! FavorOS Notes. `favor-notes` opens the notebook, `favor-notes --quick` a small window for a
//! thought (the compositor starts it on its key); a second start only raises the first.
//! `favor-notes --screenshots DIR` draws the windows into pictures without a display.

use std::cell::{Cell, RefCell};
use std::collections::{HashMap, HashSet};
use std::rc::Rc;
use std::sync::mpsc;
use std::time::Duration;

use favor_config::tr;
use favor_notes::{instance, notes_dir, save_note, toggle_checkbox, Library, Note, SaveOutcome, Stamp};
use slint::winit_030::WinitWindowAccessor;
use slint::{ComponentHandle, ModelRc, SharedString, Timer, TimerMode, VecModel};

slint::include_modules!();

/// The list shows this many notes; search narrows it.
const LIST_LIMIT: usize = 400;
const AUTOSAVE: Duration = Duration::from_millis(700);
const RETRY: Duration = Duration::from_secs(3);
const UNDO_SHOWN: Duration = Duration::from_secs(8);

enum Job {
    Save(Note),
    Barrier(mpsc::Sender<()>),
}

struct Done {
    id: String,
    result: std::io::Result<SaveOutcome>,
}

thread_local! {
    static APP: RefCell<Option<Rc<App>>> = const { RefCell::new(None) };
}

fn with_app(f: impl FnOnce(Rc<App>)) {
    if let Some(a) = APP.with(|a| a.borrow().clone()) {
        f(a);
    }
}

struct App {
    lib: RefCell<Library>,
    jobs: mpsc::Sender<Job>,
    done: mpsc::Receiver<Done>,
    main: RefCell<Option<NotesWindow>>,
    quick: RefCell<Option<QuickWindow>>,
    /// The note open in the notebook / in the quick window.
    main_id: RefCell<String>,
    quick_id: RefCell<String>,
    /// Typed since the last save.
    dirty: RefCell<HashSet<String>>,
    save_timer: Timer,
    undo_timer: Timer,
    undo: RefCell<Option<Note>>,
    loading: Cell<bool>,
    query: RefCell<String>,
    status: RefCell<(String, bool)>,
}

fn spawn_writer(dir: std::path::PathBuf) -> (mpsc::Sender<Job>, mpsc::Receiver<Done>) {
    let (jtx, jrx) = mpsc::channel::<Job>();
    let (dtx, drx) = mpsc::channel::<Done>();
    std::thread::spawn(move || {
        // The writer knows what each file looked like after its own last write, so two quick saves
        // in a row are not taken for somebody else's change.
        let mut stamps: HashMap<String, Stamp> = HashMap::new();
        for job in jrx {
            match job {
                Job::Barrier(ack) => {
                    let _ = ack.send(());
                }
                Job::Save(mut note) => {
                    if let Some(s) = stamps.get(&note.id) {
                        note.stamp = Some(*s);
                    }
                    let result = save_note(&dir, &note);
                    match &result {
                        Ok(SaveOutcome::Saved(s)) => {
                            stamps.insert(note.id.clone(), *s);
                        }
                        Ok(SaveOutcome::Copy { id, stamp }) => {
                            stamps.insert(id.clone(), *stamp);
                        }
                        Err(_) => {}
                    }
                    let _ = dtx.send(Done { id: note.id.clone(), result });
                    let _ = slint::invoke_from_event_loop(|| with_app(|a| a.drain_done()));
                }
            }
        }
    });
    (jtx, drx)
}

fn date_text(unix: u64) -> String {
    let t = favor_ui::clock::from_unix(unix as libc::time_t);
    let now = favor_ui::clock::from_unix(favor_notes::now_unix() as libc::time_t);
    if (t.year, t.month, t.day) == (now.year, now.month, now.day) {
        favor_ui::clock::time_text(&t, true, false)
    } else {
        favor_ui::clock::short_date(&t, favor_config::i18n::lang())
    }
}

fn row_of(n: &Note) -> NoteRow {
    let (done, total) = n.checklist_progress();
    NoteRow {
        id: n.id.clone().into(),
        title: n.display_title().into(),
        preview: n.preview.clone().into(),
        date: date_text(n.modified).into(),
        pinned: n.pinned,
        badge: if total > 0 { format!("{done}/{total}").into() } else { SharedString::new() },
    }
}

fn raise(w: &slint::Window) {
    let _ = w.show();
    w.with_winit_window(|ww| {
        ww.set_minimized(false);
        ww.focus_window();
    });
}

impl App {
    fn new(lib: Library, loading: bool) -> Rc<App> {
        let (jobs, done) = spawn_writer(lib.dir.clone());
        Rc::new(App {
            lib: RefCell::new(lib),
            jobs,
            done,
            main: RefCell::new(None),
            quick: RefCell::new(None),
            main_id: RefCell::new(String::new()),
            quick_id: RefCell::new(String::new()),
            dirty: RefCell::new(HashSet::new()),
            save_timer: Timer::default(),
            undo_timer: Timer::default(),
            undo: RefCell::new(None),
            loading: Cell::new(loading),
            query: RefCell::new(String::new()),
            status: RefCell::new((String::new(), false)),
        })
    }

    fn main_win(&self) -> Option<NotesWindow> {
        self.main.borrow().as_ref().map(|w| w.clone_strong())
    }

    fn set_status(&self, text: String, error: bool) {
        *self.status.borrow_mut() = (text.clone(), error);
        if let Some(w) = self.main_win() {
            w.set_status(text.clone().into());
            w.set_status_error(error);
        }
        if let Some(w) = self.quick.borrow().as_ref() {
            w.set_status(text.into());
            w.set_status_error(error);
        }
    }

    /// Takes the text from the windows into the notes that were typed in.
    fn collect_typed(&self) {
        let mut lib = self.lib.borrow_mut();
        if let Some(w) = self.main_win() {
            let id = self.main_id.borrow().clone();
            if self.dirty.borrow().contains(&id) {
                if let Some(n) = lib.get_mut(&id) {
                    n.title = w.get_active_title().to_string();
                    n.body = w.get_active_body().to_string();
                    n.modified = favor_notes::now_unix();
                    n.reindex();
                }
            }
        }
        if let Some(w) = self.quick.borrow().as_ref() {
            let id = self.quick_id.borrow().clone();
            if self.dirty.borrow().contains(&id) {
                if let Some(n) = lib.get_mut(&id) {
                    n.body = w.get_body().to_string();
                    n.modified = favor_notes::now_unix();
                    n.reindex();
                }
            }
        }
    }

    /// Hands every typed note to the writer.
    fn flush(&self) {
        self.save_timer.stop();
        self.collect_typed();
        let ids: Vec<String> = self.dirty.borrow_mut().drain().collect();
        let lib = self.lib.borrow();
        let mut sent = false;
        for id in ids {
            if let Some(n) = lib.get(&id) {
                // An empty draft is not a note.
                if n.is_empty() && n.stamp.is_none() {
                    continue;
                }
                let _ = self.jobs.send(Job::Save(n.clone()));
                sent = true;
            }
        }
        drop(lib);
        if sent {
            self.set_status(tr!("Сохраняется…", "Saving…", "Зберігається…"), false);
        }
    }

    /// Saves and waits until it is on disk (closing, deleting).
    fn flush_sync(&self) {
        self.flush();
        let (tx, rx) = mpsc::channel();
        if self.jobs.send(Job::Barrier(tx)).is_ok() {
            let _ = rx.recv_timeout(Duration::from_secs(10));
        }
        self.drain_done();
    }

    fn drain_done(&self) {
        let mut changed = false;
        while let Ok(d) = self.done.try_recv() {
            match d.result {
                Ok(SaveOutcome::Saved(stamp)) => {
                    if let Some(n) = self.lib.borrow_mut().get_mut(&d.id) {
                        n.stamp = Some(stamp);
                    }
                    if self.dirty.borrow().is_empty() {
                        self.set_status(tr!("Сохранено", "Saved", "Збережено"), false);
                    }
                    changed = true;
                }
                Ok(SaveOutcome::Copy { id, stamp: _ }) => {
                    // Somebody else changed the file: the text was kept as a new note.
                    let path = self.lib.borrow().dir.join(format!("{id}.md"));
                    if let Some(copy) = favor_notes::read_note(&path) {
                        self.lib.borrow_mut().notes.push(copy);
                    }
                    self.set_status(
                        tr!(
                            "Файл изменила другая программа. Ваш текст сохранён отдельной заметкой.",
                            "Another program changed this file. Your text is kept as a separate note.",
                            "Файл змінила інша програма. Ваш текст збережено окремою нотаткою."
                        ),
                        true,
                    );
                    changed = true;
                }
                Err(e) => {
                    // The text is still here; try again.
                    self.dirty.borrow_mut().insert(d.id);
                    self.set_status(
                        tr!(
                            "Не удалось сохранить: {}. Текст остался в окне, пробую ещё раз.",
                            "Could not save: {}. The text is still here, trying again.",
                            "Не вдалося зберегти: {}. Текст залишився у вікні, пробую ще раз.",
                            e
                        ),
                        true,
                    );
                    self.save_timer.start(TimerMode::SingleShot, RETRY, || with_app(|a| a.flush()));
                }
            }
        }
        if changed {
            self.lib.borrow_mut().sort();
            self.refresh_list();
        }
    }

    fn typed(&self, id: &str) {
        self.dirty.borrow_mut().insert(id.to_string());
        self.save_timer.start(TimerMode::SingleShot, AUTOSAVE, || with_app(|a| a.flush()));
    }

    fn refresh_list(&self) {
        let Some(w) = self.main_win() else { return };
        let lib = self.lib.borrow();
        let found = lib.search(&self.query.borrow());
        let total = found.len();
        let rows: Vec<NoteRow> = found.into_iter().take(LIST_LIMIT).map(row_of).collect();
        let shown = rows.len();
        w.set_notes(ModelRc::new(VecModel::from(rows)));
        w.set_list_info(if total > shown {
            tr!("Показано {} из {}. Уточните поиск.", "Showing {} of {}. Narrow the search.", "Показано {} з {}. Уточніть пошук.", shown, total).into()
        } else {
            SharedString::new()
        });
        w.set_loading(self.loading.get());
    }

    fn select(&self, id: &str) {
        self.flush_sync();
        let prev = self.main_id.borrow().clone();
        if prev != id {
            self.lib.borrow_mut().discard_if_empty(&prev);
        }
        *self.main_id.borrow_mut() = id.to_string();
        let Some(w) = self.main_win() else { return };
        {
            let lib = self.lib.borrow();
            match lib.get(id) {
                Some(n) => {
                    w.set_active_id(n.id.clone().into());
                    w.set_active_title(n.title.clone().into());
                    w.set_active_body(n.body.clone().into());
                    w.set_active_pinned(n.pinned);
                    w.set_active_readonly(n.too_large);
                    w.set_active_can_pin(!n.plain);
                }
                None => {
                    w.set_active_id("".into());
                    w.set_active_title("".into());
                    w.set_active_body("".into());
                }
            }
        }
        self.refresh_list();
    }

    fn new_note(&self) {
        let reuse = {
            let id = self.main_id.borrow().clone();
            self.lib.borrow().get(&id).is_some_and(|n| n.is_empty() && n.stamp.is_none()).then_some(id)
        };
        let id = reuse.unwrap_or_else(|| self.lib.borrow_mut().new_draft());
        self.select(&id);
    }

    fn delete_active(&self) {
        let id = self.main_id.borrow().clone();
        // What is being written must reach the disk before the file is moved.
        self.flush_sync();
        let removed = self.lib.borrow_mut().delete(&id);
        match removed {
            Ok(Some(note)) => {
                if !note.is_empty() {
                    self.show_undo(note);
                }
                self.dirty.borrow_mut().remove(&id);
                *self.main_id.borrow_mut() = String::new();
                self.select("");
            }
            Ok(None) => {}
            Err(e) => self.set_status(tr!("Не удалось удалить: {}", "Could not delete: {}", "Не вдалося видалити: {}", e), true),
        }
    }

    fn show_undo(&self, note: Note) {
        *self.undo.borrow_mut() = Some(note);
        if let Some(w) = self.main_win() {
            w.set_undo_text(tr!("Заметка удалена", "Note deleted", "Нотатку видалено").into());
        }
        self.undo_timer.start(TimerMode::SingleShot, UNDO_SHOWN, || with_app(|a| a.hide_undo()));
    }

    fn hide_undo(&self) {
        self.undo_timer.stop();
        *self.undo.borrow_mut() = None;
        if let Some(w) = self.main_win() {
            w.set_undo_text("".into());
        }
    }

    fn undo_delete(&self) {
        let Some(note) = self.undo.borrow_mut().take() else { return };
        let id = note.id.clone();
        if let Err(e) = self.lib.borrow_mut().undelete(note) {
            self.set_status(tr!("Не удалось вернуть заметку: {}", "Could not bring the note back: {}", "Не вдалося повернути нотатку: {}", e), true);
            return;
        }
        self.hide_undo();
        self.select(&id);
    }

    fn toggle_pin(&self) {
        let id = self.main_id.borrow().clone();
        self.collect_typed();
        let pinned = {
            let mut lib = self.lib.borrow_mut();
            let Some(n) = lib.get_mut(&id) else { return };
            if n.plain {
                return;
            }
            n.pinned = !n.pinned;
            n.pinned
        };
        if let Some(w) = self.main_win() {
            w.set_active_pinned(pinned);
        }
        self.dirty.borrow_mut().insert(id);
        self.flush();
        self.refresh_list();
    }

    fn open_main(self: &Rc<Self>) {
        if let Some(w) = self.main_win() {
            raise(w.window());
            return;
        }
        let w = NotesWindow::new().expect("NotesWindow");
        favor_ui::init_app("favor-notes", favor_config::i18n::lang());
        favor_ui::follow_settings!(&w, Theme);
        favor_ui::on_back({
            let weak = w.as_weak();
            move || {
                let open = weak.upgrade().filter(|w| w.get_narrow() && !w.get_active_id().is_empty());
                open.map(|w| w.invoke_leave_note()).is_some()
            }
        });
        let weak = Rc::downgrade(self);
        macro_rules! on {
            ($setter:ident, |$app:ident $(, $arg:ident)*| $body:expr) => {{
                let weak = weak.clone();
                w.$setter(move |$($arg),*| {
                    if let Some($app) = weak.upgrade() {
                        $body
                    }
                });
            }};
        }
        on!(on_search, |app, q| {
            *app.query.borrow_mut() = q.to_string();
            app.refresh_list();
        });
        on!(on_select, |app, id| app.select(id.as_str()));
        on!(on_new_note, |app| app.new_note());
        on!(on_edited, |app| {
            let id = app.main_id.borrow().clone();
            app.typed(&id);
        });
        on!(on_toggle_check, |app, offset| {
            let main = app.main.borrow().as_ref().map(|w| w.clone_strong());
            let Some(w) = main else { return };
            let (text, cursor) = toggle_checkbox(w.get_active_body().as_str(), offset.max(0) as usize);
            w.set_active_body(text.into());
            w.set_caret_request(cursor as i32);
            w.set_caret_serial(w.get_caret_serial() + 1);
            let id = app.main_id.borrow().clone();
            app.typed(&id);
        });
        on!(on_toggle_pin, |app| app.toggle_pin());
        on!(on_delete_active, |app| app.delete_active());
        on!(on_undo_delete, |app| app.undo_delete());
        on!(on_leave_note, |app| app.select(""));
        {
            let weak = weak.clone();
            w.window().on_close_requested(move || {
                if let Some(app) = weak.upgrade() {
                    app.flush_sync();
                    let id = app.main_id.borrow().clone();
                    app.lib.borrow_mut().discard_if_empty(&id);
                }
                slint::CloseRequestResponse::HideWindow
            });
        }
        let (text, err) = self.status.borrow().clone();
        w.set_status(text.into());
        w.set_status_error(err);
        *self.main.borrow_mut() = Some(w.clone_strong());
        self.refresh_list();
        raise(w.window());
    }

    fn open_quick(self: &Rc<Self>) {
        if let Some(w) = self.quick.borrow().as_ref() {
            raise(w.window());
            return;
        }
        let id = self.lib.borrow_mut().new_draft();
        *self.quick_id.borrow_mut() = id;
        let w = QuickWindow::new().expect("QuickWindow");
        favor_ui::init_app("favor-notes", favor_config::i18n::lang());
        favor_ui::follow_settings!(&w, Theme);
        let weak = Rc::downgrade(self);
        {
            let weak = weak.clone();
            w.on_edited(move || {
                if let Some(app) = weak.upgrade() {
                    let id = app.quick_id.borrow().clone();
                    app.typed(&id);
                }
            });
        }
        {
            let weak = weak.clone();
            w.on_done(move || {
                if let Some(app) = weak.upgrade() {
                    app.close_quick();
                }
            });
        }
        {
            let weak = weak.clone();
            w.on_open_all(move || {
                if let Some(app) = weak.upgrade() {
                    app.open_main();
                    app.close_quick();
                }
            });
        }
        {
            let weak = weak.clone();
            w.window().on_close_requested(move || {
                if let Some(app) = weak.upgrade() {
                    app.close_quick();
                }
                slint::CloseRequestResponse::HideWindow
            });
        }
        *self.quick.borrow_mut() = Some(w.clone_strong());
        raise(w.window());
    }

    fn close_quick(&self) {
        let Some(w) = self.quick.borrow_mut().take() else { return };
        self.flush_sync();
        let id = self.quick_id.borrow().clone();
        self.lib.borrow_mut().discard_if_empty(&id);
        let _ = w.hide();
        // Dropped on the next turn: this may be running inside the window's own handler.
        Timer::single_shot(Duration::ZERO, move || drop(w));
        self.refresh_list();
    }

    fn on_wish(self: &Rc<Self>, wish: &str) {
        if wish == "quick" {
            self.open_quick();
        } else {
            self.open_main();
        }
    }
}

fn main() {
    favor_ui::prefer_software_renderer();
    let args: Vec<String> = std::env::args().collect();
    favor_config::i18n::init_from_settings();
    if let Some(i) = args.iter().position(|a| a == "--screenshots") {
        let out = std::path::PathBuf::from(args.get(i + 1).map(String::as_str).unwrap_or("."));
        if let Err(e) = shots::render_all(&out) {
            eprintln!("favor-notes: {e}");
            std::process::exit(1);
        }
        return;
    }
    let wish = if args.iter().any(|a| a == "--quick") { "quick" } else { "show" };

    // The first start is the program; a later one asks it to show a window and leaves.
    let listener = match instance::claim(&instance::socket_path(), wish) {
        Ok(instance::Claim::Handed) => return,
        Ok(instance::Claim::Primary(l)) => Some(l),
        // No socket (a read-only runtime folder): still works, only without the single instance.
        Err(_) => None,
    };

    let dir = notes_dir();
    let app = App::new(Library { dir: dir.clone(), notes: Vec::new() }, true);
    APP.with(|a| *a.borrow_mut() = Some(app.clone()));

    // Reading the folder happens off the window's thread.
    let (tx, rx) = mpsc::channel::<Library>();
    {
        let old = favor_config::favor_root().join("notes.toml");
        let dir = dir.clone();
        std::thread::spawn(move || {
            let _ = tx.send(Library::scan(&dir, Some(&old)));
        });
    }
    let poll = Rc::new(Timer::default());
    {
        let keep = poll.clone();
        let app2 = app.clone();
        poll.start(TimerMode::Repeated, Duration::from_millis(40), move || {
            if let Ok(scanned) = rx.try_recv() {
                {
                    let mut lib = app2.lib.borrow_mut();
                    // Drafts opened while the folder was being read stay.
                    let drafts: Vec<Note> = lib.notes.drain(..).filter(|n| !scanned.notes.iter().any(|s| s.id == n.id)).collect();
                    lib.notes = scanned.notes;
                    lib.notes.extend(drafts);
                    lib.sort();
                }
                app2.loading.set(false);
                app2.refresh_list();
                keep.stop();
            }
        });
    }

    if let Some(l) = listener {
        instance::serve(l, move |wish| {
            let _ = slint::invoke_from_event_loop(move || with_app(|a| a.on_wish(&wish)));
        });
    }

    app.on_wish(wish);
    let _ = slint::run_event_loop();
    app.flush_sync();
    let _ = std::fs::remove_file(instance::socket_path());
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

    fn frame(window: &MinimalSoftwareWindow, w: u32, h: u32, path: &std::path::Path) -> Result<(), Box<dyn std::error::Error>> {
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

    pub fn render_all(out: &std::path::Path) -> Result<(), Box<dyn std::error::Error>> {
        std::fs::create_dir_all(out)?;
        let window = MinimalSoftwareWindow::new(RepaintBufferType::NewBuffer);
        slint::platform::set_platform(Box::new(Offscreen(window.clone()))).map_err(|e| format!("{e}"))?;
        favor_ui::apply_language("ru");
        let demo = std::env::temp_dir().join(format!("favor-notes-shots-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&demo);
        let mut lib = Library { dir: demo.clone(), notes: Vec::new() };
        for (title, body, pinned) in [
            ("Список покупок", "- [x] Молоко\n- [ ] Хлеб\n- [ ] Сыр", true),
            ("Идеи для проекта", "Сделать быстрый ввод заметок по горячей клавише.\nПроверить поиск по длинным текстам.", false),
            ("Meeting notes", "# Agenda\n\nRelease on Friday. Check the tablet build.", false),
            ("", "Телефон мастера: позвонить после обеда", false),
        ] {
            let id = lib.new_draft();
            let n = lib.get_mut(&id).unwrap();
            n.title = title.into();
            n.body = body.into();
            n.pinned = pinned;
            n.reindex();
            let n = n.clone();
            if let Ok(SaveOutcome::Saved(s)) = save_note(&demo, &n) {
                lib.get_mut(&id).unwrap().stamp = Some(s);
            }
        }
        lib.sort();
        let first = lib.notes[0].id.clone();
        let app = App::new(lib, false);
        for (dark, name) in [(true, "dark"), (false, "light")] {
            let w = NotesWindow::new()?;
            w.global::<Theme>().set_animations(false);
            w.global::<Theme>().set_dark(dark);
            *app.main.borrow_mut() = Some(w.clone_strong());
            app.select("");
            app.refresh_list();
            window.set_size(slint::PhysicalSize::new(900, 600));
            w.show()?;
            frame(&window, 900, 600, &out.join(format!("notes-none-{name}.png")))?;
            app.select(&first);
            w.set_status(tr!("Сохранено", "Saved", "Збережено").into());
            window.set_size(slint::PhysicalSize::new(900, 600));
            w.show()?;
            frame(&window, 900, 600, &out.join(format!("notes-{name}.png")))?;
            w.set_undo_text(tr!("Заметка удалена", "Note deleted", "Нотатку видалено").into());
            frame(&window, 900, 600, &out.join(format!("notes-undo-{name}.png")))?;
            // A tablet or phone in portrait: one pane at a time.
            w.set_undo_text("".into());
            window.set_size(slint::PhysicalSize::new(420, 640));
            frame(&window, 420, 640, &out.join(format!("notes-narrow-{name}.png")))?;
            w.hide()?;
            let q = QuickWindow::new()?;
            q.global::<Theme>().set_animations(false);
            q.global::<Theme>().set_dark(dark);
            q.set_body("Позвонить в сервис, спросить про гарантию".into());
            q.set_status(tr!("Сохранено", "Saved", "Збережено").into());
            window.set_size(slint::PhysicalSize::new(440, 360));
            q.show()?;
            frame(&window, 440, 360, &out.join(format!("quick-{name}.png")))?;
            q.hide()?;
        }
        let _ = std::fs::remove_dir_all(&demo);
        Ok(())
    }

    #[test]
    fn typing_goes_into_the_new_note_also_beside_an_open_one() {
        use slint::platform::WindowEvent;
        let window = MinimalSoftwareWindow::new(RepaintBufferType::NewBuffer);
        slint::platform::set_platform(Box::new(Offscreen(window.clone()))).unwrap();
        let dir = tempfile::tempdir().unwrap();
        let app = App::new(Library { dir: dir.path().to_path_buf(), notes: Vec::new() }, false);
        let w = NotesWindow::new().unwrap();
        w.global::<Theme>().set_animations(false);
        *app.main.borrow_mut() = Some(w.clone_strong());
        window.set_size(slint::PhysicalSize::new(900, 600));
        w.show().unwrap();
        window.dispatch_event(WindowEvent::WindowActiveChanged(true));
        let shown = || {
            slint::platform::update_timers_and_animations();
            let mut buf = vec![PremultipliedRgbaColor::default(); 900 * 600];
            window.request_redraw();
            window.draw_if_needed(|r| {
                r.render(&mut buf, 900);
            });
        };
        let typed = |text: &str| {
            for c in text.chars() {
                window.dispatch_event(WindowEvent::KeyPressed { text: c.into() });
                window.dispatch_event(WindowEvent::KeyReleased { text: c.into() });
            }
        };
        shown();
        app.new_note();
        shown();
        typed("one");
        assert_eq!(w.get_active_body(), "one");
        // The title is being typed when the next one is asked for.
        let id = app.main_id.borrow().clone();
        app.lib.borrow_mut().get_mut(&id).unwrap().body = "one".into();
        for button in [WindowEvent::PointerPressed { position: slint::LogicalPosition::new(500.0, 30.0), button: slint::platform::PointerEventButton::Left }, WindowEvent::PointerReleased { position: slint::LogicalPosition::new(500.0, 30.0), button: slint::platform::PointerEventButton::Left }] {
            window.dispatch_event(button);
        }
        typed("T");
        assert_eq!((w.get_active_title().as_str(), w.get_active_body().as_str()), ("T", "one"));
        app.new_note();
        shown();
        typed("two");
        assert_eq!((w.get_active_title().as_str(), w.get_active_body().as_str()), ("", "two"));
    }
}
