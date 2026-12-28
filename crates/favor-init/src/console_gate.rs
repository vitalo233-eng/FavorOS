//! Password on the text consoles of an installed system.
//!
//! The screen console (/dev/console) and the serial console open a root shell. On an installed
//! system they first ask for the password of root or of an administrator (a member of sudo or
//! wheel). The live system, the installer and accounts without a password keep the shell open,
//! so a boot stick still gets anyone with the machine in hand to a recovery console.

use std::fs;
use std::io::{Read, Write};
use std::os::unix::io::AsRawFd;

/// `$6$` hashes the console accepts; empty when the console stays open.
pub fn console_hashes(cmdline: &str, shadow: &str, group: &str) -> Vec<String> {
    if cmdline.contains("favoros.live=1") || cmdline.contains("favoros.installer=1") {
        return Vec::new();
    }
    let mut admins: Vec<&str> = vec!["root"];
    for line in group.lines() {
        let f: Vec<&str> = line.split(':').collect();
        if f.len() >= 4 && (f[0] == "sudo" || f[0] == "wheel") {
            admins.extend(f[3].split(',').map(str::trim).filter(|u| !u.is_empty()));
        }
    }
    shadow
        .lines()
        .filter_map(|l| {
            let mut f = l.split(':');
            let (user, hash) = (f.next()?, f.next()?);
            (admins.contains(&user) && hash.starts_with("$6$")).then(|| hash.to_string())
        })
        .collect()
}

pub fn password_matches(password: &str, hashes: &[String]) -> bool {
    hashes.iter().any(|stored| {
        let Some(salt) = stored.strip_prefix("$6$").and_then(|r| r.split_once('$')).map(|(s, _)| s) else {
            return false;
        };
        let actual = favor_sysroot::crypt::sha512_crypt(password.as_bytes(), salt);
        actual.len() == stored.len() && actual.bytes().zip(stored.bytes()).fold(0u8, |d, (a, b)| d | (a ^ b)) == 0
    })
}

/// Asks on `tty` until the password is right. Returns at once when the console stays open.
pub fn wait_for_login(tty: &fs::File, cmdline: &str) {
    let hashes = console_hashes(
        cmdline,
        &fs::read_to_string("/etc/shadow").unwrap_or_default(),
        &fs::read_to_string("/etc/group").unwrap_or_default(),
    );
    ask_until_right(tty, &hashes);
}

fn ask_until_right(tty: &fs::File, hashes: &[String]) {
    if hashes.is_empty() {
        return;
    }
    let mut out = tty;
    let mut failures = 0u32;
    loop {
        let _ = out.write_all("\nFavorOS — пароль администратора / administrator password: ".as_bytes());
        let Some(line) = read_secret(tty) else {
            // No terminal behind it (closed, hung up): don't spin.
            std::thread::sleep(std::time::Duration::from_secs(5));
            continue;
        };
        if password_matches(&line, hashes) {
            let _ = out.write_all(b"\n");
            return;
        }
        failures += 1;
        let _ = out.write_all("\nНеверный пароль / wrong password\n".as_bytes());
        std::thread::sleep(std::time::Duration::from_secs(2 * failures.min(15) as u64));
    }
}

/// One line with echo off.
fn read_secret(tty: &fs::File) -> Option<String> {
    let fd = tty.as_raw_fd();
    let mut old: libc::termios = unsafe { std::mem::zeroed() };
    let have_term = unsafe { libc::tcgetattr(fd, &mut old) } == 0;
    if have_term {
        let mut quiet = old;
        quiet.c_lflag &= !(libc::ECHO | libc::ECHONL);
        quiet.c_lflag |= libc::ICANON;
        unsafe { libc::tcsetattr(fd, libc::TCSANOW, &quiet) };
    }
    let mut buf = Vec::new();
    let mut byte = [0u8; 1];
    let mut reader = tty;
    let ok = loop {
        match reader.read(&mut byte) {
            Ok(1) if byte[0] == b'\n' || byte[0] == b'\r' => break true,
            Ok(1) if buf.len() < 1024 => buf.push(byte[0]),
            Ok(1) => {}
            _ => break false,
        }
    };
    if have_term {
        unsafe { libc::tcsetattr(fd, libc::TCSANOW, &old) };
    }
    ok.then(|| String::from_utf8_lossy(&buf).into_owned())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn installed_system_asks_root_or_an_admin() {
        let pw = favor_sysroot::crypt::hash_password("secret").unwrap();
        let other = favor_sysroot::crypt::hash_password("guest").unwrap();
        let shadow = format!("root:{pw}:1::::::\nmessagebus:*:1::::::\nann:{pw}:1::::::\nguest:{other}:1::::::\n");
        let group = "sudo:x:27:ann\nusers:x:100:guest\n";
        let h = console_hashes("quiet favoros.installed=/dev/md126", &shadow, group);
        assert_eq!(h.len(), 2);
        assert!(password_matches("secret", &h));
        assert!(!password_matches("guest", &h));
        assert!(!password_matches("", &h));
        // Live and installer: open.
        assert!(console_hashes("quiet favoros.live=1", &shadow, group).is_empty());
        assert!(console_hashes("favoros.installer=1", &shadow, group).is_empty());
        // No password set anywhere: open (no lock-out).
        assert!(console_hashes("quiet", "root:*:1::::::\nann:!:1::::::\n", group).is_empty());
    }

    #[test]
    fn terminal_prompt_hides_the_password_and_waits_for_the_right_one() {
        use std::os::unix::io::FromRawFd;
        let (mut master, mut slave) = (0, 0);
        assert_eq!(unsafe { libc::openpty(&mut master, &mut slave, std::ptr::null_mut(), std::ptr::null(), std::ptr::null()) }, 0);
        let master = unsafe { fs::File::from_raw_fd(master) };
        let slave = unsafe { fs::File::from_raw_fd(slave) };
        let hashes = vec![favor_sysroot::crypt::hash_password("secret").unwrap()];
        let mut writer = master.try_clone().unwrap();
        let typist = std::thread::spawn(move || {
            std::thread::sleep(std::time::Duration::from_millis(200));
            writer.write_all(b"wrong\n").unwrap();
            std::thread::sleep(std::time::Duration::from_millis(2500));
            writer.write_all(b"secret\n").unwrap();
        });
        let started = std::time::Instant::now();
        ask_until_right(&slave, &hashes);
        typist.join().unwrap();
        assert!(started.elapsed() >= std::time::Duration::from_secs(2), "a wrong password costs a pause");
        // What the terminal showed: prompts and the error, never the typed text.
        let mut shown = vec![0u8; 4096];
        let n = (&master).read(&mut shown).unwrap();
        let shown = String::from_utf8_lossy(&shown[..n]);
        assert!(shown.contains("wrong password"), "{shown}");
        assert!(!shown.contains("secret"), "{shown}");
    }
}
