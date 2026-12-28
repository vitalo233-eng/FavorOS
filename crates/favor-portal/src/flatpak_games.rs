//! Game launchers from Flatpak and the folders they install into. In a sandbox without the home
//! folder `~/Games` is made up in memory: the launcher finds as much room as there is memory, and
//! a game put there is gone when it closes. A folder on another disk, picked in the file dialog,
//! comes through the document portal: every read of the game takes a detour. Such programs are
//! given the real folders, those picked in the dialog too: access to them they have already.

use std::path::{Path, PathBuf};
use std::time::SystemTime;

/// What is given: the games folder and the disks.
const RULES: [(&str, &str); 2] = [("~/Games", "~/Games:create;"), ("/run/media", "/run/media;")];

/// The value of `key` in `[group]` of a keyfile.
fn value<'a>(text: &'a str, group: &str, key: &str) -> Option<&'a str> {
    let mut inside = false;
    for l in text.lines().map(str::trim) {
        if let Some(g) = l.strip_prefix('[') {
            inside = g.strip_suffix(']') == Some(group);
        } else if let Some((k, v)) = l.split_once('=').filter(|_| inside) {
            if k.trim() == key {
                return Some(v.trim());
            }
        }
    }
    None
}

fn listed(list: Option<&str>, what: impl Fn(&str) -> bool) -> bool {
    list.unwrap_or("").split(';').map(str::trim).any(what)
}

/// The program sees the real `folder` already, or the person has said what it may see of it.
fn settled(filesystems: Option<&str>, folder: &str) -> bool {
    listed(filesystems, |f| {
        let path = f.trim_start_matches('!').split(':').next().unwrap_or("");
        let above = path == "host" || (folder.starts_with('~') && matches!(path, "home" | "~"));
        above || path.strip_prefix(folder).is_some_and(|rest| rest.is_empty() || rest.starts_with('/'))
    })
}

/// A rule for a folder picked in the file dialog, unless a rule about it or a folder above it
/// is there.
fn folder_rule(filesystems: [Option<&str>; 2], home: &str, folder: &str) -> Option<String> {
    if !folder.starts_with('/') || folder.len() < 2 || folder.contains([';', ':', '\\', '\n']) {
        return None;
    }
    let covered = |f: &str| {
        let path = f.trim_start_matches('!').split(':').next().unwrap_or("");
        let path = match path {
            "host" => return true,
            "home" | "~" => home.to_string(),
            p => p.strip_prefix("~/").map_or_else(|| p.to_string(), |rest| format!("{home}/{rest}")),
        };
        path.starts_with('/') && Path::new(folder).starts_with(&path)
    };
    (!filesystems.iter().any(|f| listed(*f, covered))).then(|| format!("{folder};"))
}

/// The override of a program with the rule added; `None`: nothing to add. `desktop`: its menu
/// entry, `metadata`: what it asks for itself, `current`: the override there is, `picked`: the
/// folders it was given in the file dialog.
fn with_games(desktop: &str, metadata: &str, current: &str, home: &str, picked: &[String]) -> Option<String> {
    // Whatever downloads nothing installs no games.
    if !listed(value(desktop, "Desktop Entry", "Categories"), |c| c == "Game") || !listed(value(metadata, "Context", "shared"), |s| s == "network") {
        return None;
    }
    let own = value(current, "Context", "filesystems");
    let asked = value(metadata, "Context", "filesystems");
    let mut rules: String = RULES.iter().filter(|(folder, _)| !settled(asked, folder) && !settled(own, folder)).map(|(_, rule)| *rule).collect();
    for folder in picked {
        let so_far = rules.clone();
        rules.extend(folder_rule([asked, own], home, folder).filter(|_| folder_rule([Some(&so_far), None], home, folder).is_some()));
    }
    if rules.is_empty() {
        return None;
    }
    if own.is_none() {
        return Some(super::with_key(current, "Context", "filesystems", &rules));
    }
    let mut inside = false;
    let mut out = String::new();
    for l in current.lines() {
        let t = l.trim();
        if t.starts_with('[') {
            inside = t == "[Context]";
        }
        match t.strip_prefix("filesystems").map(str::trim_start).and_then(|r| r.strip_prefix('=')).filter(|_| inside) {
            Some(v) => out.push_str(&format!("filesystems={rules}{}\n", v.trim())),
            None => out.push_str(&format!("{l}\n")),
        }
    }
    Some(out)
}

/// Folders given to programs for writing, of `flatpak documents`: (program, folder).
fn picked_folders(list: &str) -> Vec<(String, String)> {
    let line = |l: &str| {
        let mut f = l.split('\t');
        let (folder, app, can) = (f.next()?, f.next()?, f.next()?);
        can.split(' ').any(|c| c == "write").then(|| (app.to_string(), folder.to_string()))
    };
    list.lines().filter_map(line).filter(|(_, folder)| Path::new(folder).is_dir()).collect()
}

fn documents() -> Vec<(String, String)> {
    let out = std::process::Command::new("favor-box").args(["as-user", "--", "flatpak", "documents", "--columns=origin,application,permissions"]).output();
    out.map(|o| picked_folders(&String::from_utf8_lossy(&o.stdout))).unwrap_or_default()
}

/// Looks through the programs of the Flatpak installation and adds the missing rules.
fn apply(dir: &Path, home: &str, folders: &[(String, String)]) {
    for e in std::fs::read_dir(dir.join("exports/share/applications")).into_iter().flatten().flatten() {
        let Ok(desktop) = std::fs::read_to_string(e.path()) else { continue };
        let Some(id) = value(&desktop, "Desktop Entry", "X-Flatpak").filter(|i| !i.is_empty() && !i.contains('/') && !i.starts_with('.')) else { continue };
        let Ok(metadata) = std::fs::read_to_string(dir.join("app").join(id).join("current/active/metadata")) else { continue };
        let file = dir.join("overrides").join(id);
        let current = std::fs::read_to_string(&file).unwrap_or_default();
        let picked: Vec<String> = folders.iter().filter(|(app, _)| app == id).map(|(_, f)| f.clone()).collect();
        if let Some(body) = with_games(&desktop, &metadata, &current, home, &picked) {
            let _ = std::fs::create_dir_all(dir.join("overrides"));
            if let Err(err) = std::fs::write(&file, body) {
                eprintln!("favor-portal: {}: {err}", file.display());
            }
        }
    }
}

/// Repeats [`apply`] when a program was installed, updated or removed, and when a program was
/// given a file or a folder in the file dialog.
pub struct Watch {
    dir: PathBuf,
    home: PathBuf,
    seen: [Option<SystemTime>; 2],
}

impl Watch {
    pub fn new(dir: PathBuf, home: PathBuf) -> Self {
        Self { dir, home, seen: [None; 2] }
    }

    pub fn poll(&mut self) {
        let changed = |p: PathBuf| std::fs::metadata(p).and_then(|m| m.modified()).ok();
        let given = self.home.join(".local/share/flatpak/db/documents");
        let now = [changed(self.dir.join("exports/share/applications")), changed(given)];
        if now[0].is_some() && now != self.seen {
            self.seen = now;
            let folders = if now[1].is_some() { documents() } else { Vec::new() };
            apply(&self.dir, &self.home.to_string_lossy(), &folders);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn with_games(desktop: &str, metadata: &str, current: &str) -> Option<String> {
        super::with_games(desktop, metadata, current, "/home/u", &[])
    }

    const GAME: &str = "[Desktop Entry]\nCategories=Game;\nX-Flatpak=com.example.launcher\n[Desktop Action x]\nName=x\n";
    const BOXED: &str = "[Application]\nname=com.example.launcher\n\n[Context]\nshared=ipc;network;\nfilesystems=xdg-run/tray-icon:create;xdg-data/umu:create;\n";

    #[test]
    fn a_launcher_without_the_home_folder_gets_the_games_folder() {
        let r = with_games(GAME, BOXED, "").unwrap();
        assert_eq!(r, "[Context]\nfilesystems=~/Games:create;/run/media;\n");
        assert_eq!(with_games(GAME, BOXED, &r), None);
        // The rule of 0.6.97 gets the disks added.
        assert_eq!(with_games(GAME, BOXED, "[Context]\nfilesystems=~/Games:create;\n").unwrap(), "[Context]\nfilesystems=/run/media;~/Games:create;\n");
        let more = with_games(GAME, BOXED, "[Context]\nsockets=!wayland;\nfilesystems=xdg-music:ro;\n\n[Environment]\nA=1\n").unwrap();
        assert_eq!(more, "[Context]\nsockets=!wayland;\nfilesystems=~/Games:create;/run/media;xdg-music:ro;\n\n[Environment]\nA=1\n");
    }

    #[test]
    fn a_folder_picked_in_the_dialog_is_given_as_it_is() {
        let given = |own: &str, folders: &[&str]| {
            let folders: Vec<String> = folders.iter().map(|f| f.to_string()).collect();
            super::with_games(GAME, BOXED, own, "/home/u", &folders)
        };
        let r = given("", &["/home/u/RL", "/home/u/RL/saves", "/home/u/Games/x", "/run/media/ssd/g", "/srv/a;b"]).unwrap();
        assert_eq!(r, "[Context]\nfilesystems=~/Games:create;/run/media;/home/u/RL;\n");
        assert_eq!(given(&r, &["/home/u/RL"]), None);
        // Another folder with the same beginning is another folder.
        assert!(given(&r, &["/home/u/RL2"]).unwrap().contains("filesystems=/home/u/RL2;~/Games"));
        for own in ["!/home/u/RL", "home:ro", "~/RL:ro"] {
            let own = format!("[Context]\nfilesystems=~/Games;/run/media;{own};\n");
            assert_eq!(given(&own, &["/home/u/RL"]), None, "{own}");
        }
        let t = std::env::temp_dir();
        let list = format!("{0}\ta.b.c\tread write\n{0}\td.e.f\tread\n/none/x\ta.b.c\tread write\nbroken\n", t.display());
        assert_eq!(picked_folders(&list), [("a.b.c".to_string(), t.display().to_string())]);
    }

    #[test]
    fn others_and_what_the_person_chose_stay() {
        assert_eq!(with_games(&GAME.replace("Game;", "Network;GameTool;"), BOXED, ""), None);
        assert_eq!(with_games(GAME, &BOXED.replace("network;", ""), ""), None);
        for own in ["host", "home:ro;/run/media/ssd", "~/Games/Heroic:create;/run/media:ro"] {
            assert_eq!(with_games(GAME, &BOXED.replace("xdg-data/umu:create", own), ""), None, "{own}");
        }
        assert_eq!(with_games(GAME, BOXED, "[Context]\nfilesystems=!~/Games;!/run/media;\n"), None);
        // The home folder is not the disks.
        let disks = with_games(GAME, &BOXED.replace("xdg-data/umu:create", "home"), "").unwrap();
        assert_eq!(disks, "[Context]\nfilesystems=/run/media;\n");
        // Not of the home folder's rules.
        assert!(with_games(GAME, &BOXED.replace("xdg-data/umu:create", "host-etc"), "").is_some());
    }

    #[test]
    fn a_program_installed_later_is_noticed() {
        let t = std::env::temp_dir().join(format!("favor-games-{}", std::process::id()));
        let apps = t.join("exports/share/applications");
        std::fs::create_dir_all(&apps).unwrap();
        let mut w = Watch::new(t.clone(), t.join("home"));
        w.poll();
        let rule = t.join("overrides/com.example.launcher");
        assert!(!rule.exists());
        let app = t.join("app/com.example.launcher/current/active");
        std::fs::create_dir_all(&app).unwrap();
        std::fs::write(app.join("metadata"), BOXED).unwrap();
        std::thread::sleep(std::time::Duration::from_millis(20));
        std::fs::write(apps.join("com.example.launcher.desktop"), GAME).unwrap();
        w.poll();
        assert!(std::fs::read_to_string(&rule).unwrap().contains("~/Games:create"));
        std::fs::remove_dir_all(&t).unwrap();
    }
}
