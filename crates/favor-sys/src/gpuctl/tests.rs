use super::*;
use std::os::unix::fs::symlink;
use std::sync::Arc;

struct Fake(tempfile::TempDir);

impl Fake {
    fn new() -> Self {
        Fake(tempfile::tempdir().unwrap())
    }

    fn put(&self, p: &str, t: &str) {
        let p = self.0.path().join(p);
        fs::create_dir_all(p.parent().unwrap()).unwrap();
        fs::write(p, t).unwrap();
    }

    fn get(&self, p: &str) -> String {
        fs::read_to_string(self.0.path().join(p)).unwrap()
    }

    fn card(&self, n: u32, driver: &str, vendor: &str, device: &str, slot: &str) -> String {
        let d = format!("sys/class/drm/card{n}/device");
        self.put(&format!("{d}/uevent"), &format!("DRIVER={driver}\nPCI_SLOT_NAME={slot}\n"));
        self.put(&format!("{d}/vendor"), &format!("{vendor}\n"));
        self.put(&format!("{d}/device"), &format!("{device}\n"));
        d
    }

    fn env(&self) -> Arc<Env> {
        let r = self.0.path();
        Arc::new(Env { sys: r.join("sys"), proc: r.join("proc"), originals: r.join("run/originals.json"), nvidia: false, written: Mutex::default() })
    }
}

fn knobs(v: &[(&str, i32)]) -> Tuning {
    Tuning { knobs: v.iter().map(|(n, v)| (n.to_string(), *v)).collect(), ..Tuning::default() }
}

fn writes(env: &Env) -> Vec<String> {
    std::mem::take(&mut *env.written.lock().unwrap()).into_iter().map(|(f, t)| format!("{f}={}", t.trim())).collect()
}

fn rx7800(f: &Fake) -> String {
    let d = f.card(1, "amdgpu", "0x1002", "0x747e", "0000:03:00.0");
    f.put(&format!("{d}/pp_od_clk_voltage"), "OD_SCLK:\n0: 500Mhz\n1: 2660Mhz\nOD_MCLK:\n0: 97Mhz\n1: 1300MHz\n\0\0OD_VDDGFX_OFFSET:\n0mV\nOD_RANGE:\nSCLK:     500Mhz       5000Mhz\nMCLK:      97Mhz       1500Mhz\nVDDGFX_OFFSET:    -450mv          0mv\n");
    f.put(&format!("{d}/gpu_od/fan_ctrl/fan_curve"), "OD_FAN_CURVE:\n0: 0C 0%\n1: 0C 0%\n2: 0C 0%\n3: 0C 0%\n4: 0C 0%\nOD_RANGE:\nFAN_CURVE(hotspot temp): 25C 100C\nFAN_CURVE(fan speed): 35% 100%\n");
    f.put(&format!("{d}/gpu_od/fan_ctrl/fan_zero_rpm_enable"), "FAN_ZERO_RPM_ENABLE:\n1\nOD_RANGE:\nZERO_RPM_ENABLE: 0 1\n");
    f.put(&format!("{d}/power_dpm_force_performance_level"), "auto\n");
    f.put(&format!("{d}/pp_power_profile_mode"), " 0 BOOTUP_DEFAULT*:\n 1 3D_FULL_SCREEN :\n 6         CUSTOM :\n");
    f.put(&format!("{d}/gpu_busy_percent"), "42\n");
    for (n, v) in [("power1_cap", "236000000"), ("power1_cap_max", "280000000"), ("power1_cap_min", "212000000"), ("power1_cap_default", "236000000"), ("power1_average", "32000000"), ("temp1_input", "24000"), ("temp1_label", "edge"), ("temp2_input", "31000"), ("temp2_label", "junction"), ("temp2_crit", "110000"), ("fan1_input", "868"), ("pwm1", "89"), ("pwm1_max", "255"), ("pwm1_enable", "2"), ("freq1_input", "2011000000")] {
        f.put(&format!("{d}/hwmon/hwmon4/{n}"), v);
    }
    d
}

#[test]
fn a_radeon_with_its_own_fan_curve() {
    let f = Fake::new();
    let d = rx7800(&f);
    let env = f.env();
    let mut cards = find(&env, vec![]);
    let c = &mut cards[0];
    assert_eq!(c.info().id, "1002:747e");
    let l = c.live();
    assert_eq!((l.load, l.power_w, l.core_mhz, l.fan_rpm, l.temps.len()), (Some(42.0), Some(32.0), Some(2011), Some(868), 2));
    let caps = c.caps();
    assert_eq!(caps.knobs.iter().map(|k| k.name.as_str()).collect::<Vec<_>>(), ["power", "core_min", "core_max", "mem_min", "mem_max", "voltage"]);
    assert_eq!((caps.workloads.len(), caps.locked), (2, false));
    assert_eq!(caps.fan, Some(FanCaps { temp: (25, 100), speed: (35, 100), stops: Some(true) }));

    let curve = vec![(30, 35), (50, 40), (65, 55), (80, 80), (95, 100)];
    let t = Tuning { fan: Some(Fan::Curve(curve)), workload: Some(1), ..knobs(&[("power", 250), ("voltage", -60)]) };
    assert!(t.fits(&caps) && t.is_risky(&Tuning::default(), &caps));
    c.apply(&t).unwrap();
    let w = writes(&env);
    assert_eq!(w[..9], ["power_dpm_force_performance_level=manual", "pp_od_clk_voltage=r", "pp_od_clk_voltage=c", "pp_od_clk_voltage=vo -60", "pp_od_clk_voltage=c", "power1_cap=250000000", "power_dpm_force_performance_level=manual", "pp_power_profile_mode=1", "fan_curve=0 30 35"]);
    assert!(w.contains(&"fan_curve=c".to_string()));

    // Back: the limit of the maker, the clocks led by the card.
    f.put(&format!("{d}/pp_power_profile_mode"), " 0 BOOTUP_DEFAULT :\n 1 3D_FULL_SCREEN*:\n");
    c.apply(&Tuning::default()).unwrap();
    let w = writes(&env);
    assert!(w.contains(&"power1_cap=236000000".into()) && w.contains(&"fan_curve=r".into()) && w.contains(&"pp_power_profile_mode=0".into()));
    assert_eq!(f.get(&format!("{d}/power_dpm_force_performance_level")).trim(), "auto");
    assert!(env.touched(&cards[0].info().key));
}

#[test]
fn an_old_radeon_whose_fan_we_lead() {
    let f = Fake::new();
    let d = f.card(0, "amdgpu", "0x1002", "0x67df", "0000:03:00.0");
    let mon = format!("{d}/hwmon/hwmon4");
    for (n, v) in [("temp1_input", "44000"), ("temp1_label", "edge"), ("temp1_crit", "94000"), ("pwm1", "35"), ("pwm1_max", "255"), ("pwm1_enable", "2")] {
        f.put(&format!("{mon}/{n}"), v);
    }
    let env = f.env();
    let mut c = find(&env, vec![]).remove(0);
    let curve = Fan::Curve(vec![(40, 20), (50, 40), (60, 60), (70, 80), (80, 100)]);
    c.apply(&Tuning { fan: Some(curve), ..Tuning::default() }).unwrap();
    assert_eq!((f.get(&format!("{mon}/pwm1_enable")).trim(), f.get(&format!("{mon}/pwm1")).trim()), ("1", "71"));
    // A little cooler: no change. Much cooler: slower. Too hot: at once at full speed.
    let mut at = |t: &str| {
        f.put(&format!("{mon}/temp1_input"), t);
        assert!(c.turn_fan().unwrap());
        f.get(&format!("{mon}/pwm1")).trim().to_string()
    };
    assert_eq!((at("42000"), at("40000"), at("84000")), ("71".into(), "51".into(), "255".into()));
    // The service dies here; the next one gives the fan back.
    drop(c);
    let mut c = find(&env, vec![]).remove(0);
    c.free_fan();
    assert_eq!(f.get(&format!("{mon}/pwm1_enable")).trim(), "2");
    // No temperature any more: the card leads again.
    f.put(&format!("{mon}/temp1_input"), "50000");
    c.apply(&Tuning { fan: Some(Fan::Fixed(50)), ..Tuning::default() }).unwrap();
    assert_eq!(f.get(&format!("{mon}/pwm1")).trim(), "127");
    fs::remove_file(f.0.path().join(&mon).join("temp1_input")).unwrap();
    assert!(c.turn_fan().is_err());
    assert_eq!(f.get(&format!("{mon}/pwm1_enable")).trim(), "2");
    assert!(!c.turn_fan().unwrap());
}

#[test]
fn a_radeon_locked_by_its_driver() {
    let f = Fake::new();
    let d = rx7800(&f);
    f.put(&format!("{d}/pp_od_clk_voltage"), "\n");
    f.put("proc/cmdline", "quiet\n");
    let env = f.env();
    let mut c = find(&env, vec![]).remove(0);
    assert!(c.caps().locked && c.caps().knob("power").is_some());
    f.put("proc/cmdline", "quiet amdgpu.ppfeaturemask=0xffffffff\n");
    assert!(!c.caps().locked);
}

#[test]
fn intel_integrated_and_separate() {
    let f = Fake::new();
    f.card(0, "i915", "0x8086", "0xa780", "0000:00:02.0");
    for (n, v) in [("min", "300"), ("max", "1650"), ("act", "900"), ("RPn", "300"), ("RP0", "1650")] {
        f.put(&format!("sys/class/drm/card0/gt_{n}_freq_mhz"), v);
    }
    let d = f.card(1, "xe", "0x8086", "0xe20b", "0000:03:00.0");
    for (n, v) in [("min", "400"), ("max", "2850"), ("act", "0"), ("rpn", "400"), ("rp0", "2850")] {
        f.put(&format!("{d}/tile0/gt0/freq0/{n}_freq"), v);
    }
    f.put(&format!("{d}/tile0/gt0/freq0/power_profile"), "[base]    power_saving\n");
    f.put(&format!("{d}/tile0/gt0/freq0/throttle/reason_pl1"), "1\n");
    f.put(&format!("{d}/hwmon/hwmon2/power1_max"), "190000000\n");
    let env = f.env();
    let mut cards = find(&env, vec![]);
    let caps = cards[0].caps();
    assert_eq!(caps.knobs.len(), 2);
    assert_eq!(cards[0].live().core_mhz, Some(900));
    let t = knobs(&[("core_min", 500), ("core_max", 1200)]);
    assert!(t.fits(&caps) && !t.is_risky(&Tuning::default(), &caps));
    assert!(!knobs(&[("core_max", 1700)]).fits(&caps) && !knobs(&[("core_min", 900), ("core_max", 800)]).fits(&caps));
    cards[0].apply(&t).unwrap();
    assert_eq!(writes(&env), ["gt_min_freq_mhz=300", "gt_max_freq_mhz=1200", "gt_min_freq_mhz=500"]);
    // The first values are still known, also to a new service.
    let mut cards = find(&env, vec![]);
    assert_eq!(cards[0].caps().knob("core_max").map(|k| (k.now, k.factory)), Some((1200, 1650)));
    cards[0].apply(&Tuning::default()).unwrap();
    assert_eq!(f.get("sys/class/drm/card0/gt_max_freq_mhz"), "1650");

    writes(&env);
    let caps = cards[1].caps();
    // The driver does not tell the highest power: the limit only goes down.
    assert_eq!(caps.knob("power").map(|k| (k.min, k.max)), Some((47, 190)));
    assert_eq!((caps.modes.join(","), caps.mode.as_str()), ("base,power_saving".into(), "base"));
    assert_eq!(cards[1].live().held_by, [Brake::Power]);
    cards[1].apply(&Tuning { mode: Some("power_saving".into()), ..knobs(&[("power", 150)]) }).unwrap();
    let w = writes(&env);
    assert_eq!((w[0].as_str(), w[4].as_str()), ("power1_max=150000000", "power_profile=power_saving"));
}

#[test]
fn an_adreno() {
    let f = Fake::new();
    f.put("sys/class/drm/card0/device/uevent", "DRIVER=msm_dpu\n");
    let d = "sys/class/devfreq/3d00000.gpu";
    for (n, v) in [("available_frequencies", "160000000 191000000 734000000 1200000000\n"), ("min_freq", "160000000"), ("max_freq", "1200000000"), ("cur_freq", "734000000"), ("governor", "simple_ondemand"), ("available_governors", "userspace powersave performance simple_ondemand passive")] {
        f.put(&format!("{d}/{n}"), v);
    }
    f.put("sys/class/thermal/thermal_zone3/type", "gpuss-0-thermal\n");
    f.put("sys/class/thermal/thermal_zone3/temp", "41500\n");
    f.put("sys/class/thermal/thermal_zone4/type", "cpu-0-thermal\n");
    f.put("sys/class/thermal/thermal_zone4/temp", "70000\n");
    let env = f.env();
    let mut c = find(&env, vec![]).remove(0);
    let l = c.live();
    assert_eq!((l.core_mhz, l.temps), (Some(734), vec![(String::new(), 41.5)]));
    let caps = c.caps();
    assert_eq!(caps.modes, ["simple_ondemand", "powersave", "performance"]);
    // Only the steps of the driver.
    assert!(!knobs(&[("core_max", 700)]).fits(&caps) && knobs(&[("core_max", 734)]).fits(&caps));
    assert_eq!(caps.knob("core_max").map(|k| k.nearest(700)), Some(734));
    c.apply(&Tuning { mode: Some("powersave".into()), ..knobs(&[("core_max", 734)]) }).unwrap();
    assert_eq!((f.get(&format!("{d}/max_freq")), f.get(&format!("{d}/governor"))), ("734000000".into(), "powersave".into()));
    c.apply(&Tuning::default()).unwrap();
    assert_eq!((f.get(&format!("{d}/max_freq")), f.get(&format!("{d}/governor"))), ("1200000000".into(), "simple_ondemand".into()));
}

#[test]
fn steps_of_an_adreno() {
    let f = Fake::new();
    f.put("sys/class/drm/card0/device/uevent", "DRIVER=msm_dpu\n");
    let d = "sys/class/devfreq/3d00000.gpu";
    for (n, v) in [("available_frequencies", "646000000 1200000000\n"), ("min_freq", "646000000"), ("max_freq", "1200000000"), ("cur_freq", "1200000000"), ("governor", "simple_ondemand"), ("available_governors", "simple_ondemand")] {
        f.put(&format!("{d}/{n}"), v);
    }
    f.put(&format!("{d}/device/gpu_levels"), "64 128 192 224 256 320 384 416 432 448 464 480 \n");
    let factory = "646000 224 646000 224\n726000 256 726000 256\n826000 320 826000 320\n902000 384 902000 384\n1000000 416 1000000 416\n1200000 448 1200000 448\n";
    f.put(&format!("{d}/device/gpu_steps"), factory);
    let env = f.env();
    let mut c = find(&env, vec![]).remove(0);
    let caps = c.caps();
    let k = caps.knob("core4_mhz").unwrap();
    assert_eq!((k.now, k.factory, k.max, k.risky), (1200, 1200, 1380, true));
    // Nothing goes under the steps that are not offered.
    assert_eq!(caps.knob("core0_level").map(|k| (k.min, k.factory)), Some((224, 256)));
    assert_eq!(caps.knob("core0_mhz").map(|k| k.min), Some(646));
    // No level the chip does not know, and the steps stay in order.
    assert!(!knobs(&[("core4_level", 449)]).fits(&caps) && !knobs(&[("core4_level", 384)]).fits(&caps));
    let t = knobs(&[("core4_mhz", 1150), ("core4_level", 432)]);
    assert!(t.fits(&caps) && t.is_risky(&Tuning::default(), &caps));
    c.apply(&t).unwrap();
    assert_eq!(f.get(&format!("{d}/device/gpu_steps")).trim(), "1200000 1150000 432");
    f.put(&format!("{d}/device/gpu_steps"), &factory.replace("1200000 448\n", "1150000 432\n"));
    assert_eq!(c.live().core_mhz, Some(1150));
    c.apply(&Tuning::default()).unwrap();
    assert_eq!(f.get(&format!("{d}/device/gpu_steps")).trim(), "factory");
    // Nothing to change: the GPU is not stopped.
    f.put(&format!("{d}/device/gpu_steps"), factory);
    c.apply(&Tuning::default()).unwrap();
    assert_eq!(f.get(&format!("{d}/device/gpu_steps")).trim(), factory.trim());
}

#[test]
fn an_adreno_without_enough_voltage() {
    let f = Fake::new();
    f.put("sys/class/drm/card0/device/uevent", "DRIVER=msm_dpu\n");
    let d = "sys/class/devfreq/3d00000.gpu";
    for (n, v) in [("available_frequencies", "646000000 1200000000\n"), ("min_freq", "646000000"), ("max_freq", "1200000000"), ("cur_freq", "1200000000"), ("governor", "simple_ondemand")] {
        f.put(&format!("{d}/{n}"), v);
    }
    let count = |ms: u64, mhz: u64, set: u64| f.put(&format!("{d}/device/gpu_clock_cycles"), &format!("{} {} {}\n", ms * mhz * 1000, ms * set * 1000, ms * 1_000_000));
    count(1000, 1200, 1200);
    let mut c = find(&f.env(), vec![]).remove(0);
    let mut live = || { let l = c.live(); (l.real_mhz, l.held_by) };
    assert_eq!(live(), (None, vec![]), "one reading says nothing");
    count(1100, 1200, 1200);
    assert_eq!(live(), (None, vec![]), "too little work");
    count(2000, 1200, 1200);
    assert_eq!(live(), (Some(1200), vec![]));
    // The count goes on from what it was: 1200 MHz for 2 s, then 620 for 2 s.
    f.put(&format!("{d}/device/gpu_clock_cycles"), "3640000000 4800000000 4000000000\n");
    assert_eq!(live(), (Some(620), vec![Brake::Voltage]));
    // Nothing new: the last judgement stays.
    assert_eq!(live(), (Some(620), vec![Brake::Voltage]));
}

#[test]
fn a_sleeping_card_is_not_asked() {
    let f = Fake::new();
    let d = rx7800(&f);
    f.put(&format!("{d}/power/runtime_status"), "suspended\n");
    let mut c = find(&f.env(), vec![]).remove(0);
    let l = c.live();
    assert!(l.asleep && l.load.is_none() && l.temps.is_empty());
}

#[test]
fn only_what_the_card_offers() {
    let caps = Caps {
        knobs: vec![Knob::new("voltage", 0, (-100, 0), true).unwrap()],
        modes: vec!["auto".into(), "low".into()],
        workloads: vec![(0, "A".into()), (1, "B".into())],
        fan: Some(FanCaps { temp: (30, 95), speed: (30, 100), stops: None }),
        ..Caps::default()
    };
    let fan = |p: &[(i32, i32)]| Tuning { fan: Some(Fan::Curve(p.to_vec())), ..Tuning::default() }.fits(&caps);
    assert!(fan(&[(30, 30), (45, 30), (60, 50), (75, 80), (95, 100)]));
    assert!(!fan(&[(30, 30), (45, 30), (45, 50), (75, 80), (95, 100)]), "two speeds at one temperature");
    assert!(!fan(&[(30, 50), (45, 30), (60, 50), (75, 80), (95, 100)]), "slower when hotter");
    assert!(!fan(&[(30, 10), (45, 30), (60, 50), (75, 80), (95, 100)]), "below what the driver allows");
    assert!(!fan(&[(30, 30), (95, 100)]));
    assert!(!knobs(&[("voltage", 10)]).fits(&caps) && !knobs(&[("rocket", 1)]).fits(&caps));
    assert!(!Tuning { mode: Some("low".into()), workload: Some(1), ..Tuning::default() }.fits(&caps));
    assert!(!Tuning { mode: Some("../x".into()), ..Tuning::default() }.fits(&caps));
    assert!(!Tuning { fan_stops: Some(true), ..Tuning::default() }.fits(&caps));
    let t = Tuning { mode: Some("auto".into()), workload: Some(0), ..knobs(&[("voltage", 0)]) };
    assert!(t.tidy(&caps).is_factory());
}

#[test]
fn a_curve_is_followed_between_its_points() {
    let c = Fan::Curve(vec![(40, 20), (60, 60), (80, 100)]);
    assert_eq!([30.0, 40.0, 50.0, 70.0, 99.0].map(|t| c.at(t)), [20.0, 20.0, 40.0, 80.0, 100.0]);
}

#[test]
fn links_go_through_the_bridges_of_the_card() {
    let f = Fake::new();
    let r = f.0.path().join("sys/devices/pci0000:00");
    let at = |p: &str, vendor: &str, speed: &str, width: &str| {
        for (n, v) in [("vendor", vendor), ("current_link_speed", speed), ("current_link_width", width), ("max_link_speed", "16.0 GT/s PCIe"), ("max_link_width", "16")] {
            f.put(&format!("sys/devices/pci0000:00/{p}/{n}"), v);
        }
    };
    at("0000:00:01.0", "0x1022", "8.0 GT/s PCIe", "8");
    at("0000:00:01.0/0000:01:00.0", "0x1002", "8.0 GT/s PCIe", "8");
    at("0000:00:01.0/0000:01:00.0/0000:02:00.0", "0x1002", "16.0 GT/s PCIe", "16");
    at("0000:00:01.0/0000:01:00.0/0000:02:00.0/0000:03:00.0", "0x1002", "16.0 GT/s PCIe", "16");
    let dev = f.0.path().join("dev");
    symlink(r.join("0000:00:01.0/0000:01:00.0/0000:02:00.0/0000:03:00.0"), &dev).unwrap();
    assert_eq!(links(&dev), ("PCIe 3.0 ×8".into(), "PCIe 4.0 ×16".into()));
    assert_eq!(link("Unknown", "0"), "");
}
