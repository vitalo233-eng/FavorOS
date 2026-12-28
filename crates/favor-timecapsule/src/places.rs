//! Dates, disks and notices.

use favor_config::tr;
use std::path::Path;

pub fn local(unix: u64) -> libc::tm {
    // SAFETY: plain C structures filled by the call.
    unsafe {
        let mut t: libc::tm = std::mem::zeroed();
        libc::localtime_r(&(unix as libc::time_t), &mut t);
        t
    }
}

pub fn when(unix: u64, now: u64) -> String {
    let (t, n) = (local(unix), local(now));
    let time = format!("{:02}:{:02}", t.tm_hour, t.tm_min);
    let y = local(now.saturating_sub(24 * 3600));
    if (t.tm_year, t.tm_yday) == (n.tm_year, n.tm_yday) {
        tr!("Сегодня, {}", "Today, {}", "Сьогодні, {}", time)
    } else if (t.tm_year, t.tm_yday) == (y.tm_year, y.tm_yday) {
        tr!("Вчера, {}", "Yesterday, {}", "Учора, {}", time)
    } else {
        format!("{:02}.{:02}.{}, {time}", t.tm_mday, t.tm_mon + 1, t.tm_year + 1900)
    }
}

pub fn same_disk(a: &Path, b: &Path) -> bool {
    use std::os::unix::fs::MetadataExt;
    let dev = |p: &Path| p.ancestors().find_map(|p| std::fs::metadata(p).ok()).map(|m| m.dev());
    dev(a) == dev(b)
}

/// A text as gdbus reads it: no word in it can end the string.
fn quoted(s: &str) -> String {
    let mut out = String::from("'");
    for c in s.chars() {
        match c {
            '\'' | '\\' => out.extend(['\\', c]),
            '\n' => out.push_str("\\n"),
            c if c.is_control() => {}
            c => out.push(c),
        }
    }
    out + "'"
}

/// One notice through the notification service of the desktop. `false`: nobody took it.
pub fn notify(title: &str, body: &str) -> bool {
    let null = std::process::Stdio::null;
    std::process::Command::new("gdbus")
        .args(["call", "--session", "--dest", "org.freedesktop.Notifications", "--object-path", "/org/freedesktop/Notifications", "--method", "org.freedesktop.Notifications.Notify"])
        .arg(quoted(&tr!("Капсула времени", "Time Capsule", "Капсула часу")))
        .arg("0")
        .args(["favor-timecapsule", title, body].map(quoted))
        .args(["@as []", "{'desktop-entry': <'favor-timecapsule'>, 'urgency': <byte 1>}", "-1"])
        .stdin(null())
        .stdout(null())
        .stderr(null())
        .status()
        .is_ok_and(|s| s.success())
}

#[cfg(test)]
mod tests {
    #[test]
    fn a_text_stays_one_text() {
        assert_eq!(super::quoted("it's \\ a\nb\u{7}"), "'it\\'s \\\\ a\\nb'");
    }
}
