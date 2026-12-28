//! «Users» page: the current account (name, picture, password, sign-in options).
//! The installer's account lives in `<root>/system/favor-install.toml` (login/home, display name,
//! host name, password hashes) and added accounts live in `<root>/system/users.toml`. Both are
//! applied to `/etc/passwd`, `/etc/group` and `/etc/shadow` immediately and at every boot.

use crate::SettingsWindow;
use favor_config::users;
use favor_install::auth;
use slint::{ComponentHandle, Image, ModelRc, Rgba8Pixel, SharedPixelBuffer, SharedString, VecModel};
use std::cell::RefCell;
use std::fs;
use std::path::{Path, PathBuf};
use std::rc::Rc;

/// Minutes offered on the page (last = never).
pub const MINUTES: [u32; 5] = [1, 5, 10, 30, 0];

fn install_toml(root: &Path) -> PathBuf {
    root.join("system").join("favor-install.toml")
}

/// Reads `key = "value"` from the installer file.
pub fn read_key(content: &str, key: &str) -> Option<String> {
    content.lines().find_map(|l| {
        let rest = l.trim().strip_prefix(key)?.trim_start().strip_prefix('=')?;
        Some(rest.trim().trim_matches('"').to_string())
    })
}

/// Sets (or appends) `key = "value"` keeping every other line untouched.
pub fn set_key(content: &str, key: &str, value: &str) -> String {
    let line = format!("{key} = \"{}\"", value.replace('\\', "\\\\").replace('"', "\\\""));
    let mut found = false;
    let mut out: Vec<String> = content
        .lines()
        .map(|l| {
            let t = l.trim_start();
            if t.strip_prefix(key).is_some_and(|r| r.trim_start().starts_with('=')) {
                found = true;
                line.clone()
            } else {
                l.to_string()
            }
        })
        .collect();
    if !found {
        out.push(line);
    }
    let mut s = out.join("\n");
    s.push('\n');
    s
}

/// Replaces the password field of `names` in shadow text; adds missing entries.
pub fn update_shadow(shadow: &str, names: &[String], hash: &str) -> String {
    let mut seen = Vec::new();
    let mut out: Vec<String> = shadow
        .lines()
        .map(|l| {
            let mut parts: Vec<&str> = l.split(':').collect();
            if parts.len() > 1 && names.iter().any(|n| n == parts[0]) {
                seen.push(parts[0].to_string());
                parts[1] = hash;
            }
            parts.join(":")
        })
        .collect();
    for n in names {
        if !seen.contains(n) {
            out.push(format!("{n}:{hash}:19000:0:99999:7:::"));
        }
    }
    format!("{}\n", out.join("\n"))
}

/// Result codes understood by the page (see `password-status`).
#[derive(Debug, PartialEq, Eq)]
pub enum PasswordChange {
    Changed,
    Removed,
    WrongOld,
    TooShort,
    Mismatch,
}

/// Validates a password change against the stored hash.
pub fn check_change(stored: &str, old: &str, new: &str, repeat: &str) -> Result<PasswordChange, PasswordChange> {
    if !stored.trim().is_empty() && !auth::verify_password(old, stored) {
        return Err(PasswordChange::WrongOld);
    }
    if new != repeat {
        return Err(PasswordChange::Mismatch);
    }
    if new.is_empty() {
        return Ok(PasswordChange::Removed);
    }
    if new.chars().count() < 4 {
        return Err(PasswordChange::TooShort);
    }
    Ok(PasswordChange::Changed)
}

fn status_code(p: &PasswordChange) -> i32 {
    match p {
        PasswordChange::Changed => 1,
        PasswordChange::WrongOld => 2,
        PasswordChange::TooShort => 3,
        PasswordChange::Mismatch => 4,
        PasswordChange::Removed => 5,
    }
}

/// The stored lock-screen hash of the session's person.
pub fn session_hash(root: &Path) -> String {
    match users::session_extra(root) {
        Some(a) => a.password_hash,
        None => read_key(&fs::read_to_string(install_toml(root)).unwrap_or_default(), "password_hash").unwrap_or_default(),
    }
}

fn apply_password(root: &Path, new: &str) -> Result<bool, String> {
    if new.is_empty() {
        // Without a password nothing is asked for, and a later one starts without an old code.
        let _ = favor_bio::code::forget(root, &current_identity(root, &favor_config::Settings::load(root)).0);
    }
    // A person added in Settings → Users: their own entry, written into /etc right away.
    if let Some(me) = users::session_extra(root) {
        let mut list = users::load(root);
        if let Some(a) = list.iter_mut().find(|a| a.login == me.login) {
            a.password_hash = if new.is_empty() { String::new() } else { auth::hash_password(new) };
            a.linux_hash = if new.is_empty() { String::new() } else { auth::linux_crypt(new).unwrap_or_default() };
        }
        users::save(root, &list).map_err(|e| e.to_string())?;
        favor_sysroot::accounts::apply_extra(root);
        return Ok(!new.is_empty());
    }
    let path = install_toml(root);
    let content = fs::read_to_string(&path).unwrap_or_default();
    let (hash, crypt) = if new.is_empty() {
        (String::new(), String::new())
    } else {
        (auth::hash_password(new), auth::linux_crypt(new).unwrap_or_default())
    };
    let content = set_key(&content, "password_hash", &hash);
    let content = set_key(&content, "linux_password_hash", &crypt);
    if let Some(dir) = path.parent() {
        fs::create_dir_all(dir).map_err(|e| e.to_string())?;
    }
    favor_sys::private_file::write(&path, content.as_bytes()).map_err(|e| e.to_string())?;
    // Running system: root, "user" and the login alias get the same hash ("*" = no password
    // sign-in; SSH keys keep working).
    if Path::new("/etc/shadow").exists() {
        let user = read_key(&fs::read_to_string(&path).unwrap_or_default(), "user").unwrap_or_default();
        let mut names = vec!["root".to_string(), "user".to_string()];
        names.extend(favor_login_name(&user));
        let shadow = fs::read_to_string("/etc/shadow").unwrap_or_default();
        let linux = if crypt.is_empty() { "*" } else { crypt.as_str() };
        fs::write("/etc/shadow", update_shadow(&shadow, &names, linux)).map_err(|e| e.to_string())?;
    }
    Ok(!hash.is_empty())
}

/// Same rule as `favor_sysroot::accounts::login_name`.
fn favor_login_name(user_name: &str) -> Option<String> {
    let n: String = user_name.trim().to_lowercase();
    let ok = !n.is_empty()
        && n.len() <= 32
        && n.chars().next().is_some_and(|c| c.is_ascii_lowercase() || c == '_')
        && n.chars().all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || c == '_' || c == '-');
    (ok && !matches!(n.as_str(), "root" | "user" | "messagebus")).then_some(n)
}

/// Size of a stored account picture (`users/<login>/avatar.png`, read by Settings and lock screen).
const AVATAR_PX: u32 = 256;

/// Returns `(login, is_extra, is_admin, display_name)` for the currently signed-in account.
pub fn current_identity(root: &Path, s: &favor_config::Settings) -> (String, bool, bool, String) {
    if let Some(me) = users::session_extra(root) {
        let name = if !s.session.user_name.trim().is_empty() && s.session.user_name.trim() != "User" {
            s.session.user_name.trim().to_string()
        } else if !me.name.trim().is_empty() {
            me.name.trim().to_string()
        } else {
            me.login.clone()
        };
        return (me.login, true, me.admin, name);
    }
    let content = fs::read_to_string(install_toml(root)).unwrap_or_default();
    let login = users::primary_login(root);
    let name = read_key(&content, "display_name")
        .filter(|u| !u.trim().is_empty())
        .or_else(|| {
            let n = s.session.user_name.trim();
            (!n.is_empty() && n != "User").then(|| n.to_string())
        })
        .or_else(|| read_key(&content, "user").filter(|u| !u.trim().is_empty()))
        .unwrap_or_else(|| {
            let n = s.session.user_name.trim();
            if n.is_empty() { "User".into() } else { n.to_string() }
        });
    (login, false, true, name)
}

/// Home directory of the currently signed-in user (for Pictures folder and `~/.face`).
fn current_home_dir(root: &Path, login: &str, display_name: &str) -> Option<PathBuf> {
    let passwd = fs::read_to_string("/etc/passwd").unwrap_or_default();
    if let Some(entry) = users::parse_passwd(&passwd).into_iter().find(|e| e.login == login) {
        let p = PathBuf::from(&entry.home);
        if p.is_dir() {
            return Some(p);
        }
    }
    if let Some(me) = users::session_extra(root) {
        let dir = if !me.home_dir.trim().is_empty() { me.home_dir } else { me.name };
        let safe = users::safe_path_component(&dir);
        if !safe.is_empty() {
            let p = root.join("drive_c/Users").join(safe);
            if p.is_dir() {
                return Some(p);
            }
        }
    } else {
        let content = fs::read_to_string(install_toml(root)).unwrap_or_default();
        if let Some(u) = read_key(&content, "user").map(|s| users::safe_path_component(&s)).filter(|s| !s.is_empty()) {
            let p = root.join("drive_c/Users").join(u);
            if p.is_dir() {
                return Some(p);
            }
        }
    }
    let safe = users::safe_path_component(display_name);
    if !safe.is_empty() {
        let p = root.join("drive_c/Users").join(safe);
        if p.is_dir() {
            return Some(p);
        }
    }
    None
}

/// Built-in pictures (`/usr/share/favoros/avatars`, or the repo's `assets/avatars` in
/// development) followed by up to 16 photos from the user's Pictures folder.
pub fn avatar_sources(root: &Path, user: &str) -> Vec<PathBuf> {
    let mut v = crate::pictures::list(&[
        PathBuf::from("/usr/share/favoros/avatars"),
        PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../../assets/avatars"),
    ]);
    let pics = root.join("drive_c/Users").join(user).join("Pictures");
    v.extend(crate::pictures::list(&[pics]).into_iter().take(16));
    v
}

fn avatar_sources_for_home(root: &Path, home: Option<&Path>, fallback_user: &str) -> Vec<PathBuf> {
    let mut v = crate::pictures::list(&[
        PathBuf::from("/usr/share/favoros/avatars"),
        PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../../assets/avatars"),
    ]);
    let pics = home
        .map(|h| h.join("Pictures"))
        .unwrap_or_else(|| root.join("drive_c/Users").join(fallback_user).join("Pictures"));
    v.extend(crate::pictures::list(&[pics]).into_iter().take(16));
    v
}

/// Centre-crops a picture to a square and scales it to `AVATAR_PX`.
pub fn square_avatar(src: &Path) -> Option<image::RgbaImage> {
    square_avatar_px(src, AVATAR_PX)
}

/// Centre-crops a picture to a square and scales it to `px × px`.
pub fn square_avatar_px(src: &Path, px: u32) -> Option<image::RgbaImage> {
    let img = image::open(src).ok()?;
    let (w, h) = (img.width(), img.height());
    let side = w.min(h);
    if side == 0 {
        return None;
    }
    let sq = img.crop_imm((w - side) / 2, (h - side) / 2, side, side);
    Some(sq.resize_exact(px, px, image::imageops::FilterType::Lanczos3).to_rgba8())
}

/// Loads a user's avatar file as a square Slint `Image` (for rows and dialogs).
pub fn load_avatar_image(path: &Path, px: u32) -> Option<Image> {
    let img = square_avatar_px(path, px)?;
    Some(to_slint(&img))
}

fn to_slint(img: &image::RgbaImage) -> Image {
    Image::from_rgba8(SharedPixelBuffer::<Rgba8Pixel>::clone_from_slice(img.as_raw(), img.width(), img.height()))
}

fn small(img: &image::RgbaImage) -> image::RgbaImage {
    image::imageops::resize(img, 112, 112, image::imageops::FilterType::Triangle)
}

/// Index of the source whose picture equals the stored avatar (−1: none / −2: own photo).
fn current_index(stored: Option<&image::RgbaImage>, thumbs: &[image::RgbaImage]) -> i32 {
    let Some(stored) = stored else { return -1 };
    let s = small(stored);
    thumbs.iter().position(|t| t.as_raw() == s.as_raw()).map(|i| i as i32).unwrap_or(-2)
}

fn current_avatar_file(root: &Path, login: &str, is_extra: bool, display_name: &str, home: Option<&Path>) -> Option<PathBuf> {
    if is_extra {
        let acct_av = users::session_extra(root).map(|a| a.avatar).unwrap_or_default();
        users::resolve_avatar_path(
            root,
            Some(login),
            display_name,
            (!acct_av.is_empty()).then_some(acct_av.as_str()),
            home,
        )
    } else {
        users::resolve_avatar_path(root, None, display_name, None, home)
    }
}

fn load_avatars(ui: &SettingsWindow, root: &Path, login: &str, is_extra: bool, user: &str) {
    let home = current_home_dir(root, login, user);
    let stored = current_avatar_file(root, login, is_extra, user, home.as_deref())
        .and_then(|p| image::open(p).ok())
        .map(|i| i.to_rgba8());
    ui.set_avatar(stored.as_ref().map(to_slint).unwrap_or_default());
    let (root, user) = (root.to_path_buf(), user.to_string());
    let read = move || {
        let sources = avatar_sources_for_home(&root, home.as_deref(), &user);
        let thumbs: Vec<image::RgbaImage> = sources.iter().filter_map(|p| square_avatar(p).map(|i| small(&i))).collect();
        (current_index(stored.as_ref(), &thumbs), thumbs)
    };
    let show = |ui: &SettingsWindow, (chosen, thumbs): (i32, Vec<image::RgbaImage>)| {
        ui.set_avatar_index(chosen);
        ui.set_avatars(ModelRc::new(VecModel::from(thumbs.iter().map(to_slint).collect::<Vec<_>>())));
    };
    if crate::shots::DRAWING.load(std::sync::atomic::Ordering::Relaxed) {
        return show(ui, read());
    }
    // The pictures to choose from are not for the first moment of the window.
    let weak = ui.as_weak();
    std::thread::spawn(move || {
        let read = read();
        let _ = weak.upgrade_in_event_loop(move |ui| show(&ui, read));
    });
}

/// Saves a still avatar image for the current session user under `users/<login>/avatar.png`
/// (and also updates the legacy `system/avatar.png` for the primary account).
pub fn save_still_avatar_for_current(
    root: &Path,
    settings: &mut favor_config::Settings,
    img: &image::RgbaImage,
) -> Result<(), String> {
    settings.session.live_avatar = -1;
    if let Some(me) = users::session_extra(root) {
        let path = users::user_avatar_path(root, &me.login);
        if let Some(parent) = path.parent() {
            fs::create_dir_all(parent).map_err(|e| e.to_string())?;
        }
        img.save(&path).map_err(|e| e.to_string())?;
        let mut list = users::load(root);
        if let Some(a) = list.iter_mut().find(|a| a.login == me.login) {
            a.avatar = format!("users/{}/avatar.png", users::safe_path_component(&me.login));
            a.live_avatar = -1;
        }
        users::save(root, &list).map_err(|e| e.to_string())?;
    } else {
        let login = users::primary_login(root);
        let path = users::user_avatar_path(root, &login);
        if let Some(parent) = path.parent() {
            fs::create_dir_all(parent).map_err(|e| e.to_string())?;
        }
        img.save(&path).map_err(|e| e.to_string())?;
        let legacy = users::legacy_avatar_path(root);
        if let Some(parent) = legacy.parent() {
            let _ = fs::create_dir_all(parent);
        }
        let _ = img.save(&legacy);
        let (_, _, _, name) = current_identity(root, settings);
        users::stash_primary(root, &name, -1);
    }
    settings.save(root).map_err(|e| e.to_string())?;
    Ok(())
}

/// Removes the still avatar of the current session user.
pub fn remove_still_avatar_for_current(
    root: &Path,
    settings: &mut favor_config::Settings,
) -> Result<(), String> {
    settings.session.live_avatar = -1;
    if let Some(me) = users::session_extra(root) {
        let _ = fs::remove_file(users::user_avatar_path(root, &me.login));
        if !me.avatar.trim().is_empty() {
            let p = Path::new(&me.avatar);
            let full = if p.is_absolute() { p.to_path_buf() } else { root.join(p) };
            let _ = fs::remove_file(full);
        }
        let mut list = users::load(root);
        if let Some(a) = list.iter_mut().find(|a| a.login == me.login) {
            a.avatar.clear();
            a.live_avatar = -1;
        }
        users::save(root, &list).map_err(|e| e.to_string())?;
    } else {
        let login = users::primary_login(root);
        let _ = fs::remove_file(users::user_avatar_path(root, &login));
        let _ = fs::remove_file(users::legacy_avatar_path(root));
        let (_, _, _, name) = current_identity(root, settings);
        users::stash_primary(root, &name, -1);
    }
    settings.save(root).map_err(|e| e.to_string())?;
    Ok(())
}

/// Persists the current session user's `live_avatar` choice to `users.toml` as well as `favor.toml`
/// so other users' lists and the lock screen always stay in sync.
pub fn sync_live_avatar(root: &Path, s: &favor_config::Settings) {
    if let Some(me) = users::session_extra(root) {
        let mut list = users::load(root);
        if let Some(a) = list.iter_mut().find(|a| a.login == me.login) {
            if a.live_avatar != s.session.live_avatar {
                a.live_avatar = s.session.live_avatar;
                let _ = users::save(root, &list);
            }
        }
    } else {
        let (_, _, _, name) = current_identity(root, s);
        if !name.trim().is_empty() {
            users::stash_primary(root, name.trim(), s.session.live_avatar);
        }
    }
}

/// Saves the current user's display name (GECOS + `favor.toml` + `users.toml`/`favor-install.toml`)
/// and optional computer hostname without changing the Linux login or home directory.
pub fn save_account_names(
    root: &Path,
    etc_passwd: Option<&Path>,
    settings: &mut favor_config::Settings,
    new_name: &str,
    new_host: &str,
) -> Result<(), String> {
    let pick = favor_config::i18n::pick;
    let name = new_name.trim();
    if name.is_empty() {
        return Err(pick("Введите имя.", "Enter a name.", "Введіть ім'я.").into());
    }
    let host: String = new_host
        .trim()
        .chars()
        .filter(|c| c.is_ascii_alphanumeric() || *c == '-')
        .take(63)
        .collect();

    let path = install_toml(root);
    let mut install_content = fs::read_to_string(&path).unwrap_or_default();
    let mut write_install = false;
    if !host.is_empty() {
        install_content = set_key(&install_content, "hostname", &host);
        write_install = true;
        if etc_passwd == Some(Path::new("/etc/passwd")) {
            let _ = fs::write("/proc/sys/kernel/hostname", &host);
        }
    }

    if let Some(me) = users::session_extra(root) {
        let mut list = users::load(root);
        if let Some(a) = list.iter_mut().find(|a| a.login == me.login) {
            // Keep the existing home directory name before changing the display name.
            if a.home_dir.trim().is_empty() {
                let dir = users::safe_path_component(&a.name);
                a.home_dir = if dir.is_empty() { a.login.clone() } else { dir };
            }
            a.name = name.to_string();
            a.live_avatar = settings.session.live_avatar;
        }
        users::save(root, &list).map_err(|e| e.to_string())?;
        if let Some(pw_path) = etc_passwd {
            if let Ok(pw) = fs::read_to_string(pw_path) {
                let updated = users::rewrite_passwd_gecos(&pw, &me.login, name);
                if updated != pw {
                    let _ = fs::write(pw_path, updated);
                }
            }
        }
    } else {
        // Keep `user = ...` intact (Linux login & home dir) and persist display name separately.
        install_content = set_key(&install_content, "display_name", name);
        write_install = true;
        users::stash_primary(root, name, settings.session.live_avatar);
        if let Some(pw_path) = etc_passwd {
            if let Ok(pw) = fs::read_to_string(pw_path) {
                let updated = users::rewrite_passwd_gecos_by_uid(&pw, favor_config::SESSION_UID, name);
                if updated != pw {
                    let _ = fs::write(pw_path, updated);
                }
            }
        }
    }

    if write_install {
        if let Some(dir) = path.parent() {
            fs::create_dir_all(dir).map_err(|e| e.to_string())?;
        }
        favor_sys::private_file::write(&path, install_content.as_bytes()).map_err(|e| e.to_string())?;
    }

    settings.session.user_name = name.to_string();
    settings.save(root).map_err(|e| e.to_string())?;
    Ok(())
}

fn name_hint_text(lang: &str, login: &str) -> String {
    if login.is_empty() {
        return favor_config::i18n::pick_in(
            lang,
            "Меняется только отображаемое имя; системный логин и домашняя папка остаются прежними.",
            "Only the display name changes; your system login and home folder stay unchanged.",
            "Змінюється лише відображуване ім'я; системний логін і домашня тека залишаються без змін.",
        )
        .to_string();
    }
    let tpl = favor_config::i18n::pick_in(
        lang,
        "Меняется только отображаемое имя — логин @{login} и домашняя папка остаются прежними.",
        "Only the display name changes — login @{login} and home folder stay unchanged.",
        "Змінюється лише відображуване ім'я — логін @{login} і домашня тека залишаються без змін.",
    );
    tpl.replace("{login}", login)
}

pub fn relabel(ui: &SettingsWindow, lang: &str) {
    let login = ui.get_user_login().to_string();
    ui.set_user_name_hint(name_hint_text(lang, &login).into());
}

fn minutes_index(m: u32) -> i32 {
    MINUTES.iter().position(|x| *x == m).unwrap_or(1) as i32
}

pub fn load(ui: &SettingsWindow, root: &Path, s: &favor_config::Settings) {
    let content = fs::read_to_string(install_toml(root)).unwrap_or_default();
    let (login, is_extra, is_admin, user) = current_identity(root, s);
    ui.set_user_name(user.clone().into());
    ui.set_user_login(login.clone().into());
    ui.set_user_is_admin(is_admin);
    ui.set_user_name_hint(name_hint_text(&s.locale.language, &login).into());
    ui.set_user_name_status(SharedString::new());
    ui.set_user_name_status_ok(true);
    let host = read_key(&content, "hostname")
        .filter(|h| !h.is_empty())
        .or_else(|| fs::read_to_string("/proc/sys/kernel/hostname").ok().map(|h| h.trim().to_string()))
        .unwrap_or_default();
    ui.set_hostname(host.into());
    ui.set_has_password(!session_hash(root).is_empty());
    ui.set_auto_login(s.session.auto_login);
    ui.set_lock_after(minutes_index(s.session.lock_after_min));
    load_avatars(ui, root, &login, is_extra, &user);
}

pub fn store(ui: &SettingsWindow, s: &mut favor_config::Settings) {
    s.session.auto_login = ui.get_auto_login();
    s.session.lock_after_min = MINUTES[ui.get_lock_after().clamp(0, 4) as usize];
}

pub fn wire(ui: &SettingsWindow, root: &Path, settings: Rc<RefCell<favor_config::Settings>>) {
    {
        let weak = ui.as_weak();
        let r = root.to_path_buf();
        let st = settings.clone();
        ui.on_pick_avatar(move |i| {
            let Some(ui) = weak.upgrade() else { return };
            let login = ui.get_user_login().to_string();
            let user = ui.get_user_name().to_string();
            let home = current_home_dir(&r, &login, &user);
            let Some(src) = avatar_sources_for_home(&r, home.as_deref(), &user).into_iter().nth(i.max(0) as usize) else {
                return;
            };
            let Some(img) = square_avatar(&src) else { return };
            let mut s = st.borrow_mut();
            if save_still_avatar_for_current(&r, &mut s, &img).is_ok() {
                ui.set_avatar(to_slint(&img));
                ui.set_avatar_index(i);
                ui.set_live_avatar(-1);
            }
        });
    }
    {
        let weak = ui.as_weak();
        let r = root.to_path_buf();
        let st = settings.clone();
        ui.on_remove_avatar(move || {
            let Some(ui) = weak.upgrade() else { return };
            let mut s = st.borrow_mut();
            if remove_still_avatar_for_current(&r, &mut s).is_ok() {
                ui.set_avatar(Image::default());
                ui.set_avatar_index(-1);
                ui.set_live_avatar(-1);
            }
        });
    }

    {
        let weak = ui.as_weak();
        let r = root.to_path_buf();
        let st = settings.clone();
        ui.on_save_names(move || {
            let Some(ui) = weak.upgrade() else { return };
            let name = ui.get_user_name().trim().to_string();
            let raw_host = ui.get_hostname().to_string();
            let clean_host: String = raw_host
                .trim()
                .chars()
                .filter(|c| c.is_ascii_alphanumeric() || *c == '-')
                .take(63)
                .collect();
            ui.set_hostname(clean_host.as_str().into());

            let etc_pw = if Path::new("/etc/passwd").exists() {
                Some(Path::new("/etc/passwd"))
            } else {
                None
            };
            let res = {
                let mut s = st.borrow_mut();
                save_account_names(&r, etc_pw, &mut s, &name, &clean_host)
            };
            match res {
                Ok(()) => {
                    let lang = st.borrow().locale.language.clone();
                    ui.set_user_name(name.as_str().into());
                    ui.set_user_name_status_ok(true);
                    ui.set_user_name_status(
                        favor_config::i18n::pick_in(
                            &lang,
                            "Изменения сохранены.",
                            "Changes saved.",
                            "Зміни збережено.",
                        )
                        .into(),
                    );
                }
                Err(e) => {
                    ui.set_user_name_status_ok(false);
                    ui.set_user_name_status(e.into());
                }
            }
        });
    }

    {
        let weak = ui.as_weak();
        let r = root.to_path_buf();
        ui.on_change_password(move || {
            let Some(ui) = weak.upgrade() else { return };
            let stored = session_hash(&r);
            let (old, new, rep) = (ui.get_old_password(), ui.get_new_password(), ui.get_new_password2());
            match check_change(&stored, &old, &new, &rep) {
                Ok(kind) => match apply_password(&r, &new) {
                    Ok(has) => {
                        ui.set_password_status(status_code(&kind));
                        ui.set_has_password(has);
                        ui.set_old_password("".into());
                        ui.set_new_password("".into());
                        ui.set_new_password2("".into());
                    }
                    Err(e) => {
                        ui.set_password_status(6);
                        ui.set_password_detail(e.into());
                    }
                },
                Err(kind) => ui.set_password_status(status_code(&kind)),
            }
        });
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn keys_are_replaced_or_appended() {
        let src = "user = \"Alex\"\nhostname = \"pc\"\n# note\n";
        let s = set_key(src, "hostname", "FavorOS-PC");
        assert!(s.contains("hostname = \"FavorOS-PC\"") && s.contains("# note") && s.contains("user = \"Alex\""));
        let s = set_key(&s, "password_hash", "x");
        assert_eq!(read_key(&s, "password_hash").as_deref(), Some("x"));
        assert_eq!(read_key(&s, "user").as_deref(), Some("Alex"));
        // A key that is only a prefix of another key is not matched.
        let s = set_key("user_name = \"a\"\n", "user", "b");
        assert!(s.contains("user_name = \"a\"") && s.contains("user = \"b\""));
    }

    #[test]
    fn shadow_update() {
        let sh = "root:old:1:0:99999:7:::\nmessagebus:!:1::::::\n";
        let out = update_shadow(sh, &["root".into(), "alex".into()], "$6$new");
        assert!(out.contains("root:$6$new:1:0:99999:7:::"));
        assert!(out.contains("messagebus:!:1::::::"));
        assert!(out.contains("alex:$6$new:19000:0:99999:7:::"));
    }

    #[test]
    fn avatars_are_square_and_bundled() {
        let src = avatar_sources(Path::new("/nonexistent"), "nobody");
        assert!(src.len() >= 16, "built-in avatars missing: {src:?}");
        let img = square_avatar(&src[0]).unwrap();
        assert_eq!(img.dimensions(), (AVATAR_PX, AVATAR_PX));
        let thumbs = vec![small(&img)];
        assert_eq!(current_index(Some(&img), &thumbs), 0);
        assert_eq!(current_index(None, &thumbs), -1);
    }

    #[test]
    fn password_rules() {
        let stored = auth::hash_password_with_salt("1234", "00ff");
        assert_eq!(check_change(&stored, "bad", "abcd", "abcd"), Err(PasswordChange::WrongOld));
        assert_eq!(check_change(&stored, "1234", "abcd", "abce"), Err(PasswordChange::Mismatch));
        assert_eq!(check_change(&stored, "1234", "abc", "abc"), Err(PasswordChange::TooShort));
        assert_eq!(check_change(&stored, "1234", "abcd", "abcd"), Ok(PasswordChange::Changed));
        assert_eq!(check_change(&stored, "1234", "", ""), Ok(PasswordChange::Removed));
        assert_eq!(check_change("", "", "abcd", "abcd"), Ok(PasswordChange::Changed));
    }

    #[test]
    fn rename_persists_for_primary_and_extra_without_changing_login() {
        let d = tempfile::tempdir().unwrap();
        let root = d.path();
        fs::create_dir_all(root.join("system")).unwrap();
        fs::write(install_toml(root), "user = \"Alex\"\nhostname = \"PC\"\n").unwrap();
        let pw_file = root.join("passwd");
        fs::write(
            &pw_file,
            "root:x:0:0:root:/root:/usr/bin/bash\nalex:x:1000:1000:Alex:/home/Alex:/usr/bin/bash\nanna:x:1001:1001:Анна:/home/Анна:/usr/bin/bash\n",
        )
        .unwrap();

        // 1. Primary user rename updates favor.toml, favor-install.toml display_name, primary_stash, and GECOS,
        //    while keeping `user = "Alex"` and login `alex` untouched.
        let mut s = favor_config::Settings::default();
        s.session.user_name = "Alex".into();
        s.session.live_avatar = 3;
        save_account_names(root, Some(&pw_file), &mut s, "Александр", "FavorOS-PC").unwrap();

        assert_eq!(s.session.user_name, "Александр");
        assert_eq!(favor_config::Settings::load(root).session.user_name, "Александр");
        let inst = fs::read_to_string(install_toml(root)).unwrap();
        assert_eq!(read_key(&inst, "user").as_deref(), Some("Alex"));
        assert_eq!(read_key(&inst, "display_name").as_deref(), Some("Александр"));
        assert_eq!(users::primary_stash(root), Some(("Александр".into(), 3)));
        let pw = fs::read_to_string(&pw_file).unwrap();
        assert!(pw.contains("alex:x:1000:1000:Александр:/home/Alex:/usr/bin/bash"));

        // 2. Extra user rename updates favor.toml, users.toml name (preserving home_dir), and GECOS.
        users::save(
            root,
            &[users::Account {
                login: "anna".into(),
                name: "Анна".into(),
                uid: 1001,
                admin: true,
                live_avatar: 2,
                ..Default::default()
            }],
        )
        .unwrap();
        users::set_session_login(root, Some("anna")).unwrap();
        s.session.user_name = "Анна".into();
        s.session.live_avatar = 2;
        save_account_names(root, Some(&pw_file), &mut s, "Анна Смирнова", "FavorOS-PC").unwrap();

        assert_eq!(favor_config::Settings::load(root).session.user_name, "Анна Смирнова");
        let loaded = users::load(root);
        assert_eq!(loaded[0].name, "Анна Смирнова");
        assert_eq!(loaded[0].home_dir, "Анна");
        let pw = fs::read_to_string(&pw_file).unwrap();
        assert!(pw.contains("anna:x:1001:1001:Анна Смирнова:/home/Анна:/usr/bin/bash"));
    }

    #[test]
    fn per_user_avatars_stay_isolated() {
        let d = tempfile::tempdir().unwrap();
        let root = d.path();
        fs::create_dir_all(root.join("system")).unwrap();
        fs::write(install_toml(root), "user = \"Alex\"\n").unwrap();
        users::save(
            root,
            &[users::Account {
                login: "anna".into(),
                name: "Анна".into(),
                uid: 1001,
                live_avatar: 4,
                ..Default::default()
            }],
        )
        .unwrap();

        let img_a = image::RgbaImage::from_pixel(16, 16, image::Rgba([255, 0, 0, 255]));
        let img_b = image::RgbaImage::from_pixel(16, 16, image::Rgba([0, 0, 255, 255]));

        // Primary user sets avatar -> saved under users/<primary>/avatar.png + legacy system/avatar.png.
        let mut s = favor_config::Settings::default();
        s.session.user_name = "Alex".into();
        save_still_avatar_for_current(root, &mut s, &img_a).unwrap();
        assert!(users::legacy_avatar_path(root).is_file());

        // Extra user sets their own avatar -> saved under users/anna/avatar.png, legacy untouched.
        users::set_session_login(root, Some("anna")).unwrap();
        s.session.user_name = "Анна".into();
        save_still_avatar_for_current(root, &mut s, &img_b).unwrap();
        assert!(users::user_avatar_path(root, "anna").is_file());
        let anna = users::load(root).into_iter().next().unwrap();
        assert_eq!(anna.avatar, "users/anna/avatar.png");
        assert_eq!(anna.live_avatar, -1);

        // Removing extra user's avatar does not remove primary user's legacy avatar.
        remove_still_avatar_for_current(root, &mut s).unwrap();
        assert!(!users::user_avatar_path(root, "anna").exists());
        assert!(users::legacy_avatar_path(root).is_file());
    }
}
