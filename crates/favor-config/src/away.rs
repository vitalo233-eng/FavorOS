//! Programs and folders that `favor-place` moved to another disk are links to it. While the disk
//! is not connected such a link leads nowhere: what was asked for is on that disk, not lost.

use std::fs;
use std::path::{Component, Path, PathBuf};

/// The folder on a disk with everything `favor-place` moved there.
pub const FOLDER: &str = "FavorOS";

/// Where disks are connected.
const DISKS: [&str; 3] = ["/run/media", "/media", "/mnt"];

/// The name of the disk `target` is on: the folder it is connected at.
pub fn disk_name(target: &Path) -> Option<String> {
    let under = DISKS.iter().find_map(|d| target.strip_prefix(d).ok())?;
    let mut parts = under.components();
    let disk = parts.next()?.as_os_str().to_string_lossy().into_owned();
    (parts.next()?.as_os_str() == FOLDER).then_some(disk)
}

/// The link on the way to `path` that leads to a disk that is not here, and the disk's name.
pub fn link(path: &Path) -> Option<(PathBuf, String)> {
    if !path.is_absolute() || path.exists() {
        return None;
    }
    let mut at = PathBuf::from("/");
    let mut links = 0;
    let mut rest: Vec<_> = path.components().rev().map(|c| c.as_os_str().to_owned()).collect();
    while let Some(part) = rest.pop() {
        match Path::new(&part).components().next() {
            Some(Component::Normal(_)) => at.push(&part),
            Some(Component::ParentDir) => {
                at.pop();
                continue;
            }
            _ => continue,
        }
        let Ok(target) = fs::read_link(&at) else { continue };
        if !at.exists() {
            if let Some(disk) = disk_name(&target) {
                return Some((at, disk));
            }
        }
        links += 1;
        if links > 20 {
            return None;
        }
        at.pop();
        if target.is_absolute() {
            at = PathBuf::from("/");
        }
        rest.extend(target.components().rev().map(|c| c.as_os_str().to_owned()));
    }
    None
}

/// The same for a command line about to be started: its program, the files it is given, and the
/// store its program lives in (a box of Linux packages, Android).
pub fn command(argv: &[String], root: &Path) -> Option<(PathBuf, String)> {
    let name = |a: &String| Path::new(a).file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default();
    let first = argv.first().map(name)?;
    let store = match first.as_str() {
        "favor-box" if argv.get(1).is_some_and(|a| a == "run") => argv.get(2).filter(|b| !b.contains('/')).map(|b| root.join("boxes").join(b)),
        "favor-droid" => fs::read_dir(root.join("android/users")).ok()?.flatten().map(|u| u.path().join("private/data")).find(|p| link(p).is_some()),
        _ => None,
    };
    store.iter().find_map(|p| link(p)).or_else(|| argv.iter().find_map(|a| link(Path::new(a))))
}

/// The disk of a Steam game that is in a library Steam cannot see now. `lists`: the files
/// `libraryfolders.vdf`.
fn steam_game(id: &str, lists: &[PathBuf]) -> Option<(PathBuf, String)> {
    let text = lists.iter().find_map(|p| fs::read_to_string(p).ok())?;
    let mut library = String::new();
    for l in text.lines() {
        let mut f = l.split('"').skip(1).step_by(2);
        let (Some(key), Some(value)) = (f.next(), f.next()) else { continue };
        if key == "path" {
            library = value.replace("\\\\", "\\");
        } else if key == id {
            // Every number is a game here: the other keys are words, and libraries have no value.
            let at = PathBuf::from(&library);
            let under = DISKS.iter().find_map(|d| at.strip_prefix(d).ok())?;
            let disk = under.components().next()?.as_os_str().to_string_lossy().into_owned();
            return (!at.exists()).then_some((at, disk));
        }
    }
    None
}

/// What to start instead of `argv` when it lives on a disk that is not connected: a message that
/// says which one. None: everything is here.
pub fn instead(argv: &[String], root: &Path, home: &Path) -> Option<Vec<String>> {
    let steam = argv.iter().find_map(|a| a.strip_prefix("steam://rungameid/"));
    let steam = steam.filter(|id| !id.is_empty() && id.bytes().all(|b| b.is_ascii_digit())).and_then(|id| {
        let dirs = [".local/share/Steam", ".var/app/com.valvesoftware.Steam/.local/share/Steam"];
        steam_game(id, &dirs.map(|d| home.join(d).join("steamapps/libraryfolders.vdf")))
    });
    let (what, disk) = match steam {
        Some((_, disk)) => (String::new(), disk),
        None => command(argv, root).map(|(at, disk)| (title(&at), disk))?,
    };
    Some(vec!["favor-place".into(), "absent".into(), disk, what])
}

/// The name of a thing for a message; stores have none a person would know.
fn title(at: &Path) -> String {
    let up = at.parent().and_then(Path::file_name).map(|n| n.to_string_lossy().into_owned()).unwrap_or_default();
    if up == "boxes" || up == "private" { String::new() } else { at.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default() }
}

/// Removes a folder also when it was moved: from the other disk, with the note beside it.
pub fn remove(path: &Path) -> std::io::Result<()> {
    if let Ok(target) = fs::read_link(path) {
        let ours = target.components().any(|c| c.as_os_str() == FOLDER);
        if ours && target.is_dir() {
            fs::remove_dir_all(&target)?;
            let name = target.file_name().unwrap_or_default().to_string_lossy().into_owned();
            let _ = fs::remove_file(target.with_file_name(format!(".{name}.favor-place")));
        }
        return fs::remove_file(path);
    }
    fs::remove_dir_all(path)
}

/// The person's choice of disks, in the home folder.
pub const CHOICE: &str = ".config/favoros/place.json";

/// A disk is chosen for new programs: `favor-place settle` has something to do after an installer.
pub fn programs_settle(home: &Path) -> bool {
    fs::read_to_string(home.join(CHOICE)).is_ok_and(|t| t.contains("\"uuid\""))
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::os::unix::fs::symlink;

    #[test]
    fn a_link_to_an_absent_disk_is_told_from_a_missing_file() {
        let t = tempfile::tempdir().unwrap();
        let game = t.path().join("Game");
        symlink("/run/media/no-such-disk-55/FavorOS/alex/Programs/Game", &game).unwrap();
        let found = |p: &Path| link(p).map(|(l, d)| (l, d));
        let want = Some((game.clone(), "no-such-disk-55".to_string()));
        assert_eq!(found(&game), want);
        assert_eq!(found(&game.join("bin/game.exe")), want);
        symlink(&game, t.path().join("again")).unwrap();
        assert_eq!(found(&t.path().join("again/x")), want, "a link to the link");
        assert_eq!(found(&t.path().join("Other")), None);
        symlink("/run/media/no-such-disk-55/Films", t.path().join("own")).unwrap();
        assert_eq!(found(&t.path().join("own")), None, "a link of the person's own");
        symlink("loop", t.path().join("loop")).unwrap();
        assert_eq!(found(&t.path().join("loop/x")), None);
        assert_eq!(found(t.path()), None);
        let argv = |a: &[&str]| a.iter().map(|s| s.to_string()).collect::<Vec<_>>();
        let exe = game.join("a.exe").to_string_lossy().into_owned();
        assert_eq!(command(&argv(&["favor-win", &exe]), t.path()), want);
        fs::create_dir_all(t.path().join("boxes")).unwrap();
        let b = t.path().join("boxes/ubuntu");
        symlink("/run/media/no-such-disk-55/FavorOS/System/ubuntu", &b).unwrap();
        assert_eq!(command(&argv(&["favor-box", "run", "ubuntu", "--", "gimp"]), t.path()).unwrap().0, b);
        assert_eq!(command(&argv(&["favor-box", "run", "arch", "--", "gimp"]), t.path()), None);
        let said = |a: &[&str]| instead(&argv(a), t.path(), t.path()).map(|v| v[2..].to_vec());
        let disk = "no-such-disk-55".to_string();
        assert_eq!(said(&["favor-win", &exe]), Some(vec![disk.clone(), "Game".into()]));
        assert_eq!(said(&["favor-box", "run", "ubuntu", "--", "gimp"]), Some(vec![disk.clone(), String::new()]));
        let steam = t.path().join(".local/share/Steam/steamapps");
        fs::create_dir_all(&steam).unwrap();
        let list = format!("\"libraryfolders\"\n{{\n\t\"0\"\n\t{{\n\t\t\"path\"\t\t\"{}\"\n\t\t\"apps\"\n\t\t{{\n\t\t\t\"570\"\t\t\"5\"\n\t\t}}\n\t}}\n\t\"1\"\n\t{{\n\t\t\"path\"\t\t\"/run/media/no-such-disk-55/SteamLibrary\"\n\t\t\"apps\"\n\t\t{{\n\t\t\t\"730\"\t\t\"5\"\n\t\t}}\n\t}}\n}}\n", t.path().display());
        fs::write(steam.join("libraryfolders.vdf"), list).unwrap();
        assert_eq!(said(&["steam", "steam://rungameid/730"]), Some(vec![disk, String::new()]));
        assert_eq!(said(&["steam", "steam://rungameid/570"]), None);
        assert_eq!(said(&["steam", "steam://rungameid/10"]), None);
    }

    #[test]
    fn a_moved_folder_is_removed_whole() {
        let t = tempfile::tempdir().unwrap();
        let there = t.path().join("disk/FavorOS/System");
        fs::create_dir_all(there.join("box-ubuntu/rootfs")).unwrap();
        fs::write(there.join(".box-ubuntu.favor-place"), "{}").unwrap();
        let at = t.path().join("ubuntu");
        symlink(there.join("box-ubuntu"), &at).unwrap();
        remove(&at).unwrap();
        assert!(at.symlink_metadata().is_err() && fs::read_dir(&there).unwrap().next().is_none());
        // Not ours: only the link goes.
        fs::create_dir(t.path().join("own")).unwrap();
        symlink(t.path().join("own"), &at).unwrap();
        remove(&at).unwrap();
        assert!(t.path().join("own").is_dir());
    }
}
