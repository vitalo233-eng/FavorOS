//! Where the other systems are and what their people have.

use std::collections::HashSet;
use std::ffi::{OsStr, OsString};
use std::fs;
use std::os::unix::ffi::{OsStrExt, OsStringExt};
use std::os::unix::fs::MetadataExt;
use std::path::{Path, PathBuf};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum System {
    Windows,
    Mac,
    Linux,
}

/// A person of another system.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Source {
    pub system: System,
    /// What the system is called: "Windows", "macOS", "Ubuntu".
    pub called: String,
    /// The root of its disk.
    pub disk: PathBuf,
    pub name: String,
    pub home: PathBuf,
}

/// What can be brought over, in the order of the window.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum Part {
    Documents,
    Pictures,
    /// The library of the Photos program of a Mac.
    Photos,
    Music,
    Videos,
    Downloads,
    Desktop,
    /// Everything else a person sees in the home folder.
    Rest,
    OneDrive,
    ICloud,
    Saves,
    Fonts,
    WindowsFonts,
}

impl Part {
    pub const ALL: [Part; 13] = [
        Part::Documents,
        Part::Pictures,
        Part::Photos,
        Part::Music,
        Part::Videos,
        Part::Downloads,
        Part::Desktop,
        Part::Rest,
        Part::OneDrive,
        Part::ICloud,
        Part::Saves,
        Part::Fonts,
        Part::WindowsFonts,
    ];
}

/// A folder to copy whole and where it goes.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct Tree {
    pub from: PathBuf,
    pub to: PathBuf,
    /// Names directly in `from` that belong to another part.
    pub without: Vec<OsString>,
    pub only_fonts: bool,
    /// Names with a dot directly in `from` are settings of programs.
    pub only_visible: bool,
    /// The photo library of a Mac: the pictures get their own names back.
    pub photos: bool,
    /// A Mac may keep only the name and size of a file here, the contents being in iCloud.
    pub mac: bool,
}

/// OneDrive keeps these three in itself, under the names of the language of Windows.
const KEPT_IN_ONEDRIVE: [(Part, &[&str]); 3] = [
    (Part::Documents, &["Documents", "Документы", "Документи", "Dokumente", "Documentos", "Documenti", "Dokumenty", "Belgeler"]),
    (Part::Pictures, &["Pictures", "Изображения", "Зображення", "Bilder", "Images", "Imágenes", "Imagens", "Immagini", "Obrazy", "Resimler"]),
    (Part::Desktop, &["Desktop", "Рабочий стол", "Робочий стіл", "Bureau", "Escritorio", "Pulpit", "Área de Trabalho", "Masaüstü"]),
];

/// Saved games in the same place for every game of that kind: (system, there, here).
const SAVES: &[(System, &str, &str)] = &[
    (System::Windows, "Saved Games", "Saved Games"),
    (System::Windows, "AppData/Roaming/.minecraft/saves", ".minecraft/saves"),
    (System::Windows, "AppData/Roaming/Factorio/saves", ".factorio/saves"),
    (System::Windows, "AppData/Roaming/RenPy", ".renpy"),
    (System::Mac, "Library/Application Support/minecraft/saves", ".minecraft/saves"),
    (System::Mac, "Library/Application Support/factorio/saves", ".factorio/saves"),
    (System::Mac, "Library/RenPy", ".renpy"),
    (System::Linux, "Saved Games", "Saved Games"),
    (System::Linux, ".minecraft/saves", ".minecraft/saves"),
    (System::Linux, ".factorio/saves", ".factorio/saves"),
    (System::Linux, ".renpy", ".renpy"),
    (System::Linux, ".config/unity3d", ".config/unity3d"),
];

/// Folders of the home folder that the system or its programs made for themselves.
const NOT_OWN: &[&str] = &[
    // Windows
    "AppData", "Contacts", "Favorites", "Links", "Searches", "3D Objects", "Saved Games", "IntelGraphicsProfiles", "MicrosoftEdgeBackups",
    // macOS
    "Library", "Applications", "Public", "Movies",
    // Linux
    "snap", "Templates",
];

/// `name` in `dir`, whatever the case of its letters (Windows does not care). Links are not
/// followed: the old names of Windows folders are links back into the same tree.
pub fn child(dir: &Path, name: &str) -> Option<PathBuf> {
    let exact = dir.join(name);
    if fs::symlink_metadata(&exact).is_ok_and(|m| !m.is_symlink()) {
        return Some(exact);
    }
    let low = name.to_lowercase();
    fs::read_dir(dir)
        .ok()?
        .flatten()
        .find(|e| e.file_name().to_string_lossy().to_lowercase() == low && e.file_type().is_ok_and(|t| !t.is_symlink()))
        .map(|e| e.path())
}

/// [`child`] of a child, and so on.
pub fn below(dir: &Path, path: &str) -> Option<PathBuf> {
    path.split('/').try_fold(dir.to_path_buf(), |d, n| child(&d, n))
}

/// Mount points of drives, from `/proc/self/mountinfo`. Names may be any bytes.
pub fn mounts(mountinfo: &[u8]) -> Vec<PathBuf> {
    let mut out: Vec<PathBuf> = Vec::new();
    for line in mountinfo.split(|b| *b == b'\n') {
        let Some(raw) = line.split(|b| *b == b' ').nth(4) else { continue };
        let mut path = Vec::with_capacity(raw.len());
        let mut i = 0;
        while i < raw.len() {
            // Spaces and the like are written \ooo.
            let octal = raw.get(i + 1..i + 4).filter(|d| raw[i] == b'\\' && d.iter().all(|c| (b'0'..=b'7').contains(c)));
            if let Some(d) = octal {
                path.push(d.iter().fold(0u8, |n, c| n.wrapping_mul(8).wrapping_add(c - b'0')));
                i += 4;
            } else {
                path.push(raw[i]);
                i += 1;
            }
        }
        let p = PathBuf::from(OsString::from_vec(path));
        if ["/run/media", "/media", "/mnt"].iter().any(|r| p.starts_with(r) && p != Path::new(r)) && !out.contains(&p) {
            out.push(p);
        }
    }
    out
}

fn folders(dir: &Path) -> Vec<(String, PathBuf)> {
    let mut v: Vec<(String, PathBuf)> = fs::read_dir(dir)
        .into_iter()
        .flatten()
        .flatten()
        .filter(|e| e.file_type().is_ok_and(|t| t.is_dir()))
        .map(|e| (e.file_name().to_string_lossy().into_owned(), e.path()))
        .collect();
    v.sort();
    v
}

/// A folder of a person of Linux: every shell and desktop leaves one of these.
fn linux_home(dir: &Path) -> bool {
    [".profile", ".bashrc", ".zshrc", ".bash_profile", ".config", ".local"].iter().any(|n| dir.join(n).exists())
}

/// "Ubuntu", "Fedora Linux", else "Linux".
fn linux_name(disk: &Path) -> String {
    ["usr/lib/os-release", "etc/os-release", "@/usr/lib/os-release", "@/etc/os-release", "root/usr/lib/os-release"]
        .iter()
        .find_map(|p| {
            let t = fs::read_to_string(disk.join(p)).ok()?;
            let n = t.lines().find_map(|l| l.strip_prefix("NAME="))?.trim().trim_matches(['"', '\'']).to_string();
            (!n.is_empty()).then_some(n)
        })
        .unwrap_or_else(|| "Linux".into())
}

/// People of the systems on these drives. `me`: the home folder here, which is not one of them.
pub fn sources(mounts: &[PathBuf], me: &Path) -> Vec<Source> {
    let nobody = ["public", "default", "default user", "all users", "defaultuser0", "wdagutilityaccount", "shared", "guest", "deleted users", "lost+found"];
    let id = |p: &Path| fs::metadata(p).ok().map(|m| (m.dev(), m.ino()));
    let mine = id(me);
    let mut out: Vec<Source> = Vec::new();
    for disk in mounts {
        let mut add = |system: System, called: &str, users: &Path, person: &dyn Fn(&Path) -> bool| {
            for (name, home) in folders(users) {
                if !nobody.contains(&name.to_lowercase().as_str()) && !name.starts_with('.') && person(&home) && (mine.is_none() || id(&home) != mine) {
                    out.push(Source { system, called: called.into(), disk: disk.clone(), name, home });
                }
            }
        };
        let users = child(disk, "Users");
        if let Some(users) = users.as_ref().filter(|_| below(disk, "Windows/System32").is_some_and(|p| p.is_dir())) {
            // Folders programs put beside those of people have none of these.
            add(System::Windows, "Windows", users, &|h| child(h, "NTUSER.DAT").is_some() || child(h, "Documents").is_some());
        } else if let Some(users) = users {
            add(System::Mac, "macOS", &users, &|h| h.join("Library").is_dir());
        }
        let name = linux_name(disk);
        // Btrfs systems keep home folders in a volume of their own.
        for homes in ["home", "@home", "@/home"] {
            add(System::Linux, &name, &disk.join(homes), &linux_home);
        }
        add(System::Linux, "FavorOS", &disk.join("drive_c/Users"), &linux_home);
        // A partition with home folders only.
        if !disk.join("usr").exists() && !disk.join("@").exists() {
            add(System::Linux, "Linux", disk, &linux_home);
        }
    }
    out
}

/// A copy of a home folder somewhere, or a folder that holds a whole disk.
pub fn chosen(dir: &Path, me: &Path) -> Vec<Source> {
    let inside = sources(&[dir.to_path_buf()], me);
    if !inside.is_empty() {
        return inside;
    }
    let (system, called) = if child(dir, "AppData").is_some() || child(dir, "NTUSER.DAT").is_some() {
        (System::Windows, "Windows")
    } else if dir.join("Library").is_dir() {
        (System::Mac, "macOS")
    } else {
        (System::Linux, "")
    };
    let name = dir.file_name().map_or_else(|| dir.display().to_string(), |n| n.to_string_lossy().into_owned());
    // Without the system there is no name for it, so the folder's own is used.
    let called = if called.is_empty() { name.clone() } else { called.to_string() };
    vec![Source { system, called, disk: dir.parent().unwrap_or(dir).into(), name, home: dir.into() }]
}

/// Where `user-dirs.dirs` of `home` puts a folder. `$HOME` is `home`; a full path is one of the
/// system that wrote it.
fn set_folder(home: &Path, key: &str, full: bool) -> Option<PathBuf> {
    let t = fs::read_to_string(home.join(".config/user-dirs.dirs")).ok()?;
    let v = t.lines().find_map(|l| l.trim().strip_prefix(key)?.strip_prefix('='))?.trim().trim_matches('"').to_string();
    let p = v.strip_prefix("$HOME/").map(|r| home.join(r)).or_else(|| (full && v.starts_with('/')).then(|| PathBuf::from(&v)))?;
    // "$HOME/" alone means the person has no such folder.
    (p != home).then_some(p)
}

/// The name of a folder everybody has: in `user-dirs.dirs` and by itself.
fn usual(part: Part) -> Option<(&'static str, &'static str)> {
    Some(match part {
        Part::Documents => ("XDG_DOCUMENTS_DIR", "Documents"),
        Part::Pictures => ("XDG_PICTURES_DIR", "Pictures"),
        Part::Music => ("XDG_MUSIC_DIR", "Music"),
        Part::Videos => ("XDG_VIDEOS_DIR", "Videos"),
        Part::Downloads => ("XDG_DOWNLOAD_DIR", "Downloads"),
        Part::Desktop => ("XDG_DESKTOP_DIR", "Desktop"),
        _ => return None,
    })
}

/// The person's own folders here: `user-dirs.dirs`, else the usual names.
pub fn own_folder(home: &Path, part: Part) -> PathBuf {
    if let Some((key, name)) = usual(part) {
        return set_folder(home, key, true).unwrap_or_else(|| home.join(name));
    }
    match part {
        Part::Photos => own_folder(home, Part::Pictures).join("Photos"),
        Part::OneDrive => home.join("OneDrive"),
        Part::ICloud => home.join("iCloud Drive"),
        Part::Fonts => home.join(".local/share/fonts/From another computer"),
        Part::WindowsFonts => home.join(".local/share/fonts/Windows"),
        _ => home.into(),
    }
}

/// The same folder of the other person.
fn their_folder(src: &Source, part: Part) -> Option<PathBuf> {
    let (key, name) = usual(part)?;
    let p = match src.system {
        System::Mac if part == Part::Videos => child(&src.home, "Movies"),
        System::Linux => set_folder(&src.home, key, false).filter(|p| p.is_dir()).or_else(|| child(&src.home, name)),
        _ => child(&src.home, name),
    };
    p.filter(|p| p.is_dir() && fs::symlink_metadata(p).is_ok_and(|m| !m.is_symlink()))
}

/// Folders of one part, all that exist.
pub fn trees(src: &Source, part: Part, home: &Path) -> Vec<Tree> {
    let to = own_folder(home, part);
    let mac = src.system == System::Mac;
    let tree = |from: PathBuf| Tree { from, to: to.clone(), mac, ..Tree::default() };
    let at = |p: &str| below(&src.home, p).filter(|p| p.is_dir());
    let mut out: Vec<Tree> = match part {
        Part::Photos => their_folder(src, Part::Pictures)
            .map(|p| folders(&p))
            .into_iter()
            .flatten()
            .filter(|(n, _)| n.ends_with(".photoslibrary"))
            .map(|(_, p)| Tree { photos: true, ..tree(p) })
            .collect(),
        Part::Saves => SAVES.iter().filter(|(s, ..)| *s == src.system).filter_map(|(_, from, to)| Some(Tree { to: home.join(to), ..tree(at(from)?) })).collect(),
        Part::Fonts => {
            let places: &[&str] = match src.system {
                System::Windows => &["AppData/Local/Microsoft/Windows/Fonts"],
                System::Mac => &["Library/Fonts"],
                System::Linux => &[".local/share/fonts", ".fonts"],
            };
            places.iter().filter_map(|p| at(p)).map(|p| Tree { only_fonts: true, ..tree(p) }).collect()
        }
        Part::WindowsFonts if src.system == System::Windows => below(&src.disk, "Windows/Fonts").map(|p| Tree { only_fonts: true, ..tree(p) }).into_iter().collect(),
        Part::ICloud if mac => at("Library/Mobile Documents/com~apple~CloudDocs").map(tree).into_iter().collect(),
        Part::Rest => {
            let mut without: Vec<OsString> = NOT_OWN.iter().map(OsString::from).collect();
            without.extend(one_drives(&src.home).iter().filter_map(|d| d.file_name().map(OsStr::to_os_string)));
            for p in Part::ALL {
                // A folder inside another one, like Documents/Pictures, goes with that one.
                without.extend(their_folder(src, p).and_then(|d| d.strip_prefix(&src.home).ok()?.iter().next().map(OsStr::to_os_string)));
            }
            without.sort();
            without.dedup();
            vec![Tree { without, only_visible: true, ..tree(src.home.clone()) }]
        }
        _ => their_folder(src, part).map(tree).into_iter().collect(),
    };
    for drive in one_drives(&src.home) {
        let kept: HashSet<OsString> = KEPT_IN_ONEDRIVE
            .iter()
            .flat_map(|(p, names)| names.iter().filter_map(|n| child(&drive, n)).map(move |d| (*p, d)))
            .filter(|(p, d)| {
                if *p == part {
                    out.push(tree(d.clone()));
                }
                true
            })
            .filter_map(|(_, d)| d.file_name().map(OsStr::to_os_string))
            .collect();
        if part == Part::OneDrive {
            let mut without: Vec<OsString> = kept.into_iter().collect();
            without.sort();
            out.push(Tree { without, ..tree(drive) });
        }
    }
    out.dedup_by(|a, b| a.from == b.from);
    out
}

/// "OneDrive", "OneDrive - Company".
fn one_drives(home: &Path) -> Vec<PathBuf> {
    folders(home).into_iter().map(|(_, p)| p).filter(|p| p.file_name().unwrap_or_default().as_bytes().to_ascii_lowercase().starts_with(b"onedrive")).collect()
}

/// A partition of another system that is not open here.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Closed {
    pub device: PathBuf,
    pub label: String,
    pub kind: String,
}

/// Why nobody is seen although a disk may be there.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Hint {
    Nothing,
    /// It could not be opened.
    NotOpened,
    /// Encrypted by BitLocker.
    BitLocker,
    /// Encrypted by a Linux.
    Luks,
}

/// Partitions with files that are not mounted, and those that are encrypted. From
/// `lsblk --json -b -o PATH,FSTYPE,LABEL,PARTLABEL,PARTTYPE,SIZE,MOUNTPOINTS`.
pub fn closed(lsblk: &str) -> (Vec<Closed>, Hint) {
    fn walk(v: &serde_json::Value, out: &mut Vec<Closed>, hint: &mut Hint) {
        let text = |k: &str| v[k].as_str().unwrap_or("").to_string();
        let kind = text("fstype").to_lowercase();
        let size = v["size"].as_u64().or_else(|| v["size"].as_str()?.parse().ok()).unwrap_or(0);
        let mounted = v["mountpoints"].as_array().is_some_and(|m| m.iter().any(|p| p.is_string()));
        let open = v["children"].as_array().is_some_and(|c| !c.is_empty());
        match kind.as_str() {
            "bitlocker" if !open => *hint = Hint::BitLocker,
            "crypto_luks" if !open => *hint = Hint::Luks,
            // Smaller ones are for the start and recovery of the system.
            "ntfs" | "apfs" | "hfsplus" | "ext4" | "ext3" | "btrfs" | "xfs" | "f2fs" if !mounted && !open && size > 5 << 30 => {
                out.push(Closed { device: text("path").into(), label: text("label"), kind });
            }
            _ => {}
        }
        let parts = || v["children"].as_array().into_iter().flatten();
        let android = favor_fileops::firmware::android_drive(parts().filter_map(|c| c["partlabel"].as_str()));
        for c in parts() {
            let of = |k: &str| c[k].as_str().unwrap_or("");
            if !(android && favor_fileops::firmware::devices_own(of("partlabel"), of("parttype"))) {
                walk(c, out, hint);
            }
        }
    }
    let (mut out, mut hint) = (Vec::new(), Hint::Nothing);
    if let Ok(v) = serde_json::from_str::<serde_json::Value>(lsblk) {
        for d in v["blockdevices"].as_array().into_iter().flatten() {
            walk(d, &mut out, &mut hint);
        }
    }
    // A partition of an array is listed under each of its disks.
    let mut seen = HashSet::new();
    out.retain(|c| seen.insert(c.device.clone()));
    (out, hint)
}

/// Programs of that system which the App Store has too: (what its folder or file is called, name).
const KNOWN: &[(&str, &str)] = &[
    ("7-zip", "PeaZip"),
    ("audacity", "Audacity"),
    ("blender foundation", "Blender"),
    ("blender", "Blender"),
    ("brave-browser", "Brave"),
    ("brave browser", "Brave"),
    ("google-chrome", "Google Chrome"),
    ("google chrome", "Google Chrome"),
    ("chrome", "Google Chrome"),
    ("discord", "Discord"),
    ("gimp", "GIMP"),
    ("handbrake", "HandBrake"),
    ("inkscape", "Inkscape"),
    ("krita", "Krita"),
    ("libreoffice", "LibreOffice"),
    ("startcenter", "LibreOffice"),
    ("microsoft vs code", "Visual Studio Code"),
    ("visual studio code", "Visual Studio Code"),
    ("code", "Visual Studio Code"),
    ("mozilla thunderbird", "Thunderbird"),
    ("thunderbird", "Thunderbird"),
    ("obs-studio", "OBS Studio"),
    ("obsproject", "OBS Studio"),
    ("obs", "OBS Studio"),
    ("obsidian", "Obsidian"),
    ("qbittorrent", "qBittorrent"),
    ("signal-desktop", "Signal"),
    ("signal", "Signal"),
    ("slack", "Slack"),
    ("spotify", "Spotify"),
    ("steam", "Steam"),
    ("telegram desktop", "Telegram"),
    ("telegram", "Telegram"),
    ("videolan", "VLC"),
    ("vlc", "VLC"),
    ("viber", "Viber"),
    ("zoom.us", "Zoom"),
    ("zoom", "Zoom"),
];

pub fn known_programs(src: &Source) -> Vec<&'static str> {
    let (disk, home) = (&src.disk, &src.home);
    let places = match src.system {
        System::Windows => vec![
            child(disk, "Program Files"),
            child(disk, "Program Files (x86)"),
            below(disk, "Program Files/Google"),
            below(disk, "Program Files/BraveSoftware"),
            below(home, "AppData/Local"),
            below(home, "AppData/Local/Programs"),
            below(home, "AppData/Roaming"),
        ],
        System::Mac => vec![child(disk, "Applications"), child(home, "Applications")],
        System::Linux => ["", "@", "root"]
            .iter()
            .flat_map(|r| ["usr/share/applications", "var/lib/flatpak/exports/share/applications", "var/lib/snapd/desktop/applications"].map(|p| Some(disk.join(r).join(p))))
            .chain([Some(home.join(".local/share/applications")), Some(home.join(".local/share/flatpak/exports/share/applications"))])
            .collect(),
    };
    let mut out: Vec<&'static str> = Vec::new();
    for e in places.into_iter().flatten().filter_map(|p| fs::read_dir(p).ok()).flatten().flatten() {
        let file = e.file_name().to_string_lossy().to_lowercase();
        let n = match src.system {
            System::Windows => file.as_str(),
            System::Mac => file.strip_suffix(".app").unwrap_or(""),
            // "org.videolan.VLC.desktop", "slack_slack.desktop"
            System::Linux => file.strip_suffix(".desktop").and_then(|n| n.rsplit(['.', '_']).next()).unwrap_or(""),
        };
        // "GIMP 2", "Inkscape 1.3": the name and a version.
        let hit = KNOWN.iter().find(|(k, _)| n.strip_prefix(k).is_some_and(|r| r.is_empty() || r.starts_with([' ', '_'])));
        if let Some((_, name)) = hit.filter(|(_, n)| !out.contains(n)) {
            out.push(name);
        }
    }
    out.sort_unstable();
    out
}

#[cfg(test)]
pub mod tests {
    use super::*;

    pub fn put(p: PathBuf, text: &[u8]) {
        fs::create_dir_all(p.parent().unwrap()).unwrap();
        fs::write(p, text).unwrap();
    }

    /// A small Windows disk.
    pub fn windows(root: &Path) -> Source {
        fs::create_dir_all(root.join("WINDOWS/system32")).unwrap();
        let u = root.join("Users/Алекс O'Neil");
        put(u.join("NTUSER.DAT"), b"x");
        put(u.join("Documents/resume.docx"), b"hello");
        put(u.join("Documents/desktop.ini"), b"[x]");
        put(root.join("Users/Public/Documents/a.txt"), b"x");
        put(root.join("Users/svc/readme.txt"), b"x");
        Source { system: System::Windows, called: "Windows".into(), disk: root.into(), name: "Алекс O'Neil".into(), home: u }
    }

    /// A small disk of a Mac.
    pub fn mac(root: &Path) -> Source {
        let u = root.join("Users/anna");
        put(u.join("Library/Preferences/x.plist"), b"x");
        put(u.join("Documents/letter.pages"), b"hello");
        put(u.join("Documents/.DS_Store"), b"x");
        put(u.join("Movies/trip.mov"), b"film");
        put(u.join("Projects/app/main.swift"), b"x");
        put(u.join("Library/Mobile Documents/com~apple~CloudDocs/plan.txt"), b"x");
        put(u.join(".zshrc"), b"x");
        fs::create_dir_all(root.join("Users/Shared")).unwrap();
        fs::create_dir_all(root.join("Applications/Google Chrome.app")).unwrap();
        fs::create_dir_all(root.join("Applications/zoom.us.app")).unwrap();
        Source { system: System::Mac, called: "macOS".into(), disk: root.into(), name: "anna".into(), home: u }
    }

    /// A small disk of a Linux.
    pub fn linux(root: &Path) -> Source {
        put(root.join("usr/lib/os-release"), b"NAME=\"Ubuntu\"\nID=ubuntu\n");
        let u = root.join("home/ira");
        put(u.join(".bashrc"), b"x");
        put(u.join(".config/user-dirs.dirs"), "XDG_DOCUMENTS_DIR=\"$HOME/Документы\"\nXDG_VIDEOS_DIR=\"/home/ira/Films\"\n".as_bytes());
        put(u.join("Документы/a.odt"), b"hello");
        put(u.join("src/main.rs"), b"x");
        put(u.join("todo.txt"), b"x");
        put(u.join(".minecraft/saves/World/level.dat"), b"x");
        put(root.join("usr/share/applications/org.videolan.VLC.desktop"), b"x");
        put(root.join("var/lib/snapd/desktop/applications/slack_slack.desktop"), b"x");
        Source { system: System::Linux, called: "Ubuntu".into(), disk: root.into(), name: "ira".into(), home: u }
    }

    fn nowhere() -> &'static Path {
        Path::new("/nonexistent")
    }

    #[test]
    fn people_of_a_mac_and_of_linux() {
        let (t, d) = (tempfile::tempdir().unwrap(), tempfile::tempdir().unwrap());
        let (m, l) = (mac(t.path()), linux(d.path()));
        assert_eq!(sources(&[t.path().into(), d.path().into()], nowhere()), vec![m.clone(), l.clone()]);
        // The person's own folder is not another one.
        assert!(sources(&[d.path().into()], &l.home).is_empty());
        assert_eq!(known_programs(&m), vec!["Google Chrome", "Zoom"]);
        assert_eq!(known_programs(&l), vec!["Slack", "VLC"]);
        let home = tempfile::tempdir().unwrap();
        let from = |s: &Source, p| trees(s, p, home.path()).into_iter().map(|t| (t.from.strip_prefix(&s.home).unwrap().to_path_buf(), t.to.strip_prefix(home.path()).unwrap().to_path_buf())).collect::<Vec<_>>();
        let pair = |a: &str, b: &str| vec![(PathBuf::from(a), PathBuf::from(b))];
        assert_eq!(from(&m, Part::Videos), pair("Movies", "Videos"));
        assert_eq!(from(&m, Part::ICloud), pair("Library/Mobile Documents/com~apple~CloudDocs", "iCloud Drive"));
        assert_eq!(from(&l, Part::Documents), pair("Документы", "Documents"));
        assert_eq!(from(&l, Part::Saves), pair(".minecraft/saves", ".minecraft/saves"));
        // A full path belongs to that system, not to this one.
        assert!(from(&l, Part::Videos).is_empty());
        let rest = &trees(&l, Part::Rest, home.path())[0];
        assert!(rest.only_visible && rest.without.contains(&OsString::from("Документы")) && !rest.without.contains(&OsString::from("src")));
    }

    #[test]
    fn homes_in_other_places() {
        let t = tempfile::tempdir().unwrap();
        put(t.path().join("@home/oleg/.profile"), b"x");
        put(t.path().join("@/etc/os-release"), b"NAME=openSUSE\n");
        put(t.path().join("drive_c/Users/kate/.config/x"), b"x");
        put(t.path().join("drive_c/Users/Public/x"), b"x");
        let s = sources(&[t.path().into()], nowhere());
        assert_eq!(s.iter().map(|s| (s.called.as_str(), s.name.as_str())).collect::<Vec<_>>(), vec![("openSUSE", "oleg"), ("FavorOS", "kate")]);
        // A partition with home folders only.
        let d = tempfile::tempdir().unwrap();
        put(d.path().join("ira/.bashrc"), b"x");
        put(d.path().join("lost+found/x"), b"x");
        put(d.path().join("Films/x"), b"x");
        assert_eq!(sources(&[d.path().into()], nowhere()).iter().map(|s| s.name.as_str()).collect::<Vec<_>>(), vec!["ira"]);
    }

    #[test]
    fn a_folder_chosen_by_hand() {
        let t = tempfile::tempdir().unwrap();
        put(t.path().join("Anna/Library/x"), b"x");
        put(t.path().join("Anna/Pictures/x.jpg"), b"x");
        put(t.path().join("Backup/Documents/x"), b"x");
        let s = chosen(&t.path().join("Anna"), nowhere());
        assert_eq!((s.len(), s[0].system, s[0].called.as_str()), (1, System::Mac, "macOS"));
        assert_eq!(chosen(&t.path().join("Backup"), nowhere())[0].called, "Backup");
        // A folder that holds a whole disk.
        let d = tempfile::tempdir().unwrap();
        let w = windows(d.path());
        assert_eq!(chosen(d.path(), nowhere()), vec![w]);
    }

    #[test]
    fn people_are_found_whatever_the_case_of_the_names() {
        let t = tempfile::tempdir().unwrap();
        let s = windows(t.path());
        assert_eq!(sources(&[t.path().into(), "/nonexistent".into()], nowhere()), vec![s]);
        // A drive without Windows.
        let d = tempfile::tempdir().unwrap();
        put(d.path().join("Users/Alex/Documents/a"), b"x");
        assert!(sources(&[d.path().into()], nowhere()).is_empty());
    }

    #[test]
    fn drives_with_strange_names() {
        let m = b"30 1 8:1 / / rw - ext4 /dev/sda1 rw\n40 30 8:17 / /run/media/My\\040Disk rw - ntfs3 /dev/sdb1 rw\n\
                  41 30 8:18 / /run/media/\xffx\\134y rw - ntfs3 /dev/sdb2 rw\n42 30 0:1 / /mnt rw - tmpfs none rw\n";
        assert_eq!(mounts(m), vec![PathBuf::from("/run/media/My Disk"), PathBuf::from(OsString::from_vec(b"/run/media/\xffx\\y".to_vec()))]);
    }

    #[test]
    fn folders_moved_into_onedrive_are_found_once() {
        let t = tempfile::tempdir().unwrap();
        let s = windows(t.path());
        put(s.home.join("OneDrive/Документы/plan.txt"), b"x");
        put(s.home.join("OneDrive/Projects/x.txt"), b"x");
        let home = tempfile::tempdir().unwrap();
        put(home.path().join(".config/user-dirs.dirs"), "XDG_DOCUMENTS_DIR=\"$HOME/Мои документы\"\nXDG_MUSIC_DIR=\"$HOME/\"\n".as_bytes());
        let d = trees(&s, Part::Documents, home.path());
        assert_eq!(d.iter().map(|t| t.from.clone()).collect::<Vec<_>>(), vec![s.home.join("Documents"), s.home.join("OneDrive/Документы")]);
        assert_eq!(d[0].to, home.path().join("Мои документы"));
        assert_eq!(own_folder(home.path(), Part::Music), home.path().join("Music"));
        let o = trees(&s, Part::OneDrive, home.path());
        assert_eq!((o.len(), o[0].without.clone()), (1, vec![OsString::from("Документы")]));
        assert!(trees(&s, Part::Videos, home.path()).is_empty());
    }

    #[test]
    fn disks_that_are_not_open() {
        let one = |inner: &str| format!(r#"{{"blockdevices":[{{"path":"/dev/sda","fstype":null,"size":500,"mountpoints":[null],"children":[{inner}]}}]}}"#);
        let of = |inner: &str| closed(&one(inner));
        assert_eq!(of(r#"{"fstype":"BitLocker","size":500000000000,"mountpoints":[null]}"#), (vec![], Hint::BitLocker));
        assert_eq!(of(r#"{"fstype":"crypto_LUKS","size":500000000000,"mountpoints":[null]}"#), (vec![], Hint::Luks));
        let mac = Closed { device: "/dev/sda2".into(), label: String::new(), kind: "apfs".into() };
        assert_eq!(of(r#"{"path":"/dev/sda2","fstype":"apfs","label":null,"size":500000000000,"mountpoints":[null]}"#), (vec![mac], Hint::Nothing));
        assert_eq!(of(r#"{"path":"/dev/sda1","fstype":"ntfs","size":500000000,"mountpoints":[null]}"#), (vec![], Hint::Nothing));
        assert_eq!(of(r#"{"path":"/dev/sda1","fstype":"ntfs","size":500000000000,"mountpoints":["/run/media/C"]}"#), (vec![], Hint::Nothing));
        // The storage of an Android tablet: only the system somebody put beside Android.
        let tablet = [("sda1", "persist", ""), ("sda2", "dataext_a", "a0f09a3a-2626-591d-9933-ed779b664cef"), ("sda3", "super", ""), ("sda4", "ubuntu", "0fc63daf-8483-4772-8e79-3d69d8477de4")]
            .map(|(d, l, t)| format!(r#"{{"path":"/dev/{d}","fstype":"ext4","label":null,"partlabel":"{l}","parttype":"{t}","size":500000000000,"mountpoints":[null]}}"#))
            .join(",");
        assert_eq!(of(&tablet).0.iter().map(|c| c.device.clone()).collect::<Vec<_>>(), [PathBuf::from("/dev/sda4")]);
        assert_eq!(closed("nonsense"), (vec![], Hint::Nothing));
    }

    #[test]
    fn programs_the_store_has_too() {
        let t = tempfile::tempdir().unwrap();
        let s = windows(t.path());
        for d in ["Program Files/VideoLAN", "Program Files/GIMP 2", "Program Files/Steamworks Tool", "Program Files (x86)/Steam", "Program Files/Google/Chrome"] {
            fs::create_dir_all(t.path().join(d)).unwrap();
        }
        assert_eq!(known_programs(&s), vec!["GIMP", "Google Chrome", "Steam", "VLC"]);
    }
}
