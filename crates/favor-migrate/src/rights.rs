//! Whose rights a thread works with. Started by the desktop the program is root, because folders
//! on a disk of another system belong to people unknown here. Everything it writes is the
//! person's: threads work as them and take root only to read the old disk, and only for an
//! administrator.

use std::sync::OnceLock;

struct Who {
    uid: u32,
    gid: u32,
    admin: bool,
}

static WHO: OnceLock<Option<Who>> = OnceLock::new();

fn who() -> Option<&'static Who> {
    WHO.get_or_init(|| {
        // SAFETY: always safe.
        if unsafe { libc::geteuid() } != 0 {
            return None;
        }
        let (login, uid, gid, _) = favor_config::session_account()?;
        let root = favor_config::favor_root();
        let read = |p| std::fs::read_to_string(p).unwrap_or_default();
        let primary = favor_config::users::primary_login(&root);
        let admin = favor_config::users::users_from_system(&read("/etc/passwd"), &read("/etc/group"), &favor_config::users::load(&root), &primary)
            .into_iter()
            .any(|u| u.login == login && u.admin);
        person_groups(&login, gid);
        Some(Who { uid, gid, admin })
    })
    .as_ref()
}

/// The person's groups for the whole program: with their rights alone the graphics card
/// (group `render`) could not be opened, and everything was drawn by the processor.
fn person_groups(login: &str, gid: u32) {
    let Ok(name) = std::ffi::CString::new(login) else { return };
    let mut groups = [0 as libc::gid_t; 64];
    let mut n = groups.len() as libc::c_int;
    // SAFETY: a valid string and an array of the length given; `n` is how many were filled in.
    unsafe {
        if libc::getgrouplist(name.as_ptr(), gid, groups.as_mut_ptr(), &mut n) >= 0 {
            libc::setgroups(n as usize, groups.as_ptr());
        }
    }
}

fn files_as(uid: u32, gid: u32) -> bool {
    // SAFETY: both change only the calling thread; a second call tells whether the first worked.
    unsafe {
        libc::setfsgid(gid);
        libc::setfsuid(uid);
        libc::setfsuid(u32::MAX) == uid as libc::c_int && libc::setfsgid(u32::MAX) == gid as libc::c_int
    }
}

/// From here on files are the person's, in this thread and those it starts. False: the program
/// is root and could not become them, so it must not write.
pub fn as_person() -> bool {
    // SAFETY: always safe.
    who().map_or(unsafe { libc::geteuid() } != 0, |w| files_as(w.uid, w.gid))
}

struct Back(&'static Who);

impl Drop for Back {
    fn drop(&mut self) {
        // Left as root it would write as root.
        if !files_as(self.0.uid, self.0.gid) {
            std::process::abort();
        }
    }
}

fn as_root(who: Option<&'static Who>) -> Option<Back> {
    who.map(|w| {
        files_as(0, 0);
        Back(w)
    })
}

/// `f` reads a disk of another system. It must write nothing the person keeps.
pub fn reading<R>(f: impl FnOnce() -> R) -> R {
    let _back = as_root(who().filter(|w| w.admin));
    f()
}

/// `f` opens a disk, which anyone may do here, as in Files.
pub fn opening<R>(f: impl FnOnce() -> R) -> R {
    let _back = as_root(who());
    f()
}

#[cfg(test)]
mod tests {
    #[test]
    fn a_plain_program_stays_as_it_is() {
        if unsafe { libc::geteuid() } != 0 {
            assert!(super::as_person());
            assert_eq!(super::reading(|| 5), 5);
        }
    }
}
