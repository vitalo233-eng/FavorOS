//! Wi-Fi hotspot: this computer shares its connection. The access point, the addresses, the names
//! and the rules belong to `favor-hotspot --service`, which runs as root. Windows only ask it,
//! with the few requests below.

pub mod card;
pub mod dhcp;
pub mod dns;
pub mod net;
pub mod point;
pub mod qr;
pub mod service;
pub mod text;

use std::io::{BufRead, BufReader, Read, Write};
use std::os::unix::net::UnixStream;
use std::path::{Path, PathBuf};
use std::time::Duration;

use serde::{Deserialize, Serialize};

/// Everything of a running service: the socket, the configuration of the access point (0600),
/// what is to be put back.
pub fn run_dir() -> PathBuf {
    std::env::var_os("FAVOR_HOTSPOT_RUN").map_or_else(|| "/run/favor-hotspot".into(), PathBuf::from)
}

pub fn socket() -> PathBuf {
    run_dir().join("ask.sock")
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Default, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Band {
    #[default]
    Auto,
    Ghz2,
    Ghz5,
    Ghz6,
}

/// What the person chooses; saved for root only, the password is in it.
#[derive(Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct Config {
    pub name: String,
    pub password: String,
    pub band: Band,
    /// Interface the internet comes from; empty: whatever this computer uses itself.
    pub uplink: String,
    /// Switch off after so many minutes without a device; 0: never.
    pub idle_minutes: u16,
    /// Switch on when the system starts.
    pub at_start: bool,
    /// Devices may reach the services of this computer (its firewall still has a say).
    pub open_to_guests: bool,
}

impl Default for Config {
    fn default() -> Self {
        Self {
            name: String::new(),
            password: String::new(),
            band: Band::Auto,
            uplink: String::new(),
            idle_minutes: 10,
            at_start: false,
            open_to_guests: false,
        }
    }
}

/// Without the password: this may end up in a log.
impl std::fmt::Debug for Config {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Config").field("band", &self.band).field("uplink", &self.uplink).finish_non_exhaustive()
    }
}

impl Config {
    pub fn check(&self) -> Result<(), Failure> {
        if self.name.is_empty() || self.name.len() > 32 || self.name.chars().any(char::is_control) {
            return Err(Failure::BadName);
        }
        if !favor_sys::wireless::valid_passphrase(&self.password) {
            return Err(Failure::BadPassword);
        }
        let iface = |c: char| c.is_ascii_alphanumeric() || "-_.".contains(c);
        if self.uplink.len() > 15 || !self.uplink.chars().all(iface) || self.idle_minutes > 24 * 60 {
            return Err(Failure::BadRequest);
        }
        Ok(())
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Request {
    State,
    /// The same without looking at the card and the connections anew: for whoever asks all day.
    Glance,
    On,
    Off,
    Save(Config),
    /// A new password made up by the service.
    NewPassword,
}

/// Why it cannot be switched on, or switched itself off.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Why {
    NoCard,
    /// The card cannot be an access point.
    NoPoint,
    /// No channel where an access point is allowed in this country.
    NoChannel,
    /// The internet comes over Wi-Fi and the card does one thing at a time.
    OneThing,
    /// The internet comes over a Wi-Fi network on a channel where sharing is not allowed.
    WifiChannel,
    /// Wi-Fi is off (airplane mode, a switch).
    RadioOff,
    /// The firewall lets nothing out.
    Firewall,
    /// The access point did not start or stopped.
    Failed,
    /// Nobody was connected for the time the person chose.
    Idle,
    /// The Wi-Fi network the internet came from is gone.
    WifiLost,
    /// The person connected to a Wi-Fi network, and the card does one thing at a time.
    WifiWanted,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Phase {
    #[default]
    Off,
    Starting,
    On,
    /// This computer is joining a Wi-Fi network first; the hotspot follows it to its channel.
    Waiting,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum UplinkKind {
    Cable,
    Wifi,
    Usb,
    Mobile,
    Vpn,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Uplink {
    pub id: String,
    pub kind: UplinkKind,
    /// Name of the Wi-Fi network or of the VPN connection; empty: only the kind says something.
    pub name: String,
    pub up: bool,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Guest {
    pub mac: String,
    /// The name it gave itself; may be empty.
    pub name: String,
    pub address: String,
    /// Bytes it received and sent.
    pub down: u64,
    pub up: u64,
}

#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
pub struct Live {
    pub band: Band,
    pub channel: u32,
    /// The connection of this computer in use now.
    pub uplink: Option<Uplink>,
    /// Works on the band of the Wi-Fi network and not on the chosen one.
    pub other_band: bool,
    /// This computer left its Wi-Fi network for the time of sharing.
    pub left_wifi: bool,
    /// WPA3 besides WPA2.
    pub wpa3: bool,
    pub guests: Vec<Guest>,
}

/// The hotspot switched itself off or did not start.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct Notice {
    /// Grows with every notice, also over a new start of the service.
    pub number: u64,
    pub why: Why,
    /// For [`Why::Idle`].
    pub minutes: u16,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct State {
    pub phase: Phase,
    pub config: Config,
    /// Why it cannot be switched on now.
    pub cannot: Option<Why>,
    /// Bands where this card may be an access point here.
    pub bands: Vec<Band>,
    /// Switching on disconnects this computer from its Wi-Fi network.
    pub leaves_wifi: bool,
    pub uplinks: Vec<Uplink>,
    pub live: Live,
    pub notice: Option<Notice>,
}

impl State {
    /// There is something to show: a Wi-Fi card that can be an access point at least sometimes.
    pub fn offered(&self) -> bool {
        !matches!(self.cannot, Some(Why::NoCard | Why::NoPoint))
    }

    pub fn is_on(&self) -> bool {
        self.phase != Phase::Off
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Failure {
    /// The service does not answer.
    NoService,
    /// Another person's program asked.
    Denied,
    BadRequest,
    BadName,
    BadPassword,
    NotSaved,
}

pub type Answer = Result<State, Failure>;

/// Asks the service. Waits up to three seconds: not for the thread of a window.
pub fn ask(req: &Request) -> Answer {
    ask_at(&socket(), req)
}

pub fn ask_at(socket: &Path, req: &Request) -> Answer {
    let talk = || -> std::io::Result<String> {
        let mut s = UnixStream::connect(socket)?;
        s.set_read_timeout(Some(Duration::from_secs(3)))?;
        s.set_write_timeout(Some(Duration::from_secs(3)))?;
        let mut line = serde_json::to_string(req)?;
        line.push('\n');
        s.write_all(line.as_bytes())?;
        let mut answer = String::new();
        BufReader::new(s.take(256 * 1024)).read_line(&mut answer)?;
        Ok(answer)
    };
    let answer = talk().map_err(|_| Failure::NoService)?;
    serde_json::from_str::<Answer>(&answer).unwrap_or(Err(Failure::NoService))
}
