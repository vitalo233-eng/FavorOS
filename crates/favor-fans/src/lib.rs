//! Fans: how fast they turn, by which temperature, in profiles a person changes (Settings → Fans).
//! The window runs as the person; `favor-fans --service` runs as root and takes only the requests
//! below, each checked.
//!
//! What it can do was modelled on CoolerControl by Guy Boldon and contributors (GPL-3.0-or-later):
//! curves by any sensor, mixed sensors, hysteresis, profiles for the whole computer. The code is
//! our own.

pub mod config;
mod engine;
pub mod hw;
pub mod service;

use std::io::{BufRead, BufReader, Read, Write};
use std::os::unix::net::UnixStream;
use std::time::Duration;

use serde::{Deserialize, Serialize};

pub use config::{Config, Curve, Mix, Mode, Profile, Role, AUTO, READY};
pub use hw::{Ability, Kind};

pub const SOCKET: &str = "/run/favor-fansd.sock";

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Request {
    State,
    /// A profile for the whole computer.
    Use(String),
    /// What the profile in use does with one fan; `None`: as the ready profile has it.
    Set { fan: String, mode: Option<Mode> },
    /// Empty: the name the computer gives.
    Name { fan: String, name: String },
    /// `None`: as guessed.
    Role { fan: String, role: Option<Role> },
    /// A new profile, like the one in use.
    Create(String),
    Rename { profile: String, name: String },
    Remove(String),
    /// A ready profile as it came.
    Reset(String),
    /// Profiles change with the power mode.
    Follow(bool),
    ByPower { mode: u8, profile: String },
    Mix(Mix),
    RemoveMix(String),
    /// Full speed for a few seconds, to see which fan it is.
    Find(String),
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Failure {
    NoService,
    /// Another person's program asked.
    Denied,
    /// Not a request, or a value nobody offers.
    BadRequest,
    /// The settings could not be written.
    NotSaved,
}

/// Why a fan is not doing what the profile says.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Trouble {
    /// The sensor of its curve tells nothing.
    Sensor,
    /// The board does not take the speed, or takes the fan back again and again.
    Refused,
    /// It should turn and does not.
    Stopped,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct FanNow {
    pub id: String,
    pub chip: String,
    pub number: u32,
    pub label: Option<String>,
    pub role: Role,
    pub rpm: Option<u32>,
    /// The fastest it was seen, or what the chip tells.
    pub most: Option<u32>,
    pub duty: Option<u8>,
    pub ability: Ability,
    pub mode: Mode,
    /// Differs from the ready profile.
    pub changed: bool,
    /// We steer it now.
    pub held: bool,
    pub trouble: Option<Trouble>,
    /// The temperature its curve follows now, and the most it should be.
    pub temp: Option<f32>,
    pub limit: f32,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct SensorNow {
    pub id: String,
    pub kind: Kind,
    pub chip: String,
    pub label: Option<String>,
    pub temp: Option<f32>,
    pub asleep: bool,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct State {
    pub config: Config,
    pub fans: Vec<FanNow>,
    pub sensors: Vec<SensorNow>,
    /// The processor and the graphics card now.
    pub cpu: Option<f32>,
    pub gpu: Option<f32>,
    /// Too hot: every fan runs at full speed.
    pub hot: bool,
    /// The computer has power modes.
    pub modes: bool,
    pub gpu_fan: bool,
}

/// Asks the service. Waits up to three seconds: not for the thread of a window.
pub fn ask(req: &Request) -> Result<State, Failure> {
    ask_at(SOCKET, req)
}

fn ask_at(socket: &str, req: &Request) -> Result<State, Failure> {
    let talk = || -> std::io::Result<String> {
        let mut s = UnixStream::connect(socket)?;
        s.set_read_timeout(Some(Duration::from_secs(3)))?;
        s.set_write_timeout(Some(Duration::from_secs(3)))?;
        let mut line = serde_json::to_string(req)?;
        line.push('\n');
        s.write_all(line.as_bytes())?;
        let mut answer = String::new();
        BufReader::new(s.take(512 * 1024)).read_line(&mut answer)?;
        Ok(answer)
    };
    let answer = talk().map_err(|_| Failure::NoService)?;
    serde_json::from_str::<Result<State, Failure>>(&answer).unwrap_or(Err(Failure::NoService))
}

/// Are there fans here at all, besides those of a graphics card? Reads `/sys` itself.
pub fn present() -> bool {
    !hw::scan(&hw::Sys::default()).fans.is_empty()
}
