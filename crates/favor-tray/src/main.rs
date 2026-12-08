//! favor-tray — the FavorOS system tray (runs as the desktop user, on the user's session bus).
//!
//! * `org.kde.StatusNotifierWatcher`: programs register their tray icons here (Telegram,
//!   Discord, Steam, Electron and Qt apps, libappindicator / Ayatana).
//! * Host: reads every item (icon pixmap or icon name, title, tooltip, status) and writes
//!   `$XDG_RUNTIME_DIR/favor-tray/items.json` (+ PNG icons) for the top panel.
//! * Control socket `$XDG_RUNTIME_DIR/favor-tray/ctl` (one command per connection):
//!   `activate KEY X Y`, `secondary KEY X Y`, `scroll KEY DELTA`, `menu KEY` (→ JSON menu),
//!   `click KEY ID` (dbusmenu item).

mod icons;
mod menu;
mod xembed;

use std::io::{BufRead, BufReader, Write};
use std::os::unix::net::{UnixListener, UnixStream};
use std::path::PathBuf;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use serde::Serialize;
use zbus::blocking::{Connection, Proxy};
use zbus::message::Header;
use zbus::object_server::SignalEmitter;
use zbus::zvariant::OwnedValue;

const WATCHER_PATH: &str = "/StatusNotifierWatcher";
const ITEM_IFACE: &str = "org.kde.StatusNotifierItem";

/// A registered item: D-Bus name + object path ("key" = "name/path").
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
struct ItemRef {
    service: String,
    path: String,
}

impl ItemRef {
    fn key(&self) -> String {
        format!("{}{}", self.service, self.path)
    }
}

type Items = Arc<Mutex<Vec<ItemRef>>>;

struct Watcher {
    items: Items,
}

#[zbus::interface(name = "org.kde.StatusNotifierWatcher")]
impl Watcher {
    /// `service` is a bus name (KDE) or an object path (libappindicator: the sender owns it).
    async fn register_status_notifier_item(
        &self,
        service: String,
        #[zbus(header)] hdr: Header<'_>,
        #[zbus(signal_emitter)] emitter: SignalEmitter<'_>,
    ) {
        let sender = hdr.sender().map(|s| s.to_string()).unwrap_or_default();
        let item = if service.starts_with('/') {
            ItemRef { service: sender, path: service }
        } else if service.is_empty() {
            ItemRef { service: sender, path: "/StatusNotifierItem".into() }
        } else {
            ItemRef { service, path: "/StatusNotifierItem".into() }
        };
        let key = item.key();
        {
            let mut v = self.items.lock().expect("items");
            if v.contains(&item) {
                return;
            }
            v.push(item);
        }
        let _ = Self::status_notifier_item_registered(&emitter, &key).await;
    }

    async fn register_status_notifier_host(&self, _service: String, #[zbus(signal_emitter)] emitter: SignalEmitter<'_>) {
        let _ = Self::status_notifier_host_registered(&emitter).await;
    }

    #[zbus(property)]
    fn registered_status_notifier_items(&self) -> Vec<String> {
        self.items.lock().expect("items").iter().map(ItemRef::key).collect()
    }

    #[zbus(property)]
    fn is_status_notifier_host_registered(&self) -> bool {
        true
    }

    #[zbus(property)]
    fn protocol_version(&self) -> i32 {
        0
    }

    #[zbus(signal)]
    async fn status_notifier_item_registered(emitter: &SignalEmitter<'_>, service: &str) -> zbus::Result<()>;

    #[zbus(signal)]
    async fn status_notifier_item_unregistered(emitter: &SignalEmitter<'_>, service: &str) -> zbus::Result<()>;

    #[zbus(signal)]
    async fn status_notifier_host_registered(emitter: &SignalEmitter<'_>) -> zbus::Result<()>;
}

/// What the panel shows for one item.
#[derive(Serialize, Clone, Debug, PartialEq)]
struct ItemState {
    key: String,
    title: String,
    tooltip: String,
    /// PNG / SVG file, empty when no icon could be found.
    icon: String,
    /// "Active", "Passive" (may be hidden) or "NeedsAttention".
    status: String,
    /// Left click opens the menu instead of activating.
    item_is_menu: bool,
    has_menu: bool,
}

fn runtime_dir() -> PathBuf {
    let base = std::env::var_os("XDG_RUNTIME_DIR").map(PathBuf::from).unwrap_or_else(|| PathBuf::from("/tmp"));
    base.join("favor-tray")
}

/// Proxy without a property cache: items change icons and titles all the time.
fn item_proxy<'a>(conn: &'a Connection, it: &'a ItemRef) -> zbus::Result<Proxy<'a>> {
    zbus::blocking::proxy::Builder::new(conn)
        .destination(it.service.as_str())?
        .path(it.path.as_str())?
        .interface(ITEM_IFACE)?
        .cache_properties(zbus::proxy::CacheProperties::No)
        .build()
}

fn prop<T: TryFrom<OwnedValue>>(p: &Proxy<'_>, name: &str) -> Option<T> {
    p.get_property::<OwnedValue>(name).ok().and_then(|v| T::try_from(v).ok())
}

/// Reads one item; `None` when it no longer answers.
fn read_item(conn: &Connection, it: &ItemRef, icon_dir: &std::path::Path) -> Option<ItemState> {
    let p = item_proxy(conn, it).ok()?;
    let id: Option<String> = prop(&p, "Id");
    let status: String = prop(&p, "Status").unwrap_or_else(|| "Active".into());
    let title: String = prop(&p, "Title").or(id.clone()).unwrap_or_default();
    let attention = status == "NeedsAttention";
    let icon_name: String = prop(&p, if attention { "AttentionIconName" } else { "IconName" })
        .filter(|s: &String| !s.is_empty())
        .or_else(|| prop(&p, "IconName"))
        .unwrap_or_default();
    let theme_path: String = prop(&p, "IconThemePath").unwrap_or_default();
    let pixmaps: Vec<(i32, i32, Vec<u8>)> = p
        .get_property::<Vec<(i32, i32, Vec<u8>)>>(if attention { "AttentionIconPixmap" } else { "IconPixmap" })
        .ok()
        .filter(|v| !v.is_empty())
        .or_else(|| p.get_property::<Vec<(i32, i32, Vec<u8>)>>("IconPixmap").ok())
        .unwrap_or_default();
    // Items that vanished do not answer even Status.
    if id.is_none() && prop::<String>(&p, "Status").is_none() && title.is_empty() {
        return None;
    }
    let tooltip: String = p
        .get_property::<(String, Vec<(i32, i32, Vec<u8>)>, String, String)>("ToolTip")
        .ok()
        .map(|t| if t.2.is_empty() { t.3 } else { t.2 })
        .unwrap_or_default();
    let menu_path: Option<OwnedValue> = p.get_property::<OwnedValue>("Menu").ok();
    let has_menu = menu_path
        .as_ref()
        .and_then(|v| zbus::zvariant::ObjectPath::try_from(v.clone()).ok().map(|o| o.as_str() != "/"))
        .unwrap_or(false);
    let item_is_menu: bool = prop(&p, "ItemIsMenu").unwrap_or(false);
    let icon = icons::resolve(&it.key(), &icon_name, &theme_path, &pixmaps, icon_dir).map(|p| p.to_string_lossy().into_owned()).unwrap_or_default();
    Some(ItemState { key: it.key(), title, tooltip: icons::strip_markup(&tooltip), icon, status, item_is_menu, has_menu })
}

fn write_state(path: &std::path::Path, items: &[ItemState]) {
    let json = serde_json::json!({ "items": items }).to_string();
    let tmp = path.with_extension("tmp");
    if std::fs::write(&tmp, json).is_ok() {
        let _ = std::fs::rename(&tmp, path);
    }
}

fn find(items: &Items, key: &str) -> Option<ItemRef> {
    items.lock().ok()?.iter().find(|i| i.key() == key).cloned()
}

/// One control command; the reply is written back on the same connection.
fn handle(conn: &Connection, items: &Items, xe: &xembed::SharedRef, line: &str) -> String {
    let f: Vec<&str> = line.split_whitespace().collect();
    let (Some(cmd), Some(key)) = (f.first(), f.get(1)) else { return "ERR usage".into() };
    // XEmbed icons (Wine, old X11 programs): clicks go to the icon window; their menus are the
    // program's own popup windows.
    if let Some(win) = key.strip_prefix("xembed:").and_then(|w| w.parse::<u32>().ok()) {
        let button = match *cmd {
            "activate" => 1,
            "secondary" => 2,
            "menu" => 3,
            _ => return "OK".into(),
        };
        let at = |i: usize| f.get(i).and_then(|v| v.parse::<i16>().ok()).unwrap_or(0);
        if let Ok(mut s) = xe.lock() {
            s.clicks.push((win, button, at(2), at(3)));
        }
        return if *cmd == "menu" { "[]".into() } else { "OK".into() };
    }
    let Some(it) = find(items, key) else { return "ERR unknown item".into() };
    let num = |i: usize| f.get(i).and_then(|v| v.parse::<i32>().ok()).unwrap_or(0);
    match *cmd {
        "activate" | "secondary" => {
            let Ok(p) = item_proxy(conn, &it) else { return "ERR".into() };
            let method = if *cmd == "activate" { "Activate" } else { "SecondaryActivate" };
            match p.call_method(method, &(num(2), num(3))) {
                Ok(_) => "OK".into(),
                // No Activate (many libappindicator items): the panel shows the menu instead.
                Err(_) => "MENU".into(),
            }
        }
        "scroll" => {
            if let Ok(p) = item_proxy(conn, &it) {
                let _ = p.call_method("Scroll", &(num(2), "vertical"));
            }
            "OK".into()
        }
        "menu" => {
            let Ok(p) = item_proxy(conn, &it) else { return "ERR".into() };
            let Ok(v) = p.get_property::<OwnedValue>("Menu") else { return "[]".into() };
            let Ok(path) = zbus::zvariant::ObjectPath::try_from(v) else { return "[]".into() };
            let nodes = menu::layout(conn, &it.service, path.as_str()).unwrap_or_default();
            serde_json::to_string(&nodes).unwrap_or_else(|_| "[]".into())
        }
        "click" => {
            let Ok(p) = item_proxy(conn, &it) else { return "ERR".into() };
            let Ok(v) = p.get_property::<OwnedValue>("Menu") else { return "ERR".into() };
            let Ok(path) = zbus::zvariant::ObjectPath::try_from(v) else { return "ERR".into() };
            menu::click(conn, &it.service, path.as_str(), num(2));
            "OK".into()
        }
        _ => "ERR unknown command".into(),
    }
}

fn serve_client(conn: Connection, items: Items, xe: xembed::SharedRef, s: UnixStream) {
    let _ = s.set_read_timeout(Some(Duration::from_secs(2)));
    let mut line = String::new();
    let Ok(read) = s.try_clone() else { return };
    if BufReader::new(read).read_line(&mut line).is_err() {
        return;
    }
    let reply = handle(&conn, &items, &xe, line.trim());
    let mut s = s;
    let _ = writeln!(s, "{reply}");
}

fn main() -> Result<(), Box<dyn std::error::Error>> {
    let items: Items = Arc::default();
    let conn = zbus::blocking::connection::Builder::session()?
        .serve_at(WATCHER_PATH, Watcher { items: items.clone() })?
        .name("org.kde.StatusNotifierWatcher")?
        .build()?;
    // Some toolkits look for a host name too.
    let _ = conn.request_name(format!("org.kde.StatusNotifierHost-{}", std::process::id()));
    let dir = runtime_dir();
    let icon_dir = dir.join("icons");
    std::fs::create_dir_all(&icon_dir)?;
    let state_path = dir.join("items.json");
    write_state(&state_path, &[]);

    // X11 tray (XEmbed) for Wine and older X11 programs, on XWayland.
    let xe: xembed::SharedRef = Arc::default();
    {
        let (dir, xe) = (icon_dir.clone(), xe.clone());
        std::thread::spawn(move || xembed::run(dir, xe));
    }

    // Control socket for the panel (the compositor runs as root and may always connect).
    let sock = dir.join("ctl");
    let _ = std::fs::remove_file(&sock);
    let listener = UnixListener::bind(&sock)?;
    {
        let (conn, items, xe) = (conn.clone(), items.clone(), xe.clone());
        std::thread::spawn(move || {
            for s in listener.incoming().flatten() {
                let (conn, items, xe) = (conn.clone(), items.clone(), xe.clone());
                std::thread::spawn(move || serve_client(conn, items, xe, s));
            }
        });
    }

    let iface = conn.object_server().interface::<_, Watcher>(WATCHER_PATH)?;
    let emitter = iface.signal_emitter().to_owned();
    let dbus = zbus::blocking::fdo::DBusProxy::new(&conn)?;
    let mut last: Vec<ItemState> = vec![];
    loop {
        // Drop items whose program has gone (no owner for their bus name).
        let current: Vec<ItemRef> = items.lock().expect("items").clone();
        let mut alive = vec![];
        for it in current {
            let owned = zbus::names::BusName::try_from(it.service.as_str())
                .ok()
                .and_then(|n| dbus.name_has_owner(n).ok())
                .unwrap_or(false);
            if owned {
                alive.push(it);
            } else {
                items.lock().expect("items").retain(|x| x != &it);
                let _ = zbus::block_on(Watcher::status_notifier_item_unregistered(&emitter, &it.key()));
            }
        }
        let mut states: Vec<ItemState> = alive.iter().filter_map(|it| read_item(&conn, it, &icon_dir)).collect();
        if let Ok(x) = xe.lock() {
            for i in &x.icons {
                // The PNG's mtime changes when the picture does: include it so the panel reloads.
                let stamp = std::fs::metadata(&i.icon).and_then(|m| m.modified()).ok().and_then(|t| t.duration_since(std::time::UNIX_EPOCH).ok()).map(|d| d.as_millis()).unwrap_or(0);
                states.push(ItemState {
                    key: i.key.clone(),
                    title: i.title.clone(),
                    tooltip: i.title.clone(),
                    icon: format!("{}", i.icon.display()),
                    status: format!("Active#{stamp}"),
                    item_is_menu: false,
                    has_menu: true,
                });
            }
        }
        if states != last {
            write_state(&state_path, &states);
            last = states;
        }
        std::thread::sleep(Duration::from_millis(900));
    }
}
