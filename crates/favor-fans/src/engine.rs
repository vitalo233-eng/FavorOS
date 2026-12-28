//! What keeps the fans: reads temperatures, follows the curves, and gives every fan back to the
//! board as soon as something is not as it should be.

use std::collections::{BTreeMap, HashMap};
use std::path::{Path, PathBuf};
use std::time::Duration;

use favor_sys::power::PowerMode;

use crate::config::{careful, ready, tidy_mode, tidy_name, Config, Curve, Mode, Profile, Role, AUTO, HOTTEST, MIX, READY};
use crate::hw::{self, Ability, Back, Control, Fan, Found, Kind, Reading, Sensor, Sys};
use crate::{Failure, FanNow, Request, SensorNow, State, Trouble};

/// Seconds a sensor may be silent before its fans go back to the board.
const SILENT: Duration = Duration::from_secs(5);
const CHECK_EVERY: Duration = Duration::from_secs(10);
const SCAN_EVERY: Duration = Duration::from_secs(15);
/// A fan that stands still although it should turn gets more after this.
const STALLED: Duration = Duration::from_secs(6);
const FINDING: Duration = Duration::from_secs(5);
/// Past the limit of a part by this much, every fan runs at full speed.
const TOO_HOT: f32 = 3.0;
const COOL_AGAIN: f32 = 5.0;

/// What is outside `/sys`, or made up in tests.
pub trait Outside {
    /// The power mode, when this computer has them.
    fn mode(&self) -> Option<PowerMode>;
    fn nvidia(&self, sensor: &Sensor) -> Reading;
}

struct Held {
    back: Back,
    control: Control,
    duty: f32,
    /// What was written last.
    sent: Option<u8>,
    uploaded: Option<(Curve, bool)>,
    /// The temperature the speed was made from.
    felt: Option<f32>,
    boost: Option<Duration>,
    /// Below this much it was seen standing still.
    lift: f32,
    still_since: Option<Duration>,
    checked: Duration,
    refusals: u8,
}

enum Want {
    Board,
    Speed { duty: f32, at_once: bool, smooth: u8 },
    Curve(Curve, bool),
    /// Nothing to go by yet: everything stays.
    Wait,
    Trouble(Trouble),
}

pub struct Engine<O> {
    root: PathBuf,
    sys: Sys,
    /// How to give the fans back, for the guard.
    note: PathBuf,
    pub outside: O,
    pub config: Config,
    found: Found,
    held: BTreeMap<String, Held>,
    /// Left at full speed after trouble: how they were before.
    loud: BTreeMap<String, Back>,
    troubles: BTreeMap<String, Trouble>,
    silent: HashMap<String, Duration>,
    /// Fastest speeds seen.
    most: HashMap<String, u32>,
    finding: Option<(String, Duration)>,
    mode: Option<PowerMode>,
    pub hot: bool,
    last: Option<Duration>,
    scanned: Option<Duration>,
}

/// The note the guard reads: for each fan as it was, and what is safest.
pub type Note = Vec<(Back, Back)>;

impl<O: Outside> Engine<O> {
    pub fn new(root: &Path, sys: Sys, note: &Path, outside: O) -> Self {
        let found = hw::scan(&sys);
        Self {
            root: root.into(),
            sys,
            note: note.into(),
            outside,
            config: Config::load(root),
            found,
            held: BTreeMap::new(),
            loud: BTreeMap::new(),
            troubles: BTreeMap::new(),
            silent: HashMap::new(),
            most: HashMap::new(),
            finding: None,
            mode: None,
            hot: false,
            last: None,
            scanned: None,
        }
    }

    /// There is something to keep an eye on every second.
    pub fn works(&self) -> bool {
        (self.config.active != AUTO && self.found.fans.iter().any(|f| f.control != Control::None)) || !self.held.is_empty() || self.finding.is_some()
    }

    fn role(&self, f: &Fan) -> Role {
        self.config.roles.get(&f.id).copied().unwrap_or(f.role)
    }

    fn mode_of(&self, f: &Fan) -> Mode {
        let role = self.role(f);
        let mode = self.config.mode(&f.id, role);
        match (f.control.ability(), &mode) {
            (Ability::None, _) => Mode::Auto,
            // Full speed all the time is only for one who asked for it.
            (Ability::FullOnly, Mode::Fixed { duty: 100 }) => mode,
            (Ability::FullOnly, _) => Mode::Auto,
            _ => mode,
        }
    }

    /// Fans with one switch are all ours or all the board's.
    fn bound(&self, f: &Fan) -> bool {
        let switch = |f: &Fan| match &f.control {
            Control::Duty { enable, .. } => enable.clone(),
            _ => None,
        };
        let mine = switch(f);
        mine.is_some() && self.found.fans.iter().any(|o| o.id != f.id && switch(o) == mine && self.mode_of(o) != Mode::Auto)
    }

    fn shares(&self, f: &Fan) -> bool {
        matches!(&f.control, Control::Duty { shared: true, .. })
            || matches!(&f.control, Control::Duty { enable: Some(e), .. } if self.found.fans.iter().any(|o| o.id != f.id && matches!(&o.control, Control::Duty { enable: Some(x), .. } if x == e)))
    }

    fn read(&self, s: &Sensor) -> Reading {
        if s.path.is_none() {
            return if s.asleep() { Reading::Asleep } else { self.outside.nvidia(s) };
        }
        s.read()
    }

    /// The temperature a curve goes by and the limit of what is hottest; `true` when a part is at
    /// its limit.
    fn feel(&self, choice: &str) -> (Reading, f32, bool) {
        let mix = choice.strip_prefix(MIX).and_then(|id| self.config.mixes.iter().find(|m| m.id == id));
        let sensors: Vec<&Sensor> = match mix {
            Some(m) => {
                let v: Vec<&Sensor> = m.sensors.iter().flat_map(|c| hw::behind(c, &self.found.sensors)).collect();
                // One that is gone leaves the rest blind to its part.
                if m.sensors.iter().any(|c| hw::behind(c, &self.found.sensors).is_empty()) {
                    return (Reading::Lost, 90.0, false);
                }
                v
            }
            None => hw::behind(choice, &self.found.sensors),
        };
        let mut hottest: Option<(f32, f32)> = None;
        let (mut sum, mut n, mut slept, mut at_limit) = (0.0, 0, false, false);
        for s in sensors {
            match self.read(s) {
                Reading::Hot(t) => {
                    if hottest.is_none_or(|h| t > h.0) {
                        hottest = Some((t, s.limit));
                    }
                    (sum, n) = (sum + t, n + 1);
                    at_limit |= t >= s.limit;
                }
                Reading::Asleep => slept = true,
                // The ready choice still has the processor when a card says nothing.
                Reading::Lost if choice == HOTTEST && s.kind == Kind::Gpu => {}
                Reading::Lost => return (Reading::Lost, s.limit, false),
            }
        }
        match hottest {
            Some((t, limit)) => (Reading::Hot(if mix.is_some_and(|m| m.average) { sum / n as f32 } else { t }), limit, at_limit),
            None if slept => (Reading::Asleep, 90.0, false),
            None => (Reading::Lost, 90.0, false),
        }
    }

    fn decide(&mut self, f: &Fan, now: Duration) -> Want {
        let own_sensor = f.control.ability() == Ability::OwnSensor;
        if self.finding.as_ref().is_some_and(|(id, _)| *id == f.id) {
            return if own_sensor { Want::Curve(flat(100), true) } else { Want::Speed { duty: 100.0, at_once: true, smooth: 0 } };
        }
        let role = self.role(f);
        let mut mode = self.mode_of(f);
        if mode == Mode::Auto && self.bound(f) {
            mode = if role == Role::Unknown { Mode::Curve(careful()) } else { ready("normal", role) };
        }
        if mode == Mode::Auto {
            return Want::Board;
        }
        if matches!(self.troubles.get(&f.id), Some(Trouble::Refused)) {
            return Want::Trouble(Trouble::Refused);
        }
        if own_sensor {
            return Want::Curve(match mode {
                Mode::Curve(c) => c,
                Mode::Fixed { duty } => flat(duty),
                Mode::Auto => return Want::Board,
            }, self.hot);
        }
        let floor = f32::from(role.floor());
        let (choice, curve) = match mode {
            Mode::Fixed { duty } => (crate::config::CPU.to_string(), Err(f32::from(duty))),
            Mode::Curve(c) => (c.sensor.clone(), Ok(c)),
            Mode::Auto => return Want::Board,
        };
        // A fixed speed needs no sensor; but a computer that has one for the processor must go on
        // telling it, or nobody would see the heat.
        let full_only = f.control.ability() == Ability::FullOnly;
        if let Err(duty) = &curve {
            if hw::cpu(&self.found.sensors).is_none() && !self.silent.contains_key(&f.id) {
                return Want::Speed { duty: duty.max(floor), at_once: self.hot || full_only, smooth: 3 };
            }
        }
        let (reading, limit, at_limit) = self.feel(&choice);
        if reading == Reading::Lost {
            let since = *self.silent.entry(f.id.clone()).or_insert(now);
            return if now.saturating_sub(since) < SILENT { Want::Wait } else { Want::Trouble(Trouble::Sensor) };
        }
        self.silent.remove(&f.id);
        if self.hot || at_limit {
            if let (Some(h), Reading::Hot(t)) = (self.held.get_mut(&f.id), reading) {
                h.felt = Some(t);
            }
            return Want::Speed { duty: 100.0, at_once: true, smooth: 0 };
        }
        let (duty, smooth) = match (curve, reading) {
            (Err(duty), _) => (duty, 3),
            (Ok(c), Reading::Hot(t)) => {
                let felt = self.held.get(&f.id).and_then(|h| h.felt).filter(|felt| t <= *felt && t >= felt - f32::from(c.hysteresis)).unwrap_or(t);
                if let Some(h) = self.held.get_mut(&f.id) {
                    h.felt = Some(felt);
                }
                (c.at(felt, limit), c.smooth)
            }
            (Ok(c), _) => (c.at(0.0, limit), c.smooth),
        };
        Want::Speed { duty: duty.max(floor), at_once: full_only, smooth }
    }

    fn write_note(&self) -> bool {
        let note: Note = self.held.iter().map(|(id, h)| {
            let fan = self.found.fans.iter().find(|f| f.id == *id);
            (h.back.clone(), fan.map_or_else(|| h.back.clone(), |f| self.safest(f, &h.back)))
        }).collect();
        if note.is_empty() {
            let _ = std::fs::remove_file(&self.note);
            return true;
        }
        let tmp = self.note.with_extension("tmp");
        serde_json::to_vec(&note).is_ok_and(|t| std::fs::write(&tmp, t).is_ok()) && std::fs::rename(&tmp, &self.note).is_ok()
    }

    /// The automatic control of one fan would take its neighbours along.
    fn safest(&self, f: &Fan, back: &Back) -> Back {
        if self.shares(f) { f.safest(&Back { automatic: false, writes: Vec::new() }) } else { f.safest(back) }
    }

    fn take(&mut self, f: &Fan, now: Duration) -> bool {
        if self.held.contains_key(&f.id) {
            return true;
        }
        let mut back = self.loud.remove(&f.id).unwrap_or_else(|| f.back());
        // A neighbour with the same switch was taken before: how that one was is how this one was.
        if let Control::Duty { enable: Some(e), .. } = &f.control {
            let theirs = self.held.values().find(|h| matches!(&h.control, Control::Duty { enable: Some(x), .. } if x == e));
            if let Some(h) = theirs {
                back = h.back.clone();
            }
        }
        if let Some(w) = &f.watchdog {
            back.writes.push((w.clone(), "0".into()));
        }
        let held = Held {
            back,
            control: f.control.clone(),
            duty: f.duty().map_or(50.0, f32::from),
            sent: None,
            uploaded: None,
            felt: None,
            boost: None,
            lift: 0.0,
            still_since: None,
            checked: now,
            refusals: 0,
        };
        self.held.insert(f.id.clone(), held);
        // Without the note a crash would leave the fan as it is: then rather not at all.
        if !self.write_note() {
            self.held.remove(&f.id);
            return false;
        }
        if let Some(w) = &f.watchdog {
            hw::put(w, 120);
        }
        if !f.take() {
            self.give(f, false);
            return false;
        }
        true
    }

    /// Gives a fan back: as it was, or, in trouble, the safest way.
    fn give(&mut self, f: &Fan, trouble: bool) {
        let Some(h) = self.held.remove(&f.id) else { return };
        let same = |o: &Held| match (&o.control, &h.control) {
            (Control::Duty { enable: Some(a), .. }, Control::Duty { enable: Some(b), .. }) => a == b,
            _ => false,
        };
        let neighbours = self.held.values().any(same);
        let ok = if trouble {
            let safest = self.safest(f, &h.back);
            if !safest.automatic {
                self.loud.insert(f.id.clone(), h.back.clone());
            }
            safest.give()
        } else {
            // The switch is turned by the last one.
            neighbours || h.back.give()
        };
        if !ok {
            // Better loud than hot.
            f.set(100.0);
        }
        self.write_note();
    }

    pub fn give_all(&mut self) {
        for f in self.found.fans.clone() {
            self.give(&f, false);
        }
        std::mem::take(&mut self.loud).values().for_each(|b| {
            b.give();
        });
        self.held.clear();
        self.write_note();
    }

    fn rescan(&mut self, now: Duration) {
        self.scanned = Some(now);
        self.found = hw::scan(&self.sys);
        let before = self.held.len();
        // Unplugged, or come back under another number: it does not remember us.
        self.held.retain(|id, h| self.found.fans.iter().any(|f| f.id == *id && f.control == h.control));
        if before != self.held.len() {
            self.write_note();
        }
    }

    /// The computer slept: chips forgot what they were told.
    pub fn woke(&mut self) {
        self.scanned = None;
        self.last = None;
        self.silent.clear();
        self.troubles.clear();
        for h in self.held.values_mut() {
            (h.sent, h.uploaded, h.felt, h.still_since, h.checked) = (None, None, None, None, Duration::ZERO);
            h.refusals = 0;
        }
    }

    /// Follows the power mode when it changes; a profile picked by hand after that stays.
    pub fn follow(&mut self) {
        if !self.config.follow_power {
            self.mode = None;
            return;
        }
        let Some(m) = self.outside.mode() else { return };
        if self.mode.replace(m) == Some(m) {
            return;
        }
        let i = match m {
            PowerMode::PowerSaver => 0,
            PowerMode::Balanced => 1,
            PowerMode::Performance => 2,
        };
        let id = self.config.by_power[i].clone();
        if id != self.config.active {
            self.config.active = id;
            self.fresh();
            if let Err(e) = self.config.save(&self.root) {
                eprintln!("[favor-fans] settings: {e}");
            }
        }
    }

    /// The wishes changed: what was given up is worth another try.
    fn fresh(&mut self) {
        self.troubles.clear();
        self.silent.clear();
        for h in self.held.values_mut() {
            (h.felt, h.uploaded, h.refusals) = (None, None, 0);
        }
    }

    pub fn tick(&mut self, now: Duration) {
        if self.scanned.is_none_or(|s| now.saturating_sub(s) >= SCAN_EVERY) {
            self.rescan(now);
        }
        if self.finding.as_ref().is_some_and(|(_, until)| now >= *until) {
            self.finding = None;
        }
        let dt = self.last.map_or(1.0, |l| now.saturating_sub(l).as_secs_f32().clamp(0.0, 5.0));
        self.last = Some(now);
        self.look_for_heat();
        for f in self.found.fans.clone() {
            if f.control == Control::None {
                continue;
            }
            match self.decide(&f, now) {
                Want::Wait => {}
                Want::Board => {
                    self.troubles.remove(&f.id);
                    self.give(&f, false);
                    if let Some(b) = self.loud.remove(&f.id) {
                        b.give();
                    }
                }
                Want::Trouble(t) => {
                    if self.troubles.insert(f.id.clone(), t) != Some(t) {
                        eprintln!("[favor-fans] {}: {t:?}, back to the board", f.id);
                    }
                    self.give(&f, true);
                }
                Want::Curve(c, full) => {
                    self.troubles.remove(&f.id);
                    self.upload(&f, c, full, now);
                }
                Want::Speed { duty, at_once, smooth } => {
                    if self.troubles.get(&f.id) == Some(&Trouble::Sensor) {
                        self.troubles.remove(&f.id);
                    }
                    self.steer(&f, duty, at_once, smooth, now, dt);
                }
            }
        }
    }

    fn look_for_heat(&mut self) {
        let mut watched: Vec<&Sensor> = hw::cpu(&self.found.sensors).into_iter().collect();
        for f in self.found.fans.iter().filter(|f| f.control != Control::None) {
            if let Mode::Curve(c) = self.mode_of(f) {
                match c.sensor.strip_prefix(MIX).and_then(|id| self.config.mixes.iter().find(|m| m.id == id)) {
                    Some(m) => watched.extend(m.sensors.iter().flat_map(|s| hw::behind(s, &self.found.sensors))),
                    None => watched.extend(hw::behind(&c.sensor, &self.found.sensors)),
                }
            }
        }
        let was = self.hot;
        let over = |s: &&Sensor| matches!(self.read(s), Reading::Hot(t) if t >= if was { s.limit - COOL_AGAIN } else { s.limit + TOO_HOT });
        self.hot = watched.iter().any(over);
        if self.hot != was {
            eprintln!("[favor-fans] {}", if self.hot { "too hot: every fan at full speed" } else { "cool again" });
        }
    }

    fn upload(&mut self, f: &Fan, c: Curve, full: bool, now: Duration) {
        if !self.take(f, now) {
            self.troubles.insert(f.id.clone(), Trouble::Refused);
            return;
        }
        let floor = f32::from(self.role(f).floor());
        let Some(h) = self.held.get_mut(&f.id) else { return };
        let wish = Some((c, full));
        if h.uploaded == wish {
            if now.saturating_sub(h.checked) < CHECK_EVERY {
                return;
            }
            h.checked = now;
            if f.ours(false) {
                return;
            }
            // A change of the power mode puts the firmware's own curves back.
            h.refusals += 1;
        }
        let Some((c, full)) = &wish else { return };
        let limit = hw::limit(Kind::Cpu, None);
        let ok = h.refusals < 5 && f.upload(|t| if *full { 100.0 } else { c.at(t, limit).max(floor) });
        h.uploaded = wish;
        h.checked = now;
        if !ok {
            self.troubles.insert(f.id.clone(), Trouble::Refused);
            self.give(f, true);
        }
    }

    fn steer(&mut self, f: &Fan, wish: f32, at_once: bool, smooth: u8, now: Duration, dt: f32) {
        if !self.take(f, now) {
            self.troubles.insert(f.id.clone(), Trouble::Refused);
            return;
        }
        let rpm = f.rpm();
        let spun = self.most.get(&f.id).is_some_and(|m| *m > 0) || rpm.is_some_and(|r| r > 0);
        if let Some(r) = rpm {
            let m = self.most.entry(f.id.clone()).or_default();
            *m = r.max(*m);
        }
        let Some(h) = self.held.get_mut(&f.id) else { return };
        let before = h.duty;
        h.duty = if at_once || smooth == 0 {
            wish
        } else {
            let step = 100.0 / f32::from(smooth) * dt;
            // Quieter goes slower than louder.
            before + (wish - before).clamp(-step / 2.0, step)
        };
        if h.duty < 1.0 {
            h.duty = 0.0;
        }
        // From standing still a fan needs a push.
        if before < 1.0 && h.duty >= 1.0 {
            h.boost = Some(now + Duration::from_secs(2));
        }
        if h.boost.is_some_and(|b| now >= b) {
            h.boost = None;
        }
        // It has turned before and does not now: more, step by step, up to everything.
        if spun && rpm == Some(0) && h.duty >= 1.0 {
            let since = *h.still_since.get_or_insert(now);
            if now.saturating_sub(since) >= STALLED {
                h.still_since = Some(now);
                if h.lift >= 100.0 {
                    self.troubles.insert(f.id.clone(), Trouble::Stopped);
                } else {
                    h.lift = (h.lift.max(h.duty) + 20.0).min(100.0);
                }
            }
        } else {
            h.still_since = None;
            if self.troubles.get(&f.id) == Some(&Trouble::Stopped) {
                self.troubles.remove(&f.id);
            }
        }
        let duty = match h.duty {
            d if d < 1.0 => 0.0,
            d => d.max(h.lift).max(if h.boost.is_some() { 40.0 } else { 0.0 }),
        };
        let raw = hw::duty_to_raw(duty);
        let due = now.saturating_sub(h.checked) >= CHECK_EVERY;
        let mut ok = true;
        if due || h.sent.is_none() {
            h.checked = now;
            let full_only = matches!(f.control, Control::Switch { .. });
            if (h.sent.is_none() || !f.ours(full_only)) && !full_only {
                // Taken back by the firmware, or lost in sleep.
                if h.sent.is_some() {
                    h.refusals += 1;
                }
                ok = f.take();
            } else if h.sent.is_some() {
                h.refusals = 0;
            }
        }
        if due || h.sent != Some(raw) {
            ok = ok && f.set(duty);
            h.sent = ok.then_some(raw);
            if !ok {
                h.refusals += 1;
            }
        }
        if h.refusals >= 4 {
            eprintln!("[favor-fans] {}: refused, back to the board", f.id);
            self.troubles.insert(f.id.clone(), Trouble::Refused);
            self.give(f, true);
        }
    }

    pub fn state(&mut self) -> State {
        if !self.works() {
            self.found = hw::scan(&self.sys);
        }
        let deg = |r: Reading| match r {
            Reading::Hot(t) => Some(t),
            _ => None,
        };
        for f in &self.found.fans {
            if let Some(r) = f.rpm() {
                let m = self.most.entry(f.id.clone()).or_default();
                *m = r.max(*m);
            }
        }
        let sensors: Vec<SensorNow> = self
            .found
            .sensors
            .iter()
            .map(|s| {
                let r = self.read(s);
                SensorNow { id: s.id.clone(), kind: s.kind, chip: s.chip.clone(), label: s.label.clone(), temp: deg(r), asleep: r == Reading::Asleep }
            })
            .collect();
        let of = |s: &Sensor| sensors.iter().find(|n| n.id == s.id).and_then(|n| n.temp);
        let own = self.config.profile(&self.config.active);
        let fans = self
            .found
            .fans
            .iter()
            .map(|f| {
                let mode = self.mode_of(f);
                let (temp, limit) = match &mode {
                    Mode::Curve(_) if f.control.ability() == Ability::OwnSensor => (None, hw::limit(Kind::Cpu, None)),
                    Mode::Curve(c) => {
                        let (r, limit, _) = self.feel(&c.sensor);
                        (deg(r), limit)
                    }
                    _ => (None, 90.0),
                };
                FanNow {
                    id: f.id.clone(),
                    chip: f.chip.clone(),
                    number: f.number,
                    label: f.label.clone(),
                    role: self.role(f),
                    rpm: f.rpm(),
                    most: f.most.or_else(|| self.most.get(&f.id).copied().filter(|m| *m > 0)),
                    duty: f.duty(),
                    ability: f.control.ability(),
                    changed: own.is_some_and(|p| p.fans.contains_key(&f.id)),
                    held: self.held.contains_key(&f.id),
                    trouble: self.troubles.get(&f.id).copied(),
                    mode,
                    temp,
                    limit,
                }
            })
            .collect();
        State {
            cpu: hw::cpu(&self.found.sensors).and_then(of),
            gpu: hw::gpus(&self.found.sensors).into_iter().filter_map(of).reduce(f32::max),
            fans,
            sensors,
            hot: self.hot,
            modes: self.outside.mode().is_some(),
            gpu_fan: self.found.gpu_fan,
            config: self.config.clone(),
        }
    }

    pub fn answer(&mut self, req: Request, now: Duration) -> Result<State, Failure> {
        let mut new = self.config.clone();
        let fan = |id: &str| self.found.fans.iter().find(|f| f.id == id).ok_or(Failure::BadRequest);
        let fine = |ok: bool| if ok { Ok(()) } else { Err(Failure::BadRequest) };
        match req {
            Request::State => return Ok(self.state()),
            Request::Use(id) => {
                fine(new.known(&id))?;
                new.active = id;
            }
            Request::Set { fan: id, mode } => {
                let f = fan(&id)?;
                let ability = f.control.ability();
                let mode = mode.map(|m| tidy_mode(m).ok_or(Failure::BadRequest)).transpose()?;
                fine(match (&mode, ability) {
                    (_, Ability::None) => false,
                    (Some(Mode::Curve(_)), Ability::FullOnly) => false,
                    (Some(Mode::Fixed { duty }), Ability::FullOnly) => *duty == 100,
                    (Some(Mode::Curve(c)), Ability::Speed) => {
                        c.sensor.strip_prefix(MIX).map_or(!hw::behind(&c.sensor, &self.found.sensors).is_empty(), |m| new.mixes.iter().any(|x| x.id == m))
                    }
                    _ => true,
                })?;
                let active = new.active.clone();
                let p = new.profiles.iter_mut().find(|p| p.id == active).ok_or(Failure::BadRequest)?;
                match mode {
                    Some(m) => p.fans.insert(id, m),
                    None => p.fans.remove(&id),
                };
            }
            Request::Name { fan: id, name } => {
                fan(&id)?;
                let name = tidy_name(&name);
                if name.is_empty() { new.names.remove(&id) } else { new.names.insert(id, name) };
            }
            Request::Role { fan: id, role } => {
                fan(&id)?;
                match role {
                    Some(r) => new.roles.insert(id, r),
                    None => new.roles.remove(&id),
                };
            }
            Request::Create(name) => fine(new.create(&name))?,
            Request::Rename { profile, name } => {
                let name = tidy_name(&name);
                fine(!name.is_empty() && !READY.contains(&profile.as_str()))?;
                new.profiles.iter_mut().find(|p| p.id == profile).ok_or(Failure::BadRequest)?.name = name;
            }
            Request::Remove(id) => fine(new.remove(&id))?,
            Request::Reset(id) => {
                let p: &mut Profile = new.profiles.iter_mut().find(|p| p.id == id).ok_or(Failure::BadRequest)?;
                p.fans.clear();
            }
            Request::Follow(on) => new.follow_power = on,
            Request::ByPower { mode, profile } => {
                fine(mode < 3 && new.known(&profile))?;
                new.by_power[usize::from(mode)] = profile;
                // The one for the mode of this moment is wanted now.
                self.mode = None;
            }
            Request::Mix(m) => fine(new.set_mix(m))?,
            Request::RemoveMix(id) => fine(new.remove_mix(&id))?,
            Request::Find(id) => {
                fine(!matches!(fan(&id)?.control.ability(), Ability::None))?;
                self.finding = Some((id, now + FINDING));
            }
        }
        if new != self.config {
            if let Err(e) = new.save(&self.root) {
                eprintln!("[favor-fans] settings: {e}");
                return Err(Failure::NotSaved);
            }
            self.config = new;
            self.fresh();
        }
        self.follow();
        self.tick(now);
        Ok(self.state())
    }
}

fn flat(duty: u8) -> Curve {
    Curve { sensor: String::new(), points: vec![(30, duty), (80, duty)], hysteresis: 0, smooth: 0 }
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;
    use crate::hw::tests::Fake;
    use std::cell::Cell;
    use std::fs;

    pub struct Pretend(pub Cell<PowerMode>);

    impl Outside for Pretend {
        fn mode(&self) -> Option<PowerMode> {
            Some(self.0.get())
        }
        fn nvidia(&self, _: &Sensor) -> Reading {
            Reading::Lost
        }
    }

    pub struct Desk {
        pub f: Fake,
        board: PathBuf,
        cpu: PathBuf,
        now: Duration,
        pub e: Engine<Pretend>,
    }

    const CPU_FAN: &str = "nct6798@nct6775.656/fan2";
    const CASE_FAN: &str = "nct6798@nct6775.656/fan1";

    impl Desk {
        pub fn new() -> Self {
            let f = Fake::new();
            let board = f.chip(1, "nct6798", "nct6775.656", &[("pwm1", "120"), ("pwm1_enable", "5"), ("fan1_input", "900"), ("pwm2", "77"), ("pwm2_enable", "5"), ("fan2_input", "1300"), ("temp1_input", "31000")]);
            let cpu = f.chip(2, "coretemp", "coretemp.0", &[("temp1_input", "40000"), ("temp1_label", "Package id 0"), ("temp1_crit", "100000")]);
            let mut e = Engine::new(f.0.path(), f.sys(), &f.0.path().join("note"), Pretend(Cell::new(PowerMode::Balanced)));
            // The board names nothing; the person did.
            e.config.roles = [(CPU_FAN.to_string(), Role::Cpu), (CASE_FAN.to_string(), Role::Other)].into();
            Self { f, board, cpu, now: Duration::from_secs(100), e }
        }
        fn temp(&self, t: u32) {
            fs::remove_file(self.cpu.join("temp1_input")).ok();
            fs::write(self.cpu.join("temp1_input"), (t * 1000).to_string()).unwrap();
        }
        fn put(&self, file: &str, v: &str) {
            fs::remove_file(self.board.join(file)).ok();
            fs::write(self.board.join(file), v).unwrap();
        }
        fn get(&self, file: &str) -> i64 {
            hw::number(&self.board.join(file)).unwrap()
        }
        fn run(&mut self, secs: u64) {
            for _ in 0..secs {
                self.now += Duration::from_secs(1);
                self.e.tick(self.now);
            }
        }
        fn ask(&mut self, r: Request) -> Result<State, Failure> {
            self.e.answer(r, self.now)
        }
        fn pct(&self, n: u32) -> i64 {
            (self.get(&format!("pwm{n}")) as f32 / 2.55).round() as i64
        }
    }

    fn curve(sensor: &str, points: &[(u8, u8)], hysteresis: u8, smooth: u8) -> Option<Mode> {
        Some(Mode::Curve(Curve { sensor: sensor.into(), points: points.to_vec(), hysteresis, smooth }))
    }

    #[test]
    fn nothing_is_touched_until_a_profile_is_chosen_and_all_goes_back() {
        let mut d = Desk::new();
        d.run(30);
        assert!(!d.e.works() && !d.f.0.path().join("note").exists());
        assert_eq!((d.get("pwm1"), d.get("pwm1_enable"), d.get("pwm2_enable")), (120, 5, 5));
        let s = d.ask(Request::Use("normal".into())).unwrap();
        assert!(s.fans.iter().all(|f| f.held && f.trouble.is_none()));
        assert_eq!((d.get("pwm1_enable"), d.get("pwm2_enable")), (1, 1));
        d.run(60);
        assert_eq!((d.pct(1), d.pct(2)), (33, 33), "40° lies between 35° 30 % and 50° 40 %");
        d.temp(72);
        d.run(20);
        assert_eq!(d.pct(2), 75);
        d.ask(Request::Use(AUTO.into())).unwrap();
        assert_eq!((d.get("pwm1_enable"), d.get("pwm2_enable")), (5, 5));
        assert!(!d.e.works() && !d.f.0.path().join("note").exists());
    }

    #[test]
    fn slow_changes_and_no_flutter() {
        let mut d = Desk::new();
        d.ask(Request::Use("quiet".into())).unwrap();
        d.ask(Request::Set { fan: CPU_FAN.into(), mode: curve("cpu", &[(40, 20), (80, 100)], 5, 10) }).unwrap();
        d.run(30);
        assert_eq!(d.pct(2), 20);
        d.temp(60);
        d.run(1);
        assert_eq!(d.pct(2), 30, "ten per cent a second");
        d.run(10);
        assert_eq!(d.pct(2), 60);
        d.temp(56);
        d.run(20);
        assert_eq!(d.pct(2), 60, "within the hysteresis");
        d.temp(54);
        d.run(1);
        assert_eq!(d.pct(2), 55);
        d.run(5);
        assert_eq!(d.pct(2), 48);
    }

    #[test]
    fn heat_beats_everything() {
        let mut d = Desk::new();
        d.ask(Request::Use("quiet".into())).unwrap();
        d.ask(Request::Role { fan: CASE_FAN.into(), role: Some(Role::Case) }).unwrap();
        d.ask(Request::Set { fan: CASE_FAN.into(), mode: Some(Mode::Fixed { duty: 0 }) }).unwrap();
        d.ask(Request::Set { fan: CPU_FAN.into(), mode: curve("cpu", &[(40, 20), (60, 20)], 0, 60) }).unwrap();
        d.run(60);
        assert_eq!((d.pct(1), d.pct(2)), (0, 20));
        d.temp(98);
        d.run(1);
        assert_eq!((d.pct(1), d.pct(2), d.e.hot), (100, 100, true));
        d.temp(91);
        d.run(1);
        assert!(d.e.hot);
        d.temp(60);
        d.run(120);
        assert_eq!((d.pct(1), d.pct(2), d.e.hot), (0, 20, false));
    }

    #[test]
    fn a_lost_sensor_gives_the_fan_to_the_board_until_it_is_back() {
        let mut d = Desk::new();
        d.ask(Request::Use("normal".into())).unwrap();
        d.ask(Request::Set { fan: CASE_FAN.into(), mode: Some(Mode::Fixed { duty: 30 }) }).unwrap();
        d.run(5);
        fs::remove_file(d.cpu.join("temp1_input")).unwrap();
        d.run(3);
        assert_eq!(d.get("pwm2_enable"), 1, "one missed reading is no reason");
        d.run(5);
        assert_eq!((d.get("pwm1_enable"), d.get("pwm2_enable")), (5, 5));
        let s = d.ask(Request::State).unwrap();
        assert!(s.fans.iter().all(|f| f.trouble == Some(Trouble::Sensor) && !f.held));
        d.temp(50);
        d.run(20);
        assert_eq!(d.get("pwm2_enable"), 1);
        assert!(d.ask(Request::State).unwrap().fans.iter().all(|f| f.trouble.is_none()));
    }

    #[test]
    fn a_pump_and_the_processor_fan_never_stop() {
        let mut d = Desk::new();
        d.ask(Request::Use("quiet".into())).unwrap();
        d.ask(Request::Role { fan: CPU_FAN.into(), role: Some(Role::Pump) }).unwrap();
        for fan in [CPU_FAN, CASE_FAN] {
            d.ask(Request::Set { fan: fan.into(), mode: Some(Mode::Fixed { duty: 0 }) }).unwrap();
        }
        d.run(60);
        assert_eq!((d.pct(1), d.pct(2)), (20, 60));
    }

    #[test]
    fn a_fan_nobody_named_may_be_a_pump() {
        let mut d = Desk::new();
        d.e.config.roles.clear();
        for profile in READY {
            let s = d.ask(Request::Use(profile.into())).unwrap();
            assert!(s.fans.iter().all(|f| f.role == Role::Unknown && f.mode == Mode::Auto && !f.held), "{profile}");
            d.run(60);
            assert_eq!((d.get("pwm1"), d.get("pwm1_enable"), d.get("pwm2"), d.get("pwm2_enable")), (120, 5, 77, 5), "{profile}");
        }
        d.ask(Request::Use("quiet".into())).unwrap();
        // Named, it follows the profile; the other one still waits.
        d.ask(Request::Role { fan: CPU_FAN.into(), role: Some(Role::Pump) }).unwrap();
        d.run(60);
        assert_eq!((d.pct(2), d.get("pwm1_enable")), (70, 5));
        d.ask(Request::Role { fan: CASE_FAN.into(), role: Some(Role::Other) }).unwrap();
        d.run(60);
        assert_eq!((d.pct(1), d.get("pwm1_enable")), (20, 1));
        assert_eq!(Config::load(d.f.0.path()).roles[CASE_FAN], Role::Other);
        // Not known after all: back to the board.
        d.ask(Request::Role { fan: CASE_FAN.into(), role: Some(Role::Unknown) }).unwrap();
        d.run(2);
        assert_eq!(d.get("pwm1_enable"), 5);
    }

    #[test]
    fn neither_a_speed_nor_a_curve_slows_an_unnamed_fan_below_a_pump() {
        let mut d = Desk::new();
        d.e.config.roles.clear();
        d.ask(Request::Use("quiet".into())).unwrap();
        for mode in [Some(Mode::Fixed { duty: 25 }), curve("cpu", &[(30, 0), (60, 25), (90, 100)], 0, 0)] {
            d.ask(Request::Set { fan: CASE_FAN.into(), mode }).unwrap();
            d.temp(60);
            d.run(60);
            assert_eq!(d.pct(1), 60);
            // Its own profile takes the speed along, and the limit too.
            d.ask(Request::Create("Own".into())).unwrap();
            d.run(60);
            assert_eq!(d.pct(1), 60);
            for (role, pct) in [(Role::Other, 25), (Role::Unknown, 60), (Role::Case, 25), (Role::Pump, 60)] {
                d.ask(Request::Role { fan: CASE_FAN.into(), role: Some(role) }).unwrap();
                d.run(60);
                assert_eq!(d.pct(1), pct, "{role:?}");
            }
            d.ask(Request::Role { fan: CASE_FAN.into(), role: None }).unwrap();
        }
    }

    #[test]
    fn an_unnamed_fan_on_a_shared_switch_is_kept_fast_enough_for_a_pump() {
        let f = Fake::new();
        let dir = f.chip(1, "nct6798", "nct6775.656", &[("pwm1", "120"), ("pwm1_enable", "5"), ("fan1_input", "900"), ("pwm2", "77"), ("fan2_input", "1300")]);
        f.chip(2, "coretemp", "coretemp.0", &[("temp1_input", "40000"), ("temp1_label", "Package id 0")]);
        let mut e = Engine::new(f.0.path(), f.sys(), &f.0.path().join("note"), Pretend(Cell::new(PowerMode::Balanced)));
        e.config.roles.insert(CASE_FAN.into(), Role::Case);
        let s = Duration::from_secs;
        e.answer(Request::Use("quiet".into()), s(1)).unwrap();
        (2..90).for_each(|i| e.tick(s(i)));
        let n = |x: &str| hw::number(&dir.join(x)).unwrap();
        assert_eq!((n("pwm1"), n("pwm2"), n("pwm1_enable")), (51, 153, 1));
    }

    #[test]
    fn a_board_that_takes_the_fan_back_wins_in_the_end() {
        let mut d = Desk::new();
        d.ask(Request::Use("normal".into())).unwrap();
        d.run(20);
        d.put("pwm2_enable", "5");
        d.run(12);
        assert_eq!(d.get("pwm2_enable"), 1, "taken again");
        for _ in 0..8 {
            d.put("pwm2_enable", "5");
            d.run(11);
        }
        let s = d.ask(Request::State).unwrap();
        assert_eq!((s.fans[1].trouble, s.fans[1].held, s.fans[0].trouble), (Some(Trouble::Refused), false, None));
        assert_eq!(d.get("pwm2_enable"), 5);
        // Another choice is another try; so is sleep.
        d.e.woke();
        d.run(1);
        assert_eq!(d.get("pwm2_enable"), 1);
    }

    #[test]
    fn after_sleep_the_chip_is_told_again() {
        let mut d = Desk::new();
        d.ask(Request::Use("normal".into())).unwrap();
        d.run(20);
        d.put("pwm2_enable", "5");
        d.put("pwm2", "10");
        d.e.woke();
        d.run(1);
        assert_eq!((d.get("pwm2_enable"), d.pct(2)), (1, 33));
        d.e.give_all();
        assert_eq!(d.get("pwm2_enable"), 5);
    }

    #[test]
    fn a_fan_that_stands_still_gets_more() {
        let mut d = Desk::new();
        d.ask(Request::Use("normal".into())).unwrap();
        d.run(10);
        d.put("fan2_input", "0");
        d.run(14);
        assert!(d.pct(2) > 60);
        d.run(30);
        assert_eq!(d.pct(2), 100);
        assert_eq!(d.ask(Request::State).unwrap().fans[1].trouble, Some(Trouble::Stopped));
        d.put("fan2_input", "1300");
        d.run(1);
        assert_eq!(d.ask(Request::State).unwrap().fans[1].trouble, None);
    }

    #[test]
    fn profiles_go_with_the_power_mode_until_one_is_picked() {
        let mut d = Desk::new();
        d.ask(Request::ByPower { mode: 0, profile: "auto".into() }).unwrap();
        assert_eq!(d.e.config.active, AUTO, "not before it is switched on");
        d.ask(Request::Follow(true)).unwrap();
        assert_eq!(d.e.config.active, "normal");
        d.e.outside.0.set(PowerMode::Performance);
        d.e.follow();
        assert_eq!(Config::load(d.f.0.path()).active, "power");
        d.ask(Request::Use("quiet".into())).unwrap();
        d.e.follow();
        assert_eq!(d.e.config.active, "quiet");
        d.e.outside.0.set(PowerMode::PowerSaver);
        d.e.follow();
        d.run(1);
        assert_eq!((d.e.config.active.as_str(), d.get("pwm1_enable")), (AUTO, 5));
    }

    #[test]
    fn finding_a_fan_lasts_a_moment() {
        let mut d = Desk::new();
        d.ask(Request::Find(CPU_FAN.into())).unwrap();
        assert_eq!((d.pct(2), d.get("pwm1_enable")), (100, 5));
        d.run(6);
        assert_eq!((d.get("pwm2_enable"), d.e.works()), (5, false));
    }

    #[test]
    fn a_mix_is_the_hottest_of_its_sensors_and_needs_all_of_them() {
        let mut d = Desk::new();
        let board = "nct6798@nct6775.656/temp1".to_string();
        d.ask(Request::Use("normal".into())).unwrap();
        d.ask(Request::Mix(crate::Mix { id: String::new(), name: "Both".into(), sensors: vec!["cpu".into(), board], average: false })).unwrap();
        let id = format!("{MIX}{}", d.e.config.mixes[0].id);
        d.ask(Request::Set { fan: CASE_FAN.into(), mode: curve(&id, &[(30, 30), (80, 80)], 0, 0) }).unwrap();
        d.temp(45);
        d.run(1);
        assert_eq!(d.pct(1), 45);
        d.put("temp1_input", "60000");
        d.run(1);
        assert_eq!(d.pct(1), 60);
        d.put("temp1_input", "-60000");
        d.run(8);
        assert_eq!(d.ask(Request::State).unwrap().fans[0].trouble, Some(Trouble::Sensor));
    }

    #[test]
    fn requests_are_checked() {
        let mut d = Desk::new();
        let bad = Err(Failure::BadRequest);
        let set = |fan: &str, mode| Request::Set { fan: fan.into(), mode };
        assert_eq!(d.ask(set(CPU_FAN, Some(Mode::Fixed { duty: 50 }))), bad, "the board's own profile is not changed");
        d.ask(Request::Use("normal".into())).unwrap();
        assert_eq!(d.ask(set("../../etc", Some(Mode::Fixed { duty: 50 }))), bad);
        assert_eq!(d.ask(set(CPU_FAN, curve("nowhere", &[(30, 30), (80, 80)], 0, 0))), bad);
        assert_eq!(d.ask(set(CPU_FAN, curve("mix:x", &[(30, 30), (80, 80)], 0, 0))), bad);
        assert_eq!(d.ask(set(CPU_FAN, curve("cpu", &[(30, 30)], 0, 0))), bad);
        assert_eq!(d.ask(Request::Use("x".into())), bad);
        assert_eq!(d.ask(Request::Remove("quiet".into())), bad);
        assert_eq!(d.ask(Request::ByPower { mode: 3, profile: "quiet".into() }), bad);
        d.ask(set(CPU_FAN, Some(Mode::Fixed { duty: 50 }))).unwrap();
        assert!(d.ask(Request::State).unwrap().fans[1].changed);
        d.ask(Request::Reset("normal".into())).unwrap();
        assert!(!d.ask(Request::State).unwrap().fans[1].changed);
    }

    #[test]
    fn a_fan_without_automatic_control_is_loud_in_trouble_and_then_as_before() {
        let mut d = Desk::new();
        d.put("pwm2_enable", "1");
        d.ask(Request::Use("normal".into())).unwrap();
        d.run(5);
        fs::remove_file(d.cpu.join("temp1_input")).unwrap();
        d.run(8);
        assert_eq!((d.pct(2), d.get("pwm2_enable"), d.get("pwm1_enable")), (100, 1, 5));
        d.ask(Request::Use(AUTO.into())).unwrap();
        assert_eq!(d.get("pwm2"), 77);
    }

    #[test]
    fn one_switch_for_two_fans() {
        let f = Fake::new();
        let dir = f.chip(1, "hp", "hp-wmi", &[("pwm1", "0"), ("pwm1_enable", "2"), ("fan1_input", "2000"), ("pwm2", "0"), ("fan2_input", "2000")]);
        f.chip(2, "coretemp", "coretemp.0", &[("temp1_input", "50000"), ("temp1_label", "Package id 0")]);
        let mut e = Engine::new(f.0.path(), f.sys(), &f.0.path().join("note"), Pretend(Cell::new(PowerMode::Balanced)));
        let s = Duration::from_secs;
        e.answer(Request::Use("normal".into()), s(1)).unwrap();
        e.answer(Request::Set { fan: "hp@hp-wmi/fan2".into(), mode: Some(Mode::Auto) }, s(2)).unwrap();
        (3..60).for_each(|i| e.tick(s(i)));
        let n = |x: &str| hw::number(&dir.join(x)).unwrap();
        assert_eq!((n("pwm1"), n("pwm2"), n("pwm1_enable")), (102, 102, 1), "a fan left alone would stand still");
        let note: Note = serde_json::from_slice(&fs::read(f.0.path().join("note")).unwrap()).unwrap();
        assert!(note.iter().all(|(as_was, _)| as_was.writes[0].1 == "2"));
        e.answer(Request::Use(AUTO.into()), s(60)).unwrap();
        assert_eq!(n("pwm1_enable"), 2);
    }
}
