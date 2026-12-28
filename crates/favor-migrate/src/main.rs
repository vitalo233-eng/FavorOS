//! `favor-migrate`: the window "Move from another computer". `--screenshots DIR [LANG]` draws it without a
//! screen.

use std::cell::RefCell;
use std::collections::HashSet;
use std::path::{Path, PathBuf};
use std::rc::Rc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::{channel, Sender};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use favor_config::{tr, Settings};
use favor_migrate::bookmarks::{self, Browser, Mark};
use favor_migrate::copy::{self, Existing, Found, Item, Progress, Report, Stop};
use favor_fileops::drives::{self, Trouble};
use favor_migrate::find::{self, Closed, Hint, Part, Source};
use favor_migrate::rights::{self, opening, reading};
use favor_migrate::{browser, photos};
use favor_ui::picker;
use slint::{ComponentHandle, Model, ModelRc, SharedString, VecModel};

slint::include_modules!();

fn size(b: u64) -> String {
    let (n, k, m, g) = (b as f64, 1024.0, 1024.0 * 1024.0, 1024.0 * 1024.0 * 1024.0);
    if n >= g {
        tr!("{} ГБ", "{} GB", "{} ГБ", format!("{:.1}", n / g))
    } else if n >= m {
        tr!("{} МБ", "{} MB", "{} МБ", format!("{:.0}", n / m))
    } else {
        tr!("{} КБ", "{} KB", "{} КБ", format!("{:.0}", (n / k).ceil()))
    }
}

fn strings(v: impl IntoIterator<Item = String>) -> ModelRc<SharedString> {
    ModelRc::new(VecModel::from(v.into_iter().map(SharedString::from).collect::<Vec<_>>()))
}

/// What was counted for the person now chosen.
#[derive(Default)]
struct Counted {
    parts: Vec<(Part, Found, bool)>,
    browsers: Vec<Browser>,
    done: bool,
}

struct App {
    ui: slint::Weak<MigrateWindow>,
    home: PathBuf,
    sources: RefCell<Vec<Source>>,
    /// Folders the person chose by hand.
    folders: RefCell<Vec<Source>>,
    /// Disks opened by this program: they are closed when it ends.
    opened: Arc<Mutex<Vec<PathBuf>>>,
    /// The Mac disk that waits for a password.
    locked: Arc<Mutex<Option<Closed>>>,
    pick: RefCell<(PathBuf, Vec<picker::Entry>)>,
    counted: Arc<Mutex<Counted>>,
    /// Ends the counting for a person who is no longer chosen.
    counting: RefCell<Arc<AtomicBool>>,
    stop: Arc<AtomicBool>,
    answer: RefCell<Option<Sender<Option<Existing>>>>,
}

type Shared = Rc<App>;

thread_local! {
    static APP: RefCell<Option<Shared>> = const { RefCell::new(None) };
}

/// In the window's thread, from another one.
fn with_app(ui: &slint::Weak<MigrateWindow>, f: impl FnOnce(&Shared, &MigrateWindow) + Send + 'static) -> bool {
    ui.upgrade_in_event_loop(move |ui| {
        if let Some(app) = APP.with(|a| a.borrow().clone()) {
            f(&app, &ui);
        }
    })
    .is_ok()
}

/// A disk of a Mac has no label of its own that is seen before it is open.
fn label(c: &Closed) -> &str {
    if c.label.is_empty() && c.kind == "apfs" {
        "Mac"
    } else {
        &c.label
    }
}

fn mounts() -> Vec<PathBuf> {
    find::mounts(&std::fs::read("/proc/self/mountinfo").unwrap_or_default())
}

/// Looks for disks until one is found and copying begins: one may be connected any time.
fn watch_disks(app: &App) {
    let (ui, home, opened, locked) = (app.ui.clone(), app.home.clone(), app.opened.clone(), app.locked.clone());
    std::thread::spawn(move || {
        let mut before: Option<Vec<PathBuf>> = None;
        // Tried once each, until the disk is taken away.
        let mut tried: HashSet<PathBuf> = HashSet::new();
        let mut failed: HashSet<PathBuf> = HashSet::new();
        loop {
            let list = std::process::Command::new("lsblk").args(["--json", "-b", "-o", "PATH,FSTYPE,LABEL,PARTLABEL,PARTTYPE,SIZE,MOUNTPOINTS"]).output();
            let (closed, mut hint) = list.map_or((vec![], Hint::Nothing), |o| find::closed(&String::from_utf8_lossy(&o.stdout)));
            let here = |d: &PathBuf| closed.iter().any(|c| c.device == *d);
            tried.retain(here);
            failed.retain(here);
            locked.lock().unwrap().take_if(|l| !closed.contains(l));
            for c in &closed {
                if !tried.insert(c.device.clone()) {
                    continue;
                }
                match opening(|| drives::mount(&c.device, label(c), true, None)) {
                    Ok(at) => opened.lock().unwrap().push(at),
                    Err(Trouble::Locked) => *locked.lock().unwrap() = Some(c.clone()),
                    Err(e) => {
                        eprintln!("favor-migrate: {}: {e}", c.device.display());
                        failed.insert(c.device.clone());
                    }
                }
            }
            let mounts = mounts();
            let sources = (before.as_ref() != Some(&mounts)).then(|| reading(|| find::sources(&mounts, &home)));
            before = Some(mounts);
            if hint == Hint::Nothing && !failed.is_empty() {
                hint = Hint::NotOpened;
            }
            let lock = locked.lock().unwrap().is_some();
            let kind = closed.iter().find(|c| failed.contains(&c.device)).map(|c| c.kind.clone()).unwrap_or_default();
            let system = match hint {
                _ if lock => "Mac",
                Hint::Luks => "Linux",
                Hint::NotOpened if kind == "apfs" || kind == "hfsplus" => "Mac",
                Hint::NotOpened if kind != "ntfs" => "Linux",
                _ => "Windows",
            };
            let open = browser::is_open(&home);
            let sent = with_app(&ui, move |app, ui| {
                ui.set_browser_open(open);
                ui.set_lock_system(system.into());
                ui.set_hint(match hint {
                    _ if lock => 3,
                    Hint::Nothing => 0,
                    Hint::NotOpened => 1,
                    Hint::BitLocker => 2,
                    Hint::Luks => 4,
                });
                match sources {
                    Some(s) if ui.get_stage() < 3 => show_sources(app, ui, s),
                    _ => refresh(app, ui),
                }
            });
            if !sent {
                return;
            }
            std::thread::sleep(Duration::from_secs(2));
        }
    });
}

fn unlock(app: &Shared, ui: &MigrateWindow, password: String) {
    let Some(disk) = app.locked.lock().unwrap().clone() else { return };
    ui.set_unlocking(true);
    ui.set_password_error(Default::default());
    let (weak, opened, locked) = (app.ui.clone(), app.opened.clone(), app.locked.clone());
    std::thread::spawn(move || {
        let r = opening(|| drives::mount(&disk.device, label(&disk), true, Some(&password)));
        if let Ok(at) = &r {
            opened.lock().unwrap().push(at.clone());
            *locked.lock().unwrap() = None;
        }
        with_app(&weak, move |_, ui| {
            ui.set_unlocking(false);
            match r {
                // The disk is seen at the next look.
                Ok(_) => {
                    ui.set_password(Default::default());
                    ui.set_at_lock(false);
                }
                Err(e) => ui.set_password_error(e.to_string().into()),
            }
        });
    });
}

fn show_sources(app: &Shared, ui: &MigrateWindow, found: Vec<Source>) {
    let mut sources: Vec<Source> = app.folders.borrow().iter().filter(|f| f.home.is_dir()).cloned().collect();
    sources.extend(found.into_iter().filter(|s| !app.folders.borrow().iter().any(|f| f.home == s.home)));
    if sources.is_empty() {
        app.sources.borrow_mut().clear();
        app.counting.borrow().store(true, Ordering::Relaxed);
        ui.set_stage(1);
        return;
    }
    if *app.sources.borrow() == sources {
        ui.set_stage(2);
        return;
    }
    // The same person stays chosen when one more disk comes.
    let chosen = app.sources.borrow().get(ui.get_person().max(0) as usize).and_then(|c| sources.iter().position(|s| s == c));
    ui.set_people(strings(sources.iter().map(|s| if s.called == s.name { s.name.clone() } else { format!("{} · {}", s.name, s.called) })));
    *app.sources.borrow_mut() = sources;
    ui.set_person(chosen.unwrap_or(0) as i32);
    if chosen.is_some() {
        ui.set_stage(2);
        return;
    }
    ui.set_stage(2);
    count_person(app, ui);
}

fn count_person(app: &Shared, ui: &MigrateWindow) {
    let Some(src) = app.sources.borrow().get(ui.get_person().max(0) as usize).cloned() else { return };
    app.counting.borrow().store(true, Ordering::Relaxed);
    let stop = Arc::new(AtomicBool::new(false));
    *app.counting.borrow_mut() = stop.clone();
    *app.counted.lock().unwrap() = Counted::default();
    ui.set_disk(src.disk.display().to_string().into());
    ui.set_system(src.called.as_str().into());
    ui.set_counting(true);
    ui.set_programs(Default::default());
    refresh(app, ui);
    let (weak, home, counted) = (app.ui.clone(), app.home.clone(), app.counted.clone());
    std::thread::spawn(move || {
        let programs = reading(|| find::known_programs(&src));
        let browsers = reading(|| bookmarks::read(&src, &std::env::temp_dir()));
        for step in 0..=Part::ALL.len() {
            let part = Part::ALL.get(step).map(|part| {
                let mut all = Found::default();
                reading(|| {
                    for t in find::trees(&src, *part, &home) {
                        let f = if t.photos { photos::look(&t, &std::env::temp_dir(), &stop) } else { copy::look(&t, &stop) };
                        all.items.extend(f.items);
                        all.bytes += f.bytes;
                        all.closed += f.closed;
                        all.in_cloud += f.in_cloud;
                    }
                });
                (*part, all)
            });
            if stop.load(Ordering::Relaxed) {
                return;
            }
            let mut c = counted.lock().unwrap();
            if step == 0 {
                c.browsers = browsers.clone();
            }
            match part {
                Some((_, f)) if f.items.is_empty() => {}
                // The fonts of Windows may be used only by who has Windows: the person decides.
                Some((p, f)) => c.parts.push((p, f, p != Part::WindowsFonts)),
                None => c.done = true,
            }
            drop(c);
            let programs = programs.clone();
            let stop = stop.clone();
            let sent = with_app(&weak, move |app, ui| {
                if stop.load(Ordering::Relaxed) {
                    return;
                }
                if step == 0 {
                    ui.set_programs(programs.join(", ").into());
                }
                refresh(app, ui);
            });
            if !sent {
                return;
            }
        }
    });
}

fn only_in_cloud() -> String {
    tr!("Только в iCloud, на диске нет", "Only in iCloud, not on the disk", "Лише в iCloud, на диску немає")
}

fn part_detail(part: Part, f: &Found) -> String {
    let files = tr!("Файлов: {}, {}", "{} files, {}", "Файлів: {}, {}", f.items.len(), size(f.bytes));
    let more = match part {
        Part::Saves => tr!("Другие игры хранят их в «Документах».", "Other games keep theirs in Documents.", "Інші ігри тримають їх у «Документах»."),
        Part::WindowsFonts => tr!(
            "Их можно использовать, только если у вас есть лицензия Windows.",
            "They may be used only if you have a Windows licence.",
            "Їх можна використовувати, лише якщо у вас є ліцензія Windows."
        ),
        _ if f.in_cloud > 0 => format!("{}: {}.", only_in_cloud(), f.in_cloud),
        _ if f.closed > 0 => tr!("Закрытых папок, которые нельзя прочитать: {}.", "Folders that cannot be read: {}.", "Закритих папок, які не можна прочитати: {}.", f.closed),
        _ => return files,
    };
    format!("{files}. {more}")
}

/// Rows, sizes and whether it can start.
fn refresh(app: &Shared, ui: &MigrateWindow) {
    let c = app.counted.lock().unwrap();
    let rows: Vec<PartRow> = c
        .parts
        .iter()
        .map(|(p, f, on)| PartRow { kind: Part::ALL.iter().position(|a| a == p).unwrap_or(0) as i32, detail: part_detail(*p, f).into(), on: *on })
        .collect();
    let old = ui.get_parts();
    // The same rows stay, or a switch under the finger would be made anew.
    if old.row_count() == rows.len() {
        for (i, r) in rows.into_iter().enumerate() {
            if old.row_data(i).as_ref() != Some(&r) {
                old.set_row_data(i, r);
            }
        }
    } else {
        ui.set_parts(ModelRc::new(VecModel::from(rows)));
    }
    let marks: Vec<String> = c.browsers.iter().map(|b| format!("{}: {}", b.name, bookmarks::count(&b.marks))).collect();
    ui.set_bookmarks(marks.join(", ").into());
    ui.set_counting(!c.done);

    let bytes: u64 = c.parts.iter().filter(|(_, _, on)| *on).map(|(_, f, _)| f.bytes).sum();
    let free = copy::free(&app.home);
    let with_marks = ui.get_with_bookmarks() && !c.browsers.is_empty();
    let any = with_marks || c.parts.iter().any(|(_, _, on)| *on);
    // Files that are here already need no space, so the exact answer comes when it starts.
    let fits = free.is_none_or(|f| bytes.saturating_add(copy::RESERVE) <= f);
    ui.set_chosen_size(tr!("Выбрано {}", "Chosen: {}", "Вибрано {}", size(bytes)).into());
    ui.set_free_size(free.map(|f| tr!("Свободно {}", "Free: {}", "Вільно {}", size(f))).unwrap_or_default().into());
    ui.set_fits(fits || !c.done);
    ui.set_can_start(c.done && any && !(with_marks && ui.get_browser_open()));
}

fn folder_of(system: &str, b: &Browser) -> String {
    tr!("Из {}: {}", "From {}: {}", "З {}: {}", system, b.name)
}

enum Marks {
    Off,
    Added(usize),
    /// Favor Browser could not take them: they are in this file.
    File(PathBuf),
    Failed(String),
}

fn existing_text(other: usize, system: &str) -> String {
    tr!(
        "Файлов с таким же именем, но другим содержимым: {}. Ваши не будут заменены. Файлы из {} могут лечь рядом под именем «… ({})».",
        "Files with the same name but other contents: {}. Yours are not replaced. The ones from {} can be put beside them as \"… ({})\".",
        "Файлів з такою ж назвою, але іншим вмістом: {}. Ваші не буде замінено. Файли з {} можуть лягти поруч під назвою «… ({})».",
        other,
        system,
        system
    )
}

fn start(app: &Shared, ui: &MigrateWindow) {
    if ui.get_stage() != 2 || !ui.get_can_start() {
        return;
    }
    let Some(system) = app.sources.borrow().get(ui.get_person().max(0) as usize).map(|s| s.called.clone()) else { return };
    let c = app.counted.lock().unwrap();
    let mut items: Vec<Item> = c.parts.iter().filter(|(_, _, on)| *on).flat_map(|(_, f, _)| f.items.iter().cloned()).collect();
    let marks: Vec<(String, Vec<Mark>)> =
        if ui.get_with_bookmarks() { c.browsers.iter().map(|b| (folder_of(&system, b), b.marks.clone())).collect() } else { vec![] };
    drop(c);
    // Small ones first would jump over the disk; by folder it is read in order.
    items.sort_by(|a, b| a.from.cmp(&b.from));
    app.stop.store(false, Ordering::Relaxed);
    let (tx, rx) = channel();
    *app.answer.borrow_mut() = Some(tx);
    ui.set_message(Default::default());
    ui.set_progress(0.0);
    ui.set_now_name(Default::default());
    ui.set_stopping(false);
    ui.set_left(tr!("Сравниваю с тем, что уже есть…", "Comparing with what is here…", "Порівнюю з тим, що вже є…").into());
    ui.set_stage(3);
    let (weak, home, stop) = (app.ui.clone(), app.home.clone(), app.stop.clone());
    std::thread::spawn(move || {
        let (bytes, other) = copy::compare(&items, &stop);
        let back = |message: String| {
            with_app(&weak, move |app, ui| {
                ui.set_message(message.into());
                ui.set_stage(2);
                refresh(app, ui);
            })
        };
        if stop.load(Ordering::Relaxed) {
            back(String::new());
            return;
        }
        if let Some(free) = copy::free(&home).filter(|f| bytes.saturating_add(copy::RESERVE) > *f) {
            back(tr!(
                "Не хватит места: нужно {}, свободно {}. Гигабайт остаётся самой системе.",
                "There is not enough space: {} are needed, {} are free. One gigabyte stays for the system.",
                "Не вистачить місця: потрібно {}, вільно {}. Гігабайт залишається самій системі.",
                size(bytes),
                size(free)
            ));
            return;
        }
        let mut existing = Existing::Skip;
        if other > 0 {
            let mark = system.clone();
            with_app(&weak, move |_, ui| {
                ui.set_existing_text(existing_text(other, &mark).into());
                ui.set_ask_existing(true);
            });
            match rx.recv() {
                Ok(Some(e)) => existing = e,
                _ => {
                    back(String::new());
                    return;
                }
            }
        }
        let progress = Arc::new(Progress::default());
        let over = Arc::new(AtomicBool::new(false));
        show_progress(weak.clone(), progress.clone(), over.clone(), items.len() as u64, items.iter().map(|i| i.size).sum());
        let report = copy::copy(&items, existing, &system, &stop, &progress);
        let marks = if report.stopped.is_some() || marks.is_empty() { Marks::Off } else { add_marks(&home, &system, &marks) };
        copy::settle(&home);
        over.store(true, Ordering::Relaxed);
        with_app(&weak, move |_, ui| show_report(ui, &system, &report, &marks));
    });
}

fn add_marks(home: &Path, system: &str, marks: &[(String, Vec<Mark>)]) -> Marks {
    let why = match browser::add(home, marks) {
        Ok(n) => return Marks::Added(n),
        Err(browser::Problem::Open) => String::new(),
        Err(browser::Problem::Failed(e)) => e,
    };
    let name = tr!("Закладки из {}", "Bookmarks from {}", "Закладки з {}", system);
    match bookmarks::save_html(&find::own_folder(home, Part::Documents), &name, marks) {
        Ok(p) => Marks::File(p),
        Err(e) => Marks::Failed(if why.is_empty() { e.to_string() } else { why }),
    }
}

fn show_progress(weak: slint::Weak<MigrateWindow>, p: Arc<Progress>, over: Arc<AtomicBool>, files: u64, bytes: u64) {
    std::thread::spawn(move || {
        let begin = Instant::now();
        while !over.load(Ordering::Relaxed) {
            let (done, n) = (p.bytes.load(Ordering::Relaxed), p.files.load(Ordering::Relaxed));
            let name = p.name.lock().map(|n| n.clone()).unwrap_or_default();
            let part = if bytes > 0 { done as f32 / bytes as f32 } else { n as f32 / files.max(1) as f32 };
            let mut left = tr!("{} из {}", "{} of {}", "{} з {}", size(done.min(bytes)), size(bytes));
            let spent = begin.elapsed().as_secs_f32();
            if spent > 8.0 && part > 0.01 && part < 1.0 {
                let min = (spent * (1.0 - part) / part / 60.0).ceil() as u32;
                left = format!("{left}. {}", tr!("Осталось примерно {} мин", "About {} min left", "Залишилося приблизно {} хв", min));
            }
            if n >= files {
                left = tr!("Завершаю…", "Finishing…", "Завершую…");
            }
            let sent = weak.upgrade_in_event_loop(move |ui| {
                if ui.get_stage() == 3 {
                    ui.set_progress(part);
                    ui.set_now_name(name.into());
                    ui.set_left(left.into());
                }
            });
            if sent.is_err() {
                return;
            }
            std::thread::sleep(Duration::from_millis(200));
        }
    });
}

fn reason(e: &std::io::Error) -> String {
    match e.raw_os_error() {
        Some(copy::ONLY_IN_CLOUD) => only_in_cloud(),
        Some(libc::EIO) => tr!("Диск не смог прочитать этот файл", "The disk could not read this file", "Диск не зміг прочитати цей файл"),
        Some(libc::EACCES | libc::EPERM) => tr!("Нет доступа", "No access", "Немає доступу"),
        Some(libc::ENOENT | libc::ENODEV | libc::ENXIO) => tr!("Файла больше нет или диск отключён", "The file is gone or the disk was removed", "Файлу більше немає або диск від'єднано"),
        Some(libc::ENOTDIR | libc::EEXIST | libc::EISDIR) => tr!("Это имя здесь уже занято", "This name is already taken here", "Ця назва тут уже зайнята"),
        _ if e.kind() == std::io::ErrorKind::UnexpectedEof => tr!("Файл прочитан не до конца", "The file was not read to its end", "Файл прочитано не до кінця"),
        _ => e.to_string(),
    }
}

const SHOWN_FAILURES: usize = 100;

fn show_report(ui: &MigrateWindow, system: &str, r: &Report, marks: &Marks) {
    let mut lines = Vec::new();
    if r.copied > 0 {
        lines.push(tr!("Скопировано файлов: {}, {}", "Files copied: {}, {}", "Скопійовано файлів: {}, {}", r.copied, size(r.bytes)));
    }
    if r.beside > 0 {
        lines.push(tr!("Из них рядом с вашими, с пометкой «({})»: {}", "Of these, put beside yours as \"({})\": {}", "З них поруч із вашими, з позначкою «({})»: {}", system, r.beside));
    }
    if r.same > 0 {
        lines.push(tr!("Уже были здесь: {}", "Were here already: {}", "Уже були тут: {}", r.same));
    }
    if r.skipped > 0 {
        lines.push(tr!("Оставлены ваши файлы: {}", "Yours were left: {}", "Залишено ваші файли: {}", r.skipped));
    }
    match marks {
        Marks::Off => {}
        Marks::Added(0) => lines.push(tr!("Все закладки уже были в Favor Browser", "All bookmarks were in Favor Browser already", "Усі закладки вже були у Favor Browser")),
        Marks::Added(n) => lines.push(tr!(
            "Закладок добавлено в Favor Browser: {}. Они на панели закладок.",
            "Bookmarks added to Favor Browser: {}. They are on the bookmarks toolbar.",
            "Закладок додано у Favor Browser: {}. Вони на панелі закладок.",
            n
        )),
        Marks::File(p) => lines.push(tr!(
            "Favor Browser не принял закладки. Они сохранены в файле {}.",
            "Favor Browser did not take the bookmarks. They are saved in {}.",
            "Favor Browser не прийняв закладки. Вони збережені у файлі {}.",
            p.display()
        )),
        Marks::Failed(e) => lines.push(tr!("Закладки не перенесены: {}", "The bookmarks were not moved: {}", "Закладки не перенесено: {}", e)),
    }
    let well = r.failed.is_empty() && r.stopped.is_none() && !matches!(marks, Marks::File(_) | Marks::Failed(_));
    ui.set_done_well(well);
    ui.set_done_title(
        match r.stopped {
            Some(Stop::Asked) => tr!("Остановлено", "Stopped", "Зупинено"),
            Some(Stop::DiskFull) => tr!("Место на диске кончилось", "The disk is full", "Місце на диску скінчилося"),
            None if well => tr!("Готово", "Done", "Готово"),
            None => tr!("Готово, но не всё", "Done, but not everything", "Готово, але не все"),
        }
        .into(),
    );
    ui.set_done_lines(strings(lines));
    ui.set_failed(strings(r.failed.iter().take(SHOWN_FAILURES).map(|(p, e)| format!("{}\n{}", p.display(), reason(e)))));
    ui.set_failed_more(r.failed.len().saturating_sub(SHOWN_FAILURES) as i32);
    ui.set_ask_stop(false);
    ui.set_stage(4);
}

fn open(program: &'static str, args: Vec<std::ffi::OsString>) -> std::io::Result<()> {
    let mut child = std::process::Command::new(program).args(args).spawn()?;
    std::thread::spawn(move || child.wait());
    Ok(())
}

fn wire(app: &Shared, ui: &MigrateWindow) {
    let with = |f: fn(&Shared, &MigrateWindow)| {
        let app = app.clone();
        move || {
            if let Some(ui) = app.ui.upgrade() {
                f(&app, &ui);
            }
        }
    };
    ui.on_start(with(start));
    ui.on_stop(with(|app, ui| {
        app.stop.store(true, Ordering::Relaxed);
        ui.set_stopping(true);
    }));
    ui.on_again(with(|app, ui| {
        // What was copied is here now, and the disk may be gone.
        let sources = reading(|| find::sources(&mounts(), &app.home));
        ui.set_message(Default::default());
        ui.set_stage(2);
        app.sources.borrow_mut().clear();
        show_sources(app, ui, sources);
        refresh(app, ui);
    }));
    let a = app.clone();
    ui.on_unlock(move |p| {
        if let Some(ui) = a.ui.upgrade() {
            unlock(&a, &ui, p.to_string());
        }
    });
    ui.on_choose_folder(with(start_pick));
    let a = app.clone();
    ui.on_pick_go(move |p| {
        if let Some(ui) = a.ui.upgrade() {
            pick_go(&a, &ui, PathBuf::from(p.as_str()));
        }
    });
    ui.on_pick_up(with(|app, ui| {
        let up = app.pick.borrow().0.parent().map(Path::to_path_buf);
        if let Some(p) = up {
            pick_go(app, ui, p);
        }
    }));
    let a = app.clone();
    ui.on_pick_open(move |i| {
        let dir = a.pick.borrow().1.get(i.max(0) as usize).map(|e| e.path.clone());
        if let (Some(ui), Some(d)) = (a.ui.upgrade(), dir) {
            pick_go(&a, &ui, d);
        }
    });
    ui.on_pick_accept(with(take_folder));
    ui.on_leave(|| {
        let _ = slint::quit_event_loop();
    });
    let could_not = |ui: &MigrateWindow, r: std::io::Result<()>| {
        if r.is_err() {
            ui.set_message(tr!("Не удалось открыть эту программу.", "That program could not be opened.", "Не вдалося відкрити цю програму.").into());
        }
    };
    let weak = ui.as_weak();
    ui.on_open_disks(move || {
        if let Some(ui) = weak.upgrade() {
            could_not(&ui, open("favor-settings", vec!["--page".into(), "disks".into()]));
        }
    });
    let weak = ui.as_weak();
    ui.on_open_store(move || {
        if let Some(ui) = weak.upgrade() {
            could_not(&ui, open("favor-store", vec![]));
        }
    });
    let home = app.home.clone();
    let weak = ui.as_weak();
    ui.on_open_home(move || {
        if let Some(ui) = weak.upgrade() {
            could_not(&ui, open("favor-files", vec![home.clone().into()]));
        }
    });
    let a = app.clone();
    ui.on_person_chosen(move |_| {
        if let Some(ui) = a.ui.upgrade() {
            count_person(&a, &ui);
        }
    });
    let a = app.clone();
    ui.on_part_toggled(move |i, on| {
        set_part(&a, i, on);
        if let Some(ui) = a.ui.upgrade() {
            refresh(&a, &ui);
        }
    });
    let a = app.clone();
    ui.on_existing_answer(move |i| {
        if let Some(tx) = a.answer.borrow().as_ref() {
            let _ = tx.send(match i {
                1 => Some(Existing::KeepBoth),
                2 => Some(Existing::Skip),
                _ => None,
            });
        }
    });
    let weak = ui.as_weak();
    ui.window().on_close_requested(move || match weak.upgrade() {
        Some(ui) if ui.get_stage() == 3 => {
            // Beside the other question it would be one too many.
            if !ui.get_ask_existing() {
                ui.set_ask_stop(true);
            }
            slint::CloseRequestResponse::KeepWindowShown
        }
        _ => slint::CloseRequestResponse::HideWindow,
    });
}

fn start_pick(app: &Shared, ui: &MigrateWindow) {
    let icons = ui.global::<Icons>();
    let mut places: Vec<PickerPlace> = picker::drives().into_iter().map(|(n, p)| PickerPlace { title: n.into(), path: p.to_string_lossy().as_ref().into(), icon: icons.get_usb() }).collect();
    let first = places.first().map_or_else(|| app.home.clone(), |p| PathBuf::from(p.path.as_str()));
    places.push(PickerPlace { title: tr!("Домашняя папка", "Home", "Домашня тека").into(), path: app.home.to_string_lossy().as_ref().into(), icon: icons.get_home() });
    ui.set_pick_places(ModelRc::new(VecModel::from(places)));
    pick_go(app, ui, first);
    ui.set_picking(true);
}

fn pick_go(app: &Shared, ui: &MigrateWindow, dir: PathBuf) {
    let mut list = reading(|| picker::list(&dir, &[]));
    list.retain(|e| e.is_dir);
    let rows: Vec<PickerEntry> = list.iter().map(|e| PickerEntry { name: e.name.as_str().into(), is_dir: true, detail: Default::default() }).collect();
    ui.set_pick_entries(ModelRc::new(VecModel::from(rows)));
    ui.set_pick_selected(-1);
    ui.set_pick_can_up(dir.parent().is_some());
    ui.set_pick_current(dir.to_string_lossy().as_ref().into());
    *app.pick.borrow_mut() = (dir, list);
}

fn take_folder(app: &Shared, ui: &MigrateWindow) {
    let dir = {
        let p = app.pick.borrow();
        p.1.get(ui.get_pick_selected() as usize).map_or_else(|| p.0.clone(), |e| e.path.clone())
    };
    ui.set_picking(false);
    let new: Vec<Source> = reading(|| find::chosen(&dir, &app.home)).into_iter().filter(|s| s.home != app.home).collect();
    if new.is_empty() {
        return;
    }
    app.folders.borrow_mut().retain(|f| !new.iter().any(|n| n.home == f.home));
    app.folders.borrow_mut().splice(0..0, new);
    // The folder chosen last is the one to show.
    app.sources.borrow_mut().clear();
    show_sources(app, ui, reading(|| find::sources(&mounts(), &app.home)));
}

fn set_part(app: &Shared, i: i32, on: bool) {
    let mut c = app.counted.lock().unwrap();
    if let Some(p) = usize::try_from(i).ok().and_then(|i| c.parts.get_mut(i)) {
        p.2 = on;
    }
}

fn main() -> Result<(), Box<dyn std::error::Error>> {
    let args: Vec<String> = std::env::args().skip(1).collect();
    if args.first().map(String::as_str) == Some("--screenshots") {
        return shots(Path::new(args.get(1).map_or(".", String::as_str)), args.get(2).map_or("ru", String::as_str));
    }
    favor_ui::prefer_software_renderer();
    let settings = Settings::load(&favor_config::favor_root());
    let ui = MigrateWindow::new()?;
    favor_ui::init_app("favor-migrate", &settings.locale.language);
    let theme = ui.global::<Theme>();
    theme.set_dark(settings.appearance.dark);
    theme.set_accent(favor_ui::accent_color(settings.appearance.accent));
    theme.set_animations(settings.appearance.animations);
    favor_ui::apply_accessibility!(ui.global::<Theme>(), &settings);
    favor_ui::follow_settings!(ui, Theme);

    if !rights::as_person() {
        return Err("files of the person cannot be written".into());
    }
    let home = favor_config::user_home();
    let app = Rc::new(App {
        ui: ui.as_weak(),
        home: home.clone(),
        sources: Default::default(),
        folders: Default::default(),
        opened: Default::default(),
        locked: Default::default(),
        pick: Default::default(),
        counted: Default::default(),
        counting: Default::default(),
        stop: Default::default(),
        answer: Default::default(),
    });
    APP.with(|a| *a.borrow_mut() = Some(app.clone()));
    wire(&app, &ui);
    watch_disks(&app);
    ui.run()?;
    // What this program opened, only for reading, must not stay so.
    for at in app.opened.lock().unwrap().drain(..) {
        if std::process::Command::new("umount").arg(&at).status().is_ok_and(|s| s.success()) {
            let _ = std::process::Command::new("rmdir").arg(&at).status();
        }
    }
    Ok(())
}

fn shots(dir: &Path, lang: &str) -> Result<(), Box<dyn std::error::Error>> {
    use slint::platform::software_renderer::{MinimalSoftwareWindow, PremultipliedRgbaColor, RepaintBufferType};
    use slint::platform::{Platform, WindowAdapter};
    struct Offscreen(Rc<MinimalSoftwareWindow>);
    impl Platform for Offscreen {
        fn create_window_adapter(&self) -> Result<Rc<dyn WindowAdapter>, slint::PlatformError> {
            Ok(self.0.clone())
        }
    }
    std::fs::create_dir_all(dir)?;
    let window = MinimalSoftwareWindow::new(RepaintBufferType::NewBuffer);
    slint::platform::set_platform(Box::new(Offscreen(window.clone()))).map_err(|e| format!("{e}"))?;
    let ui = MigrateWindow::new()?;
    favor_ui::apply_language(lang);
    ui.global::<Theme>().set_animations(false);
    ui.show()?;
    let draw = |name: &str, dark: bool, touch: bool, (w, h): (u32, u32)| -> Result<(), Box<dyn std::error::Error>> {
        let theme = ui.global::<Theme>();
        theme.set_dark(dark);
        theme.set_touch(touch);
        theme.set_finger(f32::from(u8::from(touch)));
        window.set_size(slint::PhysicalSize::new(w, h));
        if std::env::var_os("FAVOR_TOUCH").is_some() {
            ui.global::<Theme>().set_touch(true);
            ui.global::<Theme>().set_finger(1.0);
        }
        slint::platform::update_timers_and_animations();
        let mut buf = vec![PremultipliedRgbaColor::default(); (w * h) as usize];
        window.request_redraw();
        window.draw_if_needed(|r| {
            r.render(&mut buf, w as usize);
        });
        let mut enc = png::Encoder::new(std::fs::File::create(dir.join(format!("{name}.png")))?, w, h);
        enc.set_color(png::ColorType::Rgba);
        enc.set_depth(png::BitDepth::Eight);
        let bytes: Vec<u8> = buf.iter().flat_map(|p| [p.red, p.green, p.blue, p.alpha]).collect();
        enc.write_header()?.write_image_data(&bytes)?;
        Ok(())
    };
    draw("looking-narrow", true, true, (432, 926))?;
    ui.set_stage(1);
    draw("none-light", false, false, (560, 480))?;
    draw("none-narrow", true, true, (432, 926))?;
    ui.set_hint(1);
    draw("not-open-dark", true, false, (560, 480))?;
    ui.set_hint(3);
    ui.set_lock_system("Mac".into());
    draw("locked-dark", true, false, (560, 480))?;
    ui.set_hint(4);
    ui.set_lock_system("Linux".into());
    draw("encrypted-light", false, false, (560, 480))?;

    ui.set_stage(2);
    ui.set_people(strings(["Олена · macOS".to_string(), "Admin · Windows".into()]));
    ui.set_disk("/run/media/Mac".into());
    ui.set_system("macOS".into());
    let found = |n: usize, bytes| Found { items: vec![Item { from: "a".into(), to: "b".into(), size: 0, modified: None, hollow: false }; n], bytes, ..Default::default() };
    let rows: Vec<PartRow> = [(Part::Documents, 1204, 3_400_000_000u64), (Part::Photos, 8210, 41_000_000_000), (Part::Music, 312, 2_100_000_000), (Part::Rest, 940, 6_000_000_000), (Part::ICloud, 120, 800_000_000), (Part::Saves, 40, 91_000_000)]
        .into_iter()
        .map(|(p, n, b)| PartRow { kind: Part::ALL.iter().position(|a| *a == p).unwrap_or(0) as i32, detail: part_detail(p, &found(n, b)).into(), on: true })
        .collect();
    ui.set_parts(ModelRc::new(VecModel::from(rows)));
    ui.set_counting(false);
    ui.set_bookmarks("Safari: 128, Chrome: 14".into());
    ui.set_programs("Google Chrome, Steam, Telegram, VLC".into());
    ui.set_chosen_size(tr!("Выбрано {}", "Chosen: {}", "Вибрано {}", size(46_591_000_000)).into());
    ui.set_free_size(tr!("Свободно {}", "Free: {}", "Вільно {}", size(212_000_000_000)).into());
    ui.set_can_start(true);
    draw("choose-dark", true, false, (640, 1120))?;
    draw("choose-light", false, false, (640, 760))?;
    draw("choose-touch", true, true, (900, 1200))?;
    ui.set_browser_open(true);
    ui.set_fits(false);
    ui.set_can_start(false);
    ui.set_message(tr!("Не удалось открыть эту программу.", "That program could not be opened.", "Не вдалося відкрити цю програму.").into());
    draw("choose-narrow", false, false, (400, 1000))?;

    ui.set_stage(3);
    ui.set_progress(0.37);
    ui.set_now_name("IMG_20240817_114502.jpg".into());
    ui.set_left(format!("{}. {}", tr!("{} из {}", "{} of {}", "{} з {}", size(17_000_000_000), size(46_591_000_000)), tr!("Осталось примерно {} мин", "About {} min left", "Залишилося приблизно {} хв", 7)).into());
    draw("copying-dark", true, false, (640, 480))?;
    draw("copying-narrow", true, true, (432, 926))?;
    ui.set_ask_existing(true);
    ui.set_existing_text(existing_text(3, "macOS").into());
    draw("existing-light", false, false, (640, 560))?;
    ui.set_ask_existing(false);

    let mut r = Report { copied: 9710, bytes: 46_000_000_000, same: 52, beside: 3, ..Default::default() };
    show_report(&ui, "macOS", &r, &Marks::Added(142));
    draw("done-light", false, false, (640, 560))?;
    r.failed = vec![(PathBuf::from("/run/media/Mac/Users/Олена/Documents/отчёт.xlsx"), std::io::Error::from_raw_os_error(libc::EIO))];
    show_report(&ui, "macOS", &r, &Marks::File("/home/olena/Documents/Закладки из macOS.html".into()));
    draw("done-some-dark", true, false, (640, 700))?;
    draw("done-narrow", true, true, (432, 926))?;
    Ok(())
}
