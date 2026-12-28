//! FavorOS notification server: `org.freedesktop.Notifications` on the session bus.
//! The shell (compositor) talks to it through `/run/favor-notify.sock` (or
//! `$XDG_RUNTIME_DIR/favor-notify.sock`) with a line protocol:
//!   → `subscribe`                       ← stream of `show <json>` / `close <id>` / `dnd <0|1>`
//!   → `list`                            ← one `item <json>` per stored notification, then `end`
//!   → `dismiss <id>` | `expire <id>` | `clear` | `dnd on|off`         ← `ok`
//!   ← also `awake <json>` (who keeps the screen on), `lock`, `activity`
//!   → `locked <0|1>`, `used` (the person is at the computer)          ← `ok`
//!   → `token <id> <activation token>`, then `action <id> <key>`       ← `ok`
//!   → `reply <id> <text>`: an answer typed into the note               ← `ok`
//!   ← `open <json>`: the note was used and its program is gone, the shell starts it
//! JSON fields: id, app, icon, summary, body, actions [[key,label]…], urgency (0..2),
//! timeout_ms (-1 default, 0 never), time (unix seconds), image (a file: a face, a cover),
//! desktop (the program's desktop id), value (progress 0..100, -1 none), transient, resident,
//! reply_hint (what stands in the empty field of an `inline-reply` action).

mod awake;

use std::collections::{HashMap, VecDeque};
use std::io::{BufRead, BufReader, Write};
use std::os::unix::net::UnixStream;
use std::path::PathBuf;
use std::sync::{Arc, Mutex};
use zbus::object_server::SignalEmitter;
use zbus::zvariant::OwnedValue;

const HISTORY: usize = 50;
/// A program that says the same twice within this time says it once: Steam and others announce
/// one event from two of their parts, or both directly and through the portal.
const SAME_WITHIN: std::time::Duration = std::time::Duration::from_secs(3);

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
    /// A picture of its own (a face, an album cover), as a file.
    pub image: String,
    /// The program's desktop id (`desktop-entry`), when it told it.
    pub desktop: String,
    /// Progress in percent, -1 = none.
    pub value: i32,
    /// Only a banner: not kept in the list.
    pub transient: bool,
    /// Stays after one of its actions was used.
    pub resident: bool,
    /// What the empty field of an answer says.
    pub reply_hint: String,
    /// A later note of the program with the same tag takes this one's place.
    pub tag: String,
    /// The bus and the connection it came from.
    pub from: (usize, String),
    pub at: std::time::Instant,
}

type Hints = HashMap<String, OwnedValue>;

fn hint_text(hints: &Hints, keys: &[&str]) -> String {
    keys.iter()
        .find_map(|k| hints.get(*k).and_then(|v| <&str>::try_from(v).ok()).filter(|s| !s.is_empty()))
        .unwrap_or_default()
        .to_string()
}

fn hint_flag(hints: &Hints, key: &str) -> bool {
    hints.get(key).and_then(|v| bool::try_from(v).ok()).unwrap_or(false)
}

/// Programs send numbers in whatever integer type is at hand.
fn hint_number(hints: &Hints, key: &str) -> Option<i32> {
    let v = hints.get(key)?;
    i32::try_from(v)
        .ok()
        .or_else(|| u32::try_from(v).ok().and_then(|n| i32::try_from(n).ok()))
        .or_else(|| u8::try_from(v).ok().map(i32::from))
        .or_else(|| i64::try_from(v).ok().and_then(|n| i32::try_from(n).ok()))
        .or_else(|| f64::try_from(v).ok().map(|n| n as i32))
}

/// Pictures come as raw pixels; the shell reads files.
const PICTURE_SIDE: usize = 512;

/// `(width, height, rowstride, has alpha, bits, channels, pixels)` → RGBA, at most
/// `PICTURE_SIDE` a side. `None` for anything that does not add up.
fn picture_rgba(w: i32, h: i32, stride: i32, bits: i32, channels: i32, data: &[u8]) -> Option<(u32, u32, Vec<u8>)> {
    let (w, h, stride, ch) =
        (usize::try_from(w).ok()?, usize::try_from(h).ok()?, usize::try_from(stride).ok()?, usize::try_from(channels).ok()?);
    if bits != 8 || !(3..=4).contains(&ch) || w == 0 || h == 0 || w > 8192 || h > 8192 || stride < w * ch {
        return None;
    }
    // The last row may come without its padding.
    if data.len() < stride * (h - 1) + w * ch {
        return None;
    }
    let step = w.max(h).div_ceil(PICTURE_SIDE);
    let (ow, oh) = ((w / step).max(1), (h / step).max(1));
    let mut out = Vec::with_capacity(ow * oh * 4);
    for y in 0..oh {
        for x in 0..ow {
            let (mut sum, mut n) = ([0u32; 4], 0u32);
            for sy in (y * step)..((y + 1) * step).min(h) {
                for sx in (x * step)..((x + 1) * step).min(w) {
                    let p = &data[sy * stride + sx * ch..];
                    let a = if ch == 4 { u32::from(p[3]) } else { 255 };
                    for c in 0..3 {
                        sum[c] += u32::from(p[c]) * a;
                    }
                    sum[3] += a;
                    n += 1;
                }
            }
            let a = sum[3].max(1);
            out.extend([(sum[0] / a) as u8, (sum[1] / a) as u8, (sum[2] / a) as u8, (sum[3] / n.max(1)) as u8]);
        }
    }
    Some((ow as u32, oh as u32, out))
}

fn picture_dir() -> PathBuf {
    std::env::var_os("XDG_RUNTIME_DIR").map(PathBuf::from).unwrap_or_else(|| PathBuf::from("/run")).join("favor-notify")
}

/// Writes the raw picture of a note to a file of its own: a new name each time, because the
/// shell remembers pictures by name.
fn picture_file(value: &OwnedValue) -> Option<String> {
    let zbus::zvariant::Value::Structure(s) = &**value else { return None };
    let f = s.fields();
    let int = |i: usize| f.get(i).and_then(|v| i32::try_from(v).ok());
    let zbus::zvariant::Value::Array(pixels) = f.get(6)? else { return None };
    let data: Vec<u8> = pixels.iter().filter_map(|v| u8::try_from(v).ok()).collect();
    let (w, h, rgba) = picture_rgba(int(0)?, int(1)?, int(2)?, int(4)?, int(5)?, &data)?;
    static NEXT: std::sync::atomic::AtomicU32 = std::sync::atomic::AtomicU32::new(1);
    let dir = picture_dir();
    std::fs::create_dir_all(&dir).ok()?;
    let path = dir.join(format!("{}.png", NEXT.fetch_add(1, std::sync::atomic::Ordering::Relaxed)));
    let mut enc = png::Encoder::new(std::io::BufWriter::new(std::fs::File::create(&path).ok()?), w, h);
    enc.set_color(png::ColorType::Rgba);
    enc.set_depth(png::BitDepth::Eight);
    enc.set_compression(png::Compression::Fast);
    enc.write_header().and_then(|mut o| o.write_image_data(&rgba)).ok()?;
    Some(path.to_string_lossy().into_owned())
}

/// The icon and the picture of a note, in the order of the specification: `image-data`,
/// `image-path`, the program's icon, `icon_data`. An icon given as a file next to a known
/// program is a picture (a site's logo from the browser), and the program keeps its own icon.
fn icon_and_picture(app_icon: &str, desktop: &str, hints: &Hints) -> (String, String) {
    let as_file = |s: &str| (s.starts_with('/') || s.starts_with("file://")).then(|| uri_path(s)).flatten();
    let mut image = ["image-data", "image_data"].iter().find_map(|k| hints.get(*k).and_then(picture_file));
    let mut icon = String::new();
    for name in [hint_text(hints, &["image-path", "image_path"]), app_icon.to_string()] {
        match as_file(&name) {
            Some(f) if desktop.is_empty() && image.is_some() && icon.is_empty() => icon = f.to_string_lossy().into_owned(),
            Some(f) => {
                image.get_or_insert_with(|| f.to_string_lossy().into_owned());
            }
            None if icon.is_empty() => icon = name,
            None => {}
        }
    }
    let image = image.or_else(|| hints.get("icon_data").filter(|_| icon.is_empty()).and_then(picture_file));
    if icon.is_empty() {
        icon = desktop.to_string();
    }
    (icon, image.unwrap_or_default())
}

/// Programs that always play their own notification sound: the system one would double it.
const SELF_SOUNDING: [&str; 9] =
    ["telegram", "discord", "slack", "signal", "element", "teams", "skype", "whatsapp", "viber"];

/// What the system plays for a notification, from the hints of the spec (`suppress-sound`,
/// `sound-file`, `sound-name`) and the program.
fn sound_for(app: &str, hints: &Hints) -> String {
    if hint_flag(hints, "suppress-sound") {
        return "none".into();
    }
    let (file, name) = (hint_text(hints, &["sound-file"]), hint_text(hints, &["sound-name"]));
    if !file.is_empty() {
        return format!("file:{file}");
    }
    if !name.is_empty() {
        return format!("event:{name}");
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
    /// Whether both are of one program and say the same.
    fn repeats(&self, old: &Note) -> bool {
        let bare = |s: &str| s.trim_end_matches(".desktop").to_lowercase();
        let same = |a: &str, b: &str| !a.is_empty() && bare(a) == bare(b);
        let program = if self.desktop.is_empty() || old.desktop.is_empty() {
            same(&self.app, &old.app) || same(&self.app, &old.desktop) || same(&self.desktop, &old.app)
        } else {
            same(&self.desktop, &old.desktop)
        };
        program
            && self.summary.trim() == old.summary.trim()
            && self.body.trim() == old.body.trim()
            && (&self.tag, self.value) == (&old.tag, old.value)
            && self.at.saturating_duration_since(old.at) < SAME_WITHIN
    }

    /// Takes over what only the earlier one of two equal notes has.
    fn complete(&mut self, old: &Note) {
        if self.actions.is_empty() && !old.actions.is_empty() {
            self.actions.clone_from(&old.actions);
            self.reply_hint.clone_from(&old.reply_hint);
            self.from.clone_from(&old.from);
        }
        for (mine, its) in [(&mut self.image, &old.image), (&mut self.icon, &old.icon), (&mut self.desktop, &old.desktop)] {
            if mine.is_empty() {
                mine.clone_from(its);
            }
        }
        self.urgency = self.urgency.max(old.urgency);
        self.transient &= old.transient;
        self.resident |= old.resident;
    }

    pub fn json(&self) -> String {
        let actions: Vec<String> = self.actions.iter().map(|(k, l)| format!("[{},{}]", esc(k), esc(l))).collect();
        format!(
            "{{\"id\":{},\"app\":{},\"icon\":{},\"summary\":{},\"body\":{},\"actions\":[{}],\"urgency\":{},\"timeout_ms\":{},\"time\":{},\"sound\":{},\"image\":{},\"desktop\":{},\"value\":{},\"transient\":{},\"resident\":{},\"reply_hint\":{}}}",
            self.id,
            esc(&self.app),
            esc(&self.icon),
            esc(&self.summary),
            esc(&self.body),
            actions.join(","),
            self.urgency,
            self.timeout_ms,
            self.time,
            esc(&self.sound),
            esc(&self.image),
            esc(&self.desktop),
            self.value,
            self.transient as u8,
            self.resident as u8,
            esc(&self.reply_hint)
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
    pub awake: awake::Awake,
}

impl Store {
    pub fn add(&mut self, mut n: Note, replaces: u32) -> u32 {
        // Volume scripts and the like name a tag instead of remembering the number.
        let replaces = if replaces == 0 && !n.tag.is_empty() {
            self.items.iter().find(|i| i.tag == n.tag && i.app == n.app).map_or(0, |i| i.id)
        } else {
            replaces
        };
        let named = self.items.iter().any(|i| i.id == replaces);
        let replaces = match self.items.iter().find(|i| !named && n.repeats(i)) {
            Some(same) => {
                n.complete(same);
                same.id
            }
            None => replaces,
        };
        if let Some(old) = self.items.iter().position(|i| replaces != 0 && i.id == replaces) {
            n.id = replaces;
            if let Some(old) = self.items.remove(old).filter(|o| o.image != n.image) {
                forget_picture(&old);
            }
        } else {
            self.next = self.next.wrapping_add(1).max(1);
            n.id = self.next;
        }
        let id = n.id;
        self.items.push_front(n.clone());
        for old in self.items.split_off(HISTORY.min(self.items.len())) {
            forget_picture(&old);
        }
        // «Do not disturb» keeps critical ones.
        if !self.dnd || n.urgency >= 2 {
            self.broadcast(&format!("show {}", n.json()));
        }
        id
    }

    pub fn remove(&mut self, id: u32) -> Option<Note> {
        let old = self.items.iter().position(|i| i.id == id).and_then(|i| self.items.remove(i))?;
        forget_picture(&old);
        self.broadcast(&format!("close {id}"));
        Some(old)
    }

    fn from(&self, id: u32) -> Option<(usize, String)> {
        self.items.iter().find(|i| i.id == id).map(|i| i.from.clone())
    }

    pub(crate) fn broadcast(&mut self, line: &str) {
        self.subscribers.retain_mut(|s| writeln!(s, "{line}").is_ok());
    }
}

/// Deletes the picture this server wrote for the note; files of the program stay.
fn forget_picture(n: &Note) {
    let p = std::path::Path::new(&n.image);
    if p.starts_with(picture_dir()) {
        let _ = std::fs::remove_file(p);
    }
}

type Shared = Arc<Mutex<Store>>;

fn now() -> u64 {
    std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map(|d| d.as_secs()).unwrap_or(0)
}

struct Server {
    store: Shared,
    /// Number of the bus it serves: answers go back to the bus the note came from.
    bus: usize,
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
        #[zbus(header)] header: zbus::message::Header<'_>,
        #[zbus(signal_emitter)] emitter: SignalEmitter<'_>,
    ) -> u32 {
        let urgency = hint_number(&hints, "urgency").unwrap_or(1).clamp(0, 2) as u8;
        let desktop = hint_text(&hints, &["desktop-entry"]).trim_end_matches(".desktop").to_string();
        let (icon, image) = icon_and_picture(&app_icon, &desktop, &hints);
        let transient = hint_flag(&hints, "transient");
        let pairs: Vec<(String, String)> = actions.chunks(2).filter(|c| c.len() == 2).map(|c| (c[0].clone(), c[1].clone())).collect();
        let sound = sound_for(&app_name, &hints);
        let note = Note {
            id: 0,
            app: app_name,
            icon,
            summary,
            body: plain(&body),
            actions: pairs,
            urgency,
            timeout_ms: expire_timeout,
            time: now(),
            sound,
            image,
            desktop,
            value: hint_number(&hints, "value").map_or(-1, |v| v.clamp(0, 100)),
            transient,
            resident: hint_flag(&hints, "resident"),
            reply_hint: hint_text(&hints, &["x-kde-reply-placeholder-text"]),
            tag: hint_text(&hints, &["x-canonical-private-synchronous", "x-dunst-stack-tag"]),
            from: (self.bus, header.sender().map(|s| s.to_string()).unwrap_or_default()),
            at: std::time::Instant::now(),
        };
        let (id, unseen) = {
            let mut st = self.store.lock().expect("store");
            let id = st.add(note, replaces_id);
            // Only a banner, and banners are off: it is over at once.
            (id, transient && st.dnd && urgency < 2 && st.remove(id).is_some())
        };
        if unseen {
            let _ = Self::notification_closed(&emitter, id, CLOSED_EXPIRED).await;
        }
        id
    }

    async fn close_notification(&self, id: u32, #[zbus(signal_emitter)] emitter: SignalEmitter<'_>) {
        let gone = self.store.lock().expect("store").remove(id).is_some();
        if gone {
            let _ = Self::notification_closed(&emitter, id, CLOSED_BY_PROGRAM).await;
        }
    }

    fn get_capabilities(&self) -> Vec<String> {
        [
            "body",
            "actions",
            "inline-reply",
            "body-markup",
            "icon-static",
            "persistence",
            "sound",
            "x-canonical-private-synchronous",
            "x-dunst-stack-tag",
        ]
        .iter().map(|s| s.to_string()).collect()
    }

    fn get_server_information(&self) -> (String, String, String, String) {
        ("FavorOS".into(), "FavorOS".into(), env!("CARGO_PKG_VERSION").into(), "1.2".into())
    }

    #[zbus(signal)]
    async fn notification_closed(emitter: &SignalEmitter<'_>, id: u32, reason: u32) -> zbus::Result<()>;

    /// Sent before `ActionInvoked`: with it the program may raise its window.
    #[zbus(signal)]
    async fn activation_token(emitter: &SignalEmitter<'_>, id: u32, activation_token: &str) -> zbus::Result<()>;

    #[zbus(signal)]
    async fn action_invoked(emitter: &SignalEmitter<'_>, id: u32, action_key: &str) -> zbus::Result<()>;

    /// The person answered in the note itself (`inline-reply`, as KDE does it).
    #[zbus(signal)]
    async fn notification_replied(emitter: &SignalEmitter<'_>, id: u32, text: &str) -> zbus::Result<()>;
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
    let runtime_dir = std::env::var("XDG_RUNTIME_DIR").unwrap_or_else(|_| "/run/user/0".to_string());
    let wayland_display = std::env::var("WAYLAND_DISPLAY").unwrap_or_else(|_| "favor-0".to_string());
    let child = std::process::Command::new("favor-files")
        .args(args)
        .env("XDG_RUNTIME_DIR", runtime_dir)
        .env("WAYLAND_DISPLAY", wayland_display)
        .env("XDG_SESSION_TYPE", "wayland")
        .env("XDG_CURRENT_DESKTOP", "favor")
        .env("GNOME_DESKTOP_SESSION_ID", "this-is-deprecated")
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

/// Reasons of `NotificationClosed`.
const CLOSED_EXPIRED: u32 = 1;
const CLOSED_BY_USER: u32 = 2;
const CLOSED_BY_PROGRAM: u32 = 3;

/// What the program that sent a note is told.
#[derive(Debug, Clone, PartialEq)]
enum Tell {
    Closed(u32),
    Token(String),
    Action(String),
    Reply(String),
    /// To everyone: the screen was locked or unlocked.
    Locked(bool),
}

/// `(note, bus and connection it came from, what happened)`. Returns false when the program is
/// no longer there to hear it.
type Signal = Arc<dyn Fn(u32, (usize, String), Tell) -> bool + Send + Sync>;

/// Handles one shell connection.
fn client(stream: UnixStream, store: Shared, signal: Signal) {
    let close = |id: u32, reason: u32| {
        let gone = store.lock().expect("store").remove(id);
        if let Some(n) = gone {
            signal(id, n.from, Tell::Closed(reason));
        }
    };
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
                        format!("dnd {}\n{}", st.dnd as u8, st.awake.line())
                    }
                    Err(e) => format!("error {e}"),
                }
            }
            "list" => {
                let st = store.lock().expect("store");
                let mut s: String = st.items.iter().filter(|n| !n.transient).map(|n| format!("item {}\n", n.json())).collect();
                s.push_str("end");
                s
            }
            "dismiss" | "expire" => {
                let id: u32 = parts.next().and_then(|v| v.parse().ok()).unwrap_or(0);
                close(id, if cmd == "expire" { CLOSED_EXPIRED } else { CLOSED_BY_USER });
                "ok".into()
            }
            "locked" => {
                signal(0, (0, String::new()), Tell::Locked(parts.next() == Some("1")));
                "ok".into()
            }
            "used" => {
                store.lock().expect("store").awake.used_at = Some(std::time::Instant::now());
                "ok".into()
            }
            "token" => {
                let id: u32 = parts.next().and_then(|v| v.parse().ok()).unwrap_or(0);
                let from = store.lock().expect("store").from(id);
                if let (Some(from), Some(token)) = (from, parts.next()) {
                    signal(id, from, Tell::Token(token.to_string()));
                }
                "ok".into()
            }
            "action" => {
                let id: u32 = parts.next().and_then(|v| v.parse().ok()).unwrap_or(0);
                let key = parts.next().unwrap_or("default").to_string();
                let note = store.lock().expect("store").items.iter().find(|n| n.id == id).cloned();
                if let Some(n) = note {
                    let opens = key == "default" && n.actions.iter().any(|(k, _)| k == "default");
                    if !signal(id, n.from.clone(), Tell::Action(key)) && opens {
                        store.lock().expect("store").broadcast(&format!("open {}", n.json()));
                    }
                }
                let stays = store.lock().expect("store").items.iter().any(|n| n.id == id && n.resident);
                if !stays {
                    close(id, CLOSED_BY_USER);
                }
                "ok".into()
            }
            "reply" => {
                let id: u32 = parts.next().and_then(|v| v.parse().ok()).unwrap_or(0);
                let note = store.lock().expect("store").items.iter().find(|n| n.id == id).map(|n| (n.from.clone(), n.resident));
                if let (Some((from, resident)), Some(text)) = (note, parts.next()) {
                    signal(id, from, Tell::Reply(text.to_string()));
                    if !resident {
                        close(id, CLOSED_BY_USER);
                    }
                }
                "ok".into()
            }
            "clear" => {
                let ids: Vec<u32> = store.lock().expect("store").items.iter().map(|n| n.id).collect();
                for id in ids {
                    close(id, CLOSED_BY_USER);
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

/// Whether the connection a note came from still exists.
fn is_there(conn: &zbus::blocking::Connection, sender: &str) -> bool {
    let bus = "org.freedesktop.DBus";
    conn.call_method(Some(bus), "/org/freedesktop/DBus", Some(bus), "NameHasOwner", &(sender))
        .and_then(|r| r.body().deserialize::<bool>())
        .unwrap_or(true)
}

fn bus_name() -> String {
    // FAVOR_NOTIFY_NAME lets tests run beside another notification server.
    std::env::var("FAVOR_NOTIFY_NAME").unwrap_or_else(|_| "org.freedesktop.Notifications".into())
}

/// Serves the notification interface on one bus (same store everywhere).
fn serve(builder: zbus::blocking::connection::Builder<'_>, store: &Shared, bus: usize) -> zbus::Result<zbus::blocking::Connection> {
    let b = builder
        .serve_at("/org/freedesktop/Notifications", Server { store: store.clone(), bus })?
        .name(bus_name())?;
    // Tests run beside a real session: only the notification name then.
    let b = if std::env::var_os("FAVOR_NOTIFY_NAME").is_none() {
        b.serve_at("/org/freedesktop/FileManager1", FileManager)?.name("org.freedesktop.FileManager1")?
    } else {
        b
    };
    let conn = b.build()?;
    if std::env::var_os("FAVOR_NOTIFY_NAME").is_none() {
        awake::serve(&conn, store, bus);
    }
    Ok(conn)
}

type Emitters = Arc<Mutex<Vec<(usize, zbus::blocking::Connection, SignalEmitter<'static>)>>>;

fn add_emitter(emitters: &Emitters, bus: usize, conn: zbus::blocking::Connection) {
    let em = conn
        .object_server()
        .interface::<_, Server>("/org/freedesktop/Notifications")
        .ok()
        .map(|iface| iface.signal_emitter().to_owned());
    if let (Some(em), Ok(mut v)) = (em, emitters.lock()) {
        v.push((bus, conn, em));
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
    let mut bus_no = 0;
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
            bus_no += 1;
            match zbus::blocking::connection::Builder::address(addr.as_str()).and_then(|b| serve(b, &store, bus_no)) {
                Ok(conn) => {
                    eprintln!("favor-notifyd: serving the session bus of uid {uid}");
                    add_emitter(&emitters, bus_no, conn);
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
    let trial = std::env::var_os("FAVOR_NOTIFY_NAME").is_some();
    if !trial && unsafe { libc::getuid() } != 0 && std::path::Path::new("/run/user/0/favor-notify.sock").exists() {
        return Ok(());
    }
    let store: Shared = Arc::default();
    let emitters: Emitters = Arc::default();
    // Pictures of an earlier run belong to nobody.
    let _ = std::fs::remove_dir_all(picture_dir());
    let conn = serve(zbus::blocking::connection::Builder::session()?, &store, 0)?;
    add_emitter(&emitters, 0, conn);
    if !trial {
        let (store, emitters) = (store.clone(), emitters.clone());
        std::thread::spawn(move || serve_user_buses(store, emitters));
    }
    let signal_emitters = emitters.clone();
    let awake_store = store.clone();
    let signal: Signal = Arc::new(move |id, (bus, sender), what| {
        if let Tell::Locked(locked) = what {
            let conns: Vec<_> = signal_emitters.lock().map(|v| v.iter().map(|(_, c, _)| c.clone()).collect()).unwrap_or_default();
            awake::announce_lock(&conns, &awake_store, locked);
            return true;
        }
        let list: Vec<(zbus::blocking::Connection, SignalEmitter<'static>)> = signal_emitters
            .lock()
            .map(|v| v.iter().filter(|(b, ..)| *b == bus).map(|(_, c, e)| (c.clone(), e.clone())).collect())
            .unwrap_or_default();
        let mut heard = false;
        for (conn, emitter) in list {
            heard |= matches!(what, Tell::Action(_)) && is_there(&conn, &sender);
            let _ = match &what {
                Tell::Closed(reason) => zbus::block_on(Server::notification_closed(&emitter, id, *reason)),
                Tell::Action(key) => zbus::block_on(Server::action_invoked(&emitter, id, key)),
                Tell::Reply(text) => zbus::block_on(Server::notification_replied(&emitter, id, text)),
                // The right to come to the front is for the program that sent the note alone.
                Tell::Token(token) => match zbus::names::BusName::try_from(sender.clone()) {
                    Ok(to) => zbus::block_on(Server::activation_token(&emitter.set_destination(to), id, token)),
                    Err(_) => Ok(()),
                },
                Tell::Locked(_) => Ok(()),
            };
        }
        heard
    });
    let path = socket_path();
    let _ = std::fs::remove_file(&path);
    let bound = favor_config::sock::bind_private(&path);
    let listener = bound?;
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
        Note {
            id: 0,
            app: "App".into(),
            icon: String::new(),
            summary: summary.into(),
            body: "b".into(),
            actions: vec![],
            urgency,
            timeout_ms: -1,
            time: 1,
            sound: String::new(),
            image: String::new(),
            desktop: String::new(),
            value: -1,
            transient: false,
            resident: false,
            reply_hint: String::new(),
            tag: String::new(),
            from: (0, String::new()),
            at: std::time::Instant::now(),
        }
    }

    fn value<'a, V: Into<zbus::zvariant::Value<'a>>>(v: V) -> OwnedValue {
        OwnedValue::try_from(v.into()).unwrap()
    }

    #[test]
    fn tag_takes_the_place_of_the_earlier_note() {
        let mut s = Store::default();
        let volume = |v: i32| Note { tag: "volume".into(), value: v, ..note("Volume", 1) };
        let a = s.add(volume(10), 0);
        assert_eq!(s.add(volume(20), 0), a);
        assert_eq!((s.items.len(), s.items[0].value), (1, 20));
        assert_ne!(s.add(note("Other", 1), 0), a);
    }

    #[test]
    fn the_same_said_twice_is_one_note() {
        let mut s = Store::default();
        let steam = |body: &str| Note { app: "Steam".into(), body: body.into(), ..note("Anna", 1) };
        let first = Note { actions: vec![("default".into(), String::new())], from: (1, ":1.5".into()), ..steam("Play Dota 2?") };
        let a = s.add(first, 0);
        // From another part of the program, with a picture and no action.
        let again = Note { image: "/face.png".into(), from: (1, ":1.9".into()), ..steam("Play Dota 2?\n") };
        assert_eq!(s.add(again, 0), a);
        assert_eq!(s.items.len(), 1);
        assert_eq!((s.items[0].actions.len(), s.items[0].from.1.as_str(), s.items[0].image.as_str()), (1, ":1.5", "/face.png"));
        // The number the program names is gone: still the same note.
        assert_eq!(s.add(steam("Play Dota 2?"), 77), a);

        // Another message under the same title, another program, a note with its own number.
        assert_ne!(s.add(steam("Are you there?"), 0), a);
        assert_ne!(s.add(Note { app: "Discord".into(), ..steam("Play Dota 2?") }, 0), a);
        assert_eq!(s.items.len(), 3);
        let b = s.add(steam("Wait"), 0);
        assert_eq!(s.add(steam("Are you there?"), b), b);
        assert_eq!(s.items.len(), 4);

        // Later it is news again.
        for i in &mut s.items {
            i.at -= SAME_WITHIN;
        }
        assert_ne!(s.add(steam("Play Dota 2?"), 0), a);
    }

    #[test]
    fn one_program_directly_and_through_the_portal() {
        let direct = Note { app: "Telegram Desktop".into(), desktop: "org.telegram.desktop".into(), ..note("Anna", 1) };
        let portal = Note { app: "org.telegram.desktop".into(), desktop: "org.telegram.desktop".into(), ..note("Anna", 1) };
        let unnamed = Note { desktop: String::new(), ..portal.clone() };
        assert!(portal.repeats(&direct) && direct.repeats(&portal) && unnamed.repeats(&direct));
        let other = Note { desktop: "org.other".into(), ..direct.clone() };
        assert!(!other.repeats(&direct));
        let nobody = Note { app: String::new(), ..note("Anna", 1) };
        assert!(!nobody.clone().repeats(&nobody));
        // A progress is a note of its own.
        assert!(!Note { value: 20, ..direct.clone() }.repeats(&Note { value: 10, ..direct }));
    }

    #[test]
    fn raw_pictures_become_small_rgba() {
        // Two red pixels a row and padding, the last row without it.
        let row = [255, 0, 0, 255, 0, 0, 9, 9];
        let mut data = row.to_vec();
        data.extend(&row[..6]);
        assert_eq!(picture_rgba(2, 2, 8, 8, 3, &data), Some((2, 2, [255, 0, 0, 255].repeat(4))));
        assert_eq!(picture_rgba(2, 2, 8, 8, 3, &data[..13]), None);
        assert_eq!(picture_rgba(-1, 2, 8, 8, 3, &data), None);
        let (w, h, big) = picture_rgba(1200, 600, 4800, 8, 4, &[7u8; 1200 * 600 * 4]).unwrap();
        assert_eq!((w, h, big.len()), (400, 200, 400 * 200 * 4));
        assert_eq!(big[..4], [7, 7, 7, 7]);
    }

    #[test]
    fn icon_of_the_program_and_picture_of_the_note() {
        let mut h = Hints::new();
        let both = |icon: &str, desktop: &str, h: &Hints| icon_and_picture(icon, desktop, h);
        assert_eq!(both("", "firefox", &h), ("firefox".into(), String::new()));
        assert_eq!(both("mail-unread", "", &h), ("mail-unread".into(), String::new()));
        // A site's logo from the browser: the picture is the logo, the icon stays the browser's.
        assert_eq!(both("file:///tmp/a%20b.png", "google-chrome", &h), ("google-chrome".into(), "/tmp/a b.png".into()));
        h.insert("image-path".into(), value("/tmp/cover.png"));
        assert_eq!(both("spotify", "", &h), ("spotify".into(), "/tmp/cover.png".into()));
    }

    #[test]
    fn numbers_of_any_type() {
        let mut h = Hints::new();
        h.insert("a".into(), value(40i32));
        h.insert("b".into(), value(41u32));
        h.insert("c".into(), value(2u8));
        assert_eq!([hint_number(&h, "a"), hint_number(&h, "b"), hint_number(&h, "c"), hint_number(&h, "d")], [Some(40), Some(41), Some(2), None]);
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
        assert!(s.remove(s.items[0].id).is_some());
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
        store.lock().unwrap().add(Note { resident: true, ..note("player", 1) }, 0);
        store.lock().unwrap().add(Note { transient: true, ..note("banner only", 1) }, 0);
        let (a, b) = UnixStream::pair().unwrap();
        let st = store.clone();
        let fired = Arc::new(Mutex::new(Vec::new()));
        let f2 = fired.clone();
        std::thread::spawn(move || {
            client(b, st, Arc::new(move |id, _, what| {
                f2.lock().unwrap().push((id, what));
                true
            }))
        });
        let mut w = a.try_clone().unwrap();
        let mut r = BufReader::new(a);
        writeln!(w, "list").unwrap();
        let mut l = String::new();
        r.read_line(&mut l).unwrap();
        assert!(l.starts_with("item {\"id\":2"));
        l.clear();
        r.read_line(&mut l).unwrap();
        assert!(l.starts_with("item {\"id\":1"));
        l.clear();
        r.read_line(&mut l).unwrap();
        assert_eq!(l.trim(), "end");
        for cmd in ["token 1 tok", "action 1 open", "action 2 next", "reply 2 See you at 5", "expire 3"] {
            writeln!(w, "{cmd}").unwrap();
            l.clear();
            r.read_line(&mut l).unwrap();
            assert_eq!(l.trim(), "ok");
        }
        assert_eq!(
            *fired.lock().unwrap(),
            [
                (1, Tell::Token("tok".into())),
                (1, Tell::Action("open".into())),
                (1, Tell::Closed(CLOSED_BY_USER)),
                (2, Tell::Action("next".into())),
                (2, Tell::Reply("See you at 5".into())),
                (3, Tell::Closed(CLOSED_EXPIRED)),
            ]
        );
        // The player's note stays after its button.
        assert_eq!(store.lock().unwrap().items.iter().map(|n| n.id).collect::<Vec<_>>(), [2]);
    }
}
