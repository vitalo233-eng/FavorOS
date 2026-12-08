//! Tiny client for the compositor's IPC socket (`favor-ctl` protocol: one line per request).

use crate::procs::WindowInfo;
use std::io::{BufRead, BufReader, Write};
use std::os::unix::net::UnixStream;
use std::path::PathBuf;
use std::time::Duration;

fn socket_path() -> PathBuf {
    match std::env::var("XDG_RUNTIME_DIR") {
        Ok(d) if !d.trim().is_empty() => PathBuf::from(d).join("favor-comp.sock"),
        _ => PathBuf::from("/run/favor-comp.sock"),
    }
}

/// Sends one command, returns the reply line without the leading `ok`.
pub fn request(cmd: &str) -> Option<String> {
    let mut s = UnixStream::connect(socket_path()).ok()?;
    s.set_read_timeout(Some(Duration::from_millis(500))).ok()?;
    s.set_write_timeout(Some(Duration::from_millis(500))).ok()?;
    s.write_all(format!("{cmd}\n").as_bytes()).ok()?;
    let mut line = String::new();
    BufReader::new(s).read_line(&mut line).ok()?;
    let line = line.trim_end();
    line.strip_prefix("ok").map(|r| r.trim_start().to_string())
}

/// Splits `k=v k="quoted; value"` records separated by `;` outside quotes.
pub fn parse_records(text: &str) -> Vec<Vec<(String, String)>> {
    let mut records = Vec::new();
    let mut cur: Vec<(String, String)> = Vec::new();
    let mut chars = text.chars().peekable();
    loop {
        while chars.peek().is_some_and(|c| *c == ' ') {
            chars.next();
        }
        match chars.peek() {
            None => break,
            Some(';') => {
                chars.next();
                if !cur.is_empty() {
                    records.push(std::mem::take(&mut cur));
                }
                continue;
            }
            _ => {}
        }
        let mut key = String::new();
        while let Some(&c) = chars.peek() {
            if c == '=' || c == ' ' || c == ';' {
                break;
            }
            key.push(c);
            chars.next();
        }
        let mut val = String::new();
        if chars.peek() == Some(&'=') {
            chars.next();
            if chars.peek() == Some(&'"') {
                chars.next();
                while let Some(c) = chars.next() {
                    match c {
                        '\\' => match chars.next() {
                            Some('n') => val.push('\n'),
                            Some('r') => val.push('\r'),
                            Some(o) => val.push(o),
                            None => {}
                        },
                        '"' => break,
                        c => val.push(c),
                    }
                }
            } else {
                while let Some(&c) = chars.peek() {
                    if c == ' ' || c == ';' {
                        break;
                    }
                    val.push(c);
                    chars.next();
                }
            }
        }
        if !key.is_empty() {
            cur.push((key, val));
        }
    }
    if !cur.is_empty() {
        records.push(cur);
    }
    records
}

pub fn parse_windows(text: &str) -> Vec<WindowInfo> {
    parse_records(text)
        .into_iter()
        .filter_map(|r| {
            let get = |k: &str| r.iter().find(|(key, _)| key == k).map(|(_, v)| v.as_str());
            Some(WindowInfo {
                id: get("id")?.parse().ok()?,
                pid: get("pid").and_then(|p| p.parse().ok()).unwrap_or(0),
                app_id: get("app_id").unwrap_or("").to_string(),
                title: get("title").unwrap_or("").to_string(),
                minimized: get("minimized") == Some("true"),
                active: get("active") == Some("true"),
            })
        })
        .collect()
}

pub fn windows() -> Option<Vec<WindowInfo>> {
    request("windows").map(|r| parse_windows(&r))
}

/// Compositor frame statistics: (frames total, avg ms, late frames).
pub fn comp_stats() -> Option<(u64, f32, u64)> {
    let r = request("stats")?;
    let rec = parse_records(&r).into_iter().next()?;
    let get = |k: &str| rec.iter().find(|(key, _)| key == k).map(|(_, v)| v.clone());
    Some((get("frames")?.parse().ok()?, get("avg_ms")?.parse().ok()?, get("late_frames").and_then(|v| v.parse().ok()).unwrap_or(0)))
}

pub fn focus(id: u64) -> bool {
    request(&format!("focus {id}")).is_some()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn windows_with_tricky_titles() {
        let t = r#"id=3 pid=1200 app_id="firefox" title="a; b \"c\" = d" workspace=1 active=true minimized=false snap=none geo=0,0,800x600; id=7 pid=0 app_id="" title="x" workspace=2 active=false minimized=true snap=none geo=1,2,3x4"#;
        let w = parse_windows(t);
        assert_eq!(w.len(), 2);
        assert_eq!(w[0].id, 3);
        assert_eq!(w[0].pid, 1200);
        assert_eq!(w[0].title, "a; b \"c\" = d");
        assert!(w[0].active && !w[0].minimized);
        assert_eq!(w[1].app_id, "");
        assert!(w[1].minimized);
        assert!(parse_windows("").is_empty());
    }

    #[test]
    fn stats_record() {
        let r = parse_records("frames=120 avg_ms=3.20 max_ms=9.00 backend=gles outputs=eDP-1:1920x1200@60 windows=2 rss_kb=1 anim_frames=0 late_frames=4");
        assert_eq!(r.len(), 1);
        assert_eq!(r[0][1], ("avg_ms".to_string(), "3.20".to_string()));
    }
}
