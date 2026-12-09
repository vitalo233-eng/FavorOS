//! FavorOS notification server: `org.freedesktop.Notifications` on the session bus.
//! The shell (compositor) talks to it through `/run/favor-notify.sock` (or
//! `$XDG_RUNTIME_DIR/favor-notify.sock`) with a line protocol:
//!   → `subscribe`                       ← stream of `show <json>` / `close <id>` / `dnd <0|1>`
//!   → `list`                            ← one `item <json>` per stored notification, then `end`
//!   → `dismiss <id>` | `action <id> <key>` | `clear` | `dnd on|off`   ← `ok`
//! JSON fields: id, app, icon, summary, body, actions [[key,label]…], urgency (0..2),
//! timeout_ms (-1 default, 0 never), time (unix seconds).

use std::collections::{HashMap, VecDeque};
use std::io::{BufRead, BufReader, Write};
use std::os::unix::net::{UnixListener, UnixStream};
use std::path::PathBuf;
use std::sync::{Arc, Mutex};
use zbus::object_server::SignalEmitter;
use zbus::zvariant::OwnedValue;

const HISTORY: usize = 50;

#[derive(Debug, Clone, PartialEq)]
pub struct Note {
    pub id: u32,
    pub app: String,
    pub icon: String,
    pub summary: String,
    pub body: String,
    pub actions: Vec<(String, String)>,
    pub urgency: u8,
    pub timeout_ms: i32,
    pub time: u64,
    /// System sound: "" (default), "none", "event:<theme name>" or "file:<path>".
    pub sound: String,
}

/// Programs that always play their own notification sound: the system one would double it.
const SELF_SOUNDING: [&str; 9] =
    ["telegram", "discord", "slack", "signal", "element", "teams", "skype", "whatsapp", "viber"];

/// What the system plays for a notification, from the hints of the spec (`suppress-sound`,
/// `sound-file`, `sound-name`) and the program.
fn sound_for(app: &str, hints: &HashMap<String, OwnedValue>) -> String {
    let flag = |k: &str| hints.get(k).and_then(|v| bool::try_from(v).ok()).unwrap_or(false);
    let text = |k: &str| hints.get(k).and_then(|v| <&str>::try_from(v).ok().map(str::to_string)).filter(|s| !s.is_empty());
    if flag("suppress-sound") {
        return "none".into();
    }
    if let Some(f) = text("sound-file") {
        return format!("file:{f}");
    }
    if let Some(n) = text("sound-name") {
        return format!("event:{n}");
    }
    let app = app.to_lowercase();
    if SELF_SOUNDING.iter().any(|s| app.contains(s)) {
        return "none".into();
    }
    String::new()
}

fn esc(s: &str) -> String {
    let mut o = String::with_capacity(s.len() + 2);
    o.push('"');
    for c in s.chars() {
        match c {
            '"' => o.push_str("\\\""),
            '\\' => o.push_str("\\\\"),
            '\n' => o.push_str("\\n"),
            '\r' => o.push_str("\\r"),
            '\t' => o.push_str("\\t"),
            c if (c as u32) < 0x20 => o.push_str(&format!("\\u{:04x}", c as u32)),
            c => o.push(c),
        }
    }
    o.push('"');
    o
}

impl Note {
    pub fn json(&self) -> String {
        let actions: Vec<String> = self.actions.iter().map(|(k, l)| format!("[{},{}]", esc(k), esc(l))).collect();
        format!(
            "{{\"id\":{},\"app\":{},\"icon\":{},\"summary\":{},\"body\":{},\"actions\":[{}],\"urgency\":{},\"timeout_ms\":{},\"time\":{},\"sound\":{}}}",
            self.id,
            esc(&self.app),
            esc(&self.icon),
            esc(&self.summary),
            esc(&self.body),
            actions.join(","),
            self.urgency,
            self.timeout_ms,
            self.time,
            esc(&self.sound)
        )
    }
}

/// Strips the small markup subset notifications may use (<b>, <i>, <a href>, &amp; …).
pub fn plain(body: &str) -> String {
    let mut out = String::new();
    let mut in_tag = false;
    for c in body.chars() {
        match c {
            '<' => in_tag = true,
            '>' if in_tag => in_tag = false,
            c if !in_tag => out.push(c),
            _ => {}
        }
    }
    out.replace("&lt;", "<").replace("&gt;", ">").replace("&quot;", "\"").replace("&apos;", "'").replace("&amp;", "&")
}

#[derive(Default)]
pub struct Store {
    pub next: u32,
    pub items: VecDeque<Note>,
    pub dnd: bool,
    pub subscribers: Vec<UnixStream>,
}

impl Store {
    pub fn add(&mut self, mut n: Note, replaces: u32) -> u32 {
        if replaces != 0 && self.items.iter().any(|i| i.id == replaces) {
            n.id = replaces;
            self.items.retain(|i| i.id != replaces);
        } else {
            self.next = self.next.wrapping_add(1).max(1);
            n.id = self.next;
        }
        let id = n.id;
        self.items.push_front(n.clone());
        self.items.truncate(HISTORY);
        // «Do not disturb» keeps critical ones.
        if !self.dnd || n.urgency >= 2 {
            self.broadcast(&format!("show {}", n.json()));
        }
        id
    }

    pub fn remove(&mut self, id: u32) -> bool {
        let before = self.items.len();
        self.items.retain(|i| i.id != id);
        let gone = self.items.len() != before;
        if gone {
            self.broadcast(&format!("close {id}"));
        }
        gone
    }

    fn broadcast(&mut self, line: &str) {
        self.subscribers.retain_mut(|s| writeln!(s, "{line}").is_ok());
    }
}

type Shared = Arc<Mutex<Store>>;

fn now() -> u64 {
    std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map(|d| d.as_secs()).unwrap_or(0)
}

struct Server {
    store: Shared,
}

#[zbus::interface(name = "org.freedesktop.Notifications")]
impl Server {
    #[allow(clippy::too_many_arguments)]
    async fn notify(
        &self,
        app_name: String,
        replaces_id: u32,
        app_icon: String,
        summary: String,
        body: String,
        actions: Vec<String>,
        hints: HashMap<String, OwnedValue>,
        expire_timeout: i32,
    ) -> u32 {
        let urgency = hints.get("urgency").and_then(|v| u8::try_from(v).ok()).unwrap_or(1);
        let icon = if app_icon.is_empty() {
            hints.get("desktop-entry").and_then(|v| <&str>::try_from(v).ok().map(str::to_string)).unwrap_or_default()
        } else {
            app_icon
        };
        let pairs: Vec<(String, String)> = actions.chunks(2).filter(|c| c.len() == 2).map(|c| (c[0].clone(), c[1].clone())).collect();
        let sound = sound_for(&app_name, &hints);
        let note = Note { id: 0, app: app_name, icon, summary, body: plain(&body), actions: pairs, urgency, timeout_ms: expire_timeout, time: now(), sound };
        self.store.lock().expect("store").add(note, replaces_id)
    }

    async fn close_notification(&self, id: u32, #[zbus(signal_emitter)] emitter: SignalEmitter<'_>) {
        let gone = self.store.lock().expect("store").remove(id);
        if gone {
            let _ = Self::notification_closed(&emitter, id, 3).await;
        }
    }

    fn get_capabilities(&self) -> Vec<String> {
        ["body", "actions", "body-markup", "icon-static", "persistence"].iter().map(|s| s.to_string()).collect()
    }

    fn get_server_information(&self) -> (String, String, String, String) {
        ("FavorOS".into(), "FavorOS".into(), env!("CARGO_PKG_VERSION").into(), "1.2".into())
    }

    #[zbus(signal)]
    async fn notification_closed(emitter: &SignalEmitter<'_>, id: u32, reason: u32) -> zbus::Result<()>;

    #[zbus(signal)]
    async fn action_invoked(emitter: &SignalEmitter<'_>, id: u32, action_key: &str) -> zbus::Result<()>;
}

/// `org.freedesktop.FileManager1`: «Show in folder» from browsers, mail clients, Flatpak apps
/// (through the portal) opens Files at the item, selected.
struct FileManager;

/// `file:///a%20b/c` → `/a b/c`.
fn uri_path(uri: &str) -> Option<PathBuf> {
    let rest = uri.strip_prefix("file://").unwrap_or(uri);
    let rest = rest.strip_prefix("localhost").unwrap_or(rest);
    if !rest.starts_with('/') {
        return None;
    }
    let bytes = rest.as_bytes();
    let mut out = Vec::with_capacity(bytes.len());
    let mut i = 0;
    while i < bytes.len() {
        if bytes[i] == b'%' && i + 2 < bytes.len() {
            if let Ok(v) = u8::from_str_radix(std::str::from_utf8(&bytes[i + 1..i + 3]).unwrap_or(""), 16) {
                out.push(v);
                i += 3;
                continue;
            }
        }
        out.push(bytes[i]);
        i += 1;
    }
    use std::os::unix::ffi::OsStringExt;
    Some(PathBuf::from(std::ffi::OsString::from_vec(out)))
}

fn files(args: &[&std::ffi::OsStr]) {
    // This server runs beside the compositor, not inside the session: Files needs the
    // compositor's socket named explicitly. The child is reaped (no zombies left behind).
    let child = std::process::Command::new("favor-files")
        .args(args)
        .env("XDG_RUNTIME_DIR", "/run/user/0")
        .env("WAYLAND_DISPLAY", "favor-0")
        .env("XDG_SESSION_TYPE", "wayland")
        .env("XDG_CURRENT_DESKTOP", "favor")
        .stdin(std::process::Stdio::null())
        .stdout(std::process::Stdio::null())
        .stderr(std::process::Stdio::null())
        .spawn();
    if let Ok(mut c) = child {
        std::thread::spawn(move || {
            let _ = c.wait();
        });
    }
}

#[zbus::interface(name = "org.freedesktop.FileManager1")]
impl FileManager {
    fn show_folders(&self, uris: Vec<String>, _startup_id: &str) {
        for p in uris.iter().filter_map(|u| uri_path(u)).take(4) {
            files(&[p.as_os_str()]);
        }
    }

    fn show_items(&self, uris: Vec<String>, _startup_id: &str) {
        for p in uris.iter().filter_map(|u| uri_path(u)).take(4) {
            files(&[std::ffi::OsStr::new("--select"), p.as_os_str()]);
        }
    }

    fn show_item_properties(&self, uris: Vec<String>, _startup_id: &str) {
        for p in uris.iter().filter_map(|u| uri_path(u)).take(1) {
            files(&[std::ffi::OsStr::new("--properties"), p.as_os_str()]);
        }
    }
}

pub fn socket_path() -> PathBuf {
    std::env::var_os("XDG_RUNTIME_DIR").map(PathBuf::from).unwrap_or_else(|| PathBuf::from("/run")).join("favor-notify.sock")
}

/// Handles one shell connection. `signal(id, kind, key)`: kind 0 closed-by-user, 1 action.
fn client(stream: UnixStream, store: Shared, signal: Arc<dyn Fn(u32, u8, String) + Send + Sync>) {
    let Ok(read) = stream.try_clone() else { return };
    let mut out = stream;
    for line in BufReader::new(read).lines().map_while(Result::ok) {
        let mut parts = line.trim().splitn(3, ' ');
        let cmd = parts.next().unwrap_or("");
        let reply = match cmd {
            "subscribe" => {
                let mut st = store.lock().expect("store");
                match out.try_clone() {
                    Ok(s) => {
                        st.subscribers.push(s);
                        format!("dnd {}", st.dnd as u8)
                    }
                    Err(e) => format!("error {e}"),
                }
            }
            "list" => {
                let st = store.lock().expect("store");
                let mut s: String = st.items.iter().map(|n| format!("item {}\n", n.json())).collect();
                s.push_str("end");
                s
            }
            "dismiss" => {
                let id: u32 = parts.next().and_then(|v| v.parse().ok()).unwrap_or(0);
                if store.lock().expect("store").remove(id) {
                    signal(id, 0, String::new());
                }
                "ok".into()
            }
            "action" => {
                let id: u32 = parts.next().and_then(|v| v.parse().ok()).unwrap_or(0);
                let key = parts.next().unwrap_or("default").to_string();
                signal(id, 1, key);
                if store.lock().expect("store").remove(id) {
                    signal(id, 0, String::new());
                }
                "ok".into()
            }
            "clear" => {
                let ids: Vec<u32> = store.lock().expect("store").items.iter().map(|n| n.id).collect();
                for id in ids {
                    store.lock().expect("store").remove(id);
                    signal(id, 0, String::new());
                }
                "ok".into()
            }
            "dnd" => {
                let on = parts.next() == Some("on");
                let mut st = store.lock().expect("store");
                st.dnd = on;
                st.broadcast(&format!("dnd {}", on as u8));
                "ok".into()
            }
            _ => "error unknown command".into(),
        };
        if writeln!(out, "{reply}").is_err() {
            break;
        }
    }
}

fn bus_name() -> String {
    // FAVOR_NOTIFY_NAME lets tests run beside another notification server.
    std::env::var("FAVOR_NOTIFY_NAME").unwrap_or_else(|_| "org.freedesktop.Notifications".into())
}

/// Serves the notification interface on one bus (same store everywhere).
fn serve(builder: zbus::blocking::connection::Builder<'_>, store: &Shared) -> zbus::Result<zbus::blocking::Connection> {
    let b = builder
        .serve_at("/org/freedesktop/Notifications", Server { store: store.clone() })?
        .name(bus_name())?;
    // Tests run beside a real session: only the notification name then.
    let b = if std::env::var_os("FAVOR_NOTIFY_NAME").is_none() {
        b.serve_at("/org/freedesktop/FileManager1", FileManager)?.name("org.freedesktop.FileManager1")?
    } else {
        b
    };
    b.build()
}

type Emitters = Arc<Mutex<Vec<(zbus::blocking::Connection, SignalEmitter<'static>)>>>;

fn add_emitter(emitters: &Emitters, conn: zbus::blocking::Connection) {
    let em = conn
        .object_server()
        .interface::<_, Server>("/org/freedesktop/Notifications")
        .ok()
        .map(|iface| iface.signal_emitter().to_owned());
    if let (Some(em), Ok(mut v)) = (em, emitters.lock()) {
        v.push((conn, em));
    }
}

/// Programs run as the desktop user and send their notifications to the user's own session bus
/// (`/run/user/<uid>/bus`, started by favor-init and open to root). The server answers there
/// too — with the same store, so the shell shows them all. New user buses (another person
/// signing in) are picked up within a few seconds.
fn serve_user_buses(store: Shared, emitters: Emitters) {
    // SAFETY: getuid is always safe.
    let me = unsafe { libc::getuid() };
    let mut served: HashMap<String, std::time::SystemTime> = HashMap::new();
    loop {
        for entry in std::fs::read_dir("/run/user").into_iter().flatten().flatten() {
            let uid = entry.file_name().to_string_lossy().into_owned();
            if uid.parse::<u32>().ok().is_none_or(|u| u == me) {
                continue;
            }
            let bus = entry.path().join("bus");
            // A restarted bus (new socket) needs a new connection.
            let Ok(created) = std::fs::metadata(&bus).and_then(|m| m.modified()) else { continue };
            if served.get(&uid) == Some(&created) {
                continue;
            }
            let addr = format!("unix:path={}", bus.display());
            match zbus::blocking::connection::Builder::address(addr.as_str()).and_then(|b| serve(b, &store)) {
                Ok(conn) => {
                    eprintln!("favor-notifyd: serving the session bus of uid {uid}");
                    add_emitter(&emitters, conn);
                    served.insert(uid, created);
                }
                Err(e) => eprintln!("favor-notifyd: user bus {uid}: {e}"),
            }
        }
        std::thread::sleep(std::time::Duration::from_secs(1));
    }
}

fn main() -> Result<(), Box<dyn std::error::Error>> {
    // Started on demand by a user's session bus while the system server runs: that one serves
    // this bus too (within a few seconds) and is the one the shell listens to — step aside.
    // SAFETY: getuid is always safe.
    if unsafe { libc::getuid() } != 0 && std::path::Path::new("/run/user/0/favor-notify.sock").exists() {
        return Ok(());
    }
    let store: Shared = Arc::default();
    let emitters: Emitters = Arc::default();
    let conn = serve(zbus::blocking::connection::Builder::session()?, &store)?;
    add_emitter(&emitters, conn);
    {
        let (store, emitters) = (store.clone(), emitters.clone());
        std::thread::spawn(move || serve_user_buses(store, emitters));
    }
    let signal_emitters = emitters.clone();
    let signal: Arc<dyn Fn(u32, u8, String) + Send + Sync> = Arc::new(move |id, kind, key| {
        let list: Vec<SignalEmitter<'static>> =
            signal_emitters.lock().map(|v| v.iter().map(|(_, e)| e.clone()).collect()).unwrap_or_default();
        for emitter in list {
            let _ = if kind == 1 {
                zbus::block_on(Server::action_invoked(&emitter, id, &key))
            } else {
                zbus::block_on(Server::notification_closed(&emitter, id, 2))
            };
        }
    });
    let path = socket_path();
    let _ = std::fs::remove_file(&path);
    let listener = UnixListener::bind(&path)?;
    use std::os::unix::fs::PermissionsExt;
    std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o600))?;
    for s in listener.incoming().flatten() {
        let (store, signal) = (store.clone(), signal.clone());
        std::thread::spawn(move || client(s, store, signal));
    }
    drop(emitters);
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn note(summary: &str, urgency: u8) -> Note {
        Note { id: 0, app: "App".into(), icon: String::new(), summary: summary.into(), body: "b".into(), actions: vec![], urgency, timeout_ms: -1, time: 1, sound: String::new() }
    }

    #[test]
    fn file_uris_to_paths() {
        assert_eq!(uri_path("file:///home/a%20b/c.txt"), Some(PathBuf::from("/home/a b/c.txt")));
        assert_eq!(uri_path("file://localhost/tmp/x"), Some(PathBuf::from("/tmp/x")));
        assert_eq!(uri_path("file:///%D0%A4%D0%B0%D0%B9%D0%BB"), Some(PathBuf::from("/Файл")));
        assert_eq!(uri_path("https://example.com"), None);
    }

    #[test]
    fn ids_replace_and_history() {
        let mut s = Store::default();
        let a = s.add(note("a", 1), 0);
        let b = s.add(note("b", 1), 0);
        assert_ne!(a, b);
        assert_eq!(s.add(note("a2", 1), a), a);
        assert_eq!(s.items.len(), 2);
        assert_eq!(s.items[0].summary, "a2");
        for i in 0..60 {
            s.add(note(&i.to_string(), 1), 0);
        }
        assert_eq!(s.items.len(), HISTORY);
        assert!(s.remove(s.items[0].id));
    }

    #[test]
    fn sound_from_hints_and_app() {
        let mut h: HashMap<String, OwnedValue> = HashMap::new();
        assert_eq!(sound_for("Firefox", &h), "");
        assert_eq!(sound_for("Telegram Desktop", &h), "none");
        h.insert("sound-name".into(), OwnedValue::try_from(zbus::zvariant::Value::from("bell")).unwrap());
        assert_eq!(sound_for("Firefox", &h), "event:bell");
        h.insert("suppress-sound".into(), OwnedValue::from(true));
        assert_eq!(sound_for("Firefox", &h), "none");
    }

    #[test]
    fn json_and_markup() {
        let mut n = note("Hi \"there\"", 2);
        n.body = plain("<b>Bold</b> &amp; <a href=\"x\">link</a>\nline");
        n.actions = vec![("open".into(), "Open".into())];
        let j = n.json();
        assert!(j.contains("\"summary\":\"Hi \\\"there\\\"\""));
        assert!(j.contains("\"body\":\"Bold & link\\nline\""));
        assert!(j.contains("\"actions\":[[\"open\",\"Open\"]]"));
    }

    #[test]
    fn socket_protocol() {
        let store: Shared = Arc::default();
        store.lock().unwrap().add(note("x", 1), 0);
        let (a, b) = UnixStream::pair().unwrap();
        let st = store.clone();
        let fired = Arc::new(Mutex::new(Vec::new()));
        let f2 = fired.clone();
        std::thread::spawn(move || client(b, st, Arc::new(move |id, k, key| f2.lock().unwrap().push((id, k, key)))));
        let mut w = a.try_clone().unwrap();
        let mut r = BufReader::new(a);
        writeln!(w, "list").unwrap();
        let mut l = String::new();
        r.read_line(&mut l).unwrap();
        assert!(l.starts_with("item {\"id\":1"));
        l.clear();
        r.read_line(&mut l).unwrap();
        assert_eq!(l.trim(), "end");
        writeln!(w, "action 1 open").unwrap();
        l.clear();
        r.read_line(&mut l).unwrap();
        assert_eq!(l.trim(), "ok");
        assert_eq!(fired.lock().unwrap()[0], (1, 1, "open".to_string()));
        assert!(store.lock().unwrap().items.is_empty());
    }
}
