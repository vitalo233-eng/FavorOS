//! Programs that keep the screen on or the computer awake: `org.freedesktop.ScreenSaver`
//! (players, browsers, games) and `org.freedesktop.PowerManagement.Inhibit` (downloads).
//! The shell gets the whole list as `awake <json>` and obeys it; the list also says who does it.

use std::sync::{Arc, Mutex};
use std::time::Instant;
use zbus::object_server::SignalEmitter;

use crate::Shared;

#[derive(Debug, Clone, PartialEq)]
pub struct Hold {
    cookie: u32,
    from: (usize, String),
    app: String,
    reason: String,
    /// The computer must not sleep, the screen may go off.
    sleep_only: bool,
}

#[derive(Debug, Default)]
pub struct Awake {
    next: u32,
    holds: Vec<Hold>,
    /// The session is locked.
    pub locked: bool,
    /// When the person last used the keyboard, mouse or screen.
    pub used_at: Option<Instant>,
}

impl Awake {
    fn add(&mut self, from: (usize, String), app: String, reason: String, sleep_only: bool) -> u32 {
        self.next = self.next.wrapping_add(1).max(1);
        self.holds.push(Hold { cookie: self.next, from, app, reason, sleep_only });
        self.next
    }

    /// Only the program itself takes its hold back.
    fn remove(&mut self, from: &(usize, String), cookie: u32) -> bool {
        let before = self.holds.len();
        self.holds.retain(|h| !(h.cookie == cookie && h.from == *from));
        self.holds.len() != before
    }

    /// A program is gone, and its holds with it.
    fn forget(&mut self, from: &(usize, String)) -> bool {
        let before = self.holds.len();
        self.holds.retain(|h| h.from != *from);
        self.holds.len() != before
    }

    pub fn line(&self) -> String {
        let item = |h: &Hold| {
            format!("{{\"app\":{},\"reason\":{},\"sleep_only\":{}}}", crate::esc(&h.app), crate::esc(&h.reason), h.sleep_only)
        };
        format!("awake [{}]", self.holds.iter().map(item).collect::<Vec<_>>().join(","))
    }

    fn idle_ms(&self) -> u32 {
        self.used_at.map_or(0, |t| u32::try_from(t.elapsed().as_millis()).unwrap_or(u32::MAX))
    }
}

fn tell_shell(store: &Shared) {
    let mut st = store.lock().expect("store");
    let line = st.awake.line();
    st.broadcast(&line);
}

fn sender(header: &zbus::message::Header<'_>) -> String {
    header.sender().map(|s| s.to_string()).unwrap_or_default()
}

/// One of the two interfaces, on one bus.
struct Holder {
    store: Shared,
    bus: usize,
    sleep_only: bool,
}

impl Holder {
    fn hold(&self, header: &zbus::message::Header<'_>, app: String, reason: String) -> u32 {
        let cookie = self.store.lock().expect("store").awake.add((self.bus, sender(header)), app, reason, self.sleep_only);
        tell_shell(&self.store);
        cookie
    }

    fn release(&self, header: &zbus::message::Header<'_>, cookie: u32) {
        let gone = self.store.lock().expect("store").awake.remove(&(self.bus, sender(header)), cookie);
        if gone {
            tell_shell(&self.store);
        }
    }
}

pub struct ScreenSaver(Holder);

#[zbus::interface(name = "org.freedesktop.ScreenSaver")]
impl ScreenSaver {
    fn inhibit(&self, application_name: String, reason_for_inhibit: String, #[zbus(header)] header: zbus::message::Header<'_>) -> u32 {
        self.0.hold(&header, application_name, reason_for_inhibit)
    }

    #[zbus(name = "UnInhibit")]
    fn un_inhibit(&self, cookie: u32, #[zbus(header)] header: zbus::message::Header<'_>) {
        self.0.release(&header, cookie);
    }

    fn lock(&self) {
        self.0.store.lock().expect("store").broadcast("lock");
    }

    fn simulate_user_activity(&self) {
        self.0.store.lock().expect("store").broadcast("activity");
    }

    fn get_active(&self) -> bool {
        self.0.store.lock().expect("store").awake.locked
    }

    /// The lock screen is not turned on and off by programs; they may only lock.
    fn set_active(&self, active: bool) -> bool {
        if active {
            self.lock();
        }
        active
    }

    fn get_active_time(&self) -> u32 {
        if self.get_active() {
            self.get_session_idle_time()
        } else {
            0
        }
    }

    /// Milliseconds without input: messengers show «away» by it.
    fn get_session_idle_time(&self) -> u32 {
        self.0.store.lock().expect("store").awake.idle_ms()
    }

    #[zbus(signal)]
    pub async fn active_changed(emitter: &SignalEmitter<'_>, active: bool) -> zbus::Result<()>;
}

pub struct PowerInhibit(Holder);

#[zbus::interface(name = "org.freedesktop.PowerManagement.Inhibit")]
impl PowerInhibit {
    fn inhibit(&self, application: String, reason: String, #[zbus(header)] header: zbus::message::Header<'_>) -> u32 {
        self.0.hold(&header, application, reason)
    }

    #[zbus(name = "UnInhibit")]
    fn un_inhibit(&self, cookie: u32, #[zbus(header)] header: zbus::message::Header<'_>) {
        self.0.release(&header, cookie);
    }

    fn has_inhibit(&self) -> bool {
        !self.0.store.lock().expect("store").awake.holds.is_empty()
    }
}

/// Both spellings of the path are in use.
pub const PATHS: [&str; 2] = ["/org/freedesktop/ScreenSaver", "/ScreenSaver"];

/// Adds the two services to a bus and drops the holds of programs that leave it.
pub fn serve(conn: &zbus::blocking::Connection, store: &Shared, bus: usize) {
    let holder = |sleep_only| Holder { store: store.clone(), bus, sleep_only };
    let run = || -> zbus::Result<()> {
        for path in PATHS {
            conn.object_server().at(path, ScreenSaver(holder(false)))?;
        }
        conn.object_server().at("/org/freedesktop/PowerManagement/Inhibit", PowerInhibit(holder(true)))?;
        conn.object_server().at("/org/freedesktop/PowerManagement", PowerInhibit(holder(true)))?;
        // Another desktop may run on this bus: then its own service stays.
        for name in ["org.freedesktop.ScreenSaver", "org.freedesktop.PowerManagement", "org.freedesktop.PowerManagement.Inhibit"] {
            if let Err(e) = conn.request_name_with_flags(name, zbus::fdo::RequestNameFlags::DoNotQueue.into()) {
                eprintln!("favor-notifyd: {name}: {e}");
            }
        }
        Ok(())
    };
    if let Err(e) = run() {
        eprintln!("favor-notifyd: screen saver service: {e}");
        return;
    }
    let (conn, store) = (conn.clone(), store.clone());
    std::thread::spawn(move || {
        let Ok(changes) = zbus::blocking::fdo::DBusProxy::new(&conn).and_then(|p| p.receive_name_owner_changed()) else { return };
        for change in changes {
            let Ok(args) = change.args() else { continue };
            if args.new_owner().is_none() && args.name().starts_with(':') {
                let gone = store.lock().expect("store").awake.forget(&(bus, args.name().to_string()));
                if gone {
                    tell_shell(&store);
                }
            }
        }
    });
}

/// Tells the programs that the screen was locked or unlocked (KeePassXC locks its base too).
pub fn announce_lock(conns: &[zbus::blocking::Connection], store: &Arc<Mutex<crate::Store>>, locked: bool) {
    if std::mem::replace(&mut store.lock().expect("store").awake.locked, locked) == locked {
        return;
    }
    for conn in conns {
        for path in PATHS {
            if let Ok(iface) = conn.object_server().interface::<_, ScreenSaver>(path) {
                let _ = zbus::block_on(ScreenSaver::active_changed(iface.signal_emitter(), locked));
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn holds_belong_to_their_program() {
        let mut a = Awake::default();
        let (film, load) = ((1, ":1.5".to_string()), (1, ":1.6".to_string()));
        let c1 = a.add(film.clone(), "mpv".into(), "Film \"A\"".into(), false);
        let c2 = a.add(load.clone(), "Steam".into(), "Download".into(), true);
        assert_ne!(c1, c2);
        assert_eq!(
            a.line(),
            r#"awake [{"app":"mpv","reason":"Film \"A\"","sleep_only":false},{"app":"Steam","reason":"Download","sleep_only":true}]"#
        );
        assert!(!a.remove(&load, c1) && !a.remove(&(2, ":1.5".into()), c1));
        assert!(a.remove(&film, c1) && !a.remove(&film, c1));
        assert!(a.forget(&load));
        assert_eq!(a.line(), "awake []");
    }
}
