//! Files dragged onto a window of ours from any program: the desktop, another window of Files, a
//! browser, a messenger. The window toolkit takes no dropped files on Wayland, so this listens on
//! the window's own connection, on a queue and a thread of its own.
//!
//! ```ignore
//! let _drops = favor_drop::attach(&ui, |drag| match drag { … });
//! ui.run()?;
//! ```

use std::cell::RefCell;
use std::os::fd::{AsRawFd, FromRawFd, OwnedFd};
use std::path::PathBuf;
use std::rc::Rc;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use slint::winit_030::{winit, WinitWindowAccessor};
use wayland_client::backend::{Backend, ObjectId};
use wayland_client::globals::{registry_queue_init, GlobalListContents};
use wayland_client::protocol::wl_data_device::{self, WlDataDevice};
use wayland_client::protocol::wl_data_device_manager::{DndAction, WlDataDeviceManager};
use wayland_client::protocol::wl_data_offer::{self, WlDataOffer};
use wayland_client::protocol::{wl_registry, wl_seat::WlSeat, wl_surface::WlSurface};
use wayland_client::{event_created_child, Connection, Dispatch, EventQueue, Proxy, QueueHandle, WEnum};

const URI_LIST: &str = "text/uri-list";
/// Offered by favor-comp for files dragged out of Files and off the desktop.
pub const OURS: &str = "application/x-favor-files";
/// A list of files longer than this is not read.
const MAX_LIST: usize = 8 << 20;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Action {
    Copy,
    Move,
}

#[derive(Clone, Debug, PartialEq)]
pub enum Drag {
    /// Files came over the window. `ours`: from Files or the desktop, which leave the moving to
    /// who takes them; those of other programs are theirs and are copied.
    Enter { paths: Vec<PathBuf>, ours: bool },
    /// Logical coordinates in the window.
    Move { x: f32, y: f32 },
    Leave,
    /// What letting go would do now: what the window prefers, or the choice of the person.
    Will { action: Action },
    /// Let go over the window, to be copied or moved (Ctrl and Shift choose).
    Drop { action: Action },
}

type Taken = Arc<Mutex<Option<(WlDataOffer, Action)>>>;

/// Takes files while it lives; ends before the window's connection does.
pub struct Drops {
    inner: Rc<RefCell<Option<Listening>>>,
}

struct Listening {
    conn: Connection,
    taken: Taken,
    stop: Arc<OwnedFd>,
    thread: Option<std::thread::JoinHandle<()>>,
}

impl Drops {
    /// What is done with the files under the pointer unless the person chooses otherwise.
    pub fn prefer(&self, action: Action) {
        if let Some(l) = self.inner.borrow().as_ref() {
            if let Some((offer, wanted)) = l.taken.lock().ok().as_deref_mut().and_then(Option::as_mut) {
                *wanted = action;
                want(offer, action);
                let _ = l.conn.flush();
            }
        }
    }
}

impl Drop for Listening {
    fn drop(&mut self) {
        // SAFETY: writes eight bytes into an eventfd that is owned here.
        unsafe { libc::write(self.stop.as_raw_fd(), (&1u64 as *const u64).cast(), 8) };
        if let Some(t) = self.thread.take() {
            let _ = t.join();
        }
    }
}

fn want(offer: &WlDataOffer, action: Action) {
    let one = if action == Action::Move { DndAction::Move } else { DndAction::Copy };
    offer.set_actions(DndAction::Copy | DndAction::Move, one);
}

type Handler = Rc<dyn Fn(Drag)>;
thread_local! {
    static HANDLERS: RefCell<Vec<Option<Handler>>> = const { RefCell::new(Vec::new()) };
}

/// Tells `handler` (on the thread of the interface) of files dragged over the window of `ui`.
pub fn attach<C: slint::ComponentHandle + 'static>(ui: &C, handler: impl Fn(Drag) + 'static) -> Drops {
    let inner: Rc<RefCell<Option<Listening>>> = Rc::default();
    let id = HANDLERS.with_borrow_mut(|h| {
        h.push(Some(Rc::new(handler)));
        h.len() - 1
    });
    let (weak, slot) = (ui.as_weak(), Rc::downgrade(&inner));
    let _ = slint::spawn_local(async move {
        let Some(ui) = weak.upgrade() else { return };
        let Ok(window) = ui.window().winit_window().await else { return };
        let Some(slot) = slot.upgrade() else { return };
        // The interface may count in other units than the desktop.
        let scale = window.scale_factor() as f32 / ui.window().scale_factor().max(0.1);
        *slot.borrow_mut() = listen(&window, move |drag| {
            let drag = match drag {
                Drag::Move { x, y } => Drag::Move { x: x * scale, y: y * scale },
                d => d,
            };
            let _ = slint::invoke_from_event_loop(move || {
                let handler = HANDLERS.with_borrow(|h| h.get(id).cloned().flatten());
                if let Some(handler) = handler {
                    handler(drag);
                }
            });
        });
    });
    Drops { inner }
}

fn listen(window: &winit::window::Window, tell: impl Fn(Drag) + Send + 'static) -> Option<Listening> {
    use winit::raw_window_handle::{HasDisplayHandle, HasWindowHandle, RawDisplayHandle, RawWindowHandle};
    let (RawDisplayHandle::Wayland(d), RawWindowHandle::Wayland(s)) = (window.display_handle().ok()?.as_raw(), window.window_handle().ok()?.as_raw()) else {
        return None;
    };
    // SAFETY: the display and the surface live as long as the event loop, and `Drops` ends the
    // thread before that.
    let conn = Connection::from_backend(unsafe { Backend::from_foreign_display(d.display.as_ptr().cast()) });
    // SAFETY: as above.
    let surface = unsafe { ObjectId::from_ptr(WlSurface::interface(), s.surface.as_ptr().cast()) }.ok()?;
    start(conn, surface, Box::new(tell))
}

/// The same for a window that is known by its connection and surface.
pub fn on_connection(conn: Connection, surface: ObjectId, tell: impl Fn(Drag) + Send + 'static) -> Option<Drops> {
    start(conn, surface, Box::new(tell)).map(|l| Drops { inner: Rc::new(RefCell::new(Some(l))) })
}

fn start(conn: Connection, surface: ObjectId, tell: Box<dyn Fn(Drag) + Send>) -> Option<Listening> {
    let (globals, queue) = registry_queue_init::<State>(&conn).ok()?;
    let qh = queue.handle();
    let manager: WlDataDeviceManager = globals.bind(&qh, 3..=3, ()).ok()?;
    let seat: WlSeat = globals.bind(&qh, 1..=1, ()).ok()?;
    let _device = manager.get_data_device(&seat, &qh, ());
    let _ = conn.flush();
    // SAFETY: a new descriptor, owned here.
    let stop = unsafe {
        let fd = libc::eventfd(0, libc::EFD_CLOEXEC | libc::EFD_NONBLOCK);
        if fd < 0 {
            return None;
        }
        Arc::new(OwnedFd::from_raw_fd(fd))
    };
    let taken = Taken::default();
    let state = State { surface, tell, over: None, taken: taken.clone() };
    let (c, s) = (conn.clone(), stop.clone());
    let thread = std::thread::Builder::new().name("favor-drop".into()).spawn(move || run(c, queue, state, &s)).ok()?;
    Some(Listening { conn, taken, stop, thread: Some(thread) })
}

fn run(conn: Connection, mut queue: EventQueue<State>, mut state: State, stop: &OwnedFd) {
    loop {
        if queue.dispatch_pending(&mut state).is_err() || conn.flush().is_err() {
            return;
        }
        let Some(guard) = queue.prepare_read() else { continue };
        let mut fds = [guard.connection_fd().as_raw_fd(), stop.as_raw_fd()].map(|fd| libc::pollfd { fd, events: libc::POLLIN, revents: 0 });
        // SAFETY: two descriptors that live through the call.
        let n = unsafe { libc::poll(fds.as_mut_ptr(), 2, -1) };
        if fds[1].revents != 0 || fds[0].revents & (libc::POLLHUP | libc::POLLERR) != 0 {
            return;
        }
        if n > 0 && fds[0].revents & libc::POLLIN != 0 {
            // Another thread may have read it all already: that is no error.
            let _ = guard.read();
        }
    }
}

struct Over {
    offer: WlDataOffer,
    action: Action,
    paths: Vec<PathBuf>,
}

struct State {
    surface: ObjectId,
    tell: Box<dyn Fn(Drag) + Send>,
    over: Option<Over>,
    taken: Taken,
}

#[derive(Default)]
struct Offered {
    mimes: Mutex<Vec<String>>,
}

impl State {
    fn enter(&mut self, conn: &Connection, serial: u32, at: (f64, f64), offer: WlDataOffer) {
        let mimes = offer.data::<Offered>().and_then(|o| o.mimes.lock().ok().map(|m| m.clone())).unwrap_or_default();
        let paths = if mimes.iter().any(|m| m == URI_LIST) { read_paths(conn, &offer) } else { Vec::new() };
        if paths.is_empty() {
            offer.accept(serial, None);
            offer.set_actions(DndAction::None, DndAction::None);
            offer.destroy();
            return;
        }
        offer.accept(serial, Some(URI_LIST.into()));
        want(&offer, Action::Copy);
        if let Ok(mut t) = self.taken.lock() {
            *t = Some((offer.clone(), Action::Copy));
        }
        let ours = mimes.iter().any(|m| m == OURS);
        (self.tell)(Drag::Enter { paths: paths.clone(), ours });
        (self.tell)(Drag::Move { x: at.0 as f32, y: at.1 as f32 });
        self.over = Some(Over { offer, action: Action::Copy, paths });
    }

    fn leave(&mut self) -> Option<Over> {
        if let Ok(mut t) = self.taken.lock() {
            *t = None;
        }
        self.over.take()
    }
}

/// The files of an offer; those of the net (a picture of a page) are no files.
fn read_paths(conn: &Connection, offer: &WlDataOffer) -> Vec<PathBuf> {
    let mut fds = [0i32; 2];
    // SAFETY: pipe2 fills two descriptors that are owned here from then on.
    let (read, write) = unsafe {
        if libc::pipe2(fds.as_mut_ptr(), libc::O_CLOEXEC | libc::O_NONBLOCK) != 0 {
            return Vec::new();
        }
        (OwnedFd::from_raw_fd(fds[0]), OwnedFd::from_raw_fd(fds[1]))
    };
    // The writer expects an ordinary pipe.
    // SAFETY: plain fcntl on an owned descriptor.
    unsafe { libc::fcntl(write.as_raw_fd(), libc::F_SETFL, 0) };
    offer.receive(URI_LIST.into(), std::os::fd::AsFd::as_fd(&write));
    let _ = conn.flush();
    drop(write);
    let text = read_all(&read, Duration::from_secs(2));
    favor_fileops::clipboard::parse_uri_list(&String::from_utf8_lossy(&text))
}

fn read_all(fd: &OwnedFd, limit: Duration) -> Vec<u8> {
    let until = Instant::now() + limit;
    let (mut out, mut chunk) = (Vec::new(), [0u8; 65536]);
    loop {
        let left = until.saturating_duration_since(Instant::now()).as_millis() as i32;
        let mut p = libc::pollfd { fd: fd.as_raw_fd(), events: libc::POLLIN, revents: 0 };
        // SAFETY: one descriptor that lives through the call.
        if left == 0 || unsafe { libc::poll(&mut p, 1, left) } <= 0 {
            return Vec::new();
        }
        // SAFETY: reads into a buffer of that size.
        match unsafe { libc::read(fd.as_raw_fd(), chunk.as_mut_ptr().cast(), chunk.len()) } {
            0 => return out,
            n if n > 0 => out.extend_from_slice(&chunk[..n as usize]),
            _ if std::io::Error::last_os_error().kind() == std::io::ErrorKind::WouldBlock => {}
            _ => return Vec::new(),
        }
        if out.len() > MAX_LIST {
            return Vec::new();
        }
    }
}

impl Dispatch<WlDataDevice, ()> for State {
    fn event(s: &mut Self, _: &WlDataDevice, e: wl_data_device::Event, _: &(), conn: &Connection, _: &QueueHandle<Self>) {
        use wl_data_device::Event;
        match e {
            Event::Enter { serial, surface, x, y, id: Some(offer) } => {
                if surface.id() == s.surface {
                    s.enter(conn, serial, (x, y), offer);
                } else {
                    offer.destroy();
                }
            }
            Event::Motion { x, y, .. } if s.over.is_some() => {
                // Said again: the desktop looks at the keys held only when it is told.
                if let Some((offer, wanted)) = s.taken.lock().ok().as_deref().and_then(Option::as_ref) {
                    want(offer, *wanted);
                }
                (s.tell)(Drag::Move { x: x as f32, y: y as f32 });
            }
            Event::Drop => {
                if let Some(over) = s.leave() {
                    debug_assert!(!over.paths.is_empty());
                    (s.tell)(Drag::Drop { action: over.action });
                    over.offer.finish();
                    over.offer.destroy();
                }
            }
            Event::Leave => {
                if let Some(over) = s.leave() {
                    over.offer.destroy();
                    (s.tell)(Drag::Leave);
                }
            }
            // The clipboard is no matter of this.
            Event::Selection { id: Some(offer) } => offer.destroy(),
            _ => {}
        }
    }

    event_created_child!(State, WlDataDevice, [
        wl_data_device::EVT_DATA_OFFER_OPCODE => (WlDataOffer, Offered::default()),
    ]);
}

impl Dispatch<WlDataOffer, Offered> for State {
    fn event(s: &mut Self, offer: &WlDataOffer, e: wl_data_offer::Event, data: &Offered, _: &Connection, _: &QueueHandle<Self>) {
        match e {
            wl_data_offer::Event::Offer { mime_type } => {
                if let Ok(mut m) = data.mimes.lock() {
                    m.push(mime_type);
                }
            }
            wl_data_offer::Event::Action { dnd_action: WEnum::Value(a) } => {
                if let Some(over) = s.over.as_mut().filter(|o| o.offer == *offer) {
                    over.action = if a.contains(DndAction::Move) { Action::Move } else { Action::Copy };
                    (s.tell)(Drag::Will { action: over.action });
                }
            }
            _ => {}
        }
    }
}

impl Dispatch<wl_registry::WlRegistry, GlobalListContents> for State {
    fn event(_: &mut Self, _: &wl_registry::WlRegistry, _: wl_registry::Event, _: &GlobalListContents, _: &Connection, _: &QueueHandle<Self>) {}
}

macro_rules! silent {
    ($($t:ty),*) => {$(impl Dispatch<$t, ()> for State {
        fn event(_: &mut Self, _: &$t, _: <$t as Proxy>::Event, _: &(), _: &Connection, _: &QueueHandle<Self>) {}
    })*};
}
silent!(WlDataDeviceManager, WlSeat);

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_program_that_never_answers_does_not_hold_the_window() {
        let mut fds = [0i32; 2];
        // SAFETY: two new descriptors, owned from here on.
        let (r, w) = unsafe {
            assert_eq!(libc::pipe2(fds.as_mut_ptr(), libc::O_CLOEXEC | libc::O_NONBLOCK), 0);
            (OwnedFd::from_raw_fd(fds[0]), OwnedFd::from_raw_fd(fds[1]))
        };
        let begun = Instant::now();
        assert!(read_all(&r, Duration::from_millis(80)).is_empty());
        assert!(begun.elapsed() < Duration::from_secs(2));
        // SAFETY: writes three bytes.
        unsafe { libc::write(w.as_raw_fd(), b"abc".as_ptr().cast(), 3) };
        drop(w);
        assert_eq!(read_all(&r, Duration::from_secs(1)), b"abc");
    }
}
