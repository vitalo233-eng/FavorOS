//! `Inhibit` backend: programs in Flatpak keep the screen on or the computer awake through the
//! session's screen saver service, which also shows who does it in quick settings.

use std::collections::HashMap;
use std::sync::{Arc, Mutex};
use zbus::object_server::SignalEmitter;
use zbus::zvariant::{OwnedObjectPath, OwnedValue, Value};

const SUSPEND: u32 = 4;
const IDLE: u32 = 8;

/// The service that holds: name, path and interface (the same word for both).
const SCREEN: (&str, &str) = ("org.freedesktop.ScreenSaver", "/org/freedesktop/ScreenSaver");
const SLEEP: (&str, &str) = ("org.freedesktop.PowerManagement.Inhibit", "/org/freedesktop/PowerManagement/Inhibit");

/// Which service keeps what the flags ask for; signing out and switching users are not held up.
fn service(flags: u32) -> Option<(&'static str, &'static str)> {
    if flags & IDLE != 0 {
        Some(SCREEN)
    } else if flags & SUSPEND != 0 {
        Some(SLEEP)
    } else {
        None
    }
}

/// Lives as long as the program wants it held.
struct Held {
    service: (&'static str, &'static str),
    cookie: u32,
    path: OwnedObjectPath,
}

#[zbus::interface(name = "org.freedesktop.impl.portal.Request")]
impl Held {
    async fn close(&self, #[zbus(connection)] conn: &zbus::Connection) {
        let (name, path) = self.service;
        let _ = conn.call_method(Some(name), path, Some(name), "UnInhibit", &(self.cookie)).await;
        let (conn, path) = (conn.clone(), self.path.clone());
        // Not from inside its own call.
        conn.clone()
            .executor()
            .spawn(async move { conn.object_server().remove::<Held, _>(&path).await }, "forget the request")
            .detach();
    }
}

/// Sessions that want to know of the lock screen.
type Monitors = Arc<Mutex<Vec<OwnedObjectPath>>>;

struct MonitorSession {
    path: OwnedObjectPath,
    monitors: Monitors,
}

#[zbus::interface(name = "org.freedesktop.impl.portal.Session")]
impl MonitorSession {
    async fn close(&self, #[zbus(connection)] conn: &zbus::Connection) {
        self.monitors.lock().expect("monitors").retain(|p| *p != self.path);
        let (conn, path) = (conn.clone(), self.path.clone());
        conn.clone()
            .executor()
            .spawn(async move { conn.object_server().remove::<MonitorSession, _>(&path).await }, "forget the session")
            .detach();
    }

    #[zbus(property)]
    fn version(&self) -> u32 {
        1
    }
}

#[derive(Default)]
pub struct Inhibit {
    monitors: Monitors,
}

/// The session runs; the lock screen is on or off.
fn state(locked: bool) -> HashMap<&'static str, Value<'static>> {
    const RUNNING: u32 = 1;
    HashMap::from([("screensaver-active", Value::from(locked)), ("session-state", Value::from(RUNNING))])
}

#[zbus::interface(name = "org.freedesktop.impl.portal.Inhibit")]
impl Inhibit {
    async fn inhibit(
        &self,
        handle: OwnedObjectPath,
        app_id: String,
        _window: String,
        flags: u32,
        options: HashMap<String, OwnedValue>,
        #[zbus(connection)] conn: &zbus::Connection,
    ) -> zbus::fdo::Result<()> {
        let Some(service) = service(flags) else { return Ok(()) };
        let (name, path) = service;
        let reason = super::get_str(&options, "reason");
        let reply = conn
            .call_method(Some(name), path, Some(name), "Inhibit", &(app_id, reason))
            .await
            .map_err(|e| zbus::fdo::Error::Failed(e.to_string()))?;
        let cookie: u32 = reply.body().deserialize().map_err(|e| zbus::fdo::Error::Failed(e.to_string()))?;
        conn.object_server().at(&handle, Held { service, cookie, path: handle.clone() }).await?;
        Ok(())
    }

    async fn create_monitor(
        &self,
        _handle: OwnedObjectPath,
        session_handle: OwnedObjectPath,
        _app_id: String,
        _window: String,
        #[zbus(connection)] conn: &zbus::Connection,
        #[zbus(signal_emitter)] emitter: SignalEmitter<'_>,
    ) -> u32 {
        let session = MonitorSession { path: session_handle.clone(), monitors: self.monitors.clone() };
        if conn.object_server().at(&session_handle, session).await.is_err() {
            return 2;
        }
        self.monitors.lock().expect("monitors").push(session_handle.clone());
        let locked = conn.call_method(Some(SCREEN.0), SCREEN.1, Some(SCREEN.0), "GetActive", &()).await;
        let locked = locked.ok().and_then(|m| m.body().deserialize::<bool>().ok()).unwrap_or(false);
        let _ = Self::state_changed(&emitter, session_handle, state(locked)).await;
        0
    }

    fn query_end_response(&self, _session_handle: OwnedObjectPath) {}

    #[zbus(signal)]
    async fn state_changed(
        emitter: &SignalEmitter<'_>,
        session_handle: OwnedObjectPath,
        state: HashMap<&str, Value<'_>>,
    ) -> zbus::Result<()>;

    #[zbus(property)]
    fn version(&self) -> u32 {
        3
    }
}

/// Passes the lock screen's coming and going on to the programs that watch it.
pub fn watch_lock(conn: zbus::blocking::Connection) {
    std::thread::spawn(move || {
        let run = || -> zbus::Result<()> {
            let saver = zbus::blocking::Proxy::new(&conn, SCREEN.0, SCREEN.1, SCREEN.0)?;
            let inhibit = conn.object_server().interface::<_, Inhibit>(super::PATH)?;
            for change in saver.receive_signal("ActiveChanged")? {
                let locked: bool = change.body().deserialize()?;
                let sessions = inhibit.get().monitors.lock().expect("monitors").clone();
                for s in sessions {
                    zbus::block_on(Inhibit::state_changed(inhibit.signal_emitter(), s, state(locked)))?;
                }
            }
            Ok(())
        };
        if let Err(e) = run() {
            eprintln!("favor-portal: lock screen news: {e}");
        }
    });
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn flags_choose_the_service() {
        assert_eq!(service(IDLE | SUSPEND), Some(SCREEN));
        assert_eq!(service(SUSPEND | 1), Some(SLEEP));
        assert_eq!(service(3), None);
    }
}
