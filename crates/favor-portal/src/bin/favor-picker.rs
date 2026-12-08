//! File chooser window. `favor-picker [--save] [--directory] [--multiple] [--title T]
//! [--name N] [--folder DIR] [--ext png,jpg]`; prints chosen paths (one per line), exit 0;
//! exit 1 when cancelled.

use slint::{ComponentHandle, ModelRc, VecModel};
use std::cell::RefCell;
use std::path::{Path, PathBuf};
use std::rc::Rc;
use favor_ui::picker::{self, Entry};

slint::include_modules!();

struct Opts {
    save: bool,
    directory: bool,
    title: String,
    name: String,
    folder: Option<PathBuf>,
    exts: Vec<String>,
}

fn parse() -> Opts {
    let mut o = Opts { save: false, directory: false, title: String::new(), name: String::new(), folder: None, exts: Vec::new() };
    let mut it = std::env::args().skip(1);
    while let Some(a) = it.next() {
        match a.as_str() {
            "--save" => o.save = true,
            "--directory" => o.directory = true,
            "--multiple" => {}
            "--title" => o.title = it.next().unwrap_or_default(),
            "--name" => o.name = it.next().unwrap_or_default(),
            "--folder" => o.folder = it.next().map(PathBuf::from),
            "--ext" => o.exts = it.next().unwrap_or_default().split(',').filter(|s| !s.is_empty()).map(|s| s.to_ascii_lowercase()).collect(),
            _ => {}
        }
    }
    o
}

fn home() -> PathBuf {
    let root = favor_config::favor_root();
    let user = favor_config::Settings::load(&root).session.user_name;
    let h = root.join("drive_c/Users").join(user);
    if h.is_dir() {
        h
    } else {
        std::env::var_os("HOME").map(PathBuf::from).unwrap_or_else(|| PathBuf::from("/"))
    }
}

fn display(p: &Path) -> String {
    let root = favor_config::favor_root();
    let c = root.join("drive_c");
    match p.strip_prefix(&c) {
        Ok(rest) => format!("C:\\{}", rest.to_string_lossy().replace('/', "\\")),
        Err(_) => p.to_string_lossy().into_owned(),
    }
}

fn show(ui: &PickerWindow, dir: &Path, opts: &Opts, st: &RefCell<(PathBuf, Vec<Entry>)>) {
    let exts: Vec<&str> = opts.exts.iter().map(String::as_str).collect();
    let mut entries = picker::list(dir, &exts);
    if opts.directory {
        entries.retain(|e| e.is_dir);
    }
    let model: Vec<PickerEntry> = entries
        .iter()
        .map(|e| PickerEntry { name: e.name.as_str().into(), is_dir: e.is_dir, detail: if e.is_dir { "".into() } else { picker::human(e.size).into() } })
        .collect();
    ui.set_entries(ModelRc::new(VecModel::from(model)));
    ui.set_current(dir.to_string_lossy().as_ref().into());
    ui.set_location(display(dir).into());
    ui.set_can_up(dir.parent().is_some());
    ui.set_selected(-1);
    *st.borrow_mut() = (dir.to_path_buf(), entries);
}

fn main() -> Result<(), Box<dyn std::error::Error>> {
    favor_ui::prefer_software_renderer();
    let opts = Rc::new(parse());
    let root = favor_config::favor_root();
    let settings = favor_config::Settings::load(&root);
    let ui = PickerWindow::new()?;
    favor_ui::init_app("favor-picker", &settings.locale.language);
    ui.set_dark(settings.appearance.dark);
    ui.set_accent_color(favor_ui::accent_color(settings.appearance.accent));
    ui.set_save_mode(opts.save);
    ui.set_file_name(opts.name.as_str().into());
    let heading = if !opts.title.is_empty() {
        opts.title.clone()
    } else if opts.save {
        ui.get_t_save().to_string()
    } else if opts.directory {
        ui.get_t_select_folder().to_string()
    } else {
        ui.get_t_open().to_string()
    };
    ui.set_heading(heading.into());
    ui.set_ok_label(if opts.save { ui.get_t_save() } else if opts.directory { ui.get_t_select_folder() } else { ui.get_t_open() });
    let ic = ui.global::<Icons>();
    let names = [ui.get_t_home(), ui.get_t_desktop(), ui.get_t_documents(), ui.get_t_downloads(), ui.get_t_pictures(), ui.get_t_music(), ui.get_t_videos()];
    let icons = [ic.get_home(), ic.get_desktop_folder(), ic.get_documents(), ic.get_downloads(), ic.get_pictures(), ic.get_music(), ic.get_videos()];
    let keys = ["home", "desktop", "documents", "downloads", "pictures", "music", "videos"];
    let h = home();
    let places: Vec<PickerPlace> = picker::places(&h)
        .into_iter()
        .map(|(k, p)| {
            let i = keys.iter().position(|x| *x == k).unwrap_or(0);
            PickerPlace { title: names[i].clone(), path: p.to_string_lossy().as_ref().into(), icon: icons[i].clone() }
        })
        .collect();
    ui.set_places(ModelRc::new(VecModel::from(places)));
    let st = Rc::new(RefCell::new((PathBuf::new(), Vec::new())));
    let start = opts.folder.clone().filter(|d| d.is_dir()).unwrap_or_else(|| h.join("Documents")).to_path_buf();
    let start = if start.is_dir() { start } else { h.clone() };
    show(&ui, &start, &opts, &st);
    let result: Rc<RefCell<Option<Vec<PathBuf>>>> = Rc::default();
    {
        let (w, o, s) = (ui.as_weak(), opts.clone(), st.clone());
        ui.on_go(move |p| {
            if let Some(ui) = w.upgrade() {
                show(&ui, Path::new(p.as_str()), &o, &s);
            }
        });
    }
    {
        let (w, o, s) = (ui.as_weak(), opts.clone(), st.clone());
        ui.on_up(move || {
            let Some(ui) = w.upgrade() else { return };
            let parent = s.borrow().0.parent().map(Path::to_path_buf);
            if let Some(p) = parent {
                show(&ui, &p, &o, &s);
            }
        });
    }
    {
        let (w, o, s, r) = (ui.as_weak(), opts.clone(), st.clone(), result.clone());
        ui.on_open_entry(move |i| {
            let Some(ui) = w.upgrade() else { return };
            let Some(e) = s.borrow().1.get(i.max(0) as usize).cloned() else { return };
            if e.is_dir {
                show(&ui, &e.path, &o, &s);
            } else if o.save {
                ui.set_file_name(e.name.as_str().into());
            } else {
                *r.borrow_mut() = Some(vec![e.path]);
                let _ = ui.hide();
            }
        });
    }
    {
        let (w, o, s, r) = (ui.as_weak(), opts.clone(), st.clone(), result.clone());
        ui.on_accept(move || {
            let Some(ui) = w.upgrade() else { return };
            let (dir, sel) = {
                let s = s.borrow();
                (s.0.clone(), s.1.get(ui.get_selected().max(0) as usize).cloned().filter(|_| ui.get_selected() >= 0))
            };
            let chosen = if o.save {
                let n = ui.get_file_name().trim().to_string();
                if n.is_empty() || n.contains('/') {
                    return;
                }
                dir.join(n)
            } else if o.directory {
                sel.map(|e| e.path).unwrap_or(dir)
            } else {
                match sel {
                    Some(e) if !e.is_dir => e.path,
                    Some(e) => {
                        show(&ui, &e.path, &o, &s);
                        return;
                    }
                    None => return,
                }
            };
            *r.borrow_mut() = Some(vec![chosen]);
            let _ = ui.hide();
        });
    }
    {
        let w = ui.as_weak();
        ui.on_cancel(move || {
            if let Some(ui) = w.upgrade() {
                let _ = ui.hide();
            }
        });
    }
    ui.run()?;
    let chosen = result.borrow().clone();
    match chosen {
        Some(paths) => {
            for p in &paths {
                println!("{}", p.display());
            }
            Ok(())
        }
        None => std::process::exit(1),
    }
}
