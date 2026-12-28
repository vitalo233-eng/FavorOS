//! A paired phone as touchpad and keyboard (Device Link).
//!
//! The link service, which runs as the person, asks for it through the open-request socket. The
//! question is asked from here and not by the service: programs of the person must not be able to
//! press buttons in windows of the system on their own.

use std::io::{Read, Write};
use std::os::unix::net::UnixStream;
use std::path::PathBuf;
use std::process::{Command, Stdio};
use std::time::{Duration, Instant};

use favor_config::tr;
use favor_link_proto::InputEventPayload as Ev;
use favor_remote::RemoteInputEvent;
use smithay::reexports::{
    calloop::channel::{sync_channel, Event},
    rustix::net::sockopt::socket_peercred,
};
use tracing::{info, warn};

use crate::state::{Backend, FavorState};

/// Longer than this the question does not wait.
const QUESTION: Duration = Duration::from_secs(60);
const MODIFIERS: [u32; 8] = [29, 42, 54, 56, 97, 100, 125, 126];

#[derive(Debug)]
pub struct LinkInput {
    device: String,
    /// Absent while the question is on the screen.
    line: Option<UnixStream>,
    keys: Vec<u32>,
    buttons: Vec<u32>,
}

enum Msg {
    Answer(bool, UnixStream),
    Event(Ev),
    Over,
}

/// The evdev code of a key that writes nothing.
fn key_of_keysym(sym: u32) -> Option<u32> {
    Some(match sym {
        0xff08 => 14,
        0xff09 => 15,
        0xfe20 => 15,
        0xff0d => 28,
        0xff8d => 96,
        0xff1b => 1,
        0xff50 => 102,
        0xff51 => 105,
        0xff52 => 103,
        0xff53 => 106,
        0xff54 => 108,
        0xff55 => 104,
        0xff56 => 109,
        0xff57 => 107,
        0xff61 => 99,
        0xff63 => 110,
        0xff67 => 127,
        0xffff => 111,
        0xffbe..=0xffc7 => 59 + (sym - 0xffbe),
        0xffc8 => 87,
        0xffc9 => 88,
        0xffe1 => 42,
        0xffe2 => 54,
        0xffe3 => 29,
        0xffe4 => 97,
        0xffe5 => 58,
        0xffe9 => 56,
        0xffea | 0xfe03 => 100,
        0xffeb => 125,
        0xffec => 126,
        _ => return None,
    })
}

fn char_of_keysym(sym: u32) -> Option<char> {
    let code = match sym {
        0x20..=0x7e | 0xa0..=0xff => sym,
        0x0100_0100..=0x0110_ffff => sym - 0x0100_0000,
        _ => return None,
    };
    char::from_u32(code)
}

/// The socket has to be one that the service of this person made.
fn socket_path(path: &str, uid: u32) -> Option<PathBuf> {
    let p = PathBuf::from(path);
    let name = p.file_name()?.to_str()?;
    let there = p.parent()? == PathBuf::from(format!("/run/user/{uid}"));
    (there && name.starts_with("favor-link-input-") && name.ends_with(".sock")).then_some(p)
}

fn is_service(pid: i32) -> bool {
    std::fs::read_link(format!("/proc/{pid}/exe")).is_ok_and(|p| p == std::path::Path::new("/usr/bin/favor-linkd"))
}

fn connect(path: &std::path::Path, uid: u32) -> Option<UnixStream> {
    let s = UnixStream::connect(path).ok()?;
    (socket_peercred(&s).ok()?.uid.as_raw() == uid).then_some(s)
}

fn ask(device: &str, wayland: &str) -> bool {
    let mut c = Command::new("favor-ask");
    c.args(["--title", &tr!("Управлять с «{}»?", "Control from \"{}\"?", "Керувати з «{}»?", device)])
        .args(["--subtitle", &tr!("Связь устройств", "Device Link", "Зв'язок пристроїв")])
        .args([
            "--body",
            &tr!(
                "Устройство сможет двигать указатель и печатать на этом компьютере, пока вы не завершите это в верхней панели или не заблокируете экран.",
                "The device will move the pointer and type on this computer until you end it in the top bar or lock the screen.",
                "Пристрій зможе рухати вказівник і друкувати на цьому комп'ютері, доки ви не завершите це у верхній панелі або не заблокуєте екран."
            ),
        ])
        .args(["--grant", &tr!("Разрешить", "Allow", "Дозволити")])
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null());
    c.env("WAYLAND_DISPLAY", wayland).env_remove("DISPLAY");
    let mut child = match c.spawn() {
        Ok(c) => c,
        Err(err) => {
            warn!("link input: favor-ask: {err}");
            return false;
        }
    };
    let end = Instant::now() + QUESTION;
    loop {
        match child.try_wait() {
            Ok(Some(s)) => return s.success(),
            Ok(None) if Instant::now() < end => std::thread::sleep(Duration::from_millis(100)),
            _ => {
                let _ = child.kill();
                let _ = child.wait();
                return false;
            }
        }
    }
}

impl<BackendData: Backend + 'static> FavorState<BackendData> {
    /// `line` is what follows `link-input<TAB>`: the name of the device, the socket, `allowed`.
    /// `pid` is the program that asks.
    pub fn start_link_input(&mut self, line: &str, uid: u32, pid: i32) {
        let Some((device, path)) = line.split_once('\t') else { return };
        let (path, allowed) = path.split_once('\t').map_or((path, false), |(p, word)| (p, word == "allowed"));
        // Only the service itself may do without the question, not any program of the person.
        let allowed = allowed && is_service(pid);
        let Some(path) = socket_path(path, uid) else {
            warn!("link input: not a socket of the link service");
            return;
        };
        let device: String = device.chars().filter(|c| !c.is_control()).take(64).collect();
        let refuse = if self.is_session_locked() {
            Some("locked\n")
        } else if self.remote.link.is_some() || self.is_remote_help_active() {
            Some("busy\n")
        } else {
            None
        };
        if let Some(word) = refuse {
            std::thread::spawn(move || {
                if let Some(mut s) = connect(&path, uid) {
                    let _ = s.write_all(word.as_bytes());
                }
            });
            return;
        }
        // Not without end: a phone that is faster than the screen waits.
        let (tx, rx) = sync_channel::<Msg>(256);
        let added = self.handle.insert_source(rx, |m, _, state| match m {
            Event::Msg(Msg::Answer(yes, line)) => state.link_input_answer(yes, line),
            Event::Msg(Msg::Event(e)) => state.link_input_event(e),
            Event::Msg(Msg::Over) | Event::Closed => state.end_link_input(),
        });
        if let Err(err) = added {
            warn!("link input: {err}");
            return;
        }
        self.remote.link = Some(LinkInput { device: device.clone(), line: None, keys: Vec::new(), buttons: Vec::new() });
        let wayland = self.socket_name.clone();
        std::thread::spawn(move || {
            let Some(line) = connect(&path, uid) else {
                let _ = tx.send(Msg::Over);
                return;
            };
            let yes = allowed || ask(&device, &wayland);
            let Ok(mut events) = line.try_clone() else {
                let _ = tx.send(Msg::Over);
                return;
            };
            if tx.send(Msg::Answer(yes, line)).is_err() || !yes {
                return;
            }
            let mut buf = [0u8; 256];
            loop {
                let mut len = [0u8; 1];
                if events.read_exact(&mut len).is_err() || events.read_exact(&mut buf[..len[0] as usize]).is_err() {
                    break;
                }
                if let Ok(e) = Ev::decode(&buf[..len[0] as usize]) {
                    if tx.send(Msg::Event(e)).is_err() {
                        return;
                    }
                }
            }
            let _ = tx.send(Msg::Over);
        });
    }

    fn link_input_answer(&mut self, yes: bool, mut line: UnixStream) {
        let locked = self.is_session_locked();
        let word: &[u8] = if locked { b"locked\n" } else if yes { b"ok\n" } else { b"declined\n" };
        let sent = line.write_all(word).is_ok();
        let Some(link) = self.remote.link.as_mut().filter(|_| yes && !locked && sent) else {
            let _ = line.shutdown(std::net::Shutdown::Both);
            self.remote.link = None;
            return;
        };
        link.line = Some(line);
        let device = link.device.clone();
        info!("link input: started");
        self.sync_remote_help_ui(&device);
    }

    /// Lets go of everything and tells the device.
    pub fn end_link_input(&mut self) {
        // While the question is asked, its answer ends it.
        if self.remote.link.as_ref().is_none_or(|l| l.line.is_none()) {
            return;
        }
        self.link_input_release();
        if let Some(line) = self.remote.link.take().and_then(|l| l.line) {
            let _ = line.shutdown(std::net::Shutdown::Both);
            info!("link input: ended");
            if !self.is_remote_help_active() {
                self.sync_remote_help_ui("");
            }
        }
    }

    fn link_input_release(&mut self) {
        let Some(l) = self.remote.link.as_mut() else { return };
        let (keys, buttons) = (std::mem::take(&mut l.keys), std::mem::take(&mut l.buttons));
        for code in keys {
            self.inject_remote(RemoteInputEvent::Key { code, pressed: false });
        }
        for button in buttons {
            self.inject_remote(RemoteInputEvent::PointerButton { button, pressed: false });
        }
    }

    fn link_input_event(&mut self, e: Ev) {
        if self.remote.link.as_ref().is_none_or(|l| l.line.is_none()) {
            return;
        }
        if self.is_session_locked() {
            return self.end_link_input();
        }
        match e {
            Ev::PointerMoveRel { dx, dy } => {
                let at = self.pointer.current_location();
                self.inject_pointer_at((at.x + f64::from(dx), at.y + f64::from(dy)).into());
            }
            Ev::PointerMoveAbs { x, y, w, h } if w > 0 && h > 0 => {
                let Some(g) = self.primary_output().and_then(|o| self.space.output_geometry(&o)) else { return };
                let part = |v: u16, of: u16| f64::from(v.min(of)) / f64::from(of);
                let at = (
                    f64::from(g.loc.x) + part(x, w) * f64::from(g.size.w - 1),
                    f64::from(g.loc.y) + part(y, h) * f64::from(g.size.h - 1),
                );
                self.inject_pointer_at(at.into());
            }
            // Left to "forward"; anything else is no button of a mouse.
            Ev::PointerButton { button, pressed } if (272..=279).contains(&button) => {
                let button = u32::from(button);
                if self.link_input_held(button, pressed, false) {
                    self.inject_remote(RemoteInputEvent::PointerButton { button, pressed });
                }
            }
            Ev::PointerScroll { dx, dy } => self.inject_scroll(f64::from(dx), f64::from(dy)),
            Ev::Key { code, pressed, is_keysym } => {
                let key = if is_keysym { key_of_keysym(code) } else { Some(code).filter(|c| (1..=247).contains(c)) };
                if let Some(code) = key {
                    if self.link_input_held(code, pressed, true) {
                        self.inject_remote(RemoteInputEvent::Key { code, pressed });
                    }
                } else if let Some(c) = char_of_keysym(code).filter(|_| is_keysym && pressed) {
                    let shortcut = self.remote.link.as_ref().is_some_and(|l| l.keys.iter().any(|k| MODIFIERS.contains(k) && !matches!(k, 42 | 54)));
                    match shortcut.then(|| self.key_for_char(c.to_ascii_lowercase())).flatten() {
                        // Ctrl and a letter: the key itself, whatever its layout is.
                        Some((code, ..)) => {
                            self.inject_remote(RemoteInputEvent::Key { code, pressed: true });
                            self.inject_remote(RemoteInputEvent::Key { code, pressed: false });
                        }
                        None => self.type_text(&c.to_string()),
                    }
                }
            }
            Ev::ReleaseAll => self.link_input_release(),
            _ => {}
        }
    }

    /// Remembers what is held. `false`: it is already so.
    fn link_input_held(&mut self, code: u32, pressed: bool, key: bool) -> bool {
        let Some(l) = self.remote.link.as_mut() else { return false };
        let held = if key { &mut l.keys } else { &mut l.buttons };
        match (held.iter().position(|k| *k == code), pressed) {
            (None, true) if held.len() < 16 => held.push(code),
            (Some(i), false) => {
                held.remove(i);
            }
            _ => return false,
        }
        true
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn keysyms() {
        assert_eq!(key_of_keysym(0xff0d), Some(28));
        assert_eq!((key_of_keysym(0xffbe), key_of_keysym(0xffc7), key_of_keysym(0xffc8)), (Some(59), Some(68), Some(87)));
        assert_eq!(key_of_keysym(0x61), None);
        assert_eq!((char_of_keysym(0x61), char_of_keysym(0x0100_0436)), (Some('a'), Some('ж')));
        assert_eq!((char_of_keysym(0xff0d), char_of_keysym(0x0100_d800), char_of_keysym(7)), (None, None, None));
    }

    #[test]
    fn only_the_socket_of_the_person() {
        assert!(socket_path("/run/user/1000/favor-link-input-ab.sock", 1000).is_some());
        for bad in [
            "/run/user/1001/favor-link-input-ab.sock",
            "/run/user/1000/../0/favor-link-input-ab.sock",
            "/run/user/1000/bus",
            "/tmp/favor-link-input-ab.sock",
        ] {
            assert!(socket_path(bad, 1000).is_none(), "{bad}");
        }
    }
}
