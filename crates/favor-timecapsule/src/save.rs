//! Making a copy.

use crate::files::{copy, open_plain, Stamp};
use crate::list::{Entry, Head, Kind, Type};
use crate::names::encode;
use crate::{Capsule, Error, Lock, Progress};
use std::collections::HashMap;
use std::fs::OpenOptions;
use std::os::unix::fs::{MetadataExt, OpenOptionsExt};
use std::path::{Path, PathBuf};
use std::sync::atomic::Ordering;

const MAX_ENTRIES: usize = 3_000_000;
const MISSED_NAMES: usize = 20;
/// Programs make these again by themselves.
const CACHES: [&str; 8] = [".cache", "Cache", "Code Cache", "GPUCache", "CacheStorage", "ShaderCache", "GrShaderCache", "Crashpad"];

#[derive(Default)]
struct Walk {
    entries: Vec<(Entry, PathBuf, u64)>,
    missed: Vec<String>,
    missed_count: u64,
}

impl Walk {
    fn miss(&mut self, p: &Path) {
        self.missed_count += 1;
        if self.missed.len() < MISSED_NAMES {
            self.missed.push(encode(p));
        }
    }

    fn add(&mut self, root: usize, base: &Path, p: &Path, m: &std::fs::Metadata) {
        let what = if m.is_dir() {
            Type::Dir
        } else if m.is_symlink() {
            Type::Link
        } else if m.is_file() {
            Type::File
        } else {
            // Sockets and pipes hold nothing.
            return;
        };
        let s = Stamp::of(m);
        let link = if what == Type::Link {
            match std::fs::read_link(p) {
                Ok(t) => encode(&t),
                Err(_) => return self.miss(p),
            }
        } else {
            String::new()
        };
        let e = Entry {
            root,
            path: encode(p.strip_prefix(base).unwrap_or(Path::new(""))),
            what,
            size: if what == Type::File { s.size } else { 0 },
            modified: s.modified,
            touched: s.touched,
            mode: m.mode() & 0o777,
            hash: String::new(),
            link,
        };
        self.entries.push((e, p.to_path_buf(), s.inode));
    }

    /// One folder with all in it. Other disks mounted inside are left out, and so is the capsule.
    fn folder(&mut self, root: usize, base: &Path, skip: (u64, u64), progress: &Progress) -> Result<(), Error> {
        let Ok(top) = std::fs::metadata(base) else {
            self.miss(base);
            return Ok(());
        };
        self.add(root, base, base, &top);
        let mut todo = vec![base.to_path_buf()];
        while let Some(dir) = todo.pop() {
            progress.check()?;
            let Ok(list) = std::fs::read_dir(&dir) else {
                self.miss(&dir);
                continue;
            };
            for e in list {
                let Ok(e) = e else {
                    self.miss(&dir);
                    continue;
                };
                let p = e.path();
                let Ok(m) = p.symlink_metadata() else {
                    self.miss(&p);
                    continue;
                };
                if m.is_dir() {
                    let cache = e.file_name().to_str().is_some_and(|n| CACHES.contains(&n)) || p.join("CACHEDIR.TAG").is_file();
                    if m.dev() != top.dev() || (m.dev(), m.ino()) == skip || cache {
                        continue;
                    }
                    todo.push(p.clone());
                }
                self.add(root, base, &p, &m);
                if self.entries.len() > MAX_ENTRIES {
                    return Err(Error::TooMany);
                }
            }
        }
        Ok(())
    }
}

impl Capsule {
    /// Puts the content of a file into the capsule. The answer tells its hash, its length, what it
    /// added and whether the file kept changing while it was read.
    fn take(&self, p: &Path, progress: &Progress) -> Result<(String, Stamp, u64, bool), Error> {
        let mut tries = 0;
        loop {
            tries += 1;
            let (mut f, m) = open_plain(p)?;
            let before = Stamp::of(&m);
            // Holes take no room.
            let need = before.size.min(m.blocks().saturating_mul(512)).saturating_add(crate::reserve());
            let free = crate::free(&self.dir).unwrap_or(u64::MAX);
            if free < need {
                return Err(Error::NoSpace(need, free));
            }
            let tmp = self.dir.join("tmp").join(crate::temporary(""));
            let mut t = OpenOptions::new().write(true).create_new(true).mode(0o600).open(&tmp)?;
            let done = copy(&mut f, &mut t, progress).and_then(|(hash, len)| {
                let after = Stamp::of(&f.metadata()?);
                let steady = after == before && len == before.size;
                if !steady && tries < 3 {
                    return Ok(None);
                }
                t.sync_data()?;
                let to = self.object(&hash);
                let there = std::fs::metadata(&to).is_ok_and(|m| m.len() == len);
                if let Some(d) = to.parent() {
                    crate::private_dir(d)?;
                }
                // Also over one that is there: it could have gone bad, this one is good.
                std::fs::rename(&tmp, &to)?;
                Ok(Some((hash, Stamp { size: len, ..before }, if there { 0 } else { len }, !steady)))
            });
            match done {
                Ok(Some(r)) => return Ok(r),
                Ok(None) => {
                    let _ = std::fs::remove_file(&tmp);
                }
                Err(e) => {
                    let _ = std::fs::remove_file(&tmp);
                    return Err(e);
                }
            }
        }
    }

    /// Makes a copy of the folders. `None`: nothing changed since the last one, none was needed.
    pub fn save(&self, folders: &[PathBuf], kind: Kind, lock: &Lock, progress: &Progress) -> Result<Option<Head>, Error> {
        if folders.is_empty() {
            return Err(Error::NothingChosen);
        }
        let own = std::fs::metadata(&self.dir)?;
        let mut w = Walk::default();
        for (i, f) in folders.iter().enumerate() {
            w.folder(i, f, (own.dev(), own.ino()), progress)?;
        }
        w.entries.sort_by(|a, b| (a.0.root, &a.0.path).cmp(&(b.0.root, &b.0.path)));
        progress.of.store(w.entries.len() as u64, Ordering::Relaxed);

        // What did not change since the last copy of the same folders is not read again.
        let last = self.copies().into_iter().find(|h| !h.damaged && h.kind != Kind::Before && h.device == crate::device()).and_then(|h| self.read(&h.id).ok());
        let mut known: HashMap<(&Path, &str), &Entry> = HashMap::new();
        for e in last.iter().flat_map(|l| &l.entries) {
            if let Some(l) = &last {
                known.insert((&l.head.folders[e.root], &e.path), e);
            }
        }
        let mut head = Head { created: crate::now(), kind, device: crate::device(), folders: folders.to_vec(), ..Default::default() };
        let mut out = Vec::with_capacity(w.entries.len());
        let mut result = Ok(());
        for (mut e, p, _) in std::mem::take(&mut w.entries) {
            progress.files.fetch_add(1, Ordering::Relaxed);
            if e.what == Type::File {
                let same = known.get(&(folders[e.root].as_path(), e.path.as_str())).filter(|k| {
                    k.what == Type::File && (k.size, k.modified, k.touched) == (e.size, e.modified, e.touched) && std::fs::metadata(self.object(&k.hash)).is_ok_and(|m| m.len() == k.size)
                });
                if let Some(k) = same {
                    e.hash.clone_from(&k.hash);
                } else {
                    match self.take(&p, progress) {
                        Ok((hash, s, added, unsteady)) => {
                            e.hash = hash;
                            e.size = s.size;
                            e.modified = s.modified;
                            // Not what it was a moment ago: read again next time.
                            e.touched = if unsteady { 0 } else { s.touched };
                            head.added += added;
                            head.unsteady += u64::from(unsteady);
                        }
                        // The file's own trouble does not end the copy, the disk's does.
                        Err(Error::Io(io)) if !matches!(io.raw_os_error(), Some(libc::ENOSPC | libc::EDQUOT | libc::EROFS)) && self.dir.join(crate::MARK).exists() => {
                            w.miss(&p);
                            continue;
                        }
                        Err(err) => {
                            result = Err(err);
                            break;
                        }
                    }
                }
                head.files += 1;
                head.bytes += e.size;
            }
            out.push(e);
        }
        if let Err(e) = result {
            // What was brought in for a copy that never came to be goes again.
            let _ = self.sweep(lock);
            return Err(e);
        }
        if let Some(l) = &last {
            let plain = |e: &Entry| Entry { touched: 0, modified: if e.what == Type::Dir { 0 } else { e.modified }, ..e.clone() };
            if l.head.folders == folders && l.entries.len() == out.len() && l.entries.iter().map(plain).eq(out.iter().map(plain)) {
                return Ok(None);
            }
        }
        head.missed = w.missed;
        head.missed_count = w.missed_count;
        self.settle()?;
        self.write(head, &out).map(Some)
    }

    /// Keeps the present state of single files, before others are put over them.
    pub(crate) fn keep_present(&self, folders: &[PathBuf], files: &[(usize, PathBuf)], progress: &Progress) -> Result<Head, Error> {
        let mut w = Walk::default();
        for (root, rel) in files {
            let p = folders[*root].join(rel);
            w.add(*root, &folders[*root], &p, &p.symlink_metadata()?);
        }
        let mut head = Head { created: crate::now(), kind: Kind::Before, device: crate::device(), folders: folders.to_vec(), ..Default::default() };
        let mut out = Vec::new();
        for (mut e, p, _) in w.entries {
            if e.what == Type::File {
                let (hash, s, added, _) = self.take(&p, progress)?;
                e.hash = hash;
                e.size = s.size;
                head.added += added;
                head.files += 1;
                head.bytes += e.size;
            }
            out.push(e);
        }
        self.settle()?;
        self.write(head, &out)
    }

    /// All contents are on the disk before a list speaks of them.
    fn settle(&self) -> Result<(), Error> {
        use std::os::fd::AsRawFd;
        let d = std::fs::File::open(&self.dir)?;
        // SAFETY: a descriptor of our own.
        if unsafe { libc::syncfs(d.as_raw_fd()) } != 0 {
            return Err(std::io::Error::last_os_error().into());
        }
        Ok(())
    }
}
