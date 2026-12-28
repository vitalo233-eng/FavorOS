//! The power goes after every single change on a disk, the disks come late, under another name or
//! not at all, and the person does something meanwhile. Whatever happens, a whole copy is left.

use std::fs;
use std::os::unix::fs::{symlink, PermissionsExt};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};

use crate::disk::{self, Disk};
use crate::moving::{self, cut, Control, Fail, Job};
use crate::person::{self, Place};
use crate::reconcile;

#[derive(Debug, Clone, Copy, PartialEq)]
enum Way {
    There,
    Back,
    Across,
}

#[derive(Debug, Clone, Copy, PartialEq)]
enum What {
    /// Something stands in for it while its disk is away.
    Downloads,
    Program,
    /// A box, Android or Flatpak: the notes are the system's.
    Store,
}

#[derive(Debug, Clone, Copy, PartialEq)]
enum Fate {
    Here,
    Gone,
    /// Comes back under another name.
    Renamed,
    /// Another computer's disk with the same names takes its place for a while.
    Foreign,
}

#[derive(Debug, Clone, Copy, PartialEq)]
enum Act {
    Nothing,
    /// Changes a file and adds one, wherever the folder leads.
    Writes,
    /// Removes the link; a real folder is given another name.
    TakesAway,
    /// Then makes a folder of their own there.
    Replaces,
}

const NEW: &str = "written by the person";
static DONE: AtomicU64 = AtomicU64::new(0);

struct World {
    t: tempfile::TempDir,
    place: Place,
    what: What,
    /// Where the disks are connected now.
    at: [Option<&'static str>; 2],
    wrote: Vec<(&'static str, &'static str)>,
    /// Another computer's disk is connected.
    others: bool,
}

fn fill(d: &Path) {
    fs::create_dir_all(d.join("bin")).unwrap();
    fs::write(d.join("start"), "#!/bin/sh\n").unwrap();
    fs::write(d.join("bin/run"), [7; 5000]).unwrap();
    fs::hard_link(d.join("bin/run"), d.join("bin/run2")).unwrap();
    symlink("/nowhere/at/all", d.join("dangling")).unwrap();
    // So that what is written later has a later time.
    let old = std::time::SystemTime::now() - std::time::Duration::from_secs(1000);
    for f in ["start", "bin/run"] {
        fs::File::options().write(true).open(d.join(f)).unwrap().set_modified(old).unwrap();
    }
    fs::set_permissions(d.join("start"), fs::Permissions::from_mode(0o755)).unwrap();
}

fn whole(d: &Path) -> bool {
    let start = fs::read(d.join("start")).unwrap_or_default();
    (start == b"#!/bin/sh\n" || start == NEW.as_bytes())
        && ["bin/run", "bin/run2"].iter().all(|f| fs::read(d.join(f)).is_ok_and(|b| b == [7; 5000]))
        && d.join("dangling").is_symlink()
}

fn folders(d: &Path, out: &mut Vec<PathBuf>) {
    for e in fs::read_dir(d).into_iter().flatten().flatten() {
        if e.file_type().is_ok_and(|t| t.is_dir()) {
            folders(&e.path(), out);
            out.push(e.path());
        }
    }
}

const IDLE: Control = Control { stop: &|| false, report: &|_, _, _| {}, as_root: false, busy: &|_| vec![] };

impl World {
    fn new(what: What) -> Self {
        let t = tempfile::tempdir().unwrap();
        let place = Place { root: t.path().join("root"), home: t.path().join("home"), login: "alex".into(), owner: None };
        let w = World { place, what, at: [Some("one"), Some("two")], wrote: vec![], others: false, t };
        for d in ["one", "two"] {
            fs::create_dir_all(w.class(d)).unwrap();
        }
        fs::create_dir_all(w.home().parent().unwrap()).unwrap();
        fs::create_dir_all(w.notes()).unwrap();
        fs::create_dir_all(w.place.notes(false)).unwrap();
        fill(&w.home());
        w
    }

    fn home(&self) -> PathBuf {
        match self.what {
            What::Downloads => self.place.home.join("Downloads"),
            What::Program => self.place.drive_c().join("Program Files/Game"),
            What::Store => self.place.root.join("boxes/ubuntu"),
        }
    }

    fn class(&self, mount: &str) -> PathBuf {
        let top = self.t.path().join(mount).join("FavorOS");
        match self.what {
            What::Downloads => top.join("alex").join(person::FOLDERS),
            What::Program => top.join("alex").join(person::PROGRAMS),
            What::Store => top.join(person::SYSTEM),
        }
    }

    fn notes(&self) -> PathBuf {
        self.place.notes(self.what == What::Store)
    }

    fn disks(&self) -> Vec<Disk> {
        let one = |(n, name): (usize, &Option<&'static str>)| {
            let name = name.as_ref()?;
            let mount = self.t.path().join(name);
            let (total, free) = disk::space(&mount);
            Some(Disk { mount, name: name.to_string(), fs: "ext4".into(), uuid: if self.others { String::new() } else { format!("u{n}") }, total, free, ..Default::default() })
        };
        self.at.iter().enumerate().filter_map(one).collect()
    }

    fn go(&self, to: Option<usize>, name: &str) -> Result<(), Fail> {
        let to = to.map(|d| (self.class(self.at[d].expect("a disk that is here")).join(name), format!("u{d}")));
        moving::run(&Job::new("Game", &self.home(), to), &self.notes(), &IDLE)
    }

    fn order(&self) {
        reconcile::moves(&self.place, &self.disks());
    }

    fn away(&mut self, d: usize) {
        if let Some(name) = self.at[d].take() {
            fs::rename(self.t.path().join(name), self.t.path().join(format!("aside{d}"))).unwrap();
        }
    }

    fn connect(&mut self, d: usize, name: &'static str) {
        fs::rename(self.t.path().join(format!("aside{d}")), self.t.path().join(name)).unwrap();
        self.at[d] = Some(name);
    }

    /// A disk with the name of ours that has everything ours has, under the same names.
    fn foreign(&self, d: usize) {
        let class = self.class(["one", "two"][d]);
        for name in ["Game", "Game 2"] {
            fs::create_dir_all(class.join(name)).unwrap();
            fs::write(class.join(name).join("theirs"), "1").unwrap();
            let tag = moving::Tag { title: "Game".into(), home: self.home(), id: format!("theirs-{name}"), pc: "other".into(), ..Default::default() };
            fs::write(moving::tag_path(&class.join(name)), serde_json::to_string(&tag).unwrap()).unwrap();
        }
    }

    /// Nobody has touched it; then it is unplugged.
    fn foreign_goes(&self, d: usize) {
        let class = self.class(["one", "two"][d]);
        for name in ["Game", "Game 2"] {
            assert_eq!(fs::read_dir(class.join(name)).unwrap().count(), 1);
            assert_eq!(moving::tag_id(&class.join(name)).unwrap(), format!("theirs-{name}"));
        }
        fs::remove_dir_all(self.t.path().join(["one", "two"][d])).unwrap();
    }

    fn acts(&mut self, act: Act) {
        let home = self.home();
        // Another computer's folder is that computer's business.
        let theirs = home.join("theirs").exists();
        match act {
            Act::Nothing => {}
            Act::Writes => {
                if !home.is_dir() || theirs {
                    return;
                }
                let known = home.join("start").exists();
                if known {
                    fs::write(home.join("start"), NEW).unwrap();
                    self.wrote.push(("start", NEW));
                }
                fs::write(home.join("mine"), NEW).unwrap();
                self.wrote.push(("mine", NEW));
            }
            Act::TakesAway | Act::Replaces => {
                if home.is_symlink() {
                    fs::remove_file(&home).unwrap();
                } else if home.is_dir() {
                    fs::rename(&home, home.with_file_name("Put aside")).unwrap();
                }
                if act == Act::Replaces {
                    fs::create_dir(&home).unwrap();
                    fs::write(home.join("own"), NEW).unwrap();
                    self.wrote.push(("own", NEW));
                }
            }
        }
    }

    /// A whole copy is somewhere, and all that the person wrote. `seen`: under names they can see.
    fn safe(&self, seen: bool) {
        let mut all = vec![];
        folders(self.t.path(), &mut all);
        if seen {
            all.retain(|p| !p.to_string_lossy().contains("/.Game.favor") && !p.to_string_lossy().contains("/.Downloads.favor") && !p.to_string_lossy().contains("/.ubuntu.favor"));
        }
        assert!(all.iter().any(|d| whole(d)), "no whole copy is left");
        for (f, text) in &self.wrote {
            assert!(all.iter().any(|d| fs::read(d.join(f)).is_ok_and(|b| b == text.as_bytes())), "{f} is lost");
        }
    }

    fn unclear(&self) -> Vec<moving::Unclear> {
        reconcile::unclear(&self.place)
    }

    /// Nothing hidden and no note is left.
    fn tidy(&self) {
        let near = fs::read_dir(self.home().parent().unwrap()).unwrap().flatten().map(|e| e.path());
        let far = self.at.iter().flatten().flat_map(|d| fs::read_dir(self.class(d)).unwrap().flatten().map(|e| e.path()));
        for p in near.chain(far) {
            let name = p.file_name().unwrap().to_string_lossy().into_owned();
            let tag = name.strip_prefix('.').and_then(|n| n.strip_suffix(".favor-place"));
            let ours = name.starts_with(".Game") || name.starts_with(".Again") || name.starts_with(".Downloads") || name.starts_with(".ubuntu");
            assert!(!ours || tag.is_some_and(|n| p.with_file_name(n).exists()), "{name} is left");
        }
        let notes = fs::read_dir(self.notes()).unwrap().flatten().map(|e| e.file_name().to_string_lossy().into_owned());
        assert_eq!(notes.filter(|n| !n.ends_with(".link") && n != "lock").collect::<Vec<_>>(), Vec::<String>::new(), "a note is left");
    }
}

impl Drop for World {
    fn drop(&mut self) {
        DONE.fetch_add(1, Ordering::Relaxed);
    }
}

#[derive(Debug, Clone, Copy)]
struct Case {
    way: Way,
    what: What,
    halves: bool,
    /// The power goes after so many changes of the move, then of putting in order.
    first: u32,
    second: Option<u32>,
    /// Which disks it happens to, by bits.
    which: u8,
    fate: Fate,
    act: Act,
    /// After things were put in order once, not before.
    late: bool,
}

/// Whether the power went in the move, and while things were put in order.
fn play(c: Case) -> [bool; 2] {
    let mut w = World::new(c.what);
    let name = if c.way == Way::Across { "Game 2" } else { "Game" };
    if c.way != Way::There {
        w.go(Some(0), "Game").unwrap();
    }
    let to = match c.way {
        Way::There => Some(0),
        Way::Back => None,
        Way::Across => Some(1),
    };
    cut::HALVES.set(c.halves);
    let first = cut::after(c.first, || w.go(to, name).unwrap());
    w.safe(false);
    let hit: Vec<usize> = (0..2).filter(|d| c.which & (1 << d) != 0).collect();
    if c.fate != Fate::Here {
        hit.iter().for_each(|d| w.away(*d));
    }
    if c.fate == Fate::Foreign {
        hit.iter().for_each(|d| w.foreign(*d));
        w.others = true;
        hit.iter().for_each(|d| w.at[*d] = Some(["one", "two"][*d]));
    }
    if !c.late {
        w.acts(c.act);
        w.safe(false);
    }
    let second = cut::after(c.second.unwrap_or(u32::MAX), || w.order());
    w.safe(false);
    if c.late {
        w.acts(c.act);
        w.safe(false);
    }
    w.order();
    w.safe(false);
    if c.fate == Fate::Foreign {
        w.others = false;
        for d in &hit {
            w.foreign_goes(*d);
            w.at[*d] = None;
        }
    }
    if c.fate != Fate::Here {
        for d in &hit {
            w.connect(*d, if c.fate == Fate::Renamed { ["one again", "two again"][*d] } else { ["one", "two"][*d] });
        }
    }
    w.order();
    w.safe(false);
    w.order();
    w.safe(false);
    let home = w.home();
    if matches!(c.act, Act::Nothing | Act::Writes) {
        assert!(whole(&home), "the folder does not open");
        assert_eq!(w.unclear(), []);
    }
    for u in w.unclear() {
        assert!(!u.places.is_empty() && u.places.iter().all(|p| p.exists()));
        let _ = w.go(None, name);
        w.safe(false);
        reconcile::release(&w.place, &u.id).unwrap();
        w.safe(false);
    }
    w.order();
    w.safe(true);
    w.tidy();
    // Once more, everywhere: nobody is stuck.
    if home.is_dir() {
        for (n, to) in [Some(0), Some(1), None].into_iter().enumerate() {
            w.go(to, &format!("Again {n}")).unwrap();
            w.safe(true);
        }
        w.order();
        w.tidy();
    } else {
        assert!(w.go(Some(0), "Again").is_err());
        w.safe(true);
    }
    cut::HALVES.set(false);
    [first, second]
}

fn all_of(what: What, twice: bool) {
    let mut lanes = vec![];
    for (way, halves) in [(Way::There, false), (Way::There, true), (Way::Back, false), (Way::Back, true), (Way::Across, false)] {
        let sets: &[u8] = if way == Way::Across { &[1, 2, 3] } else { &[1] };
        lanes.push((way, halves, 0, Fate::Here));
        for which in sets {
            lanes.extend([Fate::Gone, Fate::Renamed, Fate::Foreign].map(|f| (way, halves, *which, f)));
        }
    }
    let next = std::sync::Mutex::new(lanes.into_iter());
    let threads = std::thread::available_parallelism().map_or(4, |n| n.get()).min(12);
    std::thread::scope(|s| {
        for _ in 0..threads {
            s.spawn(|| {
                cut::ANY_FOLDER.set(true);
                loop {
                    let Some((way, halves, which, fate)) = next.lock().unwrap().next() else { break };
                    let run = |c: Case| std::panic::catch_unwind(|| play(c)).unwrap_or_else(|_| panic!("{c:?}"));
                    let base = Case { way, what, halves, first: 0, second: None, which, fate, act: Act::Nothing, late: false };
                    for first in 1.. {
                        let mut more = false;
                        for act in [Act::Nothing, Act::Writes, Act::TakesAway, Act::Replaces] {
                            for late in [false, true] {
                                for n in 1.. {
                                    let cut = run(Case { first, second: twice.then_some(n), act, late, ..base });
                                    more |= cut[0];
                                    if !cut[1] {
                                        break;
                                    }
                                }
                            }
                        }
                        if !more {
                            break;
                        }
                    }
                }
            });
        }
    });
    eprintln!("{what:?}, twice: {twice}: {} so far", DONE.load(Ordering::Relaxed));
}

#[test]
fn the_power_goes_anywhere() {
    for what in [What::Downloads, What::Program, What::Store] {
        all_of(what, false);
    }
}

#[test]
fn the_power_goes_twice() {
    for what in [What::Downloads, What::Program, What::Store] {
        all_of(what, true);
    }
}

/// The first case found by reading: from disk to disk, the old place half removed, and at home a
/// folder of the person's instead of the link.
#[test]
fn a_folder_instead_of_the_link_does_not_cost_the_copy() {
    let base = Case { way: Way::Across, what: What::Program, halves: false, first: 0, second: None, which: 0, fate: Fate::Here, act: Act::Replaces, late: false };
    (1..).take_while(|n| play(Case { first: *n, ..base })[0]).count();
    // The second: on the way home, the copy whole beside its link, which is replaced.
    (1..).take_while(|n| play(Case { first: *n, way: Way::Back, ..base })[0]).count();
}
