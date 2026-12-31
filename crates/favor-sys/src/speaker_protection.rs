//! Protection of the speakers by the processor inside their amplifiers (Cirrus CS35L41): it knows
//! the resistance of this unit's speakers and holds their temperature and travel. What the board
//! has is in /usr/share/favoros/speaker-protection:
//!
//!   board        xiaomi,cupid
//!   card         hw:0
//!   calibration  persist:audio/crus_calr.bin    partition and file, one little-endian u32 for each
//!   amplifier    SpkrLeft                       prefix of its controls, in the order of the calibration
//!
//! An amplifier whose processor does not run is silent when it is told to play through it. So the
//! sound is led there only once the program and the calibration are in; otherwise it goes past it.

use std::fs;
use std::io::{Error, Result};
use std::path::Path;
use std::process::{Command, Stdio};
use std::time::Duration;

const PLAN: &str = "/usr/share/favoros/speaker-protection";
/// The values of this unit, taken from the maker's partition once.
const KEPT: &str = "/var/lib/favoros/device/speaker-calibration";
/// About 3 to 12 ohm: anything else is no calibration of a speaker.
const PLAUSIBLE: std::ops::RangeInclusive<u32> = 4200..=16800;

#[derive(Debug, Default, PartialEq)]
struct Plan {
    board: String,
    card: String,
    partition: String,
    file: String,
    amplifiers: Vec<String>,
}

fn parse(text: &str) -> Option<Plan> {
    let mut p = Plan::default();
    for line in text.lines().map(str::trim).filter(|l| !l.is_empty() && !l.starts_with('#')) {
        let (key, value) = line.split_once(char::is_whitespace)?;
        let value = value.trim().to_string();
        match key {
            "board" => p.board = value,
            "card" => p.card = value,
            "calibration" => {
                let (partition, file) = value.split_once(':')?;
                (p.partition, p.file) = (partition.into(), file.into());
            }
            "amplifier" => p.amplifiers.push(value),
            _ => return None,
        }
    }
    (!p.board.is_empty() && !p.card.is_empty() && !p.file.is_empty() && !p.amplifiers.is_empty()).then_some(p)
}

fn values(bytes: &[u8], count: usize) -> Option<Vec<u32>> {
    let all: Vec<u32> = bytes.chunks_exact(4).take(count).map(|c| u32::from_le_bytes([c[0], c[1], c[2], c[3]])).collect();
    (all.len() == count && all.iter().all(|v| PLAUSIBLE.contains(v))).then_some(all)
}

/// A word of the amplifier's processor as amixer takes and prints it.
fn word(v: u32) -> String {
    v.to_be_bytes().map(|b| format!("0x{b:02x}")).join(",")
}

fn calibration(p: &Plan) -> Result<Vec<u32>> {
    let count = p.amplifiers.len();
    if let Some(v) = fs::read(KEPT).ok().and_then(|b| values(&b, count)) {
        return Ok(v);
    }
    let bytes = crate::maker_partition::with(&p.partition, |files| fs::read(files.join(&p.file)))?;
    let v = values(&bytes, count).ok_or_else(|| Error::other("no calibration of the speakers"))?;
    if let Some(dir) = Path::new(KEPT).parent() {
        fs::create_dir_all(dir)?;
    }
    fs::write(KEPT, &bytes)?;
    Ok(v)
}

struct Card<'a>(&'a str);

impl Card<'_> {
    fn amixer(&self, what: &str, control: &str, value: Option<&str>) -> Result<String> {
        let id = format!("iface=MIXER,name='{control}'");
        let out = Command::new("amixer").args(["-D", self.0, what, &id]).args(value).stdin(Stdio::null()).stderr(Stdio::null()).output()?;
        if !out.status.success() {
            return Err(Error::other(format!("{control}: {what} failed")));
        }
        let text = String::from_utf8_lossy(&out.stdout);
        Ok(text.lines().find_map(|l| l.trim().strip_prefix(": values=")).unwrap_or_default().to_string())
    }

    fn set(&self, control: &str, value: &str) -> Result<()> {
        self.amixer("cset", control, Some(value)).map(drop)
    }

    fn get(&self, control: &str) -> Result<String> {
        self.amixer("cget", control, None)
    }

    fn protect(&self, amplifier: &str, resistance: u32) -> Result<()> {
        self.set(&format!("{amplifier} DSP1 Preload Switch"), "1")?;
        // The program comes in a work of the kernel; its controls appear with it.
        let of = |name: &str| format!("{amplifier} DSP1 Protection cd {name}");
        let there = (0..30).any(|_| {
            let found = self.get(&of("CAL_R")).is_ok();
            if !found {
                std::thread::sleep(Duration::from_millis(100));
            }
            found
        });
        if !there {
            return Err(Error::other(format!("{amplifier}: the program did not load")));
        }
        for (name, value) in [("CAL_R", resistance), ("CAL_STATUS", 1), ("CAL_CHECKSUM", resistance + 1)] {
            self.set(&of(name), &word(value))?;
            if self.get(&of(name))? != word(value) {
                return Err(Error::other(format!("{amplifier}: {name} was not taken")));
            }
        }
        self.set(&format!("{amplifier} DSP RX1 Source"), "ASPRX1")?;
        self.set(&format!("{amplifier} DSP RX2 Source"), "ASPRX1")
    }

    fn lead(&self, amplifiers: &[String], way: &str) -> Result<()> {
        amplifiers.iter().try_for_each(|a| self.set(&format!("{a} PCM Source"), way))
    }
}

/// Something is being played on any card.
fn playing() -> bool {
    let list = |p: &Path| fs::read_dir(p).into_iter().flatten().flatten().map(|e| e.path()).collect::<Vec<_>>();
    let named = |p: &Path, start: &str, end: &str| {
        p.file_name().and_then(|n| n.to_str()).is_some_and(|n| n.starts_with(start) && n.ends_with(end))
    };
    list(Path::new("/proc/asound"))
        .iter()
        .filter(|c| named(c, "card", ""))
        .flat_map(|c| list(c))
        .filter(|p| named(p, "pcm", "p"))
        .flat_map(|p| list(&p))
        .any(|s| fs::read_to_string(s.join("status")).is_ok_and(|t| t.trim() != "closed"))
}

/// Waits for the card and for silence, then puts the protection in. False: this board has none.
pub fn start() -> Result<bool> {
    let Some(p) = fs::read_to_string(PLAN).ok().and_then(|t| parse(&t)) else { return Ok(false) };
    let board = fs::read("/proc/device-tree/compatible").unwrap_or_default();
    if !board.split(|&b| b == 0).any(|n| n == p.board.as_bytes()) {
        return Ok(false);
    }
    let resistance = calibration(&p)?;
    let card = Card(&p.card);
    let source = format!("{} PCM Source", p.amplifiers[0]);
    if !(0..240).any(|i| {
        if i > 0 {
            std::thread::sleep(Duration::from_millis(500));
        }
        card.get(&source).is_ok()
    }) {
        return Err(Error::other("no sound card"));
    }
    while playing() {
        std::thread::sleep(Duration::from_millis(500));
    }
    let done = p
        .amplifiers
        .iter()
        .zip(&resistance)
        .try_for_each(|(a, r)| card.protect(a, *r))
        .and_then(|()| card.lead(&p.amplifiers, "DSP"));
    if done.is_err() {
        // One by one: a refusal of the first must not keep the other silent.
        for a in &p.amplifiers {
            let _ = card.set(&format!("{a} PCM Source"), "ASP");
            let _ = card.set(&format!("{a} DSP1 Preload Switch"), "0");
        }
    }
    done.map(|()| true)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_plan_is_read() {
        let p = parse("# x\nboard a,b\ncard hw:0\ncalibration persist:audio/r.bin\namplifier L\namplifier R\n").unwrap();
        assert_eq!((p.board.as_str(), p.partition.as_str(), p.file.as_str()), ("a,b", "persist", "audio/r.bin"));
        assert_eq!(p.amplifiers, ["L", "R"]);
        assert_eq!(parse("board a,b\ncard hw:0\n"), None);
        assert_eq!(parse("what is this\n"), None);
    }

    #[test]
    fn only_a_speaker_is_a_calibration() {
        let bytes: Vec<u8> = [9000u32, 9500].iter().flat_map(|v| v.to_le_bytes()).collect();
        assert_eq!(values(&bytes, 2), Some(vec![9000, 9500]));
        assert_eq!(values(&bytes, 3), None);
        assert_eq!(values(&[0; 8], 2), None);
        assert_eq!(values(&[0xff; 8], 2), None);
    }

    #[test]
    fn words_go_high_byte_first() {
        assert_eq!(word(0x1234), "0x00,0x00,0x12,0x34");
    }

    #[test]
    fn the_plans_of_the_boards_are_read() {
        let devices = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../os-builder/arm64/devices");
        let mut seen = 0;
        for board in fs::read_dir(devices).unwrap().flatten() {
            let Ok(text) = fs::read_to_string(board.path().join("speaker-protection")) else { continue };
            parse(&text).unwrap_or_else(|| panic!("{}", board.path().display()));
            seen += 1;
        }
        assert!(seen > 0);
    }
}
