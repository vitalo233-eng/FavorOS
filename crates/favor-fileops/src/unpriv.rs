//! Helpers that parse files from anywhere (video and PDF thumbnailers, unsquashfs, ldd) run as
//! the desktop user when Files runs as root: a bug in one of them must not hand out root.
//! [`as_person`]: the same for file operations of our own whose paths come from other programs.

use std::cell::RefCell;
use std::ffi::CString;
use std::io;
use std::os::fd::{AsRawFd, FromRawFd, OwnedFd};
use std::os::unix::ffi::OsStrExt;
use std::os::unix::process::CommandExt;
use std::path::Path;
use std::process::Command;

/// (uid, gid, home) of the desktop user, from /etc/passwd.
fn session_user() -> Option<(u32, u32, String)> {
    let uid = favor_config::SESSION_UID;
    std::fs::read_to_string("/etc/passwd").ok()?.lines().find_map(|l| {
        let f: Vec<&str> = l.split(':').collect();
        (f.len() > 5 && f[2].parse::<u32>().ok() == Some(uid))
            .then(|| Some((uid, f[3].parse().ok()?, f[5].to_string())))
            .flatten()
    })
}

/// Makes `cmd` drop root before it starts. Without a desktop user it is left as it is.
pub fn as_session_user(cmd: &mut Command) -> &mut Command {
    if unsafe { libc::geteuid() } != 0 {
        return cmd;
    }
    let Some((uid, gid, home)) = session_user() else { return cmd };
    cmd.env("HOME", home);
    unsafe {
        cmd.pre_exec(move || {
            if libc::setgroups(0, std::ptr::null()) != 0 || libc::setgid(gid) != 0 || libc::setuid(uid) != 0 {
                return Err(std::io::Error::last_os_error());
            }
            Ok(())
        });
    }
    cmd
}

/// Hands a folder made by root to the desktop user, so a helper started with
/// [`as_session_user`] can write its output there.
pub fn give_to_session_user(path: &Path) {
    if unsafe { libc::geteuid() } != 0 {
        return;
    }
    if let (Some((uid, gid, _)), Ok(c)) = (session_user(), std::ffi::CString::new(path.as_os_str().as_encoded_bytes())) {
        unsafe { libc::lchown(c.as_ptr(), uid, gid) };
    }
}

/// Whose rights a thread took with [`as_person`].
#[derive(Clone, Debug, PartialEq)]
struct Person {
    uid: u32,
    gid: u32,
    groups: Vec<u32>,
    home: String,
}

thread_local! {
    static PERSON: RefCell<Option<Person>> = const { RefCell::new(None) };
}

fn last_error() -> io::Error {
    io::Error::last_os_error()
}

/// The person of the session with all their groups; None: the desktop of the administrator.
fn person() -> Option<Person> {
    let (login, uid, gid, home) = favor_config::session_account()?;
    let mut groups = vec![gid];
    for l in std::fs::read_to_string("/etc/group").unwrap_or_default().lines() {
        let mut f = l.split(':').skip(2);
        let (Some(Ok(id)), Some(who)) = (f.next().map(str::parse::<u32>), f.next()) else { continue };
        if who.split(',').any(|w| w.trim() == login) && !groups.contains(&id) {
            groups.push(id);
        }
    }
    Some(Person { uid, gid, groups, home })
}

// The plain system calls change this thread alone; those of the C library change every thread of
// the program (setgroups) or are the plain ones (setfsuid, setfsgid).
fn set_groups(groups: &[u32]) -> io::Result<()> {
    // SAFETY: a valid list of its own length.
    match unsafe { libc::syscall(libc::SYS_setgroups, groups.len(), groups.as_ptr()) } {
        0 => Ok(()),
        _ => Err(last_error()),
    }
}

fn set_fs_ids(uid: u32, gid: u32) -> io::Result<()> {
    // SAFETY: no memory involved. An id that cannot be set is asked back to see what is in force.
    let set = unsafe {
        libc::setfsgid(gid);
        libc::setfsuid(uid);
        (libc::setfsuid(u32::MAX) as u32, libc::setfsgid(u32::MAX) as u32)
    };
    if set == (uid, gid) { Ok(()) } else { Err(io::Error::from(io::ErrorKind::PermissionDenied)) }
}

/// The rights [`as_person`] gave the thread; dropped, the thread has its own again.
pub struct AsPerson {
    fs_ids: (u32, u32),
    groups: Vec<u32>,
    before: Option<Person>,
    // The rights are the thread's: this never leaves it.
    _here: std::marker::PhantomData<*const ()>,
}

/// From here on this thread of root reads, makes, moves and removes files as the person of the
/// session would: what they may not read is refused, what is made is theirs. The other threads
/// keep their rights. Helpers it starts need [`like_this_thread`].
///
/// None: there is nothing to give up (not root, or the desktop of the administrator). An error:
/// the rights could not be given up, the operation must not go on.
pub fn as_person() -> io::Result<Option<AsPerson>> {
    // SAFETY: geteuid has no preconditions.
    if unsafe { libc::geteuid() } != 0 {
        return Ok(None);
    }
    person().map(take_rights).transpose()
}

fn take_rights(p: Person) -> io::Result<AsPerson> {
    // SAFETY: a null list of length 0 asks for the number; the list then has that length.
    let groups = unsafe {
        let n = libc::getgroups(0, std::ptr::null_mut());
        let mut g = vec![0u32; n.max(0) as usize];
        let n = libc::getgroups(n.max(0), g.as_mut_ptr());
        g.truncate(n.max(0) as usize);
        g
    };
    // SAFETY: only asks which ids are in force.
    let fs_ids = unsafe { (libc::setfsuid(u32::MAX) as u32, libc::setfsgid(u32::MAX) as u32) };
    let before = PERSON.with_borrow(Clone::clone);
    let guard = AsPerson { fs_ids, groups, before, _here: std::marker::PhantomData };
    // A change of rights turns off crash records for the whole program.
    // SAFETY: prctl with plain numbers.
    let dumpable = unsafe { libc::prctl(libc::PR_GET_DUMPABLE) };
    set_groups(&p.groups)?;
    set_fs_ids(p.uid, p.gid)?;
    if dumpable == 1 {
        // SAFETY: as above.
        unsafe { libc::prctl(libc::PR_SET_DUMPABLE, 1) };
    }
    PERSON.with_borrow_mut(|x| *x = Some(p));
    Ok(guard)
}

impl Drop for AsPerson {
    fn drop(&mut self) {
        // SAFETY: as in `take_rights`.
        let dumpable = unsafe { libc::prctl(libc::PR_GET_DUMPABLE) };
        let _ = set_fs_ids(self.fs_ids.0, self.fs_ids.1);
        let _ = set_groups(&self.groups);
        if dumpable == 1 {
            // SAFETY: as above.
            unsafe { libc::prctl(libc::PR_SET_DUMPABLE, 1) };
        }
        PERSON.with_borrow_mut(|x| *x = self.before.take());
    }
}

/// A program started by root gets all rights of root back, whatever the thread gave up with
/// [`as_person`]: this one starts as the same person.
pub fn like_this_thread(cmd: &mut Command) -> &mut Command {
    let Some(p) = PERSON.with_borrow(Clone::clone) else { return cmd };
    cmd.env("HOME", &p.home);
    // SAFETY: only system calls between fork and exec.
    unsafe {
        cmd.pre_exec(move || {
            if libc::setgroups(p.groups.len(), p.groups.as_ptr()) != 0 || libc::setgid(p.gid) != 0 || libc::setuid(p.uid) != 0 {
                return Err(last_error());
            }
            Ok(())
        });
    }
    cmd
}

fn open(path: &Path, flags: i32) -> Option<OwnedFd> {
    let c = CString::new(path.as_os_str().as_bytes()).ok()?;
    // SAFETY: a valid C string; the descriptor is ours alone.
    unsafe {
        let fd = libc::open(c.as_ptr(), flags | libc::O_NOFOLLOW | libc::O_CLOEXEC);
        (fd >= 0).then(|| OwnedFd::from_raw_fd(fd))
    }
}

fn stat(fd: &OwnedFd) -> Option<libc::stat> {
    // SAFETY: a valid descriptor and a buffer of the right size.
    unsafe {
        let mut st = std::mem::zeroed();
        (libc::fstat(fd.as_raw_fd(), &mut st) == 0).then_some(st)
    }
}

/// The folder by its open descriptor: a name put in its place meanwhile changes nothing.
fn by_fd(fd: &OwnedFd) -> std::path::PathBuf {
    format!("/proc/self/fd/{}", fd.as_raw_fd()).into()
}

fn give(fd: &OwnedFd, uid: u32, gid: u32) {
    // SAFETY: the open thing itself, by an empty name.
    unsafe { libc::fchownat(fd.as_raw_fd(), c"".as_ptr(), uid, gid, libc::AT_EMPTY_PATH) };
}

/// What root left in the folder `dir` of someone (systems before this did its work there as
/// root) becomes theirs, with what is inside. Links are given away themselves, never followed,
/// and a folder only after what is in it, so that nobody can put a link in its way.
/// A `dir` of root's own is given to the person of the session with `own`.
pub fn hand_over(dir: &Path, own: bool) {
    // SAFETY: geteuid has no preconditions.
    if unsafe { libc::geteuid() } != 0 {
        return;
    }
    fn walk(path: &Path, uid: u32, gid: u32, depth: u32) {
        let Some(fd) = open(path, libc::O_PATH) else { return };
        let Some(st) = stat(&fd) else { return };
        let is_dir = st.st_mode & libc::S_IFMT == libc::S_IFDIR;
        if st.st_uid != 0 || (!is_dir && st.st_nlink > 1) {
            return;
        }
        if is_dir && depth > 0 {
            for e in std::fs::read_dir(by_fd(&fd)).into_iter().flatten().flatten() {
                walk(&e.path(), uid, gid, depth - 1);
            }
        }
        give(&fd, uid, gid);
    }
    let Some(fd) = open(dir, libc::O_PATH | libc::O_DIRECTORY) else { return };
    let Some(st) = stat(&fd) else { return };
    let (mut uid, mut gid) = (st.st_uid, st.st_gid);
    if uid == 0 {
        let Some(p) = person().filter(|_| own) else { return };
        (uid, gid) = (p.uid, p.gid);
        give(&fd, uid, gid);
    }
    for e in std::fs::read_dir(by_fd(&fd)).into_iter().flatten().flatten() {
        use std::os::unix::fs::MetadataExt;
        if e.metadata().is_ok_and(|m| m.uid() == 0) {
            walk(&e.path(), uid, gid, 32);
        }
    }
}

/// The folder `dir` that everyone at this computer puts files into (the trash): made if it is
/// missing, and open to the person of the session when it belongs to another one. What someone
/// put there, only they and its owner remove.
pub fn open_to_person(dir: &Path) {
    // SAFETY: geteuid has no preconditions.
    if unsafe { libc::geteuid() } != 0 {
        return;
    }
    let Some(p) = person() else { return };
    let _ = std::fs::create_dir(dir);
    hand_over(dir, true);
    let Some(fd) = open(dir, libc::O_RDONLY | libc::O_DIRECTORY) else { return };
    if stat(&fd).is_some_and(|st| st.st_uid != p.uid && st.st_mode & 0o002 == 0) {
        // SAFETY: a valid descriptor of a folder.
        unsafe { libc::fchmod(fd.as_raw_fd(), 0o1777) };
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::fs;
    use std::os::unix::fs::{chown, symlink, MetadataExt, PermissionsExt};

    fn is_root() -> bool {
        // SAFETY: geteuid has no preconditions.
        unsafe { libc::geteuid() == 0 }
    }

    /// Needs root and an account of the session, else there are no rights to give up:
    /// `sudo unshare -m sh -c 'mount -t tmpfs none /tmp && …/favor_fileops-… unpriv'`.
    #[test]
    fn a_thread_works_as_the_person_and_the_others_stay_root() {
        if !is_root() {
            assert!(as_person().unwrap().is_none());
            return;
        }
        let Some(p) = person() else { return };
        let dir = std::env::temp_dir().join(format!("favor-unpriv-{}", std::process::id()));
        fs::create_dir_all(&dir).unwrap();
        chown(&dir, Some(p.uid), Some(p.gid)).unwrap();
        let secret = dir.join("secret");
        fs::write(&secret, "x").unwrap();
        fs::set_permissions(&secret, fs::Permissions::from_mode(0o600)).unwrap();
        // SAFETY: only asks.
        let dumpable = || unsafe { libc::prctl(libc::PR_GET_DUMPABLE) };
        let before = dumpable();
        {
            let _rights = as_person().unwrap().unwrap();
            assert_eq!(fs::read(&secret).unwrap_err().kind(), io::ErrorKind::PermissionDenied);
            assert!(fs::write("/etc/favor-unpriv-test", "x").is_err());
            fs::write(dir.join("mine"), "x").unwrap();
            let m = fs::metadata(dir.join("mine")).unwrap();
            assert_eq!((m.uid(), m.gid()), (p.uid, p.gid));
            assert!(!like_this_thread(&mut Command::new("cat")).arg(&secret).stderr(std::process::Stdio::null()).status().unwrap().success());
            assert_eq!(dumpable(), before);
        }
        assert_eq!(fs::read(&secret).unwrap(), b"x");
        fs::write(dir.join("root's"), "x").unwrap();
        assert_eq!(fs::metadata(dir.join("root's")).unwrap().uid(), 0);
        assert!(like_this_thread(&mut Command::new("cat")).arg(&secret).stdout(std::process::Stdio::null()).status().unwrap().success());
        assert_eq!(dumpable(), before);

        // A thread beside the one that gave its rights up.
        let (ask, asked) = std::sync::mpsc::channel::<()>();
        let s = secret.clone();
        let beside = std::thread::spawn(move || asked.recv().is_ok() && fs::read(s).is_ok());
        let _rights = as_person().unwrap();
        ask.send(()).unwrap();
        assert!(beside.join().unwrap());
        drop(_rights);
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn what_root_left_is_handed_over_and_links_are_not_followed() {
        if !is_root() {
            return;
        }
        let Some(p) = person() else { return };
        let dir = std::env::temp_dir().join(format!("favor-handover-{}", std::process::id()));
        let (desk, away) = (dir.join("desk"), dir.join("away"));
        fs::create_dir_all(desk.join("old/deep")).unwrap();
        fs::create_dir_all(&away).unwrap();
        fs::write(desk.join("old/deep/file"), "x").unwrap();
        fs::write(away.join("file"), "x").unwrap();
        symlink(&away, desk.join("link")).unwrap();
        symlink(&away, desk.join("old/link")).unwrap();
        fs::write(desk.join("of another"), "x").unwrap();
        chown(desk.join("of another"), Some(p.uid + 7), None).unwrap();
        let uid = |f: &Path| fs::symlink_metadata(f).unwrap().uid();
        hand_over(&desk, false);
        assert_eq!(uid(&desk), 0, "a folder of root stays root's unless asked");
        hand_over(&desk, true);
        for f in ["", "old", "old/deep", "old/deep/file", "old/link", "link"] {
            assert_eq!(uid(&desk.join(f)), p.uid, "{f}");
        }
        assert_eq!((uid(&away), uid(&away.join("file"))), (0, 0));
        assert_eq!(uid(&desk.join("of another")), p.uid + 7);
        // The trash of another person of this computer.
        chown(&desk, Some(p.uid + 7), None).unwrap();
        open_to_person(&desk);
        assert_eq!(fs::metadata(&desk).unwrap().permissions().mode() & 0o7777, 0o1777);
        open_to_person(&dir.join("new"));
        assert_eq!(uid(&dir.join("new")), p.uid);
        let _ = fs::remove_dir_all(&dir);
    }
}
