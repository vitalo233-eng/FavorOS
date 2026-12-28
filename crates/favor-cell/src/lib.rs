//! Mobile networks. ModemManager speaks with the modem, whatever it is: a phone's own, a card in a
//! laptop, a USB stick. `favor-celld` runs as root above it: it keeps the internet connection, the
//! messages and the list of calls. Windows ask it over a socket.
//!
//! Numbers and texts are personal: they never go into a log, nor do the numbers of the device and
//! of the card, which are not even asked for.

pub mod apn;
pub mod contacts;
pub mod look;
pub mod mm;
pub mod number;
pub mod route;
pub mod service;
pub mod store;
mod watch;

use std::io::{BufRead, BufReader, Read, Write};
use std::os::unix::net::UnixStream;
use std::path::PathBuf;
use std::time::Duration;

use serde::{Deserialize, Serialize};

const MAX_LINE: u64 = 8 << 20;

pub fn socket() -> PathBuf {
    std::env::var_os("FAVOR_CELL_RUN").map_or_else(|| "/run/favor-cell".into(), PathBuf::from).join("ask.sock")
}

/// What stands between the person and the network.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Sim {
    /// Not known yet.
    #[default]
    Unknown,
    Missing,
    /// The card or the modem does not work.
    Broken,
    /// The PIN of the card, with so many tries left.
    Pin { tries: Option<u32> },
    /// Too many wrong PINs: the code of the operator.
    Puk { tries: Option<u32> },
    /// The device takes the cards of one operator only.
    Locked,
    Ready,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Default, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Generation {
    #[default]
    None,
    G2,
    G3,
    G4,
    G5,
}

impl Generation {
    pub fn label(self) -> &'static str {
        match self {
            Self::None => "",
            Self::G2 => "2G",
            Self::G3 => "3G",
            Self::G4 => "4G",
            Self::G5 => "5G",
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Network {
    /// The radio is off.
    #[default]
    Off,
    Searching,
    Denied,
    Home,
    Roaming,
}

#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
pub struct State {
    /// There is a modem.
    pub present: bool,
    pub sim: Sim,
    pub network: Network,
    pub operator: String,
    pub generation: Generation,
    /// 0 to 4.
    pub bars: u8,
    /// The modem can call.
    pub calls: bool,
    pub settings: Settings,
    /// The newest generations the modem can be held to, the best first.
    pub limits: Vec<Generation>,
    /// The internet goes over the card right now.
    pub online: bool,
    /// Bytes since the first of the month.
    pub received: u64,
    pub sent: u64,
    /// Messages not read yet, calls not seen yet.
    pub unread: u32,
    pub missed: u32,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct Settings {
    pub radio: bool,
    pub internet: bool,
    /// Internet abroad, where it may cost a lot.
    pub roaming: bool,
    /// Nothing newer than this; [`Generation::None`]: whatever the network has.
    pub limit: Generation,
    /// The access point; empty: found by the operator.
    pub apn: String,
    pub apn_user: String,
    pub apn_password: String,
}

impl Default for Settings {
    fn default() -> Self {
        Self {
            radio: true,
            internet: true,
            roaming: false,
            limit: Generation::None,
            apn: String::new(),
            apn_user: String::new(),
            apn_password: String::new(),
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Stage {
    /// Going out, nothing heard yet.
    Dialing,
    /// It rings at the other end.
    Ringing,
    /// Somebody calls.
    Incoming,
    /// Somebody calls while another call goes on.
    Waiting,
    Talking,
    Held,
    Over,
}

#[derive(Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Call {
    pub id: u32,
    /// Empty: hidden.
    pub number: String,
    pub outgoing: bool,
    pub stage: Stage,
    /// Seconds of the epoch when the talk began.
    pub since: Option<i64>,
}

/// Without the number: this may end up in a log.
impl std::fmt::Debug for Call {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Call").field("id", &self.id).field("outgoing", &self.outgoing).field("stage", &self.stage).finish_non_exhaustive()
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum End {
    Outgoing,
    /// Outgoing, and nobody answered.
    Unanswered,
    Incoming,
    Missed,
    Refused,
}

#[derive(Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct PastCall {
    pub id: u64,
    pub number: String,
    pub end: End,
    /// Seconds of the epoch.
    pub at: i64,
    /// Seconds of talk.
    pub length: u32,
    pub seen: bool,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Fate {
    Received,
    Sending,
    Sent,
    Failed,
}

#[derive(Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Message {
    pub id: u64,
    /// The other side.
    pub number: String,
    /// Empty: something this device cannot show, like a picture.
    pub text: String,
    pub at: i64,
    pub fate: Fate,
    pub read: bool,
}

/// The first line of a connection.
#[derive(Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Ask {
    State,
    Set(Settings),
    Pin { pin: String },
    Puk { puk: String, pin: String },
    /// Calls going on.
    Now,
    /// `sure`: the person was asked about an emergency number.
    Dial { number: String, sure: bool },
    /// Also goes over to a call that waits or is held; the one going on is held meanwhile.
    Answer { id: u32 },
    HangUp { id: u32 },
    Tones { id: u32, tones: String },
    /// `*100#` and the like, and the answer to a question of the network.
    Code { code: String },
    EndCode,
    History,
    ForgetCalls { ids: Vec<u64> },
    SeenCalls,
    Messages,
    Send { to: String, text: String },
    SendAgain { id: u64 },
    Read { number: String },
    ForgetMessages { ids: Vec<u64> },
    /// Stay and hear [`News`].
    Follow,
}

#[derive(Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Reply {
    Done,
    State(State),
    Calls(Vec<Call>),
    History(Vec<PastCall>),
    /// What the network says to a code; `asks`: it waits for an answer.
    Said { text: String, asks: bool },
    Messages(Vec<Message>),
}

#[derive(Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum News {
    State(State),
    /// Calls going on; one that ended is told once as [`Stage::Over`].
    Calls(Vec<Call>),
    Missed(PastCall),
    Message(Message),
    /// The list of messages or calls is another one now.
    Changed,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Failure {
    NoService,
    Denied,
    BadRequest,
    NotSaved,
    NoModem,
    NoNetwork,
    WrongCode,
    /// An emergency number: only after a question to the person.
    AskFirst,
    /// The modem refused.
    Refused,
}

pub type Answer = Result<Reply, Failure>;

fn send(s: &mut UnixStream, what: &impl Serialize) -> std::io::Result<()> {
    let mut line = serde_json::to_string(what)?;
    line.push('\n');
    s.write_all(line.as_bytes())
}

/// Asks the service once. Dialing may take a while: not for the thread of a window.
pub fn ask(what: &Ask) -> Answer {
    let talk = || -> std::io::Result<String> {
        let mut s = UnixStream::connect(socket())?;
        s.set_read_timeout(Some(Duration::from_secs(40)))?;
        send(&mut s, what)?;
        let mut answer = String::new();
        BufReader::new(s.take(MAX_LINE)).read_line(&mut answer)?;
        Ok(answer)
    };
    let answer = talk().map_err(|_| Failure::NoService)?;
    serde_json::from_str::<Answer>(&answer).unwrap_or(Err(Failure::NoService))
}

pub fn state() -> Result<State, Failure> {
    match ask(&Ask::State)? {
        Reply::State(s) => Ok(s),
        _ => Err(Failure::NoService),
    }
}

/// A connection that stays.
pub struct Follower {
    hear: BufReader<UnixStream>,
}

pub fn follow() -> std::io::Result<Follower> {
    let mut s = UnixStream::connect(socket())?;
    send(&mut s, &Ask::Follow)?;
    Ok(Follower { hear: BufReader::new(s) })
}

impl Follower {
    /// Waits for the next news; `None`: the service is gone.
    pub fn next(&mut self) -> Option<News> {
        let mut line = String::new();
        loop {
            line.clear();
            if (&mut self.hear).take(MAX_LINE).read_line(&mut line).ok()? == 0 {
                return None;
            }
            // A newer service may tell what is not known here.
            if let Ok(n) = serde_json::from_str(&line) {
                return Some(n);
            }
        }
    }
}
