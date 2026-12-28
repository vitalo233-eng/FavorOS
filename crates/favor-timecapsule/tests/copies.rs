//! Copies made and put back in folders of their own.

use favor_timecapsule::restore::Target;
use favor_timecapsule::{Capsule, Error, Kind, Progress};
use std::ffi::OsStr;
use std::fs;
use std::os::unix::ffi::OsStrExt;
use std::os::unix::fs::{symlink, MetadataExt, PermissionsExt};
use std::path::{Path, PathBuf};
use std::sync::atomic::Ordering;

struct Room {
    _d: tempfile::TempDir,
    docs: PathBuf,
    capsule: Capsule,
}

fn room() -> Room {
    let d = tempfile::tempdir().unwrap();
    let docs = d.path().join("Documents");
    fs::create_dir(&docs).unwrap();
    let capsule = Capsule::open(None, &d.path().join("store"), None).unwrap();
    Room { docs, capsule, _d: d }
}

impl Room {
    fn save(&self) -> Option<favor_timecapsule::Head> {
        self.capsule.save(std::slice::from_ref(&self.docs), Kind::Hand, &self.capsule.lock().unwrap(), &Progress::default()).unwrap()
    }
    fn back(&self, id: &str, picks: &[(usize, String)], to: Target) -> favor_timecapsule::restore::Report {
        let p = Progress::default();
        let l = self.capsule.read(id).unwrap();
        let plan = self.capsule.plan(&l, picks, &to, &p).unwrap();
        self.capsule.restore(plan, &to, &self.capsule.lock().unwrap(), &p).unwrap()
    }
    fn objects(&self) -> Vec<PathBuf> {
        let mut v = Vec::new();
        for d in fs::read_dir(self.capsule.dir().join("objects")).unwrap().flatten() {
            v.extend(fs::read_dir(d.path()).unwrap().flatten().map(|e| e.path()));
        }
        v
    }
}

fn text(p: &Path) -> String {
    fs::read_to_string(p).unwrap()
}

#[test]
fn everything_comes_back_as_it_was() {
    let r = room();
    let odd = r.docs.join(OsStr::from_bytes(b"line\nbreak \"q\" \xff%"));
    fs::create_dir_all(r.docs.join("a b/empty")).unwrap();
    fs::write(r.docs.join("a b/script.sh"), "#!/bin/sh\n").unwrap();
    fs::set_permissions(r.docs.join("a b/script.sh"), fs::Permissions::from_mode(0o755)).unwrap();
    fs::write(&odd, "odd").unwrap();
    symlink("/etc/hostname", r.docs.join("out")).unwrap();
    symlink("nowhere", r.docs.join("dangling")).unwrap();
    let hole = fs::File::create(r.docs.join("sparse")).unwrap();
    hole.set_len(50 << 20).unwrap();
    let c = std::ffi::CString::new(r.docs.join("pipe").as_os_str().as_bytes()).unwrap();
    assert_eq!(unsafe { libc::mkfifo(c.as_ptr(), 0o600) }, 0);
    let when = fs::metadata(&odd).unwrap().mtime_nsec();

    let h = r.save().unwrap();
    assert_eq!((h.files, h.missed_count), (3, 0));
    fs::remove_dir_all(&r.docs).unwrap();
    let rep = r.back(&h.id, &[], Target::Original);
    assert!(rep.damaged.is_empty() && rep.failed.is_empty() && rep.before.is_none());
    assert_eq!(text(&odd), "odd");
    assert_eq!(fs::metadata(&odd).unwrap().mtime_nsec(), when);
    assert_eq!(fs::metadata(r.docs.join("a b/script.sh")).unwrap().mode() & 0o777, 0o755);
    assert!(r.docs.join("a b/empty").is_dir());
    assert_eq!(fs::read_link(r.docs.join("out")).unwrap(), Path::new("/etc/hostname"));
    assert_eq!(fs::read_link(r.docs.join("dangling")).unwrap(), Path::new("nowhere"));
    let m = fs::metadata(r.docs.join("sparse")).unwrap();
    assert_eq!(m.len(), 50 << 20);
    assert!(m.blocks() * 512 < 1 << 20, "the hole stays a hole");
}

#[test]
fn what_is_there_now_is_kept_before_it_is_written_over() {
    let r = room();
    let f = r.docs.join("letter");
    fs::write(&f, "first").unwrap();
    let h = r.save().unwrap();
    fs::write(&f, "second version").unwrap();
    fs::write(r.docs.join("new"), "mine").unwrap();
    let rep = r.back(&h.id, &[], Target::Original);
    assert_eq!((text(&f).as_str(), text(&r.docs.join("new")).as_str(), rep.done), ("first", "mine", 1));
    let before = rep.before.unwrap();
    assert_eq!(before.kind, Kind::Before);
    let l = r.capsule.read(&before.id).unwrap();
    assert_eq!(l.children(None).len(), 1);
    r.back(&before.id, &[], Target::Original);
    assert_eq!(text(&f), "second version");
}

#[test]
fn nothing_is_touched_when_the_present_cannot_be_kept() {
    if unsafe { libc::geteuid() } == 0 {
        return;
    }
    let r = room();
    let f = r.docs.join("letter");
    fs::write(&f, "first").unwrap();
    let h = r.save().unwrap();
    fs::write(&f, "second version").unwrap();
    fs::set_permissions(&f, fs::Permissions::from_mode(0o000)).unwrap();
    let p = Progress::default();
    let plan = r.capsule.plan(&r.capsule.read(&h.id).unwrap(), &[], &Target::Original, &p).unwrap();
    assert!(r.capsule.restore(plan, &Target::Original, &r.capsule.lock().unwrap(), &p).is_err());
    fs::set_permissions(&f, fs::Permissions::from_mode(0o600)).unwrap();
    assert_eq!(text(&f), "second version");
}

#[test]
fn damaged_contents_do_not_replace_good_files() {
    let r = room();
    let f = r.docs.join("photo");
    fs::write(&f, "good picture").unwrap();
    fs::write(r.docs.join("other"), "other").unwrap();
    let h = r.save().unwrap();
    let object = r.objects().into_iter().find(|p| text(p) == "good picture").unwrap();
    fs::write(&object, "bad! picture").unwrap();
    fs::write(&f, "edited").unwrap();
    fs::remove_file(r.docs.join("other")).unwrap();
    let rep = r.back(&h.id, &[], Target::Original);
    assert_eq!((rep.damaged.len(), rep.done), (1, 1));
    assert_eq!((text(&f).as_str(), text(&r.docs.join("other")).as_str()), ("edited", "other"));
    assert!(!fs::read_dir(&r.docs).unwrap().flatten().any(|e| e.file_name().to_string_lossy().starts_with('.')));
    // Copied again, the content in the capsule is good again.
    fs::write(&f, "good picture").unwrap();
    r.save().unwrap();
    assert_eq!(text(&object), "good picture");
}

#[test]
fn a_damaged_list_is_told_and_stops_the_sweeping() {
    let r = room();
    fs::write(r.docs.join("a"), "one").unwrap();
    let first = r.save().unwrap();
    fs::write(r.docs.join("a"), "two!").unwrap();
    let second = r.save().unwrap();
    let list = r.capsule.dir().join(format!("copies/{}.list", first.id));
    let mut b = fs::read(&list).unwrap();
    let n = b.len();
    b[n - 5] ^= 1;
    fs::write(&list, b).unwrap();
    assert!(matches!(r.capsule.read(&first.id), Err(Error::Damaged)));
    r.capsule.delete(&second.id, &r.capsule.lock().unwrap()).unwrap();
    assert_eq!(r.objects().len(), 2);
}

#[test]
fn a_link_in_the_way_leads_nowhere() {
    let r = room();
    fs::create_dir(r.docs.join("sub")).unwrap();
    fs::write(r.docs.join("sub/file"), "copy").unwrap();
    fs::write(r.docs.join("was-file"), "x").unwrap();
    let h = r.save().unwrap();
    let outside = r.docs.with_file_name("outside");
    fs::create_dir(&outside).unwrap();
    fs::write(outside.join("file"), "precious").unwrap();
    fs::remove_dir_all(r.docs.join("sub")).unwrap();
    symlink(&outside, r.docs.join("sub")).unwrap();
    fs::remove_file(r.docs.join("was-file")).unwrap();
    fs::create_dir(r.docs.join("was-file")).unwrap();
    let p = Progress::default();
    let plan = r.capsule.plan(&r.capsule.read(&h.id).unwrap(), &[], &Target::Original, &p).unwrap();
    assert!(plan.blocked >= 2 && plan.new + plan.replaced == 0);
    r.capsule.restore(plan, &Target::Original, &r.capsule.lock().unwrap(), &p).unwrap();
    assert_eq!(text(&outside.join("file")), "precious");
}

#[test]
fn a_file_changed_after_the_question_is_left_alone() {
    let r = room();
    let f = r.docs.join("letter");
    fs::write(&f, "first").unwrap();
    let h = r.save().unwrap();
    fs::write(&f, "second version").unwrap();
    let p = Progress::default();
    let plan = r.capsule.plan(&r.capsule.read(&h.id).unwrap(), &[], &Target::Original, &p).unwrap();
    fs::write(&f, "typed just now").unwrap();
    let rep = r.capsule.restore(plan, &Target::Original, &r.capsule.lock().unwrap(), &p).unwrap();
    assert_eq!(rep.failed.len(), 1);
    assert_eq!(text(&f), "typed just now");
}

#[test]
fn one_folder_into_a_new_place() {
    let r = room();
    fs::create_dir_all(r.docs.join("sub/deep")).unwrap();
    fs::write(r.docs.join("sub/deep/f"), "1").unwrap();
    fs::write(r.docs.join("sub-not"), "2").unwrap();
    let h = r.save().unwrap();
    let to = r.docs.with_file_name("Restored");
    let rep = r.back(&h.id, &[(0, "sub".into())], Target::Into(to.clone()));
    assert_eq!((rep.done, rep.folder), (1, Some(to.clone())));
    assert_eq!(text(&to.join("Documents/sub/deep/f")), "1");
    assert!(!to.join("Documents/sub-not").exists());
    let p = Progress::default();
    let target = Target::Into(to.clone());
    let plan = r.capsule.plan(&r.capsule.read(&h.id).unwrap(), &[], &target, &p).unwrap();
    assert!(r.capsule.restore(plan, &target, &r.capsule.lock().unwrap(), &p).is_err(), "not into a folder that is there");
}

#[test]
fn copies_cost_only_what_changed_and_the_store_is_not_copied() {
    let r = room();
    fs::write(r.docs.join("a"), vec![7u8; 300_000]).unwrap();
    fs::write(r.docs.join("b"), vec![7u8; 300_000]).unwrap();
    let inner = Capsule::open(Some(&r.docs), Path::new("/unused"), None).unwrap();
    let one = inner.save(std::slice::from_ref(&r.docs), Kind::Hand, &inner.lock().unwrap(), &Progress::default()).unwrap().unwrap();
    assert_eq!((one.files, one.bytes, one.added), (2, 600_000, 300_000));
    assert!(inner.save(std::slice::from_ref(&r.docs), Kind::Auto, &inner.lock().unwrap(), &Progress::default()).unwrap().is_none());
    fs::write(r.docs.join("a"), "small").unwrap();
    let two = inner.save(std::slice::from_ref(&r.docs), Kind::Auto, &inner.lock().unwrap(), &Progress::default()).unwrap().unwrap();
    assert_eq!((two.files, two.added), (2, 5));
}

#[test]
fn only_old_automatic_copies_go() {
    let r = room();
    let save = |i: usize, kind| {
        fs::write(r.docs.join("a"), format!("version {i}")).unwrap();
        r.capsule.save(std::slice::from_ref(&r.docs), kind, &r.capsule.lock().unwrap(), &Progress::default()).unwrap().unwrap()
    };
    let hand = save(0, Kind::Hand);
    for i in 1..6 {
        save(i, Kind::Auto);
    }
    assert_eq!(r.capsule.thin(2, &r.capsule.lock().unwrap()).unwrap(), 3);
    let left = r.capsule.copies();
    assert_eq!(left.len(), 3);
    assert_eq!(r.objects().len(), 3);
    r.back(&hand.id, &[], Target::Original);
    assert_eq!(text(&r.docs.join("a")), "version 0");
}

#[test]
fn another_disk_in_the_place_is_not_filled() {
    let d = tempfile::tempdir().unwrap();
    assert!(matches!(Capsule::open(Some(&d.path().join("usb")), Path::new("/x"), None), Err(Error::NoPlace)));
    // The mount point is there, the disk is not.
    assert!(matches!(Capsule::open(Some(d.path()), Path::new("/x"), Some("abc")), Err(Error::NoPlace)));
    assert_eq!(fs::read_dir(d.path()).unwrap().count(), 0);
}

#[test]
fn stopping_leaves_no_half_copy() {
    let r = room();
    fs::write(r.docs.join("a"), "one").unwrap();
    let p = Progress::default();
    p.stop.store(true, Ordering::Relaxed);
    assert!(matches!(r.capsule.save(std::slice::from_ref(&r.docs), Kind::Hand, &r.capsule.lock().unwrap(), &p), Err(Error::Stopped)));
    assert!(r.capsule.copies().is_empty() && r.objects().is_empty());
}

#[test]
fn a_list_from_elsewhere_reaches_nothing() {
    let r = room();
    fs::write(r.docs.join("a"), "one").unwrap();
    let h = r.save().unwrap();
    let list = r.capsule.dir().join(format!("copies/{}.list", h.id));
    let good = fs::read_to_string(&list).unwrap();
    let (first, body) = good.split_once('\n').unwrap();
    let rewrite = |first: String, body: String| {
        let hash = blake3::hash(body.as_bytes()).to_hex().to_string();
        fs::write(&list, format!("{}\n{body}", first.replace(&h.hash, &hash))).unwrap();
    };
    rewrite(first.into(), body.replace("\"p\":\"a\"", "\"p\":\"../a\""));
    assert!(matches!(r.capsule.read(&h.id), Err(Error::Damaged)));
    rewrite(first.replace(&h.device, "somebody"), body.into());
    let l = r.capsule.read(&h.id).unwrap();
    assert!(matches!(r.capsule.plan(&l, &[], &Target::Original, &Progress::default()), Err(Error::Foreign)));
}
