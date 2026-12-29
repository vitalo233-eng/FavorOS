//! Sound of a film: the microphone, what the device plays, or both, encoded as it comes. Both are
//! mixed after `ScreenInternalAudioRecorder` of Android 17 (Copyright The Android Open Source
//! Project, Apache License 2.0). The sound keeps to the clock: a source that says nothing for a
//! while is silence, not a hole.

use std::collections::VecDeque;
use std::ffi::{c_int, c_uchar, c_void, CString};
use std::io::Read;
use std::process::{Child, Command, Stdio};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::thread::JoinHandle;
use std::time::{Duration, Instant};

use crate::film_file::RATE;

/// Samples of a channel in one packet: twenty milliseconds.
pub const PACKET: u32 = 960;
const BOTH: usize = PACKET as usize * 2;
/// `MIC_VOLUME_SCALE`
const MIC_VOLUME: f32 = 1.4;
/// The sound is put together so many packets later: by then it has come.
const BEHIND: u64 = 5;

/// The encoder of sound, a library every system has (its interface has not changed in ten years).
struct Opus {
    state: *mut c_void,
    encode: unsafe extern "C" fn(*mut c_void, *const f32, c_int, *mut c_uchar, i32) -> i32,
    destroy: unsafe extern "C" fn(*mut c_void),
    lead: u16,
}

// SAFETY: the state is used by one thread at a time.
unsafe impl Send for Opus {}

impl Opus {
    fn new() -> Result<Self, String> {
        // SAFETY: names and signatures are those of opus.h.
        unsafe {
            let lib = libc::dlopen(c"libopus.so.0".as_ptr(), libc::RTLD_NOW);
            if lib.is_null() {
                return Err("no libopus".into());
            }
            let sym = |n: &str| {
                let c = CString::new(n).unwrap();
                let p = libc::dlsym(lib, c.as_ptr());
                if p.is_null() { Err(format!("libopus has no {n}")) } else { Ok(p) }
            };
            type Create = unsafe extern "C" fn(i32, c_int, c_int, *mut c_int) -> *mut c_void;
            type Ctl = unsafe extern "C" fn(*mut c_void, c_int, ...) -> c_int;
            let create: Create = std::mem::transmute(sym("opus_encoder_create")?);
            let ctl: Ctl = std::mem::transmute(sym("opus_encoder_ctl")?);
            let mut e = 0;
            const AUDIO: c_int = 2049;
            let state = create(RATE as i32, 2, AUDIO, &mut e);
            if state.is_null() || e != 0 {
                return Err(format!("libopus: {e}"));
            }
            const SET_BITRATE: c_int = 4002;
            const GET_LOOKAHEAD: c_int = 4027;
            ctl(state, SET_BITRATE, 160_000 as c_int);
            let mut lead: i32 = 312;
            ctl(state, GET_LOOKAHEAD, &mut lead as *mut i32);
            Ok(Self { state, encode: std::mem::transmute(sym("opus_encode_float")?), destroy: std::mem::transmute(sym("opus_encoder_destroy")?), lead: lead as u16 })
        }
    }

    /// Twenty milliseconds of both channels.
    fn packet(&mut self, pcm: &[f32]) -> Option<Vec<u8>> {
        assert_eq!(pcm.len(), BOTH);
        let mut out = vec![0u8; 4000];
        // SAFETY: 960 samples of two channels in, room of the given size out.
        let n = unsafe { (self.encode)(self.state, pcm.as_ptr(), PACKET as c_int, out.as_mut_ptr(), out.len() as i32) };
        (n > 0).then(|| {
            out.truncate(n as usize);
            out
        })
    }
}

impl Drop for Opus {
    fn drop(&mut self) {
        // SAFETY: created once, destroyed once.
        unsafe { (self.destroy)(self.state) }
    }
}

/// What came from one source and is not used yet.
#[derive(Default)]
struct Heard {
    samples: VecDeque<f32>,
    /// It has enough in stock to go on without a break.
    flows: bool,
}

impl Heard {
    fn came(&mut self, new: impl Iterator<Item = f32>) {
        self.samples.extend(new);
        // Clocks differ a little: what is too old goes.
        let most = BOTH * BEHIND as usize * 3;
        if self.samples.len() > most {
            let away = self.samples.len() - BOTH * BEHIND as usize;
            self.samples.drain(..away);
        }
    }

    fn add_to(&mut self, out: &mut [f32], gain: f32, last: bool) {
        if !self.flows && !last {
            self.flows = self.samples.len() >= BOTH * (BEHIND as usize - 2);
        }
        if !self.flows && !last {
            return;
        }
        self.flows = self.samples.len() >= out.len();
        let n = self.samples.len().min(out.len());
        for (o, s) in out.iter_mut().zip(self.samples.drain(..n)) {
            *o = (*o + s * gain).clamp(-1.0, 1.0);
        }
    }
}

struct Source {
    child: Child,
    heard: Arc<Mutex<Heard>>,
    gain: f32,
    reader: Option<JoinHandle<()>>,
}

impl Source {
    fn start(args: &[&str], gain: f32) -> Result<Self, String> {
        let mut child = Command::new("pw-cat")
            .args(["--record", "--raw", "--format", "f32", "--rate", "48000", "--channels", "2", "--latency", "20ms"])
            .args(args)
            .arg("-")
            .stdin(Stdio::null())
            .stdout(Stdio::piped())
            .stderr(Stdio::null())
            .spawn()
            .map_err(|e| format!("pw-cat: {e}"))?;
        let mut from = child.stdout.take().unwrap();
        let heard = Arc::new(Mutex::new(Heard::default()));
        let to = heard.clone();
        let reader = std::thread::spawn(move || {
            let mut b = vec![0u8; BOTH * 4];
            while from.read_exact(&mut b).is_ok() {
                to.lock().unwrap().came(b.chunks_exact(4).map(|c| f32::from_ne_bytes(c.try_into().unwrap())));
            }
        });
        Ok(Self { child, heard, gain, reader: Some(reader) })
    }
}

impl Drop for Source {
    fn drop(&mut self) {
        let _ = self.child.kill();
        let _ = self.child.wait();
        if let Some(r) = self.reader.take() {
            let _ = r.join();
        }
    }
}

/// Packets that are ready to be written.
pub type Packets = Arc<Mutex<Vec<Vec<u8>>>>;

pub struct Sound {
    sources: Vec<Source>,
    on: Arc<AtomicBool>,
    stop: Arc<AtomicBool>,
    pub packets: Packets,
    pub lead: u16,
    mixer: Option<JoinHandle<()>>,
}

impl Sound {
    /// `role`: what the microphone is used for, as the list of programs that use it tells.
    pub fn start(microphone: bool, device: bool, role: &str) -> Result<Self, String> {
        let mut opus = Opus::new()?;
        let lead = opus.lead;
        let mut sources = Vec::new();
        if device {
            sources.push(Source::start(&["-P", "{ stream.capture.sink = true node.name = favor-record }"], 1.0)?);
        }
        if microphone {
            sources.push(Source::start(&["--media-role", role], if device { MIC_VOLUME } else { 1.0 })?);
        }
        let on = Arc::new(AtomicBool::new(false));
        let stop = Arc::new(AtomicBool::new(false));
        let packets = Packets::default();
        let mixer = {
            let (on, stop, packets) = (on.clone(), stop.clone(), packets.clone());
            let heard: Vec<_> = sources.iter().map(|s| (s.heard.clone(), s.gain)).collect();
            std::thread::spawn(move || {
                while !on.load(Ordering::Acquire) {
                    if stop.load(Ordering::Acquire) {
                        return;
                    }
                    std::thread::sleep(Duration::from_millis(2));
                }
                // Sound from before the first picture belongs to nothing.
                for (h, _) in &heard {
                    *h.lock().unwrap() = Heard::default();
                }
                let (since, mut done) = (Instant::now(), 0u64);
                loop {
                    let last = stop.load(Ordering::Acquire);
                    let due = (since.elapsed().as_millis() / 20) as u64;
                    while done < if last { due } else { due.saturating_sub(BEHIND) } {
                        let mut pcm = [0f32; BOTH];
                        for (h, gain) in &heard {
                            h.lock().unwrap().add_to(&mut pcm, *gain, last);
                        }
                        if let Some(p) = opus.packet(&pcm) {
                            packets.lock().unwrap().push(p);
                        }
                        done += 1;
                    }
                    if last {
                        return;
                    }
                    std::thread::sleep(Duration::from_millis(10));
                }
            })
        };
        Ok(Self { sources, on, stop, packets, lead, mixer: Some(mixer) })
    }

    /// The first picture is there.
    pub fn begin(&self) {
        self.on.store(true, Ordering::Release);
    }
}

impl Drop for Sound {
    /// The packets are all there afterwards.
    fn drop(&mut self) {
        self.stop.store(true, Ordering::Release);
        if let Some(m) = self.mixer.take() {
            let _ = m.join();
        }
        self.sources.clear();
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_source_that_falls_silent_makes_no_crackle() {
        let mut h = Heard::default();
        let mut out = [0f32; BOTH];
        // Too little to go on with: silence, and it is kept.
        h.came(std::iter::repeat_n(0.5, BOTH));
        h.add_to(&mut out, 1.0, false);
        assert!(out.iter().all(|s| *s == 0.0) && h.samples.len() == BOTH);
        h.came(std::iter::repeat_n(0.5, BOTH * 2));
        for _ in 0..3 {
            out = [0f32; BOTH];
            h.add_to(&mut out, 1.4, false);
            assert!(out.iter().all(|s| (*s - 0.7).abs() < 1e-6));
        }
        // It ran dry and gathers again.
        h.add_to(&mut out, 1.0, false);
        h.came(std::iter::repeat_n(0.5, BOTH));
        out = [0f32; BOTH];
        h.add_to(&mut out, 1.0, false);
        assert!(out.iter().all(|s| *s == 0.0));
        // The end takes what there is.
        h.add_to(&mut out, 1.0, true);
        assert!(out.iter().all(|s| *s == 0.5));
    }

    #[test]
    fn two_sources_are_one_sound_and_never_too_loud() {
        let (mut a, mut b) = (Heard::default(), Heard::default());
        a.came(std::iter::repeat_n(0.8, BOTH * 4));
        b.came(std::iter::repeat_n(0.8, BOTH * 4));
        let mut out = [0f32; BOTH];
        a.add_to(&mut out, 1.0, false);
        b.add_to(&mut out, MIC_VOLUME, false);
        assert!(out.iter().all(|s| *s == 1.0));
    }

    #[test]
    fn old_sound_does_not_pile_up() {
        let mut h = Heard::default();
        for _ in 0..100 {
            h.came(std::iter::repeat_n(0.1, BOTH));
        }
        assert!(h.samples.len() <= BOTH * BEHIND as usize * 3);
    }
}
