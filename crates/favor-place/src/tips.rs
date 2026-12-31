//! What can go without harm. Nothing goes by itself: these are lists for the person, and
//! [`clean`] takes only what was on them and was chosen.

use std::collections::HashMap;
use std::fs;
use std::io::Read;
use std::os::unix::fs::MetadataExt;
use std::path::{Path, PathBuf};

use favor_config::{away::FOLDER, opened};
use favor_fileops::fsops;
use favor_fileops::unpriv::as_person;
use favor_sysroot::WinSysroot;
use serde::{Deserialize, Serialize};

use crate::busy::Watcher;
use crate::disk::Disk;
use crate::moving;
use crate::person::Place;
use crate::things;

pub const TRASH: &str = "trash";
pub const CACHE: &str = "cache";
pub const DOWNLOADS: &str = "downloads";
pub const INSTALLERS: &str = "installers";
pub const LEFTOVERS: &str = "leftovers";
pub const UNUSED: &str = "unused";

#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct Item {
    /// A path; of an unused program its menu entry or `steam:<number>`.
    pub id: String,
    pub title: String,
    pub bytes: u64,
    /// When it was last used, seconds since 1970; 0: nothing to say.
    pub when: u64,
    /// Left by another computer or an earlier system, as far as can be told.
    #[serde(default)]
    pub foreign: bool,
}

#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct Tip {
    pub kind: String,
    pub bytes: u64,
    pub items: Vec<Item>,
}

const DAY: u64 = 86_400;
/// Smaller things are not worth a line.
const SMALL: u64 = 1 << 20;

fn tree_size(p: &Path) -> u64 {
    let Ok(m) = fs::symlink_metadata(p) else { return 0 };
    let mut n = m.blocks() * 512;
    let mut todo = if m.is_dir() { vec![p.to_path_buf()] } else { vec![] };
    while let Some(d) = todo.pop() {
        for e in fs::read_dir(d).into_iter().flatten().flatten() {
            let Ok(m) = e.metadata() else { continue };
            n += m.blocks() * 512;
            if m.is_dir() {
                todo.push(e.path());
            }
        }
    }
    n
}

fn sys(place: &Place) -> WinSysroot {
    WinSysroot::new(&place.root, &place.login)
}

fn name(p: &Path) -> String {
    p.file_name().unwrap_or_default().to_string_lossy().into_owned()
}

fn trash(place: &Place) -> Vec<Item> {
    fsops::trash_list(&sys(place))
        .into_iter()
        .map(|t| Item {
            id: t.stored.to_string_lossy().into_owned(),
            title: t.name,
            bytes: tree_size(&t.stored),
            when: t.deleted.and_then(|d| d.duration_since(std::time::UNIX_EPOCH).ok()).map_or(0, |d| d.as_secs()),
            ..Default::default()
        })
        .collect()
}

/// Kept in a cache folder, but not for a moment: models downloaded for hours, and shaders games
/// would stutter without.
fn worth_keeping(name: &str) -> bool {
    let n = name.to_lowercase();
    ["huggingface", "torch", "whisper", "ollama", "shader", "nvidia", "favor-place", "wine", "winetricks", "ms-playwright"].iter().any(|k| n.contains(k))
}

fn caches(place: &Place) -> Vec<Item> {
    let mut out = Vec::new();
    let mut add = |dir: PathBuf, title: String| {
        for e in fs::read_dir(dir).into_iter().flatten().flatten() {
            let n = name(&e.path());
            if !worth_keeping(&n) && e.file_type().is_ok_and(|t| t.is_dir()) {
                let title = if title.is_empty() { n } else { format!("{title}: {n}") };
                out.push(Item { bytes: tree_size(&e.path()), id: e.path().to_string_lossy().into_owned(), title, when: 0, ..Default::default() });
            }
        }
    };
    add(place.home.join(".cache"), String::new());
    for app in fs::read_dir(place.home.join(".var/app")).into_iter().flatten().flatten() {
        add(app.path().join("cache"), name(&app.path()));
    }
    // Packages that are installed already.
    for b in ["ubuntu", "debian", "arch", "fedora", "x86ubuntu", "x86arch", "x86fedora"] {
        for d in ["var/cache/apt/archives", "var/cache/pacman/pkg", "var/cache/libdnf5"] {
            let dir = place.root.join("boxes").join(b).join("rootfs").join(d);
            if dir.is_dir() {
                out.push(Item { bytes: tree_size(&dir), id: dir.to_string_lossy().into_owned(), title: favor_config::versions::place_name(b).into(), when: 0, ..Default::default() });
            }
        }
    }
    out
}

fn last_used(m: &fs::Metadata) -> u64 {
    // Reading is noted once a day; a file just copied here has an old time of writing.
    [m.atime(), m.mtime(), m.ctime()].into_iter().max().unwrap_or(0).max(0) as u64
}

fn downloads_dir(place: &Place) -> PathBuf {
    things::folder(place, "downloads").map(|t| t.home).unwrap_or_else(|| place.home.join("Downloads"))
}

fn old_downloads(place: &Place, now: u64) -> Vec<Item> {
    let mut out = Vec::new();
    for e in fs::read_dir(downloads_dir(place)).into_iter().flatten().flatten() {
        let Ok(m) = e.metadata() else { continue };
        let n = name(&e.path());
        // Folders are the person's own order; a hidden file or a part belongs to a program.
        if !m.is_file() || n.starts_with('.') || n.ends_with(".part") || n.ends_with(".crdownload") {
            continue;
        }
        let when = last_used(&m);
        if now.saturating_sub(when) > 90 * DAY {
            out.push(Item { id: e.path().to_string_lossy().into_owned(), title: n, bytes: m.blocks() * 512, when, ..Default::default() });
        }
    }
    out
}

const INSTALLER: [&str; 13] = ["exe", "msi", "msix", "appx", "msixbundle", "deb", "rpm", "appimage", "run", "apk", "xapk", "iso", "zst"];

fn same_inside(a: &Path, b: &Path) -> bool {
    let (Ok(mut a), Ok(mut b)) = (fs::File::open(a), fs::File::open(b)) else { return false };
    let (mut x, mut y) = (vec![0; 1 << 20], vec![0; 1 << 20]);
    let fill = |f: &mut fs::File, buf: &mut [u8]| {
        let mut n = 0;
        while n < buf.len() {
            match f.read(&mut buf[n..]) {
                Ok(0) => break,
                Ok(k) => n += k,
                Err(_) => return None,
            }
        }
        Some(n)
    };
    loop {
        match (fill(&mut a, &mut x), fill(&mut b, &mut y)) {
            (Some(0), Some(0)) => return true,
            (Some(n), Some(m)) if n == m && x[..n] == y[..n] => {}
            _ => return false,
        }
    }
}

/// Copies of an installer there is already one of; the one with the shortest name stays.
fn second_installers(place: &Place) -> Vec<Item> {
    let mut sizes: HashMap<u64, Vec<PathBuf>> = HashMap::new();
    for dir in [downloads_dir(place), place.home.join("Desktop")] {
        for e in fs::read_dir(dir).into_iter().flatten().flatten() {
            let p = e.path();
            let kind = p.extension().is_some_and(|x| INSTALLER.iter().any(|i| x.eq_ignore_ascii_case(i)));
            if let Some(m) = e.metadata().ok().filter(|m| kind && m.is_file() && m.len() > 0) {
                sizes.entry(m.len()).or_default().push(p);
            }
        }
    }
    let mut out = Vec::new();
    for (_, mut files) in sizes.into_iter().filter(|(_, f)| f.len() > 1) {
        files.sort_by_key(|p| (name(p).len(), p.clone()));
        let mut kept: Vec<PathBuf> = Vec::new();
        for f in files {
            if kept.iter().any(|k| same_inside(k, &f)) {
                let bytes = fs::metadata(&f).map(|m| m.blocks() * 512).unwrap_or(0);
                out.push(Item { title: name(&f), bytes, when: 0, id: f.to_string_lossy().into_owned(), ..Default::default() });
            } else {
                kept.push(f);
            }
        }
    }
    out
}

/// Folders of programs that were removed while they lived on another disk.
fn left_overs(place: &Place, disks: &[Disk]) -> Vec<Item> {
    let mut out = Vec::new();
    // A move that is not over yet has its own rules for them.
    let in_work = moving::in_work(&place.notes(false));
    for d in disks.iter().filter(|d| !d.system) {
        let own = d.mount.join(FOLDER).join(&place.login);
        for class in [crate::person::PROGRAMS, crate::person::GAMES] {
            for e in fs::read_dir(own.join(class)).into_iter().flatten().flatten() {
                let p = e.path();
                if name(&p).starts_with('.') || in_work.contains(&p) {
                    continue;
                }
                let Some(foreign) = moving::is_left_over(&p) else { continue };
                out.push(Item { title: name(&p), bytes: tree_size(&p), when: 0, id: p.to_string_lossy().into_owned(), foreign });
            }
        }
    }
    out
}

/// Programs not opened for two months; only when it has been noted for that long.
fn unused(place: &Place, now: u64, sizes: &std::collections::BTreeMap<String, u64>) -> Vec<Item> {
    let noted = opened::read(&place.root);
    let since = noted.get(opened::SINCE).copied().unwrap_or(now);
    let long = 60 * DAY;
    let mut out = Vec::new();
    for g in crate::steam::games(&place.home) {
        let last = g.last_played.max(noted.get(&format!("steam:{}", g.id)).copied().unwrap_or(0));
        if g.last_played > 0 && now.saturating_sub(last) > long {
            out.push(Item { id: format!("steam:{}", g.id), title: g.name, bytes: g.size, when: last, ..Default::default() });
        }
    }
    if now.saturating_sub(since) < long {
        return out;
    }
    let dir = place.home.join(".local/share/applications");
    for e in fs::read_dir(dir).into_iter().flatten().flatten() {
        let p = e.path();
        let (Some(id), Ok(text)) = (p.file_stem().map(|s| s.to_string_lossy().into_owned()), fs::read_to_string(&p)) else { continue };
        if !p.extension().is_some_and(|x| x == "desktop") || text.lines().any(|l| l == "NoDisplay=true") {
            continue;
        }
        let Ok(t) = things::of_entry(place, &p, &text) else { continue };
        let Some(bytes) = sizes.get(&t.id).copied().filter(|_| !t.id.starts_with("steam:")) else { continue };
        let last = noted.get(&id).or_else(|| noted.get(&format!("{id}.desktop"))).copied().unwrap_or(0);
        let made = fs::metadata(&t.home).map(|m| m.ctime().max(0) as u64).unwrap_or(now);
        if now.saturating_sub(last.max(made)) > long {
            out.push(Item { id, title: t.title, bytes, when: last, ..Default::default() });
        }
    }
    out
}

pub fn all(place: &Place, disks: &[Disk], sizes: &std::collections::BTreeMap<String, u64>) -> Vec<Tip> {
    let now = opened::now();
    let list = [
        (TRASH, trash(place)),
        (CACHE, caches(place)),
        (DOWNLOADS, old_downloads(place, now)),
        (INSTALLERS, second_installers(place)),
        (LEFTOVERS, left_overs(place, disks)),
        (UNUSED, unused(place, now, sizes)),
    ];
    let tips = list.into_iter().map(|(kind, mut items)| {
        items.retain(|i| kind == TRASH || i.bytes >= SMALL);
        items.sort_by_key(|i| std::cmp::Reverse(i.bytes));
        Tip { kind: kind.into(), bytes: items.iter().map(|i| i.bytes).sum(), items }
    });
    tips.filter(|t| t.bytes > 0).collect()
}

/// What came of cleaning.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct Cleaned {
    pub bytes: u64,
    /// What stayed, with the reason.
    pub left: Vec<(String, String)>,
}

/// Removes the chosen things of a tip. They are looked up anew: what is no longer on the list,
/// or was never there, stays. Downloads go to the Trash.
pub fn clean(place: &Place, disks: &[Disk], kind: &str, chosen: &[String], w: &Watcher) -> Cleaned {
    let now = opened::now();
    let list = match kind {
        TRASH => trash(place),
        CACHE => caches(place),
        DOWNLOADS => old_downloads(place, now),
        INSTALLERS => second_installers(place),
        LEFTOVERS => left_overs(place, disks),
        _ => vec![],
    };
    let mut out = Cleaned::default();
    for i in list.into_iter().filter(|i| chosen.contains(&i.id)) {
        let p = PathBuf::from(&i.id);
        let who = if kind == TRASH { vec![] } else { w.who(&p, false) };
        let done = if !who.is_empty() {
            Err(moving::Fail::Busy(who).to_string())
        } else {
            // What is the person's goes with the person's rights: a link among it must not lead
            // root elsewhere. Only the packages of boxes are the system's.
            let own = kind == LEFTOVERS || kind == CACHE && p.starts_with(&place.home);
            let _rights = match own.then(as_person).transpose() {
                Ok(r) => r,
                Err(e) => {
                    out.left.push((i.title, e.to_string()));
                    continue;
                }
            };
            match kind {
                TRASH => {
                    let t = fsops::trash_list(&sys(place)).into_iter().find(|t| t.stored == p);
                    t.map_or(Ok(()), |t| fsops::delete_forever(&t)).map_err(|e| e.to_string())
                }
                DOWNLOADS | INSTALLERS => fsops::to_trash(&sys(place), &p).map(|_| ()).map_err(|e| e.to_string()),
                LEFTOVERS => moving::remove(&p).and_then(|()| moving::remove(&moving::tag_path(&p))).map_err(|e| e.to_string()),
                // The folder itself stays: programs that run expect it.
                _ => empty(&p).map_err(|e| e.to_string()),
            }
        };
        match done {
            Ok(()) => out.bytes += i.bytes,
            Err(e) => out.left.push((i.title, e)),
        }
    }
    out
}

fn empty(dir: &Path) -> std::io::Result<()> {
    let mut failed = None;
    for e in fs::read_dir(dir)? {
        let e = e?;
        // apt and pacman keep a lock and a folder for parts here.
        if ["lock", "partial"].contains(&e.file_name().to_string_lossy().as_ref()) {
            continue;
        }
        if let Err(x) = moving::remove(&e.path()) {
            failed = Some(x);
        }
    }
    failed.map_or(Ok(()), Err)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn put(f: PathBuf, fill: u8, mb: usize, days: u64) -> PathBuf {
        fs::create_dir_all(f.parent().unwrap()).unwrap();
        fs::write(&f, vec![fill; mb << 20]).unwrap();
        let t = std::time::SystemTime::now() - std::time::Duration::from_secs(days * DAY);
        fs::File::options().write(true).open(&f).unwrap().set_times(fs::FileTimes::new().set_accessed(t).set_modified(t)).unwrap();
        f
    }

    #[test]
    fn only_what_was_listed_and_chosen_goes() {
        let (_t, p) = things::tests::bed();
        let d = p.home.join("Downloads");
        let one = put(d.join("setup.exe"), 1, 2, 0);
        let two = put(d.join("setup (1).exe"), 1, 2, 0);
        let other = put(d.join("setup (2).exe"), 2, 2, 0);
        put(p.home.join(".cache/app/data"), 3, 3, 0);
        put(p.home.join(".cache/huggingface/model"), 3, 3, 0);
        let deb = put(p.root.join("boxes/ubuntu/rootfs/var/cache/apt/archives/a.deb"), 4, 2, 0);
        fs::write(deb.with_file_name("lock"), "").unwrap();
        let w = Watcher::start();
        let tips = all(&p, &[], &Default::default());
        let of = |k: &str| tips.iter().find(|t| t.kind == k).map(|t| t.items.iter().map(|i| i.title.clone()).collect::<Vec<_>>()).unwrap_or_default();
        assert_eq!(of(INSTALLERS), ["setup (1).exe"]);
        assert_eq!(of(CACHE), ["app", "Ubuntu"]);
        assert!(of(DOWNLOADS).is_empty() && of(TRASH).is_empty());
        let id = |p: &Path| p.to_string_lossy().into_owned();
        // Not on the list: nothing happens.
        let none = clean(&p, &[], INSTALLERS, &[id(&one), id(&other), "/etc/passwd".into()], &w);
        assert_eq!(none, Cleaned::default());
        assert!(one.exists() && other.exists());
        assert!(clean(&p, &[], INSTALLERS, &[id(&two)], &w).bytes >= 2 << 20);
        assert!(!two.exists() && one.exists());
        let bin = trash(&p);
        assert_eq!((bin.len(), bin[0].title.as_str()), (1, "setup (1).exe"));
        clean(&p, &[], TRASH, &[bin[0].id.clone()], &w);
        assert!(trash(&p).is_empty());
        clean(&p, &[], CACHE, &[id(&p.home.join(".cache/app")), id(deb.parent().unwrap())], &w);
        assert!(p.home.join(".cache/app").is_dir() && !p.home.join(".cache/app/data").exists());
        assert!(!deb.exists() && deb.with_file_name("lock").exists() && p.home.join(".cache/huggingface/model").exists());
    }

    #[test]
    fn what_is_used_now_stays() {
        let (_t, p) = things::tests::bed();
        let f = put(p.home.join(".cache/app/data"), 3, 3, 0);
        let mut child = std::process::Command::new("sleep").arg("30").current_dir(f.parent().unwrap()).spawn().unwrap();
        let r = clean(&p, &[], CACHE, &[f.parent().unwrap().to_string_lossy().into_owned()], &Watcher::start());
        child.kill().unwrap();
        child.wait().unwrap();
        assert_eq!((r.bytes, r.left.len()), (0, 1));
        assert!(f.exists());
    }

    #[test]
    fn unused_programs_need_a_long_record() {
        let (_t, p) = things::tests::bed();
        let app = p.home.join("Tool.AppImage");
        put(app.clone(), 1, 2, 0);
        fs::write(p.home.join(".local/share/applications/tool.desktop"), format!("[Desktop Entry]\nName=Tool\nExec={}\n", app.display())).unwrap();
        let sizes = [(format!("dir:{}", app.display()), 2u64 << 20)].into();
        let now = opened::now();
        assert!(unused(&p, now, &sizes).is_empty());
        fs::create_dir_all(p.root.join("system")).unwrap();
        fs::write(opened::path(&p.root), format!("{}\tsince\n{}\ttool\n", now - 100 * DAY, now - 70 * DAY)).unwrap();
        // Put here today: not unused, only new.
        assert!(unused(&p, now, &sizes).is_empty());
        let later = unused(&p, now + 61 * DAY, &sizes);
        assert_eq!((later.len(), later[0].id.as_str(), later[0].when), (1, "tool", now - 70 * DAY));
    }
}
