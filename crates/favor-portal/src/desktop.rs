//! Smaller backends: `Wallpaper`, `Account`, `Email`, `Background`, `DynamicLauncher`, `Secret`
//! and `Print`. Questions go through `favor-ask`, everything else to what the system has.

use super::{dialog, file_uri, get_bool, get_str, owned, program_name, uri_path};
use favor_config::{open_request, tr};
use std::collections::HashMap;
use std::io::{Read, Write};
use std::path::{Path, PathBuf};
use zbus::zvariant::{Fd, OwnedFd, OwnedObjectPath, OwnedValue, Value};

type Vardict = HashMap<String, OwnedValue>;
type Answer = (u32, Vardict);

const DONE: u32 = 0;
const CANCELLED: u32 = 1;
const FAILED: u32 = 2;

fn failed() -> Answer {
    (FAILED, HashMap::new())
}

fn dict<'a>(list: impl IntoIterator<Item = (&'static str, Value<'a>)>) -> Vardict {
    list.into_iter().map(|(k, v)| (k.to_string(), owned(v))).collect()
}

fn strings(o: &Vardict, k: &str) -> Vec<String> {
    o.get(k).and_then(|v| v.try_clone().ok()).and_then(|v| v.try_into().ok()).unwrap_or_default()
}

fn runtime_dir() -> PathBuf {
    std::env::var_os("XDG_RUNTIME_DIR").map_or_else(std::env::temp_dir, PathBuf::from)
}

fn data_dir() -> PathBuf {
    favor_config::user_home().join(".local/share/favor")
}

// ---------------------------------------------------------------------------------------------

pub struct Wallpaper;

/// Keeps the picture: the program may give a file that is gone in a minute.
fn keep_wallpaper(from: &Path) -> std::io::Result<PathBuf> {
    const MOST: u64 = 256 << 20;
    let ext = from.extension().and_then(|e| e.to_str()).unwrap_or("").to_ascii_lowercase();
    let ext = if ["png", "jpg", "jpeg", "webp", "bmp", "gif"].contains(&ext.as_str()) { ext } else { "png".into() };
    let file = std::fs::File::open(from)?;
    if !file.metadata()?.is_file() || file.metadata()?.len() > MOST {
        return Err(std::io::ErrorKind::InvalidInput.into());
    }
    let dir = data_dir().join("wallpapers");
    std::fs::create_dir_all(&dir)?;
    // A new name each time: the shell looks at the name to see that the picture has changed.
    let n = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map_or(0, |d| d.as_millis());
    let to = dir.join(format!("program-{n}.{ext}"));
    std::io::copy(&mut file.take(MOST), &mut std::fs::File::create(&to)?)?;
    for old in std::fs::read_dir(&dir)?.flatten() {
        if old.path() != to && old.file_name().to_string_lossy().starts_with("program-") {
            let _ = std::fs::remove_file(old.path());
        }
    }
    Ok(to)
}

#[zbus::interface(name = "org.freedesktop.impl.portal.Wallpaper")]
impl Wallpaper {
    #[zbus(name = "SetWallpaperURI")]
    async fn set_wallpaper_uri(
        &self,
        handle: OwnedObjectPath,
        app_id: String,
        parent: String,
        uri: String,
        options: Vardict,
        #[zbus(connection)] conn: &zbus::Connection,
    ) -> u32 {
        let Some(path) = uri_path(&uri) else { return FAILED };
        // The lock screen shows the same picture: there is one for both.
        if get_bool(&options, "show-preview") {
            let args = [
                "--title".to_string(),
                tr!("Сделать картинку обоями?", "Use this picture as the wallpaper?", "Зробити картинку шпалерами?").to_string(),
                "--subtitle".into(),
                program_name(&app_id),
                "--icon".into(),
                "wallpaper".into(),
                "--picture".into(),
                path.to_string_lossy().into_owned(),
                "--grant".into(),
                tr!("Поставить", "Set", "Поставити").to_string(),
                "--deny".into(),
                tr!("Отмена", "Cancel", "Скасувати").to_string(),
            ];
            if dialog::run(conn, handle, &parent, "favor-ask", &args).await.is_none() {
                return CANCELLED;
            }
        }
        match keep_wallpaper(&path) {
            Ok(kept) if open_request::set_wallpaper(&kept) => DONE,
            Ok(_) => FAILED,
            Err(e) => {
                eprintln!("favor-portal: wallpaper {}: {e}", path.display());
                FAILED
            }
        }
    }
}

// ---------------------------------------------------------------------------------------------

pub struct Account;

#[zbus::interface(name = "org.freedesktop.impl.portal.Account")]
impl Account {
    async fn get_user_information(
        &self,
        handle: OwnedObjectPath,
        app_id: String,
        parent: String,
        options: Vardict,
        #[zbus(connection)] conn: &zbus::Connection,
    ) -> Answer {
        let Some((login, _, _, home)) = favor_config::session_account() else { return failed() };
        let root = favor_config::favor_root();
        let name = favor_config::Settings::load(&root).session.user_name;
        let person = favor_config::users::session_login(&root);
        let face = favor_config::users::resolve_avatar_path(&root, person.as_deref(), &name, None, Some(Path::new(&home)));
        let mut args = vec![
            "--title".to_string(),
            tr!("Передать имя и фото?", "Share your name and picture?", "Передати ім’я та фото?").to_string(),
            "--subtitle".into(),
            tr!("«{}» узнает: {}", "“{}” will see: {}", "«{}» дізнається: {}", program_name(&app_id), format!("{name} ({login})")).to_string(),
            "--body".into(),
            get_str(&options, "reason"),
        ];
        if let Some(face) = face.as_ref() {
            args.extend(["--icon".to_string(), face.to_string_lossy().into_owned()]);
        }
        if dialog::run(conn, handle, &parent, "favor-ask", &args).await.is_none() {
            return (CANCELLED, HashMap::new());
        }
        let image = face.map(|f| file_uri(&f.to_string_lossy())).unwrap_or_default();
        (DONE, dict([("id", login.into()), ("name", name.into()), ("image", image.into())]))
    }
}

// ---------------------------------------------------------------------------------------------

pub struct Email;

fn encoded(s: &str) -> String {
    s.bytes()
        .map(|b| match b {
            b'A'..=b'Z' | b'a'..=b'z' | b'0'..=b'9' | b'-' | b'.' | b'_' | b'~' | b'@' => (b as char).to_string(),
            _ => format!("%{b:02X}"),
        })
        .collect()
}

/// A letter as a link: every mail program understands it.
fn mail_link(o: &Vardict) -> String {
    let list = |k: &str| strings(o, k).iter().map(|a| encoded(a)).collect::<Vec<_>>().join(",");
    let mut to = list("addresses");
    let one = encoded(&get_str(o, "address"));
    if !one.is_empty() {
        to = if to.is_empty() { one } else { format!("{one},{to}") };
    }
    let mut fields = Vec::new();
    for (name, value) in [("cc", list("cc")), ("bcc", list("bcc")), ("subject", encoded(&get_str(o, "subject"))), ("body", encoded(&get_str(o, "body")))] {
        if !value.is_empty() {
            fields.push(format!("{name}={value}"));
        }
    }
    fields.extend(strings(o, "attachments").iter().map(|a| format!("attach={}", encoded(a))));
    let query = if fields.is_empty() { String::new() } else { format!("?{}", fields.join("&")) };
    format!("mailto:{to}{query}")
}

#[zbus::interface(name = "org.freedesktop.impl.portal.Email")]
impl Email {
    async fn compose_email(&self, _handle: OwnedObjectPath, _app_id: String, _parent_window: String, options: Vardict) -> Answer {
        let mut c = async_process::Command::new("xdg-open");
        c.arg(mail_link(&options));
        let token = get_str(&options, "activation_token");
        if !token.is_empty() {
            c.env("XDG_ACTIVATION_TOKEN", token);
        }
        match c.status().await {
            Ok(s) if s.success() => (DONE, HashMap::new()),
            _ => failed(),
        }
    }
}

// ---------------------------------------------------------------------------------------------

/// Programs in Flatpak may start with the session and run without a window: the person sees and
/// stops them in the system monitor and in Settings, so nothing is asked.
pub struct Background;

#[zbus::interface(name = "org.freedesktop.impl.portal.Background")]
impl Background {
    /// 0 no window, 1 a window, 2 the window in front.
    fn get_app_state(&self) -> Vardict {
        let states = open_request::program_windows();
        states.into_iter().map(|(app, front)| (app, owned(Value::from(if front { 2u32 } else { 1u32 })))).collect()
    }

    fn notify_background(&self, _handle: OwnedObjectPath, _app_id: String, _name: String) -> Answer {
        const ALLOW: u32 = 1;
        (DONE, dict([("result", ALLOW.into())]))
    }

    /// The portal in front of us writes the file itself.
    fn enable_autostart(&self, _app_id: String, _enable: bool, _commandline: Vec<String>, _flags: u32) -> bool {
        false
    }

    #[zbus(signal)]
    async fn running_applications_changed(emitter: &zbus::object_server::SignalEmitter<'_>) -> zbus::Result<()>;
}

// ---------------------------------------------------------------------------------------------

pub struct DynamicLauncher;

/// The bytes of a serialized icon, `("bytes", ay)`.
fn icon_bytes(v: &Value<'_>) -> Option<Vec<u8>> {
    let v = if let Value::Value(inner) = v { inner } else { v };
    let Value::Structure(s) = v else { return None };
    let [Value::Str(kind), Value::Value(what)] = s.fields() else { return None };
    let Value::Array(a) = &**what else { return None };
    (kind.as_str() == "bytes").then(|| a.iter().filter_map(|b| u8::try_from(b).ok()).collect())
}

#[zbus::interface(name = "org.freedesktop.impl.portal.DynamicLauncher")]
impl DynamicLauncher {
    #[allow(clippy::too_many_arguments)]
    async fn prepare_install(
        &self,
        handle: OwnedObjectPath,
        app_id: String,
        parent: String,
        name: String,
        icon_v: OwnedValue,
        options: Vardict,
        #[zbus(connection)] conn: &zbus::Connection,
    ) -> Answer {
        let picture = runtime_dir().join(format!("favor-launcher-{}", std::process::id()));
        let has_picture = icon_bytes(&icon_v).is_some_and(|b| std::fs::write(&picture, b).is_ok());
        let editable = options.get("editable_name").is_none_or(|_| get_bool(&options, "editable_name"));
        let mut args = vec![
            "--title".to_string(),
            tr!("Добавить в меню программ?", "Add to the programs?", "Додати до меню програм?").to_string(),
            "--subtitle".into(),
            if editable { program_name(&app_id) } else { name.clone() },
            "--body".into(),
            get_str(&options, "target"),
            "--icon".into(),
            if has_picture { picture.to_string_lossy().into_owned() } else { String::new() },
            "--grant".into(),
            tr!("Добавить", "Add", "Додати").to_string(),
            "--deny".into(),
            tr!("Отмена", "Cancel", "Скасувати").to_string(),
        ];
        if editable {
            args.extend(["--edit".to_string(), name.clone()]);
        }
        let out = dialog::run(conn, handle, &parent, "favor-ask", &args).await;
        let _ = std::fs::remove_file(&picture);
        let Some(out) = out else { return (CANCELLED, HashMap::new()) };
        let chosen = out.lines().find_map(|l| l.strip_prefix("edit=")).map(str::trim).filter(|n| !n.is_empty());
        let name = chosen.unwrap_or(&name).to_string();
        (DONE, HashMap::from([("name".to_string(), owned(name.into())), ("icon".to_string(), icon_v)]))
    }

    /// Nobody adds programs without the question.
    fn request_install_token(&self, _app_id: String, _options: Vardict) -> u32 {
        FAILED
    }

    #[zbus(property)]
    fn supported_launcher_types(&self) -> u32 {
        const APPLICATION: u32 = 1;
        const WEB_PAGE: u32 = 2;
        APPLICATION | WEB_PAGE
    }

    #[zbus(property, name = "version")]
    fn version(&self) -> u32 {
        1
    }
}

// ---------------------------------------------------------------------------------------------

/// One secret for each program in Flatpak, kept in the session's secret store: with it the
/// program encrypts its own passwords.
pub struct Secret;

const STORE: &str = "org.freedesktop.secrets";
const STORE_PATH: &str = "/org/freedesktop/secrets";
type StoredSecret = (OwnedObjectPath, Vec<u8>, Vec<u8>, String);

async fn app_secret(conn: &zbus::Connection, app_id: &str) -> zbus::Result<Vec<u8>> {
    let service = "org.freedesktop.Secret.Service";
    let plain = ("plain", Value::from(""));
    let m = conn.call_method(Some(STORE), STORE_PATH, Some(service), "OpenSession", &plain).await?;
    let (_, session): (OwnedValue, OwnedObjectPath) = m.body().deserialize()?;
    let about = HashMap::from([("app_id", app_id), ("xdg:schema", "org.freedesktop.portal.Secret")]);
    let m = conn.call_method(Some(STORE), STORE_PATH, Some(service), "SearchItems", &(&about)).await?;
    let (found, _): (Vec<OwnedObjectPath>, Vec<OwnedObjectPath>) = m.body().deserialize()?;
    if let Some(item) = found.first() {
        let m = conn.call_method(Some(STORE), item, Some("org.freedesktop.Secret.Item"), "GetSecret", &(&session)).await?;
        return Ok(m.body().deserialize::<(StoredSecret,)>().map(|s| s.0).or_else(|_| m.body().deserialize::<StoredSecret>())?.2);
    }
    let mut secret = vec![0u8; 64];
    std::fs::File::open("/dev/urandom").and_then(|mut f| f.read_exact(&mut secret)).map_err(|e| zbus::Error::Failure(e.to_string()))?;
    let item = "org.freedesktop.Secret.Item";
    let label = format!("Secret of {app_id}");
    let props = HashMap::from([(format!("{item}.Label"), Value::from(label)), (format!("{item}.Attributes"), Value::from(about))]);
    let stored: StoredSecret = (session, Vec::new(), secret.clone(), "application/octet-stream".into());
    let place = "/org/freedesktop/secrets/aliases/default";
    conn.call_method(Some(STORE), place, Some("org.freedesktop.Secret.Collection"), "CreateItem", &(props, stored, false)).await?;
    Ok(secret)
}

#[zbus::interface(name = "org.freedesktop.impl.portal.Secret")]
impl Secret {
    async fn retrieve_secret(
        &self,
        _handle: OwnedObjectPath,
        app_id: String,
        fd: Fd<'_>,
        _options: Vardict,
        #[zbus(connection)] conn: &zbus::Connection,
    ) -> Answer {
        use std::os::fd::AsFd;
        let Ok(fd) = fd.as_fd().try_clone_to_owned() else { return failed() };
        // Without its id every program would get the same one.
        if app_id.is_empty() {
            return failed();
        }
        match app_secret(conn, &app_id).await {
            Ok(secret) if std::fs::File::from(fd).write_all(&secret).is_ok() => (DONE, HashMap::new()),
            Ok(_) => failed(),
            Err(e) => {
                eprintln!("favor-portal: secret of {app_id}: {e}");
                failed()
            }
        }
    }

    #[zbus(property, name = "version")]
    fn version(&self) -> u32 {
        1
    }
}

// ---------------------------------------------------------------------------------------------

/// A program asks for paper and printer first and gives the pages after. Our print window shows
/// the pages themselves, so it opens when they are there.
#[derive(Default)]
pub struct Print {
    last: std::sync::atomic::AtomicU32,
}

/// A4 upright, for a program that has no page of its own.
fn usual_page() -> Vardict {
    let mm = |v: f64| Value::from(v);
    dict([
        ("PPDName", "A4".into()),
        ("Name", "iso_a4".into()),
        ("DisplayName", "A4".into()),
        ("Width", mm(210.0)),
        ("Height", mm(297.0)),
        ("MarginTop", mm(6.0)),
        ("MarginBottom", mm(6.0)),
        ("MarginLeft", mm(6.0)),
        ("MarginRight", mm(6.0)),
        ("Orientation", "portrait".into()),
    ])
}

/// The name of the document as the name of a file.
fn document_name(title: &str) -> String {
    let clean: String = title.chars().map(|c| if c == '/' || c.is_control() { ' ' } else { c }).take(80).collect();
    let clean = clean.trim().trim_start_matches('.').trim();
    format!("{}.pdf", if clean.is_empty() { "document" } else { clean.trim_end_matches(".pdf") })
}

#[zbus::interface(name = "org.freedesktop.impl.portal.Print")]
impl Print {
    #[allow(clippy::too_many_arguments)]
    async fn prepare_print(
        &self,
        _handle: OwnedObjectPath,
        _app_id: String,
        _parent_window: String,
        _title: String,
        settings: Vardict,
        page_setup: Vardict,
        _options: Vardict,
    ) -> Answer {
        let token = self.last.fetch_add(1, std::sync::atomic::Ordering::Relaxed) + 1;
        let page = if page_setup.is_empty() { usual_page() } else { page_setup };
        (DONE, dict([("settings", settings.into()), ("page-setup", page.into()), ("token", token.into())]))
    }

    #[allow(clippy::too_many_arguments)]
    async fn print(
        &self,
        handle: OwnedObjectPath,
        _app_id: String,
        parent: String,
        title: String,
        fd: OwnedFd,
        _options: Vardict,
        #[zbus(connection)] conn: &zbus::Connection,
    ) -> Answer {
        let n = self.last.fetch_add(1, std::sync::atomic::Ordering::Relaxed) + 1;
        let dir = runtime_dir().join(format!("favor-print-{}-{n}", std::process::id()));
        let file = dir.join(document_name(&title));
        let mut pages = std::fs::File::from(std::os::fd::OwnedFd::from(fd));
        let kept = std::fs::create_dir_all(&dir)
            .and_then(|()| std::fs::File::create(&file))
            .and_then(|mut f| std::io::copy(&mut pages, &mut f));
        let answer = match kept {
            Ok(n) if n > 0 => {
                let args = ["--answer".to_string(), file.to_string_lossy().into_owned()];
                match dialog::run(conn, handle, &parent, "favor-print", &args).await {
                    Some(_) => (DONE, HashMap::new()),
                    None => (CANCELLED, HashMap::new()),
                }
            }
            _ => failed(),
        };
        // `lp` has taken its copy by now.
        let _ = std::fs::remove_dir_all(&dir);
        answer
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_letter_becomes_a_link() {
        let o = dict([
            ("address", "anna@example.org".into()),
            ("cc", vec!["b@example.org", "c@example.org"].into()),
            ("subject", "Hi & bye".into()),
            ("attachments", vec!["file:///tmp/a b.pdf"].into()),
        ]);
        let link = "mailto:anna@example.org?cc=b@example.org,c@example.org&subject=Hi%20%26%20bye&attach=file%3A%2F%2F%2Ftmp%2Fa%20b.pdf";
        assert_eq!(mail_link(&o), link);
        assert_eq!(mail_link(&HashMap::new()), "mailto:");
    }

    #[test]
    fn names_of_printed_documents() {
        assert_eq!(document_name("Report/2026.pdf"), "Report 2026.pdf");
        assert_eq!(document_name("../../etc"), ".. etc.pdf");
        assert_eq!(document_name("\n"), "document.pdf");
    }

    #[test]
    fn the_picture_of_a_launcher() {
        let v = Value::from(("bytes", Value::from(vec![1u8, 2, 3])));
        assert_eq!(icon_bytes(&v), Some(vec![1, 2, 3]));
        assert_eq!(icon_bytes(&Value::new(v)), Some(vec![1, 2, 3]));
        assert_eq!(icon_bytes(&Value::from("x")), None);
    }
}
