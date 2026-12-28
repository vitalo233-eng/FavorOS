//! NVIDIA through the driver's own library (NVML). It is opened when somebody looks at the card
//! or a tuning is in force, and let go after that ([`rest`]): while it is open a laptop's card
//! cannot be switched off. Nothing here talks to monitors over I2C.

use std::collections::BTreeMap;
use std::ffi::{c_char, c_int, c_uint, c_void, CStr, CString};
use std::path::PathBuf;
use std::sync::{Arc, Mutex};

use super::{asleep, links, Brake, Caps, Card, Env, FanCaps, Info, Knob, Leader, Live, Tuning};

/// Clock domains of `nvmlClockType_t`.
const CORE: c_uint = 0;
const MEMORY: c_uint = 2;

/// Modes of `nvmlPowerMizerMode_t`, our words for them; the first is the driver's own choice.
const MODES: [(c_uint, &str); 4] = [(2, "auto"), (0, "adaptive"), (1, "performance"), (3, "consistent")];

#[repr(C)]
struct Offsets {
    version: c_uint,
    kind: c_uint,
    pstate: c_uint,
    now: c_int,
    min: c_int,
    max: c_int,
}

#[repr(C)]
struct FanRpm {
    version: c_uint,
    fan: c_uint,
    rpm: c_uint,
}

#[repr(C)]
#[derive(Default)]
struct Mizer {
    now: c_uint,
    set: c_uint,
    supported: c_uint,
}

const fn version<T>(v: c_uint) -> c_uint {
    std::mem::size_of::<T>() as c_uint | (v << 24)
}

/// What is asked of the card. The tests bring one of their own.
trait Nv: Send {
    fn driver(&self) -> Option<String>;
    fn vbios(&self) -> Option<String>;
    fn temp(&self) -> Option<u32>;
    /// The temperature at which the card slows itself down.
    fn slowdown(&self) -> Option<u32>;
    fn load(&self) -> Option<(u32, u32)>;
    fn clock(&self, kind: c_uint) -> Option<u32>;
    fn clock_range(&self, kind: c_uint) -> Option<(u32, u32)>;
    fn memory(&self) -> Option<(u64, u64)>;
    /// Milliwatts: now; limit; factory limit; lowest and highest limit.
    fn power(&self) -> Option<u32>;
    fn limit(&self) -> Option<u32>;
    fn limit_factory(&self) -> Option<u32>;
    fn limits(&self) -> Option<(u32, u32)>;
    fn reasons(&self) -> Option<u64>;
    fn fans(&self) -> u32;
    fn fan(&self, i: u32) -> Option<u32>;
    fn fan_rpm(&self, i: u32) -> Option<u32>;
    fn fan_range(&self) -> Option<(u32, u32)>;
    /// MHz now and the limits.
    fn offset(&self, kind: c_uint) -> Option<(i32, i32, i32)>;
    /// Mode and a bit for each there is.
    fn mizer(&self) -> Option<(c_uint, c_uint)>;

    fn set_limit(&self, mw: u32) -> Result<(), String>;
    fn set_offset(&self, kind: c_uint, mhz: i32) -> Result<(), String>;
    /// `None`: free again.
    fn hold_core(&self, range: Option<(u32, u32)>) -> Result<(), String>;
    /// `None`: led by the card.
    fn set_fan(&self, i: u32, pct: Option<u32>) -> Result<(), String>;
    fn set_mizer(&self, mode: c_uint) -> Result<(), String>;
}

/// The library, opened once for the life of the program; `users` handles want it working.
struct Lib {
    handle: *mut c_void,
    on: Mutex<bool>,
}

// SAFETY: NVML may be called from any thread; the handle is never closed.
unsafe impl Send for Lib {}
// SAFETY: as above.
unsafe impl Sync for Lib {}

static LIB: Mutex<Option<Arc<Lib>>> = Mutex::new(None);

impl Lib {
    /// `None`: no driver, or a function this driver does not have.
    fn f(&self, name: &CStr) -> Option<*mut c_void> {
        // SAFETY: a valid handle and a C string.
        let p = unsafe { libc::dlsym(self.handle, name.as_ptr()) };
        (!p.is_null()).then_some(p)
    }

    fn open() -> Option<Arc<Lib>> {
        let mut lib = LIB.lock().ok()?;
        if lib.is_none() {
            // SAFETY: the driver's library has no surprises in its constructors.
            let handle = unsafe { libc::dlopen(c"libnvidia-ml.so.1".as_ptr(), libc::RTLD_NOW | libc::RTLD_LOCAL) };
            if handle.is_null() {
                return None;
            }
            *lib = Some(Arc::new(Lib { handle, on: Mutex::new(false) }));
        }
        let l = lib.clone()?;
        let mut on = l.on.lock().ok()?;
        if !*on {
            let init = l.f(c"nvmlInit_v2")?;
            // SAFETY: `nvmlReturn_t nvmlInit_v2(void)`.
            *on = unsafe { std::mem::transmute::<*mut c_void, unsafe extern "C" fn() -> c_int>(init)() } == 0;
        }
        let ok = *on;
        drop(on);
        ok.then_some(l)
    }
}

/// Lets the card go. The next question opens the library again.
pub fn rest() {
    let Some(l) = LIB.lock().ok().and_then(|l| l.clone()) else { return };
    let Ok(mut on) = l.on.lock() else { return };
    if let Some(f) = l.f(c"nvmlShutdown").filter(|_| *on) {
        // SAFETY: `nvmlReturn_t nvmlShutdown(void)`.
        unsafe { std::mem::transmute::<*mut c_void, unsafe extern "C" fn() -> c_int>(f)() };
    }
    *on = false;
}

struct Device {
    lib: Arc<Lib>,
    dev: *mut c_void,
}

// SAFETY: a handle of NVML is only a number to it.
unsafe impl Send for Device {}

/// `nvmlReturn_t name(dev, args…)`.
macro_rules! call {
    ($d:expr, $name:literal, ($($t:ty),*), ($($a:expr),*)) => {
        match $d.lib.f($name) {
            // SAFETY: the types are those of nvml.h.
            Some(f) => match unsafe { std::mem::transmute::<*mut c_void, unsafe extern "C" fn(*mut c_void $(, $t)*) -> c_int>(f)($d.dev $(, $a)*) } {
                0 => Ok(()),
                e => Err(format!("{}: {}", $name.to_string_lossy(), $d.lib.reason(e))),
            },
            None => Err(format!("{}: not in this driver", $name.to_string_lossy())),
        }
    };
}

impl Lib {
    fn reason(&self, code: c_int) -> String {
        let Some(f) = self.f(c"nvmlErrorString") else { return code.to_string() };
        // SAFETY: returns a string that lives as long as the library.
        unsafe {
            let s = std::mem::transmute::<*mut c_void, unsafe extern "C" fn(c_int) -> *const c_char>(f)(code);
            if s.is_null() { code.to_string() } else { CStr::from_ptr(s).to_string_lossy().into_owned() }
        }
    }
}

impl Device {
    fn open(slot: &str) -> Option<Self> {
        let lib = Lib::open()?;
        let slot = CString::new(slot).ok()?;
        let mut dev = std::ptr::null_mut();
        let f = lib.f(c"nvmlDeviceGetHandleByPciBusId_v2")?;
        // SAFETY: `nvmlReturn_t f(const char *, nvmlDevice_t *)`.
        let r = unsafe { std::mem::transmute::<*mut c_void, unsafe extern "C" fn(*const c_char, *mut *mut c_void) -> c_int>(f)(slot.as_ptr(), &mut dev) };
        (r == 0 && !dev.is_null()).then_some(Device { lib, dev })
    }

    fn one(&self, r: impl FnOnce(&mut c_uint) -> Result<(), String>) -> Option<u32> {
        let mut v = 0;
        r(&mut v).ok().map(|()| v)
    }
}

impl Nv for Device {
    fn driver(&self) -> Option<String> {
        let mut b = [0 as c_char; 81];
        let f = self.lib.f(c"nvmlSystemGetDriverVersion")?;
        // SAFETY: the buffer and its length; the answer ends with a zero.
        unsafe {
            let r = std::mem::transmute::<*mut c_void, unsafe extern "C" fn(*mut c_char, c_uint) -> c_int>(f)(b.as_mut_ptr(), 80);
            (r == 0).then(|| CStr::from_ptr(b.as_ptr()).to_string_lossy().into_owned())
        }
    }

    fn vbios(&self) -> Option<String> {
        let mut b = [0 as c_char; 33];
        call!(self, c"nvmlDeviceGetVbiosVersion", (*mut c_char, c_uint), (b.as_mut_ptr(), 32)).ok()?;
        // SAFETY: one zero more than was handed out.
        Some(unsafe { CStr::from_ptr(b.as_ptr()) }.to_string_lossy().into_owned())
    }

    fn temp(&self) -> Option<u32> {
        self.one(|v| call!(self, c"nvmlDeviceGetTemperature", (c_uint, *mut c_uint), (0, v)))
    }

    fn slowdown(&self) -> Option<u32> {
        self.one(|v| call!(self, c"nvmlDeviceGetTemperatureThreshold", (c_uint, *mut c_uint), (1, v)))
    }

    fn load(&self) -> Option<(u32, u32)> {
        let mut v = [0 as c_uint; 2];
        call!(self, c"nvmlDeviceGetUtilizationRates", (*mut c_uint), (v.as_mut_ptr())).ok()?;
        Some((v[0], v[1]))
    }

    fn clock(&self, kind: c_uint) -> Option<u32> {
        self.one(|v| call!(self, c"nvmlDeviceGetClockInfo", (c_uint, *mut c_uint), (kind, v)))
    }

    fn clock_range(&self, kind: c_uint) -> Option<(u32, u32)> {
        let top = self.one(|v| call!(self, c"nvmlDeviceGetMaxClockInfo", (c_uint, *mut c_uint), (kind, v)))?;
        // The lowest clock of the lowest state there is.
        let low = (0..16)
            .filter_map(|p| {
                let (mut a, mut b) = (0 as c_uint, 0 as c_uint);
                call!(self, c"nvmlDeviceGetMinMaxClockOfPState", (c_uint, c_uint, *mut c_uint, *mut c_uint), (kind, p, &mut a, &mut b)).ok()?;
                (a > 0).then_some(a)
            })
            .min()?;
        Some((low, top))
    }

    fn memory(&self) -> Option<(u64, u64)> {
        // Total, free, used.
        let mut v = [0u64; 3];
        call!(self, c"nvmlDeviceGetMemoryInfo", (*mut u64), (v.as_mut_ptr())).ok()?;
        Some((v[2], v[0]))
    }

    fn power(&self) -> Option<u32> {
        self.one(|v| call!(self, c"nvmlDeviceGetPowerUsage", (*mut c_uint), (v)))
    }

    fn limit(&self) -> Option<u32> {
        self.one(|v| call!(self, c"nvmlDeviceGetPowerManagementLimit", (*mut c_uint), (v)))
    }

    fn limit_factory(&self) -> Option<u32> {
        self.one(|v| call!(self, c"nvmlDeviceGetPowerManagementDefaultLimit", (*mut c_uint), (v)))
    }

    fn limits(&self) -> Option<(u32, u32)> {
        let (mut a, mut b) = (0 as c_uint, 0 as c_uint);
        call!(self, c"nvmlDeviceGetPowerManagementLimitConstraints", (*mut c_uint, *mut c_uint), (&mut a, &mut b)).ok()?;
        Some((a, b))
    }

    fn reasons(&self) -> Option<u64> {
        let mut v = 0u64;
        call!(self, c"nvmlDeviceGetCurrentClocksEventReasons", (*mut u64), (&mut v))
            .or_else(|_| call!(self, c"nvmlDeviceGetCurrentClocksThrottleReasons", (*mut u64), (&mut v)))
            .ok()?;
        Some(v)
    }

    fn fans(&self) -> u32 {
        self.one(|v| call!(self, c"nvmlDeviceGetNumFans", (*mut c_uint), (v))).unwrap_or(0)
    }

    fn fan(&self, i: u32) -> Option<u32> {
        self.one(|v| call!(self, c"nvmlDeviceGetFanSpeed_v2", (c_uint, *mut c_uint), (i, v)))
    }

    fn fan_rpm(&self, i: u32) -> Option<u32> {
        let mut f = FanRpm { version: version::<FanRpm>(1), fan: i, rpm: 0 };
        call!(self, c"nvmlDeviceGetFanSpeedRPM", (*mut FanRpm), (&mut f)).ok()?;
        Some(f.rpm)
    }

    fn fan_range(&self) -> Option<(u32, u32)> {
        let (mut a, mut b) = (0 as c_uint, 0 as c_uint);
        call!(self, c"nvmlDeviceGetMinMaxFanSpeed", (*mut c_uint, *mut c_uint), (&mut a, &mut b)).ok()?;
        Some((a, b))
    }

    fn offset(&self, kind: c_uint) -> Option<(i32, i32, i32)> {
        let mut o = Offsets { version: version::<Offsets>(1), kind, pstate: 0, now: 0, min: 0, max: 0 };
        call!(self, c"nvmlDeviceGetClockOffsets", (*mut Offsets), (&mut o)).ok()?;
        Some((o.now, o.min, o.max))
    }

    fn mizer(&self) -> Option<(c_uint, c_uint)> {
        let mut m = Mizer::default();
        call!(self, c"nvmlDeviceGetPowerMizerMode_v1", (*mut Mizer), (&mut m)).ok()?;
        Some((m.now, m.supported))
    }

    fn set_limit(&self, mw: u32) -> Result<(), String> {
        call!(self, c"nvmlDeviceSetPowerManagementLimit", (c_uint), (mw))
    }

    fn set_offset(&self, kind: c_uint, mhz: i32) -> Result<(), String> {
        let mut o = Offsets { version: version::<Offsets>(1), kind, pstate: 0, now: mhz, min: 0, max: 0 };
        call!(self, c"nvmlDeviceSetClockOffsets", (*mut Offsets), (&mut o))
    }

    fn hold_core(&self, range: Option<(u32, u32)>) -> Result<(), String> {
        match range {
            Some((a, b)) => call!(self, c"nvmlDeviceSetGpuLockedClocks", (c_uint, c_uint), (a, b)),
            None => call!(self, c"nvmlDeviceResetGpuLockedClocks", (), ()),
        }
    }

    fn set_fan(&self, i: u32, pct: Option<u32>) -> Result<(), String> {
        match pct {
            Some(p) => call!(self, c"nvmlDeviceSetFanSpeed_v2", (c_uint, c_uint), (i, p)),
            None => call!(self, c"nvmlDeviceSetDefaultFanSpeed_v2", (c_uint), (i)),
        }
    }

    fn set_mizer(&self, mode: c_uint) -> Result<(), String> {
        let mut m = Mizer { set: mode, ..Mizer::default() };
        call!(self, c"nvmlDeviceSetPowerMizerMode_v1", (*mut Mizer), (&mut m))
    }
}

type Open = Box<dyn Fn(&str) -> Option<Box<dyn Nv>> + Send>;

pub struct Nvidia {
    env: Arc<Env>,
    dev: PathBuf,
    info: Info,
    open: Open,
    /// The driver does not tell which clocks it was asked to hold.
    held: Option<(i32, i32)>,
    lead: Leader,
    hands: bool,
}

impl Nvidia {
    pub fn new(env: Arc<Env>, dev: PathBuf, info: Info) -> Self {
        let open = |slot: &str| Device::open(slot).map(|d| Box::new(d) as Box<dyn Nv>);
        Self::with(env, dev, info, Box::new(open))
    }

    fn with(env: Arc<Env>, dev: PathBuf, info: Info, open: Open) -> Self {
        let mut n = Nvidia { env, dev, info, open, held: None, lead: Leader::default(), hands: false };
        // The service may be a new one, and the clocks still held for the one before it.
        n.hands = n.env.is_led(&n.info.key);
        n.held = n.env.all_originals().get(&n.held_key()).and_then(|m: &BTreeMap<String, i32>| Some((*m.get("core_min")?, *m.get("core_max")?)));
        n
    }

    fn held_key(&self) -> String {
        format!("{} held", self.info.key)
    }

    /// `None` while the card sleeps, or without the library.
    fn nv(&self) -> Option<Box<dyn Nv>> {
        if asleep(&self.dev) { None } else { (self.open)(&self.info.slot) }
    }

    fn lead_fan(&mut self) -> Result<(), String> {
        let nv = self.nv().ok_or("the card does not answer")?;
        let temp = nv.temp().ok_or("no temperature")? as f32;
        let Some(pct) = self.lead.step(temp) else { return Ok(()) };
        if !self.hands {
            self.env.led(&self.info.key, true)?;
            self.hands = true;
        }
        (0..nv.fans()).try_for_each(|i| nv.set_fan(i, Some(pct as u32)))
    }

    fn alarm(nv: &dyn Nv) -> f32 {
        nv.slowdown().map_or(88.0, |t| t as f32 - 5.0).min(90.0)
    }

    fn knobs(&self, nv: &dyn Nv) -> Vec<Knob> {
        let w = |mw: u32| (mw / 1000) as i32;
        let mut out = vec![];
        if let (Some(now), Some((min, max))) = (nv.limit(), nv.limits()) {
            let factory = w(nv.limit_factory().unwrap_or(now));
            out.extend(Knob::new("power", w(now), (w(min), w(max)), false).map(|k| Knob { factory, ..k }));
        }
        if let Some((lo, hi)) = nv.clock_range(CORE).map(|(a, b)| (a as i32, b as i32)) {
            let (min, max) = self.held.unwrap_or((lo, hi));
            out.extend(Knob::new("core_min", min, (lo, hi), false).map(|k| Knob { factory: lo, ..k }));
            out.extend(Knob::new("core_max", max, (lo, hi), false).map(|k| Knob { factory: hi, ..k }));
        }
        for (name, kind) in [("core_offset", CORE), ("mem_offset", MEMORY)] {
            if let Some((now, min, max)) = nv.offset(kind) {
                out.extend(Knob::new(name, now, (min, max), true).map(|k| Knob { factory: 0, ..k }));
            }
        }
        out
    }

    fn modes(nv: &dyn Nv) -> (Vec<String>, String) {
        let Some((now, can)) = nv.mizer() else { return Default::default() };
        let v: Vec<String> = MODES.iter().filter(|(n, _)| can & (1 << n) != 0).map(|(_, w)| w.to_string()).collect();
        let now = MODES.iter().find(|(n, _)| *n == now).map(|(_, w)| w.to_string()).unwrap_or_default();
        if v.first().map(String::as_str) == Some("auto") && v.len() > 1 { (v, now) } else { Default::default() }
    }
}

impl Card for Nvidia {
    fn info(&self) -> &Info {
        &self.info
    }

    fn live(&mut self) -> Live {
        if asleep(&self.dev) {
            return Live { asleep: true, ..Live::default() };
        }
        let mut l = Live { pcie: links(&self.dev).0, ..Live::default() };
        let Some(nv) = self.nv() else { return l };
        if self.info.vbios.is_empty() {
            self.info.vbios = nv.vbios().unwrap_or_default();
            self.info.driver_version = nv.driver().unwrap_or_default();
        }
        if let Some((a, b)) = nv.load() {
            (l.load, l.mem_load) = (Some(a as f32), Some(b as f32));
        }
        if let Some((used, total)) = nv.memory() {
            (l.vram_used, l.vram_total) = (Some(used), Some(total));
        }
        l.core_mhz = nv.clock(CORE);
        l.mem_mhz = nv.clock(MEMORY);
        l.temps = nv.temp().map(|t| (String::new(), t as f32)).into_iter().collect();
        l.power_w = nv.power().map(|p| p as f32 / 1000.0);
        let fans = nv.fans();
        l.fan_pct = (0..fans).filter_map(|i| nv.fan(i)).max().map(|v| v as f32);
        l.fan_rpm = (0..fans).filter_map(|i| nv.fan_rpm(i)).max();
        let r = nv.reasons().unwrap_or(0);
        // nvmlClocksEventReason…: SwPowerCap, HwPowerBrake; SwThermal, HwThermal.
        if r & 0x84 != 0 {
            l.held_by.push(Brake::Power);
        }
        if r & 0x60 != 0 {
            l.held_by.push(Brake::Heat);
        }
        l
    }

    fn caps(&mut self) -> Caps {
        let Some(nv) = self.nv() else { return Caps::default() };
        let (modes, mode) = Self::modes(&*nv);
        let fan = (nv.fans() > 0 && nv.temp().is_some())
            .then(|| nv.fan_range())
            .flatten()
            .filter(|(a, b)| a < b)
            .map(|(a, b)| FanCaps { temp: (30, 95), speed: (a as i32, b as i32), stops: None });
        Caps { knobs: self.knobs(&*nv), modes, mode, fan, ..Caps::default() }
    }

    fn apply(&mut self, t: &Tuning) -> Result<(), String> {
        let nv = self.nv().ok_or("the card does not answer")?;
        let knobs = self.knobs(&*nv);
        self.env.keep_originals(&self.info.key, &knobs)?;
        let want = |n: &str| knobs.iter().find(|k| k.name == n).map(|k| (k, t.knobs.get(n).copied().unwrap_or(k.factory)));
        if let Some((k, v)) = want("power").filter(|(k, v)| k.now != *v) {
            // The factory limit may have a fraction of a watt.
            let mw = if v == k.factory { nv.limit_factory().unwrap_or(v as u32 * 1000) } else { v as u32 * 1000 };
            nv.set_limit(mw)?;
        }
        for (name, kind) in [("core_offset", CORE), ("mem_offset", MEMORY)] {
            if let Some((_, v)) = want(name).filter(|(k, v)| k.now != *v) {
                nv.set_offset(kind, v)?;
            }
        }
        if let (Some((lo, min)), Some((hi, max))) = (want("core_min"), want("core_max")) {
            let hold = (min, max) != (lo.factory, hi.factory);
            if hold || self.held.is_some() {
                nv.hold_core(hold.then_some((min as u32, max as u32)))?;
                self.held = hold.then_some((min, max));
                self.env.remember(&self.held_key(), self.held.map(|(a, b)| [("core_min".into(), a), ("core_max".into(), b)].into()))?;
            }
        }
        let (modes, mode) = Self::modes(&*nv);
        if let Some(m) = t.mode.as_ref().or(modes.first()).filter(|m| **m != mode) {
            if let Some((n, _)) = MODES.iter().find(|(_, w)| w == m) {
                nv.set_mizer(*n)?;
            }
        }
        if t.fan.is_none() {
            self.free_fan();
            return Ok(());
        }
        self.lead = Leader { fan: t.fan.clone(), last: None, alarm: Self::alarm(&*nv) };
        self.turn_fan().map(|_| ())
    }

    fn turn_fan(&mut self) -> Result<bool, String> {
        if self.lead.fan.is_none() {
            return Ok(false);
        }
        if asleep(&self.dev) {
            self.lead.last = None;
            return Ok(true);
        }
        let r = self.lead_fan();
        if r.is_err() {
            self.free_fan();
        }
        r?;
        Ok(true)
    }

    fn free_fan(&mut self) {
        self.lead.fan = None;
        if std::mem::take(&mut self.hands) {
            if let Some(nv) = self.nv() {
                for i in 0..nv.fans() {
                    let _ = nv.set_fan(i, None).inspect_err(|e| eprintln!("[gpu] {e}"));
                }
            }
            let _ = self.env.led(&self.info.key, false);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::gpuctl::Fan;

    /// Like the RTX 3090 Ti this was written on.
    #[derive(Default)]
    struct State {
        temp: u32,
        limit: u32,
        offsets: [i32; 3],
        mizer: c_uint,
        said: Vec<String>,
        refuses: bool,
    }

    #[derive(Clone, Default)]
    struct Pretend(Arc<Mutex<State>>);

    impl Pretend {
        fn say(&self, s: String) -> Result<(), String> {
            let mut st = self.0.lock().unwrap();
            if st.refuses {
                return Err("Not Supported".into());
            }
            st.said.push(s);
            Ok(())
        }
        fn said(&self) -> Vec<String> {
            std::mem::take(&mut self.0.lock().unwrap().said)
        }
    }

    impl Nv for Pretend {
        fn driver(&self) -> Option<String> {
            Some("620.85.02".into())
        }
        fn vbios(&self) -> Option<String> {
            None
        }
        fn temp(&self) -> Option<u32> {
            Some(self.0.lock().unwrap().temp).filter(|t| *t > 0)
        }
        fn slowdown(&self) -> Option<u32> {
            Some(95)
        }
        fn load(&self) -> Option<(u32, u32)> {
            Some((7, 3))
        }
        fn clock(&self, _: c_uint) -> Option<u32> {
            Some(1200)
        }
        fn clock_range(&self, _: c_uint) -> Option<(u32, u32)> {
            Some((210, 2130))
        }
        fn memory(&self) -> Option<(u64, u64)> {
            Some((1 << 30, 24 << 30))
        }
        fn power(&self) -> Option<u32> {
            Some(120_500)
        }
        fn limit(&self) -> Option<u32> {
            Some(self.0.lock().unwrap().limit)
        }
        fn limit_factory(&self) -> Option<u32> {
            Some(450_000)
        }
        fn limits(&self) -> Option<(u32, u32)> {
            Some((100_000, 480_000))
        }
        fn reasons(&self) -> Option<u64> {
            Some(0x24)
        }
        fn fans(&self) -> u32 {
            2
        }
        fn fan(&self, _: u32) -> Option<u32> {
            Some(30)
        }
        fn fan_rpm(&self, _: u32) -> Option<u32> {
            None
        }
        fn fan_range(&self) -> Option<(u32, u32)> {
            Some((30, 100))
        }
        fn offset(&self, kind: c_uint) -> Option<(i32, i32, i32)> {
            Some((self.0.lock().unwrap().offsets[kind as usize], -1000, 1000))
        }
        fn mizer(&self) -> Option<(c_uint, c_uint)> {
            Some((self.0.lock().unwrap().mizer, 7))
        }
        fn set_limit(&self, mw: u32) -> Result<(), String> {
            self.say(format!("limit {mw}"))?;
            self.0.lock().unwrap().limit = mw;
            Ok(())
        }
        fn set_offset(&self, kind: c_uint, mhz: i32) -> Result<(), String> {
            self.say(format!("offset {kind} {mhz}"))?;
            self.0.lock().unwrap().offsets[kind as usize] = mhz;
            Ok(())
        }
        fn hold_core(&self, range: Option<(u32, u32)>) -> Result<(), String> {
            self.say(format!("hold {range:?}"))
        }
        fn set_fan(&self, i: u32, pct: Option<u32>) -> Result<(), String> {
            self.say(format!("fan {i} {pct:?}"))
        }
        fn set_mizer(&self, mode: c_uint) -> Result<(), String> {
            self.say(format!("mizer {mode}"))?;
            self.0.lock().unwrap().mizer = mode;
            Ok(())
        }
    }

    fn card(dir: &std::path::Path, p: &Pretend) -> Nvidia {
        let env = Env { originals: dir.join("originals.json"), ..Env::default() };
        let p = p.clone();
        Nvidia::with(Arc::new(env), dir.into(), Info { key: "n".into(), ..Info::default() }, Box::new(move |_| Some(Box::new(p.clone()))))
    }

    #[test]
    fn set_and_brought_back() {
        let dir = tempfile::tempdir().unwrap();
        let p = Pretend::default();
        {
            let mut s = p.0.lock().unwrap();
            (s.temp, s.limit, s.mizer) = (50, 450_000, 2);
        }
        let mut c = card(dir.path(), &p);
        let caps = c.caps();
        assert_eq!(caps.knobs.iter().map(|k| k.name.as_str()).collect::<Vec<_>>(), ["power", "core_min", "core_max", "core_offset", "mem_offset"]);
        assert_eq!(caps.modes, ["auto", "adaptive", "performance"]);
        assert_eq!(c.live().held_by, [Brake::Power, Brake::Heat]);
        let t = Tuning {
            knobs: [("power".into(), 350), ("core_max".into(), 1800), ("core_offset".into(), 90)].into(),
            mode: Some("performance".into()),
            fan: Some(Fan::Curve(vec![(30, 30), (40, 40), (60, 60), (75, 80), (85, 100)])),
            ..Tuning::default()
        };
        assert!(t.fits(&caps) && t.is_risky(&Tuning::default(), &caps));
        c.apply(&t).unwrap();
        assert_eq!(p.said(), ["limit 350000", "offset 0 90", "hold Some((210, 1800))", "mizer 1", "fan 0 Some(50)", "fan 1 Some(50)"]);
        // The driver does not tell the held clocks: a new service still knows them, and has the fan.
        let mut c = card(dir.path(), &p);
        assert_eq!(c.caps().knob("core_max").map(|k| (k.now, k.factory)), Some((1800, 2130)));
        c.apply(&Tuning::default()).unwrap();
        assert_eq!(p.said(), ["limit 450000", "offset 0 0", "hold None", "mizer 2", "fan 0 None", "fan 1 None"]);
        // Nothing to change, nothing said.
        c.apply(&Tuning::default()).unwrap();
        assert!(p.said().is_empty());
    }

    #[test]
    fn the_fan_goes_back_when_the_temperature_is_lost() {
        let dir = tempfile::tempdir().unwrap();
        let p = Pretend::default();
        (p.0.lock().unwrap().temp, p.0.lock().unwrap().limit) = (91, 450_000);
        let mut c = card(dir.path(), &p);
        c.apply(&Tuning { fan: Some(Fan::Fixed(40)), ..Tuning::default() }).unwrap();
        assert!(p.said().ends_with(&["fan 0 Some(100)".into(), "fan 1 Some(100)".into()]), "too hot for any curve");
        p.0.lock().unwrap().temp = 0;
        assert!(c.turn_fan().is_err());
        assert_eq!(p.said(), ["fan 0 None", "fan 1 None"]);
        assert_eq!(c.turn_fan(), Ok(false));
    }
}
