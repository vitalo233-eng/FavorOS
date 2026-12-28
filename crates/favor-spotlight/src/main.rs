//! `favor-spotlight`: the quick bar (Super+Space). A second start closes the open one.

mod shots;

use favor_config::Settings;
use favor_spotlight::desktop::{self, OWN_BACKEND};
use favor_spotlight::file_search::FileSearch;
use favor_spotlight::{apps, history, Action, Hit, Icon, Index, Scope};
use slint::{ComponentHandle, Image, ModelRc, Rgba8Pixel, SharedPixelBuffer, VecModel};
use std::cell::RefCell;
use std::collections::HashMap;
use std::path::PathBuf;
use std::rc::Rc;
use std::time::Duration;

use favor_ui::single;

slint::include_modules!();

#[derive(Default)]
struct State {
    index: Index,
    hits: Vec<Hit>,
    /// `Icon=` value → its file, once looked up by the thread.
    icon_files: HashMap<String, PathBuf>,
    pictures: HashMap<String, Image>,
}

type Shared = Rc<RefCell<State>>;

thread_local! {
    static STATE: Shared = Shared::default();
}

/// PNG icons are decoded and made small by the thread; other kinds are read when shown.
const ICON_PX: u32 = 72;

fn main() -> Result<(), Box<dyn std::error::Error>> {
    let args: Vec<String> = std::env::args().skip(1).collect();
    if args.first().map(String::as_str) == Some("--screenshots") {
        return shots::render(args.get(1).map(String::as_str).unwrap_or("."));
    }
    let _lock = match single::start(&desktop::runtime_dir(), "favor-spotlight", b"toggle") {
        single::Start::Handed => return Ok(()),
        single::Start::First(l, lock) => {
            single::listen(l, |_| {
                let _ = slint::invoke_from_event_loop(|| drop(slint::quit_event_loop()));
            });
            Some(lock)
        }
        single::Start::Unknown => None,
    };
    if std::env::var_os("SLINT_BACKEND").is_none() {
        std::env::set_var(OWN_BACKEND, "1");
    }
    favor_ui::prefer_software_renderer();
    let settings = Settings::load(&favor_config::favor_root());
    let ui = SpotlightWindow::new()?;
    favor_ui::init_app("favor-spotlight", &settings.locale.language);
    apply_theme(&ui, &settings);
    favor_ui::follow_settings!(ui, Theme);
    let state = STATE.with(Rc::clone);
    wire(&ui, &state);
    close_when_left(&ui);
    load(&ui, &settings);
    refresh(&ui, &state);
    ui.run()?;
    Ok(())
}

fn apply_theme(ui: &SpotlightWindow, s: &Settings) {
    let t = ui.global::<Theme>();
    t.set_dark(s.appearance.dark);
    t.set_accent(favor_ui::accent_color(s.appearance.accent));
    t.set_animations(s.appearance.animations);
    favor_ui::apply_accessibility!(t, s);
}

fn close_when_left(ui: &SpotlightWindow) {
    use slint::winit_030::{winit::event::WindowEvent, EventResult, WinitWindowAccessor};
    let had = std::cell::Cell::new(false);
    ui.window().on_winit_window_event(move |_, event| {
        if let WindowEvent::Focused(on) = event {
            if *on {
                had.set(true);
            } else if had.get() {
                let _ = slint::quit_event_loop();
            }
        }
        EventResult::Propagate
    });
}

/// Starts the readers. Each hands over its part as soon as it has it.
fn load(ui: &SpotlightWindow, settings: &Settings) {
    let root = favor_config::favor_root();
    let user = favor_config::session_account().map(|a| a.0).unwrap_or_default();
    let files = FileSearch::new(file_roots(&root, &user));
    files.refresh_if_stale();
    {
        let state = STATE.with(Rc::clone);
        let mut s = state.borrow_mut();
        s.index.files = Some(files.clone());
        s.index.favor_root = root.clone();
        s.index.history = history::History::load(&history::path(&root));
        s.index.profiles = settings.profiles.items.iter().map(|p| (p.id.clone(), p.shown_name())).collect();
    }
    ui.set_reading(true);
    let weak = ui.as_weak();
    std::thread::spawn(move || {
        while !files.is_ready() {
            std::thread::sleep(Duration::from_millis(30));
        }
        deliver(&weak, |ui, _| ui.set_reading(false));
    });
    let weak = ui.as_weak();
    std::thread::spawn(move || {
        let windows = desktop::ask("windows").map(|a| desktop::parse_windows(&a)).unwrap_or_default();
        let windows: Vec<_> = windows.into_iter().filter(|w| w.app_id != "favor-spotlight").collect();
        let clips = desktop::read_clips(&desktop::runtime_dir().join("favor-clip"));
        deliver(&weak, move |_, s| {
            s.index.windows = windows;
            s.index.clips = clips;
        });
    });
    let weak = ui.as_weak();
    let lang = settings.locale.language.clone();
    std::thread::spawn(move || {
        let dirs = apps::data_dirs(&root.join("flatpak"));
        let found = apps::scan(&dirs, &lang);
        let mut icons: Vec<String> = found.iter().map(|a| a.icon.clone()).filter(|i| !i.is_empty()).collect();
        icons.dedup();
        deliver(&weak, move |_, s| s.index.apps = found);
        for part in icons.chunks(24) {
            let ready: Vec<_> = part
                .iter()
                .filter_map(|name| {
                    let file = apps::find_icon(&dirs, name)?;
                    let small = decode(&file);
                    Some((name.clone(), file, small))
                })
                .collect();
            deliver(&weak, move |_, s| {
                for (name, file, small) in ready {
                    if let Some(px) = small {
                        s.pictures.insert(name.clone(), Image::from_rgba8(px));
                    }
                    s.icon_files.insert(name, file);
                }
            });
        }
    });
}

fn file_roots(root: &std::path::Path, user: &str) -> Vec<PathBuf> {
    let mut v = FileSearch::default_roots(root, user);
    let home = favor_config::user_home();
    let same = |a: &PathBuf| match (a.canonicalize(), home.canonicalize()) {
        (Ok(a), Ok(b)) => a == b,
        _ => *a == home,
    };
    if home.is_dir() && home != std::path::Path::new("/root") && !v.iter().any(same) {
        v.push(home);
    }
    v
}

fn decode(file: &std::path::Path) -> Option<SharedPixelBuffer<Rgba8Pixel>> {
    if !file.extension().is_some_and(|e| e.eq_ignore_ascii_case("png")) {
        return None;
    }
    let mut r = image::ImageReader::open(file).ok()?;
    let mut limits = image::Limits::default();
    limits.max_image_width = Some(4096);
    limits.max_image_height = Some(4096);
    r.limits(limits);
    let img = r.decode().ok()?;
    let img = if img.width() > ICON_PX || img.height() > ICON_PX { img.thumbnail(ICON_PX, ICON_PX) } else { img };
    let img = img.to_rgba8();
    Some(SharedPixelBuffer::clone_from_slice(img.as_raw(), img.width(), img.height()))
}

/// Changes the state on the window's thread and shows what changed.
fn deliver(weak: &slint::Weak<SpotlightWindow>, f: impl FnOnce(&SpotlightWindow, &mut State) + Send + 'static) {
    let _ = weak.upgrade_in_event_loop(move |ui| {
        let state = STATE.with(Rc::clone);
        f(&ui, &mut state.borrow_mut());
        refresh(&ui, &state);
    });
}

fn scope(ui: &SpotlightWindow) -> Scope {
    Scope::ALL.get(ui.get_scope().max(0) as usize).copied().unwrap_or_default()
}

fn refresh(ui: &SpotlightWindow, state: &Shared) {
    let mut s = state.borrow_mut();
    let chosen = usize::try_from(ui.get_current()).ok().and_then(|i| s.hits.get(i)).map(|h| h.action.clone());
    s.hits = s.index.search(&ui.get_query(), scope(ui));
    let mut heads = Vec::with_capacity(s.hits.len());
    let mut rows = Vec::with_capacity(s.hits.len());
    let mut last = None;
    let mut count = 0;
    for i in 0..s.hits.len() {
        let hit = s.hits[i].clone();
        let heading = last != Some(hit.kind);
        last = Some(hit.kind);
        // Headings above this row, without its own.
        heads.push(count);
        count += i32::from(heading);
        let picture = match &hit.icon {
            Icon::Named(name) => picture(&mut s, name),
            Icon::Glyph(_) => None,
        };
        rows.push(HitRow {
            kind: hit.kind as i32,
            title: hit.title.into(),
            subtitle: hit.subtitle.into(),
            has_picture: picture.is_some(),
            picture: picture.unwrap_or_default(),
            glyph: match hit.icon {
                Icon::Glyph(g) => g.into(),
                Icon::Named(_) => "app".into(),
            },
            heading,
        });
    }
    // A part that came later must not move the choice to another thing.
    let current = if ui.get_current() > 0 { chosen.and_then(|c| s.hits.iter().position(|h| h.action == c)).unwrap_or(0) } else { 0 };
    ui.set_heads(ModelRc::new(VecModel::from(heads)));
    ui.set_rows(ModelRc::new(VecModel::from(rows)));
    ui.set_current(current as i32);
}

fn picture(s: &mut State, name: &str) -> Option<Image> {
    if let Some(p) = s.pictures.get(name) {
        return Some(p.clone());
    }
    let img = Image::load_from_path(s.icon_files.get(name)?).ok()?;
    s.pictures.insert(name.to_string(), img.clone());
    Some(img)
}

fn wire(ui: &SpotlightWindow, state: &Shared) {
    let (weak, st) = (ui.as_weak(), state.clone());
    ui.on_search(move || {
        if let Some(ui) = weak.upgrade() {
            refresh(&ui, &st);
        }
    });
    ui.on_leave(|| drop(slint::quit_event_loop()));
    let (weak, st) = (ui.as_weak(), state.clone());
    ui.on_run(move |i| {
        if let Some(ui) = weak.upgrade() {
            run(&ui, &st, i as usize, false);
        }
    });
    let (weak, st) = (ui.as_weak(), state.clone());
    ui.on_show_folder(move |i| {
        if let Some(ui) = weak.upgrade() {
            run(&ui, &st, i as usize, true);
        }
    });
}

/// Does it in a thread: the bar closes when it worked and says why when it did not.
fn run(ui: &SpotlightWindow, state: &Shared, i: usize, folder: bool) {
    let mut s = state.borrow_mut();
    let Some(action) = s.hits.get(i).map(|h| h.action.clone()) else { return };
    let app = match &action {
        Action::Launch(id) => {
            let now = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map(|d| d.as_secs()).unwrap_or(0);
            s.index.history.used(id, now);
            s.index.app(id).cloned()
        }
        _ => None,
    };
    let used = s.index.history.clone();
    drop(s);
    let weak = ui.as_weak();
    std::thread::spawn(move || {
        let done = match action {
            Action::Launch(_) => app.ok_or_else(String::new).and_then(|a| desktop::launch(&a)).inspect(|_| {
                // Not kept when this copy may not write there; nothing else depends on it.
                let _ = used.save(&history::path(&favor_config::favor_root()));
            }),
            Action::Focus(id) => desktop::ask(&format!("focus {id}")).map(drop),
            Action::Page(p) => desktop::settings_page(p),
            Action::Profile(id) => desktop::profile(&id),
            Action::Open { path, .. } if folder => desktop::show_in_folder(&path),
            Action::Open { path, is_dir } => desktop::open(&path, is_dir),
            Action::Paste(text) => desktop::ask(&format!("clipboard type {text}")).map(drop),
            Action::PasteClip(id) => desktop::ask(&format!("clipboard paste {id}")).map(drop),
        };
        let _ = weak.upgrade_in_event_loop(move |ui| match done {
            Ok(()) => drop(slint::quit_event_loop()),
            Err(e) => ui.set_problem(e.into()),
        });
    });
}
