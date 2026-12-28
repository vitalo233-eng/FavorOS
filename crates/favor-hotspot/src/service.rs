//! `favor-hotspot --service`, run by favor-init as root. One thread owns the access point and
//! everything around it; the socket answers from what that thread wrote down last.

use std::io::{BufRead, BufReader, Read, Write};
use std::os::fd::{AsRawFd, IntoRawFd};
use std::os::unix::fs::PermissionsExt;
use std::os::unix::net::UnixStream;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicI32, Ordering};
use std::sync::mpsc::{channel, Receiver, RecvTimeoutError, Sender};
use std::sync::{Arc, Mutex, MutexGuard};
use std::thread::JoinHandle;
use std::time::{Duration, Instant, SystemTime};

use favor_sys::wireless::HOTSPOT_IFACE as IFACE;

use crate::card::{self, Card, Iface, Plan};
use crate::dhcp::{self, Leases};
use crate::net::{self, said, Subnet, Undo, Way};
use crate::point::{self, Point};
use crate::{dns, Answer, Band, Config, Failure, Guest, Live, Notice, Phase, Request, State, Why};

/// A Wi-Fi network that is lost for less than this is only roaming.
const ROAMING: Duration = Duration::from_secs(5);
/// So long this computer may look for its Wi-Fi network while the hotspot waits.
const JOINING: Duration = Duration::from_secs(40);
/// So many starts within this time, and it gives up.
const TRIES: usize = 4;
const TRIES_WITHIN: Duration = Duration::from_secs(120);

fn config_file(root: &Path) -> PathBuf {
    root.join("system/hotspot.toml")
}

/// Twelve letters and digits nobody confuses, in groups: `k7mq-2pwx-9hdt`. 60 bits.
fn new_password() -> std::io::Result<String> {
    const SIGNS: &[u8; 32] = b"abcdefghijkmnpqrstuvwxyz23456789";
    let mut raw = [0u8; 12];
    std::fs::File::open("/dev/urandom")?.read_exact(&mut raw)?;
    let signs: Vec<char> = raw.iter().map(|b| char::from(SIGNS[usize::from(b % 32)])).collect();
    Ok(signs.chunks(4).map(|c| c.iter().collect::<String>()).collect::<Vec<_>>().join("-"))
}

/// The name of the network of a new system: the one of the computer.
fn first_name() -> String {
    let host = std::fs::read_to_string("/proc/sys/kernel/hostname").unwrap_or_default();
    let host: String = host.trim().chars().filter(|c| !c.is_control()).take(32).collect();
    if host.is_empty() || host == "(none)" || host == "localhost" || host.len() > 32 { "FavorOS".into() } else { host }
}

fn save(root: &Path, c: &Config) -> Result<(), Failure> {
    let file = config_file(root);
    let text = toml::to_string(c).map_err(|_| Failure::NotSaved)?;
    let _ = std::fs::create_dir_all(root.join("system"));
    favor_sys::private_file::write(&file, text.as_bytes()).map_err(|e| {
        eprintln!("[favor-hotspot] settings: {e}");
        Failure::NotSaved
    })
}

/// The saved choice; what is missing or damaged is made up anew and saved.
fn load(root: &Path) -> Config {
    let text = std::fs::read_to_string(config_file(root)).unwrap_or_default();
    let mut c: Config = toml::from_str(&text).unwrap_or_default();
    if c.check().is_err() {
        if c.name.is_empty() || c.name.len() > 32 || c.name.chars().any(char::is_control) {
            c.name = first_name();
        }
        if !favor_sys::wireless::valid_passphrase(&c.password) {
            c.password = new_password().unwrap_or_default();
        }
        if c.check() == Err(Failure::BadRequest) {
            c = Config { name: c.name, password: c.password, ..Config::default() };
        }
        let _ = save(root, &c);
    }
    c
}

/// What the cards and the connections of this computer look like now.
struct Look {
    cards: Vec<Card>,
    ifaces: Vec<Iface>,
    routes: String,
}

impl Look {
    fn now() -> Self {
        let mut ifaces = card::ifaces(&said("iw", &["dev"]));
        ifaces.retain(|i| i.name != IFACE);
        let mut cards = card::cards(&said("iw", &["list"]));
        for c in &mut cards {
            let text = said("iw", &["phy", &c.phy, "channels"]);
            c.limit(&text);
        }
        Self { cards, ifaces, routes: net::main_routes() }
    }

    fn ssids(&self) -> Vec<(String, String)> {
        self.ifaces.iter().filter(|i| i.joined()).map(|i| (i.name.clone(), i.ssid.clone())).collect()
    }

    fn plan(&self, c: &Config, heard: bool) -> Result<Plan, Why> {
        let ups = net::uplinks(&self.routes, &self.ssids(), &c.uplink);
        let client = self.ifaces.iter().find(|i| i.kind == "managed" && is_link_up(&i.name)).filter(|_| heard);
        let heard = client.map(|i| card::heard(&said("iw", &["dev", &i.name, "scan", "dump"]))).unwrap_or_default();
        card::plan(&self.cards, &self.ifaces, c.band, net::needs_wifi(&self.routes, &ups, &c.uplink), &heard)
    }

    /// The part of the state that does not depend on sharing.
    fn tell(&self, s: &mut State) {
        s.uplinks = net::uplinks(&self.routes, &self.ssids(), &s.config.uplink);
        s.bands = [Band::Ghz2, Band::Ghz5, Band::Ghz6].into_iter().filter(|b| self.cards.iter().any(|c| c.is_point() && c.bands().contains(b))).collect();
        if s.phase == Phase::Off {
            let plan = self.plan(&s.config, false);
            s.leaves_wifi = plan.as_ref().is_ok_and(|p| self.ifaces.iter().any(|i| i.joined() && Some(&i.name) == p.stops.as_ref()));
            s.cannot = plan.err();
        }
    }
}

fn is_link_up(iface: &str) -> bool {
    let flags = std::fs::read_to_string(format!("/sys/class/net/{iface}/flags")).unwrap_or_default();
    u32::from_str_radix(flags.trim().trim_start_matches("0x"), 16).is_ok_and(|f| f & 1 == 1)
}

/// Wi-Fi is switched off, by a key or in the firmware (`hard`), or by a program.
fn radio_off() -> Option<&'static str> {
    let switches = std::fs::read_dir("/sys/class/rfkill").ok()?.flatten().filter_map(|e| {
        let read = |f: &str| std::fs::read_to_string(e.path().join(f)).unwrap_or_default().trim().to_string();
        (read("type") == "wlan").then(|| (read("name"), read("hard") == "1", read("soft") == "1"))
    });
    blocked(&switches.collect::<Vec<_>>())
}

/// One card that is on is enough. The switches of the cards themselves (`phy0`) count: those of a
/// laptop's firmware often say nothing true.
fn blocked(switches: &[(String, bool, bool)]) -> Option<&'static str> {
    let cards = switches.iter().any(|s| s.0.starts_with("phy"));
    let all: Vec<_> = switches.iter().filter(|s| !cards || s.0.starts_with("phy")).collect();
    if all.is_empty() || all.iter().any(|s| !s.1 && !s.2) {
        None
    } else {
        Some(if all.iter().all(|s| s.1) { "hard" } else { "soft" })
    }
}

enum Job {
    On,
    Off,
    /// The settings were changed; `true`: the access point has to start anew.
    Changed(bool),
    /// The service is told to stop.
    Quit,
}

struct Shared {
    root: PathBuf,
    state: Mutex<State>,
    /// When the state was asked for and looked at last.
    asked: Mutex<(Option<Instant>, Option<Instant>)>,
    jobs: Mutex<Sender<Job>>,
}

fn locked<T>(m: &Mutex<T>) -> MutexGuard<'_, T> {
    m.lock().unwrap_or_else(|e| e.into_inner())
}

impl Shared {
    fn send(&self, j: Job) {
        let _ = locked(&self.jobs).send(j);
    }

    /// The connections may change while the hotspot is off, and nobody watches them then.
    fn refresh(&self) {
        locked(&self.asked).0 = Some(Instant::now());
        self.look(Duration::from_secs(3));
    }

    fn look(&self, not_older: Duration) {
        let mut asked = locked(&self.asked);
        let now = Instant::now();
        if asked.1.is_none_or(|t| now.duration_since(t) > not_older) {
            asked.1 = Some(now);
            let look = Look::now();
            look.tell(&mut locked(&self.state));
        }
    }

    fn watched(&self) -> bool {
        locked(&self.asked).0.is_some_and(|t| t.elapsed() < Duration::from_secs(10))
    }

    fn answer(&self, req: Request) -> Answer {
        match req {
            Request::State => self.refresh(),
            Request::Glance => self.look(Duration::from_secs(60)),
            Request::On => {
                self.refresh();
                let mut s = locked(&self.state);
                if s.phase == Phase::Off {
                    s.phase = Phase::Starting;
                    s.live = Live::default();
                    self.send(Job::On);
                }
            }
            Request::Off => self.send(Job::Off),
            Request::Save(c) => {
                c.check()?;
                self.change(c)?;
            }
            Request::NewPassword => {
                let password = new_password().map_err(|_| Failure::NotSaved)?;
                let c = Config { password, ..locked(&self.state).config.clone() };
                self.change(c)?;
            }
        }
        Ok(locked(&self.state).clone())
    }

    fn change(&self, c: Config) -> Result<(), Failure> {
        let mut s = locked(&self.state);
        if s.config == c {
            return Ok(());
        }
        save(&self.root, &c)?;
        let anew = (&s.config.name, &s.config.password, s.config.band) != (&c.name, &c.password, c.band);
        s.config = c;
        drop(s);
        locked(&self.asked).1 = None;
        self.refresh();
        self.send(Job::Changed(anew));
        Ok(())
    }
}

/// What belongs to one start of the access point.
struct Raised {
    point: Point,
    stop: Arc<AtomicBool>,
    threads: Vec<JoinHandle<()>>,
}

impl Drop for Raised {
    fn drop(&mut self) {
        self.stop.store(true, Ordering::Relaxed);
        for t in self.threads.drain(..) {
            let _ = t.join();
        }
    }
}

/// From switching on to switching off.
struct Session {
    net: Subnet,
    leases: Arc<Mutex<Leases>>,
    /// Guests have a way out.
    open: Arc<AtomicBool>,
    way: Way,
    /// What the loaded rules let guests out through.
    out: Option<String>,
    undo: Undo,
    raised: Option<Raised>,
    /// Waiting for the Wi-Fi network since then; `true`: that is where the internet came from.
    waits: Option<(Instant, bool)>,
    joined_ticks: u32,
    /// The Wi-Fi network is not there since then.
    lost: Option<Instant>,
    /// Client interfaces that were switched on.
    clients_up: Vec<String>,
    tries: Vec<Instant>,
    last_guest: Instant,
}

impl Session {
    /// Loads the rules for the way out there is now: in one step, connections stay.
    fn guard(&mut self, routes: &str, cfg: &Config) -> Result<(), String> {
        let out = net::way_out(routes, &cfg.uplink);
        net::load_rules(&net::ruleset(self.net, out.as_deref(), cfg.open_to_guests))?;
        self.out = out;
        Ok(())
    }

    /// The way of the guests goes where the internet is now.
    fn follow_way(&mut self, routes: &str, cfg: &Config) -> Result<(), String> {
        if net::way_out(routes, &cfg.uplink) != self.out {
            self.guard(routes, cfg)?;
            println!("[favor-hotspot] guests go out over {}", self.out.as_deref().unwrap_or("nothing"));
        }
        self.way.follow(routes, &cfg.uplink, &mut self.undo)
    }
}

struct Worker {
    shared: Arc<Shared>,
    on: Option<Session>,
}

impl Worker {
    fn config(&self) -> Config {
        locked(&self.shared.state).config.clone()
    }

    fn phase(&self, p: Phase) {
        locked(&self.shared.state).phase = p;
    }

    fn begin(&mut self, wait: bool) {
        if self.on.is_some() {
            return;
        }
        let net = net::free_subnet(&net::all_routes(), &[]);
        self.on = Some(Session {
            net,
            leases: Arc::new(Mutex::new(Leases::new(net))),
            open: Arc::default(),
            way: Way::default(),
            out: None,
            undo: Undo::default(),
            raised: None,
            waits: wait.then(|| (Instant::now(), false)),
            joined_ticks: 0,
            lost: None,
            clients_up: Vec::new(),
            tries: Vec::new(),
            last_guest: Instant::now(),
        });
        if wait {
            self.phase(Phase::Waiting);
        } else {
            self.raise();
        }
    }

    /// Starts the access point, or gives up with a notice.
    fn raise(&mut self) {
        let cfg = self.config();
        let Some(on) = self.on.as_mut() else { return };
        locked(&self.shared.state).phase = Phase::Starting;
        on.waits = None;
        on.tries.retain(|t| t.elapsed() < TRIES_WITHIN);
        on.tries.push(Instant::now());
        if on.tries.len() > TRIES {
            return self.end(Some(Why::Failed));
        }
        match raise(on, &cfg) {
            Ok(live) => {
                on.lost = None;
                on.joined_ticks = 0;
                let mut s = locked(&self.shared.state);
                s.live = live;
                s.phase = Phase::On;
                s.cannot = None;
                drop(s);
                self.follow();
            }
            Err(why) => self.end(Some(why)),
        }
    }

    /// Takes the access point down and lets this computer join its Wi-Fi network first.
    fn wait(&mut self, internet: bool) {
        if let Some(on) = self.on.as_mut() {
            on.raised = None;
            net::clean(&mut on.way);
            on.joined_ticks = 0;
            on.lost = None;
            on.waits = Some((Instant::now(), internet));
            on.open.store(false, Ordering::Relaxed);
            let mut s = locked(&self.shared.state);
            s.live = Live { left_wifi: s.live.left_wifi, ..Live::default() };
            s.phase = Phase::Waiting;
        }
    }

    /// Puts everything back as it was.
    fn end(&mut self, why: Option<Why>) {
        if let Some(mut on) = self.on.take() {
            on.raised = None;
            net::clean(&mut on.way);
            put_back(on.undo);
        }
        let mut s = locked(&self.shared.state);
        s.phase = Phase::Off;
        s.live = Live::default();
        if let Some(why) = why {
            let clock = SystemTime::now().duration_since(SystemTime::UNIX_EPOCH).map_or(0, |d| d.as_secs());
            let number = clock.max(s.notice.map_or(0, |n| n.number + 1));
            s.notice = Some(Notice { number, why, minutes: s.config.idle_minutes });
            println!("[favor-hotspot] off: {why:?}");
        }
        drop(s);
        locked(&self.shared.asked).1 = None;
    }

    /// Looks after a hotspot that is on.
    fn follow(&mut self) {
        let cfg = self.config();
        let Some(on) = self.on.as_mut() else { return };
        if radio_off().is_some() {
            return self.end(Some(Why::RadioOff));
        }
        let ifaces = card::ifaces(&said("iw", &["dev"]));
        let clients: Vec<&Iface> = ifaces.iter().filter(|i| i.kind == "managed" && i.name != IFACE).collect();
        let joined = clients.iter().any(|i| i.joined());
        if let Some((since, internet)) = on.waits {
            on.joined_ticks = if joined { on.joined_ticks + 1 } else { 0 };
            if on.joined_ticks >= 3 {
                return self.raise();
            }
            if since.elapsed() > JOINING {
                if internet && net::default_dev(&net::main_routes()).is_none() {
                    return self.end(Some(Why::WifiLost));
                }
                return self.raise();
            }
            return;
        }
        let up: Vec<String> = clients.iter().filter(|i| is_link_up(&i.name)).map(|i| i.name.clone()).collect();
        let came = up.iter().any(|i| !on.clients_up.contains(i));
        on.clients_up = up;
        let Some(raised) = on.raised.as_mut() else { return };
        let plan = raised.point.plan.clone();
        let alive = raised.point.runs() && ifaces.iter().any(|i| i.name == IFACE && i.freq > 0);
        if let Some(c) = &plan.stops {
            if point::supplicant_of(c).is_some() {
                on.undo.client = None;
                return self.end(Some(Why::WifiWanted));
            }
        }
        let routes = net::main_routes();
        if let Err(e) = on.follow_way(&routes, &cfg) {
            eprintln!("[favor-hotspot] {e}");
        }
        if let Some(name) = &plan.follows {
            match clients.iter().find(|i| i.name == *name && i.joined()) {
                Some(i) if i.freq != plan.freq => return self.wait(true),
                Some(_) => on.lost = None,
                None => {
                    if on.lost.get_or_insert_with(Instant::now).elapsed() > ROAMING || !alive {
                        return self.wait(true);
                    }
                    return;
                }
            }
        } else if came && !joined && !plan.group_owner && plan.stops.is_none() {
            // Wi-Fi was switched on after the hotspot, which may hold the only channel.
            return self.wait(false);
        }
        if !alive {
            println!("[favor-hotspot] the access point stopped, starting it again");
            on.raised = None;
            net::clean(&mut on.way);
            return self.raise();
        }
        let ssids: Vec<_> = clients.iter().filter(|i| i.joined()).map(|i| (i.name.clone(), i.ssid.clone())).collect();
        let uplinks = net::uplinks(&routes, &ssids, &cfg.uplink);
        let id = net::way_out(&routes, &cfg.uplink).unwrap_or_default();
        let uplink = uplinks.iter().find(|u| u.id == id && u.up).cloned();
        on.open.store(uplink.is_some(), Ordering::Relaxed);
        let guests: Vec<Guest> = {
            let leases = locked(&on.leases);
            point::stations(&said("iw", &["dev", IFACE, "station", "dump"]))
                .into_iter()
                .map(|s| {
                    let (address, name) = leases.who(&s.mac).map(|(a, n)| (a.to_string(), n.to_string())).unwrap_or_default();
                    let mac = s.mac.map(|b| format!("{b:02x}")).join(":");
                    Guest { mac, name, address, down: s.down, up: s.up }
                })
                .collect()
        };
        if !guests.is_empty() {
            on.last_guest = Instant::now();
        }
        let idle = cfg.idle_minutes > 0 && on.last_guest.elapsed() > Duration::from_secs(u64::from(cfg.idle_minutes) * 60);
        let mut s = locked(&self.shared.state);
        s.live.uplink = uplink;
        s.live.guests = guests;
        s.uplinks = uplinks;
        drop(s);
        if idle {
            self.end(Some(Why::Idle));
        }
    }

    fn do_job(&mut self, j: Job) {
        match j {
            Job::On => self.begin(false),
            Job::Quit => {}
            Job::Off => {
                if self.on.is_some() {
                    self.end(None);
                } else {
                    self.phase(Phase::Off);
                }
            }
            Job::Changed(anew) => {
                let Some(on) = self.on.as_mut().filter(|o| o.raised.is_some()) else { return };
                on.tries.clear();
                on.last_guest = Instant::now();
                // Another uplink may need another plan: Wi-Fi had to go for it, or need not.
                let cfg = locked(&self.shared.state).config.clone();
                if anew {
                    on.raised = None;
                    net::clean(&mut on.way);
                    if let Some(c) = on.undo.client.take() {
                        point::start_client(&c, on.undo.network.take().as_deref());
                        return self.wait(false);
                    }
                    self.raise();
                } else {
                    if let Err(e) = on.guard(&net::main_routes(), &cfg) {
                        eprintln!("[favor-hotspot] {e}");
                        return self.end(Some(Why::Failed));
                    }
                    self.follow();
                }
            }
        }
    }

    fn work(mut self, jobs: Receiver<Job>) {
        loop {
            let wait = match &self.on {
                None => Duration::from_secs(3600),
                Some(o) if o.waits.is_some() || self.shared.watched() => Duration::from_secs(1),
                Some(_) => Duration::from_secs(4),
            };
            match jobs.recv_timeout(wait) {
                Ok(Job::Quit) | Err(RecvTimeoutError::Disconnected) => return self.end(None),
                Ok(j) => self.do_job(j),
                Err(RecvTimeoutError::Timeout) => self.follow(),
            }
        }
    }
}

fn put_back(mut undo: Undo) {
    undo.stop_forwarding();
    if let Some(c) = undo.client.take() {
        point::start_client(&c, undo.network.as_deref());
    }
    Undo::forget();
}

/// The access point with its address, rules, DHCP and names.
fn raise(on: &mut Session, cfg: &Config) -> Result<Live, Why> {
    match radio_off() {
        Some("hard") => return Err(Why::RadioOff),
        Some(_) => {
            // The person asked for it now: that is the newer wish.
            let _ = net::run("rfkill", &["unblock", "wifi"]);
            std::thread::sleep(Duration::from_millis(300));
        }
        None => {}
    }
    if net::firewall_blocks() {
        return Err(Why::Firewall);
    }
    net::clean(&mut on.way);
    let look = Look::now();
    let plan = look.plan(cfg, true)?;
    if let Some(c) = plan.stops.clone() {
        if on.undo.client.is_none() && is_link_up(&c) {
            on.undo.client = Some(c.clone());
            on.undo.network = look.ifaces.iter().find(|i| i.name == c && i.joined()).map(|i| i.ssid.clone());
            on.undo.save();
        }
        point::stop_client(&c);
    }
    let failed = |e: String| {
        eprintln!("[favor-hotspot] {e}");
        Why::Failed
    };
    // Rules first: no moment without them. The network left above took its routes with it.
    let routes = net::main_routes();
    on.guard(&routes, cfg).map_err(failed)?;
    let point = Point::start(plan, cfg).map_err(failed)?;
    let own = format!("{}/24", on.net.own());
    net::run("ip", &["addr", "add", &own, "broadcast", &on.net.host(255).to_string(), "dev", IFACE]).map_err(failed)?;
    on.undo.start_forwarding().map_err(failed)?;
    on.way.follow(&routes, &cfg.uplink, &mut on.undo).map_err(failed)?;
    let stop = Arc::new(AtomicBool::new(false));
    let mut raised = Raised { point, stop: stop.clone(), threads: Vec::new() };
    raised.threads.push(dhcp::serve(IFACE, on.leases.clone(), stop.clone()).map_err(|e| failed(format!("dhcp: {e}")))?);
    raised.threads.extend(dns::serve(on.net.own(), on.open.clone(), stop).map_err(|e| failed(format!("dns: {e}")))?);
    let plan = &raised.point.plan;
    let live = Live {
        band: card::band_of(plan.freq),
        channel: card::channel_number(plan.freq),
        other_band: plan.other_band,
        left_wifi: on.undo.client.is_some(),
        wpa3: raised.point.wpa3,
        ..Live::default()
    };
    println!("[favor-hotspot] on: {} MHz, {} MHz wide, beside Wi-Fi: {}", plan.freq, plan.width, plan.follows.is_some() || plan.group_owner);
    on.clients_up = look.ifaces.iter().filter(|i| is_link_up(&i.name)).map(|i| i.name.clone()).collect();
    on.raised = Some(raised);
    Ok(live)
}

/// Root, or Settings and the desktop of the person this session belongs to: not every program
/// they run.
fn may_ask(uid: u32, program: &Path) -> bool {
    let session = favor_config::session_account().map_or(favor_config::SESSION_UID, |a| a.1);
    uid == 0 || uid == session && ["/usr/bin/favor-settings", "/usr/bin/favor-comp"].iter().any(|p| program == Path::new(p))
}

fn peer(s: &UnixStream) -> Option<(u32, PathBuf)> {
    // SAFETY: a zeroed ucred of the size passed along.
    let c = unsafe {
        let mut c: libc::ucred = std::mem::zeroed();
        let mut n = std::mem::size_of::<libc::ucred>() as libc::socklen_t;
        let r = libc::getsockopt(s.as_raw_fd(), libc::SOL_SOCKET, libc::SO_PEERCRED, std::ptr::addr_of_mut!(c).cast(), &mut n);
        (r == 0).then_some(c)?
    };
    Some((c.uid, std::fs::read_link(format!("/proc/{}/exe", c.pid)).unwrap_or_default()))
}

fn talk(shared: &Shared, mut s: UnixStream, allowed: fn(u32, &Path) -> bool) {
    let _ = s.set_read_timeout(Some(Duration::from_millis(500)));
    let _ = s.set_write_timeout(Some(Duration::from_millis(500)));
    // Read in any case: closing with something unread would lose the answer.
    let mut line = String::new();
    let read = BufReader::new((&s).take(4096)).read_line(&mut line);
    let req = read.ok().and_then(|_| serde_json::from_str::<Request>(&line).ok());
    let answer = match req {
        _ if !peer(&s).is_some_and(|(uid, program)| allowed(uid, &program)) => Err(Failure::Denied),
        Some(req) => shared.answer(req),
        None => Err(Failure::BadRequest),
    };
    if let Ok(mut line) = serde_json::to_string(&answer) {
        line.push('\n');
        let _ = s.write_all(line.as_bytes());
    }
}

static BELL: AtomicI32 = AtomicI32::new(-1);

extern "C" fn on_signal(_: libc::c_int) {
    // SAFETY: write(2) is async-signal-safe; the socket stays open as long as the process.
    unsafe { libc::write(BELL.load(Ordering::Relaxed), [1u8].as_ptr().cast(), 1) };
}

/// Readable once the service is told to stop. The signals are not blocked: programs started from
/// here would inherit that and could not be stopped.
fn bell() -> std::io::Result<UnixStream> {
    let (hear, ring) = UnixStream::pair()?;
    BELL.store(ring.into_raw_fd(), Ordering::Relaxed);
    for s in [libc::SIGTERM, libc::SIGINT] {
        // SAFETY: the handler only writes to the socket above.
        unsafe { libc::signal(s, on_signal as *const () as libc::sighandler_t) };
    }
    Ok(hear)
}

fn shared(root: &Path) -> (Arc<Shared>, Receiver<Job>) {
    let (tx, rx) = channel();
    let state = State {
        phase: Phase::Off,
        config: load(root),
        cannot: None,
        bands: Vec::new(),
        leaves_wifi: false,
        uplinks: Vec::new(),
        live: Live::default(),
        notice: None,
    };
    (Arc::new(Shared { root: root.into(), state: Mutex::new(state), asked: Mutex::default(), jobs: Mutex::new(tx) }), rx)
}

pub fn run() -> std::io::Result<()> {
    // SAFETY: always safe.
    if unsafe { libc::geteuid() } != 0 {
        return Err(std::io::Error::new(std::io::ErrorKind::PermissionDenied, "the service runs as root"));
    }
    let mut bell = bell()?;
    let dir = crate::run_dir();
    let first_start = std::fs::create_dir(&dir).is_ok();
    std::fs::set_permissions(&dir, std::fs::Permissions::from_mode(0o755))?;
    // A service that was killed left its things behind.
    if !first_start {
        net::clean(&mut Way::default());
        if let Some(undo) = Undo::load() {
            put_back(undo);
        }
    }
    let _ = std::fs::remove_file(dir.join("point.conf"));
    let _ = std::fs::remove_file(crate::socket());
    let socket = favor_config::sock::bind_private(&crate::socket())?;
    // Anyone may ask; the service looks who it is.
    std::fs::set_permissions(crate::socket(), std::fs::Permissions::from_mode(0o666))?;
    let (shared, jobs) = shared(&favor_config::favor_root());
    let at_start = first_start && locked(&shared.state).config.at_start;
    let mut worker = Worker { shared: shared.clone(), on: None };
    let door = shared.clone();
    std::thread::spawn(move || {
        for s in socket.incoming().flatten() {
            talk(&door, s, may_ask);
        }
    });
    let door = shared.clone();
    std::thread::spawn(move || {
        let _ = bell.read_exact(&mut [0]);
        door.send(Job::Quit);
    });
    if at_start {
        // The Wi-Fi network of this computer comes first: the hotspot follows its channel.
        worker.begin(true);
    }
    worker.work(jobs);
    let _ = std::fs::remove_file(crate::socket());
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn good() -> Config {
        Config { name: "Home".into(), password: "12345678".into(), ..Config::default() }
    }

    #[test]
    fn a_new_system_has_a_name_and_a_password() {
        let d = tempfile::tempdir().unwrap();
        let c = load(d.path());
        assert_eq!(c.check(), Ok(()));
        assert!(!c.at_start, "never by itself");
        assert_eq!((c.password.len(), c.password.matches('-').count()), (14, 2));
        assert_eq!(load(d.path()), c, "kept");
        assert_ne!(new_password().unwrap(), c.password);
        let mode = std::fs::metadata(config_file(d.path())).unwrap().permissions().mode();
        assert_eq!(mode & 0o777, 0o600);
        std::fs::write(config_file(d.path()), "name = \"Kitchen\"\npassword = \"short\"\n").unwrap();
        let c = load(d.path());
        assert_eq!((c.name.as_str(), c.check()), ("Kitchen", Ok(())), "only the damaged part is new");
    }

    #[test]
    fn only_what_makes_sense_is_saved() {
        let bad = |f: fn(&mut Config)| {
            let mut c = good();
            f(&mut c);
            c.check()
        };
        assert_eq!(good().check(), Ok(()));
        assert_eq!(bad(|c| c.name = String::new()), Err(Failure::BadName));
        assert_eq!(bad(|c| c.name = "Я".repeat(17)), Err(Failure::BadName));
        assert_eq!(bad(|c| c.name = "a\nb".into()), Err(Failure::BadName));
        assert_eq!(bad(|c| c.password = "1234567".into()), Err(Failure::BadPassword));
        assert_eq!(bad(|c| c.password = "12345678\n}".into()), Err(Failure::BadPassword));
        assert_eq!(bad(|c| c.uplink = "eth0\" accept".into()), Err(Failure::BadRequest));
        assert_eq!(bad(|c| c.idle_minutes = 9999), Err(Failure::BadRequest));
    }

    #[test]
    fn a_switched_off_card_is_told_from_a_firmware_that_lies() {
        let s = |n: &str, hard, soft| (n.to_string(), hard, soft);
        assert_eq!(blocked(&[]), None);
        assert_eq!(blocked(&[s("ideapad_wlan", true, false), s("phy0", false, false)]), None);
        assert_eq!(blocked(&[s("phy0", false, true)]), Some("soft"));
        assert_eq!(blocked(&[s("phy0", true, true)]), Some("hard"));
        assert_eq!(blocked(&[s("phy0", true, false), s("phy1", false, false)]), None);
        assert_eq!(blocked(&[s("wlan-switch", true, false)]), Some("hard"));
    }

    #[test]
    fn the_password_is_not_in_what_is_printed() {
        let s = format!("{:?}", good());
        assert!(!s.contains("12345678"), "{s}");
    }

    #[test]
    fn only_people_it_knows_are_answered() {
        let d = tempfile::tempdir().unwrap();
        let (sh, jobs) = shared(d.path());
        *locked(&sh.asked) = (None, Some(Instant::now()));
        let say = |text: &str, allowed: fn(u32, &Path) -> bool| {
            let (mut a, b) = UnixStream::pair().unwrap();
            a.write_all(text.as_bytes()).unwrap();
            talk(&sh, b, allowed);
            let mut out = String::new();
            a.read_to_string(&mut out).unwrap();
            serde_json::from_str::<Answer>(&out).unwrap()
        };
        assert_eq!(say("\"state\"\n", |_, _| false), Err(Failure::Denied));
        assert_eq!(say("{\"on\":1}\n", |_, _| true), Err(Failure::BadRequest));
        let s = say("\"state\"\n", |_, _| true).unwrap();
        assert_eq!(s.phase, Phase::Off);
        let new = Config { idle_minutes: 0, ..s.config.clone() };
        let ask = serde_json::to_string(&Request::Save(new.clone())).unwrap() + "\n";
        assert_eq!(say(&ask, |_, _| true).unwrap().config, new);
        assert_eq!(load(d.path()), new);
        assert!(matches!(jobs.try_recv(), Ok(Job::Changed(false))));
        assert_ne!(say("\"new_password\"\n", |_, _| true).unwrap().config.password, new.password);
        assert!(matches!(jobs.try_recv(), Ok(Job::Changed(true))));
        assert_eq!(say("\"on\"\n", |_, _| true).unwrap().phase, Phase::Starting);
        assert!(matches!(jobs.try_recv(), Ok(Job::On)));
    }

    #[test]
    fn a_program_of_the_person_is_not_the_person() {
        let me = favor_config::session_account().map_or(favor_config::SESSION_UID, |a| a.1);
        assert!(may_ask(0, Path::new("/usr/bin/anything")));
        assert!(may_ask(me, Path::new("/usr/bin/favor-settings")));
        assert!(!may_ask(me, Path::new("/home/me/game")));
        assert!(!may_ask(me + 1, Path::new("/usr/bin/favor-settings")));
    }
}
