//! Size, version and permissions of a program for its page (Android: `AppStoragePreferenceController`,
//! `AppPermissionPreferenceController`, `AppVersionPreferenceController`). Read off the window's thread.

use std::collections::{BTreeSet, HashSet};
use std::fs;
use std::os::unix::fs::MetadataExt;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};

use favor_config::i18n::pick;

use crate::installed::{self, Entry, Source};

#[derive(Debug, Default, Clone, PartialEq)]
pub struct Facts {
    pub size: Option<u64>,
    pub version: String,
    /// What it may use; `None` when the program is not limited or it is not known.
    pub permissions: Option<Vec<&'static str>>,
}

/// What the files of `dirs` take on the disk; a file with several names counts once.
pub fn taken(dirs: &[PathBuf]) -> u64 {
    let (mut seen, mut sum) = (HashSet::new(), 0);
    let mut left = dirs.to_vec();
    while let Some(p) = left.pop() {
        let Ok(m) = fs::symlink_metadata(&p) else { continue };
        if !seen.insert((m.dev(), m.ino())) {
            continue;
        }
        sum += m.blocks() * 512;
        if m.is_dir() {
            left.extend(fs::read_dir(&p).into_iter().flatten().flatten().map(|e| e.path()));
        }
    }
    sum
}

pub fn read(e: &Entry) -> Facts {
    match e.source {
        Source::System => Facts::default(),
        Source::Flatpak => flatpak(Path::new(installed::FLATPAK_DIR), &favor_config::user_home(), &e.origin),
        Source::Linux => {
            let stem = e.id.strip_prefix(&format!("favorbox-{}-", e.origin)).unwrap_or(&e.id);
            answer(Command::new("favor-box").args(["app-info", &e.origin, stem])).map(|t| of_box(&t)).unwrap_or_default()
        }
        Source::Windows => installed::windows_facts(e),
        Source::Android => answer(Command::new("favor-droid").args(["about", &e.origin])).map(|t| of_android(&t)).unwrap_or_default(),
    }
}

fn answer(c: &mut Command) -> Option<String> {
    let o = c.stdin(Stdio::null()).stderr(Stdio::null()).output().ok()?;
    o.status.success().then(|| String::from_utf8_lossy(&o.stdout).into_owned())
}

/// `version<TAB>bytes`.
fn of_box(text: &str) -> Facts {
    let Some((version, size)) = text.trim().split_once('\t') else { return Facts::default() };
    Facts { size: size.parse().ok().filter(|s| *s > 0), version: version.to_string(), permissions: None }
}

fn of_android(text: &str) -> Facts {
    let v: serde_json::Value = serde_json::from_str(text).unwrap_or_default();
    let names = v["permissions"].as_array().map(|a| {
        let have: BTreeSet<&str> = a.iter().filter_map(|p| p.as_str()).collect();
        GROUPS.iter().filter(|g| have.contains(*g)).filter_map(|g| group(g)).collect()
    });
    Facts { size: v["size"].as_u64().filter(|s| *s > 0), version: v["version"].as_str().unwrap_or("").to_string(), permissions: names }
}

const GROUPS: [&str; 11] =
    ["camera", "microphone", "location", "contacts", "calendar", "phone", "sms", "files", "photos", "music", "nearby"];

fn group(g: &str) -> Option<&'static str> {
    Some(match g {
        "camera" => pick("Камера", "Camera", "Камера"),
        "microphone" => pick("Микрофон", "Microphone", "Мікрофон"),
        "location" => pick("Расположение", "Location", "Розташування"),
        "contacts" => pick("Контакты", "Contacts", "Контакти"),
        "calendar" => pick("Календарь", "Calendar", "Календар"),
        "phone" => pick("Телефон", "Phone", "Телефон"),
        "sms" => "SMS",
        "files" => pick("Файлы", "Files", "Файли"),
        "photos" => pick("Фото", "Photos", "Фото"),
        "music" => pick("Музыка", "Music", "Музика"),
        "nearby" => pick("Устройства поблизости", "Nearby devices", "Пристрої поблизу"),
        _ => return None,
    })
}

fn flatpak(root: &Path, home: &Path, id: &str) -> Facts {
    if id.is_empty() || id.contains('/') {
        return Facts::default();
    }
    let Ok(app) = root.join("app").join(id).join("current/active").canonicalize() else { return Facts::default() };
    let version = ["metainfo", "appdata"]
        .iter()
        .flat_map(|d| ["metainfo", "appdata"].map(|x| app.join("files/share").join(d).join(format!("{id}.{x}.xml"))))
        .find_map(|p| fs::read_to_string(p).ok())
        .map(|t| release(&t))
        .unwrap_or_default();
    let permissions = fs::read_to_string(app.join("metadata")).ok().map(|m| {
        // What the person took away or gave comes after what the program asked for.
        let own = ["global", id].map(|f| fs::read_to_string(root.join("overrides").join(f)).unwrap_or_default());
        flatpak_permissions(&[m.as_str(), &own[0], &own[1]])
    });
    Facts { size: Some(taken(&[app, home.join(".var/app").join(id)])), version, permissions }
}

/// The newest release named in the description of a program.
fn release(xml: &str) -> String {
    let Some(tag) = xml.split("<release ").nth(1).and_then(|t| t.split('>').next()) else { return String::new() };
    let Some(v) = tag.split("version=").nth(1) else { return String::new() };
    let quote = v.chars().next().unwrap_or('"');
    v[quote.len_utf8()..].split(quote).next().unwrap_or("").to_string()
}

fn flatpak_permissions(files: &[&str]) -> Vec<&'static str> {
    let mut have: BTreeSet<(&str, &str)> = BTreeSet::new();
    for text in files {
        let mut context = false;
        for l in text.lines().map(str::trim) {
            if l.starts_with('[') {
                context = l == "[Context]";
            } else if let Some((k, v)) = l.split_once('=').filter(|_| context) {
                for t in v.split(';').filter(|t| !t.is_empty()) {
                    match t.strip_prefix('!') {
                        Some(gone) => have.retain(|(kind, what)| *kind != k || what.split(':').next() != gone.split(':').next()),
                        None => {
                            have.insert((k, t));
                        }
                    }
                }
            }
        }
    }
    let has = |k: &str, t: &str| have.contains(&(k, t));
    let files = have.iter().any(|(k, t)| *k == "filesystems" && !t.starts_with("xdg-config") && !t.starts_with("xdg-run") && !t.starts_with("xdg-data"));
    [
        (has("shared", "network"), pick("Интернет", "Internet", "Інтернет")),
        (files, pick("Файлы", "Files", "Файли")),
        (has("sockets", "pulseaudio"), pick("Звук", "Sound", "Звук")),
        (has("devices", "all"), pick("Устройства", "Devices", "Пристрої")),
        (has("features", "bluetooth"), "Bluetooth"),
        (has("sockets", "cups"), pick("Принтеры", "Printers", "Принтери")),
    ]
    .into_iter()
    .filter_map(|(there, name)| there.then_some(name))
    .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn what_a_flatpak_may_use() {
        let asked = "[Application]\nname=org.x.Y\n[Context]\nshared=network;ipc;\nsockets=x11;pulseaudio;\nfilesystems=xdg-download;xdg-config/kdeglobals:ro;\ndevices=dri;\n";
        assert_eq!(flatpak_permissions(&[asked]).len(), 3);
        assert_eq!(flatpak_permissions(&[asked, "[Context]\nshared=!network;\nfilesystems=!xdg-download;\n"]).len(), 1);
        assert!(flatpak_permissions(&["[Context]\nshared=ipc;\nfilesystems=xdg-config/kdeglobals:ro;\n"]).is_empty());
    }

    #[test]
    fn a_flatpak_is_measured_with_its_data() {
        let root = std::env::temp_dir().join(format!("favor-facts-{}", std::process::id()));
        let app = root.join("app/org.x.Y/x86_64/stable/1");
        fs::create_dir_all(app.join("files/share/metainfo")).unwrap();
        fs::create_dir_all(root.join("home/.var/app/org.x.Y")).unwrap();
        fs::write(app.join("metadata"), "[Context]\nshared=network;\n").unwrap();
        fs::write(app.join("files/share/metainfo/org.x.Y.metainfo.xml"), "<releases><release date=\"1\" version=\"4.2\"/><release version=\"4.1\"/></releases>").unwrap();
        fs::write(app.join("files/big"), vec![1u8; 300_000]).unwrap();
        fs::hard_link(app.join("files/big"), app.join("files/same")).unwrap();
        fs::write(root.join("home/.var/app/org.x.Y/data"), vec![1u8; 100_000]).unwrap();
        std::os::unix::fs::symlink("x86_64/stable/1", root.join("app/org.x.Y/active-1")).unwrap();
        fs::create_dir_all(root.join("app/org.x.Y/current")).unwrap();
        std::os::unix::fs::symlink(&app, root.join("app/org.x.Y/current/active")).unwrap();
        let f = flatpak(&root, &root.join("home"), "org.x.Y");
        let size = f.size.unwrap();
        assert!((400_000..560_000).contains(&size), "{size}");
        assert_eq!((f.version.as_str(), f.permissions.map(|p| p.len())), ("4.2", Some(1)));
        assert_eq!(flatpak(&root, &root, "../x"), Facts::default());
        fs::remove_dir_all(&root).unwrap();
    }

    #[test]
    fn answers_of_boxes_and_android() {
        let f = of_box("1:2.4-3\t2048000\n");
        assert_eq!((f.size, f.version.as_str()), (Some(2_048_000), "1:2.4-3"));
        assert_eq!(of_box(""), Facts::default());
        let f = of_android(r#"{"size":5,"version":"7.1","permissions":["location","camera","other"]}"#);
        assert_eq!((f.size, f.version.as_str(), f.permissions.map(|p| p.len())), (Some(5), "7.1", Some(2)));
        assert_eq!(of_android(r#"{"size":0,"version":"","permissions":null}"#), Facts::default());
    }
}
