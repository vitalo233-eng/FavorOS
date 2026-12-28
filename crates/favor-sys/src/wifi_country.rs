//! The country Wi-Fi works in: which channels are allowed, how strong the radio may be. Many
//! adapters start with a cautious world setting or the maker's country and then do not find, or do
//! not use, part of the 5 GHz networks. The country is the one of the time zone, or the one chosen
//! in Settings; never another one for the sake of its channels.

use std::{fs, path::Path, process::Command};

const ZONEINFO: &str = "/usr/share/zoneinfo";

fn is_code(c: &str) -> bool {
    c.len() == 2 && c.bytes().all(|b| b.is_ascii_uppercase())
}

/// Country of a zone in the text of `zone.tab`; `links` is `tzdata.zi`, which knows the old names.
fn country_in(tab: &str, links: &str, zone: &str) -> Option<String> {
    let of = |zone: &str| {
        tab.lines().filter(|l| !l.starts_with('#')).find_map(|l| {
            let mut f = l.split('\t');
            let (code, name) = (f.next()?, f.nth(1)?);
            (name == zone && is_code(code)).then(|| code.to_string())
        })
    };
    of(zone).or_else(|| {
        links.lines().find_map(|l| {
            let mut f = l.split(' ');
            (f.next() == Some("L")).then_some(())?;
            let (now, old) = (f.next()?, f.next()?);
            (old == zone).then(|| of(now))?
        })
    })
}

/// `Europe/Kyiv` → `UA`; nothing for zones without a country (UTC).
pub fn of_zone(zone: &str) -> Option<String> {
    let read = |f: &str| fs::read_to_string(Path::new(ZONEINFO).join(f)).unwrap_or_default();
    country_in(&read("zone.tab"), &read("tzdata.zi"), zone.trim())
}

/// The country to work in: the chosen one, else the one of the zone.
pub fn wanted(chosen: &str, zone: &str) -> Option<String> {
    let chosen = chosen.trim().to_uppercase();
    if is_code(&chosen) {
        Some(chosen)
    } else {
        of_zone(zone)
    }
}

fn iw(args: &[&str]) -> bool {
    let quiet = std::process::Stdio::null;
    Command::new("iw").args(args).stdin(quiet()).stdout(quiet()).stderr(quiet()).status().is_ok_and(|s| s.success())
}

/// The kernel looks for the rules of countries before the system is mounted and does not find
/// them; without them it knows no country at all.
pub fn load_rules() -> bool {
    iw(&["reg", "reload"])
}

/// Tells the kernel, and through it every adapter, the country. Adapters that decide themselves
/// (Intel) do not listen.
pub fn set(country: &str) -> bool {
    is_code(country) && iw(&["reg", "set", country])
}

/// The careful setting of the world, the one before any country is known.
pub fn set_world() -> bool {
    iw(&["reg", "set", "00"])
}

/// The country an adapter did not work with, for Settings; gone after the next start.
const REFUSED: &str = "/run/favor-wifi-refused";

pub fn note_refused(country: Option<&str>) {
    let _ = match country {
        Some(c) => fs::write(REFUSED, c),
        None => fs::remove_file(REFUSED),
    };
}

pub fn refused() -> Option<String> {
    fs::read_to_string(REFUSED).ok().map(|c| c.trim().to_string()).filter(|c| is_code(c))
}

/// What a search on one channel came to.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Search {
    Done,
    /// The adapter took the channel and then gave up.
    Refused,
    /// Busy, or it knows no such channel.
    Unknown,
}

fn search(ok: bool, said: &str) -> Search {
    match (ok, said.contains("scan aborted")) {
        (_, true) => Search::Refused,
        (true, false) => Search::Done,
        _ => Search::Unknown,
    }
}

/// Some firmware allows the 5 GHz channels of a country and then refuses every search on them.
/// Three refusals in a row count: one may come from a connection that is being made.
fn is_refusal(mut look: impl FnMut() -> Search) -> bool {
    let mut refused = 0;
    for _ in 0..10 {
        match look() {
            Search::Done => return false,
            Search::Refused => refused += 1,
            Search::Unknown => {}
        }
        if refused == 3 {
            return true;
        }
    }
    false
}

/// `iface` finds nothing on 5 GHz with the rules it has now. Takes seconds.
pub fn refuses_5ghz(iface: &str) -> bool {
    is_refusal(|| {
        std::thread::sleep(std::time::Duration::from_secs(1));
        let out = Command::new("iw").args(["dev", iface, "scan", "freq", "5180", "passive"]).output();
        out.map_or(Search::Unknown, |o| search(o.status.success(), &String::from_utf8_lossy(&o.stdout)))
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    const TAB: &str = "# comment\nUA\t+5026+03031\tEurope/Kyiv\tmost of Ukraine\nIN\t+2232+08822\tAsia/Kolkata\n";
    const LINKS: &str = "# version\nR x\nL Europe/Kyiv Europe/Kiev\nL Asia/Kolkata Asia/Calcutta\n";

    #[test]
    fn the_country_of_a_zone() {
        assert_eq!(country_in(TAB, LINKS, "Europe/Kyiv").as_deref(), Some("UA"));
        assert_eq!(country_in(TAB, LINKS, "Europe/Kiev").as_deref(), Some("UA"));
        assert_eq!(country_in(TAB, LINKS, "Asia/Calcutta").as_deref(), Some("IN"));
        assert_eq!(country_in(TAB, LINKS, "UTC"), None);
        assert_eq!(country_in(TAB, LINKS, ""), None);
    }

    #[test]
    fn the_chosen_country_comes_first() {
        assert_eq!(wanted(" de ", "UTC").as_deref(), Some("DE"));
        assert_eq!(wanted("", "UTC"), None);
        assert_eq!(wanted("00", "UTC"), None, "the world is no country");
        assert!(!set("de; reboot"));
    }

    #[test]
    fn a_country_the_firmware_does_not_work_in_is_noticed() {
        assert_eq!(search(true, "scan aborted!\n"), Search::Refused, "iw calls this a success");
        assert_eq!(search(true, "BSS 02:00:00:00:00:00(on wlan0)\n"), Search::Done);
        assert_eq!(search(true, ""), Search::Done, "nobody around");
        assert_eq!(search(false, ""), Search::Unknown, "busy");
        let run = |v: &[Search]| {
            let mut v = v.iter().copied().chain(std::iter::repeat(Search::Unknown));
            is_refusal(|| v.next().unwrap())
        };
        use Search::*;
        assert!(run(&[Refused, Unknown, Refused, Refused]));
        assert!(!run(&[Refused, Refused, Done, Refused, Refused, Refused]));
        assert!(!run(&[]), "an adapter without 5 GHz");
    }
}
