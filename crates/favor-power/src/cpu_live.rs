//! Power and voltage of the processor. The counters are open only while somebody looks: they keep
//! the processor from its deepest rest. Fine-grained energy readings can give away secrets of
//! programs, so the service answers in tenths of a watt and not more than twice a second.

use std::collections::BTreeMap;
use std::fs::{self, File};
use std::os::fd::{AsRawFd, FromRawFd, OwnedFd};
use std::os::unix::fs::FileExt;
use std::path::Path;
use std::time::{Duration, Instant};

use favor_sys::cpu::{parse_list, Root};

const NOT_OFTENER: Duration = Duration::from_millis(500);
/// Nobody has asked for so long: the page is closed.
pub const LEFT: Duration = Duration::from_secs(5);

/// One counter of energy as the kernel describes it (`/sys/bus/event_source/devices/power`).
#[derive(Debug, Clone, PartialEq)]
struct Domain {
    name: String,
    config: u64,
    /// Joules in one step.
    scale: f64,
}

struct Counter {
    name: String,
    scale: f64,
    fd: OwnedFd,
    last: Option<u64>,
}

struct Open {
    counters: Vec<Counter>,
    /// Intel tells the voltage each core has now.
    volts: Vec<(u32, File)>,
    at: Option<Instant>,
    asked: Instant,
    watts: BTreeMap<String, f32>,
    volts_now: BTreeMap<u32, f32>,
}

pub struct Meter {
    root: Root,
    intel: bool,
    open: Option<Open>,
}

fn text(p: &Path) -> Option<String> {
    fs::read_to_string(p).ok().map(|t| t.trim().to_string())
}

/// The kind of these events for the kernel, the processors to count on, the counters.
fn domains(root: &Root) -> Option<(u32, Vec<u32>, Vec<Domain>)> {
    let dir = root.at("sys/bus/event_source/devices/power");
    let kind = text(&dir.join("type"))?.parse().ok()?;
    let on = parse_list(&text(&dir.join("cpumask"))?);
    let mut list: Vec<Domain> = fs::read_dir(dir.join("events"))
        .ok()?
        .flatten()
        .filter_map(|e| {
            let file = e.file_name().to_string_lossy().into_owned();
            let name = file.strip_prefix("energy-").filter(|n| !n.contains('.'))?.to_string();
            let config = u64::from_str_radix(text(&e.path())?.strip_prefix("event=0x")?, 16).ok()?;
            if text(&dir.join(format!("events/{file}.unit")))? != "Joules" {
                return None;
            }
            let scale = text(&dir.join(format!("events/{file}.scale")))?.parse().ok()?;
            Some(Domain { name, config, scale })
        })
        .collect();
    list.sort_by(|a, b| a.name.cmp(&b.name));
    Some((kind, on, list))
}

/// Counts an event on one processor for all programs.
fn count(kind: u32, config: u64, cpu: u32) -> Option<OwnedFd> {
    // The first 64 bytes of `perf_event_attr` (PERF_ATTR_SIZE_VER0): type, size, config.
    let mut attr = [0u64; 8];
    attr[0] = u64::from(kind) | 64 << 32;
    attr[1] = config;
    const CLOEXEC: libc::c_ulong = 1 << 3;
    // SAFETY: a zeroed attribute of the size it names; the new descriptor is owned here.
    unsafe {
        let fd = libc::syscall(libc::SYS_perf_event_open, attr.as_ptr(), -1, cpu as libc::c_int, -1, CLOEXEC);
        (fd >= 0).then(|| OwnedFd::from_raw_fd(fd as i32))
    }
}

fn value(fd: &OwnedFd) -> Option<u64> {
    let mut b = [0u8; 8];
    // SAFETY: the buffer and its length.
    let n = unsafe { libc::read(fd.as_raw_fd(), b.as_mut_ptr().cast(), b.len()) };
    (n == 8).then(|| u64::from_ne_bytes(b))
}

/// IA32_PERF_STATUS, bits 47:32 in 1/8192 of a volt.
fn volts(raw: u64) -> Option<f32> {
    let v = (raw >> 32 & 0xFFFF) as f32 / 8192.0;
    (0.2..=2.0).contains(&v).then_some((v * 1000.0).round() / 1000.0)
}

impl Open {
    fn new(root: &Root, intel: bool) -> Self {
        let counters = domains(root)
            .map(|(kind, on, list)| {
                list.iter()
                    .flat_map(|d| on.iter().filter_map(|c| Some(Counter { name: d.name.clone(), scale: d.scale, fd: count(kind, d.config, *c)?, last: None })).collect::<Vec<_>>())
                    .collect()
            })
            .unwrap_or_default();
        let volts = if intel {
            root.cpu().cores().filter_map(|c| c.cpus.first()).filter_map(|c| Some((*c, File::open(root.at(&format!("dev/cpu/{c}/msr"))).ok()?))).collect()
        } else {
            Vec::new()
        };
        Self { counters, volts, at: None, asked: Instant::now(), watts: BTreeMap::new(), volts_now: BTreeMap::new() }
    }

    fn step(&mut self) {
        let now = Instant::now();
        let past = self.at.map(|a| now.duration_since(a));
        self.asked = now;
        if past.is_some_and(|p| p < NOT_OFTENER) {
            return;
        }
        self.at = Some(now);
        self.watts.clear();
        for c in &mut self.counters {
            let v = value(&c.fd);
            if let (Some(v), Some(l), Some(p)) = (v, c.last, past) {
                *self.watts.entry(c.name.clone()).or_default() += (v.wrapping_sub(l) as f64 * c.scale / p.as_secs_f64()) as f32;
            }
            c.last = v;
        }
        // A part that counts nothing is not there.
        self.watts.retain(|_, w| *w > 0.0 && *w < 5000.0);
        self.watts.values_mut().for_each(|w| *w = (*w * 10.0).round() / 10.0);
        self.volts_now = self
            .volts
            .iter()
            .filter_map(|(c, f)| {
                let mut b = [0u8; 8];
                f.read_exact_at(&mut b, 0x198).ok()?;
                Some((*c, volts(u64::from_ne_bytes(b))?))
            })
            .collect();
    }
}

impl Meter {
    pub fn new(root: Root, intel: bool) -> Self {
        Self { root, intel, open: None }
    }

    /// Watts since the last look and volts now. The first look only begins to count.
    pub fn read(&mut self) -> (BTreeMap<String, f32>, BTreeMap<u32, f32>) {
        let o = self.open.get_or_insert_with(|| Open::new(&self.root, self.intel));
        o.step();
        (o.watts.clone(), o.volts_now.clone())
    }

    pub fn is_open(&self) -> bool {
        self.open.is_some()
    }

    pub fn close_if_left(&mut self) {
        if self.open.as_ref().is_some_and(|o| o.asked.elapsed() >= LEFT) {
            self.open = None;
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use favor_sys::cpu::fake;

    #[test]
    fn counters_as_the_kernel_describes_them() {
        let t = tempfile::tempdir().unwrap();
        let d = "sys/bus/event_source/devices/power";
        for (f, v) in [
            ("type", "13"),
            ("cpumask", "0,24"),
            ("events/energy-pkg", "event=0x02"),
            ("events/energy-pkg.scale", "2.3283064365386962890625e-10"),
            ("events/energy-pkg.unit", "Joules"),
            ("events/energy-odd", "event=0x07"),
        ] {
            fake::put(t.path(), &format!("{d}/{f}"), v);
        }
        let (kind, on, list) = domains(&Root(t.path().into())).unwrap();
        assert_eq!((kind, on, list.len()), (13, vec![0, 24], 1));
        assert_eq!((list[0].name.as_str(), list[0].config), ("pkg", 2));
        assert!((list[0].scale * 4_294_967_296.0 - 1.0).abs() < 1e-9);
    }

    #[test]
    fn a_computer_without_counters_answers_nothing() {
        let t = tempfile::tempdir().unwrap();
        let mut m = Meter::new(Root(t.path().into()), true);
        assert_eq!(m.read(), (BTreeMap::new(), BTreeMap::new()));
        assert!(m.is_open());
        m.close_if_left();
        assert!(m.is_open(), "somebody has just looked");
    }

    #[test]
    fn volts_of_an_intel_core() {
        assert_eq!(volts(0x2800_u64 << 32 | 0x2B00), Some(1.25));
        assert_eq!(volts(0x2B00), None);
    }
}
