//! The services a profile switches: notifications, power, displays. Behind a trait for the tests.

use crate::comp;
use favor_config::tr;
use favor_sys::power::PowerMode;
use serde_json::Value;
use std::io::{BufRead, BufReader, Write};
use std::os::unix::net::UnixStream;
use std::path::PathBuf;
use std::time::Duration;

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Display {
    pub name: String,
    /// Width, height, refresh rate in mHz.
    pub mode: (u32, u32, u32),
    /// Rates of this size, mHz.
    pub rates: Vec<u32>,
}

impl Display {
    /// The highest rate not above `cap` Hz, when the display runs faster now.
    pub fn slower(&self, cap: u32) -> Option<u32> {
        // 60 Hz displays say 59.94 or 60.02.
        let cap = cap * 1000 + 500;
        if self.mode.2 <= cap {
            return None;
        }
        self.rates.iter().copied().filter(|r| *r <= cap).max()
    }
}

pub trait Machine {
    fn dnd(&self) -> Result<bool, String>;
    fn set_dnd(&self, on: bool) -> Result<(), String>;
    /// The current power mode and all there are; `None` when the computer has none.
    fn power(&self) -> Option<(String, Vec<String>)>;
    fn set_power(&self, mode: &str) -> Result<(), String>;
    /// Displays with a brightness, in the order of the desktop.
    fn brightness(&self) -> Vec<(String, i32)>;
    fn set_brightness(&self, index: usize, pct: i32) -> Result<(), String>;
    fn displays(&self) -> Vec<Display>;
    fn set_mode(&self, name: &str, w: u32, h: u32, mhz: u32) -> Result<(), String>;
    /// Graphics cards: id, and whether it is the powerful one.
    fn cards(&self) -> Vec<(String, bool)>;
    /// The sound device in use (settings per device).
    fn sound_device(&self) -> String;
}

/// This computer.
pub struct Real;

fn mode_key(m: PowerMode) -> &'static str {
    match m {
        PowerMode::PowerSaver => "saver",
        PowerMode::Balanced => "balanced",
        PowerMode::Performance => "performance",
    }
}

fn notify(cmd: &str) -> Option<String> {
    let mut s = UnixStream::connect(notify_socket()).ok()?;
    let _ = s.set_read_timeout(Some(Duration::from_secs(2)));
    s.write_all(format!("{cmd}\n").as_bytes()).ok()?;
    let mut line = String::new();
    BufReader::new(s).read_line(&mut line).ok()?;
    Some(line.trim().to_string())
}

fn notify_socket() -> PathBuf {
    comp::runtime_dir().join("favor-notify.sock")
}

fn desktop(cmd: &str) -> Option<String> {
    comp::line(&comp::runtime_dir().join("favor-comp.sock"), cmd)
}

fn desktop_do(cmd: &str) -> Result<(), String> {
    match desktop(cmd) {
        Some(a) if a.starts_with("ok") => Ok(()),
        Some(a) => Err(a.trim_start_matches("error:").trim().to_string()),
        None => Err(tr!("рабочий стол не отвечает", "the desktop does not answer", "робочий стіл не відповідає")),
    }
}

fn no_notifications() -> String {
    tr!("служба уведомлений не отвечает", "the notification service does not answer", "служба сповіщень не відповідає")
}

pub fn parse_displays(json: &str) -> Vec<Display> {
    let Ok(Value::Array(list)) = serde_json::from_str(json) else { return vec![] };
    let num = |v: &Value| v.as_u64().unwrap_or(0) as u32;
    list.iter()
        .filter(|o| o["enabled"] == true && o["current"].is_object())
        .map(|o| {
            let c = &o["current"];
            let mode = (num(&c["width"]), num(&c["height"]), num(&c["refresh_mhz"]));
            let rates = o["modes"]
                .as_array()
                .into_iter()
                .flatten()
                .filter(|m| num(&m["width"]) == mode.0 && num(&m["height"]) == mode.1)
                .flat_map(|m| m["refresh_mhz"].as_array().into_iter().flatten().map(num))
                .collect();
            Display { name: o["name"].as_str().unwrap_or("").to_string(), mode, rates }
        })
        .collect()
}

impl Machine for Real {
    fn dnd(&self) -> Result<bool, String> {
        match notify("subscribe").as_deref() {
            Some("dnd 1") => Ok(true),
            Some("dnd 0") => Ok(false),
            _ => Err(no_notifications()),
        }
    }

    fn set_dnd(&self, on: bool) -> Result<(), String> {
        match notify(if on { "dnd on" } else { "dnd off" }).as_deref() {
            Some("ok") => Ok(()),
            _ => Err(no_notifications()),
        }
    }

    fn power(&self) -> Option<(String, Vec<String>)> {
        let (mode, backend, all) = favor_sys::power::probe_power_profile();
        (backend != favor_sys::power::PowerBackend::None)
            .then(|| (mode_key(mode).to_string(), all.into_iter().map(|m| mode_key(m).to_string()).collect()))
    }

    fn set_power(&self, mode: &str) -> Result<(), String> {
        let m = match mode {
            "saver" => PowerMode::PowerSaver,
            "performance" => PowerMode::Performance,
            _ => PowerMode::Balanced,
        };
        favor_sys::power::set_power_mode(m).map(drop)
    }

    fn brightness(&self) -> Vec<(String, i32)> {
        let Some(Ok(Value::Array(v))) = desktop("brightness").map(|j| serde_json::from_str(&j)) else { return vec![] };
        v.iter().map(|d| (d["name"].as_str().unwrap_or("").to_string(), d["value"].as_i64().unwrap_or(0) as i32)).collect()
    }

    fn set_brightness(&self, index: usize, pct: i32) -> Result<(), String> {
        desktop_do(&format!("brightness {index} {pct}"))
    }

    fn displays(&self) -> Vec<Display> {
        desktop("outputs").map(|j| parse_displays(&j)).unwrap_or_default()
    }

    fn set_mode(&self, name: &str, w: u32, h: u32, mhz: u32) -> Result<(), String> {
        desktop_do(&format!("output {name} mode {w}x{h}@{}.{:03}", mhz / 1000, mhz % 1000))
    }

    fn cards(&self) -> Vec<(String, bool)> {
        favor_config::gpu::list().iter().map(|g| (g.id(), g.is_discrete())).collect()
    }

    fn sound_device(&self) -> String {
        favor_sound::engine::default_sink().unwrap_or_default()
    }
}

/// A made-up computer, for the tests and the pictures.
pub mod fake {
    use super::*;
    use std::cell::RefCell;

    #[derive(Debug, Clone, PartialEq, Eq)]
    pub struct Parts {
        pub dnd: bool,
        pub power: Option<String>,
        pub lights: Vec<(String, i32)>,
        pub displays: Vec<Display>,
        pub cards: Vec<(String, bool)>,
    }

    pub struct Fake {
        pub parts: RefCell<Parts>,
        pub no_notifications: bool,
    }

    impl Fake {
        pub fn laptop() -> Self {
            Fake {
                parts: RefCell::new(Parts {
                    dnd: false,
                    power: Some("balanced".into()),
                    lights: vec![("eDP-1".into(), 70)],
                    displays: vec![Display { name: "eDP-1".into(), mode: (1920, 1080, 144_003), rates: vec![144_003, 60_000, 48_000] }],
                    cards: vec![("8086:0001".into(), false), ("10de:0002".into(), true)],
                }),
                no_notifications: false,
            }
        }

        pub fn desktop() -> Self {
            let f = Self::laptop();
            {
                let mut p = f.parts.borrow_mut();
                p.lights.clear();
                p.displays.clear();
                p.cards.truncate(1);
            }
            f
        }

        pub fn snapshot(&self) -> Parts {
            self.parts.borrow().clone()
        }

        pub fn unplug_display(&self) {
            let mut p = self.parts.borrow_mut();
            p.lights.clear();
            p.displays.clear();
        }
    }

    impl Machine for Fake {
        fn dnd(&self) -> Result<bool, String> {
            if self.no_notifications { Err(super::no_notifications()) } else { Ok(self.parts.borrow().dnd) }
        }
        fn set_dnd(&self, on: bool) -> Result<(), String> {
            self.parts.borrow_mut().dnd = on;
            Ok(())
        }
        fn power(&self) -> Option<(String, Vec<String>)> {
            Some((self.parts.borrow().power.clone()?, ["saver", "balanced", "performance"].map(String::from).to_vec()))
        }
        fn set_power(&self, mode: &str) -> Result<(), String> {
            self.parts.borrow_mut().power = Some(mode.into());
            Ok(())
        }
        fn brightness(&self) -> Vec<(String, i32)> {
            self.parts.borrow().lights.clone()
        }
        fn set_brightness(&self, i: usize, pct: i32) -> Result<(), String> {
            self.parts.borrow_mut().lights[i].1 = pct;
            Ok(())
        }
        fn displays(&self) -> Vec<Display> {
            self.parts.borrow().displays.clone()
        }
        fn set_mode(&self, name: &str, w: u32, h: u32, mhz: u32) -> Result<(), String> {
            let mut p = self.parts.borrow_mut();
            p.displays.iter_mut().find(|d| d.name == name).ok_or("no display")?.mode = (w, h, mhz);
            Ok(())
        }
        fn cards(&self) -> Vec<(String, bool)> {
            self.parts.borrow().cards.clone()
        }
        fn sound_device(&self) -> String {
            String::new()
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn reads_the_displays_of_the_desktop() {
        let j = r#"[{"name":"DP-1","enabled":true,"current":{"width":2560,"height":1440,"refresh_mhz":165000},"modes":[{"width":2560,"height":1440,"refresh_mhz":[165000,59951],"preferred":true},{"width":1920,"height":1080,"refresh_mhz":[60000],"preferred":false}]},{"name":"HDMI-A-1","enabled":false,"current":null,"modes":[]}]"#;
        let d = parse_displays(j);
        assert_eq!(d.len(), 1);
        assert_eq!(d[0].rates, [165000, 59951]);
        assert_eq!(d[0].slower(60), Some(59951));
        assert_eq!(d[0].slower(165), None);
        assert_eq!(d[0].slower(30), None, "nothing that slow: left alone");
        assert!(parse_displays("error").is_empty());
    }
}
