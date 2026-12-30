//! What a program that shows the screen to others may see: one monitor or one window. Started by
//! xdg-desktop-portal-wlr (`chooser_cmd`) for Discord, OBS, browsers and calls. Prints
//! `Monitor: NAME` or `Window: ID`, nothing when the person changed their mind.

use slint::{ComponentHandle, Model, ModelRc, SharedPixelBuffer, VecModel};
use std::cell::Cell;
use std::os::fd::{AsFd, FromRawFd, OwnedFd};
use std::rc::Rc;
use std::time::{Duration, Instant};
use wayland_client::protocol::{wl_buffer::WlBuffer, wl_output, wl_registry, wl_shm, wl_shm_pool::WlShmPool};
use wayland_client::{delegate_noop, event_created_child, Connection, Dispatch, EventQueue, Proxy, QueueHandle, WEnum};
use wayland_protocols::ext::foreign_toplevel_list::v1::client::{
    ext_foreign_toplevel_handle_v1::{self as handle, ExtForeignToplevelHandleV1},
    ext_foreign_toplevel_list_v1::{self as list, ExtForeignToplevelListV1},
};
use wayland_protocols::ext::image_capture_source::v1::client::{
    ext_foreign_toplevel_image_capture_source_manager_v1::ExtForeignToplevelImageCaptureSourceManagerV1,
    ext_image_capture_source_v1::ExtImageCaptureSourceV1,
    ext_output_image_capture_source_manager_v1::ExtOutputImageCaptureSourceManagerV1,
};
use wayland_protocols::ext::image_copy_capture::v1::client::{
    ext_image_copy_capture_frame_v1::{self as frame, ExtImageCopyCaptureFrameV1},
    ext_image_copy_capture_manager_v1::{ExtImageCopyCaptureManagerV1, Options},
    ext_image_copy_capture_session_v1::{self as session, ExtImageCopyCaptureSessionV1},
};

slint::include_modules!();

/// The widest picture of a card.
const THUMB: u32 = 480;
/// A window that does not draw (put away, hung) goes without a picture.
const PATIENCE: Duration = Duration::from_millis(700);

#[derive(Default)]
struct Screen {
    output: Option<wl_output::WlOutput>,
    name: String,
    model: String,
    size: (i32, i32),
}

#[derive(Default)]
struct Toplevel {
    handle: Option<ExtForeignToplevelHandleV1>,
    id: String,
    title: String,
    app: String,
    closed: bool,
}

#[derive(Default)]
struct Desk {
    shm: Option<wl_shm::WlShm>,
    list: Option<ExtForeignToplevelListV1>,
    of_output: Option<ExtOutputImageCaptureSourceManagerV1>,
    of_window: Option<ExtForeignToplevelImageCaptureSourceManagerV1>,
    copy: Option<ExtImageCopyCaptureManagerV1>,
    screens: Vec<Screen>,
    windows: Vec<Toplevel>,
    // The picture being taken.
    asked: (u32, u32),
    ready: bool,
    /// `true`: it is there; `false`: there will be none.
    done: Option<bool>,
}

impl Dispatch<wl_registry::WlRegistry, ()> for Desk {
    fn event(s: &mut Self, reg: &wl_registry::WlRegistry, event: wl_registry::Event, _: &(), _: &Connection, qh: &QueueHandle<Self>) {
        let wl_registry::Event::Global { name, interface, version } = event else { return };
        if interface == wl_output::WlOutput::interface().name {
            let output = reg.bind(name, version.min(4), qh, s.screens.len());
            s.screens.push(Screen { output: Some(output), ..Screen::default() });
        } else if interface == wl_shm::WlShm::interface().name {
            s.shm = Some(reg.bind(name, 1, qh, ()));
        } else if interface == ExtForeignToplevelListV1::interface().name {
            s.list = Some(reg.bind(name, 1, qh, ()));
        } else if interface == ExtOutputImageCaptureSourceManagerV1::interface().name {
            s.of_output = Some(reg.bind(name, 1, qh, ()));
        } else if interface == ExtForeignToplevelImageCaptureSourceManagerV1::interface().name {
            s.of_window = Some(reg.bind(name, 1, qh, ()));
        } else if interface == ExtImageCopyCaptureManagerV1::interface().name {
            s.copy = Some(reg.bind(name, 1, qh, ()));
        }
    }
}

impl Dispatch<wl_output::WlOutput, usize> for Desk {
    fn event(s: &mut Self, _: &wl_output::WlOutput, event: wl_output::Event, i: &usize, _: &Connection, _: &QueueHandle<Self>) {
        let Some(screen) = s.screens.get_mut(*i) else { return };
        match event {
            wl_output::Event::Name { name } => screen.name = name,
            wl_output::Event::Geometry { model, .. } => screen.model = model,
            wl_output::Event::Mode { flags: WEnum::Value(f), width, height, .. } if f.contains(wl_output::Mode::Current) => {
                screen.size = (width, height);
            }
            _ => {}
        }
    }
}

impl Dispatch<ExtForeignToplevelListV1, ()> for Desk {
    fn event(s: &mut Self, _: &ExtForeignToplevelListV1, event: list::Event, _: &(), _: &Connection, _: &QueueHandle<Self>) {
        if let list::Event::Toplevel { toplevel } = event {
            s.windows.push(Toplevel { handle: Some(toplevel), ..Toplevel::default() });
        }
    }
    event_created_child!(Desk, ExtForeignToplevelListV1, [
        list::EVT_TOPLEVEL_OPCODE => (ExtForeignToplevelHandleV1, ()),
    ]);
}

impl Dispatch<ExtForeignToplevelHandleV1, ()> for Desk {
    fn event(s: &mut Self, h: &ExtForeignToplevelHandleV1, event: handle::Event, _: &(), _: &Connection, _: &QueueHandle<Self>) {
        let Some(w) = s.windows.iter_mut().find(|w| w.handle.as_ref() == Some(h)) else { return };
        match event {
            handle::Event::Identifier { identifier } => w.id = identifier,
            handle::Event::Title { title } => w.title = title,
            handle::Event::AppId { app_id } => w.app = app_id,
            handle::Event::Closed => w.closed = true,
            _ => {}
        }
    }
}

impl Dispatch<ExtImageCopyCaptureSessionV1, ()> for Desk {
    fn event(s: &mut Self, _: &ExtImageCopyCaptureSessionV1, event: session::Event, _: &(), _: &Connection, _: &QueueHandle<Self>) {
        match event {
            session::Event::BufferSize { width, height } => s.asked = (width, height),
            session::Event::Done => s.ready = true,
            session::Event::Stopped => s.done = Some(false),
            _ => {}
        }
    }
}

impl Dispatch<ExtImageCopyCaptureFrameV1, ()> for Desk {
    fn event(s: &mut Self, _: &ExtImageCopyCaptureFrameV1, event: frame::Event, _: &(), _: &Connection, _: &QueueHandle<Self>) {
        match event {
            frame::Event::Ready => s.done = Some(true),
            frame::Event::Failed { .. } => s.done = Some(false),
            _ => {}
        }
    }
}

delegate_noop!(Desk: ignore wl_shm::WlShm);
delegate_noop!(Desk: ignore WlShmPool);
delegate_noop!(Desk: ignore WlBuffer);
delegate_noop!(Desk: ignore ExtImageCaptureSourceV1);
delegate_noop!(Desk: ignore ExtOutputImageCaptureSourceManagerV1);
delegate_noop!(Desk: ignore ExtForeignToplevelImageCaptureSourceManagerV1);
delegate_noop!(Desk: ignore ExtImageCopyCaptureManagerV1);

type Picture = SharedPixelBuffer<slint::Rgba8Pixel>;

/// Fewer pixels, each the middle of the ones it stands for. `bgrx`: rows of `w` pixels.
fn shrink(bgrx: &[u8], w: u32, h: u32) -> Picture {
    let by = w.div_ceil(THUMB).max(1);
    let (tw, th) = ((w / by).max(1), (h / by).max(1));
    let mut out = Picture::new(tw, th);
    let n = by * by;
    for (i, to) in out.make_mut_slice().iter_mut().enumerate() {
        let (x, y) = ((i as u32 % tw) * by, (i as u32 / tw) * by);
        let mut sum = [0u32; 3];
        for dy in 0..by.min(h) {
            for dx in 0..by.min(w) {
                let at = (((y + dy) * w + x + dx) * 4) as usize;
                for (c, s) in sum.iter_mut().enumerate() {
                    *s += u32::from(bgrx[at + c]);
                }
            }
        }
        let n = n.min(by.min(h) * by.min(w));
        *to = slint::Rgba8Pixel { r: (sum[2] / n) as u8, g: (sum[1] / n) as u8, b: (sum[0] / n) as u8, a: 255 };
    }
    out
}

/// Works off what the desktop says until `enough`, or until patience ends.
fn wait(queue: &mut EventQueue<Desk>, desk: &mut Desk, until: Instant, enough: impl Fn(&Desk) -> bool) -> bool {
    loop {
        if queue.dispatch_pending(desk).is_err() || queue.flush().is_err() {
            return false;
        }
        if enough(desk) {
            return true;
        }
        let left = until.saturating_duration_since(Instant::now());
        if left.is_zero() {
            return false;
        }
        let Some(guard) = queue.prepare_read() else { continue };
        let mut p = libc::pollfd { fd: std::os::fd::AsRawFd::as_raw_fd(&guard.connection_fd()), events: libc::POLLIN, revents: 0 };
        // SAFETY: one valid pollfd.
        if unsafe { libc::poll(&mut p, 1, left.as_millis().max(1) as i32) } > 0 {
            let _ = guard.read();
        }
    }
}

fn picture(queue: &mut EventQueue<Desk>, desk: &mut Desk, source: &ExtImageCaptureSourceV1) -> Option<Picture> {
    let qh = queue.handle();
    let until = Instant::now() + PATIENCE;
    (desk.ready, desk.done, desk.asked) = (false, None, (0, 0));
    let session = desk.copy.as_ref()?.create_session(source, Options::empty(), &qh, ());
    let told = wait(queue, desk, until, |d| d.ready || d.done.is_some()) && desk.done.is_none();
    let (w, h) = desk.asked;
    let mut out = None;
    if told && w > 0 && h > 0 && w <= 16384 && h <= 16384 {
        out = copy(queue, desk, &session, w, h, until);
    }
    session.destroy();
    source.destroy();
    let _ = queue.flush();
    out
}

fn copy(queue: &mut EventQueue<Desk>, desk: &mut Desk, session: &ExtImageCopyCaptureSessionV1, w: u32, h: u32, until: Instant) -> Option<Picture> {
    let qh = queue.handle();
    let len = w as usize * h as usize * 4;
    // SAFETY: a new anonymous file, owned from here on.
    let file: std::fs::File = unsafe {
        let fd = libc::memfd_create(c"favor-share".as_ptr(), libc::MFD_CLOEXEC);
        if fd < 0 {
            return None;
        }
        OwnedFd::from_raw_fd(fd).into()
    };
    file.set_len(len as u64).ok()?;
    let pool = desk.shm.as_ref()?.create_pool(file.as_fd(), len as i32, &qh, ());
    let buffer = pool.create_buffer(0, w as i32, h as i32, w as i32 * 4, wl_shm::Format::Xrgb8888, &qh, ());
    let frame = session.create_frame(&qh, ());
    frame.attach_buffer(&buffer);
    frame.damage_buffer(0, 0, w as i32, h as i32);
    frame.capture();
    let there = wait(queue, desk, until, |d| d.done.is_some()) && desk.done == Some(true);
    frame.destroy();
    buffer.destroy();
    pool.destroy();
    if !there {
        return None;
    }
    let mut pixels = vec![0; len];
    std::os::unix::fs::FileExt::read_exact_at(&file, &mut pixels, 0).ok()?;
    Some(shrink(&pixels, w, h))
}

/// The answer to the portal and the card of each thing that can be shown.
fn offers(desk: &Desk) -> Vec<(String, ShareCard)> {
    let screens = desk.screens.iter().filter(|s| !s.name.is_empty()).map(|s| {
        let title = if s.model.trim().is_empty() || s.model == "Unknown" { s.name.clone() } else { s.model.trim().to_string() };
        let note = format!("{} · {} × {}", s.name, s.size.0, s.size.1);
        (format!("Monitor: {}", s.name), ShareCard { title: title.into(), note: note.into(), screen: true, ..ShareCard::default() })
    });
    let windows = desk.windows.iter().filter(|w| !w.closed && !w.id.is_empty()).map(|w| {
        let title = if w.title.trim().is_empty() { &w.app } else { &w.title };
        (format!("Window: {}", w.id), ShareCard { title: title.as_str().into(), note: w.app.as_str().into(), ..ShareCard::default() })
    });
    screens.chain(windows).collect()
}

fn main() -> Result<(), Box<dyn std::error::Error>> {
    favor_ui::prefer_software_renderer();
    let settings = favor_config::Settings::load(&favor_config::favor_root());
    // Asked before this window opens, so it is not among the windows itself.
    let conn = Connection::connect_to_env()?;
    let mut queue = conn.new_event_queue::<Desk>();
    let mut desk = Desk::default();
    conn.display().get_registry(&queue.handle(), ());
    for _ in 0..3 {
        queue.roundtrip(&mut desk)?;
    }
    if let Some(list) = &desk.list {
        list.stop();
    }
    let offered = offers(&desk);
    let ui = ShareWindow::new()?;
    favor_ui::init_app("favor-share-pick", &settings.locale.language);
    favor_ui::follow_settings!(ui, Theme);
    ui.set_dark(settings.appearance.dark);
    ui.set_accent_color(favor_ui::accent_color(settings.appearance.accent));
    ui.global::<Theme>().set_animations(settings.appearance.animations);
    let cards = Rc::new(VecModel::from(offered.iter().map(|(_, c)| c.clone()).collect::<Vec<_>>()));
    ui.set_screens(cards.iter().filter(|c| c.screen).count() as i32);
    ui.set_cards(ModelRc::from(cards));
    let answers: Vec<String> = offered.into_iter().map(|(a, _)| a).collect();
    {
        let (weak, answers) = (ui.as_weak(), answers.clone());
        std::thread::spawn(move || {
            for (i, answer) in answers.iter().enumerate() {
                let qh = queue.handle();
                let source = if let Some(name) = answer.strip_prefix("Monitor: ") {
                    let output = desk.screens.iter().find(|s| s.name == name).and_then(|s| s.output.clone());
                    desk.of_output.as_ref().zip(output).map(|(m, o)| m.create_source(&o, &qh, ()))
                } else {
                    let window = desk.windows.iter().find(|w| answer.strip_prefix("Window: ") == Some(&w.id)).and_then(|w| w.handle.clone());
                    desk.of_window.as_ref().zip(window).map(|(m, h)| m.create_source(&h, &qh, ()))
                };
                let Some(thumb) = source.and_then(|s| picture(&mut queue, &mut desk, &s)) else { continue };
                let shown = weak.upgrade_in_event_loop(move |ui| {
                    let cards = ui.get_cards();
                    if let Some(card) = cards.row_data(i) {
                        cards.set_row_data(i, ShareCard { thumb: slint::Image::from_rgba8(thumb), ..card });
                    }
                });
                if shown.is_err() {
                    return;
                }
            }
        });
    }
    let agreed = Rc::new(Cell::new(false));
    let (a, w) = (agreed.clone(), ui.as_weak());
    ui.on_answer(move |yes| {
        a.set(yes);
        if let Some(ui) = w.upgrade() {
            let _ = ui.hide();
        }
    });
    ui.run()?;
    match answers.get(ui.get_picked().max(0) as usize).filter(|_| agreed.get()) {
        Some(answer) => println!("{answer}"),
        None => std::process::exit(1),
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn screens_come_first_and_answers_are_as_the_portal_wants_them() {
        let desk = Desk {
            screens: vec![
                Screen { name: "DP-1".into(), model: "Odyssey G9".into(), size: (5120, 1440), ..Screen::default() },
                Screen { name: "HDMI-A-1".into(), model: "Unknown".into(), ..Screen::default() },
            ],
            windows: vec![
                Toplevel { id: "a1".into(), title: "News".into(), app: "firefox".into(), ..Toplevel::default() },
                Toplevel { id: "b2".into(), app: "game".into(), ..Toplevel::default() },
                Toplevel { id: "c3".into(), closed: true, ..Toplevel::default() },
            ],
            ..Desk::default()
        };
        let all = offers(&desk);
        assert_eq!(all.iter().map(|o| o.0.as_str()).collect::<Vec<_>>(), ["Monitor: DP-1", "Monitor: HDMI-A-1", "Window: a1", "Window: b2"]);
        assert_eq!(all.iter().map(|o| o.1.title.as_str()).collect::<Vec<_>>(), ["Odyssey G9", "HDMI-A-1", "News", "game"]);
        assert_eq!(all[0].1.note, "DP-1 · 5120 × 1440");
        assert_eq!(all.iter().filter(|o| o.1.screen).count(), 2);
    }

    #[test]
    fn a_picture_is_made_small_with_its_colours_in_place() {
        // Left half red, right half blue, as the desktop writes them: blue, green, red, nothing.
        let (w, h) = (THUMB * 2, 4);
        let bytes: Vec<u8> = (0..w * h).flat_map(|i| if i % w < w / 2 { [0, 0, 200, 0] } else { [200, 0, 0, 0] }).collect();
        let p = shrink(&bytes, w, h);
        assert_eq!((p.width(), p.height()), (THUMB, 2));
        assert_eq!(p.as_slice()[0], slint::Rgba8Pixel { r: 200, g: 0, b: 0, a: 255 });
        assert_eq!(p.as_slice()[THUMB as usize - 1], slint::Rgba8Pixel { r: 0, g: 0, b: 200, a: 255 });
        // A strip only one point high.
        assert_eq!(shrink(&bytes[..(w * 4) as usize], w, 1).height(), 1);
    }

    /// Drawn without a display; `FAVOR_SHOTS=DIR` keeps the pictures.
    #[test]
    fn the_window_answers_to_keys_and_draws_at_any_width() {
        use slint::platform::software_renderer::{MinimalSoftwareWindow, PremultipliedRgbaColor, RepaintBufferType};
        use slint::platform::{Key, Platform, WindowAdapter, WindowEvent};
        struct Offscreen(Rc<MinimalSoftwareWindow>);
        impl Platform for Offscreen {
            fn create_window_adapter(&self) -> Result<Rc<dyn WindowAdapter>, slint::PlatformError> {
                Ok(self.0.clone())
            }
        }
        let window = MinimalSoftwareWindow::new(RepaintBufferType::NewBuffer);
        slint::platform::set_platform(Box::new(Offscreen(window.clone()))).unwrap();
        favor_ui::apply_language("ru");
        let thumb = |n: u32| {
            let mut p = Picture::new(320, 180);
            for (i, to) in p.make_mut_slice().iter_mut().enumerate() {
                let (x, y) = (i as u32 % 320, i as u32 / 320);
                *to = slint::Rgba8Pixel { r: (x / 2 + n * 20) as u8, g: (y + n * 10) as u8, b: 160, a: 255 };
            }
            slint::Image::from_rgba8(p)
        };
        let card = |i: u32, title: &str, note: &str, screen, drawn: bool| ShareCard {
            title: title.into(),
            note: note.into(),
            screen,
            thumb: if drawn { thumb(i) } else { slint::Image::default() },
        };
        let cards = [
            card(0, "Odyssey G9", "DP-1 · 2560 × 1440", true, true),
            card(1, "DELL U2720Q", "HDMI-A-1 · 3840 × 2160", true, true),
            card(2, "Новости — Mozilla Firefox", "org.mozilla.firefox", false, true),
            card(3, "EVE Online", "steam_app_8500", false, false),
            card(4, "Очень длинное название окна, которое не помещается в карточку", "favor-files", false, true),
        ];
        for (dark, name, w, h) in [(true, "dark", 720u32, 600u32), (false, "light", 720, 600), (true, "narrow", 380, 760)] {
            let ui = ShareWindow::new().unwrap();
            ui.global::<Theme>().set_animations(false);
            ui.set_dark(dark);
            ui.set_screens(2);
            ui.set_cards(ModelRc::new(VecModel::from(cards.to_vec())));
            window.set_size(slint::PhysicalSize::new(w, h));
            ui.show().unwrap();
            window.dispatch_event(WindowEvent::WindowActiveChanged(true));
            let answer = Rc::new(Cell::new(None));
            let a = answer.clone();
            ui.on_answer(move |yes| a.set(Some(yes)));
            let mut buf = vec![PremultipliedRgbaColor::default(); (w * h) as usize];
            let mut draw = |file: String| {
                slint::platform::update_timers_and_animations();
                window.request_redraw();
                window.draw_if_needed(|r| {
                    r.render(&mut buf, w as usize);
                });
                assert!(buf.iter().any(|c| c.blue != buf[0].blue));
                if let Some(dir) = std::env::var_os("FAVOR_SHOTS") {
                    let img = image::RgbaImage::from_fn(w, h, |x, y| {
                        let c = buf[(y * w + x) as usize];
                        image::Rgba([c.red, c.green, c.blue, 255])
                    });
                    img.save(std::path::Path::new(&dir).join(file)).unwrap();
                }
            };
            draw(format!("share-{name}.png"));
            let press = |k: Key| {
                window.dispatch_event(WindowEvent::KeyPressed { text: k.into() });
                window.dispatch_event(WindowEvent::KeyReleased { text: k.into() });
            };
            for _ in 0..9 {
                press(Key::RightArrow);
            }
            assert_eq!(ui.get_picked(), 4, "it stops at the last one");
            draw(format!("share-{name}-last.png"));
            press(Key::Return);
            assert_eq!(answer.take(), Some(true));
            press(Key::Escape);
            assert_eq!(answer.take(), Some(false));
            ui.hide().unwrap();
        }
    }
}
