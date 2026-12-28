//! The service with a pretended modem. No number here belongs to anybody.

use super::*;
use crate::mm::{Address, Done, Line, Sms, Way};
use std::sync::{Arc, Mutex};

const ONE: &str = "+380440000001";

#[derive(Default)]
struct Pretend {
    modem: Option<Modem>,
    asked: Vec<String>,
    /// These access points work.
    apns: Vec<String>,
    refuses: bool,
}

#[derive(Clone)]
struct Fake(Arc<Mutex<Pretend>>);

impl Fake {
    fn did(&self, what: String) -> Done {
        let mut p = self.0.lock().unwrap();
        p.asked.push(what);
        if p.refuses { Err("no".into()) } else { Ok(()) }
    }

    fn change(&self, f: impl FnOnce(&mut Modem)) {
        f(self.0.lock().unwrap().modem.as_mut().unwrap());
    }

    fn asked(&self) -> Vec<String> {
        std::mem::take(&mut self.0.lock().unwrap().asked)
    }
}

fn way() -> Way {
    let v4 = Address { fixed: Some(("10.0.0.2".parse().unwrap(), 30)), dns: vec!["10.0.0.3".parse().unwrap()], ..Address::default() };
    Way { path: "/b".into(), up: true, interface: "wwan0".into(), v4: Some(v4), v6: None }
}

impl Radio for Fake {
    fn look(&mut self) -> Option<Modem> {
        self.0.lock().unwrap().modem.clone()
    }
    fn enable(&mut self, _: &str, on: bool) -> Done {
        self.did(format!("enable {on}"))?;
        self.change(|m| {
            m.enabled = on;
            m.network = if on { Network::Home } else { Network::Off };
            if !on {
                m.ways.clear();
            }
        });
        Ok(())
    }
    fn pin(&mut self, _: &str, pin: &str) -> Done {
        self.did("pin".into())?;
        if pin != "0000" {
            return Err("org.freedesktop.ModemManager1.Error.MobileEquipment.IncorrectPassword".into());
        }
        self.change(|m| m.sim = Sim::Ready);
        Ok(())
    }
    fn puk(&mut self, _: &str, _: &str, _: &str) -> Done {
        self.did("puk".into())
    }
    fn hold_to(&mut self, _: &str, mode: (u32, u32)) -> Done {
        self.did(format!("mode {mode:?}"))?;
        self.change(|m| m.mode = mode);
        Ok(())
    }
    fn connect(&mut self, _: &str, apn: &Apn, roaming: bool) -> Done {
        self.did(format!("connect {:?} {roaming}", apn.name))?;
        let good = self.0.lock().unwrap().apns.contains(&apn.name);
        if !good {
            return Err("no such access point".into());
        }
        self.change(|m| m.ways = vec![way()]);
        Ok(())
    }
    fn disconnect(&mut self, _: &str) -> Done {
        self.did("disconnect".into())?;
        self.change(|m| m.ways.clear());
        Ok(())
    }
    fn dial(&mut self, _: &str, number: &str) -> Result<String, String> {
        self.did("dial".into())?;
        self.change(|m| m.calls.push(Line { path: "/c9".into(), number: number.into(), outgoing: true, stage: Stage::Dialing }));
        Ok("/c9".into())
    }
    fn answer(&mut self, _: &str, _: &str, over: bool) -> Done {
        self.did(format!("answer {over}"))
    }
    fn hang_up(&mut self, call: &str) -> Done {
        self.did("hang up".into())?;
        self.change(|m| m.calls.iter_mut().filter(|c| c.path == call).for_each(|c| c.stage = Stage::Over));
        Ok(())
    }
    fn tones(&mut self, _: &str, tones: &str) -> Done {
        self.did(format!("tones {tones}"))
    }
    fn forget_call(&mut self, _: &str, call: &str) -> Done {
        self.change(|m| m.calls.retain(|c| c.path != call));
        Ok(())
    }
    fn code(&mut self, _: &str, code: &str) -> Result<(String, bool), String> {
        self.did(format!("code {code}"))?;
        Ok(("1.00".into(), false))
    }
    fn end_code(&mut self, _: &str) -> Done {
        self.did("end code".into())
    }
    fn send(&mut self, _: &str, _: &str, _: &str) -> Done {
        self.did("send".into())
    }
    fn forget_text(&mut self, _: &str, text: &str) -> Done {
        self.did(format!("forget {text}"))?;
        self.change(|m| m.texts.retain(|t| t.path != text));
        Ok(())
    }
    fn another(&self) -> Box<dyn Radio> {
        Box::new(self.clone())
    }
}

#[derive(Clone, Default)]
struct Roads(Arc<Mutex<(Vec<String>, bool, (u64, u64))>>);

impl Road for Roads {
    fn up(&mut self, way: &Way) {
        self.0.lock().unwrap().0.push(format!("up {}", way.interface));
    }
    fn down(&mut self, interface: &str) {
        self.0.lock().unwrap().0.push(format!("down {interface}"));
    }
    fn leads(&mut self, _: &str) -> bool {
        self.0.lock().unwrap().1
    }
    fn names(&mut self, servers: &[std::net::IpAddr]) {
        self.0.lock().unwrap().0.push(format!("names {servers:?}"));
    }
    fn manager_anew(&mut self) {
        self.0.lock().unwrap().0.push("anew".into());
    }
    fn counters(&mut self, _: &str) -> Option<(u64, u64)> {
        Some(self.0.lock().unwrap().2)
    }
}

struct Stand {
    _dir: tempfile::TempDir,
    w: Worker,
    words: Receiver<Word>,
    fake: Fake,
    roads: Roads,
}

fn card() -> Modem {
    Modem {
        path: "/m".into(),
        sim: Sim::Ready,
        sim_path: "/s".into(),
        enabled: true,
        network: Network::Home,
        home: "25599".into(),
        operator: "Net".into(),
        generation: Generation::G4,
        signal: 62,
        voice: true,
        modes: vec![(0b10, 0), (0b110, 0), (0b1110, 0b1000), (0b11110, 0b10000)],
        mode: (0b11110, 0b10000),
        ..Modem::default()
    }
}

impl Stand {
    fn new(m: Modem) -> Self {
        let dir = tempfile::tempdir().unwrap();
        let (post, words) = std::sync::mpsc::channel();
        let fake = Fake(Arc::new(Mutex::new(Pretend { modem: Some(m), apns: vec![String::new()], ..Pretend::default() })));
        let roads = Roads::default();
        let w = Worker::new(dir.path(), Box::new(roads.clone()), post);
        let mut s = Self { _dir: dir, w, words, fake, roads };
        let fake = s.fake.clone();
        s.w.hear(Word::Radio(Some(Box::new(fake))));
        s.settle();
        s
    }

    /// Until nothing happens any more.
    fn settle(&mut self) {
        while let Ok(w) = self.words.recv_timeout(Duration::from_millis(60)) {
            self.w.hear(w);
        }
    }

    fn changed(&mut self) {
        self.w.hear(Word::Changed);
        self.settle();
    }

    fn ask(&mut self, a: Ask) -> Answer {
        let (mine, theirs) = UnixStream::pair().unwrap();
        mine.set_read_timeout(Some(Duration::from_secs(5))).unwrap();
        self.w.hear(Word::Ask(a, theirs));
        let mut l = String::new();
        BufReader::new(mine).read_line(&mut l).unwrap();
        self.settle();
        serde_json::from_str(&l).unwrap()
    }

    fn follow(&mut self) -> BufReader<UnixStream> {
        let (mine, theirs) = UnixStream::pair().unwrap();
        mine.set_read_timeout(Some(Duration::from_millis(50))).unwrap();
        self.w.hear(Word::Joined(Client { id: 1, out: theirs }));
        let mut b = BufReader::new(mine);
        news(&mut b);
        b
    }

    fn set(&mut self, f: impl FnOnce(&mut Settings)) {
        let mut s = self.w.store.settings.clone();
        f(&mut s);
        assert!(matches!(self.ask(Ask::Set(s)), Ok(Reply::Done)));
    }
}

fn news(b: &mut BufReader<UnixStream>) -> Vec<News> {
    let mut out = Vec::new();
    let mut l = String::new();
    while b.read_line(&mut l).is_ok_and(|n| n > 0) {
        out.push(serde_json::from_str(&l).unwrap());
        l.clear();
    }
    out
}

fn call(path: &str, stage: Stage) -> Line {
    Line { path: path.into(), number: ONE.into(), outgoing: false, stage }
}

#[test]
fn the_internet_comes_up_by_itself_and_steps_back_for_wifi() {
    let mut s = Stand::new(card());
    assert_eq!(s.fake.asked(), ["connect \"\" false"]);
    assert_eq!(s.roads.0.lock().unwrap().0, ["up wwan0"]);
    assert!(!s.w.state().online, "Wi-Fi leads");
    s.roads.0.lock().unwrap().1 = true;
    s.w.hear(Word::Networks);
    assert!(s.w.state().online);
    assert!(s.roads.0.lock().unwrap().0.contains(&"names [10.0.0.3]".to_string()));
    s.set(|s| s.internet = false);
    s.changed();
    assert_eq!(s.fake.asked(), ["disconnect"]);
    assert!(s.roads.0.lock().unwrap().0.contains(&"down wwan0".to_string()) && !s.w.state().online);
}

#[test]
fn abroad_there_is_no_internet_without_a_word_of_the_person() {
    let mut s = Stand::new(Modem { network: Network::Roaming, ..card() });
    assert!(s.fake.asked().is_empty());
    s.set(|s| s.roaming = true);
    assert_eq!(s.fake.asked(), ["connect \"\" true"]);
    s.set(|s| s.roaming = false);
    s.changed();
    assert_eq!(s.fake.asked(), ["disconnect"]);
}

#[test]
fn an_own_access_point_is_the_only_one_tried() {
    let mut s = Stand::new(card());
    s.fake.asked();
    s.fake.0.lock().unwrap().apns = vec!["own.example".into()];
    s.set(|s| s.apn = "own.example".into());
    s.changed();
    assert_eq!(s.fake.asked(), ["disconnect", "connect \"own.example\" false"]);
    assert!(s.w.up.is_some());
}

#[test]
fn a_refusal_is_not_repeated_at_once() {
    let mut s = Stand::new(Modem { network: Network::Searching, ..card() });
    s.fake.0.lock().unwrap().refuses = true;
    s.fake.change(|m| m.network = Network::Home);
    s.changed();
    assert_eq!(s.fake.asked().len(), 1);
    s.changed();
    s.changed();
    assert!(s.fake.asked().is_empty());
    assert!(s.w.rest().is_some_and(|t| t > Duration::from_secs(5)));
    // Another network: a new chance.
    s.fake.0.lock().unwrap().refuses = false;
    s.fake.change(|m| m.network = Network::Searching);
    s.changed();
    s.fake.change(|m| m.network = Network::Home);
    s.changed();
    assert!(s.w.up.is_some());
}

#[test]
fn the_radio_and_the_generation_follow_the_settings() {
    let mut s = Stand::new(card());
    assert_eq!(s.w.state().limits, [Generation::G5, Generation::G4, Generation::G3, Generation::G2]);
    s.fake.asked();
    s.set(|s| s.limit = Generation::G3);
    s.changed();
    assert_eq!(s.fake.asked(), ["mode (6, 0)"]);
    s.set(|s| s.radio = false);
    s.changed();
    assert_eq!(s.fake.asked(), ["enable false"]);
    assert_eq!((s.w.state().network, s.w.state().bars), (Network::Off, 0));
    // Kept over a start of the service.
    assert_eq!(Store::open(s._dir.path()).settings.limit, Generation::G3);
}

#[test]
fn a_locked_card_asks_for_its_pin() {
    let mut s = Stand::new(Modem { sim: Sim::Pin { tries: Some(3) }, enabled: false, network: Network::Off, ..card() });
    assert!(s.fake.asked().is_empty(), "nothing before the card is open");
    assert_eq!(s.ask(Ask::Pin { pin: "12".into() }).err(), Some(Failure::BadRequest));
    assert!(s.fake.asked().is_empty(), "no try is lost");
    assert_eq!(s.ask(Ask::Pin { pin: "1234".into() }).err(), Some(Failure::WrongCode));
    assert!(s.ask(Ask::Pin { pin: "0000".into() }).is_ok());
    s.changed();
    assert_eq!(s.fake.asked(), ["pin", "pin", "enable true", "connect \"\" false"]);
}

#[test]
fn a_call_that_nobody_took_is_missed_and_told_once() {
    let mut s = Stand::new(card());
    let mut f = s.follow();
    s.fake.change(|m| m.calls = vec![call("/c1", Stage::Incoming)]);
    s.changed();
    let n = news(&mut f);
    assert!(n.iter().any(|n| matches!(n, News::Calls(c) if c.len() == 1 && c[0].stage == Stage::Incoming && c[0].number == ONE)));
    s.fake.change(|m| m.calls[0].stage = Stage::Over);
    s.changed();
    s.changed();
    let n = news(&mut f);
    assert_eq!(n.iter().filter(|n| matches!(n, News::Missed(_))).count(), 1);
    assert!(s.fake.0.lock().unwrap().modem.as_ref().unwrap().calls.is_empty(), "the modem forgets it");
    assert_eq!((s.w.state().missed, s.w.store.calls.len()), (1, 1));
    assert!(s.ask(Ask::SeenCalls).is_ok());
    assert_eq!(s.w.state().missed, 0);
}

#[test]
fn how_calls_end_is_told_apart() {
    let mut s = Stand::new(card());
    s.fake.change(|m| m.calls = vec![call("/c1", Stage::Incoming)]);
    s.changed();
    let id = s.w.calls()[0].id;
    assert!(s.ask(Ask::HangUp { id }).is_ok());
    s.changed();
    s.fake.change(|m| m.calls = vec![call("/c2", Stage::Incoming)]);
    s.changed();
    s.fake.change(|m| m.calls[0].stage = Stage::Talking);
    s.changed();
    assert!(s.w.calls()[0].since.is_some());
    // The line may simply be gone.
    s.fake.change(|m| m.calls.clear());
    s.changed();
    assert!(s.ask(Ask::Dial { number: ONE.into(), sure: false }).is_ok());
    s.changed();
    s.fake.change(|m| m.calls.clear());
    s.changed();
    let ends: Vec<End> = s.w.store.calls.iter().map(|c| c.end).collect();
    assert_eq!(ends, [End::Refused, End::Incoming, End::Unanswered]);
    assert_eq!(s.w.state().missed, 0);
}

#[test]
fn a_number_for_help_is_asked_about_first() {
    let mut s = Stand::new(Modem { emergency: vec!["1122".into()], ..card() });
    s.fake.asked();
    for n in ["112", "1122"] {
        assert_eq!(s.ask(Ask::Dial { number: n.into(), sure: false }).err(), Some(Failure::AskFirst));
    }
    s.fake.change(|m| m.network = Network::Searching);
    s.changed();
    assert_eq!(s.ask(Ask::Dial { number: ONE.into(), sure: false }).err(), Some(Failure::NoNetwork));
    assert_eq!(s.ask(Ask::Dial { number: "*100#".into(), sure: true }).err(), Some(Failure::BadRequest), "a code is no call");
    assert!(!s.fake.asked().iter().any(|a| a == "dial"));
}

#[test]
fn nothing_is_changed_under_a_call() {
    let mut s = Stand::new(card());
    s.fake.change(|m| m.calls = vec![call("/c1", Stage::Talking)]);
    s.changed();
    s.fake.asked();
    s.set(|s| s.limit = Generation::G2);
    assert!(s.fake.asked().is_empty());
    s.fake.change(|m| m.calls.clear());
    s.changed();
    assert_eq!(s.fake.asked(), ["mode (2, 0)"]);
}

#[test]
fn a_message_leaves_the_card_only_when_it_is_kept_here() {
    let mut s = Stand::new(card());
    s.fake.asked();
    let mut f = s.follow();
    let sms = |path: &str, text, body: &str| Sms { path: path.into(), text, number: "Bank".into(), body: body.into(), at: Some(1000) };
    s.fake.change(|m| m.texts = vec![sms("/t1", Text::Coming, "")]);
    s.changed();
    assert!(news(&mut f).is_empty(), "parts still come");
    s.fake.change(|m| m.texts = vec![sms("/t1", Text::Received, "Hello"), sms("/t2", Text::Other, "ours")]);
    s.changed();
    assert_eq!(news(&mut f).iter().filter(|n| matches!(n, News::Message(m) if m.text == "Hello" && !m.read)).count(), 1);
    assert_eq!(s.fake.asked(), ["forget /t1"]);
    assert_eq!(Store::open(s._dir.path()).messages.len(), 1);
    // It could not be deleted and is seen again after a start.
    s.w.taken.clear();
    s.fake.change(|m| m.texts = vec![sms("/t7", Text::Received, "Hello")]);
    s.changed();
    assert_eq!(s.w.store.messages.len(), 1);
    assert_eq!(s.w.state().unread, 1);
    assert!(s.ask(Ask::Read { number: "Bank".into() }).is_ok());
    assert_eq!(s.w.state().unread, 0);
}

#[test]
fn a_message_that_was_not_sent_can_be_sent_again() {
    let mut s = Stand::new(card());
    s.fake.0.lock().unwrap().refuses = true;
    assert!(s.ask(Ask::Send { to: "+380 44 000 00 01".into(), text: "Hi".into() }).is_ok());
    assert_eq!(s.w.store.messages[0].fate, Fate::Failed);
    assert_eq!(s.w.store.messages[0].number, ONE);
    s.fake.0.lock().unwrap().refuses = false;
    let id = s.w.store.messages[0].id;
    assert!(s.ask(Ask::SendAgain { id }).is_ok());
    assert_eq!(s.w.store.messages[0].fate, Fate::Sent);
    assert_eq!(s.ask(Ask::SendAgain { id }).err(), Some(Failure::BadRequest));
    assert_eq!(s.ask(Ask::Send { to: "Bank".into(), text: "Hi".into() }).err(), Some(Failure::BadRequest));
}

#[test]
fn traffic_is_counted_by_the_month() {
    let mut s = Stand::new(card());
    s.roads.0.lock().unwrap().2 = (1000, 100);
    s.w.count();
    s.roads.0.lock().unwrap().2 = (400, 40);
    s.w.count();
    assert_eq!((s.w.state().received, s.w.state().sent), (1400, 140), "counters that began anew");
    s.w.store.traffic.month -= 1;
    s.roads.0.lock().unwrap().2 = (500, 50);
    s.w.count();
    assert_eq!((s.w.state().received, s.w.state().sent), (100, 10));
    assert_eq!(month(0), 1970 * 12 - 2, "March is the first of its year here");
    assert_eq!(month(1_798_251_312) + 1, month(1_798_251_312 + 7 * 86400), "December, January");
}

#[test]
fn a_program_of_the_person_does_not_call() {
    let me = favor_config::session_account().map_or(favor_config::SESSION_UID, |a| a.1);
    assert!(may_ask(me, Path::new("/usr/bin/favor-phone")) && may_ask(0, Path::new("/usr/bin/anything")));
    assert!(!may_ask(me, Path::new("/usr/bin/curl")) && !may_ask(me + 1, Path::new("/usr/bin/favor-phone")));
}

#[test]
fn another_card_starts_modemmanager_anew() {
    let mut s = Stand::new(Modem { sim: Sim::Missing, enabled: false, network: Network::Off, ..card() });
    let anew = |s: &Stand| s.roads.0.lock().unwrap().0.iter().filter(|w| *w == "anew").count();
    s.w.hear(Word::Card(false));
    assert_eq!(anew(&s), 0, "it is right: no card");
    s.w.hear(Word::Card(true));
    s.changed();
    assert_eq!(anew(&s), 1, "once");
    // It looks still: nothing is decided before it knows.
    s.fake.change(|m| m.sim = Sim::Unknown);
    s.changed();
    s.w.hear(Word::Card(true));
    s.fake.change(|m| m.sim = Sim::Ready);
    s.changed();
    assert_eq!(anew(&s), 1);
    s.w.hear(Word::Card(false));
    assert_eq!(anew(&s), 2, "taken out");
}
