//! What can move and what cannot: programs of the menu, games, stores, the person's folders.

use std::collections::BTreeSet;
use std::fs;
use std::path::{Component, Path, PathBuf};

use favor_config::{away, tr};
use favor_sysroot::{parse_lnk, WinSysroot};

use crate::person::{Place, FOLDERS, GAMES, PROGRAMS, SYSTEM};

/// Something that moves as a whole.
#[derive(Debug, Clone, PartialEq)]
pub struct Thing {
    /// `dir:<path>`, `steam:<number>`, `flathub`, `box:<name>`, `android`, `folder:<name>`.
    pub id: String,
    pub title: String,
    /// Where it is looked for; empty for Steam.
    pub home: PathBuf,
    pub class: &'static str,
}

impl Thing {
    /// Many programs live in it, or the person's desktop needs it all the time.
    pub fn shared(&self) -> bool {
        self.id == "flathub" || self.class == SYSTEM
    }

    /// Its name on another disk.
    pub fn file_name(&self) -> String {
        match self.id.split_once(':') {
            Some(("box", b)) => format!("box-{b}"),
            _ if self.id == "android" => format!("android-{}", self.home.ancestors().nth(2).and_then(Path::file_name).unwrap_or_default().to_string_lossy()),
            _ if self.id == "flathub" => "Flathub".into(),
            _ => self.home.file_name().unwrap_or_default().to_string_lossy().into_owned(),
        }
    }

    /// The disk it is on when that one is not connected.
    pub fn away(&self) -> Option<String> {
        away::link(&self.home).map(|(_, d)| d)
    }
}

/// Folders of drive C: that hold programs, each in a folder of its own.
const SHELVES: [&str; 5] = ["Program Files", "Program Files (x86)", "XboxGames", "Users/*/AppData/Local/Programs", "Program Files/Epic Games"];

/// Parts of Windows and folders of other owners.
const NOT_PROGRAMS: [&str; 17] = [
    "common files", "internet explorer", "linux", "windowsapps", "windows media player", "windows nt", "windows", "users", "programdata", "favoros", "$recycle.bin", "program files",
    "program files (x86)", "xboxgames", "microsoft", "reference assemblies", "powershell",
];

/// The folder of the Windows program whose `.exe` is `exe`, on drive C:.
pub fn windows_folder(drive_c: &Path, exe: &Path) -> Option<PathBuf> {
    let rel = exe.strip_prefix(drive_c).ok()?;
    let parts: Vec<String> = rel
        .components()
        .map(|c| match c {
            Component::Normal(n) => Some(n.to_string_lossy().into_owned()),
            _ => None,
        })
        .collect::<Option<_>>()?;
    let lower: Vec<String> = parts.iter().map(|p| p.to_lowercase()).collect();
    let on = |shelf: &str| {
        let shelf: Vec<&str> = shelf.split('/').collect();
        (parts.len() > shelf.len() + 1 && shelf.iter().zip(&lower).all(|(s, p)| *s == "*" || s.to_lowercase() == *p)).then_some(shelf.len())
    };
    let depth = SHELVES.iter().filter_map(|s| on(s)).max().unwrap_or(0);
    // Straight on drive C:, in a folder of its own.
    if parts.len() < depth + 2 || NOT_PROGRAMS.contains(&lower[depth].as_str()) {
        return None;
    }
    let folder = parts[..=depth].iter().fold(drive_c.to_path_buf(), |p, n| p.join(n));
    // A maker's folder with several programs: only this one, if it has a folder of its own.
    if depth > 0 && parts.len() > depth + 2 && !folder.is_symlink() {
        let inside: Vec<_> = fs::read_dir(&folder).into_iter().flatten().flatten().collect();
        let folders = inside.iter().filter(|e| e.path().is_dir()).count();
        if folders > 1 && folders == inside.len() {
            return Some(folder.join(&parts[depth + 1]));
        }
    }
    Some(folder)
}

/// `C:\Games\x.exe` as a path here, also when the disk it is on is not connected.
pub fn windows_path(drive_c: &Path, win: &str) -> Option<PathBuf> {
    let rest = win.trim_matches('"').strip_prefix(['C', 'c'])?.strip_prefix(':')?;
    let parts = rest.split(['\\', '/']).filter(|p| !p.is_empty());
    let mut at = drive_c.to_path_buf();
    for p in parts {
        let exact = at.join(p);
        // Where the file system tells the letters apart, the name as it is there.
        let there = if exact.symlink_metadata().is_ok() {
            None
        } else {
            fs::read_dir(&at).ok().and_then(|d| d.flatten().find(|e| e.file_name().to_string_lossy().eq_ignore_ascii_case(p))).map(|e| e.path())
        };
        at = there.unwrap_or(exact);
    }
    Some(at)
}

pub fn together(what: &str) -> String {
    tr!("Программы {} делят общие файлы и переносятся все вместе: Настройки → Память", "Programs from {} share files and move all together: Settings → Storage", "Програми {} мають спільні файли й переносяться всі разом: Налаштування → Пам'ять", what)
}

fn value<'a>(text: &'a str, key: &str) -> Option<&'a str> {
    let main = text.split("\n[").next()?;
    main.lines().find_map(|l| l.trim().strip_prefix(key)?.trim_start().strip_prefix('=')).map(str::trim)
}

/// What the program of a menu entry moves as, or why it does not move.
pub fn of_entry(place: &Place, file: &Path, text: &str) -> Result<Thing, String> {
    let title = value(text, "Name").unwrap_or_default().to_string();
    let exec = value(text, "Exec").unwrap_or_default();
    let argv = favor_fileops::apps::expand_exec_standalone(exec).map(|(p, a)| [vec![p], a].concat()).unwrap_or_default();
    let game = value(text, "Categories").is_some_and(|c| c.split(';').any(|c| c == "Game"));
    if let Some(id) = argv.iter().find_map(|a| a.strip_prefix("steam://rungameid/")) {
        return Ok(Thing { id: format!("steam:{id}"), title, home: PathBuf::new(), class: GAMES });
    }
    if value(text, "X-FavorAndroid").is_some() {
        return Err(together("Android"));
    }
    if let Some(b) = value(text, "X-FavorBox") {
        return Err(together(favor_config::versions::place_name(b)));
    }
    if value(text, "X-Flatpak").is_some() || file.to_string_lossy().contains("/flatpak/exports/") {
        return Err(together("Flathub"));
    }
    let c = place.drive_c();
    if let Some(id) = value(text, "X-FavorOS-XboxGame") {
        return dir(title, c.join("XboxGames").join(id.to_uppercase()), GAMES);
    }
    let program = argv.first().map(String::as_str).unwrap_or_default();
    // Entries of the Windows layer, and those Wine itself makes: `env … wine C:\\…\\x.lnk`.
    if let Some(at) = argv.iter().position(|a| ["favor-win", "wine"].contains(&a.rsplit('/').next().unwrap_or_default())) {
        let starts = |a: &&String| [".exe", ".lnk", ".bat", ".msi"].iter().any(|e| a.to_lowercase().ends_with(e));
        let exe = argv[at + 1..].iter().find(starts).and_then(|t| windows_exe(&c, t));
        let Some(exe) = exe else { return Err(tr!("Не видно, в какой папке живёт программа", "The folder of the program is not known", "Не видно, у якій теці живе програма")) };
        if !exe.starts_with(&c) {
            return Err(tr!("Установщик сам положил программу на этот диск, и Windows помнит её путь", "The installer itself put the program on this disk, and Windows remembers the path", "Інсталятор сам поклав програму на цей диск, і Windows пам'ятає її шлях"));
        }
        let folder = windows_folder(&c, &exe).ok_or_else(part_of_windows)?;
        let games = ["XboxGames", "Epic Games"].iter().any(|g| folder.parent().is_some_and(|p| p.ends_with(g)));
        return dir(title, folder, if game || games { GAMES } else { PROGRAMS });
    }
    let exe = PathBuf::from(program);
    if exe.starts_with(&place.home) || exe.starts_with("/home") {
        // A game in a folder of its own, else the file alone, as an AppImage is.
        let games = place.home.join("Games");
        if let Some(Component::Normal(own)) = exe.strip_prefix(&games).ok().and_then(|r| r.components().next()) {
            if games.join(own) != exe {
                return dir(title, games.join(own), GAMES);
            }
        }
        if exe.extension().is_some_and(|e| e.eq_ignore_ascii_case("appimage")) {
            return dir(title, exe, if game { GAMES } else { PROGRAMS });
        }
        return Err(tr!("Не видно, в какой папке живёт программа", "The folder of the program is not known", "Не видно, у якій теці живе програма"));
    }
    Err(tr!("Система", "System", "Система"))
}

fn part_of_windows() -> String {
    tr!("Часть Windows: другие программы ищут её на диске C:", "A part of Windows: other programs look for it on drive C:", "Частина Windows: інші програми шукають її на диску C:")
}

fn dir(title: String, home: PathBuf, class: &'static str) -> Result<Thing, String> {
    // Beside a folder that moved: it is on that disk with everything in it.
    if let Some(up) = home.parent().filter(|p| p.exists()) {
        let real = fs::canonicalize(up).unwrap_or_default();
        if real != *up && away::disk_name(&real).is_some() {
            let name = fs::canonicalize(up).ok().and_then(|r| r.file_name().map(|n| n.to_string_lossy().into_owned())).unwrap_or_default();
            return Err(tr!("Переносится вместе с папкой «{}»", "Moves together with the folder “{}”", "Переноситься разом із текою «{}»", name));
        }
    }
    if fs::symlink_metadata(&home).is_err() {
        return Err(tr!("Не видно, в какой папке живёт программа", "The folder of the program is not known", "Не видно, у якій теці живе програма"));
    }
    Ok(Thing { id: format!("dir:{}", home.display()), title, home, class })
}

/// The `.exe` a menu entry or a shortcut leads to.
fn windows_exe(drive_c: &Path, target: &str) -> Option<PathBuf> {
    let path = if target.starts_with('/') { PathBuf::from(target) } else { windows_path(drive_c, target)? };
    if !path.extension().is_some_and(|e| e.eq_ignore_ascii_case("lnk")) {
        return Some(path);
    }
    let lnk = parse_lnk(&fs::read(&path).ok()?)?;
    let sys = WinSysroot::new(drive_c.parent()?, "User");
    sys.resolve_lnk_target(&path, &lnk).or_else(|| windows_path(drive_c, &lnk.target_path?))
}

/// The disk a Windows program is on when that one is not connected: `target` as it is opened, a
/// shortcut too.
pub fn windows_away(drive_c: &Path, target: &str) -> Option<(String, String)> {
    let exe = windows_exe(drive_c, target)?;
    let (at, disk) = away::link(&exe)?;
    Some((disk, at.file_name()?.to_string_lossy().into_owned()))
}

/// Menu entries of the person.
fn entries(place: &Place) -> Vec<(PathBuf, String)> {
    fn walk(dir: &Path, depth: u8, out: &mut Vec<(PathBuf, String)>) {
        for e in fs::read_dir(dir).into_iter().flatten().flatten() {
            let p = e.path();
            if p.is_dir() && depth < 4 {
                walk(&p, depth + 1, out);
            } else if p.extension().is_some_and(|x| x == "desktop") {
                out.extend(fs::read_to_string(&p).ok().map(|t| (p, t)));
            }
        }
    }
    let mut out = Vec::new();
    walk(&place.home.join(".local/share/applications"), 0, &mut out);
    out.sort();
    out
}

/// Programs and games with a folder of their own, each once.
pub fn programs(place: &Place) -> Vec<Thing> {
    let mut seen = BTreeSet::new();
    let all = entries(place).into_iter().filter_map(|(p, t)| of_entry(place, &p, &t).ok());
    let mut out: Vec<Thing> = all.filter(|t| !t.home.as_os_str().is_empty() && seen.insert(t.home.clone())).collect();
    // Games the launchers keep without a menu entry.
    let c = place.drive_c();
    for shelf in [place.home.join("Games"), place.home.join("Games/Heroic"), c.join("XboxGames"), c.join("Program Files/Epic Games")] {
        for e in fs::read_dir(&shelf).into_iter().flatten().flatten() {
            let name = e.file_name().to_string_lossy().into_owned();
            if name.starts_with('.') || ["Heroic", "Launcher", "DirectXRedist", "XboxGames"].contains(&name.as_str()) || e.path().is_file() || !seen.insert(e.path()) {
                continue;
            }
            out.extend(dir(name, e.path(), GAMES));
        }
    }
    out
}

/// The stores whose programs share files, those that are here.
pub fn stores(place: &Place) -> Vec<Thing> {
    let mut out = Vec::new();
    let linux = place.drive_c().join("Program Files/Linux");
    if linux.symlink_metadata().is_ok() {
        out.push(Thing { id: "flathub".into(), title: "Flathub".into(), home: linux, class: PROGRAMS });
    }
    for b in ["ubuntu", "debian", "fedora", "arch", "x86ubuntu", "x86fedora", "x86arch"] {
        let home = place.root.join("boxes").join(b);
        if home.join("rootfs/etc/os-release").exists() || home.is_symlink() {
            out.push(Thing { id: format!("box:{b}"), title: favor_config::versions::place_name(b).to_string(), home, class: SYSTEM });
        }
    }
    let android = place.root.join("android/users").join(&place.login).join("private/data");
    if android.symlink_metadata().is_ok() {
        out.push(Thing { id: "android".into(), title: "Android".into(), home: android, class: SYSTEM });
    }
    out
}

/// The person's folders: (id, `user-dirs.dirs` key, usual name).
pub const USER_FOLDERS: [(&str, &str, &str); 5] = [
    ("downloads", "XDG_DOWNLOAD_DIR", "Downloads"),
    ("documents", "XDG_DOCUMENTS_DIR", "Documents"),
    ("pictures", "XDG_PICTURES_DIR", "Pictures"),
    ("videos", "XDG_VIDEOS_DIR", "Videos"),
    ("music", "XDG_MUSIC_DIR", "Music"),
];

pub fn user_folder(home: &Path, key: &str, usual: &str) -> PathBuf {
    let text = fs::read_to_string(home.join(".config/user-dirs.dirs")).unwrap_or_default();
    let named = text.lines().find_map(|l| l.trim().strip_prefix(key)?.strip_prefix('=')).map(|v| v.trim().trim_matches('"'));
    let named = named.and_then(|v| match v.strip_prefix("$HOME/") {
        Some(rest) => (!rest.is_empty()).then(|| home.join(rest)),
        None => v.starts_with('/').then(|| PathBuf::from(v)),
    });
    named.filter(|p| p != home).unwrap_or_else(|| home.join(usual))
}

/// The person's folder `id` with everything in it.
pub fn folder(place: &Place, id: &str) -> Option<Thing> {
    let (_, key, usual) = USER_FOLDERS.iter().find(|f| f.0 == id)?;
    let home = user_folder(&place.home, key, usual);
    Some(Thing { id: format!("folder:{id}"), title: home.file_name()?.to_string_lossy().into_owned(), home, class: FOLDERS })
}

/// Where launchers put new games: these folders move when a disk is chosen for games.
pub fn game_folders(place: &Place) -> Vec<Thing> {
    let c = place.drive_c();
    let all = [("Games", place.home.join("Games")), ("Xbox", c.join("XboxGames")), ("Epic Games", c.join("Program Files/Epic Games"))];
    let there = all.into_iter().filter(|(n, p)| *n == "Games" || p.symlink_metadata().is_ok());
    there.map(|(title, home)| Thing { id: format!("dir:{}", home.display()), title: title.into(), home, class: GAMES }).collect()
}

/// The thing an id names; only what is really offered.
pub fn find(place: &Place, id: &str) -> Option<Thing> {
    if let Some(f) = id.strip_prefix("folder:") {
        return folder(place, f);
    }
    if id.starts_with("steam:") {
        return Some(Thing { id: id.into(), title: String::new(), home: PathBuf::new(), class: GAMES });
    }
    stores(place).into_iter().chain(programs(place)).chain(game_folders(place)).find(|t| t.id == id)
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;

    pub fn bed() -> (tempfile::TempDir, Place) {
        let t = tempfile::tempdir().unwrap();
        let top = t.path().canonicalize().unwrap();
        let place = Place { root: top.join("fav"), home: top.join("home/alex"), login: "alex".into(), owner: None };
        for d in ["drive_c/Program Files/Linux/app", "drive_c/XboxGames/9ABC", "boxes/ubuntu/rootfs/etc", "android/users/alex/private/data"] {
            fs::create_dir_all(place.root.join(d)).unwrap();
        }
        fs::write(place.root.join("boxes/ubuntu/rootfs/etc/os-release"), "").unwrap();
        fs::create_dir_all(place.home.join(".local/share/applications")).unwrap();
        fs::create_dir_all(place.home.join("Games/Rocket/bin")).unwrap();
        (t, place)
    }

    fn exe(p: &Place, rel: &str) -> PathBuf {
        let f = p.drive_c().join(rel);
        fs::create_dir_all(f.parent().unwrap()).unwrap();
        fs::write(&f, "MZ").unwrap();
        f
    }

    #[test]
    fn the_folder_of_a_windows_program() {
        let (_t, p) = bed();
        let c = p.drive_c();
        let of = |rel: &str| windows_folder(&c, &exe(&p, rel)).map(|f| f.strip_prefix(&c).unwrap().to_string_lossy().into_owned());
        assert_eq!(of("Program Files/WinBox/winbox.exe").as_deref(), Some("Program Files/WinBox"));
        assert_eq!(of("Program Files/Epic Games/Launcher/Portal/e.exe").as_deref(), Some("Program Files/Epic Games/Launcher"));
        assert_eq!(of("Users/alex/AppData/Local/Programs/Notes/n.exe").as_deref(), Some("Users/alex/AppData/Local/Programs/Notes"));
        assert_eq!(of("Fenris/EVE/eve.exe").as_deref(), Some("Fenris"));
        assert_eq!(of("Program Files/Image-Line/FL 2026/fl.exe").as_deref(), Some("Program Files/Image-Line"));
        exe(&p, "Program Files/Image-Line/Other/o.exe");
        assert_eq!(of("Program Files/Image-Line/FL 2026/fl.exe").as_deref(), Some("Program Files/Image-Line/FL 2026"));
        for no in ["Windows/system32/notepad.exe", "Program Files/Common Files/x/a.exe", "Program Files/a.exe", "a.exe", "Users/alex/Downloads/a.exe", "Program Files/Linux/app/a.exe"] {
            assert_eq!(of(no), None, "{no}");
        }
        assert_eq!(windows_path(&c, r"C:\program files\WINBOX\winbox.exe"), Some(c.join("Program Files/WinBox/winbox.exe")));
        assert_eq!(windows_path(&c, r"D:\x.exe"), None);
    }

    #[test]
    fn menu_entries_say_what_moves() {
        let (_t, p) = bed();
        let of = |body: &str| of_entry(&p, Path::new("/x.desktop"), &format!("[Desktop Entry]\nName=App\n{body}\n[Desktop Action a]\nExec=other\n"));
        let w = exe(&p, "Program Files/WinBox/winbox.exe");
        let t = of(&format!("Exec=favor-win \"{}\" %f", w.display())).unwrap();
        assert_eq!((t.home.clone(), t.class, t.file_name()), (p.drive_c().join("Program Files/WinBox"), PROGRAMS, "WinBox".to_string()));
        assert_eq!(of("Exec=favor-win xbox-game run 9abc\nX-FavorOS-XboxGame=9abc").unwrap().home, p.drive_c().join("XboxGames/9ABC"));
        assert_eq!(of("Exec=steam steam://rungameid/570").unwrap().id, "steam:570");
        assert_eq!(of(&format!("Exec=env WINEPREFIX=/x wine \"{}\"", w.display())).unwrap().home, p.drive_c().join("Program Files/WinBox"));
        let app = p.home.join("Tool.AppImage");
        fs::write(&app, "").unwrap();
        assert_eq!(of(&format!("Exec={}", app.display())).unwrap().home, app);
        assert_eq!(of(&format!("Exec={}/Games/Rocket/bin/run", p.home.display())).unwrap().home, p.home.join("Games/Rocket"));
        for no in ["Exec=flatpak run a\nX-Flatpak=a", "Exec=favor-box run ubuntu -- gimp\nX-FavorBox=ubuntu", "Exec=favor-droid x\nX-FavorAndroid=a.b", "Exec=/usr/bin/nano", "Exec=favor-win /run/media/D/a/b.exe", "Exec=/home/alex/bin/own"] {
            assert!(of(no).is_err(), "{no}");
        }
    }

    #[test]
    fn stores_and_folders() {
        let (_t, p) = bed();
        let ids: Vec<String> = stores(&p).into_iter().map(|t| t.id).collect();
        assert_eq!(ids, ["flathub", "box:ubuntu", "android"]);
        assert_eq!(find(&p, "android").unwrap().file_name(), "android-alex");
        fs::create_dir_all(p.home.join(".config")).unwrap();
        fs::write(p.home.join(".config/user-dirs.dirs"), "XDG_DOWNLOAD_DIR=\"$HOME/Загрузки\"\nXDG_MUSIC_DIR=\"$HOME/\"\n").unwrap();
        assert_eq!(folder(&p, "downloads").unwrap().home, p.home.join("Загрузки"));
        assert_eq!(folder(&p, "music").unwrap().home, p.home.join("Music"));
        assert!(programs(&p).iter().any(|t| t.home.ends_with("Games/Rocket")));
        assert!(find(&p, "dir:/etc").is_none());
    }
}
