//! The window runs as root, as Settings does, because it changes the settings of the system. The
//! files are the person's: threads that touch them take the person's rights.

/// Gives this thread the rights of the person for files, for good. Nothing to do when the program
/// already runs as them.
pub fn become_person_for_files() -> bool {
    // SAFETY: always safe.
    if unsafe { libc::geteuid() } != 0 {
        return true;
    }
    let Some((_, uid, gid, _)) = favor_config::session_account() else { return false };
    // SAFETY: both change only the calling thread; a second call tells whether the first worked.
    unsafe {
        libc::setfsgid(gid);
        libc::setfsuid(uid);
        libc::setfsuid(u32::MAX) == uid as libc::c_int && libc::setfsgid(u32::MAX) == gid as libc::c_int
    }
}

#[cfg(test)]
mod tests {
    #[test]
    fn a_plain_program_stays_as_it_is() {
        if unsafe { libc::geteuid() } != 0 {
            assert!(super::become_person_for_files());
        }
    }
}
