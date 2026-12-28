//! Desktop notifications for Favor Game Bar.
//!
//! Sent to `org.freedesktop.Notifications` on the user's session bus (favor-notifyd answers
//! there) with `gdbus`, on a short-lived thread so the bar never waits for it.

use std::process::{Command, Stdio};

/// GVariant string literal: single quotes, backslash escapes.
fn gvariant_str(s: &str) -> String {
    let mut out = String::with_capacity(s.len() + 2);
    out.push('\'');
    for c in s.chars() {
        match c {
            '\'' | '\\' => {
                out.push('\\');
                out.push(c);
            }
            '\n' => out.push_str("\\n"),
            c if c.is_control() => {}
            c => out.push(c),
        }
    }
    out.push('\'');
    out
}

/// Shows a notification (fire and forget).
pub fn send_toast(summary: &str, body: &str) {
    let args = vec![
        "call".to_string(),
        "--session".into(),
        "--dest".into(),
        "org.freedesktop.Notifications".into(),
        "--object-path".into(),
        "/org/freedesktop/Notifications".into(),
        "--method".into(),
        "org.freedesktop.Notifications.Notify".into(),
        gvariant_str("Favor Game Bar"),
        "0".into(),
        gvariant_str("favor-gamebar"),
        gvariant_str(summary),
        gvariant_str(body),
        "@as []".into(),
        "@a{sv} {}".into(),
        "5000".into(),
    ];
    std::thread::spawn(move || {
        let _ = Command::new("gdbus")
            .args(&args)
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .status();
    });
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn quotes_are_escaped() {
        assert_eq!(gvariant_str("it's"), "'it\\'s'");
        assert_eq!(gvariant_str("a\\b"), "'a\\\\b'");
        assert_eq!(gvariant_str("x\ny"), "'x\\ny'");
    }
}
