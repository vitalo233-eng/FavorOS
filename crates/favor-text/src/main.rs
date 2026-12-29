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
    /// The file's own encoding (UTF-8 unless it was read as something else); saved back in it.
    encoding: Option<&'static encoding_rs::Encoding>,
    /// The file began with a byte-order mark: it is written back with one.
    bom: bool,
    /// «Save» in the unsaved-changes prompt: the pending action (new, open, close) runs once
    /// the file is written; a cancelled or failed save drops it.
    continue_after_save: bool,
}

/// Text of a file in its own encoding: UTF-8 (with or without BOM), UTF-16 by its BOM, else the
/// Windows code page of the interface language (files from Windows programs).
pub fn decode(bytes: &[u8], lang: &str) -> (String, &'static encoding_rs::Encoding, bool) {
    if let Some((enc, bom_len)) = encoding_rs::Encoding::for_bom(bytes) {
        let (text, _) = enc.decode_without_bom_handling(&bytes[bom_len..]);
        return (text.into_owned(), enc, true);
    }
    if let Ok(t) = std::str::from_utf8(bytes) {
        return (t.to_string(), encoding_rs::UTF_8, false);
    }
    let enc = match lang.split(['_', '-']).next().unwrap_or("") {
        "ru" | "uk" | "be" | "bg" | "sr" | "mk" | "kk" => encoding_rs::WINDOWS_1251,
        "pl" | "cs" | "sk" | "hu" | "ro" | "hr" | "sl" => encoding_rs::WINDOWS_1250,
        "el" => encoding_rs::WINDOWS_1253,
        "tr" | "az" => encoding_rs::WINDOWS_1254,
        "he" => encoding_rs::WINDOWS_1255,
        "ar" | "fa" => encoding_rs::WINDOWS_1256,
        "lt" | "lv" | "et" => encoding_rs::WINDOWS_1257,
        "vi" => encoding_rs::WINDOWS_1258,
        "ja" => encoding_rs::SHIFT_JIS,
        "zh" => encoding_rs::GBK,
        "ko" => encoding_rs::EUC_KR,
        "th" => encoding_rs::WINDOWS_874,
        _ => encoding_rs::WINDOWS_1252,
    };
    let (text, _, _) = enc.decode(bytes);
    (text.into_owned(), enc, false)
}

/// Status-bar name of an encoding («Windows-1251», «UTF-16 LE», «UTF-8 BOM»).
fn encoding_label(enc: &'static encoding_rs::Encoding, bom: bool) -> String {
    let name = match enc.name() {
        "UTF-16LE" => "UTF-16 LE".to_string(),
        "UTF-16BE" => "UTF-16 BE".to_string(),
        "windows-1251" | "windows-1250" | "windows-1252" | "windows-1253" | "windows-1254" | "windows-1255"
        | "windows-1256" | "windows-1257" | "windows-1258" | "windows-874" => {
            let n = enc.name();
            format!("Windows-{}", &n[8..])
        }
        n => n.to_string(),
    };
    if bom && enc == encoding_rs::UTF_8 { format!("{name} BOM") } else { name }
}

/// Bytes to save: the file's own encoding when every character fits, else UTF-8 (`false`).
pub fn encode(text: &str, enc: &'static encoding_rs::Encoding, bom: bool) -> (Vec<u8>, bool) {
    let mut out = Vec::new();
    if enc == encoding_rs::UTF_16LE || enc == encoding_rs::UTF_16BE {
        let le = enc == encoding_rs::UTF_16LE;
        if bom {
            out.extend_from_slice(if le { &[0xFF, 0xFE] } else { &[0xFE, 0xFF] });
        }
        for u in text.encode_utf16() {
            out.extend_from_slice(&if le { u.to_le_bytes() } else { u.to_be_bytes() });
        }
        return (out, true);
    }
    if enc == encoding_rs::UTF_8 {
        if bom {
            out.extend_from_slice(&[0xEF, 0xBB, 0xBF]);
        }
        out.extend_from_slice(text.as_bytes());
        return (out, true);
    }
    let (bytes, _, lossy) = enc.encode(text);
    if lossy {
        (text.as_bytes().to_vec(), false)
    } else {
        (bytes.into_owned(), true)
    }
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
            let lang = favor_config::Settings::load(&favor_config::favor_root()).locale.language;
            let (text, enc, bom) = decode(&bytes, &lang);
            st.encoding = Some(enc);
            st.bom = bom;
            ui.set_encoding_name(encoding_label(enc, bom).into());
            ui.set_text(text.into());
            ui.invoke_to_the_top();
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
    // A file being saved under a new name starts as UTF-8.
    let same = st.path.as_deref() == Some(path);
    let enc = if same { st.encoding.unwrap_or(encoding_rs::UTF_8) } else { encoding_rs::UTF_8 };
    let (bytes, kept) = encode(&text, enc, same && st.bom);
    let r = path.parent().map(std::fs::create_dir_all).unwrap_or(Ok(())).and_then(|_| {
        // Write to a temp file of our own next to it and rename, so a crash never leaves half
        // a file; the file keeps its permissions.
        use std::io::Write as _;
        use std::os::unix::fs::OpenOptionsExt as _;
        let name = path.file_name().unwrap_or_default().to_string_lossy();
        let tmp = path.with_file_name(format!(".{name}.favor-tmp-{}", std::process::id()));
        let _ = std::fs::remove_file(&tmp);
        let mode = std::fs::metadata(path).map(|m| std::os::unix::fs::PermissionsExt::mode(&m.permissions()) & 0o7777).unwrap_or(0o644);
        let mut f = std::fs::OpenOptions::new().write(true).create_new(true).mode(mode).custom_flags(libc::O_NOFOLLOW).open(&tmp)?;
        let done = f.write_all(&bytes).and_then(|_| f.sync_all()).and_then(|_| {
            std::fs::set_permissions(&tmp, std::os::unix::fs::PermissionsExt::from_mode(mode))?;
            // Where a script came from decides whether it asks before it runs.
            if path.exists() {
                favor_fileops::scripts::copy_marks(path, &tmp);
            } else {
                favor_fileops::scripts::mark_own(&tmp);
            }
            std::fs::rename(&tmp, path)
        });
        if done.is_err() {
            let _ = std::fs::remove_file(&tmp);
        }
        done
    });
    match r {
        Ok(()) => {
            if !kept || !same {
                ui.set_encoding_name("UTF-8".into());
                st.encoding = Some(encoding_rs::UTF_8);
                st.bom = false;
            }
            st.path = Some(path.to_path_buf());
            ui.set_modified(false);
            ui.set_file_name(path.file_name().unwrap_or_default().to_string_lossy().as_ref().into());
            ui.set_file_path(display(&sysroot(), path).into());
            ui.set_message(ui.get_t_saved());
            ui.set_message_error(false);
            if std::mem::take(&mut st.continue_after_save) {
                let weak = ui.as_weak();
                slint::Timer::single_shot(std::time::Duration::ZERO, move || {
                    if let Some(ui) = weak.upgrade() {
                        ui.invoke_discard_confirmed();
                    }
                });
            }
        }
        Err(e) => {
            st.continue_after_save = false;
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
            ui.set_encoding_name("UTF-8".into());
            let mut st = st.borrow_mut();
            st.path = None;
            st.encoding = None;
            st.bom = false;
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
            } else if pending == 2 {
                let _ = ui.hide();
                let _ = slint::quit_event_loop();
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
        ui.on_save_and_continue(move || {
            let Some(ui) = weak.upgrade() else { return };
            st.borrow_mut().continue_after_save = true;
            ui.invoke_save();
        });
    }
    {
        let st = st.clone();
        ui.on_picker_cancelled(move || st.borrow_mut().continue_after_save = false);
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
    {
        // Closing the window with unsaved changes asks first (same prompt as New / Open).
        let (weak, st) = (ui.as_weak(), st.clone());
        ui.window().on_close_requested(move || {
            let Some(ui) = weak.upgrade() else { return slint::CloseRequestResponse::HideWindow };
            if ui.get_modified() {
                st.borrow_mut().pending = 2;
                ui.set_confirm_discard(true);
                slint::CloseRequestResponse::KeepWindowShown
            } else {
                slint::CloseRequestResponse::HideWindow
            }
        });
    }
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
    let (w, h) = favor_ui::shot_size(980, 620);
    window.set_size(slint::PhysicalSize::new(w, h));
    if std::env::var_os("FAVOR_TOUCH").is_some() {
        ui.global::<Theme>().set_touch(true);
        ui.global::<Theme>().set_finger(1.0);
    }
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

#[cfg(test)]
mod enc_tests {
    use super::*;

    #[test]
    fn legacy_and_utf16_files_round_trip() {
        let cp1251 = [0xCF, 0xF0, 0xE8, 0xE2, 0xE5, 0xF2]; // «Привет»
        let (t, enc, bom) = decode(&cp1251, "ru");
        assert_eq!(t, "Привет");
        assert_eq!(encode(&t, enc, bom), (cp1251.to_vec(), true));

        let u16 = [0xFF, 0xFE, b'h', 0, b'i', 0];
        let (t, enc, bom) = decode(&u16, "en");
        assert_eq!((t.as_str(), bom), ("hi", true));
        assert_eq!(encode(&t, enc, bom).0, u16.to_vec());

        let (t, enc, _) = decode("ünï".as_bytes(), "ru");
        assert_eq!((t.as_str(), enc), ("ünï", encoding_rs::UTF_8));
        // A character the old code page has no place for: saved as UTF-8, not as «?».
        let (_, enc, _) = decode(&cp1251, "ru");
        assert_eq!(encode("Привет ✓", enc, false), ("Привет ✓".as_bytes().to_vec(), false));
    }
}
