//! «Users» page: the administrator account created by the installer.
//! The account lives in `<root>/system/favor-install.toml` (name, host name, password hashes)
//! and is applied to `/etc/passwd` + `/etc/shadow` by `favor-init` at boot; we update both the
//! file and the running system so a new password works immediately (lock screen, console, SSH).

use crate::SettingsWindow;
use slint::{ComponentHandle, Image, ModelRc, Rgba8Pixel, SharedPixelBuffer, VecModel};
use std::fs;
use std::path::{Path, PathBuf};
use favor_install::auth;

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

/// Validates a password change against the stored hash. Returns the new web/lock hash and the
/// Linux crypt hash on success (both empty when the password is removed).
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
fn session_hash(root: &Path) -> String {
    match favor_config::users::session_extra(root) {
        Some(a) => a.password_hash,
        None => read_key(&fs::read_to_string(install_toml(root)).unwrap_or_default(), "password_hash").unwrap_or_default(),
    }
}

fn apply_password(root: &Path, new: &str) -> Result<bool, String> {
    // A person added in Settings → Users: their own entry, written into /etc right away.
    if let Some(me) = favor_config::users::session_extra(root) {
        let mut list = favor_config::users::load(root);
        if let Some(a) = list.iter_mut().find(|a| a.login == me.login) {
            a.password_hash = if new.is_empty() { String::new() } else { auth::hash_password(new) };
            a.linux_hash = if new.is_empty() { String::new() } else { auth::linux_crypt(new).unwrap_or_default() };
        }
        favor_config::users::save(root, &list).map_err(|e| e.to_string())?;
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
    fs::write(&path, content).map_err(|e| e.to_string())?;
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

/// Size of the stored account picture (`system/avatar.png`, read by the lock screen).
const AVATAR_PX: u32 = 256;

fn avatar_path(root: &Path) -> PathBuf {
    root.join("system").join("avatar.png")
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

/// Centre-crops a picture to a square and scales it to `AVATAR_PX`.
pub fn square_avatar(src: &Path) -> Option<image::RgbaImage> {
    let img = image::open(src).ok()?;
    let (w, h) = (img.width(), img.height());
    let side = w.min(h);
    if side == 0 {
        return None;
    }
    let sq = img.crop_imm((w - side) / 2, (h - side) / 2, side, side);
    Some(sq.resize_exact(AVATAR_PX, AVATAR_PX, image::imageops::FilterType::Lanczos3).to_rgba8())
}

fn to_slint(img: &image::RgbaImage) -> Image {
    Image::from_rgba8(SharedPixelBuffer::<Rgba8Pixel>::clone_from_slice(img.as_raw(), img.width(), img.height()))
}

fn small(img: &image::RgbaImage) -> image::RgbaImage {
    image::imageops::resize(img, 112, 112, image::imageops::FilterType::Triangle)
}

/// Index of the source whose picture equals the stored avatar (−1: none / own photo).
fn current_index(stored: Option<&image::RgbaImage>, thumbs: &[image::RgbaImage]) -> i32 {
    let Some(stored) = stored else { return -1 };
    let s = small(stored);
    thumbs.iter().position(|t| t.as_raw() == s.as_raw()).map(|i| i as i32).unwrap_or(-2)
}

fn load_avatars(ui: &SettingsWindow, root: &Path, user: &str) {
    let stored = image::open(avatar_path(root)).ok().map(|i| i.to_rgba8());
    ui.set_avatar(stored.as_ref().map(to_slint).unwrap_or_default());
    let sources = avatar_sources(root, user);
    let thumbs: Vec<image::RgbaImage> =
        sources.iter().filter_map(|p| square_avatar(p).map(|i| small(&i))).collect();
    ui.set_avatar_index(current_index(stored.as_ref(), &thumbs));
    let model: Vec<Image> = thumbs.iter().map(to_slint).collect();
    ui.set_avatars(ModelRc::new(VecModel::from(model)));
}

fn minutes_index(m: u32) -> i32 {
    MINUTES.iter().position(|x| *x == m).unwrap_or(1) as i32
}

pub fn load(ui: &SettingsWindow, root: &Path, s: &favor_config::Settings) {
    let content = fs::read_to_string(install_toml(root)).unwrap_or_default();
    let extra = favor_config::users::session_extra(root).is_some();
    let user = if extra {
        s.session.user_name.clone()
    } else {
        read_key(&content, "user").filter(|u| !u.is_empty()).unwrap_or_else(|| s.session.user_name.clone())
    };
    ui.set_user_name(user.clone().into());
    let host = read_key(&content, "hostname")
        .filter(|h| !h.is_empty())
        .or_else(|| fs::read_to_string("/proc/sys/kernel/hostname").ok().map(|h| h.trim().to_string()))
        .unwrap_or_default();
    ui.set_hostname(host.into());
    ui.set_has_password(!session_hash(root).is_empty());
    ui.set_auto_login(s.session.auto_login);
    ui.set_lock_after(minutes_index(s.session.lock_after_min));
    load_avatars(ui, root, &user);
}

pub fn store(ui: &SettingsWindow, s: &mut favor_config::Settings) {
    s.session.auto_login = ui.get_auto_login();
    s.session.lock_after_min = MINUTES[ui.get_lock_after().clamp(0, 4) as usize];
}

pub fn wire(ui: &SettingsWindow, root: &Path) {
    let weak = ui.as_weak();
    let r = root.to_path_buf();
    ui.on_pick_avatar(move |i| {
        let Some(ui) = weak.upgrade() else { return };
        let user = ui.get_user_name().to_string();
        let Some(src) = avatar_sources(&r, &user).into_iter().nth(i.max(0) as usize) else { return };
        let Some(img) = square_avatar(&src) else { return };
        let path = avatar_path(&r);
        let _ = fs::create_dir_all(path.parent().unwrap_or(Path::new("/")));
        if img.save(&path).is_ok() {
            ui.set_avatar(to_slint(&img));
            ui.set_avatar_index(i);
        }
    });
    let weak = ui.as_weak();
    let r = root.to_path_buf();
    ui.on_remove_avatar(move || {
        let Some(ui) = weak.upgrade() else { return };
        let _ = fs::remove_file(avatar_path(&r));
        ui.set_avatar(Image::default());
        ui.set_avatar_index(-1);
    });

    let weak = ui.as_weak();
    let r = root.to_path_buf();
    ui.on_save_names(move || {
        let Some(ui) = weak.upgrade() else { return };
        let path = install_toml(&r);
        let content = fs::read_to_string(&path).unwrap_or_default();
        let name = ui.get_user_name().trim().to_string();
        let host: String = ui
            .get_hostname()
            .trim()
            .chars()
            .filter(|c| c.is_ascii_alphanumeric() || *c == '-')
            .take(63)
            .collect();
        ui.set_hostname(host.as_str().into());
        let mut content = content;
        // The installer's account name lives in favor-install.toml; others only rename the session.
        if !name.is_empty() && favor_config::users::session_extra(&r).is_none() {
            content = set_key(&content, "user", &name);
        }
        if !host.is_empty() {
            content = set_key(&content, "hostname", &host);
            let _ = fs::write("/proc/sys/kernel/hostname", &host);
        }
        let _ = fs::create_dir_all(path.parent().unwrap_or(Path::new("/")));
        let _ = fs::write(&path, content);
        let mut s = favor_config::Settings::load(&r);
        if !name.is_empty() {
            s.session.user_name = name;
            let _ = s.save(&r);
        }
        ui.invoke_changed();
    });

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
}
