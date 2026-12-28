//! Devices in the mode of their boot loader («fastboot»): USB interfaces of the class ff/42/03 with
//! one pipe in each direction. The system's own calls do the talking, no library and no driver of ours.

use std::io;
use std::time::Duration;

#[cfg(target_os = "linux")]
#[path = "linux.rs"]
mod os;
#[cfg(windows)]
#[path = "windows.rs"]
mod os;

pub use os::{browse, give_access, near, Pipes};
#[cfg(windows)]
pub use os::put_driver;

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Reach {
    /// Can be opened.
    Open,
    /// It is there, this person may not open it: Linux without the rule for such devices.
    #[allow(dead_code)]
    Denied,
    /// Windows has no driver on it.
    #[allow(dead_code)]
    NoDriver,
}

#[derive(Clone, PartialEq, Eq, Debug)]
pub struct Found {
    /// How the system finds it again. Changes when it is plugged anew.
    pub id: String,
    pub reach: Reach,
}

/// The two pipes of a device.
pub trait Link {
    fn send(&mut self, data: &[u8], wait: Duration) -> io::Result<()>;
    /// One answer, as long as the device made it.
    fn receive(&mut self, into: &mut [u8], wait: Duration) -> io::Result<usize>;
}

pub fn list() -> Vec<Found> {
    os::list()
}

pub fn open(found: &Found) -> io::Result<Pipes> {
    os::open(&found.id)
}
