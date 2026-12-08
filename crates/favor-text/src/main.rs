//! FavorOS Text Editor: `favor-text [file]`. Plain UTF-8 text with find/replace, wrap toggle,
//! font size, unsaved-changes guard. Paths may be typed as C:\… (FavorOS drive) or Linux paths.
//! `favor-text --screenshots <dir>` renders a demo off-screen.

use slint::ComponentHandle;
use std::cell::RefCell;
use std::path::{Path, PathBuf};
use std::rc::Rc;
use favor_sysroot::WinSysroot;

slint::include_modules!();

#[derive(Default)]
struct State {
    path: Option<PathBuf>,
    /// What to do after «Discard»: 0 new file, 1 open dialog.
    pending: u8,
    last_match: Option<usize>,
}

fn sysroot() -> WinSysroot {
    let root = favor_config::favor_root();
    let user = favor_config::Settings::load(&root).session.user_name;
    WinSysroot::new(root, user)
}

/// `C:\…` → Linux path via the FavorOS drive; absolute Linux paths stay.
pub fn resolve(sys: &WinSysroot, text: &str) -> Option<PathBuf> {
    let t = text.trim();
    if t.len() >= 2 && t.as_bytes()[1] == b':' {
        return sys.win_to_linux(t).ok();
    }
    t.starts_with('/').then(|| PathBuf::from(t))
}

fn display(sys: &WinSysroot, p: &Path) -> String {
    sys.linux_to_win(p).unwrap_or_else(|| p.to_string_lossy().into_owned())
}

/// Next match of `needle` at or after byte offset `from` (wraps around). Byte offsets.
pub fn find_from(hay: &str, needle: &str, from: usize) -> Option<usize> {
    if needle.is_empty() {
        return None;
    }
    let from = from.min(hay.len());
    let from = (from..=hay.len()).find(|i| hay.is_char_boundary(*i)).unwrap_or(hay.len());
    hay[from..].find(needle).map(|i| i + from).or_else(|| hay.find(needle))
}

fn load(ui: &TextWindow, st: &mut State, path: &Path) {
    match std::fs::read(path) {
        Ok(bytes) => {
            let text = String::from_utf8_lossy(&bytes).into_owned();
            ui.set_text(text.into());
            ui.set_modified(false);
            st.path = Some(path.to_path_buf());
            st.last_match = None;
            ui.set_file_name(path.file_name().unwrap_or_default().to_string_lossy().as_ref().into());
            ui.set_file_path(display(&sysroot(), path).into());
            ui.set_message("".into());
            ui.set_message_error(false);
        }
        Err(e) => {
            ui.set_message(format!("{}: {e}", path.display()).into());
            ui.set_message_error(true);
        }
    }
}

fn write(ui: &TextWindow, st: &mut State, path: &Path) {
    let text = ui.get_text();
    let r = path.parent().map(std::fs::create_dir_all).unwrap_or(Ok(())).and_then(|_| {
        // Write to a temp file and rename, so a crash never leaves half a file.
        let tmp = path.with_extension("favor-tmp");
        std::fs::write(&tmp, text.as_bytes())?;
        std::fs::rename(&tmp, path)
    });
    match r {
        Ok(()) => {
            st.path = Some(path.to_path_buf());
            ui.set_modified(false);
            ui.set_file_name(path.file_name().unwrap_or_default().to_string_lossy().as_ref().into());
            ui.set_file_path(display(&sysroot(), path).into());
            ui.set_message(ui.get_t_saved());
            ui.set_message_error(false);
        }
        Err(e) => {
            ui.set_message(e.to_string().into());
            ui.set_message_error(true);
        }
    }
}

thread_local! {
    static PK: std::cell::RefCell<(PathBuf, Vec<favor_ui::picker::Entry>)> = std::cell::RefCell::new((PathBuf::new(), Vec::new()));
}

/// Fills the file chooser with `dir`.
fn pk_show(ui: &TextWindow, dir: &Path) {
    use slint::{ModelRc, VecModel};
    let entries = favor_ui::picker::list(dir, &[]);
    let model: Vec<PickerEntry> = entries
        .iter()
        .map(|e| PickerEntry { name: e.name.as_str().into(), is_dir: e.is_dir, detail: if e.is_dir { "".into() } else { favor_ui::picker::human(e.size).into() } })
        .collect();
    ui.set_pk_entries(ModelRc::new(VecModel::from(model)));
    ui.set_pk_current(dir.to_string_lossy().as_ref().into());
    ui.set_pk_location(display(&sysroot(), dir).into());
    ui.set_pk_can_up(dir.parent().is_some());
    ui.set_pk_selected(-1);
    let home = default_dir().parent().map(Path::to_path_buf).unwrap_or_default();
    let names = [ui.get_t_home(), ui.get_t_desktop(), ui.get_t_documents(), ui.get_t_downloads(), ui.get_t_pictures(), ui.get_t_music(), ui.get_t_videos()];
    let keys = ["home", "desktop", "documents", "downloads", "pictures", "music", "videos"];
    let places: Vec<PickerPlace> = favor_ui::picker::places(&home)
        .into_iter()
        .map(|(k, p)| {
            let i = keys.iter().position(|x| *x == k).unwrap_or(0);
            let ic = ui.global::<Icons>();
            let icon = [ic.get_home(), ic.get_desktop_folder(), ic.get_documents(), ic.get_downloads(), ic.get_pictures(), ic.get_music(), ic.get_videos()][i].clone();
            PickerPlace { title: names[i].clone(), path: p.to_string_lossy().as_ref().into(), icon }
        })
        .collect();
    ui.set_pk_places(ModelRc::new(VecModel::from(places)));
    PK.with(|s| *s.borrow_mut() = (dir.to_path_buf(), entries));
}

fn default_dir() -> PathBuf {
    let sys = sysroot();
    let root = favor_config::favor_root();
    let user = favor_config::Settings::load(&root).session.user_name;
    sys.drive_c().join("Users").join(user).join("Documents")
}

fn wire(ui: &TextWindow, st: Rc<RefCell<State>>) {
    ui.on_lines_count(|t| (t.matches('\n').count() + 1) as i32);
    {
        let (weak, st) = (ui.as_weak(), st.clone());
        ui.on_new_file(move || {
            let Some(ui) = weak.upgrade() else { return };
            if ui.get_modified() {
                st.borrow_mut().pending = 0;
                ui.set_confirm_discard(true);
                return;
            }
            ui.set_text("".into());
            ui.set_modified(false);
            ui.set_file_name("".into());
            ui.set_file_path("".into());
            st.borrow_mut().path = None;
        });
    }
    {
        let (weak, st) = (ui.as_weak(), st.clone());
        ui.on_open_file(move || {
            let Some(ui) = weak.upgrade() else { return };
            if ui.get_modified() {
                st.borrow_mut().pending = 1;
                ui.set_confirm_discard(true);
                return;
            }
            let dir = st.borrow().path.as_ref().and_then(|p| p.parent().map(Path::to_path_buf)).unwrap_or_else(default_dir);
            ui.set_path_text("".into());
            ui.set_asking_open(true);
            pk_show(&ui, &dir);
        });
    }
    {
        let (weak, st) = (ui.as_weak(), st.clone());
        ui.on_discard_confirmed(move || {
            let Some(ui) = weak.upgrade() else { return };
            ui.set_modified(false);
            let pending = st.borrow().pending;
            if pending == 0 {
                ui.invoke_new_file();
            } else {
                ui.invoke_open_file();
            }
        });
    }
    {
        let (weak, st) = (ui.as_weak(), st.clone());
        ui.on_open_path(move |t| {
            let Some(ui) = weak.upgrade() else { return };
            match resolve(&sysroot(), &t) {
                Some(p) if p.is_file() => {
                    ui.set_asking_open(false);
                    load(&ui, &mut st.borrow_mut(), &p);
                }
                _ => {
                    ui.set_message(format!("{}: {t}", ui.get_t_not_found()).into());
                    ui.set_message_error(true);
                }
            }
        });
    }
    {
        let (weak, st) = (ui.as_weak(), st.clone());
        ui.on_save(move || {
            let Some(ui) = weak.upgrade() else { return };
            let path = st.borrow().path.clone();
            match path {
                Some(p) => write(&ui, &mut st.borrow_mut(), &p),
                None => ui.invoke_ask_save_as(),
            }
        });
    }
    {
        let (weak, st) = (ui.as_weak(), st.clone());
        ui.on_save_as(move |t| {
            let Some(ui) = weak.upgrade() else { return };
            match resolve(&sysroot(), &t).filter(|p| p.file_name().is_some() && !t.ends_with(['\\', '/'])) {
                Some(p) => {
                    ui.set_asking_path(false);
                    write(&ui, &mut st.borrow_mut(), &p);
                }
                None => {
                    ui.set_message(format!("{}: {t}", ui.get_t_not_found()).into());
                    ui.set_message_error(true);
                }
            }
        });
    }
    {
        let (weak, st) = (ui.as_weak(), st.clone());
        ui.on_ask_save_as(move || {
            let Some(ui) = weak.upgrade() else { return };
            let cur = st.borrow().path.clone();
            let dir = cur.as_ref().and_then(|p| p.parent().map(Path::to_path_buf)).filter(|d| d.is_dir()).unwrap_or_else(default_dir);
            let name = cur.and_then(|p| p.file_name().map(|n| n.to_string_lossy().into_owned())).unwrap_or_else(|| format!("{}.txt", ui.get_t_untitled()));
            ui.set_path_text(name.into());
            ui.set_asking_path(true);
            pk_show(&ui, &dir);
        });
    }
    {
        let weak = ui.as_weak();
        ui.on_pk_go(move |p| {
            if let Some(ui) = weak.upgrade() {
                pk_show(&ui, Path::new(p.as_str()));
            }
        });
    }
    {
        let weak = ui.as_weak();
        ui.on_pk_up(move || {
            let Some(ui) = weak.upgrade() else { return };
            if let Some(parent) = PK.with(|s| s.borrow().0.parent().map(Path::to_path_buf)) {
                pk_show(&ui, &parent);
            }
        });
    }
    {
        let (weak, st) = (ui.as_weak(), st.clone());
        ui.on_pk_open(move |i| {
            let Some(ui) = weak.upgrade() else { return };
            let Some(e) = PK.with(|s| s.borrow().1.get(i.max(0) as usize).cloned()) else { return };
            if e.is_dir {
                pk_show(&ui, &e.path);
            } else if ui.get_asking_open() {
                ui.set_asking_open(false);
                load(&ui, &mut st.borrow_mut(), &e.path);
            } else {
                ui.set_path_text(e.name.as_str().into());
                ui.invoke_pk_accept();
            }
        });
    }
    {
        let (weak, st) = (ui.as_weak(), st.clone());
        ui.on_pk_accept(move || {
            let Some(ui) = weak.upgrade() else { return };
            let (dir, sel) = PK.with(|s| {
                let s = s.borrow();
                (s.0.clone(), s.1.get(ui.get_pk_selected().max(0) as usize).cloned())
            });
            if ui.get_asking_open() {
                if let Some(e) = sel.filter(|_| ui.get_pk_selected() >= 0) {
                    ui.invoke_pk_open(ui.get_pk_selected());
                    let _ = e;
                }
                return;
            }
            let name = ui.get_path_text().trim().to_string();
            if name.is_empty() || name.contains('/') {
                return;
            }
            ui.set_asking_path(false);
            write(&ui, &mut st.borrow_mut(), &dir.join(name));
        });
    }
    {
        let (weak, st) = (ui.as_weak(), st.clone());
        ui.on_find_next(move || {
            let Some(ui) = weak.upgrade() else { return };
            let text = ui.get_text();
            let needle = ui.get_find_text();
            let from = st.borrow().last_match.map(|m| m + 1).unwrap_or(0);
            match find_from(&text, &needle, from) {
                Some(i) => {
                    st.borrow_mut().last_match = Some(i);
                    ui.invoke_select_range(i as i32, (i + needle.len()) as i32);
                    ui.set_find_status("".into());
                }
                None => ui.set_find_status(ui.get_t_not_found()),
            }
        });
    }
    {
        let (weak, st) = (ui.as_weak(), st.clone());
        ui.on_replace_one(move || {
            let Some(ui) = weak.upgrade() else { return };
            let text = ui.get_text().to_string();
            let needle = ui.get_find_text().to_string();
            let at = st.borrow().last_match.filter(|i| text.get(*i..*i + needle.len()) == Some(needle.as_str()));
            if let Some(i) = at {
                let new = format!("{}{}{}", &text[..i], ui.get_replace_text(), &text[i + needle.len()..]);
                ui.set_text(new.into());
                ui.set_modified(true);
                st.borrow_mut().last_match = Some(i + ui.get_replace_text().len().saturating_sub(1));
            }
            ui.invoke_find_next();
        });
    }
    {
        let weak = ui.as_weak();
        ui.on_replace_all(move || {
            let Some(ui) = weak.upgrade() else { return };
            let needle = ui.get_find_text().to_string();
            if needle.is_empty() {
                return;
            }
            let text = ui.get_text().to_string();
            let n = text.matches(&needle).count();
            if n > 0 {
                ui.set_text(text.replace(&needle, &ui.get_replace_text()).into());
                ui.set_modified(true);
            }
            ui.set_find_status(ui.get_t_replaced().replace("{}", &n.to_string()).into());
        });
    }
}

fn main() -> Result<(), Box<dyn std::error::Error>> {
    favor_ui::prefer_software_renderer();
    let args: Vec<String> = std::env::args().collect();
    if let Some(i) = args.iter().position(|a| a == "--screenshots") {
        return shots(Path::new(args.get(i + 1).map(String::as_str).unwrap_or(".")));
    }
    let root = favor_config::favor_root();
    let settings = favor_config::Settings::load(&root);
    let ui = TextWindow::new()?;
    favor_ui::init_app("favor-text", &settings.locale.language);
    ui.set_dark(settings.appearance.dark);
    favor_ui::apply_accessibility!(ui.global::<Theme>(), &settings);
    favor_ui::follow_settings!(ui, Theme);
    ui.set_accent_color(favor_ui::accent_color(settings.appearance.accent));
    let st = Rc::new(RefCell::new(State::default()));
    wire(&ui, st.clone());
    if let Some(p) = args.get(1) {
        let path = resolve(&sysroot(), p).unwrap_or_else(|| PathBuf::from(p));
        if path.exists() {
            load(&ui, &mut st.borrow_mut(), &path);
        } else {
            st.borrow_mut().path = Some(path.clone());
            ui.set_file_name(path.file_name().unwrap_or_default().to_string_lossy().as_ref().into());
        }
    }
    ui.run()?;
    Ok(())
}

fn shots(dir: &Path) -> Result<(), Box<dyn std::error::Error>> {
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
    favor_ui::apply_language("ru");
    let ui = TextWindow::new()?;
    ui.global::<Theme>().set_animations(false);
    let st = Rc::new(RefCell::new(State::default()));
    wire(&ui, st);
    ui.set_text("# План FavorOS\n\nНовая оболочка на GPU:\n- панель, док, обзор окон\n- центр управления и уведомления\n- экран блокировки\n\nПриложения: Параметры, Проводник, Магазин, Диспетчер задач, Брандмауэр.\n".into());
    ui.set_file_name("План FavorOS.md".into());
    ui.set_modified(true);
    ui.set_finding(true);
    ui.set_find_text("панель".into());
    let (w, h) = (980u32, 620u32);
    window.set_size(slint::PhysicalSize::new(w, h));
    ui.show()?;
    ui.invoke_find_next();
    slint::platform::update_timers_and_animations();
    let mut buf = vec![PremultipliedRgbaColor::default(); (w * h) as usize];
    window.request_redraw();
    window.draw_if_needed(|r| {
        r.render(&mut buf, w as usize);
    });
    let mut out = image::RgbaImage::new(w, h);
    for (px, c) in out.pixels_mut().zip(buf.iter()) {
        *px = image::Rgba([c.red, c.green, c.blue, 255]);
    }
    out.save(dir.join("text.png"))?;
    ui.set_finding(false);
    ui.invoke_ask_save_as();
    slint::platform::update_timers_and_animations();
    let mut buf = vec![PremultipliedRgbaColor::default(); (w * h) as usize];
    window.request_redraw();
    window.draw_if_needed(|r| {
        r.render(&mut buf, w as usize);
    });
    let mut out = image::RgbaImage::new(w, h);
    for (px, c) in out.pixels_mut().zip(buf.iter()) {
        *px = image::Rgba([c.red, c.green, c.blue, 255]);
    }
    out.save(dir.join("text-save.png"))?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn find_wraps_and_respects_boundaries() {
        let s = "ааа bb ааа";
        assert_eq!(find_from(s, "ааа", 0), Some(0));
        assert_eq!(find_from(s, "ааа", 1), Some(10));
        assert_eq!(find_from(s, "ааа", 11), Some(0));
        assert_eq!(find_from(s, "zz", 0), None);
        assert_eq!(find_from(s, "", 0), None);
    }

    #[test]
    fn paths() {
        let d = std::env::temp_dir().join(format!("favor-text-{}", std::process::id()));
        let sys = WinSysroot::new(&d, "Alex");
        std::fs::create_dir_all(sys.drive_c().join("Users/Alex")).unwrap();
        assert_eq!(resolve(&sys, "C:\\Users\\Alex\\a.txt"), Some(sys.drive_c().join("Users/Alex/a.txt")));
        assert_eq!(resolve(&sys, "/etc/hosts"), Some(PathBuf::from("/etc/hosts")));
        assert_eq!(resolve(&sys, "relative"), None);
        let _ = std::fs::remove_dir_all(&d);
    }
}
