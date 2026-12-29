//! FavorOS Media: video and music player on top of libmpv (software render API → Slint image).
//!
//! `favor-media [FILE]`. Plays the folder as a playlist (next/previous), remembers recent files,
//! keyboard: Space pause, ←/→ seek, ↑/↓ volume, F fullscreen, M mute.

mod mpv;
mod recorded;

use std::cell::RefCell;
use std::path::{Path, PathBuf};
use std::rc::Rc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;
use std::time::{Duration, Instant};

use slint::{ComponentHandle, Model, ModelRc, Rgba8Pixel, SharedPixelBuffer, SharedString, VecModel};

slint::include_modules!();

pub const MEDIA_EXTS: &[&str] = &[
    "mp4", "mkv", "webm", "avi", "mov", "m4v", "mpg", "mpeg", "ts", "wmv", "flv", "3gp", "ogv", "mp3", "flac", "ogg", "oga",
    "opus", "wav", "m4a", "aac", "wma", "alac", "aiff", "ape", "mka",
];

pub fn is_media(p: &Path) -> bool {
    p.extension().and_then(|e| e.to_str()).is_some_and(|e| MEDIA_EXTS.contains(&e.to_ascii_lowercase().as_str()))
}

/// Media files next to `file`, sorted by name (the implicit playlist).
pub fn folder_playlist(file: &Path) -> Vec<PathBuf> {
    let Some(dir) = file.parent() else { return vec![file.to_path_buf()] };
    let mut v: Vec<PathBuf> = std::fs::read_dir(dir)
        .into_iter()
        .flatten()
        .flatten()
        .map(|e| e.path())
        .filter(|p| p.is_file() && is_media(p))
        .collect();
    v.sort_by_key(|p| p.file_name().map(|n| n.to_string_lossy().to_lowercase()));
    if !v.iter().any(|p| p == file) {
        v.insert(0, file.to_path_buf());
    }
    v
}

fn recent_path() -> Option<PathBuf> {
    std::env::var_os("HOME").map(|h| PathBuf::from(h).join(".local/state/favor/media-recent"))
}

fn load_recent() -> Vec<PathBuf> {
    recent_path()
        .and_then(|p| std::fs::read_to_string(p).ok())
        .map(|t| t.lines().map(PathBuf::from).filter(|p| p.exists()).collect())
        .unwrap_or_default()
}

fn remember(p: &Path) {
    let mut r = load_recent();
    r.retain(|x| x != p);
    r.insert(0, p.to_path_buf());
    r.truncate(6);
    if let Some(f) = recent_path() {
        if let Some(d) = f.parent() {
            let _ = std::fs::create_dir_all(d);
        }
        let body: String = r.iter().map(|p| format!("{}\n", p.display())).collect();
        let _ = std::fs::write(f, body);
    }
}

struct State {
    mpv: Option<mpv::Mpv>,
    playlist: Vec<PathBuf>,
    index: usize,
    buf: Vec<u8>,
    /// Render size in physical pixels.
    target: (u32, u32),
    last_activity: Instant,
    recent: Vec<PathBuf>,
    pk: (PathBuf, Vec<favor_ui::picker::Entry>),
}

impl State {
    fn current(&self) -> Option<&PathBuf> {
        self.playlist.get(self.index)
    }
}

fn title_of(p: &Path) -> String {
    p.file_stem().map(|s| s.to_string_lossy().into_owned()).unwrap_or_default()
}

fn load(ui: &MediaWindow, st: &mut State, file: PathBuf, rebuild_playlist: bool) {
    if rebuild_playlist {
        st.playlist = folder_playlist(&file);
        // Compare canonical paths: the folder listing and the argument may spell it differently.
        let canon = |p: &Path| std::fs::canonicalize(p).unwrap_or_else(|_| p.to_path_buf());
        let want = canon(&file);
        st.index = match st.playlist.iter().position(|p| canon(p) == want) {
            Some(i) => i,
            None => {
                st.playlist.insert(0, file.clone());
                0
            }
        };
    }
    let Some(m) = st.mpv.as_ref() else { return };
    ui.set_error(SharedString::new());
    if let Err(e) = m.command(&["loadfile", &file.to_string_lossy()]) {
        ui.set_error(e.into());
        return;
    }
    m.set("pause", "no");
    ui.set_track_title(title_of(&file).into());
    ui.set_artist(SharedString::new());
    ui.set_has_prev(st.index > 0);
    ui.set_has_next(st.index + 1 < st.playlist.len());
    remember(&file);
    st.recent = load_recent();
}

/// Picks a render size: the video's aspect fitted into the window (physical pixels, ≤ 4K).
pub fn fit_size(video: (f64, f64), area: (u32, u32)) -> (u32, u32) {
    let (vw, vh) = (video.0.max(1.0), video.1.max(1.0));
    let (aw, ah) = (area.0.clamp(16, 3840) as f64, area.1.clamp(16, 2160) as f64);
    let s = (aw / vw).min(ah / vh);
    let w = ((vw * s).round() as u32).max(2) & !1;
    let h = ((vh * s).round() as u32).max(2) & !1;
    (w, h)
}

fn draw_frame(ui: &MediaWindow, st: &mut State) {
    let Some(m) = st.mpv.as_ref() else { return };
    if !m.frame_ready() {
        return;
    }
    let (vw, vh) = (m.get_f64("dwidth").unwrap_or(0.0), m.get_f64("dheight").unwrap_or(0.0));
    if vw < 1.0 || vh < 1.0 {
        return;
    }
    let (w, h) = fit_size((vw, vh), st.target);
    st.buf.resize((w * h * 4) as usize, 0);
    if !m.render(w, h, &mut st.buf) {
        return;
    }
    let mut px = SharedPixelBuffer::<Rgba8Pixel>::new(w, h);
    for (d, s) in px.make_mut_bytes().chunks_exact_mut(4).zip(st.buf.chunks_exact(4)) {
        d.copy_from_slice(&[s[0], s[1], s[2], 255]);
    }
    ui.set_frame(slint::Image::from_rgba8(px));
}

fn pk_show(ui: &MediaWindow, st: &mut State, dir: &Path) {
    let entries: Vec<_> = favor_ui::picker::list(dir, MEDIA_EXTS);
    let model: Vec<PickerEntry> = entries
        .iter()
        .map(|e| PickerEntry {
            name: e.name.as_str().into(),
            is_dir: e.is_dir,
            detail: if e.is_dir { SharedString::new() } else { favor_ui::picker::human(e.size).into() },
        })
        .collect();
    ui.set_pk_entries(ModelRc::new(VecModel::from(model)));
    ui.set_pk_current(dir.to_string_lossy().as_ref().into());
    ui.set_pk_can_up(dir.parent().is_some());
    ui.set_pk_selected(-1);
    st.pk = (dir.to_path_buf(), entries);
}

fn home() -> PathBuf {
    std::env::var_os("HOME").map(PathBuf::from).unwrap_or_else(|| PathBuf::from("/"))
}

fn main() -> Result<(), Box<dyn std::error::Error>> {
    favor_ui::prefer_software_renderer();
    let args: Vec<String> = std::env::args().skip(1).collect();
    if args.first().is_some_and(|a| a == "--recording") {
        return recorded::run(&args[1..]);
    }
    let settings = favor_config::Settings::load(&favor_config::favor_root());
    let ui = MediaWindow::new()?;
    favor_ui::init_app("favor-media", &settings.locale.language);
    let theme = ui.global::<Theme>();
    theme.set_dark(true);
    theme.set_accent(favor_ui::accent_color(settings.appearance.accent));
    theme.set_animations(settings.appearance.animations);
    favor_ui::apply_accessibility!(ui.global::<Theme>(), &settings);

    // mpv signals new frames from its own thread: wake the UI loop once per frame.
    let pending = Arc::new(AtomicBool::new(false));
    let weak = ui.as_weak();
    let wake = {
        let pending = pending.clone();
        let weak = weak.clone();
        move || {
            if !pending.swap(true, Ordering::AcqRel) {
                let (pending, weak) = (pending.clone(), weak.clone());
                let _ = slint::invoke_from_event_loop(move || {
                    pending.store(false, Ordering::Release);
                    if let Some(ui) = weak.upgrade() {
                        ui.invoke_activity_frame();
                    }
                });
            }
        }
    };
    let (mpv, err) = match mpv::Mpv::new(wake) {
        Ok(m) => (Some(m), None),
        Err(e) => (None, Some(e)),
    };
    let st = Rc::new(RefCell::new(State {
        mpv,
        playlist: Vec::new(),
        index: 0,
        buf: Vec::new(),
        target: (1100, 680),
        last_activity: Instant::now(),
        recent: load_recent(),
        pk: (PathBuf::new(), Vec::new()),
    }));
    if let Some(e) = err {
        ui.set_error(format!("{}: {e}", ui.get_t_cannot_start()).into());
    }
    let push_recent = |ui: &MediaWindow, st: &State| {
        let names: Vec<SharedString> = st.recent.iter().map(|p| p.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default().into()).collect();
        ui.set_recent(ModelRc::new(VecModel::from(names)));
    };
    push_recent(&ui, &st.borrow());

    {
        let (weak, st) = (weak.clone(), st.clone());
        ui.on_activity_frame(move || {
            if let Some(ui) = weak.upgrade() {
                draw_frame(&ui, &mut st.borrow_mut());
            }
        });
    }
    {
        let (weak, st) = (weak.clone(), st.clone());
        ui.on_size_changed(move |w, h| {
            if let Some(ui) = weak.upgrade() {
                let s = ui.window().scale_factor();
                st.borrow_mut().target = ((w * s) as u32, (h * s) as u32);
            }
        });
    }
    {
        let st = st.clone();
        ui.on_toggle_pause(move || {
            if let Some(m) = st.borrow().mpv.as_ref() {
                let _ = m.command(&["cycle", "pause"]);
            }
        });
    }
    {
        let st = st.clone();
        ui.on_seek_to(move |t| {
            if let Some(m) = st.borrow().mpv.as_ref() {
                let _ = m.command(&["seek", &format!("{t:.2}"), "absolute"]);
            }
        });
    }
    {
        let st = st.clone();
        ui.on_seek_by(move |d| {
            if let Some(m) = st.borrow().mpv.as_ref() {
                let _ = m.command(&["seek", &format!("{d:.2}"), "relative"]);
            }
        });
    }
    {
        let (weak, st) = (weak.clone(), st.clone());
        ui.on_set_volume(move |v| {
            if let (Some(ui), Some(m)) = (weak.upgrade(), st.borrow().mpv.as_ref()) {
                m.set("volume", &format!("{v:.0}"));
                m.set("mute", "no");
                ui.set_volume(v);
                ui.set_muted(false);
            }
        });
    }
    {
        let st = st.clone();
        ui.on_toggle_mute(move || {
            if let Some(m) = st.borrow().mpv.as_ref() {
                let _ = m.command(&["cycle", "mute"]);
            }
        });
    }
    {
        let weak = weak.clone();
        ui.on_toggle_fullscreen(move || {
            if let Some(ui) = weak.upgrade() {
                let fs = !ui.window().is_fullscreen();
                ui.window().set_fullscreen(fs);
                ui.set_fullscreen(fs);
            }
        });
    }
    let step = {
        let (weak, st) = (weak.clone(), st.clone());
        move |delta: i32| {
            let Some(ui) = weak.upgrade() else { return };
            let mut s = st.borrow_mut();
            let next = s.index as i32 + delta;
            if next < 0 || next as usize >= s.playlist.len() {
                return;
            }
            s.index = next as usize;
            let f = s.playlist[s.index].clone();
            load(&ui, &mut s, f, false);
        }
    };
    {
        let step = step.clone();
        ui.on_next(move || step(1));
    }
    {
        let step = step.clone();
        ui.on_prev(move || step(-1));
    }
    {
        let (weak, st) = (weak.clone(), st.clone());
        ui.on_open_recent(move |i| {
            let Some(ui) = weak.upgrade() else { return };
            let mut s = st.borrow_mut();
            if let Some(f) = s.recent.get(i as usize).cloned() {
                load(&ui, &mut s, f, true);
            }
        });
    }
    {
        let (weak, st) = (weak.clone(), st.clone());
        ui.on_open_file(move || {
            let Some(ui) = weak.upgrade() else { return };
            let ic = ui.global::<Icons>();
            let places: Vec<PickerPlace> = favor_ui::picker::places(&home())
                .into_iter()
                .map(|(k, p)| {
                    let icon = match k {
                        "music" => ic.get_music(),
                        "videos" => ic.get_videos(),
                        "downloads" => ic.get_downloads(),
                        "desktop" => ic.get_desktop_folder(),
                        "documents" => ic.get_documents(),
                        "pictures" => ic.get_pictures(),
                        _ => ic.get_home(),
                    };
                    let title = if k == "home" { "~".to_string() } else { p.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default() };
                    PickerPlace { title: title.into(), path: p.to_string_lossy().as_ref().into(), icon }
                })
                .collect();
            ui.set_pk_places(ModelRc::new(VecModel::from(places)));
            let mut s = st.borrow_mut();
            let start = s.current().and_then(|p| p.parent().map(Path::to_path_buf)).unwrap_or_else(|| {
                let v = home().join("Videos");
                if v.is_dir() { v } else { home() }
            });
            pk_show(&ui, &mut s, &start);
            ui.set_picking(true);
        });
    }
    {
        let (weak, st) = (weak.clone(), st.clone());
        ui.on_pk_go(move |p| {
            if let Some(ui) = weak.upgrade() {
                pk_show(&ui, &mut st.borrow_mut(), Path::new(p.as_str()));
            }
        });
    }
    {
        let (weak, st) = (weak.clone(), st.clone());
        ui.on_pk_up(move || {
            let Some(ui) = weak.upgrade() else { return };
            let mut s = st.borrow_mut();
            if let Some(p) = s.pk.0.parent().map(Path::to_path_buf) {
                pk_show(&ui, &mut s, &p);
            }
        });
    }
    let pick = {
        let (weak, st) = (weak.clone(), st.clone());
        move |i: i32| {
            let Some(ui) = weak.upgrade() else { return };
            let mut s = st.borrow_mut();
            let Some(e) = s.pk.1.get(i.max(0) as usize).cloned() else { return };
            if e.is_dir {
                pk_show(&ui, &mut s, &e.path);
            } else {
                ui.set_picking(false);
                load(&ui, &mut s, e.path, true);
            }
        }
    };
    {
        let pick = pick.clone();
        ui.on_pk_open(move |i| pick(i));
    }
    {
        let weak = weak.clone();
        ui.on_pk_accept(move || {
            if let Some(ui) = weak.upgrade() {
                let i = ui.get_pk_selected();
                if i >= 0 {
                    pick(i);
                }
            }
        });
    }
    {
        let (weak, st) = (weak.clone(), st.clone());
        ui.on_activity(move || {
            st.borrow_mut().last_activity = Instant::now();
            if let Some(ui) = weak.upgrade() {
                if !ui.get_controls_visible() {
                    ui.set_controls_visible(true);
                }
            }
        });
    }

    // Status poll: position, pause, events, auto-hiding controls, playlist advance.
    let timer = slint::Timer::default();
    {
        let (weak, st) = (weak.clone(), st.clone());
        timer.start(slint::TimerMode::Repeated, Duration::from_millis(200), move || {
            let Some(ui) = weak.upgrade() else { return };
            let mut s = st.borrow_mut();
            let Some(m) = s.mpv.as_ref() else { return };
            let mut advance = false;
            for ev in m.events() {
                match ev {
                    mpv::Event::FileLoaded => {
                        ui.set_loaded(true);
                        let vid = m.get("vid").is_some_and(|v| v != "no");
                        let album_art = m.get("current-tracks/video/albumart").is_some_and(|v| v == "yes");
                        ui.set_has_video(vid && !album_art);
                        if let Some(t) = m.get("metadata/by-key/title").filter(|t| !t.is_empty()) {
                            ui.set_track_title(t.into());
                        }
                        ui.set_artist(m.get("metadata/by-key/artist").unwrap_or_default().into());
                    }
                    mpv::Event::EndFile { reason, error } => {
                        if reason == mpv::END_ERROR {
                            ui.set_error(format!("{}: {}", ui.get_t_cannot_play(), error).into());
                        }
                    }
                    _ => {}
                }
            }
            let pos = m.get_f64("time-pos").unwrap_or(0.0);
            let dur = m.get_f64("duration").unwrap_or(0.0);
            let paused = m.get("pause").as_deref() == Some("yes");
            let eof = m.get("eof-reached").as_deref() == Some("yes");
            ui.set_position(pos as f32);
            ui.set_duration(dur as f32);
            ui.set_position_text(mpv::format_time(pos).into());
            ui.set_duration_text(mpv::format_time(dur).into());
            ui.set_paused(paused);
            ui.set_muted(m.get("mute").as_deref() == Some("yes"));
            if eof && s.index + 1 < s.playlist.len() {
                advance = true;
            }
            if ui.get_controls_visible() && !paused && s.last_activity.elapsed() > Duration::from_millis(2600) {
                ui.set_controls_visible(false);
            }
            if advance {
                s.index += 1;
                let f = s.playlist[s.index].clone();
                load(&ui, &mut s, f, false);
            }
            if ui.get_recent().row_count() != s.recent.len() {
                push_recent(&ui, &s);
            }
        });
    }

    if let Some(f) = std::env::args().skip(1).find(|a| !a.starts_with("--")).map(PathBuf::from) {
        load(&ui, &mut st.borrow_mut(), f, true);
    }
    ui.run()?;
    // Stop audio before the window goes away.
    st.borrow_mut().mpv = None;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn playlist_and_sizes() {
        let d = tempfile::tempdir().unwrap();
        for n in ["b.mp3", "A.mkv", "notes.txt", "c.flac"] {
            std::fs::write(d.path().join(n), "x").unwrap();
        }
        let pl = folder_playlist(&d.path().join("b.mp3"));
        let names: Vec<_> = pl.iter().map(|p| p.file_name().unwrap().to_string_lossy().into_owned()).collect();
        assert_eq!(names, ["A.mkv", "b.mp3", "c.flac"]);
        assert_eq!(fit_size((1920.0, 1080.0), (960, 1000)), (960, 540));
        assert_eq!(fit_size((640.0, 480.0), (1920, 1080)), (1440, 1080));
        assert!(is_media(Path::new("x.OPUS")) && !is_media(Path::new("x.pdf")));
    }
}
