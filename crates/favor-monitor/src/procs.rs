//! Processes: incremental `/proc/<pid>` sampling (static fields cached per pid+start time),
//! CPU/disk/GPU rates, and grouping into Apps / Windows programs / Background / System.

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
    /// Private memory (resident − shared), bytes: what the process itself costs.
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
    name: String,
    cmdline: String,
    uid: u32,
    wine: bool,
}

#[derive(Default)]
struct Prev {
    ticks: u64,
    io: u64,
    gpu_ns: u64,
}

#[derive(Default)]
pub struct ProcSampler {
    root: Root,
    users: HashMap<u32, String>,
    statics: HashMap<u32, Static>,
    prev: HashMap<u32, Prev>,
    prev_at: Option<std::time::Instant>,
    /// pid → DRM file descriptors (found once per process, re-checked every 10 samples).
    drm_fds: HashMap<u32, Vec<String>>,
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
            nice: f[16].parse().ok()?,
            threads: f[17].parse().ok()?,
            start: f[19].parse().ok()?,
        },
    ))
}

/// `/proc/<pid>/io` → read_bytes + write_bytes (storage, not page cache hits).
pub fn parse_io(s: &str) -> u64 {
    s.lines()
        .filter_map(|l| l.strip_prefix("read_bytes:").or_else(|| l.strip_prefix("write_bytes:")))
        .filter_map(|v| v.trim().parse::<u64>().ok())
        .sum()
}

/// DRM fdinfo → (client id, busy ns summed over engines).
pub fn parse_drm_fdinfo(s: &str) -> Option<(String, u64)> {
    let mut id = None;
    let mut ns = 0u64;
    for l in s.lines() {
        if let Some(v) = l.strip_prefix("drm-client-id:") {
            id = Some(v.trim().to_string());
        } else if let Some(rest) = l.strip_prefix("drm-engine-") {
            if let Some((_, v)) = rest.split_once(':') {
                if let Some(n) = v.trim().strip_suffix("ns") {
                    ns += n.trim().parse::<u64>().unwrap_or(0);
                }
            }
        }
    }
    id.map(|i| (i, ns))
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
    if comm.len() >= 15 && base.starts_with(comm) {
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

    /// GPU-busy nanoseconds of a process over its DRM clients (deduplicated by client id).
    fn gpu_ns(&mut self, pid: u32, rescan: bool) -> Option<u64> {
        if rescan || !self.drm_fds.contains_key(&pid) {
            let dir = self.root.path(&format!("proc/{pid}/fd"));
            let fds: Vec<String> = fs::read_dir(dir)
                .into_iter()
                .flatten()
                .flatten()
                .filter(|e| fs::read_link(e.path()).is_ok_and(|l| l.starts_with("/dev/dri/")))
                .map(|e| e.file_name().to_string_lossy().into_owned())
                .collect();
            self.drm_fds.insert(pid, fds);
        }
        let fds = self.drm_fds.get(&pid)?.clone();
        if fds.is_empty() {
            return None;
        }
        let mut seen = HashSet::new();
        let mut total = 0;
        let mut any = false;
        for fd in fds {
            if let Some((id, ns)) = parse_drm_fdinfo(&self.root.read(&format!("proc/{pid}/fdinfo/{fd}"))) {
                any = true;
                if seen.insert(id) {
                    total += ns;
                }
            }
        }
        any.then_some(total)
    }

    /// One pass over `/proc`. `gpu_pids`: processes whose GPU use is worth measuring (apps and
    /// the compositor) — scanning every process's fds each second would cost too much.
    pub fn sample(&mut self, gpu_pids: &HashSet<u32>) -> Vec<Proc> {
        let now = std::time::Instant::now();
        let dt = self.prev_at.map(|t| now.duration_since(t).as_secs_f64()).unwrap_or(0.0);
        let ncpu = std::thread::available_parallelism().map(|n| n.get()).unwrap_or(1) as f64;
        let rescan = self.tick.is_multiple_of(10);
        let mut out = Vec::with_capacity(self.statics.len().max(256));
        let mut next_prev = HashMap::with_capacity(self.prev.len().max(256));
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
                continue;
            }
            let fresh = self.statics.get(&pid).is_none_or(|s| s.start != st.start);
            if fresh {
                use std::os::unix::fs::MetadataExt;
                let cmdline = self.root.read(&format!("proc/{pid}/cmdline"));
                let uid = fs::metadata(self.root.path(&format!("proc/{pid}"))).map(|m| m.uid()).unwrap_or(0);
                let exe = wine_exe(&cmdline);
                let name = exe.clone().unwrap_or_else(|| display_name(&comm, &cmdline));
                let cmdline = cmdline.replace('\0', " ").trim().to_string();
                self.statics.insert(pid, Static { start: st.start, name, cmdline, uid, wine: exe.is_some() });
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
            let io = if self.read_into(&format!("proc/{pid}/io")) { parse_io(&self.buf) } else { 0 };
            let gpu_ns = if gpu_pids.contains(&pid) { self.gpu_ns(pid, rescan) } else { None };
            let prev = self.prev.get(&pid);
            let cpu = match prev {
                Some(p) if dt > 0.0 => ((st.ticks.saturating_sub(p.ticks) as f64 / self.clk_tck) / dt / ncpu * 100.0) as f32,
                _ => 0.0,
            };
            let disk = match prev {
                Some(p) if dt > 0.0 => (io.saturating_sub(p.io) as f64 / dt) as u64,
                _ => 0,
            };
            let gpu = match (gpu_ns, prev) {
                (Some(ns), Some(p)) if dt > 0.0 && p.gpu_ns > 0 => Some(((ns.saturating_sub(p.gpu_ns)) as f64 / (dt * 1e9) * 100.0).clamp(0.0, 100.0) as f32),
                (Some(_), _) => Some(0.0),
                _ => None,
            };
            next_prev.insert(pid, Prev { ticks: st.ticks, io, gpu_ns: gpu_ns.unwrap_or(0) });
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
                cpu: cpu.clamp(0.0, 100.0),
                mem,
                rss,
                disk,
                gpu,
                wine: s.wine,
            });
        }
        // Forget processes that are gone.
        self.statics.retain(|pid, _| next_prev.contains_key(pid));
        self.drm_fds.retain(|pid, _| next_prev.contains_key(pid));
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
    p.pid == 1 || SYSTEM_NAMES.contains(&p.name.as_str())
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
    if pid <= 1 {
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
        assert_eq!(f.ticks, 300);
        assert_eq!(f.nice, 5);
        assert_eq!(f.threads, 7);
        assert_eq!(f.start, 9000);
        assert_eq!(f.flags, 4194560);
    }

    #[test]
    fn io_and_fdinfo() {
        assert_eq!(parse_io("rchar: 99\nwchar: 98\nread_bytes: 4096\nwrite_bytes: 8192\ncancelled_write_bytes: 0\n"), 12288);
        let fi = "pos:\t0\nflags:\t02100002\ndrm-driver:\tamdgpu\ndrm-client-id:\t42\ndrm-engine-gfx:\t1500000 ns\ndrm-engine-compute:\t500000 ns\ndrm-memory-vram:\t1024 KiB\n";
        assert_eq!(parse_drm_fdinfo(fi), Some(("42".into(), 2_000_000)));
        assert_eq!(parse_drm_fdinfo("pos: 0\n"), None);
    }

    #[test]
    fn names() {
        assert_eq!(wine_exe("wine\0C:\\Games\\Game.EXE\0-windowed").as_deref(), Some("Game.EXE"));
        assert_eq!(wine_exe("/usr/bin/foot"), None);
        assert_eq!(display_name("favor-notificati", "/usr/bin/favor-notifications\0--x"), "favor-notifications");
        assert_eq!(display_name("bash", "-bash"), "bash");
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
        let a = s.sample(&HashSet::new());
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
