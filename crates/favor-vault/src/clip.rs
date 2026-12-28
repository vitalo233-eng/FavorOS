//! Copying. A secret goes to the clipboard with the mark of password managers, so the clipboard
//! history, paired devices and others that know the mark leave it alone, and it is taken back
//! after a while. The window's own clipboard cannot do either.

use std::fs::File;
use std::io::Write;
use std::os::fd::{AsRawFd, FromRawFd, OwnedFd};
use std::sync::Arc;
use std::time::{Duration, Instant};

use wayland_client::globals::{registry_queue_init, GlobalListContents};
use wayland_client::protocol::{wl_registry, wl_seat};
use wayland_client::{event_created_child, Connection, Dispatch, EventQueue, QueueHandle};
use wayland_protocols_wlr::data_control::v1::client::{
    zwlr_data_control_device_v1::{self, ZwlrDataControlDeviceV1},
    zwlr_data_control_manager_v1::ZwlrDataControlManagerV1,
    zwlr_data_control_offer_v1::ZwlrDataControlOfferV1,
    zwlr_data_control_source_v1::{self, ZwlrDataControlSourceV1},
};
use zeroize::Zeroizing;

const TEXT: [&str; 5] = ["text/plain;charset=utf-8", "text/plain", "UTF8_STRING", "STRING", "TEXT"];
/// The marks favor-comp and most clipboard managers know.
pub const MARKS: [&str; 2] = ["x-kde-passwordManagerHint", "application/x-favor-sensitive"];

/// How a copied text ended.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum End {
    /// Taken back by us.
    Cleared,
    /// Something else was copied after it.
    Replaced,
}

/// A text of ours in the clipboard. Dropped or told to, it is taken back if it is still there.
pub struct Copied {
    wake: Option<OwnedFd>,
    thread: Option<std::thread::JoinHandle<()>>,
}

impl Copied {
    pub fn clear(mut self) {
        self.finish();
    }

    fn finish(&mut self) {
        // Closing the pipe wakes the thread.
        self.wake = None;
        if let Some(t) = self.thread.take() {
            let _ = t.join();
        }
    }
}

impl Drop for Copied {
    fn drop(&mut self) {
        self.finish();
    }
}

struct Host {
    text: Arc<Zeroizing<String>>,
    replaced: bool,
}

fn pipe() -> std::io::Result<(OwnedFd, OwnedFd)> {
    let mut fds = [0; 2];
    // SAFETY: two new descriptors that belong to nobody else.
    unsafe {
        if libc::pipe2(fds.as_mut_ptr(), libc::O_CLOEXEC) != 0 {
            return Err(std::io::Error::last_os_error());
        }
        Ok((OwnedFd::from_raw_fd(fds[0]), OwnedFd::from_raw_fd(fds[1])))
    }
}

/// Copies `text`; `after`: a secret, marked and taken back after that time. `done` hears whether it
/// worked (from another thread) and `end` how it ended.
pub fn copy(text: Zeroizing<String>, after: Option<Duration>, done: impl FnOnce(Result<(), String>) + Send + 'static, end: impl FnOnce(End) + Send + 'static) -> std::io::Result<Copied> {
    copy_on(Connection::connect_to_env, text, after, done, end)
}

fn copy_on<E: std::fmt::Display>(
    connect: impl FnOnce() -> Result<Connection, E> + Send + 'static,
    text: Zeroizing<String>,
    after: Option<Duration>,
    done: impl FnOnce(Result<(), String>) + Send + 'static,
    end: impl FnOnce(End) + Send + 'static,
) -> std::io::Result<Copied> {
    let (wait, wake) = pipe()?;
    let thread = std::thread::Builder::new().name("clipboard".into()).spawn(move || {
        let begun = connect().map_err(|e| e.to_string()).and_then(|c| begin(c, text, after.is_some()));
        match begun {
            Ok(mut on) => {
                done(Ok(()));
                end(on.keep(after, &wait));
            }
            Err(e) => done(Err(e)),
        }
    })?;
    Ok(Copied { wake: Some(wake), thread: Some(thread) })
}

struct On {
    conn: Connection,
    queue: EventQueue<Host>,
    host: Host,
    device: ZwlrDataControlDeviceV1,
}

fn begin(conn: Connection, text: Zeroizing<String>, secret: bool) -> Result<On, String> {
    let (globals, mut queue) = registry_queue_init::<Host>(&conn).map_err(|e| e.to_string())?;
    let qh = queue.handle();
    let seat: wl_seat::WlSeat = globals.bind(&qh, 1..=1, ()).map_err(|e| e.to_string())?;
    let manager: ZwlrDataControlManagerV1 = globals.bind(&qh, 1..=2, ()).map_err(|e| e.to_string())?;
    let device = manager.get_data_device(&seat, &qh, ());
    let source = manager.create_data_source(&qh, ());
    for mime in TEXT.iter().chain(MARKS.iter().filter(|_| secret)) {
        source.offer(mime.to_string());
    }
    device.set_selection(Some(&source));
    let mut host = Host { text: Arc::new(text), replaced: false };
    queue.roundtrip(&mut host).map_err(|e| e.to_string())?;
    Ok(On { conn, queue, host, device })
}

impl On {
    fn keep(&mut self, after: Option<Duration>, wake: &OwnedFd) -> End {
        let until = after.map(|a| Instant::now() + a);
        loop {
            if self.queue.dispatch_pending(&mut self.host).is_err() || self.host.replaced {
                return End::Replaced;
            }
            let _ = self.conn.flush();
            let left = until.map(|u| u.saturating_duration_since(Instant::now()));
            if left == Some(Duration::ZERO) {
                return self.take_back();
            }
            let Some(guard) = self.queue.prepare_read() else { continue };
            let mut fds = [
                libc::pollfd { fd: guard.connection_fd().as_raw_fd(), events: libc::POLLIN, revents: 0 },
                libc::pollfd { fd: wake.as_raw_fd(), events: libc::POLLIN, revents: 0 },
            ];
            let ms = left.map_or(-1, |l| l.as_millis().min(i32::MAX as u128) as i32 + 1);
            // SAFETY: two valid entries.
            unsafe { libc::poll(fds.as_mut_ptr(), 2, ms) };
            if fds[1].revents != 0 {
                drop(guard);
                return self.take_back();
            }
            if fds[0].revents != 0 && guard.read().is_err() {
                return End::Replaced;
            }
        }
    }

    fn take_back(&mut self) -> End {
        // Something copied at this very moment is not ours to remove.
        if self.queue.roundtrip(&mut self.host).is_err() || self.host.replaced {
            return End::Replaced;
        }
        self.device.set_selection(None);
        let _ = self.queue.roundtrip(&mut self.host);
        End::Cleared
    }
}

impl Dispatch<ZwlrDataControlSourceV1, ()> for Host {
    fn event(host: &mut Self, source: &ZwlrDataControlSourceV1, event: zwlr_data_control_source_v1::Event, _: &(), _: &Connection, _: &QueueHandle<Self>) {
        match event {
            zwlr_data_control_source_v1::Event::Send { fd, mime_type } => {
                let mark = MARKS.contains(&mime_type.as_str());
                let text = host.text.clone();
                // A program may read slowly; a mark says only that it is one.
                std::thread::spawn(move || {
                    let _ = File::from(fd).write_all(if mark { b"secret" } else { text.as_bytes() });
                });
            }
            zwlr_data_control_source_v1::Event::Cancelled => {
                source.destroy();
                host.replaced = true;
            }
            _ => {}
        }
    }
}

impl Dispatch<ZwlrDataControlDeviceV1, ()> for Host {
    fn event(_: &mut Self, _: &ZwlrDataControlDeviceV1, event: zwlr_data_control_device_v1::Event, _: &(), _: &Connection, _: &QueueHandle<Self>) {
        use zwlr_data_control_device_v1::Event;
        match event {
            Event::Selection { id: Some(o) } | Event::PrimarySelection { id: Some(o) } => o.destroy(),
            _ => {}
        }
    }

    event_created_child!(Host, ZwlrDataControlDeviceV1, [
        zwlr_data_control_device_v1::EVT_DATA_OFFER_OPCODE => (ZwlrDataControlOfferV1, ()),
    ]);
}

impl Dispatch<wl_registry::WlRegistry, GlobalListContents> for Host {
    fn event(_: &mut Self, _: &wl_registry::WlRegistry, _: wl_registry::Event, _: &GlobalListContents, _: &Connection, _: &QueueHandle<Self>) {}
}

wayland_client::delegate_noop!(Host: ignore wl_seat::WlSeat);
wayland_client::delegate_noop!(Host: ignore ZwlrDataControlOfferV1);
wayland_client::delegate_noop!(Host: ZwlrDataControlManagerV1);

#[cfg(test)]
mod tests {
    //! Against a small compositor of our own that knows only this protocol.
    use super::*;
    use std::os::fd::AsFd;
    use std::io::Read;
    use std::os::unix::net::UnixStream;
    use std::sync::mpsc;
    use std::sync::Mutex;
    use wayland_protocols_wlr::data_control::v1::server as srv;
    use wayland_server::protocol::wl_seat as srv_seat;
    use wayland_server::{Client, DataInit, Display, DisplayHandle, GlobalDispatch, New};

    type Source = srv::zwlr_data_control_source_v1::ZwlrDataControlSourceV1;

    #[derive(Default)]
    struct Comp {
        mimes: Vec<String>,
        selection: Option<Source>,
        sets: Vec<bool>,
    }

    impl GlobalDispatch<srv_seat::WlSeat, ()> for Comp {
        fn bind(_: &mut Self, _: &DisplayHandle, _: &Client, r: New<srv_seat::WlSeat>, _: &(), d: &mut DataInit<'_, Self>) {
            d.init(r, ());
        }
    }
    impl wayland_server::Dispatch<srv_seat::WlSeat, ()> for Comp {
        fn request(_: &mut Self, _: &Client, _: &srv_seat::WlSeat, _: srv_seat::Request, _: &(), _: &DisplayHandle, _: &mut DataInit<'_, Self>) {}
    }
    type Manager = srv::zwlr_data_control_manager_v1::ZwlrDataControlManagerV1;
    impl GlobalDispatch<Manager, ()> for Comp {
        fn bind(_: &mut Self, _: &DisplayHandle, _: &Client, r: New<Manager>, _: &(), d: &mut DataInit<'_, Self>) {
            d.init(r, ());
        }
    }
    impl wayland_server::Dispatch<Manager, ()> for Comp {
        fn request(_: &mut Self, _: &Client, _: &Manager, req: srv::zwlr_data_control_manager_v1::Request, _: &(), _: &DisplayHandle, d: &mut DataInit<'_, Self>) {
            use srv::zwlr_data_control_manager_v1::Request;
            match req {
                Request::CreateDataSource { id } => {
                    d.init(id, ());
                }
                Request::GetDataDevice { id, .. } => {
                    d.init(id, ());
                }
                _ => {}
            }
        }
    }
    impl wayland_server::Dispatch<Source, ()> for Comp {
        fn request(c: &mut Self, _: &Client, _: &Source, req: srv::zwlr_data_control_source_v1::Request, _: &(), _: &DisplayHandle, _: &mut DataInit<'_, Self>) {
            if let srv::zwlr_data_control_source_v1::Request::Offer { mime_type } = req {
                c.mimes.push(mime_type);
            }
        }
    }
    type Device = srv::zwlr_data_control_device_v1::ZwlrDataControlDeviceV1;
    impl wayland_server::Dispatch<Device, ()> for Comp {
        fn request(c: &mut Self, _: &Client, _: &Device, req: srv::zwlr_data_control_device_v1::Request, _: &(), _: &DisplayHandle, _: &mut DataInit<'_, Self>) {
            if let srv::zwlr_data_control_device_v1::Request::SetSelection { source } = req {
                c.sets.push(source.is_some());
                c.selection = source;
            }
        }
    }

    struct Fake {
        comp: Arc<Mutex<Comp>>,
        stop: Arc<std::sync::atomic::AtomicBool>,
        client: Option<UnixStream>,
    }

    impl Fake {
        fn new() -> Self {
            let mut display = Display::<Comp>::new().unwrap();
            let dh = display.handle();
            dh.create_global::<Comp, srv_seat::WlSeat, _>(1, ());
            dh.create_global::<Comp, Manager, _>(2, ());
            let (a, b) = UnixStream::pair().unwrap();
            display.handle().insert_client(a, Arc::new(())).unwrap();
            let comp = Arc::new(Mutex::new(Comp::default()));
            let stop = Arc::new(std::sync::atomic::AtomicBool::new(false));
            let (c, s) = (comp.clone(), stop.clone());
            std::thread::spawn(move || {
                while !s.load(std::sync::atomic::Ordering::Relaxed) {
                    let _ = display.dispatch_clients(&mut c.lock().unwrap());
                    let _ = display.flush_clients();
                    std::thread::sleep(Duration::from_millis(2));
                }
            });
            Self { comp, stop, client: Some(b) }
        }

        fn copy(&mut self, text: &str, after: Option<Duration>) -> (Copied, mpsc::Receiver<Result<(), String>>, mpsc::Receiver<End>) {
            let sock = self.client.take().unwrap();
            let (d, done) = mpsc::channel();
            let (e, end) = mpsc::channel();
            let c = copy_on(move || Connection::from_socket(sock), Zeroizing::new(text.into()), after, move |r| { let _ = d.send(r); }, move |x| { let _ = e.send(x); }).unwrap();
            (c, done, end)
        }

        fn paste(&self, mime: &str) -> String {
            let (r, w) = pipe().unwrap();
            self.comp.lock().unwrap().selection.as_ref().unwrap().send(mime.into(), w.as_fd());
            drop(w);
            let mut s = String::new();
            File::from(r).read_to_string(&mut s).unwrap();
            s
        }
    }

    impl Drop for Fake {
        fn drop(&mut self) {
            self.stop.store(true, std::sync::atomic::Ordering::Relaxed);
        }
    }

    const LONG: Duration = Duration::from_secs(5);

    #[test]
    fn a_secret_is_marked_pasted_and_taken_back() {
        let mut f = Fake::new();
        let (_c, done, end) = f.copy("pass word", Some(Duration::from_millis(400)));
        done.recv_timeout(LONG).unwrap().unwrap();
        assert!(MARKS.iter().all(|m| f.comp.lock().unwrap().mimes.iter().any(|x| x == m)));
        assert_eq!(f.paste("text/plain;charset=utf-8"), "pass word");
        assert_eq!(f.paste(MARKS[0]), "secret");
        assert_eq!(end.recv_timeout(LONG).unwrap(), End::Cleared);
        assert_eq!(f.comp.lock().unwrap().sets, [true, false]);
    }

    #[test]
    fn what_was_copied_after_it_stays() {
        let mut f = Fake::new();
        let (c, done, end) = f.copy("secret", Some(Duration::from_secs(60)));
        done.recv_timeout(LONG).unwrap().unwrap();
        f.comp.lock().unwrap().selection.take().unwrap().cancelled();
        assert_eq!(end.recv_timeout(LONG).unwrap(), End::Replaced);
        drop(c);
        assert_eq!(f.comp.lock().unwrap().sets, [true]);
    }

    #[test]
    fn locking_takes_it_back_at_once_and_a_name_is_not_marked() {
        let mut f = Fake::new();
        let (c, done, end) = f.copy("alex", None);
        done.recv_timeout(LONG).unwrap().unwrap();
        assert!(!f.comp.lock().unwrap().mimes.iter().any(|x| MARKS.contains(&x.as_str())));
        c.clear();
        assert_eq!(end.recv_timeout(LONG).unwrap(), End::Cleared);
        assert_eq!(f.comp.lock().unwrap().sets, [true, false]);
    }

    #[test]
    fn without_a_desktop_it_says_so() {
        let (d, done) = mpsc::channel();
        let c = copy_on(|| Err::<Connection, _>("no desktop"), Zeroizing::new("x".into()), None, move |r| { let _ = d.send(r); }, |_| ()).unwrap();
        assert!(done.recv_timeout(LONG).unwrap().is_err());
        drop(c);
    }
}
