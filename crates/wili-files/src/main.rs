//! WiLi Files: file manager with Windows-style drive paths (C:\Users\…), recycle bin,
//! copy/cut/paste, rename, image thumbnails. `wili-files [path]` opens a folder;
//! `wili-files --screenshots <dir>` renders pages off-screen with a demo tree.

mod fsops;

use fsops::{Entry, Kind, Sort};
use slint::{ComponentHandle, Image, ModelRc, SharedString, VecModel};
use std::cell::RefCell;
use std::collections::HashSet;
use std::path::{Path, PathBuf};
use std::rc::Rc;
use winos_sysroot::WinSysroot;

slint::include_modules!();

/// Set by «Cancel» on the progress bar; checked by the copy thread.
static CANCEL: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);

/// Special location for the recycle bin in the history.
const TRASH: &str = "trash://";
/// Images larger than this get no thumbnail (decode cost).
const THUMB_MAX_BYTES: u64 = 24 * 1024 * 1024;

#[derive(Default)]
struct State {
    sys: Option<WinSysroot>,
    home: PathBuf,
    current: PathBuf,
    history: Vec<PathBuf>,
    pos: usize,
    entries: Vec<Entry>,
    trashed: Vec<fsops::Trashed>,
    shown: Vec<usize>,
    selected: HashSet<usize>,
    clipboard: Vec<PathBuf>,
    clip_cut: bool,
    show_hidden: bool,
    sort: Sort,
    descending: bool,
    filter: String,
    naming_target: Option<PathBuf>, // Some(path) = rename, None = new folder
    thumbs: std::collections::HashMap<PathBuf, Image>,
}

impl State {
    fn sys(&self) -> &WinSysroot {
        self.sys.as_ref().expect("sysroot")
    }
    fn in_trash(&self) -> bool {
        self.current.as_os_str() == TRASH
    }
    fn selected_paths(&self) -> Vec<PathBuf> {
        let mut v: Vec<usize> = self.selected.iter().copied().collect();
        v.sort();
        v.into_iter()
            .filter_map(|i| {
                if self.in_trash() {
                    self.trashed.get(i).map(|t| t.stored.clone())
                } else {
                    self.entries.get(i).map(|e| e.path.clone())
                }
            })
            .collect()
    }
}

type Shared = Rc<RefCell<State>>;

fn thumb(st: &mut State, e: &Entry) -> Image {
    if e.kind != Kind::Image || e.size > THUMB_MAX_BYTES {
        return Image::default();
    }
    if let Some(i) = st.thumbs.get(&e.path) {
        return i.clone();
    }
    let img = image::open(&e.path)
        .ok()
        .map(|i| i.thumbnail(128, 128).to_rgba8())
        .map(|i| {
            let (w, h) = i.dimensions();
            Image::from_rgba8(slint::SharedPixelBuffer::clone_from_slice(i.as_raw(), w, h))
        })
        .unwrap_or_default();
    st.thumbs.insert(e.path.clone(), img.clone());
    img
}

/// Item count and total bytes under `dir` (stops counting after `limit` entries).
fn dir_usage(dir: &Path, limit: usize) -> (usize, u64) {
    let mut n = 0;
    let mut bytes = 0;
    let mut stack = vec![dir.to_path_buf()];
    while let Some(d) = stack.pop() {
        for e in std::fs::read_dir(&d).into_iter().flatten().flatten() {
            n += 1;
            if n > limit {
                return (n, bytes);
            }
            match e.metadata() {
                Ok(m) if m.is_dir() => stack.push(e.path()),
                Ok(m) => bytes += m.len(),
                Err(_) => {}
            }
        }
    }
    (n, bytes)
}

fn kind_name(ui: &FilesWindow, k: Kind) -> String {
    ui.invoke_kind_name(k.key().into()).to_string()
}

fn places(st: &State) -> Vec<Place> {
    let mut v = vec![st.home.clone()];
    for dir in ["Desktop", "Documents", "Downloads", "Pictures", "Music", "Videos"] {
        v.push(st.home.join(dir));
    }
    v.into_iter()
        .map(|p| Place { title: SharedString::new(), icon: Image::default(), path: p.to_string_lossy().as_ref().into(), usage: -1.0, detail: SharedString::new() })
        .collect()
}

fn push_places(ui: &FilesWindow, st: &State) {
    let ic = ui.global::<Icons>();
    let names = [
        ui.get_t_home(),
        ui.get_t_desktop(),
        ui.get_t_documents(),
        ui.get_t_downloads(),
        ui.get_t_pictures(),
        ui.get_t_music(),
        ui.get_t_videos(),
    ];
    let glyphs = [ic.get_home(), ic.get_desktop_folder(), ic.get_documents(), ic.get_downloads(), ic.get_pictures(), ic.get_music(), ic.get_videos()];
    let mut v: Vec<Place> = places(st)
        .into_iter()
        .zip(names)
        .zip(glyphs)
        .map(|((mut p, n), g)| {
            p.title = n;
            p.icon = g;
            p
        })
        .collect();
    v.push(Place { title: ui.get_t_trash(), icon: ic.get_trash(), path: TRASH.into(), usage: -1.0, detail: SharedString::new() });
    ui.set_places(ModelRc::new(VecModel::from(v)));
    let drives: Vec<Place> = fsops::drives(st.sys())
        .into_iter()
        .map(|d| Place {
            title: if d.label == "C:" { ui.get_t_system_drive() } else { d.label.as_str().into() },
            icon: if d.removable { ic.get_usb() } else { ic.get_drive() },
            path: d.path.to_string_lossy().as_ref().into(),
            usage: if d.total > 0 { 1.0 - d.free as f32 / d.total as f32 } else { 0.0 },
            detail: format!("{} / {}", fsops::human_size(d.free), fsops::human_size(d.total)).into(),
        })
        .collect();
    ui.set_drives(ModelRc::new(VecModel::from(drives)));
}

/// Re-reads the current folder and pushes everything to the UI.
fn refresh(ui: &FilesWindow, st: &mut State) {
    ui.set_error("".into());
    if st.in_trash() {
        st.trashed = fsops::trash_list(st.sys());
        st.entries.clear();
    } else {
        match fsops::list(&st.current, st.show_hidden, st.sort, st.descending) {
            Ok(v) => st.entries = v,
            Err(e) => {
                st.entries.clear();
                ui.set_error(format!("{}: {e}", fsops::display_path(st.sys(), &st.current)).into());
            }
        }
    }
    st.selected.clear();
    show(ui, st);
}

/// Applies the filter and the selection to the item model.
fn show(ui: &FilesWindow, st: &mut State) {
    let f = st.filter.to_lowercase();
    let cut: HashSet<PathBuf> = if st.clip_cut { st.clipboard.iter().cloned().collect() } else { HashSet::new() };
    let mut items = Vec::new();
    st.shown.clear();
    if st.in_trash() {
        for (i, t) in st.trashed.iter().enumerate() {
            if !f.is_empty() && !t.name.to_lowercase().contains(&f) {
                continue;
            }
            st.shown.push(i);
            let kind = fsops::kind_of(Path::new(&t.name), t.is_dir);
            items.push(Item {
                name: t.name.as_str().into(),
                kind: kind.key().into(),
                detail: if t.is_dir { SharedString::new() } else { fsops::human_size(t.size).into() },
                modified: t.deleted.map(fsops::format_time).unwrap_or_default().into(),
                thumb: Image::default(),
                selected: st.selected.contains(&i),
                cut: false,
            });
        }
    } else {
        let entries = st.entries.clone();
        let in_home = st.current == st.home;
        let known = [
            ("Desktop", ui.get_t_desktop()),
            ("Documents", ui.get_t_documents()),
            ("Downloads", ui.get_t_downloads()),
            ("Pictures", ui.get_t_pictures()),
            ("Music", ui.get_t_music()),
            ("Videos", ui.get_t_videos()),
        ];
        for (i, e) in entries.iter().enumerate() {
            if !f.is_empty() && !e.name.to_lowercase().contains(&f) {
                continue;
            }
            st.shown.push(i);
            // Standard folders show their localized names (the folders keep English names on disk).
            let shown_name = known
                .iter()
                .find(|(n, _)| in_home && e.is_dir && e.name == *n)
                .map(|(_, t)| t.clone())
                .unwrap_or_else(|| e.name.as_str().into());
            items.push(Item {
                name: shown_name,
                kind: e.kind.key().into(),
                detail: if e.is_dir { SharedString::new() } else { fsops::human_size(e.size).into() },
                modified: e.modified.map(fsops::format_time).unwrap_or_default().into(),
                thumb: thumb(st, e),
                selected: st.selected.contains(&i),
                cut: cut.contains(&e.path),
            });
        }
    }
    ui.set_items(ModelRc::new(VecModel::from(items)));
    let in_trash = st.in_trash();
    ui.set_in_trash(in_trash);
    ui.set_current_place(st.current.to_string_lossy().as_ref().into());
    let (loc, title) = if in_trash {
        (ui.get_t_trash().to_string(), ui.get_t_trash().to_string())
    } else {
        let loc = fsops::display_path(st.sys(), &st.current);
        let title = st.current.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_else(|| loc.clone());
        (loc, title)
    };
    ui.set_location(loc.into());
    ui.set_location_title(title.into());
    ui.set_can_back(st.pos > 0);
    ui.set_can_forward(st.pos + 1 < st.history.len());
    ui.set_can_up(!in_trash && st.current.parent().is_some() && st.current != Path::new("/"));
    ui.set_has_clipboard(!st.clipboard.is_empty() && !in_trash);
    ui.set_selected_count(st.selected.len() as i32);
    ui.set_total(st.shown.len() as i32);
}

fn navigate(ui: &FilesWindow, st: &mut State, to: PathBuf, record: bool) {
    if record {
        st.history.truncate(st.pos + 1);
        st.history.push(to.clone());
        st.pos = st.history.len() - 1;
    }
    st.current = to;
    st.filter.clear();
    ui.set_filter("".into());
    refresh(ui, st);
}

fn open_path(ui: &FilesWindow, st: &mut State, path: PathBuf, kind: Kind) {
    if kind == Kind::Folder {
        navigate(ui, st, path, true);
        return;
    }
    let ext = path.extension().and_then(|e| e.to_str()).unwrap_or("").to_ascii_lowercase();
    let result = if matches!(ext.as_str(), "exe" | "msi" | "bat" | "cmd" | "lnk") {
        std::process::Command::new("winos").arg(&path).spawn().map(|_| ())
    } else if kind == Kind::Image {
        std::process::Command::new("wili-viewer").arg(&path).spawn().map(|_| ())
    } else if matches!(kind, Kind::Text | Kind::Code) {
        std::process::Command::new("wili-text").arg(&path).spawn().map(|_| ())
    } else if ext == "flatpakref" {
        std::process::Command::new("wili-store").arg(&path).spawn().map(|_| ())
    } else {
        std::process::Command::new("xdg-open").arg(&path).spawn().map(|_| ())
    };
    if result.is_err() {
        ui.set_error(format!("{}: {}", ui.get_t_no_app(), path.file_name().unwrap_or_default().to_string_lossy()).into());
    }
}

fn wire(ui: &FilesWindow, state: Shared) {
    macro_rules! on {
        ($name:ident, |$ui:ident, $st:ident $(, $a:ident)*| $body:block) => {{
            let weak = ui.as_weak();
            let state = state.clone();
            ui.$name(move |$($a),*| {
                let Some($ui) = weak.upgrade() else { return };
                let mut guard = state.borrow_mut();
                let $st: &mut State = &mut guard;
                $body
            });
        }};
    }

    on!(on_go_place, |ui, st, p| {
        navigate(&ui, st, PathBuf::from(p.as_str()), true);
    });
    on!(on_back, |ui, st| {
        if st.pos > 0 {
            st.pos -= 1;
            let p = st.history[st.pos].clone();
            navigate(&ui, st, p, false);
        }
    });
    on!(on_forward, |ui, st| {
        if st.pos + 1 < st.history.len() {
            st.pos += 1;
            let p = st.history[st.pos].clone();
            navigate(&ui, st, p, false);
        }
    });
    on!(on_up, |ui, st| {
        if let Some(p) = st.current.parent().map(Path::to_path_buf).filter(|_| !st.in_trash()) {
            navigate(&ui, st, p, true);
        }
    });
    on!(on_go_location, |ui, st, text| {
        match fsops::parse_location(st.sys(), &st.home, &text) {
            Some(p) if p.is_dir() => navigate(&ui, st, p, true),
            _ => ui.set_error(format!("{}: {text}", ui.get_t_not_found()).into()),
        }
    });
    on!(on_select, |ui, st, idx, add| {
        let Some(&i) = st.shown.get(idx as usize) else { return };
        if add {
            if !st.selected.remove(&i) {
                st.selected.insert(i);
            }
        } else {
            st.selected.clear();
            st.selected.insert(i);
        }
        show(&ui, st);
    });
    on!(on_select_all, |ui, st| {
        st.selected = st.shown.iter().copied().collect();
        show(&ui, st);
    });
    on!(on_clear_selection, |ui, st| {
        if !st.selected.is_empty() {
            st.selected.clear();
            show(&ui, st);
        }
    });
    on!(on_activate, |ui, st, idx| {
        let Some(&i) = st.shown.get(idx as usize) else { return };
        if st.in_trash() {
            return;
        }
        if let Some(e) = st.entries.get(i).cloned() {
            open_path(&ui, st, e.path, e.kind);
        }
    });
    on!(on_open_selected, |ui, st| {
        if st.in_trash() {
            return;
        }
        let sel: Vec<Entry> = st.selected.iter().filter_map(|i| st.entries.get(*i).cloned()).collect();
        if let [one] = sel.as_slice() {
            open_path(&ui, st, one.path.clone(), one.kind);
        } else {
            for e in sel.iter().filter(|e| e.kind != Kind::Folder) {
                open_path(&ui, st, e.path.clone(), e.kind);
            }
        }
    });
    on!(on_new_folder, |ui, st| {
        if st.in_trash() {
            return;
        }
        st.naming_target = None;
        let base = ui.get_t_new_folder();
        let p = fsops::unique_name(&st.current, &base);
        ui.set_name_title(ui.get_t_new_folder());
        ui.set_name_text(p.file_name().unwrap_or_default().to_string_lossy().as_ref().into());
        ui.set_naming(true);
    });
    on!(on_rename, |ui, st| {
        let paths = st.selected_paths();
        if let [one] = paths.as_slice() {
            if st.in_trash() {
                return;
            }
            st.naming_target = Some(one.clone());
            ui.set_name_title(ui.get_t_rename());
            ui.set_name_text(one.file_name().unwrap_or_default().to_string_lossy().as_ref().into());
            ui.set_naming(true);
        }
    });
    on!(on_name_accepted, |ui, st, name| {
        let name = name.trim().to_string();
        if !fsops::valid_name(&name) {
            ui.set_error(ui.get_t_bad_name());
            return;
        }
        let r = match st.naming_target.take() {
            Some(p) => fsops::rename(&p, &name).map(|_| ()),
            None => fsops::new_folder(&st.current, &name).map(|_| ()),
        };
        ui.set_naming(false);
        refresh(&ui, st);
        if let Err(e) = r {
            ui.set_error(e.to_string().into());
        }
    });
    on!(on_copy, |ui, st| {
        st.clipboard = st.selected_paths();
        st.clip_cut = false;
        show(&ui, st);
    });
    on!(on_cut, |ui, st| {
        st.clipboard = st.selected_paths();
        st.clip_cut = true;
        show(&ui, st);
    });
    {
        let weak = ui.as_weak();
        let state = state.clone();
        ui.on_paste(move || {
            let Some(ui) = weak.upgrade() else { return };
            let (items, dir, cut) = {
                let mut st = state.borrow_mut();
                if st.in_trash() || st.clipboard.is_empty() || ui.get_busy() {
                    return;
                }
                let items = st.clipboard.clone();
                let cut = st.clip_cut;
                if cut {
                    st.clipboard.clear();
                    st.clip_cut = false;
                }
                (items, st.current.clone(), cut)
            };
            ui.set_busy(true);
            ui.set_busy_progress(0.0);
            ui.set_busy_text(if cut { ui.get_t_moving() } else { ui.get_t_copying() });
            CANCEL.store(false, std::sync::atomic::Ordering::Relaxed);
            let weak = ui.as_weak();
            std::thread::spawn(move || {
                let total: u64 = items.iter().map(|p| fsops::tree_size(p)).sum::<u64>().max(1);
                let mut done = 0u64;
                let mut last = std::time::Instant::now();
                let mut err = None;
                for p in &items {
                    let w2 = weak.clone();
                    let r = fsops::paste_progress(p, &dir, cut, &mut |n| {
                        done += n;
                        if last.elapsed().as_millis() > 100 {
                            last = std::time::Instant::now();
                            let f = done as f32 / total as f32;
                            let w3 = w2.clone();
                            let _ = slint::invoke_from_event_loop(move || {
                                if let Some(ui) = w3.upgrade() {
                                    ui.set_busy_progress(f);
                                }
                            });
                        }
                        !CANCEL.load(std::sync::atomic::Ordering::Relaxed)
                    });
                    if let Err(e) = r {
                        err = Some(format!("{}: {e}", p.file_name().unwrap_or_default().to_string_lossy()));
                        if e.kind() == std::io::ErrorKind::Interrupted {
                            break;
                        }
                    }
                }
                let _ = slint::invoke_from_event_loop(move || {
                    let Some(ui) = weak.upgrade() else { return };
                    ui.set_busy(false);
                    ui.invoke_reload();
                    if let Some(e) = err {
                        ui.set_error(e.into());
                    }
                });
            });
        });
    }
    on!(on_reload, |ui, st| {
        refresh(&ui, st);
    });
    ui.on_cancel_busy(|| CANCEL.store(true, std::sync::atomic::Ordering::Relaxed));
    on!(on_delete, |ui, st| {
        if st.selected.is_empty() {
            return;
        }
        if st.in_trash() {
            ui.set_confirm_text(format!("{} ({})", ui.get_t_delete_forever_q(), st.selected.len()).into());
            ui.set_confirming(true);
            return;
        }
        let mut err = None;
        for p in st.selected_paths() {
            if let Err(e) = fsops::to_trash(st.sys(), &p) {
                err = Some(e.to_string());
            }
        }
        refresh(&ui, st);
        if let Some(e) = err {
            ui.set_error(e.into());
        }
    });
    on!(on_confirmed, |ui, st| {
        ui.set_confirming(false);
        let r = if st.selected.is_empty() {
            fsops::empty_trash(st.sys())
        } else {
            let doomed: Vec<fsops::Trashed> = st.selected.iter().filter_map(|i| st.trashed.get(*i).cloned()).collect();
            doomed.iter().try_for_each(fsops::delete_forever)
        };
        refresh(&ui, st);
        if let Err(e) = r {
            ui.set_error(e.to_string().into());
        }
    });
    on!(on_restore, |ui, st| {
        let items: Vec<fsops::Trashed> = st.selected.iter().filter_map(|i| st.trashed.get(*i).cloned()).collect();
        for t in items {
            if let Err(e) = fsops::restore(&t) {
                ui.set_error(e.to_string().into());
            }
        }
        refresh(&ui, st);
    });
    on!(on_empty_trash, |ui, st| {
        st.selected.clear();
        ui.set_confirm_text(ui.get_t_empty_trash_q());
        ui.set_confirming(true);
    });
    on!(on_filter_changed, |ui, st, text| {
        st.filter = text.to_string();
        st.selected.clear();
        show(&ui, st);
    });
    on!(on_sort_by, |ui, st, col| {
        let s = [Sort::Name, Sort::Modified, Sort::Kind, Sort::Size][col.clamp(0, 3) as usize];
        st.descending = st.sort == s && !st.descending;
        st.sort = s;
        ui.set_sort_column(col);
        ui.set_sort_descending(st.descending);
        refresh(&ui, st);
    });
    on!(on_open_terminal, |ui, st| {
        let _ = ui;
        let _ = std::process::Command::new("wezterm-gui").args(["start", "--cwd"]).arg(&st.current).spawn();
    });
    on!(on_show_properties, |ui, st| {
        let target = st.selected_paths().into_iter().next().unwrap_or_else(|| st.current.clone());
        let meta = std::fs::metadata(&target).ok();
        let is_dir = meta.as_ref().is_some_and(|m| m.is_dir());
        let kind = fsops::kind_of(&target, is_dir);
        let mut rows = vec![
            (ui.get_t_name(), target.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_else(|| fsops::display_path(st.sys(), &target))),
            (ui.get_t_type(), kind_name(&ui, kind)),
            (ui.get_t_location(), target.parent().map(|p| fsops::display_path(st.sys(), p)).unwrap_or_default()),
        ];
        if is_dir {
            let (n, bytes) = dir_usage(&target, 200_000);
            rows.push((ui.get_t_contents(), ui.get_t_items_n().replace("{}", &n.to_string())));
            rows.push((ui.get_t_size(), fsops::human_size(bytes)));
        } else if let Some(m) = &meta {
            rows.push((ui.get_t_size(), format!("{} ({} B)", fsops::human_size(m.len()), m.len())));
        }
        if let Some(t) = meta.and_then(|m| m.modified().ok()) {
            rows.push((ui.get_t_modified(), fsops::format_time(t)));
        }
        let model: Vec<PropRow> = rows.into_iter().map(|(k, v)| PropRow { k, v: v.into() }).collect();
        ui.set_props_title(target.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default().into());
        ui.set_props(ModelRc::new(VecModel::from(model)));
        ui.set_props_open(true);
    });
    on!(on_toggle_hidden, |ui, st| {
        st.show_hidden = !st.show_hidden;
        refresh(&ui, st);
    });
}

fn setup(ui: &FilesWindow, root: &Path, user: &str, start: Option<PathBuf>) -> Shared {
    let sys = WinSysroot::new(root, user);
    let home = sys.drive_c().join("Users").join(user);
    for d in ["Desktop", "Documents", "Downloads", "Pictures", "Music", "Videos"] {
        let _ = std::fs::create_dir_all(home.join(d));
    }
    let start = start.filter(|p| p.is_dir()).unwrap_or_else(|| home.clone());
    let state = Rc::new(RefCell::new(State { sys: Some(sys), home, ..Default::default() }));
    push_places(ui, &state.borrow());
    wire(ui, state.clone());
    navigate(ui, &mut state.borrow_mut(), start, true);
    state
}

fn main() -> Result<(), Box<dyn std::error::Error>> {
    wili_ui::prefer_software_renderer();
    let args: Vec<String> = std::env::args().collect();
    if let Some(i) = args.iter().position(|a| a == "--screenshots") {
        return shots::render_all(Path::new(args.get(i + 1).map(String::as_str).unwrap_or(".")));
    }
    let root = wili_config::winos_root();
    let settings = wili_config::Settings::load(&root);
    let ui = FilesWindow::new()?;
    wili_ui::init_app("wili-files", &settings.locale.language);
    ui.set_dark(settings.appearance.dark);
    ui.set_accent_color(wili_ui::accent_color(settings.appearance.accent));
    ui.global::<Theme>().set_animations(settings.appearance.animations);
    let start = args.get(1).filter(|a| !a.starts_with("--")).map(PathBuf::from);
    let _state = setup(&ui, &root, &settings.session.user_name, start);
    ui.run()?;
    Ok(())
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

    fn demo_tree(root: &Path) {
        let _ = std::fs::remove_dir_all(root);
        let home = root.join("drive_c/Users/Alex");
        for d in ["Desktop", "Documents/Проекты", "Documents/Отчёты 2026", "Downloads", "Pictures", "Music", "Videos"] {
            std::fs::create_dir_all(home.join(d)).unwrap();
        }
        let files: [(&str, usize); 9] = [
            ("Documents/План WiLi OS.md", 18_000),
            ("Documents/Бюджет.xlsx", 92_000),
            ("Documents/Договор.pdf", 1_480_000),
            ("Documents/main.rs", 4_200),
            ("Documents/фото_отпуск.zip", 48_000_000),
            ("Documents/Setup.exe", 7_300_000),
            ("Documents/song.flac", 31_000_000),
            ("Documents/clip.mp4", 120_000_000),
            ("Documents/notes.txt", 900),
        ];
        for (f, size) in files {
            let p = home.join(f);
            let file = std::fs::File::create(&p).unwrap();
            file.set_len(size as u64).unwrap();
        }
        // A real picture for the thumbnail.
        let mut img = image::RgbImage::new(320, 200);
        for (x, y, px) in img.enumerate_pixels_mut() {
            *px = image::Rgb([(40 + x / 3) as u8, (80 + y / 2) as u8, 200]);
        }
        img.save(home.join("Documents/закат.png")).unwrap();
        std::fs::write(home.join("Documents/old.txt"), "x").unwrap();
    }

    pub fn render_all(dir: &Path) -> Result<(), Box<dyn std::error::Error>> {
        std::fs::create_dir_all(dir)?;
        let window = MinimalSoftwareWindow::new(RepaintBufferType::NewBuffer);
        slint::platform::set_platform(Box::new(Offscreen(window.clone()))).map_err(|e| format!("{e}"))?;
        wili_ui::apply_language("ru");
        let ui = FilesWindow::new()?;
        ui.global::<Theme>().set_animations(false);
        let root = std::env::temp_dir().join("wili-files-demo");
        demo_tree(&root);
        let state = setup(&ui, &root, "Alex", Some(root.join("drive_c/Users/Alex/Documents")));
        // Put one file into the trash for the trash shot.
        {
            let mut st = state.borrow_mut();
            let p = st.home.join("Documents/old.txt");
            let _ = fsops::to_trash(st.sys(), &p);
            refresh(&ui, &mut st);
        }
        let (w, h) = (1100u32, 700u32);
        window.set_size(slint::PhysicalSize::new(w, h));
        ui.show()?;
        let shot = |name: &str| -> Result<(), Box<dyn std::error::Error>> {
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
            img.save(dir.join(format!("files-{name}.png")))?;
            Ok(())
        };
        ui.invoke_select(3, false);
        ui.invoke_select(5, true);
        shot("grid")?;
        ui.set_list_view(true);
        shot("list")?;
        ui.set_dark(false);
        shot("list-light")?;
        ui.set_dark(true);
        ui.set_list_view(false);
        ui.invoke_go_place(TRASH.into());
        shot("trash")?;
        let home = state.borrow().home.to_string_lossy().into_owned();
        ui.invoke_go_place(home.into());
        ui.invoke_new_folder();
        shot("new-folder")?;
        ui.set_naming(false);
        let docs = state.borrow().home.join("Documents").to_string_lossy().into_owned();
        ui.invoke_go_place(docs.into());
        ui.invoke_select(3, false);
        ui.invoke_open_menu(330.0, 200.0, true);
        shot("menu")?;
        ui.set_menu_open(false);
        ui.invoke_show_properties();
        shot("props")?;
        let _ = std::fs::remove_dir_all(&root);
        Ok(())
    }
}
