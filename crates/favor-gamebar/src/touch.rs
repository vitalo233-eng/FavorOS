//! Keys as fingers, for Android games made only for touch screens. The bar shows this over
//! windows of Android programs alone: other games know keys and gamepads themselves.

use std::process::{Command, Stdio};
use std::sync::mpsc::{self, Receiver, Sender};
use std::sync::Arc;

use favor_config::touch::{usable, Control, Kind, Layout, PadStick, Preset};

/// Programs of Android have this before their package in the name of their windows.
const PREFIX: &str = "favordroid-";

/// The window of Android the bar was opened over.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Target {
    pub package: String,
    pub name: String,
    /// x, y, width, height on the desktop.
    pub place: (i32, i32, i32, i32),
}

/// The shell's record of windows, word by word: `key`, `value` (quotes taken off), and
/// whether the window ends here.
fn words(answer: &str) -> Vec<(String, String, bool)> {
    let mut out = Vec::new();
    let mut chars = answer.chars();
    let (mut key, mut value, mut in_value, mut quoted) = (String::new(), String::new(), false, false);
    loop {
        let c = chars.next();
        match c {
            Some('\\') if quoted => value.extend(chars.next()),
            Some('"') if in_value => quoted = !quoted,
            Some(c) if quoted => value.push(c),
            Some('=') if !in_value => in_value = true,
            None | Some(' ' | ';' | '\n') => {
                if in_value {
                    out.push((std::mem::take(&mut key), std::mem::take(&mut value), c == Some(';')));
                }
                key.clear();
                in_value = false;
            }
            Some(c) if in_value => value.push(c),
            Some(c) => key.push(c),
        }
        if c.is_none() {
            return out;
        }
    }
}

/// The Android window in front, out of what the shell says about windows.
pub fn front_android(answer: &str) -> Option<Target> {
    let words = words(answer);
    let window = words.split_inclusive(|(_, _, last)| *last).find(|w| w.iter().any(|(k, v, _)| k == "active" && v == "true"))?;
    let field = |key: &str| window.iter().find(|(k, _, _)| k == key).map(|(_, v, _)| v.clone());
    let package = field("app_id")?.strip_prefix(PREFIX)?.to_string();
    let place = field("client")?;
    let mut n = place.split([',', 'x']).map(|v| v.parse::<i32>().ok());
    let place = (n.next()??, n.next()??, n.next()??, n.next()??);
    let name = field("title").filter(|t| !t.is_empty()).unwrap_or_else(|| package.clone());
    (place.2 > 0 && place.3 > 0).then_some(Target { package, name, place })
}

pub fn ask_front() -> Option<Target> {
    front_android(&favor_config::open_request::front_android()?)
}

enum Job {
    Load(String),
    Save(String, Layout),
}

/// Talks to `favor-droid` aside, so that the bar never waits for it.
pub struct Keeper {
    jobs: Sender<Job>,
    pub loaded: Receiver<(String, Result<Layout, String>)>,
}

fn droid(args: &[&str]) -> Result<String, String> {
    let out = Command::new("favor-droid").args(args).stdin(Stdio::null()).output().map_err(|e| e.to_string())?;
    if out.status.success() {
        Ok(String::from_utf8_lossy(&out.stdout).into_owned())
    } else {
        Err(String::from_utf8_lossy(&out.stderr).trim().to_string())
    }
}

impl Keeper {
    pub fn new(wake: Arc<dyn Fn() + Send + Sync>) -> Self {
        let (jobs, rx) = mpsc::channel::<Job>();
        let (tx, loaded) = mpsc::channel();
        std::thread::spawn(move || {
            let mut next = None;
            while let Some(job) = next.take().or_else(|| rx.recv().ok()) {
                let (package, answer) = match job {
                    Job::Load(p) => {
                        let l = droid(&["touch", "get", &p]).and_then(|t| serde_json::from_str(&t).map_err(|e| e.to_string()));
                        (p, Some(l))
                    }
                    Job::Save(p, l) => {
                        // Only the last of several changes in a row counts.
                        next = rx.try_recv().ok();
                        if matches!(&next, Some(Job::Save(q, _)) if *q == p) {
                            continue;
                        }
                        let json = serde_json::to_string(&l).unwrap_or_default();
                        let r = droid(&["touch", "set", &p, &json]);
                        (p, r.err().map(Err))
                    }
                };
                if let Some(a) = answer {
                    if tx.send((package, a)).is_err() {
                        return;
                    }
                    wake();
                }
            }
        });
        Self { jobs, loaded }
    }

    pub fn load(&self, package: &str) {
        let _ = self.jobs.send(Job::Load(package.into()));
    }

    pub fn save(&self, package: &str, layout: &Layout) {
        let _ = self.jobs.send(Job::Save(package.into(), layout.clone()));
    }
}

/// What the next key pressed is for.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Slot {
    /// One more key of the selected control.
    Key,
    /// A direction of the selected stick: up, down, left, right.
    Way(usize),
    Mouse,
    Pause,
}

/// The layout of the game under the bar, while it is being changed.
#[derive(Default)]
pub struct Editor {
    pub target: Option<Target>,
    pub layout: Layout,
    pub selected: Option<usize>,
    pub waits_for: Option<Slot>,
    pub ready: bool,
}

impl Editor {
    pub fn control(&mut self) -> Option<&mut Control> {
        self.selected.and_then(|i| self.layout.controls.get_mut(i))
    }

    pub fn preset(&mut self, p: Preset) {
        self.layout.controls = p.controls();
        self.layout.enabled = true;
        self.selected = None;
    }

    /// A new control in the middle, a little aside of one already there.
    pub fn add(&mut self, kind: Kind) {
        let (mut x, y) = (0.5, 0.45);
        while x < 0.9 && self.layout.controls.iter().any(|c| (c.x - x).abs() < 0.03 && (c.y - y).abs() < 0.03) {
            x += 0.06;
        }
        self.layout.controls.push(Control::new(kind, x, y));
        self.layout.enabled = true;
        self.selected = Some(self.layout.controls.len() - 1);
        self.waits_for = matches!(kind, Kind::Tap | Kind::Turbo | Kind::Swipe).then_some(Slot::Key);
    }

    pub fn remove(&mut self) {
        if let Some(i) = self.selected.take().filter(|i| *i < self.layout.controls.len()) {
            self.layout.controls.remove(i);
        }
    }

    /// The key pressed. False when it cannot be used and another is waited for.
    pub fn chosen(&mut self, code: u16) -> bool {
        if code == 1 {
            self.waits_for = None;
            return true;
        }
        let Some(slot) = self.waits_for else { return true };
        if !usable(code) {
            return false;
        }
        match slot {
            Slot::Key => {
                if let Some(c) = self.control() {
                    if !c.keys.contains(&code) {
                        c.keys.push(code);
                    }
                }
            }
            Slot::Way(i) => {
                if let Some(c) = self.control() {
                    c.keys.resize(4, 0);
                    c.keys[i] = code;
                }
            }
            Slot::Mouse => self.layout.mouse_key = code,
            Slot::Pause => self.layout.pause_key = code,
        }
        self.waits_for = None;
        true
    }

    pub fn set_pad(&mut self, i: i32) {
        if let Some(c) = self.control() {
            c.pad = [PadStick::None, PadStick::Left, PadStick::Right][i.clamp(0, 2) as usize];
        }
    }

    /// How fast the mouse turns the view.
    pub fn speed(&self) -> Option<f32> {
        self.layout.controls.iter().find(|c| c.kind == Kind::Look).map(|c| c.speed)
    }

    pub fn set_speed(&mut self, v: f32) {
        self.layout.controls.iter_mut().filter(|c| c.kind == Kind::Look).for_each(|c| c.speed = v);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_android_in_front_counts() {
        let pc = r#"id=3 pid=1 app_id="firefox" title="a; id=9 active=true \"x\"" workspace=1 active=false minimized=false snap=none client=0,34,800x566 geo=0,0,800x600"#;
        let game = r#"id=7 pid=2 app_id="favordroid-org.game" title="Игра" workspace=1 active=true minimized=false snap=none client=100,84,1280x720 geo=100,50,1280x754"#;
        let t = front_android(&format!("ok {pc}; {game}\n")).unwrap();
        assert_eq!((t.package.as_str(), t.name.as_str(), t.place), ("org.game", "Игра", (100, 84, 1280, 720)));
        assert_eq!(front_android(&format!("ok {pc}")), None);
        let front = pc.replace("active=false", "active=true");
        assert_eq!(front_android(&format!("ok {}; {front}", game.replace("active=true", "active=false"))), None);
        assert_eq!(front_android("ok"), None);
    }

    #[test]
    fn keys_go_where_they_were_asked_for() {
        let mut e = Editor::default();
        e.add(Kind::Tap);
        assert_eq!(e.waits_for, Some(Slot::Key));
        assert!(!e.chosen(125));
        assert!(e.chosen(17));
        assert_eq!(e.layout.controls[0].keys, [17]);
        e.add(Kind::Stick);
        assert_eq!((e.selected, e.waits_for), (Some(1), None));
        assert!(e.layout.controls[1].x > 0.5, "not on top of the first");
        e.waits_for = Some(Slot::Way(3));
        e.chosen(106);
        assert_eq!(e.layout.controls[1].keys, [17, 31, 30, 106]);
        e.waits_for = Some(Slot::Mouse);
        e.chosen(1);
        assert_eq!((e.waits_for, e.layout.mouse_key), (None, 41));
        e.remove();
        assert_eq!((e.layout.controls.len(), e.selected), (1, None));
    }
}
