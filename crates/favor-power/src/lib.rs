//! The battery of the computer: its health, where charging stops and the power mode without a
//! charger; the frequencies of its processor; the tuning of its graphics cards (`gpu`). The window
//! runs as the person; what needs root is done by `favor-power --service`, which takes only the few
//! requests below and checks every value.

pub mod cpu;
mod cpu_live;
pub mod gpu;
mod heat;
mod eager;
pub mod hw;
pub mod service;
mod share;
pub mod usage;

use std::io::{BufRead, BufReader, Read, Write};
use std::os::unix::net::UnixStream;
use std::time::Duration;

use favor_config::power_tuning::PowerTuningConfig;
use favor_config::PowerProfile;
use serde::{Deserialize, Serialize};

pub const SOCKET: &str = "/run/favor-powerd.sock";
/// The limits a person can choose.
pub const LIMITS: [u8; 3] = [60, 80, 100];

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Request {
    State,
    /// One of [`LIMITS`].
    Limit(u8),
    /// The power mode without a charger; `None`: it stays as it is.
    OnBattery(Option<PowerProfile>),
    LowSaver(bool),
    /// Switches the power mode and saves it.
    Mode(PowerProfile),
    /// The processor; answered with a [`cpu::CpuState`].
    Cpu(cpu::CpuRequest),
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Failure {
    /// The service does not answer.
    NoService,
    /// Another person's program asked.
    Denied,
    /// Not a request, or a value nobody offers.
    BadRequest,
    Unsupported,
    /// The firmware did not take the limit.
    Refused,
    /// With this highest frequency the whole system would crawl; it was not asked for surely.
    TooLow,
    /// The settings could not be written.
    NotSaved,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct State {
    pub limit_kind: hw::LimitKind,
    /// Where charging stops now, when the computer tells it.
    pub limit: Option<u8>,
    pub protects: bool,
    /// This computer has power modes.
    pub modes: bool,
    pub config: PowerTuningConfig,
}

/// Asks the service. Waits up to three seconds: not for the thread of a window.
pub fn ask(req: &Request) -> Result<State, Failure> {
    ask_at(SOCKET, req)
}

/// The same about the processor.
pub fn ask_cpu(req: cpu::CpuRequest) -> Result<cpu::CpuState, Failure> {
    ask_at(SOCKET, &Request::Cpu(req))
}

fn ask_at<T: serde::de::DeserializeOwned>(socket: &str, req: &Request) -> Result<T, Failure> {
    let talk = || -> std::io::Result<String> {
        let mut s = UnixStream::connect(socket)?;
        s.set_read_timeout(Some(Duration::from_secs(3)))?;
        s.set_write_timeout(Some(Duration::from_secs(3)))?;
        let mut line = serde_json::to_string(req)?;
        line.push('\n');
        s.write_all(line.as_bytes())?;
        let mut answer = String::new();
        BufReader::new(s.take(64 * 1024)).read_line(&mut answer)?;
        Ok(answer)
    };
    let answer = talk().map_err(|_| Failure::NoService)?;
    serde_json::from_str::<Result<T, Failure>>(&answer).unwrap_or(Err(Failure::NoService))
}
