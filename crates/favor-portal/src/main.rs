//! FavorOS backend for xdg-desktop-portal (`org.freedesktop.impl.portal.desktop.favor`):
//! FileChooser (our `favor-picker` window) and Settings (dark/light style, accent colour), so
//! Flatpak apps can open/save host files and follow the system theme.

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

/// Extensions of the current (or first) filter: `[("Images", [(0, "*.png"), (0, "*.jpg")])]`.
fn filter_exts(o: &HashMap<String, OwnedValue>) -> Vec<String> {
    type Filter = (String, Vec<(u32, String)>);
    let pick = |v: &OwnedValue| -> Option<Filter> { v.try_clone().ok().and_then(|v| Filter::try_from(Value::from(v)).ok()) };
    let current = o.get("current_filter").and_then(pick);
    let first = o.get("filters").and_then(|v| v.try_clone().ok()).and_then(|v| Vec::<Filter>::try_from(Value::from(v)).ok()).and_then(|f| f.into_iter().next());
    let Some((_, rules)) = current.or(first) else { return Vec::new() };
    rules
        .into_iter()
        .filter(|(kind, _)| *kind == 0)
        .filter_map(|(_, glob)| glob.strip_prefix("*.").map(|e| e.to_ascii_lowercase()))
        .filter(|e| e.chars().all(|c| c.is_ascii_alphanumeric()))
        .collect()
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

async fn run_picker(args: Vec<String>) -> Option<Vec<String>> {
    let out = async_process::Command::new("favor-picker").args(&args).output().await.ok()?;
    if !out.status.success() {
        return None;
    }
    let paths: Vec<String> = String::from_utf8_lossy(&out.stdout).lines().filter(|l| !l.is_empty()).map(file_uri).collect();
    (!paths.is_empty()).then_some(paths)
}

fn response(uris: Option<Vec<String>>) -> (u32, HashMap<String, OwnedValue>) {
    match uris {
        Some(u) => (0, HashMap::from([("uris".to_string(), owned(Value::from(u)))])),
        None => (1, HashMap::new()),
    }
}

struct FileChooser;

#[zbus::interface(name = "org.freedesktop.impl.portal.FileChooser")]
impl FileChooser {
    async fn open_file(
        &self,
        _handle: OwnedObjectPath,
        _app_id: String,
        _parent_window: String,
        title: String,
        options: HashMap<String, OwnedValue>,
    ) -> (u32, HashMap<String, OwnedValue>) {
        let mut args = vec!["--title".to_string(), title];
        if get_bool(&options, "directory") {
            args.push("--directory".into());
        }
        if let Some(f) = get_path(&options, "current_folder") {
            args.extend(["--folder".into(), f]);
        }
        let exts = filter_exts(&options);
        if !exts.is_empty() {
            args.extend(["--ext".into(), exts.join(",")]);
        }
        response(run_picker(args).await)
    }

    async fn save_file(
        &self,
        _handle: OwnedObjectPath,
        _app_id: String,
        _parent_window: String,
        title: String,
        options: HashMap<String, OwnedValue>,
    ) -> (u32, HashMap<String, OwnedValue>) {
        let mut args = vec!["--save".to_string(), "--title".into(), title];
        let name = get_str(&options, "current_name");
        if !name.is_empty() {
            args.extend(["--name".into(), name]);
        }
        let folder = get_path(&options, "current_folder")
            .or_else(|| get_path(&options, "current_file").and_then(|f| std::path::Path::new(&f).parent().map(|p| p.to_string_lossy().into_owned())));
        if let Some(f) = folder {
            args.extend(["--folder".into(), f]);
        }
        response(run_picker(args).await)
    }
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

/// GTK apps (Firefox, GNOME apps in Flatpak) read their title-bar buttons from here: the same
/// minimize / maximize / close set as FavorOS's own title bars.
pub fn wm_preferences() -> HashMap<String, OwnedValue> {
    HashMap::from([("button-layout".to_string(), owned(Value::from(":minimize,maximize,close")))])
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

/// Flatpak apps may read (not write) the GTK theme files: global user override, written once.
fn ensure_flatpak_theme_access() {
    let dir = std::env::var_os("FLATPAK_USER_DIR")
        .map(std::path::PathBuf::from)
        .unwrap_or_else(|| std::path::PathBuf::from("/var/lib/favoros/flatpak"))
        .join("overrides");
    let global = dir.join("global");
    let current = std::fs::read_to_string(&global).unwrap_or_default();
    if current.contains("xdg-config/gtk-3.0") {
        return;
    }
    let _ = std::fs::create_dir_all(&dir);
    let body = if current.trim().is_empty() {
        "[Context]\nfilesystems=xdg-config/gtk-3.0:ro;xdg-config/gtk-4.0:ro;\n".to_string()
    } else if current.contains("filesystems=") {
        current.replacen("filesystems=", "filesystems=xdg-config/gtk-3.0:ro;xdg-config/gtk-4.0:ro;", 1)
    } else {
        current.replacen("[Context]", "[Context]\nfilesystems=xdg-config/gtk-3.0:ro;xdg-config/gtk-4.0:ro;", 1)
    };
    let _ = std::fs::write(&global, body);
}

struct Settings;

#[zbus::interface(name = "org.freedesktop.impl.portal.Settings")]
impl Settings {
    async fn read_all(&self, namespaces: Vec<String>) -> HashMap<String, HashMap<String, OwnedValue>> {
        let wanted = |ns: &str| namespaces.is_empty() || namespaces.iter().any(|n| n == ns || (n.ends_with('*') && ns.starts_with(n.trim_end_matches('*'))));
        let mut out = HashMap::new();
        if wanted("org.freedesktop.appearance") {
            out.insert("org.freedesktop.appearance".to_string(), appearance(&favor_config::Settings::load(&favor_config::favor_root())));
        }
        if wanted(WM_NS) {
            out.insert(WM_NS.to_string(), wm_preferences());
        }
        out
    }

    async fn read(&self, namespace: String, key: String) -> zbus::fdo::Result<OwnedValue> {
        if namespace == "org.freedesktop.appearance" {
            if let Some(v) = appearance(&favor_config::Settings::load(&favor_config::favor_root())).remove(&key) {
                return Ok(v);
            }
        }
        if namespace == WM_NS {
            if let Some(v) = wm_preferences().remove(&key) {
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

fn main() -> Result<(), Box<dyn std::error::Error>> {
    let conn = zbus::blocking::connection::Builder::session()?
        .serve_at(PATH, FileChooser)?
        .serve_at(PATH, Settings)?
        .serve_at("/org/freedesktop/FileManager1", FileManager)?
        .name(NAME)?
        .build()?;
    // Not fatal: on the system session favor-notifyd already owns it.
    let _ = conn.request_name("org.freedesktop.FileManager1");
    // Theme changes: compare every 2 s (cheap stat) and announce them to apps.
    let root = favor_config::favor_root();
    let mut watcher = favor_config::Watcher::new(&root);
    let mut last = appearance(&favor_config::Settings::load(&root));
    let iface = conn.object_server().interface::<_, Settings>(PATH)?;
    ensure_flatpak_theme_access();
    refresh_gtk_theme();
    loop {
        std::thread::sleep(std::time::Duration::from_secs(2));
        if !watcher.changed() {
            continue;
        }
        let now = appearance(&favor_config::Settings::load(&root));
        if now != last {
            refresh_gtk_theme();
        }
        for (k, v) in &now {
            if last.get(k) != Some(v) {
                let v = Value::from(v.try_clone()?);
                let _ = zbus::block_on(Settings::setting_changed(iface.signal_emitter(), "org.freedesktop.appearance", k, v));
            }
        }
        last = now;
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn uris_are_encoded() {
        assert_eq!(file_uri("/home/a b/Отчёт.txt"), "file:///home/a%20b/%D0%9E%D1%82%D1%87%D1%91%D1%82.txt");
    }

    #[test]
    fn options_are_read() {
        let mut o = HashMap::new();
        o.insert("current_folder".to_string(), owned(Value::from(b"/tmp\0".to_vec())));
        o.insert("multiple".to_string(), owned(Value::from(true)));
        o.insert("filters".to_string(), owned(Value::from(vec![("Images".to_string(), vec![(0u32, "*.png".to_string()), (0u32, "*.JPG".to_string()), (1, "image/webp".to_string())])])));
        assert_eq!(get_path(&o, "current_folder").as_deref(), Some("/tmp"));
        assert!(get_bool(&o, "multiple"));
        assert_eq!(filter_exts(&o), vec!["png", "jpg"]);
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
    fn decodes_file_uris() {
        assert_eq!(super::uri_path("file:///home/a/My%20File.pdf").unwrap().to_str(), Some("/home/a/My File.pdf"));
        assert!(super::uri_path("https://x").is_none());
    }
}
