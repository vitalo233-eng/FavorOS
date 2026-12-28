//! The file chooser of the desktop for programs of Android. What was chosen goes back as the id
//! of a document in Android's storage (`primary:Documents/letter.pdf`). A file outside the shared
//! folders is copied for Android; saving works in the shared folders only.

use std::fs::File;
use std::os::unix::fs::MetadataExt;
use std::path::{Component, Path, PathBuf};
use std::process::Stdio;

use favor_config::i18n::pick as tr;
use serde::Deserialize;

use crate::access;
use crate::config::{UserAndroidConfig, UserPaths};
use crate::container;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Mode {
    Open,
    Save,
    Tree,
}

/// Copies of files from other places, in Android's storage.
const COPIES: &str = ".favoros";

/// Endings of the kinds of files a program asks for; empty: any file.
fn endings(mimes: &[String]) -> Vec<&'static str> {
    let mut out: Vec<&'static str> = Vec::new();
    for m in mimes {
        let known: &[&'static str] = match m.split(';').next().unwrap_or("").trim().to_ascii_lowercase().as_str() {
            "image/png" => &["png"],
            "image/jpeg" | "image/jpg" => &["jpg", "jpeg"],
            "image/gif" => &["gif"],
            "image/webp" => &["webp"],
            m if m.starts_with("image/") => &["png", "jpg", "jpeg", "gif", "webp", "bmp", "heic", "heif", "avif", "svg", "tif", "tiff"],
            m if m.starts_with("video/") => &["mp4", "mkv", "webm", "avi", "mov", "m4v", "3gp", "ts", "mpg", "mpeg", "flv", "wmv"],
            m if m.starts_with("audio/") => &["mp3", "flac", "ogg", "opus", "m4a", "aac", "wav", "wma", "mid", "midi"],
            "application/pdf" => &["pdf"],
            "application/zip" => &["zip"],
            "application/json" => &["json"],
            "application/vnd.android.package-archive" => &["apk"],
            "application/epub+zip" => &["epub"],
            // A kind without a known ending must not hide the file that is needed.
            _ => return Vec::new(),
        };
        for e in known {
            if !out.contains(e) {
                out.push(e);
            }
        }
    }
    out
}

/// `Backup` that is a zip becomes `Backup.zip`, as Android's own chooser does it: without the
/// ending no program would find the file again.
fn with_ending(name: &str, mimes: &[String]) -> String {
    let [mime] = mimes else { return name.into() };
    let known = match mime.as_str() {
        "text/plain" => vec!["txt"],
        "text/html" => vec!["html", "htm"],
        "text/csv" => vec!["csv"],
        m if m.contains('*') => vec![],
        _ => endings(mimes),
    };
    let has = Path::new(name).extension().and_then(|e| e.to_str()).map(str::to_ascii_lowercase);
    match known.first() {
        // A long list is the ending of a whole family, not of this kind.
        Some(first) if known.len() <= 2 && !name.is_empty() && !has.is_some_and(|h| known.contains(&h.as_str())) => format!("{name}.{first}"),
        _ => name.into(),
    }
}

/// The document id of `path` when it lies in a shared folder.
fn document_id(shared: &[(&'static str, PathBuf)], path: &Path) -> Option<String> {
    if path.components().any(|c| matches!(c, Component::ParentDir)) {
        return None;
    }
    // One folder has two names here: `/home/a` is `C:\\Users\\a`.
    let id = |p: &Path| std::fs::metadata(p).ok().map(|m| (m.dev(), m.ino()));
    shared.iter().find_map(|(name, dir)| {
        let there = id(dir);
        let above = path.ancestors().find(|a| *a == dir.as_path() || (there.is_some() && id(a) == there))?;
        let rest = path.strip_prefix(above).ok()?.to_str()?;
        Some(if rest.is_empty() { format!("primary:{name}") } else { format!("primary:{name}/{rest}") })
    })
}

fn choose(paths: &UserPaths, mode: Mode, name: &str, mimes: &[String], multiple: bool, folder: Option<&Path>) -> Result<Vec<PathBuf>, String> {
    let mut cmd = access::user_command(paths, "/usr/bin/favor-picker");
    match mode {
        Mode::Open => {
            let ext = endings(mimes);
            if !ext.is_empty() {
                cmd.args(["--ext", &ext.join(",")]);
            }
            if multiple {
                cmd.arg("--multiple");
            }
        }
        Mode::Save => {
            // The name comes from a program: no folders in it.
            let name = name.rsplit('/').next().unwrap_or("");
            cmd.args(["--save", "--name", &with_ending(name, mimes)]);
        }
        Mode::Tree => {
            cmd.arg("--directory");
        }
    }
    if let Some(f) = folder {
        cmd.arg("--folder").arg(f);
    }
    let out = cmd.stdin(Stdio::null()).stderr(Stdio::inherit()).output().map_err(|e| format!("favor-picker: {e}"))?;
    if !out.status.success() {
        return Ok(Vec::new());
    }
    Ok(String::from_utf8_lossy(&out.stdout).lines().filter(|l| l.starts_with('/')).map(PathBuf::from).collect())
}

/// Lets the person choose; an empty list is a refusal.
pub fn pick(paths: &UserPaths, mode: Mode, name: &str, mimes: &[String], multiple: bool) -> Result<Vec<String>, String> {
    let cfg = UserAndroidConfig::load(&paths.user_config);
    let shared = container::resolve_shared_folders(paths, &cfg.shared_folders);
    let mut folder = (mode != Mode::Open).then(|| shared.first().map(|(_, d)| d.clone())).flatten();
    loop {
        let chosen = choose(paths, mode, name, mimes, multiple, folder.as_deref())?;
        if chosen.is_empty() {
            return Ok(Vec::new());
        }
        if mode == Mode::Open {
            return chosen.iter().enumerate().map(|(i, p)| document_id(&shared, p).map_or_else(|| copy_in(paths, p, i), Ok)).collect();
        }
        if let Some(id) = document_id(&shared, &chosen[0]) {
            if mode == Mode::Save {
                create(paths, &chosen[0])?;
            }
            return Ok(vec![id]);
        }
        if shared.is_empty() || !explain(paths, &shared)? {
            return Ok(Vec::new());
        }
        folder = shared.first().map(|(_, d)| d.clone());
    }
}

/// Android writes into a document that is there already.
fn create(paths: &UserPaths, path: &Path) -> Result<(), String> {
    access::as_user(paths, || File::options().create(true).append(true).open(path))
        .map(|_| ())
        .map_err(|e| format!("create {}: {e}", path.display()))
}

/// Android sees the shared folders only. `true`: choose again.
fn explain(paths: &UserPaths, shared: &[(&'static str, PathBuf)]) -> Result<bool, String> {
    let names: Vec<String> = shared.iter().filter_map(|(_, d)| Some(format!("«{}»", d.file_name()?.to_str()?))).collect();
    let spec = serde_json::json!({
        "title": tr("Программы Android", "Android programs", "Програми Android"),
        "glyph": "folder",
        "message": tr(
            "Программы Android не могут сохранять в эту папку",
            "Android programs cannot save to this folder",
            "Програми Android не можуть зберігати в цю папку",
        ),
        "detail": format!("{} {}", tr("Доступны папки:", "They can use:", "Доступні папки:"), names.join(", ")),
        "buttons": [
            { "key": "", "label": tr("Отмена", "Cancel", "Скасувати") },
            { "key": "again", "label": tr("Выбрать другую", "Choose another", "Вибрати іншу"), "primary": true },
        ],
    });
    let answer = crate::questions::Questions::default().ask(paths, "folder", &spec)?;
    Ok(answer["answer"] == "again")
}

/// A file from another place: Android gets a copy.
fn copy_in(paths: &UserPaths, path: &Path, index: usize) -> Result<String, String> {
    let name = path.file_name().and_then(|n| n.to_str()).ok_or("this name is not UTF-8")?;
    let now = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map_or(0, |d| d.as_millis());
    let folder = format!("{COPIES}/{now}-{index}");
    let dir = format!("/data/media/0/{folder}");
    let input = access::open_user_file(paths, path)?;
    // Copies of the days before are not needed any more.
    let _ = container::exec_in_container(
        paths,
        &["/system/bin/find", &format!("/data/media/0/{COPIES}"), "-mindepth", "1", "-maxdepth", "1", "-mtime", "+1", "-exec", "rm", "-rf", "{}", "+"],
    );
    container::exec_in_container(paths, &["/system/bin/mkdir", "-p", &dir])?;
    container::write_in_container(paths, &format!("{dir}/{name}"), input)?;
    container::exec_in_container(paths, &["/system/bin/chown", "-R", "media_rw:media_rw", &format!("/data/media/0/{COPIES}")])?;
    Ok(format!("primary:{folder}/{name}"))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn documents_of_shared_folders() {
        let shared = [("Download", PathBuf::from("/home/a/Загрузки")), ("Documents", PathBuf::from("/home/a/Documents"))];
        let id = |p: &str| document_id(&shared, Path::new(p));
        assert_eq!(id("/home/a/Загрузки/x y.pdf").as_deref(), Some("primary:Download/x y.pdf"));
        assert_eq!(id("/home/a/Documents").as_deref(), Some("primary:Documents"));
        assert_eq!(id("/home/a/Documents2/x"), None);
        assert_eq!(id("/home/a/Documents/../.ssh/id"), None);
    }

    #[test]
    fn one_folder_under_two_names() {
        let d = std::env::temp_dir().join(format!("favor-pick-{}", std::process::id()));
        std::fs::create_dir_all(d.join("real/Documents")).unwrap();
        std::os::unix::fs::symlink(d.join("real"), d.join("other")).unwrap();
        let shared = [("Documents", d.join("real/Documents"))];
        assert_eq!(document_id(&shared, &d.join("other/Documents/new.txt")).as_deref(), Some("primary:Documents/new.txt"));
        assert_eq!(document_id(&shared, &d.join("other/new.txt")), None);
        std::fs::remove_dir_all(&d).unwrap();
    }

    #[test]
    fn saved_files_have_an_ending() {
        let of = |n: &str, m: &str| with_ending(n, &[m.to_string()]);
        assert_eq!(of("Backup", "application/zip"), "Backup.zip");
        assert_eq!(of("Backup.ZIP", "application/zip"), "Backup.ZIP");
        assert_eq!(of("v1.2", "text/plain"), "v1.2.txt");
        assert_eq!(of("a.jpeg", "image/jpeg"), "a.jpeg");
        assert_eq!(of("a", "image/bmp"), "a");
        assert_eq!(of("a", "*/*"), "a");
    }

    #[test]
    fn unknown_kinds_show_every_file() {
        let of = |m: &[&str]| endings(&m.iter().map(|s| s.to_string()).collect::<Vec<_>>());
        assert_eq!(of(&["image/png", "application/pdf"]), ["png", "pdf"]);
        assert!(of(&["image/png", "application/x-thing"]).is_empty());
        assert!(of(&["*/*"]).is_empty());
        assert!(of(&[]).is_empty());
    }
}
