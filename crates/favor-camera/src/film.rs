//! Films: pictures from the picture maker and sound from the microphone into one file. The
//! encoder of the chip does the work where there is one, the processor elsewhere.

use crate::gl::{Program, Store, Texture, V};
use crate::hw::m2m;
use crate::isp::{Isp, Light, Look, View};
use favor_record::film_file::{Mp4, TICKS};
use favor_record::sound::{Packets, Sound, PACKET};
use crate::photo;
use crate::session::News;
use std::path::PathBuf;
use std::sync::mpsc::{sync_channel, Receiver, SyncSender, TrySendError};
use std::sync::{Arc, Mutex};
use std::thread::JoinHandle;
use std::time::Duration;

/// To what a television takes, four bytes a pixel: first brightness, then colour of half the size.
const NV12: &str = "#version 300 es
precision highp float; precision highp sampler2D;
uniform sampler2D src; uniform ivec2 size; uniform int still; out vec4 o;
vec3 at(ivec2 p) { return texelFetch(src, clamp(p, ivec2(0), size - 1), 0).rgb; }
float y(vec3 c) { if (still == 1) return dot(c, vec3(0.299, 0.587, 0.114)); return (16.0 + 219.0 * dot(c, vec3(0.2126, 0.7152, 0.0722))) / 255.0; }
vec2 uv(vec3 c) {
    if (still == 1) { float l = dot(c, vec3(0.299, 0.587, 0.114)); return 128.0 / 255.0 + vec2((c.b - l) / 1.772, (c.r - l) / 1.402); }
    float l = dot(c, vec3(0.2126, 0.7152, 0.0722)); return (128.0 + 224.0 * vec2((c.b - l) / 1.8556, (c.r - l) / 1.5748)) / 255.0; }
void main() {
    ivec2 p = ivec2(gl_FragCoord.xy);
    if (p.y < size.y) {
        int x = p.x * 4;
        o = vec4(y(at(ivec2(x, p.y))), y(at(ivec2(x + 1, p.y))), y(at(ivec2(x + 2, p.y))), y(at(ivec2(x + 3, p.y))));
    } else {
        ivec2 q = ivec2(p.x * 4, (p.y - size.y) * 2);
        vec3 a = (at(q) + at(q + ivec2(1, 0)) + at(q + ivec2(0, 1)) + at(q + ivec2(1, 1))) * 0.25;
        q.x += 2;
        vec3 b = (at(q) + at(q + ivec2(1, 0)) + at(q + ivec2(0, 1)) + at(q + ivec2(1, 1))) * 0.25;
        o = vec4(uv(a), uv(b));
    }
}";

/// Draws the picture and packs it as NV12.
pub struct Packer {
    size: (u32, u32),
    still: bool,
    p: Program,
    whole: Texture,
    packed: Texture,
}

impl Packer {
    /// `still`: the colours of a JPEG picture instead of those of a film.
    pub fn new(isp: &Isp, size: (u32, u32), still: bool) -> Result<Self, String> {
        let (gl, (w, h)) = (&isp.gl, size);
        Ok(Self { size, still, p: gl.program(NV12)?, whole: gl.texture(w, h, Store::Rgba8, None)?, packed: gl.texture(w / 4, h * 3 / 2, Store::Rgba8, None)? })
    }

    pub fn pack(&self, isp: &mut Isp, v: &View, look: &Look, light: &Light) -> Result<Vec<u8>, String> {
        let (w, h) = self.size;
        isp.view(&self.whole, v, look, light)?;
        isp.gl.draw(&self.p, &self.packed, &[("src", &self.whole)], &[("size", V::I2(w as i32, h as i32)), ("still", V::I(self.still as i32))]);
        Ok(isp.gl.read(&self.packed, 0, 0, w / 4, h * 3 / 2))
    }

    pub fn free(self, isp: &Isp) {
        isp.gl.free(self.whole);
        isp.gl.free(self.packed);
    }
}

pub struct Film {
    size: (u32, u32),
    frames: Option<SyncSender<(Vec<u8>, Duration)>>,
    sound: Option<Sound>,
    tools: Option<Packer>,
    first: Option<Duration>,
    /// The first picture, small.
    cover: Arc<Mutex<(Vec<u8>, u32, u32)>>,
    writer: Option<JoinHandle<()>>,
    pub lost: u32,
}

/// The size of a film for a part of the sensor: no larger than the sensor gives, 4K at most, and
/// even in all its parts.
pub fn fit(of: (u32, u32), most: u32) -> (u32, u32) {
    let k = (most as f32 / of.0.max(of.1) as f32).min(1.0);
    let w = ((of.0 as f32 * k) as u32 & !7).max(64);
    (w, ((of.1 as f32 * w as f32 / of.0 as f32).round() as u32 & !1).max(64))
}

impl Film {
    pub fn start(part: (u32, u32), fps: u32, news: impl Fn(News) + Send + 'static) -> Result<Self, String> {
        let chip = m2m::find();
        let size = fit(part, if chip.is_some() { 3840 } else { 1920 });
        let path = photo::free_name(&photo::folder("XDG_VIDEOS_DIR", "Videos"), "VID", photo::now(), &["mp4", "mp4.part"]).with_extension("mp4");
        std::fs::create_dir_all(path.parent().unwrap()).map_err(|e| format!("{}: {e}", path.display()))?;
        // About a tenth of a bit for each pixel shown.
        let bits = ((size.0 * size.1) as f64 * fps as f64 * 0.11) as u32;
        let maker = match chip.and_then(|p| m2m::Encoder::open(&p, size, fps, bits).map_err(|e| eprintln!("video encoder of the chip: {e}")).ok()) {
            Some(e) => Maker::Chip(e),
            None => Maker::Hand(Box::new(by_hand(fps, bits)?)),
        };
        let (tx, rx) = sync_channel(4);
        let sound = Sound::start(true, false, "Camera").map_err(|e| eprintln!("sound: {e}")).ok();
        let heard = sound.as_ref().map(|s| (s.packets.clone(), s.lead));
        let part = path.with_extension("mp4.part");
        let file = Mp4::create(&part, size, 2, heard.as_ref().map_or(0, |h| h.1)).map_err(|e| format!("{}: {e}", part.display()))?;
        let cover: Arc<Mutex<(Vec<u8>, u32, u32)>> = Arc::default();
        let seen = cover.clone();
        let writer = std::thread::Builder::new()
            .name("favor-camera-film".into())
            .spawn(move || match write(file, maker, rx, heard, size) {
                Ok(()) => match std::fs::rename(&part, &path) {
                    Ok(()) => {
                        let (small, w, h) = std::mem::take(&mut *seen.lock().unwrap());
                        news(News::Saved { path, small, w, h })
                    }
                    Err(e) => news(News::Failed(e.to_string())),
                },
                Err(e) => {
                    let _ = std::fs::remove_file(&part);
                    news(News::Failed(e));
                }
            })
            .map_err(|e| e.to_string())?;
        Ok(Self { size, frames: Some(tx), sound, tools: None, first: None, cover, writer: Some(writer), lost: 0 })
    }

    pub fn size(&self) -> (u32, u32) {
        self.size
    }

    pub fn frame(&mut self, isp: &mut Isp, v: &View, look: &Look, light: &Light, time: Duration) -> Result<(), String> {
        let (w, h) = self.size;
        if self.tools.is_none() {
            self.tools = Some(Packer::new(isp, self.size, false)?);
        }
        let p = self.tools.as_ref().unwrap();
        let data = p.pack(isp, v, look, light)?;
        if self.first.is_none() {
            *self.cover.lock().unwrap() = crate::session::shrink(&isp.gl.read(&p.whole, 0, 0, w, h), w, h, 256);
        }
        let first = *self.first.get_or_insert_with(|| {
            if let Some(s) = &self.sound {
                s.begin();
            }
            time
        });
        match self.frames.as_ref().map(|f| f.try_send((data, time.saturating_sub(first)))) {
            Some(Err(TrySendError::Full(_))) => self.lost += 1,
            // The writer has told why it stopped.
            Some(Err(TrySendError::Disconnected(_))) => return Err("the film could not be written".into()),
            _ => {}
        }
        Ok(())
    }

    /// Ends the film; the file is ready a moment later.
    /// Ends the film; the thread that is returned writes the rest of it.
    pub fn stop(mut self) -> Option<JoinHandle<()>> {
        self.sound = None;
        self.frames = None;
        self.writer.take()
    }
}

enum Maker {
    Chip(m2m::Encoder),
    Hand(Box<openh264::encoder::Encoder>),
}

fn by_hand(fps: u32, bits: u32) -> Result<openh264::encoder::Encoder, String> {
    use openh264::encoder::{BitRate, Encoder, EncoderConfig, FrameRate, IntraFramePeriod, RateControlMode, UsageType};
    let c = EncoderConfig::new()
        .bitrate(BitRate::from_bps(bits))
        .max_frame_rate(FrameRate::from_hz(fps as f32))
        .rate_control_mode(RateControlMode::Bitrate)
        .usage_type(UsageType::CameraVideoRealTime)
        .intra_frame_period(IntraFramePeriod::from_num_frames(fps))
        .num_threads(std::thread::available_parallelism().map_or(2, |n| n.get().min(8)) as u16);
    Encoder::with_api_config(openh264::OpenH264API::from_source(), c).map_err(|e| e.to_string())
}

fn ticks(t: Duration) -> u64 {
    t.as_micros() as u64 * TICKS as u64 / 1_000_000
}

type Heard = (Packets, u16);

fn write(mut file: Mp4, mut maker: Maker, frames: Receiver<(Vec<u8>, Duration)>, sound: Option<Heard>, size: (u32, u32)) -> Result<(), String> {
    let (w, h) = (size.0 as usize, size.1 as usize);
    let err = |e: std::io::Error| e.to_string();
    while let Ok((nv12, time)) = frames.recv() {
        match &mut maker {
            Maker::Chip(e) => e.picture(&nv12, time, &mut |d, t| file.picture(d, ticks(t))).map_err(err)?,
            Maker::Hand(e) => {
                let (y, c) = nv12.split_at(w * h);
                let (u, v): (Vec<u8>, Vec<u8>) = c.chunks_exact(2).map(|p| (p[0], p[1])).unzip();
                let yuv = openh264::formats::YUVSlices::new((y, &u, &v), (w, h), (w, w / 2, w / 2));
                let d = e.encode(&yuv).map_err(|e| e.to_string())?.to_vec();
                file.picture(&d, ticks(time)).map_err(err)?;
            }
        }
        if let Some((s, _)) = &sound {
            for p in std::mem::take(&mut *s.lock().unwrap()) {
                file.sound(&p, PACKET).map_err(err)?;
            }
        }
    }
    if let Maker::Chip(e) = &mut maker {
        e.finish(&mut |d, t| file.picture(d, ticks(t))).map_err(err)?;
    }
    if let Some((s, _)) = &sound {
        for p in std::mem::take(&mut *s.lock().unwrap()) {
            file.sound(&p, PACKET).map_err(err)?;
        }
    }
    file.end().map_err(err)
}

/// Where the last films lie, for the button that opens them.
pub fn folder() -> PathBuf {
    photo::folder("XDG_VIDEOS_DIR", "Videos")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_film_fits_the_encoder() {
        assert_eq!(fit((4080, 2296), 3840), (3840, 2160));
        assert_eq!(fit((1920, 1080), 3840), (1920, 1080));
        let (w, h) = fit((2296, 4080), 1920);
        assert!(w % 8 == 0 && h % 2 == 0 && (w as f32 / h as f32 - 9.0 / 16.0).abs() < 0.01, "{w}x{h}");
    }

    #[test]
    fn pictures_drawn_become_a_film() {
        let t = crate::tuning::Tuning::default();
        let Some(mut isp) = crate::sim::tests::isp(&t) else { return };
        let d = tempfile::tempdir().unwrap();
        let p = d.path().join("a.mp4");
        let (tx, rx) = sync_channel(4);
        let mut f = Film { size: (640, 360), frames: Some(tx), sound: None, tools: None, first: None, cover: Arc::default(), writer: None, lost: 0 };
        let file = Mp4::create(&p, (640, 360), 2, 0).unwrap();
        let w = std::thread::spawn(move || write(file, Maker::Hand(Box::new(by_hand(30, 2_000_000).unwrap())), rx, None, (640, 360)));
        let light = Light { white: [1.0, 1.0], kelvin: 6500.0, gain: 1.0, noise: [1e-4, 1e-6] };
        for i in 0..20u8 {
            let px: Vec<u8> = (0..640 * 360).flat_map(|k| [(k % 640 / 3) as u8, i * 10, 90, 255]).collect();
            isp.take_ready(&px, 640, 360).unwrap();
            f.frame(&mut isp, &View::default(), &Look::default(), &light, Duration::from_millis(5000 + i as u64 * 33)).unwrap();
            std::thread::sleep(Duration::from_millis(12));
        }
        f.stop();
        w.join().unwrap().unwrap();
        if let Some(to) = std::env::var_os("CAMERA_PICTURES") {
            std::fs::copy(&p, PathBuf::from(to).join("film.mp4")).unwrap();
        }
        assert!(std::fs::metadata(&p).unwrap().len() > 3000);
    }
}
