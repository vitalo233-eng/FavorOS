//! Moves a folder (or one file) to another disk and leaves a link in its place, so that every
//! path to it still works. The order keeps everything whole at every moment: copy, read the copy
//! back, put the link in place of the folder in one step, and only then remove the old folder.
//! What was begun is written down first; after a power cut [`recover`] finishes or undoes it.

use std::fs;
use std::io;
use std::path::{Path, PathBuf};

use favor_config::{away, i18n::size, tr};
use serde::{Deserialize, Serialize};

use crate::copy;
use crate::disk::{self, cstr};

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

/// One move. `home`: where programs look for the folder; it never changes.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Job {
    pub title: String,
    pub home: PathBuf,
    /// The new place on another disk, None: back to `home` itself.
    pub to: Option<PathBuf>,
    /// The place on another disk it is on now.
    #[serde(default)]
    pub from: Option<PathBuf>,
    /// The copy is whole and checked; the link may be in place already.
    #[serde(default)]
    pub checked: bool,
}

/// Beside a folder on another disk: whose it is. The disk alone tells it.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Tag {
    pub title: String,
    pub home: PathBuf,
    /// Names there were the same in large and small letters.
    #[serde(default)]
    pub fold: bool,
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

fn there(p: &Path) -> bool {
    fs::symlink_metadata(p).is_ok()
}

fn is_link(p: &Path) -> bool {
    fs::symlink_metadata(p).is_ok_and(|m| m.is_symlink())
}

/// Removes a folder, a file or a link, never what a link leads to.
pub fn remove(p: &Path) -> io::Result<()> {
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

fn rename_with(a: &Path, b: &Path, flags: libc::c_uint) -> io::Result<()> {
    let (a, b) = (cstr(a)?, cstr(b)?);
    // SAFETY: both are valid C strings.
    match unsafe { libc::syscall(libc::SYS_renameat2, libc::AT_FDCWD, a.as_ptr(), libc::AT_FDCWD, b.as_ptr(), flags) } {
        0 => Ok(()),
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
    fs::rename(at, old)?;
    if let Err(e) = fs::rename(new, at) {
        fs::rename(old, at)?;
        return Err(e);
    }
    fs::rename(old, new)
}

struct Journal {
    file: PathBuf,
    _lock: fs::File,
}

fn lock(dir: &Path) -> io::Result<fs::File> {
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

fn write_whole(p: &Path, text: &str) -> io::Result<()> {
    use std::io::Write;
    let new = p.with_extension("part");
    let mut f = fs::File::create(&new)?;
    f.write_all(text.as_bytes())?;
    f.sync_all()?;
    fs::rename(&new, p)?;
    fs::File::open(p.parent().unwrap_or(Path::new("/")))?.sync_all()
}

impl Journal {
    fn write(&self, job: &Job) -> io::Result<()> {
        write_whole(&self.file, &serde_json::to_string(job)?)
    }
}

fn journals(dir: &Path) -> Vec<PathBuf> {
    let all = fs::read_dir(dir).into_iter().flatten().flatten().map(|e| e.path());
    all.filter(|p| p.extension().is_some_and(|x| x == "job")).collect()
}

/// Finishes or undoes what was interrupted. What waits for a disk that is not here stays noted.
pub fn recover(dir: &Path) {
    let Ok(_lock) = lock(dir) else { return };
    recover_locked(dir);
}

fn recover_locked(dir: &Path) {
    for file in journals(dir) {
        let job = fs::read_to_string(&file).ok().and_then(|t| serde_json::from_str::<Job>(&t).ok());
        match job.map(|j| settle(&j)) {
            Some(Ok(false)) => {}
            Some(Err(e)) => eprintln!("favor-place: {}: {e}", file.display()),
            Some(Ok(true)) | None => {
                let _ = fs::remove_file(&file);
            }
        }
    }
}

/// The disk of a place there is connected: the folder `FavorOS` on it can be seen.
fn reachable(place: &Path) -> bool {
    let base = place.ancestors().find(|a| a.file_name().is_some_and(|n| n == away::FOLDER));
    base.is_none_or(Path::is_dir)
}

/// True: nothing is left to do.
fn settle(job: &Job) -> io::Result<bool> {
    let (home, new, old) = (&job.home, new_of(&job.home), old_of(&job.home));
    if !home.parent().is_some_and(Path::is_dir) {
        return Ok(false);
    }
    if !there(home) {
        // Between the two steps of a swap.
        if there(&old) {
            fs::rename(&old, home)?;
        } else if job.checked && there(&new) {
            fs::rename(&new, home)?;
        }
    }
    // While the disk is away a plain folder may stand in for the link, which waits beside it.
    let waits = away_name(home);
    let link = if is_link(&waits) { &waits } else { home };
    let switched = job.checked
        && match &job.to {
            Some(to) => fs::read_link(link).is_ok_and(|t| t == *to),
            None => there(link) && !is_link(link),
        };
    // Somebody else changed what is at home after the switch: what is beside it may be the only
    // whole folder, and the copy too. Nothing of it is ours to remove.
    if job.checked && !switched && job.to.is_some() && job.from.is_none() && (there(&old) || there(&new) && !is_link(&new)) {
        return Ok(false);
    }
    let mut all = true;
    if switched {
        // To another disk: the old folder is what `new` and `old` are now, and it goes only when
        // the copy can be seen.
        if job.to.as_ref().is_some_and(|to| !there(to)) {
            return Ok(false);
        }
        remove(&new)?;
        remove(&old)?;
        if let Some(from) = &job.from {
            all = clear(from)?;
        }
    } else {
        // Here the folder itself is at home still: only the copy and the unused link are left.
        remove(&new)?;
        if there(home) {
            remove(&old)?;
        }
        if let Some(to) = job.to.as_ref().filter(|to| fs::read_link(link).ok().as_ref() != Some(to)) {
            all = clear(to)?;
        }
    }
    Ok(all)
}

/// Removes a place on another disk with its tag and the unfinished copy; false: the disk is away.
fn clear(place: &Path) -> io::Result<bool> {
    if !reachable(place) {
        return Ok(false);
    }
    remove(&new_of(place))?;
    remove(place)?;
    remove(&tag_path(place))?;
    Ok(true)
}

/// Moves the folder. An error: everything is where it was. `dir`: where what is going on is noted.
pub fn run(job: &Job, dir: &Path, c: &Control) -> Result<(), Fail> {
    fs::create_dir_all(dir)?;
    let lock = lock(dir).map_err(|_| Fail::Refused(tr!("Уже идёт другой перенос", "Another move is going on", "Уже триває інше перенесення")))?;
    recover_locked(dir);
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
    // Left by a move that could not be finished: it may be the only whole folder.
    if let Some(left) = [new_of(home), old_of(home)].into_iter().find(|p| there(p)) {
        return Err(Fail::Refused(tr!("На диске уже есть {}", "The disk already has {}", "На диску вже є {}", left.display())));
    }
    if job.to.as_ref().is_some_and(|to| there(to)) {
        return Err(Fail::Refused(tr!("На диске уже есть {}", "The disk already has {}", "На диску вже є {}", job.to.as_deref().unwrap_or(Path::new("")).display())));
    }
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
    let mut job = Job { from: from.clone(), checked: false, ..job.clone() };
    let id = home.to_string_lossy().bytes().fold(5381u64, |h, b| h.wrapping_mul(33) ^ u64::from(b));
    let journal = Journal { file: dir.join(format!("{id:016x}.job")), _lock: lock };
    journal.write(&job)?;
    let undo = |e: Fail, job: &Job| {
        if settle(&Job { checked: false, ..job.clone() }).unwrap_or(false) {
            let _ = fs::remove_file(&journal.file);
        }
        // An error of a disk that is no longer there says little.
        let gone = [Some(&src), job.to.as_ref()].into_iter().flatten().any(|p| !reachable(p));
        if gone && !matches!(e, Fail::Cancelled) { Fail::DiskGone } else { e }
    };
    if let Err(e) = copy_and_check(&job, &tree, &src, &part, fold, &quiet, c) {
        return Err(undo(e, &job));
    }
    job.checked = true;
    if let Err(e) = journal.write(&job).map_err(Fail::from).and_then(|()| switch(&job, &part)) {
        // The link is in place or it is not: both are whole.
        let done = match &job.to {
            Some(to) => fs::read_link(home).is_ok_and(|t| t == *to),
            None => !is_link(home),
        };
        if !done {
            return Err(undo(e, &job));
        }
    }
    // Opened in the moment of the change: it goes on writing into the old folder.
    let left = if from.is_some() { src.clone() } else { new_of(home) };
    let who = (c.busy)(&left);
    if !who.is_empty() && back(&job).is_ok() {
        return Err(undo(Fail::Busy(who), &job));
    }
    (c.report)(Stage::Cleaning, 0, 0);
    match settle(&job) {
        Ok(true) => {
            let _ = fs::remove_file(&journal.file);
        }
        // The move is done; what could not be removed yet is removed another time.
        Ok(false) => {}
        Err(e) => eprintln!("favor-place: {}: {e}", home.display()),
    }
    Ok(())
}

fn copy_and_check(job: &Job, tree: &copy::Tree, src: &Path, part: &Path, fold: bool, quiet: &dyn Fn(&Path) -> Result<(), Fail>, c: &Control) -> Result<(), Fail> {
    // At home a folder comes out as its neighbours are, unless it was different from them.
    let wanted = if job.to.is_some() || !fold { Some(fold) } else { None };
    copy::copy(tree, src, part, wanted, c)?;
    if let Some(to) = &job.to {
        let tag = Tag { title: job.title.clone(), home: job.home.clone(), fold };
        write_whole(&tag_path(to), &serde_json::to_string(&tag).map_err(io::Error::from)?)?;
        rename_with(part, to, libc::RENAME_NOREPLACE).or_else(|e| if there(to) { Err(e) } else { fs::rename(part, to) })?;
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
            std::os::unix::fs::symlink(to, &new)?;
            if job.from.is_some() { fs::rename(&new, home)? } else { swap(&new, home, &old)? }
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
            std::os::unix::fs::symlink(from, &new)?;
            fs::rename(&new, home)
        }
        _ => swap(&new, home, &old),
    }
}

/// Notes and removes what is left of a program that was removed: `place` on another disk whose
/// link is gone.
pub fn is_left_over(place: &Path) -> bool {
    let Some(tag) = read_tag(place) else { return false };
    let Some(up) = tag.home.parent() else { return false };
    up.is_dir() && fs::read_link(&tag.home).ok().as_deref() != Some(place) && !there(&beside(&tag.home, ".favor-away"))
}

pub fn away_name(home: &Path) -> PathBuf {
    beside(home, ".favor-away")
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
        fn notes(&self) -> PathBuf {
            self.t.path().join("notes")
        }
        fn job(&self, to: Option<&str>) -> Job {
            Job { title: "Game".into(), home: self.app(), to: to.map(|d| self.disk(d).join("Game")), from: None, checked: false }
        }
        fn go(&self, to: Option<&str>, stop: &dyn Fn() -> bool, busy: &dyn Fn(&Path) -> Vec<String>) -> Result<(), Fail> {
            run(&self.job(to), &self.notes(), &Control { stop, report: &|_, _, _| {}, as_root: false, busy })
        }
        /// Everything of the program is there, wherever it is.
        fn whole(&self) {
            let app = self.app();
            assert_eq!(fs::read(app.join("start")).unwrap(), b"#!/bin/sh\n");
            assert_eq!(fs::metadata(app.join("bin/run")).unwrap().mode() & 0o777, 0o755);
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

    /// Every state a power cut can leave behind.
    #[test]
    fn a_power_cut_loses_nothing() {
        let settle_all = |b: &Bed, job: &Job| {
            fs::create_dir_all(b.notes()).unwrap();
            fs::write(b.notes().join("1.job"), serde_json::to_string(job).unwrap()).unwrap();
            recover(&b.notes());
            b.whole();
        };
        let to_disk = |b: &Bed, checked| Job { checked, ..b.job(Some("one")) };
        // In the middle of the copy, and with the copy whole.
        let b = Bed::new();
        fs::create_dir(new_of(&b.disk("one").join("Game"))).unwrap();
        settle_all(&b, &to_disk(&b, false));
        b.clean(&[]);
        fs::create_dir(b.disk("one").join("Game")).unwrap();
        fs::write(tag_path(&b.disk("one").join("Game")), "{}").unwrap();
        symlink(b.disk("one").join("Game"), new_of(&b.app())).unwrap();
        settle_all(&b, &to_disk(&b, true));
        b.clean(&[]);
        // Between the steps of a swap, and after it.
        let half = |b: &Bed| {
            b.go(Some("one"), &|| false, NOBODY).unwrap();
            let copy = b.disk("two").join("Game");
            let c = Control { stop: &|| false, report: &|_, _, _| {}, as_root: false, busy: NOBODY };
            let tree = copy::look(&b.app().canonicalize().unwrap(), &|| false).unwrap();
            copy::copy(&tree, &b.app().canonicalize().unwrap(), &copy, None, &c).unwrap();
            copy
        };
        let b = Bed::new();
        let copy = half(&b);
        fs::remove_file(b.app()).unwrap();
        fs::rename(&copy, old_of(&b.app())).unwrap();
        symlink(b.disk("one").join("Game"), new_of(&b.app())).unwrap();
        settle_all(&b, &to_disk(&b, true));
        assert!(!is_link(&b.app()));
        b.clean(&[]);
        let b = Bed::new();
        let copy = half(&b);
        fs::rename(&copy, new_of(&b.app())).unwrap();
        settle_all(&b, &to_disk(&b, true));
        assert!(is_link(&b.app()));
        b.clean(&["one"]);
        // On the way back home: the folder is in place, the link beside it, the copy still there.
        let b = Bed::new();
        let copy = half(&b);
        fs::rename(b.app(), new_of(&b.app())).unwrap();
        fs::rename(&copy, b.app()).unwrap();
        settle_all(&b, &Job { checked: true, from: Some(b.disk("one").join("Game")), ..b.job(None) });
        assert!(!is_link(&b.app()));
        b.clean(&[]);
    }

    #[test]
    fn a_disk_pulled_out_keeps_the_old_folder_until_it_is_back() {
        let b = Bed::new();
        b.go(Some("one"), &|| false, NOBODY).unwrap();
        // The old folder was not removed yet when the disk went.
        fs::create_dir(new_of(&b.app())).unwrap();
        let (disk, aside) = (b.t.path().join("one"), b.t.path().join("aside"));
        fs::rename(&disk, &aside).unwrap();
        let job = Job { checked: true, ..b.job(Some("one")) };
        fs::write(b.notes().join("1.job"), serde_json::to_string(&job).unwrap()).unwrap();
        recover(&b.notes());
        assert!(new_of(&b.app()).is_dir() && !journals(&b.notes()).is_empty());
        fs::create_dir(&disk).unwrap();
        assert!(matches!(b.go(None, &|| false, NOBODY), Err(Fail::DiskGone)));
        fs::remove_dir(&disk).unwrap();
        fs::rename(&aside, &disk).unwrap();
        recover(&b.notes());
        b.whole();
        b.clean(&["one"]);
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
        assert!(!is_left_over(&place));
        fs::remove_file(b.app()).unwrap();
        assert!(is_left_over(&place));
        assert!(!is_left_over(&b.disk("two").join("Game")));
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
