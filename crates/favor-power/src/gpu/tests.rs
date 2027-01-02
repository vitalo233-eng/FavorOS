use super::*;
use favor_sys::gpuctl::Fan;
use std::fs;

const RADEON: &str = "1002:67df-:-0000:03:00.0";
const INTEL: &str = "8086:a780-:-0000:00:02.0";

/// An old Radeon, whose fan is a risk, and an Intel card, whose clocks are none.
struct Fake(tempfile::TempDir);

impl Fake {
    fn new() -> Self {
        let f = Fake(tempfile::tempdir().unwrap());
        for (n, driver, vendor, device, slot) in [(0, "amdgpu", "0x1002", "0x67df", "0000:03:00.0"), (1, "i915", "0x8086", "0xa780", "0000:00:02.0")] {
            let d = format!("sys/class/drm/card{n}/device");
            f.put(&format!("{d}/uevent"), &format!("DRIVER={driver}\nPCI_SLOT_NAME={slot}\n"));
            f.put(&format!("{d}/vendor"), vendor);
            f.put(&format!("{d}/device"), device);
        }
        for (n, v) in [("temp1_input", "50000"), ("temp1_label", "edge"), ("temp1_crit", "94000"), ("pwm1", "35"), ("pwm1_max", "255"), ("pwm1_enable", "2")] {
            f.put(&format!("sys/class/drm/card0/device/hwmon/hwmon4/{n}"), v);
        }
        f.boot();
        f
    }

    /// The hardware as after a start of the computer.
    fn boot(&self) {
        let _ = fs::remove_file(self.0.path().join("run/o.json"));
        self.put("sys/class/drm/card0/device/hwmon/hwmon4/pwm1_enable", "2");
        for (n, v) in [("min", "300"), ("max", "1650"), ("RPn", "300"), ("RP0", "1650")] {
            self.put(&format!("sys/class/drm/card1/gt_{n}_freq_mhz"), v);
        }
    }

    fn put(&self, p: &str, t: &str) {
        let p = self.0.path().join(p);
        fs::create_dir_all(p.parent().unwrap()).unwrap();
        fs::write(p, t).unwrap();
    }

    fn get(&self, p: &str) -> String {
        fs::read_to_string(self.0.path().join("sys/class/drm").join(p)).unwrap().trim().into()
    }

    fn top(&self) -> String {
        self.get("card1/gt_max_freq_mhz")
    }

    /// Who leads the fan: we (1) or the card (2).
    fn fan(&self) -> String {
        self.get("card0/device/hwmon/hwmon4/pwm1_enable")
    }

    fn service(&self) -> Service {
        let r = self.0.path();
        let env = Env { sys: r.join("sys"), proc: r.join("proc"), originals: r.join("run/o.json"), nvidia: false, ..Env::default() };
        Service::new(r, env)
    }

    fn marked(&self) -> bool {
        store::is_marked(self.0.path())
    }
}

fn slow(mhz: i32) -> Tuning {
    Tuning { knobs: [("core_max".to_string(), mhz)].into(), ..Tuning::default() }
}

fn windy() -> Tuning {
    Tuning { fan: Some(Fan::Fixed(60)), ..Tuning::default() }
}

fn apply(card: &str, profile: &str, tuning: Tuning) -> Request {
    Request::Apply { card: card.into(), profile: profile.into(), tuning }
}

fn choose(card: &str, profile: &str) -> Request {
    Request::Choose { card: card.into(), profile: profile.into() }
}

fn view(s: &mut Service, card: &str) -> View {
    match s.answer(&Request::Look(card.into()), true) {
        Ok(Answer::View(v)) => *v,
        other => panic!("{other:?}"),
    }
}

#[test]
fn a_harmless_change_stays_at_once() {
    let f = Fake::new();
    let mut s = f.service();
    s.answer(&apply(INTEL, "Quiet", slow(1000)), true).unwrap();
    let v = view(&mut s, INTEL);
    assert_eq!((f.top().as_str(), v.trial, v.config.active.as_str(), v.tuning), ("1000", None, "Quiet", slow(1000)));
    s.answer(&choose(INTEL, ""), true).unwrap();
    assert_eq!(f.top(), "1650");
    s.answer(&choose(INTEL, "Quiet"), true).unwrap();
    s.answer(&Request::Rename { card: INTEL.into(), from: "Quiet".into(), to: "Тихо".into() }, true).unwrap();
    assert_eq!((view(&mut s, INTEL).config.active.as_str(), f.top().as_str()), ("Тихо", "1000"));
    s.answer(&Request::Delete { card: INTEL.into(), profile: "Тихо".into() }, true).unwrap();
    assert_eq!((view(&mut s, INTEL).config.profiles.len(), f.top().as_str()), (0, "1650"));
}

#[test]
fn a_risky_change_goes_back_unless_confirmed() {
    let f = Fake::new();
    let mut s = f.service();
    s.answer(&apply(RADEON, "Cool", windy()), true).unwrap();
    assert_eq!((f.fan().as_str(), view(&mut s, RADEON).trial), ("1", Some(20)));
    assert!(Config::load(f.0.path()).cards.is_empty(), "a computer that hangs now starts as it was");
    s.tick(Instant::now() + TRIAL);
    assert_eq!((f.fan().as_str(), view(&mut s, RADEON).tuning), ("2", Tuning::default()));

    s.answer(&apply(RADEON, "Cool", windy()), true).unwrap();
    s.answer(&Request::Undo, true).unwrap();
    assert_eq!(f.fan(), "2");

    s.answer(&apply(RADEON, "Cool", windy()), true).unwrap();
    s.answer(&Request::Keep, true).unwrap();
    s.tick(Instant::now() + TRIAL);
    assert_eq!((f.fan().as_str(), Config::load(f.0.path()).cards[RADEON].active.as_str()), ("1", "Cool"));
    assert_eq!(s.answer(&Request::Keep, true), Err(Failure::BadRequest));
    // Turned off properly: the card leads its fan again.
    s.leave();
    assert_eq!(f.fan(), "2");
}

#[test]
fn set_again_after_a_start_but_not_after_an_unlucky_one() {
    let f = Fake::new();
    let mut s = f.service();
    s.answer(&apply(INTEL, "A", slow(1000)), true).unwrap();
    drop(s);
    f.boot();
    let mut s = f.service();
    let now = Instant::now();
    s.tick(now);
    assert_eq!((f.top().as_str(), f.marked()), ("1000", true));
    s.tick(now + SETTLED);
    assert!(!f.marked());
    drop(s);

    // This time the computer stops with the mark on the disk.
    f.boot();
    let mut s = f.service();
    s.tick(Instant::now());
    drop(s);
    f.boot();
    let mut s = f.service();
    s.tick(Instant::now());
    let v = view(&mut s, INTEL);
    assert_eq!((f.top().as_str(), v.held, v.tuning.is_factory(), f.marked()), ("1650", true, true, false));
    // And stays so, until the person tries it again.
    drop(s);
    let mut s = f.service();
    s.tick(Instant::now());
    assert_eq!(f.top(), "1650");
    s.answer(&Request::Resume { card: INTEL.into() }, true).unwrap();
    assert_eq!((f.top().as_str(), view(&mut s, INTEL).trial), ("1000", Some(20)));
    s.answer(&Request::Keep, true).unwrap();
    assert!(!view(&mut s, INTEL).held && !Config::load(f.0.path()).held);
}

/// A Radeon with a fan of ours, kept; the service still runs.
fn risky(f: &Fake) -> Service {
    let mut s = f.service();
    s.answer(&apply(RADEON, "Cool", windy()), true).unwrap();
    s.answer(&Request::Keep, true).unwrap();
    assert_eq!((f.fan().as_str(), f.marked()), ("1", true));
    s
}

/// Nothing of the tuning is in force, and the next starts do not bring it back.
fn stays_off(f: &Fake) {
    for _ in 0..2 {
        f.boot();
        let mut s = f.service();
        s.tick(Instant::now());
        s.tick(Instant::now() + SETTLED);
        let v = view(&mut s, RADEON);
        assert_eq!((f.fan().as_str(), v.held, v.tuning.is_factory(), v.config.active.as_str(), f.marked()), ("2", true, true, "Cool", false));
        s.leave();
    }
}

#[test]
fn a_risky_tuning_ends_with_a_computer_that_hung_hours_later() {
    let f = Fake::new();
    let mut s = risky(&f);
    s.tick(Instant::now() + SETTLED * 50);
    assert!(f.marked());
    drop(s);
    stays_off(&f);
}

#[test]
fn a_risky_tuning_ends_with_an_unlucky_start() {
    let f = Fake::new();
    risky(&f).leave();
    assert!(!f.marked(), "turned off properly");
    f.boot();
    let mut s = f.service();
    s.tick(Instant::now());
    assert_eq!((f.fan().as_str(), f.marked()), ("1", true));
    drop(s);
    stays_off(&f);
}

#[test]
fn a_risky_tuning_ends_with_a_service_that_died() {
    let f = Fake::new();
    drop(risky(&f));
    let mut s = f.service();
    s.tick(Instant::now());
    assert_eq!((f.fan().as_str(), view(&mut s, RADEON).held), ("2", true));
    s.leave();
    stays_off(&f);
}

#[test]
fn a_card_that_hung_gets_its_factory_settings() {
    let f = Fake::new();
    let mut s = risky(&f);
    // Another card, and one that was not found.
    s.hung("0000:00:02.0");
    s.hung("");
    s.tick(Instant::now());
    assert_eq!((f.fan().as_str(), view(&mut s, RADEON).held), ("1", false));
    s.hung("0000:03:00.0");
    assert!(Config::load(f.0.path()).held, "written down before the card is touched");
    s.tick(Instant::now());
    let v = view(&mut s, RADEON);
    assert_eq!((f.fan().as_str(), v.held, v.tuning.is_factory()), ("2", true, true));
    s.leave();
    stays_off(&f);

    // On trial: nothing was written down, and nothing is left.
    let f = Fake::new();
    let mut s = f.service();
    s.answer(&apply(RADEON, "Cool", windy()), true).unwrap();
    s.hung("0000:03:00.0");
    s.tick(Instant::now());
    assert_eq!((f.fan().as_str(), view(&mut s, RADEON).trial, Config::load(f.0.path()).cards.len()), ("2", None, 0));
}

#[test]
fn a_computer_that_hung_on_trial_starts_as_it_was() {
    let f = Fake::new();
    let mut s = f.service();
    s.answer(&apply(RADEON, "Cool", windy()), true).unwrap();
    drop(s);
    f.boot();
    let mut s = f.service();
    s.tick(Instant::now());
    assert_eq!((f.fan().as_str(), view(&mut s, RADEON).config.active.as_str()), ("2", ""));
}

#[test]
fn nothing_is_written_without_a_wish() {
    fn all(d: &Path, out: &mut Vec<(PathBuf, Vec<u8>, std::time::SystemTime)>) {
        for e in fs::read_dir(d).unwrap().flatten() {
            if e.path().is_dir() {
                all(&e.path(), out);
            } else {
                out.push((e.path(), fs::read(e.path()).unwrap(), e.metadata().unwrap().modified().unwrap()));
            }
        }
    }
    let f = Fake::new();
    // As another program, or the driver, has left it.
    f.put("sys/class/drm/card1/gt_max_freq_mhz", "1200");
    let (mut before, mut after) = (vec![], vec![]);
    all(f.0.path(), &mut before);
    let mut s = f.service();
    s.answer(&Request::Cards, true).unwrap();
    for t in [Duration::ZERO, LATE, SETTLED] {
        s.tick(Instant::now() + t);
        view(&mut s, RADEON);
        view(&mut s, INTEL);
        s.woke();
    }
    s.leave();
    all(f.0.path(), &mut after);
    before.sort();
    after.sort();
    assert_eq!(before, after);
}

#[test]
fn not_set_after_a_start_when_not_wanted() {
    let f = Fake::new();
    let mut s = f.service();
    s.answer(&apply(INTEL, "A", slow(1000)), true).unwrap();
    s.answer(&Request::AtStart { card: INTEL.into(), on: false }, true).unwrap();
    // The service was started anew, the computer was not: the card is brought back.
    let mut s = f.service();
    s.tick(Instant::now());
    assert_eq!(f.top(), "1650");
    f.boot();
    let mut s = f.service();
    s.tick(Instant::now());
    let v = view(&mut s, INTEL);
    assert_eq!((f.top().as_str(), v.config.active.as_str(), v.config.profiles.len(), f.marked()), ("1650", "", 1, false));
}

#[test]
fn forgotten_in_sleep_and_set_again() {
    let f = Fake::new();
    let mut s = f.service();
    s.answer(&apply(INTEL, "A", slow(1000)), true).unwrap();
    f.put("sys/class/drm/card1/gt_max_freq_mhz", "1650");
    s.woke();
    assert_eq!(f.top(), "1000");
}

#[test]
fn every_request_is_checked() {
    let f = Fake::new();
    let mut s = f.service();
    for r in [apply(INTEL, "A", slow(9000)), apply(INTEL, "", slow(1000)), apply(INTEL, "a\nb", slow(1000)), apply(INTEL, &"x".repeat(41), slow(1000)), apply(INTEL, "A", windy()), choose(INTEL, "nobody"), Request::Resume { card: INTEL.into() }] {
        assert_eq!(s.answer(&r, true), Err(Failure::BadRequest), "{r:?}");
    }
    assert_eq!(s.answer(&apply("../../etc", "A", slow(1000)), true), Err(Failure::Gone));
    assert_eq!(s.answer(&Request::AtStart { card: "x".into(), on: true }, true), Err(Failure::Gone));
    for r in [apply(INTEL, "A", slow(1000)), Request::Undo, Request::Keep, Request::Unlock(true)] {
        assert_eq!(s.answer(&r, false), Err(Failure::Denied));
    }
    assert!(s.answer(&Request::Cards, false).is_ok());
    assert_eq!((f.top().as_str(), Config::load(f.0.path())), ("1650", Config::default()));
    for i in 0..MOST_PROFILES {
        s.answer(&apply(INTEL, &i.to_string(), slow(1000)), true).unwrap();
    }
    assert_eq!(s.answer(&apply(INTEL, "more", slow(1000)), true), Err(Failure::BadRequest));
    s.answer(&apply(INTEL, "3", slow(900)), true).unwrap();
}

#[test]
fn through_the_socket() {
    let f = Fake::new();
    let at = f.0.path().join("s.sock");
    let socket = favor_config::sock::bind_private(&at).unwrap();
    let mut s = f.service();
    std::thread::spawn(move || serve(&mut s, &socket, |_| (true, false)));
    let at = at.to_str().unwrap();
    let Ok(Answer::Cards(c)) = ask_at(at, &Request::Cards) else { panic!() };
    assert_eq!(c.iter().map(|c| c.key.as_str()).collect::<Vec<_>>(), [RADEON, INTEL]);
    let Ok(Answer::View(v)) = ask_at(at, &Request::Look(INTEL.into())) else { panic!() };
    assert_eq!((v.caps.knobs.len(), v.may_change), (2, false));
    assert_eq!(ask_at(at, &apply(INTEL, "A", slow(1000))), Err(Failure::Denied));
    let mut raw = UnixStream::connect(at).unwrap();
    raw.write_all(b"{\"apply\":\"rm -rf\"}\n").unwrap();
    let mut out = String::new();
    raw.read_to_string(&mut out).unwrap();
    assert_eq!(out.trim(), "{\"Err\":\"bad_request\"}");
    assert_eq!(ask_at("/nonexistent/socket", &Request::Cards), Err(Failure::NoService));
}

#[test]
fn a_core_without_voltage_is_told_once() {
    use std::sync::Mutex;
    static TITLES: Mutex<Vec<String>> = Mutex::new(vec![]);
    let f = Fake::new();
    f.put("sys/class/drm/card2/device/uevent", "DRIVER=msm_dpu\n");
    let d = "sys/class/devfreq/3d00000.gpu";
    for (n, v) in [("available_frequencies", "646000000 1200000000\n"), ("min_freq", "646000000"), ("max_freq", "1200000000"), ("cur_freq", "1200000000"), ("governor", "simple_ondemand")] {
        f.put(&format!("{d}/{n}"), v);
    }
    f.put(&format!("{d}/device/gpu_levels"), "384 416 432 448 \n");
    f.put(&format!("{d}/device/gpu_steps"), "1000000 416 1000000 416\n1200000 448 1200000 448\n");
    // Halved clock from here on, half a second of work at each reading.
    let work = |n: u64| f.put(&format!("{d}/device/gpu_clock_cycles"), &format!("{} {} {}\n", n * 300_000_000, n * 600_000_000, n * 500_000_000));
    work(1);
    let mut s = f.service();
    s.tell = |t, _| TITLES.lock().unwrap().push(t.into());
    s.answer(&Request::Cards, true).unwrap();
    let key = s.cards.iter().map(|c| c.info()).find(|i| i.driver.starts_with("msm")).unwrap().key.clone();
    let told = || TITLES.lock().unwrap().len();
    // At the settings of the maker nobody looks.
    (2..5).for_each(|n| { work(n); s.tick(Instant::now()); });
    assert_eq!(told(), 0);
    let low = Tuning { knobs: [("core1_level".to_string(), 432)].into(), ..Tuning::default() };
    s.answer(&apply(&key, "Mine", low.clone()), true).unwrap();
    s.answer(&Request::Keep, true).unwrap();
    for (n, want) in [(5, 0), (6, 0), (7, 1), (8, 1), (9, 1)] {
        work(n);
        s.tick(Instant::now());
        assert_eq!(told(), want, "reading {n}");
    }
    // Another tuning: told anew. The driver shows its table after every change.
    f.put(&format!("{d}/device/gpu_steps"), "1000000 416 1000000 416\n1200000 448 1200000 432\n");
    s.answer(&apply(&key, "Mine", Tuning { knobs: [("core1_level".to_string(), 416)].into(), ..low }), true).unwrap();
    s.answer(&Request::Keep, true).unwrap();
    (10..14).for_each(|n| { work(n); s.tick(Instant::now()); });
    assert_eq!(told(), 2);
}
