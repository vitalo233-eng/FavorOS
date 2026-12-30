//! favor-sensors — rotation, light and proximity of Snapdragon phones and tablets.
//!
//!   favor-sensors           offers them on the system bus as net.hadess.SensorProxy, the name and
//!                           interface of iio-sensor-proxy, which knows only sensors of the kernel
//!   favor-sensors --mount=A,…,I   the same where the sensor lies turned to the screen: a matrix by
//!                           rows, from the axes of the sensor to those of the screen
//!   favor-sensors --watch   prints the readings
//!   favor-sensors --tell [A,…,I]   prints "light LUX" and "up EDGE" at every change, no bus needed
//!   favor-sensors --lift    prints "lifted" each time the device is picked up, also out of a sleep;
//!                           ends at once where the sensor processor does not notice that by itself
//!   favor-sensors --can-lift   says by its exit code whether it does
//!
//! The sensors hang on a processor of their own and run only while a program has claimed them.

mod proto;
mod screen;
mod ssc;

use proto::Suid;
use screen::Screen;
use ssc::Core;
use std::collections::HashSet;
use std::io::{Error, Read, Result, Write};
use std::os::fd::OwnedFd;
use std::process::ExitCode;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};
use zbus::blocking::{connection, fdo::DBusProxy, Connection};
use zbus::message::Header;

const PATH: &str = "/net/hadess/SensorProxy";
const NAME: &str = "net.hadess.SensorProxy";
/// How long the sensor processor may take to appear after the start of the system.
const APPEARS: Duration = Duration::from_secs(60);
const RATE: f32 = 10.0;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
enum Kind {
    Accelerometer,
    Light,
    Proximity,
}

const KINDS: [Kind; 3] = [Kind::Accelerometer, Kind::Light, Kind::Proximity];

impl Kind {
    fn data_type(self) -> &'static str {
        match self {
            Kind::Accelerometer => "accel",
            Kind::Light => "ambient_light",
            Kind::Proximity => "proximity",
        }
    }
}

/// How the accelerometer lies in the device: for boards whose screen is not turned as it is.
#[derive(Debug, Clone, Copy, PartialEq)]
struct Mount([f32; 9]);

impl Mount {
    const STRAIGHT: Self = Self([1.0, 0.0, 0.0, 0.0, 1.0, 0.0, 0.0, 0.0, 1.0]);

    fn parse(text: &str) -> Option<Self> {
        let all = text.split(',').map(|n| n.trim().parse().ok()).collect::<Option<Vec<f32>>>()?;
        Some(Self(all.try_into().ok()?))
    }

    fn to_screen(self, v: [f32; 3]) -> [f32; 3] {
        let m = self.0;
        [0, 3, 6].map(|r| m[r] * v[0] + m[r + 1] * v[1] + m[r + 2] * v[2])
    }
}

/// Which edge of the device is up, from an accelerometer with the axes of Android: x to the right,
/// y up along the screen in its natural position. Lying flat or held askew it stays as it was.
fn orientation(x: f32, y: f32, z: f32, before: &'static str) -> &'static str {
    let (side, long) = (x.abs(), y.abs());
    let total = (x * x + y * y + z * z).sqrt();
    // At least 35 degrees out of the plane, and clearly nearer to one edge than to a corner.
    if total < 1.0 || side.max(long) < total * 0.57 || side.max(long) < side.min(long) * 1.3 {
        return before;
    }
    match (side > long, x > 0.0, y > 0.0) {
        (true, true, _) => "right-up",
        (true, false, _) => "left-up",
        (false, _, true) => "normal",
        (false, _, false) => "bottom-up",
    }
}

/// How far the screen leans back.
fn tilt(x: f32, y: f32, z: f32) -> &'static str {
    let total = (x * x + y * y + z * z).sqrt();
    if total < 1.0 {
        return "undefined";
    }
    // The sine of the lean: 70 degrees and 20 degrees.
    match z / total {
        s if s > 0.94 => "face-up",
        s if s > 0.34 => "tilted-up",
        s if s > -0.34 => "vertical",
        s if s > -0.94 => "tilted-down",
        _ => "face-down",
    }
}

#[derive(Debug, Clone, PartialEq)]
struct Readings {
    found: HashSet<Kind>,
    orientation: &'static str,
    tilt: &'static str,
    light: f64,
    near: bool,
}

struct Shared {
    now: Readings,
    /// Bus names that asked for a sensor.
    claims: HashSet<(Kind, String)>,
}

#[derive(Clone)]
struct Service {
    shared: Arc<Mutex<Shared>>,
    wake: Arc<std::io::PipeWriter>,
}

impl Service {
    fn with<T>(&self, f: impl FnOnce(&mut Shared) -> T) -> T {
        f(&mut self.shared.lock().unwrap_or_else(|e| e.into_inner()))
    }

    fn has(&self, kind: Kind) -> bool {
        self.with(|s| s.now.found.contains(&kind))
    }

    fn claim(&self, kind: Kind, on: bool, header: &Header<'_>) {
        let Some(who) = header.sender().map(|s| s.to_string()) else {
            return;
        };
        self.with(|s| {
            if on {
                s.claims.insert((kind, who))
            } else {
                s.claims.remove(&(kind, who))
            }
        });
        let _ = (&*self.wake).write(&[0]);
    }

    /// A program is gone from the bus.
    fn left(&self, who: &str) {
        let before = self.with(|s| {
            let n = s.claims.len();
            s.claims.retain(|(_, name)| name != who);
            n != s.claims.len()
        });
        if before {
            let _ = (&*self.wake).write(&[0]);
        }
    }
}

#[zbus::interface(name = "net.hadess.SensorProxy")]
impl Service {
    fn claim_accelerometer(&self, #[zbus(header)] h: Header<'_>) {
        self.claim(Kind::Accelerometer, true, &h);
    }
    fn release_accelerometer(&self, #[zbus(header)] h: Header<'_>) {
        self.claim(Kind::Accelerometer, false, &h);
    }
    fn claim_light(&self, #[zbus(header)] h: Header<'_>) {
        self.claim(Kind::Light, true, &h);
    }
    fn release_light(&self, #[zbus(header)] h: Header<'_>) {
        self.claim(Kind::Light, false, &h);
    }
    fn claim_proximity(&self, #[zbus(header)] h: Header<'_>) {
        self.claim(Kind::Proximity, true, &h);
    }
    fn release_proximity(&self, #[zbus(header)] h: Header<'_>) {
        self.claim(Kind::Proximity, false, &h);
    }
    #[zbus(property)]
    fn has_accelerometer(&self) -> bool {
        self.has(Kind::Accelerometer)
    }
    #[zbus(property)]
    fn accelerometer_orientation(&self) -> String {
        self.with(|s| s.now.orientation.into())
    }
    #[zbus(property)]
    fn accelerometer_tilt(&self) -> String {
        self.with(|s| s.now.tilt.into())
    }
    #[zbus(property)]
    fn has_ambient_light(&self) -> bool {
        self.has(Kind::Light)
    }
    #[zbus(property)]
    fn light_level_unit(&self) -> &str {
        "lux"
    }
    #[zbus(property)]
    fn light_level(&self) -> f64 {
        self.with(|s| s.now.light)
    }
    #[zbus(property)]
    fn has_proximity(&self) -> bool {
        self.has(Kind::Proximity)
    }
    #[zbus(property)]
    fn proximity_near(&self) -> bool {
        self.with(|s| s.now.near)
    }
}

/// The compass has an interface of its own, and programs that ask for every sensor give up without
/// it. There is no heading: it needs the magnetometer and the gyroscope put together.
struct Compass;

#[zbus::interface(name = "net.hadess.SensorProxy.Compass")]
impl Compass {
    fn claim_compass(&self) {}
    fn release_compass(&self) {}
    #[zbus(property)]
    fn has_compass(&self) -> bool {
        false
    }
    #[zbus(property)]
    fn compass_heading(&self) -> f64 {
        -1.0
    }
}

/// How long a light sensor may be silent before it is asked again.
const SILENCE: Duration = Duration::from_secs(2);

fn silence_left(silent: Duration) -> Duration {
    SILENCE.saturating_sub(silent)
}

/// The sensors of this device, those that run, and what they said last.
struct Sensors {
    core: Core,
    mount: Mount,
    known: Vec<(Kind, Suid)>,
    running: HashSet<Kind>,
    /// Sensors that report changes; the others report at a rate. A light sensor may be of either
    /// sort: it refuses the wrong request, and gets the other one.
    on_change: HashSet<Kind>,
    refused: Vec<Kind>,
    asked_twice: HashSet<Kind>,
    now: Readings,
    /// The light sensor lies behind this screen and has to know how bright it is; what it was
    /// told last.
    screen: Option<Screen>,
    behind_screen: bool,
    told: Option<u32>,
    /// When the light sensor last spoke or was asked to.
    light_heard: Instant,
}

impl Sensors {
    fn open(mount: Mount) -> Result<Sensors> {
        let mut core = Core::open(APPEARS)?;
        for kind in KINDS {
            core.send(
                proto::LOOKUP,
                proto::REQ_SUID,
                &proto::suid_request(kind.data_type()),
            )?;
        }
        let now = Readings {
            found: HashSet::new(),
            orientation: "undefined",
            tilt: "undefined",
            light: 0.0,
            near: false,
        };
        Ok(Sensors {
            core,
            mount,
            known: Vec::new(),
            running: HashSet::new(),
            on_change: HashSet::from([Kind::Light, Kind::Proximity]),
            refused: Vec::new(),
            asked_twice: HashSet::new(),
            now,
            screen: Screen::find(),
            behind_screen: false,
            told: None,
            light_heard: Instant::now(),
        })
    }

    /// A light sensor behind the screen sees the screen too. It takes that light away by itself,
    /// when it knows the brightness; it forgets it when it stops.
    fn tell_brightness(&mut self) -> Result<()> {
        let light = self.known.iter().find(|k| k.0 == Kind::Light);
        let (true, true, Some(&(_, suid)), Some(screen)) =
            (self.behind_screen, self.running.contains(&Kind::Light), light, &self.screen)
        else {
            self.told = None;
            return Ok(());
        };
        let now = screen.brightness();
        if now.is_some() && now != self.told {
            self.told = now;
            let payload = proto::screen_brightness(now.unwrap_or(0));
            self.core.send(suid, proto::REQ_OEM_CONFIG, &payload)?;
        }
        Ok(())
    }

    /// Runs the sensors in `wanted` and stops the others.
    fn run_only(&mut self, wanted: &HashSet<Kind>) -> Result<()> {
        for kind in self.refused.drain(..) {
            if self.running.remove(&kind) && !self.on_change.remove(&kind) {
                self.on_change.insert(kind);
            }
        }
        for &(kind, suid) in &self.known {
            match (wanted.contains(&kind), self.running.contains(&kind)) {
                (true, false) => {
                    let (id, config) = if self.on_change.contains(&kind) {
                        (proto::REQ_ON_CHANGE, Vec::new())
                    } else {
                        (proto::REQ_STREAM, proto::stream_config(RATE))
                    };
                    self.core.send(suid, id, &config)?;
                    self.running.insert(kind);
                    if kind == Kind::Light {
                        self.light_heard = Instant::now();
                    }
                }
                (false, true) => {
                    self.core.send(suid, proto::REQ_DISABLE, &[])?;
                    self.running.remove(&kind);
                }
                _ => {}
            }
        }
        self.tell_brightness()
    }

    /// The light sensor of the Xiaomi 12 was seen to keep an old reading until it was asked again.
    /// So it is asked after every silence; when the light is only steady, it answers the same.
    /// Returns how long to wait for the next message.
    fn ask_silent_light(&mut self) -> Result<Duration> {
        let light = self.known.iter().find(|k| k.0 == Kind::Light);
        let (Some(&(_, suid)), true, true) =
            (light, self.running.contains(&Kind::Light), self.on_change.contains(&Kind::Light))
        else {
            return Ok(Duration::from_secs(3600));
        };
        let left = silence_left(self.light_heard.elapsed());
        if !left.is_zero() {
            return Ok(left);
        }
        self.core.send(suid, proto::REQ_ON_CHANGE, &[])?;
        self.light_heard = Instant::now();
        Ok(SILENCE)
    }

    /// Waits for a message, or for `wake`, and takes in what it says.
    fn step(&mut self, wake: Option<&OwnedFd>, watch: bool) -> Result<()> {
        let patience = self.ask_silent_light()?;
        if !self.core.wait(patience, wake)? {
            return Ok(());
        }
        let light_heard = &mut self.light_heard;
        let (known, refused, now) = (&mut self.known, &mut self.refused, &mut self.now);
        let asked_twice = &mut self.asked_twice;
        let behind_screen = &mut self.behind_screen;
        let mount = self.mount;
        let mut ask = None;
        self.core.receive(|from, id, payload| {
            if id == proto::EVENT_SUID {
                let (name, found) = proto::suid_event(payload);
                let kind = KINDS.into_iter().find(|k| k.data_type() == name);
                if watch {
                    println!("{name}: {} found", found.len());
                }
                if let (Some(kind), Some(&suid)) = (kind, found.first()) {
                    if now.found.insert(kind) {
                        known.push((kind, suid));
                        if kind == Kind::Light {
                            ask = Some(suid);
                        }
                    }
                }
                return;
            }
            let Some(&(kind, _)) = known.iter().find(|k| k.1 == from) else {
                return;
            };
            if (kind, id) == (Kind::Light, proto::EVENT_ATTRIBUTES) {
                *behind_screen = proto::words(payload).iter().any(|w| screen::is_behind(w));
                return;
            }
            let data = proto::readings(payload);
            if watch {
                println!("{kind:?}: message {id}, {} bytes, {data:?}", payload.len());
            }
            match (kind, id, &data[..]) {
                (Kind::Accelerometer, proto::EVENT_DATA, &[x, y, z, ..]) => {
                    let [x, y, z] = mount.to_screen([x, y, z]);
                    (now.orientation, now.tilt) =
                        (orientation(x, y, z, now.orientation), tilt(x, y, z))
                }
                (Kind::Light, proto::EVENT_DATA, &[lux, ..]) => {
                    *light_heard = Instant::now();
                    now.light = f64::from(lux)
                }
                (Kind::Proximity, proto::EVENT_PROXIMITY, _) => now.near = proto::near(payload),
                (_, proto::EVENT_ERROR, _)
                    if !refused.contains(&kind) && !asked_twice.contains(&kind) =>
                {
                    asked_twice.insert(kind);
                    refused.push(kind);
                }
                _ => {}
            }
        })?;
        match ask {
            Some(suid) => self.core.send(suid, proto::REQ_ATTRIBUTES, &[]),
            None => Ok(()),
        }
    }
}

fn watch() -> Result<()> {
    let mut sensors = Sensors::open(Mount::STRAIGHT)?;
    let all = HashSet::from(KINDS);
    loop {
        sensors.run_only(&all)?;
        sensors.step(None, true)?;
    }
}

/// For a system without a bus (the recovery).
fn tell(mount: Mount) -> Result<()> {
    let mut sensors = Sensors::open(mount)?;
    let only = HashSet::from([Kind::Light, Kind::Accelerometer]);
    let (mut light, mut up) = (f64::NAN, "undefined");
    loop {
        sensors.run_only(&only)?;
        sensors.step(None, false)?;
        let now = &sensors.now;
        // The first number is there only when the sensor has spoken.
        if now.light != light && now.found.contains(&Kind::Light) {
            light = now.light;
            writeln!(std::io::stdout(), "light {light}")?;
        }
        if now.orientation != up {
            up = now.orientation;
            writeln!(std::io::stdout(), "up {up}")?;
        }
    }
}

/// Every sensor of these types (of those used here when none are named) and what it says of itself.
fn list(mut types: Vec<String>) -> Result<()> {
    if types.is_empty() {
        types = KINDS.iter().map(|k| k.data_type().to_string()).collect();
    }
    let mut core = Core::open(APPEARS)?;
    for t in &types {
        core.send(proto::LOOKUP, proto::REQ_SUID, &proto::suid_request(t))?;
    }
    let until = Instant::now() + Duration::from_secs(3);
    while let Some(left) = until.checked_duration_since(Instant::now()) {
        let mut found = Vec::new();
        if core.wait(left, None)? {
            core.receive(|from, id, payload| match id {
                proto::EVENT_SUID => {
                    let (name, all) = proto::suid_event(payload);
                    println!("{name}: {}", all.len());
                    found.extend(all);
                }
                proto::EVENT_ATTRIBUTES => println!("{from:x?}: {}", proto::words(payload).join(", ")),
                _ => {}
            })?;
        }
        for suid in found {
            core.send(suid, proto::REQ_ATTRIBUTES, &[])?;
        }
    }
    Ok(())
}

/// What notices the hand, the best first: the one of the maker, then the one of Qualcomm.
const LIFTS: [&str; 2] = ["pickup", "tilt_to_wake"];

/// The sensor processor watches for the hand by itself; this one only hears of it.
fn lift(wait: bool) -> Result<()> {
    let mut core = Core::open(Duration::from_secs(5))?;
    for name in LIFTS {
        core.send(proto::LOOKUP, proto::REQ_SUID, &proto::suid_request(name))?;
    }
    let until = Instant::now() + Duration::from_secs(3);
    let mut answers: [Option<Option<Suid>>; LIFTS.len()] = [None; LIFTS.len()];
    while !matches!(answers[0], Some(Some(_))) && answers.contains(&None) {
        let left = until.checked_duration_since(Instant::now());
        if !left.map_or(Ok(false), |l| core.wait(l, None))? {
            break;
        }
        core.receive(|_, id, payload| {
            if id == proto::EVENT_SUID {
                let (name, found) = proto::suid_event(payload);
                if let Some(i) = LIFTS.iter().position(|l| *l == name) {
                    answers[i] = Some(found.first().copied());
                }
            }
        })?;
    }
    let Some(sensor) = answers.into_iter().flatten().flatten().next() else {
        return Err(Error::other("lifting is not noticed here"));
    };
    if !wait {
        return Ok(());
    }
    let alarm = core.alarm()?;
    loop {
        // It may tell of one lift only and has to be asked again after it.
        core.ask(sensor, proto::REQ_ON_CHANGE, &[], true)?;
        let mut lifted = false;
        while !lifted {
            alarm.wait()?;
            core.receive(|from, id, _| {
                lifted |= from == sensor && proto::EVENTS_OF_SENSOR.contains(&id)
            })?;
        }
        println!("lifted");
        std::io::stdout().flush()?;
    }
}

fn bus(e: impl std::fmt::Display) -> Error {
    Error::other(e.to_string())
}

/// Tells the bus what changed between two readings.
fn announce(conn: &Connection, before: &Readings, now: &Readings) -> zbus::Result<()> {
    let object = conn.object_server().interface::<_, Service>(PATH)?;
    let (service, to) = (object.get(), object.signal_emitter());
    zbus::block_on(async {
        if before.found != now.found {
            service.has_accelerometer_changed(to).await?;
            service.has_ambient_light_changed(to).await?;
            service.has_proximity_changed(to).await?;
        }
        if before.orientation != now.orientation {
            service.accelerometer_orientation_changed(to).await?;
        }
        if before.tilt != now.tilt {
            service.accelerometer_tilt_changed(to).await?;
        }
        if before.light != now.light {
            service.light_level_changed(to).await?;
        }
        if before.near != now.near {
            service.proximity_near_changed(to).await?;
        }
        Ok(())
    })
}

fn serve(mount: Mount) -> Result<()> {
    let mut sensors = Sensors::open(mount)?;
    // The name appears once the sensors are known: programs look only when it does.
    let until = Instant::now() + Duration::from_secs(5);
    while sensors.now.found.len() < KINDS.len() {
        let Some(left) = until.checked_duration_since(Instant::now()) else {
            break;
        };
        if sensors.core.wait(left, None)? {
            sensors.step(None, false)?;
        }
    }
    let (mut reader, writer) = std::io::pipe()?;
    let shared = Shared {
        now: sensors.now.clone(),
        claims: HashSet::new(),
    };
    let service = Service {
        shared: Arc::new(Mutex::new(shared)),
        wake: Arc::new(writer),
    };
    let conn = connection::Builder::system()
        .and_then(|b| b.serve_at(PATH, service.clone()))
        .and_then(|b| b.serve_at(format!("{PATH}/Compass"), Compass))
        .and_then(|b| b.name(NAME))
        .and_then(|b| b.build())
        .map_err(bus)?;
    let leavers = DBusProxy::new(&conn)
        .and_then(|p| p.receive_name_owner_changed())
        .map_err(bus)?;
    let s = service.clone();
    std::thread::spawn(move || {
        for change in leavers {
            if let Ok(a) = change.args() {
                if a.new_owner().is_none() {
                    s.left(a.name());
                }
            }
        }
    });
    if let Some(screen) = Screen::find() {
        let s = service.clone();
        std::thread::spawn(move || {
            screen.each_change(|| {
                if s.with(|s| s.claims.iter().any(|c| c.0 == Kind::Light)) {
                    let _ = (&*s.wake).write(&[0]);
                }
            })
        });
    }
    let wake = OwnedFd::from(reader.try_clone()?);
    // SAFETY: a descriptor of our own.
    unsafe {
        libc::fcntl(
            std::os::fd::AsRawFd::as_raw_fd(&wake),
            libc::F_SETFL,
            libc::O_NONBLOCK,
        )
    };
    loop {
        while matches!(reader.read(&mut [0; 64]), Ok(1..)) {}
        let wanted = service.with(|s| s.claims.iter().map(|c| c.0).collect());
        sensors.run_only(&wanted)?;
        sensors.step(Some(&wake), false)?;
        let before = service.with(|s| std::mem::replace(&mut s.now, sensors.now.clone()));
        if before != sensors.now {
            announce(&conn, &before, &sensors.now).map_err(bus)?;
        }
    }
}

fn main() -> ExitCode {
    let done = match std::env::args().nth(1).as_deref() {
        None => serve(Mount::STRAIGHT),
        Some(a) if a.starts_with("--mount=") => match Mount::parse(&a["--mount=".len()..]) {
            Some(mount) => serve(mount),
            None => Err(Error::other("--mount= takes nine numbers")),
        },
        Some("--watch") => watch(),
        Some("--tell") => match std::env::args().nth(2).map_or(Some(Mount::STRAIGHT), |m| Mount::parse(&m)) {
            Some(mount) => tell(mount),
            None => Err(Error::other("--tell takes nine numbers")),
        },
        Some("--lift") => lift(true),
        Some("--can-lift") => lift(false),
        Some("--list") => list(std::env::args().skip(2).collect()),
        Some(_) => Err(Error::other(
            "usage: favor-sensors [--mount=A,…,I | --watch | --tell [A,…,I] | --lift | --can-lift | --list [TYPE...]]",
        )),
    };
    if let Err(e) = done {
        eprintln!("favor-sensors: {e}");
        return ExitCode::FAILURE;
    }
    ExitCode::SUCCESS
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_silent_light_sensor_is_asked_again() {
        assert_eq!(silence_left(Duration::ZERO), SILENCE);
        assert_eq!(silence_left(SILENCE), Duration::ZERO);
        assert_eq!(silence_left(SILENCE * 5), Duration::ZERO);
    }

    #[test]
    fn a_turned_sensor_speaks_of_the_screen() {
        // A tablet whose picture is wide: the sensor stands upright in it.
        let m = Mount::parse("0,1,0,-1,0,0,0,0,1").unwrap();
        assert_eq!(m.to_screen([-9.8, 0.0, 0.3]), [0.0, 9.8, 0.3]);
        assert_eq!(Mount::STRAIGHT.to_screen([1.0, 2.0, 3.0]), [1.0, 2.0, 3.0]);
        assert_eq!(Mount::parse("1,2"), None);
        assert_eq!(Mount::parse("0,1,0,-1,0,0,0,0,x"), None);
    }

    #[test]
    fn the_upper_edge_is_named() {
        for (x, y, z, up) in [
            (0.0, 9.8, 0.0, "normal"),
            (0.0, -9.8, 0.5, "bottom-up"),
            (9.8, 0.3, 0.0, "right-up"),
            (-7.0, 1.0, 6.5, "left-up"),
            (0.0, 6.9, 6.9, "normal"),
        ] {
            assert_eq!(orientation(x, y, z, "undefined"), up, "{x} {y} {z}");
        }
    }

    #[test]
    fn the_lean_is_named() {
        assert_eq!(tilt(0.3, 0.1, 9.8), "face-up");
        assert_eq!(tilt(0.0, 6.9, 6.9), "tilted-up");
        assert_eq!(tilt(0.0, 9.8, 0.4), "vertical");
        assert_eq!(tilt(0.0, 0.0, -9.8), "face-down");
        assert_eq!(tilt(0.0, 0.0, 0.0), "undefined");
    }

    #[test]
    fn flat_or_askew_keeps_the_last_one() {
        assert_eq!(orientation(0.4, 0.8, 9.7, "left-up"), "left-up");
        assert_eq!(orientation(6.5, 7.0, 1.0, "normal"), "normal");
        assert_eq!(orientation(0.0, 0.0, 0.0, "normal"), "normal");
    }
}
