//! The work behind the window: finds a device, looks whether Favor Boot can go on it, writes it.

use std::io;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::{Receiver, RecvTimeoutError};
use std::sync::Arc;
use std::time::{Duration, Instant};

use crate::fastboot::{self, Loader};
use crate::server::{self, Device, List};
use crate::usb::{self, Found, Link, Reach};

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Check {
    /// The first loader, not the one Android has for its own updates.
    Loader,
    Unlocked,
    Battery,
    /// The loader knows which half it starts, and the partitions are there with room for the images.
    Places,
    /// Enough memory for the system.
    Room,
}

#[derive(Clone, Debug)]
pub struct Report {
    pub device: Device,
    pub slot: char,
    pub checks: Vec<(Check, bool)>,
}

impl Report {
    pub fn ready(&self) -> bool {
        self.checks.iter().all(|c| c.1)
    }
}

#[derive(Clone, Debug, PartialEq)]
pub enum Stage {
    Download,
    /// Which partition of how many.
    Write(usize, usize),
    /// Reading what was written back, where the loader can.
    Verify,
    Restart,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Failure {
    Server(server::Trouble),
    /// `begun`: something was already written.
    Lost { begun: bool },
    Refused { begun: bool, words: String },
    /// Another device, or its state changed after the look.
    Changed,
    /// What was read back is not what was written.
    Differs,
}

#[derive(Clone, Debug)]
pub enum State {
    Search { near: bool },
    Many,
    Denied { trouble: Option<String> },
    NoDriver { trouble: Option<String> },
    /// It is there and says nothing sensible.
    Silent,
    Foreign { product: String },
    Checked(Report),
    Work { device: Device, stage: Stage, share: f32 },
    Done { device: Device },
    Failed { device: Device, failure: Failure },
}

#[derive(Clone, Debug)]
pub enum Net {
    Waiting,
    Here(List),
    Trouble(server::Trouble),
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Order {
    Access,
    ToLoader,
    Install,
    /// Look at everything anew.
    Again,
}

/// What a look at the device gave.
#[derive(Debug)]
pub enum Look {
    Known(Report),
    Foreign(String),
}

/// Asks the device about everything Favor Boot needs. It changes nothing.
pub fn look<L: Link>(l: &mut Loader<L>, list: &List) -> Result<Look, fastboot::Trouble> {
    let product = l.get("product")?.unwrap_or_default();
    let Some(device) = list.devices.iter().find(|d| d.product == product.trim()) else { return Ok(Look::Foreign(product)) };
    let mut checks = vec![];
    let first = l.get("is-userspace")?.as_deref() != Some("yes");
    checks.push((Check::Loader, first));
    let unlocked = l.get("unlocked")?.as_deref() == Some("yes");
    checks.push((Check::Unlocked, unlocked));
    checks.push((Check::Battery, l.get("battery-soc-ok")?.as_deref() != Some("no")));
    let slot = l.get("current-slot")?.unwrap_or_default().trim().trim_start_matches('_').chars().next().unwrap_or(' ');
    let mut places = matches!(slot, 'a' | 'b');
    let most = l.get("max-download-size")?.and_then(|t| fastboot::size(&t));
    if places && first {
        for p in &device.parts {
            let room = l.get(&format!("partition-size:{}_{slot}", p.partition))?.and_then(|t| fastboot::hex(&t));
            places &= room.is_some_and(|r| if p.whole { r == p.size } else { r >= p.size }) && most.is_none_or(|m| m >= p.size);
        }
    }
    checks.push((Check::Places, places));
    let room = l.get("partition-size:userdata")?.and_then(|t| fastboot::hex(&t));
    checks.push((Check::Room, room.is_none_or(|r| r >= device.room)));
    Ok(Look::Known(Report { device: device.clone(), slot, checks }))
}

/// Writes all images, the kernel last, and starts the device. An error leaves it in the loader.
pub fn write<L: Link>(l: &mut Loader<L>, list: &List, was: &Report, images: &[Vec<u8>], tell: &mut dyn FnMut(Stage, f32)) -> Result<(), Failure> {
    let device = &was.device;
    match look(l, list) {
        Ok(Look::Known(r)) if r.ready() && r.device.product == device.product && r.slot == was.slot => {}
        Err(fastboot::Trouble::Lost(_)) => return Err(Failure::Lost { begun: false }),
        _ => return Err(Failure::Changed),
    }
    let all: usize = images.iter().map(Vec::len).sum();
    let mut before = 0;
    for (i, (part, image)) in device.parts.iter().zip(images).enumerate() {
        let stage = Stage::Write(i + 1, images.len());
        tell(stage.clone(), before as f32 / all as f32);
        let r = l.flash(&format!("{}_{}", part.partition, was.slot), image, &mut |n| tell(stage.clone(), (before + n) as f32 / all as f32));
        match r {
            Err(fastboot::Trouble::Lost(_)) => return Err(Failure::Lost { begun: true }),
            Err(fastboot::Trouble::Refused(words)) => return Err(Failure::Refused { begun: i > 0, words }),
            Ok(()) => before += image.len(),
        }
    }
    // A loader that can read partitions back proves the write; the others are trusted, as fastboot itself does.
    if l.get("max-fetch-size").map_err(|_| Failure::Lost { begun: true })?.is_some() {
        let mut before = 0;
        for (part, image) in device.parts.iter().zip(images) {
            let r = l.fetch(&format!("{}_{}", part.partition, was.slot), image.len(), &mut |n| tell(Stage::Verify, (before + n) as f32 / all as f32));
            match r {
                Ok(back) if back == *image => before += image.len(),
                Ok(_) => return Err(Failure::Differs),
                Err(fastboot::Trouble::Lost(_)) => return Err(Failure::Lost { begun: true }),
                Err(fastboot::Trouble::Refused(words)) => return Err(Failure::Refused { begun: true, words }),
            }
        }
    }
    // A slot that ran out of tries would go straight back to the loader.
    match l.revive(was.slot) {
        Ok(()) => {}
        Err(fastboot::Trouble::Lost(_)) => return Err(Failure::Lost { begun: true }),
        Err(fastboot::Trouble::Refused(words)) => return Err(Failure::Refused { begun: true, words }),
    }
    tell(Stage::Restart, 1.0);
    // Written is written: without an answer the person restarts it by the button.
    let _ = l.restart("reboot");
    Ok(())
}

pub struct Engine {
    pub orders: Receiver<Order>,
    pub stop: Arc<AtomicBool>,
    pub tell: Box<dyn Fn(State, Net) + Send>,
}

const LIST_AGAIN: Duration = Duration::from_secs(600);
const LIST_RETRY: Duration = Duration::from_secs(6);

impl Engine {
    pub fn run(self) {
        let (put, got) = std::sync::mpsc::channel();
        let ask = move || {
            let put = put.clone();
            std::thread::spawn(move || drop(put.send(server::list())));
        };
        ask();
        let (mut net, mut asked, mut asking) = (Net::Waiting, Instant::now(), true);
        // The device the state speaks of, and whether the state stays until the person says otherwise.
        let (mut seen, mut state, mut stays): (Option<Found>, State, bool) = (None, State::Search { near: false }, false);
        loop {
            if let Ok(r) = got.try_recv() {
                asking = false;
                match r {
                    Ok(l) => (net, seen) = (Net::Here(l), None),
                    // An old list is better than none.
                    Err(e) if !matches!(net, Net::Here(_)) => net = Net::Trouble(e),
                    Err(_) => {}
                }
            }
            let due = if matches!(net, Net::Here(_)) { LIST_AGAIN } else { LIST_RETRY };
            if !asking && !stays && asked.elapsed() > due {
                (asked, asking) = (Instant::now(), true);
                ask();
            }
            if !stays {
                self.step(&net, &mut seen, &mut state);
            }
            (self.tell)(state.clone(), net.clone());
            let order = match self.orders.recv_timeout(Duration::from_millis(700)) {
                Ok(o) => o,
                Err(RecvTimeoutError::Timeout) => continue,
                Err(RecvTimeoutError::Disconnected) => return,
            };
            match (order, &seen, &state) {
                (Order::Access, Some(f), State::Denied { .. } | State::NoDriver { .. }) => {
                    let trouble = usb::give_access(f).err();
                    match &mut state {
                        State::Denied { trouble: t } | State::NoDriver { trouble: t } => *t = trouble.clone(),
                        _ => {}
                    }
                    if trouble.is_none() {
                        seen = None;
                    }
                }
                (Order::ToLoader, Some(f), _) => {
                    if let Ok(p) = usb::open(f) {
                        let _ = Loader(p).restart("reboot-bootloader");
                    }
                    seen = None;
                }
                (Order::Install, Some(f), State::Checked(r)) if r.ready() => {
                    let (r, Net::Here(l)) = (r.clone(), &net) else { continue };
                    self.stop.store(false, Ordering::Relaxed);
                    state = match self.install(f, l, &r, &net) {
                        Ok(()) => State::Done { device: r.device },
                        Err(Failure::Server(server::Trouble::Stopped)) => {
                            seen = None;
                            continue;
                        }
                        Err(failure) => State::Failed { device: r.device, failure },
                    };
                    stays = true;
                }
                (Order::Again, ..) => (seen, stays, state) = (None, false, State::Search { near: false }),
                _ => {}
            }
        }
    }

    fn step(&self, net: &Net, seen: &mut Option<Found>, state: &mut State) {
        let all = usb::list();
        let one = match all.as_slice() {
            [] => {
                (*seen, *state) = (None, State::Search { near: usb::near() });
                return;
            }
            [one] => one,
            _ => {
                (*seen, *state) = (None, State::Many);
                return;
            }
        };
        if seen.as_ref() == Some(one) && !matches!(state, State::Silent) {
            return;
        }
        *state = match (one.reach, net) {
            (Reach::Denied, _) => State::Denied { trouble: None },
            (Reach::NoDriver, _) => State::NoDriver { trouble: None },
            // Nothing to compare with yet; the window says why.
            (Reach::Open, Net::Waiting | Net::Trouble(_)) => {
                (*seen, *state) = (None, State::Search { near: true });
                return;
            }
            (Reach::Open, Net::Here(l)) => match usb::open(one).map_err(fastboot::Trouble::from).and_then(|p| look(&mut Loader(p), l)) {
                Ok(Look::Known(r)) => State::Checked(r),
                Ok(Look::Foreign(product)) => State::Foreign { product },
                Err(_) => State::Silent,
            },
        };
        *seen = Some(one.clone());
    }

    fn install(&self, f: &Found, list: &List, r: &Report, net: &Net) -> Result<(), Failure> {
        let say = |stage: Stage, share: f32| (self.tell)(State::Work { device: r.device.clone(), stage, share }, net.clone());
        say(Stage::Download, 0.0);
        let all: u64 = r.device.parts.iter().map(|p| p.packed).sum();
        let (mut before, mut images) = (0, vec![]);
        // Everything is here and compared before the first byte goes to the device.
        for p in &r.device.parts {
            let image = server::image(p, &mut |n| {
                say(Stage::Download, (before + n) as f32 / all.max(1) as f32);
                !self.stop.load(Ordering::Relaxed)
            });
            images.push(image.map_err(Failure::Server)?);
            before += p.packed;
        }
        if self.stop.load(Ordering::Relaxed) {
            return Err(Failure::Server(server::Trouble::Stopped));
        }
        let pipes = usb::open(f).map_err(|_: io::Error| Failure::Lost { begun: false })?;
        write(&mut Loader(pipes), list, r, &images, &mut |s, n| say(s, n))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::fastboot::fake;

    fn list() -> List {
        serde_json::from_str(r#"{"format":1,"version":"0.7.1","devices":[
            {"product":"cupid","name":"Xiaomi 12","room":1000,"parts":[{"partition":"boot","file":"b","packed":1,"size":30,"sha256":""}]},
            {"product":"piano","name":"Xiaomi Pad 8 Pro","tablet":true,"room":1000,"parts":[
                {"partition":"init_boot","file":"i","packed":1,"size":8,"sha256":"","whole":true},
                {"partition":"vendor_boot","file":"v","packed":1,"size":96,"sha256":"","whole":true},
                {"partition":"boot","file":"b","packed":1,"size":96,"sha256":"","whole":true}]}]}"#).unwrap()
    }

    fn device(slot: &str) -> fake::Device {
        let mut d = fake::Device::default();
        for (k, v) in [("product", "piano"), ("unlocked", "yes"), ("battery-soc-ok", "yes"), ("max-download-size", "805306368"),
            ("partition-size:userdata", " 0x73517FB000")] {
            d.vars.insert(k.into(), v.into());
        }
        d.vars.insert("current-slot".into(), slot.into());
        for (p, n) in [("init_boot", "0x8"), ("vendor_boot", "0x60"), ("boot", " 0x60")] {
            d.vars.insert(format!("partition-size:{p}_{slot}"), n.into());
        }
        d
    }

    fn report(d: &mut fake::Device) -> Report {
        match look(&mut Loader(d), &list()).unwrap() {
            Look::Known(r) => r,
            Look::Foreign(p) => panic!("{p}"),
        }
    }

    fn images() -> Vec<Vec<u8>> {
        vec![vec![1; 8], vec![2; 96], vec![3; 96]]
    }

    #[test]
    fn a_good_device_is_written_in_order_and_started() {
        for slot in ["a", "b"] {
            let mut d = device(slot);
            let r = report(&mut d);
            assert!(r.ready(), "{:?}", r.checks);
            assert!(d.written.is_empty() && !d.restarted, "a look changes nothing");
            write(&mut Loader(&mut d), &list(), &r, &images(), &mut |_, _| {}).unwrap();
            let names: Vec<_> = d.written.iter().map(|w| w.0.clone()).collect();
            assert_eq!(names, [format!("init_boot_{slot}"), format!("vendor_boot_{slot}"), format!("boot_{slot}")]);
            assert_eq!(d.written.iter().map(|w| w.1.clone()).collect::<Vec<_>>(), images());
            assert!(d.restarted);
        }
    }

    #[test]
    fn a_slot_out_of_tries_gets_them_back() {
        for slot in ["a", "b"] {
            let other = if slot == "a" { "b" } else { "a" };
            let worn = || {
                let mut d = device(slot);
                for s in ["a", "b"] {
                    d.vars.insert(format!("slot-unbootable:{s}"), "yes".into());
                    d.vars.insert(format!("slot-retry-count:{s}"), "0".into());
                }
                d
            };
            let mut d = worn();
            let r = report(&mut d);
            assert_eq!(d.vars[&format!("slot-retry-count:{slot}")], "0", "a look changes nothing");
            write(&mut Loader(&mut d), &list(), &r, &images(), &mut |_, _| {}).unwrap();
            assert!(d.restarted);
            assert_eq!((&*d.vars[&format!("slot-unbootable:{slot}")], &*d.vars[&format!("slot-retry-count:{slot}")]), ("no", "7"));
            assert_eq!(d.vars[&format!("slot-unbootable:{other}")], "yes", "the other slot is not ours");

            let mut d = worn();
            d.no_slots = true;
            assert_eq!(write(&mut Loader(&mut d), &list(), &r, &images(), &mut |_, _| {}), Err(Failure::Refused { begun: true, words: "unknown command".into() }));
            assert!(!d.restarted);

            let mut d = device(slot);
            d.no_slots = true;
            write(&mut Loader(&mut d), &list(), &r, &images(), &mut |_, _| {}).unwrap();
            assert!(d.restarted, "a slot that starts needs no word");
        }
    }

    #[test]
    fn a_loader_that_reads_back_has_the_write_compared() {
        let mut d = device("a");
        d.vars.insert("max-fetch-size".into(), "1610612736".into());
        let r = report(&mut d);
        let mut verified = false;
        write(&mut Loader(&mut d), &list(), &r, &images(), &mut |s, _| verified |= s == Stage::Verify).unwrap();
        assert!(verified && d.restarted);

        let mut d = device("a");
        d.vars.insert("max-fetch-size".into(), "1610612736".into());
        d.spoils = Some(3);
        assert_eq!(write(&mut Loader(&mut d), &list(), &r, &images(), &mut |_, _| {}), Err(Failure::Differs));
        assert!(!d.restarted, "it stays in the loader for another try");
    }

    #[test]
    fn the_legion_answers_as_an_unlocked_lenovo_loader_does() {
        // Our loader in efisp and Lenovo's own once unlocked: one boot partition, the whole of it not needed.
        let l: List = serde_json::from_str(r#"{"format":1,"version":"0.7.3","devices":[
            {"product":"Baldur","name":"Lenovo Legion Y700 Gen 5","tablet":true,"unlock":"https://www.zui.com/iunlock","room":1000,
             "parts":[{"partition":"boot","file":"b","packed":1,"size":64,"sha256":""}]}]}"#).unwrap();
        let mut d = fake::Device::default();
        for (k, v) in [("product", "Baldur"), ("unlocked", "yes"), ("current-slot", "a"), ("max-download-size", "1610612736"),
            ("max-fetch-size", "1610612736"), ("partition-size:boot_a", "0x6000000"), ("partition-size:userdata", "0x3a00000000")] {
            d.vars.insert(k.into(), v.into());
        }
        let Look::Known(r) = look(&mut Loader(&mut d), &l).unwrap() else { panic!() };
        assert!(r.ready(), "{:?}", r.checks);
        write(&mut Loader(&mut d), &l, &r, &[vec![9; 64]], &mut |_, _| {}).unwrap();
        assert_eq!(d.written, [("boot_a".to_string(), vec![9; 64])]);
        assert!(d.restarted);
        // Locked: nothing is written, the page of the maker is offered.
        d.vars.insert("unlocked".into(), "no".into());
        let Look::Known(r) = look(&mut Loader(&mut d), &l).unwrap() else { panic!() };
        assert_eq!(r.checks.iter().filter(|c| !c.1).map(|c| c.0).collect::<Vec<_>>(), [Check::Unlocked]);
    }

    #[test]
    fn the_older_legion_answers_as_its_own_loader_does() {
        // The answers of a TB321FU; its loader gives nothing back to compare.
        let l: List = serde_json::from_str(r#"{"format":1,"version":"0.7.6","devices":[
            {"product":"kirby","name":"Lenovo Legion Y700 Gen 3","tablet":true,"unlock":"https://www.zui.com/iunlock","room":25769803776,
             "parts":[{"partition":"boot","file":"b","packed":1,"size":64,"sha256":""}]}]}"#).unwrap();
        let mut d = fake::Device::default();
        for (k, v) in [("product", "kirby"), ("unlocked", "yes"), ("battery-soc-ok", "yes"), ("is-userspace", "no"), ("current-slot", "a"), ("slot-count", "2"), ("max-download-size", "805306368"),
            ("partition-size:boot_a", "0x6000000"), ("partition-size:userdata", "0x3900000000")] {
            d.vars.insert(k.into(), v.into());
        }
        let Look::Known(r) = look(&mut Loader(&mut d), &l).unwrap() else { panic!() };
        assert!(r.ready(), "{:?}", r.checks);
        write(&mut Loader(&mut d), &l, &r, &[vec![9; 64]], &mut |_, _| {}).unwrap();
        assert_eq!(d.written, [("boot_a".to_string(), vec![9; 64])]);
    }

    #[test]
    fn what_does_not_fit_is_said_and_nothing_is_written() {
        for (var, value, check) in [("unlocked", Some("no"), Check::Unlocked), ("unlocked", None, Check::Unlocked), ("battery-soc-ok", Some("no"), Check::Battery),
            ("is-userspace", Some("yes"), Check::Loader), ("current-slot", None, Check::Places), ("partition-size:boot_a", Some("0x40"), Check::Places),
            ("partition-size:vendor_boot_a", None, Check::Places), ("max-download-size", Some("50"), Check::Places),
            ("partition-size:userdata", Some("0x10"), Check::Room)] {
            let mut d = device("a");
            match value {
                Some(v) => drop(d.vars.insert(var.into(), v.into())),
                None => drop(d.vars.remove(var)),
            }
            let r = report(&mut d);
            assert_eq!(r.checks.iter().filter(|c| !c.1).map(|c| c.0).collect::<Vec<_>>(), [check], "{var}");
            let good = report(&mut device("a"));
            assert_eq!(write(&mut Loader(&mut d), &list(), &good, &images(), &mut |_, _| {}), Err(Failure::Changed));
            assert!(d.written.is_empty() && !d.restarted);
        }
    }

    #[test]
    fn a_device_we_do_not_know() {
        let mut d = device("a");
        d.vars.insert("product".into(), "marble".into());
        assert!(matches!(look(&mut Loader(&mut d), &list()), Ok(Look::Foreign(p)) if p == "marble"));
    }

    #[test]
    fn a_failure_in_the_middle_leaves_it_in_the_loader() {
        let mut d = device("a");
        let r = report(&mut d);
        d.refuses = Some("vendor_boot_a".into());
        let words = "Error flashing partition : Write Protected".to_string();
        assert_eq!(write(&mut Loader(&mut d), &list(), &r, &images(), &mut |_, _| {}), Err(Failure::Refused { begun: true, words }));
        assert!(!d.restarted);
        // And the next try writes everything.
        d.refuses = None;
        d.written.clear();
        write(&mut Loader(&mut d), &list(), &r, &images(), &mut |_, _| {}).unwrap();
        assert_eq!(d.written.len(), 3);

        let mut d = device("a");
        d.unplug_after = Some(50);
        assert_eq!(write(&mut Loader(&mut d), &list(), &r, &images(), &mut |_, _| {}), Err(Failure::Lost { begun: true }));
        assert!(!d.restarted);
    }
}
