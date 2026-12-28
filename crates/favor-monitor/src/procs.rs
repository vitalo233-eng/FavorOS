//! Processes: incremental `/proc/<pid>` sampling (static fields cached per pid+start time),
//! CPU/disk/GPU rates, and grouping into Apps / Windows programs / Background / System.

use crate::npu::FASTRPC;
use crate::sys::Root;
use std::collections::{HashMap, HashSet};
use std::fs;

#[derive(Debug, Clone, Default, PartialEq)]
pub struct Proc {
    pub pid: u32,
    pub ppid: u32,
    /// Display name: full executable name (comm is cut to 15 chars) or the `.exe` for Wine.
    pub name: String,
    pub cmdline: String,
    pub uid: u32,
    pub user: String,
    pub state: char,
    pub threads: u32,
    pub nice: i32,
    /// Start time, seconds after boot.
    pub start: u64,
    /// Percent of the whole machine (100 = every core busy), like Windows and GNOME.
    pub cpu: f32,
    /// Memory the process costs, bytes: its own and its part of what it shares.
    pub mem: u64,
    pub rss: u64,
    /// Disk read+write, bytes/s.
    pub disk: u64,
    /// GPU engine time, % (DRM fdinfo), for processes that render.
    pub gpu: Option<f32>,
    /// Windows program run through Wine.
    pub wine: bool,
}

#[derive(Debug, Clone)]
struct Static {
    start: u64,
    comm: String,
    name: String,
    cmdline: String,
    uid: u32,
    wine: bool,
}

#[derive(Default)]
struct Prev {
    ppid: u32,
    ticks: u64,
    child_ticks: u64,
    io: u64,
}

/// What ended children had already been counted for: CPU ticks and disk bytes. The kernel adds
/// everything a child ever used to its parent when the child ends; only the part nobody has seen
/// yet (short-lived children, the last moment of the others) is the parent's news.
fn seen_of_ended(prev: &HashMap<u32, Prev>, now: &HashMap<u32, Prev>) -> HashMap<u32, (u64, u64)> {
    let mut out: HashMap<u32, (u64, u64)> = HashMap::new();
    for (pid, p) in prev.iter().filter(|(pid, _)| !now.contains_key(pid)) {
        // Up through the parents that ended too.
        let (mut up, mut steps) = (p.ppid, 0);
        while let Some(gone) = prev.get(&up).filter(|_| !now.contains_key(&up) && up != *pid && steps < 64) {
            up = gone.ppid;
            steps += 1;
        }
        let e = out.entry(up).or_default();
        e.0 += p.ticks + p.child_ticks;
        e.1 += p.io;
    }
    out
}

/// The kernel's own threads (disks, network, encryption, graphics) as one line.
pub const KERNEL: u32 = 2;

#[derive(Default)]
pub struct ProcSampler {
    root: Root,
    users: HashMap<u32, String>,
    statics: HashMap<u32, Static>,
    prev: HashMap<u32, Prev>,
    prev_at: Option<std::time::Instant>,
    /// pid → its open graphics cards and neural modules: (file descriptor, device node). Found once
    /// per process, re-checked every 10 samples.
    drm_fds: HashMap<u32, Vec<(String, String)>>,
    /// Device node → the device behind it, for drivers that do not tell it.
    nodes: HashMap<String, String>,
    /// The devices that are neural modules, not graphics cards.
    neural: HashSet<String>,
    /// pid → (memory cost by the kernel, resident − shared at that moment).
    costs: HashMap<u32, (u64, u64)>,
    /// Engine time per (client, card, engine): this sample and the one before.
    eng_now: EngineTimes,
    eng_prev: EngineTimes,
    /// (client, card) → (CPU ticks, pid) of the program the client is charged to.
    eng_owner: HashMap<(String, String), (u64, u32)>,
    eng_caps: HashMap<(String, String), u32>,
    eng_mem: HashMap<(String, u32), u64>,
    /// Card or neural module (PCI address, or the name of a part of the chip) → how the measured programs use it, from the last sample.
    pub cards: HashMap<String, CardUse>,
    tick: u64,
    clk_tck: f64,
    page: u64,
    buf: String,
}

/// `/proc/<pid>/stat` fields after the command name.
#[derive(Debug, Clone, Copy, Default, PartialEq)]
pub struct StatFields {
    pub state: char,
    pub ppid: u32,
    pub flags: u64,
    pub ticks: u64,
    /// Of its children that ended and were waited for, theirs included.
    pub child_ticks: u64,
    pub nice: i32,
    pub threads: u32,
    pub start: u64,
}

/// `/proc/<pid>/stat` → (comm, fields). The comm may contain spaces and parentheses, so the
/// split is at the last ')'.
pub fn parse_stat(s: &str) -> Option<(&str, StatFields)> {
    let open = s.find('(')?;
    let close = s.rfind(')')?;
    let comm = &s[open + 1..close];
    let mut it = s[close + 1..].split_whitespace();
    let mut f = [""; 20];
    for slot in f.iter_mut() {
        *slot = it.next()?;
    }
    Some((
        comm,
        StatFields {
            state: f[0].chars().next()?,
            ppid: f[1].parse().ok()?,
            flags: f[6].parse().ok()?,
            ticks: f[11].parse::<u64>().ok()? + f[12].parse::<u64>().ok()?,
            child_ticks: f[13].parse::<u64>().ok()? + f[14].parse::<u64>().ok()?,
            nice: f[16].parse().ok()?,
            threads: f[17].parse().ok()?,
            start: f[19].parse().ok()?,
        },
    ))
}

/// `/proc/<pid>/smaps_rollup` → bytes: private pages and a fair part of the shared ones.
pub fn parse_pss(s: &str) -> Option<u64> {
    s.lines().find_map(|l| l.strip_prefix("Pss:"))?.trim().trim_end_matches("kB").trim().parse::<u64>().ok().map(|k| k * 1024)
}

/// `/proc/<pid>/io` → read_bytes + write_bytes (storage, not page cache hits).
pub fn parse_io(s: &str) -> u64 {
    s.lines()
        .filter_map(|l| l.strip_prefix("read_bytes:").or_else(|| l.strip_prefix("write_bytes:")))
        .filter_map(|v| v.trim().parse::<u64>().ok())
        .sum()
}

/// One DRM client of a process (an open graphics device), from its fdinfo.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct DrmClient {
    pub id: String,
    /// PCI address of the card (`0000:00:02.0`); empty for a part of a phone's chip.
    pub pdev: String,
    /// Engine → busy ns (`render`, `video`, …).
    pub engines: Vec<(String, u64)>,
    /// Engine → how many of them the card has (absent = 1).
    pub capacity: Vec<(String, u32)>,
    /// Memory the client holds, bytes.
    pub mem: u64,
}

/// `123 KiB` → bytes.
fn drm_bytes(v: &str) -> u64 {
    let mut it = v.split_whitespace();
    let n: u64 = it.next().and_then(|x| x.parse().ok()).unwrap_or(0);
    match it.next().unwrap_or("") {
        "KiB" => n << 10,
        "MiB" => n << 20,
        "GiB" => n << 30,
        _ => n,
    }
}

/// The Hexagon's fdinfo: `fastrpc-busy: 123 ns`, the time the program's calls were on it.
pub fn parse_fastrpc_client(s: &str) -> Option<u64> {
    s.lines().find_map(|l| l.strip_prefix("fastrpc-busy:"))?.trim().strip_suffix("ns")?.trim().parse().ok()
}

pub fn parse_drm_client(s: &str) -> Option<DrmClient> {
    let mut c = DrmClient::default();
    let (mut total, mut resident) = (0u64, 0u64);
    for l in s.lines() {
        let Some((k, v)) = l.split_once(':') else { continue };
        let v = v.trim();
        if k == "drm-client-id" {
            c.id = v.to_string();
        } else if k == "drm-pdev" {
            c.pdev = v.to_string();
        } else if let Some(e) = k.strip_prefix("drm-engine-capacity-") {
            c.capacity.push((e.to_string(), v.parse().unwrap_or(1)));
        } else if let Some(e) = k.strip_prefix("drm-engine-") {
            if let Some(n) = v.strip_suffix("ns") {
                c.engines.push((e.to_string(), n.trim().parse().unwrap_or(0)));
            }
        } else if k.starts_with("drm-resident-") {
            resident += drm_bytes(v);
        } else if k.starts_with("drm-total-") || k == "drm-memory-vram" || k == "drm-memory-gtt" {
            total += drm_bytes(v);
        }
    }
    c.mem = if resident > 0 { resident } else { total };
    (!c.id.is_empty()).then_some(c)
}

/// `/dev/dri/renderD128` → `ae01000.display-controller`.
fn device_of(root: &Root, node: &str) -> String {
    let class = if node.starts_with("/dev/accel/") { "accel" } else { "drm" };
    let name = node.rsplit('/').next().unwrap_or(node);
    fs::read_link(root.path(&format!("sys/class/{class}/{name}/device")))
        .ok()
        .and_then(|p| p.file_name().map(|n| n.to_string_lossy().into_owned()))
        .unwrap_or_default()
}

/// How the measured programs use one graphics card.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct CardUse {
    /// Engine → busy, % of the engine.
    pub engines: Vec<(String, f32)>,
    /// (pid, busy % over the card's engines, memory in bytes), busiest first.
    pub procs: Vec<(u32, f32, u64)>,
}

/// (client, card, engine) → busy ns.
pub type EngineTimes = HashMap<(String, String, String), u64>;

/// Turns two readings of engine time into [`CardUse`] per card. `owner`: (client, card) →
/// (CPU ticks, pid) of its program; `caps`: (card, engine) → engines of that kind.
pub fn card_use(
    now: &EngineTimes,
    prev: &EngineTimes,
    owner: &HashMap<(String, String), (u64, u32)>,
    caps: &HashMap<(String, String), u32>,
    mem: &HashMap<(String, u32), u64>,
    dt: f64,
) -> HashMap<String, CardUse> {
    let mut eng: HashMap<(String, String), f64> = HashMap::new();
    let mut per_pid: HashMap<(String, u32), f64> = HashMap::new();
    for (key, ns) in now {
        let (client, card, engine) = key;
        let Some((_, pid)) = owner.get(&(client.clone(), card.clone())) else { continue };
        let busy = eng.entry((card.clone(), engine.clone())).or_insert(0.0);
        let own = per_pid.entry((card.clone(), *pid)).or_insert(0.0);
        let Some(before) = prev.get(key) else { continue };
        if dt <= 0.0 {
            continue;
        }
        let pct = ns.saturating_sub(*before) as f64 / (dt * 1e9) * 100.0;
        *busy += pct;
        *own += pct;
    }
    let mut out: HashMap<String, CardUse> = HashMap::new();
    for ((card, engine), pct) in eng {
        let cap = caps.get(&(card.clone(), engine.clone())).copied().unwrap_or(1).max(1) as f64;
        out.entry(card).or_default().engines.push((engine, (pct / cap).clamp(0.0, 100.0) as f32));
    }
    for ((_, card), (_, pid)) in owner {
        per_pid.entry((card.clone(), *pid)).or_insert(0.0);
    }
    for ((card, pid), pct) in per_pid {
        let m = mem.get(&(card.clone(), pid)).copied().unwrap_or(0);
        out.entry(card).or_default().procs.push((pid, pct.clamp(0.0, 100.0) as f32, m));
    }
    for u in out.values_mut() {
        u.engines.sort_by(|a, b| a.0.cmp(&b.0));
        u.procs.sort_by(|a, b| b.1.total_cmp(&a.1).then(b.2.cmp(&a.2)).then(a.0.cmp(&b.0)));
    }
    out
}

/// The Windows program in a Wine command line (`C:\Games\Game.exe`, `/…/setup.EXE`).
pub fn wine_exe(cmdline: &str) -> Option<String> {
    cmdline
        .split(['\0', ' '])
        .map(|t| t.trim_matches('"'))
        .find(|t| t.to_ascii_lowercase().ends_with(".exe"))
        .map(|t| t.rsplit(['\\', '/']).next().unwrap_or(t).to_string())
}

/// Readable name: the executable's file name when comm is its 15-char prefix.
pub fn display_name(comm: &str, cmdline: &str) -> String {
    let argv0 = cmdline.split('\0').next().unwrap_or("");
    let base = argv0.rsplit('/').next().unwrap_or(argv0);
    let base = base.split(' ').next().unwrap_or(base);
    // The kernel keeps 15 characters: the first ones, or the last ones of an Android program.
    if comm.len() >= 15 && (base.starts_with(comm) || base.split(':').next().is_some_and(|b| b.ends_with(comm)) || base.ends_with(comm)) {
        base.to_string()
    } else {
        comm.to_string()
    }
}

const PF_KTHREAD: u64 = 0x0020_0000;

impl ProcSampler {
    pub fn new(root: Root) -> Self {
        let tck = unsafe { libc::sysconf(libc::_SC_CLK_TCK) };
        let page = unsafe { libc::sysconf(libc::_SC_PAGESIZE) };
        let mut s = ProcSampler {
            root,
            clk_tck: if tck > 0 { tck as f64 } else { 100.0 },
            page: if page > 0 { page as u64 } else { 4096 },
            ..Default::default()
        };
        s.load_users();
        s
    }

    fn load_users(&mut self) {
        for l in self.root.read("etc/passwd").lines() {
            let f: Vec<&str> = l.split(':').collect();
            if let (Some(name), Some(uid)) = (f.first(), f.get(2).and_then(|u| u.parse().ok())) {
                self.users.entry(uid).or_insert_with(|| name.to_string());
            }
        }
    }

    pub fn clk_tck(&self) -> f64 {
        self.clk_tck
    }

    fn read_into(&mut self, rel: &str) -> bool {
        use std::io::Read;
        self.buf.clear();
        fs::File::open(self.root.path(rel)).and_then(|mut f| f.read_to_string(&mut self.buf)).is_ok()
    }

    /// Reads the engine times of a process's DRM clients. A client can be open in several
    /// processes (seatd opens the card and hands it to the compositor): it is counted once and
    /// charged to the one that works the most.
    fn read_clients(&mut self, pid: u32, ticks: u64, rescan: bool) {
        if rescan || !self.drm_fds.contains_key(&pid) {
            let dir = self.root.path(&format!("proc/{pid}/fd"));
            let fds: Vec<(String, String)> = fs::read_dir(dir)
                .into_iter()
                .flatten()
                .flatten()
                .filter_map(|e| {
                    let node = fs::read_link(e.path()).ok()?.to_str()?.to_string();
                    let known = node.starts_with("/dev/dri/") || node.starts_with("/dev/accel/") || node.starts_with("/dev/fastrpc-cdsp");
                    known.then(|| (e.file_name().to_string_lossy().into_owned(), node))
                })
                .collect();
            self.drm_fds.insert(pid, fds);
        }
        let fds = match self.drm_fds.get(&pid) {
            Some(f) if !f.is_empty() => f.clone(),
            _ => return,
        };
        let mut seen = HashSet::new();
        for (fd, node) in fds {
            let text = self.root.read(&format!("proc/{pid}/fdinfo/{fd}"));
            let c = if node.starts_with("/dev/fastrpc-") {
                let engines = parse_fastrpc_client(&text).map(|ns| ("npu".to_string(), ns)).into_iter().collect();
                Some(DrmClient { id: format!("{pid}:{fd}"), pdev: FASTRPC.into(), engines, ..Default::default() })
            } else {
                parse_drm_client(&text)
            };
            let Some(mut c) = c else { continue };
            if c.pdev.is_empty() {
                c.pdev = self.nodes.entry(node.clone()).or_insert_with(|| device_of(&self.root, &node)).clone();
            }
            if !node.starts_with("/dev/dri/") {
                self.neural.insert(c.pdev.clone());
            }
            if !seen.insert((c.id.clone(), c.pdev.clone())) {
                continue;
            }
            let owner = self.eng_owner.entry((c.id.clone(), c.pdev.clone())).or_insert((ticks, pid));
            if ticks > owner.0 {
                *owner = (ticks, pid);
            }
            for (e, ns) in &c.engines {
                self.eng_now.insert((c.id.clone(), c.pdev.clone(), e.clone()), *ns);
            }
            for (e, n) in &c.capacity {
                self.eng_caps.insert((c.pdev.clone(), e.clone()), *n);
            }
            *self.eng_mem.entry((c.pdev.clone(), pid)).or_insert(0) += c.mem;
        }
    }

    /// One pass over `/proc`. Every program's use of the graphics cards is measured, also of
    /// those in containers and in Android. A program's files are looked through once and then
    /// every 10th sample, a tenth of the programs at a time.
    pub fn sample(&mut self) -> Vec<Proc> {
        let now = std::time::Instant::now();
        let dt = self.prev_at.map(|t| now.duration_since(t).as_secs_f64()).unwrap_or(0.0);
        // All of the computer's, not only those this program may use.
        let ncpu = self.root.read("proc/stat").lines().filter(|l| l.starts_with("cpu")).count().saturating_sub(1).max(1) as f64;
        self.eng_now.clear();
        self.eng_mem.clear();
        self.eng_owner.clear();
        let mut out = Vec::with_capacity(self.statics.len().max(256));
        let mut next_prev = HashMap::with_capacity(self.prev.len().max(256));
        let (mut kernel_ticks, mut kernel_threads) = (0, 0);
        let pids: Vec<u32> = fs::read_dir(self.root.path("proc"))
            .into_iter()
            .flatten()
            .flatten()
            .filter_map(|e| e.file_name().to_str().and_then(|n| n.parse().ok()))
            .collect();
        for pid in pids {
            if !self.read_into(&format!("proc/{pid}/stat")) {
                continue;
            }
            let Some((comm, st)) = parse_stat(&self.buf).map(|(c, f)| (c.to_string(), f)) else { continue };
            if st.flags & PF_KTHREAD != 0 || pid == 2 || st.ppid == 2 {
                kernel_ticks += st.ticks;
                kernel_threads += 1;
                continue;
            }
            let known = self.statics.get(&pid).filter(|s| s.start == st.start);
            let fresh = known.is_none();
            // A process may become another program without ending (exec, Android's programs).
            if known.is_none_or(|s| s.comm != comm) || (self.tick + pid as u64).is_multiple_of(10) {
                use std::os::unix::fs::MetadataExt;
                let cmdline = self.root.read(&format!("proc/{pid}/cmdline"));
                let uid = fs::metadata(self.root.path(&format!("proc/{pid}"))).map(|m| m.uid()).unwrap_or(0);
                let exe = wine_exe(&cmdline);
                let name = exe.clone().unwrap_or_else(|| display_name(&comm, &cmdline));
                let cmdline = cmdline.replace('\0', " ").trim().to_string();
                self.statics.insert(pid, Static { start: st.start, comm, name, cmdline, uid, wine: exe.is_some() });
            }
            if fresh {
                self.prev.remove(&pid);
            }
            let (mem, rss) = if self.read_into(&format!("proc/{pid}/statm")) {
                let v: Vec<u64> = self.buf.split_whitespace().take(3).filter_map(|x| x.parse().ok()).collect();
                let res = v.get(1).copied().unwrap_or(0);
                let shared = v.get(2).copied().unwrap_or(0);
                (res.saturating_sub(shared) * self.page, res * self.page)
            } else {
                (0, 0)
            };
            // «Resident − shared» leaves out memory that is only formally shared: Android programs
            // and browsers keep almost everything there. The kernel's exact sum is not free, so it
            // is asked for in turn, and the cheap number tells the changes in between.
            if fresh || (self.tick + pid as u64).is_multiple_of(10) {
                if self.read_into(&format!("proc/{pid}/smaps_rollup")) {
                    if let Some(cost) = parse_pss(&self.buf) {
                        self.costs.insert(pid, (cost, mem));
                    }
                }
            }
            let mem = self.costs.get(&pid).map_or(mem, |(cost, then)| (cost + mem).saturating_sub(*then)).min(rss);
            let io = if self.read_into(&format!("proc/{pid}/io")) { parse_io(&self.buf) } else { 0 };
            self.read_clients(pid, st.ticks, fresh || (self.tick + pid as u64).is_multiple_of(10));
            next_prev.insert(pid, Prev { ppid: st.ppid, ticks: st.ticks, child_ticks: st.child_ticks, io });
            let s = &self.statics[&pid];
            out.push(Proc {
                pid,
                ppid: st.ppid,
                name: s.name.clone(),
                cmdline: s.cmdline.clone(),
                uid: s.uid,
                user: self.users.get(&s.uid).cloned().unwrap_or_else(|| s.uid.to_string()),
                state: st.state,
                threads: st.threads,
                nice: st.nice,
                start: st.start / self.clk_tck as u64,
                cpu: 0.0,
                mem,
                rss,
                disk: 0,
                gpu: None,
                wine: s.wine,
            });
        }
        if kernel_threads > 0 {
            next_prev.insert(KERNEL, Prev { ticks: kernel_ticks, ..Default::default() });
            out.push(Proc { pid: KERNEL, name: "kernel".into(), user: "root".into(), state: 'S', threads: kernel_threads, ..Default::default() });
        }
        if dt > 0.0 {
            let ended = seen_of_ended(&self.prev, &next_prev);
            for p in &mut out {
                let now = &next_prev[&p.pid];
                // A program that started since the last sample: all it did is news.
                let zero = Prev::default();
                let before = self.prev.get(&p.pid).unwrap_or(&zero);
                let (seen_ticks, seen_io) = ended.get(&p.pid).copied().unwrap_or_default();
                // Orphans go to init whatever they did in their life before: nobody's news.
                let children = if p.pid == 1 { 0 } else { now.child_ticks.saturating_sub(before.child_ticks).saturating_sub(seen_ticks) };
                let ticks = now.ticks.saturating_sub(before.ticks) + children;
                p.cpu = (ticks as f64 / self.clk_tck / dt / ncpu * 100.0).clamp(0.0, 100.0) as f32;
                let io = now.io.saturating_sub(before.io);
                p.disk = if p.pid == 1 && seen_io > 0 { 0 } else { (io.saturating_sub(seen_io) as f64 / dt) as u64 };
            }
        }
        // Forget processes that are gone.
        self.statics.retain(|pid, _| next_prev.contains_key(pid));
        self.drm_fds.retain(|pid, _| next_prev.contains_key(pid));
        self.costs.retain(|pid, _| next_prev.contains_key(pid));
        self.cards = card_use(&self.eng_now, &self.eng_prev, &self.eng_owner, &self.eng_caps, &self.eng_mem, dt);
        self.eng_prev = std::mem::take(&mut self.eng_now);
        let owners: HashSet<u32> = self.eng_owner.iter().filter(|((_, card), _)| !self.neural.contains(card)).map(|(_, o)| o.1).collect();
        for p in out.iter_mut().filter(|p| owners.contains(&p.pid)) {
            let sum: f32 = self.cards.iter().filter(|(card, _)| !self.neural.contains(*card)).flat_map(|(_, c)| &c.procs).filter(|c| c.0 == p.pid).map(|c| c.1).sum();
            p.gpu = Some(sum.clamp(0.0, 100.0));
        }
        self.prev = next_prev;
        self.prev_at = Some(now);
        self.tick += 1;
        out
    }
}

// ───────────────────────────── Grouping ─────────────────────────────

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub enum Group {
    Apps = 0,
    Windows = 1,
    Background = 2,
    System = 3,
}

/// A window as reported by `favor-ctl windows`.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct WindowInfo {
    pub id: u64,
    pub pid: u32,
    pub app_id: String,
    pub title: String,
    pub minimized: bool,
    pub active: bool,
}

/// A top-level line in the process list: an app with its process tree, or one process.
#[derive(Debug, Clone, PartialEq)]
pub struct Entry {
    pub group: Group,
    pub pid: u32,
    /// For apps: the window's app_id (name and icon come from its .desktop file).
    pub app_id: String,
    pub title: String,
    /// Member processes as (pid, depth); the root is first with depth 0.
    pub members: Vec<(u32, u32)>,
}

/// Daemons that make up the system and the session (shown under «System processes»).
pub const SYSTEM_NAMES: &[&str] = &[
    "init", "favor-init", "systemd", "seatd", "dbus-daemon", "dbus-broker", "dbus-broker-launch", "udevd", "systemd-udevd", "wpa_supplicant",
    "iwd", "bluetoothd", "dropbear", "sshd", "xrdp", "xrdp-sesman", "favor-comp", "Xwayland", "favor-portal", "favor-notifyd", "pipewire",
    "wireplumber", "pipewire-pulse", "xdg-desktop-portal", "xdg-desktop-portal-gtk", "xdg-document-portal", "xdg-permission-store",
    "favor-volumed", "favor-fwcore", "dhcpcd", "udhcpc", "chronyd", "ntpd", "agetty", "getty", "login", "rtkit-daemon", "polkitd",
    "upowerd", "avahi-daemon", "cupsd", "NetworkManager", "ModemManager", "flatpak-session-helper", "flatpak-system-helper",
    "at-spi-bus-launcher", "at-spi2-registryd", "wineserver", "dconf-service", "gvfsd", "gvfsd-fuse", "gvfsd-metadata", "fusermount3",
];

pub fn is_system(p: &Proc) -> bool {
    p.pid <= KERNEL || SYSTEM_NAMES.contains(&p.name.as_str())
}

/// Children map: ppid → child pids (sorted).
pub fn children(procs: &[Proc]) -> HashMap<u32, Vec<u32>> {
    let mut map: HashMap<u32, Vec<u32>> = HashMap::new();
    for p in procs {
        map.entry(p.ppid).or_default().push(p.pid);
    }
    for v in map.values_mut() {
        v.sort_unstable();
    }
    map
}

fn subtree(root: u32, kids: &HashMap<u32, Vec<u32>>, claimed: &mut HashSet<u32>) -> Vec<(u32, u32)> {
    let mut out = Vec::new();
    let mut stack = vec![(root, 0u32)];
    while let Some((pid, depth)) = stack.pop() {
        if !claimed.insert(pid) {
            continue;
        }
        out.push((pid, depth));
        if let Some(c) = kids.get(&pid) {
            for k in c.iter().rev() {
                stack.push((*k, depth + 1));
            }
        }
    }
    out
}

/// The process FavorOS starts Android in (`favor-droid`).
pub fn is_android_root(p: &Proc) -> bool {
    p.cmdline.starts_with("unshare ") && p.cmdline.contains("favor-droid _init-pivot ")
}

/// The package of an Android program's window. All of these windows belong to one process of
/// Android's own, which only shows the picture.
fn android_package(app_id: &str) -> Option<&str> {
    app_id.strip_prefix("favordroid-").filter(|p| !p.is_empty())
}

/// Whether the process is a part of the Android program: `package` or `package:service`.
fn is_part_of(p: &Proc, package: &str) -> bool {
    p.cmdline.split(' ').next().and_then(|n| n.strip_prefix(package)).is_some_and(|rest| rest.is_empty() || rest.starts_with(':'))
}

/// Groups processes like Windows 11: every window-owning process becomes an app with its
/// descendants; Wine programs form their own group; known daemons are «System»; the rest is
/// «Background».
pub fn classify(procs: &[Proc], windows: &[WindowInfo]) -> Vec<Entry> {
    let by_pid: HashMap<u32, &Proc> = procs.iter().map(|p| (p.pid, p)).collect();
    let kids = children(procs);
    let depth_of = |mut pid: u32| {
        let mut d = 0;
        while let Some(p) = by_pid.get(&pid) {
            if p.ppid == 0 || d > 64 {
                break;
            }
            pid = p.ppid;
            d += 1;
        }
        d
    };
    let mut claimed = HashSet::new();
    let mut entries = Vec::new();

    // Apps: one entry per window-owning process; outer processes first so a nested window
    // owner (a browser's child) stays inside its parent's tree. The compositor and the
    // shell itself are system parts even when they own a surface.
    let mut owners: Vec<(u32, &WindowInfo)> = Vec::new();
    for w in windows {
        if let Some(package) = android_package(&w.app_id) {
            let mut parts: Vec<u32> = procs.iter().filter(|p| is_part_of(p, package) && !claimed.contains(&p.pid)).map(|p| p.pid).collect();
            // The program itself before its services.
            parts.sort_by_key(|pid| (by_pid[pid].cmdline.split(' ').next().map_or(0, str::len), *pid));
            let Some(main) = parts.first().copied() else { continue };
            let mut members = Vec::new();
            for (i, pid) in parts.into_iter().enumerate() {
                members.extend(subtree(pid, &kids, &mut claimed).into_iter().map(|(p, d)| (p, d + u32::from(i > 0))));
            }
            entries.push(Entry { group: Group::Apps, pid: main, app_id: w.app_id.clone(), title: w.title.clone(), members });
            continue;
        }
        if w.pid > 1 && by_pid.contains_key(&w.pid) && !owners.iter().any(|(p, _)| *p == w.pid) {
            owners.push((w.pid, w));
        }
    }
    owners.sort_by_key(|(pid, _)| (depth_of(*pid), *pid));
    for (pid, w) in owners {
        if claimed.contains(&pid) || is_system(by_pid[&pid]) {
            continue;
        }
        let members = subtree(pid, &kids, &mut claimed);
        let group = if by_pid[&pid].wine { Group::Windows } else { Group::Apps };
        entries.push(Entry { group, pid, app_id: w.app_id.clone(), title: w.title.clone(), members });
    }
    // Windows programs without windows (installers, services, tray tools).
    let mut wine: Vec<&Proc> = procs.iter().filter(|p| p.wine && !claimed.contains(&p.pid)).collect();
    wine.sort_by_key(|p| (depth_of(p.pid), p.pid));
    for p in wine {
        if claimed.contains(&p.pid) {
            continue;
        }
        let members = subtree(p.pid, &kids, &mut claimed);
        entries.push(Entry { group: Group::Windows, pid: p.pid, app_id: String::new(), title: String::new(), members });
    }
    // Android's own services: one line, not a hundred.
    for p in procs.iter().filter(|p| is_android_root(p)) {
        if !claimed.contains(&p.pid) {
            let members = subtree(p.pid, &kids, &mut claimed);
            entries.push(Entry { group: Group::Background, pid: p.pid, app_id: String::new(), title: String::new(), members });
        }
    }
    for p in procs {
        if claimed.contains(&p.pid) {
            continue;
        }
        let group = if is_system(p) { Group::System } else { Group::Background };
        entries.push(Entry { group, pid: p.pid, app_id: String::new(), title: String::new(), members: vec![(p.pid, 0)] });
    }
    entries
}

/// Totals of an entry over its members: (cpu %, private memory, disk B/s, gpu %).
pub fn totals(e: &Entry, by_pid: &HashMap<u32, &Proc>) -> (f32, u64, u64, Option<f32>) {
    let mut t = (0.0, 0, 0, None::<f32>);
    for (pid, _) in &e.members {
        if let Some(p) = by_pid.get(pid) {
            t.0 += p.cpu;
            t.1 += p.mem;
            t.2 += p.disk;
            if let Some(g) = p.gpu {
                t.3 = Some(t.3.unwrap_or(0.0) + g);
            }
        }
    }
    t.0 = t.0.min(100.0);
    t.3 = t.3.map(|g| g.min(100.0));
    t
}

/// All descendants of `pid` (for «End process tree»), children before parents.
pub fn tree_of(pid: u32, procs: &[Proc]) -> Vec<u32> {
    let kids = children(procs);
    let mut claimed = HashSet::new();
    let mut v: Vec<u32> = subtree(pid, &kids, &mut claimed).into_iter().map(|(p, _)| p).collect();
    v.reverse();
    v
}

/// Sends a signal (`SIGTERM` to ask, `SIGKILL` to force).
pub fn signal(pid: u32, sig: i32) -> Result<(), String> {
    if pid <= KERNEL {
        return Err("init".into());
    }
    if unsafe { libc::kill(pid as libc::pid_t, sig) } == 0 {
        Ok(())
    } else {
        Err(std::io::Error::last_os_error().to_string())
    }
}

pub fn alive(pid: u32) -> bool {
    unsafe { libc::kill(pid as libc::pid_t, 0) == 0 }
}

/// `nice` levels of the «Priority» menu, Windows names: realtime is not offered.
pub const PRIORITIES: [i32; 5] = [-10, -5, 0, 5, 19];

pub fn set_nice(pid: u32, nice: i32) -> Result<(), String> {
    if unsafe { libc::setpriority(libc::PRIO_PROCESS, pid as libc::id_t, nice) } == 0 {
        Ok(())
    } else {
        Err(std::io::Error::last_os_error().to_string())
    }
}

/// Facts for the details panel, read on demand.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct Details {
    pub exe: String,
    pub cwd: String,
    pub files: u32,
    pub sockets: u32,
    pub swap: u64,
    pub read_total: u64,
    pub write_total: u64,
    pub cpu_time: f64,
}

pub fn details(root: &Root, pid: u32, clk_tck: f64) -> Details {
    let link = |n: &str| fs::read_link(root.path(&format!("proc/{pid}/{n}"))).map(|p| p.to_string_lossy().into_owned()).unwrap_or_default();
    let mut d = Details { exe: link("exe"), cwd: link("cwd"), ..Default::default() };
    for e in fs::read_dir(root.path(&format!("proc/{pid}/fd"))).into_iter().flatten().flatten() {
        match fs::read_link(e.path()) {
            Ok(l) if l.to_string_lossy().starts_with("socket:") => d.sockets += 1,
            Ok(_) => d.files += 1,
            Err(_) => {}
        }
    }
    for l in root.read(&format!("proc/{pid}/status")).lines() {
        if let Some(v) = l.strip_prefix("VmSwap:") {
            d.swap = v.split_whitespace().next().and_then(|x| x.parse::<u64>().ok()).unwrap_or(0) * 1024;
        }
    }
    for l in root.read(&format!("proc/{pid}/io")).lines() {
        if let Some(v) = l.strip_prefix("read_bytes:") {
            d.read_total = v.trim().parse().unwrap_or(0);
        } else if let Some(v) = l.strip_prefix("write_bytes:") {
            d.write_total = v.trim().parse().unwrap_or(0);
        }
    }
    if let Some((_, st)) = parse_stat(&root.read(&format!("proc/{pid}/stat"))) {
        d.cpu_time = st.ticks as f64 / clk_tck;
    }
    d
}

#[cfg(test)]
mod tests {
    use super::*;

    fn p(pid: u32, ppid: u32, name: &str) -> Proc {
        Proc { pid, ppid, name: name.into(), ..Default::default() }
    }

    #[test]
    fn stat_with_spaces_and_parens() {
        let s = "1234 (Web Content (x)) S 1 1234 1234 0 -1 4194560 100 0 0 0 250 50 0 0 20 5 7 0 9000 200 300";
        let (comm, f) = parse_stat(s).unwrap();
        assert_eq!(comm, "Web Content (x)");
        assert_eq!(f.state, 'S');
        assert_eq!(f.ppid, 1);
        assert_eq!((f.ticks, f.child_ticks), (300, 0));
        assert_eq!(f.nice, 5);
        assert_eq!(f.threads, 7);
        assert_eq!(f.start, 9000);
        assert_eq!(f.flags, 4194560);
    }

    #[test]
    fn short_lived_children_count_once() {
        let v = |ppid, ticks, child_ticks, io| Prev { ppid, ticks, child_ticks, io };
        // 10 is a build tool; 11 (with its own child 12) ended after 500 ticks we had shown already.
        let prev = HashMap::from([(10, v(1, 5, 100, 0)), (11, v(10, 300, 50, 1000)), (12, v(11, 150, 0, 24)), (20, v(1, 7, 0, 9))]);
        let now = HashMap::from([(10, v(1, 5, 640, 1100)), (20, v(1, 8, 0, 9))]);
        let ended = seen_of_ended(&prev, &now);
        assert_eq!(ended, HashMap::from([(10, (500, 1024))]));
        // 640 - 100 - 500: only 40 ticks are news.
        assert_eq!(now[&10].child_ticks - prev[&10].child_ticks - ended[&10].0, 40);
    }

    #[test]
    fn io_and_fdinfo() {
        assert_eq!(parse_pss("55 ---p 0 00:00 0 [rollup]\nRss:    102132 kB\nPss:     52629 kB\nPss_Anon:  1 kB\n"), Some(52629 * 1024));
        assert_eq!(parse_io("rchar: 99\nwchar: 98\nread_bytes: 4096\nwrite_bytes: 8192\ncancelled_write_bytes: 0\n"), 12288);
        let fi = "pos:\t0\nflags:\t02100002\ndrm-driver:\tamdgpu\ndrm-client-id:\t42\ndrm-engine-gfx:\t1500000 ns\ndrm-engine-compute:\t500000 ns\ndrm-memory-vram:\t1024 KiB\n";
        let c = parse_drm_client(fi).unwrap();
        assert_eq!((c.id.as_str(), c.engines.iter().map(|e| e.1).sum::<u64>()), ("42", 2_000_000));
    }

    #[test]
    fn names() {
        assert_eq!(wine_exe("wine\0C:\\Games\\Game.EXE\0-windowed").as_deref(), Some("Game.EXE"));
        assert_eq!(wine_exe("/usr/bin/foot"), None);
        assert_eq!(display_name("favor-notificati", "/usr/bin/favor-notifications\0--x"), "favor-notifications");
        assert_eq!(display_name("bash", "-bash"), "bash");
    }

    #[test]
    fn android_programs_are_apps_of_their_own() {
        let a = |pid, ppid, cmdline: &str| Proc { cmdline: cmdline.into(), ..p(pid, ppid, "x") };
        let procs = [a(50, 1, "composer"), a(60, 1, "zygote64"), a(61, 60, "org.game:push"), a(62, 60, "org.game"), a(63, 60, "org.gamer"), a(64, 62, "helper")];
        let w = |id, app: &str| WindowInfo { id, pid: 50, app_id: app.into(), ..Default::default() };
        let es = classify(&procs, &[w(1, "favordroid-org.game"), w(2, "favordroid-org.game"), w(3, "favordroid-org.gamer")]);
        let apps: Vec<_> = es.iter().filter(|e| e.group == Group::Apps).map(|e| (e.pid, e.members.clone())).collect();
        assert_eq!(apps, [(62, vec![(62, 0), (64, 1), (61, 1)]), (63, vec![(63, 0)])]);
        let root = a(40, 1, "unshare --fork --pid /usr/bin/favor-droid _init-pivot /run/x /system/bin/init");
        let es = classify(&[root, a(60, 40, "zygote64"), a(62, 60, "org.game"), a(70, 40, "netd")], &[w(1, "favordroid-org.game")]);
        assert_eq!(es.iter().map(|e| (e.pid, e.members.len())).collect::<Vec<_>>(), [(62, 1), (40, 3)]);
        assert_eq!(display_name("oid.application", "com.futuremark.dmandroid.application\0\0"), "com.futuremark.dmandroid.application");
    }

    #[test]
    fn classification_and_tree() {
        let mut procs = vec![
            p(1, 0, "favor-init"),
            p(100, 1, "favor-comp"),
            p(200, 1, "bwrap"),
            p(201, 200, "firefox"),
            p(202, 201, "Web Content"),
            p(203, 201, "RDD Process"),
            p(204, 202, "Web Content"),
            p(300, 1, "wine64-preloader"),
            p(301, 300, "child-of-wine"),
            p(400, 1, "pipewire"),
            p(500, 1, "sleep"),
        ];
        procs[7].wine = true;
        procs[7].name = "Game.exe".into();
        procs[3].cpu = 10.0;
        procs[4].cpu = 5.0;
        procs[3].mem = 100;
        procs[5].mem = 50;
        procs[3].gpu = Some(3.0);
        let windows = vec![
            WindowInfo { id: 1, pid: 201, app_id: "firefox".into(), title: "Firefox".into(), ..Default::default() },
            WindowInfo { id: 2, pid: 202, app_id: "firefox".into(), title: "Popup".into(), ..Default::default() },
            WindowInfo { id: 3, pid: 100, app_id: "favor-shell".into(), ..Default::default() },
        ];
        let e = classify(&procs, &windows);
        let app = e.iter().find(|x| x.group == Group::Apps).unwrap();
        assert_eq!(app.pid, 201);
        assert_eq!(app.members, vec![(201, 0), (202, 1), (204, 2), (203, 1)]);
        assert_eq!(e.iter().filter(|x| x.group == Group::Apps).count(), 1, "nested window owner stays in the tree; compositor is not an app");
        let wine = e.iter().find(|x| x.group == Group::Windows).unwrap();
        assert_eq!(wine.members, vec![(300, 0), (301, 1)]);
        let sys: Vec<u32> = e.iter().filter(|x| x.group == Group::System).map(|x| x.pid).collect();
        assert_eq!(sys, vec![1, 100, 400]);
        let bg: Vec<u32> = e.iter().filter(|x| x.group == Group::Background).map(|x| x.pid).collect();
        assert_eq!(bg, vec![200, 500]);
        let by_pid = procs.iter().map(|p| (p.pid, p)).collect();
        let (cpu, mem, _, gpu) = totals(app, &by_pid);
        assert_eq!((cpu, mem, gpu), (15.0, 150, Some(3.0)));
        assert_eq!(tree_of(201, &procs), vec![203, 204, 202, 201]);
    }

    #[test]
    fn live_sample_and_signals() {
        let mut s = ProcSampler::new(Root::default());
        let a = s.sample();
        let me = a.iter().find(|p| p.pid == std::process::id()).expect("own process");
        assert!(me.mem > 0 && me.threads >= 1);
        // A child we can end: SIGTERM ends `sleep`.
        let mut child = std::process::Command::new("sleep").arg("30").spawn().unwrap();
        let pid = child.id();
        assert!(alive(pid));
        signal(pid, libc::SIGTERM).unwrap();
        let st = child.wait().unwrap();
        assert!(!st.success());
        assert!(signal(1, libc::SIGTERM).is_err(), "never signal init");
    }
}

#[cfg(test)]
mod card_tests {
    use super::*;

    const INTEL: &str = "pos:\t0\ndrm-driver:\ti915\ndrm-client-id:\t996\ndrm-pdev:\t0000:00:02.0\ndrm-total-system0:\t2048 KiB\ndrm-resident-system0:\t1024 KiB\ndrm-engine-render:\t500000000 ns\ndrm-engine-video:\t1000000000 ns\ndrm-engine-capacity-video:\t2\n";

    #[test]
    fn client_from_fdinfo() {
        let c = parse_drm_client(INTEL).unwrap();
        assert_eq!((c.id.as_str(), c.pdev.as_str()), ("996", "0000:00:02.0"));
        assert_eq!(c.engines, vec![("render".to_string(), 500_000_000), ("video".to_string(), 1_000_000_000)]);
        assert_eq!(c.capacity, vec![("video".to_string(), 2)]);
        assert_eq!(c.mem, 1024 << 10);
        assert!(parse_drm_client("pos: 0\n").is_none());
    }

    #[test]
    fn engines_and_programs_of_a_card() {
        let card = "0000:00:02.0".to_string();
        // Clients c10, c20, c30 of programs 10, 20, 30.
        let k = |c: &str, e: &str| (c.to_string(), "0000:00:02.0".to_string(), e.to_string());
        let prev: EngineTimes = [(k("c10", "render"), 0u64), (k("c10", "video"), 0), (k("c20", "render"), 0)].into();
        // One second later: 10 rendered for 0.3 s and decoded for 1 s (of 2 engines), 20 rendered 0.1 s.
        // 30 is new: no reading before, so nothing is charged yet.
        let now: EngineTimes =
            [(k("c10", "render"), 300_000_000u64), (k("c10", "video"), 1_000_000_000), (k("c20", "render"), 100_000_000), (k("c30", "render"), 900_000_000)].into();
        let owner: HashMap<_, _> = [10u32, 20, 30].map(|p| ((format!("c{p}"), card.clone()), (1u64, p))).into();
        let caps: HashMap<_, _> = [((card.clone(), "video".to_string()), 2u32)].into();
        let mem: HashMap<_, _> = [((card, 20u32), 5u64 << 20)].into();
        let u = &card_use(&now, &prev, &owner, &caps, &mem, 1.0)["0000:00:02.0"];
        let eng: HashMap<&str, f32> = u.engines.iter().map(|(e, p)| (e.as_str(), *p)).collect();
        assert!((eng["render"] - 40.0).abs() < 0.01 && (eng["video"] - 50.0).abs() < 0.01);
        assert_eq!(u.procs[0].0, 10);
        assert_eq!(u.procs.iter().find(|p| p.0 == 20).unwrap().2, 5 << 20);
        assert!(u.procs.iter().find(|p| p.0 == 30).unwrap().1 == 0.0);
    }

    #[test]
    fn all_programs_counted_and_shared_client_once() {
        use std::os::unix::fs::symlink;
        let dir = std::env::temp_dir().join(format!("favor-monitor-gpu-{}", std::process::id()));
        // 5 opened the card for 6, which renders; 7 is a program of a container, with no window.
        let put = |pid: u32, ticks: u32, client: u32, ns: u64| {
            let p = dir.join(format!("proc/{pid}"));
            fs::create_dir_all(p.join("fd")).unwrap();
            fs::create_dir_all(p.join("fdinfo")).unwrap();
            fs::write(p.join("stat"), format!("{pid} (p{pid}) S 1 1 1 0 -1 0 0 0 0 0 {ticks} 0 0 0 20 0 1 0 100 0 0 0 0 0 0 0 0 0 0 0 0 0 0 0 0 0 0")).unwrap();
            let _ = symlink("/dev/dri/renderD128", p.join("fd/3"));
            fs::write(p.join("fdinfo/3"), format!("drm-client-id:\t{client}\ndrm-pdev:\t0000:00:02.0\ndrm-engine-render:\t{ns} ns\n")).unwrap();
        };
        let all = |ns: u64| {
            put(5, 1, 40, ns);
            put(6, 900, 40, ns);
            put(7, 50, 41, ns);
        };
        all(1);
        let mut s = ProcSampler::new(Root(dir.clone()));
        s.sample();
        std::thread::sleep(std::time::Duration::from_millis(200));
        all(20_000_001);
        let procs = s.sample();
        let gpu = |pid: u32| procs.iter().find(|p| p.pid == pid).unwrap().gpu;
        assert_eq!(gpu(5), None);
        let (a, b) = (gpu(6).unwrap(), gpu(7).unwrap());
        assert!(a > 1.0 && (a - b).abs() < 0.01, "{a} {b}");
        let u = &s.cards["0000:00:02.0"];
        assert!((u.engines[0].1 - a - b).abs() < 0.01);
        assert_eq!(u.procs.len(), 2);
        let _ = fs::remove_dir_all(&dir);
    }
}
