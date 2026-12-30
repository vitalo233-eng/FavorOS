//! Files dragged between the desktop and programs, with a real program at the other end.

use std::{
    io::Write,
    os::unix::net::UnixStream,
    path::{Path, PathBuf},
    sync::{mpsc, Arc},
    time::{Duration, Instant},
};

use favor_comp::{
    display::{DisplayMode, OutputInfo},
    frame_stats::BackendKind,
    state::{Backend, ClientState, FavorState},
};
use favor_drop::{Action, Drag};
use smithay::{
    backend::input::{
        AbsolutePositionEvent, ButtonState, Device, DeviceCapability, Event, InputBackend, InputEvent, PointerButtonEvent,
        PointerMotionAbsoluteEvent, UnusedEvent,
    },
    input::keyboard::LedState,
    output::{Mode as OutputMode, Output, PhysicalProperties, Scale as OutputScale, Subpixel},
    reexports::{
        calloop::EventLoop,
        wayland_server::{protocol::wl_surface::WlSurface, Display},
    },
    utils::Transform,
};

const OUTPUT_NAME: &str = "Virtual-1";
const W: i32 = 1600;
const H: i32 = 1000;
const BTN_LEFT: u32 = 0x110;

struct HeadlessBackend;

impl Backend for HeadlessBackend {
    const HAS_RELATIVE_MOTION: bool = true;
    const HAS_GESTURES: bool = true;

    fn seat_name(&self) -> String {
        String::from("seat-headless")
    }
    fn reset_buffers(&mut self, _output: &Output) {}
    fn early_import(&mut self, _surface: &WlSurface) {}
    fn update_led_state(&mut self, _led_state: LedState) {}
}

#[derive(Debug, Clone, PartialEq, Eq, Hash)]
struct MockDevice;

impl Device for MockDevice {
    fn id(&self) -> String {
        String::from("mock-pointer")
    }
    fn name(&self) -> String {
        String::from("Mock Pointer")
    }
    fn has_capability(&self, capability: DeviceCapability) -> bool {
        capability == DeviceCapability::Pointer
    }
    fn usb_id(&self) -> Option<(u32, u32)> {
        None
    }
    fn syspath(&self) -> Option<PathBuf> {
        None
    }
}

struct MockAbsMotion {
    x: f64,
    y: f64,
    time_us: u64,
}

impl Event<MockInputBackend> for MockAbsMotion {
    fn time(&self) -> u64 {
        self.time_us
    }
    fn device(&self) -> MockDevice {
        MockDevice
    }
}

impl AbsolutePositionEvent<MockInputBackend> for MockAbsMotion {
    fn x(&self) -> f64 {
        self.x
    }
    fn y(&self) -> f64 {
        self.y
    }
    fn x_transformed(&self, _width: i32) -> f64 {
        self.x
    }
    fn y_transformed(&self, _height: i32) -> f64 {
        self.y
    }
}

impl PointerMotionAbsoluteEvent<MockInputBackend> for MockAbsMotion {}

struct MockButton {
    code: u32,
    state: ButtonState,
    time_us: u64,
}

impl Event<MockInputBackend> for MockButton {
    fn time(&self) -> u64 {
        self.time_us
    }
    fn device(&self) -> MockDevice {
        MockDevice
    }
}

impl PointerButtonEvent<MockInputBackend> for MockButton {
    fn button_code(&self) -> u32 {
        self.code
    }
    fn state(&self) -> ButtonState {
        self.state
    }
}

struct MockInputBackend;

impl InputBackend for MockInputBackend {
    type Device = MockDevice;
    type KeyboardKeyEvent = UnusedEvent;
    type PointerAxisEvent = UnusedEvent;
    type PointerButtonEvent = MockButton;
    type PointerMotionEvent = UnusedEvent;
    type PointerMotionAbsoluteEvent = MockAbsMotion;
    type GestureSwipeBeginEvent = UnusedEvent;
    type GestureSwipeUpdateEvent = UnusedEvent;
    type GestureSwipeEndEvent = UnusedEvent;
    type GesturePinchBeginEvent = UnusedEvent;
    type GesturePinchUpdateEvent = UnusedEvent;
    type GesturePinchEndEvent = UnusedEvent;
    type GestureHoldBeginEvent = UnusedEvent;
    type GestureHoldEndEvent = UnusedEvent;
    type TouchDownEvent = UnusedEvent;
    type TouchUpEvent = UnusedEvent;
    type TouchMotionEvent = UnusedEvent;
    type TouchCancelEvent = UnusedEvent;
    type TouchFrameEvent = UnusedEvent;
    type TabletToolAxisEvent = UnusedEvent;
    type TabletToolProximityEvent = UnusedEvent;
    type TabletToolTipEvent = UnusedEvent;
    type TabletToolButtonEvent = UnusedEvent;
    type SwitchToggleEvent = UnusedEvent;
    type SpecialEvent = UnusedEvent;
}

/// A program with one window, which takes files and drags one of its own when pressed on.
mod program {
    use super::*;
    use std::os::fd::AsFd;
    use wayland_client::{
        globals::{registry_queue_init, GlobalListContents},
        protocol::{
            wl_buffer, wl_compositor, wl_data_device, wl_data_device_manager, wl_data_offer, wl_data_source, wl_pointer, wl_registry, wl_seat,
            wl_shm, wl_shm_pool, wl_surface,
        },
        event_created_child, Connection, Dispatch, Proxy, QueueHandle,
    };
    use wayland_protocols::xdg::shell::client::{xdg_surface, xdg_toplevel, xdg_wm_base};

    struct Me {
        surface: wl_surface::WlSurface,
        buffer: wl_buffer::WlBuffer,
        manager: wl_data_device_manager::WlDataDeviceManager,
        device: wl_data_device::WlDataDevice,
        file: PathBuf,
        /// A press starts no drag.
        quiet: Arc<std::sync::atomic::AtomicBool>,
    }

    pub fn run(stream: UnixStream, file: PathBuf, quiet: Arc<std::sync::atomic::AtomicBool>, tell: mpsc::Sender<Drag>) {
        let conn = Connection::from_socket(stream).unwrap();
        let (globals, mut queue) = registry_queue_init::<Me>(&conn).unwrap();
        let qh = queue.handle();
        let compositor: wl_compositor::WlCompositor = globals.bind(&qh, 1..=4, ()).unwrap();
        let shm: wl_shm::WlShm = globals.bind(&qh, 1..=1, ()).unwrap();
        let base: xdg_wm_base::XdgWmBase = globals.bind(&qh, 1..=1, ()).unwrap();
        let seat: wl_seat::WlSeat = globals.bind(&qh, 1..=5, ()).unwrap();
        let manager: wl_data_device_manager::WlDataDeviceManager = globals.bind(&qh, 3..=3, ()).unwrap();
        let device = manager.get_data_device(&seat, &qh, ());
        seat.get_pointer(&qh, ());
        let mut mem = tempfile::tempfile().unwrap();
        mem.write_all(&vec![0x80; 500 * 400 * 4]).unwrap();
        let pool = shm.create_pool(mem.as_fd(), 500 * 400 * 4, &qh, ());
        let buffer = pool.create_buffer(0, 500, 400, 500 * 4, wl_shm::Format::Xrgb8888, &qh, ());
        let surface = compositor.create_surface(&qh, ());
        let xdg = base.get_xdg_surface(&surface, &qh, ());
        let top = xdg.get_toplevel(&qh, ());
        top.set_app_id("some-program".into());
        surface.commit();
        let _drops = favor_drop::on_connection(conn.clone(), surface.id(), move |d| {
            let _ = tell.send(d);
        })
        .unwrap();
        let mut me = Me { surface, buffer, manager, device, file, quiet };
        while queue.blocking_dispatch(&mut me).is_ok() {}
    }

    impl Dispatch<wl_pointer::WlPointer, ()> for Me {
        fn event(me: &mut Self, _: &wl_pointer::WlPointer, e: wl_pointer::Event, _: &(), _: &Connection, qh: &QueueHandle<Self>) {
            if let wl_pointer::Event::Button { serial, state: wayland_client::WEnum::Value(wl_pointer::ButtonState::Pressed), .. } = e {
                if me.quiet.load(std::sync::atomic::Ordering::SeqCst) {
                    return;
                }
                let source = me.manager.create_data_source(qh, ());
                source.offer("text/uri-list".into());
                source.set_actions(wl_data_device_manager::DndAction::Copy);
                me.device.start_drag(Some(&source), &me.surface, None, serial);
            }
        }
    }
    impl Dispatch<wl_data_source::WlDataSource, ()> for Me {
        fn event(me: &mut Self, _: &wl_data_source::WlDataSource, e: wl_data_source::Event, _: &(), _: &Connection, _: &QueueHandle<Self>) {
            if let wl_data_source::Event::Send { fd, .. } = e {
                let _ = std::fs::File::from(fd).write_all(format!("file://{}\r\n", me.file.display()).as_bytes());
            }
        }
    }
    impl Dispatch<xdg_surface::XdgSurface, ()> for Me {
        fn event(me: &mut Self, x: &xdg_surface::XdgSurface, e: xdg_surface::Event, _: &(), _: &Connection, _: &QueueHandle<Self>) {
            if let xdg_surface::Event::Configure { serial } = e {
                x.ack_configure(serial);
                me.surface.attach(Some(&me.buffer), 0, 0);
                me.surface.damage(0, 0, 500, 400);
                me.surface.commit();
            }
        }
    }
    impl Dispatch<xdg_wm_base::XdgWmBase, ()> for Me {
        fn event(_: &mut Self, b: &xdg_wm_base::XdgWmBase, e: xdg_wm_base::Event, _: &(), _: &Connection, _: &QueueHandle<Self>) {
            if let xdg_wm_base::Event::Ping { serial } = e {
                b.pong(serial);
            }
        }
    }
    impl Dispatch<wl_data_device::WlDataDevice, ()> for Me {
        fn event(_: &mut Self, _: &wl_data_device::WlDataDevice, _: wl_data_device::Event, _: &(), _: &Connection, _: &QueueHandle<Self>) {}
        event_created_child!(Me, wl_data_device::WlDataDevice, [
            wl_data_device::EVT_DATA_OFFER_OPCODE => (wl_data_offer::WlDataOffer, ()),
        ]);
    }
    impl Dispatch<wl_registry::WlRegistry, GlobalListContents> for Me {
        fn event(_: &mut Self, _: &wl_registry::WlRegistry, _: wl_registry::Event, _: &GlobalListContents, _: &Connection, _: &QueueHandle<Self>) {}
    }
    macro_rules! silent {
        ($($t:ty),*) => {$(impl Dispatch<$t, ()> for Me {
            fn event(_: &mut Self, _: &$t, _: <$t as Proxy>::Event, _: &(), _: &Connection, _: &QueueHandle<Self>) {}
        })*};
    }
    silent!(
        wl_compositor::WlCompositor,
        wl_shm::WlShm,
        wl_shm_pool::WlShmPool,
        wl_buffer::WlBuffer,
        wl_seat::WlSeat,
        wl_surface::WlSurface,
        wl_data_device_manager::WlDataDeviceManager,
        wl_data_offer::WlDataOffer,
        xdg_toplevel::XdgToplevel
    );
}

struct Desk {
    event_loop: EventLoop<'static, FavorState<HeadlessBackend>>,
    state: FavorState<HeadlessBackend>,
    time: u64,
}

impl Desk {
    fn new() -> Self {
        let event_loop = EventLoop::try_new().unwrap();
        let display = Display::new().unwrap();
        let mut state = FavorState::init_headless(display, event_loop.handle(), HeadlessBackend, BackendKind::Pixman);
        state.wm.settings.appearance.animations = false;
        let props = PhysicalProperties { size: (0, 0).into(), subpixel: Subpixel::Unknown, make: "FavorOS".into(), model: "Headless".into() };
        let output = Output::new(OUTPUT_NAME.to_string(), props);
        let mode = OutputMode { size: (W, H).into(), refresh: 60_000 };
        output.change_current_state(Some(mode), Some(Transform::Normal), Some(OutputScale::Fractional(1.0)), Some((0, 0).into()));
        output.set_preferred(mode);
        state.space.map_output(&output, (0, 0));
        let mode = DisplayMode { width: W as u32, height: H as u32, refresh_mhz: 60_000, preferred: true };
        state.display_state.upsert(OutputInfo {
            name: OUTPUT_NAME.to_string(),
            make: "FavorOS".to_string(),
            model: "Headless".to_string(),
            physical_mm: (0, 0),
            enabled: true,
            primary: true,
            current: Some(mode),
            modes: vec![mode],
            scale: 1.0,
            transform: "normal".to_string(),
            position: (0, 0),
            explicit_position: None,
            vrr_capable: false,
            vrr: false,
        });
        state.enable_headless_shell(W as u32, 1.0).unwrap();
        Desk { event_loop, state, time: 1000 }
    }

    fn turn(&mut self) {
        self.event_loop.dispatch(Some(Duration::from_millis(2)), &mut self.state).unwrap();
        self.state.shell_tick_animations();
        let _ = self.state.display_handle.flush_clients();
    }

    fn until(&mut self, what: &str, mut done: impl FnMut(&mut Self) -> bool) {
        let begun = Instant::now();
        while !done(self) {
            assert!(begun.elapsed() < Duration::from_secs(20), "{what}");
            self.turn();
        }
    }

    fn to(&mut self, x: f64, y: f64) {
        self.time += 16;
        let event = MockAbsMotion { x, y, time_us: self.time * 1000 };
        self.state.process_input_event_windowed::<MockInputBackend>(InputEvent::PointerMotionAbsolute { event }, OUTPUT_NAME);
        for _ in 0..5 {
            self.turn();
        }
    }

    fn button(&mut self, down: bool) {
        self.time += 16;
        let state = if down { ButtonState::Pressed } else { ButtonState::Released };
        let event = MockButton { code: BTN_LEFT, state, time_us: self.time * 1000 };
        self.state.process_input_event_windowed::<MockInputBackend>(InputEvent::PointerButton { event }, OUTPUT_NAME);
        for _ in 0..5 {
            self.turn();
        }
    }

    fn icon(&self, name: &str) -> (f64, f64) {
        let p = self.state.builtin_shell.desktop().unwrap().placed().iter().find(|p| p.name == name).unwrap_or_else(|| panic!("{name} is not on the desktop"));
        (f64::from(p.x) + 40.0, f64::from(p.y) + 40.0)
    }
}

#[test]
fn files_go_between_the_desktop_and_programs() {
    let root = tempfile::tempdir().unwrap();
    std::env::set_var("HOME", root.path().join("home"));
    std::env::set_var("FAVOR_ROOT", root.path());
    std::env::set_var("XDG_DATA_DIRS", root.path().join("share"));
    std::env::set_var("XDG_RUNTIME_DIR", root.path());
    let mut desk = Desk::new();
    let folder = desk.state.builtin_shell.desktop().unwrap().desktop_path().to_path_buf();
    assert!(folder.starts_with(root.path()), "{folder:?}");
    std::fs::create_dir_all(&folder).unwrap();
    std::fs::write(folder.join("My note.txt"), "note").unwrap();
    let theirs = root.path().join("photo.jpg");
    std::fs::write(&theirs, "photo").unwrap();
    let on_desktop = |d: &mut Desk, name: &str| d.state.builtin_shell.desktop().unwrap().placed().iter().any(|p| p.name == name);
    desk.state.builtin_shell.desktop_mut().unwrap().refresh_icons();
    desk.until("the note is on the desktop", |d| on_desktop(d, "My note.txt"));

    let (ours, client) = UnixStream::pair().unwrap();
    desk.state.display_handle.insert_client(ours, Arc::new(ClientState::default())).unwrap();
    let (tx, rx) = mpsc::channel();
    let file = theirs.clone();
    let quiet = Arc::new(std::sync::atomic::AtomicBool::new(false));
    let q = quiet.clone();
    std::thread::spawn(move || program::run(client, file, q, tx));
    desk.until("the window is open", |d| !d.state.wm.windows.is_empty() && d.state.wm.windows[0].placed);
    for _ in 0..30 {
        desk.turn();
    }
    let at = desk.state.space.element_location(&desk.state.wm.windows[0].window).unwrap();
    let inside = (f64::from(at.x) + 250.0, f64::from(at.y) + 200.0);
    let free = (f64::from(at.x) - 60.0, f64::from(at.y) + 200.0);
    let heard = |d: &mut Desk| {
        for _ in 0..60 {
            d.turn();
        }
        // That a movement would copy may be told a moment later: not a matter of this test.
        rx.try_iter().filter(|d| !matches!(d, Drag::Will { action: Action::Copy })).collect::<Vec<_>>()
    };

    // An icon of the desktop, over a window and let go there: the program has the file.
    let icon = desk.icon("My note.txt");
    desk.to(icon.0, icon.1);
    desk.button(true);
    desk.to(icon.0 - 30.0, icon.1 + 10.0);
    desk.to(inside.0, inside.1);
    let h = heard(&mut desk);
    let note: &Path = &folder.join("My note.txt");
    assert_eq!(h[0], Drag::Enter { paths: vec![note.into()], ours: true }, "{h:?}");
    assert_eq!(h[1], Drag::Move { x: 250.0, y: 200.0 }, "{h:?}");
    // Carried back over the desktop, and again over the window.
    desk.to(free.0, free.1);
    assert_eq!(heard(&mut desk), [Drag::Leave]);
    assert!(desk.state.builtin_shell.is_desktop_dragging_icons(), "the icons are still in the hand");
    desk.to(inside.0 + 5.0, inside.1);
    assert!(matches!(heard(&mut desk)[0], Drag::Enter { .. }));
    desk.button(false);
    let h = heard(&mut desk);
    assert_eq!(h, [Drag::Drop { action: Action::Copy }]);
    assert!(!desk.state.builtin_shell.is_desktop_dragging());
    assert!(!desk.state.pointer.is_grabbed(), "nothing holds the pointer");
    assert!(note.exists(), "who takes the file moves it, not the desktop");

    // Over the window and back: let go on the desktop, it is only another place of the icon.
    let before = desk.icon("My note.txt");
    desk.to(before.0, before.1);
    desk.button(true);
    desk.to(before.0 - 30.0, before.1 + 10.0);
    desk.to(inside.0, inside.1);
    desk.to(free.0, free.1);
    desk.button(false);
    assert_eq!(heard(&mut desk).last(), Some(&Drag::Leave));
    assert!(!desk.state.builtin_shell.is_desktop_dragging() && !desk.state.pointer.is_grabbed());
    let mut there = std::fs::read_dir(&folder).unwrap().flatten().map(|e| e.file_name().into_string().unwrap()).filter(|n| !n.starts_with('.')).collect::<Vec<_>>();
    there.sort();
    assert_eq!(there, ["My note.txt"]);

    // Shift moves: the program is told so.
    let icon = desk.icon("My note.txt");
    desk.to(icon.0, icon.1);
    desk.button(true);
    desk.to(icon.0 - 30.0, icon.1 + 10.0);
    desk.to(inside.0, inside.1);
    let keyboard = desk.state.seat.get_keyboard().unwrap();
    let mut held = keyboard.modifier_state();
    held.shift = true;
    keyboard.set_modifier_state(held);
    assert!(desk.state.builtin_shell.is_drag_ghost_visible());
    desk.to(inside.0 + 3.0, inside.1);
    let mut h = heard(&mut desk);
    // The answer goes to the program and back: on a busy computer it may take another turn.
    for _ in 0..200 {
        if h.last() == Some(&Drag::Will { action: Action::Move }) {
            break;
        }
        std::thread::sleep(std::time::Duration::from_millis(5));
        h.extend(heard(&mut desk));
    }
    assert_eq!(h.last(), Some(&Drag::Will { action: Action::Move }), "{h:?}");
    desk.button(false);
    assert_eq!(heard(&mut desk), [Drag::Drop { action: Action::Move }]);
    held.shift = false;
    desk.state.seat.get_keyboard().unwrap().set_modifier_state(held);

    // A file of the program, let go on the desktop: a copy of it is there.
    desk.to(inside.0, inside.1);
    desk.button(true);
    for _ in 0..30 {
        desk.turn();
    }
    desk.to(free.0, free.1 + 40.0);
    desk.to(free.0, free.1 + 50.0);
    desk.button(false);
    desk.until("the photo is on the desktop", |d| on_desktop(d, "photo.jpg"));
    assert!(theirs.exists(), "the file of a program is not taken from it");
    assert_eq!(std::fs::read(folder.join("photo.jpg")).unwrap(), b"photo");

    // A window without rights asks for its files to be carried: only while the button is pressed
    // in it. Let go on the desktop, they are copied there.
    let second = root.path().join("second.jpg");
    std::fs::write(&second, "second").unwrap();
    let uris = || vec![format!("file://{}", second.display())];
    let me = std::process::id() as i32;
    desk.to(inside.0, inside.1);
    assert!(desk.state.start_file_drag_of(me, uris()).is_err(), "no button is pressed");
    quiet.store(true, std::sync::atomic::Ordering::SeqCst);
    desk.button(true);
    assert!(desk.state.start_file_drag_of(1, uris()).is_err(), "it is not the window of that program");
    assert!(desk.state.start_file_drag_of(me, Vec::new()).is_err());
    desk.state.start_file_drag_of(me, uris()).unwrap();
    heard(&mut desk);
    desk.to(inside.0 + 5.0, inside.1);
    let h = heard(&mut desk);
    assert!(h.iter().any(|d| matches!(d, Drag::Enter { paths, ours: true } if *paths == [second.clone()])), "{h:?}");
    desk.to(free.0, free.1 + 40.0);
    desk.to(free.0, free.1 + 50.0);
    desk.button(false);
    desk.until("the second photo is on the desktop", |d| on_desktop(d, "second.jpg"));
    assert!(second.exists(), "copied, not moved");
}

/// The same with Files itself: `FAVOR_FILES_BIN=target/release/favor-files`.
#[test]
fn an_icon_of_the_desktop_is_moved_into_the_window_of_files() {
    use std::os::fd::AsRawFd;
    let Some(files) = std::env::var_os("FAVOR_FILES_BIN") else { return };
    // Without rights Files hands its start over to a desktop that runs here, if there is one.
    assert!(!Path::new("/run/favor-open.sock").exists(), "run it where the desktop of this computer is not seen: unshare -rm, an empty /run");
    let root = tempfile::tempdir().unwrap();
    std::env::set_var("HOME", root.path().join("home"));
    std::env::set_var("FAVOR_ROOT", root.path());
    std::env::set_var("XDG_DATA_DIRS", root.path().join("share"));
    std::env::set_var("XDG_RUNTIME_DIR", root.path());
    let mut desk = Desk::new();
    let folder = desk.state.builtin_shell.desktop().unwrap().desktop_path().to_path_buf();
    let open = root.path().join("open");
    std::fs::create_dir_all(&folder).unwrap();
    std::fs::create_dir_all(&open).unwrap();
    std::fs::write(folder.join("My note.txt"), "note").unwrap();
    desk.state.builtin_shell.desktop_mut().unwrap().refresh_icons();
    desk.until("the note is on the desktop", |d| d.state.builtin_shell.desktop().unwrap().placed().iter().any(|p| p.name == "My note.txt"));

    let (ours, client) = UnixStream::pair().unwrap();
    desk.state.display_handle.insert_client(ours, Arc::new(ClientState::default())).unwrap();
    let fd = client.as_raw_fd();
    // SAFETY: the child inherits this one descriptor.
    unsafe { libc::fcntl(fd, libc::F_SETFD, 0) };
    let mut child = std::process::Command::new(files).arg(&open).env("WAYLAND_SOCKET", fd.to_string()).env_remove("DISPLAY").spawn().unwrap();
    drop(client);
    desk.until("the window is open", |d| !d.state.wm.windows.is_empty() && d.state.wm.windows[0].placed);
    let begun = Instant::now();
    while begun.elapsed() < Duration::from_secs(3) {
        desk.turn();
    }
    let window = desk.state.wm.windows[0].window.clone();
    let (at, size) = (desk.state.space.element_location(&window).unwrap(), smithay::desktop::space::SpaceElement::geometry(&window).size);
    let icon = desk.icon("My note.txt");
    desk.to(icon.0, icon.1);
    desk.button(true);
    desk.to(icon.0 - 30.0, icon.1 + 10.0);
    let inside = (f64::from(at.x + size.w) - 120.0, f64::from(at.y + size.h) - 120.0);
    for i in 0..60 {
        desk.to(inside.0 - f64::from(i % 7), inside.1);
        desk.turn();
    }
    desk.button(false);
    desk.until("the note is in the open folder", |_| open.join("My note.txt").exists());
    assert!(!folder.join("My note.txt").exists(), "moved, not copied");
    // Closed by its button, it ends by itself.
    window.0.toplevel().unwrap().send_close();
    let mut ended = None;
    desk.until("Files has ended", |_| {
        ended = child.try_wait().unwrap();
        ended.is_some()
    });
    assert!(ended.unwrap().success(), "{ended:?}");
}
