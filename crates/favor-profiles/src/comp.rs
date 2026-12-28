//! favor-comp's socket: one line there, one line back.

use std::io::{BufRead, BufReader, Read, Write};
use std::os::unix::net::UnixStream;
use std::path::{Path, PathBuf};
use std::time::Duration;

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Window {
    pub id: u64,
    pub app_id: String,
    pub title: String,
    pub active: bool,
    pub minimized: bool,
    /// Contents: x, y, width, height.
    pub client: (i32, i32, i32, i32),
}

pub fn runtime_dir() -> PathBuf {
    std::env::var_os("XDG_RUNTIME_DIR").map(PathBuf::from).unwrap_or_else(|| PathBuf::from("/run/user/0"))
}

/// The answer as it came. `None` when nobody answers.
pub fn line(sock: &Path, cmd: &str) -> Option<String> {
    if cmd.contains('\n') {
        return None;
    }
    let mut s = UnixStream::connect(sock).ok()?;
    let _ = s.set_read_timeout(Some(Duration::from_secs(3)));
    let _ = s.set_write_timeout(Some(Duration::from_secs(3)));
    s.write_all(format!("{cmd}\n").as_bytes()).ok()?;
    let mut l = String::new();
    BufReader::new(s.take(4 << 20)).read_line(&mut l).ok()?;
    l.ends_with('\n').then(|| l.trim_end_matches('\n').to_string())
}

/// `id=4 pid=9 app_id="x" title="a \"b\"" … minimized=true …; id=…`
pub fn parse_windows(answer: &str) -> Vec<Window> {
    let mut out = Vec::new();
    let mut it = answer.chars().peekable();
    let mut cur = Window::default();
    let mut key = String::new();
    while let Some(c) = it.next() {
        match c {
            '=' => {
                let mut val = String::new();
                if it.next_if_eq(&'"').is_some() {
                    while let Some(c) = it.next() {
                        match c {
                            '"' => break,
                            '\\' => match it.next() {
                                Some('n') => val.push('\n'),
                                Some('r') => val.push('\r'),
                                Some(o) => val.push(o),
                                None => {}
                            },
                            c => val.push(c),
                        }
                    }
                } else {
                    while let Some(c) = it.next_if(|c| !c.is_whitespace() && *c != ';') {
                        val.push(c);
                    }
                }
                match key.as_str() {
                    "id" => cur.id = val.parse().unwrap_or(0),
                    "app_id" => cur.app_id = val,
                    "title" => cur.title = val,
                    "active" => cur.active = val == "true",
                    "minimized" => cur.minimized = val == "true",
                    "client" => {
                        let n: Vec<i32> = val.split([',', 'x']).filter_map(|n| n.parse().ok()).collect();
                        if let [x, y, w, h] = n[..] {
                            cur.client = (x, y, w, h);
                        }
                    }
                    _ => {}
                }
                key.clear();
            }
            ';' => {
                let done = std::mem::take(&mut cur);
                if done.id != 0 {
                    out.push(done);
                }
                key.clear();
            }
            c if c.is_whitespace() => key.clear(),
            c => key.push(c),
        }
    }
    if cur.id != 0 {
        out.push(cur);
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn reads_the_window_list() {
        let a = r#"id=4 pid=12 app_id="firefox" title="He said \"a; b=c\"" workspace=0 active=false minimized=true snap=none client=10,-5,800x600 geo=1,2,3x4; id=5 pid=1 app_id="x" title="" active=true minimized=false"#;
        let w = parse_windows(a);
        assert_eq!(w.len(), 2);
        assert_eq!((w[0].id, w[0].app_id.as_str(), w[0].title.as_str()), (4, "firefox", "He said \"a; b=c\""));
        assert!(w[0].minimized && !w[0].active && w[1].active);
        assert_eq!(w[0].client, (10, -5, 800, 600));
        assert!(parse_windows("").is_empty());
    }
}
