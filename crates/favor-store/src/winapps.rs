//! Windows programs catalogue hosted on the FavorOS server (`/store/windows/catalog.json`).
//! Installs MSIX/AppX packages via `favor-win install-appx` and optional runtimes (Edge WebView2)
//! into the unified FavorOS Wine prefix, then creates a desktop launcher shortcut.

use serde_json::Value;
use std::collections::HashSet;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;

pub const STORE_HEADER: &str = "X-FavorOS-Store: 1";
const DEFAULT_SERVER: &str = "https://favoros.pp.ua";

#[derive(Clone, Debug, PartialEq)]
pub struct WinPkg {
    pub url: String,
    pub filename: String,
    pub kind: String,
    pub size: u64,
    pub sha256: String,
}

#[derive(Clone, Debug, PartialEq)]
pub struct WinApp {
    pub id: String,
    pub name: String,
    pub summary: String,
    pub description: String,
    pub developer: String,
    pub version: String,
    pub license: String,
    pub size: String,
    pub verified: bool,
    pub appx_name: String,
    pub check_exe: String,
    pub desktop_id: String,
    pub wm_class: String,
    pub launch_cmd: Vec<String>,
    pub icon_url: String,
    pub packages: Vec<WinPkg>,
}

pub enum Event {
    Progress(f32, String),
    Done,
    Failed(String),
}

pub fn is_win(id: &str) -> bool {
    id.starts_with("win:")
}

/// Base URL of the FavorOS server (`https://favoros.pp.ua` by default).
pub fn server_base_url() -> String {
    if let Ok(v) = std::env::var("FAVOR_UPDATE_SERVER") {
        let t = v.trim().trim_end_matches('/');
        if !t.is_empty() {
            return t.to_string();
        }
    }
    for (path, key) in [
        ("/etc/favoros-update.conf", "URL="),
        ("/etc/os-release", "UPDATE_SERVER="),
    ] {
        if let Ok(text) = std::fs::read_to_string(path) {
            for line in text.lines() {
                if let Some(rest) = line.trim().strip_prefix(key) {
                    let val = rest.trim().trim_matches('"').trim_matches('\'').trim_end_matches('/');
                    if val.starts_with("http://") || val.starts_with("https://") {
                        return val.to_string();
                    }
                }
            }
        }
    }
    DEFAULT_SERVER.to_string()
}

fn full_url(base: &str, url: &str) -> String {
    if url.starts_with("http://") || url.starts_with("https://") {
        url.to_string()
    } else if url.starts_with('/') {
        format!("{base}{url}")
    } else {
        format!("{base}/{url}")
    }
}

fn localized(v: &Value, lang: &str) -> String {
    if let Some(s) = v.as_str() {
        return s.to_string();
    }
    if let Some(obj) = v.as_object() {
        let short = lang.split(['_', '-']).next().unwrap_or(lang);
        for k in [lang, short, "en", "ru", "uk"] {
            if let Some(s) = obj.get(k).and_then(|x| x.as_str()) {
                return s.to_string();
            }
        }
        if let Some(s) = obj.values().find_map(|x| x.as_str()) {
            return s.to_string();
        }
    }
    String::new()
}

/// A file name from the catalog as a plain name in the download folder ("../x" and "/etc/x"
/// would land elsewhere, root writes it).
fn safe_filename(name: &str) -> Option<String> {
    let n = name.rsplit('/').next().unwrap_or("").trim();
    let ok = !n.is_empty()
        && n.trim_matches('.').len() > 0
        && n.chars().all(|c| c.is_ascii_alphanumeric() || matches!(c, '.' | '-' | '_' | '+' | ' ' | '(' | ')'));
    ok.then(|| n.to_string())
}

/// One line of a desktop entry: a line break would add keys (another Exec) of its own.
fn one_line(s: &str) -> String {
    s.chars().filter(|c| !c.is_control()).collect()
}

pub fn parse_catalog(v: &Value, lang: &str) -> Vec<WinApp> {
    let mut out = Vec::new();
    for item in v["apps"].as_array().into_iter().flatten() {
        let id = item["id"].as_str().unwrap_or_default().to_string();
        let name = item["name"].as_str().unwrap_or_default().to_string();
        if id.is_empty() || name.is_empty() {
            continue;
        }
        let packages = item["packages"]
            .as_array()
            .into_iter()
            .flatten()
            .filter_map(|p| {
                let url = p["url"].as_str()?.to_string();
                // Downloads over plain http could be swapped on the way.
                if url.starts_with("http://") {
                    return None;
                }
                let filename = safe_filename(p["filename"].as_str().unwrap_or_else(|| url.rsplit('/').next().unwrap_or("")))?;
                Some(WinPkg {
                    url,
                    filename,
                    kind: p["kind"].as_str().unwrap_or("appx").to_string(),
                    size: p["size"].as_u64().unwrap_or(0),
                    sha256: p["sha256"].as_str().unwrap_or_default().to_string(),
                })
            })
            .collect();
        let launch_cmd = item["launch_cmd"]
            .as_array()
            .into_iter()
            .flatten()
            .filter_map(|x| x.as_str().map(String::from))
            .collect();
        out.push(WinApp {
            id,
            name,
            summary: localized(&item["summary"], lang),
            description: localized(&item["description"], lang),
            developer: item["developer"].as_str().unwrap_or_default().to_string(),
            version: item["version"].as_str().unwrap_or_default().to_string(),
            license: item["license"].as_str().unwrap_or_default().to_string(),
            size: item["size"].as_str().unwrap_or_default().to_string(),
            verified: item["verified"].as_bool().unwrap_or(false),
            appx_name: item["appx_name"].as_str().unwrap_or_default().to_string(),
            check_exe: item["check_exe"].as_str().unwrap_or_default().to_string(),
            desktop_id: item["desktop_id"]
                .as_str()
                .unwrap_or_default()
                .chars()
                .filter(|c| c.is_ascii_alphanumeric() || matches!(c, '.' | '-' | '_'))
                .collect::<String>()
                .trim_matches('.')
                .to_string(),
            wm_class: item["wm_class"].as_str().unwrap_or_default().to_string(),
            launch_cmd,
            icon_url: item["icon_url"].as_str().unwrap_or_default().to_string(),
            packages,
        });
    }
    out
}

pub fn fetch_catalog(lang: &str) -> Vec<WinApp> {
    let url = format!("{}/store/windows/catalog.json", server_base_url());
    let out = Command::new("curl")
        .args(["-fsSL", "-H", STORE_HEADER, "--max-time", "15", &url])
        .stderr(Stdio::null())
        .output();
    let Ok(out) = out else { return Vec::new() };
    if !out.status.success() {
        return Vec::new();
    }
    let Ok(v) = serde_json::from_slice::<Value>(&out.stdout) else { return Vec::new() };
    parse_catalog(&v, lang)
}

fn cache_dir() -> PathBuf {
    let home = std::env::var_os("HOME").map(PathBuf::from).unwrap_or_else(|| PathBuf::from("/tmp"));
    home.join(".cache/favor-store/winapps")
}

pub fn cached_icon_path(app: &WinApp) -> PathBuf {
    let safe: String = app.id.chars().map(|c| if c.is_ascii_alphanumeric() { c } else { '_' }).collect();
    cache_dir().join(format!("{safe}.png"))
}

pub fn fetch_icon(app: &WinApp) -> Option<PathBuf> {
    if app.icon_url.is_empty() {
        return None;
    }
    let dst = cached_icon_path(app);
    let has_cached = dst.is_file() && std::fs::metadata(&dst).is_ok_and(|m| m.len() > 0);
    let _ = std::fs::create_dir_all(cache_dir());
    let tmp = dst.with_extension("tmp");
    let _ = std::fs::remove_file(&tmp);
    let url = full_url(&server_base_url(), &app.icon_url);
    let mut cmd = Command::new("curl");
    cmd.args(["-fsSL", "-H", STORE_HEADER, "--max-time", "10"]);
    if has_cached {
        // Revalidate via If-Modified-Since so updated icons on the server propagate automatically.
        cmd.arg("-z").arg(&dst);
    }
    let ok = cmd
        .arg("-o")
        .arg(&tmp)
        .arg(&url)
        .stderr(Stdio::null())
        .status()
        .is_ok_and(|s| s.success());
    if ok && tmp.is_file() && std::fs::metadata(&tmp).is_ok_and(|m| m.len() > 0) {
        if std::fs::rename(&tmp, &dst).is_ok() {
            return Some(dst);
        }
    }
    let _ = std::fs::remove_file(&tmp);
    has_cached.then_some(dst)
}

fn drive_c() -> PathBuf {
    favor_config::favor_root().join("drive_c")
}

fn wine_prefix() -> PathBuf {
    favor_config::favor_root().join("wineprefix")
}

fn webview2_installed(dc: &Path) -> bool {
    let base = dc.join("Program Files (x86)/Microsoft/EdgeWebView/Application");
    std::fs::read_dir(&base)
        .ok()
        .is_some_and(|rd| rd.flatten().any(|e| e.path().join("msedgewebview2.exe").is_file()))
}

pub fn is_installed(app: &WinApp) -> bool {
    if app.appx_name.is_empty() {
        return false;
    }
    let prefix = format!("{}_", app.appx_name);
    let winapps = drive_c().join("Program Files/WindowsApps");
    let Ok(rd) = std::fs::read_dir(&winapps) else { return false };
    rd.flatten().any(|e| {
        let p = e.path();
        if !p.is_dir() {
            return false;
        }
        let Some(name) = p.file_name().and_then(|n| n.to_str()) else { return false };
        if !name.starts_with(&prefix) {
            return false;
        }
        if app.check_exe.is_empty() {
            p.join(".favor-package.ini").is_file()
        } else {
            p.join(&app.check_exe).is_file()
        }
    })
}

pub fn installed_ids(apps: &[WinApp]) -> HashSet<String> {
    apps.iter().filter(|a| is_installed(a)).map(|a| a.id.clone()).collect()
}

pub fn search<'a>(apps: &'a [WinApp], query: &str) -> Vec<&'a WinApp> {
    let q = query.trim().to_lowercase();
    if q.is_empty() {
        return Vec::new();
    }
    apps.iter()
        .filter(|a| {
            a.name.to_lowercase().contains(&q)
                || a.summary.to_lowercase().contains(&q)
                || a.developer.to_lowercase().contains(&q)
                || a.id.to_lowercase().contains(&q)
        })
        .collect()
}

struct TempDir(PathBuf);
impl Drop for TempDir {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

fn verify_sha256(path: &Path, expected: &str) -> Result<(), String> {
    // Every package carries its checksum; one without it is not installed.
    if expected.len() != 64 || !expected.bytes().all(|b| b.is_ascii_hexdigit()) {
        return Err("SHA-256 missing in the catalog".into());
    }
    let out = Command::new("sha256sum")
        .arg(path)
        .stderr(Stdio::null())
        .output()
        .map_err(|e| format!("sha256sum: {e}"))?;
    if !out.status.success() {
        return Err("SHA-256 check failed".into());
    }
    let actual = String::from_utf8_lossy(&out.stdout)
        .split_whitespace()
        .next()
        .unwrap_or_default()
        .to_ascii_lowercase();
    if actual != expected.to_ascii_lowercase() {
        return Err(format!("Checksum mismatch for {}", path.file_name().unwrap_or_default().to_string_lossy()));
    }
    Ok(())
}

fn find_wine_bin() -> &'static str {
    [
        "/opt/favoros/runtime/bin/wine",
        "/opt/favoros/wine/bin/wine",
        "/opt/wine-stable/bin/wine",
    ]
    .into_iter()
    .find(|p| Path::new(p).is_file())
    .unwrap_or("wine")
}

pub fn chown_if_root(path: &Path) {
    // SAFETY: getuid has no preconditions.
    if unsafe { libc::getuid() } != 0 {
        return;
    }
    if let Some((_, uid, gid, _)) = favor_config::session_account() {
        let _ = std::os::unix::fs::chown(path, Some(uid), Some(gid));
    }
}

fn write_desktop_entry(app: &WinApp) {
    if app.desktop_id.is_empty() || app.launch_cmd.is_empty() {
        return;
    }
    let Some(home) = std::env::var_os("HOME").map(PathBuf::from) else { return };
    let icons_dir = home.join(".local/share/icons/favorwin");
    let apps_dir = home.join(".local/share/applications");
    let _ = favor_config::create_user_dir(&icons_dir);
    let _ = favor_config::create_user_dir(&apps_dir);

    let icon_dst = icons_dir.join(format!("{}.png", app.desktop_id));
    let icon_src = cached_icon_path(app);
    let icon_line = if icon_src.is_file() && std::fs::copy(&icon_src, &icon_dst).is_ok() {
        chown_if_root(&icon_dst);
        icon_dst.display().to_string()
    } else {
        "applications-games".to_string()
    };

    let exec_line = app.launch_cmd.join(" ");
    let mut desktop = format!(
        "[Desktop Entry]\n\
         Type=Application\n\
         Name={}\n\
         Comment={}\n\
         Exec={}\n\
         Icon={}\n\
         Categories=Game;Windows;\n",
        one_line(&app.name),
        one_line(&app.summary),
        one_line(&exec_line),
        one_line(&icon_line)
    );
    if !app.wm_class.is_empty() {
        desktop.push_str(&format!("StartupWMClass={}\n", one_line(&app.wm_class)));
    }
    let desktop_path = apps_dir.join(format!("{}.desktop", app.desktop_id));
    if std::fs::write(&desktop_path, desktop).is_ok() {
        chown_if_root(&desktop_path);
    }
}

fn remove_desktop_entry(app: &WinApp) {
    if app.desktop_id.is_empty() {
        return;
    }
    if let Some(home) = std::env::var_os("HOME").map(PathBuf::from) {
        let _ = std::fs::remove_file(home.join(".local/share/applications").join(format!("{}.desktop", app.desktop_id)));
    }
}

/// Where packages are downloaded: inside drive C when there is one. Windows sees a file
/// outside it under a `\\?\unix\…` name, and the Edge WebView2 installer cannot read its own
/// settings from such a path (it stops at once with 0x80040c01).
fn download_root(drive_c: &Path) -> PathBuf {
    let inside = drive_c.join("windows/temp");
    if inside.is_dir() {
        inside
    } else {
        std::env::temp_dir()
    }
}

pub fn install(app: &WinApp, mut report: impl FnMut(Event)) {
    let dc = drive_c();
    let skip_webview = webview2_installed(&dc);
    let active: Vec<&WinPkg> = app
        .packages
        .iter()
        .filter(|p| !(p.kind == "webview2" && skip_webview))
        .collect();
    if active.is_empty() {
        write_desktop_entry(app);
        report(Event::Done);
        return;
    }

    let tmp_root = TempDir(download_root(&dc).join(format!("favor-winapp-{}", std::process::id())));
    if let Err(e) = std::fs::create_dir_all(&tmp_root.0) {
        report(Event::Failed(format!("mkdir: {e}")));
        return;
    }
    {
        use std::os::unix::fs::PermissionsExt;
        let _ = std::fs::set_permissions(&tmp_root.0, std::fs::Permissions::from_mode(0o755));
    }

    let base = server_base_url();
    let total_steps = active.len();
    let total_dl_bytes: u64 = active.iter().map(|p| p.size.max(1)).sum();
    let mut done_dl_bytes: u64 = 0;

    for (idx, pkg) in active.iter().enumerate() {
        let step = idx + 1;
        let dst = tmp_root.0.join(&pkg.filename);
        let url = full_url(&base, &pkg.url);

        report(Event::Progress(
            (done_dl_bytes as f32 / total_dl_bytes as f32) * 0.75,
            format!("{step}/{total_steps} · {}", pkg.filename),
        ));

        let mut child = match Command::new("curl")
            .args(["-fSL", "-H", STORE_HEADER, "--max-time", "900", "-o"])
            .arg(&dst)
            .arg(&url)
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::piped())
            .spawn()
        {
            Ok(c) => c,
            Err(e) => return report(Event::Failed(format!("curl: {e}"))),
        };

        let running = Arc::new(AtomicBool::new(true));
        loop {
            match child.try_wait() {
                Ok(Some(status)) => {
                    running.store(false, Ordering::Relaxed);
                    if !status.success() {
                        return report(Event::Failed(format!("Download failed: {}", pkg.filename)));
                    }
                    break;
                }
                Ok(None) => {
                    let cur = std::fs::metadata(&dst).map(|m| m.len()).unwrap_or(0);
                    let dl_so_far = done_dl_bytes + cur.min(pkg.size);
                    let pct = (dl_so_far as f32 / total_dl_bytes as f32).clamp(0.0, 1.0) * 0.75;
                    let mb_cur = cur as f64 / (1024.0 * 1024.0);
                    let mb_tot = pkg.size as f64 / (1024.0 * 1024.0);
                    let label = if pkg.size > 0 {
                        format!("{step}/{total_steps} · {:.0}/{:.0} MB", mb_cur, mb_tot)
                    } else {
                        format!("{step}/{total_steps} · {}", pkg.filename)
                    };
                    report(Event::Progress(pct, label));
                    std::thread::sleep(std::time::Duration::from_millis(250));
                }
                Err(e) => return report(Event::Failed(format!("curl wait: {e}"))),
            }
        }
        done_dl_bytes += pkg.size.max(1);

        if let Err(e) = verify_sha256(&dst, &pkg.sha256) {
            return report(Event::Failed(e));
        }

        let inst_pct = 0.75 + (step as f32 / total_steps as f32) * 0.22;
        report(Event::Progress(inst_pct, format!("{step}/{total_steps} · {}", pkg.filename)));

        if pkg.kind == "webview2" {
            let as_user = unsafe { libc::getuid() } == 0
                && Path::new("/usr/bin/favor-box").exists()
                && favor_config::session_account().is_some();
            let mut cmd = if as_user {
                let mut c = Command::new("/usr/bin/favor-box");
                c.args(["as-user", "--", find_wine_bin()]);
                c
            } else {
                Command::new(find_wine_bin())
            };
            let status = cmd
                .arg(&dst)
                .args(["/silent", "/install"])
                .env("WINEPREFIX", wine_prefix())
                .env("WINEDEBUG", "-all")
                .stdin(Stdio::null())
                .stdout(Stdio::null())
                .stderr(Stdio::null())
                .status();
            if !status.is_ok_and(|s| s.success()) && !webview2_installed(&dc) {
                return report(Event::Failed("Edge WebView2 installation failed".into()));
            }
        } else {
            let out = Command::new("favor-win")
                .arg("install-appx")
                .arg(&dst)
                .stdin(Stdio::null())
                .stdout(Stdio::null())
                .stderr(Stdio::piped())
                .output();
            match out {
                Ok(o) if o.status.success() => {}
                Ok(o) => {
                    let msg = String::from_utf8_lossy(&o.stderr).trim().to_string();
                    return report(Event::Failed(if msg.is_empty() {
                        format!("install-appx failed for {}", pkg.filename)
                    } else {
                        msg
                    }));
                }
                Err(e) => return report(Event::Failed(format!("favor-win: {e}"))),
            }
        }
        let _ = std::fs::remove_file(&dst);
    }

    let _ = fetch_icon(app);
    write_desktop_entry(app);
    report(Event::Progress(1.0, app.name.clone()));
    report(Event::Done);
}

pub fn remove(app: &WinApp, mut report: impl FnMut(Event)) {
    report(Event::Progress(-1.0, app.name.clone()));
    if !app.appx_name.is_empty() {
        let out = Command::new("favor-win")
            .args(["remove-appx", &app.appx_name])
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::piped())
            .output();
        if let Ok(o) = out {
            if !o.status.success() {
                let msg = String::from_utf8_lossy(&o.stderr).trim().to_string();
                if !msg.is_empty() {
                    return report(Event::Failed(msg));
                }
            }
        }
    }
    remove_desktop_entry(app);
    report(Event::Done);
}

pub fn launch(app: &WinApp) -> Result<(), String> {
    // As the desktop user, unless it is one of FavorOS's own programs (favor-win switches itself).
    let argv = favor_fileops::apps::as_user_argv(&app.launch_cmd);
    let Some((prog, args)) = argv.split_first() else {
        return Err("No launch command configured".into());
    };
    Command::new(prog)
        .args(args)
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn()
        .map(|_| ())
        .map_err(|e| format!("{prog}: {e}"))
}

/// Fallback tile when a Windows app icon has not been downloaded yet.
pub const WIN_ICON_SVG: &[u8] = br##"<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 128 128">
<defs><linearGradient id="g" x1="0" y1="0" x2="1" y2="1"><stop offset="0" stop-color="#107C10"/><stop offset="1" stop-color="#22C55E"/></linearGradient></defs>
<rect x="6" y="6" width="116" height="116" rx="28" fill="url(#g)"/>
<g fill="#fff" opacity="0.95"><rect x="34" y="34" width="26" height="26" rx="4"/><rect x="68" y="34" width="26" height="26" rx="4"/><rect x="34" y="68" width="26" height="26" rx="4"/><rect x="68" y="68" width="26" height="26" rx="4"/></g>
</svg>"##;

#[cfg(test)]
mod tests {
    #[test]
    fn packages_are_downloaded_inside_drive_c() {
        let d = std::env::temp_dir().join(format!("favor-store-dl-{}", std::process::id()));
        assert_eq!(super::download_root(&d), std::env::temp_dir());
        std::fs::create_dir_all(d.join("windows/temp")).unwrap();
        assert_eq!(super::download_root(&d), d.join("windows/temp"));
        let _ = std::fs::remove_dir_all(&d);
    }

    #[test]
    fn catalog_names_stay_in_their_folder() {
        assert_eq!(safe_filename("../../etc/cron.d/x").as_deref(), Some("x"));
        assert_eq!(safe_filename("..").as_deref(), None);
        assert_eq!(safe_filename("a;b").as_deref(), None);
        assert_eq!(safe_filename("XboxAppPackage_2701.1001.36.0_x64.msix").as_deref(), Some("XboxAppPackage_2701.1001.36.0_x64.msix"));
        assert_eq!(one_line("A\nExec=evil"), "AExec=evil");
        let v: Value = serde_json::json!({"apps": [{"id": "win:x", "name": "X", "desktop_id": "../../x",
            "packages": [{"url": "http://evil/x.exe"}, {"url": "/store/a.msix", "filename": "../a.msix"}]}]});
        let apps = parse_catalog(&v, "en");
        assert_eq!(apps[0].desktop_id, "x");
        assert_eq!(apps[0].packages.len(), 1);
        assert_eq!(apps[0].packages[0].filename, "a.msix");
    }

    use super::*;

    #[test]
    fn parses_windows_catalog() {
        let raw: Value = serde_json::from_str(
            r#"{
                "version": 1,
                "apps": [{
                    "id": "win:xbox",
                    "name": "Xbox",
                    "summary": { "ru": "Игры Game Pass", "en": "Game Pass" },
                    "description": { "ru": "Описание", "en": "Desc" },
                    "developer": "Microsoft Corporation",
                    "version": "2701.1001.36.0",
                    "license": "Proprietary",
                    "size": "594 MB",
                    "verified": true,
                    "appx_name": "Microsoft.GamingApp",
                    "check_exe": "XboxPcAppCE.exe",
                    "desktop_id": "favor-win-xbox",
                    "launch_cmd": ["favor-win", "launch-xbox"],
                    "icon_url": "/store/windows/xbox/icon.png",
                    "packages": [
                        { "url": "/store/windows/xbox/a.msix", "kind": "appx", "size": 1024, "sha256": "abc" }
                    ]
                }]
            }"#,
        )
        .unwrap();
        let apps = parse_catalog(&raw, "ru");
        assert_eq!(apps.len(), 1);
        assert_eq!(apps[0].id, "win:xbox");
        assert_eq!(apps[0].summary, "Игры Game Pass");
        assert_eq!(apps[0].packages.len(), 1);
        assert!(is_win(&apps[0].id));
        assert!(!is_win("org.mozilla.firefox"));
        assert_eq!(search(&apps, "xbox").len(), 1);
        assert_eq!(search(&apps, "pass").len(), 1);
    }
}
