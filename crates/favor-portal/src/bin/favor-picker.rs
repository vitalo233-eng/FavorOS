//! File chooser window. `favor-picker [--save] [--directory] [--multiple] [--title T]
//! [--name N] [--folder DIR] [--accept LABEL] [--filter NAME PATTERNS]… [--filter-index N]
//! [--choice ID LABEL INITIAL COUNT (OPTION NAME)*]…`; a pattern is `*.png` or a type
//! (`image/*`), several are parted by `;`. Prints the chosen paths (one per line, each starts
//! with `/`), then `filter N` and `choice ID=OPTION` lines; exit 1 when cancelled.

use favor_config::tr;
use favor_fileops::fsops::{self, Entry, Kind, Sort};
use favor_fileops::thumbs::{self, ThumbPayload, ThumbPool};
use favor_ui::picker;
use slint::{ComponentHandle, Image, Model, ModelRc, SharedPixelBuffer, SharedString, VecModel};
use std::cell::RefCell;
use std::collections::{BTreeSet, HashMap};
use std::path::{Path, PathBuf};
use std::rc::Rc;

slint::include_modules!();

#[derive(Debug, Default)]
struct Choice {
    id: String,
    label: String,
    initial: String,
    options: Vec<(String, String)>,
}

#[derive(Debug, Default)]
struct Opts {
    save: bool,
    directory: bool,
    multiple: bool,
    title: String,
    name: String,
    accept: String,
    folder: Option<PathBuf>,
    filters: Vec<(String, Vec<String>)>,
    filter: usize,
    choices: Vec<Choice>,
}

fn parse(args: impl Iterator<Item = String>) -> Opts {
    let mut o = Opts::default();
    let mut it = args;
    while let Some(a) = it.next() {
        let mut next = || it.next().unwrap_or_default();
        match a.as_str() {
            "--save" => o.save = true,
            "--directory" => o.directory = true,
            "--multiple" => o.multiple = true,
            "--title" => o.title = next(),
            "--name" => o.name = next(),
            "--accept" => o.accept = next(),
            "--folder" => o.folder = Some(PathBuf::from(next())),
            "--filter" => {
                let (name, list) = (next(), next());
                let list = list.split(';').filter(|s| !s.is_empty()).map(str::to_lowercase).collect();
                o.filters.push((name, list));
            }
            "--filter-index" => o.filter = next().parse().unwrap_or(0),
            "--choice" => {
                let (id, label, initial) = (next(), next(), next());
                let count: usize = next().parse().unwrap_or(0);
                o.choices.push(Choice { id, label, initial, options: (0..count.min(64)).map(|_| (next(), next())).collect() });
            }
            _ => {}
        }
    }
    o.multiple &= !o.save;
    if o.filter >= o.filters.len() {
        o.filter = 0;
    }
    o
}

/// Name endings of file types, from the system's list (`80:text/html:*.html`).
fn type_globs(list: &str) -> HashMap<String, Vec<String>> {
    let mut m: HashMap<String, Vec<String>> = HashMap::new();
    for l in list.lines() {
        let mut p = l.split(':');
        if let (Some(_), Some(kind), Some(glob)) = (p.next(), p.next(), p.next()) {
            m.entry(kind.to_string()).or_default().push(glob.to_lowercase());
        }
    }
    m
}

/// Turns the types among the patterns into name patterns; no patterns at all let everything through.
fn name_patterns(patterns: &[String], types: &HashMap<String, Vec<String>>) -> Vec<String> {
    let mut out = Vec::new();
    for p in patterns {
        if p.starts_with('*') || !p.contains('/') {
            out.push(p.clone());
        } else if p == "application/octet-stream" {
            out.push("*".into());
        } else if let Some(group) = p.strip_suffix('*') {
            out.extend(types.iter().filter(|(k, _)| k.starts_with(group)).flat_map(|(_, g)| g.clone()));
        } else {
            match types.get(p) {
                Some(g) => out.extend(g.clone()),
                // An unknown type must not hide the very files it is about.
                None => out.push("*".into()),
            }
        }
    }
    out
}

/// `*.tar.gz`, `*.jp?g`, `*.[ch]`, `readme*` against a name in lower case.
fn glob(pattern: &[char], name: &[char]) -> bool {
    match pattern.first() {
        None => name.is_empty(),
        Some('*') => (0..=name.len()).any(|i| glob(&pattern[1..], &name[i..])),
        Some('?') => !name.is_empty() && glob(&pattern[1..], &name[1..]),
        Some('[') if pattern.contains(&']') && !name.is_empty() => {
            let end = pattern.iter().position(|c| *c == ']').unwrap_or(0);
            let set = &pattern[1..end];
            let hit = set.contains(&name[0]) || set.windows(3).any(|w| w[1] == '-' && w[0] <= name[0] && name[0] <= w[2]);
            hit && glob(&pattern[end + 1..], &name[1..])
        }
        Some(c) => name.first() == Some(c) && glob(&pattern[1..], &name[1..]),
    }
}

fn fits(name: &str, patterns: &[String]) -> bool {
    let name: Vec<char> = name.to_lowercase().chars().collect();
    patterns.is_empty()
        || patterns.iter().any(|p| match p.strip_prefix('*') {
            // The usual `*.png`, without trying every place of the star.
            Some(end) if !end.contains(['*', '?', '[']) => {
                let end: Vec<char> = end.chars().collect();
                name.ends_with(&end)
            }
            _ => glob(&p.chars().collect::<Vec<_>>(), &name),
        })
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

/// `/home` is `C:\Users` under another name: the places on the left use the second one.
fn on_drive_c(p: &Path) -> PathBuf {
    use std::os::unix::fs::MetadataExt;
    let id = |p: &Path| std::fs::metadata(p).ok().map(|m| (m.dev(), m.ino()));
    let users = favor_config::favor_root().join("drive_c/Users");
    match p.strip_prefix("/home") {
        Ok(rest) if id(&users).is_some() && id(&users) == id(Path::new("/home")) => users.join(rest),
        _ => p.to_path_buf(),
    }
}

/// The way to a folder: `C:` › `Users` › `alex` › …, the first ones left out when it is long.
fn crumbs(dir: &Path, drive_c: &Path) -> Vec<(String, PathBuf)> {
    let (top, name) = if dir.starts_with(drive_c) { (drive_c, "C:") } else { (Path::new("/"), "/") };
    let mut v: Vec<(String, PathBuf)> = dir
        .ancestors()
        .take_while(|a| *a != top)
        .map(|a| (a.file_name().unwrap_or_default().to_string_lossy().into_owned(), a.to_path_buf()))
        .collect();
    v.push((name.to_string(), top.to_path_buf()));
    v.reverse();
    const MOST: usize = 5;
    if v.len() > MOST {
        let cut = v.len() - MOST;
        v.drain(1..=cut);
        v[1].0 = format!("… {}", v[1].0);
    }
    v
}

/// A way as people write it: from the open folder, from home (`~`), `C:\…`, or a link to a file.
fn typed_path(text: &str, open: &Path, home: &Path, drive_c: &Path) -> PathBuf {
    let text = text.trim().trim_matches(['"', '\'']);
    let drive = text.get(..2).is_some_and(|d| d.eq_ignore_ascii_case("c:"));
    let whole = if let Some(p) = text.strip_prefix("file:").and_then(|_| favor_fileops::xbel::file_uri_to_path(text)) {
        p
    } else if drive {
        drive_c.join(text[2..].replace('\\', "/").trim_start_matches('/'))
    } else if text == "~" || text.starts_with("~/") {
        home.join(text[1..].trim_start_matches('/'))
    } else {
        open.join(text)
    };
    let mut out = PathBuf::new();
    for c in whole.components() {
        match c {
            std::path::Component::ParentDir => {
                out.pop();
            }
            std::path::Component::CurDir => {}
            c => out.push(c),
        }
    }
    out
}

/// Tab: the name goes on as far as only one file or folder can be meant.
fn end_path(text: &str, open: &Path, home: &Path, drive_c: &Path) -> String {
    let cut = text.rfind(['/', '\\']).map_or(0, |i| i + 1);
    let (head, begun) = text.split_at(cut);
    if matches!(text, "~" | "..") {
        return format!("{text}/");
    }
    let dir = if head.is_empty() { open.to_path_buf() } else { typed_path(head, open, home, drive_c) };
    let mut names: Vec<(String, bool)> = std::fs::read_dir(dir)
        .into_iter()
        .flatten()
        .flatten()
        .map(|e| (e.file_name().to_string_lossy().into_owned(), e.path().is_dir()))
        .filter(|(n, _)| n.to_lowercase().starts_with(&begun.to_lowercase()) && (begun.starts_with('.') || !n.starts_with('.')))
        .collect();
    if names.iter().any(|(n, _)| n.starts_with(begun)) {
        names.retain(|(n, _)| n.starts_with(begun));
    }
    let Some((first, is_dir)) = names.first().cloned() else { return text.to_string() };
    if names.len() == 1 {
        let slash = if !is_dir { "" } else if head.ends_with('\\') { "\\" } else { "/" };
        return format!("{head}{first}{slash}");
    }
    let same = names.iter().fold(first.chars().count(), |n, (o, _)| n.min(first.chars().zip(o.chars()).take_while(|(a, b)| a == b).count()));
    if same < begun.chars().count() {
        return text.to_string();
    }
    format!("{head}{}", first.chars().take(same).collect::<String>())
}

struct State {
    opts: Opts,
    dir: PathBuf,
    drive_c: PathBuf,
    /// Everything in the folder; `shown` are the places in it of the rows on the screen.
    all: Vec<Entry>,
    shown: Vec<usize>,
    marked: BTreeSet<usize>,
    /// Where a range picked with Shift starts.
    anchor: usize,
    sort: i32,
    descending: bool,
    hidden: bool,
    types: HashMap<String, Vec<String>>,
    thumbs: HashMap<PathBuf, Image>,
    pool: Option<ThumbPool>,
    rows: Rc<VecModel<FileRow>>,
    result: Option<Vec<PathBuf>>,
    lang: String,
}

type Shared = Rc<RefCell<State>>;

fn date(e: &Entry, lang: &str) -> String {
    let Some(t) = e.modified.and_then(|t| t.duration_since(std::time::UNIX_EPOCH).ok()) else { return String::new() };
    let d = favor_ui::clock::from_unix(t.as_secs() as _);
    let now = favor_ui::clock::now("");
    if (d.year, d.month, d.day) == (now.year, now.month, now.day) {
        favor_ui::clock::time_text(&d, true, false)
    } else {
        format!("{} {}", favor_ui::clock::short_date(&d, lang), d.year)
    }
}

fn icon(ic: &Icons, k: Kind) -> Image {
    match k {
        Kind::Folder | Kind::SystemFolder => ic.get_folder(),
        Kind::Image => ic.get_file_image(),
        Kind::Video => ic.get_file_video(),
        Kind::Audio => ic.get_file_audio(),
        Kind::Pdf => ic.get_file_pdf(),
        Kind::Spreadsheet => ic.get_file_spreadsheet(),
        Kind::Presentation => ic.get_file_presentation(),
        Kind::Document | Kind::Text => ic.get_file_text(),
        Kind::Code => ic.get_file_code(),
        Kind::Archive => ic.get_file_archive(),
        Kind::Font => ic.get_file_font(),
        Kind::DiskImage => ic.get_file_disk_image(),
        _ => ic.get_file(),
    }
}

/// Reads the folder and shows it from its top.
fn open_dir(ui: &PickerWindow, st: &Shared, dir: &Path) {
    let list = {
        let s = st.borrow();
        let sort = [Sort::Name, Sort::Modified, Sort::Size][s.sort.clamp(0, 2) as usize];
        fsops::list_with_sysroot(dir, Some(&s.drive_c), s.hidden, sort, s.descending, true)
    };
    let mut list = match list {
        Ok(l) => l,
        Err(e) => {
            ui.set_error(e.to_string().into());
            return;
        }
    };
    {
        let mut s = st.borrow_mut();
        if s.opts.directory {
            list.retain(|e| e.is_dir);
        }
        s.dir = dir.to_path_buf();
        s.all = list;
        s.marked.clear();
        s.anchor = 0;
        s.thumbs.clear();
        if let Some(p) = &s.pool {
            p.reset_generation();
        }
        let way: Vec<Crumb> = crumbs(dir, &s.drive_c)
            .into_iter()
            .map(|(t, p)| Crumb { title: t.into(), path: p.to_string_lossy().as_ref().into() })
            .collect();
        ui.set_crumbs(ModelRc::new(VecModel::from(way)));
    }
    ui.set_error("".into());
    ui.set_can_up(dir.parent().is_some());
    ui.set_query("".into());
    ui.set_current(dir.to_string_lossy().as_ref().into());
    ui.set_cursor(-1);
    show_rows(ui, st);
}

/// The rows for the search and the kind of files picked.
fn show_rows(ui: &PickerWindow, st: &Shared) {
    let mut s = st.borrow_mut();
    let query = ui.get_query().trim().to_lowercase();
    let patterns = match s.opts.filters.get(ui.get_filter().max(0) as usize) {
        Some((_, p)) => name_patterns(p, &s.types),
        None => Vec::new(),
    };
    let shown: Vec<usize> = s
        .all
        .iter()
        .enumerate()
        .filter(|(_, e)| (e.is_dir || fits(&e.name, &patterns)) && (query.is_empty() || e.name.to_lowercase().contains(&query)))
        .map(|(i, _)| i)
        .collect();
    // What is out of sight is not chosen by accident.
    s.marked.retain(|i| shown.contains(i));
    let ic = ui.global::<Icons>();
    let rows: Vec<FileRow> = shown
        .iter()
        .map(|&i| {
            let e = &s.all[i];
            FileRow {
                name: e.name.as_str().into(),
                is_dir: e.is_dir,
                size: if e.is_dir { SharedString::new() } else { picker::human(e.size).into() },
                date: date(e, &s.lang).into(),
                icon: icon(&ic, e.kind),
                thumb: s.thumbs.get(&e.path).cloned().unwrap_or_default(),
                marked: s.marked.contains(&i),
            }
        })
        .collect();
    s.shown = shown;
    s.rows.set_vec(rows);
    drop(s);
    want_thumbs(st, 0, 24);
    show_marks(ui, st);
}

fn want_thumbs(st: &Shared, first: i32, last: i32) {
    let s = st.borrow();
    let Some(pool) = &s.pool else { return };
    let end = (last.max(0) as usize).min(s.shown.len());
    let start = (first.max(0) as usize).min(end);
    // The last asked comes first: from the bottom up, the top row is drawn first.
    for &i in s.shown[start..end].iter().rev() {
        let e = &s.all[i];
        if matches!(e.kind, Kind::Image | Kind::Video | Kind::Pdf) && !s.thumbs.contains_key(&e.path) {
            pool.request(e.path.clone(), e.kind);
        }
    }
}

/// Marks of the rows, the words under the list and the picture beside it.
fn show_marks(ui: &PickerWindow, st: &Shared) {
    let s = st.borrow();
    for (row, i) in s.shown.iter().enumerate() {
        let Some(mut r) = s.rows.row_data(row) else { continue };
        let on = s.marked.contains(i);
        if r.marked != on {
            r.marked = on;
            s.rows.set_row_data(row, r);
        }
    }
    ui.set_marked_count(s.marked.len() as i32);
    ui.set_marked_text(if s.marked.len() > 1 { tr!("Выбрано: {}", "{} selected", "Вибрано: {}", s.marked.len()).into() } else { SharedString::new() });
    let one = s.marked.iter().next().filter(|_| s.marked.len() == 1).map(|i| &s.all[*i]).filter(|e| !e.is_dir);
    match one.and_then(|e| s.thumbs.get(&e.path).map(|t| (e, t))) {
        Some((e, t)) => {
            ui.set_preview(t.clone());
            ui.set_preview_name(e.name.as_str().into());
            ui.set_preview_info(picker::human(e.size).into());
        }
        None => ui.set_preview_name("".into()),
    }
}

/// A click or an arrow key on a row.
fn pick(ui: &PickerWindow, st: &Shared, row: i32, ctrl: bool, shift: bool) {
    {
        let mut s = st.borrow_mut();
        let Some(&i) = s.shown.get(row.max(0) as usize) else { return };
        if s.opts.multiple && shift {
            let (a, b) = (s.anchor.min(row as usize), s.anchor.max(row as usize));
            let range: Vec<usize> = s.shown.iter().skip(a).take(b - a + 1).copied().collect();
            if !ctrl {
                s.marked.clear();
            }
            s.marked.extend(range);
        } else {
            if s.opts.multiple && ctrl {
                if !s.marked.remove(&i) {
                    s.marked.insert(i);
                }
            } else {
                s.marked.clear();
                s.marked.insert(i);
            }
            s.anchor = row as usize;
        }
        if s.opts.save && !s.all[i].is_dir {
            ui.set_file_name(s.all[i].name.as_str().into());
        }
    }
    ui.set_cursor(row);
    ui.set_error("".into());
    show_marks(ui, st);
}

fn finish(ui: &PickerWindow, st: &Shared, paths: Vec<PathBuf>) {
    st.borrow_mut().result = Some(paths);
    let _ = ui.hide();
}

/// The answer button, Enter or a double click.
fn accept(ui: &PickerWindow, st: &Shared, replace: bool) {
    let (marked, dir, save, directory) = {
        let s = st.borrow();
        let marked: Vec<(PathBuf, bool)> = s.marked.iter().map(|i| (s.all[*i].path.clone(), s.all[*i].is_dir)).collect();
        (marked, s.dir.clone(), s.opts.save, s.opts.directory)
    };
    if directory {
        return finish(ui, st, if marked.is_empty() { vec![dir] } else { marked.into_iter().map(|m| m.0).collect() });
    }
    if save {
        // A marked folder is entered first, unless a name was already agreed on.
        if let ([(p, true)], false) = (marked.as_slice(), replace) {
            return open_dir(ui, st, p);
        }
        let name = ui.get_file_name().trim().to_string();
        if name.is_empty() {
            return;
        }
        if !fsops::valid_name(&name) {
            ui.set_error(tr!("Такое имя использовать нельзя", "This name cannot be used", "Таке ім’я використати не можна").into());
            return;
        }
        let path = dir.join(&name);
        if path.is_dir() {
            return open_dir(ui, st, &path);
        }
        if path.exists() && !replace {
            ui.set_replace_text(tr!("Файл «{}» будет заменён новым.", "“{}” will be replaced with the new file.", "Файл «{}» буде замінено новим.", name).into());
            return;
        }
        return finish(ui, st, vec![path]);
    }
    if let [(p, true)] = marked.as_slice() {
        return open_dir(ui, st, p);
    }
    let files: Vec<PathBuf> = marked.into_iter().filter(|m| !m.1).map(|m| m.0).collect();
    if !files.is_empty() {
        finish(ui, st, files);
    }
}

/// Enter in the typed way: a folder is opened, a file is the answer.
fn go_typed(ui: &PickerWindow, st: &Shared, text: &str) {
    if text.trim().is_empty() {
        ui.set_typing_path(false);
        ui.invoke_focus_list();
        return;
    }
    let (path, save, directory) = {
        let s = st.borrow();
        (typed_path(text, &s.dir, &home(), &s.drive_c), s.opts.save, s.opts.directory)
    };
    let file = path.is_file();
    if path.is_dir() {
        open_dir(ui, st, &on_drive_c(&path));
        ui.set_typing_path(false);
        ui.invoke_focus_name();
    } else if let (true, Some(dir), Some(name)) = (save, path.parent().filter(|d| d.is_dir()), path.file_name()) {
        open_dir(ui, st, &on_drive_c(dir));
        ui.set_file_name(name.to_string_lossy().as_ref().into());
        ui.set_typing_path(false);
        ui.invoke_focus_name();
    } else if file && !directory {
        finish(ui, st, vec![path]);
    } else {
        ui.set_error(tr!("Такого файла или папки нет", "There is no such file or folder", "Такого файлу або теки немає").into());
    }
}

fn to_image(p: ThumbPayload) -> Option<Image> {
    match p {
        ThumbPayload::Rgba { width, height, data } => (width > 0 && height > 0 && data.len() == (width * height * 4) as usize)
            .then(|| Image::from_rgba8(SharedPixelBuffer::clone_from_slice(&data, width, height))),
        ThumbPayload::Svg(p) => Image::load_from_path(&p).ok(),
    }
}

thread_local! {
    /// Pictures come from other threads to the window through here.
    static WINDOW: RefCell<Option<(slint::Weak<PickerWindow>, Shared)>> = const { RefCell::new(None) };
}

fn thumb_ready(path: PathBuf, payload: ThumbPayload) {
    let _ = slint::invoke_from_event_loop(move || {
        let Some((w, st)) = WINDOW.with(|x| x.borrow().clone()) else { return };
        let (Some(ui), Some(img)) = (w.upgrade(), to_image(payload)) else { return };
        {
            let mut s = st.borrow_mut();
            if let Some(row) = s.shown.iter().position(|i| s.all[*i].path == path) {
                if let Some(mut r) = s.rows.row_data(row) {
                    r.thumb = img.clone();
                    s.rows.set_row_data(row, r);
                }
            }
            s.thumbs.insert(path, img);
        }
        show_marks(&ui, &st);
    });
}

fn main() -> Result<(), Box<dyn std::error::Error>> {
    favor_ui::prefer_software_renderer();
    let opts = parse(std::env::args().skip(1));
    let root = favor_config::favor_root();
    let settings = favor_config::Settings::load(&root);
    favor_config::i18n::set_lang(&settings.locale.language);
    let ui = PickerWindow::new()?;
    favor_ui::init_app("favor-picker", &settings.locale.language);
    favor_ui::follow_settings!(ui, Theme);
    ui.set_dark(settings.appearance.dark);
    ui.set_accent_color(favor_ui::accent_color(settings.appearance.accent));
    ui.global::<Theme>().set_animations(settings.appearance.animations);
    ui.set_save_mode(opts.save);
    ui.set_folder_mode(opts.directory);
    ui.set_multiple(opts.multiple);
    ui.set_file_name(opts.name.as_str().into());
    let verb = if opts.save {
        ui.get_t_save()
    } else if opts.directory {
        ui.get_t_select_folder()
    } else {
        ui.get_t_open()
    };
    ui.set_heading(if opts.title.is_empty() { verb.clone() } else { opts.title.as_str().into() });
    // GTK marks the letter to press with an underscore.
    ui.set_ok_label(if opts.accept.is_empty() { verb } else { opts.accept.replace('_', "").into() });
    ui.set_filters(ModelRc::new(VecModel::from(opts.filters.iter().map(|f| f.0.as_str().into()).collect::<Vec<SharedString>>())));
    ui.set_filter(opts.filter as i32);
    ui.set_choices(ModelRc::new(VecModel::from(
        opts.choices
            .iter()
            .map(|c| AskChoice {
                label: c.label.as_str().into(),
                options: ModelRc::new(VecModel::from(c.options.iter().map(|o| o.1.as_str().into()).collect::<Vec<SharedString>>())),
                current: c.options.iter().position(|o| o.0 == c.initial).unwrap_or(0) as i32,
                on: c.initial == "true",
            })
            .collect::<Vec<_>>(),
    )));
    let ic = ui.global::<Icons>();
    let names = [ui.get_t_home(), ui.get_t_desktop(), ui.get_t_documents(), ui.get_t_downloads(), ui.get_t_pictures(), ui.get_t_music(), ui.get_t_videos()];
    let icons = [ic.get_home(), ic.get_desktop_folder(), ic.get_documents(), ic.get_downloads(), ic.get_pictures(), ic.get_music(), ic.get_videos()];
    let keys = ["home", "desktop", "documents", "downloads", "pictures", "music", "videos"];
    let h = home();
    let mut places: Vec<Place> = picker::places(&h)
        .into_iter()
        .map(|(k, p)| {
            let i = keys.iter().position(|x| *x == k).unwrap_or(0);
            Place { title: names[i].clone(), path: p.to_string_lossy().as_ref().into(), icon: icons[i].clone() }
        })
        .collect();
    // Drives, so a folder on another disk (a game library, a backup) can be picked directly.
    places.extend(picker::drives().into_iter().map(|(name, p)| Place {
        title: name.into(),
        path: p.to_string_lossy().as_ref().into(),
        icon: ic.get_drive(),
    }));
    ui.set_places(ModelRc::new(VecModel::from(places)));

    let start = opts.folder.clone().filter(|d| d.is_dir()).map_or_else(|| h.join("Documents"), |d| on_drive_c(&d));
    let start = if start.is_dir() { start } else { h };
    let types = type_globs(&std::fs::read_to_string("/usr/share/mime/globs2").unwrap_or_default());
    let rows: Rc<VecModel<FileRow>> = Rc::default();
    ui.set_rows(ModelRc::from(rows.clone()));
    let st: Shared = Rc::new(RefCell::new(State {
        opts,
        dir: PathBuf::new(),
        drive_c: root.join("drive_c"),
        all: Vec::new(),
        shown: Vec::new(),
        marked: BTreeSet::new(),
        anchor: 0,
        sort: 0,
        descending: false,
        hidden: false,
        types,
        thumbs: HashMap::new(),
        pool: Some(ThumbPool::new(thumbs::default_cache_dir(), |_, path, payload| thumb_ready(path, payload))),
        rows,
        result: None,
        lang: settings.locale.language.clone(),
    }));
    WINDOW.with(|x| *x.borrow_mut() = Some((ui.as_weak(), st.clone())));

    /// A callback of the window with the window and the state at hand.
    macro_rules! on {
        ($set:ident, |$ui:ident, $st:ident $(, $a:ident)*| $body:expr) => {{
            let (w, $st) = (ui.as_weak(), st.clone());
            ui.$set(move |$($a),*| {
                if let Some($ui) = w.upgrade() {
                    $body
                }
            });
        }};
    }
    on!(on_go, |ui, st, p| open_dir(&ui, &st, Path::new(p.as_str())));
    on!(on_up, |ui, st| {
        let parent = st.borrow().dir.parent().map(Path::to_path_buf);
        if let Some(p) = parent {
            open_dir(&ui, &st, &p);
        }
    });
    on!(on_row_clicked, |ui, st, i, ctrl, shift| pick(&ui, &st, i, ctrl, shift));
    on!(on_row_activated, |ui, st, i| {
        let e = { let s = st.borrow(); s.shown.get(i.max(0) as usize).map(|i| (s.all[*i].path.clone(), s.all[*i].is_dir)) };
        match e {
            Some((p, true)) => open_dir(&ui, &st, &p),
            Some(_) => accept(&ui, &st, false),
            None => {}
        }
    });
    on!(on_move_cursor, |ui, st, to, shift| {
        let last = st.borrow().shown.len() as i32 - 1;
        if last >= 0 {
            pick(&ui, &st, to.clamp(0, last), false, shift);
        }
    });
    on!(on_mark_all, |ui, st| {
        {
            let mut s = st.borrow_mut();
            if !s.opts.multiple {
                return;
            }
            let files: Vec<usize> = s.shown.iter().copied().filter(|i| s.opts.directory || !s.all[*i].is_dir).collect();
            s.marked = files.into_iter().collect();
        }
        show_marks(&ui, &st);
    });
    on!(on_path_entered, |ui, st, t| go_typed(&ui, &st, &t));
    let of = st.clone();
    ui.on_path_ended(move |t| {
        let s = of.borrow();
        end_path(&t, &s.dir, &home(), &s.drive_c).into()
    });
    on!(on_searched, |ui, st, t| {
        // A way written or pasted where names are looked for.
        if t.starts_with('/') || t.starts_with("~/") || t.starts_with("file://") || t.get(1..3) == Some(":\\") {
            ui.set_query("".into());
            show_rows(&ui, &st);
            ui.invoke_type_path(t);
            return;
        }
        show_rows(&ui, &st);
        // The first find is chosen at once: type, Enter.
        let any = !ui.get_query().trim().is_empty() && !st.borrow().shown.is_empty() && !st.borrow().opts.save;
        if any {
            pick(&ui, &st, 0, false, false);
        }
    });
    on!(on_in_sight, |_ui, st, a, b| want_thumbs(&st, a, b));
    on!(on_sorted, |ui, st, by| {
        let dir = {
            let mut s = st.borrow_mut();
            // The same heading again turns the order; new files and big ones come first.
            s.descending = if s.sort == by { !s.descending } else { by != 0 };
            s.sort = by;
            ui.set_sort(by);
            ui.set_descending(s.descending);
            s.dir.clone()
        };
        open_dir(&ui, &st, &dir);
    });
    on!(on_filter_picked, |ui, st, _n| show_rows(&ui, &st));
    on!(on_toggle_hidden, |ui, st| {
        let dir = {
            let mut s = st.borrow_mut();
            s.hidden = !s.hidden;
            ui.set_hidden_shown(s.hidden);
            s.dir.clone()
        };
        open_dir(&ui, &st, &dir);
    });
    on!(on_make_folder, |ui, st, name| {
        let name = name.trim().to_string();
        let dir = st.borrow().dir.clone();
        if !fsops::valid_name(&name) {
            ui.set_error(tr!("Такое имя использовать нельзя", "This name cannot be used", "Таке ім’я використати не можна").into());
            return;
        }
        match std::fs::create_dir(dir.join(&name)) {
            Ok(()) => open_dir(&ui, &st, &dir.join(&name)),
            Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists => ui.set_error(tr!("Элемент с таким именем уже существует", "An item with this name already exists", "Елемент із такою назвою вже існує").into()),
            Err(e) => ui.set_error(e.to_string().into()),
        }
    });
    on!(on_answer, |ui, st| accept(&ui, &st, false));
    on!(on_replace, |ui, st| accept(&ui, &st, true));
    on!(on_cancel, |ui, _st| {
        let _ = ui.hide();
    });
    open_dir(&ui, &st, &start);
    let w = ui.as_weak();
    slint::Timer::single_shot(std::time::Duration::from_millis(30), move || {
        if let Some(ui) = w.upgrade() {
            ui.invoke_focus_name();
        }
    });
    ui.run()?;
    let s = st.borrow();
    let Some(paths) = &s.result else { std::process::exit(1) };
    for p in paths {
        println!("{}", p.display());
    }
    println!("filter {}", ui.get_filter());
    for (c, row) in s.opts.choices.iter().zip(ui.get_choices().iter()) {
        let value = c.options.get(row.current.max(0) as usize).map_or_else(|| row.on.to_string(), |o| o.0.clone());
        println!("choice {}={value}", c.id);
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn strings(v: &[&str]) -> Vec<String> {
        v.iter().map(|s| s.to_string()).collect()
    }

    #[test]
    fn arguments() {
        let args = ["--multiple", "--filter", "Images", "*.PNG;image/jpeg", "--filter", "All", "*", "--filter-index", "1", "--choice", "ro", "Read only", "true", "0", "--accept", "_Attach"];
        let o = parse(strings(&args).into_iter());
        assert!(o.multiple && o.filter == 1 && o.accept == "_Attach");
        assert_eq!(o.filters[0].1, ["*.png", "image/jpeg"]);
        assert_eq!(o.choices[0].initial, "true");
        assert!(!parse(strings(&["--save", "--multiple"]).into_iter()).multiple);
    }

    #[test]
    fn filters_know_names_and_types() {
        let t = type_globs("# x\n50:image/png:*.png\n50:image/jpeg:*.jpg\n50:image/jpeg:*.JPEG\n50:text/x-c:*.[ch]\n");
        let f = |p: &[&str], n: &str| fits(n, &name_patterns(&strings(p), &t));
        assert!(f(&["*.png"], "A.PNG") && !f(&["*.png"], "a.jpg"));
        assert!(f(&["image/*"], "a.jpeg") && !f(&["image/*"], "a.txt"));
        assert!(f(&["image/jpeg"], "Фото.JPG"));
        assert!(f(&["text/x-c"], "main.c") && !f(&["text/x-c"], "main.o"));
        assert!(f(&["*"], "anything") && f(&[], "anything"));
        assert!(f(&["*.tar.*"], "a.tar.gz") && f(&["image/unheard-of"], "a.uho"));
    }

    #[test]
    fn a_typed_way() {
        let d = tempfile::tempdir().unwrap();
        let (home, c) = (d.path().join("home"), d.path().join("drive_c"));
        for p in ["home/.local/share", "home/.config", "home/Documents", "home/Downloads", "drive_c/Users/alex"] {
            std::fs::create_dir_all(d.path().join(p)).unwrap();
        }
        std::fs::write(home.join("one.txt"), "").unwrap();
        let go = |t: &str| typed_path(t, &home, &home, &c);
        assert_eq!(go(".local"), home.join(".local"));
        assert_eq!(go(" ~/.local/share/ "), home.join(".local/share"));
        assert_eq!(go("~"), home);
        assert_eq!(go("/etc/../usr"), Path::new("/usr"));
        assert_eq!(go("C:\\Users\\alex"), c.join("Users/alex"));
        assert_eq!(go("file:///tmp/a%20b"), Path::new("/tmp/a b"));
        assert_eq!(go("\"/tmp/a b\""), Path::new("/tmp/a b"));
        let end = |t: &str| end_path(t, &home, &home, &c);
        assert_eq!(end("~/.lo"), "~/.local/");
        assert_eq!(end("do"), "Do", "two folders begin so");
        assert_eq!(end("Do"), "Do");
        assert_eq!(end("doc"), "Documents/");
        assert_eq!(end("on"), "one.txt");
        assert_eq!(end("nothing"), "nothing");
        assert_eq!(end("C:\\Us"), "C:\\Users\\");
    }

    /// A way is typed in the window: Tab and Enter reach the program, Esc leaves the field only.
    #[test]
    fn a_way_is_typed_in_the_window() {
        use slint::platform::software_renderer::{MinimalSoftwareWindow, RepaintBufferType, Rgb565Pixel};
        use slint::platform::{Key, Platform, PointerEventButton, WindowAdapter, WindowEvent};
        struct Offscreen(Rc<MinimalSoftwareWindow>);
        impl Platform for Offscreen {
            fn create_window_adapter(&self) -> Result<Rc<dyn WindowAdapter>, slint::PlatformError> {
                Ok(self.0.clone())
            }
        }
        let window = MinimalSoftwareWindow::new(RepaintBufferType::NewBuffer);
        slint::platform::set_platform(Box::new(Offscreen(window.clone()))).unwrap();
        let ui = PickerWindow::new().unwrap();
        ui.global::<Theme>().set_animations(false);
        window.set_size(slint::PhysicalSize::new(960, 640));
        ui.set_heading("Open".into());
        ui.set_ok_label("Open".into());
        ui.set_current("/home/alex/Documents".into());
        let crumb = |t: &str| Crumb { title: t.into(), path: t.into() };
        ui.set_crumbs(ModelRc::new(VecModel::from(vec![crumb("C:"), crumb("Users"), crumb("alex"), crumb("Documents")])));
        ui.show().unwrap();
        window.dispatch_event(WindowEvent::WindowActiveChanged(true));
        let picture = |name: &str| {
            slint::platform::update_timers_and_animations();
            let mut buf = vec![Rgb565Pixel::default(); 960 * 640];
            window.request_redraw();
            window.draw_if_needed(|r| {
                r.render(&mut buf, 960);
            });
            if let Some(d) = std::env::var_os("FAVOR_SHOTS") {
                let rgb: Vec<u8> = buf.iter().flat_map(|p| [(p.0 >> 11 << 3) as u8, (p.0 >> 5 << 2) as u8, (p.0 << 3) as u8]).collect();
                let head = format!("P6 960 640 255\n");
                std::fs::write(Path::new(&d).join(format!("picker-{name}.ppm")), [head.as_bytes(), &rgb].concat()).unwrap();
            }
        };
        let press = |t: SharedString| {
            window.dispatch_event(WindowEvent::KeyPressed { text: t.clone() });
            window.dispatch_event(WindowEvent::KeyReleased { text: t });
        };
        let (went, left) = (Rc::new(RefCell::new(String::new())), Rc::new(RefCell::new(0)));
        ui.on_path_ended(|t| format!("{t}cal/").into());
        ui.on_path_entered({
            let went = went.clone();
            move |t| *went.borrow_mut() = t.to_string()
        });
        ui.on_cancel({
            let left = left.clone();
            move || *left.borrow_mut() += 1
        });
        picture("way");
        ui.invoke_focus_list();
        for c in ["~", "/", ".", "l", "o"] {
            press(c.into());
        }
        assert!(ui.get_typing_path());
        press(Key::Tab.into());
        press("x".into());
        picture("typed");
        press(Key::Return.into());
        assert_eq!(*went.borrow(), "~/.local/x");
        press(Key::Escape.into());
        assert!(!ui.get_typing_path() && *left.borrow() == 0);
        // A click beside the names begins with the open folder.
        let position = slint::LogicalPosition::new(560.0, 32.0);
        window.dispatch_event(WindowEvent::PointerPressed { position, button: PointerEventButton::Left });
        window.dispatch_event(WindowEvent::PointerReleased { position, button: PointerEventButton::Left });
        assert!(ui.get_typing_path());
        press("a".into());
        press(Key::Return.into());
        assert_eq!(*went.borrow(), "/home/alex/Documents/a");
        ui.set_hidden_shown(true);
        picture("clicked");
    }

    #[test]
    fn the_way_to_a_folder() {
        let c = Path::new("/var/lib/favoros/drive_c");
        let names = |p: &Path| crumbs(p, c).into_iter().map(|x| x.0).collect::<Vec<_>>();
        assert_eq!(names(&c.join("Users/alex")), ["C:", "Users", "alex"]);
        assert_eq!(names(c), ["C:"]);
        assert_eq!(names(Path::new("/run/media/usb")), ["/", "run", "media", "usb"]);
        assert_eq!(names(&c.join("a/b/c/d/e/f")), ["C:", "… c", "d", "e", "f"]);
        assert_eq!(names(Path::new("/")), ["/"]);
    }
}
