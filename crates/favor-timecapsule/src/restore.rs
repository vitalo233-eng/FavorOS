//! Putting files back.

use crate::files::{copy, hash, open_plain, Stamp};
use crate::list::{Entry, Head, List, Type};
use crate::names::{decode, inside};
use crate::{Capsule, Error, Lock, Progress};
use std::fs::OpenOptions;
use std::os::unix::ffi::OsStrExt;
use std::os::unix::fs::{DirBuilderExt, OpenOptionsExt, PermissionsExt};
use std::path::{Path, PathBuf};
use std::sync::atomic::Ordering;

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Target {
    /// Where they were.
    Original,
    /// A new folder made for them in this one.
    Into(PathBuf),
}

struct Step {
    entry: Entry,
    to: PathBuf,
    rel: PathBuf,
    /// What is there now and will be put into the capsule first.
    over: Option<Stamp>,
}

/// What would happen, for the question.
#[derive(Default)]
pub struct Plan {
    steps: Vec<Step>,
    bases: Vec<PathBuf>,
    original: bool,
    pub new: usize,
    pub replaced: usize,
    pub same: usize,
    /// Something else is in the way: a folder where a file was, a link where a folder was.
    pub blocked: usize,
    pub bytes: u64,
}

impl Plan {
    pub fn is_empty(&self) -> bool {
        self.steps.is_empty()
    }
}

#[derive(Debug, Default)]
pub struct Report {
    pub done: usize,
    pub damaged: Vec<String>,
    pub failed: Vec<String>,
    /// The state before, as a copy of its own.
    pub before: Option<Head>,
    /// The folder made for [`Target::Into`].
    pub folder: Option<PathBuf>,
}

/// Every folder on the way is a real one, or missing.
fn way_is_free(base: &Path, rel: &Path) -> bool {
    let mut p = base.to_path_buf();
    if p.exists() && !p.is_dir() {
        return false;
    }
    for c in rel.parent().into_iter().flat_map(Path::components) {
        p.push(c);
        match p.symlink_metadata() {
            Ok(m) if m.is_dir() => {}
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => return true,
            _ => return false,
        }
    }
    true
}

impl Capsule {
    /// `picks`: folders and files of the copy, by the number of the folder and the path in it;
    /// none: everything.
    pub fn plan(&self, l: &List, picks: &[(usize, String)], target: &Target, progress: &Progress) -> Result<Plan, Error> {
        let original = *target == Target::Original;
        if original && l.head.device != crate::device() {
            return Err(Error::Foreign);
        }
        let chosen = |e: &Entry| picks.is_empty() || picks.iter().any(|(r, p)| e.root == *r && (p.is_empty() || e.path == *p || e.path.strip_prefix(p.as_str()).is_some_and(|x| x.starts_with('/'))));
        let mut plan = Plan { original, ..Default::default() };
        plan.bases = match target {
            Target::Original => l.head.folders.clone(),
            Target::Into(dir) => {
                let mut names: Vec<PathBuf> = Vec::new();
                for f in &l.head.folders {
                    let name = f.file_name().unwrap_or(std::ffi::OsStr::new("files"));
                    let mut p = dir.join(name);
                    let mut n = 2;
                    while names.contains(&p) {
                        let mut with = name.to_os_string();
                        with.push(format!(" ({n})"));
                        p = dir.join(with);
                        n += 1;
                    }
                    names.push(p);
                }
                names
            }
        };
        for e in l.entries.iter().filter(|e| chosen(e)) {
            progress.check()?;
            let rel = inside(&e.path).ok_or(Error::Damaged)?;
            let base = &plan.bases[e.root];
            let to = if e.path.is_empty() { base.clone() } else { base.join(&rel) };
            if original && !way_is_free(base, &rel) {
                plan.blocked += 1;
                continue;
            }
            let there = if original { to.symlink_metadata().ok() } else { None };
            let over = match (&there, e.what) {
                (None, _) => None,
                // The folder is there; its rights stay as the person has them now.
                (Some(m), Type::Dir) if m.is_dir() || (e.path.is_empty() && to.is_dir()) => continue,
                (Some(m), Type::File) if m.is_file() => {
                    let s = Stamp::of(m);
                    // The kernel's own time cannot be set by a program: then it is the same file for sure.
                    if s.size == e.size && ((s.modified, s.touched) == (e.modified, e.touched) || hash(&to, progress).is_ok_and(|h| h == e.hash)) {
                        plan.same += 1;
                        continue;
                    }
                    Some(s)
                }
                (Some(m), Type::Link) if m.is_symlink() => {
                    if std::fs::read_link(&to).ok() == decode(&e.link) {
                        plan.same += 1;
                        continue;
                    }
                    Some(Stamp::of(m))
                }
                (Some(m), Type::File | Type::Link) if m.is_file() || m.is_symlink() => Some(Stamp::of(m)),
                _ => {
                    plan.blocked += 1;
                    continue;
                }
            };
            if e.what != Type::Dir {
                if over.is_some() { plan.replaced += 1 } else { plan.new += 1 }
                plan.bytes += e.size;
            }
            plan.steps.push(Step { entry: e.clone(), to, rel, over });
        }
        Ok(plan)
    }

    /// Does what the plan says. Files written over are kept in the capsule first; if that fails,
    /// nothing is touched.
    pub fn restore(&self, plan: Plan, target: &Target, _lock: &Lock, progress: &Progress) -> Result<Report, Error> {
        let mut report = Report::default();
        if plan.steps.is_empty() {
            return Ok(report);
        }
        let root = match target {
            Target::Original => plan.bases[plan.steps[0].entry.root].clone(),
            Target::Into(d) => d.clone(),
        };
        let near = root.ancestors().find(|p| p.exists()).unwrap_or(Path::new("/"));
        let (need, free) = (plan.bytes.saturating_add(crate::reserve()), crate::free(near).unwrap_or(u64::MAX));
        if free < need {
            return Err(Error::NoSpace(need, free));
        }
        let over: Vec<(usize, PathBuf)> = plan.steps.iter().filter(|s| s.over.is_some()).map(|s| (s.entry.root, s.rel.clone())).collect();
        if !over.is_empty() {
            report.before = Some(self.keep_present(&plan.bases, &over, progress)?);
        }
        if let Target::Into(d) = target {
            // Only a folder of our own: nothing in it can be in the way.
            std::fs::DirBuilder::new().mode(0o700).create(d)?;
            report.folder = Some(d.clone());
        }
        progress.files.store(0, Ordering::Relaxed);
        progress.of.store(plan.steps.len() as u64, Ordering::Relaxed);
        for s in &plan.steps {
            progress.check()?;
            progress.files.fetch_add(1, Ordering::Relaxed);
            let base = &plan.bases[s.entry.root];
            match self.put(s, base, plan.original, progress) {
                Ok(()) => report.done += usize::from(s.entry.what != Type::Dir),
                Err(Error::Damaged) => report.damaged.push(s.to.to_string_lossy().into_owned()),
                Err(Error::Stopped) => return Err(Error::Stopped),
                Err(Error::Io(e)) if matches!(e.raw_os_error(), Some(libc::ENOSPC | libc::EDQUOT)) => return Err(e.into()),
                Err(_) => report.failed.push(s.to.to_string_lossy().into_owned()),
            }
        }
        Ok(report)
    }

    fn put(&self, s: &Step, base: &Path, original: bool, progress: &Progress) -> Result<(), Error> {
        let e = &s.entry;
        if !way_is_free(base, &s.rel) {
            return Err(Error::Io(std::io::ErrorKind::NotADirectory.into()));
        }
        if e.what == Type::Dir {
            return Ok(std::fs::DirBuilder::new().recursive(true).mode((e.mode & 0o777) | 0o700).create(&s.to)?);
        }
        let dir = s.to.parent().ok_or(Error::Damaged)?;
        std::fs::DirBuilder::new().recursive(true).mode(0o700).create(dir)?;
        let tmp = dir.join(crate::temporary(".favor-restore-"));
        let made = (|| -> Result<(), Error> {
            if e.what == Type::Link {
                std::os::unix::fs::symlink(decode(&e.link).ok_or(Error::Damaged)?, &tmp)?;
                return Ok(());
            }
            let (mut from, _) = open_plain(&self.object(&e.hash)).map_err(|_| Error::Damaged)?;
            let mut to = OpenOptions::new().write(true).create_new(true).mode(0o600).open(&tmp)?;
            let (h, len) = copy(&mut from, &mut to, progress)?;
            if h != e.hash || len != e.size {
                return Err(Error::Damaged);
            }
            // Not every disk knows rights.
            let _ = to.set_permissions(std::fs::Permissions::from_mode(e.mode & 0o777));
            if let Ok(ns) = u64::try_from(e.modified) {
                let _ = to.set_modified(std::time::UNIX_EPOCH + std::time::Duration::from_nanos(ns));
            }
            to.sync_data()?;
            Ok(())
        })();
        let placed = made.and_then(|()| match s.over {
            // Changed since it was kept: what is there now was never seen, so it stays.
            Some(was) if original => match s.to.symlink_metadata() {
                Ok(m) if Stamp::of(&m) == was => Ok(std::fs::rename(&tmp, &s.to)?),
                _ => Err(Error::Io(std::io::ErrorKind::ResourceBusy.into())),
            },
            _ => Ok(rename_new(&tmp, &s.to)?),
        });
        if placed.is_err() {
            let _ = std::fs::remove_file(&tmp);
        }
        placed
    }
}

/// Renames only where nothing is yet.
fn rename_new(from: &Path, to: &Path) -> std::io::Result<()> {
    let c = |p: &Path| std::ffi::CString::new(p.as_os_str().as_bytes()).map_err(std::io::Error::other);
    let (a, b) = (c(from)?, c(to)?);
    // SAFETY: two valid strings.
    if unsafe { libc::renameat2(libc::AT_FDCWD, a.as_ptr(), libc::AT_FDCWD, b.as_ptr(), libc::RENAME_NOREPLACE) } == 0 {
        return Ok(());
    }
    let e = std::io::Error::last_os_error();
    if !matches!(e.raw_os_error(), Some(libc::EINVAL | libc::ENOSYS)) {
        return Err(e);
    }
    if to.symlink_metadata().is_ok() {
        return Err(std::io::ErrorKind::AlreadyExists.into());
    }
    std::fs::rename(from, to)
}
