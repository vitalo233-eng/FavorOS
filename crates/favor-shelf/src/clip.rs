//! The clipboard for files, pictures and text. On Wayland what is copied lives as long as the
//! program that offers it, so a small process stays behind with it until something else is copied.

use favor_config::tr;
use std::fs::File;
use std::io::{BufRead, BufReader, Read, Write};
use std::os::fd::{AsFd, FromRawFd, OwnedFd};
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use favor_fileops::clipboard::{encode_gnome_copied_files, encode_uri_list, parse_gnome_copied_files, parse_uri_list};

use wayland_client::globals::{registry_queue_init, GlobalListContents};
use wayland_client::protocol::{wl_registry, wl_seat};
use wayland_client::{event_created_child, Connection, Dispatch, Proxy, QueueHandle};
use wayland_protocols_wlr::data_control::v1::client::{
    zwlr_data_control_device_v1::{self, ZwlrDataControlDeviceV1},
    zwlr_data_control_manager_v1::ZwlrDataControlManagerV1,
    zwlr_data_control_offer_v1::{self, ZwlrDataControlOfferV1},
    zwlr_data_control_source_v1::{self, ZwlrDataControlSourceV1},
};

/// Argument of the process that stays behind; the kind of data follows.
pub const HOLD: &str = "--hold-clipboard";
const TEXT: [&str; 4] = ["text/plain;charset=utf-8", "UTF8_STRING", "text/plain", "STRING"];

const FILES: [&str; 2] = ["x-special/gnome-copied-files", "text/uri-list"];

/// Files, to be pasted in Files, a chat or a letter.
pub fn copy_files(paths: &[PathBuf]) -> Result<(), String> {
    copy("files", encode_uri_list(paths).as_bytes())
}

/// What is offered for a kind of data.
fn offers(kind: &str, data: Vec<u8>) -> Vec<(String, Arc<[u8]>)> {
    let data: Arc<[u8]> = data.into();
    match kind {
        "files" => {
            let paths = parse_uri_list(&String::from_utf8_lossy(&data));
            let names: Vec<_> = paths.iter().map(|p| p.to_string_lossy()).collect();
            let mut v = vec![
                (FILES[0].to_string(), encode_gnome_copied_files(&paths, false).into_bytes().into()),
                (FILES[1].to_string(), data),
            ];
            v.extend(TEXT.iter().map(|m| (m.to_string(), names.join("\n").into_bytes().into())));
            v
        }
        "text" => TEXT.iter().map(|m| (m.to_string(), data.clone())).collect(),
        mime => vec![(mime.to_string(), data)],
    }
}

/// `kind` is `files`, `text` or a type such as `image/png`. Waits until the desktop has it. The
/// program itself must answer to [`HOLD`] by calling [`hold`].
pub fn copy(kind: &str, data: &[u8]) -> Result<(), String> {
    use std::os::unix::process::CommandExt;
    let failed = |e: String| tr!("Не скопировано: {}", "Not copied: {}", "Не скопійовано: {}", e);
    let me = std::env::current_exe().map_err(|e| failed(e.to_string()))?;
    let mut child = Command::new(me)
        .args([HOLD, kind])
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .process_group(0)
        .spawn()
        .map_err(|e| failed(e.to_string()))?;
    if let Some(mut i) = child.stdin.take() {
        i.write_all(data).map_err(|e| failed(e.to_string()))?;
    }
    let mut said = String::new();
    if let Some(o) = child.stdout.take() {
        let _ = BufReader::new(o).read_line(&mut said);
    }
    // Collected when it ends, whenever that is.
    std::thread::spawn(move || drop(child.wait()));
    match said.trim() {
        "ok" => Ok(()),
        "" => Err(failed(tr!("буфер обмена недоступен", "the clipboard is not available", "буфер обміну недоступний"))),
        e => Err(failed(e.to_string())),
    }
}

/// The process that stays behind.
pub fn hold(kind: &str) -> Result<(), String> {
    let mut data = Vec::new();
    std::io::stdin().read_to_end(&mut data).map_err(|e| e.to_string())?;
    let done = own(offers(kind, data), || {
        println!("ok");
        let _ = std::io::stdout().flush();
        // Nobody listens any more; writing there later must not matter.
        // SAFETY: closes the standard output of this process.
        unsafe { libc::close(1) };
    });
    if let Err(e) = &done {
        println!("{}", e.replace('\n', " "));
    }
    done
}

type Mimes = Mutex<Vec<String>>;

#[derive(Default)]
struct Host {
    offers: Vec<(String, Arc<[u8]>)>,
    /// What is on the clipboard now, when it is somebody else's.
    there: Option<ZwlrDataControlOfferV1>,
    over: bool,
}

type Session = (Connection, wayland_client::EventQueue<Host>, ZwlrDataControlManagerV1, ZwlrDataControlDeviceV1);

fn session() -> Result<Session, String> {
    let conn = Connection::connect_to_env().map_err(|e| e.to_string())?;
    let (globals, queue) = registry_queue_init::<Host>(&conn).map_err(|e| e.to_string())?;
    let qh = queue.handle();
    let seat: wl_seat::WlSeat = globals.bind(&qh, 1..=1, ()).map_err(|e| e.to_string())?;
    let manager: ZwlrDataControlManagerV1 = globals.bind(&qh, 1..=2, ()).map_err(|e| e.to_string())?;
    let device = manager.get_data_device(&seat, &qh, ());
    Ok((conn, queue, manager, device))
}

fn own(offers: Vec<(String, Arc<[u8]>)>, ready: impl FnOnce()) -> Result<(), String> {
    let (_conn, mut queue, manager, device) = session()?;
    let source = manager.create_data_source(&queue.handle(), ());
    offers.iter().for_each(|(mime, _)| source.offer(mime.clone()));
    device.set_selection(Some(&source));
    let mut host = Host { offers, ..Default::default() };
    queue.roundtrip(&mut host).map_err(|e| e.to_string())?;
    ready();
    while !host.over {
        queue.blocking_dispatch(&mut host).map_err(|e| e.to_string())?;
    }
    Ok(())
}

/// Files copied in Files or another program; empty when there is something else. Waits for that
/// program: call it from a thread.
pub fn files() -> Result<Vec<PathBuf>, String> {
    let (conn, mut queue, _manager, _device) = session()?;
    let mut host = Host::default();
    // The first answer tells of the offer, the second of its types.
    for _ in 0..2 {
        queue.roundtrip(&mut host).map_err(|e| e.to_string())?;
    }
    let Some(offer) = host.there.take() else { return Ok(vec![]) };
    let mimes = offer.data::<Mimes>().and_then(|m| m.lock().ok().map(|m| m.clone())).unwrap_or_default();
    let Some(mime) = FILES.iter().find(|m| mimes.iter().any(|o| o == *m)) else { return Ok(vec![]) };
    let mut fds = [0; 2];
    // SAFETY: the two descriptors are new and belong to nobody else.
    let (from, to) = unsafe {
        if libc::pipe2(fds.as_mut_ptr(), libc::O_CLOEXEC) != 0 {
            return Err(std::io::Error::last_os_error().to_string());
        }
        (OwnedFd::from_raw_fd(fds[0]), OwnedFd::from_raw_fd(fds[1]))
    };
    offer.receive(mime.to_string(), to.as_fd());
    conn.flush().map_err(|e| e.to_string())?;
    drop(to);
    // A program that never answers must not hold the thread for ever.
    let (tx, rx) = std::sync::mpsc::channel();
    std::thread::spawn(move || {
        let mut raw = Vec::new();
        let _ = File::from(from).take(4 << 20).read_to_end(&mut raw);
        let _ = tx.send(raw);
    });
    let raw = rx.recv_timeout(Duration::from_secs(5)).map_err(|e| e.to_string())?;
    let text = String::from_utf8_lossy(&raw);
    let paths = if *mime == FILES[0] { parse_gnome_copied_files(&text).map(|f| f.paths).unwrap_or_default() } else { parse_uri_list(&text) };
    Ok(paths.into_iter().filter(|p| Path::is_absolute(p)).collect())
}

impl Dispatch<ZwlrDataControlSourceV1, ()> for Host {
    fn event(host: &mut Self, _: &ZwlrDataControlSourceV1, event: zwlr_data_control_source_v1::Event, _: &(), _: &Connection, _: &QueueHandle<Self>) {
        match event {
            zwlr_data_control_source_v1::Event::Send { fd, mime_type } => {
                let Some((_, data)) = host.offers.iter().find(|(m, _)| *m == mime_type) else { return };
                let data = data.clone();
                // A program that reads slowly does not hold the others.
                std::thread::spawn(move || drop(File::from(fd).write_all(&data)));
            }
            zwlr_data_control_source_v1::Event::Cancelled => host.over = true,
            _ => {}
        }
    }
}

impl Dispatch<ZwlrDataControlDeviceV1, ()> for Host {
    fn event(host: &mut Self, _: &ZwlrDataControlDeviceV1, event: zwlr_data_control_device_v1::Event, _: &(), _: &Connection, _: &QueueHandle<Self>) {
        use zwlr_data_control_device_v1::Event;
        match event {
            Event::Selection { id } => {
                if let Some(old) = std::mem::replace(&mut host.there, id) {
                    old.destroy();
                }
            }
            Event::PrimarySelection { id: Some(o) } => o.destroy(),
            Event::Finished => host.over = true,
            _ => {}
        }
    }

    event_created_child!(Host, ZwlrDataControlDeviceV1, [
        zwlr_data_control_device_v1::EVT_DATA_OFFER_OPCODE => (ZwlrDataControlOfferV1, Mimes::default()),
    ]);
}

impl Dispatch<ZwlrDataControlOfferV1, Mimes> for Host {
    fn event(_: &mut Self, _: &ZwlrDataControlOfferV1, event: zwlr_data_control_offer_v1::Event, mimes: &Mimes, _: &Connection, _: &QueueHandle<Self>) {
        if let (zwlr_data_control_offer_v1::Event::Offer { mime_type }, Ok(mut m)) = (event, mimes.lock()) {
            m.push(mime_type);
        }
    }
}

impl Dispatch<wl_registry::WlRegistry, GlobalListContents> for Host {
    fn event(_: &mut Self, _: &wl_registry::WlRegistry, _: wl_registry::Event, _: &GlobalListContents, _: &Connection, _: &QueueHandle<Self>) {}
}

wayland_client::delegate_noop!(Host: ignore wl_seat::WlSeat);
wayland_client::delegate_noop!(Host: ZwlrDataControlManagerV1);

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn files_are_offered_in_every_form() {
        let paths = vec![PathBuf::from("/a b/й\n.txt"), PathBuf::from("/c")];
        let v = offers("files", encode_uri_list(&paths).into_bytes());
        let of = |m: &str| String::from_utf8(v.iter().find(|(k, _)| k == m).unwrap().1.to_vec()).unwrap();
        assert_eq!(parse_uri_list(&of("text/uri-list")), paths);
        let f = parse_gnome_copied_files(&of("x-special/gnome-copied-files")).unwrap();
        assert!(!f.cut && f.paths == paths);
        assert!(of("text/plain").ends_with("/c"));
        assert_eq!(offers("image/png", vec![1]).len(), 1);
    }
}
