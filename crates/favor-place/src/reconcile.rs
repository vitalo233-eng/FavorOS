//! Disks come and go. This finishes what was interrupted, finds a disk that came back under
//! another name, and gives the person's folders something to stand in while theirs is away.

use std::fs;
use std::io;
use std::path::Path;

use favor_config::away;
use favor_fileops::unpriv::as_person;

use crate::busy::Watcher;
use crate::disk::Disk;
use crate::moving::{self, away_name, tail, Unclear};
use crate::person::{self, Place, Target};
use crate::{steam, things};

fn swap_link(at: &Path, to: &Path) -> io::Result<()> {
    let mut n = std::ffi::OsString::from(".");
    n.push(at.file_name().unwrap_or_default());
    n.push(".favor-link");
    let new = at.with_file_name(n);
    moving::remove(&new)?;
    moving::link_at(to, &new)?;
    moving::rename(&new, at)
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
            let notes = place.notes(system);
            let ours = |id: &str| moving::link_is_from(&notes, &tag.home, id);
            // Another disk may have come under the name of ours, with the same names on it.
            let lost = !to.exists() || moving::tag_id(&to).is_some_and(|id| !ours(&id));
            if lost && ours(&tag.id) && to != here && tail(&to).is_some() && tail(&to) == tail(&here) {
                if let Err(e) = swap_link(&at, &here) {
                    eprintln!("favor-place: {}: {e}", at.display());
                }
            }
        }
    }
}

/// While the disk with Downloads is away a plain folder stands in; when it is back, what was put
/// there meanwhile stays beside under another name.
fn stand_in(home: &Path, notes: &Path) -> io::Result<()> {
    let kept = away_name(home);
    match fs::read_link(&kept) {
        Err(_) => {
            if disk_away(home) {
                moving::rename(home, &kept)?;
                fs::create_dir(home)?;
                moving::changed();
            }
        }
        Ok(to) if to.exists() && moving::tag_id(&to).is_none_or(|id| moving::link_is_from(notes, home, &id)) => {
            if home.symlink_metadata().is_ok_and(|m| m.is_dir()) && fs::remove_dir(home).is_err() {
                moving::rename(home, &moving::free_beside(home))?;
            }
            if home.symlink_metadata().is_err() {
                moving::rename(&kept, home)?;
            }
        }
        // Still away. Somebody removed the folder that stood in.
        Ok(_) => {
            if home.symlink_metadata().is_err() {
                fs::create_dir(home)?;
                moving::changed();
            }
        }
    }
    Ok(())
}

/// The link at `home` itself leads to a disk that is not connected.
fn disk_away(home: &Path) -> bool {
    #[cfg(test)]
    if moving::cut::ANY_FOLDER.get() {
        return moving::is_link(home) && !home.exists();
    }
    away::link(home).is_some_and(|(l, _)| l == home)
}

/// Finishes the moves noted in the folder of the system or of the person, and the links to `disks`.
fn put_in_order(place: &Place, disks: &[Disk], system: bool) -> Vec<Unclear> {
    let notes = place.notes(system);
    let mut asked = moving::recover_locked(&notes, disks);
    for d in disks {
        relink(place, d, system);
    }
    // What waited for its link.
    asked.extend(moving::recover_locked(&notes, disks));
    asked
}

fn of_the_person(place: &Place, disks: &[Disk]) -> Vec<Unclear> {
    let asked = put_in_order(place, disks, false);
    for (id, ..) in things::USER_FOLDERS {
        let Some(t) = things::folder(place, id) else { continue };
        if let Err(e) = stand_in(&t.home, &place.notes(false)) {
            eprintln!("favor-place: {}: {e}", t.home.display());
        }
    }
    asked
}

/// All that has to do with moves, without locks.
#[cfg(test)]
pub(crate) fn moves(place: &Place, disks: &[Disk]) -> Vec<Unclear> {
    let mut asked = put_in_order(place, disks, true);
    asked.extend(of_the_person(place, disks));
    asked
}

/// Returns moves that have just turned out to be for the person to decide.
pub fn run(place: &Place, disks: &[Disk]) -> Vec<Unclear> {
    let good: Vec<Disk> = disks.iter().filter(|d| !d.system && !d.read_only && d.good_fs()).cloned().collect();
    let mut asked = Vec::new();
    // While something is being moved nothing else may change; it is put in order after that.
    let notes = place.notes(true);
    match if notes.is_dir() { moving::lock(&notes).map(Some) } else { Ok(None) } {
        Ok(_lock) => asked.extend(put_in_order(place, &good, true)),
        Err(e) => eprintln!("favor-place: {}: {e}", notes.display()),
    }
    let _rights = match as_person() {
        Ok(r) => r,
        Err(e) => {
            eprintln!("favor-place: {e}");
            return asked;
        }
    };
    let notes = place.notes(false);
    let _lock = match favor_config::create_user_dir(&notes).and_then(|()| moving::lock(&notes)) {
        Ok(l) => l,
        Err(e) => {
            eprintln!("favor-place: {}: {e}", notes.display());
            return asked;
        }
    };
    asked.extend(of_the_person(place, &good));
    let mut c = place.settings();
    let moved = c.programs.as_ref().and_then(|t| Some((t, t.find(disks)?))).filter(|(t, d)| t.mount != d.mount).map(|(_, d)| Target::of(d));
    if moved.is_some() {
        c.programs = moved;
        let _ = place.save(&c);
    }
    if !steam::running(&Watcher::start(), &place.home) {
        steam::tidy(&place.home);
    }
    asked
}

/// Moves that wait for the person to decide.
pub fn unclear(place: &Place) -> Vec<Unclear> {
    [true, false].into_iter().flat_map(|s| moving::unclear(&place.notes(s))).collect()
}

/// The person has read where the copies are; see [`moving::release`].
pub fn release(place: &Place, id: &str) -> io::Result<()> {
    if moving::unclear(&place.notes(true)).iter().any(|u| u.id == id) {
        return moving::release(&place.notes(true), id);
    }
    let _rights = as_person()?;
    moving::release(&place.notes(false), id)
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
    fn a_folder_stands_in_while_the_disk_is_away() {
        let t = tempfile::tempdir().unwrap();
        let home = t.path().join("Downloads");
        std::os::unix::fs::symlink("/run/media/no-such-disk-55/FavorOS/alex/Folders/Downloads", &home).unwrap();
        stand_in(&home, t.path()).unwrap();
        assert!(home.symlink_metadata().unwrap().is_dir());
        stand_in(&home, t.path()).unwrap();
        fs::write(home.join("new"), "1").unwrap();
        let disk = t.path().join("disk/Downloads");
        fs::create_dir_all(&disk).unwrap();
        fs::write(disk.join("old"), "1").unwrap();
        swap_link(&away_name(&home), &disk).unwrap();
        stand_in(&home, t.path()).unwrap();
        assert!(home.is_symlink() && home.join("old").is_file());
        let names: Vec<String> = fs::read_dir(t.path()).unwrap().flatten().map(|e| e.file_name().to_string_lossy().into_owned()).collect();
        assert_eq!(names.len(), 3, "{names:?}");
        let beside = names.iter().find(|n| n.starts_with("Downloads (")).unwrap();
        assert!(t.path().join(beside).join("new").is_file());
    }
}
