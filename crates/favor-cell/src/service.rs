//! The service: one thread knows everything and decides, others wait for the bus, the kernel and
//! the windows, or for what a modem takes long to do.

use std::collections::{BTreeMap, HashSet};
use std::io::{BufRead, BufReader, Read, Write};
use std::os::fd::{AsRawFd, IntoRawFd};
use std::os::unix::fs::PermissionsExt;
use std::os::unix::net::{UnixDatagram, UnixListener, UnixStream};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicI32, Ordering};
use std::sync::mpsc::{Receiver, RecvTimeoutError, Sender};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use crate::apn::{self, Apn};
use crate::mm::{self, Modem, Radio, Text};
use crate::route::Road;
use crate::store::{Store, Traffic};
use crate::{number, watch, Answer, Ask, Call, End, Failure, Fate, Generation, Message, Network, News, PastCall, Reply, Settings, Sim, Stage, State};

const CLIENTS: usize = 32;
/// Traffic is counted this often while the internet goes over the card.
const COUNT: Duration = Duration::from_secs(60);
/// After a refusal the modem is asked again, later every time.
const AGAIN: [u64; 5] = [10, 30, 120, 600, 1800];

/// What a modem does for the service itself, one at a time.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Job {
    Enable(bool),
    Mode,
    Connect,
    Disconnect,
}

struct Client {
    id: u64,
    out: UnixStream,
}

enum Word {
    /// The bus is there, or gone.
    Radio(Option<Box<dyn Radio>>),
    /// ModemManager told something.
    Changed,
    /// The modem has a card now, or none.
    Card(bool),
    /// Routes or links are others now.
    Networks,
    Ask(Ask, UnixStream),
    Joined(Client),
    Left(u64),
    /// A job of the service is over.
    Done(Job, bool),
    /// A message is sent or not.
    Sent(u64, bool),
    Quit,
}

type Post = Sender<Word>;

/// A call going on.
struct Live {
    call: Call,
    /// Refused or ended here.
    by_us: bool,
    began: i64,
}

struct Worker {
    radio: Option<Box<dyn Radio>>,
    road: Box<dyn Road>,
    post: Post,
    store: Store,
    clients: Vec<Client>,
    modem: Option<Modem>,
    told: State,
    live: BTreeMap<String, Live>,
    next_call: u32,
    /// Messages on the card that are kept here already.
    taken: HashSet<String>,
    job: Option<Job>,
    failures: usize,
    wait: Option<Instant>,
    /// Which of the access points is tried.
    apn: usize,
    /// The way that is up, its interface and its counters at the last look.
    up: Option<(mm::Way, Option<(u64, u64)>)>,
    counted: Instant,
    /// What was heard of the card and not compared yet.
    card: Option<bool>,
    /// The modes asked for last: some modems take them and go on naming others.
    mode: Option<(u32, u32)>,
}

fn now() -> i64 {
    SystemTime::now().duration_since(UNIX_EPOCH).map_or(0, |d| d.as_secs() as i64)
}

/// Months since year zero, by the clock of the world.
fn month(secs: i64) -> i64 {
    let days = secs.div_euclid(86400) + 719_468;
    let era = days.div_euclid(146_097);
    let of_era = days - era * 146_097;
    let year = (of_era - of_era / 1460 + of_era / 36524 - of_era / 146_096) / 365;
    let day = of_era - (365 * year + year / 4 - year / 100);
    let m = (5 * day + 2) / 153;
    (year + era * 400) * 12 + m
}

fn bars(signal: u32) -> u8 {
    match signal {
        0 => 0,
        1..=20 => 1,
        21..=45 => 2,
        46..=70 => 3,
        _ => 4,
    }
}

/// The generations it can be held to, the best first.
fn limits(m: &Modem) -> Vec<Generation> {
    let mut v: Vec<Generation> = m.modes.iter().map(|m| mm::newest(m.0)).filter(|g| *g != Generation::None).collect();
    v.sort_by(|a, b| b.cmp(a));
    v.dedup();
    v
}

/// The set of modes for a limit: the widest one that goes no further.
fn wanted_mode(m: &Modem, limit: Generation) -> Option<(u32, u32)> {
    let within = |x: &&(u32, u32)| limit == Generation::None || mm::newest(x.0) <= limit;
    m.modes.iter().filter(within).max_by_key(|x| (mm::newest(x.0), x.0.count_ones(), x.1 == 0 || mm::newest(x.1) == mm::newest(x.0))).copied()
}

impl Worker {
    fn new(root: &Path, road: Box<dyn Road>, post: Post) -> Self {
        Self {
            radio: None,
            road,
            post,
            store: Store::open(root),
            clients: Vec::new(),
            modem: None,
            told: State::default(),
            live: BTreeMap::new(),
            next_call: 1,
            taken: HashSet::new(),
            job: None,
            failures: 0,
            wait: None,
            apn: 0,
            up: None,
            counted: Instant::now(),
            card: None,
            mode: None,
        }
    }

    fn state(&self) -> State {
        let settings = self.store.settings.clone();
        let unread = self.store.messages.iter().filter(|m| !m.read).count() as u32;
        let missed = self.store.calls.iter().filter(|c| !c.seen).count() as u32;
        let (received, sent) = (self.store.traffic.received, self.store.traffic.sent);
        let base = State { settings, unread, missed, received, sent, ..State::default() };
        let Some(m) = &self.modem else { return base };
        let there = matches!(m.network, Network::Home | Network::Roaming);
        State {
            present: true,
            sim: m.sim,
            network: m.network,
            operator: if there { m.operator.clone() } else { String::new() },
            generation: if there { m.generation } else { Generation::None },
            bars: if there { bars(m.signal) } else { 0 },
            calls: m.voice,
            limits: limits(m),
            online: self.told.online,
            ..base
        }
    }

    fn tell(&mut self, news: &News) {
        let Ok(mut line) = serde_json::to_string(news) else { return };
        line.push('\n');
        // One that does not read is not waited for.
        self.clients.retain_mut(|c| c.out.write_all(line.as_bytes()).is_ok());
    }

    /// Tells what changed. Bytes alone are no news.
    fn tell_state(&mut self) {
        let s = self.state();
        // The modem may have started anew since.
        self.road.wakes(s.sim == Sim::Ready && s.settings.radio);
        let bare = |s: &State| State { received: 0, sent: 0, ..s.clone() };
        if bare(&s) != bare(&self.told) {
            self.told = s.clone();
            self.tell(&News::State(s));
        }
    }

    fn calls(&self) -> Vec<Call> {
        self.live.values().map(|l| l.call.clone()).collect()
    }

    fn look(&mut self) {
        let before = self.modem.take();
        self.modem = self.radio.as_mut().and_then(|r| r.look());
        if self.modem.is_some() {
            favor_config::board::found("modem");
        }
        let id = |m: &Option<Modem>| m.as_ref().map(|m| (m.path.clone(), m.home.clone()));
        if id(&before) != id(&self.modem) {
            (self.failures, self.wait, self.apn) = (0, None, 0);
            self.taken.clear();
            self.mode = None;
        }
        // Room was made for a network: another try at once.
        let network = |m: &Option<Modem>| m.as_ref().map_or(Network::Off, |m| m.network);
        if network(&before) != network(&self.modem) {
            (self.failures, self.wait) = (0, None);
        }
        self.compare_card();
        self.follow_calls();
        self.take_messages();
        self.follow_way();
        self.settle();
        self.tell_state();
    }

    /// ModemManager looks for a card once: where it is wrong about it, it starts anew.
    fn compare_card(&mut self) {
        let (Some(there), Some(m)) = (self.card, &self.modem) else { return };
        let seen = match m.sim {
            Sim::Unknown => return,
            Sim::Missing | Sim::Broken => false,
            _ => true,
        };
        self.card = None;
        if seen != there {
            self.road.manager_anew();
        }
    }

    // ——— Calls

    fn follow_calls(&mut self) {
        let lines = self.modem.as_ref().map(|m| m.calls.clone()).unwrap_or_default();
        let mut changed = false;
        for l in &lines {
            if l.stage == Stage::Over && !self.live.contains_key(&l.path) {
                continue;
            }
            let id = self.next_call;
            let live = self.live.entry(l.path.clone()).or_insert_with(|| {
                changed = true;
                let call = Call { id, number: l.number.clone(), outgoing: l.outgoing, stage: l.stage, since: None };
                Live { call, by_us: false, began: now() }
            });
            if live.call.id == id {
                self.next_call += 1;
            }
            let c = &mut live.call;
            if c.stage != l.stage || c.number != l.number {
                changed = true;
                (c.stage, c.number) = (l.stage, l.number.clone());
            }
            if l.stage == Stage::Talking && c.since.is_none() {
                changed = true;
                c.since = Some(now());
            }
        }
        let over: Vec<String> =
            self.live.keys().filter(|p| lines.iter().find(|l| l.path == **p).is_none_or(|l| l.stage == Stage::Over)).cloned().collect();
        for path in over {
            let Some(mut l) = self.live.remove(&path) else { continue };
            changed = true;
            let end = match (l.call.outgoing, l.call.since) {
                (true, Some(_)) => End::Outgoing,
                (true, None) => End::Unanswered,
                (false, Some(_)) => End::Incoming,
                (false, None) if l.by_us => End::Refused,
                (false, None) => End::Missed,
            };
            let past = PastCall {
                id: self.store.id(),
                number: l.call.number.clone(),
                end,
                at: l.began,
                length: l.call.since.map_or(0, |s| (now() - s).clamp(0, i64::from(u32::MAX)) as u32),
                seen: end != End::Missed,
            };
            self.store.calls.push(past.clone());
            self.store.save_calls();
            l.call.stage = Stage::Over;
            let mut all = self.calls();
            all.push(l.call);
            self.tell(&News::Calls(all));
            if end == End::Missed {
                self.tell(&News::Missed(past));
            }
            self.tell(&News::Changed);
            if let (Some(r), Some(m)) = (&self.radio, &self.modem) {
                if lines.iter().any(|l| l.path == path) {
                    let (mut r, modem) = (r.another(), m.path.clone());
                    std::thread::spawn(move || r.forget_call(&modem, &path));
                }
            }
        }
        if changed {
            self.tell(&News::Calls(self.calls()));
        }
    }

    fn path_of(&self, id: u32) -> Option<String> {
        self.live.iter().find(|(_, l)| l.call.id == id).map(|(p, _)| p.clone())
    }

    // ——— Messages

    fn take_messages(&mut self) {
        let Some(m) = &self.modem else { return };
        let new: Vec<mm::Sms> = m.texts.iter().filter(|t| t.text == Text::Received && !self.taken.contains(&t.path)).cloned().collect();
        let modem = m.path.clone();
        for t in new {
            let at = t.at.unwrap_or_else(now);
            // Still on the card after a start: it could not be deleted there.
            let known = t.at.is_some() && self.store.messages.iter().any(|m| m.fate == Fate::Received && m.at == at && m.number == t.number && m.text == t.body);
            if !known {
                let id = self.store.id();
                let message = Message { id, number: t.number, text: t.body, at, fate: Fate::Received, read: false };
                self.store.messages.push(message.clone());
                if !self.store.save_messages() {
                    // It stays on the card and comes again.
                    self.store.messages.pop();
                    continue;
                }
                self.tell(&News::Message(message));
            }
            self.taken.insert(t.path.clone());
            if let Some(r) = &self.radio {
                let (mut r, modem) = (r.another(), modem.clone());
                std::thread::spawn(move || r.forget_text(&modem, &t.path));
            }
        }
    }

    fn send(&mut self, id: u64, to: String, text: String) {
        let Some((r, m)) = self.radio.as_ref().zip(self.modem.as_ref()) else { return self.sent(id, false) };
        let (mut r, modem, post) = (r.another(), m.path.clone(), self.post.clone());
        std::thread::spawn(move || {
            let sent = r.send(&modem, &to, &text).inspect_err(|e| eprintln!("[favor-celld] a message is not sent: {e}")).is_ok();
            let _ = post.send(Word::Sent(id, sent));
        });
    }

    fn sent(&mut self, id: u64, ok: bool) {
        if let Some(m) = self.store.messages.iter_mut().find(|m| m.id == id) {
            m.fate = if ok { Fate::Sent } else { Fate::Failed };
            self.store.save_messages();
        }
        self.tell(&News::Changed);
    }

    // ——— Internet

    fn follow_way(&mut self) {
        let way = self.modem.as_ref().and_then(|m| m.ways.iter().find(|w| w.up && !w.interface.is_empty())).cloned();
        if self.up.as_ref().map(|u| &u.0) != way.as_ref() {
            self.count();
            if let Some((old, _)) = self.up.take() {
                if way.as_ref().is_none_or(|w| w.interface != old.interface) {
                    self.road.down(&old.interface);
                }
            }
            if let Some(w) = way {
                self.road.up(&w);
                let counters = self.road.counters(&w.interface);
                self.up = Some((w, counters));
                (self.failures, self.wait) = (0, None);
            }
        }
        self.follow_road();
    }

    fn follow_road(&mut self) {
        let online = match &self.up {
            Some((w, _)) => {
                let leads = self.road.leads(&w.interface);
                if leads {
                    let servers: Vec<_> = [&w.v4, &w.v6].into_iter().flatten().flat_map(|a| a.dns.iter().copied()).collect();
                    self.road.names(&servers);
                }
                leads
            }
            None => false,
        };
        if self.told.online != online {
            let s = State { online, ..self.state() };
            self.told = s.clone();
            self.tell(&News::State(s));
        }
    }

    fn count(&mut self) {
        self.counted = Instant::now();
        let Some((w, last)) = &mut self.up else { return };
        let Some((r, s)) = self.road.counters(&w.interface) else { return };
        // Counters begin anew with the interface.
        let since = |n: u64, l: u64| if n >= l { n - l } else { n };
        let (lr, ls) = last.replace((r, s)).unwrap_or((r, s));
        let t = &mut self.store.traffic;
        let month = month(now());
        if t.month != month {
            *t = Traffic { month, ..Traffic::default() };
        }
        let (r, s) = (since(r, lr), since(s, ls));
        if r + s > 0 {
            (t.received, t.sent) = (t.received + r, t.sent + s);
            self.store.save_traffic();
        }
    }

    // ——— What should be

    fn wants_internet(&self, m: &Modem) -> bool {
        let s = &self.store.settings;
        s.radio && s.internet && (m.network == Network::Home || m.network == Network::Roaming && s.roaming)
    }

    /// The next thing to do so that the modem is as the settings say.
    fn next_job(&self) -> Option<Job> {
        let m = self.modem.as_ref()?;
        let s = &self.store.settings;
        if m.busy || m.sim != Sim::Ready {
            return None;
        }
        // Nothing is changed under a call.
        if !self.live.is_empty() {
            return None;
        }
        if s.radio != m.enabled {
            return Some(Job::Enable(s.radio));
        }
        if !m.enabled {
            return None;
        }
        if wanted_mode(m, s.limit).is_some_and(|w| w.0 != m.mode.0 && self.mode != Some(w)) {
            return Some(Job::Mode);
        }
        let up = m.ways.iter().any(|w| w.up);
        match (self.wants_internet(m), up) {
            (true, false) if matches!(m.network, Network::Home | Network::Roaming) => Some(Job::Connect),
            (false, true) => Some(Job::Disconnect),
            _ => None,
        }
    }

    fn apns(&self) -> Vec<Apn> {
        let s = &self.store.settings;
        if !s.apn.is_empty() {
            return vec![Apn { name: s.apn.clone(), user: s.apn_user.clone(), password: s.apn_password.clone() }];
        }
        apn::candidates(&self.modem.as_ref().map(|m| m.home.clone()).unwrap_or_default())
    }

    fn settle(&mut self) {
        if self.job.is_some() || self.wait.is_some_and(|w| w > Instant::now()) {
            return;
        }
        let Some(job) = self.next_job() else { return };
        let Some((r, m)) = self.radio.as_ref().zip(self.modem.as_ref()) else { return };
        let (mut r, modem, post) = (r.another(), m.path.clone(), self.post.clone());
        let mode = wanted_mode(m, self.store.settings.limit);
        let roaming = self.store.settings.roaming;
        let all = self.apns();
        let apn = all[self.apn % all.len()].clone();
        self.job = Some(job);
        if job == Job::Mode {
            self.mode = mode;
        }
        std::thread::spawn(move || {
            let done = match job {
                Job::Enable(on) => r.enable(&modem, on),
                Job::Mode => mode.map_or(Ok(()), |m| r.hold_to(&modem, m)),
                Job::Connect => r.connect(&modem, &apn, roaming),
                Job::Disconnect => r.disconnect(&modem),
            };
            if let Err(e) = &done {
                eprintln!("[favor-celld] {job:?}: {e}");
            }
            let _ = post.send(Word::Done(job, done.is_ok()));
        });
    }

    fn done(&mut self, job: Job, ok: bool) {
        self.job = None;
        if ok {
            (self.failures, self.wait) = (0, None);
        } else {
            // All access points are tried one after another before a longer wait.
            let mut wait = AGAIN[(self.failures).min(AGAIN.len() - 1)];
            if job == Job::Connect {
                self.apn += 1;
                if self.apn % self.apns().len() != 0 {
                    wait = 1;
                } else {
                    self.failures += 1;
                }
            } else {
                self.failures += 1;
                self.mode = None;
            }
            self.wait = Some(Instant::now() + Duration::from_secs(wait));
        }
        self.look();
    }

    // ——— Windows

    fn modem_path(&self) -> Result<String, Failure> {
        self.modem.as_ref().map(|m| m.path.clone()).ok_or(Failure::NoModem)
    }

    /// Does something with the modem aside and answers when it is over.
    fn aside(&self, mut to: UnixStream, f: impl FnOnce(&mut dyn Radio) -> Answer + Send + 'static) {
        let Some(r) = &self.radio else { return reply(&mut to, &Err(Failure::NoModem)) };
        let (mut r, post) = (r.another(), self.post.clone());
        std::thread::spawn(move || {
            let a = f(&mut *r);
            reply(&mut to, &a);
            let _ = post.send(Word::Changed);
        });
    }

    fn set(&mut self, s: Settings) -> Answer {
        let before = std::mem::replace(&mut self.store.settings, s);
        if !self.store.save_settings() {
            self.store.settings = before;
            return Err(Failure::NotSaved);
        }
        let s = &self.store.settings;
        let other_way = (&s.apn, &s.apn_user, &s.apn_password) != (&before.apn, &before.apn_user, &before.apn_password);
        (self.failures, self.wait) = (0, None);
        if other_way {
            self.apn = 0;
            if let (Some(r), Some(m), Some(_)) = (&self.radio, &self.modem, &self.up) {
                // It comes back over the new access point by itself.
                let (mut r, modem) = (r.another(), m.path.clone());
                std::thread::spawn(move || r.disconnect(&modem));
            }
        }
        self.settle();
        self.tell_state();
        Ok(Reply::Done)
    }

    fn dial(&mut self, typed: &str, sure: bool, mut to: UnixStream) {
        let checked = || {
            let number = number::clean(typed).filter(|n| !number::is_code(n)).ok_or(Failure::BadRequest)?;
            let m = self.modem.as_ref().ok_or(Failure::NoModem)?;
            let help = number::is_emergency(&number, &m.emergency);
            if help && !sure {
                return Err(Failure::AskFirst);
            }
            if !m.voice || !m.enabled {
                return Err(Failure::NoNetwork);
            }
            // Any network takes a call for help.
            if !help && !matches!(m.network, Network::Home | Network::Roaming) {
                return Err(Failure::NoNetwork);
            }
            Ok((m.path.clone(), number))
        };
        match checked() {
            Ok((modem, number)) => self.aside(to, move |r| r.dial(&modem, &number).map(|_| Reply::Done).map_err(refused)),
            Err(e) => reply(&mut to, &Err(e)),
        }
    }

    fn asked(&mut self, what: Ask, mut to: UnixStream) {
        let answer = match what {
            Ask::State => Ok(Reply::State(self.state())),
            Ask::Set(s) => self.set(s),
            Ask::Now => Ok(Reply::Calls(self.calls())),
            Ask::History => Ok(Reply::History(self.store.calls.clone())),
            Ask::Messages => Ok(Reply::Messages(self.store.messages.clone())),
            Ask::ForgetCalls { ids } => {
                self.store.calls.retain(|c| !ids.contains(&c.id));
                self.saved(|s| s.save_calls())
            }
            Ask::SeenCalls => {
                self.store.calls.iter_mut().for_each(|c| c.seen = true);
                self.saved(|s| s.save_calls())
            }
            Ask::ForgetMessages { ids } => {
                self.store.messages.retain(|m| !ids.contains(&m.id));
                self.saved(|s| s.save_messages())
            }
            Ask::Read { number } => {
                self.store.messages.iter_mut().filter(|m| number::same(&m.number, &number)).for_each(|m| m.read = true);
                self.saved(|s| s.save_messages())
            }
            Ask::Send { to: number, text } => match number::clean(&number) {
                Some(n) if !text.is_empty() && text.len() <= 8000 => {
                    let id = self.store.id();
                    self.store.messages.push(Message { id, number: n.clone(), text: text.clone(), at: now(), fate: Fate::Sending, read: true });
                    let a = self.saved(|s| s.save_messages());
                    self.send(id, n, text);
                    a
                }
                _ => Err(Failure::BadRequest),
            },
            Ask::SendAgain { id } => match self.store.messages.iter_mut().find(|m| m.id == id && m.fate == Fate::Failed) {
                Some(m) => {
                    m.fate = Fate::Sending;
                    let (n, text) = (m.number.clone(), m.text.clone());
                    self.send(id, n, text);
                    self.tell(&News::Changed);
                    Ok(Reply::Done)
                }
                None => Err(Failure::BadRequest),
            },
            Ask::Dial { number, sure } => return self.dial(&number, sure, to),
            Ask::Answer { id } => match (self.path_of(id), self.modem_path()) {
                (Some(call), Ok(modem)) => {
                    let over = self.live.values().any(|l| l.call.id != id && l.call.stage == Stage::Talking);
                    return self.aside(to, move |r| r.answer(&modem, &call, over).map(|()| Reply::Done).map_err(refused));
                }
                _ => Err(Failure::BadRequest),
            },
            Ask::HangUp { id } => match self.live.iter_mut().find(|(_, l)| l.call.id == id) {
                Some((path, l)) => {
                    l.by_us = true;
                    let path = path.clone();
                    return self.aside(to, move |r| r.hang_up(&path).map(|()| Reply::Done).map_err(refused));
                }
                None => Err(Failure::BadRequest),
            },
            Ask::Tones { id, tones } if tones.len() <= 32 && tones.chars().all(|c| c.is_ascii_digit() || matches!(c, '*' | '#' | 'A'..='D')) => match self.path_of(id) {
                Some(path) => return self.aside(to, move |r| r.tones(&path, &tones).map(|()| Reply::Done).map_err(refused)),
                None => Err(Failure::BadRequest),
            },
            Ask::Code { code } if !code.is_empty() && code.len() <= 160 => match self.modem_path() {
                Ok(modem) => {
                    return self.aside(to, move |r| r.code(&modem, &code).map(|(text, asks)| Reply::Said { text, asks }).map_err(refused));
                }
                Err(e) => Err(e),
            },
            Ask::EndCode => match self.modem_path() {
                Ok(modem) => return self.aside(to, move |r| r.end_code(&modem).map(|()| Reply::Done).map_err(refused)),
                Err(e) => Err(e),
            },
            Ask::Pin { pin } => match self.card(&[&pin]) {
                Ok(sim) => return self.aside(to, move |r| r.pin(&sim, &pin).map(|()| Reply::Done).map_err(wrong_code)),
                Err(e) => Err(e),
            },
            Ask::Puk { puk, pin } => match self.card(&[&puk, &pin]) {
                Ok(sim) => return self.aside(to, move |r| r.puk(&sim, &puk, &pin).map(|()| Reply::Done).map_err(wrong_code)),
                Err(e) => Err(e),
            },
            Ask::Tones { .. } | Ask::Code { .. } | Ask::Follow => Err(Failure::BadRequest),
        };
        reply(&mut to, &answer);
    }

    fn saved(&mut self, save: impl FnOnce(&mut Store) -> bool) -> Answer {
        let ok = save(&mut self.store);
        self.tell(&News::Changed);
        self.tell_state();
        if ok { Ok(Reply::Done) } else { Err(Failure::NotSaved) }
    }

    /// The card, for codes that look like codes: a try less is a real loss.
    fn card(&self, codes: &[&String]) -> Result<String, Failure> {
        if codes.iter().any(|c| !(4..=8).contains(&c.len()) || !c.bytes().all(|b| b.is_ascii_digit())) {
            return Err(Failure::BadRequest);
        }
        self.modem.as_ref().map(|m| m.sim_path.clone()).filter(|p| !p.is_empty()).ok_or(Failure::NoModem)
    }

    fn hear(&mut self, w: Word) -> bool {
        match w {
            Word::Radio(r) => {
                self.radio = r;
                self.look();
            }
            Word::Changed => self.look(),
            Word::Card(there) => {
                self.card = Some(there);
                self.compare_card();
            }
            Word::Networks => self.follow_road(),
            Word::Ask(what, to) => self.asked(what, to),
            Word::Joined(mut c) => {
                let first = [News::State(self.state()), News::Calls(self.calls())];
                let ok = first.iter().all(|n| serde_json::to_string(n).is_ok_and(|l| c.out.write_all((l + "\n").as_bytes()).is_ok()));
                if ok && self.clients.len() < CLIENTS {
                    self.clients.push(c);
                }
            }
            Word::Left(id) => self.clients.retain(|c| c.id != id),
            Word::Done(job, ok) => self.done(job, ok),
            Word::Sent(id, ok) => self.sent(id, ok),
            Word::Quit => return false,
        }
        true
    }

    fn rest(&self) -> Option<Duration> {
        let wait = self.wait.filter(|_| self.job.is_none()).map(|w| w.saturating_duration_since(Instant::now()));
        let count = self.told.online.then(|| COUNT.saturating_sub(self.counted.elapsed()));
        wait.into_iter().chain(count).min()
    }

    /// One word, with the like ones that wait behind it: ModemManager tells much at once.
    fn turn(&mut self, words: &Receiver<Word>) -> bool {
        let first = match self.rest() {
            Some(t) => words.recv_timeout(t),
            None => words.recv().map_err(|_| RecvTimeoutError::Disconnected),
        };
        let first = match first {
            Ok(w) => w,
            Err(RecvTimeoutError::Disconnected) => return false,
            Err(RecvTimeoutError::Timeout) => {
                if self.counted.elapsed() >= COUNT {
                    self.count();
                }
                if self.wait.is_some_and(|w| w <= Instant::now()) {
                    self.wait = None;
                    self.settle();
                }
                return true;
            }
        };
        let (mut changed, mut networks) = (false, false);
        let mut all = vec![first];
        all.extend(words.try_iter());
        for w in all {
            match w {
                Word::Changed => changed = true,
                Word::Networks => networks = true,
                w => {
                    if !self.hear(w) {
                        return false;
                    }
                }
            }
        }
        if changed {
            self.hear(Word::Changed);
        } else if networks {
            self.hear(Word::Networks);
        }
        true
    }
}

fn refused(e: String) -> Failure {
    eprintln!("[favor-celld] the modem refused: {e}");
    Failure::Refused
}

fn wrong_code(e: String) -> Failure {
    if e.ends_with("IncorrectPassword") || e.ends_with("SimPuk") || e.ends_with("SimPin") { Failure::WrongCode } else { refused(e) }
}

fn reply(to: &mut UnixStream, a: &Answer) {
    if let Ok(l) = serde_json::to_string(a) {
        let _ = to.write_all((l + "\n").as_bytes());
    }
}

/// Root, or our own windows of the person this session belongs to: calls cost money and messages
/// are read by nobody else.
fn may_ask(uid: u32, program: &Path) -> bool {
    let session = favor_config::session_account().map_or(favor_config::SESSION_UID, |a| a.1);
    uid == 0 || uid == session && ["/usr/bin/favor-settings", "/usr/bin/favor-comp", "/usr/bin/favor-phone"].iter().any(|p| program == Path::new(p))
}

fn peer(s: &UnixStream) -> Option<(u32, PathBuf)> {
    // SAFETY: a zeroed ucred of the size passed along.
    let c = unsafe {
        let mut c: libc::ucred = std::mem::zeroed();
        let mut n = std::mem::size_of::<libc::ucred>() as libc::socklen_t;
        let r = libc::getsockopt(s.as_raw_fd(), libc::SOL_SOCKET, libc::SO_PEERCRED, std::ptr::addr_of_mut!(c).cast(), &mut n);
        (r == 0).then_some(c)?
    };
    Some((c.uid, std::fs::read_link(format!("/proc/{}/exe", c.pid)).unwrap_or_default()))
}

fn attend(mut s: UnixStream, id: u64, post: &Post) {
    let _ = s.set_read_timeout(Some(Duration::from_secs(1)));
    let _ = s.set_write_timeout(Some(Duration::from_millis(500)));
    let Ok(copy) = s.try_clone() else { return };
    let mut hear = BufReader::new(copy);
    let mut line = String::new();
    let read = (&mut hear).take(64 << 10).read_line(&mut line);
    let ask = read.ok().and_then(|_| serde_json::from_str::<Ask>(&line).ok());
    if !peer(&s).is_some_and(|(uid, program)| may_ask(uid, &program)) {
        return reply(&mut s, &Err(Failure::Denied));
    }
    match ask {
        None => reply(&mut s, &Err(Failure::BadRequest)),
        Some(Ask::Follow) => {
            let Ok(out) = s.try_clone() else { return };
            let _ = s.set_read_timeout(None);
            let _ = post.send(Word::Joined(Client { id, out }));
            // Nothing more is said; the end is what is waited for.
            while hear.read(&mut [0; 64]).is_ok_and(|n| n > 0) {}
            let _ = post.send(Word::Left(id));
        }
        Some(a) => {
            let _ = post.send(Word::Ask(a, s));
        }
    }
}

static BELL: AtomicI32 = AtomicI32::new(-1);

extern "C" fn on_signal(_: libc::c_int) {
    // SAFETY: write is allowed in a handler; the descriptor stays open.
    unsafe { libc::write(BELL.load(Ordering::Relaxed), [1u8].as_ptr().cast(), 1) };
}

/// ModemManager while it runs, and whether it is to start again at once.
static MANAGER: AtomicI32 = AtomicI32::new(0);
static ANEW: AtomicBool = AtomicBool::new(false);

pub fn start_manager_anew() {
    let pid = MANAGER.load(Ordering::Relaxed);
    if pid > 0 {
        ANEW.store(true, Ordering::Relaxed);
        // SAFETY: a signal to our own child.
        unsafe { libc::kill(pid, libc::SIGTERM) };
    }
}

/// `favor-modem` says whether there is a card.
fn hear_cards(path: &Path, post: &Post) -> std::io::Result<()> {
    let _ = std::fs::remove_file(path);
    let s = UnixDatagram::bind(path)?;
    std::fs::set_permissions(path, std::fs::Permissions::from_mode(0o600))?;
    let mut word = [0];
    while s.recv(&mut word).is_ok() {
        let _ = post.send(Word::Card(word == *b"1"));
    }
    Ok(())
}

/// ModemManager runs only where there is a modem, and for as long as this service.
fn keep_modem_manager(post: Post) {
    const PROGRAM: &str = "/usr/sbin/ModemManager";
    let (tell, there) = std::sync::mpsc::channel();
    std::thread::spawn(move || {
        let _ = watch::devices(|| {
            let _ = tell.send(());
        });
    });
    while !watch::is_modem_there(Path::new("/sys")) {
        if there.recv().is_err() {
            return;
        }
        while there.try_recv().is_ok() {}
    }
    {
        let post = post.clone();
        std::thread::spawn(move || loop {
            if let Ok(b) = mm::Bus::open() {
                let _ = post.send(Word::Radio(Some(b.another())));
                let _ = b.listen(|| {
                    let _ = post.send(Word::Changed);
                });
                let _ = post.send(Word::Radio(None));
            }
            std::thread::sleep(Duration::from_secs(5));
        });
    }
    if !Path::new(PROGRAM).is_file() {
        return;
    }
    let guarded = ["/usr/lib/polkit-1/polkitd", "/usr/libexec/polkitd"].iter().any(|p| Path::new(p).is_file());
    if guarded && !mm::wait_for_permissions(Duration::from_secs(20)) {
        eprintln!("[favor-celld] polkit is not on the bus");
    }
    loop {
        use std::os::unix::process::CommandExt;
        let mut c = std::process::Command::new(PROGRAM);
        // Its log would have numbers in it.
        c.stdin(std::process::Stdio::null()).stdout(std::process::Stdio::null()).stderr(std::process::Stdio::null());
        // SAFETY: a plain call between fork and exec.
        unsafe {
            c.pre_exec(|| {
                libc::prctl(libc::PR_SET_PDEATHSIG, libc::SIGTERM);
                Ok(())
            })
        };
        let ended = c.spawn().and_then(|mut c| {
            MANAGER.store(c.id() as i32, Ordering::Relaxed);
            let ended = c.wait();
            MANAGER.store(0, Ordering::Relaxed);
            ended
        });
        let anew = ANEW.swap(false, Ordering::Relaxed);
        match ended {
            Ok(_) if anew => {}
            Ok(s) => eprintln!("[favor-celld] ModemManager ended: {s}"),
            Err(e) => eprintln!("[favor-celld] ModemManager: {e}"),
        }
        std::thread::sleep(Duration::from_secs(if anew { 1 } else { 10 }));
    }
}

pub fn run() -> std::io::Result<()> {
    // SAFETY: always safe.
    if unsafe { libc::geteuid() } != 0 {
        return Err(std::io::Error::new(std::io::ErrorKind::PermissionDenied, "the service runs as root"));
    }
    let path = crate::socket();
    let dir = path.parent().unwrap_or(Path::new("/run")).to_path_buf();
    std::fs::create_dir_all(&dir)?;
    std::fs::set_permissions(&dir, std::fs::Permissions::from_mode(0o755))?;
    let _ = std::fs::remove_file(&path);
    let socket: UnixListener = favor_config::sock::bind_private(&path)?;
    // Anyone may ask; the service looks who it is.
    std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o666))?;
    let (post, words) = std::sync::mpsc::channel();
    let (mut stop, stopped) = UnixStream::pair()?;
    BELL.store(stopped.into_raw_fd(), Ordering::Relaxed);
    for s in [libc::SIGTERM, libc::SIGINT] {
        // SAFETY: the handler only writes to the socket above.
        unsafe { libc::signal(s, on_signal as *const () as libc::sighandler_t) };
    }
    let end = post.clone();
    std::thread::spawn(move || {
        let _ = stop.read_exact(&mut [0]);
        let _ = end.send(Word::Quit);
    });
    let manager = post.clone();
    std::thread::spawn(move || keep_modem_manager(manager));
    let (cards, at) = (post.clone(), dir.join("card.sock"));
    std::thread::spawn(move || {
        if let Err(e) = hear_cards(&at, &cards) {
            eprintln!("[favor-celld] cards: {e}");
        }
    });
    let networks = post.clone();
    std::thread::spawn(move || {
        let _ = watch::networks(|| {
            let _ = networks.send(Word::Networks);
        });
    });
    let door = post.clone();
    std::thread::spawn(move || {
        for (id, s) in socket.incoming().flatten().enumerate() {
            let post = door.clone();
            std::thread::spawn(move || attend(s, id as u64, &post));
        }
    });
    let mut w = Worker::new(&favor_config::favor_root(), Box::new(crate::route::System), post);
    while w.turn(&words) {}
    w.count();
    let _ = std::fs::remove_file(path);
    Ok(())
}

#[cfg(test)]
#[path = "tests.rs"]
mod tests;
