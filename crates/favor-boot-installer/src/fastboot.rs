//! The protocol of Android's boot loaders: words of up to 64 letters there, OKAY, FAIL, INFO, TEXT or DATA back.

use std::fmt;
use std::time::Duration;

use crate::usb::Link;

const QUICK: Duration = Duration::from_secs(5);
/// Writing a partition; a loader may think long before it answers.
const LONG: Duration = Duration::from_secs(120);

#[derive(Debug, PartialEq, Eq)]
pub enum Trouble {
    /// The cable or the device is gone.
    Lost(String),
    /// The loader answered no, in its own words.
    Refused(String),
}

impl fmt::Display for Trouble {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let (Trouble::Lost(w) | Trouble::Refused(w)) = self;
        f.write_str(w)
    }
}

impl From<std::io::Error> for Trouble {
    fn from(e: std::io::Error) -> Self {
        Trouble::Lost(e.to_string())
    }
}

pub struct Loader<L: Link>(pub L);

enum Said {
    Okay(String),
    Data(usize),
}

impl<L: Link> Loader<L> {
    fn answer(&mut self, wait: Duration) -> Result<Said, Trouble> {
        // Large enough for a whole packet of any USB: a shorter buffer would overflow.
        let mut b = [0u8; 4096];
        loop {
            let n = self.0.receive(&mut b, wait)?;
            let (kind, rest) = b[..n].split_at(n.min(4));
            let text = String::from_utf8_lossy(rest).trim_matches(|c: char| c == '\0' || c.is_whitespace()).to_string();
            match kind {
                b"OKAY" => return Ok(Said::Okay(text)),
                b"FAIL" => return Err(Trouble::Refused(text)),
                b"DATA" => {
                    let n = usize::from_str_radix(&text, 16).map_err(|_| Trouble::Lost("a wrong answer".into()))?;
                    return Ok(Said::Data(n));
                }
                b"INFO" | b"TEXT" => {}
                _ => return Err(Trouble::Lost("a wrong answer".into())),
            }
        }
    }

    fn ask(&mut self, words: &str, wait: Duration) -> Result<String, Trouble> {
        self.0.send(words.as_bytes(), QUICK)?;
        match self.answer(wait)? {
            Said::Okay(t) => Ok(t),
            Said::Data(_) => Err(Trouble::Lost("a wrong answer".into())),
        }
    }

    /// A variable; none when this loader does not know it.
    pub fn get(&mut self, name: &str) -> Result<Option<String>, Trouble> {
        match self.ask(&format!("getvar:{name}"), QUICK) {
            Ok(t) => Ok((!t.is_empty()).then_some(t)),
            Err(Trouble::Refused(_)) => Ok(None),
            Err(e) => Err(e),
        }
    }

    /// Gives an image into the memory of the device and has it written to a partition.
    pub fn flash(&mut self, partition: &str, image: &[u8], moved: &mut dyn FnMut(usize)) -> Result<(), Trouble> {
        self.0.send(format!("download:{:08x}", image.len()).as_bytes(), QUICK)?;
        match self.answer(QUICK)? {
            Said::Data(n) if n == image.len() => {}
            _ => return Err(Trouble::Refused("the image was not accepted".into())),
        }
        let mut done = 0;
        for piece in image.chunks(1 << 20) {
            self.0.send(piece, QUICK * 4)?;
            done += piece.len();
            moved(done);
        }
        match self.answer(LONG)? {
            Said::Okay(_) => {}
            Said::Data(_) => return Err(Trouble::Lost("a wrong answer".into())),
        }
        self.ask(&format!("flash:{partition}"), LONG).map(drop)
    }

    /// Reads the first `len` bytes of a partition back, for loaders that tell `max-fetch-size`.
    pub fn fetch(&mut self, partition: &str, len: usize, moved: &mut dyn FnMut(usize)) -> Result<Vec<u8>, Trouble> {
        self.0.send(format!("fetch:{partition}:0x0:0x{len:x}").as_bytes(), QUICK)?;
        match self.answer(LONG)? {
            Said::Data(n) if n == len => {}
            _ => return Err(Trouble::Lost("a wrong answer".into())),
        }
        let mut out = Vec::with_capacity(len);
        let mut b = vec![0u8; 1 << 20];
        while out.len() < len {
            // Never more than is still to come: the answer after it would be taken for data.
            let most = b.len().min(len - out.len());
            let n = self.0.receive(&mut b[..most], LONG)?;
            if n == 0 || out.len() + n > len {
                return Err(Trouble::Lost("a wrong answer".into()));
            }
            out.extend_from_slice(&b[..n]);
            moved(out.len());
        }
        match self.answer(LONG)? {
            Said::Okay(_) => Ok(out),
            Said::Data(_) => Err(Trouble::Lost("a wrong answer".into())),
        }
    }

    /// Gives a slot its seven tries back and takes "unbootable" from it. A loader may not know the
    /// word; that matters only when it says afterwards that it will not start the slot.
    pub fn revive(&mut self, slot: char) -> Result<(), Trouble> {
        match self.ask(&format!("set_active:{slot}"), QUICK) {
            Err(Trouble::Refused(e)) if self.get(&format!("slot-unbootable:{slot}"))?.as_deref() == Some("yes") => Err(Trouble::Refused(e)),
            Err(Trouble::Lost(e)) => Err(Trouble::Lost(e)),
            _ => Ok(()),
        }
    }

    /// The device may be gone before it answers: that is the point.
    pub fn restart(&mut self, into: &str) -> Result<(), Trouble> {
        match self.ask(into, QUICK) {
            Err(Trouble::Refused(e)) => Err(Trouble::Refused(e)),
            _ => Ok(()),
        }
    }
}

/// «0x6000000», « 6000000»: sizes of partitions are hexadecimal with the mark or without.
pub fn hex(t: &str) -> Option<u64> {
    let t = t.trim();
    u64::from_str_radix(t.strip_prefix("0x").or(t.strip_prefix("0X")).unwrap_or(t), 16).ok()
}

/// The largest download: hexadecimal only with the mark.
pub fn size(t: &str) -> Option<u64> {
    let t = t.trim();
    if t.starts_with("0x") || t.starts_with("0X") { hex(t) } else { t.parse().ok() }
}

#[cfg(test)]
pub mod fake {
    //! A device for tests: a loader that keeps what it was given.
    use super::*;
    use std::collections::BTreeMap;
    use std::io;

    #[derive(Default)]
    pub struct Device {
        pub vars: BTreeMap<String, String>,
        pub written: Vec<(String, Vec<u8>)>,
        /// Refuses to write this partition.
        pub refuses: Option<String>,
        /// The cable comes out after so many bytes of images.
        pub unplug_after: Option<usize>,
        pub restarted: bool,
        /// Does not know `set_active`.
        pub no_slots: bool,
        pub said: Vec<Vec<u8>>,
        /// Answers `fetch`; what it reads back has this byte changed.
        pub spoils: Option<usize>,
        coming: usize,
        memory: Vec<u8>,
    }

    impl Link for &mut Device {
        fn send(&mut self, data: &[u8], _: Duration) -> io::Result<()> {
            if self.coming > 0 {
                assert!(data.len() <= self.coming, "more than was announced");
                if let Some(left) = &mut self.unplug_after {
                    if *left < data.len() {
                        return Err(io::Error::from_raw_os_error(19));
                    }
                    *left -= data.len();
                }
                self.memory.extend(data);
                self.coming -= data.len();
                if self.coming == 0 {
                    self.said.push(b"OKAY".to_vec());
                }
                return Ok(());
            }
            let t = std::str::from_utf8(data).unwrap();
            assert!(t.len() <= 64, "a loader reads no more: {t}");
            let answer = if let Some(v) = t.strip_prefix("getvar:") {
                self.vars.get(v).map_or("FAILGetVar Variable Not found".to_string(), |v| format!("OKAY{v}"))
            } else if let Some(n) = t.strip_prefix("download:") {
                self.coming = usize::from_str_radix(n, 16).unwrap();
                self.memory.clear();
                format!("DATA{n}")
            } else if let Some(p) = t.strip_prefix("flash:") {
                if self.refuses.as_deref() == Some(p) {
                    "FAILError flashing partition : Write Protected".into()
                } else {
                    let image = std::mem::take(&mut self.memory);
                    self.written.push((p.into(), image));
                    self.said.push(b"INFOwriting".to_vec());
                    "OKAY".into()
                }
            } else if let Some(a) = t.strip_prefix("fetch:") {
                let mut w = a.split(':');
                let (p, at, n) = (w.next().unwrap(), w.next().unwrap(), w.next().unwrap());
                assert_eq!(at, "0x0");
                let n = usize::from_str_radix(n.trim_start_matches("0x"), 16).unwrap();
                let Some((_, image)) = self.written.iter().rev().find(|w| w.0 == p) else {
                    self.said.push(b"FAILPartition not found".to_vec());
                    return Ok(());
                };
                let mut back = image[..n.min(image.len())].to_vec();
                if let Some(i) = self.spoils.filter(|i| *i < back.len()) {
                    back[i] ^= 1;
                }
                self.said.push(format!("DATA{n:08x}").into_bytes());
                for c in back.chunks(1 << 19) {
                    self.said.push(c.to_vec());
                }
                "OKAY".into()
            } else if let Some(s) = t.strip_prefix("set_active:").filter(|_| !self.no_slots) {
                assert!(matches!(s, "a" | "b"), "{s}");
                self.vars.insert(format!("slot-unbootable:{s}"), "no".into());
                self.vars.insert(format!("slot-retry-count:{s}"), "7".into());
                "OKAY".into()
            } else if t.starts_with("reboot") {
                self.restarted = true;
                "OKAY".into()
            } else {
                "FAILunknown command".into()
            };
            self.said.push(answer.into_bytes());
            Ok(())
        }

        fn receive(&mut self, into: &mut [u8], _: Duration) -> io::Result<usize> {
            if self.said.is_empty() {
                return Err(io::ErrorKind::TimedOut.into());
            }
            // As on a cable: only a packet that is not full ends a read before its buffer is full.
            let mut n = 0;
            while n < into.len() && !self.said.is_empty() {
                let some = self.said[0].len().min(into.len() - n);
                into[n..n + some].copy_from_slice(&self.said[0][..some]);
                n += some;
                self.said[0].drain(..some);
                if self.said[0].is_empty() {
                    self.said.remove(0);
                }
                if n % 512 != 0 {
                    break;
                }
            }
            Ok(n)
        }
    }

    #[test]
    fn a_talk_with_a_loader() {
        let mut d = Device::default();
        d.vars.insert("product".into(), "piano".into());
        let mut l = Loader(&mut d);
        assert_eq!(l.get("product"), Ok(Some("piano".into())));
        assert_eq!(l.get("nothing"), Ok(None));
        let image = vec![7u8; (2 << 20) + 5];
        let mut steps = vec![];
        l.flash("boot_a", &image, &mut |n| steps.push(n)).unwrap();
        assert_eq!(steps, [1 << 20, 2 << 20, (2 << 20) + 5]);
        assert_eq!(l.fetch("boot_a", image.len(), &mut |_| {}).unwrap(), image);
        // Whole packets, not a whole number of reads.
        let even = vec![9u8; (1 << 20) + 4096];
        l.flash("dtbo_a", &even, &mut |_| {}).unwrap();
        assert_eq!(l.fetch("dtbo_a", even.len(), &mut |_| {}).unwrap(), even);
        l.0.written.pop();
        l.restart("reboot").unwrap();
        assert!(d.restarted && d.written == [("boot_a".to_string(), image)]);
    }

    #[test]
    fn numbers_of_loaders() {
        assert_eq!(hex(" 0x6000000"), Some(96 << 20));
        assert_eq!(hex("6000000"), Some(96 << 20));
        assert_eq!(size("805306368"), Some(768 << 20));
        assert_eq!(size("0x30000000"), Some(768 << 20));
        assert_eq!(hex("many"), None);
    }
}
