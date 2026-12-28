//! `Notification` backend: programs in Flatpak show notifications. They become ordinary ones of
//! the session's notification service; what the person does with them goes back to the program,
//! which is started for it when it no longer runs.

use std::collections::HashMap;
use std::io::Read;
use std::path::PathBuf;
use std::sync::{Arc, Mutex};
use zbus::object_server::SignalEmitter;
use zbus::zvariant::{OwnedValue, Value};

const SERVICE: &str = "org.freedesktop.Notifications";
const SERVICE_PATH: &str = "/org/freedesktop/Notifications";
/// No picture of a notification is larger.
const PICTURE_MAX: u64 = 8 << 20;

type Vardict = HashMap<String, OwnedValue>;
type Key = (String, String);

#[derive(Debug)]
struct Action {
    name: String,
    target: Option<OwnedValue>,
}

/// A notification on the screen or in the list.
#[derive(Debug, Default)]
struct Sent {
    note: u32,
    /// By the names the service knows them by.
    actions: HashMap<String, Action>,
    picture: Option<PathBuf>,
    /// The right to come to the front, sent just before the action.
    token: String,
}

type Shown = Arc<Mutex<HashMap<Key, Sent>>>;

#[derive(Default)]
pub struct Notification {
    shown: Shown,
}

/// What `Notify` is called with.
#[derive(Debug, Default)]
struct Note {
    icon: String,
    title: String,
    body: String,
    buttons: Vec<String>,
    hints: HashMap<&'static str, OwnedValue>,
    timeout: i32,
    actions: HashMap<String, Action>,
    picture: Option<PathBuf>,
}

fn text(d: &Vardict, k: &str) -> Option<String> {
    d.get(k).and_then(|v| <&str>::try_from(v).ok()).map(str::to_string)
}

fn action(d: &Vardict, name: &str, target: &str) -> Option<Action> {
    Some(Action { name: text(d, name)?, target: d.get(target).and_then(|v| v.try_clone().ok()) })
}

/// The service reads a small markup, plain text must not look like it.
fn escaped(s: &str) -> String {
    s.replace('&', "&amp;").replace('<', "&lt;").replace('>', "&gt;")
}

fn picture_dir() -> Option<PathBuf> {
    Some(PathBuf::from(std::env::var_os("XDG_RUNTIME_DIR")?).join("favor-portal-notes"))
}

/// Saves a picture for the shell: a new name each time, it remembers pictures by name.
fn picture_file(mut from: impl Read) -> Option<PathBuf> {
    let mut data = Vec::new();
    from.by_ref().take(PICTURE_MAX + 1).read_to_end(&mut data).ok()?;
    if data.is_empty() || data.len() as u64 > PICTURE_MAX {
        return None;
    }
    let kind = match data.as_slice() {
        [0x89, b'P', b'N', b'G', ..] => "png",
        [0xFF, 0xD8, ..] => "jpg",
        _ if String::from_utf8_lossy(&data[..data.len().min(1024)]).contains("<svg") => "svg",
        _ => return None,
    };
    static NEXT: std::sync::atomic::AtomicU32 = std::sync::atomic::AtomicU32::new(1);
    let dir = picture_dir()?;
    std::fs::create_dir_all(&dir).ok()?;
    let n = NEXT.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
    let path = dir.join(format!("{}-{n}.{kind}", std::process::id()));
    std::fs::write(&path, data).ok()?;
    Some(path)
}

/// `("themed", names)`, `("bytes", ay)` or `("file-descriptor", h)`: a name or a file.
fn icon(v: &OwnedValue) -> (Option<String>, Option<PathBuf>) {
    let Value::Structure(s) = &**v else { return (None, None) };
    let [Value::Str(kind), Value::Value(what)] = s.fields() else { return (None, None) };
    match (kind.as_str(), &**what) {
        ("themed", Value::Array(names)) => {
            (names.iter().find_map(|n| <&str>::try_from(n).ok()).map(str::to_string), None)
        }
        ("bytes", Value::Array(a)) => {
            let data: Vec<u8> = a.iter().filter_map(|b| u8::try_from(b).ok()).collect();
            (None, picture_file(data.as_slice()))
        }
        ("file-descriptor", Value::Fd(fd)) => {
            use std::os::fd::AsFd;
            let file = fd.as_fd().try_clone_to_owned().ok().map(std::fs::File::from);
            (None, file.and_then(picture_file))
        }
        _ => (None, None),
    }
}

fn note(app_id: &str, d: &Vardict) -> Note {
    let mut n = Note { title: text(d, "title").unwrap_or_default(), timeout: -1, ..Note::default() };
    n.body = text(d, "markup-body").unwrap_or_else(|| escaped(&text(d, "body").unwrap_or_default()));
    if let Some(v) = d.get("icon") {
        let (name, file) = icon(v);
        n.icon = name.unwrap_or_default();
        n.picture = file;
    }
    let mut hint = |k: &'static str, v: Value<'_>| {
        n.hints.insert(k, super::owned(v));
    };
    hint("desktop-entry", app_id.into());
    if let Some(p) = n.picture.as_ref() {
        hint("image-path", p.to_string_lossy().into_owned().into());
    }
    let category = text(d, "category").unwrap_or_default();
    // A call or an alarm waits for an answer.
    let rings = matches!(category.as_str(), "call.incoming" | "alarm.ringing");
    let urgency: u8 = match text(d, "priority").as_deref() {
        Some("urgent") => 2,
        _ if rings => 2,
        Some("low") => 0,
        _ => 1,
    };
    hint("urgency", urgency.into());
    if text(d, "sound").as_deref() == Some("silent") {
        hint("suppress-sound", true.into());
    }
    let shown_as: Vec<String> =
        d.get("display-hint").and_then(|v| v.try_clone().ok()).and_then(|v| v.try_into().ok()).unwrap_or_default();
    for (word, name) in [("transient", "transient"), ("persistent", "resident")] {
        if shown_as.iter().any(|h| h == word) {
            hint(name, true.into());
        }
    }
    if rings {
        n.timeout = 0;
    }
    if let Some(a) = action(d, "default-action", "default-action-target") {
        n.buttons.extend(["default".to_string(), String::new()]);
        n.actions.insert("default".into(), a);
    }
    let buttons: Vec<Vardict> =
        d.get("buttons").and_then(|v| v.try_clone().ok()).and_then(|v| Value::from(v).try_into().ok()).unwrap_or_default();
    for (i, b) in buttons.iter().enumerate() {
        let Some(a) = action(b, "action", "target") else { continue };
        let answers = text(b, "purpose").as_deref() == Some("im.reply-with-text");
        let key = if answers && !n.actions.contains_key("inline-reply") { "inline-reply".to_string() } else { format!("button-{i}") };
        n.buttons.extend([key.clone(), text(b, "label").unwrap_or_default()]);
        n.actions.insert(key, a);
    }
    n
}

/// Where a program with this id answers on the bus.
fn program_path(app_id: &str) -> String {
    format!("/{}", app_id.replace('.', "/").replace('-', "_"))
}

/// Remembers what was sent and gives back what it took the place of: also a note with the same
/// words under another name, which the service shows as this one.
fn put(shown: &mut HashMap<Key, Sent>, key: Key, mut sent: Sent) -> Vec<Sent> {
    let mut old: Vec<Sent> = shown.remove(&key).into_iter().collect();
    let equal: Vec<Key> = shown.iter().filter(|(_, s)| s.note == sent.note).map(|(k, _)| k.clone()).collect();
    for mut s in equal.iter().filter_map(|k| shown.remove(k)) {
        // The service goes on showing what only the earlier one had.
        if sent.actions.is_empty() {
            sent.actions = std::mem::take(&mut s.actions);
        }
        if sent.picture.is_none() {
            sent.picture = s.picture.take();
        }
        old.push(s);
    }
    shown.insert(key, sent);
    old
}

fn forget_picture(p: Option<PathBuf>) {
    if let Some(p) = p {
        let _ = std::fs::remove_file(p);
    }
}

#[zbus::interface(name = "org.freedesktop.impl.portal.Notification")]
impl Notification {
    async fn add_notification(
        &self,
        app_id: String,
        id: String,
        notification: Vardict,
        #[zbus(connection)] conn: &zbus::Connection,
    ) -> zbus::fdo::Result<()> {
        let n = note(&app_id, &notification);
        let key = (app_id.clone(), id);
        let replaces = self.shown.lock().expect("notes").get(&key).map_or(0, |s| s.note);
        let args = (app_id, replaces, n.icon, n.title, n.body, n.buttons, n.hints, n.timeout);
        let reply = conn
            .call_method(Some(SERVICE), SERVICE_PATH, Some(SERVICE), "Notify", &args)
            .await
            .map_err(|e| zbus::fdo::Error::Failed(e.to_string()))?;
        let note: u32 = reply.body().deserialize().map_err(|e| zbus::fdo::Error::Failed(e.to_string()))?;
        let sent = Sent { note, actions: n.actions, picture: n.picture, token: String::new() };
        for old in put(&mut self.shown.lock().expect("notes"), key, sent) {
            forget_picture(old.picture);
        }
        Ok(())
    }

    async fn remove_notification(&self, app_id: String, id: String, #[zbus(connection)] conn: &zbus::Connection) {
        let gone = self.shown.lock().expect("notes").remove(&(app_id, id));
        if let Some(s) = gone {
            let _ = conn.call_method(Some(SERVICE), SERVICE_PATH, Some(SERVICE), "CloseNotification", &(s.note)).await;
            forget_picture(s.picture);
        }
    }

    #[zbus(signal)]
    async fn action_invoked(
        emitter: &SignalEmitter<'_>,
        app_id: &str,
        id: &str,
        action: &str,
        parameter: Vec<Value<'_>>,
    ) -> zbus::Result<()>;

    #[zbus(property)]
    fn supported_options(&self) -> HashMap<String, OwnedValue> {
        let list = |v: &[&str]| super::owned(Value::from(v.to_vec()));
        HashMap::from([
            ("category".to_string(), list(&["im.received", "alarm.ringing", "call.incoming", "call.ongoing", "call.missed"])),
            ("button-purpose".to_string(), list(&["im.reply-with-text"])),
        ])
    }

    #[zbus(property, name = "version")]
    fn version(&self) -> u32 {
        2
    }
}

/// The person used an action: `answer` is what they typed.
async fn used(emitter: &SignalEmitter<'_>, key: &Key, act: Action, token: String, answer: Option<String>) -> zbus::Result<()> {
    let (app_id, id) = key;
    let about = || HashMap::from([("activation-token", Value::from(token.clone())), ("desktop-startup-id", Value::from(token.clone()))]);
    let target = act.target.map(Value::from);
    // Actions the program itself offers on the bus: this also starts it.
    if let Some(name) = act.name.strip_prefix("app.") {
        let parameter: Vec<Value<'_>> = target.into_iter().chain(answer.map(Value::from)).collect();
        let app = "org.freedesktop.Application";
        let call = (name, parameter, about());
        emitter
            .connection()
            .call_method(Some(app_id.as_str()), program_path(app_id).as_str(), Some(app), "ActivateAction", &call)
            .await?;
        return Ok(());
    }
    let parameter: Vec<Value<'_>> = target.into_iter().chain([Value::from(about())]).chain(answer.map(Value::from)).collect();
    Notification::action_invoked(emitter, app_id, id, &act.name, parameter).await
}

/// Passes what happens to the notifications on to their programs.
pub fn watch(conn: zbus::blocking::Connection) {
    // Left by an earlier run.
    if let Some(dir) = picture_dir() {
        let _ = std::fs::remove_dir_all(dir);
    }
    std::thread::spawn(move || {
        let run = || -> zbus::Result<()> {
            let service = zbus::blocking::Proxy::new(&conn, SERVICE, SERVICE_PATH, SERVICE)?;
            let iface = conn.object_server().interface::<_, Notification>(super::PATH)?;
            let shown = iface.get().shown.clone();
            for m in service.receive_all_signals()? {
                let header = m.header();
                let what = header.member().map(|m| m.as_str().to_string()).unwrap_or_default();
                let body = m.body();
                let (note, word) = match what.as_str() {
                    "NotificationClosed" => (body.deserialize::<(u32, u32)>()?.0, String::new()),
                    "ActivationToken" | "ActionInvoked" | "NotificationReplied" => body.deserialize::<(u32, String)>()?,
                    _ => continue,
                };
                let mut all = shown.lock().expect("notes");
                let Some(key) = all.iter().find(|(_, s)| s.note == note).map(|(k, _)| k.clone()) else { continue };
                let Some(sent) = all.get_mut(&key) else { continue };
                let (name, answer) = match what.as_str() {
                    "NotificationClosed" => {
                        forget_picture(all.remove(&key).and_then(|s| s.picture));
                        continue;
                    }
                    "ActivationToken" => {
                        sent.token = word;
                        continue;
                    }
                    "NotificationReplied" => ("inline-reply".to_string(), Some(word)),
                    _ => (word, None),
                };
                let Some(a) = sent.actions.get(&name) else { continue };
                let act = Action { name: a.name.clone(), target: a.target.as_ref().and_then(|t| t.try_clone().ok()) };
                let token = std::mem::take(&mut sent.token);
                drop(all);
                if let Err(e) = zbus::block_on(used(iface.signal_emitter(), &key, act, token, answer)) {
                    eprintln!("favor-portal: notification of {}: {e}", key.0);
                }
            }
            Ok(())
        };
        if let Err(e) = run() {
            eprintln!("favor-portal: notifications: {e}");
        }
    });
}

#[cfg(test)]
mod tests {
    use super::*;

    fn dict<'a>(list: impl IntoIterator<Item = (&'static str, Value<'a>)>) -> Vardict {
        list.into_iter().map(|(k, v)| (k.to_string(), super::super::owned(v))).collect()
    }

    #[test]
    fn equal_notes_share_a_place() {
        let mut shown = HashMap::new();
        let key = |id: &str| ("org.app".to_string(), id.to_string());
        let sent = |note: u32| Sent { note, ..Sent::default() };
        assert!(put(&mut shown, key("a"), Sent { picture: Some("/a.png".into()), ..sent(1) }).is_empty());
        assert!(put(&mut shown, key("b"), sent(2)).is_empty());
        assert!(put(&mut shown, key("c"), sent(1)).iter().all(|s| s.picture.is_none()));
        assert_eq!(shown[&key("c")].picture, Some("/a.png".into()));
        assert_eq!(put(&mut shown, key("b"), sent(3)).len(), 1);
        assert_eq!((shown.len(), shown[&key("c")].note, shown[&key("b")].note), (2, 1, 3));
    }

    #[test]
    fn a_message_with_an_answer() {
        let reply = HashMap::from([
            ("label", Value::from("Reply")),
            ("action", Value::from("app.reply")),
            ("target", Value::from(42u32)),
            ("purpose", Value::from("im.reply-with-text")),
        ]);
        let read = HashMap::from([("label", Value::from("Read")), ("action", Value::from("read"))]);
        let d = dict([
            ("title", Value::from("Anna")),
            ("body", Value::from("1 < 2 & so on")),
            ("icon", Value::from(("themed", Value::from(vec!["mail-unread", "mail"])))),
            ("default-action", Value::from("app.open")),
            ("buttons", Value::from(vec![reply, read])),
            ("display-hint", Value::from(vec!["transient"])),
            ("priority", Value::from("low")),
        ]);
        let n = note("org.example.Chat", &d);
        assert_eq!((n.title.as_str(), n.body.as_str(), n.icon.as_str()), ("Anna", "1 &lt; 2 &amp; so on", "mail-unread"));
        assert_eq!(n.buttons, ["default", "", "inline-reply", "Reply", "button-1", "Read"]);
        assert_eq!(n.actions["inline-reply"].name, "app.reply");
        assert_eq!(u32::try_from(n.actions["inline-reply"].target.as_ref().unwrap()).unwrap(), 42);
        assert_eq!(n.actions["button-1"].name, "read");
        assert_eq!(u8::try_from(&n.hints["urgency"]).unwrap(), 0);
        assert!(bool::try_from(&n.hints["transient"]).unwrap() && !n.hints.contains_key("resident"));
        assert_eq!(<&str>::try_from(&n.hints["desktop-entry"]).unwrap(), "org.example.Chat");
        assert_eq!(n.timeout, -1);
    }

    #[test]
    fn a_call_rings_until_it_is_answered() {
        let n = note("a.b", &dict([("title", Value::from("Call")), ("category", Value::from("call.incoming"))]));
        assert_eq!((n.timeout, u8::try_from(&n.hints["urgency"]).unwrap()), (0, 2));
        // Without an action of its own a click opens the program: the shell does that.
        assert!(n.buttons.is_empty());
    }

    #[test]
    fn programs_on_the_bus() {
        assert_eq!(program_path("org.gnome.Fractal-dev"), "/org/gnome/Fractal_dev");
    }
}
