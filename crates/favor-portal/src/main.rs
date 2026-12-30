//! FavorOS backend for xdg-desktop-portal (`org.freedesktop.impl.portal.desktop.favor`):
//! FileChooser (our `favor-picker` window) and Settings (dark/light style, accent colour), so
//! Flatpak apps can open/save host files and follow the system theme.

mod access;
mod desktop;
mod dialog;
mod flatpak_games;
mod inhibit;
mod notification;
mod screenshot;
mod shortcuts;

use std::collections::HashMap;
use zbus::object_server::SignalEmitter;
use zbus::zvariant::{OwnedObjectPath, OwnedValue, Value};

const PATH: &str = "/org/freedesktop/portal/desktop";
const NAME: &str = "org.freedesktop.impl.portal.desktop.favor";

fn owned(v: Value<'_>) -> OwnedValue {
    v.try_into().expect("plain values convert")
}

fn get_bool(o: &HashMap<String, OwnedValue>, k: &str) -> bool {
    o.get(k).and_then(|v| bool::try_from(v).ok()).unwrap_or(false)
}

fn get_str(o: &HashMap<String, OwnedValue>, k: &str) -> String {
    o.get(k).and_then(|v| <&str>::try_from(v).ok().map(str::to_string)).unwrap_or_default()
}

/// `ay` paths are NUL-terminated byte strings.
fn get_path(o: &HashMap<String, OwnedValue>, k: &str) -> Option<String> {
    let v = o.get(k)?.try_clone().ok()?;
    let bytes: Vec<u8> = Value::from(v).try_into().ok()?;
    let s = String::from_utf8_lossy(&bytes).trim_end_matches('\0').to_string();
    (!s.is_empty()).then_some(s)
}

/// `(name, [(kind, pattern)])`: kind 0 is a name (`*.png`), 1 a type (`image/*`).
type Filter = (String, Vec<(u32, String)>);

/// The filters to offer and the one to start with (`current_filter` may be missing in the list).
fn filters(o: &HashMap<String, OwnedValue>) -> (Vec<Filter>, usize) {
    let value = |k: &str| o.get(k).and_then(|v| v.try_clone().ok()).map(Value::from);
    let mut list: Vec<Filter> = value("filters").and_then(|v| v.try_into().ok()).unwrap_or_default();
    let current: Option<Filter> = value("current_filter").and_then(|v| v.try_into().ok());
    let at = match current {
        Some(c) => list.iter().position(|f| *f == c).unwrap_or_else(|| {
            list.push(c);
            list.len() - 1
        }),
        None => 0,
    };
    (list, at)
}

/// What every file dialog takes from the request besides its own things.
fn picker_args(title: String, o: &HashMap<String, OwnedValue>) -> Vec<String> {
    let mut args = vec!["--title".to_string(), title];
    let label = get_str(o, "accept_label");
    if !label.is_empty() {
        args.extend(["--accept".into(), label]);
    }
    let (list, at) = filters(o);
    for (name, rules) in &list {
        let patterns: Vec<&str> = rules.iter().map(|(_, p)| p.as_str()).collect();
        args.extend(["--filter".into(), name.clone(), patterns.join(";")]);
    }
    args.extend(["--filter-index".into(), at.to_string()]);
    args.extend(access::choice_args(&access::choices(o)));
    args
}

/// `file://` URI with percent-encoding of everything outside the unreserved set and '/'.
pub fn file_uri(path: &str) -> String {
    let mut s = String::from("file://");
    for b in path.bytes() {
        if b.is_ascii_alphanumeric() || b"-._~/".contains(&b) {
            s.push(b as char);
        } else {
            s.push_str(&format!("%{b:02X}"));
        }
    }
    s
}

async fn run_picker(conn: &zbus::Connection, handle: OwnedObjectPath, parent: &str, args: Vec<String>) -> Option<String> {
    dialog::run(conn, handle, parent, "favor-picker", &args).await
}

/// The answer for the program from what the dialog printed (see `favor-picker`).
fn response(out: Option<&str>, options: &HashMap<String, OwnedValue>) -> (u32, HashMap<String, OwnedValue>) {
    let out = out.unwrap_or_default();
    let uris: Vec<String> = out.lines().filter(|l| l.starts_with('/')).map(file_uri).collect();
    if uris.is_empty() {
        return (1, HashMap::new());
    }
    let mut r = HashMap::from([("uris".to_string(), owned(Value::from(uris)))]);
    let picked: String = out.lines().filter_map(|l| l.strip_prefix("choice ")).map(|l| format!("{l}\n")).collect();
    let asked = access::choices(options);
    if !asked.is_empty() {
        r.insert("choices".into(), owned(Value::from(access::chosen(&picked, &asked))));
    }
    let at = out.lines().find_map(|l| l.strip_prefix("filter ")).and_then(|n| n.parse::<usize>().ok());
    if let Some(f) = at.and_then(|n| filters(options).0.into_iter().nth(n)) {
        r.insert("current_filter".into(), owned(Value::from(f)));
    }
    // The person picked the file for this program: it may change it (without this, documents
    // opened from a Flatpak editor could not be saved back).
    r.insert("writable".into(), owned(Value::from(true)));
    (0, r)
}

struct FileChooser;

#[zbus::interface(name = "org.freedesktop.impl.portal.FileChooser")]
impl FileChooser {
    async fn open_file(
        &self,
        handle: OwnedObjectPath,
        _app_id: String,
        parent: String,
        title: String,
        options: HashMap<String, OwnedValue>,
        #[zbus(connection)] conn: &zbus::Connection,
    ) -> (u32, HashMap<String, OwnedValue>) {
        let mut args = picker_args(title, &options);
        if get_bool(&options, "directory") {
            args.push("--directory".into());
        }
        if get_bool(&options, "multiple") {
            args.push("--multiple".into());
        }
        if let Some(f) = get_path(&options, "current_folder") {
            args.extend(["--folder".into(), f]);
        }
        response(run_picker(conn, handle, &parent, args).await.as_deref(), &options)
    }

    async fn save_file(
        &self,
        handle: OwnedObjectPath,
        _app_id: String,
        parent: String,
        title: String,
        options: HashMap<String, OwnedValue>,
        #[zbus(connection)] conn: &zbus::Connection,
    ) -> (u32, HashMap<String, OwnedValue>) {
        let mut args = picker_args(title, &options);
        args.push("--save".into());
        let name = get_str(&options, "current_name");
        if !name.is_empty() {
            args.extend(["--name".into(), name]);
        }
        let folder = get_path(&options, "current_folder")
            .or_else(|| get_path(&options, "current_file").and_then(|f| std::path::Path::new(&f).parent().map(|p| p.to_string_lossy().into_owned())));
        if let Some(f) = folder {
            args.extend(["--folder".into(), f]);
        }
        response(run_picker(conn, handle, &parent, args).await.as_deref(), &options)
    }

    /// Several files with names of their own into one folder the person picks.
    async fn save_files(
        &self,
        handle: OwnedObjectPath,
        _app_id: String,
        parent: String,
        title: String,
        options: HashMap<String, OwnedValue>,
        #[zbus(connection)] conn: &zbus::Connection,
    ) -> (u32, HashMap<String, OwnedValue>) {
        let mut args = picker_args(title, &options);
        args.push("--directory".into());
        if let Some(f) = get_path(&options, "current_folder") {
            args.extend(["--folder".into(), f]);
        }
        let out = run_picker(conn, handle, &parent, args).await.unwrap_or_default();
        let Some(folder) = out.lines().find(|l| l.starts_with('/')).map(std::path::PathBuf::from) else { return response(None, &options) };
        let names: Vec<Vec<u8>> =
            options.get("files").and_then(|v| v.try_clone().ok()).and_then(|v| Value::from(v).try_into().ok()).unwrap_or_default();
        let files: Vec<String> = names.iter().filter_map(|n| free_name(&folder, &String::from_utf8_lossy(n))).collect();
        // The folder goes, its files come; the rest of the answer stays.
        let rest = out.lines().filter(|l| !l.starts_with('/')).map(str::to_string);
        response(Some(&files.into_iter().chain(rest).collect::<Vec<_>>().join("\n")), &options)
    }
}

/// `folder/name`, or `folder/name (2)` when that is taken: nobody was asked to replace it.
fn free_name(folder: &std::path::Path, name: &str) -> Option<String> {
    let name = name.trim_end_matches('\0').rsplit('/').next().filter(|n| !n.is_empty() && *n != "." && *n != "..")?;
    let (stem, ext) = match name.rfind('.').filter(|i| *i > 0) {
        Some(i) => name.split_at(i),
        None => (name, ""),
    };
    let first = folder.join(name);
    let path = if first.exists() { (2..).map(|n| folder.join(format!("{stem} ({n}){ext}"))).find(|p| !p.exists())? } else { first };
    Some(path.to_string_lossy().into_owned())
}


/// `color-scheme`: 1 prefer dark, 2 prefer light. `accent-color`: (r, g, b) in 0..1.
pub fn appearance(s: &favor_config::Settings) -> HashMap<String, OwnedValue> {
    let rgb = s.appearance.accent.rgb();
    let c = |shift: u32| ((rgb >> shift) & 0xff) as f64 / 255.0;
    HashMap::from([
        ("color-scheme".to_string(), owned(Value::from(if s.appearance.dark { 1u32 } else { 2u32 }))),
        ("accent-color".to_string(), owned(Value::from((c(16), c(8), c(0))))),
        ("contrast".to_string(), owned(Value::from(0u32))),
    ])
}

const WM_NS: &str = "org.gnome.desktop.wm.preferences";
const IFACE_NS: &str = "org.gnome.desktop.interface";
/// What only FavorOS has; Favor Browser listens to it.
const FAVOR_NS: &str = "ua.pp.favoros.desktop";

/// GTK apps (Firefox, GNOME apps in Flatpak) read their title-bar buttons from here: the same
/// minimize / maximize / close set as FavorOS's own title bars.
pub fn wm_preferences() -> HashMap<String, OwnedValue> {
    HashMap::from([("button-layout".to_string(), owned(Value::from(":minimize,maximize,close")))])
}

pub fn favor_desktop(s: &favor_config::Settings) -> HashMap<String, OwnedValue> {
    HashMap::from([("tablet-mode".to_string(), owned(Value::from(s.desktop.tablet_mode)))])
}

/// Desktop interface settings queried by GTK3/GTK4/Qt6/Electron/Flatpak apps through the portal.
pub fn desktop_interface(s: &favor_config::Settings) -> HashMap<String, OwnedValue> {
    let dark = s.appearance.dark;
    // Foreign programs have no size of their own elements to follow: their text takes both.
    let text = f64::from((s.text_scale() * s.elements_scale() * 100.0).round()) / 100.0;
    HashMap::from([
        ("icon-theme".to_string(), owned(Value::from("Adwaita"))),
        ("cursor-theme".to_string(), owned(Value::from("Adwaita"))),
        ("cursor-size".to_string(), owned(Value::from(24i32))),
        ("gtk-theme".to_string(), owned(Value::from(if dark { "Adwaita-dark" } else { "Adwaita" }))),
        // Same text look as the rest of the system (/etc/fonts/favor-render.conf).
        ("font-name".to_string(), owned(Value::from("Inter 10"))),
        ("font-antialiasing".to_string(), owned(Value::from("grayscale"))),
        ("font-hinting".to_string(), owned(Value::from("slight"))),
        ("font-rgba-order".to_string(), owned(Value::from("rgb"))),
        ("color-scheme".to_string(), owned(Value::from(if dark { "prefer-dark" } else { "prefer-light" }))),
        // GTK 3 has no default for this one: without it the screen's density is 0, and WebKitGTK
        // lays every page out at zero size — an empty window (the Epic Games launcher).
        ("text-scaling-factor".to_string(), owned(Value::from(text))),
        ("enable-animations".to_string(), owned(Value::from(s.appearance.animations))),
    ])
}

/// Regenerates the FavorOS GTK theme in `~/.config` (gtk-3.0/4.0 CSS + settings.ini, GSettings
/// keyfile) so GTK title bars and widgets match the current theme and accent.
fn refresh_gtk_theme() {
    if std::path::Path::new("/usr/lib/favor/gtk-theme.sh").exists() {
        let _ = std::process::Command::new("sh")
            .args(["-c", ". /usr/lib/favor/gtk-theme.sh && favor_gtk_theme \"$HOME/.config\""])
            .status();
    }
}

/// The Flatpak installation of the desktop user.
fn flatpak_dir() -> std::path::PathBuf {
    std::env::var_os("FLATPAK_USER_DIR").map_or_else(|| "/var/lib/favoros/flatpak".into(), std::path::PathBuf::from)
}

/// Global user override for Flatpak apps: they may read (not write) the GTK theme files, and
/// their fontconfig takes the FavorOS font and rendering (see `config/fonts/flatpak.conf`).
fn ensure_flatpak_theme_access() {
    let dir = flatpak_dir().join("overrides");
    let global = dir.join("global");
    let current = std::fs::read_to_string(&global).unwrap_or_default();
    let fonts = std::path::Path::new("/usr/share/fonts/favoros/flatpak.conf").is_file();
    let body = flatpak_global_override(&current, fonts);
    if body != current {
        let _ = std::fs::create_dir_all(&dir);
        let _ = std::fs::write(&global, body);
    }
    // Discord was once cut off from Wayland to keep it on X11; it then streamed a black screen.
    // Now a switch keeps it there (`text_cursor::X11_WINDOWS`).
    for id in favor_config::text_cursor::X11_WINDOWS {
        let path = dir.join(id);
        let Ok(current) = std::fs::read_to_string(&path) else { continue };
        match without_x11_only(&current) {
            Some(left) if left.trim().is_empty() => drop(std::fs::remove_file(&path)),
            Some(left) => drop(std::fs::write(&path, left)),
            None => {}
        }
    }
}

/// A Flatpak override without the three lines that hid Wayland from a program, if all of them are
/// there; what the person added stays.
fn without_x11_only(current: &str) -> Option<String> {
    const OURS: [&str; 3] = ["sockets=!wayland;", "unset-environment=WAYLAND_DISPLAY;", "XDG_SESSION_TYPE=x11"];
    if !OURS.iter().all(|o| current.lines().any(|l| l.trim() == *o)) {
        return None;
    }
    let left: Vec<&str> = current.lines().filter(|l| !OURS.contains(&l.trim())).collect();
    let mut out = String::new();
    for (i, l) in left.iter().enumerate() {
        // A group nothing is left in goes too.
        let next = left[i + 1..].iter().find(|n| !n.trim().is_empty());
        if l.starts_with('[') && next.is_none_or(|n| n.starts_with('[')) {
            continue;
        }
        if !(l.trim().is_empty() && out.is_empty()) {
            out.push_str(l);
            out.push('\n');
        }
    }
    Some(out)
}

/// Sets `key=value` in `[group]` of a Flatpak override keyfile; a value already there is kept.
fn with_key(current: &str, group: &str, key: &str, value: &str) -> String {
    let header = format!("[{group}]");
    let mut in_group = false;
    for l in current.lines() {
        let t = l.trim();
        if t.starts_with('[') {
            in_group = t == header;
        } else if in_group && t.starts_with(&format!("{key}=")) {
            return current.to_string();
        }
    }
    if current.contains(&header) {
        return current.replacen(&header, &format!("{header}\n{key}={value}"), 1);
    }
    let mut s = current.to_string();
    if !s.is_empty() && !s.ends_with('\n') {
        s.push('\n');
    }
    if !s.is_empty() {
        s.push('\n');
    }
    format!("{s}{header}\n{key}={value}\n")
}

const FLATPAK_FONTCONFIG: &str = "FONTCONFIG_FILE=/run/host/fonts/favoros/flatpak.conf";

/// Adds what FavorOS needs to a Flatpak override keyfile, keeping everything else in it.
fn flatpak_global_override(current: &str, fonts: bool) -> String {
    let mut s = current.to_string();
    if !s.contains("xdg-config/gtk-3.0") {
        s = if s.contains("filesystems=") {
            s.replacen("filesystems=", "filesystems=xdg-config/gtk-3.0:ro;xdg-config/gtk-4.0:ro;", 1)
        } else if s.contains("[Context]") {
            s.replacen("[Context]", "[Context]\nfilesystems=xdg-config/gtk-3.0:ro;xdg-config/gtk-4.0:ro;", 1)
        } else {
            format!("[Context]\nfilesystems=xdg-config/gtk-3.0:ro;xdg-config/gtk-4.0:ro;\n{s}")
        };
    }
    if fonts && !s.contains("FONTCONFIG_FILE=") {
        s = if s.contains("[Environment]") {
            s.replacen("[Environment]", &format!("[Environment]\n{FLATPAK_FONTCONFIG}"), 1)
        } else {
            if !s.ends_with('\n') {
                s.push('\n');
            }
            format!("{s}\n[Environment]\n{FLATPAK_FONTCONFIG}\n")
        };
    }
    s
}

#[cfg(test)]
mod override_tests {
    use super::flatpak_global_override as o;

    #[test]
    fn a_key_is_set_once_in_its_group() {
        use super::with_key;
        let k = |c: &str| with_key(c, "Context", "sockets", "!wayland;");
        let r = k("");
        assert_eq!(r, "[Context]\nsockets=!wayland;\n");
        assert_eq!(k(&r), r);
        let user = "[Context]\nsockets=wayland;\n";
        assert_eq!(k(user), user);
        let env = "[Environment]\nFOO=1\nsockets=x\n";
        assert_eq!(k(env), "[Environment]\nFOO=1\nsockets=x\n\n[Context]\nsockets=!wayland;\n");
        assert_eq!(k("[Context]\nshared=network;\n"), "[Context]\nsockets=!wayland;\nshared=network;\n");
    }

    #[test]
    fn discord_sees_wayland_again_and_keeps_what_the_person_set() {
        use super::without_x11_only as w;
        let ours = "[Context]\nunset-environment=WAYLAND_DISPLAY;\nsockets=!wayland;\n\n[Environment]\nXDG_SESSION_TYPE=x11\n";
        assert_eq!(w(ours).unwrap().trim(), "");
        let more = format!("{ours}FOO=1\n\n[Session Bus Policy]\na=talk\n");
        assert_eq!(w(&more).unwrap(), "[Environment]\nFOO=1\n\n[Session Bus Policy]\na=talk\n");
        assert_eq!(w("[Context]\nsockets=!wayland;\n"), None);
        assert_eq!(w(""), None);
    }

    #[test]
    fn flatpak_override_gains_theme_and_fonts_once() {
        let fresh = o("", true);
        assert!(fresh.starts_with("[Context]\nfilesystems=xdg-config/gtk-3.0:ro;"));
        assert!(fresh.contains("[Environment]\nFONTCONFIG_FILE=/run/host/fonts/favoros/flatpak.conf"));
        assert_eq!(o(&fresh, true), fresh);
        let old = "[Context]\nfilesystems=xdg-config/gtk-3.0:ro;xdg-config/gtk-4.0:ro;\n";
        assert!(o(old, true).contains("FONTCONFIG_FILE="));
        assert_eq!(o(old, false), old);
        let user = "[Environment]\nFOO=1\n";
        let r = o(user, true);
        assert!(r.contains("FOO=1") && r.contains("FONTCONFIG_FILE=") && r.contains("[Context]"));
    }
}

struct Settings;

#[zbus::interface(name = "org.freedesktop.impl.portal.Settings")]
impl Settings {
    async fn read_all(&self, namespaces: Vec<String>) -> HashMap<String, HashMap<String, OwnedValue>> {
        let wanted = |ns: &str| namespaces.is_empty() || namespaces.iter().any(|n| n == ns || (n.ends_with('*') && ns.starts_with(n.trim_end_matches('*'))));
        let mut out = HashMap::new();
        let cfg = favor_config::Settings::load(&favor_config::favor_root());
        if wanted("org.freedesktop.appearance") {
            out.insert("org.freedesktop.appearance".to_string(), appearance(&cfg));
        }
        if wanted(IFACE_NS) {
            out.insert(IFACE_NS.to_string(), desktop_interface(&cfg));
        }
        if wanted(WM_NS) {
            out.insert(WM_NS.to_string(), wm_preferences());
        }
        if wanted(FAVOR_NS) {
            out.insert(FAVOR_NS.to_string(), favor_desktop(&cfg));
        }
        out
    }

    async fn read(&self, namespace: String, key: String) -> zbus::fdo::Result<OwnedValue> {
        if namespace == "org.freedesktop.appearance" {
            if let Some(v) = appearance(&favor_config::Settings::load(&favor_config::favor_root())).remove(&key) {
                return Ok(v);
            }
        }
        if namespace == IFACE_NS {
            if let Some(v) = desktop_interface(&favor_config::Settings::load(&favor_config::favor_root())).remove(&key) {
                return Ok(v);
            }
        }
        if namespace == WM_NS {
            if let Some(v) = wm_preferences().remove(&key) {
                return Ok(v);
            }
        }
        if namespace == FAVOR_NS {
            if let Some(v) = favor_desktop(&favor_config::Settings::load(&favor_config::favor_root())).remove(&key) {
                return Ok(v);
            }
        }
        Err(zbus::fdo::Error::Failed(format!("unknown setting {namespace}.{key}")))
    }

    #[zbus(signal)]
    async fn setting_changed(emitter: &SignalEmitter<'_>, namespace: &str, key: &str, value: Value<'_>) -> zbus::Result<()>;

    #[zbus(property)]
    fn version(&self) -> u32 {
        2
    }
}

/// `AppChooser` backend: without it the portal frontend does not offer `OpenURI` at all, so
/// links and files from Flatpak apps and distro containers (Sign in with Google, «Open
/// folder») went nowhere. No dialog: the last choice, or the default handler (first choice).
struct AppChooser;

/// The application to open with: the remembered one if still offered, else the first.
fn pick_choice(choices: &[String], last: Option<&str>) -> Option<String> {
    if let Some(l) = last.filter(|l| choices.iter().any(|c| c == l)) {
        return Some(l.to_string());
    }
    choices.first().cloned()
}

#[zbus::interface(name = "org.freedesktop.impl.portal.AppChooser")]
impl AppChooser {
    async fn choose_application(
        &self,
        _handle: OwnedObjectPath,
        _app_id: String,
        _parent_window: String,
        choices: Vec<String>,
        options: HashMap<String, OwnedValue>,
    ) -> (u32, HashMap<String, OwnedValue>) {
        let last = options.get("last_choice").and_then(|v| <&str>::try_from(v).ok()).map(str::to_string);
        let mut results = HashMap::new();
        match pick_choice(&choices, last.as_deref()) {
            Some(c) => {
                if let Ok(v) = OwnedValue::try_from(Value::from(c)) {
                    results.insert("choice".to_string(), v);
                }
                (0, results)
            }
            None => (1, results),
        }
    }

    fn update_choices(&self, _handle: OwnedObjectPath, _choices: Vec<String>) {}
}

/// `org.freedesktop.FileManager1` in the person's own session: «Show in folder» from Flatpak
/// apps and browsers goes through the portal, which asks this bus (favor-notifyd serves only
/// the system session). Opens Files at the item, selected.
struct FileManager;

/// `file:///a%20b/c` → `/a b/c`.
fn uri_path(uri: &str) -> Option<std::path::PathBuf> {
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
            if let Ok(v) = u8::from_str_radix(std::str::from_utf8(&bytes[i + 1..i + 3]).unwrap_or("zz"), 16) {
                out.push(v);
                i += 3;
                continue;
            }
        }
        out.push(bytes[i]);
        i += 1;
    }
    use std::os::unix::ffi::OsStringExt;
    Some(std::path::PathBuf::from(std::ffi::OsString::from_vec(out)))
}

/// Starts Files in this session (its own Wayland display), reaped in the background.
fn files(args: &[&std::ffi::OsStr]) {
    let mut cmd = std::process::Command::new("favor-files");
    cmd.args(args)
        .env("XDG_SESSION_TYPE", "wayland")
        .env("XDG_CURRENT_DESKTOP", "favor")
        .env("GNOME_DESKTOP_SESSION_ID", "this-is-deprecated")
        .stdin(std::process::Stdio::null())
        .stdout(std::process::Stdio::null())
        .stderr(std::process::Stdio::null());
    if std::env::var_os("WAYLAND_DISPLAY").is_none() {
        cmd.env("WAYLAND_DISPLAY", "wayland-0");
    }
    if let Ok(mut c) = cmd.spawn() {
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

/// Desktop entries (file name, contents) of every application directory of this session.
fn desktop_entries() -> Vec<(String, String)> {
    let mut dirs: Vec<std::path::PathBuf> = vec![];
    if let Some(h) = std::env::var_os("HOME") {
        dirs.push(std::path::PathBuf::from(h).join(".local/share/applications"));
    }
    let data = std::env::var("XDG_DATA_DIRS").unwrap_or_else(|_| "/usr/local/share:/usr/share".into());
    dirs.extend(data.split(':').filter(|d| !d.is_empty()).map(|d| std::path::Path::new(d).join("applications")));
    let mut out = vec![];
    for d in dirs {
        for e in std::fs::read_dir(d).into_iter().flatten().flatten() {
            let n = e.file_name().to_string_lossy().to_string();
            if n.ends_with(".desktop") {
                if let Ok(t) = std::fs::read_to_string(e.path()) {
                    out.push((n, t));
                }
            }
        }
    }
    out
}

/// The name of a program by its id, in the person's language; the id when there is no such one.
fn program_name(app_id: &str) -> String {
    let lang = favor_config::Settings::load(&favor_config::favor_root()).locale.language;
    let file = format!("{app_id}.desktop");
    let entry = desktop_entries().into_iter().find(|(n, _)| *n == file).map(|(_, t)| t).unwrap_or_default();
    let value = |k: &str| entry.lines().find_map(|l| l.strip_prefix(k)?.strip_prefix('=').map(str::to_string));
    value(&format!("Name[{lang}]")).or_else(|| value("Name")).unwrap_or_else(|| match app_id {
        "" => favor_config::tr!("Программа", "A program", "Програма").to_string(),
        id => id.to_string(),
    })
}

/// The browser to make default when none is set: that of the image, then a known one handling
/// https.
fn pick_browser(entries: &[(String, String)], system: &str) -> Option<String> {
    let order = [system, "favor-browser", "firefox", "librewolf", "chromium", "chrome", "brave", "vivaldi", "edge", "opera"];
    let handles = |t: &str| t.lines().any(|l| l.starts_with("MimeType=") && l.contains("x-scheme-handler/https"))
        && !t.lines().any(|l| l.trim() == "NoDisplay=true");
    let candidates: Vec<&String> = entries.iter().filter(|(_, t)| handles(t)).map(|(n, _)| n).collect();
    for want in order {
        if let Some(n) = candidates.iter().find(|n| n.to_lowercase().contains(want)) {
            return Some((*n).clone());
        }
    }
    candidates.first().map(|n| (*n).clone())
}

/// Links lead nowhere when their program was taken out of the image: such lines go.
fn without_gone(text: &str, keys: &[&str], installed: impl Fn(&str) -> bool) -> String {
    let gone = |l: &str| {
        l.split_once('=').is_some_and(|(k, v)| {
            let mut ids = v.split(';').map(str::trim).filter(|i| !i.is_empty()).peekable();
            keys.contains(&k.trim()) && ids.peek().is_some() && !ids.any(&installed)
        })
    };
    text.split_inclusive('\n').filter(|l| !gone(l)).collect()
}

/// Adds `defaults` to the `[Default Applications]` group of a mimeapps.list text (keys that
/// already have a default are left alone).
fn add_defaults(text: &str, defaults: &[(&str, &str)]) -> String {
    let has = |k: &str| text.lines().any(|l| l.split_once('=').is_some_and(|(key, _)| key.trim() == k));
    let missing: Vec<String> = defaults.iter().filter(|(k, _)| !has(k)).map(|(k, v)| format!("{k}={v}")).collect();
    if missing.is_empty() {
        return text.to_string();
    }
    if let Some(i) = text.find("[Default Applications]") {
        let end = text[i..].find('\n').map(|e| i + e + 1).unwrap_or(text.len());
        let mut out = text[..end].to_string();
        if !out.ends_with('\n') {
            out.push('\n');
        }
        out.push_str(&missing.join("\n"));
        out.push('\n');
        out.push_str(&text[end..]);
        out
    } else {
        format!("{}[Default Applications]\n{}\n{}", text, missing.join("\n"), if text.is_empty() { "" } else { "" })
    }
}

/// Links (portal OpenURI, `xdg-open` in containers) need a default browser; a fresh account
/// has none. Sets the installed browser once, without overriding a choice.
fn ensure_default_browser() {
    let Some(home) = std::env::var_os("HOME") else { return };
    let path = std::path::PathBuf::from(home).join(".config/mimeapps.list");
    let text = std::fs::read_to_string(&path).unwrap_or_default();
    let entries = desktop_entries();
    let Some(browser) = pick_browser(&entries, favor_config::system_browser()) else { return };
    let keys = ["x-scheme-handler/http", "x-scheme-handler/https", "text/html", "application/xhtml+xml"];
    let kept = without_gone(&text, &keys, |id| id != "firefox.desktop" || entries.iter().any(|(n, _)| n == id));
    let next = add_defaults(&kept, &[(keys[0], &browser), (keys[1], &browser), (keys[2], &browser)]);
    if next != text {
        if let Some(dir) = path.parent() {
            let _ = std::fs::create_dir_all(dir);
        }
        let _ = std::fs::write(&path, next);
    }
}

fn main() -> Result<(), Box<dyn std::error::Error>> {
    let conn = zbus::blocking::connection::Builder::session()?
        .serve_at(PATH, FileChooser)?
        .serve_at(PATH, Settings)?
        .serve_at(PATH, AppChooser)?
        .serve_at(PATH, access::Access)?
        .serve_at(PATH, screenshot::Screenshot)?
        .serve_at(PATH, inhibit::Inhibit::default())?
        .serve_at(PATH, notification::Notification::default())?
        .serve_at(PATH, shortcuts::GlobalShortcuts::default())?
        .serve_at(PATH, desktop::Wallpaper)?
        .serve_at(PATH, desktop::Account)?
        .serve_at(PATH, desktop::Email)?
        .serve_at(PATH, desktop::Background)?
        .serve_at(PATH, desktop::DynamicLauncher)?
        .serve_at(PATH, desktop::Secret)?
        .serve_at(PATH, desktop::Print::default())?
        .serve_at("/org/freedesktop/FileManager1", FileManager)?
        .name(NAME)?
        .build()?;
    // Not fatal: on the system session favor-notifyd already owns it.
    let _ = conn.request_name("org.freedesktop.FileManager1");
    inhibit::watch_lock(conn.clone());
    notification::watch(conn.clone());
    ensure_default_browser();
    // Theme changes: compare every 2 s (cheap stat) and announce them to apps.
    let root = favor_config::favor_root();
    let mut watcher = favor_config::Watcher::new(&root);
    let mut last_cfg = favor_config::Settings::load(&root);
    let mut last = appearance(&last_cfg);
    let mut last_iface = desktop_interface(&last_cfg);
    let mut last_favor = favor_desktop(&last_cfg);
    let iface = conn.object_server().interface::<_, Settings>(PATH)?;
    ensure_flatpak_theme_access();
    refresh_gtk_theme();
    let mut games = flatpak_games::Watch::new(flatpak_dir(), std::env::var_os("HOME").unwrap_or_default().into());
    loop {
        games.poll();
        std::thread::sleep(std::time::Duration::from_secs(2));
        shortcuts::follow_changes(&conn);
        if !watcher.changed() {
            continue;
        }
        let cfg = favor_config::Settings::load(&root);
        let now = appearance(&cfg);
        let now_iface = desktop_interface(&cfg);
        let now_favor = favor_desktop(&cfg);
        if now != last {
            refresh_gtk_theme();
        }
        for (ns, now, last) in [("org.freedesktop.appearance", &now, &last), (IFACE_NS, &now_iface, &last_iface), (FAVOR_NS, &now_favor, &last_favor)] {
            for (k, v) in now {
                if last.get(k) != Some(v) {
                    let v = Value::from(v.try_clone()?);
                    let _ = zbus::block_on(Settings::setting_changed(iface.signal_emitter(), ns, k, v));
                }
            }
        }
        last_cfg = cfg;
        let _ = &last_cfg;
        last = now;
        last_iface = now_iface;
        last_favor = now_favor;
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn gtk_gets_a_text_scale() {
        let mut s = favor_config::Settings::default();
        let scale = |s: &favor_config::Settings| f64::try_from(&desktop_interface(s)["text-scaling-factor"]).unwrap();
        assert_eq!(scale(&s), 1.0);
        s.accessibility.large_text = true;
        assert_eq!(scale(&s), 1.2);
        s.set_text_percent(false, 110);
        s.set_elements_percent(false, 130);
        s.desktop.tablet_mode = false;
        assert_eq!(scale(&s), 1.43);
    }

    #[test]
    fn uris_are_encoded() {
        assert_eq!(file_uri("/home/a b/Отчёт.txt"), "file:///home/a%20b/%D0%9E%D1%82%D1%87%D1%91%D1%82.txt");
    }

    #[test]
    fn saved_files_keep_their_names_and_never_replace() {
        let dir = std::env::temp_dir().join(format!("favor-portal-names-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::write(dir.join("a.tar"), "").unwrap();
        let name = |n: &str| free_name(&dir, n).map(|p| p.rsplit('/').next().unwrap().to_string());
        assert_eq!(name("b.png\0").as_deref(), Some("b.png"));
        assert_eq!(name("a.tar").as_deref(), Some("a (2).tar"));
        assert_eq!(name("../../etc/passwd").as_deref(), Some("passwd"));
        assert_eq!(name(".."), None);
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn options_are_read() {
        let mut o = HashMap::new();
        o.insert("current_folder".to_string(), owned(Value::from(b"/tmp\0".to_vec())));
        o.insert("multiple".to_string(), owned(Value::from(true)));
        let png: Filter = ("Images".into(), vec![(0, "*.png".into()), (1, "image/webp".into())]);
        let all: Filter = ("All".into(), vec![(0, "*".into())]);
        o.insert("filters".to_string(), owned(Value::from(vec![png.clone(), all.clone()])));
        assert_eq!(get_path(&o, "current_folder").as_deref(), Some("/tmp"));
        assert!(get_bool(&o, "multiple"));
        assert_eq!(filters(&o), (vec![png.clone(), all.clone()], 0));
        o.insert("current_filter".to_string(), owned(Value::from(all.clone())));
        assert_eq!(filters(&o).1, 1);
        assert!(picker_args("T".into(), &o).join(" ").starts_with("--title T --filter Images *.png;image/webp --filter All * --filter-index 1"));
        let (code, r) = response(Some("/a/b.png\n/a/c d.png\nfilter 0\n"), &o);
        assert_eq!(code, 0);
        assert_eq!(Vec::<String>::try_from(r["uris"].try_clone().unwrap()).unwrap(), ["file:///a/b.png", "file:///a/c%20d.png"]);
        assert_eq!(Filter::try_from(Value::from(r["current_filter"].try_clone().unwrap())).unwrap(), png);
        assert_eq!(response(None, &o).0, 1);
    }

    #[test]
    fn appearance_values() {
        let mut s = favor_config::Settings::default();
        s.appearance.dark = false;
        let a = appearance(&s);
        assert_eq!(u32::try_from(&a["color-scheme"]).unwrap(), 2);
    }
}

#[cfg(test)]
mod file_manager_tests {
    #[test]
    fn picks_last_or_default_app() {
        let c = vec!["org.mozilla.firefox".to_string(), "chromium".to_string()];
        assert_eq!(super::pick_choice(&c, Some("chromium")).as_deref(), Some("chromium"));
        assert_eq!(super::pick_choice(&c, Some("gone")).as_deref(), Some("org.mozilla.firefox"));
        assert_eq!(super::pick_choice(&[], None), None);
    }

    #[test]
    fn default_browser_added_without_overriding() {
        let entries = vec![
            ("org.remmina.Remmina.desktop".to_string(), "[Desktop Entry]\nMimeType=x-scheme-handler/rdp;\n".to_string()),
            ("org.mozilla.firefox.desktop".to_string(), "[Desktop Entry]\nMimeType=text/html;x-scheme-handler/https;\n".to_string()),
        ];
        assert_eq!(super::pick_browser(&entries, "favor-browser").as_deref(), Some("org.mozilla.firefox.desktop"));
        let own = [&entries[..], &[("favor-browser.desktop".to_string(), entries[1].1.clone())]].concat();
        assert_eq!(super::pick_browser(&own, "firefox").as_deref(), Some("org.mozilla.firefox.desktop"));
        assert_eq!(super::pick_browser(&own, "favor-browser").as_deref(), Some("favor-browser.desktop"));
        let t = "[Default Applications]\nx-scheme-handler/claude=c.desktop\n";
        let n = super::add_defaults(t, &[("x-scheme-handler/https", "f.desktop"), ("x-scheme-handler/claude", "x.desktop")]);
        assert!(n.contains("x-scheme-handler/https=f.desktop"));
        assert!(n.contains("x-scheme-handler/claude=c.desktop") && !n.contains("x.desktop"));
        assert!(super::add_defaults("", &[("a", "b")]).contains("[Default Applications]\na=b"));
        let old = "[Default Applications]\ntext/html=firefox.desktop\nimage/png=firefox.desktop\nx-scheme-handler/https=firefox.desktop;c.desktop;\n";
        let kept = super::without_gone(old, &["text/html", "x-scheme-handler/https"], |id| id != "firefox.desktop");
        assert_eq!(kept, old.replace("text/html=firefox.desktop\n", ""));
    }

    #[test]
    fn decodes_file_uris() {
        assert_eq!(super::uri_path("file:///home/a/My%20File.pdf").unwrap().to_str(), Some("/home/a/My File.pdf"));
        assert!(super::uri_path("https://x").is_none());
    }
}
