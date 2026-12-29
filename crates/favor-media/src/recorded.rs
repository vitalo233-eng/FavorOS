//! `favor-media --recording FILE [--editor PROGRAM ARGS…]`: the page the desktop opens when a screen
//! recording of touch mode is saved, after `SmallScreenPostRecordingActivity` of Android 17
//! (Copyright The Android Open Source Project, Apache License 2.0).

use std::cell::{Cell, RefCell};
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::rc::Rc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;
use std::time::Duration;

use favor_fileops::fsops;
use favor_sysroot::WinSysroot;
use slint::{ComponentHandle, Rgba8Pixel, SharedPixelBuffer};

use crate::mpv::{self, Mpv};
use crate::{fit_size, RecordedWindow, Theme};

struct Page {
    file: PathBuf,
    editor: Vec<String>,
    sys: WinSysroot,
    mpv: Option<Mpv>,
    /// Where the deleted film lies in the trash.
    trash: Option<PathBuf>,
    /// It played when the finger took the slider.
    played: Cell<Option<bool>>,
    target: Cell<(u32, u32)>,
    buf: RefCell<Vec<u8>>,
}

impl Page {
    fn paused(&self) -> bool {
        self.mpv.as_ref().is_none_or(|m| m.get("pause").as_deref() == Some("yes"))
    }

    fn pause(&self, on: bool) {
        if let Some(m) = &self.mpv {
            m.set("pause", if on { "yes" } else { "no" });
        }
    }

    fn play_or_pause(&self) {
        let Some(m) = &self.mpv else { return };
        if self.paused() && m.get("eof-reached").as_deref() == Some("yes") {
            let _ = m.command(&["seek", "0", "absolute"]);
        }
        self.pause(!self.paused());
    }

    fn seek(&self, to: f32) {
        let Some(m) = &self.mpv else { return };
        if self.played.get().is_none() {
            self.played.set(Some(!self.paused()));
            self.pause(true);
        }
        let _ = m.command(&["seek", &format!("{to:.2}"), "absolute"]);
    }

    fn delete(&mut self) -> std::io::Result<()> {
        self.pause(true);
        self.trash = Some(fsops::to_trash(&self.sys, &self.file)?);
        Ok(())
    }

    fn undo(&mut self) -> std::io::Result<()> {
        let Some(stored) = self.trash.take() else { return Ok(()) };
        if let Some(t) = fsops::trash_list(&self.sys).into_iter().find(|t| t.stored == stored) {
            self.file = fsops::restore(&t)?;
            self.open();
        }
        Ok(())
    }

    fn open(&self) {
        if let Some(m) = &self.mpv {
            let _ = m.command(&["loadfile", &self.file.to_string_lossy()]);
        }
    }
}

fn start(words: &[String]) {
    let Some((program, args)) = words.split_first() else { return };
    let run = Command::new(program).args(args).stdin(Stdio::null()).stdout(Stdio::null()).spawn();
    if let Err(e) = run {
        eprintln!("favor-media: {program}: {e}");
    }
}

fn setup(ui: &RecordedWindow, file: PathBuf, editor: Vec<String>, root: &Path) -> Rc<RefCell<Page>> {
    let weak = ui.as_weak();
    let pending = Arc::new(AtomicBool::new(false));
    let wake = {
        let weak = weak.clone();
        move || {
            if !pending.swap(true, Ordering::AcqRel) {
                let pending = pending.clone();
                let _ = weak.upgrade_in_event_loop(move |ui| {
                    pending.store(false, Ordering::Release);
                    ui.invoke_frame_wanted();
                });
            }
        }
    };
    let mpv = Mpv::new(wake).map_err(|e| ui.set_error(format!("{}: {e}", ui.get_t_cannot_play()).into())).ok();
    let login = std::env::var("USER").unwrap_or_default();
    ui.set_can_edit(!editor.is_empty());
    let page = Rc::new(RefCell::new(Page {
        file,
        editor,
        sys: WinSysroot::new(root, &login),
        mpv,
        trash: None,
        played: Cell::new(None),
        target: Cell::new((420, 600)),
        buf: RefCell::new(Vec::new()),
    }));
    page.borrow().open();

    ui.on_frame_wanted({
        let (weak, page) = (weak.clone(), page.clone());
        move || {
            if let Some(ui) = weak.upgrade() {
                draw(&ui, &page.borrow());
            }
        }
    });
    ui.on_size_changed({
        let (weak, page) = (weak.clone(), page.clone());
        move |w, h| {
            if let Some(ui) = weak.upgrade() {
                let s = ui.window().scale_factor();
                page.borrow().target.set(((w * s) as u32, (h * s) as u32));
            }
        }
    });
    ui.on_seek({
        let page = page.clone();
        move |to| page.borrow().seek(to)
    });
    ui.on_seek_ends({
        let page = page.clone();
        move || {
            let p = page.borrow();
            if let Some(played) = p.played.take() {
                p.pause(!played);
            }
        }
    });
    ui.on_act({
        let page = page.clone();
        move |what| {
            let Some(ui) = weak.upgrade() else { return };
            let film = || page.borrow().file.to_string_lossy().into_owned();
            match what.as_str() {
                "play" => page.borrow().play_or_pause(),
                "pause" => page.borrow().pause(true),
                "mute" => {
                    if let Some(m) = &page.borrow().mpv {
                        let _ = m.command(&["cycle", "mute"]);
                    }
                }
                "new" => {
                    start(&["favor-ctl".into(), "record-panel".into()]);
                    let _ = slint::quit_event_loop();
                }
                "edit" => {
                    page.borrow().pause(true);
                    let mut words = page.borrow().editor.clone();
                    words.push(film());
                    start(&words);
                }
                "share" => {
                    page.borrow().pause(true);
                    start(&["favor-share".into(), film()]);
                }
                "delete" => {
                    let done = page.borrow_mut().delete();
                    match done {
                        Ok(()) => ui.set_deleted(true),
                        Err(e) => ui.set_error(e.to_string().into()),
                    }
                }
                "undo" => {
                    ui.set_deleted(false);
                    let done = page.borrow_mut().undo();
                    if let Err(e) = done {
                        ui.set_error(e.to_string().into());
                    }
                }
                _ => {
                    let _ = slint::quit_event_loop();
                }
            }
            look(&ui, &page.borrow());
        }
    });
    page
}

/// Where the film is.
fn look(ui: &RecordedWindow, p: &Page) {
    let Some(m) = &p.mpv else { return };
    for e in m.events() {
        if let mpv::Event::EndFile { reason: mpv::END_ERROR, error } = e {
            ui.set_error(format!("{}: {error}", ui.get_t_cannot_play()).into());
        }
    }
    let (at, long) = (m.get_f64("time-pos").unwrap_or(0.0), m.get_f64("duration").unwrap_or(0.0));
    ui.set_position(at as f32);
    ui.set_duration(long as f32);
    ui.set_times(format!("{} / {}", mpv::format_time(at), mpv::format_time(long)).into());
    ui.set_playing(!p.paused() && m.get("eof-reached").as_deref() != Some("yes"));
    ui.set_muted(m.get("mute").as_deref() == Some("yes"));
}

fn draw(ui: &RecordedWindow, p: &Page) {
    let Some(m) = p.mpv.as_ref().filter(|m| m.frame_ready()) else { return };
    let size = (m.get_f64("dwidth").unwrap_or(0.0), m.get_f64("dheight").unwrap_or(0.0));
    if size.0 < 1.0 || size.1 < 1.0 {
        return;
    }
    let (w, h) = fit_size(size, p.target.get());
    let mut buf = p.buf.borrow_mut();
    buf.resize((w * h * 4) as usize, 0);
    if !m.render(w, h, &mut buf) {
        return;
    }
    let mut px = SharedPixelBuffer::<Rgba8Pixel>::new(w, h);
    for (d, s) in px.make_mut_bytes().chunks_exact_mut(4).zip(buf.chunks_exact(4)) {
        d.copy_from_slice(&[s[0], s[1], s[2], 255]);
    }
    ui.set_frame(slint::Image::from_rgba8(px));
}

/// `FILE [--editor PROGRAM ARGS…]`
fn words(args: &[String]) -> Option<(PathBuf, Vec<String>)> {
    let (file, rest) = args.split_first()?;
    let editor = rest.strip_prefix(&["--editor".to_string()][..]).unwrap_or_default();
    Some((file.into(), editor.to_vec()))
}

pub fn run(args: &[String]) -> Result<(), Box<dyn std::error::Error>> {
    let (file, editor) = words(args).ok_or("--recording FILE")?;
    let root = favor_config::favor_root();
    let settings = favor_config::Settings::load(&root);
    let ui = RecordedWindow::new()?;
    favor_ui::init_app("favor-media", &settings.locale.language);
    let theme = ui.global::<Theme>();
    theme.set_dark(settings.appearance.dark);
    favor_ui::apply_accessibility!(ui.global::<Theme>(), &settings);
    favor_ui::follow_settings!(ui, Theme);
    let page = setup(&ui, file, editor, &root);
    let timer = slint::Timer::default();
    timer.start(slint::TimerMode::Repeated, Duration::from_millis(100), {
        let weak = ui.as_weak();
        move || {
            if let Some(ui) = weak.upgrade() {
                look(&ui, &page.borrow());
            }
        }
    });
    ui.run()?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn page(dir: &Path) -> Page {
        let file = dir.join("film.mp4");
        std::fs::write(&file, b"film").unwrap();
        Page {
            file,
            editor: Vec::new(),
            sys: WinSysroot::new(dir.join("root"), "alex"),
            mpv: None,
            trash: None,
            played: Cell::new(None),
            target: Cell::new((1, 1)),
            buf: RefCell::default(),
        }
    }

    #[test]
    fn a_deleted_film_comes_back() {
        let dir = tempfile::tempdir().unwrap();
        let mut p = page(dir.path());
        let file = p.file.clone();
        p.delete().unwrap();
        assert!(!file.exists() && p.trash.as_ref().unwrap().exists());
        p.undo().unwrap();
        assert!(p.trash.is_none() && p.file == file);
        assert_eq!(std::fs::read(&file).unwrap(), b"film");
    }

    #[test]
    fn the_editor_comes_with_its_words() {
        let w = |a: &[&str]| words(&a.iter().map(|s| s.to_string()).collect::<Vec<_>>());
        assert_eq!(w(&["/a b.mp4"]), Some(("/a b.mp4".into(), vec![])));
        assert_eq!(w(&["/a.mp4", "--editor", "cut", "-x"]), Some(("/a.mp4".into(), vec!["cut".into(), "-x".into()])));
        assert_eq!(w(&[]), None);
    }
}
