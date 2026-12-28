//! Moves a folder (or one file) to another disk and leaves a link in its place, so that every
//! path to it still works. The order keeps everything whole at every moment: copy, read the copy
//! back, put the link in place of the folder in one step, and only then remove the old folder.
//! What was begun is written down first; after a power cut [`recover`] finishes or undoes it.
//!
//! One rule for every removal: what is at home, with its neighbours `.favor-new`, `.favor-old`
//! and `.favor-away`, is exactly what the move itself left there ([`Shape`]), and the other copy
//! is in sight and whole. Anything else is for the person to decide: nothing is removed, the note
//! stays, and [`release`] ends the matter with every copy kept.

use std::fs;
use std::io;
use std::path::{Path, PathBuf};

use favor_config::{away, i18n::size, tr};
use serde::{Deserialize, Serialize};

use crate::copy;
use crate::disk::{self, cstr, Disk};

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum Stage {
    Looking,
    Copying,
    Checking,
    Cleaning,
}

pub struct Control<'a> {
    pub stop: &'a dyn Fn() -> bool,
    pub report: &'a dyn Fn(Stage, u64, u64),
    /// Owners are kept too. Otherwise the copy belongs to the person.
    pub as_root: bool,
    /// Who uses the folder now; asked before and after copying.
    pub busy: &'a dyn Fn(&Path) -> Vec<String>,
}

#[derive(Debug)]
pub enum Fail {
    Cancelled,
    Busy(Vec<String>),
    Refused(String),
    Room { need: u64, free: u64 },
    DiskGone,
    /// The program changed its files meanwhile.
    Changed,
    Different(PathBuf),
    Clash(PathBuf),
    OtherDisk(PathBuf),
    Io(io::Error),
}

impl From<io::Error> for Fail {
    fn from(e: io::Error) -> Self {
        match e.raw_os_error() {
            Some(libc::ENOSPC | libc::EDQUOT) => Fail::Room { need: 0, free: 0 },
            // What a disk that was pulled out answers.
            Some(libc::EIO | libc::ENODEV | libc::ENXIO | libc::ENOTCONN | libc::EROFS | libc::ESHUTDOWN) => Fail::DiskGone,
            _ => Fail::Io(e),
        }
    }
}

impl std::fmt::Display for Fail {
    fn fmt(&self, f: &mut std::fmt::Formatter) -> std::fmt::Result {
        let t = match self {
            Fail::Cancelled => tr!("Отменено. Всё осталось на прежнем месте", "Cancelled. Everything is where it was", "Скасовано. Усе залишилося на місці"),
            Fail::Busy(who) => tr!("Сейчас работает: {}. Закройте и попробуйте снова", "Running now: {}. Close it and try again", "Зараз працює: {}. Закрийте й спробуйте ще раз", who.join(", ")),
            Fail::Refused(why) => why.clone(),
            Fail::Room { need: 0, .. } => tr!("На диске кончилось место. Всё осталось на прежнем месте", "The disk is full. Everything is where it was", "На диску скінчилося місце. Усе залишилося на місці"),
            Fail::Room { need, free } => tr!("Не хватает места: нужно {}, свободно {}.", "Not enough space: {} needed, {} free.", "Не вистачає місця: потрібно {}, вільно {}.", size(*need), size(*free)),
            Fail::DiskGone => tr!("Диск отключился. Ничего не потеряно: всё осталось на прежнем месте", "The disk was disconnected. Nothing is lost: everything is where it was", "Диск від'єднався. Нічого не втрачено: усе залишилося на місці"),
            Fail::Changed => tr!("Файлы менялись во время переноса. Закройте программу и попробуйте снова", "The files were changing during the move. Close the program and try again", "Файли змінювалися під час перенесення. Закрийте програму й спробуйте ще раз"),
            Fail::Different(p) => tr!("Копия не совпала с оригиналом: {}. Всё осталось на прежнем месте, проверьте диск", "The copy differs from the original: {}. Everything is where it was, check the disk", "Копія не збіглася з оригіналом: {}. Усе залишилося на місці, перевірте диск", p.display()),
            Fail::Clash(p) => tr!("Есть имена, которые различаются только большими и маленькими буквами: {}", "Some names differ only in large and small letters: {}", "Є назви, що різняться лише великими й малими літерами: {}", p.display()),
            Fail::OtherDisk(p) => tr!("Внутри есть папка с другого диска: {}", "There is a folder of another disk inside: {}", "Усередині є папка з іншого диска: {}", p.display()),
            Fail::Io(e) => e.to_string(),
        };
        f.write_str(&t)
    }
}

/// How far a move has come. Each step is written down before anything that relies on it.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
pub enum Step {
    #[default]
    Copying,
    /// The copy is whole and checked; home is about to change.
    Checked,
    /// Home has changed.
    Switched,
    /// The old folder is being removed.
    Cleaning,
}

/// One very folder or file, not another under its name.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct Same {
    inode: u64,
    born: u64,
}

impl Same {
    fn of_meta(m: &fs::Metadata) -> Self {
        use std::os::unix::fs::MetadataExt;
        let born = m.created().ok().and_then(|t| t.duration_since(std::time::UNIX_EPOCH).ok());
        Same { inode: m.ino(), born: born.map_or(0, |d| d.as_nanos() as u64) }
    }

    fn of(p: &Path) -> Option<Self> {
        fs::symlink_metadata(p).ok().map(|m| Same::of_meta(&m))
    }

    /// Through links.
    fn behind(p: &Path) -> Option<Self> {
        fs::metadata(p).ok().map(|m| Same::of_meta(&m))
    }
}

/// Home is settled; this place on another disk is still to be removed.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
struct Sweep {
    place: PathBuf,
    id: String,
    disk: String,
    /// What has to be at home for that: the copy that stays.
    keep: Option<Same>,
    /// The person used it: it goes only when everything in it is at home too.
    used: bool,
    begun: bool,
}

/// One move. `home`: where programs look for the folder; it never changes.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct Job {
    pub title: String,
    pub home: PathBuf,
    /// The new place on another disk, None: back to `home` itself.
    pub to: Option<PathBuf>,
    /// The place on another disk it is on now.
    pub from: Option<PathBuf>,
    /// The tags beside `to` and `from` have these: a disk with the same name may be another one.
    id: String,
    from_id: String,
    step: Step,
    /// The folder it was copied from.
    was: Option<Same>,
    /// The whole copy.
    copy: Option<Same>,
    sweep: Option<Sweep>,
    /// The disks of `to` and `from`: without a tag there is nothing else to know them by.
    disk: String,
    from_disk: String,
    /// What is found is not what the move left: the person decides.
    unclear: bool,
    /// They did. What is on a disk that was away gets its name when it is back.
    released: bool,
}

/// Beside a folder on another disk: whose it is. The disk alone tells it.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct Tag {
    pub title: String,
    pub home: PathBuf,
    /// Names there were the same in large and small letters.
    pub fold: bool,
    /// The move that made it.
    pub id: String,
    /// The computer, or the system on it, that it belongs to.
    pub pc: String,
    /// The number of the file system.
    pub disk: String,
}

/// Tells this system from others without giving away the number of the machine.
pub fn this_pc() -> String {
    let id = fs::read_to_string("/etc/machine-id").unwrap_or_default();
    let h = id.trim().bytes().chain(*b"favor-place").fold(0xcbf2_9ce4_8422_2325u64, |h, b| (h ^ u64::from(b)).wrapping_mul(0x100_0000_01b3));
    format!("{h:016x}")
}

/// Every change on a disk is counted, so that tests can cut the power after any of them.
pub(crate) fn changed() {
    #[cfg(test)]
    cut::changed();
}

fn beside(p: &Path, what: &str) -> PathBuf {
    let mut n = std::ffi::OsString::from(".");
    n.push(p.file_name().unwrap_or_default());
    n.push(what);
    p.with_file_name(n)
}

pub fn tag_path(place: &Path) -> PathBuf {
    beside(place, ".favor-place")
}

pub fn read_tag(place: &Path) -> Option<Tag> {
    serde_json::from_str(&fs::read_to_string(tag_path(place)).ok()?).ok()
}

fn new_of(p: &Path) -> PathBuf {
    beside(p, ".favor-new")
}

fn old_of(p: &Path) -> PathBuf {
    beside(p, ".favor-old")
}

pub(crate) fn there(p: &Path) -> bool {
    fs::symlink_metadata(p).is_ok()
}

pub(crate) fn is_link(p: &Path) -> bool {
    fs::symlink_metadata(p).is_ok_and(|m| m.is_symlink())
}

/// Removes a folder, a file or a link, never what a link leads to.
pub fn remove(p: &Path) -> io::Result<()> {
    if !there(p) {
        return Ok(());
    }
    #[cfg(test)]
    cut::piecemeal(p);
    remove_now(p)?;
    changed();
    Ok(())
}

fn remove_now(p: &Path) -> io::Result<()> {
    match fs::symlink_metadata(p) {
        Err(e) if e.kind() == io::ErrorKind::NotFound => Ok(()),
        Err(e) => Err(e),
        Ok(m) if m.is_dir() => {
            // A folder its owner may not write to would keep its files.
            match fs::remove_dir_all(p) {
                Err(e) if e.kind() == io::ErrorKind::PermissionDenied => {
                    open_folders(p);
                    fs::remove_dir_all(p)
                }
                r => r,
            }
        }
        Ok(_) => fs::remove_file(p),
    }
}

fn open_folders(p: &Path) {
    use std::os::unix::fs::PermissionsExt;
    let _ = fs::set_permissions(p, fs::Permissions::from_mode(0o700));
    for e in fs::read_dir(p).into_iter().flatten().flatten() {
        if e.file_type().is_ok_and(|t| t.is_dir()) {
            open_folders(&e.path());
        }
    }
}

pub(crate) fn rename(a: &Path, b: &Path) -> io::Result<()> {
    fs::rename(a, b)?;
    changed();
    Ok(())
}

pub(crate) fn link_at(to: &Path, at: &Path) -> io::Result<()> {
    std::os::unix::fs::symlink(to, at)?;
    changed();
    Ok(())
}

fn rename_with(a: &Path, b: &Path, flags: libc::c_uint) -> io::Result<()> {
    #[cfg(test)]
    if flags == libc::RENAME_EXCHANGE && cut::HALVES.get() {
        return Err(io::Error::from_raw_os_error(libc::EINVAL));
    }
    let (a, b) = (cstr(a)?, cstr(b)?);
    // SAFETY: both are valid C strings.
    match unsafe { libc::syscall(libc::SYS_renameat2, libc::AT_FDCWD, a.as_ptr(), libc::AT_FDCWD, b.as_ptr(), flags) } {
        0 => {
            changed();
            Ok(())
        }
        _ => Err(io::Error::last_os_error()),
    }
}

/// `new` and `at` change places. Where the file system cannot do it in one step, `at` first goes
/// aside to `old`; [`recover`] knows that state too.
fn swap(new: &Path, at: &Path, old: &Path) -> io::Result<()> {
    match rename_with(new, at, libc::RENAME_EXCHANGE) {
        Err(e) if matches!(e.raw_os_error(), Some(libc::EINVAL | libc::ENOSYS)) => {}
        r => return r,
    }
    rename(at, old)?;
    if let Err(e) = rename(new, at) {
        rename(old, at)?;
        return Err(e);
    }
    rename(old, new)
}

/// Only one at a time moves things or puts them in order.
pub(crate) fn lock(dir: &Path) -> io::Result<fs::File> {
    use std::os::fd::AsRawFd;
    let f = fs::OpenOptions::new().create(true).truncate(false).write(true).open(dir.join("lock"))?;
    // A program being started holds a copy of every open file for a moment.
    for _ in 0..20 {
        // SAFETY: a valid descriptor; the lock goes with it.
        if unsafe { libc::flock(f.as_raw_fd(), libc::LOCK_EX | libc::LOCK_NB) } == 0 {
            return Ok(f);
        }
        std::thread::sleep(std::time::Duration::from_millis(50));
    }
    Err(io::ErrorKind::WouldBlock.into())
}

pub(crate) fn write_whole(p: &Path, text: &str) -> io::Result<()> {
    use std::io::Write;
    let new = p.with_extension("part");
    let mut f = fs::File::create(&new)?;
    f.write_all(text.as_bytes())?;
    f.sync_all()?;
    changed();
    rename(&new, p)?;
    fs::File::open(p.parent().unwrap_or(Path::new("/")))?.sync_all()
}

fn note_of(dir: &Path, job: &Job) -> PathBuf {
    dir.join(format!("{}.job", job.id))
}

fn save(dir: &Path, job: &Job) -> io::Result<()> {
    write_whole(&note_of(dir, job), &serde_json::to_string(job)?)
}

fn journals(dir: &Path) -> Vec<PathBuf> {
    let all = fs::read_dir(dir).into_iter().flatten().flatten().map(|e| e.path());
    all.filter(|p| p.extension().is_some_and(|x| x == "job")).collect()
}

fn jobs(dir: &Path) -> Vec<Job> {
    let read = |f: PathBuf| {
        let id = f.file_stem()?.to_str()?.to_string();
        let job: Job = serde_json::from_str(&fs::read_to_string(f).ok()?).ok()?;
        (job.id == id).then_some(job)
    };
    let mut all: Vec<Job> = journals(dir).into_iter().filter_map(read).collect();
    // One whose home has just changed tells it to those that only have to clean up.
    all.sort_by_key(|j| (j.sweep.is_some(), j.id.clone()));
    all
}

/// Finishes or undoes what was interrupted. What waits for a disk that is not here stays noted.
/// Returns what has just turned out to be for the person to decide.
pub fn recover(dir: &Path, disks: &[Disk]) -> Vec<Unclear> {
    lock(dir).map(|_lock| recover_locked(dir, disks)).unwrap_or_default()
}

pub(crate) fn recover_locked(dir: &Path, disks: &[Disk]) -> Vec<Unclear> {
    let mut asked = Vec::new();
    // Notes that were not written to the end.
    for e in fs::read_dir(dir).into_iter().flatten().flatten().filter(|e| e.path().extension().is_some_and(|x| x == "part")) {
        let _ = remove(&e.path());
    }
    for mut job in jobs(dir) {
        // An earlier one in this very list may have changed it.
        if let Some(now) = jobs(dir).into_iter().find(|j| j.id == job.id) {
            job = now;
        }
        let known = job.unclear;
        match find_again(&mut job, dir, disks).and_then(|()| settle(&mut job, dir)) {
            Ok(Left::Nothing) => {
                let _ = remove(&note_of(dir, &job));
            }
            Ok(Left::Unclear) if !known => asked.push(Unclear::of(&job)),
            Ok(_) => {}
            Err(e) => eprintln!("favor-place: {}: {e}", job.home.display()),
        }
    }
    asked
}

/// `FavorOS/<whose>/<class>/<name>`: the part of a place that stays when the disk is connected
/// under another name.
pub(crate) fn tail(place: &Path) -> Option<PathBuf> {
    let all: Vec<_> = place.components().collect();
    let at = all.iter().rposition(|c| c.as_os_str() == away::FOLDER)?;
    Some(all[at..].iter().collect())
}

/// The disk may be connected under another name now.
fn find_again(job: &mut Job, dir: &Path, disks: &[Disk]) -> io::Result<()> {
    let before = job.clone();
    let look = |place: &mut PathBuf, id: &str, disk: &str| {
        if tag_id(place).as_deref() == Some(id) {
            return;
        }
        let Some(rest) = tail(place) else { return };
        let all = || disks.iter().filter(|d| !d.system).map(|d| (d, d.mount.join(&rest)));
        if let Some((_, p)) = all().find(|(_, p)| tag_id(p).as_deref() == Some(id)).or_else(|| all().find(|(d, _)| !disk.is_empty() && d.uuid == disk)) {
            *place = p;
        }
    };
    if let Some(to) = &mut job.to {
        look(to, &job.id, &job.disk);
    }
    if let Some(from) = &mut job.from {
        look(from, &job.from_id, &job.from_disk);
    }
    if let Some(s) = &mut job.sweep {
        look(&mut s.place, &s.id, &s.disk);
    }
    if *job != before { save(dir, job) } else { Ok(()) }
}

pub(crate) fn tag_id(place: &Path) -> Option<String> {
    read_tag(place).map(|t| t.id).filter(|i| !i.is_empty())
}

/// The place is in sight, and it is the one of that move, not of another disk with its name.
fn visible(place: &Path, id: &str) -> bool {
    there(place) && tag_id(place).as_deref() == Some(id)
}

/// The disk of a place there is connected: the folder `FavorOS` on it can be seen.
fn reachable(place: &Path) -> bool {
    let base = place.ancestors().find(|a| a.file_name().is_some_and(|n| n == away::FOLDER));
    base.is_none_or(Path::is_dir)
}

/// What home and its neighbours look like. Only what the move itself can leave has a name.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Shape {
    Before,
    /// Between the steps of a swap that the file system cannot do in one.
    Between,
    After,
    Other,
}

/// The link leads to `place`, maybe under an old name of its disk, and not to `other`.
fn leads(link: &Path, place: Option<&PathBuf>, other: Option<&PathBuf>) -> bool {
    let (Ok(l), Some(place)) = (fs::read_link(link), place) else { return false };
    l == *place || tail(&l).is_some() && tail(&l) == tail(place) && other.and_then(|o| tail(o)) != tail(place)
}

/// While the disk is away a plain folder may stand in for the link, which waits beside it.
fn link_of(home: &Path) -> PathBuf {
    let waits = away_name(home);
    if there(&waits) { waits } else { home.to_path_buf() }
}

fn shape(job: &Job) -> Shape {
    let (home, new, old) = (&job.home, &new_of(&job.home), &old_of(&job.home));
    let at = &link_of(home);
    if at != home && (!is_link(at) || is_link(home)) {
        return Shape::Other;
    }
    let none = |p: &Path| !there(p);
    let to = |p: &Path| leads(p, job.to.as_ref(), job.from.as_ref());
    let from = |p: &Path| leads(p, job.from.as_ref(), job.to.as_ref());
    let is = |p: &Path, s: Option<Same>| s.is_some() && !is_link(p) && Same::of(p) == s;
    // The folder that is or was home, and the link that is or was in its place.
    let was = |p: &Path| is(p, job.was);
    let copy = |p: &Path| is(p, job.copy) || job.step == Step::Copying && there(p) && !is_link(p);
    // One of the two neighbours is that, the other is not there.
    let beside = |a: &dyn Fn(&Path) -> bool| a(new) && none(old) || none(new) && a(old);
    let nobody = none(new) && none(old);
    let found = match (&job.from, &job.to) {
        (None, Some(_)) => {
            if was(at) && (nobody || beside(&to)) {
                Shape::Before
            } else if to(at) && (nobody || beside(&was)) {
                Shape::After
            } else if none(at) && (to(new) && was(old) || was(new) && to(old)) {
                Shape::Between
            } else {
                Shape::Other
            }
        }
        (Some(_), None) => {
            if from(at) && (nobody || beside(&copy)) {
                Shape::Before
            } else if is(at, job.copy) && (nobody || beside(&from)) {
                Shape::After
            } else if none(at) && (copy(new) && from(old) || from(new) && copy(old)) {
                Shape::Between
            } else {
                Shape::Other
            }
        }
        // One link takes the place of the other in one step.
        (Some(_), Some(_)) => {
            if from(at) && (nobody || to(new) && none(old)) {
                Shape::Before
            } else if to(at) && (nobody || from(new) && none(old)) {
                Shape::After
            } else {
                Shape::Other
            }
        }
        (None, None) => Shape::Other,
    };
    // What was written down says which of them it can be.
    match (found, job.step) {
        (Shape::Before, Step::Copying | Step::Checked) => found,
        (Shape::Between, Step::Checked) => found,
        (Shape::After, Step::Checked | Step::Switched | Step::Cleaning) => found,
        _ => Shape::Other,
    }
}

#[derive(Debug, PartialEq, Eq)]
enum Left {
    Nothing,
    /// A disk is away.
    Later,
    Unclear,
}

fn settle(job: &mut Job, dir: &Path) -> io::Result<Left> {
    if job.released {
        return show_far(job);
    }
    let mut left = settle_step(job, dir)?;
    if left == Left::Unclear && Unclear::of(job).places.is_empty() {
        // The person took everything away; there is nothing to decide about.
        show_hidden(&job.home)?;
        left = show_far(job)?;
    }
    let unclear = left == Left::Unclear;
    if job.unclear != unclear && left != Left::Nothing {
        job.unclear = unclear;
        save(dir, job)?;
    }
    Ok(left)
}

fn settle_step(job: &mut Job, dir: &Path) -> io::Result<Left> {
    if job.sweep.is_some() {
        return sweep(job, dir);
    }
    let (home, new, old) = (job.home.clone(), new_of(&job.home), old_of(&job.home));
    if !home.parent().is_some_and(Path::is_dir) {
        return Ok(Left::Later);
    }
    let mut now = shape(job);
    if now == Shape::Between {
        rename(&old, &home)?;
        now = shape(job);
    }
    let sweep_later = |place: &PathBuf, id: &str, disk: &str, keep, used| Some(Sweep { place: place.clone(), id: id.into(), disk: disk.into(), keep, used, begun: false });
    match now {
        Shape::Before => {
            // Home is as it was. Only the copy and the unused link go.
            if job.from.as_ref().is_some_and(|f| !visible(f, &job.from_id)) {
                return Ok(Left::Later);
            }
            remove(&new)?;
            remove(&old)?;
            let Some(to) = &job.to else { return Ok(Left::Nothing) };
            job.sweep = sweep_later(to, &job.id, &job.disk, job.was, false);
        }
        Shape::After => {
            hand_over(job, dir)?;
            if let Some(to) = &job.to {
                if !visible(to, &job.id) {
                    return Ok(Left::Later);
                }
                if job.copy.is_none() || Same::of(to) != job.copy {
                    return Ok(Left::Unclear);
                }
            }
            let Some(from) = job.from.clone() else {
                // The old folder is beside its link.
                let Some(kept) = [new, old].into_iter().find(|p| there(p)) else { return Ok(Left::Nothing) };
                if job.step != Step::Cleaning {
                    if !job.to.as_ref().is_some_and(|to| copy::covers(&kept, to)) {
                        return Ok(Left::Unclear);
                    }
                    job.step = Step::Cleaning;
                    save(dir, job)?;
                }
                remove(&kept)?;
                return Ok(Left::Nothing);
            };
            remove(&new)?;
            remove(&old)?;
            job.sweep = sweep_later(&from, &job.from_id, &job.from_disk, job.copy, true);
        }
        Shape::Between | Shape::Other => return Ok(Left::Unclear),
    }
    save(dir, job)?;
    sweep(job, dir)
}

/// What still waits for a disk to be cleaned had the old folder for its other copy; now it has the
/// new one.
fn hand_over(job: &Job, dir: &Path) -> io::Result<()> {
    for mut j in jobs(dir).into_iter().filter(|j| j.home == job.home && j.id != job.id) {
        let Some(s) = j.sweep.as_mut().filter(|s| s.keep.is_some() && s.keep == job.was) else { continue };
        s.keep = job.copy;
        save(dir, &j)?;
    }
    Ok(())
}

/// Removes a place on another disk with its tag and the unfinished copy, when what is at home is
/// still what has to stay.
fn sweep(job: &mut Job, dir: &Path) -> io::Result<Left> {
    let Some(mut s) = job.sweep.clone() else { return Ok(Left::Nothing) };
    if !reachable(&s.place) {
        return Ok(Left::Later);
    }
    match tag_id(&s.place) {
        // Another disk with the name of ours.
        Some(id) if id != s.id => return Ok(Left::Later),
        // The tag goes last; what has none is not ours.
        None => {
            remove(&tag_path(&s.place).with_extension("part"))?;
            return Ok(Left::Nothing);
        }
        _ => {}
    }
    if !there(&s.place) && !there(&new_of(&s.place)) {
        remove(&tag_path(&s.place))?;
        return Ok(Left::Nothing);
    }
    let at = link_of(&job.home);
    if s.keep.is_none() || Same::behind(&at) != s.keep {
        return Ok(if is_link(&at) && !at.exists() { Left::Later } else { Left::Unclear });
    }
    if leads(&at, Some(&s.place), None) && at.canonicalize().ok() == s.place.canonicalize().ok() {
        return Ok(Left::Unclear);
    }
    if !s.begun {
        if s.used && !copy::covers(&s.place, &at) {
            return Ok(Left::Unclear);
        }
        s.begun = true;
        job.sweep = Some(s.clone());
        save(dir, job)?;
    }
    remove(&new_of(&s.place))?;
    remove(&s.place)?;
    remove(&tag_path(&s.place))?;
    Ok(Left::Nothing)
}

/// A move that ended in a way it does not know: every copy is kept until the person has looked.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Unclear {
    pub id: String,
    pub title: String,
    pub places: Vec<PathBuf>,
}

impl Job {
    /// `to`: the new place, and the number of the file system it is on.
    pub fn new(title: &str, home: &Path, to: Option<(PathBuf, String)>) -> Self {
        let (to, disk) = to.map_or((None, String::new()), |(p, d)| (Some(p), d));
        Job { title: title.into(), home: home.into(), to, disk, ..Job::default() }
    }
}

impl Unclear {
    fn of(job: &Job) -> Self {
        let near = [job.home.clone(), new_of(&job.home), old_of(&job.home)];
        let near = near.into_iter().filter(|p| there(p) && !is_link(p));
        // One on a disk that is away is told too.
        let far = [job.to.as_ref().map(|p| (p, &job.id)), job.from.as_ref().map(|p| (p, &job.from_id))];
        let far = far.into_iter().flatten().filter(|(p, id)| !reachable(p) || tag_id(p).as_ref() == Some(id));
        let far = far.filter_map(|(p, _)| [p.clone(), new_of(p)].into_iter().find(|q| !reachable(p) || there(q)));
        Unclear { id: job.id.clone(), title: job.title.clone(), places: near.chain(far).collect() }
    }

    /// Where the copies are, for the person.
    pub fn text(&self) -> String {
        let all: Vec<String> = self.places.iter().map(|p| p.display().to_string()).collect();
        tr!("Перенос «{}» прервался, а папка с тех пор изменилась. Ничего не удалено, копии здесь: {}. Завершить: Настройки → Память", "The move of “{}” was interrupted, and the folder has changed since. Nothing was deleted; the copies are here: {}. To finish it: Settings → Storage", "Перенесення «{}» перервалося, а тека відтоді змінилася. Нічого не видалено, копії тут: {}. Завершити: Налаштування → Пам'ять", self.title, all.join("; "))
    }
}

pub fn unclear(dir: &Path) -> Vec<Unclear> {
    jobs(dir).iter().filter(|j| j.unclear).map(Unclear::of).collect()
}

/// Places on other disks that some move still has to do with.
pub(crate) fn in_work(dir: &Path) -> Vec<PathBuf> {
    jobs(dir).into_iter().flat_map(|j| [j.to, j.from, j.sweep.map(|s| s.place)]).flatten().collect()
}

/// A name nobody has beside `home`, for what the person finds there besides.
pub(crate) fn free_beside(home: &Path) -> PathBuf {
    let name = home.file_name().unwrap_or_default().to_string_lossy().into_owned();
    let beside = tr!("{} (на этом компьютере)", "{} (on this computer)", "{} (на цьому комп'ютері)", name);
    let names = std::iter::once(beside.clone()).chain((2..).map(|n| format!("{beside} {n}")));
    let free = names.map(|n| home.with_file_name(n)).find(|p| !there(p));
    free.unwrap_or_else(|| home.with_extension("old"))
}

/// Hidden neighbours of `home` get a name the person sees. A link is no copy and goes.
fn show_hidden(home: &Path) -> io::Result<()> {
    for p in [new_of(home), old_of(home)] {
        if is_link(&p) {
            remove(&p)?;
        } else if there(&p) {
            rename(&p, &free_beside(home))?;
        }
    }
    Ok(())
}

/// The same on the disk: with its tag the place is then a left-over that can be cleaned.
fn show_far(job: &Job) -> io::Result<Left> {
    let Some(to) = &job.to else { return Ok(Left::Nothing) };
    if !reachable(to) {
        return Ok(Left::Later);
    }
    match tag_id(to) {
        Some(id) if id != job.id => return Ok(Left::Later),
        None => remove(&tag_path(to).with_extension("part"))?,
        Some(_) if there(to) => {}
        Some(_) if there(&new_of(to)) => rename(&new_of(to), to)?,
        Some(_) => remove(&tag_path(to))?,
    }
    Ok(Left::Nothing)
}

/// The person has read where the copies are: all of them stay, none is hidden, the move is over.
pub fn release(dir: &Path, id: &str) -> io::Result<()> {
    let _lock = lock(dir)?;
    let Some(mut job) = jobs(dir).into_iter().find(|j| j.id == id && j.unclear) else { return Ok(()) };
    let (home, new, old) = (&job.home, new_of(&job.home), old_of(&job.home));
    let whole = [new, old].into_iter().find(|p| Same::of(p).is_some_and(|s| Some(s) == job.was || Some(s) == job.copy));
    if let Some(p) = whole.filter(|_| !there(home) && !there(&away_name(home)) && job.step != Step::Cleaning) {
        // Nothing is at home: what is known to be whole goes back there.
        rename(&p, home)?;
    }
    if job.sweep.is_none() {
        show_hidden(home)?;
    }
    if show_far(&job)? == Left::Later {
        job.released = true;
        job.unclear = false;
        return save(dir, &job);
    }
    remove(&note_of(dir, &job))
}

pub(crate) fn new_id() -> String {
    static N: std::sync::atomic::AtomicU32 = std::sync::atomic::AtomicU32::new(0);
    let now = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).unwrap_or_default().as_nanos() as u64;
    format!("{now:016x}-{:x}-{:x}", std::process::id(), N.fetch_add(1, std::sync::atomic::Ordering::Relaxed))
}

/// Which moves the link at `home` can come from; another computer's disk may have a folder with
/// the same names.
fn links_file(dir: &Path, home: &Path) -> PathBuf {
    let h = home.to_string_lossy().bytes().fold(5381u64, |h, b| h.wrapping_mul(33) ^ u64::from(b));
    dir.join(format!("{h:016x}.link"))
}

pub(crate) fn link_is_from(dir: &Path, home: &Path, id: &str) -> bool {
    let known: Option<Vec<String>> = fs::read_to_string(links_file(dir, home)).ok().and_then(|t| serde_json::from_str(&t).ok());
    known.is_none_or(|k| k.iter().any(|i| i == id))
}

/// Moves the folder. An error: everything is where it was. `dir`: where what is going on is noted.
pub fn run(job: &Job, dir: &Path, c: &Control) -> Result<(), Fail> {
    fs::create_dir_all(dir)?;
    let _lock = lock(dir).map_err(|_| Fail::Refused(tr!("Уже идёт другой перенос", "Another move is going on", "Уже триває інше перенесення")))?;
    recover_locked(dir, &[]);
    let home = &job.home;
    let meta = fs::symlink_metadata(home)?;
    let from = if meta.is_symlink() { Some(fs::read_link(home)?) } else { None };
    if from.as_ref().is_some_and(|f| !f.components().any(|c| c.as_os_str() == away::FOLDER)) {
        return Err(Fail::Refused(tr!("Это ссылка, которую сделали вы сами", "This is a link you made yourself", "Це посилання, яке ви зробили самі")));
    }
    let src = from.clone().unwrap_or_else(|| home.clone());
    if !src.exists() {
        return Err(Fail::DiskGone);
    }
    if job.to == from {
        return Ok(());
    }
    if from.as_ref().and_then(|f| tag_id(f)).is_some_and(|id| !link_is_from(dir, home, &id)) {
        // Another disk has the name of ours.
        return Err(Fail::DiskGone);
    }
    // One that did not end: its copies are for the person to look at first.
    if let Some(j) = jobs(dir).iter().find(|j| j.home == *home && !j.released && (j.unclear || j.sweep.is_none())) {
        return Err(Fail::Refused(Unclear::of(j).text()));
    }
    let taken = |to: &PathBuf| there(to) || there(&tag_path(to)) || from.as_ref().is_some_and(|f| tail(f).is_some() && tail(f) == tail(to));
    if let Some(to) = job.to.as_ref().filter(|to| taken(to)) {
        return Err(Fail::Refused(tr!("На диске уже есть {}", "The disk already has {}", "На диску вже є {}", to.display())));
    }
    // Left with no note of what it is: it may be the only whole folder, so the person sees it.
    show_hidden(home)?;
    let quiet = |p: &Path| match (c.busy)(p) {
        who if who.is_empty() => Ok(()),
        who => Err(Fail::Busy(who)),
    };
    quiet(&src)?;
    (c.report)(Stage::Looking, 0, 0);
    let tree = copy::look(&src, c.stop)?;
    let tag = from.as_ref().and_then(|f| read_tag(f));
    // The copy is made beside its final name, so it can be told from a whole one.
    let (part, target_dir) = match &job.to {
        Some(to) => (new_of(to), to.parent().ok_or(Fail::Changed)?.to_path_buf()),
        None => (new_of(home), home.parent().ok_or(Fail::Changed)?.to_path_buf()),
    };
    let fold = match (&job.to, &tag) {
        (Some(_), Some(t)) => t.fold,
        (Some(_), None) => copy::folds(&src),
        (None, t) => t.as_ref().is_some_and(|t| t.fold) || copy::folds(&src),
    };
    if fold || job.to.is_none() && copy::folds(&target_dir) {
        if let Some(p) = copy::clashes(&tree) {
            return Err(Fail::Clash(p));
        }
    }
    let free = disk::space(&target_dir).1;
    let need = tree.needs + tree.needs / 50 + (64 << 20);
    if free < need {
        return Err(Fail::Room { need, free });
    }
    let was = Same::of(&src);
    let from_disk = tag.as_ref().map(|t| t.disk.clone()).unwrap_or_default();
    // Without its tag the place cannot be told from one on another disk.
    let from_id = match (&from, tag) {
        (Some(f), Some(t)) if t.id.is_empty() => {
            let id = new_id();
            write_tag(f, &Tag { id: id.clone(), ..t })?;
            id
        }
        (Some(_), Some(t)) => t.id,
        (Some(f), None) => {
            let id = new_id();
            write_tag(f, &Tag { title: job.title.clone(), home: home.clone(), fold, id: id.clone(), pc: this_pc(), disk: String::new() })?;
            id
        }
        (None, _) => String::new(),
    };
    let mut job = Job {
        title: job.title.clone(),
        home: home.clone(),
        to: job.to.clone(),
        disk: job.disk.clone(),
        id: new_id(),
        was,
        from,
        from_id,
        from_disk,
        ..Job::default()
    };
    save(dir, &job)?;
    let undo = |e: Fail, job: &mut Job| {
        job.step = Step::Copying;
        match settle(job, dir) {
            Ok(Left::Nothing) => drop(remove(&note_of(dir, job))),
            Ok(_) => {}
            Err(e) => eprintln!("favor-place: {}: {e}", job.home.display()),
        }
        // An error of a disk that is no longer there says little.
        let gone = [Some(&src), job.to.as_ref()].into_iter().flatten().any(|p| !reachable(p));
        if gone && !matches!(e, Fail::Cancelled) { Fail::DiskGone } else { e }
    };
    if let Err(e) = copy_and_check(&job, &tree, &src, &part, fold, &quiet, c) {
        return Err(undo(e, &mut job));
    }
    job.copy = Same::of(job.to.as_ref().unwrap_or(&part));
    job.step = Step::Checked;
    let known = serde_json::to_string(&[&job.from_id, &job.id]).map_err(io::Error::from)?;
    let noted = save(dir, &job).and_then(|()| write_whole(&links_file(dir, home), &known));
    if let Err(e) = noted.map_err(Fail::from).and_then(|()| switch(&job, &part)) {
        if shape(&job) == Shape::Between {
            let _ = rename(&old_of(home), home);
        }
        match shape(&job) {
            Shape::Before => return Err(undo(e, &mut job)),
            // It has changed all the same.
            Shape::After => {}
            _ => return Err(e),
        }
    }
    // Opened in the moment of the change: it goes on writing into the old folder.
    let left = if job.from.is_some() { src.clone() } else { new_of(home) };
    let who = (c.busy)(&left);
    if !who.is_empty() && back(&job).is_ok() {
        return Err(undo(Fail::Busy(who), &mut job));
    }
    job.step = Step::Switched;
    if let Err(e) = save(dir, &job) {
        eprintln!("favor-place: {}: {e}", home.display());
    }
    (c.report)(Stage::Cleaning, 0, 0);
    match settle(&mut job, dir) {
        Ok(Left::Nothing) => drop(remove(&note_of(dir, &job))),
        // The move is done; what could not be removed yet is removed another time.
        Ok(_) => {}
        Err(e) => eprintln!("favor-place: {}: {e}", home.display()),
    }
    Ok(())
}

fn write_tag(place: &Path, tag: &Tag) -> io::Result<()> {
    write_whole(&tag_path(place), &serde_json::to_string(tag)?)
}

fn copy_and_check(job: &Job, tree: &copy::Tree, src: &Path, part: &Path, fold: bool, quiet: &dyn Fn(&Path) -> Result<(), Fail>, c: &Control) -> Result<(), Fail> {
    // At home a folder comes out as its neighbours are, unless it was different from them.
    let wanted = if job.to.is_some() || !fold { Some(fold) } else { None };
    if let Some(to) = &job.to {
        // First of all: by it the unfinished copy is found again.
        write_tag(to, &Tag { title: job.title.clone(), home: job.home.clone(), fold, id: job.id.clone(), pc: this_pc(), disk: job.disk.clone() })?;
    }
    copy::copy(tree, src, part, wanted, c)?;
    if let Some(to) = &job.to {
        rename_with(part, to, libc::RENAME_NOREPLACE).or_else(|e| if there(to) { Err(e) } else { rename(part, to) })?;
    }
    copy::sync(part.parent().unwrap_or(part))?;
    quiet(src)?;
    if !copy::look(src, c.stop)?.same(tree) {
        return Err(Fail::Changed);
    }
    if (c.stop)() {
        return Err(Fail::Cancelled);
    }
    Ok(())
}

/// Puts the link, or the folder itself, in its place.
fn switch(job: &Job, part: &Path) -> Result<(), Fail> {
    let (home, new, old) = (&job.home, new_of(&job.home), old_of(&job.home));
    match &job.to {
        Some(to) => {
            link_at(to, &new)?;
            if job.from.is_some() { rename(&new, home)? } else { swap(&new, home, &old)? }
        }
        None => swap(part, home, &old)?,
    }
    fs::File::open(home.parent().unwrap_or(Path::new("/")))?.sync_all()?;
    Ok(())
}

/// Undoes [`switch`] while the old folder is still there.
fn back(job: &Job) -> io::Result<()> {
    let (home, new, old) = (&job.home, new_of(&job.home), old_of(&job.home));
    match (&job.from, &job.to) {
        (Some(from), Some(_)) => {
            link_at(from, &new)?;
            rename(&new, home)
        }
        _ => swap(&new, home, &old),
    }
}

/// `place` on another disk has no link that leads to it: its program was removed, or it belongs to
/// another computer or an earlier system. The second is what the tag says of it.
pub fn is_left_over(place: &Path) -> Option<bool> {
    let tag = read_tag(place)?;
    let foreign = tag.pc != this_pc();
    let ours = |l: &Path| fs::read_link(l).is_ok_and(|l| l == place || tail(&l).is_some() && tail(&l) == tail(place));
    let known = tag.home.parent().is_some_and(Path::is_dir) || foreign;
    (known && !ours(&tag.home) && !there(&away_name(&tag.home))).then_some(foreign)
}

pub fn away_name(home: &Path) -> PathBuf {
    beside(home, ".favor-away")
}

#[cfg(test)]
pub(crate) mod cut {
    use std::cell::Cell;
    use std::path::Path;

    /// What the thread is thrown out with when the power goes.
    pub struct Power;

    thread_local! {
        /// So many more changes reach the disk.
        pub static LEFT: Cell<u32> = const { Cell::new(u32::MAX) };
        /// The file system cannot exchange two names in one step.
        pub static HALVES: Cell<bool> = const { Cell::new(false) };
        /// Disks of tests are connected in folders of their own, not in /run/media.
        pub static ANY_FOLDER: Cell<bool> = const { Cell::new(false) };
    }

    pub fn changed() {
        match LEFT.get() {
            u32::MAX => {}
            0 | 1 => {
                LEFT.set(u32::MAX);
                std::panic::resume_unwind(Box::new(Power));
            }
            n => LEFT.set(n - 1),
        }
    }

    /// The power goes after `n` changes; false: the work was done before that.
    pub fn after(n: u32, work: impl FnOnce()) -> bool {
        LEFT.set(n);
        let r = std::panic::catch_unwind(std::panic::AssertUnwindSafe(work));
        LEFT.set(u32::MAX);
        match r {
            Ok(()) => false,
            Err(e) if e.is::<Power>() => true,
            Err(e) => std::panic::resume_unwind(e),
        }
    }

    /// What is inside goes one by one, as it does on a disk.
    pub fn piecemeal(p: &Path) {
        if LEFT.get() == u32::MAX || !p.symlink_metadata().is_ok_and(|m| m.is_dir()) {
            return;
        }
        for e in std::fs::read_dir(p).into_iter().flatten().flatten() {
            let e = e.path();
            piecemeal(&e);
            if super::remove_now(&e).is_ok() {
                changed();
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::cell::Cell;
    use std::os::unix::fs::{symlink, MetadataExt, PermissionsExt};

    struct Bed {
        t: tempfile::TempDir,
    }

    const NOBODY: &dyn Fn(&Path) -> Vec<String> = &|_| vec![];

    impl Bed {
        fn new() -> Self {
            let b = Bed { t: tempfile::tempdir().unwrap() };
            let app = b.app();
            fs::create_dir_all(app.join("bin/deep")).unwrap();
            fs::create_dir_all(app.join("empty")).unwrap();
            fs::write(app.join("bin/run"), b"#!/bin/sh\n").unwrap();
            fs::set_permissions(app.join("bin/run"), fs::Permissions::from_mode(0o755)).unwrap();
            fs::write(app.join("bin/deep/data"), (0..3_000_000u32).map(|i| (i % 251) as u8).collect::<Vec<_>>()).unwrap();
            fs::hard_link(app.join("bin/run"), app.join("bin/run2")).unwrap();
            symlink("bin/run", app.join("start")).unwrap();
            symlink("/nowhere/at/all", app.join("dangling")).unwrap();
            fs::write(app.join("Имя с пробелом"), "x").unwrap();
            fs::write(app.join("bin/sealed"), "x").unwrap();
            fs::set_permissions(app.join("bin/sealed"), fs::Permissions::from_mode(0o400)).unwrap();
            fs::set_permissions(app.join("empty"), fs::Permissions::from_mode(0o555)).unwrap();
            for d in ["one", "two"] {
                fs::create_dir_all(b.disk(d)).unwrap();
            }
            b
        }
        fn app(&self) -> PathBuf {
            self.t.path().join("c/Game")
        }
        fn disk(&self, n: &str) -> PathBuf {
            self.t.path().join(n).join("FavorOS/alex/Programs")
        }
        fn copy(&self, d: &str) -> PathBuf {
            self.disk(d).join(if d == "one" { "Game" } else { "Game 2" })
        }
        fn notes(&self) -> PathBuf {
            self.t.path().join("notes")
        }
        fn job(&self, to: Option<&str>) -> Job {
            Job::new("Game", &self.app(), to.map(|d| (self.copy(d), String::new())))
        }
        fn go(&self, to: Option<&str>, stop: &dyn Fn() -> bool, busy: &dyn Fn(&Path) -> Vec<String>) -> Result<(), Fail> {
            run(&self.job(to), &self.notes(), &Control { stop, report: &|_, _, _| {}, as_root: false, busy })
        }
        /// Everything of the program is there, wherever it is.
        fn whole(&self) {
            let app = self.app();
            assert_eq!(fs::read(app.join("start")).unwrap(), b"#!/bin/sh\n");
            assert_eq!(fs::metadata(app.join("bin/run")).unwrap().mode() & 0o777, 0o755);
            for (name, mode) in [("bin/sealed", 0o400), ("empty", 0o555)] {
                assert_eq!(fs::metadata(app.join(name)).unwrap().mode() & 0o777, mode, "{name}");
            }
            assert_eq!(fs::metadata(app.join("bin/run")).unwrap().ino(), fs::metadata(app.join("bin/run2")).unwrap().ino());
            let data = fs::read(app.join("bin/deep/data")).unwrap();
            assert!(data.len() == 3_000_000 && data.iter().enumerate().all(|(i, b)| *b == (i as u32 % 251) as u8));
            assert_eq!(fs::read_link(app.join("dangling")).unwrap(), Path::new("/nowhere/at/all"));
            assert!(app.join("empty").is_dir() && app.join("Имя с пробелом").is_file());
        }
        /// Nothing else is left anywhere.
        fn clean(&self, on: &[&str]) {
            let names = |p: PathBuf| fs::read_dir(p).unwrap().flatten().map(|e| e.file_name().to_string_lossy().into_owned()).collect::<Vec<_>>();
            assert_eq!(names(self.t.path().join("c")), ["Game"]);
            for d in ["one", "two"] {
                assert_eq!(names(self.disk(d)).len(), if on.contains(&d) { 2 } else { 0 }, "{d}");
            }
            assert!(journals(&self.notes()).is_empty());
        }
    }

    impl Drop for Bed {
        fn drop(&mut self) {
            open_folders(self.t.path());
        }
    }

    /// The other disk is a real one of its own here; where there is none, the test tells nothing.
    #[test]
    fn to_another_file_system_and_back() {
        let b = Bed::new();
        let Ok(other) = tempfile::tempdir_in("/dev/shm") else { return };
        if fs::metadata(other.path()).unwrap().dev() == fs::metadata(b.t.path()).unwrap().dev() {
            return;
        }
        let there = other.path().join("FavorOS/alex/Programs/Game");
        fs::create_dir_all(there.parent().unwrap()).unwrap();
        let go = |to: Option<PathBuf>| run(&Job { to, ..b.job(None) }, &b.notes(), &Control { stop: &|| false, report: &|_, _, _| {}, as_root: false, busy: NOBODY });
        go(Some(there.clone())).unwrap();
        b.whole();
        assert!(fs::symlink_metadata(b.app()).unwrap().is_symlink() && there.join("bin/run").is_file());
        go(None).unwrap();
        b.whole();
        assert!(fs::symlink_metadata(b.app()).unwrap().is_dir() && !there.exists());
        assert!(journals(&b.notes()).is_empty());
    }

    /// `FAVOR_PLACE_SMALL`: a folder on a file system of 2 MB, less than the program takes.
    #[test]
    fn a_disk_too_small_leaves_everything() {
        let Some(small) = std::env::var_os("FAVOR_PLACE_SMALL") else { return };
        let b = Bed::new();
        let to = Path::new(&small).join("FavorOS/alex/Programs/Game");
        fs::create_dir_all(to.parent().unwrap()).unwrap();
        let stop = || false;
        let control = Control { stop: &stop, report: &|_, _, _| {}, as_root: false, busy: NOBODY };
        assert!(matches!(run(&Job { to: Some(to.clone()), ..b.job(None) }, &b.notes(), &control), Err(Fail::Room { .. })));
        b.whole();
        b.clean(&[]);
        assert!(!to.exists());
    }

    #[test]
    fn there_across_and_back() {
        let b = Bed::new();
        let time = fs::metadata(b.app().join("bin/run")).unwrap().mtime();
        b.go(Some("one"), &|| false, NOBODY).unwrap();
        assert_eq!(fs::read_link(b.app()).unwrap(), b.disk("one").join("Game"));
        b.whole();
        b.clean(&["one"]);
        assert_eq!(read_tag(&b.disk("one").join("Game")).unwrap().home, b.app());
        b.go(Some("two"), &|| false, NOBODY).unwrap();
        b.whole();
        b.clean(&["two"]);
        b.go(None, &|| false, NOBODY).unwrap();
        assert!(!is_link(&b.app()));
        b.whole();
        b.clean(&[]);
        assert_eq!(fs::metadata(b.app().join("bin/run")).unwrap().mtime(), time);
    }

    #[test]
    fn one_file_moves_too() {
        let b = Bed::new();
        let file = b.t.path().join("c/Tool.AppImage");
        fs::write(&file, "elf").unwrap();
        let mut job = b.job(Some("one"));
        job.home = file.clone();
        job.to = Some(b.disk("one").join("Tool.AppImage"));
        run(&job, &b.notes(), &Control { stop: &|| false, report: &|_, _, _| {}, as_root: false, busy: NOBODY }).unwrap();
        assert!(is_link(&file) && fs::read(&file).unwrap() == b"elf");
    }

    #[test]
    fn stopped_anywhere_nothing_changes() {
        for at in 0..60 {
            let b = Bed::new();
            let n = Cell::new(0);
            let stop = || {
                n.set(n.get() + 1);
                n.get() > at
            };
            match b.go(Some("one"), &stop, NOBODY) {
                Err(Fail::Cancelled) => b.clean(&[]),
                Ok(()) => b.clean(&["one"]),
                Err(e) => panic!("{e}"),
            }
            b.whole();
        }
    }

    #[test]
    fn open_or_changing_programs_stay() {
        let b = Bed::new();
        assert!(matches!(b.go(Some("one"), &|| false, &|_| vec!["game.exe".into()]), Err(Fail::Busy(_))));
        b.clean(&[]);
        // Opened while it is copied.
        let n = Cell::new(0);
        let late = |_: &Path| {
            n.set(n.get() + 1);
            if n.get() > 1 { vec!["game.exe".into()] } else { vec![] }
        };
        assert!(matches!(b.go(Some("one"), &|| false, &late), Err(Fail::Busy(_))));
        b.clean(&[]);
        // Opened in the moment of the change.
        for (first, to) in [(None, Some("one")), (Some("one"), Some("two")), (Some("one"), None)] {
            let b = Bed::new();
            if first.is_some() {
                b.go(first, &|| false, NOBODY).unwrap();
            }
            n.set(0);
            let last = |_: &Path| {
                n.set(n.get() + 1);
                if n.get() > 2 { vec!["game.exe".into()] } else { vec![] }
            };
            let r = b.go(to, &|| false, &last);
            assert!(matches!(r, Err(Fail::Busy(_))), "{first:?} {to:?} {r:?}");
            b.whole();
            b.clean(first.as_slice());
        }
        // It writes while it is copied.
        let n = Cell::new(0);
        let app = b.app();
        let write = |_: &Path| {
            n.set(n.get() + 1);
            if n.get() == 2 {
                fs::write(app.join("save"), "1").unwrap();
            }
            vec![]
        };
        assert!(matches!(b.go(Some("one"), &|| false, &write), Err(Fail::Changed)));
        b.whole();
        b.clean(&[]);
    }

    #[test]
    fn links_of_the_person_and_taken_names_are_left_alone() {
        let b = Bed::new();
        fs::create_dir(b.disk("one").join("Game")).unwrap();
        assert!(matches!(b.go(Some("one"), &|| false, NOBODY), Err(Fail::Refused(_))));
        assert!(b.disk("one").join("Game").is_dir());
        let own = b.t.path().join("c/own");
        symlink(b.app(), &own).unwrap();
        let job = Job { home: own.clone(), ..b.job(Some("two")) };
        let c = Control { stop: &|| false, report: &|_, _, _| {}, as_root: false, busy: NOBODY };
        assert!(matches!(run(&job, &b.notes(), &c), Err(Fail::Refused(_))));
        assert!(is_link(&own));
        b.whole();
    }

    #[test]
    fn left_overs_are_told() {
        let b = Bed::new();
        b.go(Some("one"), &|| false, NOBODY).unwrap();
        let place = b.disk("one").join("Game");
        assert_eq!(is_left_over(&place), None);
        fs::remove_file(b.app()).unwrap();
        assert_eq!(is_left_over(&place), Some(false));
        assert_eq!(is_left_over(&b.disk("two").join("Game")), None);
    }

    #[test]
    fn letters_that_clash() {
        let t = tempfile::tempdir().unwrap();
        fs::write(t.path().join("Readme"), "").unwrap();
        assert_eq!(copy::clashes(&copy::look(t.path(), &|| false).unwrap()), None);
        fs::write(t.path().join("README"), "").unwrap();
        assert!(copy::clashes(&copy::look(t.path(), &|| false).unwrap()).is_some());
    }
}
