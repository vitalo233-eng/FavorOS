//! Disks come and go. This finishes what was interrupted, finds a disk that came back under
//! another name, and gives the person's folders something to stand in while theirs is away.

use std::fs;
use std::io;
use std::path::{Component, Path, PathBuf};

use favor_config::{away, tr};
use favor_fileops::unpriv::as_person;

use crate::busy::Watcher;
use crate::disk::Disk;
use crate::moving::{self, away_name};
use crate::person::{self, Place, Target};
use crate::{steam, things};

/// `FavorOS/<whose>/<class>/<name>`: the part of a place that stays when the disk is connected
/// under another name.
fn tail(place: &Path) -> Option<PathBuf> {
    let all: Vec<Component> = place.components().collect();
    let at = all.iter().rposition(|c| c.as_os_str() == away::FOLDER)?;
    Some(all[at..].iter().collect())
}

fn swap_link(at: &Path, to: &Path) -> io::Result<()> {
    let mut n = std::ffi::OsString::from(".");
    n.push(at.file_name().unwrap_or_default());
    n.push(".favor-link");
    let new = at.with_file_name(n);
    let _ = fs::remove_file(&new);
    std::os::unix::fs::symlink(to, &new)?;
    fs::rename(new, at)
}

/// Links of the things on `disk` that lead to where it was connected before.
fn relink(place: &Place, disk: &Disk, system: bool) {
    let own = disk.mount.join(away::FOLDER).join(if system { person::SYSTEM } else { place.login.as_str() });
    let dirs = if system { vec![own] } else { [person::PROGRAMS, person::GAMES, person::FOLDERS].map(|c| own.join(c)).to_vec() };
    for e in dirs.iter().filter_map(|d| fs::read_dir(d).ok()).flatten().flatten() {
        let here = e.path();
        let Some(tag) = moving::read_tag(&here) else { continue };
        // The note is only as good as the disk it came on: nothing but a dead link of ours changes.
        for at in [tag.home.clone(), away_name(&tag.home)] {
            let Ok(to) = fs::read_link(&at) else { continue };
            if !to.exists() && to != here && tail(&to).is_some() && tail(&to) == tail(&here) {
                if let Err(e) = swap_link(&at, &here) {
                    eprintln!("favor-place: {}: {e}", at.display());
                }
            }
        }
    }
}

/// While the disk with Downloads is away a plain folder stands in; when it is back, what was put
/// there meanwhile stays beside under another name.
fn stand_in(home: &Path) -> io::Result<()> {
    let kept = away_name(home);
    match fs::read_link(&kept) {
        Err(_) => {
            if away::link(home).is_some_and(|(l, _)| l == home) {
                fs::rename(home, &kept)?;
                fs::create_dir(home)?;
            }
        }
        Ok(to) if to.exists() => {
            if home.symlink_metadata().is_ok_and(|m| m.is_dir()) && fs::remove_dir(home).is_err() {
                let name = home.file_name().unwrap_or_default().to_string_lossy().into_owned();
                let beside = tr!("{} (на этом компьютере)", "{} (on this computer)", "{} (на цьому комп'ютері)", name);
                let names = std::iter::once(beside.clone()).chain((2..).map(|n| format!("{beside} {n}")));
                let free = names.map(|n| home.with_file_name(n)).find(|p| p.symlink_metadata().is_err());
                fs::rename(home, free.unwrap_or_else(|| home.with_extension("old")))?;
            }
            if home.symlink_metadata().is_err() {
                fs::rename(&kept, home)?;
            }
        }
        // Still away. Somebody removed the folder that stood in.
        Ok(_) => {
            if home.symlink_metadata().is_err() {
                fs::create_dir(home)?;
            }
        }
    }
    Ok(())
}

pub fn run(place: &Place, disks: &[Disk]) {
    let good = || disks.iter().filter(|d| !d.system && !d.read_only && d.good_fs());
    moving::recover(&place.notes(true));
    for d in good() {
        relink(place, d, true);
    }
    let _rights = match as_person() {
        Ok(r) => r,
        Err(e) => {
            eprintln!("favor-place: {e}");
            return;
        }
    };
    if place.notes(false).is_dir() {
        moving::recover(&place.notes(false));
    }
    for d in good() {
        relink(place, d, false);
    }
    for (id, ..) in things::USER_FOLDERS {
        let Some(t) = things::folder(place, id) else { continue };
        if let Err(e) = stand_in(&t.home) {
            eprintln!("favor-place: {}: {e}", t.home.display());
        }
    }
    let mut c = place.settings();
    let moved = c.programs.as_ref().and_then(|t| Some((t, t.find(disks)?))).filter(|(t, d)| t.mount != d.mount).map(|(_, d)| Target::of(d));
    if moved.is_some() {
        c.programs = moved;
        let _ = place.save(&c);
    }
    if !steam::running(&Watcher::start(), &place.home) {
        steam::tidy(&place.home);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::act;
    use crate::things::tests::bed;

    #[test]
    fn a_disk_goes_and_comes_back_elsewhere() {
        let (_t, p) = bed();
        // As if connected in /run/media: the code tells an absent disk by that.
        let top = p.root.parent().unwrap().to_path_buf();
        let at = |name: &str| {
            let mount = top.join(name);
            fs::create_dir_all(&mount).unwrap();
            let (total, free) = crate::disk::space(&mount);
            Disk { mount, name: name.into(), fs: "ext4".into(), uuid: "u1".into(), total, free, ..Default::default() }
        };
        let d = at("disk");
        let run_dir = p.root.join("run");
        act::choose(&p, "downloads", Some(&d), &run_dir).unwrap();
        act::choose(&p, act::PROGRAMS, Some(&d), &run_dir).unwrap();
        act::choose(&p, act::GAMES, Some(&d), &run_dir).unwrap();
        act::move_thing(&p, &things::find(&p, "box:ubuntu").unwrap(), Some(&d), &|_, _, _| {}).unwrap();
        let down = p.home.join("Downloads");
        fs::write(down.join("mine"), "1").unwrap();
        fs::rename(&d.mount, top.join("other")).unwrap();
        let e = at("other");
        run(&p, &[e.clone()]);
        assert_eq!(fs::read_link(&down).unwrap(), e.mount.join("FavorOS/alex/Folders/Downloads"));
        assert!(down.join("mine").is_file() && p.home.join("Games/Rocket").is_dir());
        assert!(p.root.join("boxes/ubuntu/rootfs/etc/os-release").is_file());
        assert_eq!(p.settings().programs.unwrap().mount, e.mount);
        // A note on a disk does not reach what is not its own.
        let own = p.home.join("Pictures");
        std::os::unix::fs::symlink("/nowhere/else", &own).unwrap();
        fs::create_dir_all(e.mount.join("FavorOS/alex/Folders/Evil")).unwrap();
        fs::write(e.mount.join("FavorOS/alex/Folders/.Evil.favor-place"), format!("{{\"title\":\"x\",\"home\":\"{}\"}}", own.display())).unwrap();
        run(&p, &[e]);
        assert_eq!(fs::read_link(&own).unwrap(), Path::new("/nowhere/else"));
    }

    #[test]
    fn a_power_cut_while_the_old_folder_goes_and_a_start_without_the_disk() {
        let (_t, p) = bed();
        let top = p.root.parent().unwrap().to_path_buf();
        let mount = top.join("disk");
        fs::create_dir_all(&mount).unwrap();
        let (total, free) = crate::disk::space(&mount);
        let d = Disk { mount: mount.clone(), name: "disk".into(), fs: "ext4".into(), uuid: "u1".into(), total, free, ..Default::default() };
        let down = p.home.join("Downloads");
        fs::create_dir_all(&down).unwrap();
        fs::write(down.join("mine"), "1").unwrap();
        act::choose(&p, "downloads", Some(&d), &p.root.join("run")).unwrap();
        // The power went before the old folder was removed.
        let to = fs::read_link(&down).unwrap();
        let old = p.home.join(".Downloads.favor-new");
        fs::create_dir(&old).unwrap();
        fs::write(old.join("mine"), "1").unwrap();
        let job = moving::Job { title: "Downloads".into(), home: down.clone(), to: Some(to.clone()), from: None, checked: true };
        fs::write(p.notes(false).join("1.job"), serde_json::to_string(&job).unwrap()).unwrap();
        // The computer starts, the disk is connected a little later.
        fs::rename(&mount, top.join("aside")).unwrap();
        run(&p, &[]);
        // What `stand_in` does for a disk under /run/media.
        fs::rename(&down, away_name(&down)).unwrap();
        fs::create_dir(&down).unwrap();
        fs::rename(top.join("aside"), &mount).unwrap();
        run(&p, std::slice::from_ref(&d));
        assert!(to.join("mine").is_file() || old.join("mine").is_file(), "both copies are gone");
        assert_eq!(fs::read_link(&down).unwrap(), to);
        assert!(down.join("mine").is_file() && !old.exists());

        // The person put a folder of their own in place of the link: nothing whole is removed.
        fs::create_dir(&old).unwrap();
        fs::write(old.join("mine"), "1").unwrap();
        fs::remove_file(&down).unwrap();
        fs::create_dir(&down).unwrap();
        fs::write(p.notes(false).join("1.job"), serde_json::to_string(&job).unwrap()).unwrap();
        run(&p, &[]);
        assert!(to.join("mine").is_file() && old.join("mine").is_file());
        assert!(act::choose(&p, "downloads", Some(&d), &p.root.join("run")).is_err());
        assert!(to.join("mine").is_file() && old.join("mine").is_file());
    }

    #[test]
    fn a_folder_stands_in_while_the_disk_is_away() {
        let t = tempfile::tempdir().unwrap();
        let home = t.path().join("Downloads");
        std::os::unix::fs::symlink("/run/media/no-such-disk-55/FavorOS/alex/Folders/Downloads", &home).unwrap();
        stand_in(&home).unwrap();
        assert!(home.symlink_metadata().unwrap().is_dir());
        stand_in(&home).unwrap();
        fs::write(home.join("new"), "1").unwrap();
        let disk = t.path().join("disk/Downloads");
        fs::create_dir_all(&disk).unwrap();
        fs::write(disk.join("old"), "1").unwrap();
        swap_link(&away_name(&home), &disk).unwrap();
        stand_in(&home).unwrap();
        assert!(home.is_symlink() && home.join("old").is_file());
        let names: Vec<String> = fs::read_dir(t.path()).unwrap().flatten().map(|e| e.file_name().to_string_lossy().into_owned()).collect();
        assert_eq!(names.len(), 3, "{names:?}");
        let beside = names.iter().find(|n| n.starts_with("Downloads (")).unwrap();
        assert!(t.path().join(beside).join("new").is_file());
    }
}
