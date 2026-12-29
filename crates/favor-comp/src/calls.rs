//! Calls of the mobile network on the screen: what `favor-celld` tells becomes the screen of a
//! call, its ring, and notices about calls and messages that came.

use std::collections::HashMap;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;
use std::time::Duration;

use favor_cell::contacts::{self, Book};
use favor_cell::{look, Ask, Call, Network, News, Sim, Stage};
use favor_config::i18n::pick_in;
use favor_shell::control::MobileStatus;
use favor_shell::call::{CallAction, CallStage, CallView};
use smithay::reexports::calloop::{
    channel,
    timer::{TimeoutAction, Timer},
    RegistrationToken,
};
use tracing::{info, warn};

use crate::anim::{Easing, Tween};
use crate::auto_light::{lux_in, Watcher};
use crate::builtin_shell::LocalUpdateNotice;
use crate::call_sound::{self, CallSound, Way};
use crate::state::{Backend, FavorState};

const COMES: Duration = Duration::from_millis(280);
/// How long a call that ended stays on the screen.
const STAYS: Duration = Duration::from_millis(1600);
const RING: &str = "phone-incoming-call";

/// What the thread that follows the service found out.
#[derive(Debug)]
pub(crate) enum Told {
    /// Calls, and the names of the numbers in them.
    Calls(Vec<Call>, HashMap<String, String>),
    Missed { number: String, name: Option<String>, at: i64 },
    Message { number: String, name: Option<String>, text: String, at: i64 },
    State(favor_cell::State),
    /// The service is gone, and with it whatever went on.
    Gone,
}

/// Below this a sensor by the earpiece is covered, lux; above the other the ear has gone.
const COVERED: f32 = 3.0;
const OPEN: f32 = 12.0;

#[derive(Debug, Clone, Copy, PartialEq)]
enum Felt {
    Light(f32),
    Upright(bool),
    Near(bool),
}

/// Whether the phone is at the ear: by the sensor for that, without one by the light that goes
/// while the phone stands upright.
#[derive(Debug, Default)]
struct Ear {
    sensor: Option<bool>,
    upright: bool,
    covered: bool,
    near: bool,
}

impl Ear {
    fn feel(&mut self, felt: Felt) -> bool {
        match felt {
            Felt::Light(lux) => self.covered = lux < if self.covered { OPEN } else { COVERED },
            Felt::Upright(yes) => self.upright = yes,
            Felt::Near(yes) => self.sensor = Some(yes),
        }
        let near = self.sensor.unwrap_or(self.upright && self.covered);
        std::mem::replace(&mut self.near, near) != near
    }
}

/// A line of `monitor-sensor`.
fn felt_in(line: &str) -> Option<Felt> {
    if let Some(lux) = lux_in(line) {
        return Some(Felt::Light(lux));
    }
    if let Some((_, tilt)) = line.split_once("ilt changed: ").or_else(|| line.split_once("tilt: ")) {
        return Some(Felt::Upright(tilt.trim_start().starts_with("vertical")));
    }
    let (_, near) = line.split_once("Proximity value changed: ").or_else(|| line.split_once("proximity sensor (near: "))?;
    Some(Felt::Near(near.trim_start().starts_with('1')))
}

/// The sound of a call that comes in; ends when it is dropped.
#[derive(Debug)]
struct Ring(Arc<AtomicBool>);

impl Ring {
    fn start() -> Self {
        let on = Arc::new(AtomicBool::new(true));
        let still = on.clone();
        let thread = std::thread::Builder::new().name("favor-ring".into()).spawn(move || {
            let Some(file) = favor_config::sound::path_of(RING) else { return };
            while still.load(Ordering::Relaxed) {
                let Some(mut player) = favor_config::sound::play_file_tracked(&file) else { return };
                let began = std::time::Instant::now();
                while matches!(player.try_wait(), Ok(None)) {
                    if !still.load(Ordering::Relaxed) {
                        let _ = player.kill();
                    }
                    std::thread::sleep(Duration::from_millis(40));
                }
                // A player that cannot play ends at once.
                if began.elapsed() < Duration::from_millis(500) {
                    std::thread::sleep(Duration::from_secs(2));
                }
            }
        });
        if let Err(err) = thread {
            warn!("Ring: {err}");
        }
        Self(on)
    }
}

impl Drop for Ring {
    fn drop(&mut self) {
        self.0.store(false, Ordering::Relaxed);
    }
}

#[derive(Debug, Default)]
pub struct Calls {
    now: Vec<Call>,
    names: HashMap<String, String>,
    /// The call that just ended, still on the screen.
    ended: Option<Call>,
    ring: Option<Ring>,
    /// The person wants no more of this ring.
    silenced: bool,
    small: bool,
    tick: Option<RegistrationToken>,
    ticks: u32,
    leave: Option<RegistrationToken>,
    settings: Option<favor_cell::Settings>,
    muted: bool,
    speaker: bool,
    sound: CallSound,
    ear: Ear,
    ear_watch: Option<Watcher>,
}

impl Calls {
    /// The one on the screen, and the one that knocks meanwhile.
    fn shown(&self) -> (Option<&Call>, Option<&Call>) {
        let rank = |c: &Call| match c.stage {
            Stage::Talking => 0,
            Stage::Dialing | Stage::Ringing => 1,
            Stage::Incoming => 2,
            Stage::Held => 3,
            Stage::Waiting => 4,
            Stage::Over => 5,
        };
        let main = self.now.iter().min_by_key(|c| rank(c));
        let knocks = self.now.iter().find(|c| matches!(c.stage, Stage::Waiting | Stage::Incoming) && main.is_some_and(|m| m.id != c.id));
        (main, knocks)
    }

    pub(crate) fn going(&self) -> bool {
        !self.now.is_empty()
    }

    fn comes_in(&self) -> bool {
        matches!(self.shown(), (Some(c), _) if c.stage == Stage::Incoming)
    }

    pub(crate) fn rings(&self) -> bool {
        self.comes_in() && !self.silenced
    }

    /// Somebody can be heard: talks, or the other end rings.
    fn heard(&self) -> bool {
        self.now.iter().any(|c| matches!(c.stage, Stage::Talking | Stage::Dialing | Stage::Ringing | Stage::Held))
    }

    fn lead_sound(&mut self) {
        let way = Way { on: self.heard(), speaker: self.speaker, muted: self.muted, volume: 0 };
        self.sound.go(way);
    }

    pub(crate) fn step_volume(&mut self, up: bool) -> Option<f32> {
        self.sound.step_volume(up)
    }

    /// The phone is held to the ear: the screen is dark and takes no touches.
    pub(crate) fn at_ear(&self) -> bool {
        self.ear.near
    }

    pub(crate) fn lights_up(&self) -> bool {
        self.comes_in()
    }
}

fn name_of(names: &HashMap<String, String>, number: &str, lang: &str) -> (String, bool) {
    match names.get(number) {
        Some(n) => (n.clone(), true),
        None if number.is_empty() => (pick_in(lang, "Скрытый номер", "Hidden number", "Прихований номер").to_string(), false),
        None => (look::number(number), false),
    }
}

fn view(calls: &Calls, lang: &str, now: i64) -> Option<CallView> {
    let (main, knocks) = calls.shown();
    let main = main.or(calls.ended.as_ref())?;
    let (name, known) = name_of(&calls.names, &main.number, lang);
    let secs = main.since.map_or(0, |s| (now - s).max(0));
    Some(CallView {
        stage: Some(match main.stage {
            Stage::Dialing => CallStage::Dialing,
            Stage::Ringing => CallStage::Ringing,
            Stage::Incoming | Stage::Waiting => CallStage::Incoming,
            Stage::Talking => CallStage::Talking,
            Stage::Held => CallStage::Held,
            Stage::Over => CallStage::Over,
        }),
        letters: if known { look::letters(&name) } else { String::new() },
        tone: look::TONES[look::tone(&name) as usize % 8],
        line: if known { look::number(&main.number) } else { String::new() },
        name,
        time: if secs >= 3600 { format!("{}:{:02}:{:02}", secs / 3600, secs / 60 % 60, secs % 60) } else { format!("{}:{:02}", secs / 60, secs % 60) },
        waiting: knocks.map(|c| name_of(&calls.names, &c.number, lang).0).unwrap_or_default(),
        muted: calls.muted,
        speaker: calls.speaker,
        has_speaker: call_sound::has_speaker(),
        can_mute: call_sound::can_mute(),
        ..CallView::default()
    })
}

fn mobile(s: &favor_cell::State) -> Option<MobileStatus> {
    s.present.then(|| MobileStatus {
        state: match (s.sim, s.network) {
            // Not known yet: nothing to complain about.
            (Sim::Unknown | Sim::Ready, _) if !s.settings.radio => 2,
            (Sim::Unknown | Sim::Ready, Network::Home | Network::Roaming) => 4,
            (Sim::Unknown | Sim::Ready, _) => 3,
            _ => 1,
        },
        data: s.settings.internet,
        online: s.online,
        bars: s.bars,
        generation: s.generation.label(),
        operator: s.operator.clone(),
        roaming: s.network == Network::Roaming,
    })
}

fn unix_now() -> i64 {
    std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map_or(0, |d| d.as_secs() as i64)
}

fn follow(tell: &channel::Sender<Told>) {
    let mut pause = Duration::from_secs(2);
    loop {
        if let Ok(mut f) = favor_cell::follow() {
            pause = Duration::from_secs(2);
            while let Some(news) = f.next() {
                let book = || Book::load(&contacts::file(&favor_config::user_home()));
                let told = match news {
                    News::Calls(calls) => {
                        let book = book();
                        let names = calls.iter().filter_map(|c| Some((c.number.clone(), book.of(&c.number)?.name.clone()))).collect();
                        Told::Calls(calls, names)
                    }
                    News::Missed(c) => Told::Missed { name: book().of(&c.number).map(|w| w.name.clone()), at: c.at, number: c.number },
                    News::Message(m) => Told::Message { name: book().of(&m.number).map(|w| w.name.clone()), at: m.at, number: m.number, text: m.text },
                    News::State(s) => Told::State(s),
                    News::Changed => continue,
                };
                if tell.send(told).is_err() {
                    return;
                }
            }
            if tell.send(Told::Gone).is_err() {
                return;
            }
        }
        std::thread::sleep(pause);
        pause = (pause * 2).min(Duration::from_secs(60));
    }
}

fn do_it(what: Ask) {
    let thread = std::thread::Builder::new().name("favor-call".into()).spawn(move || {
        if let Err(err) = favor_cell::ask(&what) {
            warn!("Call: {err:?}");
        }
    });
    if let Err(err) = thread {
        warn!("Call: {err}");
    }
}

impl<BackendData: Backend + 'static> FavorState<BackendData> {
    pub(crate) fn follow_calls(&mut self) {
        let (tell, hear) = channel::channel();
        let source = self.handle.insert_source(hear, |evt, _, state| {
            if let channel::Event::Msg(told) = evt {
                state.call_news(told);
            }
        });
        if let Err(err) = source {
            return warn!("Calls: {err}");
        }
        if let Err(err) = std::thread::Builder::new().name("favor-calls".into()).spawn(move || follow(&tell)) {
            warn!("Calls: {err}");
        }
    }

    fn call_news(&mut self, told: Told) {
        match told {
            Told::Calls(calls, names) => {
                let (over, now): (Vec<Call>, Vec<Call>) = calls.into_iter().partition(|c| c.stage == Stage::Over);
                self.calls.names.extend(names);
                let new = now.iter().any(|c| !self.calls.now.iter().any(|o| o.id == c.id));
                if new {
                    (self.calls.silenced, self.calls.small) = (false, false);
                    if self.calls.now.is_empty() {
                        (self.calls.muted, self.calls.speaker) = (false, false);
                    }
                }
                self.calls.ended = over.into_iter().next();
                self.calls.now = now;
                self.calls_changed(new);
            }
            Told::State(s) => {
                let m = mobile(&s);
                if self.builtin_shell.show_radio(|st| st.mobile = m) {
                    self.mark_dirty();
                }
                self.calls.settings = Some(s.settings);
            }
            Told::Gone => {
                self.builtin_shell.show_radio(|st| st.mobile = None);
                self.calls.settings = None;
                if self.calls.going() {
                    self.calls.now.clear();
                    self.calls_changed(false);
                }
            }
            Told::Missed { number, name, at } => self.missed_call(number, name, at),
            Told::Message { number, name, text, at } => self.message_came(number, name, text, at),
        }
    }

    pub fn missed_call(&mut self, number: String, name: Option<String>, at: i64) {
        let lang = self.wm.settings.locale.language.clone();
        let who = name.unwrap_or_else(|| name_of(&HashMap::new(), &number, &lang).0);
        let actions = if number.is_empty() { Vec::new() } else { vec![("call".to_string(), pick_in(&lang, "Перезвонить", "Call back", "Передзвонити").to_string())] };
        self.post_local_system_note(
            LocalUpdateNotice::MissedCall(number),
            pick_in(&lang, "Телефон", "Phone", "Телефон").to_string(),
            "favor-phone",
            pick_in(&lang, "Пропущенный звонок", "Missed call", "Пропущений дзвінок").to_string(),
            who,
            actions,
            1,
            8_000,
            at.max(0) as u64,
        );
    }

    pub fn message_came(&mut self, number: String, name: Option<String>, text: String, at: i64) {
        let lang = self.wm.settings.locale.language.clone();
        let who = name.unwrap_or_else(|| name_of(&HashMap::new(), &number, &lang).0);
        let text = if text.is_empty() { pick_in(&lang, "Сообщение без текста", "A message without text", "Повідомлення без тексту").to_string() } else { text };
        self.post_local_system_note(
            LocalUpdateNotice::Sms(number),
            pick_in(&lang, "Сообщения", "Messages", "Повідомлення").to_string(),
            "favor-messages",
            who,
            text,
            Vec::new(),
            1,
            8_000,
            at.max(0) as u64,
        );
    }

    /// Screen, ring and clock follow the calls there are.
    fn calls_changed(&mut self, new: bool) {
        if new {
            self.close_call_covers();
            self.notify_user_activity();
        }
        let dnd = self.builtin_shell.system_status().dnd;
        if self.calls.rings() && !dnd {
            if self.calls.ring.is_none() {
                self.calls.ring = Some(Ring::start());
                self.calls.ticks = 0;
                self.feel_ring();
            }
        } else {
            self.calls.ring = None;
        }
        self.calls.lead_sound();
        self.sync_ear();
        if self.calls.going() {
            if let Some(t) = self.calls.leave.take() {
                self.handle.remove(t);
            }
            self.builtin_shell.call_closing = false;
            self.call_ticks();
        } else {
            if let Some(t) = self.calls.tick.take() {
                self.handle.remove(t);
            }
            self.call_leaves();
        }
        self.show_call();
        self.sync_idle_inhibitors();
    }

    /// While the voice comes from the earpiece, the phone is watched for being at the ear.
    fn sync_ear(&mut self) {
        let on = self.calls.sound.by_ear() && std::path::Path::new("/usr/bin/monitor-sensor").is_file();
        if on == self.calls.ear_watch.is_some() {
            return;
        }
        if let Some(w) = self.calls.ear_watch.take() {
            w.stop(self);
            if std::mem::take(&mut self.calls.ear).near {
                self.notify_user_activity();
            }
            return;
        }
        let all = &["/usr/bin/monitor-sensor", "--accel", "--light", "--proximity"];
        self.calls.ear_watch = Watcher::start(self, all, felt_in, |state, felt| {
            if state.calls.ear_watch.is_none() || !state.calls.ear.feel(felt) {
                return;
            }
            if state.calls.at_ear() {
                state.screen_off_now();
            } else {
                state.notify_user_activity();
            }
        });
    }

    /// What lies over the desktop would lie over the call.
    fn close_call_covers(&mut self) {
        self.close_context_menu();
        self.close_control_center_force();
        self.close_calendar_popover();
        self.close_screenshot_ui(false);
        self.close_power_menu();
    }

    /// The way calls ring was changed while one does.
    pub(crate) fn ring_anew(&mut self) {
        if self.calls.ring.take().is_some() {
            self.calls.ring = Some(Ring::start());
        }
    }

    fn call_ticks(&mut self) {
        if self.calls.tick.is_some() {
            return;
        }
        let timer = self.handle.insert_source(Timer::from_duration(Duration::from_secs(1)), |_, _, state| {
            state.calls.ticks += 1;
            if state.calls.ring.is_some() && state.calls.ticks.is_multiple_of(2) {
                state.feel_ring();
            }
            state.show_call();
            TimeoutAction::ToDuration(Duration::from_secs(1))
        });
        match timer {
            Ok(t) => self.calls.tick = Some(t),
            Err(err) => warn!("Call: {err}"),
        }
    }

    fn call_leaves(&mut self) {
        if self.calls.leave.is_some() || !self.builtin_shell.call_wanted {
            return;
        }
        let stays = if self.calls.ended.is_some() { STAYS } else { Duration::ZERO };
        let timer = self.handle.insert_source(Timer::from_duration(stays), |_, _, state| {
            state.calls.leave = None;
            state.builtin_shell.call_closing = true;
            state.call_fades(0.0);
            // Without motion nothing else would take it away.
            if state.builtin_shell.call_anim.is_none() {
                state.call_gone();
            }
            state.schedule_pointer_focus_refresh();
            state.mark_dirty();
            TimeoutAction::Drop
        });
        match timer {
            Ok(t) => self.calls.leave = Some(t),
            Err(err) => warn!("Call: {err}"),
        }
    }

    fn call_gone(&mut self) {
        self.calls.ended = None;
        self.calls.names.clear();
        self.builtin_shell.drop_call();
        self.schedule_pointer_focus_refresh();
    }

    fn call_fades(&mut self, to: f64) {
        let now: Duration = self.clock.now().into();
        let from = self.builtin_shell.call_anim.map_or(1.0 - to, |t| t.value());
        self.builtin_shell.call_anim = self.wm.animations_enabled().then(|| Tween::new(now, COMES, from, to, Easing::EaseOutCubic));
    }

    /// The layer is made with the next picture, so this is asked again from there.
    pub(crate) fn show_call(&mut self) {
        let lang = self.wm.settings.locale.language.clone();
        let Some(v) = view(&self.calls, &lang, unix_now()) else { return };
        if !self.builtin_shell.call_wanted {
            info!("Call: on the screen");
            self.builtin_shell.call_wanted = true;
            self.call_fades(1.0);
        }
        let locked = self.is_session_locked();
        let begins = self.builtin_shell.call_anim.map_or(1.0, |t| t.value()) as f32;
        if let Some(layer) = self.builtin_shell.call.as_mut() {
            let first = !layer.is_open();
            layer.set_locked(locked);
            layer.set_mini(self.calls.small && v.stage != Some(CallStage::Incoming));
            layer.show(v);
            if first {
                layer.set_progress(begins);
                self.schedule_pointer_focus_refresh();
            }
        }
        self.mark_dirty();
    }

    /// One step of its fading; whether something moved.
    pub(crate) fn call_moves(&mut self, now: Duration) -> bool {
        if self.builtin_shell.call_wanted && self.builtin_shell.call.as_ref().is_some_and(|c| !c.is_open()) {
            self.show_call();
        }
        let Some(mut t) = self.builtin_shell.call_anim else { return false };
        let moved = t.advance(now);
        if let Some(layer) = self.builtin_shell.call.as_mut() {
            layer.set_progress(t.value() as f32);
        }
        self.builtin_shell.call_anim = (!t.is_finished()).then_some(t);
        if t.is_finished() && self.builtin_shell.call_closing {
            self.call_gone();
            return true;
        }
        moved
    }

    pub(crate) fn call_actions(&mut self) {
        let Some(actions) = self.builtin_shell.call.as_ref().map(|c| c.take_actions()) else { return };
        for a in actions {
            let (main, knocks) = self.calls.shown();
            let (main, knocks) = (main.map(|c| c.id), knocks.map(|c| c.id));
            let answered = matches!(a, CallAction::Answer | CallAction::HangUp);
            let what = match a {
                CallAction::Answer => main.map(|id| Ask::Answer { id }),
                CallAction::HangUp => main.map(|id| Ask::HangUp { id }),
                CallAction::TakeWaiting => knocks.map(|id| Ask::Answer { id }),
                CallAction::RefuseWaiting => knocks.map(|id| Ask::HangUp { id }),
                CallAction::Tone(tones) => main.map(|id| Ask::Tones { id, tones }),
                CallAction::Hide | CallAction::Show => {
                    self.calls.small = a == CallAction::Hide;
                    self.show_call();
                    self.schedule_pointer_focus_refresh();
                    None
                }
                CallAction::Mute | CallAction::Louder => {
                    if a == CallAction::Mute {
                        self.calls.muted = !self.calls.muted;
                    } else {
                        self.calls.speaker = !self.calls.speaker;
                    }
                    self.calls.lead_sound();
                    self.sync_ear();
                    self.show_call();
                    None
                }
            };
            if answered {
                self.silence_call();
            }
            if let Some(what) = what {
                do_it(what);
            }
        }
    }

    /// Tile «Mobile data»; without a working card the window that says what is wrong.
    pub(crate) fn toggle_mobile_data(&mut self) {
        let works = self.builtin_shell.system_status().mobile.as_ref().is_some_and(|m| m.state >= 2);
        let Some(mut set) = self.calls.settings.clone().filter(|_| works) else {
            self.close_control_center_force();
            return self.spawn_shell_command(&["favor-phone".to_string()]);
        };
        if set.radio {
            set.internet = !set.internet;
        } else {
            (set.radio, set.internet) = (true, true);
        }
        do_it(Ask::Set(set));
    }

    pub(crate) fn radio_follows_airplane(&mut self, airplane: bool) {
        if let Some(mut set) = self.calls.settings.clone().filter(|s| s.radio == airplane) {
            set.radio = !airplane;
            do_it(Ask::Set(set));
        }
    }

    /// Ends the ring, not the call; whether there was one.
    pub(crate) fn silence_call(&mut self) -> bool {
        let rang = self.calls.rings();
        if rang {
            self.calls.silenced = true;
            self.calls.ring = None;
        }
        rang
    }

    /// A key while a call has the screen (evdev code).
    pub(crate) fn call_key(&mut self, key: u16) {
        const ESC: u16 = 1;
        if !self.silence_call() && key == ESC && self.calls.going() && !self.calls.comes_in() {
            self.calls.small = true;
            self.show_call();
            self.schedule_pointer_focus_refresh();
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn call(id: u32, number: &str, stage: Stage) -> Call {
        Call { id, number: number.into(), outgoing: false, stage, since: (stage == Stage::Talking).then_some(100) }
    }

    #[test]
    fn the_talk_is_shown_and_who_knocks_beside_it() {
        let mut c = Calls { now: vec![call(1, "+380440000001", Stage::Incoming)], ..Calls::default() };
        assert!(c.rings() && c.lights_up() && c.going());
        let v = view(&c, "en", 0).unwrap();
        assert_eq!((v.stage, v.name.as_str(), v.letters.as_str(), v.waiting.as_str()), (Some(CallStage::Incoming), "+380 44 000 00 01", "", ""));
        c.names.insert("+380440000001".into(), "Ann Lee".into());
        c.now = vec![call(2, "", Stage::Waiting), call(1, "+380440000001", Stage::Talking)];
        let v = view(&c, "en", 165).unwrap();
        assert_eq!((v.stage, v.name.as_str(), v.letters.as_str(), v.time.as_str()), (Some(CallStage::Talking), "Ann Lee", "AL", "1:05"));
        assert_eq!((v.waiting.as_str(), v.line.as_str()), ("Hidden number", "+380 44 000 00 01"));
        assert!(!c.rings() && !c.lights_up());
        c.now.clear();
        assert!(view(&c, "en", 0).is_none());
        c.ended = Some(call(1, "+380440000001", Stage::Over));
        assert_eq!(view(&c, "en", 0).unwrap().stage, Some(CallStage::Over));
    }

    #[test]
    fn a_card_that_works_has_a_signal() {
        let mut s = favor_cell::State { present: true, sim: Sim::Missing, ..Default::default() };
        assert_eq!(mobile(&s).unwrap().state, 1);
        (s.sim, s.network, s.bars) = (Sim::Ready, Network::Roaming, 3);
        let m = mobile(&s).unwrap();
        assert_eq!((m.state, m.bars, m.roaming, m.data), (4, 3, true, true));
        s.settings.radio = false;
        assert_eq!(mobile(&s).unwrap().state, 2);
        assert_eq!(mobile(&favor_cell::State::default()), None);
    }

    #[test]
    fn the_ear_is_felt_with_a_sensor_and_without() {
        let mut e = Ear::default();
        assert!(!e.feel(Felt::Light(0.0)), "in the dark on a table the screen stays");
        assert!(e.feel(Felt::Upright(true)) && e.near);
        assert!(!e.feel(Felt::Light(8.0)) && e.near);
        assert!(e.feel(Felt::Light(40.0)) && !e.near);
        assert!(e.feel(Felt::Near(true)) && e.near);
        assert!(!e.feel(Felt::Upright(false)) && e.near);
        assert!(e.feel(Felt::Near(false)) && !e.near);
        assert_eq!(felt_in("    Light changed: 2.500000 (lux)"), Some(Felt::Light(2.5)));
        assert_eq!(felt_in("    Tilt changed: vertical"), Some(Felt::Upright(true)));
        assert_eq!(felt_in("=== Has accelerometer (orientation: normal, tilt: face-up)"), Some(Felt::Upright(false)));
        assert_eq!(felt_in("    Proximity value changed: 1"), Some(Felt::Near(true)));
    }

    #[test]
    fn a_silenced_call_still_lights_up() {
        let c = Calls { now: vec![call(1, "1", Stage::Incoming)], silenced: true, ..Calls::default() };
        assert!(!c.rings() && c.lights_up());
    }
}
