//! FavorOS Task Manager (Ctrl+Shift+Esc): processes grouped like Windows 11 (apps with their
//! process trees, Windows programs, background, system) with load heat, performance pages
//! with sliding graphs (CPU, memory with zram and pressure, disks with RAID, network, GPU,
//! battery), startup apps, services and users. Samples once per second, minimized too.
//! `favor-monitor --screenshots <dir>` renders every page off-screen from live data.

#[path = "../../favor-shell/src/apps.rs"]
#[allow(dead_code)]
mod apps;
mod graph;
mod ipc;
mod npu;
mod procs;
mod services;
mod startup;
mod soc;
mod sys;
#[cfg(test)]
mod trees;

use procs::{Entry, Group, Proc, ProcSampler, WindowInfo};
use slint::{Color, ComponentHandle, Image, ModelRc, SharedString, VecModel};
use std::cell::RefCell;
use std::collections::{HashMap, HashSet, VecDeque};
use std::path::PathBuf;
use std::rc::Rc;
use std::time::{Duration, Instant};
use sys::{Root, SysSample, SysSampler};

slint::include_modules!();

const HISTORY: usize = 61; // 60 visible slots + 1 sliding in

// ───────────────────────────── Formatting ─────────────────────────────

#[derive(Clone, Default)]
struct Units {
    b: String,
    kb: String,
    mb: String,
    gb: String,
    tb: String,
    per_s: String,
    kbit: String,
    mbit: String,
    gbit: String,
    comma: bool,
}

impl Units {
    fn from_ui(ui: &MonitorWindow, lang: &str) -> Self {
        let t = ui.global::<Tr>();
        Units {
            b: t.get_b().into(),
            kb: t.get_kb().into(),
            mb: t.get_mb().into(),
            gb: t.get_gb().into(),
            tb: t.get_tb().into(),
            per_s: t.get_per_s().into(),
            kbit: t.get_kbit().into(),
            mbit: t.get_mbit().into(),
            gbit: t.get_gbit().into(),
            comma: lang != "en",
        }
    }
    fn num(&self, v: f64, decimals: usize) -> String {
        let s = format!("{v:.decimals$}");
        if self.comma {
            s.replace('.', ",")
        } else {
            s
        }
    }
    fn bytes(&self, b: u64) -> String {
        let b = b as f64;
        const K: f64 = 1024.0;
        if b >= K.powi(4) {
            format!("{} {}", self.num(b / K.powi(4), 1), self.tb)
        } else if b >= K.powi(3) {
            format!("{} {}", self.num(b / K.powi(3), 1), self.gb)
        } else if b >= K.powi(2) {
            format!("{} {}", self.num(b / K.powi(2), if b >= 100.0 * K * K { 0 } else { 1 }), self.mb)
        } else if b >= K {
            format!("{} {}", self.num(b / K, 0), self.kb)
        } else {
            format!("{} {}", b as u64, self.b)
        }
    }
    /// Disk column: MB/s like Windows ("0 MB/s", "1.2 MB/s").
    fn mbps(&self, b: u64) -> String {
        let m = b as f64 / 1024.0 / 1024.0;
        let d = if m == 0.0 || m >= 10.0 { 0 } else { 1 };
        format!("{} {}{}", self.num(m, d), self.mb, self.per_s)
    }
    fn rate(&self, b: u64) -> String {
        format!("{}{}", self.bytes(b), self.per_s)
    }
    /// Network speed in bits, the unit links and download limits are given in.
    fn bits(&self, bytes_per_s: u64) -> String {
        let b = bytes_per_s as f64 * 8.0;
        if b >= 1e9 {
            format!("{} {}", self.num(b / 1e9, 1), self.gbit)
        } else if b >= 1e6 {
            format!("{} {}", self.num(b / 1e6, if b >= 1e8 { 0 } else { 1 }), self.mbit)
        } else {
            format!("{} {}", self.num(b / 1e3, 0), self.kbit)
        }
    }
    fn pct(&self, v: f32) -> String {
        if v < 0.05 {
            "0%".into()
        } else if v < 10.0 {
            format!("{}%", self.num(v as f64, 1))
        } else {
            format!("{:.0}%", v)
        }
    }
}

fn hhmmss(s: u64, days: &str) -> String {
    if s >= 86400 {
        format!("{}{} {}:{:02}:{:02}", s / 86400, days, s / 3600 % 24, s / 60 % 60, s % 60)
    } else {
        format!("{}:{:02}:{:02}", s / 3600, s / 60 % 60, s % 60)
    }
}

fn rgb(hex: u32) -> [u8; 3] {
    [(hex >> 16) as u8, (hex >> 8) as u8, hex as u8]
}

fn color(c: [u8; 3]) -> Color {
    Color::from_rgb_u8(c[0], c[1], c[2])
}

/// Load → cell tint 0..1 (Windows-style). Small values stay untinted.
fn heat(v: f32, full: f32) -> f32 {
    if v <= 0.0 || full <= 0.0 {
        return 0.0;
    }
    let h = (v / full).clamp(0.0, 1.0).powf(0.6);
    if h < 0.1 {
        0.0
    } else {
        h
    }
}

fn push(q: &mut VecDeque<f32>, v: f32) {
    if q.len() == HISTORY {
        q.pop_front();
    }
    q.push_back(v);
}

/// Name of a card's engine as people know it.
fn engine_name(t: &Tr, engine: &str) -> SharedString {
    match engine {
        "render" | "gfx" | "rcs" => t.get_gpu_eng_3d(),
        "copy" | "bcs" => t.get_gpu_eng_copy(),
        "video" | "vcs" | "dec" => t.get_gpu_decode(),
        "video-enhance" | "vecs" => t.get_gpu_eng_enhance(),
        "compute" | "ccs" => t.get_gpu_eng_compute(),
        "enc" => t.get_gpu_encode(),
        other => other.into(),
    }
}

/// The engines worth a line of their own: a card with only one is that engine.
fn shown_engines(g: &sys::Gpu) -> &[(String, f32)] {
    match g.engines.as_slice() {
        [(e, _)] if e == "gpu" => &[],
        all => all,
    }
}

fn npu_title(t: &Tr, idx: usize, count: usize) -> SharedString {
    if count > 1 { format!("{} {idx}", t.get_npu()).into() } else { t.get_npu() }
}

fn npu_state(t: &Tr, state: npu::State) -> SharedString {
    match state {
        npu::State::Running => t.get_running(),
        npu::State::Off => t.get_not_running(),
        npu::State::NoDriver => t.get_no_driver(),
    }
}

/// Programs on a graphics card or a neural module, busiest first; none, no card.
fn programs_card(st: &State, u: &Units, programs: &[(u32, Option<f32>, u64)], title: SharedString) -> Vec<InfoCard> {
    let names: HashMap<u32, &str> = st.procs.iter().map(|p| (p.pid, p.name.as_str())).collect();
    let lines: Vec<Fact> = programs
        .iter()
        .take(8)
        .map(|(pid, busy, mem)| {
            let mut v: Vec<String> = Vec::new();
            if let Some(b) = busy {
                v.push(format!("{b:.0}%"));
            }
            if *mem > 0 {
                v.push(u.bytes(*mem));
            }
            Fact { k: format!("{}  ·  {pid}", names.get(pid).copied().unwrap_or("?")).into(), v: if v.is_empty() { "—".into() } else { v.join("  ·  ").into() } }
        })
        .collect();
    if lines.is_empty() {
        return Vec::new();
    }
    vec![InfoCard { title, lines: ModelRc::new(VecModel::from(lines)), warn: false, ..Default::default() }]
}

fn facts(v: Vec<(String, String)>) -> ModelRc<Fact> {
    ModelRc::new(VecModel::from(v.into_iter().filter(|(_, v)| !v.is_empty()).map(|(k, v)| Fact { k: k.into(), v: v.into() }).collect::<Vec<_>>()))
}

// ───────────────────────────── State ─────────────────────────────

#[derive(Clone, PartialEq)]
enum TileKind {
    Cpu,
    Mem,
    Disk(String),
    Net(String),
    Gpu(String),
    Npu(String),
    Bat(String),
}

#[derive(Default)]
struct Hist {
    a: VecDeque<f32>,
    b: VecDeque<f32>,
}

enum Confirm {
    Force(Vec<u32>),
    Tree(Vec<u32>),
}

struct Pending {
    pids: Vec<u32>,
    at: Instant,
}

struct State {
    sys: SysSampler,
    procs_s: ProcSampler,
    sample: SysSample,
    procs: Vec<Proc>,
    entries: Vec<Entry>,
    windows: Vec<WindowInfo>,
    apps: Vec<apps::App>,
    icon_dirs: Vec<PathBuf>,
    icons: HashMap<String, Option<Image>>,
    units: Units,
    lang: String,
    // processes page
    sort_col: i32,
    sort_desc: bool,
    search: String,
    selected: Option<String>,
    expanded: HashSet<String>,
    rows: Vec<ProcRow>,
    viewport: (f32, f32),
    pending: Option<Pending>,
    confirm: Option<Confirm>,
    // performance
    tiles: Vec<TileKind>,
    cpu_hist: Hist,
    core_hist: Vec<VecDeque<f32>>,
    mem_hist: Hist,
    hist: HashMap<String, Hist>,
    samples: u64,
    ssid: (Instant, Option<String>),
    comp: Option<(Instant, ipc::Drawing)>,
    /// Frames a second, and the reading it is from.
    comp_stats: (f32, ipc::Drawing),
    // other pages
    startup: Vec<startup::StartupItem>,
    services: Vec<services::ServiceState>,
    toast_timer: slint::Timer,
    slide_timer: slint::Timer,
    settings_watch: favor_config::Watcher,
}

impl State {
    fn new(root: Root, lang: &str) -> Self {
        let favoros = favor_config::favor_root();
        let icon_dirs = apps::data_dirs(&favoros.join("flatpak"));
        let apps = apps::scan(&icon_dirs, lang);
        State {
            sys: SysSampler::new(root.clone()),
            procs_s: ProcSampler::new(root),
            sample: SysSample::default(),
            procs: Vec::new(),
            entries: Vec::new(),
            windows: Vec::new(),
            apps,
            icon_dirs,
            icons: HashMap::new(),
            units: Units::default(),
            lang: lang.to_string(),
            sort_col: 2,
            sort_desc: true,
            search: String::new(),
            selected: None,
            expanded: HashSet::new(),
            rows: Vec::new(),
            viewport: (0.0, 800.0),
            pending: None,
            confirm: None,
            tiles: Vec::new(),
            cpu_hist: Hist::default(),
            core_hist: Vec::new(),
            mem_hist: Hist::default(),
            hist: HashMap::new(),
            samples: 0,
            ssid: (Instant::now() - Duration::from_secs(60), None),
            comp: None,
            comp_stats: Default::default(),
            startup: Vec::new(),
            services: Vec::new(),
            toast_timer: slint::Timer::default(),
            slide_timer: slint::Timer::default(),
            settings_watch: favor_config::Watcher::new(&favoros),
        }
    }

    fn by_pid(&self) -> HashMap<u32, &Proc> {
        self.procs.iter().map(|p| (p.pid, p)).collect()
    }

    /// Takes one sample of everything.
    fn sample(&mut self) {
        if let Some(w) = ipc::windows() {
            self.windows = w;
        }
        self.procs = self.procs_s.sample();
        self.entries = procs::classify(&self.procs, &self.windows);
        self.sample = self.sys.sample();
        self.samples += 1;
        // Cards that report engine time (Intel, AMD, nouveau): engines and programs come from
        // the programs' own counters; NVIDIA's driver reports per program instead.
        for g in &mut self.sample.gpus {
            if let Some(u) = self.procs_s.cards.get(&g.device) {
                g.engines = u.engines.clone();
                if g.busy.is_none() {
                    g.busy = u.engines.iter().map(|e| e.1).reduce(f32::max);
                }
                if g.procs.is_empty() {
                    g.procs = u.procs.iter().map(|(pid, b, m)| (*pid, Some(*b), *m)).collect();
                }
            }
            if g.driver == "nvidia" {
                for (pid, busy, _) in &g.procs {
                    if let (Some(p), Some(b)) = (self.procs.iter_mut().find(|p| p.pid == *pid), busy) {
                        p.gpu = Some(p.gpu.unwrap_or(0.0).max(*b));
                    }
                }
            }
        }
        for n in &mut self.sample.npus {
            let used = self.procs_s.cards.get(&n.card);
            if let Some(u) = used {
                let told = !u.engines.is_empty();
                n.procs = u.procs.iter().map(|(pid, b, m)| (*pid, told.then_some(*b), *m)).collect();
                n.busy = n.busy.or_else(|| u.engines.iter().map(|e| e.1).reduce(f32::max));
            } else if n.driver == "amdxdna" {
                // Its load is known from the programs on it: none, no load.
                n.busy = Some(0.0);
            }
        }

        let s = &self.sample;
        push(&mut self.cpu_hist.a, s.cpu.total / 100.0);
        if self.core_hist.len() != s.cpu.cores.len() {
            self.core_hist = vec![VecDeque::new(); s.cpu.cores.len()];
        }
        for (h, v) in self.core_hist.iter_mut().zip(&s.cpu.cores) {
            push(h, v / 100.0);
        }
        let mem_frac = if s.mem.total > 0 { s.mem.used as f32 / s.mem.total as f32 } else { 0.0 };
        push(&mut self.mem_hist.a, mem_frac);
        let mut seen = HashSet::new();
        for d in &s.disks {
            let h = self.hist.entry(format!("disk:{}", d.name)).or_default();
            push(&mut h.a, d.busy / 100.0);
            let h = self.hist.entry(format!("diskrw:{}", d.name)).or_default();
            push(&mut h.a, d.read_rate as f32);
            push(&mut h.b, d.write_rate as f32);
            seen.insert(format!("disk:{}", d.name));
            seen.insert(format!("diskrw:{}", d.name));
        }
        for n in &s.ifaces {
            let h = self.hist.entry(format!("net:{}", n.name)).or_default();
            push(&mut h.a, n.rx_rate as f32);
            push(&mut h.b, n.tx_rate as f32);
            seen.insert(format!("net:{}", n.name));
        }
        for g in &s.gpus {
            let h = self.hist.entry(format!("gpu:{}", g.card)).or_default();
            if let Some(b) = g.busy {
                push(&mut h.a, b / 100.0);
            }
            let vram = match (g.vram_used, g.vram_total) {
                (Some(u), Some(t)) if t > 0 => u as f32 / t as f32,
                _ => 0.0,
            };
            push(&mut h.b, vram);
            seen.insert(format!("gpu:{}", g.card));
            // More lines of the same graph: engines, or memory controller / encoder / decoder.
            let extra: Vec<(String, f32)> = if g.engines.is_empty() {
                [("mem", g.mem_busy), ("enc", g.enc), ("dec", g.dec)].into_iter().filter_map(|(k, v)| v.map(|v| (k.to_string(), v))).collect()
            } else {
                shown_engines(g).to_vec()
            };
            for (k, v) in extra {
                let key = format!("gpux:{}:{k}", g.card);
                push(&mut self.hist.entry(key.clone()).or_default().a, v / 100.0);
                seen.insert(key);
            }
        }
        for n in &s.npus {
            let h = self.hist.entry(format!("npu:{}", n.id)).or_default();
            if let Some(b) = n.busy {
                push(&mut h.a, b / 100.0);
            }
            seen.insert(format!("npu:{}", n.id));
        }
        for b in &s.batteries {
            let h = self.hist.entry(format!("bat:{}", b.name)).or_default();
            push(&mut h.a, b.percent / 100.0);
            push(&mut h.b, b.power_w.unwrap_or(0.0));
            seen.insert(format!("bat:{}", b.name));
        }
        self.hist.retain(|k, _| seen.contains(k));

        let mut tiles = vec![TileKind::Cpu, TileKind::Mem];
        tiles.extend(s.disks.iter().map(|d| TileKind::Disk(d.name.clone())));
        tiles.extend(s.ifaces.iter().map(|n| TileKind::Net(n.name.clone())));
        tiles.extend(s.gpus.iter().map(|g| TileKind::Gpu(g.card.clone())));
        tiles.extend(s.npus.iter().map(|n| TileKind::Npu(n.id.clone())));
        tiles.extend(s.batteries.iter().map(|b| TileKind::Bat(b.name.clone())));
        self.tiles = tiles;

        // Pending «End task»: still alive after 3 s → ask to force.
        if let Some(p) = &self.pending {
            if p.at.elapsed() >= Duration::from_secs(3) {
                let alive: Vec<u32> = p.pids.iter().copied().filter(|pid| procs::alive(*pid)).collect();
                self.pending = None;
                if !alive.is_empty() {
                    self.confirm = Some(Confirm::Force(alive));
                }
            }
        }
    }

    fn app_for(&self, app_id: &str) -> Option<&apps::App> {
        if app_id.is_empty() {
            None
        } else {
            apps::for_window(&self.apps, app_id)
        }
    }

    fn icon(&mut self, ui: &MonitorWindow, key: &str, icon_name: &str) -> Option<Image> {
        if let Some(i) = self.icons.get(key) {
            return i.clone();
        }
        let a = ui.global::<AppIcons>();
        let builtin = match key.to_ascii_lowercase().as_str() {
            "favor-files" => Some(a.get_files()),
            "favor-settings" => Some(a.get_settings()),
            "favor-terminal" => Some(a.get_terminal()),
            "favor-store" => Some(a.get_store()),
            "favor-monitor" => Some(a.get_monitor()),
            "favor-firewall" => Some(a.get_firewall()),
            "favor-install" => Some(a.get_installer()),
            "favor-text" => Some(a.get_text_editor()),
            "favor-calc" => Some(a.get_calculator()),
            "favor-viewer" => Some(a.get_image_viewer()),
            "favor-help" => Some(a.get_help()),
            "favor-support" | "favor-support-agent" => Some(a.get_support()),
            "#wine" => Some(a.get_wine()),
            _ => None,
        };
        let img = builtin.or_else(|| {
            apps::find_icon(&self.icon_dirs, icon_name)
                .or_else(|| apps::find_icon(&self.icon_dirs, key))
                .and_then(|p| Image::load_from_path(&p).ok())
        });
        self.icons.insert(key.to_string(), img.clone());
        img
    }

    fn entry_name(&self, e: &Entry, by_pid: &HashMap<u32, &Proc>) -> String {
        if let Some(app) = self.app_for(&e.app_id) {
            return app.name.clone();
        }
        if e.group == Group::Apps && !e.title.is_empty() && by_pid.get(&e.pid).is_none_or(|p| p.name.is_empty()) {
            return e.title.clone();
        }
        if by_pid.get(&e.pid).is_some_and(|p| procs::is_android_root(p)) {
            return "Android".into();
        }
        if e.pid == procs::KERNEL {
            return favor_config::i18n::pick("Ядро системы", "System kernel", "Ядро системи").into();
        }
        by_pid.get(&e.pid).map(|p| p.name.clone()).unwrap_or_default()
    }

    /// The processes an action applies to: an app's tree root, or one process.
    fn target(&self) -> Option<(u32, Vec<u32>, String)> {
        let key = self.selected.as_ref()?;
        let by_pid = self.by_pid();
        if let Some(pid) = key.strip_prefix("e:").and_then(|p| p.parse::<u32>().ok()) {
            let e = self.entries.iter().find(|e| e.pid == pid)?;
            Some((pid, e.members.iter().map(|(p, _)| *p).collect(), self.entry_name(e, &by_pid)))
        } else {
            let pid: u32 = key.strip_prefix("c:")?.parse().ok()?;
            let p = by_pid.get(&pid)?;
            Some((pid, vec![pid], p.name.clone()))
        }
    }
}

// ───────────────────────────── Processes page ─────────────────────────────

/// (entry, display name, totals (cpu, mem, disk, gpu), state)
type SortItem<'a> = (&'a Entry, String, (f32, u64, u64, Option<f32>), char);

fn sort_entries(es: &mut [SortItem<'_>], col: i32, desc: bool) {
    es.sort_by(|a, b| {
        let o = match col {
            0 => a.1.to_lowercase().cmp(&b.1.to_lowercase()),
            1 => a.3.cmp(&b.3),
            3 => a.2 .1.cmp(&b.2 .1),
            4 => a.2 .2.cmp(&b.2 .2),
            5 => a.2 .3.unwrap_or(-1.0).total_cmp(&b.2 .3.unwrap_or(-1.0)),
            _ => a.2 .0.total_cmp(&b.2 .0).then_with(|| a.2 .1.cmp(&b.2 .1)),
        };
        let o = if desc { o.reverse() } else { o };
        o.then_with(|| a.1.to_lowercase().cmp(&b.1.to_lowercase()))
    });
}

fn status_of(p: &Proc) -> i32 {
    match p.state {
        'T' | 't' => 1,
        'Z' => 2,
        _ if p.nice >= 10 => 3,
        _ => 0,
    }
}

fn build_rows(ui: &MonitorWindow, st: &mut State) {
    let u = st.units.clone();
    let mem_total = st.sample.mem.total.max(1);
    let q = st.search.trim().to_lowercase();
    let procs = std::mem::take(&mut st.procs);
    let by_pid: HashMap<u32, &Proc> = procs.iter().map(|p| (p.pid, p)).collect();
    let entries = std::mem::take(&mut st.entries);
    let has_gpu = !st.sample.gpus.is_empty();
    let mut rows: Vec<ProcRow> = Vec::new();
    let mk = |kind: i32, key: String, name: String, vals: (f32, u64, u64, Option<f32>), status: i32| ProcRow {
        index: 0,
        kind,
        key: key.into(),
        depth: 0,
        expandable: false,
        expanded: false,
        pid: 0,
        name: name.into(),
        icon: Image::default(),
        has_icon: false,
        count: 0,
        status,
        cpu: u.pct(vals.0).into(),
        cpu_heat: heat(vals.0, 40.0),
        mem: u.bytes(vals.1).into(),
        mem_heat: heat(vals.1 as f32, mem_total as f32 / 4.0),
        disk: u.mbps(vals.2).into(),
        disk_heat: heat(vals.2 as f32, 30.0 * 1024.0 * 1024.0),
        gpu: if has_gpu { vals.3.map(|g| u.pct(g)).unwrap_or_else(|| "0%".into()).into() } else { SharedString::new() },
        gpu_heat: heat(vals.3.unwrap_or(0.0), 40.0),
        selected: false,
    };
    for group in [Group::Apps, Group::Windows, Group::Background, Group::System] {
        let mut es: Vec<SortItem<'_>> = entries
            .iter()
            .filter(|e| e.group == group)
            .map(|e| {
                let name = st.entry_name(e, &by_pid);
                let state = by_pid.get(&e.pid).map(|p| p.state).unwrap_or('S');
                (e, name, procs::totals(e, &by_pid), state)
            })
            .filter(|(e, name, _, _)| {
                q.is_empty()
                    || name.to_lowercase().contains(&q)
                    || e.members.iter().any(|(pid, _)| {
                        pid.to_string().starts_with(&q) || by_pid.get(pid).is_some_and(|p| p.name.to_lowercase().contains(&q))
                    })
            })
            .collect();
        if es.is_empty() {
            continue;
        }
        sort_entries(&mut es, st.sort_col, st.sort_desc);
        let mut header = mk(0, format!("g:{}", group as i32), (group as i32).to_string(), (0.0, 0, 0, None), 0);
        header.count = es.len() as i32;
        header.cpu = "".into();
        header.mem = "".into();
        header.disk = "".into();
        header.gpu = "".into();
        header.cpu_heat = 0.0;
        header.mem_heat = 0.0;
        header.disk_heat = 0.0;
        header.gpu_heat = 0.0;
        rows.push(header);
        for (e, name, vals, _) in es {
            let key = format!("e:{}", e.pid);
            let root = by_pid.get(&e.pid);
            let mut row = mk(1, key.clone(), name, vals, root.map(|p| status_of(p)).unwrap_or(0));
            row.pid = e.pid as i32;
            row.count = e.members.len() as i32;
            row.expandable = e.members.len() > 1;
            row.expanded = row.expandable && st.expanded.contains(&key);
            let icon = match (e.group, st.app_for(&e.app_id).map(|a| (a.id.clone(), a.icon.clone()))) {
                (Group::Windows, _) => st.icon(ui, "#wine", ""),
                (_, Some((id, icon))) => st.icon(ui, &id, &icon),
                (Group::Apps, None) => {
                    let id = e.app_id.clone();
                    st.icon(ui, &id, &id)
                }
                _ => None,
            };
            if let Some(i) = icon {
                row.icon = i;
                row.has_icon = true;
            }
            row.selected = st.selected.as_deref() == Some(key.as_str());
            let expanded = row.expanded;
            rows.push(row);
            if expanded {
                for (pid, depth) in &e.members {
                    let Some(p) = by_pid.get(pid) else { continue };
                    let key = format!("c:{pid}");
                    let mut r = mk(2, key.clone(), p.name.clone(), (p.cpu, p.mem, p.disk, p.gpu), status_of(p));
                    r.pid = *pid as i32;
                    r.depth = *depth as i32;
                    r.selected = st.selected.as_deref() == Some(key.as_str());
                    rows.push(r);
                }
            }
        }
    }
    for (i, r) in rows.iter_mut().enumerate() {
        r.index = i as i32;
    }
    drop(by_pid);
    st.procs = procs;
    st.entries = entries;
    st.rows = rows;

    let s = &st.sample;
    ui.set_row_count(st.rows.len() as i32);
    ui.set_tot_cpu(format!("{:.0}%", s.cpu.total).into());
    ui.set_tot_mem(format!("{:.0}%", if s.mem.total > 0 { s.mem.used as f32 / s.mem.total as f32 * 100.0 } else { 0.0 }).into());
    ui.set_tot_disk(format!("{:.0}%", s.disks.iter().map(|d| d.busy).fold(0.0, f32::max)).into());
    ui.set_tot_gpu(format!("{:.0}%", s.gpus.iter().filter_map(|g| g.busy).fold(0.0, f32::max)).into());
    ui.set_has_gpu_column(has_gpu);
    let threads: u64 = st.procs.iter().map(|p| p.threads as u64).sum();
    let t = ui.global::<Tr>();
    ui.set_proc_summary(format!("{}: {}   ·   {}: {}   ·   {}: {}", t.get_processes(), st.procs.len(), t.get_threads(), threads, t.get_handles(), s.cpu.handles).into());
    ui.set_sort_col(st.sort_col);
    ui.set_sort_desc(st.sort_desc);
    let target = st.target();
    ui.set_has_selection(target.is_some());
    slice_rows(ui, st);
    if ui.get_details_open() {
        fill_details(ui, st);
    }
}

/// Hands Slint only the rows in (and near) the viewport.
fn slice_rows(ui: &MonitorWindow, st: &State) {
    let (off, h) = st.viewport;
    let row_h = ui.get_row_h().max(1.0);
    let first = ((off / row_h).floor() as i64 - 6).max(0) as usize;
    let last = (((off + h) / row_h).ceil() as usize + 6).min(st.rows.len());
    let v: Vec<ProcRow> = if first < last { st.rows[first..last].to_vec() } else { Vec::new() };
    ui.set_rows(ModelRc::new(VecModel::from(v)));
}

fn fill_details(ui: &MonitorWindow, st: &mut State) {
    let Some((pid, members, name)) = st.target() else {
        ui.set_details_open(false);
        return;
    };
    let by_pid = st.by_pid();
    let Some(p) = by_pid.get(&pid) else { return };
    let t = ui.global::<Tr>();
    let u = &st.units;
    let d = procs::details(&st.sys.root, pid, st.procs_s.clk_tck());
    let boot = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|n| n.as_secs())
        .unwrap_or(0)
        .saturating_sub(st.sample.cpu.uptime);
    let started = format_time(boot + p.start);
    let parent = by_pid.get(&p.ppid).map(|pp| format!("{} ({})", pp.name, p.ppid)).unwrap_or_else(|| p.ppid.to_string());
    let (cpu, mem, disk, gpu) = if members.len() > 1 {
        let e = st.entries.iter().find(|e| e.pid == pid);
        e.map(|e| procs::totals(e, &by_pid)).unwrap_or((p.cpu, p.mem, p.disk, p.gpu))
    } else {
        (p.cpu, p.mem, p.disk, p.gpu)
    };
    let mut v = vec![
        (t.get_pid().to_string(), if members.len() > 1 { format!("{pid} (+{})", members.len() - 1) } else { pid.to_string() }),
        (t.get_parent().to_string(), parent),
        (t.get_user().to_string(), p.user.clone()),
        (t.get_started().to_string(), started),
        (t.get_cpu().to_string(), u.pct(cpu)),
        (t.get_cpu_time().to_string(), hhmmss(d.cpu_time as u64, &t.get_days())),
        (t.get_private_mem().to_string(), u.bytes(mem)),
        (t.get_resident().to_string(), u.bytes(p.rss)),
        (t.get_swap().to_string(), if d.swap > 0 { u.bytes(d.swap) } else { String::new() }),
        (t.get_disk().to_string(), u.mbps(disk)),
        (t.get_disk_total().to_string(), format!("{} / {}", u.bytes(d.read_total), u.bytes(d.write_total))),
        (t.get_gpu().to_string(), gpu.map(|g| u.pct(g)).unwrap_or_default()),
        (t.get_threads().to_string(), p.threads.to_string()),
        (t.get_nice().to_string(), p.nice.to_string()),
        (t.get_open_files().to_string(), d.files.to_string()),
        (t.get_sockets().to_string(), d.sockets.to_string()),
        (t.get_path().to_string(), d.exe.clone()),
        (t.get_work_dir().to_string(), d.cwd.clone()),
        (t.get_command().to_string(), p.cmdline.chars().take(400).collect()),
    ];
    v.retain(|(_, val)| !val.is_empty());
    ui.set_details(facts(v));
    ui.set_details_title(name.into());
    let icon = st.rows.iter().find(|r| r.pid == pid as i32 && r.kind == 1 && r.has_icon).map(|r| r.icon.clone());
    ui.set_details_has_icon(icon.is_some());
    ui.set_details_icon(icon.unwrap_or_default());
}

fn format_time(epoch: u64) -> String {
    let t = epoch as libc::time_t;
    let mut tm: libc::tm = unsafe { std::mem::zeroed() };
    unsafe { libc::localtime_r(&t, &mut tm) };
    format!("{:02}.{:02}.{} {:02}:{:02}:{:02}", tm.tm_mday, tm.tm_mon + 1, tm.tm_year + 1900, tm.tm_hour, tm.tm_min, tm.tm_sec)
}

// ───────────────────────────── Performance page ─────────────────────────────

fn graph_px(ui: &MonitorWindow, w: f32, h: f32) -> (u32, u32) {
    let s = ui.window().scale_factor();
    ((w * s).round().max(8.0) as u32, (h * s).round().max(8.0) as u32)
}

/// Matches the second graph's height in the .slint (16 % of the window, 80…140 px).
fn graph2_height(ui: &MonitorWindow) -> f32 {
    let h = ui.window().size().height as f32 / ui.window().scale_factor();
    (h * 0.16).clamp(80.0, 140.0)
}

fn norm(q: &VecDeque<f32>, max: f32) -> Vec<f32> {
    q.iter().map(|v| (v / max.max(1e-6)).clamp(0.0, 1.0)).collect()
}

/// A round axis maximum above the history's peak, round in the units it is written in:
/// `unit` is 1024 for bytes, 1000 for bits.
fn round_max(peak: f64, unit: f64) -> f64 {
    let peak = peak.max(1.0) * 1.1;
    let mut scale = 1.0;
    while peak >= scale * unit {
        scale *= unit;
    }
    let v = peak / scale;
    let mag = 10f64.powf(v.log10().floor());
    [1.0, 2.0, 5.0, 10.0].iter().map(|m| m * mag).find(|m| *m >= v).unwrap_or(v) * scale
}

fn peak(h: &Hist, floor: f32) -> f64 {
    h.a.iter().chain(h.b.iter()).copied().fold(floor, f32::max) as f64
}

/// Axis maximum of a transfer graph, bytes per second.
fn bytes_max(h: &Hist, floor: f32) -> f32 {
    round_max(peak(h, floor), 1024.0) as f32
}

/// Axis maximum of a network graph (written in bits), bytes per second.
fn net_max(h: &Hist) -> f32 {
    (round_max(peak(h, 125_000.0) * 8.0, 1000.0) / 8.0) as f32
}

fn big_graph(ui: &MonitorWindow, st: &State, series: &[(Vec<f32>, [u8; 3], bool)], w: f32, h: f32) -> Image {
    let (pw, ph) = graph_px(ui, w, h);
    let grid = if ui.get_dark() { [255, 255, 255, 18] } else { [15, 23, 42, 18] };
    let s: Vec<graph::Series> = series.iter().map(|(v, c, fill)| graph::Series { values: v, color: *c, fill: *fill }).collect();
    let style = graph::Style {
        slots: 60,
        extra_slot: true,
        line_width: 1.6 * ui.window().scale_factor(),
        grid: Some(grid),
        phase: st.samples,
        ..Default::default()
    };
    Image::from_rgba8(graph::render(pw, ph, &s, &style))
}

fn spark(ui: &MonitorWindow, values: &[f32], c: [u8; 3]) -> Image {
    let (pw, ph) = graph_px(ui, 72.0, 46.0);
    let n = values.len().min(60);
    let v = &values[values.len() - n..];
    let style = graph::Style { slots: 60, line_width: 1.2 * ui.window().scale_factor(), fill_top: 0.35, fill_bottom: 0.08, ..Default::default() };
    Image::from_rgba8(graph::render(pw, ph, &[graph::Series { values: v, color: c, fill: true }], &style))
}

const C_CPU: u32 = 0x38BDF8;
const C_MEM: u32 = 0xA78BFA;
const C_DISK: u32 = 0x34D399;
const C_DISK_W: u32 = 0x38BDF8;
const C_NET: u32 = 0xF59E0B;
const C_NET_TX: u32 = 0xFB7185;
const C_GPU: u32 = 0xF472B6;
const C_NPU: u32 = 0x2DD4BF;
const C_BAT: u32 = 0x22C55E;

fn disk_title(t: &Tr, idx: usize, d: &sys::Disk) -> String {
    let c = d.mounts.iter().any(|m| m == "/var/lib/favoros");
    format!("{} {idx}{}", t.get_disk(), if c { " (C:)" } else { "" })
}

/// How hot a core runs for its label: 0 normal, 0.5 warm (from 80 °C), 1 hot (from 95 °C).
fn core_heat(temp: Option<f32>) -> f32 {
    match temp {
        Some(c) if c >= 95.0 => 1.0,
        Some(c) if c >= 80.0 => 0.5,
        _ => 0.0,
    }
}

fn render_perf(ui: &MonitorWindow, st: &mut State) {
    let t = ui.global::<Tr>();
    let u = st.units.clone();
    let s = st.sample.clone();
    let accent = {
        let c = ui.get_accent_color();
        [c.red(), c.green(), c.blue()]
    };
    let cpu_c = if accent == [0, 0, 0] { rgb(C_CPU) } else { accent };

    // Tiles
    let mut tiles = Vec::new();
    let mut disk_idx = 0;
    let mut gpu_idx = 0;
    for k in &st.tiles {
        let tile = match k {
            TileKind::Cpu => Tile {
                title: t.get_cpu(),
                subtitle: SharedString::new(),
                value: format!("{:.0}%  {} {}", s.cpu.total, u.num(s.cpu.mhz as f64 / 1000.0, 2), t.get_ghz()).into(),
                spark: spark(ui, &st.cpu_hist.a.iter().copied().collect::<Vec<_>>(), cpu_c),
                color: color(cpu_c),
            },
            TileKind::Mem => Tile {
                title: t.get_memory(),
                subtitle: SharedString::new(),
                value: format!("{}/{} ({:.0}%)", u.bytes(s.mem.used), u.bytes(s.mem.total), s.mem.used as f32 / s.mem.total.max(1) as f32 * 100.0).into(),
                spark: spark(ui, &st.mem_hist.a.iter().copied().collect::<Vec<_>>(), rgb(C_MEM)),
                color: color(rgb(C_MEM)),
            },
            TileKind::Disk(n) => {
                let Some(d) = s.disks.iter().find(|d| &d.name == n) else { continue };
                let title = disk_title(&t, disk_idx, d);
                disk_idx += 1;
                let h = st.hist.get(&format!("disk:{n}")).map(|h| h.a.iter().copied().collect::<Vec<_>>()).unwrap_or_default();
                let kind = if d.raid.is_some() { d.raid.as_ref().map(|r| r.level.to_uppercase()).unwrap_or_default() } else if d.rotational { t.get_hdd().into() } else { t.get_ssd().into() };
                Tile {
                    title: title.into(),
                    subtitle: format!("{} ({})", if d.model.is_empty() { d.name.clone() } else { d.model.clone() }, kind).into(),
                    value: format!("{:.0}%", d.busy).into(),
                    spark: spark(ui, &h, rgb(C_DISK)),
                    color: color(rgb(C_DISK)),
                }
            }
            TileKind::Net(n) => {
                let Some(i) = s.ifaces.iter().find(|i| &i.name == n) else { continue };
                let h = st.hist.get(&format!("net:{n}"));
                let max = h.map(|h| net_max(h)).unwrap_or(1.0);
                let v = h.map(|h| norm(&h.a, max)).unwrap_or_default();
                Tile {
                    title: if i.wifi { t.get_wifi() } else { t.get_ethernet() },
                    subtitle: i.name.clone().into(),
                    value: format!("↓ {}  ↑ {}", u.bits(i.rx_rate), u.bits(i.tx_rate)).into(),
                    spark: spark(ui, &v, rgb(C_NET)),
                    color: color(rgb(C_NET)),
                }
            }
            TileKind::Gpu(c) => {
                let Some(g) = s.gpus.iter().find(|g| &g.card == c) else { continue };
                let idx = gpu_idx;
                gpu_idx += 1;
                let h = st.hist.get(&format!("gpu:{c}")).map(|h| h.a.iter().copied().collect::<Vec<_>>()).unwrap_or_default();
                Tile {
                    title: format!("{} {idx}", t.get_gpu()).into(),
                    subtitle: g.name.clone().into(),
                    value: g.busy.map(|b| format!("{b:.0}%")).unwrap_or_else(|| "—".into()).into(),
                    spark: spark(ui, &h, rgb(C_GPU)),
                    color: color(rgb(C_GPU)),
                }
            }
            TileKind::Npu(id) => {
                let Some((idx, n)) = s.npus.iter().enumerate().find(|(_, n)| &n.id == id) else { continue };
                let h = st.hist.get(&format!("npu:{id}")).map(|h| h.a.iter().copied().collect::<Vec<_>>()).unwrap_or_default();
                Tile {
                    title: npu_title(&t, idx, s.npus.len()),
                    subtitle: n.name.clone().into(),
                    value: match n.busy {
                        Some(b) => format!("{b:.0}%").into(),
                        None => npu_state(&t, n.state),
                    },
                    spark: spark(ui, &h, rgb(C_NPU)),
                    color: color(rgb(C_NPU)),
                }
            }
            TileKind::Bat(n) => {
                let Some(b) = s.batteries.iter().find(|b| &b.name == n) else { continue };
                let h = st.hist.get(&format!("bat:{n}")).map(|h| h.a.iter().copied().collect::<Vec<_>>()).unwrap_or_default();
                Tile {
                    title: t.get_battery(),
                    subtitle: SharedString::new(),
                    value: format!("{:.0}%  {}", b.percent, battery_status(&t, &b.status)).into(),
                    spark: spark(ui, &h, rgb(C_BAT)),
                    color: color(rgb(C_BAT)),
                }
            }
        };
        tiles.push(tile);
    }
    ui.set_tiles(ModelRc::new(VecModel::from(tiles)));
    let sel = (ui.get_tile().max(0) as usize).min(st.tiles.len().saturating_sub(1));
    let Some(kind) = st.tiles.get(sel).cloned() else { return };
    let (gw, gh) = (ui.get_graph_width(), ui.get_graph_height());
    let hist_vec = |q: &VecDeque<f32>| q.iter().copied().collect::<Vec<f32>>();
    ui.set_is_cpu(kind == TileKind::Cpu);
    ui.set_segments(ModelRc::default());
    ui.set_pressure(-1.0);
    ui.set_cards(ModelRc::default());
    ui.set_has_graph2(false);
    ui.set_legend(ModelRc::default());
    ui.set_legend2(ModelRc::default());
    let leg = |v: Vec<(SharedString, String, u32, bool)>| {
        ModelRc::new(VecModel::from(v.into_iter().map(|(l, val, c, d)| Legend { label: l, value: val.into(), color: color(rgb(c)), dashed: d }).collect::<Vec<_>>()))
    };
    let pct_label = format!("{} · {}", t.get_percent_usage(), t.get_sixty_s());
    match kind {
        TileKind::Cpu => {
            ui.set_perf_title(t.get_cpu());
            ui.set_perf_model(st.sys.info.model.clone().into());
            ui.set_graph_label(pct_label.into());
            ui.set_graph_max("100%".into());
            if ui.get_per_core() {
                let (cw, ch) = (ui.get_core_width(), ui.get_core_height());
                let (pw, ph) = graph_px(ui, cw, ch);
                let grid = if ui.get_dark() { [255, 255, 255, 14] } else { [15, 23, 42, 14] };
                let cpu = &s.cpu;
                let imgs: Vec<CoreGraph> = st
                    .core_hist
                    .iter()
                    .enumerate()
                    .map(|(i, h)| {
                        let v = hist_vec(h);
                        let n = v.len().min(60);
                        let style = graph::Style { slots: 60, grid: Some(grid), phase: st.samples, line_width: 1.2 * ui.window().scale_factor(), ..Default::default() };
                        let temp = cpu.core_temp.get(i).copied().flatten();
                        CoreGraph {
                            graph: Image::from_rgba8(graph::render(pw, ph, &[graph::Series { values: &v[v.len() - n..], color: cpu_c, fill: true }], &style)),
                            temp: temp.map(|c| format!("{c:.0}°")).unwrap_or_default().into(),
                            heat: core_heat(temp),
                            freq: cpu.core_mhz.get(i).copied().flatten().map(|m| format!("{} {}", u.num(m as f64 / 1000.0, 1), t.get_ghz())).unwrap_or_default().into(),
                        }
                    })
                    .collect();
                ui.set_core_graphs(ModelRc::new(VecModel::from(imgs)));
            } else {
                ui.set_graph(big_graph(ui, st, &[(hist_vec(&st.cpu_hist.a), cpu_c, true)], gw, gh));
            }
            let procs_n = st.procs.len();
            let threads: u64 = st.procs.iter().map(|p| p.threads as u64).sum();
            let big = vec![
                (t.get_utilization().to_string(), format!("{:.0}%", s.cpu.total)),
                (t.get_speed().to_string(), format!("{} {}", u.num(s.cpu.mhz as f64 / 1000.0, 2), t.get_ghz())),
                (t.get_temperature().to_string(), s.cpu.temp.map(|c| format!("{c:.0} °C")).unwrap_or_default()),
                (t.get_processes().to_string(), procs_n.to_string()),
                (t.get_threads().to_string(), threads.to_string()),
                (t.get_handles().to_string(), s.cpu.handles.to_string()),
                (t.get_uptime().to_string(), hhmmss(s.cpu.uptime, &t.get_days())),
            ];
            ui.set_big_facts(facts(big));
            let i = &st.sys.info;
            let mut f = vec![
                (t.get_base_speed().to_string(), i.base_mhz.map(|m| format!("{} {}", u.num(m as f64 / 1000.0, 2), t.get_ghz())).unwrap_or_default()),
                (t.get_max_speed().to_string(), i.max_mhz.map(|m| format!("{} {}", u.num(m as f64 / 1000.0, 2), t.get_ghz())).unwrap_or_default()),
                (t.get_cores().to_string(), i.cores.to_string()),
                (t.get_logical().to_string(), i.threads.to_string()),
            ];
            for (lvl, size) in &i.caches {
                f.push((format!("{} {lvl}", t.get_cache()), u.bytes(*size)));
            }
            f.push((t.get_freq_driver().to_string(), i.driver.clone()));
            f.push((t.get_governor().to_string(), if i.epp.is_empty() { i.governor.clone() } else { format!("{} · {}", i.governor, i.epp) }));
            ui.set_facts(facts(f));
        }
        TileKind::Mem => {
            let m = &s.mem;
            ui.set_perf_title(t.get_memory());
            ui.set_perf_model(u.bytes(m.total).into());
            ui.set_graph_label(format!("{} · {}", t.get_in_use(), t.get_sixty_s()).into());
            ui.set_graph_max(u.bytes(m.total).into());
            ui.set_graph(big_graph(ui, st, &[(hist_vec(&st.mem_hist.a), rgb(C_MEM), true)], gw, gh));
            let total = m.total.max(1) as f32;
            // In use + reclaimable cache + free = total (same «In use» as the big number).
            let cache = m.available.saturating_sub(m.free);
            let segs = vec![
                Segment { label: t.get_in_use(), value: u.bytes(m.used).into(), frac: m.used as f32 / total, color: color(rgb(C_MEM)) },
                Segment { label: t.get_cached(), value: u.bytes(cache).into(), frac: cache as f32 / total, color: color(rgb(C_MEM)).with_alpha(0.45) },
                Segment { label: t.get_free(), value: u.bytes(m.free).into(), frac: m.free as f32 / total, color: Color::from_argb_u8(0, 0, 0, 0) },
            ];
            ui.set_segments(ModelRc::new(VecModel::from(segs)));
            ui.set_pressure((m.pressure / 25.0).clamp(0.0, 1.0));
            let level = if m.pressure > 12.5 { t.get_high() } else if m.pressure > 3.75 { t.get_medium() } else { t.get_low() };
            ui.set_pressure_text(format!("{level} · {}%", u.num(m.pressure as f64, 1)).into());
            let zram_orig: u64 = m.zram.iter().map(|z| z.orig).sum();
            let zram_used: u64 = m.zram.iter().map(|z| z.used).sum();
            let big = vec![
                (t.get_in_use().to_string(), u.bytes(m.used)),
                (t.get_available().to_string(), u.bytes(m.available)),
                (t.get_cached().to_string(), u.bytes(m.cached)),
                (t.get_swap().to_string(), if m.swap_total > 0 { format!("{} / {}", u.bytes(m.swap_used), u.bytes(m.swap_total)) } else { String::new() }),
                ("zram".to_string(), if !m.zram.is_empty() { format!("{} → {}", u.bytes(zram_orig), u.bytes(zram_used)) } else { String::new() }),
            ];
            ui.set_big_facts(facts(big));
            // The modules themselves: type, speed, how many slots are taken.
            let fitted: Vec<&sys::Dimm> = m.dimms.iter().filter(|d| d.size > 0).collect();
            let all_same = |f: &dyn Fn(&sys::Dimm) -> String| -> String {
                let mut v: Vec<String> = fitted.iter().map(|d| f(d)).filter(|x| !x.is_empty()).collect();
                v.dedup();
                v.sort();
                v.dedup();
                v.join(" / ")
            };
            let mts = t.get_ram_mts();
            let mut kind = all_same(&|d| d.kind.clone());
            let mut running = all_same(&|d| if d.configured_speed > 0 { format!("{} {mts}", d.configured_speed) } else if d.speed > 0 { format!("{} {mts}", d.speed) } else { String::new() });
            // A phone has no table of its memory slots; its chip tells the kind and the most it does.
            let mut size = fitted.iter().map(|d| d.size).sum();
            if let Some(r) = m.soldered.as_ref().filter(|_| fitted.is_empty()) {
                size = m.total;
                kind = r.kind.clone();
                running = r.max_speed.map(|v| format!("{} {v} {mts}", t.get_gpu_up_to())).unwrap_or_default();
            }
            if !kind.is_empty() {
                ui.set_perf_model(format!("{} {kind}{}", u.bytes(size), if running.is_empty() { String::new() } else { format!(" · {running}") }).into());
            }
            ui.set_facts(facts(vec![
                (t.get_free().to_string(), u.bytes(m.free)),
                (t.get_buffers().to_string(), u.bytes(m.buffers)),
                (t.get_shared().to_string(), u.bytes(m.shmem)),
                (t.get_ram_type().to_string(), kind),
                (t.get_ram_speed().to_string(), running),
                (t.get_ram_maker().to_string(), m.soldered.as_ref().map(|r| r.maker.clone()).unwrap_or_default()),
                (t.get_temperature().to_string(), m.temp.map(|c| format!("{c:.0} °C")).unwrap_or_default()),
                (t.get_ram_slots().to_string(), if m.dimms.is_empty() { String::new() } else { format!("{} / {}", fitted.len(), m.dimms.len()) }),
                (t.get_ram_form().to_string(), all_same(&|d| d.form.clone())),
            ]));
            let mut cards = Vec::new();
            for d in &fitted {
                let lines = vec![
                    (t.get_size().to_string(), u.bytes(d.size)),
                    (t.get_ram_type().to_string(), if d.form.is_empty() { d.kind.clone() } else { format!("{} · {}", d.kind, d.form) }),
                    (t.get_ram_speed().to_string(), if d.configured_speed > 0 { format!("{} {mts}", d.configured_speed) } else { String::new() }),
                    (t.get_ram_maker().to_string(), d.maker.clone()),
                    (t.get_ram_part().to_string(), d.part.clone()),
                ];
                let title = if d.slot.is_empty() { t.get_ram_module().to_string() } else { format!("{} · {}", t.get_ram_module(), d.slot) };
                cards.push(InfoCard { title: title.into(), lines: facts(lines), warn: false, ..Default::default() });
            }
            for z in &m.zram {
                let lines = vec![
                    (t.get_stored().to_string(), u.bytes(z.orig)),
                    (t.get_occupies().to_string(), u.bytes(z.used)),
                    (t.get_ratio().to_string(), if z.used > 0 { format!("×{}", u.num(z.ratio() as f64, 1)) } else { "—".into() }),
                    (t.get_algorithm().to_string(), z.algorithm.clone()),
                    (t.get_size().to_string(), u.bytes(z.disksize)),
                    (t.get_priority().to_string(), m.swaps.iter().find(|w| w.path.ends_with(&z.name)).map(|w| w.priority.to_string()).unwrap_or_default()),
                ];
                cards.push(InfoCard { title: format!("{} · {}", t.get_zram(), z.name).into(), lines: facts(lines), warn: false, ..Default::default() });
            }
            for w in m.swaps.iter().filter(|w| !w.path.contains("zram")) {
                let lines = vec![
                    (t.get_path().to_string(), w.path.clone()),
                    (t.get_size().to_string(), u.bytes(w.size)),
                    (t.get_in_use().to_string(), u.bytes(w.used)),
                    (t.get_priority().to_string(), w.priority.to_string()),
                ];
                cards.push(InfoCard { title: t.get_swap_file(), lines: facts(lines), warn: false, ..Default::default() });
            }
            ui.set_cards(ModelRc::new(VecModel::from(cards)));
        }
        TileKind::Disk(n) => {
            let Some((idx, d)) = s.disks.iter().enumerate().find(|(_, d)| d.name == n) else { return };
            ui.set_perf_title(disk_title(&t, idx, d).into());
            ui.set_perf_model(if d.model.is_empty() { d.name.clone().into() } else { format!("{} · {}", d.model, d.name).into() });
            ui.set_graph_label(format!("{} · {}", t.get_active_time(), t.get_sixty_s()).into());
            ui.set_graph_max("100%".into());
            let busy = st.hist.get(&format!("disk:{n}")).map(|h| hist_vec(&h.a)).unwrap_or_default();
            ui.set_graph(big_graph(ui, st, &[(busy, rgb(C_DISK), true)], gw, gh));
            if let Some(h) = st.hist.get(&format!("diskrw:{n}")) {
                let max = bytes_max(h, 1024.0 * 1024.0);
                ui.set_has_graph2(true);
                ui.set_graph2_label(format!("{} · {}", t.get_transfer(), t.get_sixty_s()).into());
                ui.set_graph2_max(u.rate(max as u64).into());
                let g2h = graph2_height(ui);
                ui.set_graph2(big_graph(ui, st, &[(norm(&h.a, max), rgb(C_DISK), true), (norm(&h.b, max), rgb(C_DISK_W), false)], gw, g2h));
                ui.set_legend2(leg(vec![(t.get_read(), u.rate(d.read_rate), C_DISK, false), (t.get_write(), u.rate(d.write_rate), C_DISK_W, true)]));
            }
            ui.set_big_facts(facts(vec![
                (t.get_active_time().to_string(), format!("{:.0}%", d.busy)),
                (t.get_read().to_string(), u.rate(d.read_rate)),
                (t.get_write().to_string(), u.rate(d.write_rate)),
            ]));
            let kind = if d.removable { t.get_removable().to_string() } else if d.rotational { t.get_hdd().to_string() } else { t.get_ssd().to_string() };
            ui.set_facts(facts(vec![
                (t.get_capacity().to_string(), u.bytes(d.size)),
                (t.get_type().to_string(), if d.raid.is_some() { String::new() } else { kind }),
                (t.get_mounted().to_string(), d.mounts.join(", ")),
            ]));
            if let Some(r) = &d.raid {
                let lines = vec![
                    (t.get_type().to_string(), r.level.to_uppercase()),
                    (t.get_state().to_string(), if r.degraded() { t.get_degraded().to_string() } else { format!("{} · {}", t.get_healthy(), r.state) }),
                    (t.get_members().to_string(), r.members.join(", ")),
                    ("".to_string(), r.progress.clone()),
                ];
                ui.set_cards(ModelRc::new(VecModel::from(vec![InfoCard { title: format!("{} {}", t.get_raid(), d.name).into(), lines: facts(lines), warn: r.degraded(), ..Default::default() }])));
            }
        }
        TileKind::Net(n) => {
            let Some(i) = s.ifaces.iter().find(|i| i.name == n) else { return };
            ui.set_perf_title(if i.wifi { t.get_wifi() } else { t.get_ethernet() });
            ui.set_perf_model(i.name.clone().into());
            if i.wifi && st.ssid.0.elapsed() > Duration::from_secs(10) {
                st.ssid = (Instant::now(), favor_sys::wireless::query_connected_ssid(&i.name));
            }
            if let Some(h) = st.hist.get(&format!("net:{n}")) {
                let max = net_max(h);
                ui.set_graph_label(format!("{} · {}", t.get_throughput(), t.get_sixty_s()).into());
                ui.set_graph_max(u.bits(max.round() as u64).into());
                ui.set_graph(big_graph(ui, st, &[(norm(&h.a, max), rgb(C_NET), true), (norm(&h.b, max), rgb(C_NET_TX), false)], gw, gh));
            }
            ui.set_legend(leg(vec![(t.get_receive(), u.bits(i.rx_rate), C_NET, false), (t.get_send(), u.bits(i.tx_rate), C_NET_TX, true)]));
            ui.set_big_facts(facts(vec![(t.get_receive().to_string(), format!("{} ({})", u.bits(i.rx_rate), u.rate(i.rx_rate))), (t.get_send().to_string(), format!("{} ({})", u.bits(i.tx_rate), u.rate(i.tx_rate)))]));
            let ssid = if i.wifi { st.ssid.1.clone().unwrap_or_default() } else { String::new() };
            ui.set_facts(facts(vec![
                (t.get_adapter().to_string(), i.name.clone()),
                (t.get_ssid().to_string(), ssid),
                (t.get_signal().to_string(), i.signal_dbm.map(|d| format!("{d:.0} dBm")).unwrap_or_default()),
                (t.get_ipv4().to_string(), i.ipv4.join(", ")),
                (t.get_ipv6().to_string(), i.ipv6.join(", ")),
                (t.get_mac().to_string(), i.mac.clone()),
                (t.get_link_speed().to_string(), i.speed_mbps.map(|s| format!("{s} {}", t.get_mbit())).unwrap_or_default()),
                (t.get_received_total().to_string(), u.bytes(i.rx_total)),
                (t.get_sent_total().to_string(), u.bytes(i.tx_total)),
            ]));
        }
        TileKind::Gpu(c) => {
            let Some((idx, g)) = s.gpus.iter().enumerate().find(|(_, g)| g.card == c) else { return };
            ui.set_perf_title(format!("{} {idx}", t.get_gpu()).into());
            ui.set_perf_model(g.name.clone().into());
            ui.set_graph_label(pct_label.into());
            ui.set_graph_max("100%".into());
            let pct = |v: Option<f32>| v.map(|b| format!("{b:.0}%")).unwrap_or_default();
            let mhz = |v: Option<u32>| v.map(|m| format!("{m} {}", t.get_mhz())).unwrap_or_default();
            if let Some(h) = st.hist.get(&format!("gpu:{c}")) {
                // Overall load filled, the engines (or memory controller / video) as lines over it.
                let engines = shown_engines(g);
                let named: Vec<(String, SharedString, Option<f32>)> = if engines.is_empty() {
                    vec![
                        ("mem".into(), t.get_gpu_mem_ctl(), g.mem_busy),
                        ("enc".into(), t.get_gpu_encode(), g.enc),
                        ("dec".into(), t.get_gpu_decode(), g.dec),
                    ]
                } else {
                    engines.iter().map(|(e, v)| (e.clone(), engine_name(&t, e), Some(*v))).collect()
                };
                const LINES: [u32; 4] = [0x38BDF8, 0xFBBF24, 0x34D399, 0xA78BFA];
                let mut series = vec![(hist_vec(&h.a), rgb(C_GPU), true)];
                let mut legend = vec![(t.get_utilization(), g.busy.map(|b| format!("{b:.0}%")).unwrap_or_else(|| "—".into()), C_GPU, false)];
                for (n, (key, label, now)) in named.into_iter().filter(|x| x.2.is_some()).enumerate() {
                    let color = LINES[n % LINES.len()];
                    if let Some(x) = st.hist.get(&format!("gpux:{c}:{key}")) {
                        series.push((hist_vec(&x.a), rgb(color), false));
                    }
                    legend.push((label, pct(now), color, false));
                }
                ui.set_graph(big_graph(ui, st, &series, gw, gh));
                if legend.len() > 1 {
                    ui.set_legend(leg(legend));
                }
                if g.vram_total.is_some() {
                    ui.set_has_graph2(true);
                    ui.set_graph2_label(format!("{} · {}", t.get_vram(), t.get_sixty_s()).into());
                    ui.set_graph2_max(g.vram_total.map(|v| u.bytes(v)).unwrap_or_default().into());
                    let g2h = graph2_height(ui);
                    ui.set_graph2(big_graph(ui, st, &[(hist_vec(&h.b), rgb(C_MEM), true)], gw, g2h));
                }
            }
            // Video memory: used and free, as a bar.
            if let (Some(used), Some(total)) = (g.vram_used, g.vram_total.filter(|t| *t > 0)) {
                let frac = (used as f32 / total as f32).clamp(0.0, 1.0);
                ui.set_segments(ModelRc::new(VecModel::from(vec![
                    Segment { label: t.get_gpu_mem_used(), value: u.bytes(used).into(), frac, color: color(rgb(C_MEM)) },
                    Segment { label: t.get_gpu_mem_free(), value: u.bytes(total.saturating_sub(used)).into(), frac: 1.0 - frac, color: color([120, 130, 150]) },
                ])));
            }
            // How often the desktop draws, asked about once a second.
            let before = st.comp.as_ref().map(|(at, d)| (d, at.elapsed().as_secs_f32()));
            if before.is_none_or(|(_, dt)| dt > 0.2) {
                if let Some(d) = ipc::drawing() {
                    // After another page the last reading is too old to be compared with.
                    st.comp_stats = (d.rate(before.filter(|(_, dt)| *dt < 3.0)), d.clone());
                    st.comp = Some((Instant::now(), d));
                }
            }
            let pair = |a: Option<u64>, b: Option<u64>| match (a, b) {
                (Some(a), Some(b)) => format!("{} / {}", u.bytes(a), u.bytes(b)),
                _ => String::new(),
            };
            let watts = |w: Option<f32>| w.map(|w| format!("{} {}", u.num(w as f64, 1), t.get_w())).unwrap_or_default();
            let clock = match (g.sclk_mhz, g.sclk_max_mhz.or(g.freq_max_mhz)) {
                (Some(now), Some(max)) => format!("{now} / {max} {}", t.get_mhz()),
                (now, _) => mhz(now),
            };
            ui.set_big_facts(facts(vec![
                (t.get_utilization().to_string(), g.busy.map(|b| format!("{b:.0}%")).unwrap_or_else(|| "—".into())),
                (t.get_vram().to_string(), pair(g.vram_used, g.vram_total)),
                (t.get_temperature().to_string(), g.temp.map(|c| format!("{c:.0} °C")).unwrap_or_default()),
                (t.get_power().to_string(), match (g.power_w, g.power_limit_w) {
                    (Some(w), Some(l)) => format!("{} / {:.0} {}", u.num(w as f64, 1), l, t.get_w()),
                    (w, _) => watts(w),
                }),
                (t.get_clock().to_string(), clock),
                (t.get_gpu_fan().to_string(), pct(g.fan)),
            ]));
            // The compositor's numbers belong to the card that draws the desktop.
            let shell = st.comp.is_some() && (g.primary || s.gpus.len() == 1);
            ui.set_facts(facts(vec![
                (t.get_driver().to_string(), if g.driver_version.is_empty() { g.driver.clone() } else { format!("{} {}", g.driver, g.driver_version) }),
                (t.get_gpu_role().to_string(), if g.pci.is_empty() && s.gpus.len() == 1 { String::new() } else if g.primary { t.get_gpu_role_display().to_string() } else if s.gpus.len() > 1 { t.get_gpu_role_extra().to_string() } else { String::new() }),
                (t.get_shared_gpu().to_string(), pair(g.gtt_used, g.gtt_total)),
                (t.get_mem_clock().to_string(), mhz(g.mclk_mhz)),
                (t.get_gpu_mem_ctl().to_string(), pct(g.mem_busy)),
                (t.get_gpu_encode().to_string(), pct(g.enc)),
                (t.get_gpu_decode().to_string(), pct(g.dec)),
                (t.get_gpu_pstate().to_string(), g.pstate.clone()),
                (t.get_gpu_freq_range().to_string(), match (g.freq_min_mhz, g.freq_max_mhz) {
                    (Some(a), Some(b)) => format!("{a} – {b} {}", t.get_mhz()),
                    _ => String::new(),
                }),
                (t.get_gpu_link().to_string(), if g.link_max.is_empty() || g.link_max == g.link { g.link.clone() } else if g.link.is_empty() { String::new() } else { format!("{} ({} {})", g.link, t.get_gpu_up_to(), g.link_max) }),
                (t.get_gpu_bus().to_string(), g.pci.clone()),
                (t.get_gpu_ids().to_string(), if g.board.is_empty() { g.ids.clone() } else { format!("{} · {}", g.ids, g.board) }),
                (t.get_gpu_vbios().to_string(), g.vbios.clone()),
            ]));
            let mut cards = programs_card(st, &u, &g.procs, t.get_gpu_programs());
            if shell {
                let (rate, d) = &st.comp_stats;
                cards.push(InfoCard {
                    title: t.get_smoothness(),
                    lines: facts(vec![
                        (t.get_frames().to_string(), if *rate < 0.5 { t.get_still().to_string() } else { format!("{rate:.0} {}", t.get_fps()) }),
                        (t.get_frame_time().to_string(), if d.recent > 0 { format!("{} {}", u.num(d.avg_ms as f64, 2), t.get_ms()) } else { String::new() }),
                        (t.get_late().to_string(), if d.recent > 0 { d.late.to_string() } else { String::new() }),
                    ]),
                    warn: false,
                    note: t.get_smooth_note(),
                });
            }
            ui.set_cards(ModelRc::new(VecModel::from(cards)));
        }
        TileKind::Npu(id) => {
            let Some((idx, n)) = s.npus.iter().enumerate().find(|(_, n)| n.id == id) else { return };
            ui.set_perf_title(npu_title(&t, idx, s.npus.len()));
            ui.set_perf_model(n.name.clone().into());
            ui.set_graph_label(pct_label.into());
            ui.set_graph_max("100%".into());
            let h = st.hist.get(&format!("npu:{id}")).map(|h| hist_vec(&h.a)).unwrap_or_default();
            ui.set_graph(big_graph(ui, st, &[(h, rgb(C_NPU), true)], gw, gh));
            let mhz = |v: Option<u32>| v.map(|m| format!("{m} {}", t.get_mhz())).unwrap_or_default();
            ui.set_big_facts(facts(vec![
                (t.get_utilization().to_string(), n.busy.map(|b| format!("{b:.0}%")).unwrap_or_default()),
                (t.get_state().to_string(), npu_state(&t, n.state).to_string()),
                (t.get_temperature().to_string(), n.temp.map(|c| format!("{c:.0} °C")).unwrap_or_default()),
                // It sleeps between its tasks and has no clock then.
                (t.get_speed().to_string(), mhz(n.clock_mhz.filter(|m| *m > 0))),
                (t.get_memory().to_string(), n.mem.map(|m| u.bytes(m)).unwrap_or_default()),
            ]));
            ui.set_facts(facts(vec![
                (t.get_driver().to_string(), n.driver.clone()),
                (t.get_firmware().to_string(), n.firmware.clone()),
                (t.get_max_speed().to_string(), mhz(n.clock_max_mhz)),
                (t.get_gpu_bus().to_string(), n.pci.clone()),
                (t.get_gpu_ids().to_string(), n.ids.clone()),
            ]));
            ui.set_cards(ModelRc::new(VecModel::from(programs_card(st, &u, &n.procs, t.get_npu_programs()))));
        }
        TileKind::Bat(n) => {
            let Some(b) = s.batteries.iter().find(|b| b.name == n) else { return };
            ui.set_perf_title(t.get_battery());
            ui.set_perf_model(b.model.clone().into());
            ui.set_graph_label(format!("{} · {}", t.get_charge(), t.get_sixty_s()).into());
            ui.set_graph_max("100%".into());
            if let Some(h) = st.hist.get(&format!("bat:{n}")) {
                ui.set_graph(big_graph(ui, st, &[(hist_vec(&h.a), rgb(C_BAT), true)], gw, gh));
                let max = round_max(h.b.iter().copied().fold(5.0, f32::max) as f64, 1000.0) as f32;
                ui.set_has_graph2(true);
                ui.set_graph2_label(format!("{} · {}", t.get_power(), t.get_sixty_s()).into());
                ui.set_graph2_max(format!("{} {}", u.num(max as f64, 0), t.get_w()).into());
                let g2h = graph2_height(ui);
                ui.set_graph2(big_graph(ui, st, &[(norm(&h.b, max), rgb(C_NET), true)], gw, g2h));
            }
            let left = b.time_left().map(|s| hhmmss(s, &t.get_days()));
            let left_k = if b.status == "Charging" { t.get_to_full() } else { t.get_time_left() };
            ui.set_big_facts(facts(vec![
                (t.get_charge().to_string(), format!("{:.0}%", b.percent)),
                (t.get_state().to_string(), battery_status(&t, &b.status).to_string()),
                (left_k.to_string(), left.unwrap_or_default()),
                (t.get_power().to_string(), b.power_w.map(|w| format!("{} {}", u.num(w as f64, 1), t.get_w())).unwrap_or_default()),
            ]));
            let wh = |v: Option<f32>| v.map(|v| format!("{} Wh", u.num(v as f64, 1))).unwrap_or_default();
            ui.set_facts(facts(vec![
                (t.get_health().to_string(), b.health().map(|h| format!("{h:.0}%")).unwrap_or_default()),
                (t.get_design().to_string(), wh(b.energy_design_wh)),
                (t.get_full_cap().to_string(), wh(b.energy_full_wh)),
                (t.get_cycles().to_string(), b.cycles.map(|c| c.to_string()).unwrap_or_default()),
                (t.get_technology().to_string(), b.technology.clone()),
            ]));
        }
    }
    start_slide(ui, st);
}

/// Graph slide frames per second. The graphs move about 15 px a second, so 30 steps are as
/// smooth as the monitor's own rate, while a whole-window repaint on every display frame (144 Hz
/// and more) kept the graphics card busy the whole time the window was open.
const SLIDE_FPS: u64 = 30;

/// Slides the graphs one step left over the sampling interval, then stops repainting until the
/// next sample.
fn start_slide(ui: &MonitorWindow, st: &mut State) {
    ui.set_slide_pos(0.0);
    let started = std::time::Instant::now();
    let weak = ui.as_weak();
    st.slide_timer.start(slint::TimerMode::Repeated, Duration::from_millis(1000 / SLIDE_FPS), move || {
        let Some(ui) = weak.upgrade() else { return };
        // At the end it stays at −1: an unchanged value repaints nothing.
        let t = started.elapsed().as_secs_f32().min(1.0);
        ui.set_slide_pos(-t);
    });
}

fn battery_status(t: &Tr, s: &str) -> SharedString {
    match s {
        "Charging" => t.get_charging(),
        "Discharging" => t.get_discharging(),
        "Full" => t.get_full(),
        "Not charging" => t.get_not_charging(),
        o => o.into(),
    }
}

// ───────────────────────────── Other pages ─────────────────────────────

fn render_startup(ui: &MonitorWindow, st: &mut State) {
    let root = favor_config::favor_root();
    let settings = favor_config::Settings::load(&root);
    let win = startup::windows_startup_dir(&root, &settings.session.user_name);
    st.startup = startup::list(startup::xdg_dir().as_deref(), &win, &st.lang);
    let t = ui.global::<Tr>();
    let clk = st.procs_s.clk_tck();
    let rows: Vec<StartupRow> = st
        .startup
        .clone()
        .iter()
        .map(|i| {
            let running = st.procs.iter().find(|p| !i.exe.is_empty() && (p.name == i.exe || p.cmdline.contains(&i.exe)));
            let impact = match running {
                Some(p) => {
                    let secs = procs::details(&st.sys.root, p.pid, clk).cpu_time;
                    if secs < 1.5 {
                        t.get_low()
                    } else if secs < 5.0 {
                        t.get_medium()
                    } else {
                        t.get_high()
                    }
                }
                None if i.enabled => t.get_not_measured(),
                None => SharedString::new(),
            };
            let icon = if i.icon.is_empty() { None } else { st.icon(ui, &i.icon.clone(), &i.icon.clone()) };
            StartupRow {
                name: i.name.clone().into(),
                has_icon: icon.is_some(),
                icon: icon.unwrap_or_default(),
                windows: i.windows,
                enabled: i.enabled,
                impact,
            }
        })
        .collect();
    let enabled = st.startup.iter().filter(|i| i.enabled).count();
    ui.set_startup_summary(format!("{enabled} / {}", st.startup.len()).into());
    ui.set_startup(ModelRc::new(VecModel::from(rows)));
}

fn render_services(ui: &MonitorWindow, st: &mut State) {
    st.services = services::states(&st.procs, services::installed);
    let u = &st.units;
    let rows: Vec<ServiceRow> = st
        .services
        .iter()
        .map(|s| ServiceRow {
            name: s.name.into(),
            system: s.system,
            running: !s.pids.is_empty(),
            pids: s.pids.iter().map(|p| p.to_string()).collect::<Vec<_>>().join(", ").into(),
            mem: if s.pids.is_empty() { SharedString::new() } else { u.bytes(s.mem).into() },
            cpu: u.pct(s.cpu).into(),
            can_restart: s.restart != services::Restart::No && (s.restart == services::Restart::Spawn || !s.pids.is_empty()),
        })
        .collect();
    ui.set_services(ModelRc::new(VecModel::from(rows)));
}

fn render_users(ui: &MonitorWindow, st: &State) {
    let mut by: HashMap<u32, (String, i32, f32, u64)> = HashMap::new();
    for p in &st.procs {
        let e = by.entry(p.uid).or_insert_with(|| (p.user.clone(), 0, 0.0, 0));
        e.1 += 1;
        e.2 += p.cpu;
        e.3 += p.mem;
    }
    let mut v: Vec<(u32, (String, i32, f32, u64))> = by.into_iter().collect();
    v.sort_by_key(|x| std::cmp::Reverse(x.1 .3));
    let u = &st.units;
    let total = st.sample.mem.total.max(1) as f32;
    let rows: Vec<UserRow> = v
        .into_iter()
        .map(|(uid, (name, n, cpu, mem))| UserRow {
            name: name.into(),
            uid: uid as i32,
            processes: n,
            cpu: u.pct(cpu.min(100.0)).into(),
            cpu_heat: heat(cpu, 50.0),
            mem: u.bytes(mem).into(),
            mem_heat: heat(mem as f32, total / 2.0),
        })
        .collect();
    ui.set_users(ModelRc::new(VecModel::from(rows)));
}

fn render(ui: &MonitorWindow, st: &mut State) {
    let s = &st.sample;
    let t = ui.global::<Tr>();
    ui.set_summary(
        format!(
            "{} {:.0}%  ·  {} {:.0}%",
            t.get_cpu(),
            s.cpu.total,
            t.get_memory(),
            if s.mem.total > 0 { s.mem.used as f32 / s.mem.total as f32 * 100.0 } else { 0.0 }
        )
        .into(),
    );
    match ui.get_page() {
        0 => build_rows(ui, st),
        1 => render_perf(ui, st),
        2 => {}
        3 => render_services(ui, st),
        _ => render_users(ui, st),
    }
    if let Some(Confirm::Force(_)) = &st.confirm {
        if !ui.get_confirm_open() {
            let name = st.target().map(|t| t.2).unwrap_or_default();
            ui.set_confirm_text(t.get_end_confirm().replace("%1", &name).into());
            ui.set_confirm_open(true);
        }
    }
}

fn toast(ui: &MonitorWindow, st: &mut State, text: String) {
    ui.set_toast(text.into());
    let weak = ui.as_weak();
    st.toast_timer.start(slint::TimerMode::SingleShot, Duration::from_secs(4), move || {
        if let Some(ui) = weak.upgrade() {
            ui.set_toast("".into());
        }
    });
}

fn spawn_detached(argv: &[String]) -> std::io::Result<()> {
    use std::os::unix::process::CommandExt;
    let blocked = favor_fileops::trust_apps::instead(argv);
    let (prog, args) = blocked.as_deref().unwrap_or(argv).split_first().ok_or_else(|| std::io::Error::other("empty"))?;
    let mut cmd = std::process::Command::new(prog);
    cmd.args(args).stdin(std::process::Stdio::null()).stdout(std::process::Stdio::null()).stderr(std::process::Stdio::null());
    unsafe {
        cmd.pre_exec(|| {
            libc::setsid();
            Ok(())
        });
    }
    cmd.spawn().map(|_| ())
}

/// `C:\Games\x.exe` → the file under the FavorOS drive C:.
fn windows_path_to_unix(p: &str) -> Option<PathBuf> {
    let rest = p.strip_prefix("C:\\").or_else(|| p.strip_prefix("c:\\"))?;
    Some(favor_config::favor_root().join("drive_c").join(rest.replace('\\', "/")))
}

// ───────────────────────────── Wiring ─────────────────────────────

fn wire(ui: &MonitorWindow, state: Rc<RefCell<State>>) {
    macro_rules! with {
        ($ui:ident, $st:ident, $body:block) => {{
            let weak = ui.as_weak();
            let state = state.clone();
            move || {
                let Some($ui) = weak.upgrade() else { return };
                let mut guard = state.borrow_mut();
                let $st: &mut State = &mut guard;
                $body
            }
        }};
    }
    {
        let weak = ui.as_weak();
        let state = state.clone();
        ui.on_page_changed(move |p| {
            let Some(ui) = weak.upgrade() else { return };
            let mut st = state.borrow_mut();
            if p == 2 {
                render_startup(&ui, &mut st);
            }
            render(&ui, &mut st);
        });
    }
    {
        let weak = ui.as_weak();
        let state = state.clone();
        ui.on_viewport_changed(move |off, h| {
            let Some(ui) = weak.upgrade() else { return };
            let mut st = state.borrow_mut();
            st.viewport = (off, h);
            slice_rows(&ui, &st);
        });
    }
    {
        let weak = ui.as_weak();
        let state = state.clone();
        ui.on_sort_by(move |c| {
            let Some(ui) = weak.upgrade() else { return };
            let mut st = state.borrow_mut();
            if st.sort_col == c {
                st.sort_desc = !st.sort_desc;
            } else {
                st.sort_col = c;
                st.sort_desc = c >= 2;
            }
            build_rows(&ui, &mut st);
        });
    }
    {
        let weak = ui.as_weak();
        let state = state.clone();
        ui.on_select_row(move |key, _pid| {
            let Some(ui) = weak.upgrade() else { return };
            let mut st = state.borrow_mut();
            st.selected = Some(key.to_string());
            build_rows(&ui, &mut st);
        });
    }
    {
        let weak = ui.as_weak();
        let state = state.clone();
        ui.on_toggle_row(move |key| {
            let Some(ui) = weak.upgrade() else { return };
            let mut st = state.borrow_mut();
            let k = key.to_string();
            if !st.expanded.remove(&k) {
                st.expanded.insert(k);
            }
            build_rows(&ui, &mut st);
        });
    }
    {
        let weak = ui.as_weak();
        let state = state.clone();
        ui.on_open_menu(move |_key, pid, x, y| {
            let Some(ui) = weak.upgrade() else { return };
            let st = state.borrow();
            let nice = st.procs.iter().find(|p| p.pid == pid as u32).map(|p| p.nice).unwrap_or(0);
            let idx = procs::PRIORITIES.iter().enumerate().min_by_key(|(_, n)| (**n - nice).abs()).map(|(i, _)| i as i32).unwrap_or(2);
            ui.set_menu_priority(idx);
            ui.set_menu_x(x);
            ui.set_menu_y(y);
            ui.set_menu_open(true);
        });
    }
    ui.on_end_task(with!(ui, st, {
        let Some((root, members, name)) = st.target() else { return };
        let by_pid = st.by_pid();
        let is_system = by_pid.get(&root).is_some_and(|p| procs::is_system(p));
        drop(by_pid);
        if is_system {
            st.confirm = Some(Confirm::Tree(vec![root]));
            let t = ui.global::<Tr>();
            ui.set_confirm_text(t.get_end_tree_confirm().replace("%1", &name).into());
            ui.set_confirm_open(true);
            return;
        }
        match procs::signal(root, libc::SIGTERM) {
            Ok(()) => st.pending = Some(Pending { pids: if members.len() > 1 { members } else { vec![root] }, at: Instant::now() }),
            Err(e) => toast(&ui, st, format!("{name}: {e}")),
        }
    }));
    ui.on_end_tree(with!(ui, st, {
        let Some((root, _, name)) = st.target() else { return };
        st.confirm = Some(Confirm::Tree(procs::tree_of(root, &st.procs)));
        let t = ui.global::<Tr>();
        ui.set_confirm_text(t.get_end_tree_confirm().replace("%1", &name).into());
        ui.set_confirm_open(true);
    }));
    {
        let weak = ui.as_weak();
        let state = state.clone();
        ui.on_confirm_kill(move |yes| {
            let Some(ui) = weak.upgrade() else { return };
            let mut st = state.borrow_mut();
            let Some(c) = st.confirm.take() else { return };
            if !yes {
                return;
            }
            match c {
                Confirm::Force(pids) => {
                    for p in pids {
                        let _ = procs::signal(p, libc::SIGKILL);
                    }
                }
                Confirm::Tree(pids) => {
                    let mut err = None;
                    for p in &pids {
                        if let Err(e) = procs::signal(*p, libc::SIGTERM) {
                            err = Some(e);
                        }
                    }
                    if let Some(e) = err {
                        toast(&ui, &mut st, e);
                    }
                    // Anything still alive after 3 s is killed without asking again.
                    let alive = pids.clone();
                    slint::Timer::single_shot(Duration::from_secs(3), move || {
                        for p in alive {
                            if procs::alive(p) {
                                let _ = procs::signal(p, libc::SIGKILL);
                            }
                        }
                    });
                }
            }
        });
    }
    {
        let weak = ui.as_weak();
        let state = state.clone();
        ui.on_set_priority(move |i| {
            let Some(ui) = weak.upgrade() else { return };
            let mut st = state.borrow_mut();
            let Some((_, members, name)) = st.target() else { return };
            let nice = procs::PRIORITIES[(i.clamp(0, 4)) as usize];
            for p in members {
                if let Err(e) = procs::set_nice(p, nice) {
                    toast(&ui, &mut st, format!("{name}: {e}"));
                    break;
                }
            }
        });
    }
    ui.on_open_location(with!(ui, st, {
        let Some((pid, _, _)) = st.target() else { return };
        let p = st.procs.iter().find(|p| p.pid == pid).cloned();
        let exe = p.as_ref().filter(|p| p.wine).and_then(|p| p.cmdline.split(' ').find(|a| a.to_ascii_lowercase().ends_with(".exe")).and_then(windows_path_to_unix));
        let exe = exe.or_else(|| std::fs::read_link(st.sys.root.path(&format!("proc/{pid}/exe"))).ok());
        let Some(dir) = exe.as_ref().and_then(|e| e.parent()) else { return };
        if let Err(e) = spawn_detached(&["favor-files".into(), dir.to_string_lossy().into_owned()]) {
            toast(&ui, st, e.to_string());
        }
    }));
    ui.on_show_details(with!(ui, st, {
        if st.target().is_some() {
            ui.set_details_open(true);
            fill_details(&ui, st);
        }
    }));
    {
        let weak = ui.as_weak();
        let state = state.clone();
        ui.on_search_edited(move |q| {
            let Some(ui) = weak.upgrade() else { return };
            let mut st = state.borrow_mut();
            st.search = q.to_string();
            build_rows(&ui, &mut st);
        });
    }
    {
        let weak = ui.as_weak();
        let state = state.clone();
        ui.on_run_command(move |cmd| {
            let Some(ui) = weak.upgrade() else { return };
            let cmd = cmd.trim().to_string();
            if cmd.is_empty() {
                return;
            }
            let argv: Vec<String> = if cmd.to_ascii_lowercase().ends_with(".exe") {
                vec!["favor-win".into(), cmd.clone()]
            } else {
                apps::parse_exec(&cmd)
            };
            if let Err(e) = spawn_detached(&argv) {
                let mut st = state.borrow_mut();
                toast(&ui, &mut st, format!("{cmd}: {e}"));
            }
        });
    }
    {
        let weak = ui.as_weak();
        let state = state.clone();
        ui.on_tile_selected(move |_| {
            let Some(ui) = weak.upgrade() else { return };
            render_perf(&ui, &mut state.borrow_mut());
        });
    }
    {
        let weak = ui.as_weak();
        let state = state.clone();
        ui.on_per_core_changed(move |_| {
            let Some(ui) = weak.upgrade() else { return };
            render_perf(&ui, &mut state.borrow_mut());
        });
    }
    {
        let weak = ui.as_weak();
        let state = state.clone();
        ui.on_geometry_changed(move || {
            let Some(ui) = weak.upgrade() else { return };
            if ui.get_page() == 1 {
                if let Ok(mut st) = state.try_borrow_mut() {
                    render_perf(&ui, &mut st);
                }
            }
        });
    }
    {
        let weak = ui.as_weak();
        let state = state.clone();
        ui.on_startup_toggled(move |i, on| {
            let Some(ui) = weak.upgrade() else { return };
            let mut st = state.borrow_mut();
            if let Some(item) = st.startup.get(i as usize).cloned() {
                if let Err(e) = startup::set_enabled(&item, on) {
                    toast(&ui, &mut st, format!("{}: {e}", item.name));
                }
            }
            render_startup(&ui, &mut st);
        });
    }
    {
        let weak = ui.as_weak();
        let state = state.clone();
        ui.on_service_restart(move |i| {
            let Some(ui) = weak.upgrade() else { return };
            let mut st = state.borrow_mut();
            let Some(s) = st.services.get(i as usize).cloned() else { return };
            for p in &s.pids {
                let _ = procs::signal(*p, libc::SIGTERM);
            }
            if s.restart == services::Restart::Spawn {
                let name = s.name;
                let weak = ui.as_weak();
                let state = state.clone();
                slint::Timer::single_shot(Duration::from_millis(if s.pids.is_empty() { 0 } else { 1500 }), move || {
                    let running = std::fs::read_dir("/proc").into_iter().flatten().flatten().any(|e| {
                        std::fs::read_to_string(e.path().join("comm")).is_ok_and(|c| c.trim() == name)
                    });
                    if !running {
                        if let Err(e) = services::spawn(name) {
                            if let (Some(ui), Ok(mut st)) = (weak.upgrade(), state.try_borrow_mut()) {
                                toast(&ui, &mut st, format!("{name}: {e}"));
                            }
                        }
                    }
                });
            }
            let _ = &mut st;
        });
    }
}

/// Raises an already running task manager instead of opening a second one.
fn raise_existing() -> bool {
    let me = std::process::id();
    let Some(windows) = ipc::windows() else { return false };
    for w in windows {
        if w.app_id == "favor-monitor" && w.pid != me && (w.pid == 0 || procs::alive(w.pid)) {
            return ipc::focus(w.id);
        }
    }
    false
}

fn tick(ui: &MonitorWindow, st: &mut State) {
    // Follow Settings (theme, accent) live.
    if st.settings_watch.changed() {
        let s = favor_config::Settings::load(&favor_config::favor_root());
        ui.set_dark(s.appearance.dark);
        ui.set_accent_color(favor_ui::accent_color(s.appearance.accent));
        ui.global::<Theme>().set_animations(s.appearance.animations);
        favor_ui::apply_accessibility!(ui.global::<Theme>(), &s);
    }
    // Minimized: the history goes on (the graphs must not have a hole when the window is back),
    // only drawing stops.
    st.sample();
    let me = std::process::id();
    if !st.windows.iter().any(|w| w.pid == me && w.minimized) {
        render(ui, st);
    }
}

fn main() -> Result<(), Box<dyn std::error::Error>> {
    // Started without rights (from the browser, say): the shell starts it again as the system.
    if favor_config::open_request::handed_over("favor-monitor", &std::env::args().collect::<Vec<_>>()) {
        return Ok(());
    }
    let args: Vec<String> = std::env::args().collect();
    if let Some(i) = args.iter().position(|a| a == "--screenshots") {
        return shots::render_all(std::path::Path::new(args.get(i + 1).map(String::as_str).unwrap_or(".")));
    }
    if raise_existing() {
        return Ok(());
    }
    favor_ui::prefer_software_renderer();
    let root = favor_config::favor_root();
    let settings = favor_config::Settings::load(&root);
    let ui = MonitorWindow::new()?;
    favor_ui::init_app("favor-monitor", &settings.locale.language);
    ui.set_dark(settings.appearance.dark);
    favor_ui::apply_accessibility!(ui.global::<Theme>(), &settings);
    ui.set_accent_color(favor_ui::accent_color(settings.appearance.accent));
    ui.global::<Theme>().set_animations(settings.appearance.animations);
    // `--page performance` (or processes, startup, services, users), `--tile N`.
    let arg = |name: &str| args.iter().position(|a| a == name).and_then(|i| args.get(i + 1)).cloned();
    if let Some(p) = arg("--page") {
        let page = match p.as_str() {
            "performance" | "1" => 1,
            "startup" | "2" => 2,
            "services" | "3" => 3,
            "users" | "4" => 4,
            _ => 0,
        };
        ui.set_page(page);
    }
    if let Some(t) = arg("--tile").and_then(|t| t.parse().ok()) {
        ui.set_tile(t);
    }
    let state = Rc::new(RefCell::new(State::new(Root::default(), &settings.locale.language)));
    state.borrow_mut().units = Units::from_ui(&ui, &settings.locale.language);
    state.borrow_mut().sample();
    if ui.get_page() == 2 {
        render_startup(&ui, &mut state.borrow_mut());
    }
    wire(&ui, state.clone());
    render(&ui, &mut state.borrow_mut());
    let timer = slint::Timer::default();
    {
        let (weak, st) = (ui.as_weak(), state.clone());
        timer.start(slint::TimerMode::Repeated, Duration::from_secs(1), move || {
            if let Some(ui) = weak.upgrade() {
                if let Ok(mut st) = st.try_borrow_mut() {
                    tick(&ui, &mut st);
                }
            }
        });
    }
    ui.run()?;
    Ok(())
}

mod shots {
    use super::*;
    use slint::platform::software_renderer::{MinimalSoftwareWindow, PremultipliedRgbaColor, RepaintBufferType};
    use slint::platform::{Platform, WindowAdapter};

    struct Offscreen(Rc<MinimalSoftwareWindow>);
    impl Platform for Offscreen {
        fn create_window_adapter(&self) -> Result<Rc<dyn WindowAdapter>, slint::PlatformError> {
            Ok(self.0.clone())
        }
    }

    fn snap(window: &MinimalSoftwareWindow, w: u32, h: u32, path: &std::path::Path) -> Result<(), Box<dyn std::error::Error>> {
        slint::platform::update_timers_and_animations();
        let mut buf = vec![PremultipliedRgbaColor::default(); (w * h) as usize];
        window.request_redraw();
        window.draw_if_needed(|r| {
            r.render(&mut buf, w as usize);
        });
        let mut img = image::RgbaImage::new(w, h);
        for (px, c) in img.pixels_mut().zip(buf.iter()) {
            *px = image::Rgba([c.red, c.green, c.blue, 255]);
        }
        img.save(path)?;
        Ok(())
    }

    pub fn render_all(dir: &std::path::Path) -> Result<(), Box<dyn std::error::Error>> {
        std::fs::create_dir_all(dir)?;
        let window = MinimalSoftwareWindow::new(RepaintBufferType::NewBuffer);
        slint::platform::set_platform(Box::new(Offscreen(window.clone()))).map_err(|e| format!("{e}"))?;
        let ui = MonitorWindow::new()?;
        favor_ui::apply_language("ru");
        ui.global::<Theme>().set_animations(false);
        let (w, h) = favor_ui::shot_size(1180, 780);
        window.set_size(slint::PhysicalSize::new(w, h));
        if std::env::var_os("FAVOR_TOUCH").is_some() {
            ui.global::<Theme>().set_touch(true);
            ui.global::<Theme>().set_finger(1.0);
        }
        ui.show()?;
        // Another device to look at: a tree like its `/proc` and `/sys`.
        let root = std::env::var_os("FAVOR_SHOTS_ROOT").map_or(Root::default(), |d| Root(d.into()));
        let state = Rc::new(RefCell::new(State::new(root, "ru")));
        state.borrow_mut().units = Units::from_ui(&ui, "ru");
        wire(&ui, state.clone());
        // A short history so graphs have shape.
        for i in 0..25 {
            state.borrow_mut().sample();
            let t = Instant::now();
            while t.elapsed() < Duration::from_millis(if i % 3 == 0 { 150 } else { 60 }) {
                std::hint::black_box((0..50000).sum::<u64>());
            }
            std::thread::sleep(Duration::from_millis(60));
        }
        for dark in [true, false] {
            ui.set_dark(dark);
            let suffix = if dark { "dark" } else { "light" };
            ui.set_page(0);
            {
                let mut st = state.borrow_mut();
                st.viewport = (0.0, h as f32);
                // Expand the busiest app to show a process tree.
                if let Some(e) = st.entries.iter().find(|e| e.group == Group::Apps && e.members.len() > 1) {
                    let k = format!("e:{}", e.pid);
                    st.expanded.insert(k.clone());
                    st.selected = Some(k);
                } else if let Some(e) = st.entries.iter().find(|e| e.group == Group::Background) {
                    st.selected = Some(format!("e:{}", e.pid));
                }
                render(&ui, &mut st);
            }
            snap(&window, w, h, &dir.join(format!("monitor-processes-{suffix}.png")))?;
            ui.invoke_show_details();
            snap(&window, w, h, &dir.join(format!("monitor-details-{suffix}.png")))?;
            ui.set_details_open(false);
            ui.set_menu_x(420.0);
            ui.set_menu_y(200.0);
            ui.set_menu_open(true);
            snap(&window, w, h, &dir.join(format!("monitor-menu-{suffix}.png")))?;
            ui.set_menu_open(false);
            ui.set_page(1);
            let tiles = state.borrow().tiles.clone();
            for (i, k) in tiles.iter().enumerate() {
                ui.set_tile(i as i32);
                let name = match k {
                    TileKind::Cpu => "cpu".to_string(),
                    TileKind::Mem => "memory".to_string(),
                    TileKind::Disk(n) => format!("disk-{n}"),
                    TileKind::Net(n) => format!("net-{n}"),
                    TileKind::Gpu(c) => format!("gpu-{c}"),
                    TileKind::Npu(n) => format!("npu-{n}"),
                    TileKind::Bat(n) => format!("battery-{n}"),
                };
                ui.set_per_core(false);
                slint::platform::update_timers_and_animations();
                render(&ui, &mut state.borrow_mut());
                snap(&window, w, h, &dir.join(format!("monitor-{name}-{suffix}.png")))?;
                if *k == TileKind::Cpu {
                    ui.set_per_core(true);
                    slint::platform::update_timers_and_animations();
                    render(&ui, &mut state.borrow_mut());
                    snap(&window, w, h, &dir.join(format!("monitor-cpu-cores-{suffix}.png")))?;
                    ui.set_per_core(false);
                }
            }
            for (page, name) in [(2, "startup"), (3, "services"), (4, "users")] {
                ui.set_page(page);
                ui.invoke_page_changed(page);
                snap(&window, w, h, &dir.join(format!("monitor-{name}-{suffix}.png")))?;
            }
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Numbers of the pages once a second, to compare with other meters:
    /// `FAVOR_SECONDS=20 cargo test -p favor-monitor live_numbers -- --ignored --nocapture`.
    #[test]
    #[ignore]
    fn live_numbers() {
        let secs = std::env::var("FAVOR_SECONDS").ok().and_then(|v| v.parse().ok()).unwrap_or(5);
        let mut st = State::new(Root::default(), "en");
        st.sample();
        for _ in 0..secs {
            std::thread::sleep(Duration::from_secs(1));
            st.sample();
            let s = &st.sample;
            let by_pid = st.by_pid();
            let mut es: Vec<_> = st.entries.iter().map(|e| (procs::totals(e, &by_pid), st.entry_name(e, &by_pid))).collect();
            let sum = |f: fn(&(f32, u64, u64, Option<f32>)) -> f64| es.iter().map(|e| f(&e.0)).sum::<f64>();
            let (cpu, disk, gpu) = (sum(|t| t.0 as f64), sum(|t| t.2 as f64), sum(|t| t.3.unwrap_or(0.0) as f64));
            println!("cpu {:.1} programs {cpu:.1} | mem {} MB | programs' disk {:.0} MB/s gpu {gpu:.0}", s.cpu.total, s.mem.used >> 20, disk / 1e6);
            for d in s.disks.iter().filter(|d| d.busy > 0.5) {
                println!("  disk {} {:.0}% r {:.1} w {:.1} MB/s", d.name, d.busy, d.read_rate as f64 / 1e6, d.write_rate as f64 / 1e6);
            }
            for n in s.ifaces.iter().filter(|n| n.up) {
                println!("  net {} rx {:.2} tx {:.2} MB/s", n.name, n.rx_rate as f64 / 1e6, n.tx_rate as f64 / 1e6);
            }
            for g in &s.gpus {
                println!("  gpu {} {:?}% vram {:?} MB engines {:?}", g.name, g.busy, g.vram_used.map(|v| v >> 20), g.engines);
            }
            es.sort_by(|a, b| b.0 .0.total_cmp(&a.0 .0));
            for (t, name) in es.iter().take(6) {
                println!("    {name}: cpu {:.1} mem {} MB disk {:.1} gpu {:?}", t.0, t.1 >> 20, t.2 as f64 / 1e6, t.3);
            }
        }
    }

    #[test]
    fn units_and_formatting() {
        let u = Units { b: "B".into(), kb: "KB".into(), mb: "MB".into(), gb: "GB".into(), tb: "TB".into(), per_s: "/s".into(), kbit: "kbit/s".into(), mbit: "Mbit/s".into(), gbit: "Gbit/s".into(), comma: true };
        assert_eq!(u.bytes(1536 * 1024 * 1024), "1,5 GB");
        assert_eq!(u.bytes(150 * 1024 * 1024), "150 MB");
        assert_eq!(u.bytes(12 * 1024 * 1024 / 10), "1,2 MB");
        assert_eq!(u.mbps(0), "0 MB/s");
        assert_eq!(u.pct(0.01), "0%");
        assert_eq!(u.pct(3.25), "3,2%");
        assert_eq!(u.pct(42.4), "42%");
        assert_eq!(u.bits(6_750_000), "54,0 Mbit/s");
        assert_eq!(u.bits(125_000_000), "1,0 Gbit/s");
        assert_eq!(u.bits(0), "0 kbit/s");
        assert_eq!(hhmmss(3725, "d"), "1:02:05");
        assert_eq!(hhmmss(90000, "d"), "1d 1:00:00");
    }

    #[test]
    fn nice_axis() {
        assert_eq!(round_max(3000.0, 1000.0), 5000.0);
        // Round in the units shown: 20 MB/s, not 19.1; 100 Mbit/s for a 90 Mbit/s download.
        assert_eq!(round_max(17.0 * 1024.0 * 1024.0, 1024.0), 20.0 * 1024.0 * 1024.0);
        assert_eq!(round_max(90e6, 1000.0), 100e6);
        assert!(heat(0.0, 10.0) == 0.0 && heat(40.0, 40.0) == 1.0);
    }

    #[test]
    fn sorting_groups_entries() {
        let e1 = Entry { group: Group::Apps, pid: 1, app_id: String::new(), title: String::new(), members: vec![(1, 0)] };
        let e2 = Entry { group: Group::Apps, pid: 2, app_id: String::new(), title: String::new(), members: vec![(2, 0)] };
        let mut v = vec![(&e1, "b".to_string(), (1.0, 50, 0, None), 'S'), (&e2, "a".to_string(), (5.0, 10, 0, None), 'S')];
        sort_entries(&mut v, 2, true);
        assert_eq!(v[0].0.pid, 2);
        sort_entries(&mut v, 3, true);
        assert_eq!(v[0].0.pid, 1);
        sort_entries(&mut v, 0, false);
        assert_eq!(v[0].1, "a");
    }

    #[test]
    fn wine_paths() {
        let p = windows_path_to_unix("C:\\Games\\Game.exe").unwrap();
        assert!(p.ends_with("drive_c/Games/Game.exe"));
        assert!(windows_path_to_unix("/usr/bin/x").is_none());
    }
}
