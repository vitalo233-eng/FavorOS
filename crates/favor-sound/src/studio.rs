//! The sound studio of Settings → Sound (equalizer, effects, microphone, programs), without
//! the interface: state, saving, live control changes and live analysis. Changes are heard at
//! once (the running chains' controls are set live) and saved for favor-soundd.

use std::collections::{BTreeMap, HashMap};
use std::path::{Path, PathBuf};
use std::process::{Child, Stdio};
use std::sync::mpsc::{self, Receiver, Sender};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant, SystemTime};

use favor_config::sound_fx::SoundFx;
use favor_config::Settings;
use favor_dsp::{meters, out, EQ_FREQS, EQ_Q};

use crate::devices::{self, Device, Stream};
use crate::engine::{self, Chain, Links};
use crate::spectrum::{self, Analyzer, Capture};

pub const BARS: usize = 56;
pub const CURVE_RANGE: f32 = 15.0;
/// Columns of the moving picture of the voice.
pub const WAVE: usize = 72;

/// Pages of the studio, as Settings numbers them.
pub const PAGE_EQ: i32 = 0;
pub const PAGE_FX: i32 = 1;
pub const PAGE_MIC: i32 = 2;
pub const PAGE_APPS: i32 = 3;

enum Job {
    Params(Chain, Vec<(usize, f32)>),
    /// The graph the microphone runs with from now on.
    Links(Links),
    Refresh,
    Volume(u32, f32),
    Mute(u32, bool),
    Send(u32, Option<String>),
}

struct Snapshot {
    sinks: Vec<Device>,
    sources: Vec<Device>,
    default_sink: Option<String>,
    default_source: Option<String>,
    streams: Vec<(Stream, Option<String>)>,
}

fn worker(jobs: Receiver<Job>, done: Sender<Snapshot>) {
    let mut nodes: HashMap<&'static str, u32> = HashMap::new();
    let mut links = Links::default();
    while let Ok(first) = jobs.recv() {
        // A burst of slider moves: only the newest value of each control counts.
        let mut params: BTreeMap<(u8, usize), f32> = BTreeMap::new();
        let mut refresh = false;
        let mut other: Vec<Job> = Vec::new();
        for job in std::iter::once(first).chain(jobs.try_iter()) {
            if let Job::Volume(id, _) = job {
                other.retain(|o| !matches!(o, Job::Volume(i, _) if *i == id));
            }
            match job {
                Job::Params(c, list) => {
                    for (i, v) in list {
                        params.insert((c as u8, i), v);
                    }
                }
                Job::Links(l) => links = l,
                Job::Refresh => refresh = true,
                j => other.push(j),
            }
        }
        for chain in [Chain::Output, Chain::Mic] {
            let list: Vec<(usize, f32)> = params.iter().filter(|((c, _), _)| *c == chain as u8).map(|((_, i), v)| (*i, *v)).collect();
            if list.is_empty() {
                continue;
            }
            let name = chain.node();
            let cached = nodes.get(name).copied();
            if cached.is_some_and(|id| engine::set_params(chain, id, &list, links)) {
                continue;
            }
            nodes.remove(name);
            if let Some(id) = engine::node_id(name) {
                if engine::set_params(chain, id, &list, links) {
                    nodes.insert(name, id);
                }
            }
        }
        for j in other {
            match j {
                Job::Volume(id, v) => devices::set_stream_volume(id, v),
                Job::Mute(id, m) => devices::set_stream_mute(id, m),
                Job::Send(id, d) => devices::send_stream(id, d.as_deref()),
                _ => {}
            }
            refresh = true;
        }
        if refresh {
            let dump = engine::pw("pw-dump").stderr(Stdio::null()).output().ok();
            let dump: serde_json::Value = dump.and_then(|o| serde_json::from_slice(&o.stdout).ok()).unwrap_or_default();
            let (sinks, default_sink) = devices::sinks(&dump);
            let (sources, _) = devices::sources(&dump);
            let streams = devices::streams(&dump)
                .into_iter()
                .map(|s| {
                    let t = devices::stream_target(&dump, s.id);
                    (s, t)
                })
                .collect();
            let snap = Snapshot { sinks, sources, default_sink, default_source: engine::default_source(), streams };
            if done.send(snap).is_err() {
                return;
            }
        }
    }
}

/// A point of the equalizer.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Band {
    /// Position on the axis (0..1).
    pub x: f32,
    /// dB.
    pub gain: f32,
    /// "440 Hz", "2.5 kHz".
    pub label: String,
    /// Octaves the point reaches over.
    pub width: f32,
}

/// Points of the equalizer for the values of the output controls.
pub fn bands(values: &[f32]) -> Vec<Band> {
    (0..EQ_FREQS.len())
        .map(|i| {
            let f = values[out::EQ_FREQ + i];
            Band { x: crate::freq_x(f), gain: values[out::EQ + i], label: freq_label(f), width: octaves(values[out::EQ_WIDTH + i]) }
        })
        .collect()
}

fn freq_label(f: f32) -> String {
    if f < 1000.0 {
        return format!("{} Hz", f.round());
    }
    let k = f / 1000.0;
    if k < 10.0 && (k - k.round()).abs() > 0.05 { format!("{k:.1} kHz") } else { format!("{} kHz", k.round()) }
}

/// Width of a band in octaves and back (its Q).
pub fn octaves(q: f32) -> f32 {
    (1.0 / (2.0 * q.max(0.01))).asinh() * 2.0 / std::f32::consts::LN_2
}

fn q_of(octaves: f32) -> f32 {
    1.0 / (2.0 * (octaves.max(0.05) * std::f32::consts::LN_2 / 2.0).sinh())
}

/// Position of a level (linear) on the scale of the meters: −80…0 dB as 0..1.
pub fn on_scale(peak: f32) -> f32 {
    ((20.0 * peak.max(1e-6).log10() + 80.0) / 80.0).clamp(0.0, 1.0)
}

/// What the interface shows of the settings.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct View {
    pub out_enabled: bool,
    pub out: Vec<f32>,
    pub bands: Vec<Band>,
    pub curve: String,
    pub curve_fill: String,
    pub preset: String,
    pub per_device: bool,
    pub device_name: String,
    pub mic_enabled: bool,
    pub mic: Vec<f32>,
    pub mic_preset: String,
    pub mic_name: String,
    pub echo: bool,
    pub strong: bool,
    /// This system has the larger net.
    pub strong_there: bool,
}

/// A program row of the Programs page.
#[derive(Clone, Debug, PartialEq)]
pub struct StreamRow {
    pub id: u32,
    pub name: String,
    pub icon: Option<PathBuf>,
    /// Percent.
    pub volume: f32,
    pub muted: bool,
    /// 0: the default device, else index + 1 in [`Update::devices`].
    pub device: usize,
}

/// What changed since the last [`Studio::tick`].
#[derive(Default)]
pub struct Update {
    pub view: Option<View>,
    pub streams: Option<Vec<StreamRow>>,
    /// Names of the output devices for the program menu ("" first: the default device).
    pub devices: Option<Vec<String>>,
    /// What plays, before the effects and after them.
    pub before: Option<Vec<f32>>,
    pub spectrum: Option<Vec<f32>>,
    /// Readings of the running chains; `None` in them: nothing sounds.
    pub out_live: Option<Option<favor_dsp::output::Meters>>,
    pub mic_live: Option<Option<favor_dsp::voice::Meters>>,
    /// The last seconds of the microphone before and after its effects (0..1), oldest first.
    pub wave: Option<(Vec<f32>, Vec<f32>)>,
    pub level: Option<(f32, f32)>,
    pub monitoring: Option<bool>,
}

pub struct Studio {
    root: PathBuf,
    fx: SoundFx,
    sink: String,
    sinks: Vec<Device>,
    sources: Vec<Device>,
    source: String,
    out: Vec<f32>,
    mic: Vec<f32>,
    aspect: f32,
    save_at: Option<Instant>,
    stamp: Option<(SystemTime, u64)>,
    jobs: Sender<Job>,
    snaps: Receiver<Snapshot>,
    icon_dirs: Vec<PathBuf>,
    icons: HashMap<String, Option<PathBuf>>,
    analyzer: Arc<Mutex<Analyzer>>,
    before: Analyzer,
    out_board: Board,
    mic_board: Board,
    wave: std::collections::VecDeque<(f32, f32)>,
    comparing: bool,
    meter: Arc<Mutex<(f32, f32)>>,
    spectrum: Option<Capture>,
    level: Option<Capture>,
    level_for: String,
    spectrum_for: String,
    monitor: Option<Child>,
    last_frame: Instant,
    last_refresh: Instant,
    peak_hold: (f32, Instant),
    dirty: bool,
    /// Program volumes the user set a moment ago: shown as set until PipeWire and the program
    /// itself settle, so a dragged slider does not jump back to older values.
    held: std::cell::RefCell<HashMap<u32, (f32, Instant)>>,
}

/// Follows the readings of one chain and notices when it stops.
struct Board {
    path: PathBuf,
    count: u32,
    moved: Instant,
}

impl Board {
    fn new(chain: Chain) -> Board {
        Board { path: chain.meters(), count: 0, moved: Instant::now() }
    }

    /// The reading, and whether the chain plays now. `None`: this chain gives none.
    fn read(&mut self) -> Option<(meters::Reading, bool)> {
        let r = meters::read(&self.path)?;
        if r.count != self.count {
            self.count = r.count;
            self.moved = Instant::now();
        }
        let playing = r.count > 0 && self.moved.elapsed() < Duration::from_millis(200);
        Some((r, playing))
    }
}

fn stamp(root: &Path) -> Option<(SystemTime, u64)> {
    let m = std::fs::metadata(favor_config::settings_path(root)).ok()?;
    Some((m.modified().ok()?, m.len()))
}

/// The preset whose values these are ("" when edited by hand).
fn matching(presets: &[favor_dsp::presets::Preset], values: &[f32], get: impl Fn(&str) -> Option<Vec<f32>>) -> String {
    presets.iter().find(|p| get(p.id).is_some_and(|v| same(&v, values))).map(|p| p.id.to_string()).unwrap_or_default()
}

fn same(a: &[f32], b: &[f32]) -> bool {
    a.len() == b.len() && a.iter().zip(b).all(|(x, y)| (x - y).abs() < 0.01)
}

impl Studio {
    pub fn new(root: PathBuf) -> Studio {
        let (jobs, jobs_rx) = mpsc::channel();
        let (snap_tx, snaps) = mpsc::channel();
        std::thread::spawn(move || worker(jobs_rx, snap_tx));
        let _ = jobs.send(Job::Refresh);
        let fx = Settings::load(&root).audio.fx;
        let mut s = Studio {
            icon_dirs: favor_fileops::icons::default_data_dirs(Some(&root)),
            stamp: stamp(&root),
            root,
            fx,
            sink: engine::default_sink().unwrap_or_default(),
            sinks: Vec::new(),
            sources: Vec::new(),
            source: String::new(),
            out: Vec::new(),
            mic: Vec::new(),
            aspect: 0.38,
            save_at: None,
            jobs,
            snaps,
            icons: HashMap::new(),
            analyzer: Arc::new(Mutex::new(Analyzer::new(BARS, 48000.0))),
            before: Analyzer::new(BARS, 48000.0),
            out_board: Board::new(Chain::Output),
            mic_board: Board::new(Chain::Mic),
            wave: std::iter::repeat_n((0.0, 0.0), WAVE).collect(),
            comparing: false,
            meter: Arc::new(Mutex::new((0.0, 0.0))),
            spectrum: None,
            level: None,
            level_for: String::new(),
            spectrum_for: String::new(),
            monitor: None,
            last_frame: Instant::now(),
            last_refresh: Instant::now(),
            peak_hold: (0.0, Instant::now()),
            dirty: true,
            held: Default::default(),
        };
        s.load_values();
        s
    }

    fn load_values(&mut self) {
        self.out = engine::values(Chain::Output, &self.fx.output_for(&self.sink).values);
        self.mic = engine::values(Chain::Mic, &self.fx.mic.values);
        self.dirty = true;
    }

    fn schedule_save(&mut self, now: bool) {
        self.save_at = Some(Instant::now() + if now { Duration::ZERO } else { Duration::from_millis(450) });
        self.dirty = true;
    }

    /// Writes pending changes now (when leaving the page or closing the window).
    pub fn flush(&mut self) {
        if self.save_at.is_none() {
            return;
        }
        self.save_at = None;
        let mut s = Settings::load(&self.root);
        s.audio.fx = self.fx.clone();
        if s.save(&self.root).is_ok() {
            self.stamp = stamp(&self.root);
        }
    }

    pub fn view(&self) -> View {
        let o = self.fx.output_for(&self.sink);
        let (curve, curve_fill) = crate::eq_curve(&self.out, CURVE_RANGE, self.aspect);
        let name = |list: &[Device], n: &str| list.iter().find(|d| d.name == n).map(|d| d.description.clone()).unwrap_or_default();
        View {
            out_enabled: o.enabled,
            out: self.out.clone(),
            bands: bands(&self.out),
            curve,
            curve_fill,
            preset: matching(favor_dsp::presets::OUTPUT_PRESETS, &self.out, |id| favor_dsp::presets::output_preset(id).map(|v| v.to_vec())),
            per_device: self.fx.per_device,
            device_name: name(&self.sinks, &self.sink),
            mic_enabled: self.fx.mic.enabled,
            mic: self.mic.clone(),
            mic_preset: matching(favor_dsp::presets::MIC_PRESETS, &self.mic, |id| favor_dsp::presets::mic_preset(id).map(|v| v.to_vec())),
            mic_name: name(&self.sources, &self.source),
            echo: self.fx.mic.echo,
            strong: self.fx.mic.strong,
            strong_there: engine::strong_available(),
        }
    }

    /// Height / width of the equalizer plot (the curve is drawn in its proportions).
    pub fn set_aspect(&mut self, aspect: f32) {
        if (aspect - self.aspect).abs() > 1e-4 && aspect > 0.0 {
            self.aspect = aspect;
            self.dirty = true;
        }
    }

    pub fn set_out_enabled(&mut self, on: bool) {
        let sink = self.sink.clone();
        self.fx.output_for_mut(&sink).enabled = on;
        self.schedule_save(true);
    }

    pub fn set_out(&mut self, i: usize, v: f32) {
        self.set_outs(&[(i, v)]);
    }

    /// Changes several controls at once.
    fn set_outs(&mut self, list: &[(usize, f32)]) {
        let mut changed = Vec::new();
        for (i, v) in list {
            // Comparing is for the moment, not a setting.
            let Some(ctl) = favor_dsp::OUTPUT_CONTROLS.get(*i).filter(|_| *i != out::BYPASS) else { continue };
            self.out[*i] = v.clamp(ctl.min, ctl.max);
            changed.push((*i, self.out[*i]));
        }
        if changed.is_empty() {
            return;
        }
        let sink = self.sink.clone();
        let values = engine::to_map(Chain::Output, &self.out);
        let preset = favor_dsp::presets::OUTPUT_PRESETS
            .iter()
            .find(|p| favor_dsp::presets::output_preset(p.id).is_some_and(|pv| same(&pv, &self.out)))
            .map(|p| p.id.to_string())
            .unwrap_or_default();
        let o = self.fx.output_for_mut(&sink);
        o.values = values;
        o.preset = preset;
        if o.enabled {
            let _ = self.jobs.send(Job::Params(Chain::Output, changed));
        }
        self.schedule_save(false);
    }

    pub fn set_preset(&mut self, id: &str) {
        let Some(values) = favor_dsp::presets::output_preset(id) else { return };
        self.out = values.to_vec();
        let sink = self.sink.clone();
        let map = engine::to_map(Chain::Output, &self.out);
        let o = self.fx.output_for_mut(&sink);
        o.values = map;
        o.preset = id.to_string();
        // Choosing a preset is choosing to hear it.
        o.enabled = true;
        self.apply_all(Chain::Output);
        self.schedule_save(true);
    }

    /// Moves point `i` of the equalizer to `x` on the axis (0..1) and `gain` dB.
    pub fn set_band(&mut self, i: usize, x: f32, gain: f32) {
        if i < EQ_FREQS.len() {
            // A point near its usual place snaps to it.
            let home = crate::freq_x(EQ_FREQS[i]);
            let f = if (x - home).abs() < 0.006 { EQ_FREQS[i] } else { 20.0 * 1000f32.powf(x.clamp(0.0, 1.0)) };
            self.set_outs(&[(out::EQ + i, gain), (out::EQ_FREQ + i, f)]);
        }
    }

    /// Width of point `i` in octaves.
    pub fn set_band_width(&mut self, i: usize, width: f32) {
        if i < EQ_FREQS.len() {
            let q = if (width - octaves(EQ_Q)).abs() < 0.04 { EQ_Q } else { q_of(width) };
            self.set_out(out::EQ_WIDTH + i, q);
        }
    }

    /// Point `i` as it was at first.
    pub fn reset_band(&mut self, i: usize) {
        if i < EQ_FREQS.len() {
            self.set_outs(&[(out::EQ + i, 0.0), (out::EQ_FREQ + i, EQ_FREQS[i]), (out::EQ_WIDTH + i, EQ_Q)]);
        }
    }

    pub fn reset_eq(&mut self) {
        self.set_out(out::PREAMP, 0.0);
        for i in 0..EQ_FREQS.len() {
            self.reset_band(i);
        }
        self.schedule_save(true);
    }

    /// While it is on, the sound is heard without the effects.
    pub fn compare(&mut self, on: bool) {
        if self.comparing != on {
            self.comparing = on;
            let _ = self.jobs.send(Job::Params(Chain::Output, vec![(out::BYPASS, f32::from(on))]));
        }
    }

    /// What the speakers play is taken out of the microphone.
    pub fn set_echo(&mut self, on: bool) {
        self.fx.mic.echo = on;
        self.schedule_save(true);
    }

    /// Noise suppression by the larger net.
    pub fn set_strong(&mut self, on: bool) {
        self.fx.mic.strong = on;
        self.schedule_save(true);
    }

    fn tell_links(&self) {
        let _ = self.jobs.send(Job::Links(Links::of(&self.fx.mic, &self.mic)));
    }

    pub fn set_per_device(&mut self, on: bool) {
        self.fx.per_device = on;
        self.load_values();
        self.apply_all(Chain::Output);
        self.schedule_save(true);
    }

    pub fn set_mic_enabled(&mut self, on: bool) {
        self.fx.mic.enabled = on;
        self.schedule_save(true);
        // The meter and "hear yourself" follow the processed microphone.
        self.level = None;
        if self.monitor.is_some() {
            self.set_monitoring(true);
        }
    }

    pub fn set_mic(&mut self, i: usize, v: f32) {
        let Some(ctl) = favor_dsp::MIC_CONTROLS.get(i) else { return };
        let v = v.clamp(ctl.min, ctl.max);
        self.mic[i] = v;
        self.fx.mic.values = engine::to_map(Chain::Mic, &self.mic);
        self.fx.mic.preset = favor_dsp::presets::MIC_PRESETS
            .iter()
            .find(|p| favor_dsp::presets::mic_preset(p.id).is_some_and(|pv| same(&pv, &self.mic)))
            .map(|p| p.id.to_string())
            .unwrap_or_default();
        if self.fx.mic.enabled {
            self.tell_links();
            let _ = self.jobs.send(Job::Params(Chain::Mic, vec![(i, v)]));
        }
        // Switched, not dragged: the service may have to start another graph.
        self.schedule_save(ctl.toggle);
    }

    pub fn set_mic_preset(&mut self, id: &str) {
        let Some(values) = favor_dsp::presets::mic_preset(id) else { return };
        self.mic = values.to_vec();
        self.fx.mic.values = engine::to_map(Chain::Mic, &self.mic);
        self.fx.mic.preset = id.to_string();
        self.fx.mic.enabled = true;
        self.apply_all(Chain::Mic);
        self.schedule_save(true);
    }

    /// Plays the microphone back to the output; returns whether it runs.
    pub fn set_monitoring(&mut self, on: bool) -> bool {
        if let Some(mut c) = self.monitor.take() {
            let _ = c.kill();
            let _ = c.wait();
        }
        if on {
            let target = self.mic_target();
            let mut cmd = engine::pw("pw-loopback");
            cmd.args(["-n", "favor-sound-monitor", "--capture-props", "{ node.name = favor-sound-monitor-in node.dont-reconnect = true }"]);
            if !target.is_empty() {
                cmd.args(["-C", &target]);
            }
            self.monitor = cmd.stdout(Stdio::null()).stderr(Stdio::null()).spawn().ok();
        }
        self.monitor.is_some()
    }

    pub fn stream_volume(&self, id: u32, percent: f32) {
        self.held.borrow_mut().insert(id, (percent, Instant::now()));
        let _ = self.jobs.send(Job::Volume(id, percent / 100.0));
    }

    pub fn stream_mute(&self, id: u32, muted: bool) {
        let _ = self.jobs.send(Job::Mute(id, muted));
    }

    /// `device`: 0 the default device, else index + 1 in the device list.
    pub fn stream_device(&self, id: u32, device: usize) {
        let target = device.checked_sub(1).and_then(|i| self.sinks.get(i)).map(|d| d.name.clone());
        let _ = self.jobs.send(Job::Send(id, target));
    }

    fn apply_all(&self, chain: Chain) {
        let values = match chain {
            Chain::Output => &self.out,
            Chain::Mic => &self.mic,
        };
        if chain == Chain::Mic {
            self.tell_links();
        }
        let _ = self.jobs.send(Job::Params(chain, values.iter().copied().enumerate().collect()));
    }

    fn mic_target(&self) -> String {
        if self.fx.mic.enabled {
            engine::MIC_NODE.to_string()
        } else {
            self.source.clone()
        }
    }

    fn icon(&mut self, name: &str) -> Option<PathBuf> {
        if let Some(i) = self.icons.get(name) {
            return i.clone();
        }
        let p = favor_fileops::icons::find_icon(&self.icon_dirs, name).or_else(|| favor_fileops::icons::find_icon(&self.icon_dirs, &name.to_lowercase()));
        self.icons.insert(name.to_string(), p.clone());
        p
    }

    /// Stops the live parts (the studio is not shown).
    pub fn pause(&mut self) {
        self.spectrum = None;
        self.level = None;
        self.compare(false);
        self.flush();
    }

    /// Call about 30 times a second while a studio page is shown.
    pub fn tick(&mut self, page: i32) -> Update {
        let mut up = Update::default();
        let now = Instant::now();
        for snap in self.snaps.try_iter().collect::<Vec<_>>() {
            self.sinks = snap.sinks;
            self.sources = snap.sources;
            self.source = snap.default_source.unwrap_or_default();
            if let Some(s) = snap.default_sink {
                if s != self.sink {
                    self.sink = s;
                    self.load_values();
                }
            }
            let mut names = vec![String::new()];
            names.extend(self.sinks.iter().map(|d| d.description.clone()));
            up.devices = Some(names);
            let list = snap.streams;
            self.held.borrow_mut().retain(|_, (_, at)| now.duration_since(*at) < Duration::from_millis(1500));
            let held = self.held.borrow().clone();
            let rows = list
                .iter()
                .map(|(s, target)| StreamRow {
                    id: s.id,
                    name: s.name.clone(),
                    icon: self.icon(&s.icon),
                    volume: held.get(&s.id).map(|h| h.0).unwrap_or(s.volume * 100.0),
                    muted: s.muted,
                    device: target
                        .as_ref()
                        .and_then(|t| self.sinks.iter().position(|d| &d.name == t || d.id.to_string() == *t))
                        .map(|p| p + 1)
                        .unwrap_or(0),
                })
                .collect();
            up.streams = Some(rows);
            self.dirty = true;
        }
        if now.duration_since(self.last_refresh) > Duration::from_millis(if page == PAGE_APPS { 700 } else { 2000 }) {
            self.last_refresh = now;
            let _ = self.jobs.send(Job::Refresh);
        }
        if self.save_at.is_some_and(|t| now >= t) {
            self.flush();
        } else if self.save_at.is_none() && stamp(&self.root) != self.stamp {
            // Changed elsewhere (quick settings, another window).
            self.stamp = stamp(&self.root);
            self.fx = Settings::load(&self.root).audio.fx;
            self.load_values();
        }

        // What plays, before and after the effects. A running chain gives both itself (a
        // recording of the device would give only the sound before them); without effects the
        // device is listened to.
        let dt = now.duration_since(self.last_frame).as_secs_f32();
        self.last_frame = now;
        let sound = page == PAGE_EQ || page == PAGE_FX;
        let board = if sound && self.fx.output_for(&self.sink).enabled { self.out_board.read() } else { None };
        if let Some((r, playing)) = &board {
            if *playing {
                self.before.set(&r.before);
            }
            if let Ok(mut a) = self.analyzer.lock() {
                if *playing {
                    a.set(&r.after);
                }
                up.spectrum = Some(a.bars(dt).to_vec());
            }
            up.before = Some(self.before.bars(dt).to_vec());
            up.out_live = Some(favor_dsp::output::Meters::from_array(&r.values).filter(|_| *playing));
        }
        if sound && board.is_none() && !self.sink.is_empty() {
            // A capture that stopped delivering lost its target: start it again.
            let stale = self.spectrum.as_ref().is_some_and(|c| c.idle() > Duration::from_millis(1200));
            if stale || self.spectrum.is_none() || self.spectrum_for != self.sink {
                let an = self.analyzer.clone();
                self.spectrum = Capture::start(Some(&self.sink), true, 2, 512, move |b| {
                    if let Ok(mut a) = an.lock() {
                        a.push(b);
                    }
                });
                self.spectrum_for = self.sink.clone();
            }
        } else {
            self.spectrum = None;
        }
        if sound && board.is_none() {
            up.spectrum = self.analyzer.lock().ok().map(|mut a| a.bars(dt).to_vec());
            up.before = up.spectrum.clone();
            up.out_live = Some(None);
        }

        // Microphone level on the microphone page.
        if page == PAGE_MIC {
            let target = self.mic_target();
            let idle = self.level.as_ref().map(|c| c.idle()).unwrap_or_default();
            if idle > Duration::from_millis(200) {
                // No blocks: the level sinks instead of freezing.
                if let Ok(mut m) = self.meter.lock() {
                    m.0 *= 0.7;
                }
            }
            // A capture that stopped delivering lost its source: start it again.
            if idle > Duration::from_millis(1200) || self.level.is_none() || self.level_for != target {
                let meter = self.meter.clone();
                self.level = Capture::start((!target.is_empty()).then_some(target.as_str()), false, 1, 480, move |b| {
                    if let Ok(mut m) = meter.lock() {
                        let l = spectrum::level(b);
                        m.0 = if l > m.0 { l } else { m.0 * 0.7 + l * 0.3 };
                        m.1 = m.1.max(l);
                    }
                });
                self.level_for = target;
            }
            let (level, peak) = self
                .meter
                .lock()
                .map(|mut m| {
                    let r = *m;
                    m.1 = 0.0;
                    r
                })
                .unwrap_or_default();
            if peak >= self.peak_hold.0 || now.duration_since(self.peak_hold.1) > Duration::from_millis(1200) {
                self.peak_hold = (peak, now);
            }
            up.level = Some((level, self.peak_hold.0));
            let live = if self.fx.mic.enabled { self.mic_board.read() } else { None };
            let live = live.filter(|l| l.1).and_then(|l| favor_dsp::voice::Meters::from_array(&l.0.values)).map(|mut m| {
                if Links::of(&self.fx.mic, &self.mic).strong {
                    m.noise = meters::read(&engine::denoise_meters()).and_then(|r| r.values.first().copied()).unwrap_or(0.0);
                }
                m
            });
            self.wave.pop_front();
            self.wave.push_back(live.map(|m| (on_scale(m.input), on_scale(m.output))).unwrap_or((level, level)));
            up.wave = Some(self.wave.iter().copied().unzip());
            up.mic_live = Some(live);
        } else {
            self.level = None;
        }
        if let Some(c) = self.monitor.as_mut() {
            if !matches!(c.try_wait(), Ok(None)) {
                self.monitor = None;
                up.monitoring = Some(false);
            }
        }
        if self.dirty {
            self.dirty = false;
            up.view = Some(self.view());
        }
        up
    }
}

impl Drop for Studio {
    fn drop(&mut self) {
        self.flush();
        self.set_monitoring(false);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn studio(dir: &Path) -> Studio {
        Studio::new(dir.to_path_buf())
    }

    fn place(name: &str) -> PathBuf {
        let d = std::env::temp_dir().join(format!("favor-sound-{name}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&d);
        std::fs::create_dir_all(&d).unwrap();
        d
    }

    #[test]
    fn a_point_moves_both_ways_and_comes_back() {
        let d = place("band");
        let mut s = studio(&d);
        s.set_band(3, crate::freq_x(400.0), 5.0);
        s.set_band_width(3, 2.0);
        let b = &s.view().bands[3];
        assert!((b.x - crate::freq_x(400.0)).abs() < 1e-3 && b.gain == 5.0 && (b.width - 2.0).abs() < 0.02, "{b:?}");
        assert_eq!(b.label, "400 Hz");
        // Saved and read again.
        s.flush();
        let b2 = studio(&d).view().bands[3].clone();
        assert!((b2.x - b.x).abs() < 1e-3 && b2.gain == 5.0 && (b2.width - 2.0).abs() < 0.02);
        s.reset_band(3);
        assert_eq!(s.view().preset, "flat");
        // Near its usual place a point snaps to it.
        s.set_band(3, crate::freq_x(252.0), 0.0);
        assert_eq!(s.view().preset, "flat");
        std::fs::remove_dir_all(&d).unwrap();
    }

    #[test]
    fn comparing_is_never_saved() {
        let d = place("compare");
        let mut s = studio(&d);
        s.set_out(out::BASS_ON, 1.0);
        s.compare(true);
        s.set_out(out::BYPASS, 1.0);
        s.set_echo(true);
        s.set_strong(true);
        s.flush();
        let fx = Settings::load(&d).audio.fx;
        assert_eq!(fx.output.values.keys().collect::<Vec<_>>(), ["bass_on"]);
        assert!(fx.mic.echo && fx.mic.strong);
        std::fs::remove_dir_all(&d).unwrap();
    }

    #[test]
    fn widths_and_names() {
        assert!((octaves(EQ_Q) - 1.0).abs() < 0.02);
        for w in [0.2, 1.0, 3.0] {
            assert!((octaves(q_of(w)) - w).abs() < 1e-3);
        }
        assert_eq!([31.0, 999.4, 1000.0, 2520.0, 16000.0].map(freq_label), ["31 Hz", "999 Hz", "1 kHz", "2.5 kHz", "16 kHz"]);
        assert_eq!(on_scale(1.0), 1.0);
        assert_eq!(on_scale(0.0), 0.0);
    }
}
