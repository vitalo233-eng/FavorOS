//! Notifications of Android programs on the desktop. Android names them with keys, the desktop
//! with numbers of its own; a click opens the program, and closing works from both sides.

use std::collections::HashMap;
use std::io::{BufRead, BufReader};
use std::process::Stdio;
use std::sync::{Arc, Mutex};
use std::thread;
use std::time::Duration;

use crate::access;
use crate::config::UserPaths;
use crate::windows;

const SERVICE: &str = "org.freedesktop.Notifications";

pub struct Note<'a> {
    pub key: &'a str,
    pub app: &'a str,
    pub icon: &'a str,
    pub title: &'a str,
    pub body: &'a str,
    pub urgency: u8,
}

#[derive(Default)]
pub struct Notifications {
    /// Android's key → the desktop's number.
    shown: Mutex<HashMap<String, u32>>,
}

#[derive(Debug, PartialEq, Eq)]
enum Signal {
    Clicked(u32),
    /// By the user, not by a program.
    Dismissed(u32),
}

fn call(paths: &UserPaths, method: &str, args: &[String]) -> Option<String> {
    let out = access::user_command(paths, "gdbus")
        .args(["call", "--session", "--dest", SERVICE, "--object-path", "/org/freedesktop/Notifications"])
        .args(["--method", &format!("{SERVICE}.{method}"), "--"])
        .args(args)
        .stdin(Stdio::null())
        .stderr(Stdio::null())
        .output()
        .ok()?;
    out.status.success().then(|| String::from_utf8_lossy(&out.stdout).into_owned())
}

/// `(uint32 7,)`
fn number(answer: &str) -> Option<u32> {
    let digits = answer.split_once("uint32 ")?.1;
    digits.split(|c: char| !c.is_ascii_digit()).next()?.parse().ok()
}

fn signal(line: &str) -> Option<Signal> {
    let id = number(line)?;
    if line.contains(".ActionInvoked (") {
        Some(Signal::Clicked(id))
    } else if line.contains(".NotificationClosed (") && line.trim_end().ends_with("uint32 2)") {
        Some(Signal::Dismissed(id))
    } else {
        None
    }
}

/// A notification of FavorOS itself about a program of Android.
pub fn tell(paths: &UserPaths, title: &str, body: &str) {
    let quoted = |s: &str| serde_json::Value::from(s).to_string();
    let args = [
        quoted("Android"),
        "0".into(),
        quoted("android"),
        quoted(title),
        quoted(body),
        "[]".into(),
        "{'urgency': <byte 1>}".into(),
        "-1".into(),
    ];
    call(paths, "Notify", &args);
}

impl Notifications {
    pub fn show(&self, paths: &UserPaths, n: &Note) -> Result<(), String> {
        let quoted = |s: &str| serde_json::Value::from(s).to_string();
        let mut shown = self.shown.lock().map_err(|e| e.to_string())?;
        let before = shown.get(n.key).copied().unwrap_or(0);
        let args = [
            quoted(n.app),
            before.to_string(),
            quoted(n.icon),
            quoted(n.title),
            quoted(n.body),
            "['default', '']".into(),
            format!("{{'urgency': <byte {}>}}", n.urgency.min(2)),
            "-1".into(),
        ];
        let id = call(paths, "Notify", &args).as_deref().and_then(number).ok_or("notification delivery failed")?;
        shown.insert(n.key.to_string(), id);
        Ok(())
    }

    /// Android took it back.
    pub fn close(&self, paths: &UserPaths, key: &str) {
        let id = self.shown.lock().ok().and_then(|mut s| s.remove(key));
        if let Some(id) = id {
            call(paths, "CloseNotification", &[id.to_string()]);
        }
    }

    fn forget(&self, id: u32) -> Option<String> {
        let mut shown = self.shown.lock().ok()?;
        let key = shown.iter().find(|(_, n)| **n == id)?.0.clone();
        shown.remove(&key);
        Some(key)
    }

    /// Clicks and closing on the desktop, told to Android.
    pub fn follow(self: Arc<Self>, paths: Arc<UserPaths>) {
        thread::spawn(move || loop {
            let monitor = access::ends_with_us(&mut access::user_command(&paths, "gdbus"))
                .args(["monitor", "--session", "--dest", SERVICE])
                .stdin(Stdio::null())
                .stdout(Stdio::piped())
                .stderr(Stdio::null())
                .spawn();
            if let Ok(mut monitor) = monitor {
                for line in monitor.stdout.take().into_iter().flat_map(|o| BufReader::new(o).lines()) {
                    let Ok(line) = line else { break };
                    let (id, method) = match signal(&line) {
                        Some(Signal::Clicked(id)) => (id, "notification_open"),
                        Some(Signal::Dismissed(id)) => (id, "notification_dismiss"),
                        None => continue,
                    };
                    if let Some(key) = self.forget(id) {
                        if let Err(e) = windows::call(&paths, method, &[("key", Some(&key))]) {
                            eprintln!("[favor-droid] {method}: {e}");
                        }
                    }
                }
                let _ = monitor.kill();
                let _ = monitor.wait();
            }
            thread::sleep(Duration::from_secs(5));
        });
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn understands_the_desktops_answers() {
        assert_eq!(number("(uint32 17,)\n"), Some(17));
        let at = "/org/freedesktop/Notifications: org.freedesktop.Notifications";
        assert_eq!(signal(&format!("{at}.ActionInvoked (uint32 3, 'default')")), Some(Signal::Clicked(3)));
        assert_eq!(signal(&format!("{at}.NotificationClosed (uint32 4, uint32 2)")), Some(Signal::Dismissed(4)));
        assert_eq!(signal(&format!("{at}.NotificationClosed (uint32 4, uint32 3)")), None);
        assert_eq!(signal("Monitoring signals from all objects"), None);
    }
}
