//! The moves themselves, as a person orders them: one at a time, seen in one status file.

use std::fs;
use std::os::fd::AsRawFd;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Mutex;
use std::time::Duration;

use favor_config::{away, opened, tr};
use favor_fileops::unpriv::as_person;
use serde::{Deserialize, Serialize};

use crate::busy::Watcher;
use crate::disk::Disk;
use crate::moving::{self, Control, Fail, Job, Stage};
use crate::person::{self, Chosen, Place, Target};
use crate::steam;
use crate::things::{self, Thing};

/// Set by a signal: the move stops and everything stays where it was.
pub static STOP: AtomicBool = AtomicBool::new(false);

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub enum State {
    Running,
    Done,
    Cancelled,
    Failed(String),
}

/// What is going on, for whoever wants to show it.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Status {
    pub pid: u32,
    pub id: String,
    pub title: String,
    /// Name of the disk; empty: back to the system disk.
    pub to: String,
    pub state: State,
    pub stage: Stage,
    pub done: u64,
    pub total: u64,
    pub at: u64,
}

pub fn run_dir() -> PathBuf {
    // SAFETY: no preconditions.
    if unsafe { libc::geteuid() } == 0 {
        return "/run/favor-place".into();
    }
    std::env::var_os("XDG_RUNTIME_DIR").map(PathBuf::from).unwrap_or_else(std::env::temp_dir).join("favor-place")
}

fn alive(pid: u32) -> bool {
    fs::read_to_string(format!("/proc/{pid}/comm")).is_ok_and(|c| c.trim() == "favor-place")
}

/// The last move; one whose process is gone did not end well.
pub fn status(dir: &Path) -> Option<Status> {
    let mut s: Status = serde_json::from_str(&fs::read_to_string(dir.join("status.json")).ok()?).ok()?;
    if s.state == State::Running && s.pid != std::process::id() && !alive(s.pid) {
        s.state = State::Failed(tr!("Перенос прервался. Всё осталось на прежнем месте", "The move was interrupted. Everything is where it was", "Перенесення перервалося. Усе залишилося на місці"));
    }
    Some(s)
}

/// Asks the move that is going on to stop.
pub fn cancel(dir: &Path) -> bool {
    match status(dir) {
        // SAFETY: a signal to the process that was just seen to be ours.
        Some(s) if s.state == State::Running && alive(s.pid) => unsafe { libc::kill(s.pid as i32, libc::SIGTERM) == 0 },
        _ => false,
    }
}

fn show(dir: &Path, s: &Status) {
    let new = dir.join("status.new");
    let text = serde_json::to_string(s).unwrap_or_default();
    if let Err(e) = fs::create_dir_all(dir).and_then(|()| fs::write(&new, text)).and_then(|()| fs::rename(&new, dir.join("status.json"))) {
        eprintln!("favor-place: {}: {e}", dir.display());
    }
}

/// Room on a disk under a name nobody has there.
/// `now`: where it is on another disk; the new place differs by more than the disk, so that a
/// link to one is never taken for a link to the other.
fn free_name(dir: &Path, name: &str, now: Option<&Path>) -> PathBuf {
    let taken = |p: &Path| p.symlink_metadata().is_ok() || moving::tag_path(p).exists() || now.is_some_and(|n| moving::tail(n) == moving::tail(p));
    let first = dir.join(name);
    if !taken(&first) {
        return first;
    }
    (2..).map(|n| dir.join(format!("{name} {n}"))).find(|p| !taken(p)).unwrap_or(first)
}

/// Where a thing goes: `None` is the system disk, else the folder a disk is connected at.
pub type To<'a> = Option<&'a Disk>;

struct Lock(#[allow(dead_code)] fs::File);

/// Nothing is installed into a box while it moves.
fn box_lock(place: &Place, t: &Thing) -> Result<Option<Lock>, Fail> {
    let Some(b) = t.id.strip_prefix("box:") else { return Ok(None) };
    let f = fs::OpenOptions::new().create(true).truncate(false).write(true).open(place.root.join("boxes").join(format!(".{b}.lock")))?;
    // SAFETY: a valid descriptor.
    if unsafe { libc::flock(f.as_raw_fd(), libc::LOCK_EX | libc::LOCK_NB) } != 0 {
        return Err(Fail::Busy(vec!["favor-box".into()]));
    }
    Ok(Some(Lock(f)))
}

fn android_runs(place: &Place) -> bool {
    let state = Path::new("/run/favor-droid").join(&place.login).join("state.json");
    let pid = fs::read_to_string(state).ok().and_then(|t| serde_json::from_str::<serde_json::Value>(&t).ok()).and_then(|v| v.get("init_pid")?.as_u64());
    pid.is_some_and(|p| p > 0 && Path::new("/proc").join(p.to_string()).exists())
}

/// Steam keeps its libraries at the top of a disk, where the person may have no right to write.
fn steam_folder(place: &Place, disk: &Disk) -> Result<(), Fail> {
    let known = steam::libraries(&place.home).iter().any(|l| l.path.starts_with(&disk.mount));
    let dir = disk.mount.join("SteamLibrary");
    if !known && fs::create_dir(&dir).is_ok() {
        if let Some((u, g)) = place.owner {
            std::os::unix::fs::lchown(&dir, Some(u), Some(g))?;
        }
    }
    Ok(())
}

/// Moves one thing. Blocks; `report` is called often, from this thread.
pub fn move_thing(place: &Place, t: &Thing, to: To, report: &dyn Fn(Stage, u64, u64)) -> Result<(), Fail> {
    if let Some(why) = to.and_then(|d| d.refuses(0, t.shared())) {
        return Err(Fail::Refused(why));
    }
    let stop = || STOP.load(Ordering::Relaxed);
    let w = Watcher::start();
    let system = t.class == person::SYSTEM;
    let shared = t.shared();
    let android = t.id == "android";
    let busy = |p: &Path| {
        let mut who = w.who(p, shared);
        if android && android_runs(place) {
            who.push("Android".into());
        }
        who
    };
    let c = Control { stop: &stop, report, as_root: system, busy: &busy };
    if let Some(id) = t.id.strip_prefix("steam:") {
        if let Some(d) = to {
            steam_folder(place, d)?;
        }
        let _rights = as_person()?;
        return steam::move_game(&place.home, id, to.map(|d| d.mount.as_path()), &w, &c);
    }
    if let Ok(at) = fs::read_link(moving::away_name(&t.home)) {
        // A folder stands in for the one on a disk that is away.
        let disk = away::disk_name(&at).unwrap_or_default();
        return Err(Fail::Refused(tr!("Подключите диск «{}»", "Connect the disk “{}”", "Під'єднайте диск «{}»", disk)));
    }
    // A folder that is not there yet has nothing to copy, but it can live on a disk from the start.
    let _lock = box_lock(place, t)?;
    let dir = to.map(|d| place.folder_on(&d.mount, t.class)).transpose()?;
    let _rights = if system { None } else { as_person()? };
    if t.home.symlink_metadata().is_err() {
        favor_config::create_user_dir(&t.home)?;
    }
    let target = match (&dir, to) {
        (Some(dir), Some(d)) => {
            let now = fs::read_link(&t.home).ok();
            // Already there, under whatever name.
            if now.as_ref().is_some_and(|n| n.starts_with(d.mount.join(away::FOLDER)) && n.exists()) {
                return Ok(());
            }
            fs::create_dir_all(dir)?;
            Some(free_name(dir, &t.file_name(), now.as_deref()))
        }
        _ => None,
    };
    if target.is_none() && !t.home.is_symlink() {
        return Ok(());
    }
    let job = Job::new(&t.title, &t.home, target.map(|p| (p, to.map(|d| d.uuid.clone()).unwrap_or_default())));
    moving::run(&job, &place.notes(system), &c)
}

/// Moves one after another with the status in `run`. Empty: all is done.
pub fn move_all(place: &Place, all: &[(Thing, Option<Disk>)], run: &Path) -> Result<(), Fail> {
    let guard = fs::create_dir_all(run).and_then(|()| fs::OpenOptions::new().create(true).truncate(false).write(true).open(run.join("lock")))?;
    // SAFETY: a valid descriptor.
    if unsafe { libc::flock(guard.as_raw_fd(), libc::LOCK_EX | libc::LOCK_NB) } != 0 {
        return Err(Fail::Refused(tr!("Уже идёт другой перенос", "Another move is going on", "Уже триває інше перенесення")));
    }
    for (t, to) in all {
        let title = if t.title.is_empty() { steam_title(place, t) } else { t.title.clone() };
        let start = Status {
            pid: std::process::id(),
            id: t.id.clone(),
            title,
            to: to.as_ref().map(|d| d.name.clone()).unwrap_or_default(),
            state: State::Running,
            stage: Stage::Looking,
            done: 0,
            total: 0,
            at: opened::now(),
        };
        let now = Mutex::new(start);
        let result = std::thread::scope(|s| {
            // The thread that moves gives up the rights of root; this one keeps showing.
            let work = s.spawn(|| {
                move_thing(place, t, to.as_ref(), &|stage, done, total| {
                    let mut n = now.lock().unwrap_or_else(|e| e.into_inner());
                    (n.stage, n.done, n.total) = (stage, done, total);
                })
            });
            let mut last = None;
            while !work.is_finished() {
                let n = now.lock().unwrap_or_else(|e| e.into_inner()).clone();
                if last.as_ref() != Some(&n) {
                    show(run, &n);
                    last = Some(n);
                }
                std::thread::park_timeout(Duration::from_millis(200));
            }
            work.join().unwrap_or(Err(Fail::Changed))
        });
        let mut n = now.into_inner().unwrap_or_else(|e| e.into_inner());
        n.at = opened::now();
        n.state = match &result {
            Ok(()) => State::Done,
            Err(Fail::Cancelled) => State::Cancelled,
            Err(e) => State::Failed(e.to_string()),
        };
        show(run, &n);
        result?;
    }
    Ok(())
}

fn steam_title(place: &Place, t: &Thing) -> String {
    let id = t.id.strip_prefix("steam:").unwrap_or_default();
    steam::games(&place.home).into_iter().find(|g| g.id == id).map(|g| g.name).unwrap_or_else(|| "Steam".into())
}

/// Which disk new things go to.
pub const PROGRAMS: &str = "programs";
pub const GAMES: &str = "games";

/// Chooses the disk for new things of a kind; what is there already moves along, except programs.
pub fn choose(place: &Place, what: &str, to: Option<&Disk>, run: &Path) -> Result<(), Fail> {
    if let Some(why) = to.and_then(|d| d.refuses(0, false)) {
        return Err(Fail::Refused(why));
    }
    match what {
        PROGRAMS => {
            if let Some(d) = to {
                // `settle` may run without the rights to make a folder on that disk.
                place.folder_on(&d.mount, person::PROGRAMS)?;
            }
            let _rights = as_person()?;
            let known = if to.is_some() { settling(place).into_iter().map(|t| t.home).collect() } else { vec![] };
            place.save(&Chosen { programs: to.map(Target::of), known })?;
            Ok(())
        }
        GAMES => {
            // Steam asks which library a game goes to; here it only gets one to offer.
            if let (Some(d), Some(root)) = (to, steam::roots(&place.home).first()) {
                if !steam::running(&Watcher::start(), &place.home) {
                    steam_folder(place, d)?;
                    let _rights = as_person()?;
                    if let Err(e) = steam::library_on(root, &d.mount) {
                        eprintln!("favor-place: Steam: {e}");
                    }
                }
            }
            let all: Vec<_> = things::game_folders(place).into_iter().map(|t| (t, to.cloned())).collect();
            move_all(place, &all, run)
        }
        folder => {
            let t = things::folder(place, folder).ok_or_else(|| Fail::Refused(folder.to_string()))?;
            move_all(place, &[(t, to.cloned())], run)
        }
    }
}

/// Programs whose place follows the chosen disk: those with a folder of their own on drive C:.
fn settling(place: &Place) -> Vec<Thing> {
    let all = things::programs(place).into_iter();
    all.filter(|t| t.class == person::PROGRAMS && t.home.starts_with(place.drive_c()) && !t.home.is_symlink()).collect()
}

/// New programs that installers put on drive C: go to the disk chosen for programs.
pub fn settle(place: &Place, disks: &[Disk], run: &Path) -> Result<usize, Fail> {
    let c = place.settings();
    let Some(d) = c.programs.as_ref().and_then(|t| t.find(disks)) else { return Ok(0) };
    let w = Watcher::start();
    let mut moved = 0;
    for t in settling(place).into_iter().filter(|t| !c.known.contains(&t.home)) {
        // An installer often starts the program at once: then the next time.
        if !w.who(&t.home, false).is_empty() {
            continue;
        }
        match move_all(place, &[(t, Some(d.clone()))], run) {
            Ok(()) => moved += 1,
            Err(Fail::Busy(_)) => {}
            Err(e) => return Err(e),
        }
    }
    Ok(moved)
}

/// After a program was removed: its link and its empty place on another disk go too. Files the
/// person or the program left there stay.
pub fn forget(home: &Path) -> std::io::Result<()> {
    let Ok(place) = fs::read_link(home) else { return Ok(()) };
    if moving::read_tag(&place).is_none_or(|t| t.home != home) || holds_files(&place) {
        return Ok(());
    }
    moving::remove(&place)?;
    moving::remove(&moving::tag_path(&place))?;
    fs::remove_file(home)
}

fn holds_files(p: &Path) -> bool {
    fs::symlink_metadata(p).is_ok_and(|m| !m.is_dir()) || fs::read_dir(p).into_iter().flatten().flatten().any(|e| holds_files(&e.path()))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::disk;
    use crate::things::tests::bed;

    fn stick(p: &Place) -> Disk {
        let mount = p.root.parent().unwrap().join("disk");
        fs::create_dir_all(&mount).unwrap();
        let (total, free) = disk::space(&mount);
        Disk { mount, name: "disk".into(), fs: "ext4".into(), uuid: "u1".into(), total, free, ..Default::default() }
    }

    fn program(p: &Place, name: &str) -> PathBuf {
        let dir = p.drive_c().join("Program Files").join(name);
        fs::create_dir_all(&dir).unwrap();
        fs::write(dir.join("a.exe"), "MZ").unwrap();
        let entry = format!("[Desktop Entry]\nName={name}\nExec=favor-win \"{}\"\n", dir.join("a.exe").display());
        fs::write(p.home.join(".local/share/applications").join(format!("{name}.desktop")), entry).unwrap();
        dir
    }

    #[test]
    fn a_program_goes_there_and_back_and_the_status_tells() {
        let (_t, p) = bed();
        let (d, run) = (stick(&p), p.root.join("run"));
        let dir = program(&p, "One");
        let t = things::find(&p, &format!("dir:{}", dir.display())).unwrap();
        move_all(&p, &[(t.clone(), Some(d.clone()))], &run).unwrap();
        assert_eq!(fs::read_link(&dir).unwrap(), d.mount.join("FavorOS/alex/Programs/One"));
        assert!(dir.join("a.exe").is_file());
        let s = status(&run).unwrap();
        assert_eq!((s.state, s.title.as_str(), s.to.as_str()), (State::Done, "One", "disk"));
        // The entry still leads to the same program, and it is on that disk now.
        let t = things::find(&p, &t.id).unwrap();
        move_all(&p, &[(t.clone(), Some(d.clone()))], &run).unwrap();
        assert!(!d.mount.join("FavorOS/alex/Programs/One 2").exists());
        move_all(&p, &[(t.clone(), None)], &run).unwrap();
        assert!(!dir.is_symlink() && dir.join("a.exe").is_file());
        assert_eq!(fs::read_dir(d.mount.join("FavorOS/alex/Programs")).unwrap().count(), 0);
        let fat = Disk { fs: "vfat".into(), ..d };
        assert!(matches!(move_all(&p, &[(t, Some(fat))], &run), Err(Fail::Refused(_))));
        assert!(matches!(status(&run).unwrap().state, State::Failed(_)));
        assert!(!cancel(&run));
    }

    #[test]
    fn new_programs_follow_the_chosen_disk() {
        let (_t, p) = bed();
        let (d, run) = (stick(&p), p.root.join("run"));
        let old = program(&p, "Old");
        assert_eq!(settle(&p, &[d.clone()], &run).unwrap(), 0);
        choose(&p, PROGRAMS, Some(&d), &run).unwrap();
        let new = program(&p, "New");
        // The disk is away: the program works where it is.
        assert_eq!(settle(&p, &[], &run).unwrap(), 0);
        assert_eq!(settle(&p, &[d.clone()], &run).unwrap(), 1);
        assert!(new.is_symlink() && !old.is_symlink());
        // Removed by its uninstaller: nothing stays. With files left: it stays.
        forget(&new).unwrap();
        assert!(new.is_symlink());
        fs::remove_file(new.join("a.exe")).unwrap();
        forget(&new).unwrap();
        assert!(new.symlink_metadata().is_err());
        assert_eq!(fs::read_dir(d.mount.join("FavorOS/alex/Programs")).unwrap().count(), 0);
        choose(&p, PROGRAMS, None, &run).unwrap();
        assert_eq!(p.settings(), Chosen::default());
    }

    #[test]
    fn folders_and_stores() {
        let (_t, p) = bed();
        let (d, run) = (stick(&p), p.root.join("run"));
        // Downloads is not there yet: it starts on the disk.
        choose(&p, "downloads", Some(&d), &run).unwrap();
        fs::write(p.home.join("Downloads/a"), "1").unwrap();
        assert!(d.mount.join("FavorOS/alex/Folders/Downloads/a").is_file());
        choose(&p, GAMES, Some(&d), &run).unwrap();
        assert!(p.home.join("Games").is_symlink() && p.home.join("Games/Rocket/bin").is_dir());
        assert!(p.drive_c().join("XboxGames").is_symlink());
        choose(&p, GAMES, None, &run).unwrap();
        assert!(!p.home.join("Games").is_symlink() && p.home.join("Games/Rocket/bin").is_dir());
        let ubuntu = things::find(&p, "box:ubuntu").unwrap();
        let held = box_lock(&p, &ubuntu).unwrap();
        assert!(matches!(move_thing(&p, &ubuntu, Some(&d), &|_, _, _| {}), Err(Fail::Busy(_))));
        drop(held);
        move_thing(&p, &ubuntu, Some(&d), &|_, _, _| {}).unwrap();
        assert!(d.mount.join("FavorOS/System/box-ubuntu/rootfs/etc/os-release").is_file());
        assert!(things::stores(&p).iter().any(|t| t.id == "box:ubuntu"));
        let stick = Disk { removable: true, ..d };
        let android = things::find(&p, "android").unwrap();
        assert!(matches!(move_thing(&p, &android, Some(&stick), &|_, _, _| {}), Err(Fail::Refused(_))));
    }
}
