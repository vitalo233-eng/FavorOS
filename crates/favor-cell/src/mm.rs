//! ModemManager over the system bus: everything it says of the modem in use, and what is asked
//! of it. Its objects: <https://www.freedesktop.org/software/ModemManager/api/latest/>.

use std::collections::HashMap;
use std::net::IpAddr;

use zbus::blocking::{fdo::DBusProxy, fdo::ObjectManagerProxy, Connection, MessageIterator, Proxy};
use zbus::zvariant::{ObjectPath, OwnedObjectPath, OwnedValue, Value};

use crate::apn::Apn;
use crate::{Generation, Network, Sim, Stage};

pub const NAME: &str = "org.freedesktop.ModemManager1";
const ROOT: &str = "/org/freedesktop/ModemManager1";
const MODEM: &str = "org.freedesktop.ModemManager1.Modem";
const GSM: &str = "org.freedesktop.ModemManager1.Modem.Modem3gpp";
const SIMPLE: &str = "org.freedesktop.ModemManager1.Modem.Simple";
const PROPERTIES: &str = "org.freedesktop.DBus.Properties";
const VOICE: &str = "org.freedesktop.ModemManager1.Modem.Voice";
const TEXTS: &str = "org.freedesktop.ModemManager1.Modem.Messaging";
const CODES: &str = "org.freedesktop.ModemManager1.Modem.Modem3gpp.Ussd";
const SIM: &str = "org.freedesktop.ModemManager1.Sim";
const CALL: &str = "org.freedesktop.ModemManager1.Call";
const SMS: &str = "org.freedesktop.ModemManager1.Sms";
const BEARER: &str = "org.freedesktop.ModemManager1.Bearer";

#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct Address {
    /// ModemManager says "static": the address below. Else the network gives it by itself.
    pub fixed: Option<(IpAddr, u8)>,
    pub gateway: Option<IpAddr>,
    pub dns: Vec<IpAddr>,
    pub mtu: u32,
}

#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct Way {
    pub path: String,
    pub up: bool,
    pub interface: String,
    pub v4: Option<Address>,
    pub v6: Option<Address>,
}

#[derive(Clone, PartialEq, Eq)]
pub struct Line {
    pub path: String,
    pub number: String,
    pub outgoing: bool,
    pub stage: Stage,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Text {
    /// Parts still come.
    Coming,
    Received,
    /// Ours, or a report about ours.
    Other,
}

#[derive(Clone, PartialEq, Eq)]
pub struct Sms {
    pub path: String,
    pub text: Text,
    pub number: String,
    pub body: String,
    pub at: Option<i64>,
}

/// A modem as it is now.
#[derive(Clone, PartialEq, Eq, Default)]
pub struct Modem {
    pub path: String,
    pub sim: Sim,
    pub sim_path: String,
    /// Turned on, whether or not there is a network.
    pub enabled: bool,
    /// On its way from one state to another: asked nothing.
    pub busy: bool,
    pub network: Network,
    /// Code of the operator the card belongs to.
    pub home: String,
    pub operator: String,
    pub generation: Generation,
    /// Hundredths.
    pub signal: u32,
    pub voice: bool,
    /// What it can be held to, as ModemManager writes it: allowed and preferred.
    pub modes: Vec<(u32, u32)>,
    pub mode: (u32, u32),
    pub ways: Vec<Way>,
    pub calls: Vec<Line>,
    pub texts: Vec<Sms>,
    pub emergency: Vec<String>,
}

type Properties = HashMap<String, OwnedValue>;
type Tree = HashMap<String, HashMap<String, Properties>>;

fn get<T: TryFrom<OwnedValue>>(p: &Properties, name: &str) -> Option<T> {
    T::try_from(p.get(name)?.try_clone().ok()?).ok()
}

fn text(p: &Properties, name: &str) -> String {
    get(p, name).unwrap_or_default()
}

fn path(p: &Properties, name: &str) -> String {
    get::<OwnedObjectPath>(p, name).map(|p| p.to_string()).filter(|p| p != "/").unwrap_or_default()
}

fn paths(p: &Properties, name: &str) -> Vec<String> {
    get::<Vec<OwnedObjectPath>>(p, name).unwrap_or_default().iter().map(ToString::to_string).collect()
}

pub fn generation(technologies: u32) -> Generation {
    match technologies {
        t if t & (1 << 15) != 0 => Generation::G5,
        t if t & (1 << 14 | 1 << 16 | 1 << 17) != 0 => Generation::G4,
        t if t & (0x1f << 5 | 0xf << 10) != 0 => Generation::G3,
        t if t & (0xf << 1) != 0 => Generation::G2,
        _ => Generation::None,
    }
}

/// The newest generation in a set of modes.
pub fn newest(allowed: u32) -> Generation {
    [(4, Generation::G5), (3, Generation::G4), (2, Generation::G3), (1, Generation::G2)]
        .into_iter()
        .find(|(bit, _)| allowed & 1 << bit != 0)
        .map_or(Generation::None, |(_, g)| g)
}

fn address(p: &Properties, name: &str) -> Option<Address> {
    let c: HashMap<String, OwnedValue> = get(p, name)?;
    let ip = |k: &str| text(&c, k).parse::<IpAddr>().ok();
    let fixed = match (get::<u32>(&c, "method")?, ip("address")) {
        (0, _) => return None,
        (2, Some(a)) => Some((a, get::<u32>(&c, "prefix").and_then(|p| p.try_into().ok()).unwrap_or(32))),
        _ => None,
    };
    Some(Address { fixed, gateway: ip("gateway"), dns: ["dns1", "dns2", "dns3"].iter().filter_map(|k| ip(k)).collect(), mtu: get(&c, "mtu").unwrap_or(0) })
}

/// `2026-12-26T04:15:12+02` and the like, as seconds of the epoch.
fn time(s: &str) -> Option<i64> {
    let n = |r: std::ops::Range<usize>| s.get(r)?.parse::<i64>().ok();
    let (y, m, d, h, min, sec) = (n(0..4)?, n(5..7)?, n(8..10)?, n(11..13)?, n(14..16)?, n(17..19)?);
    let zone = s.get(19..).filter(|z| z.starts_with(['+', '-'])).map_or(0, |z| {
        let digits: String = z[1..].chars().filter(char::is_ascii_digit).collect();
        let part = |r: std::ops::Range<usize>| digits.get(r).and_then(|x| x.parse::<i64>().ok()).unwrap_or(0);
        let away = part(0..2) * 3600 + part(2..4) * 60;
        if z.starts_with('-') { -away } else { away }
    });
    // Days since 1970 of a civil date (Howard Hinnant).
    let (y, mp) = if m > 2 { (y, m - 3) } else { (y - 1, m + 9) };
    let era = y.div_euclid(400);
    let of_era = y - era * 400;
    let days = era * 146_097 + of_era * 365 + of_era / 4 - of_era / 100 + (153 * mp + 2) / 5 + d - 1 - 719_468;
    Some(days * 86400 + h * 3600 + min * 60 + sec - zone)
}

fn sim(p: &Properties) -> Sim {
    let state: i32 = get(p, "State").unwrap_or(0);
    let lock: u32 = get(p, "UnlockRequired").unwrap_or(0);
    let tries = |l: u32| get::<HashMap<u32, u32>>(p, "UnlockRetries").and_then(|r| r.get(&l).copied());
    match (state, lock) {
        (-1, _) => match get::<u32>(p, "StateFailedReason") {
            Some(2 | 5) => Sim::Missing,
            _ => Sim::Broken,
        },
        (_, 2) => Sim::Pin { tries: tries(2) },
        (_, 4) => Sim::Puk { tries: tries(4) },
        // The second PIN guards only fixed dialing.
        (_, 1 | 3 | 5) => Sim::Ready,
        (_, 6..) => Sim::Locked,
        _ => Sim::Unknown,
    }
}

/// What the modems name but the tree does not hold: cards, connections, calls and messages.
fn parts(tree: &Tree) -> Vec<(String, &'static str)> {
    let mut all = Vec::new();
    for i in tree.values() {
        let mut add = |of: &str, name: &str, interface: &'static str| {
            all.extend(i.get(of).map(|p| paths(p, name)).unwrap_or_default().into_iter().map(|p| (p, interface)));
        };
        add(MODEM, "Bearers", BEARER);
        add(VOICE, "Calls", CALL);
        add(TEXTS, "Messages", SMS);
        all.extend(i.get(MODEM).map(|m| path(m, "Sim")).filter(|p| !p.is_empty()).map(|p| (p, SIM)));
    }
    all.retain(|(p, i)| !tree.get(p).is_some_and(|t| t.contains_key(*i)));
    all
}

fn read(tree: &Tree) -> Option<Modem> {
    // Several: the one that works, a phone's own first.
    let (at, all) = tree
        .iter()
        .filter(|(_, i)| i.contains_key(MODEM))
        .max_by_key(|(p, i)| (get::<i32>(&i[MODEM], "State").unwrap_or(0).max(0), std::cmp::Reverse((*p).clone())))?;
    let (m, empty) = (&all[MODEM], Properties::new());
    let gsm = all.get(GSM).unwrap_or(&empty);
    let state: i32 = get(m, "State").unwrap_or(0);
    let of = |list: Vec<String>, interface: &'static str| -> Vec<(String, &Properties)> {
        list.into_iter().filter_map(|p| tree.get(&p).and_then(|i| i.get(interface)).map(|x| (p, x))).collect()
    };
    let sim_path = path(m, "Sim");
    let card = tree.get(&sim_path).and_then(|i| i.get(SIM));
    let enabled = state >= 6;
    let registration: u32 = get(gsm, "RegistrationState").unwrap_or(4);
    let ways = of(paths(m, "Bearers"), BEARER)
        .into_iter()
        .map(|(path, b)| Way { path, up: get(b, "Connected").unwrap_or(false), interface: text(b, "Interface"), v4: address(b, "Ip4Config"), v6: address(b, "Ip6Config") })
        .collect();
    let calls = all.get(VOICE).map(|v| paths(v, "Calls")).unwrap_or_default();
    let calls = of(calls, CALL)
        .into_iter()
        .map(|(path, c)| Line {
            path,
            number: text(c, "Number"),
            outgoing: get::<i32>(c, "Direction") == Some(2),
            stage: match get::<i32>(c, "State").unwrap_or(0) {
                2 => Stage::Ringing,
                3 => Stage::Incoming,
                4 => Stage::Talking,
                5 => Stage::Held,
                6 => Stage::Waiting,
                7 => Stage::Over,
                _ => Stage::Dialing,
            },
        })
        .collect();
    let texts = all.get(TEXTS).map(|t| paths(t, "Messages")).unwrap_or_default();
    let texts = of(texts, SMS)
        .into_iter()
        .map(|(path, t)| Sms {
            path,
            text: match (get::<u32>(t, "PduType"), get::<u32>(t, "State")) {
                (Some(1), Some(2)) => Text::Coming,
                (Some(1), _) => Text::Received,
                _ => Text::Other,
            },
            number: text(t, "Number"),
            body: text(t, "Text"),
            at: time(&text(t, "Timestamp")),
        })
        .collect();
    Some(Modem {
        path: at.clone(),
        sim: sim(m),
        enabled,
        busy: matches!(state, 0 | 1 | 4 | 5 | 9 | 10),
        network: match registration {
            _ if !enabled => Network::Off,
            1 | 6 | 9 => Network::Home,
            5 | 7 | 10 => Network::Roaming,
            3 => Network::Denied,
            _ => Network::Searching,
        },
        home: card.map(|c| text(c, "OperatorIdentifier")).unwrap_or_default(),
        operator: Some(text(gsm, "OperatorName")).filter(|n| !n.is_empty()).or_else(|| card.map(|c| text(c, "OperatorName"))).unwrap_or_default(),
        generation: generation(get(m, "AccessTechnologies").unwrap_or(0)),
        signal: get::<(u32, bool)>(m, "SignalQuality").map_or(0, |s| s.0),
        voice: all.contains_key(VOICE),
        modes: get(m, "SupportedModes").unwrap_or_default(),
        mode: get(m, "CurrentModes").unwrap_or_default(),
        emergency: card.and_then(|c| get(c, "EmergencyNumbers")).unwrap_or_default(),
        sim_path,
        ways,
        calls,
        texts,
    })
}

pub type Done = Result<(), String>;

/// What the service asks of a modem; a pretended one in the tests.
pub trait Radio: Send {
    fn look(&mut self) -> Option<Modem>;
    fn enable(&mut self, modem: &str, on: bool) -> Done;
    fn pin(&mut self, sim: &str, pin: &str) -> Done;
    fn puk(&mut self, sim: &str, puk: &str, pin: &str) -> Done;
    fn hold_to(&mut self, modem: &str, mode: (u32, u32)) -> Done;
    fn connect(&mut self, modem: &str, apn: &Apn, roaming: bool) -> Done;
    fn disconnect(&mut self, modem: &str) -> Done;
    /// Gives the path of the call.
    fn dial(&mut self, modem: &str, number: &str) -> Result<String, String>;
    fn answer(&mut self, modem: &str, call: &str, over: bool) -> Done;
    fn hang_up(&mut self, call: &str) -> Done;
    fn tones(&mut self, call: &str, tones: &str) -> Done;
    fn forget_call(&mut self, modem: &str, call: &str) -> Done;
    /// What the network says, and whether it waits for an answer.
    fn code(&mut self, modem: &str, code: &str) -> Result<(String, bool), String>;
    fn end_code(&mut self, modem: &str) -> Done;
    fn send(&mut self, modem: &str, to: &str, text: &str) -> Done;
    fn forget_text(&mut self, modem: &str, text: &str) -> Done;
    /// Another hand on the same modem, for what takes long.
    fn another(&self) -> Box<dyn Radio>;
}

pub struct Bus(Connection);

/// ModemManager asks once, at its start, who decides on permissions; too early, it refuses
/// everything for as long as it runs.
pub fn wait_for_permissions(within: std::time::Duration) -> bool {
    let until = std::time::Instant::now() + within;
    let there = || DBusProxy::new(&Connection::system()?)?.name_has_owner("org.freedesktop.PolicyKit1".try_into()?).map_err(zbus::Error::from);
    loop {
        if there().unwrap_or(false) {
            return true;
        }
        if std::time::Instant::now() >= until {
            return false;
        }
        std::thread::sleep(std::time::Duration::from_millis(100));
    }
}

impl Bus {
    pub fn open() -> zbus::Result<Self> {
        Connection::system().map(Self)
    }

    /// Says `on_change` whenever ModemManager says anything. Returns when the bus is gone.
    pub fn listen(&self, mut on_change: impl FnMut()) -> zbus::Result<()> {
        let bus = DBusProxy::new(&self.0)?;
        for rule in [
            format!("type='signal',sender='{NAME}'"),
            format!("type='signal',sender='org.freedesktop.DBus',member='NameOwnerChanged',arg0='{NAME}'"),
        ] {
            bus.add_match_rule(rule.as_str().try_into()?)?;
        }
        on_change();
        for m in MessageIterator::from(&self.0) {
            if m?.message_type() == zbus::message::Type::Signal {
                on_change();
            }
        }
        Ok(())
    }

    /// Errors carry the name of the error only: the text may have a number in it.
    fn call<B: serde::Serialize + zbus::zvariant::DynamicType, R: serde::de::DeserializeOwned + zbus::zvariant::Type>(
        &self,
        at: &str,
        interface: &str,
        method: &str,
        body: &B,
    ) -> Result<R, String> {
        let short = |e: zbus::Error| match e {
            zbus::Error::MethodError(name, ..) => name.to_string(),
            _ => "the bus".into(),
        };
        let p = Proxy::new(&self.0, NAME, at.to_string(), interface.to_string()).map_err(short)?;
        let reply = p.call_method(method, body).map_err(short)?;
        reply.body().deserialize().map_err(|_| "an answer that makes no sense".into())
    }
}

fn object(path: &str) -> Result<ObjectPath<'_>, String> {
    ObjectPath::try_from(path).map_err(|_| "no such object".into())
}

/// Is this incoming call still waiting to be answered?
fn rings(bus: &Connection, call: &str) -> bool {
    Proxy::new(bus, NAME, call.to_string(), CALL).ok().and_then(|p| p.get_property::<i32>("State").ok()) == Some(3)
}

impl Radio for Bus {
    fn look(&mut self) -> Option<Modem> {
        let objects = ObjectManagerProxy::new(&self.0, NAME, ROOT).ok()?.get_managed_objects().ok()?;
        let mut tree: Tree = objects
            .into_iter()
            .map(|(p, i)| (p.to_string(), i.into_iter().map(|(n, v)| (n.to_string(), v)).collect()))
            .collect();
        // Only modems are in the list of ModemManager; the rest is asked one by one.
        for (path, interface) in parts(&tree) {
            // One that is gone meanwhile is left out.
            if let Ok(p) = self.call::<_, Properties>(&path, PROPERTIES, "GetAll", &interface) {
                tree.entry(path).or_default().insert(interface.into(), p);
            }
        }
        read(&tree)
    }

    fn enable(&mut self, modem: &str, on: bool) -> Done {
        self.call(modem, MODEM, "Enable", &on)
    }

    fn pin(&mut self, sim: &str, pin: &str) -> Done {
        self.call(sim, SIM, "SendPin", &pin)
    }

    fn puk(&mut self, sim: &str, puk: &str, pin: &str) -> Done {
        self.call(sim, SIM, "SendPuk", &(puk, pin))
    }

    fn hold_to(&mut self, modem: &str, mode: (u32, u32)) -> Done {
        self.call(modem, MODEM, "SetCurrentModes", &(mode,))
    }

    fn connect(&mut self, modem: &str, apn: &Apn, roaming: bool) -> Done {
        let mut p: HashMap<&str, Value> = HashMap::from([("ip-type", Value::from(4u32)), ("allow-roaming", Value::from(roaming))]);
        for (k, v) in [("apn", &apn.name), ("user", &apn.user), ("password", &apn.password)] {
            if !v.is_empty() {
                p.insert(k, Value::from(v.as_str()));
            }
        }
        if apn.name.is_empty() {
            p.insert("apn", Value::from(""));
        }
        self.call::<_, OwnedObjectPath>(modem, SIMPLE, "Connect", &(p,)).map(drop)
    }

    fn disconnect(&mut self, modem: &str) -> Done {
        // "/": every connection.
        self.call(modem, SIMPLE, "Disconnect", &object("/")?)
    }

    fn dial(&mut self, modem: &str, number: &str) -> Result<String, String> {
        let p = HashMap::from([("number", Value::from(number))]);
        let call: OwnedObjectPath = self.call(modem, VOICE, "CreateCall", &(p,))?;
        self.call::<_, ()>(&call, CALL, "Start", &())?;
        Ok(call.to_string())
    }

    fn answer(&mut self, modem: &str, call: &str, over: bool) -> Done {
        if over {
            self.call(modem, VOICE, "HoldAndAccept", &())
        } else {
            // In the first moments of a call some modems refuse to take it.
            let mut left = 8;
            loop {
                let done: Done = self.call(call, CALL, "Accept", &());
                if done.is_ok() || left == 0 || !rings(&self.0, call) {
                    return done;
                }
                left -= 1;
                std::thread::sleep(std::time::Duration::from_millis(250));
            }
        }
    }

    fn hang_up(&mut self, call: &str) -> Done {
        self.call(call, CALL, "Hangup", &())
    }

    fn tones(&mut self, call: &str, tones: &str) -> Done {
        for t in tones.chars() {
            self.call::<_, ()>(call, CALL, "SendDtmf", &t.to_string())?;
        }
        Ok(())
    }

    fn forget_call(&mut self, modem: &str, call: &str) -> Done {
        self.call(modem, VOICE, "DeleteCall", &object(call)?)
    }

    fn code(&mut self, modem: &str, code: &str) -> Result<(String, bool), String> {
        let asks = |b: &Self| {
            let p = Proxy::new(&b.0, NAME, modem.to_string(), CODES).ok();
            p.and_then(|p| p.get_property::<u32>("State").ok()) == Some(3)
        };
        let method = if asks(self) { "Respond" } else { "Initiate" };
        let said = self.call(modem, CODES, method, &code)?;
        Ok((said, asks(self)))
    }

    fn end_code(&mut self, modem: &str) -> Done {
        self.call(modem, CODES, "Cancel", &())
    }

    fn send(&mut self, modem: &str, to: &str, text: &str) -> Done {
        let p = HashMap::from([("number", Value::from(to)), ("text", Value::from(text))]);
        let sms: OwnedObjectPath = self.call(modem, TEXTS, "Create", &(p,))?;
        let sent = self.call(&sms, SMS, "Send", &());
        let _ = self.forget_text(modem, &sms);
        sent
    }

    fn forget_text(&mut self, modem: &str, text: &str) -> Done {
        self.call(modem, TEXTS, "Delete", &object(text)?)
    }

    fn another(&self) -> Box<dyn Radio> {
        Box::new(Self(self.0.clone()))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn v<'a>(x: impl Into<Value<'a>>) -> OwnedValue {
        x.into().try_to_owned().unwrap()
    }

    fn o(p: &str) -> ObjectPath<'_> {
        ObjectPath::try_from(p).unwrap()
    }

    #[test]
    fn time_of_a_message() {
        assert_eq!(time("1970-01-01T00:00:00Z"), Some(0));
        assert_eq!(time("2026-12-26T04:15:12+02"), Some(1_798_251_312));
        assert_eq!(time("2026-12-26T04:15:12+02:00"), time("2026-12-26T02:15:12"));
        assert_eq!(time("2026-12-26T04:15:12-0530"), Some(1_798_278_312));
        assert_eq!(time("yesterday"), None);
    }

    #[test]
    fn generations_by_their_bits() {
        assert_eq!(generation(1 << 3), Generation::G2);
        assert_eq!(generation(1 << 9 | 1 << 5), Generation::G3);
        assert_eq!(generation(1 << 14 | 1 << 15), Generation::G5);
        assert_eq!(generation(0), Generation::None);
        assert_eq!(newest(0b1110), Generation::G4);
    }

    #[test]
    fn a_modem_is_read_from_its_objects() {
        let config = HashMap::from([
            ("method", Value::from(2u32)),
            ("address", Value::from("10.0.0.2")),
            ("prefix", Value::from(30u32)),
            ("gateway", Value::from("10.0.0.1")),
            ("dns1", Value::from("10.0.0.3")),
            ("mtu", Value::from(1400u32)),
        ]);
        let modem = Properties::from([
            ("State".into(), v(11i32)),
            ("UnlockRequired".into(), v(3u32)),
            ("Sim".into(), v(o("/s"))),
            ("AccessTechnologies".into(), v(1u32 << 14)),
            ("SignalQuality".into(), v((62u32, true))),
            ("SupportedModes".into(), v(vec![(0b1110u32, 8u32), (0b10u32, 0u32)])),
            ("Bearers".into(), v(vec![o("/b")])),
        ]);
        let tree = Tree::from([
            (
                "/m".into(),
                HashMap::from([
                    (MODEM.into(), modem),
                    (GSM.into(), Properties::from([("RegistrationState".into(), v(5u32)), ("OperatorName".into(), v("Net"))])),
                    (VOICE.into(), Properties::from([("Calls".into(), v(vec![o("/c"), o("/gone")]))])),
                    (TEXTS.into(), Properties::from([("Messages".into(), v(vec![o("/t")]))])),
                ]),
            ),
            ("/broken".into(), HashMap::from([(MODEM.into(), Properties::from([("State".into(), v(-1i32))]))])),
            ("/s".into(), HashMap::from([(SIM.into(), Properties::from([("OperatorIdentifier".into(), v("25599"))]))])),
            (
                "/b".into(),
                HashMap::from([(BEARER.into(), Properties::from([("Connected".into(), v(true)), ("Interface".into(), v("wwan0")), ("Ip4Config".into(), v(config))]))]),
            ),
            ("/c".into(), HashMap::from([(CALL.into(), Properties::from([("State".into(), v(3i32)), ("Direction".into(), v(1i32)), ("Number".into(), v("+380440000001"))]))])),
            ("/t".into(), HashMap::from([(SMS.into(), Properties::from([("State".into(), v(3u32)), ("PduType".into(), v(1u32)), ("Text".into(), v("Hi"))]))])),
        ]);
        // Only the call that is gone is still to be asked about.
        assert_eq!(parts(&tree), [("/gone".to_string(), CALL)]);
        let bare = tree.iter().filter(|(p, _)| *p == "/m").map(|(p, i)| (p.clone(), i.iter().map(|(n, v)| (n.clone(), v.iter().map(|(k, v)| (k.clone(), v.try_clone().unwrap())).collect())).collect())).collect();
        let mut asked = parts(&bare);
        asked.sort();
        assert_eq!(asked, [("/b".into(), BEARER), ("/c".into(), CALL), ("/gone".into(), CALL), ("/s".into(), SIM), ("/t".into(), SMS)]);
        let m = read(&tree).unwrap();
        assert_eq!((m.path.as_str(), m.sim, m.network, m.generation, m.signal), ("/m", Sim::Ready, Network::Roaming, Generation::G4, 62));
        assert_eq!((m.home.as_str(), m.operator.as_str(), m.modes.len()), ("25599", "Net", 2));
        let way = &m.ways[0];
        assert!(way.up && way.interface == "wwan0" && way.v6.is_none());
        let a = way.v4.clone().unwrap();
        assert_eq!((a.fixed, a.mtu, a.dns.len()), (Some(("10.0.0.2".parse().unwrap(), 30)), 1400, 1));
        assert!(m.calls.len() == 1 && m.calls[0].stage == Stage::Incoming && !m.calls[0].outgoing);
        assert!(m.texts[0].text == Text::Received && m.texts[0].body == "Hi");
    }

    #[test]
    fn what_keeps_the_card_closed() {
        let p = |state: i32, lock: u32, reason: u32| {
            Properties::from([
                ("State".into(), v(state)),
                ("UnlockRequired".into(), v(lock)),
                ("StateFailedReason".into(), v(reason)),
                ("UnlockRetries".into(), v(HashMap::from([(2u32, 3u32), (4, 10)]))),
            ])
        };
        assert_eq!(sim(&p(-1, 0, 2)), Sim::Missing);
        assert_eq!(sim(&p(-1, 0, 3)), Sim::Broken);
        assert_eq!(sim(&p(2, 2, 0)), Sim::Pin { tries: Some(3) });
        assert_eq!(sim(&p(2, 4, 0)), Sim::Puk { tries: Some(10) });
        assert_eq!(sim(&p(2, 9, 0)), Sim::Locked);
        assert_eq!(sim(&p(8, 1, 0)), Sim::Ready);
    }
}
