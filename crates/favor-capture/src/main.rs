//! `favor-capture [picture]`: arrows, text and hiding of secrets on a picture.
//!
//! The shell takes the pictures and may open this window for one of them.

#[path = "../../favor-shelf/src/pick.rs"]
mod pick;
mod long;
mod shots;
mod work;

use favor_capture::{draw, files, ocr, Canvas, History, Op, Style};
use favor_config::{tr, Settings};
use favor_shelf::clip;
use slint::{CloseRequestResponse, ComponentHandle, ModelRc, SharedString, VecModel};
use std::cell::RefCell;
use std::ffi::OsString;
use std::path::{Path, PathBuf};
use std::process::ExitCode;
use std::rc::Rc;
use work::Worker;

slint::include_modules!();

const TONES: [[u8; 3]; 7] = [[229, 56, 59], [247, 127, 0], [252, 202, 40], [46, 160, 87], [37, 111, 236], [20, 22, 28], [255, 255, 255]];

fn main() -> ExitCode {
    let args: Vec<OsString> = std::env::args_os().skip(1).collect();
    let word = |n: usize| args.get(n).and_then(|a| a.to_str());
    if word(0) == Some(clip::HOLD) {
        return if clip::hold(word(1).unwrap_or("text")).is_ok() { ExitCode::SUCCESS } else { ExitCode::FAILURE };
    }
    let settings = Settings::load(&favor_config::favor_root());
    favor_config::i18n::set_lang(&settings.locale.language);
    let done = if word(0) == Some("--screenshots") {
        shots::render(word(1).unwrap_or(".")).map_err(|e| e.to_string())
    } else {
        become_the_person(&args);
        if word(0) == Some("--long") {
            long::window(&settings, &args[1..]).map_err(|e| e.to_string())
        } else {
            window(&settings, args.first().map(|a| full_path(a))).map_err(|e| e.to_string())
        }
    };
    if let Err(e) = done {
        eprintln!("favor-capture: {e}");
        return ExitCode::FAILURE;
    }
    ExitCode::SUCCESS
}

/// Started by the desktop itself (root): the pictures saved must be the person's.
fn become_the_person(args: &[OsString]) {
    use std::os::unix::process::CommandExt;
    // SAFETY: geteuid has no preconditions.
    let root = unsafe { libc::geteuid() } == 0;
    if root && Path::new("/usr/bin/favor-box").exists() {
        if let Ok(me) = std::env::current_exe() {
            let long = args.first().is_some_and(|a| a == "--long");
            let full = args.iter().map(|a| if long { a.clone() } else { full_path(a).into_os_string() });
            let e = std::process::Command::new("/usr/bin/favor-box").args(["as-user", "--"]).arg(me).args(full).exec();
            eprintln!("favor-capture: {e}");
        }
    }
}

fn full_path(arg: &OsString) -> PathBuf {
    let from_uri = arg.to_str().filter(|a| a.starts_with("file://")).and_then(favor_fileops::xbel::file_uri_to_path);
    let p = from_uri.unwrap_or_else(|| PathBuf::from(arg));
    std::path::absolute(&p).unwrap_or(p)
}

#[derive(Default)]
struct Page {
    path: PathBuf,
    history: History,
    worker: Option<Worker>,
    /// The visible part in pixels of the opened picture.
    visible: (u32, u32, u32, u32),
    points: Vec<(f32, f32)>,
    hand_down: bool,
    seed: u64,
}

type Shared = Rc<RefCell<Page>>;

fn window(settings: &Settings, path: Option<PathBuf>) -> Result<(), Box<dyn std::error::Error>> {
    favor_ui::prefer_software_renderer();
    let ui = CaptureWindow::new()?;
    favor_ui::init_app("favor-capture", &settings.locale.language);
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
                let inside = ui.get_picking() || ui.get_asking_close() || ui.get_asking_replace() || !ui.get_found_text().is_empty();
                ui.set_picking(false);
                ui.set_asking_close(false);
                ui.set_asking_replace(false);
                ui.set_found_text("".into());
                ui.invoke_forget_shape();
                inside
            })
        });
    }
    ui.set_tones(tones());
    ui.set_can_read(ocr::program().is_some());
    ui.set_can_share(share_program().is_some());
    let page = Shared::default();
    page.borrow_mut().seed = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map_or(1, |d| d.as_nanos() as u64);
    wire(&ui, &page);
    if let Some(p) = path {
        open(&ui, &page, p);
    }
    ui.show()?;
    // The window is hidden while a screenshot is taken: that is not the end.
    slint::run_event_loop_until_quit()?;
    Ok(())
}

fn tones() -> ModelRc<slint::Color> {
    ModelRc::new(VecModel::from(TONES.map(|[r, g, b]| slint::Color::from_rgb_u8(r, g, b)).to_vec()))
}

fn share_program() -> Option<PathBuf> {
    let beside = std::env::current_exe().ok()?.with_file_name("favor-share");
    [beside, "/usr/bin/favor-share".into()].into_iter().find(|p| p.is_file())
}

fn say(ui: &CaptureWindow, r: Result<String, String>) {
    ui.set_note_bad(r.is_err());
    ui.set_note(r.unwrap_or_else(|e| e).into());
}

thread_local! {
    /// The page of this window, for answers that come from other threads.
    static PAGE: RefCell<Option<Shared>> = const { RefCell::new(None) };
}

fn on_page(f: impl FnOnce(&Shared)) {
    if let Some(p) = PAGE.with(|p| p.borrow().clone()) {
        f(&p);
    }
}

fn open(ui: &CaptureWindow, page: &Shared, path: PathBuf) {
    PAGE.with(|p| *p.borrow_mut() = Some(page.clone()));
    ui.set_busy(true);
    say(ui, Ok(String::new()));
    let weak = ui.as_weak();
    std::thread::spawn(move || {
        let read = files::load(&path).and_then(|img| Canvas::new(&img).ok_or_else(|| tr!("Картинка слишком большая.", "The picture is too large.", "Картинка завелика.")));
        let can_replace = files::format_of(&path).is_some() && files::may_write(&path);
        let _ = weak.clone().upgrade_in_event_loop(move |ui| {
            ui.set_busy(false);
            let canvas = match read {
                Ok(c) => c,
                Err(e) => return say(&ui, Err(e)),
            };
            on_page(|page| {
                let shown = canvas.clone();
                {
                    let mut p = page.borrow_mut();
                    ui.set_file_name(path.file_name().unwrap_or_default().to_string_lossy().as_ref().into());
                    p.path = path;
                    p.history = History::new();
                    p.worker = Some(Worker::start(canvas, move |c, n| {
                        let (buf, visible) = (work::pixels(c), c.visible());
                        let _ = weak.upgrade_in_event_loop(move |ui| on_page(|page| arrived(&ui, page, buf, visible, n)));
                    }));
                }
                ui.set_can_replace(can_replace);
                ui.set_loaded(true);
                arrived(&ui, page, work::pixels(&shown), shown.visible(), 0);
            });
        });
    });
}

/// The picture with the first `n` marks is ready.
fn arrived(ui: &CaptureWindow, page: &Shared, buf: work::Pixels, visible: (u32, u32, u32, u32), n: usize) {
    let mut p = page.borrow_mut();
    if n != p.history.ops().len() {
        return;
    }
    let cropped = p.visible != visible;
    p.visible = visible;
    let writing = ui.get_writing();
    if !p.hand_down && !writing {
        ui.set_drawing(false);
        ui.set_cropping(false);
    }
    drop(p);
    ui.set_picture(slint::Image::from_rgba8_premultiplied(buf));
    ui.set_pic_w(visible.2 as i32);
    ui.set_pic_h(visible.3 as i32);
    if cropped {
        ui.invoke_show_whole();
    }
    widths(ui);
    marks(ui, page);
}

fn marks(ui: &CaptureWindow, page: &Shared) {
    let p = page.borrow();
    ui.set_can_undo(p.history.can_undo());
    ui.set_can_redo(p.history.can_redo());
}

/// Lines look alike on small and on large pictures.
fn widths(ui: &CaptureWindow) {
    let long = ui.get_pic_w().max(ui.get_pic_h()) as f32;
    let k = [0.0026, 0.0046, 0.008][ui.get_thick().clamp(0, 2) as usize];
    let w = (long * k).max(2.0);
    ui.set_line_w(w);
    ui.set_letter_h(draw::letter_size(w));
    ui.set_marker_w(draw::marker_width(w));
}

fn style(ui: &CaptureWindow) -> Style {
    Style { color: TONES[(ui.get_tone().max(0) as usize).min(TONES.len() - 1)], width: ui.get_line_w() }
}

fn push(ui: &CaptureWindow, page: &Shared, op: Op) {
    page.borrow_mut().history.push(op);
    say(ui, Ok(String::new()));
    redraw(ui, page);
}

fn redraw(ui: &CaptureWindow, page: &Shared) {
    {
        let p = page.borrow();
        if let Some(w) = &p.worker {
            w.show(p.history.ops().to_vec());
        }
    }
    marks(ui, page);
}

/// Puts the text being typed into the picture.
fn keep_words(ui: &CaptureWindow, page: &Shared) {
    if !ui.get_writing() {
        return;
    }
    let words = ui.get_words().trim_end().to_string();
    let at = placed(page, ui.get_x0(), ui.get_y0());
    ui.invoke_forget_shape();
    if !words.trim().is_empty() {
        push(ui, page, Op::Text { at, text: words, style: style(ui) });
    }
}

/// From the picture as shown to the one that was opened.
fn placed(page: &Shared, x: f32, y: f32) -> (f32, f32) {
    let v = page.borrow().visible;
    (x + v.0 as f32, y + v.1 as f32)
}

fn area(ui: &CaptureWindow, page: &Shared) -> draw::Area {
    let (x, y) = placed(page, ui.get_x0(), ui.get_y0());
    (x, y, ui.get_x1() - ui.get_x0(), ui.get_y1() - ui.get_y0())
}

fn trace_line(points: &[(f32, f32)]) -> String {
    use std::fmt::Write;
    let mut s = String::new();
    for (i, (x, y)) in points.iter().enumerate() {
        let _ = write!(s, "{}{x:.1} {y:.1} ", if i == 0 { "M" } else { "L" });
    }
    s
}

fn trace_arrow(a: (f32, f32), b: (f32, f32), width: f32) -> String {
    let len = (b.0 - a.0).hypot(b.1 - a.1).max(0.1);
    let (dx, dy) = ((b.0 - a.0) / len, (b.1 - a.1) / len);
    let h = (width * 4.5).min(len);
    let back = (b.0 - dx * h, b.1 - dy * h);
    let side = h * 0.5;
    format!(
        "M{} {} L{} {} M{} {} L{} {} L{} {}",
        a.0, a.1, b.0, b.1,
        back.0 - dy * side, back.1 + dx * side, b.0, b.1,
        back.0 + dy * side, back.1 - dx * side
    )
}

/// Hands the picture with all its marks to `job` in the worker's thread, and `then` gets what
/// came of it with the number of marks it had.
fn with_picture<T: Send + 'static>(
    ui: &CaptureWindow,
    page: &Shared,
    job: impl FnOnce(&Canvas, &Path) -> T + Send + 'static,
    then: impl FnOnce(&CaptureWindow, &Shared, usize, T) + Send + 'static,
) {
    keep_words(ui, page);
    let p = page.borrow();
    let Some(w) = &p.worker else { return };
    ui.set_busy(true);
    let (weak, path, n) = (ui.as_weak(), p.path.clone(), p.history.ops().len());
    w.run(move |c| {
        let r = job(c, &path);
        let _ = weak.upgrade_in_event_loop(move |ui| {
            ui.set_busy(false);
            on_page(|page| then(&ui, page, n, r));
        });
    });
}

fn png(c: &Canvas) -> Result<Vec<u8>, String> {
    files::encode(&c.picture(), image::ImageFormat::Png)
}

fn save_copy(c: &Canvas, path: &Path) -> Result<PathBuf, String> {
    let body = png(c)?;
    let name = files::copy_name(path);
    let beside = path.parent().unwrap_or(Path::new("/"));
    // A memory card may be read-only, a folder may belong to somebody else.
    files::save_new(beside, &name, &body)
        .or_else(|e| {
            let own = files::pictures_dir(&favor_config::user_home());
            if own == beside { Err(e) } else { files::save_new(&own, &name, &body) }
        })
        .map_err(|e| tr!("Не сохранено: {}", "Not saved: {}", "Не збережено: {}", e))
}

fn saved_as(p: &Path) -> String {
    tr!("Сохранено: {}", "Saved: {}", "Збережено: {}", p.display())
}

fn wire(ui: &CaptureWindow, page: &Shared) {
    macro_rules! on {
        ($set:ident, |$ui:ident, $p:ident $(, $a:ident : $t:ty)*| $body:block) => {{
            let (weak, $p) = (ui.as_weak(), page.clone());
            ui.$set(move |$($a: $t),*| {
                let Some($ui) = weak.upgrade() else { return };
                $body
            });
        }};
    }
    on!(on_pressed, |ui, p, x: f32, y: f32| {
        let tool = ui.get_tool();
        if tool == Tool::Text {
            keep_words(&ui, &p);
        }
        p.borrow_mut().hand_down = true;
        p.borrow_mut().points = vec![(x, y)];
        ui.set_x0(x);
        ui.set_y0(y);
        ui.set_x1(x);
        ui.set_y1(y);
        ui.set_trace("".into());
        ui.set_cropping(tool == Tool::Crop);
        ui.set_drawing(tool != Tool::Crop && tool != Tool::Text);
    });
    on!(on_moved, |ui, p, x: f32, y: f32| {
        if !p.borrow().hand_down {
            return;
        }
        let tool = ui.get_tool();
        // Shapes end at the edge of the picture.
        let (cx, cy) = (x.clamp(0.0, ui.get_pic_w() as f32), y.clamp(0.0, ui.get_pic_h() as f32));
        ui.set_x1(cx);
        ui.set_y1(cy);
        match tool {
            Tool::Pen | Tool::Marker => {
                let mut p = p.borrow_mut();
                let near = p.points.last().is_some_and(|l| (l.0 - x).hypot(l.1 - y) < 1.5 / ui.get_zoom().max(0.02));
                if !near {
                    p.points.push((x, y));
                    ui.set_trace(trace_line(&p.points).into());
                }
            }
            Tool::Arrow => ui.set_trace(trace_arrow((ui.get_x0(), ui.get_y0()), (cx, cy), ui.get_line_w()).into()),
            _ => {}
        }
    });
    on!(on_released, |ui, p, x: f32, y: f32| {
        if !std::mem::take(&mut p.borrow_mut().hand_down) {
            return;
        }
        let tool = ui.get_tool();
        if tool == Tool::Text {
            ui.set_x0(x);
            ui.set_y0((y - ui.get_letter_h() * 0.6).max(0.0));
            ui.set_words("".into());
            ui.set_writing(true);
            return;
        }
        let far = (ui.get_x1() - ui.get_x0()).hypot(ui.get_y1() - ui.get_y0()) * ui.get_zoom() > 5.0;
        let style = style(&ui);
        let points = std::mem::take(&mut p.borrow_mut().points);
        let points: Vec<_> = points.into_iter().map(|(x, y)| placed(&p, x, y)).collect();
        match tool {
            Tool::Pen => push(&ui, &p, Op::Pen { points, style }),
            Tool::Marker => push(&ui, &p, Op::Marker { points, style }),
            // A touch without a movement is no shape.
            _ if !far => ui.invoke_forget_shape(),
            Tool::Arrow => {
                let (from, to) = (placed(&p, ui.get_x0(), ui.get_y0()), placed(&p, ui.get_x1(), ui.get_y1()));
                push(&ui, &p, Op::Arrow { from, to, style });
            }
            Tool::Frame => push(&ui, &p, Op::Frame { rect: area(&ui, &p), style }),
            Tool::Hide => {
                let seed = {
                    let mut p = p.borrow_mut();
                    p.seed = p.seed.wrapping_add(0x9E37_79B9_7F4A_7C15);
                    p.seed
                };
                push(&ui, &p, Op::Hide { rect: area(&ui, &p), seed });
            }
            _ => {}
        }
    });
    on!(on_crop_now, |ui, p| {
        let rect = area(&ui, &p);
        push(&ui, &p, Op::Crop { rect });
    });
    on!(on_write_now, |ui, p, _t: SharedString| { keep_words(&ui, &p) });
    on!(on_style_changed, |ui, _p| { widths(&ui) });
    on!(on_undo, |ui, p| {
        ui.invoke_forget_shape();
        if p.borrow_mut().history.undo() {
            redraw(&ui, &p);
        }
    });
    on!(on_redo, |ui, p| {
        ui.invoke_forget_shape();
        if p.borrow_mut().history.redo() {
            redraw(&ui, &p);
        }
    });
    on!(on_save, |ui, p| {
        with_picture(&ui, &p, save_copy, |ui, p, n, r| {
            if r.is_ok() {
                p.borrow_mut().history.saved(n);
            }
            say(ui, r.map(|to| saved_as(&to)));
        });
    });
    on!(on_replace, |ui, p| {
        with_picture(
            &ui,
            &p,
            |c, path| {
                let format = files::format_of(path).ok_or_else(|| tr!("Файл изменился или исчез. Сохраните копию.", "The file has changed or is gone. Save a copy.", "Файл змінився або зник. Збережіть копію."))?;
                let body = files::encode(&c.picture(), format)?;
                files::replace(path, &body).map_err(|e| tr!("Не сохранено: {}", "Not saved: {}", "Не збережено: {}", e))
            },
            |ui, p, n, r| {
                if r.is_ok() {
                    p.borrow_mut().history.saved(n);
                }
                say(ui, r.map(|()| tr!("Файл заменён.", "The file is replaced.", "Файл замінено.")));
            },
        );
    });
    on!(on_copy, |ui, p| {
        with_picture(&ui, &p, |c, _| png(c).and_then(|b| clip::copy("image/png", &b)), |ui, _, _, r| {
            say(ui, r.map(|()| tr!("Картинка скопирована.", "The picture is copied.", "Картинку скопійовано.")));
        });
    });
    on!(on_share, |ui, p| {
        // What has no marks is sent as it is.
        let as_is = !p.borrow().history.can_undo() && !ui.get_writing();
        with_picture(&ui, &p, move |c, path| if as_is { Ok(path.to_path_buf()) } else { save_copy(c, path) }, move |ui, p, n, r| {
            let started = r.and_then(|file| {
                if !as_is {
                    p.borrow_mut().history.saved(n);
                }
                let prog = share_program().unwrap_or_else(|| "favor-share".into());
                let mut child = std::process::Command::new(prog)
                    .arg(&file)
                    .spawn()
                    .map_err(|e| tr!("«Поделиться» не открылось: {}", "Share did not open: {}", "«Поділитися» не відкрилося: {}", e))?;
                std::thread::spawn(move || drop(child.wait()));
                Ok(if as_is { String::new() } else { saved_as(&file) })
            });
            say(ui, started);
        });
    });
    on!(on_read_text, |ui, p| {
        with_picture(&ui, &p, |c, _| png(c).and_then(|b| ocr::read(b, favor_config::i18n::lang())), |ui, _, _, r| match r {
            Ok(text) => {
                ui.set_found_text(text.into());
                say(ui, Ok(String::new()));
            }
            Err(e) => say(ui, Err(e)),
        });
    });
    on!(on_copy_text, |ui, _p| {
        let (weak, text) = (ui.as_weak(), ui.get_found_text().to_string());
        std::thread::spawn(move || {
            let r = clip::copy("text", text.as_bytes());
            let _ = weak.upgrade_in_event_loop(move |ui| say(&ui, r.map(|()| tr!("Текст скопирован.", "The text is copied.", "Текст скопійовано."))));
        });
    });
    on!(on_shoot, |ui, p| {
        PAGE.with(|s| *s.borrow_mut() = Some(p.clone()));
        // The window would be in the way.
        let _ = ui.hide();
        let weak = ui.as_weak();
        std::thread::spawn(move || {
            let taken = favor_config::open_request::screenshot("ask").into_iter().next();
            let _ = weak.upgrade_in_event_loop(move |ui| {
                let _ = ui.show();
                if let Some(shot) = taken {
                    on_page(|p| open(&ui, p, shot.path));
                }
            });
        });
    });
    on!(on_leave, |ui, _p| {
        let _ = ui.hide();
        let _ = slint::quit_event_loop();
    });
    pick::wire_picker!(ui, |_: &CaptureWindow| pick::Want { kinds: files::KINDS, folders: false, here: false }, {
        let page = page.clone();
        move |ui: &CaptureWindow, path: PathBuf| open(ui, &page, path)
    });
    let (weak, page) = (ui.as_weak(), page.clone());
    ui.window().on_close_requested(move || {
        let Some(ui) = weak.upgrade() else { return CloseRequestResponse::HideWindow };
        let typed = ui.get_writing() && !ui.get_words().trim().is_empty();
        if ui.get_loaded() && (typed || page.borrow().history.unsaved()) {
            ui.set_asking_close(true);
            return CloseRequestResponse::KeepWindowShown;
        }
        let _ = slint::quit_event_loop();
        CloseRequestResponse::HideWindow
    });
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn paths_and_lines() {
        assert_eq!(full_path(&"file:///a%20b/c.png".into()), Path::new("/a b/c.png"));
        assert_eq!(full_path(&"/x/й.png".into()), Path::new("/x/й.png"));
        assert_eq!(trace_line(&[(1.0, 2.0), (3.0, 4.5)]), "M1.0 2.0 L3.0 4.5 ");
        assert!(trace_arrow((0.0, 0.0), (0.0, 0.0), 4.0).split_whitespace().all(|n| !n.contains("NaN")));
    }

    #[test]
    fn every_tool_draws_by_hand() {
        shots::without_a_desktop().unwrap();
        let ui = CaptureWindow::new().unwrap();
        ui.set_tones(tones());
        let page = Shared::default();
        wire(&ui, &page);
        ui.set_pic_w(800);
        ui.set_pic_h(600);
        ui.set_loaded(true);
        let drag = || {
            ui.invoke_pressed(100.0, 100.0);
            ui.invoke_moved(200.0, 160.0);
            ui.invoke_moved(700.0, 500.0);
            ui.invoke_released(700.0, 500.0);
        };
        for (n, tool) in [Tool::Pen, Tool::Marker, Tool::Arrow, Tool::Frame, Tool::Hide].into_iter().enumerate() {
            ui.set_tool(tool);
            drag();
            assert_eq!(page.borrow().history.ops().len(), n + 1, "{tool:?}");
        }
        ui.set_tool(Tool::Text);
        drag();
        ui.set_words("Hello".into());
        ui.invoke_write_now("Hello".into());
        ui.set_tool(Tool::Crop);
        drag();
        ui.invoke_crop_now();
        assert_eq!(page.borrow().history.ops().len(), 7);
        for _ in 0..7 {
            ui.invoke_undo();
        }
        ui.invoke_redo();
        assert_eq!(page.borrow().history.ops().len(), 1);
    }
}
