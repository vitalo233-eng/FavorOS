//! Shortcuts of programs that work in any window: the portal registers them here
//! (`favor_config::open_request::HOTKEYS`) and hears when they go down and up. The same place
//! records a combination for the windows where the person chooses one.

use std::io::Write;
use std::os::unix::net::UnixStream;
use std::time::{Duration, Instant};

use favor_input::shortcuts::{is_modifier, key_name, KEY_LEFTMETA, KEY_RIGHTMETA};
use favor_input::Combo;

use crate::state::{Backend, FavorState};

const RECORD_FOR: Duration = Duration::from_secs(60);
const KEY_ESC: u16 = 1;
const KEY_BACKSPACE: u16 = 14;

#[derive(Debug)]
struct Program {
    stream: UnixStream,
    combos: Vec<Option<Combo>>,
    /// The main key and the number of each shortcut that is down.
    held: Vec<(u16, usize)>,
}

#[derive(Debug, Default)]
pub struct Hotkeys {
    programs: Vec<Program>,
    recorder: Option<Recorder>,
}

#[derive(Debug)]
struct Recorder {
    stream: UnixStream,
    pid: i32,
    since: Instant,
    keys: Recording,
}

/// The keys held while a combination is chosen.
#[derive(Debug, Default)]
struct Recording {
    mods: Vec<u16>,
    /// A modifier pressed by itself: released again, it is the choice.
    alone: Option<u16>,
}

#[derive(Debug, PartialEq, Eq)]
enum Heard {
    Nothing,
    /// The modifiers so far.
    So(String),
    Chosen(Combo),
    Cancel,
    Clear,
}

fn with_modifier(c: &mut Combo, code: u16, on: bool) {
    match code {
        29 | 97 => c.ctrl = on,
        56 | 100 => c.alt = on,
        42 | 54 => c.shift = on,
        KEY_LEFTMETA | KEY_RIGHTMETA => c.sup = on,
        _ => {}
    }
}

impl Recording {
    fn combo(&self, key: u16) -> Combo {
        let mut c = Combo { key, ..Combo::default() };
        self.mods.iter().for_each(|m| with_modifier(&mut c, *m, true));
        c
    }

    fn so_far(&self) -> Heard {
        let text = self.combo(0).render();
        Heard::So(if text.is_empty() { text } else { text + "+" })
    }

    fn key(&mut self, code: u16, pressed: bool) -> Heard {
        if is_modifier(code) {
            if pressed {
                self.mods.push(code);
                self.alone = (self.mods.len() == 1).then_some(code);
                return self.so_far();
            }
            self.mods.retain(|m| *m != code);
            // Super by itself opens the programs.
            let own = self.alone.take().filter(|a| *a == code && !matches!(code, KEY_LEFTMETA | KEY_RIGHTMETA));
            return own.map_or_else(|| self.so_far(), |key| Heard::Chosen(Combo { key, ..Combo::default() }));
        }
        if !pressed {
            return Heard::Nothing;
        }
        self.alone = None;
        match code {
            KEY_ESC if self.mods.is_empty() => Heard::Cancel,
            KEY_BACKSPACE if self.mods.is_empty() => Heard::Clear,
            _ if key_name(code).is_some() => Heard::Chosen(self.combo(code)),
            _ => Heard::Nothing,
        }
    }
}

/// `line` for a program that listens; `false` when it is gone (or never reads).
fn tell(stream: &mut UnixStream, line: &str) -> bool {
    stream.write_all(line.as_bytes()).is_ok()
}

fn is_gone(stream: &UnixStream) -> bool {
    use std::os::fd::AsRawFd;
    let mut p = libc::pollfd { fd: stream.as_raw_fd(), events: 0, revents: 0 };
    // SAFETY: one valid descriptor, no waiting.
    unsafe { libc::poll(&mut p, 1, 0) > 0 && p.revents & (libc::POLLHUP | libc::POLLERR | libc::POLLNVAL) != 0 }
}

impl Hotkeys {
    /// `text`: one combination a line, empty for a shortcut without keys. They live as long as
    /// the connection does.
    pub fn add(&mut self, stream: UnixStream, text: &str) {
        self.programs.retain(|p| !is_gone(&p.stream));
        if stream.set_nonblocking(true).is_err() {
            return;
        }
        let combos = text.lines().take(favor_config::program_keys::MOST).map(Combo::parse).collect();
        self.programs.push(Program { stream, combos, held: Vec::new() });
    }

    /// Whether a program waits for this combination.
    fn is_wanted(&self, combo: Combo) -> bool {
        self.programs.iter().any(|p| p.combos.contains(&Some(combo)) && !is_gone(&p.stream))
    }

    fn down(&mut self, combo: Combo, time: u32, token: &str) {
        self.programs.retain_mut(|p| {
            for (i, c) in p.combos.iter().enumerate() {
                if *c != Some(combo) || p.held.contains(&(combo.key, i)) {
                    continue;
                }
                p.held.push((combo.key, i));
                if !tell(&mut p.stream, &format!("down {i} {time} {token}\n")) {
                    return false;
                }
            }
            true
        });
    }

    fn up(&mut self, code: u16, time: u32) {
        self.programs.retain_mut(|p| {
            let Program { stream, held, .. } = p;
            let mut there = true;
            held.retain(|(key, i)| {
                if *key == code {
                    there = there && tell(stream, &format!("up {i} {time}\n"));
                }
                *key != code
            });
            there
        });
    }
}

impl<BackendData: Backend + 'static> FavorState<BackendData> {
    /// A window of `pid` lets the person choose a combination: the keys go nowhere else while it
    /// is in front, and the answer is one line `keys <combo>[<TAB>used]`, `cancel` or `clear`;
    /// before it `so <modifiers>` for each change.
    pub fn record_hotkey(&mut self, stream: UnixStream, pid: i32) {
        if stream.set_nonblocking(true).is_ok() {
            self.hotkeys.recorder = Some(Recorder { stream, pid, since: Instant::now(), keys: Recording::default() });
        }
    }

    /// A key while a combination is chosen; `true` = it is taken.
    pub(crate) fn hotkey_record_key(&mut self, code: u16, pressed: bool) -> bool {
        let Some(r) = self.hotkeys.recorder.as_ref() else { return false };
        let front = self.wm.active_window_id.and_then(|id| self.wm.window_by_id(id)).map(|w| w.window.clone());
        let front = front.and_then(|w| self.wm_window_pid(&w));
        if front != Some(r.pid) || r.since.elapsed() > RECORD_FOR || is_gone(&r.stream) {
            self.hotkeys.recorder = None;
            return false;
        }
        let Some(r) = self.hotkeys.recorder.as_mut() else { return false };
        let line = match r.keys.key(code, pressed) {
            Heard::Nothing => return key_name(code).is_some(),
            Heard::So(text) => {
                tell(&mut r.stream, &format!("so {text}\n"));
                return true;
            }
            Heard::Cancel => "cancel\n".to_string(),
            Heard::Clear => "clear\n".to_string(),
            Heard::Chosen(c) => format!("keys {c}{}\n", if self.is_system_combo(c) { "\tused" } else { "" }),
        };
        if let Some(mut r) = self.hotkeys.recorder.take() {
            tell(&mut r.stream, &line);
        }
        true
    }

    /// The shell itself answers to this combination.
    fn is_system_combo(&self, c: Combo) -> bool {
        let s = &self.wm.settings;
        let game_bar = if s.gaming.hotkey.trim().is_empty() { "Super+G" } else { s.gaming.hotkey.trim() };
        self.wm.shortcuts.lookup(c).is_some()
            || Combo::parse(&s.screenshot.record_shortcut) == Some(c)
            || (s.gaming.gamebar_enabled && Combo::parse(game_bar) == Some(c))
    }

    /// Keys that no system shortcut took. `true` = they are the program's alone: a key without
    /// modifiers still types, as «push to talk» does everywhere.
    pub(crate) fn hotkey_down(&mut self, ctrl: bool, alt: bool, shift: bool, sup: bool, code: u16, time: u32) -> bool {
        if self.hotkeys.programs.is_empty() || code == 0 {
            return false;
        }
        let mut combo = Combo { ctrl, alt, shift, sup, key: code };
        // A modifier that is the shortcut itself does not count as held.
        with_modifier(&mut combo, code, false);
        if !self.hotkeys.is_wanted(combo) {
            return false;
        }
        let token = self.issue_activation_token();
        self.hotkeys.down(combo, time, &token);
        !is_modifier(code) && (combo.ctrl || combo.alt || combo.shift || combo.sup)
    }

    pub(crate) fn hotkey_up(&mut self, code: u16, time: u32) {
        self.hotkeys.up(code, time);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::Read;

    #[test]
    fn a_combination_is_chosen() {
        let combo = |s: &str| Combo::parse(s).unwrap();
        let mut r = Recording::default();
        assert_eq!(r.key(29, true), Heard::So("Ctrl+".into()));
        assert_eq!(r.key(42, true), Heard::So("Ctrl+Shift+".into()));
        assert_eq!(r.key(50, true), Heard::Chosen(combo("Ctrl+Shift+M")));
        // A modifier by itself, but not two of them and not Super.
        let mut r = Recording::default();
        r.key(97, true);
        assert_eq!(r.key(97, false), Heard::Chosen(combo("RightCtrl")));
        let mut r = Recording::default();
        r.key(29, true);
        r.key(56, true);
        assert_eq!(r.key(56, false), Heard::So("Ctrl+".into()));
        assert_eq!(r.key(29, false), Heard::So(String::new()));
        r.key(125, true);
        assert_eq!(r.key(125, false), Heard::So(String::new()));
        assert_eq!(r.key(KEY_BACKSPACE, true), Heard::Clear);
        assert_eq!(r.key(KEY_ESC, true), Heard::Cancel);
        assert_eq!(r.key(0x113, true), Heard::Chosen(combo("Mouse4")));
    }

    #[test]
    fn programs_hear_their_keys() {
        let mut h = Hotkeys::default();
        let (mut a, theirs) = UnixStream::pair().unwrap();
        h.add(theirs, "Ctrl+Alt+M\n\nF9\n");
        let key = Combo::parse("F9").unwrap();
        assert!(h.is_wanted(key) && !h.is_wanted(Combo::parse("F8").unwrap()));
        h.down(key, 5, "tok");
        h.down(key, 6, "tok");
        h.up(key.key, 7);
        h.up(key.key, 8);
        let mut buf = [0; 128];
        let n = a.read(&mut buf).unwrap();
        assert_eq!(std::str::from_utf8(&buf[..n]).unwrap(), "down 2 5 tok\nup 2 7\n");
        drop(a);
        assert!(!h.is_wanted(key));
    }
}
