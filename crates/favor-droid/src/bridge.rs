//! Host-side session bridge daemon connecting the Android container to the FavorOS desktop
//! (`59.4`, `59.5`, `59.6`):
//!
//! - Unix socket `/run/favor-droid/<user>/bridge.sock` (mounted inside container at
//!   `/run/favor-host/bridge.sock`), newline-delimited JSON messages:
//!   - `window_open` / `window_geometry` / `window_close` -> tracks open Android tasks,
//!     persists per-app window size & position, enforces close policy (stop / freeze / awake).
//!   - `notify_show` / `notify_close` -> forwards Android notifications to `favor-notifyd`.
//!   - `clipboard_set` / `clipboard_get` -> 2-way clipboard sync with host Wayland session.
//!   - `open_host_uri` -> hands `http://`/`https://`/file requests to host `xdg-open`.
//!   - `boot_completed` -> marks container ready & pushes initial theme/locale/layout settings.
//! - Audio proxy `/run/favor-droid/<user>/audio.sock` -> streams PCM to host PipeWire (`pw-cat`).
//! - Settings watcher thread -> syncs `favor.toml` language, dark theme, and keyboard layout live.

use serde::{Deserialize, Serialize};
use std::fs;
use std::io::{BufRead, BufReader, Read, Write};
use std::os::unix::net::{UnixListener, UnixStream};
use std::path::Path;
use std::process::Stdio;
use std::sync::{Arc, OnceLock};
use std::thread;
use std::time::{Duration, Instant};

use crate::access;
use crate::clipboard::Clipboard;
use crate::config::{PermDecision, PermKind, UserAndroidConfig, UserPaths, WindowGeometry};
use crate::container;
use crate::notify::{Note, Notifications};
use crate::questions::Questions;
use crate::state::{ActiveWindow, RuntimeState};

#[derive(Debug, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum BridgeRequest {
    BootCompleted,
    WindowOpen {
        task_id: u32,
        package: String,
        title: String,
    },
    WindowGeometry {
        package: String,
        x: i32,
        y: i32,
        width: u32,
        height: u32,
    },
    WindowGetGeometry {
        package: String,
    },
    WindowClose {
        task_id: u32,
        package: String,
    },
    NotifyShow {
        key: String,
        package: String,
        app_name: String,
        title: String,
        body: String,
        #[serde(default)]
        urgency: u8,
    },
    NotifyClose {
        key: String,
    },
    ClipboardSet {
        text: String,
    },
    ClipboardGet,
    LocationGet {
        package: String,
    },
    OpenHostUri {
        uri: String,
    },
    PackageChanged {
        package: String,
        installed: bool,
        #[serde(default)]
        label: String,
        #[serde(default)]
        version: String,
        #[serde(default)]
        version_code: u64,
        /// Not for the menu: the entry only gives its windows a name and an icon.
        #[serde(default)]
        hidden: bool,
        /// A game, or another program that needs 3D.
        #[serde(default)]
        game: bool,
        /// PNG in base64.
        #[serde(default)]
        icon: String,
        /// `camera`, `microphone`, `location`: what Android lets it do.
        #[serde(default)]
        permissions: std::collections::HashMap<String, String>,
    },
    /// Every program Android has; entries of others are left over.
    PackagesKnown {
        packages: Vec<String>,
    },
    GetHostSettings,
    /// A question of Android in a window of the desktop (`favor-pkg --ask`); the answer comes when
    /// the person gives it. The next one with the same `id` changes the same window.
    Ask {
        id: String,
        spec: serde_json::Value,
    },
    AskClose {
        id: String,
    },
    /// The file chooser of the desktop for a program of Android.
    PickFile {
        mode: crate::pick::Mode,
        #[serde(default)]
        name: String,
        #[serde(default)]
        mimes: Vec<String>,
        #[serde(default)]
        multiple: bool,
    },
}

#[derive(Debug, Serialize)]
pub struct BridgeResponse {
    pub ok: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub data: Option<serde_json::Value>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub error: Option<String>,
}

impl BridgeResponse {
    fn ok(data: serde_json::Value) -> Self {
        Self {
            ok: true,
            data: Some(data),
            error: None,
        }
    }

    fn err(msg: impl Into<String>) -> Self {
        Self {
            ok: false,
            data: None,
            error: Some(msg.into()),
        }
    }
}

/// What Android and the desktop share while Android runs.
#[derive(Clone, Default)]
pub struct Desktop {
    clipboard: Arc<Clipboard>,
    notifications: Arc<Notifications>,
    questions: Arc<Questions>,
}

/// Runs the host session bridge daemon for `paths` until terminated.
pub fn run_bridge(paths: UserPaths) -> Result<(), String> {
    // The sockets lie in a folder closed to the PC's users; only Android reaches them.
    fs::create_dir_all(&paths.share_dir)
        .map_err(|e| format!("create {}: {e}", paths.share_dir.display()))?;
    let _ = fs::remove_file(&paths.bridge_sock);

    let listener = UnixListener::bind(&paths.bridge_sock)
        .map_err(|e| format!("bind {}: {e}", paths.bridge_sock.display()))?;
    // Allow container processes (with mapped UIDs) to connect to the bridge socket.
    if let Ok(c) = std::ffi::CString::new(paths.bridge_sock.as_os_str().as_encoded_bytes()) {
        unsafe {
            libc::chmod(c.as_ptr(), 0o666);
        }
    }

    let paths_arc = Arc::new(paths.clone());
    let desktop = Desktop::default();
    desktop.clipboard.clone().follow(paths_arc.clone());
    desktop.notifications.clone().follow(paths_arc.clone());
    crate::media::follow(paths_arc.clone());
    let (host_ip, android_ip, _) = crate::state::user_subnet(paths.uid);
    crate::net::serve_names(host_ip, android_ip);

    // Start PipeWire audio bridge socket thread (`59.5`, playback + permission-gated mic capture).
    {
        let p = paths_arc.clone();
        thread::spawn(move || {
            let _ = run_audio_bridge(&p);
        });
    }

    crate::cameras::follow(paths.rootfs_dir.join("dev"));
    crate::pads::follow(paths.rootfs_dir.join("dev"));

    {
        let p = paths_arc.clone();
        thread::spawn(move || rest_when_idle(&p));
    }

    // Start settings sync watcher thread (language, dark mode, keyboard layout -> Android, `59.5`).
    {
        let p = paths_arc.clone();
        thread::spawn(move || {
            watch_host_settings(&p);
        });
    }

    for conn in listener.incoming() {
        let Ok(stream) = conn else { continue };
        if !peer_allowed(&stream, &paths) {
            continue;
        }
        let p = paths_arc.clone();
        let d = desktop.clone();
        thread::spawn(move || {
            handle_client(stream, &p, &d);
        });
    }
    Ok(())
}

/// Android programs (UID 10000 and up) may not speak to the desktop directly: they would read the
/// clipboard and name another program in a permission question. Android itself and the FavorOS
/// bridge program may.
fn peer_allowed(stream: &UnixStream, paths: &UserPaths) -> bool {
    match crate::daemon::peer_uid(stream) {
        Some(uid) if uid < 10_000 => true,
        Some(uid) => bridge_app_uid(paths) == Some(uid),
        None => false,
    }
}

const BRIDGE_APP: &str = "ua.pp.favoros.bridge";

fn bridge_app_uid(paths: &UserPaths) -> Option<u32> {
    static UID: OnceLock<u32> = OnceLock::new();
    if let Some(uid) = UID.get() {
        return Some(*uid);
    }
    let list = container::exec_in_container(
        paths,
        &["/system/bin/cmd", "package", "list", "packages", "-U", BRIDGE_APP],
    )
    .ok()?;
    Some(*UID.get_or_init(|| parse_package_uid(&list, BRIDGE_APP).unwrap_or(0))).filter(|u| *u != 0)
}

/// `package:<name> uid:<number>` of exactly this package.
fn parse_package_uid(list: &str, package: &str) -> Option<u32> {
    list.lines().find_map(|l| {
        let (name, uid) = l.trim().strip_prefix("package:")?.split_once(" uid:")?;
        (name == package).then(|| uid.split(',').next()?.trim().parse().ok()).flatten()
    })
}

/// Longest line the bridge reads: a long clipboard text fits, an endless one does not.
const MAX_REQUEST: u64 = 16 << 20;

fn handle_client(stream: UnixStream, paths: &UserPaths, desktop: &Desktop) {
    let Ok(mut writer) = stream.try_clone() else { return };
    let mut reader = BufReader::new(stream);
    loop {
        let mut line = String::new();
        match (&mut reader).take(MAX_REQUEST).read_line(&mut line) {
            Ok(n) if n > 0 && (n as u64) < MAX_REQUEST => {}
            _ => return,
        }
        let trimmed = line.trim();
        if trimmed.is_empty() {
            continue;
        }
        let resp = match serde_json::from_str::<BridgeRequest>(trimmed) {
            Ok(req) => dispatch_request(req, paths, desktop),
            Err(e) => BridgeResponse::err(format!("invalid JSON request: {e}")),
        };
        if let Some(e) = &resp.error {
            eprintln!("[favor-droid] request of Android: {e}");
        }
        if let Ok(raw) = serde_json::to_string(&resp) {
            let _ = writer.write_all(raw.as_bytes());
            let _ = writer.write_all(b"\n");
            let _ = writer.flush();
        }
    }
}

pub fn dispatch_request(
    req: BridgeRequest,
    paths: &UserPaths,
    desktop: &Desktop,
) -> BridgeResponse {
    if let BridgeRequest::WindowOpen { package, .. }
    | BridgeRequest::WindowGeometry { package, .. }
    | BridgeRequest::WindowGetGeometry { package }
    | BridgeRequest::WindowClose { package, .. }
    | BridgeRequest::NotifyShow { package, .. }
    | BridgeRequest::LocationGet { package }
    | BridgeRequest::PackageChanged { package, .. } = &req
    {
        // Android names its own windows and notifications just `android`.
        if package != "android" && !package.is_empty() {
            if let Err(e) = access::check_package(package) {
                return BridgeResponse::err(e);
            }
        }
    }
    match req {
        BridgeRequest::Ask { id, spec } => match desktop.questions.ask(paths, &id, &spec) {
            Ok(answer) => BridgeResponse::ok(answer),
            Err(e) => BridgeResponse::err(e),
        },
        BridgeRequest::AskClose { id } => {
            desktop.questions.close(&id);
            BridgeResponse::ok(serde_json::json!({}))
        }
        BridgeRequest::PickFile { mode, name, mimes, multiple } => {
            match crate::pick::pick(paths, mode, &name, &mimes, multiple) {
                Ok(documents) => BridgeResponse::ok(serde_json::json!({ "documents": documents })),
                Err(e) => BridgeResponse::err(e),
            }
        }
        BridgeRequest::BootCompleted => {
            let _ = fs::write(paths.run_dir.join("boot_completed"), "1\n");
            let settings = favor_config::Settings::load(&favor_config::favor_root());
            sync_settings_to_container(paths, &settings);
            // Notifications of Android programs reach the desktop through this service.
            let _ = container::exec_in_container(
                paths,
                &["/system/bin/cmd", "notification", "allow_listener", "ua.pp.favoros.bridge/ua.pp.favoros.bridge.FavorBridgeService"],
            );
            if let Err(e) = crate::apply_permissions(paths) {
                eprintln!("[favor-droid] permissions: {e}");
            }
            BridgeResponse::ok(serde_json::json!({"ready": true}))
        }
        BridgeRequest::WindowOpen {
            task_id,
            package,
            title,
        } => {
            let mut rt = RuntimeState::load(paths);
            rt.active_windows.retain(|w| w.task_id != task_id);
            rt.active_windows.push(ActiveWindow {
                task_id,
                package: package.clone(),
                title,
            });
            let _ = rt.save(paths);

            // Return remembered window geometry if present (`ANDROID-PLAN.md` §9).
            let ucfg = UserAndroidConfig::load(&paths.user_config);
            let geom = ucfg.apps.get(&package).and_then(|a| a.window);
            BridgeResponse::ok(serde_json::json!({
                "window": geom,
                "active_count": rt.active_windows.len(),
            }))
        }
        BridgeRequest::WindowGeometry {
            package,
            x,
            y,
            width,
            height,
        } => {
            let _lock = UserAndroidConfig::lock(&paths.user_config);
            let mut ucfg = UserAndroidConfig::load(&paths.user_config);
            if let Some(app) = ucfg.apps.get_mut(&package) {
                app.window = Some(WindowGeometry { x, y, width, height });
            }
            let _ = ucfg.save(&paths.user_config);
            BridgeResponse::ok(serde_json::json!({"saved": true}))
        }
        BridgeRequest::WindowGetGeometry { package } => {
            let ucfg = UserAndroidConfig::load(&paths.user_config);
            let geom = ucfg.apps.get(&package).and_then(|a| a.window);
            BridgeResponse::ok(serde_json::json!({"window": geom}))
        }
        BridgeRequest::WindowClose { task_id, package } => {
            let mut rt = RuntimeState::load(paths);
            rt.active_windows
                .retain(|w| w.task_id != task_id && (task_id != 0 || w.package != package));
            let remaining = rt.active_windows.len();
            let _ = rt.save(paths);

            BridgeResponse::ok(serde_json::json!({"remaining": remaining}))
        }
        BridgeRequest::NotifyShow {
            key,
            package,
            app_name,
            title,
            body,
            urgency,
        } => {
            let icon = find_app_icon(paths, &package).unwrap_or_else(|| "android".into());
            let note = Note { key: &key, app: &app_name, icon: &icon, title: &title, body: &body, urgency };
            match desktop.notifications.show(paths, &note) {
                Ok(()) => BridgeResponse::ok(serde_json::json!({"forwarded": true})),
                Err(e) => BridgeResponse::err(e),
            }
        }
        BridgeRequest::NotifyClose { key } => {
            desktop.notifications.close(paths, &key);
            BridgeResponse::ok(serde_json::json!({"dismissed": true}))
        }
        BridgeRequest::ClipboardSet { text } => {
            desktop.clipboard.set(text);
            BridgeResponse::ok(serde_json::json!({"ok": true}))
        }
        BridgeRequest::ClipboardGet => {
            BridgeResponse::ok(serde_json::json!({"text": desktop.clipboard.text()}))
        }
        BridgeRequest::LocationGet { .. } => {
            // Nothing to tell: no question about it either.
            let Some(loc) = read_host_geolocation() else {
                return BridgeResponse::ok(serde_json::json!({"allowed": false}));
            };
            // Which programs may know the place, Android itself asks and remembers.
            BridgeResponse::ok(serde_json::json!({
                "allowed": true,
                "latitude": loc.0,
                "longitude": loc.1,
                "accuracy_m": loc.2,
            }))
        }
        BridgeRequest::OpenHostUri { uri } => {
            if !is_safe_host_uri(&uri) {
                return BridgeResponse::err("blocked unsafe URI scheme");
            }
            let _ = open_uri_on_host(paths, &uri);
            BridgeResponse::ok(serde_json::json!({"opened": true}))
        }
        BridgeRequest::PackageChanged {
            package,
            installed,
            label,
            version,
            version_code,
            hidden,
            game,
            icon,
            permissions,
        } => {
            // Part of the system for Android, a program like the others for the user.
            let hidden = hidden && package != crate::google::PLAY_STORE;
            let _lock = UserAndroidConfig::lock(&paths.user_config);
            let mut ucfg = UserAndroidConfig::load(&paths.user_config);
            if installed {
                let name = if label.is_empty() { package.clone() } else { label };
                let icon = favor_config::base64::decode(&icon).filter(|b| b.starts_with(b"\x89PNG"));
                let written = crate::apk::export_entry(paths, &package, &name, icon.as_deref(), "png", hidden);
                if !hidden {
                    let entry = ucfg.apps.entry(package).or_default();
                    entry.name = name;
                    entry.version = version;
                    entry.version_code = version_code;
                    entry.game = game;
                    if !entry.permissions_pending {
                        for (kind, decision) in &permissions {
                            if let (Some(k), Some(d)) = (PermKind::parse(kind), PermDecision::parse(decision)) {
                                entry.permissions.set(k, d);
                            }
                        }
                    }
                    if let Ok((_, Some(path))) = written {
                        entry.icon_path = path.to_string_lossy().into_owned();
                    }
                    let _ = ucfg.save(&paths.user_config);
                } else if ucfg.apps.remove(&package).is_some() {
                    let _ = ucfg.save(&paths.user_config);
                }
            } else {
                crate::apk::remove_desktop_entry(paths, &package);
                if ucfg.apps.remove(&package).is_some() {
                    let _ = ucfg.save(&paths.user_config);
                }
            }
            BridgeResponse::ok(serde_json::json!({"synced": true}))
        }
        BridgeRequest::PackagesKnown { packages } => {
            let _lock = UserAndroidConfig::lock(&paths.user_config);
            let mut ucfg = UserAndroidConfig::load(&paths.user_config);
            let gone: Vec<String> = ucfg.apps.keys().filter(|p| !packages.contains(p)).cloned().collect();
            for package in &gone {
                crate::apk::remove_desktop_entry(paths, package);
                ucfg.apps.remove(package);
            }
            // Entries nobody has written down, for example of an Android that was here before.
            if !packages.is_empty() {
                for package in crate::apk::desktop_entries(paths) {
                    if !packages.contains(&package) {
                        crate::apk::remove_desktop_entry(paths, &package);
                    }
                }
            }
            if !gone.is_empty() {
                let _ = ucfg.save(&paths.user_config);
            }
            BridgeResponse::ok(serde_json::json!({"removed": gone.len()}))
        }
        BridgeRequest::GetHostSettings => {
            let s = favor_config::Settings::load(&favor_config::favor_root());
            let lang = favor_config::i18n::language(&s.locale.language);
            let layouts = favor_input::InputConfig::load(&favor_config::favor_root()).layouts.join(",");
            BridgeResponse::ok(serde_json::json!({
                "language": s.locale.language,
                "locale": lang.locale.replace('_', "-"),
                "dark_theme": s.appearance.dark,
                "layouts": layouts,
                "layout_switch_shortcut": s.keyboard.layout_switch_shortcut,
            }))
        }
    }
}

/// The picture of an Android program among the icons of the desktop.
fn find_app_icon(paths: &UserPaths, package: &str) -> Option<String> {
    let ucfg = UserAndroidConfig::load(&paths.user_config);
    ucfg.apps
        .get(package)
        .map(|a| a.icon_path.clone())
        .filter(|s| !s.is_empty() && Path::new(s).exists())
}

/// Latitude, longitude, accuracy in metres; none while the PC does not know where it is.
fn read_host_geolocation() -> Option<(f64, f64, f64)> {
    let raw = fs::read_to_string("/run/favor-location.json").ok()?;
    let v: serde_json::Value = serde_json::from_str(&raw).ok()?;
    let number = |name: &str| v.get(name).and_then(|x| x.as_f64());
    Some((number("latitude")?, number("longitude")?, number("accuracy_m").unwrap_or(100.0)))
}

pub fn is_safe_host_uri(uri: &str) -> bool {
    let lower = uri.trim().to_ascii_lowercase();
    (lower.starts_with("http://") || lower.starts_with("https://") || lower.starts_with("mailto:"))
        && !uri.contains(['\0', '\n', '\r'])
}

fn open_uri_on_host(paths: &UserPaths, uri: &str) -> Result<(), String> {
    access::user_command(paths, "/usr/bin/xdg-open")
        .arg(uri)
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn()
        .map(|_| ())
        .map_err(|e| e.to_string())
}

/// How long Android stays without a window. It writes answers about permissions and the like a few
/// seconds late, and a program opened again right away does not wait for a new start.
const IDLE: Duration = Duration::from_secs(20);

/// Android without windows is stopped or frozen, as the user chose; also one started only to
/// install or remove a program.
fn rest_when_idle(paths: &UserPaths) {
    let mut since = Instant::now();
    let mut installs = Installs::new(staged(&paths.data_dir));
    loop {
        thread::sleep(Duration::from_secs(2));
        let rt = RuntimeState::load(paths);
        let installing = installs.under_way(staged(&paths.data_dir), received(&rt.veth_host), Instant::now());
        if rt.state != crate::state::LifecycleState::Running
            || !rt.active_windows.is_empty()
            || installing
            || !paths.run_dir.join("boot_completed").exists()
        {
            since = Instant::now();
        } else if since.elapsed() >= IDLE {
            match container::rest(paths) {
                // This service belongs to the Android that has just ended.
                Ok(true) => std::process::exit(0),
                Ok(false) => {}
                Err(e) => eprintln!("[favor-droid] idle: {e}"),
            }
            since = Instant::now();
        }
    }
}

/// What programs being installed have put down so far.
#[derive(Clone, Default, PartialEq, Eq)]
struct Staged {
    programs: usize,
    files: usize,
    bytes: u64,
    changed: Option<std::time::SystemTime>,
}

/// Android's installer collects each new program in `/data/app/vmdl<number>.tmp`, from the moment a
/// store asks for its place until the program is in or given up.
fn staged(data: &Path) -> Staged {
    let mut sum = Staged::default();
    for e in fs::read_dir(data.join("app")).into_iter().flatten().flatten() {
        let name = e.file_name();
        let name = name.to_string_lossy();
        if name.starts_with("vmdl") && name.ends_with(".tmp") {
            sum.programs += 1;
            measure(&e.path(), 4, &mut sum);
        }
    }
    sum
}

fn measure(path: &Path, depth: usize, sum: &mut Staged) {
    // Does not follow links: they are Android's.
    let Ok(meta) = fs::symlink_metadata(path) else { return };
    sum.changed = sum.changed.max(meta.modified().ok());
    if meta.is_dir() && depth > 0 {
        for e in fs::read_dir(path).into_iter().flatten().flatten() {
            measure(&e.path(), depth - 1, sum);
        }
    } else if meta.is_file() {
        sum.files += 1;
        sum.bytes += meta.len();
    }
}

/// Bytes Android has got from the network: what the PC's end of its cable has sent.
fn received(cable: &str) -> u64 {
    let count = fs::read_to_string(format!("/sys/class/net/{cable}/statistics/tx_bytes"));
    count.ok().and_then(|t| t.trim().parse().ok()).unwrap_or(0)
}

/// Programs being installed: a store goes on after its window is closed, and an Android that ends
/// meanwhile throws the unfinished program away.
struct Installs {
    staged: Staged,
    received: u64,
    /// The last sign of life.
    moved: Option<Instant>,
}

/// How long an installation may show nothing (Android checks and prepares a large program) before
/// it counts as left lying: a paused one must not keep Android awake for ever.
const INSTALL_QUIET: Duration = Duration::from_secs(180);
/// Bytes between two looks that are a download, not the small talk of the services.
const DOWNLOAD: u64 = 128 * 1024;

impl Installs {
    /// `staged`: what an earlier Android left lying.
    fn new(staged: Staged) -> Self {
        Self { staged, received: 0, moved: None }
    }

    fn under_way(&mut self, staged: Staged, received: u64, now: Instant) -> bool {
        // Some stores download elsewhere and hand the program over at the end.
        let download = received.saturating_sub(std::mem::replace(&mut self.received, received)) >= DOWNLOAD;
        if staged.programs == 0 {
            self.moved = None;
        } else if staged != self.staged || download {
            self.moved = Some(now);
        }
        self.staged = staged;
        self.moved.is_some_and(|t| now.duration_since(t) < INSTALL_QUIET)
    }
}

fn watch_host_settings(paths: &UserPaths) {
    let favor_root = favor_config::favor_root();
    let mut prev = favor_config::Settings::load(&favor_root);
    let mut zone = time_zone();
    loop {
        thread::sleep(Duration::from_secs(2));
        let cur = favor_config::Settings::load(&favor_root);
        if cur.locale.language != prev.locale.language
            || cur.appearance.dark != prev.appearance.dark
            || cur.keyboard.layout_switch_shortcut != prev.keyboard.layout_switch_shortcut
            || cur.panel.clock_24h != prev.panel.clock_24h
            || zone != time_zone()
        {
            zone = time_zone();
            sync_settings_to_container(paths, &cur);
            prev = cur;
        }
    }
}

fn sync_settings_to_container(paths: &UserPaths, settings: &favor_config::Settings) {
    let lang = favor_config::i18n::language(&settings.locale.language);
    let locale = lang.locale.replace('_', "-");
    let _ = container::exec_in_container(
        paths,
        &["/system/bin/cmd", "locale", "set-device-locale", &locale],
    );
    let _ = container::exec_in_container(
        paths,
        &["/system/bin/setprop", "persist.favor.xkb_layout", lang.xkb],
    );
    let _ = container::exec_in_container(
        paths,
        &[
            "/system/bin/setprop",
            "persist.favor.layout_switch_shortcut",
            &settings.keyboard.layout_switch_shortcut,
        ],
    );
    if let Some(zone) = time_zone() {
        let _ = container::exec_in_container(paths, &["/system/bin/cmd", "alarm", "set-timezone", &zone]);
    }
    let hours = if settings.panel.clock_24h { "24" } else { "12" };
    let _ = container::exec_in_container(
        paths,
        &["/system/bin/cmd", "settings", "put", "system", "time_12_24", hours],
    );
    let night = if settings.appearance.dark { "yes" } else { "no" };
    let _ = container::exec_in_container(
        paths,
        &["/system/bin/cmd", "uimode", "night", night],
    );
}

/// The time zone of the PC, as in `Europe/Kyiv`.
pub fn time_zone() -> Option<String> {
    let link = fs::read_link("/etc/localtime").ok()?;
    let (_, zone) = link.to_str()?.split_once("zoneinfo/")?;
    (!zone.is_empty()).then(|| zone.to_string())
}

/// Hands sound on in small pieces. `io::copy` moves whole pages between a socket and a pipe, and
/// two thirds of a second of sound gather on the way.
fn pass_sound(from: &mut impl Read, to: &mut impl Write) {
    let mut piece = [0u8; 3840];
    while let Ok(n @ 1..) = from.read(&mut piece) {
        if to.write_all(&piece[..n]).is_err() {
            return;
        }
    }
}

/// How the PC's sound settings name a stream of Android.
fn stream_properties(name: &str) -> String {
    format!(r#"{{ "media.name": "{name}", "node.name": "favor-android", "node.description": "{name}", "application.name": "Android" }}"#)
}

/// PipeWire PCM audio bridge (`59.5`, `59.6`):
/// Protocol: first line is either `PLAY` (48kHz stereo S16LE playback -> `pw-cat --playback`)
/// or `REC` (the microphone -> `pw-cat --record`).
fn run_audio_bridge(paths: &UserPaths) -> Result<(), String> {
    let _ = fs::remove_file(&paths.audio_sock);
    let listener = UnixListener::bind(&paths.audio_sock).map_err(|e| e.to_string())?;
    if let Ok(c) = std::ffi::CString::new(paths.audio_sock.as_os_str().as_encoded_bytes()) {
        unsafe {
            libc::chmod(c.as_ptr(), 0o666);
        }
    }
    for conn in listener.incoming() {
        let Ok(stream) = conn else { continue };
        if !peer_allowed(&stream, paths) {
            continue;
        }
        let p = paths.clone();
        thread::spawn(move || {
            let mut reader = BufReader::new(stream);
            let mut header = String::new();
            if reader.read_line(&mut header).unwrap_or(0) == 0 {
                return;
            }
            let cmd = header.trim();
            if cmd.starts_with("REC") {
                // Which programs may listen, Android itself asks and remembers.
                let Ok(mut child) = access::ends_with_us(&mut access::user_command(&p, "pw-cat"))
                    .args([
                        "--record",
                        "--raw",
                        "--rate",
                        "48000",
                        "--channels",
                        "1",
                        "--format",
                        "s16",
                        "--latency",
                        "20ms",
                        "-P",
                        &stream_properties("Android microphone"),
                        "-",
                    ])
                    .stdin(Stdio::null())
                    .stdout(Stdio::piped())
                    .stderr(Stdio::null())
                    .spawn()
                else {
                    return;
                };
                let mut sock = reader.into_inner();
                if let Some(mut stdout) = child.stdout.take() {
                    pass_sound(&mut stdout, &mut sock);
                }
                // The recording program ends only when nobody listens to it any more.
                let _ = child.kill();
                let _ = child.wait();
            } else {
                let Ok(mut child) = access::ends_with_us(&mut access::user_command(&p, "pw-cat"))
                    .args([
                        "--playback",
                        "--raw",
                        "--rate",
                        "48000",
                        "--channels",
                        "2",
                        "--format",
                        "s16",
                        "--latency",
                        "40ms",
                        "-P",
                        &stream_properties("Android"),
                        "-",
                    ])
                    .stdin(Stdio::piped())
                    .stdout(Stdio::null())
                    .stderr(Stdio::null())
                    .spawn()
                else {
                    return;
                };
                if let Some(mut stdin) = child.stdin.take() {
                    // What waits in the pipe is heard late: 40 ms of it instead of a third of a second.
                    unsafe { libc::fcntl(std::os::fd::AsRawFd::as_raw_fd(&stdin), libc::F_SETPIPE_SZ, 8192) };
                    pass_sound(&mut reader, &mut stdin);
                }
                let _ = child.wait();
            }
        });
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn window_geometry_saved_and_returned_on_open() {
        let tmp = tempfile::tempdir().unwrap();
        let mut paths = UserPaths::for_user("u", 1000, 1000, tmp.path().join("home"));
        paths.user_config = tmp.path().join("config.toml");
        paths.run_dir = tmp.path().join("run");
        let cb = Desktop::default();

        let mut known = UserAndroidConfig::default();
        known.apps.insert("org.test.app".into(), Default::default());
        known.save(&paths.user_config).unwrap();
        // A program that is gone is not listed again because of its closing window.
        let gone = BridgeRequest::WindowGeometry { package: "org.gone.app".into(), x: 0, y: 0, width: 9, height: 9 };
        assert!(dispatch_request(gone, &paths, &cb).ok);
        assert!(!UserAndroidConfig::load(&paths.user_config).apps.contains_key("org.gone.app"));

        let r1 = dispatch_request(
            BridgeRequest::WindowGeometry {
                package: "org.test.app".into(),
                x: 100,
                y: 50,
                width: 420,
                height: 800,
            },
            &paths,
            &cb,
        );
        assert!(r1.ok);

        let r2 = dispatch_request(
            BridgeRequest::WindowOpen {
                task_id: 7,
                package: "org.test.app".into(),
                title: "Test App".into(),
            },
            &paths,
            &cb,
        );
        assert!(r2.ok);
        let data = r2.data.unwrap();
        assert_eq!(data["window"]["width"], 420);
        assert_eq!(data["window"]["height"], 800);
        assert_eq!(data["active_count"], 1);
    }

    #[test]
    fn android_stays_while_a_program_is_being_installed() {
        let tmp = tempfile::tempdir().unwrap();
        let stage = tmp.path().join("app/vmdl17.tmp");
        let t0 = Instant::now();
        let at = |s: u64| t0 + Duration::from_secs(s);
        let look = || staged(tmp.path());
        let mut i = Installs::new(look());
        // Traffic alone is no installation.
        assert!(!i.under_way(look(), 50 << 20, at(2)));
        fs::create_dir_all(&stage).unwrap();
        assert!(i.under_way(look(), 50 << 20, at(4)));
        // The store downloads elsewhere for a long time, then hands the program over.
        assert!(i.under_way(look(), 60 << 20, at(400)));
        fs::write(stage.join("base.apk"), b"apk").unwrap();
        assert!(i.under_way(look(), 60 << 20, at(700)));
        assert!(i.under_way(look(), 60 << 20, at(800)));
        // Paused: Android may rest, also when it finds the same leftover at its next start.
        assert!(!i.under_way(look(), 60 << 20, at(900)));
        assert!(!Installs::new(look()).under_way(look(), 0, at(1002)));
        fs::remove_dir_all(&stage).unwrap();
        fs::create_dir_all(tmp.path().join("app/~~x==")).unwrap();
        assert!(!i.under_way(look(), 60 << 20, at(1100)));
    }

    #[test]
    fn entries_of_programs_android_does_not_have_go() {
        let tmp = tempfile::tempdir().unwrap();
        let mut paths = UserPaths::for_user("u", 1000, 1000, tmp.path().join("home"));
        paths.user_config = tmp.path().join("config.toml");
        for p in ["org.here.app", "org.gone.app"] {
            crate::apk::export_desktop_entry(&paths, p, "X", Some(b"PNG"), "png").unwrap();
        }
        let cb = Desktop::default();
        // An empty list is a failure of Android, not an Android without programs.
        assert!(dispatch_request(BridgeRequest::PackagesKnown { packages: vec![] }, &paths, &cb).ok);
        assert_eq!(crate::apk::desktop_entries(&paths).len(), 2);
        assert!(dispatch_request(BridgeRequest::PackagesKnown { packages: vec!["org.here.app".into()] }, &paths, &cb).ok);
        assert_eq!(crate::apk::desktop_entries(&paths), ["org.here.app"]);
    }

    #[test]
    fn programs_cannot_pose_as_the_bridge() {
        let list = "package:ua.pp.favoros.bridge.evil uid:10099\npackage:ua.pp.favoros.bridge uid:10050\n";
        assert_eq!(parse_package_uid(list, BRIDGE_APP), Some(10050));
        assert_eq!(parse_package_uid("package:ua.pp.favoros.bridge.evil uid:10099", BRIDGE_APP), None);
    }

    #[test]
    fn package_names_from_android_are_checked() {
        let tmp = tempfile::tempdir().unwrap();
        let mut paths = UserPaths::for_user("u", 1000, 1000, tmp.path().join("home"));
        paths.user_config = tmp.path().join("config.toml");
        let cb = Desktop::default();
        for package in ["../../etc/x", "a.b\nExec=sh", "-p"] {
            let req = BridgeRequest::PackageChanged {
                package: package.into(),
                installed: true,
                label: "x".into(),
                version_code: 1,
                version: String::new(),
                hidden: false,
                game: false,
                icon: String::new(),
                permissions: Default::default(),
            };
            assert!(!dispatch_request(req, &paths, &cb).ok);
        }
        assert!(!tmp.path().join("home").exists());
    }

    #[test]
    fn safe_host_uri_filter_blocks_file_and_shell_schemes() {
        assert!(is_safe_host_uri("https://favoros.pp.ua"));
        assert!(is_safe_host_uri("mailto:test@example.com"));
        assert!(!is_safe_host_uri("file:///etc/shadow"));
        assert!(!is_safe_host_uri("javascript:alert(1)"));
    }

    #[test]
    fn bridge_unix_socket_end_to_end_rpc_roundtrip() {
        let tmp = tempfile::tempdir().unwrap();
        let mut paths = UserPaths::for_user("rpcuser", 1000, 1000, tmp.path().join("home"));
        paths.user_config = tmp.path().join("config.toml");
        paths.run_dir = tmp.path().join("run");
        paths.bridge_sock = paths.run_dir.join("bridge.sock");
        fs::create_dir_all(&paths.run_dir).unwrap();

        let mut known = UserAndroidConfig::default();
        known.apps.insert("org.favor.test".into(), Default::default());
        known.save(&paths.user_config).unwrap();
        let listener = UnixListener::bind(&paths.bridge_sock).unwrap();
        let p_srv = paths.clone();
        let cb = Desktop::default();
        let cb_srv = cb.clone();
        let srv = thread::spawn(move || {
            if let Ok((stream, _)) = listener.accept() {
                handle_client(stream, &p_srv, &cb_srv);
            }
        });

        let mut client = UnixStream::connect(&paths.bridge_sock).unwrap();
        writeln!(client, r#"{{"type":"boot_completed"}}"#).unwrap();
        writeln!(client, r#"{{"type":"window_geometry","package":"org.favor.test","x":40,"y":60,"width":500,"height":900}}"#).unwrap();
        writeln!(client, r#"{{"type":"window_open","task_id":11,"package":"org.favor.test","title":"Favor Test"}}"#).unwrap();
        writeln!(client, r#"{{"type":"get_host_settings"}}"#).unwrap();
        client.flush().unwrap();
        client.shutdown(std::net::Shutdown::Write).unwrap();

        let lines: Vec<String> = BufReader::new(client).lines().map_while(Result::ok).collect();
        srv.join().unwrap();

        assert_eq!(lines.len(), 4);
        assert!(paths.run_dir.join("boot_completed").is_file());
        let r0: serde_json::Value = serde_json::from_str(&lines[0]).unwrap();
        assert_eq!(r0["ok"], true);
        let r2: serde_json::Value = serde_json::from_str(&lines[2]).unwrap();
        assert_eq!(r2["data"]["window"]["width"], 500);
        assert_eq!(r2["data"]["window"]["height"], 900);
        let r3: serde_json::Value = serde_json::from_str(&lines[3]).unwrap();
        assert_eq!(r3["ok"], true);
        assert!(r3["data"]["locale"].is_string());
    }
}
