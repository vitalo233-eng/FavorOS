//! `favor-shelf [files]`: puts the files on the shelf and shows it.

#[path = "../../favor-profiles/src/comp.rs"]
#[allow(dead_code)]
mod comp;
mod pick;
mod shots;

use favor_ui::single;
use favor_config::{tr, Settings};
use favor_fileops::fsops::Kind;
use favor_shelf::jobs::{self, Job, Stopped, Stopper};
use favor_shelf::{clip, count, look, place, shown_name, size, Seen, Shelf};
use slint::{ComponentHandle, Global, ModelRc, VecModel};
use std::cell::{Cell, RefCell};
use std::ffi::OsString;
use std::os::unix::ffi::{OsStrExt, OsStringExt};
use std::path::{Path, PathBuf};
use std::process::ExitCode;
use std::rc::Rc;
use std::time::Duration;

slint::include_modules!();

fn main() -> ExitCode {
    let args: Vec<OsString> = std::env::args_os().skip(1).collect();
    let words: Vec<String> = args.iter().map(|a| a.to_string_lossy().into_owned()).collect();
    match words.first().map(String::as_str) {
        Some(clip::HOLD) => return if clip::hold(words.get(1).map_or("text", String::as_str)).is_ok() { ExitCode::SUCCESS } else { ExitCode::FAILURE },
        Some(jobs::JOB) => {
            jobs::serve(&words[1..]);
            return ExitCode::SUCCESS;
        }
        _ => {}
    }
    let root = favor_config::favor_root();
    let settings = Settings::load(&root);
    favor_config::i18n::set_lang(&settings.locale.language);
    let done = if words.first().is_some_and(|w| w == "--screenshots") {
        shots::render(words.get(1).map_or(".", String::as_str))
    } else {
        start(&root, &settings, &args)
    };
    if let Err(e) = done {
        eprintln!("favor-shelf: {e}");
        return ExitCode::FAILURE;
    }
    ExitCode::SUCCESS
}

fn full_path(arg: &OsString) -> PathBuf {
    let from_uri = arg.to_str().filter(|a| a.starts_with("file://")).and_then(favor_fileops::xbel::file_uri_to_path);
    let p = from_uri.unwrap_or_else(|| PathBuf::from(arg));
    std::path::absolute(&p).unwrap_or(p)
}

/// Started without rights, it lets the desktop start it: the shelf is one for all programs.
fn handed_over(paths: &[PathBuf]) -> bool {
    let name = "favor-shelf".to_string();
    let hand = |a: &[String]| favor_config::open_request::handed_over("favor-shelf", a);
    if paths.is_empty() {
        return hand(&[name]);
    }
    let text: Option<Vec<String>> = paths.iter().map(|p| p.to_str().map(String::from)).collect();
    text.is_some_and(|t| t.iter().all(|p| hand(&[name.clone(), p.clone()])))
}

type Shared = Rc<Page>;

struct Page {
    file: PathBuf,
    shelf: RefCell<Shelf>,
    seen: RefCell<Vec<Seen>>,
    /// Answers of older looks at the files are dropped.
    turn: Cell<u64>,
    stop: Stopper,
}

thread_local! {
    static PAGE: RefCell<Option<Shared>> = const { RefCell::new(None) };
}

fn on_page(f: impl FnOnce(&Shared)) {
    if let Some(p) = PAGE.with(|p| p.borrow().clone()) {
        f(&p);
    }
}

fn start(root: &Path, settings: &Settings, args: &[OsString]) -> Result<(), Box<dyn std::error::Error>> {
    let paths: Vec<PathBuf> = args.iter().map(full_path).collect();
    if handed_over(&paths) {
        return Ok(());
    }
    let message = paths.iter().map(|p| p.as_os_str().as_bytes()).collect::<Vec<_>>().join(&0);
    let first = match single::start(&comp::runtime_dir(), "favor-shelf", &message) {
        single::Start::Handed => return Ok(()),
        single::Start::First(l, lock) => Some((l, lock)),
        single::Start::Unknown => None,
    };
    favor_ui::prefer_software_renderer();
    let ui = ShelfWindow::new()?;
    favor_ui::init_app("favor-shelf", &settings.locale.language);
    let t = ui.global::<Theme>();
    t.set_dark(settings.appearance.dark);
    t.set_accent(favor_ui::accent_color(settings.appearance.accent));
    t.set_animations(settings.appearance.animations);
    favor_ui::apply_accessibility!(t, settings);
    favor_ui::follow_settings!(ui, Theme);
    {
        let weak = ui.as_weak();
        favor_ui::on_back(move || {
            weak.upgrade().is_some_and(|ui| {
                let inside = ui.get_picking() || ui.get_asking_clear();
                ui.set_picking(false);
                ui.set_asking_clear(false);
                inside
            })
        });
    }
    ui.set_can_drag(comp::runtime_dir().join("favor-comp.sock").exists());
    ui.set_can_share(share_program().is_some());
    let file = favor_shelf::store_path(root);
    let (shelf, note) = Shelf::load(&file, root);
    let page = Rc::new(Page { file, shelf: RefCell::new(shelf), seen: Default::default(), turn: Cell::new(0), stop: Stopper::default() });
    PAGE.with(|p| *p.borrow_mut() = Some(page.clone()));
    wire(&ui, &page);
    refresh(&ui, &page);
    if let Some(n) = note {
        say(&ui, Err(n));
    }
    if !paths.is_empty() {
        put(&ui, &page, paths);
    }
    let _lock = first.map(|(l, lock)| {
        let weak = ui.as_weak();
        single::listen(l, move |m| {
            let _ = weak.upgrade_in_event_loop(move |ui| {
                let paths: Vec<PathBuf> = m.split(|b| *b == 0).filter(|p| !p.is_empty()).map(|p| OsString::from_vec(p.to_vec()).into()).collect();
                on_page(|page| if !paths.is_empty() { put(&ui, page, paths) });
                std::thread::spawn(come_forward);
            });
        });
        lock
    });
    // Files are moved and deleted elsewhere, drives come and go.
    let again = slint::Timer::default();
    let weak = ui.as_weak();
    let p = page.clone();
    again.start(slint::TimerMode::Repeated, Duration::from_secs(3), move || {
        if let Some(ui) = weak.upgrade().filter(|_| !p.shelf.borrow().paths().is_empty()) {
            refresh(&ui, &p);
        }
    });
    ui.run()?;
    page.stop.stop();
    Ok(())
}

/// Asks the desktop to bring this window to the front.
fn come_forward() {
    let sock = comp::runtime_dir().join("favor-comp.sock");
    let windows = comp::line(&sock, "windows").map(|w| comp::parse_windows(&w)).unwrap_or_default();
    if let Some(w) = windows.iter().find(|w| w.app_id == "favor-shelf") {
        let _ = comp::line(&sock, &format!("focus {}", w.id));
    }
}

fn share_program() -> Option<PathBuf> {
    let beside = std::env::current_exe().ok()?.with_file_name("favor-share");
    [beside, "/usr/bin/favor-share".into()].into_iter().find(|p| p.is_file())
}

fn say(ui: &ShelfWindow, r: Result<String, String>) {
    ui.set_note_bad(r.is_err());
    ui.set_note(r.unwrap_or_else(|e| e).into());
}

/// Looks at the files in a thread: a sleeping drive or a network folder may take its time.
fn refresh(ui: &ShelfWindow, page: &Shared) {
    let turn = page.turn.get() + 1;
    page.turn.set(turn);
    let (weak, paths) = (ui.as_weak(), page.shelf.borrow().paths().to_vec());
    std::thread::spawn(move || {
        let seen = look(&paths);
        let _ = weak.upgrade_in_event_loop(move |ui| {
            on_page(|page| {
                if page.turn.get() == turn && *page.seen.borrow() != seen {
                    show(&ui, &seen);
                    page.seen.replace(seen);
                }
            });
        });
    });
}

fn icon(i: &Icons, k: Option<Kind>) -> slint::Image {
    match k {
        None => i.get_question(),
        Some(Kind::Folder | Kind::SystemFolder) => i.get_folder(),
        Some(Kind::Image) => i.get_file_image(),
        Some(Kind::Video) => i.get_file_video(),
        Some(Kind::Audio) => i.get_file_audio(),
        Some(Kind::Pdf) => i.get_file_pdf(),
        Some(Kind::Spreadsheet) => i.get_file_spreadsheet(),
        Some(Kind::Presentation) => i.get_file_presentation(),
        Some(Kind::Document | Kind::Text) => i.get_file_text(),
        Some(Kind::Code) => i.get_file_code(),
        Some(Kind::Archive) => i.get_file_archive(),
        Some(Kind::Program) => i.get_file_exe(),
        _ => i.get_file(),
    }
}

fn show(ui: &ShelfWindow, seen: &[Seen]) {
    let icons = Icons::get(ui);
    let home = favor_config::user_home();
    let rows: Vec<ShelfRow> = seen
        .iter()
        .map(|s| {
            let dir = s.path.parent().unwrap_or(Path::new("/"));
            let dir = match dir.strip_prefix(&home) {
                Ok(d) if d.as_os_str().is_empty() => "~".to_string(),
                Ok(d) => format!("~/{}", d.display()),
                Err(_) => dir.display().to_string(),
            };
            let folder = matches!(s.kind, Some(Kind::Folder | Kind::SystemFolder));
            ShelfRow {
                name: shown_name(&s.path).into(),
                place: if folder { dir } else { format!("{}  ·  {dir}", size(s.size)) }.into(),
                icon: icon(&icons, s.kind),
                missing: s.kind.is_none(),
            }
        })
        .collect();
    let folders = seen.iter().any(|s| matches!(s.kind, Some(Kind::Folder | Kind::SystemFolder)));
    let bytes: u64 = seen.iter().map(|s| s.size).sum();
    // The size of folders is not known: no number is better than a wrong one.
    ui.set_summary(if folders { count(seen.len()) } else { format!("{}  ·  {}", count(seen.len()), size(bytes)) }.into());
    ui.set_present(seen.iter().filter(|s| s.kind.is_some()).count() as i32);
    ui.set_items(ModelRc::new(VecModel::from(rows)));
}

fn keep(ui: &ShelfWindow, page: &Shared) -> bool {
    let saved = page.shelf.borrow().save(&page.file);
    refresh(ui, page);
    saved.map_err(|e| say(ui, Err(tr!("Список полки не сохранён: {}", "The list of the shelf is not saved: {}", "Список полиці не збережено: {}", e)))).is_ok()
}

fn put(ui: &ShelfWindow, page: &Shared, paths: Vec<PathBuf>) {
    let asked = paths.len();
    let new = page.shelf.borrow_mut().add(paths);
    if new == 0 {
        let full = page.shelf.borrow().paths().len() >= favor_shelf::MOST;
        return say(
            ui,
            Ok(if full { tr!("На полке больше нет места.", "There is no more room on the shelf.", "На полиці більше немає місця.") } else { tr!("Это уже на полке.", "This is on the shelf already.", "Це вже на полиці.") }),
        );
    }
    if keep(ui, page) {
        say(ui, Ok(if asked > 1 { tr!("Положено на полку: {}", "Put on the shelf: {}", "Покладено на полицю: {}", new) } else { String::new() }));
    }
}

/// Files that are there now.
fn present(page: &Page) -> Vec<PathBuf> {
    page.seen.borrow().iter().filter(|s| s.kind.is_some()).map(|s| s.path.clone()).collect()
}

fn job(ui: &ShelfWindow, page: &Shared, job: Job, dir: PathBuf) {
    if ui.get_busy() {
        return;
    }
    ui.set_busy(true);
    ui.set_percent(0);
    say(ui, Ok(if job == Job::Pack { tr!("Упаковка", "Packing", "Пакування") } else { tr!("Копирование", "Copying", "Копіювання") }));
    let (weak, paths, stop) = (ui.as_weak(), present(page), page.stop.clone());
    std::thread::spawn(move || {
        let w = weak.clone();
        let r = jobs::run(job, &dir, &paths, &stop, move |p| {
            let _ = w.upgrade_in_event_loop(move |ui| ui.set_percent(i32::from(p)));
        });
        let _ = weak.upgrade_in_event_loop(move |ui| {
            ui.set_busy(false);
            say(&ui, outcome(job, &dir, r));
        });
    });
}

fn outcome(job: Job, dir: &Path, r: Result<jobs::Done, Stopped>) -> Result<String, String> {
    match r {
        Err(Stopped::Cancelled) if job == Job::Copy => Ok(tr!("Остановлено. Что успело скопироваться, осталось.", "Stopped. What was copied by then stays.", "Зупинено. Що встигло скопіюватися, залишилося.")),
        Err(Stopped::Cancelled) => Ok(tr!("Остановлено.", "Stopped.", "Зупинено.")),
        Err(Stopped::Failed(e)) => Err(tr!("Не получилось: {}", "It did not work: {}", "Не вийшло: {}", e)),
        Ok(d) => {
            let place = if job == Job::Pack { d.made.first().map_or(dir, PathBuf::as_path) } else { dir }.display();
            if d.problems.is_empty() {
                Ok(tr!("Сохранено: {}", "Saved: {}", "Збережено: {}", place))
            } else {
                Err(tr!("Сохранено: {}. Кроме этого: {}", "Saved: {}. Except for this: {}", "Збережено: {}. Крім цього: {}", place, d.problems.join("; ")))
            }
        }
    }
}

fn wire(ui: &ShelfWindow, page: &Shared) {
    macro_rules! on {
        ($set:ident, |$ui:ident, $p:ident $(, $a:ident : $t:ty)*| $body:block) => {{
            let (weak, $p) = (ui.as_weak(), page.clone());
            ui.$set(move |$($a: $t),*| {
                let Some($ui) = weak.upgrade() else { return };
                $body
            });
        }};
    }
    let at = |p: &Page, i: i32| usize::try_from(i).ok().and_then(|i| p.seen.borrow().get(i).map(|s| s.path.clone()));
    on!(on_remove, |ui, p, i: i32| {
        if let Some(path) = at(&p, i) {
            p.shelf.borrow_mut().take_off(&path);
            if keep(&ui, &p) {
                say(&ui, Ok(String::new()));
            }
        }
    });
    on!(on_clear, |ui, p| {
        p.shelf.borrow_mut().clear();
        if keep(&ui, &p) {
            say(&ui, Ok(String::new()));
        }
    });
    on!(on_open, |ui, p, i: i32| {
        if let Some(path) = at(&p, i) {
            let mut c = std::process::Command::new("favor-files");
            // A folder opens in Files, a file as if clicked there.
            if !path.is_dir() {
                c.arg("--open");
            }
            match c.arg(&path).spawn() {
                Ok(mut child) => drop(std::thread::spawn(move || child.wait())),
                Err(e) => say(&ui, Err(tr!("Не открывается: {}", "It does not open: {}", "Не відкривається: {}", e))),
            }
        }
    });
    on!(on_drag, |ui, p, i: i32| {
        let paths = if i < 0 { present(&p) } else { at(&p, i).into_iter().collect() };
        let weak = ui.as_weak();
        std::thread::spawn(move || {
            let taken = favor_fileops::clipboard::start_compositor_drag(&paths);
            let _ = weak.upgrade_in_event_loop(move |ui| {
                if !taken {
                    return say(&ui, Err(tr!("Перетащить не получилось. Скопируйте файлы и вставьте их там, где нужно.", "Dragging did not work. Copy the files and paste them where they are needed.", "Перетягнути не вийшло. Скопіюйте файли та вставте їх там, де потрібно.")));
                }
                ui.set_away(true);
                let weak = ui.as_weak();
                slint::Timer::single_shot(Duration::from_millis(250), move || {
                    if let Some(ui) = weak.upgrade() {
                        ui.set_away(false);
                    }
                });
            });
        });
    });
    on!(on_paste, |ui, _p| {
        let weak = ui.as_weak();
        std::thread::spawn(move || {
            let r = clip::files();
            let _ = weak.upgrade_in_event_loop(move |ui| {
                on_page(|page| match r {
                    Ok(paths) if !paths.is_empty() => put(&ui, page, paths),
                    Ok(_) => say(&ui, Ok(tr!("В буфере обмена нет файлов. Скопируйте их в «Файлах».", "There are no files on the clipboard. Copy some in Files.", "У буфері обміну немає файлів. Скопіюйте їх у «Файлах»."))),
                    Err(e) => say(&ui, Err(tr!("Буфер обмена недоступен: {}", "The clipboard is not available: {}", "Буфер обміну недоступний: {}", e))),
                });
            });
        });
    });
    on!(on_copy, |ui, p| {
        let (weak, paths) = (ui.as_weak(), present(&p));
        std::thread::spawn(move || {
            let r = clip::copy_files(&paths).map(|()| tr!("Скопировано. Теперь вставьте файлы там, где они нужны.", "Copied. Now paste the files where they are needed.", "Скопійовано. Тепер вставте файли там, де вони потрібні."));
            let _ = weak.upgrade_in_event_loop(move |ui| say(&ui, r));
        });
    });
    on!(on_pack, |ui, p| {
        let to = place::own_dir(&favor_config::user_home(), "XDG_DOWNLOAD_DIR", "Downloads");
        job(&ui, &p, Job::Pack, to);
    });
    on!(on_stop, |_ui, p| { p.stop.stop() });
    on!(on_share, |ui, p| {
        let started = share_program().ok_or_else(String::new).and_then(|s| std::process::Command::new(s).args(present(&p)).spawn().map_err(|e| e.to_string()));
        match started {
            Ok(mut child) => drop(std::thread::spawn(move || child.wait())),
            Err(e) => say(&ui, Err(tr!("«Поделиться» не открылось: {}", "Share did not open: {}", "«Поділитися» не відкрилося: {}", e))),
        }
    });
    on!(on_add, |ui, _p| {
        ui.set_pick_folder(false);
        ui.invoke_pick();
    });
    on!(on_save_to, |ui, _p| {
        ui.set_pick_folder(true);
        ui.invoke_pick();
    });
    let page = page.clone();
    pick::wire_picker!(
        ui,
        // No file ends like that: only folders are shown when one is to be chosen.
        |ui: &ShelfWindow| pick::Want { kinds: if ui.get_pick_folder() { &["/"] } else { &[] }, folders: true, here: ui.get_pick_folder() },
        move |ui: &ShelfWindow, path: PathBuf| if ui.get_pick_folder() { job(ui, &page, Job::Copy, path) } else { put(ui, &page, vec![path]) }
    );
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn says_what_really_happened() {
        favor_config::i18n::set_lang("en");
        let done = |made: &[&str], problems: &[&str]| Ok(jobs::Done { made: made.iter().map(PathBuf::from).collect(), problems: problems.iter().map(|s| s.to_string()).collect() });
        assert_eq!(outcome(Job::Pack, Path::new("/d"), done(&["/d/a.zip"], &[])), Ok("Saved: /d/a.zip".into()));
        assert_eq!(outcome(Job::Copy, Path::new("/d"), done(&["/d/a"], &["b: no"])), Err("Saved: /d. Except for this: b: no".into()));
        assert!(outcome(Job::Copy, Path::new("/d"), Err(Stopped::Failed("full".into()))).is_err());
    }
}
