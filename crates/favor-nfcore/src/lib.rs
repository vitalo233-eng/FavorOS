//! NFC without payments: tags are read and written. The adapter belongs to `favor-nfcd`, which
//! runs as root; windows ask it over a socket. Tags are looked for only while NFC is on and the
//! desktop says that a person is at the unlocked screen; otherwise the chip has no power.
//!
//! The number of a chip never leaves the service: a [`Tag`] has a `token` instead, made anew at
//! every start, good for nothing but «the same tag with the same message».

pub mod adapter;
pub mod content;
pub mod ndef;
pub mod service;
pub mod tag;
pub mod text;

use std::io::{BufRead, BufReader, Read, Write};
use std::os::unix::net::UnixStream;
use std::path::PathBuf;
use std::time::Duration;

use serde::{Deserialize, Serialize};
pub use tag::{Kind, Trouble};

const MAX_LINE: u64 = 512 * 1024;

pub fn socket() -> PathBuf {
    std::env::var_os("FAVOR_NFC_RUN").map_or_else(|| "/run/favor-nfc".into(), PathBuf::from).join("ask.sock")
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
pub struct State {
    /// There is an adapter.
    pub present: bool,
    pub on: bool,
    /// Looks for tags right now.
    pub looking: bool,
    /// The adapter does not start.
    pub trouble: bool,
}

#[derive(Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Tag {
    pub kind: Kind,
    /// Bytes a message may have.
    pub room: usize,
    pub writable: bool,
    pub lockable: bool,
    /// The message makes no sense.
    pub broken: bool,
    pub message: Vec<u8>,
    pub token: String,
}

/// Without the message: this may end up in a log.
impl std::fmt::Debug for Tag {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Tag").field("kind", &self.kind).field("room", &self.room).field("used", &self.message.len()).finish_non_exhaustive()
    }
}

impl Tag {
    pub fn is_empty(&self) -> bool {
        !self.broken && ndef::parse(&self.message).is_ok_and(|r| r.is_empty())
    }

    pub fn contents(&self) -> Vec<content::Content> {
        content::of_message(&self.message)
    }
}

/// The first line of a connection.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Ask {
    State,
    Set { on: bool },
    /// Stay and hear [`News`]; say [`Say`]. `desktop`: the desktop, which tells of the screen and
    /// hears of tags no window waits for.
    Follow { desktop: bool },
}

#[derive(Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Say {
    /// From the desktop: a person is at the unlocked screen.
    Watched { yes: bool },
    /// The next tag gets this message. One with another message on it is told as
    /// [`News::Occupied`] and left alone until this is said again with its token.
    Write { message: Vec<u8>, over: Option<String> },
    /// The tag with this token becomes read only for good.
    Lock { only: String },
    /// Only read again.
    Stop,
}

/// Without the message: this may end up in a log.
impl std::fmt::Debug for Say {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(match self {
            Self::Watched { .. } => "Watched",
            Self::Write { .. } => "Write",
            Self::Lock { .. } => "Lock",
            Self::Stop => "Stop",
        })
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum News {
    State(State),
    Tag(Tag),
    /// The tag left.
    Gone,
    Occupied(Tag),
    Written(Tag),
    Locked(Tag),
    /// What was asked for did not work with the tag in the field; it is still asked for.
    Failed(Trouble),
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Failure {
    NoService,
    Denied,
    BadRequest,
    NotSaved,
}

pub type Answer = Result<State, Failure>;

fn send(s: &mut UnixStream, what: &impl Serialize) -> std::io::Result<()> {
    let mut line = serde_json::to_string(what)?;
    line.push('\n');
    s.write_all(line.as_bytes())
}

/// Asks the service once. Waits up to ten seconds: not for the thread of a window.
fn once(ask: &Ask) -> Answer {
    let talk = || -> std::io::Result<String> {
        let mut s = UnixStream::connect(socket())?;
        s.set_read_timeout(Some(Duration::from_secs(10)))?;
        send(&mut s, ask)?;
        let mut answer = String::new();
        BufReader::new(s.take(MAX_LINE)).read_line(&mut answer)?;
        Ok(answer)
    };
    let answer = talk().map_err(|_| Failure::NoService)?;
    serde_json::from_str::<Answer>(&answer).unwrap_or(Err(Failure::NoService))
}

pub fn state() -> Answer {
    once(&Ask::State)
}

pub fn set(on: bool) -> Answer {
    once(&Ask::Set { on })
}

/// A connection that stays.
pub struct Follower {
    hear: BufReader<UnixStream>,
}

/// The side of it that speaks, for another thread.
pub struct Speaker(UnixStream);

impl Speaker {
    pub fn say(&mut self, what: &Say) -> std::io::Result<()> {
        send(&mut self.0, what)
    }

    /// The follower hears the end.
    pub fn leave(&self) {
        let _ = self.0.shutdown(std::net::Shutdown::Both);
    }
}

pub fn follow(desktop: bool) -> std::io::Result<(Follower, Speaker)> {
    let mut s = UnixStream::connect(socket())?;
    send(&mut s, &Ask::Follow { desktop })?;
    Ok((Follower { hear: BufReader::new(s.try_clone()?) }, Speaker(s)))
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
