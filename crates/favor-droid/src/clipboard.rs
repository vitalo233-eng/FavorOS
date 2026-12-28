//! The clipboard of the desktop, shared with Android. The compositor tells about every new text
//! (`wlr-data-control`), so nothing is asked in a loop.

use std::fs::File;
use std::io::{Read, Write};
use std::os::fd::{AsFd, FromRawFd, OwnedFd};
use std::os::unix::net::UnixStream;
use std::path::Path;
use std::sync::{Arc, Mutex};
use std::thread;
use std::time::Duration;

use wayland_client::globals::{registry_queue_init, GlobalListContents};
use wayland_client::protocol::{wl_registry, wl_seat};
use wayland_client::{event_created_child, Connection, Dispatch, Proxy, QueueHandle};
use wayland_protocols_wlr::data_control::v1::client::{
    zwlr_data_control_device_v1::{self, ZwlrDataControlDeviceV1},
    zwlr_data_control_manager_v1::ZwlrDataControlManagerV1,
    zwlr_data_control_offer_v1::{self, ZwlrDataControlOfferV1},
    zwlr_data_control_source_v1::{self, ZwlrDataControlSourceV1},
};

use crate::access;
use crate::config::UserPaths;

const TEXT: [&str; 4] = ["text/plain;charset=utf-8", "UTF8_STRING", "text/plain", "STRING"];
/// Longer texts stay on their side.
const MAX_TEXT: u64 = 4 << 20;

#[derive(Clone)]
struct Link {
    conn: Connection,
    qh: QueueHandle<Host>,
    manager: ZwlrDataControlManagerV1,
    device: ZwlrDataControlDeviceV1,
}

#[derive(Default)]
pub struct Clipboard {
    text: Arc<Mutex<String>>,
    link: Mutex<Option<Link>>,
}

impl Clipboard {
    pub fn text(&self) -> String {
        self.text.lock().map(|t| t.clone()).unwrap_or_default()
    }

    /// A text copied in Android, now on the desktop.
    pub fn set(&self, text: String) {
        if text.len() as u64 > MAX_TEXT {
            return;
        }
        if let Ok(mut t) = self.text.lock() {
            t.clone_from(&text);
        }
        let Some(link) = self.link.lock().ok().and_then(|l| l.clone()) else { return };
        let source = link.manager.create_data_source(&link.qh, Arc::from(text));
        for mime in TEXT {
            source.offer(mime.to_string());
        }
        link.device.set_selection(Some(&source));
        let _ = link.conn.flush();
    }

    /// Follows the desktop's clipboard, and again after the desktop was started anew.
    pub fn follow(self: Arc<Self>, paths: Arc<UserPaths>) {
        thread::spawn(move || loop {
            if let Err(e) = self.session(&paths) {
                eprintln!("[favor-droid] clipboard: {e}");
            }
            if let Ok(mut link) = self.link.lock() {
                *link = None;
            }
            thread::sleep(Duration::from_secs(5));
        });
    }

    fn session(&self, paths: &UserPaths) -> Result<(), String> {
        let socket = format!("/run/user/{}/wayland-0", paths.uid);
        let stream = access::as_user(paths, || UnixStream::connect(Path::new(&socket))).map_err(|e| e.to_string())?;
        let conn = Connection::from_socket(stream).map_err(|e| e.to_string())?;
        let (globals, mut queue) = registry_queue_init::<Host>(&conn).map_err(|e| e.to_string())?;
        let qh = queue.handle();
        let seat: wl_seat::WlSeat = globals.bind(&qh, 1..=1, ()).map_err(|e| e.to_string())?;
        let manager: ZwlrDataControlManagerV1 = globals.bind(&qh, 1..=2, ()).map_err(|e| e.to_string())?;
        let device = manager.get_data_device(&seat, &qh, ());
        if let Ok(mut link) = self.link.lock() {
            *link = Some(Link { conn: conn.clone(), qh, manager, device });
        }
        let mut host = Host { text: self.text.clone(), gone: false };
        while !host.gone {
            queue.blocking_dispatch(&mut host).map_err(|e| e.to_string())?;
        }
        Ok(())
    }
}

struct Host {
    text: Arc<Mutex<String>>,
    gone: bool,
}

type Mimes = Mutex<Vec<String>>;

fn pipe() -> Option<(OwnedFd, OwnedFd)> {
    let mut fds = [0; 2];
    // SAFETY: the two descriptors are new and belong to nobody else.
    unsafe {
        (libc::pipe2(fds.as_mut_ptr(), libc::O_CLOEXEC) == 0)
            .then(|| (OwnedFd::from_raw_fd(fds[0]), OwnedFd::from_raw_fd(fds[1])))
    }
}

/// The best kind of text among those offered.
fn text_kind(offered: &[String]) -> Option<&'static str> {
    // Passwords stay out of Android: its programs may read the clipboard.
    if offered.iter().any(|o| o == "x-kde-passwordManagerHint" || o == "application/x-favor-sensitive") {
        return None;
    }
    TEXT.into_iter().find(|t| offered.iter().any(|o| o == t))
}

impl Dispatch<ZwlrDataControlDeviceV1, ()> for Host {
    fn event(
        host: &mut Self,
        _: &ZwlrDataControlDeviceV1,
        event: zwlr_data_control_device_v1::Event,
        _: &(),
        conn: &Connection,
        _: &QueueHandle<Self>,
    ) {
        use zwlr_data_control_device_v1::Event;
        match event {
            Event::Selection { id: Some(offer) } => {
                let kind = offer.data::<Mimes>().and_then(|m| m.lock().ok().and_then(|m| text_kind(&m)));
                let (Some(kind), Some((from, to))) = (kind, pipe()) else {
                    offer.destroy();
                    return;
                };
                offer.receive(kind.to_string(), to.as_fd());
                let _ = conn.flush();
                drop(to);
                let text = host.text.clone();
                // Apart from the queue: the text may come from ourselves, or slowly.
                thread::spawn(move || {
                    let mut raw = Vec::new();
                    let read = File::from(from).take(MAX_TEXT + 1).read_to_end(&mut raw);
                    offer.destroy();
                    if read.is_ok() && !raw.is_empty() && raw.len() as u64 <= MAX_TEXT {
                        if let Ok(mut t) = text.lock() {
                            *t = String::from_utf8_lossy(&raw).into_owned();
                        }
                    }
                });
            }
            Event::PrimarySelection { id: Some(offer) } => offer.destroy(),
            Event::Finished => host.gone = true,
            _ => {}
        }
    }

    event_created_child!(Host, ZwlrDataControlDeviceV1, [
        zwlr_data_control_device_v1::EVT_DATA_OFFER_OPCODE => (ZwlrDataControlOfferV1, Mimes::default()),
    ]);
}

impl Dispatch<ZwlrDataControlOfferV1, Mimes> for Host {
    fn event(
        _: &mut Self,
        _: &ZwlrDataControlOfferV1,
        event: zwlr_data_control_offer_v1::Event,
        mimes: &Mimes,
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
        if let (zwlr_data_control_offer_v1::Event::Offer { mime_type }, Ok(mut m)) = (event, mimes.lock()) {
            m.push(mime_type);
        }
    }
}

impl Dispatch<ZwlrDataControlSourceV1, Arc<str>> for Host {
    fn event(
        _: &mut Self,
        source: &ZwlrDataControlSourceV1,
        event: zwlr_data_control_source_v1::Event,
        text: &Arc<str>,
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
        match event {
            zwlr_data_control_source_v1::Event::Send { fd, .. } => {
                let text = text.clone();
                thread::spawn(move || {
                    let _ = File::from(fd).write_all(text.as_bytes());
                });
            }
            zwlr_data_control_source_v1::Event::Cancelled => source.destroy(),
            _ => {}
        }
    }
}

impl Dispatch<wl_registry::WlRegistry, GlobalListContents> for Host {
    fn event(
        _: &mut Self,
        _: &wl_registry::WlRegistry,
        _: wl_registry::Event,
        _: &GlobalListContents,
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
    }
}

wayland_client::delegate_noop!(Host: ignore wl_seat::WlSeat);
wayland_client::delegate_noop!(Host: ZwlrDataControlManagerV1);

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn takes_the_best_text_and_no_pictures() {
        let kinds = |k: &[&str]| k.iter().map(|s| s.to_string()).collect::<Vec<_>>();
        assert_eq!(text_kind(&kinds(&["STRING", "text/plain;charset=utf-8"])), Some("text/plain;charset=utf-8"));
        assert_eq!(text_kind(&kinds(&["image/png"])), None);
    }
}
