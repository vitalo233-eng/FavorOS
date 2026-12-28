//! Sound of a call where the voice goes past the mixer of the system, between the modem and the
//! sound processor. The board says which controls lead it to the ear, to the loudspeaker, and shut
//! the microphone (`/usr/share/favoros/call-sound`); without that file there is nothing to steer.

use std::fs::File;
use std::process::{Child, Command, Stdio};
use std::sync::mpsc::{channel, Sender};
use std::sync::OnceLock;

use tracing::{info, warn};

const PLAN: &str = "/usr/share/favoros/call-sound";

#[derive(Debug, Default, PartialEq)]
struct Plan {
    card: String,
    sink: String,
    source: String,
    /// What for, control, value.
    set: Vec<(String, String, String)>,
}

fn read(text: &str) -> Option<Plan> {
    let mut plan = Plan::default();
    for line in text.lines().map(str::trim).filter(|l| !l.is_empty() && !l.starts_with('#')) {
        let (key, rest) = line.split_once(char::is_whitespace)?;
        let rest = rest.trim();
        match key {
            "card" => plan.card = rest.into(),
            "sink" => plan.sink = rest.into(),
            "source" => plan.source = rest.into(),
            _ => {
                let (control, value) = rest.rsplit_once('=')?;
                plan.set.push((key.into(), control.trim().into(), value.trim().into()));
            }
        }
    }
    (!plan.card.is_empty() && plan.set.iter().any(|s| s.0 == "earpiece")).then_some(plan)
}

impl Plan {
    fn has(&self, what: &str) -> bool {
        self.set.iter().any(|s| s.0 == what)
    }

    fn apply(&self, what: &str) {
        for (_, control, value) in self.set.iter().filter(|s| s.0 == what) {
            self.put(control, value);
        }
    }

    fn put(&self, control: &str, value: &str) {
        let done = Command::new("amixer")
            .args(["-q", "-D", &self.card, "cset", &format!("iface=MIXER,name='{control}'"), value])
            .stdin(Stdio::null())
            .status();
        if !done.is_ok_and(|s| s.success()) {
            warn!("Sound of the call: {control} = {value} failed");
        }
    }

    /// The highest step of the voice's own volume.
    fn steps(&self) -> Option<u8> {
        self.set.iter().find(|s| s.0 == "volume")?.2.parse().ok().filter(|n| *n > 0)
    }

    fn set_volume(&self, step: u8) {
        if let Some((_, control, _)) = self.set.iter().find(|s| s.0 == "volume") {
            self.put(control, &step.to_string());
        }
    }

    /// Silence to the speaker and the microphone to nowhere: the voice needs both running.
    fn streams(&self) -> Vec<Child> {
        let cat = |way: &str, target: &str| {
            let mut c = Command::new("pw-cat");
            c.args([way, "--raw", "--media-role", "Communication", "--target", target, "-"]).stderr(Stdio::null());
            c
        };
        let mut out = cat("--playback", &self.sink);
        let mut mic = cat("--record", &self.source);
        out.stdout(Stdio::null());
        if let Ok(zero) = File::open("/dev/zero") {
            out.stdin(zero);
        }
        mic.stdin(Stdio::null()).stdout(Stdio::null());
        [out, mic]
            .into_iter()
            .filter_map(|mut c| c.spawn().map_err(|err| warn!("Sound of the call: {err}")).ok())
            .collect()
    }
}

fn plan() -> Option<&'static Plan> {
    static PLANNED: OnceLock<Option<Plan>> = OnceLock::new();
    PLANNED.get_or_init(|| read(&std::fs::read_to_string(PLAN).ok()?)).as_ref()
}

pub(crate) fn can_mute() -> bool {
    plan().is_some_and(|p| p.has("mute"))
}

pub(crate) fn has_speaker() -> bool {
    plan().is_some_and(|p| p.has("speaker"))
}

#[derive(Debug, Clone, Copy, PartialEq, Default)]
pub(crate) struct Way {
    pub on: bool,
    pub speaker: bool,
    pub muted: bool,
    /// Step of the volume; `CallSound` fills it in.
    pub volume: u8,
}

/// The loudspeaker starts at its loudest, the earpiece a little lower.
fn first_volume(steps: u8, speaker: bool) -> u8 {
    if speaker { steps } else { steps - steps / 5 }
}

/// The lowest step can still be heard: it is not nothing.
fn percent(step: u8, steps: u8) -> f32 {
    f32::from(step + 1) * 100.0 / f32::from(steps + 1)
}

/// Follows the calls on a thread of its own: the controls take their time.
#[derive(Debug, Default)]
pub(crate) struct CallSound {
    way: Way,
    tell: Option<Sender<Way>>,
    /// Volume chosen by the person: at the ear, from the loudspeaker.
    chosen: [Option<u8>; 2],
}

impl CallSound {
    /// The voice comes from the earpiece.
    pub(crate) fn by_ear(&self) -> bool {
        self.way.on && !self.way.speaker
    }

    /// The volume keys during a call: the voice's own volume, in percent. `None`: not ours.
    pub(crate) fn step_volume(&mut self, up: bool) -> Option<f32> {
        let steps = plan()?.steps().filter(|_| self.way.on)?;
        let now = self.way.volume;
        let next = if up { now.saturating_add(1).min(steps) } else { now.saturating_sub(1) };
        self.chosen[usize::from(self.way.speaker)] = Some(next);
        self.go(self.way);
        Some(percent(next, steps))
    }

    pub(crate) fn go(&mut self, way: Way) {
        let Some(plan) = plan() else { return };
        let mut way = if way.on { way } else { Way::default() };
        if let Some(steps) = plan.steps().filter(|_| way.on) {
            way.volume = self.chosen[usize::from(way.speaker)].unwrap_or(first_volume(steps, way.speaker));
        }
        if way == self.way {
            return;
        }
        self.way = way;
        if self.tell.is_none() {
            let (tell, hear) = channel::<Way>();
            let thread = std::thread::Builder::new().name("favor-voice".into()).spawn(move || {
                let mut was = Way::default();
                let mut streams: Vec<Child> = Vec::new();
                while let Ok(mut now) = hear.recv() {
                    // Only the last wish counts.
                    while let Ok(newer) = hear.try_recv() {
                        now = newer;
                    }
                    if now.on && !was.on {
                        streams = plan.streams();
                    }
                    if now.on && (!was.on || now.volume != was.volume) {
                        plan.set_volume(now.volume);
                    }
                    if now.on && (!was.on || now.speaker != was.speaker) {
                        plan.apply(if now.speaker { "speaker" } else { "earpiece" });
                    }
                    if now.on && now.muted != was.muted {
                        plan.apply(if now.muted { "mute" } else { "unmute" });
                    }
                    if was.on && !now.on {
                        plan.apply("off");
                        for mut s in streams.drain(..) {
                            let _ = s.kill();
                            let _ = s.wait();
                        }
                    }
                    if was.on != now.on {
                        info!("Sound of the call: {}", if now.on { "on" } else { "off" });
                    }
                    was = now;
                }
            });
            if let Err(err) = thread {
                return warn!("Sound of the call: {err}");
            }
            self.tell = Some(tell);
        }
        if let Some(tell) = &self.tell {
            let _ = tell.send(way);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_plans_of_the_boards_are_understood() {
        let boards = concat!(env!("CARGO_MANIFEST_DIR"), "/../../os-builder/arm64/devices");
        let mut seen = 0;
        for board in std::fs::read_dir(boards).unwrap().flatten() {
            let Ok(text) = std::fs::read_to_string(board.path().join("call-sound")) else { continue };
            let plan = read(&text).unwrap();
            for what in ["earpiece", "speaker", "off", "mute", "unmute"] {
                assert!(plan.has(what), "{what}");
            }
            assert!(plan.steps().is_some_and(|n| n > 4));
            assert!(!plan.sink.is_empty() && !plan.source.is_empty());
            seen += 1;
        }
        assert!(seen > 0);
        assert_eq!(read("card hw:0\nearpiece Some Volume = 1").unwrap().set[0].1, "Some Volume");
        assert_eq!(read("sink a"), None);
    }

    #[test]
    fn a_call_starts_loud_enough_and_never_falls_silent() {
        assert_eq!((first_volume(10, false), first_volume(10, true)), (8, 10));
        assert!(first_volume(1, false) >= 1);
        assert!(percent(0, 10) > 5.0);
        assert_eq!(percent(10, 10), 100.0);
    }
}
