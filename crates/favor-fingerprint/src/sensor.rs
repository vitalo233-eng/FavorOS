//! What the service needs of a reader, whatever kind it is.

use std::sync::atomic::AtomicBool;

use crate::keymaster::Secret;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Hint {
    Again,
    Centre,
    TooFast,
    Lift,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum News {
    Down,
    Up,
    Hint(Hint),
    /// Adding: one more reading is kept.
    Stage,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Failure {
    Stopped,
    /// The secure world wants something this system cannot give; the text says what.
    Blocked(String),
    Full,
    /// The finger is one of those that are known already.
    Known,
    Broken(String),
}

impl std::fmt::Display for Failure {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Stopped => f.write_str("stopped"),
            Self::Blocked(why) => f.write_str(why),
            Self::Known => f.write_str("this finger is known already"),
            Self::Full => f.write_str("no room for another finger"),
            Self::Broken(why) => write!(f, "the reader failed: {why}"),
        }
    }
}

/// A reader that is switched on. People and fingers are numbers here.
pub trait Sensor: Send {
    /// One finger: the number of the one it matches, or `None` for a stranger.
    fn verify(&mut self, person: u32, stop: &AtomicBool, news: &mut dyn FnMut(News)) -> Result<Option<u32>, Failure>;
    /// Adds a finger and returns its number.
    fn enroll(&mut self, person: u32, stop: &AtomicBool, news: &mut dyn FnMut(News)) -> Result<u32, Failure>;
    fn remove(&mut self, person: u32, finger: u32) -> Result<(), Failure>;
}

/// The reader of a device, switched off until it is opened.
pub trait Reader: Send + Sync {
    fn name(&self) -> String;
    /// Where a finger is laid: `button` (the power button), `screen` (under it) or nothing.
    fn place(&self) -> &'static str {
        ""
    }
    /// Whether a finger can be added at all; the error says why not.
    fn can_enroll(&self) -> Result<(), String>;
    /// The password of `login`, just checked: some readers let nobody add a finger without it.
    fn prove(&self, _login: &str, _password: Secret) {}
    /// Whether a finger of `login` can be added without asking for the password.
    fn proved(&self, _login: &str) -> bool {
        true
    }
    /// Readings needed to add a finger.
    fn stages(&self) -> u32;
    fn open(&self) -> Result<Box<dyn Sensor>, Failure>;
}

impl std::error::Error for Failure {}
