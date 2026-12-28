//! `GlobalShortcuts` backend: «push to talk» and «start recording» work whatever window is in
//! front. The person chooses the keys in `favor-shortcuts` when a program asks for the first
//! time; the shell (`favor_config::open_request::HOTKEYS`) tells when they are pressed.

use super::{dialog, get_str, owned};
use favor_config::open_request;
use favor_config::program_keys::{self, ProgramKey};
use favor_input::Combo;
use std::collections::HashMap;
use std::io::{BufRead, BufReader};
use std::os::unix::net::UnixStream;
use std::sync::{Arc, Mutex};
use zbus::object_server::SignalEmitter;
use zbus::zvariant::{OwnedObjectPath, OwnedValue, Value};

type Vardict = HashMap<String, OwnedValue>;
type Listed = Vec<(String, Vardict)>;

#[derive(Default)]
struct Bound {
    program: String,
    /// What the program asked for in this session: the id and what it does.
    asked: Vec<(String, String)>,
    /// The keys the shell knows of, in the order of `asked`.
    keys: Vec<ProgramKey>,
    stream: Option<UnixStream>,
}

type Sessions = Arc<Mutex<HashMap<OwnedObjectPath, Bound>>>;

impl Bound {
    fn hang_up(&mut self) {
        if let Some(s) = self.stream.take() {
            let _ = s.shutdown(std::net::Shutdown::Both);
        }
    }
}

struct Session {
    path: OwnedObjectPath,
    sessions: Sessions,
}

#[zbus::interface(name = "org.freedesktop.impl.portal.Session")]
impl Session {
    async fn close(&self, #[zbus(connection)] conn: &zbus::Connection) {
        if let Some(mut b) = self.sessions.lock().expect("sessions").remove(&self.path) {
            b.hang_up();
        }
        let (conn, path) = (conn.clone(), self.path.clone());
        // Not from inside its own call.
        conn.clone()
            .executor()
            .spawn(async move { conn.object_server().remove::<Session, _>(&path).await }, "forget the session")
            .detach();
    }

    #[zbus(property)]
    fn version(&self) -> u32 {
        1
    }
}

#[derive(Default)]
pub struct GlobalShortcuts {
    sessions: Sessions,
}

/// `CTRL+ALT+m` of the shortcuts specification: modifiers and the name of a key symbol.
fn trigger(text: &str) -> Option<Combo> {
    let mut c = Combo::default();
    let (mods, key) = text.rsplit_once('+').unwrap_or(("", text));
    for m in mods.split('+').filter(|m| !m.is_empty()) {
        match m.to_ascii_uppercase().as_str() {
            "CTRL" => c.ctrl = true,
            "ALT" => c.alt = true,
            "SHIFT" => c.shift = true,
            "LOGO" | "SUPER" => c.sup = true,
            _ => return None,
        }
    }
    let name = key.to_ascii_lowercase().replace('_', "");
    let name = match name.as_str() {
        "prior" => "pageup",
        "next" => "pagedown",
        "scrolllock" => "scrolllock",
        "controll" => "leftctrl",
        "controlr" => "rightctrl",
        other => match other.strip_prefix("kp") {
            Some("add") => "numplus",
            Some("subtract") => "numminus",
            Some(k) => return key_named(c, &format!("num{k}")),
            None => other,
        },
    };
    key_named(c, name)
}

fn key_named(mut c: Combo, name: &str) -> Option<Combo> {
    c.key = favor_input::shortcuts::key_code(name)?;
    Some(c)
}

/// Keys a program may suggest: a bare letter would write along with everything typed, that is
/// for the person to choose.
fn may_suggest(c: Combo) -> bool {
    let function = matches!(c.key, 59..=68 | 87 | 88 | 183..=194);
    function || c.ctrl || c.alt || c.sup
}

/// What the program asked for with what is known already: the keys and whether to ask the person.
fn merged(program: &str, asked: &[(String, String, String)], saved: &[ProgramKey]) -> (Vec<ProgramKey>, bool) {
    let mut ask = false;
    let mut taken: Vec<String> = saved.iter().map(|k| k.combo.clone()).collect();
    let keys = asked
        .iter()
        .map(|(id, title, wish)| {
            let combo = match saved.iter().find(|k| k.program == program && k.id == *id) {
                Some(k) => k.combo.clone(),
                None => {
                    ask = true;
                    let wish = trigger(wish).filter(|c| may_suggest(*c)).map(|c| c.to_string());
                    wish.filter(|w| !taken.contains(w)).unwrap_or_default()
                }
            };
            taken.push(combo.clone());
            ProgramKey { program: program.into(), id: id.clone(), combo, title: title.clone() }
        })
        .collect();
    (keys, ask)
}

/// Puts the keys of one program into the list of all.
fn keep(keys: &[ProgramKey]) {
    let mut all = program_keys::load();
    for k in keys {
        match all.iter_mut().find(|o| o.program == k.program && o.id == k.id) {
            Some(o) => *o = k.clone(),
            None => all.push(k.clone()),
        }
    }
    if let Err(e) = program_keys::save(&all) {
        eprintln!("favor-portal: shortcuts are not saved: {e}");
    }
}

fn listed(keys: &[ProgramKey]) -> Listed {
    let one = |k: &ProgramKey| {
        let about = [("description", &k.title), ("trigger_description", &k.combo)];
        (k.id.clone(), about.into_iter().map(|(n, v)| (n.to_string(), owned(Value::from(v.as_str())))).collect())
    };
    keys.iter().map(one).collect()
}

fn results(keys: &[ProgramKey]) -> Vardict {
    HashMap::from([("shortcuts".to_string(), owned(Value::from(listed(keys))))])
}

/// The window where the person chooses; `None` when they do not want these shortcuts.
async fn choose(conn: &zbus::Connection, handle: OwnedObjectPath, parent: &str, program: &str, keys: &[ProgramKey]) -> Option<Vec<ProgramKey>> {
    let mut args = vec!["--program".to_string(), super::program_name(program)];
    for k in keys {
        args.extend(["--key".to_string(), k.id.clone(), k.title.clone(), k.combo.clone()]);
    }
    let out = dialog::run(conn, handle, parent, "favor-shortcuts", &args).await?;
    let answer: HashMap<&str, &str> = out.lines().filter_map(|l| l.split_once('\t')).collect();
    let key = |k: &ProgramKey| ProgramKey { combo: answer.get(k.id.as_str()).unwrap_or(&"").to_string(), ..k.clone() };
    Some(keys.iter().map(key).collect())
}

/// `down 2 1234 token` or `up 2 1234`: pressed, which one, when, the right to come to the front.
fn heard(line: &str) -> Option<(bool, usize, u64, String)> {
    let mut w = line.split(' ');
    let down = match w.next()? {
        "down" => true,
        "up" => false,
        _ => return None,
    };
    Some((down, w.next()?.parse().ok()?, w.next()?.parse().ok()?, w.next().unwrap_or_default().to_string()))
}

impl GlobalShortcuts {
    /// Tells the shell the keys of this session and passes on what it hears.
    fn listen(sessions: &Sessions, emitter: SignalEmitter<'static>, session: OwnedObjectPath, keys: Vec<ProgramKey>) {
        let list: String = keys.iter().map(|k| format!("{}\n", k.combo)).collect();
        let stream = open_request::listen(&format!("{}{list}", open_request::HOTKEYS));
        let reader = match stream.and_then(|s| Ok((s.try_clone()?, s))) {
            Ok((reader, s)) => {
                let mut all = sessions.lock().expect("sessions");
                let Some(b) = all.get_mut(&session) else { return };
                b.hang_up();
                b.stream = Some(s);
                b.keys = keys.clone();
                reader
            }
            Err(e) => {
                eprintln!("favor-portal: the shell takes no shortcuts: {e}");
                if let Some(b) = sessions.lock().expect("sessions").get_mut(&session) {
                    b.keys = keys;
                }
                return;
            }
        };
        std::thread::spawn(move || {
            for line in BufReader::new(reader).lines().map_while(Result::ok) {
                let Some((down, i, time, token)) = heard(&line) else { continue };
                let Some(k) = keys.get(i) else { continue };
                let about = HashMap::from([("activation_token", Value::from(token))]);
                let _ = zbus::block_on(async {
                    if down {
                        Self::activated(&emitter, session.clone(), &k.id, time, about).await
                    } else {
                        Self::deactivated(&emitter, session.clone(), &k.id, time, HashMap::new()).await
                    }
                });
            }
        });
    }
}

#[zbus::interface(name = "org.freedesktop.impl.portal.GlobalShortcuts")]
impl GlobalShortcuts {
    async fn create_session(
        &self,
        _handle: OwnedObjectPath,
        session_handle: OwnedObjectPath,
        app_id: String,
        _options: Vardict,
        #[zbus(connection)] conn: &zbus::Connection,
    ) -> (u32, Vardict) {
        let session = Session { path: session_handle.clone(), sessions: self.sessions.clone() };
        if conn.object_server().at(&session_handle, session).await.is_err() {
            return (2, HashMap::new());
        }
        let bound = Bound { program: app_id, ..Bound::default() };
        self.sessions.lock().expect("sessions").insert(session_handle, bound);
        (0, HashMap::new())
    }

    async fn bind_shortcuts(
        &self,
        handle: OwnedObjectPath,
        session_handle: OwnedObjectPath,
        shortcuts: Listed,
        parent: String,
        _options: Vardict,
        #[zbus(connection)] conn: &zbus::Connection,
        #[zbus(signal_emitter)] emitter: SignalEmitter<'_>,
    ) -> (u32, Vardict) {
        let program = self.sessions.lock().expect("sessions").get(&session_handle).map(|b| b.program.clone());
        let Some(program) = program else { return (2, HashMap::new()) };
        let asked: Vec<(String, String, String)> = shortcuts
            .iter()
            .filter(|(id, _)| !id.is_empty() && program_keys::is_plain(id))
            .take(program_keys::MOST)
            .map(|(id, about)| {
                let title = get_str(about, "description").replace(char::is_control, " ");
                (id.clone(), if title.trim().is_empty() { id.clone() } else { title }, get_str(about, "preferred_trigger"))
            })
            .collect();
        let (mut keys, ask) = merged(&program, &asked, &program_keys::load());
        if ask {
            match choose(conn, handle, &parent, &program, &keys).await {
                Some(chosen) => keys = chosen,
                None => return (1, HashMap::new()),
            }
        }
        keep(&keys);
        if let Some(b) = self.sessions.lock().expect("sessions").get_mut(&session_handle) {
            b.asked = asked.into_iter().map(|(id, title, _)| (id, title)).collect();
        }
        let found = results(&keys);
        Self::listen(&self.sessions, emitter.to_owned(), session_handle, keys);
        (0, found)
    }

    async fn list_shortcuts(&self, _handle: OwnedObjectPath, session_handle: OwnedObjectPath) -> (u32, Vardict) {
        let all = self.sessions.lock().expect("sessions");
        let Some(b) = all.get(&session_handle) else { return (2, HashMap::new()) };
        if !b.asked.is_empty() {
            return (0, results(&b.keys));
        }
        let program = b.program.clone();
        drop(all);
        let saved: Vec<ProgramKey> = program_keys::load().into_iter().filter(|k| k.program == program).collect();
        (0, results(&saved))
    }

    async fn configure_shortcuts(
        &self,
        session_handle: OwnedObjectPath,
        parent: String,
        _options: Vardict,
        #[zbus(connection)] conn: &zbus::Connection,
    ) {
        let (program, keys) = match self.sessions.lock().expect("sessions").get(&session_handle) {
            Some(b) if !b.keys.is_empty() => (b.program.clone(), b.keys.clone()),
            _ => return,
        };
        // Not held up by the window: the answer is the list's change, seen by `follow_changes`.
        let request = OwnedObjectPath::try_from(format!("{}/configure", session_handle.as_str()));
        let (conn, Ok(request)) = (conn.clone(), request) else { return };
        conn.clone()
            .executor()
            .spawn(
                async move {
                    if let Some(chosen) = choose(&conn, request, &parent, &program, &keys).await {
                        keep(&chosen);
                    }
                },
                "choose shortcuts",
            )
            .detach();
    }

    #[zbus(signal)]
    async fn activated(
        emitter: &SignalEmitter<'_>,
        session_handle: OwnedObjectPath,
        shortcut_id: &str,
        timestamp: u64,
        options: HashMap<&str, Value<'_>>,
    ) -> zbus::Result<()>;

    #[zbus(signal)]
    async fn deactivated(
        emitter: &SignalEmitter<'_>,
        session_handle: OwnedObjectPath,
        shortcut_id: &str,
        timestamp: u64,
        options: HashMap<&str, Value<'_>>,
    ) -> zbus::Result<()>;

    #[zbus(signal)]
    async fn shortcuts_changed(emitter: &SignalEmitter<'_>, session_handle: OwnedObjectPath, shortcuts: Listed) -> zbus::Result<()>;

    #[zbus(property, name = "version")]
    fn version(&self) -> u32 {
        2
    }
}

/// Called every few seconds: keys changed in Settings reach the programs, and a shell that was
/// started anew learns the keys again.
pub fn follow_changes(conn: &zbus::blocking::Connection) {
    static SEEN: Mutex<Option<std::time::SystemTime>> = Mutex::new(None);
    let Ok(iface) = conn.object_server().interface::<_, GlobalShortcuts>(super::PATH) else { return };
    let sessions = iface.get().sessions.clone();
    if sessions.lock().expect("sessions").is_empty() {
        return;
    }
    let now = std::fs::metadata(program_keys::path()).and_then(|m| m.modified()).ok();
    let changed = std::mem::replace(&mut *SEEN.lock().expect("seen"), now) != now;
    let saved = if changed { program_keys::load() } else { Vec::new() };
    let mut again = Vec::new();
    for (path, b) in sessions.lock().expect("sessions").iter() {
        if b.keys.is_empty() {
            continue;
        }
        let mut keys = b.keys.clone();
        for k in &mut keys {
            if let Some(s) = saved.iter().find(|s| s.program == k.program && s.id == k.id) {
                k.combo = s.combo.clone();
            }
        }
        let differs = keys != b.keys;
        if differs || b.stream.as_ref().is_none_or(is_over) {
            again.push((path.clone(), keys, differs));
        }
    }
    let emitter = iface.signal_emitter().to_owned();
    for (path, keys, differs) in again {
        if differs {
            let _ = zbus::block_on(GlobalShortcuts::shortcuts_changed(&emitter, path.clone(), listed(&keys)));
        }
        GlobalShortcuts::listen(&sessions, emitter.clone(), path, keys);
    }
}

/// The other side has gone.
fn is_over(s: &UnixStream) -> bool {
    use std::os::fd::AsRawFd;
    let mut p = libc::pollfd { fd: s.as_raw_fd(), events: 0, revents: 0 };
    // SAFETY: one valid descriptor, no waiting.
    unsafe { libc::poll(&mut p, 1, 0) > 0 && p.revents & (libc::POLLHUP | libc::POLLERR) != 0 }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn triggers_of_the_specification() {
        let is = |t: &str| trigger(t).map(|c| c.to_string());
        assert_eq!(is("CTRL+ALT+m").as_deref(), Some("Ctrl+Alt+M"));
        assert_eq!(is("LOGO+Page_Up").as_deref(), Some("Super+PageUp"));
        assert_eq!(is("KP_Add").as_deref(), Some("NumPlus"));
        assert_eq!(is("SHIFT+KP_7").as_deref(), Some("Shift+Num7"));
        assert_eq!(is("F9").as_deref(), Some("F9"));
        assert_eq!(is("CTRL+nosuchkey"), None);
        assert!(!may_suggest(trigger("v").unwrap()) && !may_suggest(trigger("SHIFT+v").unwrap()));
    }

    #[test]
    fn known_shortcuts_are_not_asked_again() {
        let asked = |id: &str, wish: &str| (id.to_string(), id.to_uppercase(), wish.to_string());
        let list = [asked("talk", "v"), asked("mute", "CTRL+m"), asked("deafen", "CTRL+d")];
        let other = ProgramKey { program: "obs".into(), id: "rec".into(), combo: "Ctrl+D".into(), title: String::new() };
        let (keys, ask) = merged("chat", &list, &[other.clone()]);
        assert!(ask);
        assert_eq!(keys.iter().map(|k| k.combo.as_str()).collect::<Vec<_>>(), ["", "Ctrl+M", ""]);
        let mut saved = keys.clone();
        saved[0].combo = "Mouse4".into();
        let (keys, ask) = merged("chat", &list, &saved);
        assert!(!ask && keys == saved);
        assert_eq!(heard("down 2 10 tok"), Some((true, 2, 10, "tok".into())));
        assert_eq!(heard("up 0 11"), Some((false, 0, 11, String::new())));
        assert_eq!(heard("what"), None);
    }
}
